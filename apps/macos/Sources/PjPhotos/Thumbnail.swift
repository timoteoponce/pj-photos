import AppKit
import SwiftUI

import ImageIO

/// Decoded thumbnails, keyed by file path and size. Decoding (and
/// downscaling, for small grid cells) happens off the main thread; the cache
/// is bounded by decoded bytes, so scrolling a 25k-photo grid stays light.
@MainActor
final class ThumbnailCache {
    static let shared = ThumbnailCache()
    private let cache = NSCache<NSString, NSImage>()

    private var decodedCount = 0

    init() { cache.totalCostLimit = 400 * 1024 * 1024 }

    /// `maxPixels`: decode at most this many pixels on the long edge (nil = full thumbnail).
    func image(for path: String, maxPixels: Int? = nil) async -> NSImage? {
        let key = "\(path)#\(maxPixels ?? 0)" as NSString
        if let hit = cache.object(forKey: key) { return hit }
        let decoded: CGImage? = await Task.detached(priority: .utility) {
            guard let src = CGImageSourceCreateWithURL(URL(fileURLWithPath: path) as CFURL, nil) else { return nil }
            if let maxPixels {
                let opts: [CFString: Any] = [
                    kCGImageSourceCreateThumbnailFromImageAlways: true,
                    kCGImageSourceThumbnailMaxPixelSize: maxPixels,
                    kCGImageSourceCreateThumbnailWithTransform: true,
                    kCGImageSourceShouldCacheImmediately: true,
                ]
                return CGImageSourceCreateThumbnailAtIndex(src, 0, opts as CFDictionary)
            }
            return CGImageSourceCreateImageAtIndex(src, 0, [kCGImageSourceShouldCacheImmediately: true] as CFDictionary)
        }.value
        guard let decoded else { return nil }
        let image = NSImage(cgImage: decoded, size: NSSize(width: decoded.width, height: decoded.height))
        cache.setObject(image, forKey: key, cost: decoded.width * decoded.height * 4)
        if UserDefaults.standard.bool(forKey: "debugLayout") {
            decodedCount += 1
            if decodedCount % 25 == 1 { FileHandle.standardError.write(Data("thumbs decoded: \(decodedCount) (last \(decoded.width)x\(decoded.height))\n".utf8)) }
        }
        return image
    }
}

struct Thumbnail: View {
    let path: String?
    var contentMode: ContentMode = .fit
    /// Decode at most this many pixels on the long edge (grid cells).
    var maxPixels: Int?
    /// Shown when there is no thumbnail.
    var placeholder = "photo"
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
                    Image(systemName: placeholder).font(.title).foregroundStyle(.tertiary)
                }
            }
            .clipped()
        .task(id: "\(path ?? "")#\(maxPixels ?? 0)") {
            image = nil
            if let path { image = await ThumbnailCache.shared.image(for: path, maxPixels: maxPixels) }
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
