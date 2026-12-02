//! Places: photos with GPS grouped by the nearest town, named offline from a
//! bundled GeoNames extract (towns of 1,000+ people; CC BY 4.0,
//! <https://www.geonames.org>). No coordinates leave the machine.
//! `scripts/make-places.py` rebuilds `data/places.tsv.gz`.

use crate::db::Db;
use anyhow::Result;
use std::collections::HashMap;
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
}

/// Photos with GPS, grouped by nearest town, biggest group first.
pub fn groups(db: &Db) -> Result<Vec<PlaceGroup>> {
    let mut stmt = db.conn.prepare(
        "SELECT id, lat, lon FROM photos
         WHERE missing=0 AND quarantine_run IS NULL AND lat IS NOT NULL AND lon IS NOT NULL
           AND NOT (abs(lat) < 0.001 AND abs(lon) < 0.001)
         ORDER BY taken_at IS NULL, taken_at DESC",
    )?;
    let rows: Vec<(i64, f64, f64)> = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<rusqlite::Result<_>>()?;
    let mut by_place: HashMap<Place, (Vec<i64>, f64, f64)> = HashMap::new();
    for (id, lat, lon) in rows {
        let place = nearest(lat, lon).map(|(p, _)| p).unwrap_or_else(|| Place {
            name: format!("{lat:.2}, {lon:.2}"),
            region: String::new(),
            country: String::new(),
        });
        let e = by_place.entry(place).or_default();
        e.0.push(id);
        e.1 += lat;
        e.2 += lon;
    }
    let mut out: Vec<PlaceGroup> = by_place
        .into_iter()
        .map(|(place, (ids, lat, lon))| {
            let n = ids.len() as f64;
            PlaceGroup { place, lat: lat / n, lon: lon / n, photo_ids: ids }
        })
        .collect();
    out.sort_by(|a, b| b.photo_ids.len().cmp(&a.photo_ids.len()).then_with(|| a.place.name.cmp(&b.place.name)));
    Ok(out)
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
}
