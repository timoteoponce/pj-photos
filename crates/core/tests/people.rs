//! Grouping and the review answers, with made-up faceprints (no models needed).

use pj_photos_core::faces::{embedding_to_blob, people};
use pj_photos_core::{Db, NoProgress};
use rusqlite::params;

/// A unit vector near "identity" `who`, nudged by `jitter`.
fn print(who: usize, jitter: f32) -> Vec<f32> {
    let mut v = vec![0.0f32; 128];
    v[who] = 1.0;
    v[(who + 7 + (jitter * 100.0) as usize) % 128] = jitter;
    let n = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    v.iter().map(|x| x / n).collect()
}

fn photo(db: &Db, n: i64) -> i64 {
    db.conn
        .execute(
            "INSERT INTO photos(rel_path, kind, size, mtime, first_seen, state, hash, taken_at)
             VALUES (?1, 'image', 1, 0, 'now', 'indexed', ?2, ?3)",
            params![format!("p{n}.jpg"), format!("h{n}"), format!("2024-01-{:02}T10:00:00", n % 28 + 1)],
        )
        .unwrap();
    db.conn.last_insert_rowid()
}

fn face(db: &Db, photo: i64, emb: &[f32]) -> i64 {
    db.conn
        .execute(
            "INSERT INTO faces(photo_id, x, y, w, h, score, embedding, crop) VALUES (?1, 0, 0, 0.1, 0.1, 0.9, ?2, 'c.jpg')",
            params![photo, embedding_to_blob(emb)],
        )
        .unwrap();
    db.conn.last_insert_rowid()
}

fn person_of(db: &Db, face: i64) -> Option<i64> {
    db.conn.query_row("SELECT person_id FROM faces WHERE id=?1", [face], |r| r.get(0)).unwrap()
}

#[test]
fn groups_names_and_answers() {
    let tmp = tempfile::tempdir().unwrap();
    let db = Db::open(&tmp.path().join("library.sqlite")).unwrap();

    // Ana in photos 1–5, Ben in 3–6 (photos 3–5 have both), a stranger once.
    let mut ana = vec![];
    let mut ben = vec![];
    for n in 1..=6 {
        let p = photo(&db, n);
        if n <= 5 {
            ana.push(face(&db, p, &print(0, 0.1 + n as f32 * 0.01)));
        }
        if n >= 3 {
            ben.push(face(&db, p, &print(1, 0.1 + n as f32 * 0.01)));
        }
        if n == 6 {
            face(&db, p, &print(2, 0.1));
        }
    }
    let r = people::cluster(&db, &NoProgress).unwrap();
    assert_eq!(r.new_people, 2, "the stranger (1 face) doesn't become a person");
    let (pa, pb) = (person_of(&db, ana[0]).unwrap(), person_of(&db, ben[0]).unwrap());
    assert!(ana.iter().all(|f| person_of(&db, *f) == Some(pa)));
    assert!(ben.iter().all(|f| person_of(&db, *f) == Some(pb)));
    assert_ne!(pa, pb);

    // Naming; a new photo of Ana joins her on the next run.
    assert_eq!(people::set_name(&db, pa, " Ana ").unwrap(), pa);
    let p7 = photo(&db, 7);
    let new_ana = face(&db, p7, &print(0, 0.2));
    people::cluster(&db, &NoProgress).unwrap();
    assert_eq!(person_of(&db, new_ana), Some(pa));

    // "Not Ana" frees the face and it never joins her again.
    people::answer_face(&db, new_ana, pa, false).unwrap();
    people::cluster(&db, &NoProgress).unwrap();
    assert_eq!(person_of(&db, new_ana), None);

    // Using an existing name merges.
    people::set_name(&db, pb, "Ben").unwrap();
    assert_eq!(people::set_name(&db, pb, "ana").unwrap(), pa);
    assert!(ben.iter().all(|f| person_of(&db, *f) == Some(pa)));
    let listed = people::list(&db).unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].name.as_deref(), Some("Ana"));
    assert_eq!(listed[0].photo_ids.len(), 6, "newest first, one entry per photo");
}

#[test]
fn same_person_questions() {
    let tmp = tempfile::tempdir().unwrap();
    let db = Db::open(&tmp.path().join("library.sqlite")).unwrap();
    // Two groups of one person, alike enough to ask about but not to merge
    // on their own (similarity ≈ 0.38), among a crowd of one-off faces that
    // makes the library's average face realistic.
    let vec_of = |parts: &[(usize, f32)]| {
        let mut v = vec![0.0f32; 128];
        for (i, x) in parts {
            v[*i] += x;
        }
        let n = v.iter().map(|x| x * x).sum::<f32>().sqrt();
        v.iter().map(|x| x / n).collect::<Vec<f32>>()
    };
    let mut first = vec![];
    let mut second = vec![];
    for n in 1..=8 {
        let p = photo(&db, n);
        let jitter = (11 + n as usize, 0.05);
        if n <= 4 {
            first.push(face(&db, p, &vec_of(&[(0, 1.0), (10, 0.2), jitter])));
        } else {
            second.push(face(&db, p, &vec_of(&[(10, 1.0), (0, 0.2), jitter])));
        }
    }
    for k in 0..200 {
        let p = photo(&db, 100 + k);
        let sign = if k % 2 == 0 { 1.0 } else { -1.0 };
        face(&db, p, &vec_of(&[(20 + (k as usize % 100), sign)]));
    }
    people::cluster(&db, &NoProgress).unwrap();
    let (a, b) = (person_of(&db, first[0]).unwrap(), person_of(&db, second[0]).unwrap());
    assert_ne!(a, b);
    people::set_name(&db, a, "Ana").unwrap();
    let qs = people::questions(&db, 10).unwrap();
    assert!(matches!(qs.as_slice(), [people::Question::Same { a: x, b: y, .. }] if *x == b && *y == a), "{qs:?}");

    // "No" is remembered.
    people::answer_same(&db, b, a, false).unwrap();
    assert!(people::questions(&db, 10).unwrap().is_empty());
    // "Yes" (asked again another way) merges into the named person.
    assert_eq!(people::answer_same(&db, b, a, true).unwrap(), a);
    assert!(second.iter().all(|f| person_of(&db, *f) == Some(a)));
}
