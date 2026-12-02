import AppKit
import PjPhotosCore
import QuickLook
import SwiftUI

/// Import from a camera card. RAW+JPEG pairs import the JPEG only; photos
/// already in the library are shown dimmed and skipped. After importing, files
/// with a verified library copy can be removed from the card.
struct ImportView: View {
    @Environment(AppModel.self) private var model
    @AppStorage("photos.cellSize") private var cellSize: Double = 150
    @AppStorage("import.byMonth") private var byMonth = true
    @State private var chosenPath: String?
    @State private var folderName = ""
    @State private var selection = GridSelection()
    @State private var showImported = false
    @State private var confirmClear = false
    @State private var quickLook: URL?

    private var card: CardInfo? {
        model.cards.first { $0.path == chosenPath } ?? model.cards.first
    }

    /// Contents of the shown card, if it has been read.
    private var contents: CardContents? {
        guard let c = model.cardContents, c.card.path == card?.path else { return nil }
        return c
    }

    var body: some View {
        VStack(spacing: 0) {
            if let card {
                if let contents {
                    header(card, contents)
                    grid(contents)
                    footer(contents)
                } else {
                    unread(card)
                }
            } else {
                ContentUnavailableView(
                    "No camera card",
                    systemImage: "sdcard",
                    description: Text("Insert an SD card or connect a camera. Anything with a DCIM folder shows up here.")
                )
                .frame(maxHeight: .infinity)
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .navigationTitle("Import")
        .navigationSubtitle(card.map { "“\($0.name)”" } ?? "")
        .quickLookPreview($quickLook, in: shown.map { URL(fileURLWithPath: $0.absPath) })
        .task(id: card?.path) {
            // Read a newly shown card straight away (if nothing else is running).
            if let card, contents == nil, model.operation == nil { model.readCard(card) }
        }
        .onChange(of: newIds) { _, ids in
            selection.select(ids, adding: false)
            if folderName.isEmpty { folderName = contents?.newMonths.first ?? "" }
        }
        .confirmationDialog(clearTitle, isPresented: $confirmClear) {
            Button("Remove from Card", role: .destructive) { model.clearCard() }
        } message: {
            Text(clearMessage)
        }
    }

    // MARK: states

    private func unread(_ card: CardInfo) -> some View {
        VStack(spacing: 12) {
            Image(systemName: "sdcard").font(.system(size: 40)).foregroundStyle(.secondary)
            Text("“\(card.name)”").font(.title2)
            if model.operation != nil {
                Text("Reading the card… this takes a minute or two for a full card.").foregroundStyle(.secondary)
            } else {
                Button("Read Card") { model.readCard(card) }.controlSize(.large)
            }
            cardPicker
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    @ViewBuilder private var cardPicker: some View {
        if model.cards.count > 1 {
            Picker("Card", selection: Binding(get: { card?.path ?? "" }, set: { chosenPath = $0 })) {
                ForEach(model.cards, id: \.path) { Text($0.name).tag($0.path) }
            }
            .fixedSize()
        }
    }

    private func header(_ card: CardInfo, _ c: CardContents) -> some View {
        let counts = Dictionary(grouping: c.files, by: \.status).mapValues(\.count)
        var parts = ["\(counts[.new] ?? 0) new"]
        if let n = counts[.inLibrary] { parts.append("\(n) already in library") }
        if let n = counts[.rawWithJpeg] { parts.append("\(n) RAW skipped (JPEG imported instead)") }
        if let n = counts[.unreadable] { parts.append("\(n) unreadable") }
        return HStack(spacing: 10) {
            Image(systemName: "sdcard.fill").foregroundStyle(.secondary)
            Text(parts.joined(separator: " · ")).lineLimit(1).truncationMode(.tail).layoutPriority(-1)
            Spacer(minLength: 8)
            cardPicker
            Toggle("Show imported", isOn: $showImported).toggleStyle(.checkbox).fixedSize()
            Button("Remove from Card…") { confirmClear = true }
                .help("Delete the files that are safely in the library from the card")
                .disabled(c.removable == 0 || model.operation != nil)
            Button("Eject") { model.eject(card) }
                .disabled(model.operation != nil)
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 8)
        .background(.bar)
        .overlay(alignment: .bottom) { Divider() }
    }

    // MARK: grid

    /// What the grid shows, newest first. Paired RAWs are never shown.
    private var shown: [CardEntry] {
        (contents?.files ?? [])
            .filter { $0.status != .rawWithJpeg && (showImported || $0.status != .inLibrary) }
            .sorted { ($0.takenAt ?? "", $0.name) > ($1.takenAt ?? "", $1.name) }
    }

    private var newIds: [Int64] {
        (contents?.files ?? []).filter { $0.status == .new }.map { Int64($0.id) }
    }

    private var order: [Int64] { shown.filter { $0.status == .new }.map { Int64($0.id) } }

    private var days: [(day: String, entries: [CardEntry])] {
        var out: [(String, [CardEntry])] = []
        for e in shown {
            let day = String((e.takenAt ?? "Undated").prefix(10))
            if out.last?.0 == day { out[out.count - 1].1.append(e) } else { out.append((day, [e])) }
        }
        return out
    }

    private func grid(_ c: CardContents) -> some View {
        ScrollView {
            if shown.isEmpty {
                ContentUnavailableView(
                    "Everything is imported",
                    systemImage: "checkmark.circle",
                    description: Text(c.removable > 0 ? "Use “Remove from Card…” to free the card." : "Nothing new on this card.")
                )
                .padding(.top, 60)
            }
            LazyVGrid(columns: [GridItem(.adaptive(minimum: cellSize, maximum: cellSize * 1.5), spacing: 3)], spacing: 3,
                      pinnedViews: [.sectionHeaders]) {
                ForEach(days, id: \.day) { day in
                    Section {
                        ForEach(day.entries, id: \.id) { cell($0) }
                    } header: {
                        dayHeader(day.day, day.entries)
                    }
                }
            }
            .padding(.horizontal, 8)
            .padding(.bottom, 8)
        }
        .focusable()
        .focusEffectDisabled()
        .onKeyPress(.space) {
            guard let id = selection.ids.first, let e = shown.first(where: { Int64($0.id) == id }) else { return .ignored }
            quickLook = URL(fileURLWithPath: e.absPath)
            return .handled
        }
        .onKeyPress(.escape) {
            selection.clear()
            return .handled
        }
    }

    private func dayHeader(_ day: String, _ entries: [CardEntry]) -> some View {
        let title = Format.takenAt(day + "T00:00:00").map { String($0.split(separator: ",").first ?? "") } ?? day
        let fresh = entries.filter { $0.status == .new }.map { Int64($0.id) }
        return HStack(alignment: .firstTextBaseline, spacing: 8) {
            Text(day == "Undated" ? day : title).font(.title3.weight(.semibold))
            Text("\(entries.count) item\(entries.count == 1 ? "" : "s")").font(.callout).foregroundStyle(.secondary)
            Spacer()
            if !fresh.isEmpty {
                Button("Select") { selection.select(fresh, adding: NSEvent.modifierFlags.contains(.command)) }
                    .buttonStyle(.borderless)
            }
        }
        .padding(.horizontal, 8)
        .padding(.vertical, 8)
        .frame(maxWidth: .infinity)
        .background(.bar)
    }

    private func cell(_ e: CardEntry) -> some View {
        let pixels: Int = cellSize > 170 ? 512 : 320
        let imported = e.status == .inLibrary
        return Thumbnail(path: e.isVideo ? nil : e.absPath, contentMode: .fill, maxPixels: pixels, placeholder: e.isVideo ? "video" : "photo")
            .aspectRatio(1, contentMode: .fit)
            .opacity(imported || e.status == .unreadable ? 0.4 : 1)
            .overlay(alignment: .bottomLeading) {
                HStack(spacing: 4) {
                    if e.isVideo { Image(systemName: "play.fill") }
                    if e.isRaw { Text("RAW") }
                }
                .font(.caption2.weight(.semibold))
                .foregroundStyle(.white)
                .shadow(color: .black.opacity(0.6), radius: 2)
                .padding(5)
            }
            .overlay(alignment: .topTrailing) {
                if imported {
                    Image(systemName: "checkmark.circle.fill")
                        .symbolRenderingMode(.palette)
                        .foregroundStyle(.white, .green)
                        .padding(5)
                } else if e.status == .unreadable {
                    Image(systemName: "exclamationmark.triangle.fill").foregroundStyle(.yellow).padding(5)
                }
            }
            .overlay {
                if selection.ids.contains(Int64(e.id)) {
                    Rectangle().strokeBorder(Color.accentColor, lineWidth: 3)
                }
            }
            .contentShape(Rectangle())
            .onTapGesture(count: 2) { quickLook = URL(fileURLWithPath: e.absPath) }
            .onTapGesture { if e.status == .new { selection.click(Int64(e.id), order: order) } }
            .help(tooltip(e))
    }

    private func tooltip(_ e: CardEntry) -> String {
        var lines = [e.name]
        if let t = Format.takenAt(e.takenAt) { lines.append(t) }
        lines.append(Format.bytes(e.size))
        switch e.status {
        case .inLibrary: lines.append("Already in the library: \(e.libraryPath ?? "")")
        case .unreadable: lines.append("Couldn't be read: \(e.error ?? "unknown error")")
        default: break
        }
        return lines.joined(separator: "\n")
    }

    // MARK: footer

    private var picked: [UInt32] {
        (contents?.files ?? []).filter { $0.status == .new && selection.ids.contains(Int64($0.id)) }.map(\.id)
    }

    private func footer(_ c: CardContents) -> some View {
        let count = picked.count
        let bytes = (contents?.files ?? []).filter { picked.contains($0.id) }.reduce(Int64(0)) { $0 + $1.size }
        let name = folderName.trimmingCharacters(in: .whitespaces)
        return HStack(spacing: 10) {
            Button("Select All") { selection.select(order, adding: false) }
                .keyboardShortcut("a", modifiers: .command)
            Button("Select None") { selection.clear() }
                .disabled(selection.ids.isEmpty)
            Spacer(minLength: 8)
            Text(count == 0 ? "Nothing selected" : "\(count) selected · \(Format.bytes(bytes))")
                .foregroundStyle(.secondary)
                .lineLimit(1)
                .layoutPriority(-1)
            Picker("Into", selection: $byMonth) {
                Text("A folder per month").tag(true)
                Text("One folder").tag(false)
            }
            .fixedSize()
            .help(byMonth ? "Folders named YYYY-MM by capture date: \(c.newMonths.joined(separator: ", "))" : "Type a folder name, e.g. 2025-11 beach")
            if !byMonth {
                TextField("Folder name", text: $folderName)
                    .textFieldStyle(.roundedBorder)
                    .frame(width: 180)
            }
            Button("Import \(count)") { model.importFromCard(picked, folder: byMonth ? "" : name) }
                .keyboardShortcut(.defaultAction)
                .disabled(count == 0 || model.operation != nil || (!byMonth && name.isEmpty))
        }
        .padding(12)
        .background(.bar)
        .overlay(alignment: .top) { Divider() }
    }

    // MARK: clearing

    private var clearTitle: String {
        "Remove \(contents?.removable ?? 0) files from “\(card?.name ?? "the card")”?"
    }

    private var clearMessage: String {
        guard let c = contents else { return "" }
        var text = "\(Format.bytes(c.removableBytes)) is freed. Each file has a verified copy in your library"
        if c.removableRaw > 0 {
            text += ", except \(c.removableRaw) RAW file\(c.removableRaw == 1 ? "" : "s") whose JPEG was imported instead: those RAWs are deleted for good"
        }
        return text + ". Files that aren't in the library stay on the card. This can't be undone."
    }
}
