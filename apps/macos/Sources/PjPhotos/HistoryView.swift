import PjPhotosCore
import SwiftUI

struct HistoryView: View {
    @Environment(AppModel.self) private var model
    @State private var pendingUndo: MergeRun?

    var body: some View {
        Group {
            if model.runs.isEmpty {
                ContentUnavailableView("No merges yet", systemImage: "clock",
                                       description: Text("Merged duplicates are moved to the _duplicates folder and listed here, so each merge can be undone."))
            } else {
                List(model.runs) { run in
                    RunRow(run: run, busy: model.operation != nil) { pendingUndo = run }
                }
            }
        }
        .navigationTitle("Merge History")
        .task { await model.loadRuns() }
        .confirmationDialog(
            "Undo merge \(pendingUndo?.id ?? "")?",
            isPresented: Binding(get: { pendingUndo != nil }, set: { if !$0 { pendingUndo = nil } }),
            presenting: pendingUndo
        ) { run in
            Button("Put \(run.moved) files back") { model.undo(run) }
        } message: { run in
            Text("Every file from this merge moves back from _duplicates/\(run.id) to where it was.")
        }
    }
}

extension MergeRun: Identifiable {}

struct RunRow: View {
    let run: MergeRun
    let busy: Bool
    let undo: () -> Void

    var body: some View {
        HStack(spacing: 12) {
            Image(systemName: run.undoneAt == nil ? "tray.full" : "arrow.uturn.backward.circle")
                .font(.title2)
                .foregroundStyle(run.undoneAt == nil ? Color.accentColor : Color.secondary)
            VStack(alignment: .leading, spacing: 2) {
                Text(run.id).font(.headline).monospacedDigit()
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
        return base + " · in _duplicates/\(run.id)"
    }
}
