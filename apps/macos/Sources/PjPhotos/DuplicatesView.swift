import AppKit
import PjPhotosCore
import SwiftUI

enum KindFilter: String, CaseIterable, Identifiable {
    case all = "All"
    case exact = "Exact"
    case rawJpeg = "RAW+JPEG"
    case reshare = "Re-shares"
    case burst = "Bursts"
    var id: String { rawValue }

    func matches(_ k: DuplicateKind) -> Bool {
        switch self {
        case .all: true
        case .exact: k == .exact
        case .rawJpeg: k == .rawJpeg
        case .reshare: k == .reshare
        case .burst: k == .burst
        }
    }
}

/// The user's pick for one group. Defaults to the suggestion.
struct GroupChoice: Equatable {
    var keeper: Int64
    var remove: Set<Int64>

    init(suggested g: DuplicateGroup) {
        keeper = g.suggestedKeeper
        remove = Set(g.members.map(\.id).filter { $0 != g.suggestedKeeper })
    }

    func decision(for g: DuplicateGroup) -> MergeDecision {
        MergeDecision(groupKey: g.key, keeperId: keeper, removeIds: Array(remove))
    }
}

struct DuplicatesView: View {
    @Environment(AppModel.self) private var model
    @State private var filter: KindFilter = .all
    @State private var selectedKey: String?
    @State private var choices: [String: GroupChoice] = [:]
    @State private var confirmSafeMerge = false

    private var visible: [DuplicateGroup] { model.groups.filter { filter.matches($0.kind) } }
    private var safeGroups: [DuplicateGroup] { model.groups.filter(\.autoApplicable) }
    private var selected: DuplicateGroup? {
        visible.first { $0.key == selectedKey } ?? visible.first
    }

    var body: some View {
        HSplitView {
            groupList
                .frame(minWidth: 230, idealWidth: 320, maxWidth: 440)
            Group {
                if let g = selected {
                    GroupDetail(group: g, choice: choiceBinding(for: g), onMerge: { merge(g) }, onIgnore: { ignore(g) })
                } else {
                    emptyState
                }
            }
            .frame(minWidth: 380, maxWidth: .infinity, maxHeight: .infinity)
        }
        .navigationTitle("Duplicates")
        .toolbar {
            ToolbarItem(placement: .principal) {
                Picker("Kind", selection: $filter) {
                    ForEach(KindFilter.allCases) { Text($0.rawValue).tag($0) }
                }
                .pickerStyle(.segmented)
                .fixedSize()
            }
            ToolbarItemGroup {
                Button { Task { await model.loadGroups() } } label: { Label("Refresh", systemImage: "arrow.clockwise") }
                Button { if let g = selected { merge(g) } } label: { Label("Merge", systemImage: "arrow.triangle.merge") }
                    .help("Merge this group: keep the chosen copy and set the extra copies aside (⌘↩).")
                    .disabled(selected.map { choiceBinding(for: $0).wrappedValue.remove.isEmpty } ?? true || model.operation != nil)
                Button { confirmSafeMerge = true } label: { Label("Merge All Safe…", systemImage: "wand.and.stars") }
                    .disabled(safeGroups.isEmpty || model.operation != nil)
                    .help("Merge every exact copy, RAW+JPEG pair and re-share using the suggested choice. Bursts are left for review.")
            }
        }
        .confirmationDialog("Merge all safe duplicates?", isPresented: $confirmSafeMerge) {
            Button("Set Aside \(safeExtraFiles) Extra Copies") { mergeAllSafe() }
        } message: {
            Text("\(safeGroups.count) groups (exact copies, RAW+JPEG pairs and re-shares) will use the suggested copy to keep. \(Format.bytes(safeExtraBytes)) of extra copies are set aside. Nothing is deleted, and you can undo the whole merge from History.")
        }
    }

    private var groupList: some View {
        List(selection: Binding(get: { selected?.key }, set: { selectedKey = $0 })) {
            ForEach(visible, id: \.key) { g in
                GroupRow(group: g).tag(g.key)
            }
        }
        .overlay {
            if model.loadingGroups && model.groups.isEmpty { ProgressView("Looking for duplicates…") }
        }
    }

    private var emptyState: some View {
        ContentUnavailableView {
            Label(model.groups.isEmpty ? "No duplicates found" : "Nothing in this filter", systemImage: "checkmark.seal")
        } description: {
            Text(model.status.map { $0.pending > 0 ? "\(Format.number($0.pending)) files are still waiting to be indexed — scan to find more." : "Your indexed library has no duplicates left to review." } ?? "")
        }
    }

    private var safeExtraFiles: Int { safeGroups.reduce(0) { $0 + $1.members.count - 1 } }
    private var safeExtraBytes: Int64 { safeGroups.reduce(0) { $0 + $1.extraBytes } }

    private func choiceBinding(for g: DuplicateGroup) -> Binding<GroupChoice> {
        Binding(
            get: { choices[g.key] ?? GroupChoice(suggested: g) },
            set: { choices[g.key] = $0 }
        )
    }

    private func merge(_ g: DuplicateGroup) {
        let choice = choices[g.key] ?? GroupChoice(suggested: g)
        guard !choice.remove.isEmpty else { return }
        advance(past: g)
        model.merge([choice.decision(for: g)], title: "Merging \(g.kind.label.lowercased())")
    }

    private func ignore(_ g: DuplicateGroup) {
        advance(past: g)
        model.ignore(g)
    }

    private func mergeAllSafe() {
        let decisions = safeGroups.map { (choices[$0.key] ?? GroupChoice(suggested: $0)).decision(for: $0) }
            .filter { !$0.removeIds.isEmpty }
        model.merge(decisions, title: "Merging \(decisions.count) groups")
    }

    /// Select the next group so review flows without reaching for the mouse.
    private func advance(past g: DuplicateGroup) {
        let list = visible
        if let i = list.firstIndex(where: { $0.key == g.key }) {
            selectedKey = list.indices.contains(i + 1) ? list[i + 1].key : (i > 0 ? list[i - 1].key : nil)
        }
    }
}

struct GroupRow: View {
    let group: DuplicateGroup

    var body: some View {
        HStack(spacing: 10) {
            ZStack {
                ForEach(Array(group.members.prefix(3).enumerated().reversed()), id: \.offset) { i, m in
                    Thumbnail(path: m.thumbPath, contentMode: .fill)
                        .frame(width: 46, height: 46)
                        .clipShape(RoundedRectangle(cornerRadius: 6))
                        .overlay(RoundedRectangle(cornerRadius: 6).stroke(.background, lineWidth: 1.5))
                        .offset(x: CGFloat(i) * 5, y: CGFloat(-i) * 3)
                }
            }
            .frame(width: 60, height: 54, alignment: .leading)
            VStack(alignment: .leading, spacing: 2) {
                Label(group.kind.label, systemImage: group.kind.icon).font(.headline)
                Text(group.members.first?.relPath ?? "").font(.caption).foregroundStyle(.secondary).lineLimit(1).truncationMode(.middle)
                Text("\(group.members.count) files · \(Format.bytes(group.extraBytes)) extra")
                    .font(.caption2).foregroundStyle(.tertiary)
            }
        }
        .padding(.vertical, 3)
    }
}

struct GroupDetail: View {
    let group: DuplicateGroup
    @Binding var choice: GroupChoice
    let onMerge: () -> Void
    let onIgnore: () -> Void
    @Environment(AppModel.self) private var model

    var body: some View {
        VStack(spacing: 0) {
            header
            ScrollView {
                LazyVGrid(columns: [GridItem(.adaptive(minimum: 220, maximum: 420), spacing: 16)], spacing: 16) {
                    ForEach(group.members, id: \.id) { m in
                        MemberCard(
                            member: m,
                            isKeeper: choice.keeper == m.id,
                            isRemoved: choice.remove.contains(m.id),
                            isSuggested: group.suggestedKeeper == m.id,
                            keep: { setKeeper(m.id) },
                            toggleRemove: { toggle(m.id) },
                            preview: { model.openViewer(group.members.map(ViewerItem.init), at: m.id) }
                        )
                    }
                }
                .padding(16)
            }
            footer
        }
    }

    private var header: some View {
        HStack(spacing: 10) {
            Image(systemName: group.kind.icon).font(.title2).foregroundStyle(.tint)
            VStack(alignment: .leading, spacing: 2) {
                Text(group.kind.label).font(.title3.weight(.semibold))
                Text(group.reason).foregroundStyle(.secondary)
            }
            Spacer()
            if group.kind == .burst {
                Label("Different shots — choose what to keep", systemImage: "eye")
                    .font(.callout).foregroundStyle(.orange)
            }
        }
        .padding(16)
        .background(.bar)
        .overlay(alignment: .bottom) { Divider() }
    }

    private var footer: some View {
        HStack {
            Button("Not Duplicates", action: onIgnore)
                .help("Hide this group; it won't be suggested again.")
            Spacer()
            Text(choice.remove.isEmpty ? "Nothing selected to move" : "\(choice.remove.count) extra cop\(choice.remove.count == 1 ? "y" : "ies") set aside · keeping 1")
                .foregroundStyle(.secondary)
                .lineLimit(1)
                .truncationMode(.middle)
                .layoutPriority(-1)
            Button(action: onMerge) {
                Text("Merge").frame(minWidth: 80)
            }
            .buttonStyle(.borderedProminent)
            .keyboardShortcut(.return, modifiers: .command)
            .disabled(choice.remove.isEmpty || model.operation != nil)
        }
        .padding(12)
        .background(.bar)
        .overlay(alignment: .top) { Divider() }
    }

    private func setKeeper(_ id: Int64) {
        let old = choice.keeper
        choice.keeper = id
        choice.remove.remove(id)
        if old != id { choice.remove.insert(old) }
    }

    private func toggle(_ id: Int64) {
        guard id != choice.keeper else { return }
        if choice.remove.contains(id) { choice.remove.remove(id) } else { choice.remove.insert(id) }
    }
}

struct MemberCard: View {
    let member: DuplicateMember
    let isKeeper: Bool
    let isRemoved: Bool
    let isSuggested: Bool
    let keep: () -> Void
    let toggleRemove: () -> Void
    let preview: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Thumbnail(path: member.thumbPath)
                .frame(height: 220)
                .clipShape(RoundedRectangle(cornerRadius: 8))
                .overlay(alignment: .topLeading) { badge.padding(8) }
                .onTapGesture(count: 2, perform: preview)
                .fileDrag { [DragFile(path: member.absPath, preview: member.thumbPath)] }
                .opacity(isRemoved ? 0.55 : 1)

            VStack(alignment: .leading, spacing: 3) {
                Text(fileName).font(.headline).lineLimit(1).truncationMode(.middle)
                Text(folder).font(.caption).foregroundStyle(.secondary).lineLimit(1).truncationMode(.middle)
                HStack(spacing: 8) {
                    if let d = Format.dimensions(member.width, member.height) { Text(d) }
                    Text(Format.bytes(member.size))
                    Text(member.kind.uppercased()).foregroundStyle(.tertiary)
                }
                .font(.caption).monospacedDigit()
                if let t = Format.takenAt(member.takenAt) { Text(t).font(.caption) }
                if let c = member.camera { Text(c).font(.caption).foregroundStyle(.secondary) }
            }

            HStack {
                if isKeeper {
                    Label("Keep", systemImage: "checkmark.circle.fill").foregroundStyle(.green)
                } else {
                    Button("Keep This", action: keep)
                    Toggle("Set aside", isOn: Binding(get: { isRemoved }, set: { _ in toggleRemove() }))
                        .toggleStyle(.checkbox)
                }
                Spacer()
                Button(action: preview) { Image(systemName: "eye") }.help("Look closer (double-click the photo)")
                Button { NSWorkspace.shared.activateFileViewerSelecting([URL(fileURLWithPath: member.absPath)]) } label: {
                    Image(systemName: "folder")
                }
                .help("Show in Finder")
            }
            .buttonStyle(.borderless)
        }
        .padding(10)
        .background(RoundedRectangle(cornerRadius: 12).fill(.background))
        .overlay(
            RoundedRectangle(cornerRadius: 12)
                .stroke(isKeeper ? Color.green : Color.secondary.opacity(0.25), lineWidth: isKeeper ? 2 : 1)
        )
    }

    @ViewBuilder private var badge: some View {
        if isKeeper {
            tag("KEEP", .green)
        } else if isRemoved {
            tag("MOVE", .orange)
        }
        if isSuggested && !isKeeper {
            tag("SUGGESTED", .blue)
        }
    }

    private func tag(_ text: String, _ color: Color) -> some View {
        Text(text).font(.caption2.weight(.bold)).padding(.horizontal, 6).padding(.vertical, 3)
            .background(color, in: Capsule()).foregroundStyle(.white)
    }

    private var fileName: String { (member.relPath as NSString).lastPathComponent }
    private var folder: String {
        let d = (member.relPath as NSString).deletingLastPathComponent
        return d.isEmpty ? "Library root" : d
    }
}
