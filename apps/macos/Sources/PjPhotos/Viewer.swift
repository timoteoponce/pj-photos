import AppKit
import AVKit
import ImageIO
import PjPhotosCore
import SwiftUI

/// One photo or video the viewer can show.
struct ViewerItem: Identifiable, Equatable {
    let id: Int64
    let path: String
    let isVideo: Bool
    let title: String
    let detail: String

    var url: URL { URL(fileURLWithPath: path) }

    init(id: Int64, path: String, isVideo: Bool, title: String, detail: String = "") {
        (self.id, self.path, self.isVideo, self.title, self.detail) = (id, path, isVideo, title, detail)
    }

    init(_ m: MediaItem) {
        let name = (m.relPath as NSString).lastPathComponent
        let parts = [Format.dimensions(m.width, m.height), Format.duration(m.duration), Format.bytes(m.size)].compactMap { $0 }
        self.init(id: m.id, path: m.absPath, isVideo: m.isVideo, title: Format.takenAt(m.takenAt) ?? name, detail: parts.joined(separator: " · "))
    }
}

/// What the viewer shows: a list to move through and where we are in it.
struct ViewerState: Equatable {
    var items: [ViewerItem]
    var index: Int
    /// The items are library photos that can go to Recently Deleted.
    var canDelete = false
    /// The window went full screen for the viewer (undo it on close).
    var fullScreen = false

    var current: ViewerItem? { items.indices.contains(index) ? items[index] : nil }
}

extension AppModel {
    /// Open the in-window viewer on `id` within `items` (in display order).
    func openViewer(_ items: [ViewerItem], at id: Int64, canDelete: Bool = false) {
        guard let i = items.firstIndex(where: { $0.id == id }) else { return }
        viewer = ViewerState(items: items, index: i, canDelete: canDelete)
    }

    func openViewer(_ items: [MediaItem], at id: Int64, canDelete: Bool = true) {
        openViewer(items.map(ViewerItem.init), at: id, canDelete: canDelete)
    }

    /// Move the photo on screen to Recently Deleted and show the next one
    /// (or the previous, at the end); back to the grid when none are left.
    func deleteInViewer() {
        guard var v = viewer, v.canDelete, operation == nil, let item = v.current else { return }
        deletePhotos([item.id])
        v.items.remove(at: v.index)
        if v.items.isEmpty {
            closeViewer()
        } else {
            v.index = min(v.index, v.items.count - 1)
            viewer = v
        }
    }

    func closeViewer() {
        if viewer?.fullScreen == true, let w = NSApp.keyWindow, w.styleMask.contains(.fullScreen) { w.toggleFullScreen(nil) }
        viewer = nil
    }
}

/// The photo viewer, shown in place of the section: fit or zoom (pinch,
/// ⌘+/⌘−, double-click), ←/→ to move through, full screen, and hand-off to
/// Preview or Finder, drag out to other apps, Delete (⌫). Esc goes back to the grid.
struct ViewerView: View {
    @Environment(AppModel.self) private var model
    let state: ViewerState
    /// 1 = fit to the window; more zooms in.
    @State private var zoom: Double = 1
    @State private var pinchBase: Double?
    @FocusState private var focused: Bool

    private var item: ViewerItem? { state.current }

    var body: some View {
        VStack(spacing: 0) {
            topBar
            ZStack {
                Color.black
                if let item {
                    if item.isVideo {
                        VideoView(url: item.url).id(item.id)
                    } else {
                        ZoomableImage(path: item.path, zoom: $zoom)
                            .id(item.id)
                            .gesture(
                                MagnifyGesture()
                                    .onChanged { v in
                                        let base = pinchBase ?? zoom
                                        pinchBase = base
                                        zoom = clamp(base * v.magnification)
                                    }
                                    .onEnded { _ in pinchBase = nil }
                            )
                            .onTapGesture(count: 2) { zoom = zoom > 1 ? 1 : 2.5 }
                            .fileDrag { [DragFile(path: item.path)] }
                    }
                }
                navButtons
            }
        }
        .focusable()
        .focusEffectDisabled()
        .focused($focused)
        .onAppear { focused = true; prefetchNeighbours() }
        .onChange(of: state.index) { zoom = 1; prefetchNeighbours() }
        .onKeyPress(.escape) { model.closeViewer(); return .handled }
        .onKeyPress(.leftArrow) { step(-1); return .handled }
        .onKeyPress(.rightArrow) { step(1); return .handled }
        .onKeyPress(keys: [.delete, .deleteForward]) { _ in
            guard state.canDelete else { return .ignored }
            model.deleteInViewer()
            return .handled
        }
        .onKeyPress(characters: ["+", "=", "-", "0", "f"], phases: .down) { press in
            switch press.characters {
            case "+", "=": zoomBy(1.25)
            case "-": zoomBy(0.8)
            case "0": zoom = 1
            case "f": toggleFullScreen()
            default: return .ignored
            }
            return .handled
        }
        .debugSize("viewer")
    }

    private var topBar: some View {
        HStack(spacing: 12) {
            Button { model.closeViewer() } label: { Label("Back", systemImage: "chevron.left") }
                .help("Back to the photos (Esc)")
            VStack(alignment: .leading, spacing: 1) {
                Text(item?.title ?? "").font(.headline).lineLimit(1)
                Text([item?.detail ?? "", state.items.count > 1 ? "\(state.index + 1) of \(state.items.count)" : ""]
                    .filter { !$0.isEmpty }.joined(separator: " · "))
                    .font(.caption).foregroundStyle(.secondary).lineLimit(1).monospacedDigit()
            }
            .layoutPriority(-1)
            Spacer()
            if item?.isVideo == false {
                Button { zoomBy(0.8) } label: { Image(systemName: "minus.magnifyingglass") }
                    .help("Smaller (−)")
                    .disabled(zoom <= 1)
                Slider(value: $zoom, in: 1...8).frame(width: 110)
                    .help("Size")
                Button { zoomBy(1.25) } label: { Image(systemName: "plus.magnifyingglass") }
                    .help("Bigger (+)")
                    .disabled(zoom >= 8)
                Button("Fit") { zoom = 1 }
                    .help("Fit the whole photo (0)")
                    .disabled(zoom == 1)
                Divider().frame(height: 18)
            }
            Button(action: toggleFullScreen) {
                Image(systemName: state.fullScreen ? "arrow.down.right.and.arrow.up.left" : "arrow.up.left.and.arrow.down.right")
            }
            .help(state.fullScreen ? "Leave full screen (F)" : "Full screen (F)")
            Button { if let item { openInApp(item) } } label: { Image(systemName: item?.isVideo == true ? "play.rectangle" : "eye") }
                .help(item?.isVideo == true ? "Open in QuickTime Player" : "Open in Preview")
            Button { if let item { NSWorkspace.shared.activateFileViewerSelecting([item.url]) } } label: { Image(systemName: "folder") }
                .help("Show in Finder")
            if state.canDelete {
                Divider().frame(height: 18)
                Button { model.deleteInViewer() } label: { Image(systemName: "trash") }
                    .help("Move to Recently Deleted (⌫)")
                    .disabled(model.operation != nil)
            }
        }
        .buttonStyle(.borderless)
        .padding(.horizontal, 12)
        .padding(.vertical, 8)
        .background(.bar)
        .overlay(alignment: .bottom) { Divider() }
    }

    /// Big, quiet arrows at the sides (hidden while zoomed in, where dragging scrolls).
    @ViewBuilder private var navButtons: some View {
        if zoom == 1, state.items.count > 1 {
            HStack {
                arrow("chevron.left", enabled: state.index > 0) { step(-1) }
                Spacer()
                arrow("chevron.right", enabled: state.index < state.items.count - 1) { step(1) }
            }
            .padding(.horizontal, 12)
        }
    }

    private func arrow(_ icon: String, enabled: Bool, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Image(systemName: icon)
                .font(.title2.weight(.semibold))
                .foregroundStyle(.white.opacity(0.85))
                .frame(width: 40, height: 40)
                .background(.black.opacity(0.35), in: Circle())
        }
        .buttonStyle(.plain)
        .opacity(enabled ? 1 : 0)
        .disabled(!enabled)
    }

    /// Decode the photos either side ahead of time, so ←/→ shows them at once.
    private func prefetchNeighbours() {
        let near = [state.index + 1, state.index - 1, state.index + 2]
            .filter(state.items.indices.contains).map { state.items[$0] }.filter { !$0.isVideo }
        ViewerImageCache.shared.prefetch(near.map(\.path))
    }

    private func clamp(_ z: Double) -> Double { min(8, max(1, z)) }
    private func zoomBy(_ f: Double) { withAnimation(.easeOut(duration: 0.15)) { zoom = clamp(zoom * f) } }

    private func step(_ d: Int) {
        guard var v = model.viewer else { return }
        let i = v.index + d
        guard v.items.indices.contains(i) else { return }
        v.index = i
        model.viewer = v
    }

    private func toggleFullScreen() {
        guard let w = NSApp.keyWindow, var v = model.viewer else { return }
        let isFull = w.styleMask.contains(.fullScreen)
        w.toggleFullScreen(nil)
        v.fullScreen = !isFull
        model.viewer = v
    }

    private func openInApp(_ item: ViewerItem) {
        let bundle = item.isVideo ? "com.apple.QuickTimePlayerX" : "com.apple.Preview"
        if let app = NSWorkspace.shared.urlForApplication(withBundleIdentifier: bundle) {
            NSWorkspace.shared.open([item.url], withApplicationAt: app, configuration: NSWorkspace.OpenConfiguration())
        } else {
            NSWorkspace.shared.open(item.url)
        }
    }
}

/// Decoded viewer images. Screen-sized versions are kept for recently seen
/// and neighbouring photos so moving back and forth is instant; the full
/// size is decoded only when zooming in. Bounded by decoded bytes.
@MainActor
final class ViewerImageCache {
    static let shared = ViewerImageCache()
    private let cache = NSCache<NSString, CGImage>()
    private var inFlight: [String: Task<CGImage?, Never>] = [:]

    init() { cache.totalCostLimit = 768 * 1024 * 1024 }

    /// Long edge for "fit" display: the screen's width in pixels, capped.
    static var screenPixels: Int {
        let s = NSScreen.main
        return min(Int((s?.frame.size.width ?? 1600) * (s?.backingScaleFactor ?? 2)), 3000)
    }

    /// `maxPixels` nil = full size.
    func image(_ path: String, maxPixels: Int?, priority: TaskPriority = .userInitiated) async -> CGImage? {
        let key = "\(path)#\(maxPixels ?? 0)"
        if let hit = cache.object(forKey: key as NSString) { return hit }
        if let running = inFlight[key] { return await running.value }
        let task = Task.detached(priority: priority) { Self.decode(path, maxPixels: maxPixels) }
        inFlight[key] = task
        let img = await task.value
        inFlight[key] = nil
        if let img { cache.setObject(img, forKey: key as NSString, cost: img.bytesPerRow * img.height) }
        return img
    }

    func cached(_ path: String, maxPixels: Int?) -> CGImage? {
        cache.object(forKey: "\(path)#\(maxPixels ?? 0)" as NSString)
    }

    /// Warm the fit-size image of photos the user is likely to open next.
    func prefetch(_ paths: [String]) {
        let px = Self.screenPixels
        for p in paths where cached(p, maxPixels: px) == nil {
            Task { _ = await image(p, maxPixels: px, priority: .utility) }
        }
    }

    /// Decoded with orientation applied; `maxPixels` nil = full size.
    nonisolated static func decode(_ path: String, maxPixels: Int?) -> CGImage? {
        guard let src = CGImageSourceCreateWithURL(URL(fileURLWithPath: path) as CFURL,
                                                   [kCGImageSourceShouldCache: false] as CFDictionary) else { return nil }
        var limit = maxPixels
        if limit == nil, let p = CGImageSourceCopyPropertiesAtIndex(src, 0, nil) as? [CFString: Any] {
            let w = p[kCGImagePropertyPixelWidth] as? Int ?? 0
            let h = p[kCGImagePropertyPixelHeight] as? Int ?? 0
            limit = max(w, h)
        }
        let opts: [CFString: Any] = [
            kCGImageSourceCreateThumbnailFromImageAlways: true,
            kCGImageSourceThumbnailMaxPixelSize: max(1, limit ?? 3000),
            kCGImageSourceCreateThumbnailWithTransform: true,
            kCGImageSourceShouldCacheImmediately: true,
        ]
        return CGImageSourceCreateThumbnailAtIndex(src, 0, opts as CFDictionary)
    }
}

/// A photo fitted to the space at `zoom` 1, larger (and scrollable) above it.
/// Shows a screen-sized version; the full photo is decoded once you zoom in.
private struct ZoomableImage: View {
    let path: String
    @Binding var zoom: Double
    @State private var image: CGImage?
    @State private var failed = false

    init(path: String, zoom: Binding<Double>) {
        self.path = path
        _zoom = zoom
        // Already decoded (seen before or prefetched): show it on the first frame.
        _image = State(initialValue: MainActor.assumeIsolated {
            ViewerImageCache.shared.cached(path, maxPixels: ViewerImageCache.screenPixels)
        })
    }

    var body: some View {
        GeometryReader { g in
            if let image {
                let (iw, ih) = (Double(image.width), Double(image.height))
                let fit = min(g.size.width / iw, g.size.height / ih)
                let size = CGSize(width: iw * fit * zoom, height: ih * fit * zoom)
                ScrollView([.horizontal, .vertical], showsIndicators: zoom > 1) {
                    Image(decorative: image, scale: 1)
                        .resizable()
                        .interpolation(.high)
                        .frame(width: size.width, height: size.height)
                        .frame(minWidth: g.size.width, minHeight: g.size.height)
                }
                .scrollDisabled(zoom == 1)
                .defaultScrollAnchor(.center)
            } else if failed {
                ContentUnavailableView("Can't show this photo", systemImage: "exclamationmark.triangle",
                                       description: Text("Try Open in Preview."))
                    .foregroundStyle(.white)
            } else {
                ProgressView().controlSize(.large).frame(maxWidth: .infinity, maxHeight: .infinity)
            }
        }
        .task(id: path) {
            guard image == nil else { return }
            if let quick = await ViewerImageCache.shared.image(path, maxPixels: ViewerImageCache.screenPixels) {
                image = quick
            } else {
                failed = true
            }
        }
        .task(id: zoom > 1) {
            guard zoom > 1, let current = image else { return }
            if let full = await ViewerImageCache.shared.image(path, maxPixels: nil), full.width > current.width { image = full }
        }
    }
}

/// AppKit's player view (the one QuickTime uses). SwiftUI's `VideoPlayer`
/// aborts in `_AVKit_SwiftUI` metadata setup in this SwiftPM-built app.
private struct VideoView: NSViewRepresentable {
    let url: URL

    func makeNSView(context: Context) -> AVPlayerView {
        let v = AVPlayerView()
        v.controlsStyle = .floating
        v.showsFullScreenToggleButton = false
        let p = AVPlayer(url: url)
        v.player = p
        p.play()
        return v
    }

    func updateNSView(_ v: AVPlayerView, context: Context) {}

    static func dismantleNSView(_ v: AVPlayerView, coordinator: ()) {
        v.player?.pause()
        v.player = nil
    }
}

extension ViewerItem {
    init(_ c: CleanupItem) {
        let parts = [Format.dimensions(c.width, c.height), Format.bytes(c.size), c.reason].compactMap { $0 }
        self.init(id: c.id, path: c.absPath, isVideo: c.kind == "video",
                  title: Format.takenAt(c.takenAt) ?? (c.relPath as NSString).lastPathComponent, detail: parts.joined(separator: " · "))
    }

    init(_ m: DuplicateMember) {
        let parts = [Format.dimensions(m.width, m.height), Format.bytes(m.size), m.camera].compactMap { $0 }
        self.init(id: m.id, path: m.absPath, isVideo: m.kind == "video",
                  title: Format.takenAt(m.takenAt) ?? (m.relPath as NSString).lastPathComponent, detail: parts.joined(separator: " · "))
    }

    init(_ e: CardEntry) {
        self.init(id: Int64(e.id), path: e.absPath, isVideo: e.isVideo,
                  title: Format.takenAt(e.takenAt) ?? e.name, detail: [e.name, Format.bytes(e.size)].joined(separator: " · "))
    }
}
