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

    private var collections: [PhotoCollection] {
        model.places.map { p in
            let region = [p.region, p.country].filter { !$0.isEmpty }.joined(separator: ", ")
            return PhotoCollection(id: key(p), title: p.name, subtitle: "\(photoCount(p.photoIds.count)) · \(region)", photoIds: p.photoIds)
        }
    }

    private func key(_ p: PlaceGroup) -> String { "\(p.name)|\(p.region)|\(p.country)" }

    var body: some View {
        Group {
            if let openKey, let c = collections.first(where: { $0.id == openKey }) {
                CollectionDetail(collection: c, backTitle: "Places", back: { self.openKey = nil })
            } else if collections.isEmpty {
                ContentUnavailableView(
                    "No places yet",
                    systemImage: "map",
                    description: Text("Photos with GPS in their EXIF show up here, grouped by the nearest town.")
                )
            } else {
                VStack(spacing: 0) {
                    map.frame(minHeight: 220, idealHeight: 380)
                    Divider()
                    CollectionGrid(collections: collections, open: { openKey = $0.id })
                        .frame(minHeight: 200)
                }
                .navigationTitle("Places")
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .navigationSubtitle(openKey == nil ? subtitle : "")
    }

    private var subtitle: String {
        let n = model.places.reduce(0) { $0 + $1.photoIds.count }
        return "\(n.formatted()) photos with a location · \(model.places.count) places · place names from GeoNames, offline"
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
