import AppKit
import Foundation
import Observation
import PjPhotosCore

enum SidebarItem: String, CaseIterable, Identifiable, Hashable {
    case photos = "Photos"
    case people = "People"
    case memories = "Memories"
    case places = "Places"
    case albums = "Albums"
    case importCard = "Import"
    case library = "Library"
    case duplicates = "Duplicates"
    case cleanup = "Cleanup"
    case deleted = "Recently Deleted"
    case history = "History"

    var id: String { rawValue }
    var icon: String {
        switch self {
        case .photos: "photo.on.rectangle.angled"
        case .people: "person.2"
        case .memories: "calendar.badge.clock"
        case .places: "map"
        case .albums: "rectangle.stack"
        case .importCard: "sdcard"
        case .library: "externaldrive"
        case .duplicates: "square.on.square"
        case .cleanup: "sparkles"
        case .deleted: "trash"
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

struct Notice: Identifiable, Equatable {
    let id = UUID()
    let text: String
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
    var cleanupItems: [CleanupItem] = []
    /// Everything in the library for the viewer, newest first.
    var items: [MediaItem] = [] {
        didSet { itemsById = Dictionary(items.map { ($0.id, $0) }, uniquingKeysWith: { a, _ in a }) }
    }
    private(set) var itemsById: [Int64: MediaItem] = [:]
    var albums: [Album] = []
    var memories: [Memory] = []
    var places: [PlaceGroup] = []
    var placeSuggestions: [PlaceSuggestion] = []
    var people: [Person] = []
    var peopleStatus: PeopleStatus?
    var faceQuestions: [FaceQuestion] = []
    /// Asking for a new album's name: the photos to put in it.
    var newAlbumRequest: [Int64]?
    /// Asking for an album's new name.
    var renameAlbumRequest: (id: Int64, current: String)?
    /// Recently Deleted, most recently deleted first.
    var deletedItems: [MediaItem] = []
    var loadingItems = false
    /// Mounted camera cards (volumes with a DCIM folder), polled.
    var cards: [CardInfo] = []
    /// The card last read, compared with the library.
    var cardContents: CardContents?
    /// Bumped when a card is plugged in, so the window can switch to Import.
    var cardArrivals = 0
    var operation: OperationProgress?
    var loadingGroups = false
    /// Shown as an alert.
    var errorMessage: String?
    /// Transient messages, newest last. They float over the bottom of the
    /// window and close themselves; see `post(_:)`.
    private(set) var notices: [Notice] = []
    /// While the pointer is over the notices they stay open.
    var noticesHeld = false
    /// Setting a text posts it as a notice; nil clears them all.
    var notice: String? {
        get { notices.last?.text }
        set { if let newValue { post(newValue) } else { notices.removeAll() } }
    }
    /// The photo open in the viewer, over the current section.
    var viewer: ViewerState?

    func post(_ text: String) {
        let n = Notice(text: text)
        notices.append(n)
        if notices.count > 20 { notices.removeFirst(notices.count - 20) }
        Task { await expire(n.id, after: 5) }
    }

    func dismissNotice(_ id: UUID) { notices.removeAll { $0.id == id } }

    private func expire(_ id: UUID, after seconds: Double) async {
        try? await Task.sleep(for: .seconds(seconds))
        if noticesHeld {
            await expire(id, after: 2)
        } else {
            dismissNotice(id)
        }
    }

    func start() async {
        guard library == nil else { return }
        do {
            library = try await background { try Library.open(dataDir: nil) }
        } catch {
            report(error)
            return
        }
        // Development aid: `-debugNotice "text"` shows a notice at launch.
        if let text = UserDefaults.standard.string(forKey: "debugNotice") { post(text) }
        Task { await watchCards() }
        // Older videos' locations (once) and estimated places, before Places loads.
        if let lib = library { _ = try? await background { try lib.updatePlaces() } }
        await refreshAll()
    }

    /// Loads every section at once, so a slow one never holds up the others.
    func refreshAll() async {
        async let status: Void = refreshStatus()
        async let groups: Void = loadGroups()
        async let cleanup: Void = loadCleanup()
        async let runs: Void = loadRuns()
        async let items: Void = loadItems()
        async let deleted: Void = loadDeleted()
        async let card: Void = loadCard()
        async let collections: Void = loadCollections()
        async let people: Void = loadPeople()
        _ = await (status, groups, cleanup, runs, items, deleted, card, collections, people)
    }

    // MARK: people

    func loadPeople() async {
        guard let lib = library else { return }
        do {
            async let p = background { try lib.people() }
            async let s = background { try lib.peopleStatus() }
            async let q = background { try lib.faceQuestions(limit: 60) }
            (people, peopleStatus, faceQuestions) = try await (p, s, q)
        } catch { report(error) }
    }

    func findPeople() {
        guard let lib = library else { return }
        let relay = makeRelay()
        runOperation("Finding people") {
            try lib.findPeople(listener: relay)
        } done: { model, r in
            var text = "Checked \(r.photos) photo\(r.photos == 1 ? "" : "s"), found \(r.faces) face\(r.faces == 1 ? "" : "s")"
            if r.newPeople > 0 { text += " · \(r.newPeople) new \(r.newPeople == 1 ? "person" : "people") to name" }
            if r.cancelled { text = "Stopped — " + text + ". Find People again to continue." }
            model.notice = text
        }
    }

    /// Quick people edits off the main thread, then reload People.
    func peopleEdit(_ work: @escaping @Sendable (Library) throws -> String?) {
        guard let lib = library else { return }
        Task {
            do {
                if let text = try await background({ try work(lib) }) { notice = text }
            } catch { report(error) }
            await loadPeople()
        }
    }

    /// Answers don't reload after each click (the review sheet moves on); call when done.
    func answerSame(_ a: Int64, _ b: Int64, same: Bool) async {
        guard let lib = library else { return }
        do { _ = try await background { try lib.answerSamePerson(a: a, b: b, same: same) } } catch { report(error) }
    }

    func answerIsPerson(face: Int64, person: Int64, yes: Bool) async {
        guard let lib = library else { return }
        do { try await background { try lib.answerIsPerson(faceId: face, person: person, yes: yes) } } catch { report(error) }
    }

    func namePerson(_ id: Int64, _ name: String) async {
        guard let lib = library else { return }
        do { _ = try await background { try lib.namePerson(id: id, name: name) } } catch { report(error) }
    }

    func hidePerson(_ id: Int64, _ hidden: Bool) {
        peopleEdit { lib in try lib.hidePerson(id: id, hidden: hidden); return nil }
    }

    func removeFromPerson(_ person: Int64, _ ids: [Int64]) {
        let name = people.first { $0.id == person }?.name ?? "this person"
        peopleEdit { lib in
            let n = try lib.removeFromPerson(person: person, photoIds: ids)
            return "Removed \(n) face\(n == 1 ? "" : "s") from \(name)"
        }
    }

    // MARK: albums, memories, places

    func loadCollections() async {
        guard let lib = library else { return }
        do {
            async let a = background { try lib.albums() }
            async let m = background { try lib.memories() }
            async let p = background { try lib.places() }
            async let s = background { try lib.placeSuggestions() }
            (albums, memories, places, placeSuggestions) = try await (a, m, p, s)
        } catch { report(error) }
    }

    private func loadAlbums() async {
        guard let lib = library else { return }
        do { albums = try await background { try lib.albums() } } catch { report(error) }
    }

    /// Quick album edits: run off the main thread, then reload the albums.
    private func albumEdit(_ work: @escaping @Sendable (Library) throws -> String?) {
        guard let lib = library else { return }
        Task {
            do {
                if let text = try await background({ try work(lib) }) { notice = text }
            } catch { report(error) }
            await loadAlbums()
        }
    }

    /// Where a folder's photos were taken (nil: don't suggest one again).
    func setFolderPlace(_ folder: String, _ place: PlaceChoice?) {
        guard let lib = library else { return }
        placeSuggestions.removeAll { $0.folder == folder }
        Task {
            do {
                _ = try await background { try lib.setFolderPlace(folder: folder, place: place) }
                if let place { notice = "“\(folder)” is now placed in \(place.name)" }
            } catch { report(error) }
            await loadCollections()
        }
    }

    func clearFolderPlace(_ folder: String) {
        guard let lib = library else { return }
        Task {
            do { try await background { try lib.clearFolderPlace(folder: folder) } } catch { report(error) }
            await loadCollections()
        }
    }

    func askNewAlbum(with ids: [Int64]) { newAlbumRequest = ids }
    func askRenameAlbum(_ id: Int64, current: String) { renameAlbumRequest = (id, current) }

    func createAlbum(_ name: String, with ids: [Int64]) {
        albumEdit { lib in
            _ = try lib.createAlbum(name: name, photoIds: ids)
            return ids.isEmpty ? "Created album “\(name)”" : "Created album “\(name)” with \(ids.count) item\(ids.count == 1 ? "" : "s")"
        }
    }

    func renameAlbum(_ id: Int64, to name: String) {
        albumEdit { lib in try lib.renameAlbum(id: id, name: name); return nil }
    }

    func deleteAlbum(_ id: Int64) {
        let name = albums.first { $0.id == id }?.name ?? "album"
        albumEdit { lib in try lib.deleteAlbum(id: id); return "Deleted album “\(name)” (its photos stay in the library)" }
    }

    func addToAlbum(_ id: Int64, _ ids: [Int64]) {
        let name = albums.first { $0.id == id }?.name ?? "album"
        albumEdit { lib in
            let n = try lib.addToAlbum(id: id, photoIds: ids)
            let skipped = UInt64(ids.count) - n
            return "Added \(n) item\(n == 1 ? "" : "s") to “\(name)”" + (skipped > 0 ? " · \(skipped) already there" : "")
        }
    }

    func removeFromAlbum(_ id: Int64, _ ids: [Int64]) {
        albumEdit { lib in
            let n = try lib.removeFromAlbum(id: id, photoIds: ids)
            return "Removed \(n) item\(n == 1 ? "" : "s") from the album"
        }
    }

    // MARK: camera cards

    /// Polls for cards every few seconds (works the same on every OS, unlike mount notifications).
    private func watchCards() async {
        guard let lib = library else { return }
        while !Task.isCancelled {
            let now = (try? await background { lib.cards() }) ?? cards
            if now != cards {
                let added = now.filter { c in !cards.contains { $0.path == c.path } }
                cards = now
                if let first = added.first {
                    cardArrivals += 1
                    notice = "Camera card “\(first.name)” connected"
                }
                if let shown = cardContents, !now.contains(where: { $0.path == shown.card.path }) {
                    cardContents = nil
                }
            }
            try? await Task.sleep(for: .seconds(3))
        }
    }

    func loadCard() async {
        guard let lib = library else { return }
        do { cardContents = try await background { try lib.cardContents() } } catch { report(error) }
    }

    func readCard(_ card: CardInfo) {
        guard let lib = library else { return }
        let relay = makeRelay()
        let path = card.path
        runOperation("Reading “\(card.name)”") {
            try lib.readCard(path: path, listener: relay)
        } done: { model, c in
            model.cardContents = c
        }
    }

    /// `folder`: a folder name, or empty for one YYYY-MM folder per month.
    func importFromCard(_ ids: [UInt32], folder: String) {
        guard let lib = library, !ids.isEmpty else { return }
        let relay = makeRelay()
        runOperation("Importing \(ids.count) item\(ids.count == 1 ? "" : "s")") {
            try lib.importCard(ids: ids, folder: folder, listener: relay)
        } done: { model, r in
            var text = "Imported \(r.imported) item\(r.imported == 1 ? "" : "s") (\(Format.bytes(r.bytes)))"
            if !r.folders.isEmpty { text += " into \(r.folders.joined(separator: ", "))" }
            if r.already > 0 { text += " · \(r.already) already in the library" }
            if r.cancelled { text = "Import stopped — " + text }
            model.notice = text
            if let first = r.failed.first {
                model.errorMessage = "\(r.failed.count) file\(r.failed.count == 1 ? " was" : "s were") not imported:\n\(first.path): \(first.reason)"
                    + (r.failed.count > 1 ? "\n…and \(r.failed.count - 1) more" : "")
            } else if r.indexErrors > 0 {
                model.errorMessage = "\(r.indexErrors) imported file\(r.indexErrors == 1 ? "" : "s") could not be read by the library scan. "
                    + "They were copied, but stay on the card when you remove imported files."
            }
        }
    }

    func clearCard() {
        guard let lib = library else { return }
        let relay = makeRelay()
        runOperation("Removing imported files from the card") {
            try lib.clearCard(listener: relay)
        } done: { model, r in
            model.notice = "Removed \(r.removed) file\(r.removed == 1 ? "" : "s") (\(Format.bytes(r.bytes))) from the card"
            if let first = r.failed.first {
                model.errorMessage = "Some files stayed on the card:\n\(first.path): \(first.reason)"
                    + (r.failed.count > 1 ? "\n…and \(r.failed.count - 1) more" : "")
            }
        }
    }

    func eject(_ card: CardInfo) {
        let url = URL(fileURLWithPath: card.path)
        Task {
            do {
                try await background { try NSWorkspace.shared.unmountAndEjectDevice(at: url) }
                cards.removeAll { $0.path == card.path }
                if cardContents?.card.path == card.path { cardContents = nil }
                notice = "Ejected “\(card.name)”. You can remove it now."
            } catch {
                errorMessage = "Couldn't eject “\(card.name)”: \(error.localizedDescription)"
            }
        }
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

    func loadCleanup() async {
        guard let lib = library else { return }
        do { cleanupItems = try await background { try lib.cleanupItems() } } catch { report(error) }
    }

    func loadItems() async {
        guard let lib = library else { return }
        loadingItems = true
        defer { loadingItems = false }
        do { items = try await background { try lib.libraryItems() } } catch { report(error) }
    }

    func loadDeleted() async {
        guard let lib = library else { return }
        do { deletedItems = try await background { try lib.deletedItems() } } catch { report(error) }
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
            if s.qualityChecked > 0 { parts.append("\(s.qualityChecked) quality-checked") }
            if s.videoPosters > 0 { parts.append("\(s.videoPosters) video thumbnails") }
            model.notice = (s.cancelled ? "Scan stopped — " : "Scan finished — ") + parts.joined(separator: ", ")
        }
    }

    func merge(_ decisions: [MergeDecision], title: String) {
        guard let lib = library, !decisions.isEmpty else { return }
        let relay = makeRelay()
        runOperation(title) {
            try lib.merge(decisions: decisions, listener: relay)
        } done: { model, r in
            var text = "Set aside \(r.moved) extra cop\(r.moved == 1 ? "y" : "ies") (\(Format.bytes(r.bytes))). You can undo this from History."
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
        runOperation("Putting files back") {
            try lib.undoMerge(runId: id, listener: relay)
        } done: { model, r in
            model.notice = "Put back \(r.restored) file\(r.restored == 1 ? "" : "s") where \(r.restored == 1 ? "it was" : "they were")"
            if let first = r.skipped.first {
                model.errorMessage = "Could not restore \(first.path): \(first.reason)"
            }
        }
    }

    func purgeHistory() {
        guard let lib = library else { return }
        let relay = makeRelay()
        runOperation("Moving to Trash") {
            try lib.purgeHistory(listener: relay)
        } done: { model, r in
            model.notice = r.files > 0
                ? "Moved \(r.files) set-aside file\(r.files == 1 ? "" : "s") (\(Format.bytes(r.bytes))) to the Trash · history cleared"
                : "History cleared"
            if let first = r.failed.first {
                model.errorMessage = "Some runs were kept:\n\(first.path): \(first.reason)"
                    + (r.failed.count > 1 ? "\n…and \(r.failed.count - 1) more" : "")
            }
        }
    }

    func deletePhotos(_ ids: [Int64]) {
        guard let lib = library, !ids.isEmpty else { return }
        let relay = makeRelay()
        runOperation("Deleting \(ids.count) item\(ids.count == 1 ? "" : "s")") {
            try lib.deletePhotos(ids: ids, listener: relay)
        } done: { model, r in
            var text = "Moved \(r.moved) item\(r.moved == 1 ? "" : "s") to Recently Deleted"
            if !r.skipped.isEmpty { text += " · \(r.skipped.count) skipped" }
            model.notice = text
            if let first = r.skipped.first {
                model.errorMessage = "Some items were left in place:\n\(first.path): \(first.reason)"
                    + (r.skipped.count > 1 ? "\n…and \(r.skipped.count - 1) more" : "")
            }
        }
    }

    func restorePhotos(_ ids: [Int64]) {
        guard let lib = library, !ids.isEmpty else { return }
        let relay = makeRelay()
        runOperation("Restoring \(ids.count) item\(ids.count == 1 ? "" : "s")") {
            try lib.restorePhotos(ids: ids, listener: relay)
        } done: { model, r in
            model.notice = "Restored \(r.restored) item\(r.restored == 1 ? "" : "s") to the library"
            if let first = r.skipped.first {
                model.errorMessage = "Could not restore \(first.path): \(first.reason)"
            }
        }
    }

    func emptyDeleted() {
        guard let lib = library else { return }
        let relay = makeRelay()
        runOperation("Emptying Recently Deleted") {
            try lib.emptyDeleted(listener: relay)
        } done: { model, r in
            model.notice = "Moved \(r.files) item\(r.files == 1 ? "" : "s") (\(Format.bytes(r.bytes))) to the Trash"
            if let first = r.failed.first {
                model.errorMessage = "Some items were kept:\n\(first.path): \(first.reason)"
            }
        }
    }

    func analyzeQuality() {
        guard let lib = library else { return }
        let relay = makeRelay()
        runOperation("Checking photo quality") {
            try lib.analyzeQuality(listener: relay)
        } done: { model, n in
            model.notice = n == 0 ? "Every photo was already checked" : "Checked \(n) photo\(n == 1 ? "" : "s")"
        }
    }

    func moveToCleanup(_ ids: [Int64]) {
        guard let lib = library, !ids.isEmpty else { return }
        let relay = makeRelay()
        runOperation("Setting aside \(ids.count) photo\(ids.count == 1 ? "" : "s")") {
            try lib.moveToCleanup(ids: ids, listener: relay)
        } done: { model, r in
            var text = "Set aside \(r.moved) photo\(r.moved == 1 ? "" : "s") (\(Format.bytes(r.bytes))). You can put them back from History."
            if !r.skipped.isEmpty { text += " · \(r.skipped.count) skipped" }
            model.notice = text
            if let first = r.skipped.first {
                model.errorMessage = "Some photos were left in place:\n\(first.path): \(first.reason)"
                    + (r.skipped.count > 1 ? "\n…and \(r.skipped.count - 1) more" : "")
            }
        }
    }

    func keepPhotos(_ ids: [Int64]) {
        guard let lib = library, !ids.isEmpty else { return }
        do {
            try lib.keepPhotos(ids: ids)
            let set = Set(ids)
            cleanupItems.removeAll { set.contains($0.id) }
            notice = "Kept \(ids.count) photo\(ids.count == 1 ? "" : "s"); they won't be suggested again"
        } catch { report(error) }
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

    /// UTC "2026-12-02T08:48:44Z" (when the app did something) → local "2 Dec 2026, 09:48"
    static func moment(_ s: String?) -> String? {
        guard let s else { return nil }
        guard let d = ISO8601DateFormatter().date(from: s) else { return s }
        return d.formatted(date: .abbreviated, time: .shortened)
    }

    /// 75.4 → "1:15", 3725 → "1:02:05"
    static func duration(_ secs: Double?) -> String? {
        guard let secs, secs > 0 else { return nil }
        let t = Int(secs.rounded())
        return t >= 3600 ? String(format: "%d:%02d:%02d", t / 3600, t / 60 % 60, t % 60) : String(format: "%d:%02d", t / 60, t % 60)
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

extension CleanupKind: CaseIterable {
    public static var allCases: [CleanupKind] { [.qrCode, .screenshot, .graphic, .accidental, .tiny, .blurry] }

    var label: String {
        switch self {
        case .qrCode: "QR codes"
        case .screenshot: "Screenshots"
        case .graphic: "Ads & graphics"
        case .accidental: "Accidental"
        case .tiny: "Tiny images"
        case .blurry: "Blurry"
        }
    }

    var icon: String {
        switch self {
        case .qrCode: "qrcode"
        case .screenshot: "iphone"
        case .graphic: "megaphone"
        case .accidental: "rectangle.fill"
        case .tiny: "square.resize.down"
        case .blurry: "camera.metering.unknown"
        }
    }

    var explanation: String {
        switch self {
        case .qrCode: "Payment, ticket and link QR codes."
        case .screenshot: "Phone and computer screenshots: chats, receipts, web pages."
        case .graphic: "Things that were designed, not photographed: ads, flyers, memes, greeting images, documents."
        case .accidental: "Black, white or single-colour frames, such as pocket shots."
        case .tiny: "Icons, stickers and link previews with no camera information."
        case .blurry: "Photos where nothing is in focus. Old scanned prints can land here too, so take a look before moving."
        }
    }
}
