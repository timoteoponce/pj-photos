import AppKit
import PjPhotosCore
import QuickLook
import SwiftUI

/// Photos deleted from the viewer. They sit in `_deleted/` in the library
/// until restored, or until "Empty" sends them to the system Trash.
struct RecentlyDeletedView: View {
    @Environment(AppModel.self) private var model
    @AppStorage("photos.cellSize") private var cellSize: Double = 150
    @State private var selection = GridSelection()
    @State private var quickLook: URL?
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
        .quickLookPreview($quickLook, in: items.map { URL(fileURLWithPath: $0.absPath) })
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
            quickLook = URL(fileURLWithPath: item.absPath)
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
            .onTapGesture(count: 2) { quickLook = URL(fileURLWithPath: item.absPath) }
            .onTapGesture { selection.click(item.id, order: order) }
            .contextMenu {
                let targets = selection.ids.contains(item.id) ? selectedIds : [item.id]
                Button("Quick Look") { quickLook = URL(fileURLWithPath: item.absPath) }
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
        // _deleted/<run>/<original path> → show where it will go back to.
        let parts = item.relPath.split(separator: "/", maxSplits: 2)
        let original = parts.count == 3 ? String(parts[2]) : item.relPath
        var lines = ["Restores to \(original)"]
        if let d = Format.moment(item.deletedAt) { lines.append("Deleted \(d)") }
        return lines.joined(separator: "\n")
    }
}
