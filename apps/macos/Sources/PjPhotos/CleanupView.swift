import AppKit
import PjPhotosCore
import QuickLook
import SwiftUI

/// Photos the quality rules suggest removing: blurry shots, QR codes,
/// screenshots, ads/flyers/memes, accidental frames, tiny images.
/// Click to select, double-click (or ␣ via Quick Look) to inspect.
struct CleanupView: View {
    @Environment(AppModel.self) private var model
    @State private var filter: CleanupKind?
    @State private var selection: Set<Int64> = []
    @State private var quickLook: URL?
    @State private var confirmMove = false

    private var visible: [CleanupItem] {
        model.cleanupItems.filter { filter == nil || $0.category == filter }
    }
    /// Only what's on screen is ever acted on.
    private var selectedVisible: [CleanupItem] { visible.filter { selection.contains($0.id) } }
    private var allSelected: Bool { !visible.isEmpty && visible.allSatisfy { selection.contains($0.id) } }
    private var selectedBytes: Int64 { selectedVisible.reduce(0) { $0 + $1.size } }

    var body: some View {
        VStack(spacing: 0) {
            header
            if visible.isEmpty {
                emptyState
            } else {
                grid
            }
            footer
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .navigationTitle("Cleanup")
        .toolbar {
            ToolbarItemGroup {
                Button { Task { await model.loadCleanup() } } label: { Label("Refresh", systemImage: "arrow.clockwise") }
                Button {
                    if allSelected { selection.removeAll() } else { selection.formUnion(visible.map(\.id)) }
                } label: {
                    Label(allSelected ? "Select None" : "Select All", systemImage: allSelected ? "circle" : "checkmark.circle")
                }
                .keyboardShortcut("a", modifiers: .command)
                .help(filter == nil ? "Select every suggestion (⌘A)" : "Select everything in this category (⌘A)")
                .disabled(visible.isEmpty)
                Button { confirmMove = true } label: { Label("Move to Cleanup…", systemImage: "tray.and.arrow.down") }
                    .help("Move the selected photos to the _cleanup folder (⌘⌫). Undo from History.")
                    .disabled(selectedVisible.isEmpty || model.operation != nil)
            }
        }
        .quickLookPreview($quickLook, in: visible.map { URL(fileURLWithPath: $0.absPath) })
        .onChange(of: filter) { selection = [] }
        .onChange(of: model.cleanupItems.map(\.id)) { _, ids in selection.formIntersection(ids) }
        .confirmationDialog("Move \(selectedVisible.count) photos to cleanup?", isPresented: $confirmMove) {
            Button("Move to _cleanup") { move() }
        } message: {
            Text("\(Format.bytes(selectedBytes)) will move to the _cleanup folder in your library. Nothing is deleted, and the whole run can be undone from History.")
        }
    }

    // MARK: pieces

    private var header: some View {
        VStack(alignment: .leading, spacing: 8) {
            ScrollView(.horizontal, showsIndicators: false) {
                HStack(spacing: 6) {
                    chip(nil, label: "All", icon: "square.grid.2x2", count: model.cleanupItems.count)
                    ForEach(CleanupKind.allCases, id: \.self) { kind in
                        let n = model.cleanupItems.filter { $0.category == kind }.count
                        if n > 0 { chip(kind, label: kind.label, icon: kind.icon, count: n) }
                    }
                }
            }
            Text(filter?.explanation ?? "Suggestions only: review them, keep what matters, move the rest. Moved photos go to _cleanup in your library and can be put back.")
                .font(.callout)
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 12)
        .background(.bar)
        .overlay(alignment: .bottom) { Divider() }
    }

    private func chip(_ kind: CleanupKind?, label: String, icon: String, count: Int) -> some View {
        let on = filter == kind
        return Button { filter = kind } label: {
            Label("\(label)  \(count)", systemImage: icon)
                .padding(.horizontal, 10)
                .padding(.vertical, 5)
                .background(on ? Color.accentColor : Color.secondary.opacity(0.12), in: Capsule())
                .foregroundStyle(on ? Color.white : Color.primary)
        }
        .buttonStyle(.plain)
    }

    private var grid: some View {
        ScrollView {
            LazyVGrid(columns: [GridItem(.adaptive(minimum: 170, maximum: 240), spacing: 12)], spacing: 12) {
                ForEach(visible, id: \.id) { item in
                    CleanupCard(item: item, selected: selection.contains(item.id), showCategory: filter == nil)
                        .onTapGesture(count: 2) { quickLook = URL(fileURLWithPath: item.absPath) }
                        .onTapGesture { toggle(item.id) }
                        .contextMenu {
                            Button("Quick Look") { quickLook = URL(fileURLWithPath: item.absPath) }
                            Button("Show in Finder") {
                                NSWorkspace.shared.activateFileViewerSelecting([URL(fileURLWithPath: item.absPath)])
                            }
                            Divider()
                            Button("Keep (Not Junk)") { model.keepPhotos([item.id]) }
                        }
                }
            }
            .padding(16)
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    private var emptyState: some View {
        ContentUnavailableView {
            Label(model.cleanupItems.isEmpty ? "Nothing to clean up" : "Nothing in this category", systemImage: "sparkles")
        } description: {
            Text(model.status.map { $0.pending > 0 ? "\(Format.number($0.pending)) files are still waiting to be indexed. Scan to check them too." : "No blurry photos, screenshots, QR codes or ads found among the indexed photos." } ?? "")
        }
        .frame(maxHeight: .infinity)
    }

    private var footer: some View {
        HStack(spacing: 10) {
            Button("Select All") { selection.formUnion(visible.map(\.id)) }
                .disabled(visible.isEmpty)
            Button("Select None") { selection.removeAll() }
                .disabled(selection.isEmpty)
            Spacer(minLength: 8)
            Text(selectedVisible.isEmpty ? "Click photos to select them" : "\(selectedVisible.count) selected · \(Format.bytes(selectedBytes))")
                .foregroundStyle(.secondary)
                .lineLimit(1)
                .layoutPriority(-1)
            Button("Keep") { model.keepPhotos(selectedVisible.map(\.id)); selection.removeAll() }
                .help("These aren't junk: never suggest them again.")
                .disabled(selectedVisible.isEmpty)
            Button { confirmMove = true } label: { Text("Move to Cleanup…").frame(minWidth: 120) }
                .buttonStyle(.borderedProminent)
                .keyboardShortcut(.delete, modifiers: .command)
                .disabled(selectedVisible.isEmpty || model.operation != nil)
        }
        .padding(12)
        .background(.bar)
        .overlay(alignment: .top) { Divider() }
    }

    // MARK: actions

    private func toggle(_ id: Int64) {
        if selection.contains(id) { selection.remove(id) } else { selection.insert(id) }
    }

    private func move() {
        let ids = selectedVisible.map(\.id)
        selection.subtract(ids)
        model.moveToCleanup(ids)
    }
}

struct CleanupCard: View {
    let item: CleanupItem
    let selected: Bool
    let showCategory: Bool

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            Thumbnail(path: item.thumbPath, contentMode: .fill)
                .frame(height: 150)
                .frame(maxWidth: .infinity)
                .clipShape(RoundedRectangle(cornerRadius: 8))
                .overlay(alignment: .topLeading) {
                    if showCategory {
                        Image(systemName: item.category.icon)
                            .font(.caption.weight(.semibold))
                            .padding(5)
                            .background(.ultraThinMaterial, in: Circle())
                            .padding(6)
                            .help(item.category.label)
                    }
                }
                .overlay(alignment: .topTrailing) {
                    Image(systemName: selected ? "checkmark.circle.fill" : "circle")
                        .font(.title3)
                        .symbolRenderingMode(.palette)
                        .foregroundStyle(.white, selected ? Color.accentColor : Color.black.opacity(0.35))
                        .padding(6)
                }
            Text((item.relPath as NSString).lastPathComponent)
                .font(.caption.weight(.medium))
                .lineLimit(1)
                .truncationMode(.middle)
            Text(item.reason)
                .font(.caption2)
                .foregroundStyle(.secondary)
                .lineLimit(2, reservesSpace: true)
        }
        .padding(8)
        .background(RoundedRectangle(cornerRadius: 10).fill(selected ? Color.accentColor.opacity(0.12) : Color.clear))
        .overlay(
            RoundedRectangle(cornerRadius: 10)
                .stroke(selected ? Color.accentColor : Color.secondary.opacity(0.2), lineWidth: selected ? 2 : 1)
        )
        .contentShape(Rectangle())
        .help("\((item.relPath as NSString).deletingLastPathComponent)\n\(item.reason)")
    }
}

extension CleanupItem: Identifiable {}
