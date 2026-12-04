import MapKit
import PjPhotosCore
import SwiftUI

/// A named set of photos shown as a card: an album, a memory or a place.
struct PhotoCollection: Identifiable, Equatable {
    let id: String
    let title: String
    let subtitle: String
    let photoIds: [Int64]
    var albumId: Int64?
}

// MARK: shared pieces

/// Cards in a grid; clicking one opens it.
struct CollectionGrid<Menu: View>: View {
    @Environment(AppModel.self) private var model
    let collections: [PhotoCollection]
    let open: (PhotoCollection) -> Void
    @ViewBuilder var menu: (PhotoCollection) -> Menu

    var body: some View {
        ScrollView {
            LazyVGrid(columns: [GridItem(.adaptive(minimum: 190, maximum: 260), spacing: 16)], alignment: .leading, spacing: 18) {
                ForEach(collections) { c in
                    CollectionCard(collection: c, cover: cover(c))
                        .onTapGesture { open(c) }
                        .contextMenu { menu(c) }
                }
            }
            .padding(16)
        }
    }

    /// A photo from the middle tends to be more typical than the first.
    private func cover(_ c: PhotoCollection) -> MediaItem? {
        let present = c.photoIds.compactMap { model.itemsById[$0] }
        let withThumb = present.filter { $0.thumbPath != nil }
        return withThumb.isEmpty ? present.first : withThumb[withThumb.count / 2]
    }
}

extension CollectionGrid where Menu == EmptyView {
    init(collections: [PhotoCollection], open: @escaping (PhotoCollection) -> Void) {
        self.init(collections: collections, open: open) { _ in EmptyView() }
    }
}

struct CollectionCard: View {
    let collection: PhotoCollection
    let cover: MediaItem?

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            Thumbnail(path: cover?.thumbPath, contentMode: .fill, maxPixels: 512, placeholder: "photo.on.rectangle")
                .aspectRatio(1, contentMode: .fit)
                .clipShape(RoundedRectangle(cornerRadius: 8))
            Text(collection.title).font(.headline).lineLimit(1)
            Text(collection.subtitle).font(.caption).foregroundStyle(.secondary).lineLimit(1)
        }
        .contentShape(Rectangle())
    }
}

/// One collection's photos, with a way back.
struct CollectionDetail<Extra: View>: View {
    @Environment(AppModel.self) private var model
    let collection: PhotoCollection
    let backTitle: String
    let back: () -> Void
    @ViewBuilder var extraMenu: ([Int64]) -> Extra
    @State private var selection = GridSelection()
    @State private var sections: [PhotoSection] = []

    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 10) {
                Button(action: back) { Label(backTitle, systemImage: "chevron.left") }
                    .keyboardShortcut("[", modifiers: .command)
                Text(collection.title).font(.title3.weight(.semibold)).lineLimit(1)
                Text(collection.subtitle).foregroundStyle(.secondary).lineLimit(1)
                Spacer()
                if !selection.ids.isEmpty { Text("\(selection.ids.count) selected").foregroundStyle(.secondary) }
            }
            .padding(.horizontal, 12)
            .padding(.vertical, 8)
            .background(.bar)
            .overlay(alignment: .bottom) { Divider() }
            if sections.isEmpty {
                ContentUnavailableView("No photos", systemImage: "photo", description: Text("Nothing here right now."))
                    .frame(maxHeight: .infinity)
            } else {
                MediaGrid(sections: sections, selection: $selection, extraMenu: extraMenu)
            }
        }
        .navigationTitle(collection.title)
        .task(id: "\(collection.id)|\(collection.photoIds.count)|\(model.items.count)") {
            // Newest first, like Photos.
            let wanted = Set(collection.photoIds)
            sections = PhotoSection.byMonth(model.items.filter { wanted.contains($0.id) })
        }
    }
}

extension CollectionDetail where Extra == EmptyView {
    init(collection: PhotoCollection, backTitle: String, back: @escaping () -> Void) {
        self.init(collection: collection, backTitle: backTitle, back: back) { _ in EmptyView() }
    }
}

private func photoCount(_ n: Int) -> String { "\(n.formatted()) item\(n == 1 ? "" : "s")" }

// MARK: Albums

struct AlbumsView: View {
    @Environment(AppModel.self) private var model
    @State private var openId: Int64?

    private var collections: [PhotoCollection] {
        model.albums.map { a in
            let present = a.photoIds.filter { model.itemsById[$0] != nil }
            return PhotoCollection(id: "album-\(a.id)", title: a.name, subtitle: photoCount(present.count), photoIds: present, albumId: a.id)
        }
    }

    var body: some View {
        Group {
            if let openId, let c = collections.first(where: { $0.albumId == openId }) {
                CollectionDetail(collection: c, backTitle: "Albums", back: { self.openId = nil }) { ids in
                    Button(ids.count > 1 ? "Remove \(ids.count) from Album" : "Remove from Album") { model.removeFromAlbum(openId, ids) }
                }
            } else if collections.isEmpty {
                ContentUnavailableView {
                    Label("No albums yet", systemImage: "rectangle.stack")
                } description: {
                    Text("Select photos in Photos, then right-click → Add to Album → New Album…\nA photo can be in many albums; nothing is copied.")
                } actions: {
                    Button("New Album…") { model.askNewAlbum(with: []) }
                }
            } else {
                CollectionGrid(collections: collections, open: { openId = $0.albumId }) { c in
                    Button("Rename…") { if let id = c.albumId { model.askRenameAlbum(id, current: c.title) } }
                    Button("Delete Album", role: .destructive) { if let id = c.albumId { model.deleteAlbum(id) } }
                }
                .navigationTitle("Albums")
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .navigationSubtitle(openId == nil ? "\(model.albums.count) album\(model.albums.count == 1 ? "" : "s")" : "")
        .toolbar {
            Button { model.askNewAlbum(with: []) } label: { Label("New Album", systemImage: "plus") }
                .help("New empty album")
        }
        .onChange(of: model.albums.map(\.id)) { _, ids in
            if let openId, !ids.contains(openId) { self.openId = nil }
        }
    }
}

// MARK: Memories

struct MemoriesView: View {
    @Environment(AppModel.self) private var model
    @State private var openKey: String?

    private var collections: [PhotoCollection] {
        model.memories.map { m in
            PhotoCollection(id: m.key, title: m.title, subtitle: m.subtitle, photoIds: m.photoIds)
        }
    }

    var body: some View {
        Group {
            if let openKey, let c = collections.first(where: { $0.id == openKey }) {
                CollectionDetail(collection: c, backTitle: "Memories", back: { self.openKey = nil })
            } else if collections.isEmpty {
                ContentUnavailableView(
                    "No memories today",
                    systemImage: "calendar.badge.clock",
                    description: Text("Memories come from photos with a real capture date: this week in earlier years, and a daily pick of past events and months.")
                )
            } else {
                CollectionGrid(collections: collections, open: { openKey = $0.id })
                    .navigationTitle("Memories")
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .navigationSubtitle(openKey == nil ? Date.now.formatted(date: .complete, time: .omitted) : "")
    }
}

// MARK: Places

struct PlacesView: View {
    @Environment(AppModel.self) private var model
    @State private var openKey: String?
    @State private var camera: MapCameraPosition = .automatic
    /// The "Set Place" sheet, optionally for one folder.
    @State private var placing: PlacingRequest?

    private var collections: [PhotoCollection] {
        model.places.map { p in
            let region = [p.region, p.country].filter { !$0.isEmpty }.joined(separator: ", ")
            let est = p.estimated > 0 ? " (\(p.estimated.formatted()) estimated)" : ""
            return PhotoCollection(id: key(p), title: p.name, subtitle: "\(photoCount(p.photoIds.count))\(est) · \(region)", photoIds: p.photoIds)
        }
    }

    private func key(_ p: PlaceGroup) -> String { "\(p.name)|\(p.region)|\(p.country)" }

    var body: some View {
        Group {
            if let openKey, let c = collections.first(where: { $0.id == openKey }) {
                CollectionDetail(collection: c, backTitle: "Places", back: { self.openKey = nil })
            } else if collections.isEmpty && model.placeSuggestions.isEmpty {
                ContentUnavailableView(
                    "No places yet",
                    systemImage: "map",
                    description: Text("Photos with a location show up here, grouped by the nearest town. Use Set Place to say where a folder's photos were taken.")
                )
            } else {
                VStack(spacing: 0) {
                    map.frame(minHeight: 200, idealHeight: 340)
                    Divider()
                    if !model.placeSuggestions.isEmpty { suggestions }
                    CollectionGrid(collections: collections, open: { openKey = $0.id })
                        .frame(minHeight: 200)
                }
            }
        }
        .navigationTitle("Places")
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .navigationSubtitle(openKey == nil ? subtitle : "")
        .toolbar {
            ToolbarItem {
                Button { placing = PlacingRequest(folder: nil) } label: { Label("Set Place…", systemImage: "mappin.and.ellipse") }
                    .help("Say where the photos in a folder were taken")
            }
        }
        .sheet(item: $placing) { req in SetPlaceSheet(initialFolder: req.folder) }
    }

    private var subtitle: String {
        let n = model.places.reduce(0) { $0 + $1.photoIds.count }
        let est = model.places.reduce(0) { $0 + Int($1.estimated) }
        let estText = est > 0 ? " (\(est.formatted()) estimated)" : ""
        return "\(n.formatted()) photos with a place\(estText) · \(model.places.count) places"
    }

    /// "Were the photos in … taken in …?"
    private var suggestions: some View {
        ScrollView(.horizontal, showsIndicators: false) {
            HStack(spacing: 12) {
                ForEach(model.placeSuggestions, id: \.folder) { s in
                    VStack(alignment: .leading, spacing: 6) {
                        Text("Were the photos in “\(s.folder)” taken in \(s.place.name)?")
                            .font(.headline)
                            .lineLimit(2)
                            .fixedSize(horizontal: false, vertical: true)
                        Text("\([s.place.region, s.place.country].filter { !$0.isEmpty }.joined(separator: ", ")) · \(photoCount(Int(s.unplaced))) · \(s.reason)")
                            .font(.caption)
                            .foregroundStyle(.secondary)
                            .lineLimit(2)
                        HStack {
                            Button("Yes") { model.setFolderPlace(s.folder, s.place) }
                                .keyboardShortcut(.defaultAction)
                                .controlSize(.small)
                            Button("No") { model.setFolderPlace(s.folder, nil) }
                                .controlSize(.small)
                                .help("Don't suggest a place for this folder again")
                            Button("Somewhere Else…") { placing = PlacingRequest(folder: s.folder) }
                                .controlSize(.small)
                        }
                    }
                    .padding(12)
                    .frame(width: 320, alignment: .leading)
                    .background(.quaternary.opacity(0.5), in: RoundedRectangle(cornerRadius: 10))
                }
            }
            .padding(.horizontal, 16)
            .padding(.vertical, 12)
        }
        .overlay(alignment: .bottom) { Divider() }
    }

    private var map: some View {
        Map(position: $camera) {
            ForEach(model.places.map { (key($0), $0) }, id: \.0) { _, p in
                Annotation(p.name, coordinate: CLLocationCoordinate2D(latitude: p.lat, longitude: p.lon)) {
                    Button { openKey = key(p) } label: {
                        Text(p.photoIds.count.formatted())
                            .font(.caption.weight(.bold))
                            .foregroundStyle(.white)
                            .padding(.horizontal, 7)
                            .padding(.vertical, 4)
                            .background(Capsule().fill(Color.accentColor))
                            .overlay(Capsule().strokeBorder(.white, lineWidth: 1.5))
                    }
                    .buttonStyle(.plain)
                    .help("\(p.name): \(photoCount(p.photoIds.count))")
                }
            }
        }
        .mapStyle(.standard(pointsOfInterest: .excludingAll))
    }
}

struct PlacingRequest: Identifiable {
    let folder: String?
    var id: String { folder ?? "" }
}

/// Pick a folder, search for a town (offline), set it. Changes only the app's
/// index: photo files and their own GPS stay as they are.
struct SetPlaceSheet: View {
    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss
    let initialFolder: String?
    @State private var folders: [FolderPlaces] = []
    @State private var folder: String?
    @State private var current: PlaceChoice?
    @State private var query = ""
    @State private var results: [PlaceChoice] = []
    @State private var picked: PlaceChoice?

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("Set Place").font(.title2.bold())
            Text("Choose a folder and the town its photos were taken in. Photos with their own location keep it; the rest get this place.")
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
            HStack(alignment: .top, spacing: 12) {
                VStack(alignment: .leading, spacing: 6) {
                    Text("Folder").font(.headline)
                    List(folders, id: \.folder, selection: $folder) { f in
                        HStack {
                            Text(f.folder).lineLimit(1).truncationMode(.middle)
                            Spacer()
                            Text("\(f.unplaced.formatted()) without a place").font(.caption).foregroundStyle(.secondary).monospacedDigit()
                        }
                        .tag(f.folder)
                    }
                    .frame(minHeight: 260)
                }
                .frame(minWidth: 300)
                VStack(alignment: .leading, spacing: 6) {
                    Text("Town").font(.headline)
                    TextField("Search towns, e.g. Sucre", text: $query)
                        .textFieldStyle(.roundedBorder)
                    List(results, id: \.self, selection: $picked) { p in
                        VStack(alignment: .leading, spacing: 1) {
                            Text(p.name)
                            Text([p.region, p.country].filter { !$0.isEmpty }.joined(separator: ", "))
                                .font(.caption).foregroundStyle(.secondary)
                        }
                        .tag(p)
                    }
                    .frame(minHeight: 224)
                }
                .frame(minWidth: 300)
            }
            if let current, let folder {
                HStack {
                    Label("“\(folder)” is set to \(current.name)", systemImage: "mappin.circle")
                        .foregroundStyle(.secondary)
                    Button("Remove") {
                        model.clearFolderPlace(folder)
                        self.current = nil
                    }
                    .controlSize(.small)
                }
            }
            HStack {
                Text("Town names: GeoNames, offline").font(.caption).foregroundStyle(.tertiary)
                Spacer()
                Button("Cancel", role: .cancel) { dismiss() }
                    .keyboardShortcut(.cancelAction)
                Button("Set Place") {
                    if let folder, let picked { model.setFolderPlace(folder, picked) }
                    dismiss()
                }
                .keyboardShortcut(.defaultAction)
                .disabled(folder == nil || picked == nil)
            }
        }
        .padding(20)
        .frame(minWidth: 660, minHeight: 460)
        .task {
            guard let lib = model.library else { return }
            var list = (try? await PjPhotos.background { try lib.unplacedFolders() }) ?? []
            if let f = initialFolder, !list.contains(where: { $0.folder == f }) {
                list.insert(FolderPlaces(folder: f, unplaced: 0, total: 0), at: 0)
            }
            folders = list
            folder = initialFolder ?? list.first?.folder
        }
        .task(id: folder) {
            guard let lib = model.library, let f = folder else { current = nil; return }
            current = try? await PjPhotos.background { try lib.folderPlace(folder: f) }
            if query.isEmpty, let s = model.placeSuggestions.first(where: { $0.folder == f }) { query = s.place.name }
        }
        .task(id: query) {
            guard let lib = model.library else { return }
            try? await Task.sleep(for: .milliseconds(200))
            let q = query
            results = (try? await PjPhotos.background { try lib.searchPlaces(query: q) }) ?? []
            if let p = picked, !results.contains(p) { picked = nil }
            if picked == nil { picked = results.first }
        }
    }
}
