//! Look-back collections, computed from capture dates (nothing stored):
//! - "N years ago": photos from this week in each earlier year;
//! - a daily rotating pick of past events (dated folders such as
//!   `2023-refugio-volcanes`) and busy months.
//!
//! Only trustworthy dates count: file-time guesses are left out.

use crate::db::{Db, DATE_FMT};
use anyhow::Result;
use chrono::{Datelike, Duration, NaiveDate, NaiveDateTime};
use std::collections::BTreeMap;

#[derive(Debug, Clone)]
pub struct Memory {
    /// Stable id for the UI (e.g. `ago-2021`, `event-2023-uli`, `month-2022-05`).
    pub key: String,
    pub title: String,
    pub subtitle: String,
    /// Oldest first.
    pub photo_ids: Vec<i64>,
}

/// Days either side of today that still count as "this week".
const WEEK: i64 = 3;
const MIN_PHOTOS: usize = 3;
const PICKS: usize = 6;

struct Row {
    id: i64,
    at: NaiveDateTime,
    folder: String,
}

pub fn memories(db: &Db, today: NaiveDate) -> Result<Vec<Memory>> {
    let rows = load(db)?;
    let mut out = years_ago(&rows, today);
    out.extend(revisit(&rows, today));
    Ok(out)
}

fn load(db: &Db) -> Result<Vec<Row>> {
    let mut stmt = db.conn.prepare(
        "SELECT id, taken_at, rel_path FROM photos
         WHERE missing=0 AND quarantine_run IS NULL AND taken_at IS NOT NULL
           AND taken_at_source IN ('exif','filename')
         ORDER BY taken_at",
    )?;
    let rows = stmt
        .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))?
        .filter_map(|r| r.ok())
        .filter_map(|(id, at, path)| {
            let at = NaiveDateTime::parse_from_str(&at, DATE_FMT).ok()?;
            let folder = path.split_once('/').map(|(f, _)| f.to_string()).unwrap_or_default();
            let name = path.rsplit('/').next().unwrap_or_default();
            // Screenshots aren't memories.
            (folder != "Screenshots" && !name.starts_with("Screenshot")).then_some(Row { id, at, folder })
        })
        .collect();
    Ok(rows)
}

/// The same calendar day in another year (29 Feb → 28 Feb).
fn in_year(d: NaiveDate, year: i32) -> NaiveDate {
    d.with_year(year).or_else(|| NaiveDate::from_ymd_opt(year, d.month(), 28)).unwrap_or(d)
}

fn years_ago(rows: &[Row], today: NaiveDate) -> Vec<Memory> {
    let Some(first) = rows.first() else { return Vec::new() };
    let mut out = Vec::new();
    for year in (first.at.year()..today.year()).rev() {
        let centre = in_year(today, year);
        let (from, to) = (centre - Duration::days(WEEK), centre + Duration::days(WEEK));
        let ids: Vec<i64> = rows.iter().filter(|r| (from..=to).contains(&r.at.date())).map(|r| r.id).collect();
        if ids.len() < MIN_PHOTOS {
            continue;
        }
        let n = today.year() - year;
        out.push(Memory {
            key: format!("ago-{year}"),
            title: if n == 1 { "1 year ago".into() } else { format!("{n} years ago") },
            subtitle: format!("This week in {year} · {} photos", ids.len()),
            photo_ids: ids,
        });
    }
    out
}

/// "2023-refugio-volcanes" → Some("Refugio volcanes"); "2025-09" or "Library" → None.
fn event_name(folder: &str) -> Option<String> {
    let rest = folder.strip_prefix(|c: char| c.is_ascii_digit())?;
    let rest = rest.trim_start_matches(|c: char| c.is_ascii_digit() || matches!(c, '-' | '_' | ' '));
    if !folder.get(..4)?.chars().all(|c| c.is_ascii_digit()) || !rest.chars().any(char::is_alphabetic) {
        return None;
    }
    let words = rest.replace(['-', '_'], " ");
    let mut c = words.trim().chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect())
}

fn revisit(rows: &[Row], today: NaiveDate) -> Vec<Memory> {
    let this_month = today.format("%Y-%m").to_string();
    let mut events: BTreeMap<String, Vec<&Row>> = BTreeMap::new();
    let mut months: BTreeMap<String, Vec<&Row>> = BTreeMap::new();
    for r in rows {
        if event_name(&r.folder).is_some() {
            events.entry(r.folder.clone()).or_default().push(r);
        }
        months.entry(r.at.format("%Y-%m").to_string()).or_default().push(r);
    }
    let mut candidates: Vec<Memory> = events
        .into_iter()
        .filter(|(_, v)| v.len() >= 10)
        .map(|(folder, v)| Memory {
            key: format!("event-{folder}"),
            title: event_name(&folder).unwrap_or_else(|| folder.clone()),
            subtitle: format!("{} · {} photos", span(&v), v.len()),
            photo_ids: v.iter().map(|r| r.id).collect(),
        })
        .collect();
    candidates.extend(months.into_iter().filter(|(m, v)| v.len() >= 30 && *m != this_month).map(|(m, v)| Memory {
        key: format!("month-{m}"),
        title: v[0].at.format("%B %Y").to_string(),
        subtitle: format!("{} photos", v.len()),
        photo_ids: v.iter().map(|r| r.id).collect(),
    }));

    // A different, stable pick each day.
    let mut seed = today.num_days_from_ce() as u64 ^ 0x9E37_79B9_7F4A_7C15;
    let mut picks = Vec::new();
    while picks.len() < PICKS && !candidates.is_empty() {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        picks.push(candidates.swap_remove((seed >> 33) as usize % candidates.len()));
    }
    picks
}

fn span(v: &[&Row]) -> String {
    let (a, b) = (v[0].at, v[v.len() - 1].at);
    if a.format("%Y-%m").to_string() == b.format("%Y-%m").to_string() {
        a.format("%B %Y").to_string()
    } else if a.year() == b.year() {
        format!("{} – {}", a.format("%b"), b.format("%b %Y"))
    } else {
        format!("{} – {}", a.format("%b %Y"), b.format("%b %Y"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn event_names() {
        assert_eq!(event_name("2023-refugio-volcanes").as_deref(), Some("Refugio volcanes"));
        assert_eq!(event_name("2021-mirtha-toro toro").as_deref(), Some("Mirtha toro toro"));
        assert_eq!(event_name("2023 Ninfa y descendencia").as_deref(), Some("Ninfa y descendencia"));
        assert_eq!(event_name("2025-09"), None);
        assert_eq!(event_name("2026"), None);
        assert_eq!(event_name("Library"), None);
        assert_eq!(event_name("mirtha_2019_03"), None);
    }

    fn row(id: i64, s: &str, folder: &str) -> Row {
        Row { id, at: NaiveDateTime::parse_from_str(s, DATE_FMT).unwrap(), folder: folder.into() }
    }

    #[test]
    fn years_ago_uses_the_week_around_today() {
        let rows = vec![
            row(1, "2021-12-01T10:00:00", "a"),
            row(2, "2021-12-04T10:00:00", "a"),
            row(3, "2021-12-05T10:00:00", "a"),
            row(4, "2021-12-06T10:00:00", "a"), // 4 days off: outside
            row(5, "2024-12-02T10:00:00", "a"), // only 1 photo that year
        ];
        let m = years_ago(&rows, NaiveDate::from_ymd_opt(2026, 12, 2).unwrap());
        assert_eq!(m.len(), 1);
        assert_eq!(m[0].title, "5 years ago");
        assert_eq!(m[0].photo_ids, [1, 2, 3]);
    }

    #[test]
    fn leap_day_maps_to_28_feb() {
        assert_eq!(in_year(NaiveDate::from_ymd_opt(2024, 2, 29).unwrap(), 2023), NaiveDate::from_ymd_opt(2023, 2, 28).unwrap());
    }
}
