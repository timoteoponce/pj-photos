//! Places: photos with GPS grouped by the nearest town, named offline from a
//! bundled GeoNames extract (towns of 1,000+ people; CC BY 4.0,
//! <https://www.geonames.org>). No coordinates leave the machine.
//! `scripts/make-places.py` rebuilds `data/places.tsv.gz`.
//!
//! Photos without GPS can get an *estimated* place, stored apart from their
//! own GPS (`place_lat`/`place_lon`, recomputed by [`estimate`]):
//! - **nearby**: a photo with GPS was taken within 3 hours, and every such
//!   photo in that window agrees (within 25 km);
//! - **folder**: the user said the photos in that folder were taken in a
//!   place (answering a [`suggestions`] question, or choosing one).
//!
//! Nothing here touches the photo files or their own GPS.

use crate::db::{now, Db, DATE_FMT};
use anyhow::Result;
use chrono::NaiveDateTime;
use rusqlite::{params, OptionalExtension};
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::sync::LazyLock;

static DATA: &[u8] = include_bytes!("../data/places.tsv.gz");

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Place {
    pub name: String,
    /// State / department / province.
    pub region: String,
    pub country: String,
}

struct Town {
    name: String,
    region: u32,
    lat: f64,
    lon: f64,
}

struct Gazetteer {
    towns: Vec<Town>,
    /// (region name, country name)
    regions: Vec<(String, String)>,
    /// 1°×1° cells → towns in them.
    grid: HashMap<(i32, i32), Vec<u32>>,
}

static GAZETTEER: LazyLock<Gazetteer> = LazyLock::new(|| {
    let mut text = String::new();
    flate2::read::GzDecoder::new(DATA).read_to_string(&mut text).expect("bundled places data");
    let mut countries = HashMap::new();
    let mut g = Gazetteer { towns: Vec::new(), regions: Vec::new(), grid: HashMap::new() };
    for line in text.lines() {
        let f: Vec<&str> = line.split('\t').collect();
        match f[0] {
            "#" => {}
            "C" => {
                for kv in &f[1..] {
                    if let Some((k, v)) = kv.split_once('=') {
                        countries.insert(k.to_string(), v.to_string());
                    }
                }
            }
            "R" if f.len() == 3 => {
                g.regions.push((f[1].to_string(), countries.get(f[2]).cloned().unwrap_or_else(|| f[2].to_string())));
            }
            _ if f.len() == 4 => {
                let (Ok(region), Ok(lat), Ok(lon)) = (f[1].parse::<u32>(), f[2].parse::<i64>(), f[3].parse::<i64>()) else { continue };
                let t = Town { name: f[0].to_string(), region, lat: lat as f64 / 1e4, lon: lon as f64 / 1e4 };
                g.grid.entry(cell(t.lat, t.lon)).or_default().push(g.towns.len() as u32);
                g.towns.push(t);
            }
            _ => {}
        }
    }
    g
});

fn cell(lat: f64, lon: f64) -> (i32, i32) {
    (lat.floor() as i32, lon.floor() as i32)
}

/// Approximate distance in km (fine at town scale).
fn km(lat1: f64, lon1: f64, lat2: f64, lon2: f64) -> f64 {
    let x = (lon2 - lon1).to_radians() * ((lat1 + lat2) / 2.0).to_radians().cos();
    let y = (lat2 - lat1).to_radians();
    (x * x + y * y).sqrt() * 6371.0
}

/// The nearest town within ~100 km, and how far it is.
pub fn nearest(lat: f64, lon: f64) -> Option<(Place, f64)> {
    let g = &*GAZETTEER;
    let (cy, cx) = cell(lat, lon);
    let mut best: Option<(u32, f64)> = None;
    for dy in -1..=1 {
        for dx in -1..=1 {
            for &i in g.grid.get(&(cy + dy, cx + dx)).into_iter().flatten() {
                let t = &g.towns[i as usize];
                let d = km(lat, lon, t.lat, t.lon);
                if best.is_none_or(|(_, b)| d < b) {
                    best = Some((i, d));
                }
            }
        }
    }
    let (i, d) = best?;
    let t = &g.towns[i as usize];
    let (region, country) = g.regions.get(t.region as usize).cloned().unwrap_or_default();
    Some((Place { name: t.name.clone(), region, country }, d))
}

#[derive(Debug, Clone)]
pub struct PlaceGroup {
    pub place: Place,
    /// Centre of the photos.
    pub lat: f64,
    pub lon: f64,
    /// Newest first.
    pub photo_ids: Vec<i64>,
    /// How many of them have an estimated place (no GPS of their own).
    pub estimated: usize,
}

/// Photos with GPS, grouped by nearest town, biggest group first.
pub fn groups(db: &Db) -> Result<Vec<PlaceGroup>> {
    let mut stmt = db.conn.prepare(&format!(
        "SELECT id, {LAT}, {LON}, lat IS NULL FROM photos
         WHERE missing=0 AND quarantine_run IS NULL AND {LAT} IS NOT NULL AND {LON} IS NOT NULL
           AND NOT (abs({LAT}) < 0.001 AND abs({LON}) < 0.001)
         ORDER BY taken_at IS NULL, taken_at DESC"
    ))?;
    let rows: Vec<(i64, f64, f64, bool)> =
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?.collect::<rusqlite::Result<_>>()?;
    let mut by_place: HashMap<Place, (Vec<i64>, f64, f64, usize)> = HashMap::new();
    for (id, lat, lon, estimated) in rows {
        let place = nearest(lat, lon).map(|(p, _)| p).unwrap_or_else(|| Place {
            name: format!("{lat:.2}, {lon:.2}"),
            region: String::new(),
            country: String::new(),
        });
        let e = by_place.entry(place).or_default();
        e.0.push(id);
        e.1 += lat;
        e.2 += lon;
        e.3 += estimated as usize;
    }
    let mut out: Vec<PlaceGroup> = by_place
        .into_iter()
        .map(|(place, (ids, lat, lon, estimated))| {
            let n = ids.len() as f64;
            PlaceGroup { place, lat: lat / n, lon: lon / n, photo_ids: ids, estimated }
        })
        .collect();
    out.sort_by(|a, b| b.photo_ids.len().cmp(&a.photo_ids.len()).then_with(|| a.place.name.cmp(&b.place.name)));
    Ok(out)
}

/// A photo's location: its own GPS, else the estimate.
const LAT: &str = "COALESCE(lat, place_lat)";
const LON: &str = "COALESCE(lon, place_lon)";

/// Photos taken this close in time to one with GPS were probably taken there…
const NEARBY_SECS: i64 = 3 * 3600;
/// …as long as every GPS photo in that window is within this distance.
const NEARBY_KM: f64 = 25.0;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct EstimateReport {
    pub nearby: u64,
    pub folder: u64,
}

fn folder_of(rel: &str) -> &str {
    rel.rsplit_once('/').map(|(d, _)| d).unwrap_or("")
}

fn parse_time(s: &str) -> Option<i64> {
    NaiveDateTime::parse_from_str(s, DATE_FMT).ok().map(|d| d.and_utc().timestamp())
}

/// Recompute every estimated place. Photos with their own GPS are never touched.
pub fn estimate(db: &Db) -> Result<EstimateReport> {
    // (id, folder, time if trusted, own lat/lon)
    type Row = (i64, String, Option<String>, Option<String>, Option<f64>, Option<f64>);
    let rows: Vec<Row> = db
        .conn
        .prepare(
            "SELECT id, rel_path, taken_at, taken_at_source, lat, lon FROM photos
             WHERE missing=0 AND quarantine_run IS NULL AND state='indexed'",
        )?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let has_gps = |lat: Option<f64>, lon: Option<f64>| matches!((lat, lon), (Some(a), Some(b)) if !(a.abs() < 0.001 && b.abs() < 0.001));

    let mut anchors: Vec<(i64, f64, f64)> =
        rows.iter().filter(|r| has_gps(r.4, r.5)).filter_map(|r| Some((parse_time(r.2.as_deref()?)?, r.4?, r.5?))).collect();
    anchors.sort_by_key(|a| a.0);
    let folders: HashMap<String, (f64, f64)> = db
        .conn
        .prepare("SELECT folder, lat, lon FROM folder_places WHERE accepted=1 AND lat IS NOT NULL AND lon IS NOT NULL")?
        .query_map([], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?))))?
        .collect::<rusqlite::Result<_>>()?;

    let mut out: Vec<(i64, f64, f64, &str)> = Vec::new();
    for (id, rel, taken, source, lat, lon) in &rows {
        if lat.is_some() || has_gps(*lat, *lon) {
            continue;
        }
        let t = taken.as_deref().filter(|_| source.as_deref() != Some("mtime")).and_then(parse_time);
        if let Some(found) = t.and_then(|t| nearby(&anchors, t)) {
            out.push((*id, found.0, found.1, "nearby"));
        } else if let Some(&(a, b)) = folders.get(folder_of(rel)) {
            out.push((*id, a, b, "folder"));
        }
    }
    let tx = db.conn.unchecked_transaction()?;
    tx.execute("UPDATE photos SET place_lat=NULL, place_lon=NULL, place_source=NULL WHERE place_source IS NOT NULL", [])?;
    let mut report = EstimateReport::default();
    {
        let mut st = tx.prepare("UPDATE photos SET place_lat=?2, place_lon=?3, place_source=?4 WHERE id=?1 AND lat IS NULL")?;
        for (id, a, b, src) in &out {
            st.execute(params![id, a, b, src])?;
            if *src == "nearby" {
                report.nearby += 1
            } else {
                report.folder += 1
            }
        }
    }
    tx.commit()?;
    Ok(report)
}

/// The GPS photo nearest in time, if all within the window agree.
fn nearby(anchors: &[(i64, f64, f64)], t: i64) -> Option<(f64, f64)> {
    let lo = anchors.partition_point(|a| a.0 < t - NEARBY_SECS);
    let hi = anchors.partition_point(|a| a.0 <= t + NEARBY_SECS);
    let w = &anchors[lo..hi];
    let first = w.first()?;
    if w.iter().any(|a| km(first.1, first.2, a.1, a.2) > NEARBY_KM) {
        return None;
    }
    let best = w.iter().min_by_key(|a| (a.0 - t).abs())?;
    Some((best.1, best.2))
}

// ---------- folder suggestions ----------

#[derive(Debug, Clone, PartialEq)]
pub enum Reason {
    /// The folder's name is the place's name.
    FolderName,
    /// This many of the folder's located photos were taken there.
    MostPhotos(usize),
}

#[derive(Debug, Clone)]
pub struct Suggestion {
    pub folder: String,
    /// Photos in the folder with no place yet.
    pub unplaced: usize,
    pub place: Place,
    pub lat: f64,
    pub lon: f64,
    pub reason: Reason,
}

/// A town found by name.
#[derive(Debug, Clone)]
pub struct Found {
    pub place: Place,
    pub lat: f64,
    pub lon: f64,
}

/// Lowercase ASCII-ish text for matching names ("Potosí" → "potosi").
fn fold(s: &str) -> String {
    s.chars()
        .flat_map(|c| c.to_lowercase())
        .map(|c| match c {
            'á' | 'à' | 'â' | 'ä' | 'ã' | 'å' => 'a',
            'é' | 'è' | 'ê' | 'ë' => 'e',
            'í' | 'ì' | 'î' | 'ï' => 'i',
            'ó' | 'ò' | 'ô' | 'ö' | 'õ' => 'o',
            'ú' | 'ù' | 'û' | 'ü' => 'u',
            'ñ' => 'n',
            'ç' => 'c',
            _ => c,
        })
        .collect()
}

/// Words in folder names that are never places (even if a town has the name).
const NOT_PLACES: &[&str] = &[
    "boda",
    "wedding",
    "cumple",
    "birthday",
    "familia",
    "family",
    "madre",
    "mama",
    "mothers",
    "dia",
    "day",
    "new",
    "years",
    "eve",
    "vacations",
    "vacaciones",
    "summer",
    "winter",
    "photos",
    "google",
    "library",
    "pictures",
    "uploads",
    "admin",
    "phone",
    "camera",
    "whatsapp",
    "images",
    "trip",
    "viaje",
    "fotos",
    "january",
    "february",
    "march",
    "april",
    "may",
    "june",
    "july",
    "august",
    "september",
    "october",
    "november",
    "december",
    "enero",
    "febrero",
    "marzo",
    "abril",
    "mayo",
    "junio",
    "julio",
    "agosto",
    "septiembre",
    "octubre",
    "noviembre",
    "diciembre",
    "dic",
    "refugio",
];

/// Towns named like part of a folder name, in the given countries.
fn named_in(folder_name: &str, countries: &HashSet<String>) -> Vec<(u32, String)> {
    let words: Vec<String> = fold(folder_name)
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty() && !w.chars().all(|c| c.is_ascii_digit()))
        .map(String::from)
        .collect();
    let mut phrases = Vec::new();
    for n in (1..=3).rev() {
        for w in words.windows(n) {
            if n == 1 && (w[0].len() < 4 || NOT_PLACES.contains(&w[0].as_str())) {
                continue;
            }
            phrases.push(w.join(" "));
            if n > 1 {
                phrases.push(w.concat());
            }
        }
    }
    let g = &*GAZETTEER;
    let mut out = Vec::new();
    for p in phrases {
        for (i, t) in g.towns.iter().enumerate() {
            if fold(&t.name) == p {
                let country = &g.regions.get(t.region as usize).map(|r| r.1.clone()).unwrap_or_default();
                if countries.contains(country) {
                    out.push((i as u32, p.clone()));
                }
            }
        }
        if !out.is_empty() {
            break; // the longest matching phrase wins
        }
    }
    out
}

fn place_of(i: u32) -> Found {
    let g = &*GAZETTEER;
    let t = &g.towns[i as usize];
    let (region, country) = g.regions.get(t.region as usize).cloned().unwrap_or_default();
    Found { place: Place { name: t.name.clone(), region, country }, lat: t.lat, lon: t.lon }
}

/// "Were the photos in this folder taken in …?" for folders the user hasn't
/// answered, with at least a few photos that have no place. Biggest first.
pub fn suggestions(db: &Db) -> Result<Vec<Suggestion>> {
    let answered: HashSet<String> =
        db.conn.prepare("SELECT folder FROM folder_places")?.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    // (path, trusted date, lat, lon, has its own GPS)
    type Row = (String, Option<String>, Option<f64>, Option<f64>, bool);
    let rows: Vec<Row> = db
        .conn
        .prepare(&format!(
            "SELECT rel_path, CASE WHEN taken_at_source='mtime' THEN NULL ELSE taken_at END, {LAT}, {LON}, lat IS NOT NULL
             FROM photos WHERE missing=0 AND quarantine_run IS NULL AND state='indexed'"
        ))?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?
        .collect::<rusqlite::Result<_>>()?;

    // Countries the library's own GPS photos are in: names are only matched there.
    let mut countries = HashSet::new();
    let mut seen_cells = HashSet::new();
    for (_, _, lat, lon, own) in &rows {
        if let (true, Some(a), Some(b)) = (own, lat, lon) {
            if seen_cells.insert(((a * 10.0) as i64, (b * 10.0) as i64)) {
                if let Some((p, _)) = nearest(*a, *b) {
                    countries.insert(p.country);
                }
            }
        }
    }

    struct F {
        unplaced: usize,
        times: Vec<i64>,
        towns: HashMap<Place, (usize, f64, f64)>,
        located: usize,
    }
    let mut by_folder: HashMap<&str, F> = HashMap::new();
    for (rel, taken, lat, lon, _) in &rows {
        let f = by_folder.entry(folder_of(rel)).or_insert_with(|| F { unplaced: 0, times: vec![], towns: HashMap::new(), located: 0 });
        if let Some(t) = taken.as_deref().and_then(parse_time) {
            f.times.push(t);
        }
        match (lat, lon) {
            (Some(a), Some(b)) => {
                f.located += 1;
                if let Some((p, _)) = nearest(*a, *b) {
                    let e = f.towns.entry(p).or_insert((0, 0.0, 0.0));
                    e.0 += 1;
                    e.1 += a;
                    e.2 += b;
                }
            }
            _ => f.unplaced += 1,
        }
    }

    let mut out = Vec::new();
    for (folder, mut f) in by_folder {
        if folder.is_empty() || f.unplaced < 3 || answered.contains(folder) {
            continue;
        }
        // Most located photos in one town, and the folder is one event (a month at most).
        f.times.sort_unstable();
        let one_event = f.times.len() >= 3 && {
            let (a, b) = (f.times[f.times.len() / 20], f.times[f.times.len() - 1 - f.times.len() / 20]);
            b - a <= 31 * 86_400
        };
        let top = f.towns.iter().max_by_key(|(_, v)| v.0).map(|(p, v)| (p.clone(), *v));
        if let Some((place, (n, a, b))) = top.filter(|(_, v)| one_event && v.0 >= 3 && v.0 * 4 >= f.located * 3) {
            out.push(Suggestion {
                folder: folder.to_string(),
                unplaced: f.unplaced,
                place,
                lat: a / n as f64,
                lon: b / n as f64,
                reason: Reason::MostPhotos(n),
            });
            continue;
        }
        let name = folder.rsplit('/').next().unwrap_or(folder);
        let found = named_in(name, &countries);
        // Several towns with the name: only when they're the same place in effect.
        let distinct: HashSet<(String, String)> = found
            .iter()
            .map(|(i, _)| {
                let p = place_of(*i).place;
                (p.region, p.country)
            })
            .collect();
        if let (Some((i, _)), 1) = (found.first(), distinct.len()) {
            let p = place_of(*i);
            out.push(Suggestion {
                folder: folder.to_string(),
                unplaced: f.unplaced,
                place: p.place,
                lat: p.lat,
                lon: p.lon,
                reason: Reason::FolderName,
            });
        }
    }
    out.sort_by(|a, b| b.unplaced.cmp(&a.unplaced).then_with(|| a.folder.cmp(&b.folder)));
    Ok(out)
}

/// Folders with photos that have no place, biggest first: (folder, unplaced, total).
pub fn unplaced_folders(db: &Db) -> Result<Vec<(String, usize, usize)>> {
    let rows: Vec<(String, bool)> = db
        .conn
        .prepare(&format!("SELECT rel_path, {LAT} IS NULL FROM photos WHERE missing=0 AND quarantine_run IS NULL AND state='indexed'"))?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut m: HashMap<&str, (usize, usize)> = HashMap::new();
    for (rel, unplaced) in &rows {
        let e = m.entry(folder_of(rel)).or_default();
        e.0 += *unplaced as usize;
        e.1 += 1;
    }
    let mut out: Vec<_> = m.into_iter().filter(|(f, (u, _))| !f.is_empty() && *u > 0).map(|(f, (u, t))| (f.to_string(), u, t)).collect();
    out.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    Ok(out)
}

/// The user's answer for a folder: `Some(place)` = its photos were taken
/// there; `None` = don't suggest a place for it. Estimates are recomputed.
pub fn set_folder_place(db: &Db, folder: &str, place: Option<&Found>) -> Result<EstimateReport> {
    db.conn.execute(
        "INSERT OR REPLACE INTO folder_places(folder, accepted, name, region, country, lat, lon, decided_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            folder,
            place.is_some(),
            place.map(|p| &p.place.name),
            place.map(|p| &p.place.region),
            place.map(|p| &p.place.country),
            place.map(|p| p.lat),
            place.map(|p| p.lon),
            now()
        ],
    )?;
    estimate(db)
}

/// Forget the answer for a folder (it can be suggested again).
pub fn clear_folder_place(db: &Db, folder: &str) -> Result<EstimateReport> {
    db.conn.execute("DELETE FROM folder_places WHERE folder=?1", [folder])?;
    estimate(db)
}

/// The place set for a folder, if any.
pub fn folder_place(db: &Db, folder: &str) -> Result<Option<Found>> {
    Ok(db
        .conn
        .query_row("SELECT name, region, country, lat, lon FROM folder_places WHERE folder=?1 AND accepted=1", [folder], |r| {
            Ok(Found { place: Place { name: r.get(0)?, region: r.get(1)?, country: r.get(2)? }, lat: r.get(3)?, lon: r.get(4)? })
        })
        .optional()?)
}

/// Towns whose name matches `query` (exact, then starting with, then
/// containing), towns in `prefer` countries first.
pub fn search(query: &str, prefer: &HashSet<String>, limit: usize) -> Vec<Found> {
    let q = fold(query.trim());
    if q.len() < 2 {
        return vec![];
    }
    let g = &*GAZETTEER;
    let mut hits: Vec<(u8, bool, u32)> = Vec::new();
    for (i, t) in g.towns.iter().enumerate() {
        let n = fold(&t.name);
        let rank = if n == q {
            0
        } else if n.starts_with(&q) {
            1
        } else if n.contains(&q) {
            2
        } else {
            continue;
        };
        let country = g.regions.get(t.region as usize).map(|r| r.1.as_str()).unwrap_or("");
        hits.push((rank, !prefer.contains(country), i as u32));
    }
    hits.sort_by(|a, b| (a.0, a.1).cmp(&(b.0, b.1)).then_with(|| g.towns[a.2 as usize].name.len().cmp(&g.towns[b.2 as usize].name.len())));
    hits.into_iter().take(limit).map(|(_, _, i)| place_of(i)).collect()
}

/// Countries the library's own GPS photos are in.
pub fn home_countries(db: &Db) -> Result<HashSet<String>> {
    let mut st = db
        .conn
        .prepare("SELECT DISTINCT round(lat, 1), round(lon, 1) FROM photos WHERE lat IS NOT NULL AND lon IS NOT NULL AND missing=0")?;
    let cells: Vec<(f64, f64)> = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
    Ok(cells.into_iter().filter_map(|(a, b)| nearest(a, b).map(|(p, _)| p.country)).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_known_places() {
        let (p, d) = nearest(-17.7833, -63.1821).unwrap(); // Santa Cruz de la Sierra
        assert!(p.name.contains("Santa Cruz"), "{p:?}");
        assert_eq!(p.country, "Bolivia");
        assert!(d < 10.0);
        let (p, _) = nearest(48.8584, 2.2945).unwrap(); // Eiffel Tower
        assert_eq!(p.country, "France");
        assert!(nearest(0.0, -140.0).is_none(), "middle of the Pacific");
    }

    #[test]
    fn nearby_needs_agreement() {
        let a = [(0, -17.78, -63.18), (3600, -17.79, -63.19)];
        assert!(nearby(&a, 1800).is_some());
        assert!(nearby(&a, 20_000).is_none(), "too far in time");
        let b = [(0, -17.78, -63.18), (3600, -19.03, -65.26)]; // Santa Cruz, then Sucre
        assert!(nearby(&b, 1800).is_none(), "the GPS photos disagree");
    }

    #[test]
    fn finds_towns_in_folder_names() {
        let bo: HashSet<String> = ["Bolivia".to_string()].into();
        let f = named_in("2022-sucre", &bo);
        assert_eq!(place_of(f[0].0).place.region, "Chuquisaca Department");
        assert!(!named_in("2021-dic-yacuiba", &bo).is_empty());
        assert!(named_in("2021-wedding", &bo).is_empty());
        assert!(named_in("2022-sucre", &HashSet::new()).is_empty(), "only in the library's countries");
        assert_eq!(search("samaip", &bo, 5)[0].place.name, "Samaipata");
    }
}
