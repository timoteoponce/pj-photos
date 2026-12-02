import AppKit
import PjPhotosCore
import QuickLook
import SwiftUI

/// The photo viewer: every photo and video in the library as a grid, by
/// month (newest first) or by folder. Click to select (⌘-click adds,
/// shift-click a range), double-click or space for Quick Look (full size,
/// plays videos, ←/→ to move through), ⌘⌫ to delete (to Recently Deleted).
struct PhotosView: View {
    enum Grouping: String, CaseIterable, Identifiable {
        case months = "Months", folders = "Folders"
        var id: String { rawValue }
    }

    enum Show: String, CaseIterable, Identifiable {
        case all = "Photos & Videos", photos = "Photos Only", videos = "Videos Only"
        var id: String { rawValue }
    }

    @Environment(AppModel.self) private var model
    @AppStorage("photos.grouping") private var grouping: Grouping = .months
    @AppStorage("photos.show") private var show: Show = .all
    @AppStorage("photos.cellSize") private var cellSize: Double = 150
    @State private var search = ""
    @State private var sections: [PhotoSection] = []
    @State private var urls: [URL] = []
    @State private var order: [Int64] = []
    @State private var selection = GridSelection()
    @State private var quickLook: URL?

    private var shownCount: Int { sections.reduce(0) { $0 + $1.items.count } }
    /// Rebuild the sections when any input changes.
    private var rebuildKey: String { "\(model.items.count)|\(model.items.first?.id ?? 0)|\(grouping)|\(show)|\(search)" }

    var body: some View {
        Group {
            if model.items.isEmpty {
                emptyState
            } else if sections.isEmpty {
                ContentUnavailableView.search(text: search)
            } else {
                grid
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .navigationTitle("Photos")
        .navigationSubtitle(subtitle)
        .searchable(text: $search, placement: .toolbar, prompt: "Folder or file name")
        .toolbar {
            ToolbarItem(placement: .principal) {
                Picker("Group by", selection: $grouping) {
                    ForEach(Grouping.allCases) { Text($0.rawValue).tag($0) }
                }
                .pickerStyle(.segmented)
                .fixedSize()
                .help("Group by month taken, or by folder")
            }
            ToolbarItemGroup {
                Picker("Show", selection: $show) {
                    ForEach(Show.allCases) { Text($0.rawValue).tag($0) }
                }
                .pickerStyle(.menu)
                .fixedSize()
                Slider(value: $cellSize, in: 80...320) {
                    Label("Size", systemImage: "square.resize")
                }
                .frame(width: 110)
                .help("Thumbnail size")
                Button(role: .destructive) { deleteSelected() } label: { Label("Delete", systemImage: "trash") }
                    .keyboardShortcut(.delete, modifiers: .command)
                    .help("Move the selected items to Recently Deleted (⌘⌫). You can restore them from there.")
                    .disabled(selection.ids.isEmpty || model.operation != nil)
            }
        }
        .quickLookPreview($quickLook, in: urls)
        .task(id: rebuildKey) { rebuild() }
        .onChange(of: order) { _, ids in selection.keep(only: ids) }
    }

    // MARK: pieces

    private var grid: some View {
        ScrollViewReader { _ in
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
                guard let id = order.first(where: selection.ids.contains),
                      let item = model.items.first(where: { $0.id == id }) else { return .ignored }
                open(item)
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
        }
    }

    private func cell(_ item: MediaItem) -> some View {
        let pixels: Int = cellSize > 170 ? 512 : 320
        return PhotoCell(item: item, selected: selection.ids.contains(item.id), maxPixels: pixels)
            .onTapGesture(count: 2) { open(item) }
            .onTapGesture { selection.click(item.id, order: order) }
            .contextMenu { menu(for: item) }
    }

    @ViewBuilder private func menu(for item: MediaItem) -> some View {
        Button("Quick Look") { open(item) }
        Button("Open") { NSWorkspace.shared.open(URL(fileURLWithPath: item.absPath)) }
        Button("Show in Finder") { NSWorkspace.shared.activateFileViewerSelecting([URL(fileURLWithPath: item.absPath)]) }
        Divider()
        // Right-clicking inside the selection acts on all of it; elsewhere, on that item.
        let targets = selection.ids.contains(item.id) ? Array(selection.ids) : [item.id]
        Button(targets.count > 1 ? "Delete \(targets.count) Items" : "Delete") { delete(targets) }
            .disabled(model.operation != nil)
    }

    private var emptyState: some View {
        ContentUnavailableView {
            Label(model.loadingItems ? "Loading your library…" : "No photos yet", systemImage: "photo.on.rectangle.angled")
        } description: {
            Text(model.loadingItems ? "" : "Choose your photo folder in Library and scan it; photos appear here as they are indexed.")
        }
    }

    // MARK: actions

    private var subtitle: String {
        guard !model.items.isEmpty else { return "" }
        let n = "\(Format.number(Int64(shownCount))) items"
        return selection.ids.isEmpty ? n : "\(Format.number(Int64(selection.ids.count))) selected · \(n)"
    }

    private func open(_ item: MediaItem) {
        if !selection.ids.contains(item.id) { selection.select([item.id], adding: false) }
        quickLook = URL(fileURLWithPath: item.absPath)
    }

    private func deleteSelected() {
        delete(order.filter(selection.ids.contains))
    }

    private func delete(_ ids: [Int64]) {
        guard !ids.isEmpty else { return }
        selection.ids.subtract(ids)
        model.deletePhotos(ids)
    }

    private func rebuild() {
        let query = search.trimmingCharacters(in: .whitespaces).lowercased()
        let filtered = model.items.filter { item in
            switch show {
            case .all: break
            case .photos: if item.isVideo { return false }
            case .videos: if !item.isVideo { return false }
            }
            return query.isEmpty || item.relPath.lowercased().contains(query)
        }
        sections = grouping == .months ? PhotoSection.byMonth(filtered) : PhotoSection.byFolder(filtered)
        urls = sections.flatMap { $0.items.map { URL(fileURLWithPath: $0.absPath) } }
        order = sections.flatMap { $0.items.map(\.id) }
        if UserDefaults.standard.bool(forKey: "debugLayout") {
            FileHandle.standardError.write(Data("photos: \(model.items.count) items -> \(sections.count) sections, \(urls.count) shown\n".utf8))
        }
    }
}

struct PhotoSection: Identifiable {
    let id: String
    let title: String
    let subtitle: String
    let items: [MediaItem]

    private static let monthNames: [String] = {
        let f = DateFormatter()
        f.locale = .current
        return f.standaloneMonthSymbols
    }()

    /// Items arrive newest first, so months come out in order.
    static func byMonth(_ items: [MediaItem]) -> [PhotoSection] {
        var order: [String] = []
        var groups: [String: [MediaItem]] = [:]
        for item in items {
            let key = item.takenAt.map { String($0.prefix(7)) } ?? "none"
            if groups[key] == nil { order.append(key) }
            groups[key, default: []].append(item)
        }
        return order.map { key in
            let list = groups[key]!
            var title = "No date"
            if key != "none", let y = Int(key.prefix(4)), let m = Int(key.suffix(2)), (1...12).contains(m) {
                title = "\(monthNames[m - 1]) \(y)"
            }
            return PhotoSection(id: key, title: title, subtitle: countText(list), items: list)
        }
    }

    /// Folders ordered by their newest photo.
    static func byFolder(_ items: [MediaItem]) -> [PhotoSection] {
        var order: [String] = []
        var groups: [String: [MediaItem]] = [:]
        for item in items {
            let key = (item.relPath as NSString).deletingLastPathComponent
            if groups[key] == nil { order.append(key) }
            groups[key, default: []].append(item)
        }
        return order.map { key in
            let list = groups[key]!
            let dates = list.compactMap(\.takenAt).sorted()
            var span = ""
            if let first = dates.first, let last = dates.last {
                let (a, b) = (String(first.prefix(4)), String(last.prefix(4)))
                span = a == b ? " · \(a)" : " · \(a)–\(b)"
            }
            return PhotoSection(id: "f:" + key, title: key.isEmpty ? "Library root" : key, subtitle: countText(list) + span, items: list)
        }
    }

    private static func countText(_ list: [MediaItem]) -> String {
        let videos = list.filter(\.isVideo).count
        let photos = list.count - videos
        var parts: [String] = []
        if photos > 0 { parts.append("\(photos.formatted()) photo\(photos == 1 ? "" : "s")") }
        if videos > 0 { parts.append("\(videos.formatted()) video\(videos == 1 ? "" : "s")") }
        return parts.joined(separator: ", ")
    }
}

struct SectionHeader: View {
    let section: PhotoSection
    var selectAll: (() -> Void)?

    var body: some View {
        HStack(alignment: .firstTextBaseline, spacing: 8) {
            Text(section.title).font(.title3.weight(.semibold))
            Text(section.subtitle).font(.callout).foregroundStyle(.secondary)
            Spacer()
            if let selectAll {
                Button("Select", action: selectAll)
                    .buttonStyle(.borderless)
                    .help("Select everything in \(section.title) (⌘-click to add to the selection)")
            }
        }
        .padding(.horizontal, 8)
        .padding(.vertical, 8)
        .frame(maxWidth: .infinity)
        .background(.bar)
    }
}

struct PhotoCell: View {
    let item: MediaItem
    let selected: Bool
    let maxPixels: Int

    var body: some View {
        Thumbnail(path: item.thumbPath, contentMode: .fill, maxPixels: maxPixels, placeholder: item.isVideo ? "video" : "photo")
            .aspectRatio(1, contentMode: .fit)
            .overlay(alignment: .bottomLeading) {
                if item.isVideo {
                    HStack(spacing: 3) {
                        Image(systemName: "play.fill")
                        if let d = Format.duration(item.duration) { Text(d).monospacedDigit() }
                    }
                    .font(.caption2.weight(.semibold))
                    .foregroundStyle(.white)
                    .shadow(color: .black.opacity(0.6), radius: 2)
                    .padding(5)
                }
            }
            .overlay {
                if selected {
                    Rectangle().strokeBorder(Color.accentColor, lineWidth: 3)
                }
            }
            .contentShape(Rectangle())
            .help(tooltip)
    }

    private var tooltip: String {
        var lines = [item.relPath]
        if let t = Format.takenAt(item.takenAt) { lines.append(item.dateIsGuess ? "\(t) (file date, may be wrong)" : t) }
        var info: [String] = []
        if let d = Format.dimensions(item.width, item.height) { info.append(d) }
        info.append(Format.bytes(item.size))
        if let d = Format.duration(item.duration) { info.append(d) }
        lines.append(info.joined(separator: " · "))
        return lines.joined(separator: "\n")
    }
}

/// Finder-style selection for photo grids: click selects one, ⌘-click
/// toggles, shift-click selects the range from the last clicked item.
struct GridSelection {
    var ids: Set<Int64> = []
    private var anchor: Int64?

    mutating func click(_ id: Int64, order: [Int64]) {
        let flags = NSEvent.modifierFlags
        if flags.contains(.shift), let anchor, let a = order.firstIndex(of: anchor), let b = order.firstIndex(of: id) {
            ids.formUnion(order[min(a, b)...max(a, b)])
        } else if flags.contains(.command) {
            if ids.contains(id) { ids.remove(id) } else { ids.insert(id) }
            anchor = id
        } else {
            ids = [id]
            anchor = id
        }
    }

    mutating func select(_ list: [Int64], adding: Bool) {
        if adding { ids.formUnion(list) } else { ids = Set(list) }
        anchor = list.first
    }

    mutating func clear() {
        ids = []
        anchor = nil
    }

    /// Drop ids that are no longer shown.
    mutating func keep(only shown: [Int64]) {
        ids.formIntersection(shown)
        if let a = anchor, !ids.contains(a), !shown.contains(a) { anchor = nil }
    }
}
