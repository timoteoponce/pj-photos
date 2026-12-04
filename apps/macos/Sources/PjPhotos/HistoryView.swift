import PjPhotosCore
import SwiftUI

struct HistoryView: View {
    @Environment(AppModel.self) private var model
    @State private var pendingUndo: MergeRun?
    @State private var confirmPurge = false

    private var live: [MergeRun] { model.runs.filter { $0.undoneAt == nil } }
    private var liveFiles: Int64 { live.reduce(0) { $0 + $1.moved } }
    private var liveBytes: Int64 { live.reduce(0) { $0 + $1.bytes } }

    var body: some View {
        Group {
            if model.runs.isEmpty {
                ContentUnavailableView("Nothing moved yet", systemImage: "clock",
                                       description: Text("Each time you merge duplicates, set photos aside in Cleanup or delete photos, it shows up here so you can undo it."))
            } else {
                List(model.runs) { run in
                    RunRow(run: run, busy: model.operation != nil) { pendingUndo = run }
                }
            }
        }
        .navigationTitle("History")
        .toolbar {
            ToolbarItem {
                Button(role: .destructive) { confirmPurge = true } label: {
                    Label("Empty Set-Aside Photos…", systemImage: "trash")
                }
                .help("Move every extra copy and set-aside photo to the Trash and clear this history.")
                .disabled(model.runs.isEmpty || model.operation != nil)
            }
        }
        .confirmationDialog(
            liveFiles > 0 ? "Move \(liveFiles) set-aside files to the Trash?" : "Clear the history?",
            isPresented: $confirmPurge
        ) {
            Button(liveFiles > 0 ? "Move \(Format.bytes(liveBytes)) to Trash" : "Clear History", role: .destructive) {
                model.purgeHistory()
            }
        } message: {
            Text(liveFiles > 0
                 ? "Extra copies and photos you set aside go to the Trash, and these can no longer be undone here. Until you empty the Trash you can still get them back from it. pCloud keeps its own trash too."
                 : "Every run here was already undone; only the list is cleared.")
        }
        .task { await model.loadRuns() }
        .confirmationDialog(
            "Undo this \(pendingUndo.map { $0.purpose.noun } ?? "")?",
            isPresented: Binding(get: { pendingUndo != nil }, set: { if !$0 { pendingUndo = nil } }),
            presenting: pendingUndo
        ) { run in
            Button("Put \(run.moved) files back") { model.undo(run) }
        } message: { run in
            Text("The \(run.moved) file\(run.moved == 1 ? "" : "s") from \(Format.moment(run.createdAt) ?? "then") go back where they were.")
        }
    }
}

extension MergeRun: Identifiable {}

extension RunPurpose {
    var title: String {
        switch self {
        case .duplicates: "Merged duplicates"
        case .cleanup: "Set aside in Cleanup"
        case .deleted: "Deleted"
        }
    }

    var noun: String {
        switch self {
        case .duplicates: "merge"
        case .cleanup: "cleanup"
        case .deleted: "delete"
        }
    }

    var icon: String {
        switch self {
        case .duplicates: "square.on.square"
        case .cleanup: "sparkles"
        case .deleted: "trash"
        }
    }
}

struct RunRow: View {
    let run: MergeRun
    let busy: Bool
    let undo: () -> Void

    var body: some View {
        HStack(spacing: 12) {
            Image(systemName: run.undoneAt != nil ? "arrow.uturn.backward.circle" : run.purpose.icon)
                .font(.title2)
                .foregroundStyle(run.undoneAt == nil ? Color.accentColor : Color.secondary)
            VStack(alignment: .leading, spacing: 2) {
                Text("\(run.purpose.title) · \(Format.moment(run.createdAt) ?? run.id)").font(.headline).monospacedDigit()
                Text(subtitle).font(.caption).foregroundStyle(.secondary)
            }
            Spacer()
            Button("Undo…", action: undo)
                .disabled(run.undoneAt != nil || run.moved == 0 || busy)
        }
        .padding(.vertical, 4)
    }

    private var subtitle: String {
        let base = "\(run.moved) file\(run.moved == 1 ? "" : "s") · \(Format.bytes(run.bytes))"
        if let u = run.undoneAt { return base + " · undone \(Format.moment(u) ?? u)" }
        return base + " · can be undone"
    }
}
