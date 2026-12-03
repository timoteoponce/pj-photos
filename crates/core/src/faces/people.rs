//! Grouping faces into people, and the questions that make it right.

use super::{blob_to_embedding, cosine};
use crate::db::{now, Db};
use crate::progress::Progress;
use anyhow::{bail, Result};
use rayon::prelude::*;
use rusqlite::{params, OptionalExtension};
use std::collections::{HashMap, HashSet};

// Similarities are between *centred* faceprints (the library's average face
// subtracted), which separates people far better than raw ones. Calibrated
// on faces that appear in the same photo (always different people): they
// score above 0.5 only ~0.3% of the time.

/// A face joins a known person at or above this similarity.
pub const JOIN: f32 = 0.5;
/// Unassigned faces form a new group at or above this.
pub const GROUP: f32 = 0.5;
/// Two groups whose average faces are this alike are one person.
pub const MERGE: f32 = 0.6;
/// Groups smaller than this aren't shown (passers-by, one-off faces).
pub const MIN_GROUP: usize = 3;
/// Ask "same person?" for groups at least this similar.
pub const ASK_SAME: f32 = 0.35;
/// Ask "is this …?" for unconfirmed faces below this similarity.
pub const ASK_FACE: f32 = 0.45;

struct FaceRow {
    id: i64,
    photo: i64,
    person: Option<i64>,
    confirmed: bool,
    emb: Vec<f32>,
}

/// Faces of photos currently in the library, with centred faceprints.
fn load_faces(db: &Db) -> Result<Vec<FaceRow>> {
    let mut s = db.conn.prepare(
        "SELECT f.id, f.person_id, f.confirmed, f.embedding, f.photo_id FROM faces f
         JOIN photos p ON p.id = f.photo_id AND p.missing = 0 AND p.quarantine_run IS NULL
         ORDER BY f.score DESC, f.id",
    )?;
    let mut v: Vec<FaceRow> = s
        .query_map([], |r| {
            Ok(FaceRow {
                id: r.get(0)?,
                photo: r.get(4)?,
                person: r.get(1)?,
                confirmed: r.get::<_, i64>(2)? == 1,
                emb: blob_to_embedding(&r.get::<_, Vec<u8>>(3)?),
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    if let Some(first) = v.first() {
        let mut mean = vec![0f32; first.emb.len()];
        for f in &v {
            mean.iter_mut().zip(&f.emb).for_each(|(m, x)| *m += x);
        }
        let n = v.len() as f32;
        mean.iter_mut().for_each(|m| *m /= n);
        for f in &mut v {
            let centred: Vec<f32> = f.emb.iter().zip(&mean).map(|(x, m)| x - m).collect();
            f.emb = normalize(centred);
        }
    }
    Ok(v)
}

fn normalize(mut v: Vec<f32>) -> Vec<f32> {
    let n = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if n > 0.0 {
        v.iter_mut().for_each(|x| *x /= n);
    }
    v
}

/// Each person's typical faceprint: the mean of confirmed faces if any, else of all.
fn centroids(faces: &[FaceRow]) -> HashMap<i64, Vec<f32>> {
    let mut sums: HashMap<i64, (Vec<f32>, usize, Vec<f32>, usize)> = HashMap::new();
    for f in faces {
        let Some(p) = f.person else { continue };
        let e = sums.entry(p).or_insert_with(|| (vec![0.0; f.emb.len()], 0, vec![0.0; f.emb.len()], 0));
        e.0.iter_mut().zip(&f.emb).for_each(|(a, b)| *a += b);
        e.1 += 1;
        if f.confirmed {
            e.2.iter_mut().zip(&f.emb).for_each(|(a, b)| *a += b);
            e.3 += 1;
        }
    }
    sums.into_iter().map(|(p, (all, _, conf, nc))| (p, normalize(if nc > 0 { conf } else { all }))).collect()
}

fn rejections(db: &Db) -> Result<HashSet<(i64, i64)>> {
    let mut s = db.conn.prepare("SELECT face_id, person_id FROM face_not_person")?;
    let v = s.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
    Ok(v)
}

#[derive(Debug, Clone, Default)]
pub struct ClusterReport {
    pub joined: u64,
    pub new_people: u64,
    /// Groups found to be the same person and joined.
    pub merged: u64,
}

/// Put unassigned faces with the person they clearly match; group the rest.
pub fn cluster(db: &Db, progress: &dyn Progress) -> Result<ClusterReport> {
    progress.phase("Grouping faces", None);
    let faces = load_faces(db)?;
    let centres: Vec<(i64, Vec<f32>)> = centroids(&faces).into_iter().collect();
    let rejected = rejections(db)?;
    let loose: Vec<&FaceRow> = faces.iter().filter(|f| f.person.is_none()).collect();

    // 1. Join existing people: the best-matching face per photo only (two
    //    faces in one photo are never the same person).
    let taken: HashSet<(i64, i64)> = faces.iter().filter_map(|f| f.person.map(|p| (f.photo, p))).collect();
    let mut joins: Vec<(i64, i64, i64, f32)> = loose
        .par_iter()
        .filter_map(|f| {
            centres
                .iter()
                .filter(|(p, _)| !rejected.contains(&(f.id, *p)) && !taken.contains(&(f.photo, *p)))
                .map(|(p, c)| (*p, cosine(&f.emb, c)))
                .max_by(|a, b| a.1.total_cmp(&b.1))
                .filter(|(_, s)| *s >= JOIN)
                .map(|(p, s)| (f.id, f.photo, p, s))
        })
        .collect();
    joins.sort_by(|a, b| b.3.total_cmp(&a.3));
    let mut report = ClusterReport::default();
    let tx = db.conn.unchecked_transaction()?;
    let mut used = taken.clone();
    let mut joined = HashSet::new();
    for (face, photo, person, _) in joins {
        if used.insert((photo, person)) {
            tx.execute("UPDATE faces SET person_id=?2 WHERE id=?1", params![face, person])?;
            joined.insert(face);
            report.joined += 1;
        }
    }

    // 2. Group what's left: most confident faces lead, a face joins the
    //    closest group that has no face from the same photo yet...
    struct Group {
        sum: Vec<f32>,
        centre: Vec<f32>,
        faces: Vec<i64>,
        photos: HashSet<i64>,
    }
    let mut groups: Vec<Group> = Vec::new();
    for f in loose.iter().filter(|f| !joined.contains(&f.id)) {
        let best = groups
            .par_iter()
            .enumerate()
            .filter(|(_, g)| !g.photos.contains(&f.photo))
            .map(|(i, g)| (i, cosine(&f.emb, &g.centre)))
            .max_by(|a, b| a.1.total_cmp(&b.1));
        match best {
            Some((i, s)) if s >= GROUP => {
                let g = &mut groups[i];
                g.sum.iter_mut().zip(&f.emb).for_each(|(a, b)| *a += b);
                g.centre = normalize(g.sum.clone());
                g.faces.push(f.id);
                g.photos.insert(f.photo);
            }
            _ => groups.push(Group { sum: f.emb.clone(), centre: f.emb.clone(), faces: vec![f.id], photos: HashSet::from([f.photo]) }),
        }
    }
    // ...then groups that are clearly the same person are joined.
    loop {
        let mut best: Option<(usize, usize, f32)> = None;
        for i in 0..groups.len() {
            if groups[i].faces.len() < 2 {
                continue;
            }
            for j in i + 1..groups.len() {
                if groups[j].faces.len() < 2 || !groups[i].photos.is_disjoint(&groups[j].photos) {
                    continue;
                }
                let s = cosine(&groups[i].centre, &groups[j].centre);
                if s >= MERGE && best.is_none_or(|b| s > b.2) {
                    best = Some((i, j, s));
                }
            }
        }
        let Some((i, j, _)) = best else { break };
        let g = groups.swap_remove(j);
        let t = &mut groups[i];
        t.sum.iter_mut().zip(&g.sum).for_each(|(a, b)| *a += b);
        t.centre = normalize(t.sum.clone());
        t.faces.extend(g.faces);
        t.photos.extend(g.photos);
    }
    for g in groups.into_iter().filter(|g| g.faces.len() >= MIN_GROUP) {
        tx.execute("INSERT INTO people(created_at) VALUES (?1)", [now()])?;
        let person = tx.last_insert_rowid();
        for f in g.faces {
            tx.execute("UPDATE faces SET person_id=?2 WHERE id=?1", params![f, person])?;
        }
        report.new_people += 1;
    }
    tx.commit()?;
    report.merged = merge_unnamed(db)?;
    // People left with no faces at all (e.g. after "not them" answers) go away.
    db.conn.execute("DELETE FROM people WHERE name IS NULL AND id NOT IN (SELECT person_id FROM faces WHERE person_id IS NOT NULL)", [])?;
    progress.finish();
    Ok(report)
}

/// Unnamed groups that are clearly one person become one, even if a few
/// photos have a face in both (a wrong face, a photo of a photo). In such a
/// photo only the face that matches best stays. Named people are never
/// merged automatically: that's a question for the user.
fn merge_unnamed(db: &Db) -> Result<u64> {
    let faces = load_faces(db)?;
    let unnamed: HashSet<i64> = db
        .conn
        .prepare("SELECT id FROM people WHERE name IS NULL AND hidden = 0")?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let answered: HashSet<(i64, i64)> = db
        .conn
        .prepare("SELECT a, b FROM people_not_same")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    struct G {
        sum: Vec<f32>,
        photos: HashSet<i64>,
    }
    let mut groups: HashMap<i64, G> = HashMap::new();
    for f in &faces {
        let Some(p) = f.person.filter(|p| unnamed.contains(p)) else { continue };
        let g = groups.entry(p).or_insert_with(|| G { sum: vec![0.0; f.emb.len()], photos: HashSet::new() });
        g.sum.iter_mut().zip(&f.emb).for_each(|(a, b)| *a += b);
        g.photos.insert(f.photo);
    }
    let ids: Vec<i64> = groups.keys().copied().collect();
    let centre = |g: &G| normalize(g.sum.clone());
    let centres: HashMap<i64, Vec<f32>> = groups.iter().map(|(id, g)| (*id, centre(g))).collect();
    let mut pairs: Vec<(f32, i64, i64)> = ids
        .par_iter()
        .enumerate()
        .flat_map_iter(|(i, a)| {
            let centres = &centres;
            ids[i + 1..].iter().filter_map(move |b| {
                let s = cosine(&centres[a], &centres[b]);
                (s >= MERGE).then_some((s, *a, *b))
            })
        })
        .collect();
    pairs.sort_by(|x, y| y.0.total_cmp(&x.0));

    // Union-find over groups; re-check each pair against the merged groups.
    let mut root: HashMap<i64, i64> = ids.iter().map(|i| (*i, *i)).collect();
    fn find(root: &mut HashMap<i64, i64>, mut x: i64) -> i64 {
        while root[&x] != x {
            let up = root[&root[&x]];
            root.insert(x, up);
            x = up;
        }
        x
    }
    let mut merges = Vec::new();
    for (_, a, b) in pairs {
        let (ra, rb) = (find(&mut root, a), find(&mut root, b));
        if ra == rb || answered.contains(&(ra.min(rb), ra.max(rb))) {
            continue;
        }
        let (ga, gb) = (&groups[&ra], &groups[&rb]);
        let shared = ga.photos.intersection(&gb.photos).count();
        let allowed = (ga.photos.len().min(gb.photos.len()) / 50).max(1);
        if shared > allowed || cosine(&centre(ga), &centre(gb)) < MERGE {
            continue;
        }
        // Keep the bigger group's id.
        let (from, into) = if ga.photos.len() >= gb.photos.len() { (rb, ra) } else { (ra, rb) };
        let g = groups.remove(&from).unwrap();
        let t = groups.get_mut(&into).unwrap();
        t.sum.iter_mut().zip(&g.sum).for_each(|(x, y)| *x += y);
        t.photos.extend(g.photos);
        root.insert(from, into);
        merges.push((from, into));
    }
    for (from, into) in &merges {
        merge(db, *from, *into)?;
    }

    // One face per person per photo: keep the best match.
    let faces = load_faces(db)?;
    let centres = centroids(&faces);
    let mut best: HashMap<(i64, i64), (i64, f32)> = HashMap::new();
    let mut extra = Vec::new();
    for f in &faces {
        let Some(p) = f.person else { continue };
        let s = centres.get(&p).map(|c| cosine(&f.emb, c)).unwrap_or(0.0);
        match best.get(&(f.photo, p)) {
            Some(&(_, os)) if os >= s => extra.push(f.id),
            Some(&(other, _)) => {
                extra.push(other);
                best.insert((f.photo, p), (f.id, s));
            }
            None => {
                best.insert((f.photo, p), (f.id, s));
            }
        }
    }
    let tx = db.conn.unchecked_transaction()?;
    for f in extra {
        tx.execute("UPDATE faces SET person_id=NULL WHERE id=?1 AND confirmed=0", [f])?;
    }
    tx.commit()?;
    Ok(merges.len() as u64)
}

// ---------- listing ----------

#[derive(Debug, Clone)]
pub struct Person {
    pub id: i64,
    pub name: Option<String>,
    pub hidden: bool,
    pub faces: u64,
    /// Photos they're in, newest first.
    pub photo_ids: Vec<i64>,
    /// The face picture to show for them (relative to the faces folder).
    pub cover: Option<String>,
}

/// Named people (by name), then unnamed groups (biggest first).
pub fn list(db: &Db) -> Result<Vec<Person>> {
    let mut people: Vec<Person> = db
        .conn
        .prepare("SELECT id, name, hidden FROM people")?
        .query_map([], |r| {
            Ok(Person { id: r.get(0)?, name: r.get(1)?, hidden: r.get::<_, i64>(2)? == 1, faces: 0, photo_ids: vec![], cover: None })
        })?
        .collect::<rusqlite::Result<_>>()?;
    let index: HashMap<i64, usize> = people.iter().enumerate().map(|(i, p)| (p.id, i)).collect();
    let mut s = db.conn.prepare(
        "SELECT f.person_id, f.photo_id, f.crop FROM faces f
         JOIN photos p ON p.id = f.photo_id AND p.missing = 0 AND p.quarantine_run IS NULL
         WHERE f.person_id IS NOT NULL
         ORDER BY f.confirmed DESC, f.score DESC",
    )?;
    let mut photos: HashMap<i64, HashSet<i64>> = HashMap::new();
    for row in s.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?)))? {
        let (person, photo, crop) = row?;
        let Some(&i) = index.get(&person) else { continue };
        let p = &mut people[i];
        p.faces += 1;
        p.cover.get_or_insert(crop);
        photos.entry(person).or_default().insert(photo);
    }
    // Newest first, in one pass over the library order.
    let mut order = db.conn.prepare(
        "SELECT DISTINCT f.person_id, p.id FROM faces f JOIN photos p ON p.id = f.photo_id
         WHERE f.person_id IS NOT NULL AND p.missing = 0 AND p.quarantine_run IS NULL
         ORDER BY p.taken_at IS NULL, p.taken_at DESC, p.id",
    )?;
    for row in order.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))? {
        let (person, photo) = row?;
        if let Some(&i) = index.get(&person) {
            people[i].photo_ids.push(photo);
        }
    }
    people.retain(|p| p.faces > 0 && (p.name.is_some() || p.faces as usize >= MIN_GROUP));
    people.sort_by(|a, b| match (&a.name, &b.name) {
        (Some(x), Some(y)) => x.to_lowercase().cmp(&y.to_lowercase()),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => b.faces.cmp(&a.faces).then(a.id.cmp(&b.id)),
    });
    Ok(people)
}

/// One face, for questions.
#[derive(Debug, Clone)]
pub struct FaceInfo {
    pub id: i64,
    pub photo_id: i64,
    pub crop: String,
}

pub fn face(db: &Db, id: i64) -> Result<Option<FaceInfo>> {
    Ok(db
        .conn
        .query_row("SELECT id, photo_id, crop FROM faces WHERE id=?1", [id], |r| {
            Ok(FaceInfo { id: r.get(0)?, photo_id: r.get(1)?, crop: r.get(2)? })
        })
        .optional()?)
}

// ---------- questions ----------

#[derive(Debug, Clone, PartialEq)]
pub enum Question {
    /// Are these two people the same person? (`b` is the named one, if any.)
    Same { a: i64, b: i64, similarity: f32 },
    /// Is this face really `person`?
    IsPerson { face: i64, person: i64, similarity: f32 },
}

/// The most useful questions to ask now, at most `limit`.
pub fn questions(db: &Db, limit: usize) -> Result<Vec<Question>> {
    let faces = load_faces(db)?;
    let centres = centroids(&faces);
    let people = list(db)?;
    let visible: Vec<&Person> = people.iter().filter(|p| !p.hidden).collect();
    let named: Vec<&Person> = visible.iter().copied().filter(|p| p.name.is_some()).collect();
    let answered: HashSet<(i64, i64)> = {
        let mut s = db.conn.prepare("SELECT a, b FROM people_not_same")?;
        let v = s.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
        v
    };
    let pair = |a: i64, b: i64| (a.min(b), a.max(b));
    // People seen together in a photo are different people.
    let mut photos_of: HashMap<i64, HashSet<i64>> = HashMap::new();
    for f in &faces {
        if let Some(p) = f.person {
            photos_of.entry(p).or_default().insert(f.photo);
        }
    }
    let together = |a: i64, b: i64| match (photos_of.get(&a), photos_of.get(&b)) {
        (Some(x), Some(y)) => !x.is_disjoint(y),
        _ => false,
    };
    let mut out = Vec::new();

    // Unnamed groups that look like someone named (or like a bigger unnamed group).
    for u in visible.iter().filter(|p| p.name.is_none()) {
        let Some(cu) = centres.get(&u.id) else { continue };
        let pool: Vec<&&Person> = if named.is_empty() {
            visible.iter().filter(|p| p.name.is_none() && p.id != u.id && p.faces >= u.faces).collect()
        } else {
            named.iter().collect()
        };
        let best = pool
            .iter()
            .filter(|p| !answered.contains(&pair(u.id, p.id)) && !together(u.id, p.id))
            .filter_map(|p| centres.get(&p.id).map(|c| (p.id, cosine(cu, c))))
            .max_by(|a, b| a.1.total_cmp(&b.1));
        let floor = if named.is_empty() { 0.45 } else { ASK_SAME };
        if let Some((b, s)) = best.filter(|(_, s)| *s >= floor) {
            out.push(Question::Same { a: u.id, b, similarity: s });
        }
    }
    out.sort_by(|a, b| sim(b).total_cmp(&sim(a)));

    // Doubtful faces of named people.
    let rejected = rejections(db)?;
    let mut doubts: Vec<Question> = Vec::new();
    for p in &named {
        let Some(c) = centres.get(&p.id) else { continue };
        let mut mine: Vec<Question> = faces
            .iter()
            .filter(|f| f.person == Some(p.id) && !f.confirmed && !rejected.contains(&(f.id, p.id)))
            .map(|f| Question::IsPerson { face: f.id, person: p.id, similarity: cosine(&f.emb, c) })
            .filter(|q| sim(q) < ASK_FACE)
            .collect();
        mine.sort_by(|a, b| sim(a).total_cmp(&sim(b)));
        doubts.extend(mine.into_iter().take(5));
    }
    out.extend(doubts);
    out.truncate(limit);
    Ok(out)
}

fn sim(q: &Question) -> f32 {
    match q {
        Question::Same { similarity, .. } | Question::IsPerson { similarity, .. } => *similarity,
    }
}

// ---------- answers and edits ----------

fn name_of(db: &Db, id: i64) -> Result<Option<Option<String>>> {
    Ok(db.conn.query_row("SELECT name FROM people WHERE id=?1", [id], |r| r.get(0)).optional()?)
}

/// Everything of `from` becomes `into`'s.
fn merge(db: &Db, from: i64, into: i64) -> Result<()> {
    if from == into {
        return Ok(());
    }
    let tx = db.conn.unchecked_transaction()?;
    tx.execute("UPDATE faces SET person_id=?2 WHERE person_id=?1", params![from, into])?;
    tx.execute(
        "INSERT OR IGNORE INTO face_not_person(face_id, person_id) SELECT face_id, ?2 FROM face_not_person WHERE person_id=?1",
        params![from, into],
    )?;
    tx.execute("DELETE FROM face_not_person WHERE person_id=?1", [from])?;
    tx.execute(
        "INSERT OR IGNORE INTO people_not_same(a, b)
         SELECT min(?2, CASE WHEN a=?1 THEN b ELSE a END), max(?2, CASE WHEN a=?1 THEN b ELSE a END)
         FROM people_not_same WHERE (a=?1 OR b=?1) AND (CASE WHEN a=?1 THEN b ELSE a END) != ?2",
        params![from, into],
    )?;
    tx.execute("DELETE FROM people_not_same WHERE a=?1 OR b=?1", [from])?;
    tx.execute("DELETE FROM people WHERE id=?1", [from])?;
    tx.commit()?;
    Ok(())
}

/// "Is `a` the same person as `b`?" Returns the person that remains.
pub fn answer_same(db: &Db, a: i64, b: i64, yes: bool) -> Result<i64> {
    if !yes {
        db.conn.execute("INSERT OR IGNORE INTO people_not_same(a, b) VALUES (?1, ?2)", params![a.min(b), a.max(b)])?;
        return Ok(a);
    }
    let (Some(na), Some(_)) = (name_of(db, a)?, name_of(db, b)?) else { bail!("that person no longer exists") };
    // Keep the named one (or `b`).
    let (from, into) = if na.is_some() && name_of(db, b)?.flatten().is_none() { (b, a) } else { (a, b) };
    merge(db, from, into)?;
    Ok(into)
}

/// "Is this face `person`?"
pub fn answer_face(db: &Db, face: i64, person: i64, yes: bool) -> Result<()> {
    if yes {
        db.conn.execute("UPDATE faces SET person_id=?2, confirmed=1 WHERE id=?1", params![face, person])?;
    } else {
        db.conn.execute("UPDATE faces SET person_id=NULL, confirmed=0 WHERE id=?1 AND person_id=?2", params![face, person])?;
        db.conn.execute("INSERT OR IGNORE INTO face_not_person(face_id, person_id) VALUES (?1, ?2)", params![face, person])?;
    }
    Ok(())
}

/// Name (or rename) a person. If someone already has that name, they are the
/// same person and are merged. Returns the person that has the name.
pub fn set_name(db: &Db, id: i64, name: &str) -> Result<i64> {
    let name = name.trim();
    if name.is_empty() {
        bail!("a name can't be empty");
    }
    if name_of(db, id)?.is_none() {
        bail!("that person no longer exists");
    }
    let existing: Option<i64> =
        db.conn.query_row("SELECT id FROM people WHERE lower(name)=lower(?1) AND id != ?2", params![name, id], |r| r.get(0)).optional()?;
    if let Some(other) = existing {
        merge(db, id, other)?;
        return Ok(other);
    }
    db.conn.execute("UPDATE people SET name=?2, hidden=0 WHERE id=?1", params![id, name])?;
    Ok(id)
}

pub fn set_hidden(db: &Db, id: i64, hidden: bool) -> Result<()> {
    db.conn.execute("UPDATE people SET hidden=?2 WHERE id=?1", params![id, hidden])?;
    Ok(())
}

/// "Not this person" for their faces in these photos.
pub fn remove_photos(db: &Db, person: i64, photo_ids: &[i64]) -> Result<u64> {
    let tx = db.conn.unchecked_transaction()?;
    let mut n = 0;
    for p in photo_ids {
        let faces: Vec<i64> = tx
            .prepare("SELECT id FROM faces WHERE photo_id=?1 AND person_id=?2")?
            .query_map(params![p, person], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        for f in faces {
            tx.execute("UPDATE faces SET person_id=NULL, confirmed=0 WHERE id=?1", [f])?;
            tx.execute("INSERT OR IGNORE INTO face_not_person(face_id, person_id) VALUES (?1, ?2)", params![f, person])?;
            n += 1;
        }
    }
    tx.commit()?;
    Ok(n)
}

/// Counts for the People screen.
pub fn stats(db: &Db) -> Result<(u64, u64)> {
    let scanned: i64 = db.conn.query_row("SELECT count(*) FROM face_scans WHERE version=?1", [super::VERSION], |r| r.get(0))?;
    let faces: i64 = db.conn.query_row("SELECT count(*) FROM faces", [], |r| r.get(0))?;
    Ok((scanned as u64, faces as u64))
}
