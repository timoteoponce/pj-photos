import AppKit
import PjPhotosCore
import SwiftUI

struct LibraryView: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 24) {
                libraryLocation
                if let s = model.status {
                    stats(s)
                    breakdown(s)
                    if let job = s.lastJob { lastJob(job) }
                }
            }
            .padding(24)
            .frame(maxWidth: 900, alignment: .leading)
        }
        .navigationTitle("Library")
        .toolbar {
            ToolbarItemGroup {
                Button { Task { await model.refreshAll() } } label: { Label("Refresh", systemImage: "arrow.clockwise") }
                Button { model.startScan() } label: { Label("Scan", systemImage: "arrow.triangle.2.circlepath") }
                    .disabled(model.operation != nil)
            }
        }
    }

    private var libraryLocation: some View {
        GroupBox {
            HStack(alignment: .center, spacing: 12) {
                Image(systemName: model.config?.libraryAvailable == true ? "externaldrive.fill.badge.checkmark" : "externaldrive.badge.exclamationmark")
                    .font(.title)
                    .foregroundStyle(model.config?.libraryAvailable == true ? .green : .orange)
                VStack(alignment: .leading, spacing: 2) {
                    Text(model.config?.libraryRoot ?? "—").font(.headline).textSelection(.enabled)
                    Text(model.config?.libraryAvailable == true ? "Available" : "Not available — is the drive or sync folder connected?")
                        .foregroundStyle(.secondary)
                }
                Spacer()
                Button("Change…", action: chooseFolder)
                Button("Scan Now") { model.startScan() }
                    .buttonStyle(.borderedProminent)
                    .disabled(model.operation != nil)
            }
            .padding(6)
        } label: {
            Text("Photo library")
        }
    }

    private func stats(_ s: LibraryStatus) -> some View {
        let pct = s.total > 0 ? Double(s.indexed) / Double(s.total) : 0
        return VStack(alignment: .leading, spacing: 12) {
            HStack(spacing: 12) {
                StatCard(title: "Files", value: Format.number(s.total), detail: Format.bytes(s.bytes))
                StatCard(title: "Indexed", value: pct.formatted(.percent.precision(.fractionLength(1))), detail: "\(Format.number(s.indexed)) files")
                StatCard(title: "To index", value: Format.number(s.pending), detail: s.pending > 0 ? "run a scan" : "up to date")
                StatCard(title: "Duplicates", value: Format.number(Int64(model.groups.count)), detail: "groups to review")
            }
            if s.total > 0 {
                ProgressView(value: pct)
            }
            if s.errors > 0 || s.missing > 0 {
                HStack(spacing: 16) {
                    if s.errors > 0 {
                        Label("\(s.errors) files could not be read", systemImage: "exclamationmark.triangle")
                            .foregroundStyle(.orange)
                        Button("Retry") { model.startScan(retryErrors: true) }.disabled(model.operation != nil)
                    }
                    if s.missing > 0 {
                        Label("\(s.missing) files no longer in the library", systemImage: "questionmark.folder")
                            .foregroundStyle(.secondary)
                    }
                }
            }
        }
    }

    private func breakdown(_ s: LibraryStatus) -> some View {
        HStack(alignment: .top, spacing: 12) {
            GroupBox("Kinds") { CountList(entries: s.byKind, names: ["image": "Photos", "raw": "RAW", "video": "Videos", "heic": "HEIC"]) }
            GroupBox("Capture date from") {
                CountList(entries: s.byDateSource, names: ["exif": "Camera (EXIF)", "filename": "File name", "mtime": "File time (guess)"])
            }
            GroupBox("Places") {
                VStack(alignment: .leading, spacing: 4) {
                    Text("\(Format.number(s.withGps)) with GPS").font(.title3)
                    Text("Your G7X doesn't record location; places for events can be set later.")
                        .font(.caption).foregroundStyle(.secondary)
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(4)
            }
        }
    }

    private func lastJob(_ j: JobInfo) -> some View {
        GroupBox("Last scan") {
            VStack(alignment: .leading, spacing: 4) {
                HStack {
                    Text(j.state.capitalized).font(.headline)
                    Text("\(j.done) of \(j.total) files · \(j.errors) errors").foregroundStyle(.secondary)
                }
                if let m = j.message { Text(m).font(.callout).foregroundStyle(.secondary).textSelection(.enabled) }
                Text("Started \(j.startedAt)").font(.caption).foregroundStyle(.tertiary)
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(4)
        }
    }

    private func chooseFolder() {
        let panel = NSOpenPanel()
        panel.canChooseDirectories = true
        panel.canChooseFiles = false
        panel.allowsMultipleSelection = false
        panel.prompt = "Use This Folder"
        panel.message = "Choose the folder that holds your photos (e.g. your pCloud sync folder)."
        if panel.runModal() == .OK, let url = panel.url {
            model.setLibraryRoot(url)
        }
    }
}

struct StatCard: View {
    let title: String
    let value: String
    let detail: String

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(title).font(.caption).foregroundStyle(.secondary).textCase(.uppercase)
            Text(value).font(.system(.title, design: .rounded).weight(.semibold)).monospacedDigit()
            Text(detail).font(.caption).foregroundStyle(.secondary)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(12)
        .background(.quaternary.opacity(0.5), in: RoundedRectangle(cornerRadius: 10))
    }
}

struct CountList: View {
    let entries: [CountEntry]
    let names: [String: String]

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            if entries.isEmpty { Text("—").foregroundStyle(.secondary) }
            ForEach(entries, id: \.label) { e in
                HStack {
                    Text(names[e.label] ?? e.label)
                    Spacer()
                    Text(Format.number(e.count)).monospacedDigit().foregroundStyle(.secondary)
                }
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(4)
    }
}
