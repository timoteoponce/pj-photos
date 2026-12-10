import AppKit
import PjPhotosCore
import SwiftUI

/// Photos deleted from the viewer. They sit in `_deleted/` in the library
/// until restored, or until "Empty" sends them to the system Trash.
struct RecentlyDeletedView: View {
    @Environment(AppModel.self) private var model
    @AppStorage("photos.cellSize") private var cellSize: Double = 150
    @State private var selection = GridSelection()
    @State private var confirmEmpty = false

    private var items: [MediaItem] { model.deletedItems }
    private var order: [Int64] { items.map(\.id) }
    private var selectedIds: [Int64] { items.map(\.id).filter(selection.ids.contains) }
    private var totalBytes: Int64 { items.reduce(0) { $0 + $1.size } }

    var body: some View {
        VStack(spacing: 0) {
            if items.isEmpty {
                ContentUnavailableView(
                    "Nothing deleted",
                    systemImage: "trash",
                    description: Text("Photos you delete (⌘⌫ in Photos) wait here, so you can restore them or empty them to the Trash.")
                )
                .frame(maxHeight: .infinity)
            } else {
                grid
                footer
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .navigationTitle("Recently Deleted")
        .navigationSubtitle(items.isEmpty ? "" : "\(Format.number(Int64(items.count))) items · \(Format.bytes(totalBytes))")
        .onChange(of: order) { _, ids in selection.keep(only: ids) }
        .confirmationDialog("Empty Recently Deleted?", isPresented: $confirmEmpty) {
            Button("Move \(items.count) Items to Trash", role: .destructive) { model.emptyDeleted() }
        } message: {
            Text("\(Format.bytes(totalBytes)) goes to the macOS Trash and can't be restored from here any more. Until you empty the Trash you can still get it back from there. pCloud keeps its own trash too.")
        }
    }

    private var grid: some View {
        ScrollView {
            LazyVGrid(columns: [GridItem(.adaptive(minimum: cellSize, maximum: cellSize * 1.5), spacing: 3)], spacing: 3) {
                ForEach(items, id: \.id) { item in cell(item) }
            }
            .padding(8)
        }
        .focusable()
        .focusEffectDisabled()
        .onKeyPress(.space) {
            guard let id = selectedIds.first, let item = items.first(where: { $0.id == id }) else { return .ignored }
            model.openViewer(items, at: item.id, canDelete: false)
            return .handled
        }
        .onKeyPress(.escape) {
            selection.clear()
            return .handled
        }
    }

    private func cell(_ item: MediaItem) -> some View {
        let pixels: Int = cellSize > 170 ? 512 : 320
        return PhotoCell(item: item, selected: selection.ids.contains(item.id), maxPixels: pixels)
            .onTapGesture(count: 2) { model.openViewer(items, at: item.id, canDelete: false) }
            .onTapGesture { selection.click(item.id, order: order) }
            .contextMenu {
                let targets = selection.ids.contains(item.id) ? selectedIds : [item.id]
                Button("Open") { model.openViewer(items, at: item.id, canDelete: false) }
                Button(targets.count > 1 ? "Restore \(targets.count) Items" : "Restore") { restore(targets) }
                    .disabled(model.operation != nil)
            }
            .help(deletedHelp(item))
    }

    private var footer: some View {
        HStack(spacing: 10) {
            Button("Select All") { selection.select(order, adding: false) }
                .keyboardShortcut("a", modifiers: .command)
            Button("Select None") { selection.clear() }
                .disabled(selection.ids.isEmpty)
            Spacer(minLength: 8)
            Text(selection.ids.isEmpty ? "Click to select · ⌘/⇧-click for more" : "\(selection.ids.count) selected")
                .foregroundStyle(.secondary)
                .lineLimit(1)
                .layoutPriority(-1)
            Button("Restore") { restore(selectedIds) }
                .disabled(selection.ids.isEmpty || model.operation != nil)
            Button("Restore All") { restore(order) }
                .disabled(model.operation != nil)
            Button("Empty…", role: .destructive) { confirmEmpty = true }
                .help("Send everything here to the macOS Trash")
                .disabled(model.operation != nil)
        }
        .padding(12)
        .background(.bar)
        .overlay(alignment: .top) { Divider() }
    }

    private func restore(_ ids: [Int64]) {
        guard !ids.isEmpty else { return }
        selection.ids.subtract(ids)
        model.restorePhotos(ids)
    }

    private func deletedHelp(_ item: MediaItem) -> String {
        var lines = ["Restore puts it back where it was"]
        if let d = Format.moment(item.deletedAt) { lines.append("Deleted \(d)") }
        return lines.joined(separator: "\n")
    }
}
