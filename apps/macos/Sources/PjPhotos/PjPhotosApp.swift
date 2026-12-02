import AppKit
import SwiftUI

@main
struct PjPhotosApp: App {
    @NSApplicationDelegateAdaptor(AppDelegate.self) private var appDelegate
    @State private var model = AppModel()

    var body: some Scene {
        WindowGroup("PJ Photos") {
            ContentView()
                .environment(model)
                .frame(minWidth: 860, minHeight: 560)
                .task { await model.start() }
        }
        .defaultSize(width: 1280, height: 820)
        .windowResizability(.contentMinSize)
        .commands {
            CommandMenu("Library") {
                Button("Scan Library") { model.startScan() }
                    .keyboardShortcut("r", modifiers: [.command, .shift])
                    .disabled(model.operation != nil)
                Button("Retry Failed Files") { model.startScan(retryErrors: true) }
                    .disabled(model.operation != nil)
                Button("Re-check Photo Quality") { model.analyzeQuality() }
                    .disabled(model.operation != nil)
                Divider()
                Button("Stop") { model.cancel() }
                    .keyboardShortcut(".", modifiers: .command)
                    .disabled(model.operation == nil)
            }
        }
    }
}

/// When launched as a bare SwiftPM executable (not a .app), make sure we
/// still behave like a regular foreground app with a Dock icon.
final class AppDelegate: NSObject, NSApplicationDelegate {
    func applicationDidFinishLaunching(_ notification: Notification) {
        NSApp.setActivationPolicy(.regular)
        NSApp.activate()
        // Development aid: `-debugLayout YES` logs window geometry, to catch
        // views that force the window to grow.
        if UserDefaults.standard.bool(forKey: "debugLayout") {
            Timer.scheduledTimer(withTimeInterval: 2, repeats: true) { _ in
                MainActor.assumeIsolated {
                    for w in NSApp.windows where w.isVisible {
                        let min = w.contentMinSize
                        FileHandle.standardError.write(Data("layout window=\(Int(w.frame.width))x\(Int(w.frame.height)) contentMin=\(Int(min.width))x\(Int(min.height)) contentLayout=\(Int(w.contentLayoutRect.height)) contentView=\(Int(w.contentView?.frame.height ?? 0)) screen=\(Int(w.screen?.visibleFrame.width ?? 0))x\(Int(w.screen?.visibleFrame.height ?? 0))\n".utf8))
                    }
                }
            }
        }
    }

    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool { true }
}
