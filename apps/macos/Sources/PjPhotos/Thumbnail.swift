import AppKit
import SwiftUI

/// Decoded thumbnails, keyed by file path. Files are read off the main thread;
/// only the (cheap) NSImage creation happens on the main actor.
@MainActor
final class ThumbnailCache {
    static let shared = ThumbnailCache()
    private let cache = NSCache<NSString, NSImage>()

    init() { cache.countLimit = 2_000 }

    func image(for path: String) async -> NSImage? {
        if let hit = cache.object(forKey: path as NSString) { return hit }
        let data = await Task.detached(priority: .utility) {
            try? Data(contentsOf: URL(fileURLWithPath: path), options: .mappedIfSafe)
        }.value
        guard let data, let image = NSImage(data: data) else { return nil }
        cache.setObject(image, forKey: path as NSString)
        return image
    }
}

struct Thumbnail: View {
    let path: String?
    var contentMode: ContentMode = .fit
    @State private var image: NSImage?

    var body: some View {
        // The placeholder rectangle decides the size (whatever the parent
        // proposes); the image is an overlay so a wide photo in .fill mode
        // can never push the layout wider.
        Rectangle()
            .fill(.quaternary.opacity(0.6))
            .overlay {
                if let image {
                    Image(nsImage: image)
                        .resizable()
                        .aspectRatio(contentMode: contentMode)
                } else if path == nil {
                    Image(systemName: "photo").font(.title).foregroundStyle(.tertiary)
                }
            }
            .clipped()
        .task(id: path) {
            image = nil
            if let path { image = await ThumbnailCache.shared.image(for: path) }
        }
    }
}

extension View {
    /// With `-debugLayout YES`, log this view's laid-out size (development aid).
    func debugSize(_ name: String) -> some View {
        background {
            if UserDefaults.standard.bool(forKey: "debugLayout") {
                GeometryReader { g in
                    let f = g.frame(in: .global)
                    let line = "size \(name)=\(Int(f.width))x\(Int(f.height)) at y=\(Int(f.minY))..\(Int(f.maxY))\n"
                    Color.clear
                        .onAppear { FileHandle.standardError.write(Data(line.utf8)) }
                        .onChange(of: line) { _, l in FileHandle.standardError.write(Data(l.utf8)) }
                }
            }
        }
    }
}
