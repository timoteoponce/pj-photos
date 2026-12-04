import SwiftUI

struct ContentView: View {
    @Environment(AppModel.self) private var model
    // `-startSection duplicates` on the command line opens a section directly
    // (argument-domain default: handy for development, never persisted).
    @State private var selection: SidebarItem? =
        UserDefaults.standard.string(forKey: "startSection").flatMap { s in
            SidebarItem.allCases.first { $0.rawValue.lowercased().hasPrefix(s.lowercased()) }
        } ?? .photos

    @State private var columns: NavigationSplitViewVisibility = .all

    var body: some View {
        @Bindable var model = model
        NavigationSplitView(columnVisibility: $columns) {
            List(SidebarItem.allCases, selection: $selection) { item in
                Label(item.rawValue, systemImage: item.icon)
                    .badge(badge(for: item))
                    .tag(item)
            }
            .navigationSplitViewColumnWidth(min: 180, ideal: 200)
        } detail: {
            VStack(spacing: 0) {
                ZStack {
                    section
                        // Kept underneath (scroll position, selection) while the viewer is open.
                        .opacity(model.viewer == nil ? 1 : 0)
                        .allowsHitTesting(model.viewer == nil)
                    if let v = model.viewer {
                        ViewerView(state: v)
                    }
                }
                // Sections are scroll views and grids whose "ideal" size is all of
                // their content. Give the column its own modest ideal so it
                // always takes the window's space instead of growing past it.
                .frame(minWidth: 400, idealWidth: 900, maxWidth: .infinity,
                       minHeight: 300, idealHeight: 560, maxHeight: .infinity)
                .debugSize("detail-\((selection ?? .photos).rawValue)")
                // Notices float over the bottom of the section: they never
                // move anything, and close themselves.
                .overlay(alignment: .bottom) { NoticeStack().padding(.bottom, 12) }
                // Always there, always the same height, so nothing jumps
                // when an operation starts or ends.
                StatusBar()
                    .debugSize("status-bar")
            }
        }
        .toolbar(model.viewer == nil ? .automatic : .hidden, for: .windowToolbar)
        .onChange(of: selection) { model.viewer = nil }
        .onChange(of: model.viewer?.fullScreen ?? false) { _, full in
            withAnimation { columns = full ? .detailOnly : .all }
        }
        .onChange(of: model.cardArrivals) { selection = .importCard }
        // Development aid: `-debugViewer YES` opens the viewer on the newest photo.
        .onChange(of: model.items.count) { _, n in
            if n > 0, model.viewer == nil, UserDefaults.standard.bool(forKey: "debugViewer"), let first = model.items.first(where: { !$0.isVideo }) {
                model.openViewer(Array(model.items.prefix(30)), at: first.id)
            }
        }
        .modifier(AlbumPrompts())
        .alert(
            "Something went wrong",
            isPresented: Binding(get: { model.errorMessage != nil }, set: { if !$0 { model.errorMessage = nil } })
        ) {
            Button("OK", role: .cancel) {}
        } message: {
            Text(model.errorMessage ?? "")
        }
    }

    @ViewBuilder private var section: some View {
        switch selection ?? .photos {
        case .photos: PhotosView()
        case .people: PeopleView()
        case .memories: MemoriesView()
        case .places: PlacesView()
        case .albums: AlbumsView()
        case .importCard: ImportView()
        case .library: LibraryView()
        case .duplicates: DuplicatesView()
        case .cleanup: CleanupView()
        case .deleted: RecentlyDeletedView()
        case .history: HistoryView()
        }
    }

    private func badge(for item: SidebarItem) -> Int {
        switch item {
        case .duplicates: model.groups.count
        case .cleanup: model.cleanupItems.count
        case .deleted: model.deletedItems.count
        case .albums: model.albums.count
        case .people: model.faceQuestions.count
        case .importCard:
            model.cardContents.map { c in c.files.filter { $0.status == .new }.count } ?? model.cards.count
        default: 0
        }
    }
}

/// The bottom strip: the running operation (one line, with Stop), or a
/// quiet library summary.
struct StatusBar: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        HStack(spacing: 10) {
            if let op = model.operation {
                Text(op.title).fontWeight(.medium).lineLimit(1)
                Text(op.phase).foregroundStyle(.secondary).lineLimit(1).truncationMode(.tail)
                    .layoutPriority(-1)
                Spacer(minLength: 8)
                Group {
                    if let f = op.fraction { ProgressView(value: f) } else { ProgressView().progressViewStyle(.linear) }
                }
                .frame(width: 160)
                if let total = op.total {
                    Text("\(op.done.formatted()) of \(total.formatted())").monospacedDigit().foregroundStyle(.secondary)
                } else if op.done > 0 {
                    Text(op.done.formatted()).monospacedDigit().foregroundStyle(.secondary)
                }
                Button(op.cancelling ? "Stopping…" : "Stop") { model.cancel() }
                    .controlSize(.small)
                    .disabled(op.cancelling)
            } else {
                Text(summary).foregroundStyle(.secondary).lineLimit(1)
                Spacer()
            }
        }
        .font(.callout)
        .help(model.operation?.lastMessage ?? "")
        .padding(.horizontal, 14)
        .frame(height: 30)
        .frame(maxWidth: .infinity)
        .background(.bar)
        .overlay(alignment: .top) { Divider() }
    }

    private var summary: String {
        guard let s = model.status, s.total > 0 else { return "" }
        return "\(Format.number(s.total)) photos and videos · \(Format.bytes(s.bytes))"
    }
}

/// Transient notices: the newest in front, older ones stacked behind it
/// (hover to see them all). Each closes itself after a few seconds.
struct NoticeStack: View {
    @Environment(AppModel.self) private var model
    @State private var hovering = false

    var body: some View {
        let all = model.notices
        let shown = hovering ? Array(all.suffix(5)) : Array(all.suffix(3))
        ZStack(alignment: .bottom) {
            ForEach(Array(shown.enumerated()), id: \.element.id) { i, n in
                let depth = shown.count - 1 - i
                NoticeCard(notice: n, extra: depth == 0 && !hovering ? all.count - 1 : 0) {
                    model.dismissNotice(n.id)
                }
                .offset(y: hovering ? -Double(depth) * 52 : -Double(depth) * 7)
                .scaleEffect(hovering ? 1 : 1 - Double(depth) * 0.04, anchor: .bottom)
                .opacity(hovering || depth == 0 ? 1 : 0.7)
                .zIndex(Double(i))
                .transition(.move(edge: .bottom).combined(with: .opacity))
            }
        }
        .frame(maxWidth: 480)
        .padding(.horizontal, 16)
        .onHover { h in
            withAnimation(.snappy) { hovering = h }
            model.noticesHeld = h
        }
        .animation(.snappy, value: all)
    }
}

struct NoticeCard: View {
    let notice: Notice
    /// How many more are stacked behind (shown as a count).
    let extra: Int
    let dismiss: () -> Void

    var body: some View {
        HStack(spacing: 10) {
            Image(systemName: "checkmark.circle.fill").foregroundStyle(.green)
            Text(notice.text).lineLimit(2).fixedSize(horizontal: false, vertical: true)
            Spacer(minLength: 4)
            if extra > 0 {
                Text("+\(extra)").font(.caption.weight(.semibold)).monospacedDigit()
                    .padding(.horizontal, 6).padding(.vertical, 2)
                    .background(.quaternary, in: Capsule())
                    .help("\(extra) more; point here to see them")
            }
            Button(action: dismiss) { Image(systemName: "xmark") }
                .buttonStyle(.borderless)
                .help("Close")
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 10)
        .frame(minHeight: 44)
        .background(.regularMaterial, in: RoundedRectangle(cornerRadius: 10))
        .overlay(RoundedRectangle(cornerRadius: 10).strokeBorder(.separator))
        .shadow(color: .black.opacity(0.18), radius: 8, y: 3)
    }
}

/// Name prompts for new and renamed albums (asked for from anywhere).
struct AlbumPrompts: ViewModifier {
    @Environment(AppModel.self) private var model
    @State private var name = ""

    func body(content: Content) -> some View {
        content
            .alert("New Album", isPresented: Binding(get: { model.newAlbumRequest != nil }, set: { if !$0 { model.newAlbumRequest = nil } })) {
                TextField("Album name", text: $name)
                Button("Create") {
                    let trimmed = name.trimmingCharacters(in: .whitespaces)
                    if !trimmed.isEmpty { model.createAlbum(trimmed, with: model.newAlbumRequest ?? []) }
                    name = ""
                }
                .keyboardShortcut(.defaultAction)
                Button("Cancel", role: .cancel) { name = "" }
            } message: {
                let n = model.newAlbumRequest?.count ?? 0
                Text(n > 0 ? "The \(n) selected item\(n == 1 ? "" : "s") will be added. Nothing is copied." : "An empty album; add photos from Photos with right-click → Add to Album.")
            }
            .alert("Rename Album", isPresented: Binding(get: { model.renameAlbumRequest != nil }, set: { if !$0 { model.renameAlbumRequest = nil } })) {
                TextField("Album name", text: $name)
                Button("Rename") {
                    let trimmed = name.trimmingCharacters(in: .whitespaces)
                    if let r = model.renameAlbumRequest, !trimmed.isEmpty { model.renameAlbum(r.id, to: trimmed) }
                    name = ""
                }
                .keyboardShortcut(.defaultAction)
                Button("Cancel", role: .cancel) { name = "" }
            }
            .onChange(of: model.renameAlbumRequest?.id) { _, id in
                if id != nil { name = model.renameAlbumRequest?.current ?? "" }
            }
    }
}
