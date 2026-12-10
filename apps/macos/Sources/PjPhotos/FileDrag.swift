import AppKit
import ImageIO
import SwiftUI

/// A file to drag out of the app, with an optional small image to show
/// under the pointer (a thumbnail file, or the photo itself).
struct DragFile {
    let path: String
    var preview: String?
}

extension View {
    /// Drag these files out to Finder, Mail, Messages or any other app.
    /// Several files drag as one pile. Other apps always get a copy: the
    /// library's own files are never moved.
    func fileDrag(_ files: @escaping @MainActor () -> [DragFile]) -> some View {
        modifier(FileDragModifier(files: files))
    }
}

private struct FileDragModifier: ViewModifier {
    let files: @MainActor () -> [DragFile]
    /// Resets by itself when the gesture ends, so each drag starts one session.
    @GestureState private var started = false

    func body(content: Content) -> some View {
        content.simultaneousGesture(
            DragGesture(minimumDistance: 6)
                .updating($started) { _, started, _ in
                    guard !started else { return }
                    started = true
                    MainActor.assumeIsolated { FileDrag.begin(files()) }
                }
        )
    }
}

/// SwiftUI's own drag carries one item on macOS 14, so the drag is handed
/// to AppKit, which takes any number of files.
@MainActor
enum FileDrag {
    private static let source = Source()

    static func begin(_ files: [DragFile]) {
        guard !files.isEmpty,
              let event = NSApp.currentEvent,
              let view = event.window?.contentView
        else { return }
        let point = view.convert(event.locationInWindow, from: nil)
        let side: CGFloat = 96
        // A small fanned pile: the first few show, the rest ride along.
        let items = files.enumerated().map { i, file -> NSDraggingItem in
            let url = URL(fileURLWithPath: file.path)
            let item = NSDraggingItem(pasteboardWriter: url as NSURL)
            let shown = i < 4
            let image = shown ? previewImage(file, side: side) : nil
            let offset = CGFloat(min(i, 3)) * 6
            item.setDraggingFrame(
                NSRect(x: point.x - side / 2 + offset, y: point.y - side / 2 - offset, width: side, height: side),
                contents: image
            )
            return item
        }
        view.beginDraggingSession(with: items, event: event, source: source)
    }

    private static func previewImage(_ file: DragFile, side: CGFloat) -> NSImage {
        for path in [file.preview, file.path].compactMap({ $0 }) {
            guard let src = CGImageSourceCreateWithURL(URL(fileURLWithPath: path) as CFURL, nil) else { continue }
            let opts: [CFString: Any] = [
                kCGImageSourceCreateThumbnailFromImageIfAbsent: true,
                kCGImageSourceThumbnailMaxPixelSize: Int(side * 2),
                kCGImageSourceCreateThumbnailWithTransform: true,
            ]
            if let cg = CGImageSourceCreateThumbnailAtIndex(src, 0, opts as CFDictionary) {
                let scale = side / CGFloat(max(cg.width, cg.height))
                return NSImage(cgImage: cg, size: NSSize(width: CGFloat(cg.width) * scale, height: CGFloat(cg.height) * scale))
            }
        }
        let icon = NSWorkspace.shared.icon(forFile: file.path)
        icon.size = NSSize(width: side, height: side)
        return icon
    }

    private final class Source: NSObject, NSDraggingSource {
        func draggingSession(_ session: NSDraggingSession, sourceOperationMaskFor context: NSDraggingContext) -> NSDragOperation {
            // Copy only: never let Finder move a file out of the library.
            context == .outsideApplication ? .copy : []
        }
    }
}
