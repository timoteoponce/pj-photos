import PjPhotosCore
import SwiftUI

/// People found in your photos. Name a group once; the app keeps asking
/// "Who is this?" and "Is this the same person?" to get the groups right.
struct PeopleView: View {
    @Environment(AppModel.self) private var model
    @State private var openId: Int64?
    @State private var showHidden = false
    @State private var reviewing = false
    @State private var renaming: Person?
    @State private var newName = ""

    private var visible: [Person] { model.people.filter { showHidden || !$0.hidden } }
    private var named: [Person] { visible.filter { $0.name != nil } }
    private var unnamed: [Person] { visible.filter { $0.name == nil } }

    var body: some View {
        Group {
            if let openId, let p = model.people.first(where: { $0.id == openId }) {
                detail(p)
            } else {
                VStack(spacing: 0) {
                    header
                    if model.people.isEmpty {
                        empty
                    } else {
                        grid
                    }
                }
                .navigationTitle("People")
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .sheet(isPresented: $reviewing) { ReviewSheet() }
        .alert("Rename", isPresented: Binding(get: { renaming != nil }, set: { if !$0 { renaming = nil } })) {
            TextField("Name", text: $newName)
            Button("Rename") {
                if let p = renaming, !newName.trimmingCharacters(in: .whitespaces).isEmpty {
                    let id = p.id, name = newName
                    Task { await model.namePerson(id, name); await model.loadPeople() }
                }
            }
            .keyboardShortcut(.defaultAction)
            Button("Cancel", role: .cancel) {}
        } message: {
            Text("Using a name someone already has merges the two.")
        }
        .onChange(of: model.people.map(\.id)) { _, ids in
            if let openId, !ids.contains(openId) { self.openId = nil }
        }
    }

    // MARK: overview

    private var header: some View {
        HStack(spacing: 10) {
            Image(systemName: "person.crop.rectangle.stack").foregroundStyle(.secondary)
            Text(statusText).lineLimit(1).truncationMode(.tail).layoutPriority(-1)
            Spacer(minLength: 8)
            Toggle("Show hidden", isOn: $showHidden).toggleStyle(.checkbox).fixedSize()
            Button("Find People") { model.findPeople() }
                .help("Look for faces in photos not checked yet, and group them. Stop any time; it continues where it left off.")
                .disabled(model.operation != nil || model.peopleStatus?.modelsFound != true)
            Button(model.faceQuestions.isEmpty ? "Review" : "Review \(model.faceQuestions.count) Questions") { reviewing = true }
                .keyboardShortcut("r", modifiers: .command)
                .buttonStyle(.borderedProminent)
                .disabled(model.people.isEmpty || model.operation != nil)
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 8)
        .background(.bar)
        .overlay(alignment: .bottom) { Divider() }
    }

    private var statusText: String {
        guard let s = model.peopleStatus else { return "" }
        guard s.modelsFound else { return "Face models missing — run scripts/fetch-models.sh" }
        var parts = ["\(named.count) named", "\(unnamed.count) to name", "\(s.faces.formatted()) faces"]
        if s.photosPending > 0 { parts.append("\(s.photosPending.formatted()) photos not checked yet") }
        return parts.joined(separator: " · ")
    }

    private var empty: some View {
        ContentUnavailableView {
            Label("No people yet", systemImage: "person.2")
        } description: {
            Text("“Find People” looks for faces in your photos and groups the ones that look alike. It runs on this Mac only and takes about 20 minutes for the whole library; you can stop and continue later.")
        } actions: {
            Button("Find People") { model.findPeople() }
                .disabled(model.operation != nil || model.peopleStatus?.modelsFound != true)
        }
        .frame(maxHeight: .infinity)
    }

    private var grid: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 12) {
                if !named.isEmpty {
                    Text("People").font(.title3.weight(.semibold))
                    cards(named)
                }
                if !unnamed.isEmpty {
                    HStack(alignment: .firstTextBaseline) {
                        Text("Who's this?").font(.title3.weight(.semibold))
                        Text("Type a name under a face; press Return.").foregroundStyle(.secondary)
                    }
                    .padding(.top, named.isEmpty ? 0 : 12)
                    cards(unnamed)
                }
            }
            .padding(16)
        }
    }

    private func cards(_ list: [Person]) -> some View {
        LazyVGrid(columns: [GridItem(.adaptive(minimum: 130, maximum: 170), spacing: 16)], alignment: .leading, spacing: 18) {
            ForEach(list, id: \.id) { p in
                PersonCard(person: p) { openId = p.id }
                    .contextMenu {
                        Button(p.name == nil ? "Name…" : "Rename…") { newName = p.name ?? ""; renaming = p }
                        Button(p.hidden ? "Show" : "Hide (not someone I know)") { model.hidePerson(p.id, !p.hidden) }
                    }
            }
        }
    }

    // MARK: one person

    private func detail(_ p: Person) -> some View {
        let title = p.name ?? "Unnamed"
        let collection = PhotoCollection(id: "person-\(p.id)", title: title,
                                         subtitle: "\(p.photoIds.count.formatted()) photo\(p.photoIds.count == 1 ? "" : "s")",
                                         photoIds: p.photoIds)
        return CollectionDetail(collection: collection, backTitle: "People", back: { openId = nil }) { ids in
            Button(ids.count > 1 ? "Not \(title) in \(ids.count) Photos" : "Not \(title)") { model.removeFromPerson(p.id, ids) }
        }
        .toolbar {
            Button(p.name == nil ? "Name…" : "Rename…") { newName = p.name ?? ""; renaming = p }
        }
    }
}

struct FacePicture: View {
    let path: String?
    var size: CGFloat = 120

    var body: some View {
        Thumbnail(path: path, contentMode: .fill, maxPixels: 320, placeholder: "person.fill")
            .frame(width: size, height: size)
            .clipShape(Circle())
            .overlay(Circle().strokeBorder(.quaternary, lineWidth: 1))
    }
}

struct PersonCard: View {
    @Environment(AppModel.self) private var model
    let person: Person
    let open: () -> Void
    @State private var name = ""

    var body: some View {
        VStack(spacing: 6) {
            FacePicture(path: person.picture)
                .opacity(person.hidden ? 0.4 : 1)
                .onTapGesture(perform: open)
                .help("\(person.faces) faces in \(person.photoIds.count) photos")
            if let n = person.name {
                Text(n).font(.headline).lineLimit(1)
            } else {
                TextField("Add Name", text: $name)
                    .textFieldStyle(.roundedBorder)
                    .multilineTextAlignment(.center)
                    .onSubmit {
                        let id = person.id, value = name.trimmingCharacters(in: .whitespaces)
                        guard !value.isEmpty else { return }
                        Task { await model.namePerson(id, value); await model.loadPeople() }
                    }
            }
            Text("\(person.photoIds.count.formatted()) photo\(person.photoIds.count == 1 ? "" : "s")")
                .font(.caption).foregroundStyle(.secondary)
        }
        .frame(maxWidth: .infinity)
    }
}

// MARK: review

/// One question at a time: "Is this the same person?", "Is this <name>?",
/// "Who is this?". Keys: Y yes, N no, S or → skip, Esc done.
struct ReviewSheet: View {
    enum Item {
        case question(FaceQuestion)
        case name(Person)
    }

    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss
    @State private var items: [Item] = []
    @State private var index = 0
    @State private var name = ""
    @State private var answered = 0
    /// People merged away during this review (questions about them are skipped).
    @State private var gone: Set<Int64> = []
    @FocusState private var nameFocused: Bool

    var body: some View {
        VStack(spacing: 18) {
            if let item = current {
                Text("\(index + 1) of \(items.count)").font(.caption).foregroundStyle(.secondary)
                switch item {
                case let .question(q): question(q)
                case let .name(p): naming(p)
                }
            } else {
                Image(systemName: "checkmark.circle").font(.system(size: 44)).foregroundStyle(.green)
                Text(answered == 0 ? "Nothing to ask right now." : "That's all for now. Thanks!").font(.title3)
                Text("New questions come up as more photos are checked and people are named.").foregroundStyle(.secondary)
                Button("Done") { finish() }.keyboardShortcut(.defaultAction)
            }
        }
        .padding(28)
        .frame(width: 520, height: 470)
        .onAppear(perform: build)
        .onExitCommand { finish() }
    }

    private var current: Item? { items.indices.contains(index) ? items[index] : nil }

    private func build() {
        let qs = model.faceQuestions
        let asked = Set(qs.compactMap(\.unknownPerson))
        // Groups to name: the biggest ones not already in a "same person?" question.
        let toName = model.people.filter { $0.name == nil && !$0.hidden && !asked.contains($0.id) }.prefix(20)
        items = qs.filter { $0.kind == .samePerson }.map(Item.question)
            + toName.map(Item.name)
            + qs.filter { $0.kind == .isPerson }.map(Item.question)
        index = 0
        skipStale()
    }

    private func skipStale() {
        while let item = current {
            switch item {
            case let .question(q) where gone.contains(q.knownPerson) || q.unknownPerson.map(gone.contains) == true:
                index += 1
            case let .name(p) where gone.contains(p.id):
                index += 1
            default:
                return
            }
        }
    }

    private func next() {
        name = ""
        index += 1
        skipStale()
    }

    private func finish() {
        Task { await model.loadPeople() }
        dismiss()
    }

    // MARK: pieces

    private func question(_ q: FaceQuestion) -> some View {
        let known = q.knownName
        let title: String = switch q.kind {
        case .samePerson: known.map { "Is this \($0)?" } ?? "Are these the same person?"
        case .isPerson: "Is this \(known ?? "the same person")?"
        }
        return VStack(spacing: 18) {
            Text(title).font(.title2.weight(.semibold))
            HStack(spacing: 28) {
                VStack {
                    FacePicture(path: q.unknownPicture, size: 170)
                    Text(q.kind == .isPerson ? "This face" : "This group").font(.caption).foregroundStyle(.secondary)
                }
                VStack {
                    FacePicture(path: q.knownPicture, size: 170)
                    Text(known ?? "Another group").font(.caption).foregroundStyle(.secondary)
                }
            }
            HStack(spacing: 12) {
                Button("Not Sure") { next() }.keyboardShortcut("s", modifiers: [])
                Button("No") { answer(q, yes: false) }.keyboardShortcut("n", modifiers: [])
                Button("Yes") { answer(q, yes: true) }.keyboardShortcut("y", modifiers: []).buttonStyle(.borderedProminent)
            }
            .controlSize(.large)
            Button("Done") { finish() }.buttonStyle(.link)
        }
    }

    private func answer(_ q: FaceQuestion, yes: Bool) {
        answered += 1
        switch q.kind {
        case .samePerson:
            guard let a = q.unknownPerson else { break }
            let b = q.knownPerson
            if yes {
                // The unnamed one is merged into the other.
                gone.insert(a)
            }
            Task { await model.answerSame(a, b, same: yes) }
        case .isPerson:
            guard let f = q.faceId else { break }
            let p = q.knownPerson
            Task { await model.answerIsPerson(face: f, person: p, yes: yes) }
        }
        next()
    }

    private func naming(_ p: Person) -> some View {
        VStack(spacing: 18) {
            Text("Who is this?").font(.title2.weight(.semibold))
            FacePicture(path: p.picture, size: 190)
            Text("In \(p.photoIds.count.formatted()) photo\(p.photoIds.count == 1 ? "" : "s")").foregroundStyle(.secondary)
            TextField("Name", text: $name)
                .textFieldStyle(.roundedBorder)
                .frame(width: 260)
                .focused($nameFocused)
                .onSubmit { save(p) }
                .onAppear { nameFocused = true }
            HStack(spacing: 12) {
                Button("Not Someone I Know") {
                    answered += 1
                    model.hidePerson(p.id, true)
                    next()
                }
                Button("Skip") { next() }
                Button("Save") { save(p) }
                    .buttonStyle(.borderedProminent)
                    .disabled(name.trimmingCharacters(in: .whitespaces).isEmpty)
            }
            .controlSize(.large)
            Button("Done") { finish() }.buttonStyle(.link)
        }
    }

    private func save(_ p: Person) {
        let value = name.trimmingCharacters(in: .whitespaces)
        guard !value.isEmpty else { return }
        answered += 1
        // A name someone already has merges this group into them.
        if model.people.contains(where: { $0.name?.lowercased() == value.lowercased() && $0.id != p.id }) { gone.insert(p.id) }
        let id = p.id
        Task { await model.namePerson(id, value) }
        next()
    }
}
