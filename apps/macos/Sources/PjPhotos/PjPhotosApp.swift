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
    }

    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool { true }
}
