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
                                       description: Text("Merged duplicates (moved to _duplicates), cleaned-up photos (_cleanup) and deleted photos (_deleted) are listed here, so each run can be undone."))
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
                    Label("Delete Everything…", systemImage: "trash")
                }
                .help("Move every _duplicates and _cleanup folder to the Trash and clear this history.")
                .disabled(model.runs.isEmpty || model.operation != nil)
            }
        }
        .confirmationDialog(
            liveFiles > 0 ? "Delete \(liveFiles) moved files and clear the history?" : "Clear the history?",
            isPresented: $confirmPurge
        ) {
            Button(liveFiles > 0 ? "Move \(Format.bytes(liveBytes)) to Trash" : "Clear History", role: .destructive) {
                model.purgeHistory()
            }
        } message: {
            Text(liveFiles > 0
                 ? "The _duplicates and _cleanup folders go to the Trash and these runs can no longer be undone here. Until you empty the Trash you can still get files back from it. pCloud keeps its own trash too."
                 : "Every run here was already undone; only the list is cleared.")
        }
        .task { await model.loadRuns() }
        .confirmationDialog(
            "Undo \(pendingUndo.map { $0.purpose.noun } ?? "") \(pendingUndo?.id ?? "")?",
            isPresented: Binding(get: { pendingUndo != nil }, set: { if !$0 { pendingUndo = nil } }),
            presenting: pendingUndo
        ) { run in
            Button("Put \(run.moved) files back") { model.undo(run) }
        } message: { run in
            Text("Every file from this run moves back from \(run.folder) to where it was.")
        }
    }
}

extension MergeRun: Identifiable {}

extension RunPurpose {
    var title: String {
        switch self {
        case .duplicates: "Duplicate merge"
        case .cleanup: "Cleanup"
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
                Text("\(run.purpose.title) · \(run.id)").font(.headline).monospacedDigit()
                Text(subtitle).font(.caption).foregroundStyle(.secondary)
            }
            Spacer()
            Button("Undo…", action: undo)
                .disabled(run.undoneAt != nil || run.moved == 0 || busy)
        }
        .padding(.vertical, 4)
    }

    private var subtitle: String {
        let base = "\(run.moved) files · \(Format.bytes(run.bytes))"
        if let u = run.undoneAt { return base + " · undone \(u)" }
        return base + " · in \(run.folder)"
    }
}
