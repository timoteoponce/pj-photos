import SwiftUI

struct ContentView: View {
    @Environment(AppModel.self) private var model
    // `-startSection duplicates` on the command line opens a section directly
    // (argument-domain default: handy for development, never persisted).
    @State private var selection: SidebarItem? =
        UserDefaults.standard.string(forKey: "startSection").flatMap { s in
            SidebarItem.allCases.first { $0.rawValue.lowercased().hasPrefix(s.lowercased()) }
        } ?? .photos

    var body: some View {
        @Bindable var model = model
        NavigationSplitView {
            List(SidebarItem.allCases, selection: $selection) { item in
                Label(item.rawValue, systemImage: item.icon)
                    .badge(badge(for: item))
                    .tag(item)
            }
            .navigationSplitViewColumnWidth(min: 180, ideal: 200)
        } detail: {
            VStack(spacing: 0) {
                Group {
                    switch selection ?? .photos {
                    case .photos: PhotosView()
                    case .importCard: ImportView()
                    case .library: LibraryView()
                    case .duplicates: DuplicatesView()
                    case .cleanup: CleanupView()
                    case .deleted: RecentlyDeletedView()
                    case .history: HistoryView()
                    }
                }
                // Sections are scroll views and grids whose "ideal" size is all of
                // their content. Give the column its own modest ideal so it
                // always takes the window's space instead of growing past it.
                .frame(minWidth: 400, idealWidth: 900, maxWidth: .infinity,
                       minHeight: 300, idealHeight: 560, maxHeight: .infinity)
                .debugSize("detail-\((selection ?? .photos).rawValue)")
                // Progress / notice bar sits below the section, not over it,
                // so it never hides a section's own bottom buttons.
                if let op = model.operation {
                    OperationBar(operation: op) { model.cancel() }
                        .debugSize("operation-bar")
                } else if let notice = model.notice {
                    NoticeBar(text: notice) { model.notice = nil }
                        .debugSize("notice-bar")
                }
            }
            .animation(.default, value: model.operation)
        }
        .onChange(of: model.cardArrivals) { selection = .importCard }
        .alert(
            "Something went wrong",
            isPresented: Binding(get: { model.errorMessage != nil }, set: { if !$0 { model.errorMessage = nil } })
        ) {
            Button("OK", role: .cancel) {}
        } message: {
            Text(model.errorMessage ?? "")
        }
    }

    private func badge(for item: SidebarItem) -> Int {
        switch item {
        case .duplicates: model.groups.count
        case .cleanup: model.cleanupItems.count
        case .deleted: model.deletedItems.count
        case .importCard:
            model.cardContents.map { c in c.files.filter { $0.status == .new }.count } ?? model.cards.count
        default: 0
        }
    }
}

struct OperationBar: View {
    let operation: OperationProgress
    let cancel: () -> Void

    var body: some View {
        HStack(spacing: 12) {
            VStack(alignment: .leading, spacing: 4) {
                HStack {
                    Text(operation.title).font(.headline)
                    Text("· \(operation.phase)").foregroundStyle(.secondary)
                    Spacer()
                    if let total = operation.total {
                        Text("\(operation.done.formatted()) of \(total.formatted())")
                            .monospacedDigit()
                            .foregroundStyle(.secondary)
                    } else if operation.done > 0 {
                        Text("\(operation.done.formatted()) files").monospacedDigit().foregroundStyle(.secondary)
                    }
                }
                if let f = operation.fraction {
                    ProgressView(value: f)
                } else {
                    ProgressView().progressViewStyle(.linear)
                }
                if let msg = operation.lastMessage {
                    Text(msg).font(.caption).foregroundStyle(.secondary).lineLimit(1)
                }
            }
            Button(operation.cancelling ? "Stopping…" : "Stop", action: cancel)
                .disabled(operation.cancelling)
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 10)
        .background(.bar)
        .overlay(alignment: .top) { Divider() }
    }
}

struct NoticeBar: View {
    let text: String
    let dismiss: () -> Void

    var body: some View {
        HStack {
            Image(systemName: "checkmark.circle.fill").foregroundStyle(.green)
            Text(text).lineLimit(2)
            Spacer()
            Button(action: dismiss) { Image(systemName: "xmark") }.buttonStyle(.borderless)
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 8)
        .background(.bar)
        .overlay(alignment: .top) { Divider() }
    }
}
