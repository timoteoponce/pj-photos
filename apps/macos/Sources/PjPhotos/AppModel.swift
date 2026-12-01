import Foundation
import Observation
import PjPhotosCore

enum SidebarItem: String, CaseIterable, Identifiable, Hashable {
    case library = "Library"
    case duplicates = "Duplicates"
    case history = "Merge History"

    var id: String { rawValue }
    var icon: String {
        switch self {
        case .library: "photo.stack"
        case .duplicates: "square.on.square"
        case .history: "clock.arrow.circlepath"
        }
    }
}

/// A running long operation (scan, merge, undo) as shown in the progress bar.
struct OperationProgress: Equatable {
    var title: String
    var phase: String = "Starting…"
    var total: UInt64?
    var done: UInt64 = 0
    var lastMessage: String?
    var cancelling = false

    var fraction: Double? {
        guard let total, total > 0 else { return nil }
        return min(1, Double(done) / Double(total))
    }
}

enum ProgressEvent: Sendable {
    case phase(String, UInt64?)
    case progress(UInt64)
    case message(String)
}

/// Receives progress from Rust (on a background thread) and forwards it.
final class ProgressRelay: ProgressListener {
    private let send: @Sendable (ProgressEvent) -> Void
    init(_ send: @escaping @Sendable (ProgressEvent) -> Void) { self.send = send }
    func onPhase(name: String, total: UInt64?) { send(.phase(name, total)) }
    func onProgress(done: UInt64) { send(.progress(done)) }
    func onMessage(message: String) { send(.message(message)) }
}

/// Run a blocking Rust call off the main actor.
func background<T: Sendable>(_ work: @escaping @Sendable () throws -> T) async throws -> T {
    try await Task.detached(priority: .userInitiated) { try work() }.value
}

@MainActor
@Observable
final class AppModel {
    private(set) var library: Library?
    var config: LibraryConfig?
    var status: LibraryStatus?
    var groups: [DuplicateGroup] = []
    var runs: [MergeRun] = []
    var operation: OperationProgress?
    var loadingGroups = false
    /// Shown as an alert.
    var errorMessage: String?
    /// Shown as a transient banner.
    var notice: String?

    func start() async {
        guard library == nil else { return }
        do {
            library = try await background { try Library.open(dataDir: nil) }
        } catch {
            report(error)
            return
        }
        await refreshAll()
    }

    func refreshAll() async {
        await refreshStatus()
        await loadGroups()
        await loadRuns()
    }

    func refreshStatus() async {
        guard let lib = library else { return }
        do {
            config = try await background { lib.config() }
            status = try await background { try lib.status() }
        } catch { report(error) }
    }

    func loadGroups() async {
        guard let lib = library else { return }
        loadingGroups = true
        defer { loadingGroups = false }
        do { groups = try await background { try lib.duplicateGroups() } } catch { report(error) }
    }

    func loadRuns() async {
        guard let lib = library else { return }
        do { runs = try await background { try lib.mergeRuns() } } catch { report(error) }
    }

    func setLibraryRoot(_ url: URL) {
        guard let lib = library else { return }
        do {
            try lib.setLibraryRoot(path: url.path)
            Task { await refreshStatus() }
        } catch { report(error) }
    }

    // MARK: long operations

    func startScan(retryErrors: Bool = false) {
        guard let lib = library else { return }
        let relay = makeRelay()
        runOperation(retryErrors ? "Retrying failed files" : "Scanning library") {
            try lib.scan(retryErrors: retryErrors, listener: relay)
        } done: { model, s in
            var parts = ["\(s.indexed) indexed"]
            if s.newFiles > 0 { parts.append("\(s.newFiles) new") }
            if s.errors > 0 { parts.append("\(s.errors) failed") }
            if s.vanished > 0 { parts.append("\(s.vanished) gone") }
            model.notice = (s.cancelled ? "Scan stopped — " : "Scan finished — ") + parts.joined(separator: ", ")
        }
    }

    func merge(_ decisions: [MergeDecision], title: String) {
        guard let lib = library, !decisions.isEmpty else { return }
        let relay = makeRelay()
        runOperation(title) {
            try lib.merge(decisions: decisions, listener: relay)
        } done: { model, r in
            var text = "Moved \(r.moved) file\(r.moved == 1 ? "" : "s") (\(Format.bytes(r.bytes))) to _duplicates/\(r.runId)"
            if !r.skipped.isEmpty { text += " · \(r.skipped.count) skipped" }
            model.notice = text
            if let first = r.skipped.first {
                model.errorMessage = "Some files were left in place:\n\(first.path): \(first.reason)"
                    + (r.skipped.count > 1 ? "\n…and \(r.skipped.count - 1) more" : "")
            }
        }
    }

    func undo(_ run: MergeRun) {
        guard let lib = library else { return }
        let relay = makeRelay()
        let id = run.id
        runOperation("Undoing \(id)") {
            try lib.undoMerge(runId: id, listener: relay)
        } done: { model, r in
            model.notice = "Restored \(r.restored) file\(r.restored == 1 ? "" : "s")"
            if let first = r.skipped.first {
                model.errorMessage = "Could not restore \(first.path): \(first.reason)"
            }
        }
    }

    func ignore(_ group: DuplicateGroup) {
        guard let lib = library else { return }
        do {
            try lib.ignoreGroup(key: group.key)
            groups.removeAll { $0.key == group.key }
        } catch { report(error) }
    }

    func cancel() {
        library?.cancel()
        operation?.cancelling = true
    }

    private func runOperation<T: Sendable>(
        _ title: String,
        work: @escaping @Sendable () throws -> T,
        done: @escaping @MainActor (AppModel, T) -> Void
    ) {
        guard operation == nil else { return }
        operation = OperationProgress(title: title)
        Task {
            do {
                let result = try await background(work)
                done(self, result)
            } catch {
                report(error)
            }
            operation = nil
            await refreshAll()
        }
    }

    private func makeRelay() -> ProgressRelay {
        ProgressRelay { [weak self] event in
            Task { @MainActor in self?.apply(event) }
        }
    }

    private func apply(_ event: ProgressEvent) {
        guard operation != nil else { return }
        switch event {
        case let .phase(name, total):
            operation?.phase = name
            operation?.total = total
            operation?.done = 0
        case let .progress(done):
            operation?.done = done
        case let .message(text):
            operation?.lastMessage = text
        }
    }

    private func report(_ error: Error) {
        switch error {
        case let PjError.Failed(message): errorMessage = message
        case let PjError.LibraryUnavailable(message):
            errorMessage = "The photo library folder isn't available.\n\n\(message)"
        default: errorMessage = error.localizedDescription
        }
    }
}

enum Format {
    static func bytes(_ n: Int64) -> String {
        ByteCountFormatter.string(fromByteCount: n, countStyle: .file)
    }

    static func number(_ n: Int64) -> String {
        n.formatted(.number)
    }

    /// "2021-05-15T15:56:41" → "15 May 2021, 15:56"
    static func takenAt(_ s: String?) -> String? {
        guard let s else { return nil }
        let f = DateFormatter()
        f.locale = Locale(identifier: "en_US_POSIX")
        f.dateFormat = "yyyy-MM-dd'T'HH:mm:ss"
        guard let d = f.date(from: s) else { return s }
        return d.formatted(date: .abbreviated, time: .shortened)
    }

    static func dimensions(_ w: UInt32?, _ h: UInt32?) -> String? {
        guard let w, let h else { return nil }
        return "\(w) × \(h)"
    }
}

extension DuplicateKind {
    var label: String {
        switch self {
        case .exact: "Exact copy"
        case .rawJpeg: "RAW + JPEG"
        case .reshare: "Re-shared copy"
        case .burst: "Burst"
        }
    }

    var icon: String {
        switch self {
        case .exact: "doc.on.doc"
        case .rawJpeg: "camera.aperture"
        case .reshare: "arrowshape.turn.up.right"
        case .burst: "square.stack.3d.down.right"
        }
    }
}
