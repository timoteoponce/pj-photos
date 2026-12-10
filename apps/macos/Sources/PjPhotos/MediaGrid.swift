import AppKit
import PjPhotosCore
import SwiftUI

/// The photo grid every section uses: pinned section headers with "Select",
/// Finder-style selection, the viewer (double-click / space), ⌘A, Esc, and a
/// context menu with Add to Album and Delete. Photos drag out to other apps. `extraMenu` adds actions for
/// the clicked items (e.g. "Remove from Album").
struct MediaGrid<Extra: View>: View {
    @Environment(AppModel.self) private var model
    @AppStorage("photos.cellSize") private var cellSize: Double = 150
    let sections: [PhotoSection]
    @Binding var selection: GridSelection
    @ViewBuilder var extraMenu: ([Int64]) -> Extra
    @State private var order: [Int64] = []
    @State private var flat: [MediaItem] = []

    private var signature: String {
        "\(sections.count)|\(sections.reduce(0) { $0 + $1.items.count })|\(sections.first?.items.first?.id ?? 0)|\(sections.last?.id ?? "")"
    }

    var body: some View {
        ScrollView {
            LazyVGrid(
                columns: [GridItem(.adaptive(minimum: cellSize, maximum: cellSize * 1.5), spacing: 3)],
                alignment: .leading,
                spacing: 3,
                pinnedViews: [.sectionHeaders]
            ) {
                ForEach(sections) { section in
                    Section {
                        ForEach(section.items, id: \.id) { item in cell(item) }
                    } header: {
                        SectionHeader(section: section) {
                            selection.select(section.items.map(\.id), adding: NSEvent.modifierFlags.contains(.command))
                        }
                    }
                }
            }
            .padding(.horizontal, 8)
            .padding(.bottom, 8)
        }
        .focusable()
        .focusEffectDisabled()
        .onKeyPress(.space) {
            guard let id = order.first(where: selection.ids.contains) else { return .ignored }
            model.openViewer(flat, at: id)
            return .handled
        }
        .onKeyPress(.escape) {
            selection.clear()
            return .handled
        }
        .onKeyPress(characters: ["a"], phases: .down) { press in
            guard press.modifiers.contains(.command) else { return .ignored }
            selection.select(order, adding: false)
            return .handled
        }
        .task(id: signature) {
            order = sections.flatMap { $0.items.map(\.id) }
            flat = sections.flatMap(\.items)
        }
        .onChange(of: order) { _, ids in selection.keep(only: ids) }
    }

    private func cell(_ item: MediaItem) -> some View {
        let pixels: Int = cellSize > 170 ? 512 : 320
        return PhotoCell(item: item, selected: selection.ids.contains(item.id), maxPixels: pixels)
            .onTapGesture(count: 2) { open(item) }
            .onTapGesture { selection.click(item.id, order: order) }
            .fileDrag { dragFiles(from: item) }
            .contextMenu { menu(for: item) }
    }

    /// Dragging a selected photo takes the whole selection; any other photo goes alone.
    private func dragFiles(from item: MediaItem) -> [DragFile] {
        if !selection.ids.contains(item.id) { selection.select([item.id], adding: false) }
        return flat.filter { selection.ids.contains($0.id) }.map { DragFile(path: $0.absPath, preview: $0.thumbPath) }
    }

    @ViewBuilder private func menu(for item: MediaItem) -> some View {
        // Right-clicking inside the selection acts on all of it; elsewhere, on that item.
        let targets = selection.ids.contains(item.id) ? order.filter(selection.ids.contains) : [item.id]
        Button("Open") { open(item) }
        Button(item.isVideo ? "Open in QuickTime Player" : "Open in Preview") { NSWorkspace.shared.open(URL(fileURLWithPath: item.absPath)) }
        Button("Show in Finder") { NSWorkspace.shared.activateFileViewerSelecting([URL(fileURLWithPath: item.absPath)]) }
        Divider()
        AddToAlbumMenu(ids: targets)
        extraMenu(targets)
        Divider()
        Button(targets.count > 1 ? "Delete \(targets.count) Items" : "Delete") {
            selection.ids.subtract(targets)
            model.deletePhotos(targets)
        }
        .disabled(model.operation != nil)
    }

    private func open(_ item: MediaItem) {
        if !selection.ids.contains(item.id) { selection.select([item.id], adding: false) }
        model.openViewer(flat, at: item.id)
    }
}

extension MediaGrid where Extra == EmptyView {
    init(sections: [PhotoSection], selection: Binding<GridSelection>) {
        self.init(sections: sections, selection: selection) { _ in EmptyView() }
    }
}

/// "Add to Album" with every album plus "New Album…".
struct AddToAlbumMenu: View {
    @Environment(AppModel.self) private var model
    let ids: [Int64]

    var body: some View {
        Menu {
            Button("New Album…") { model.askNewAlbum(with: ids) }
            if !model.albums.isEmpty { Divider() }
            ForEach(model.albums, id: \.id) { album in
                Button(album.name) { model.addToAlbum(album.id, ids) }
            }
        } label: {
            Label(ids.count > 1 ? "Add \(ids.count) to Album" : "Add to Album", systemImage: "rectangle.stack.badge.plus")
        }
        .disabled(ids.isEmpty)
        .help("Add the selection to an album")
    }
}
