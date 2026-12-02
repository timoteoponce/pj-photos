use super::hamming::HammingIndex;
use super::keeper::better;
use super::{DupKind, DupeOptions, Group, PhotoInfo};
use crate::db::DATE_FMT;
use crate::thumbs::ThumbStore;
use chrono::NaiveDateTime;
use std::collections::{BTreeMap, HashMap, HashSet};

pub fn find_groups(photos: &[PhotoInfo], opts: &DupeOptions, thumbs: Option<&ThumbStore>) -> Vec<Group> {
    let mut groups = Vec::new();

    // 1. Exact copies. Afterwards each distinct hash is represented by its keeper.
    let mut by_hash: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for (i, p) in photos.iter().enumerate() {
        by_hash.entry(p.hash.as_str()).or_default().push(i);
    }
    let mut reps: Vec<usize> = Vec::with_capacity(by_hash.len());
    for idxs in by_hash.values() {
        let keeper = *idxs.iter().max_by(|&&a, &&b| better(&photos[a], &photos[b])).unwrap();
        reps.push(keeper);
        if idxs.len() > 1 {
            let n = idxs.len();
            groups.push(make_group(
                DupKind::Exact,
                photos,
                idxs,
                keeper,
                format!("{n} identical files; keeping the copy in the best-named folder"),
            ));
        }
    }

    // 2. RAW+JPEG of the same shot: keep the JPEG.
    let mut consumed: HashSet<usize> = HashSet::new();
    let mut by_stem: HashMap<(String, String), Vec<usize>> = HashMap::new();
    for &i in &reps {
        let p = &photos[i];
        let stem = p.file_name().rsplit_once('.').map(|(s, _)| s).unwrap_or(p.file_name());
        by_stem.entry((p.folder().to_lowercase(), stem.to_lowercase())).or_default().push(i);
    }
    let mut stems: Vec<_> = by_stem.into_iter().filter(|(_, v)| v.len() > 1).collect();
    stems.sort_by(|a, b| a.0.cmp(&b.0));
    for (_, idxs) in stems {
        let raws: Vec<usize> = idxs.iter().copied().filter(|&i| photos[i].kind == "raw").collect();
        let jpgs: Vec<usize> = idxs.iter().copied().filter(|&i| photos[i].kind == "image").collect();
        let Some(&jpg) = jpgs.iter().max_by(|&&a, &&b| better(&photos[a], &photos[b])) else {
            continue;
        };
        let same_shot: Vec<usize> = raws
            .into_iter()
            .filter(|&r| match (photos[r].taken_at.as_deref(), photos[jpg].taken_at.as_deref()) {
                (Some(a), Some(b))
                    if photos[r].taken_at_source.as_deref() == Some("exif") && photos[jpg].taken_at_source.as_deref() == Some("exif") =>
                {
                    secs_between(a, b).is_some_and(|s| s <= 2)
                }
                _ => true,
            })
            .collect();
        if same_shot.is_empty() {
            continue;
        }
        consumed.extend(&same_shot);
        let mut members = vec![jpg];
        members.extend(same_shot);
        groups.push(make_group(DupKind::RawJpeg, photos, &members, jpg, "RAW + JPEG of the same shot; keeping the JPEG".into()));
    }

    // 3. Re-shares: a smaller or metadata-stripped copy of the same picture.
    let candidates: Vec<usize> =
        reps.iter().copied().filter(|i| !consumed.contains(i) && photos[*i].phash.is_some() && photos[*i].kind != "video").collect();
    let mut index = HammingIndex::new(opts.reshare_max_distance);
    for &i in &candidates {
        index.insert(photos[i].phash.unwrap());
    }
    let mut uf = UnionFind::new(candidates.len());
    for (k, &i) in candidates.iter().enumerate() {
        for k2 in index.later_neighbours(k) {
            if is_reshare_pair(&photos[i], &photos[candidates[k2]]) {
                uf.union(k, k2);
            }
        }
    }
    let mut in_reshare: HashSet<usize> = HashSet::new();
    for comp in uf.components() {
        let members: Vec<usize> = comp.into_iter().map(|k| candidates[k]).collect();
        let keeper = *members.iter().max_by(|&&a, &&b| original_first(&photos[a], &photos[b])).unwrap();
        in_reshare.extend(members.iter().copied().filter(|&m| m != keeper));
        let n = members.len() - 1;
        groups.push(make_group(
            DupKind::Reshare,
            photos,
            &members,
            keeper,
            format!("{n} smaller/re-saved cop{} of the same picture; keeping the original", if n == 1 { "y" } else { "ies" }),
        ));
    }

    // 4. Bursts: same camera, seconds apart, near-identical frames. Review only.
    let mut by_camera: HashMap<String, Vec<(NaiveDateTime, usize)>> = HashMap::new();
    for &i in &reps {
        let p = &photos[i];
        if consumed.contains(&i) || in_reshare.contains(&i) || p.phash.is_none() || p.taken_at_source.as_deref() != Some("exif") {
            continue;
        }
        if let (Some(cam), Some(t)) = (p.camera_key(), p.taken_at.as_deref().and_then(parse_dt)) {
            by_camera.entry(cam).or_default().push((t, i));
        }
    }
    let mut cams: Vec<_> = by_camera.into_iter().collect();
    cams.sort_by(|a, b| a.0.cmp(&b.0));
    for (_, mut shots) in cams {
        shots.sort();
        let mut run: Vec<usize> = Vec::new();
        let flush = |run: &mut Vec<usize>, groups: &mut Vec<Group>| {
            if run.len() > 1 {
                let sharp: Vec<(usize, f64)> = run
                    .iter()
                    .map(|&i| (i, photos[i].sharpness.or_else(|| thumbs.and_then(|t| sharpness(t, &photos[i].hash))).unwrap_or(0.0)))
                    .collect();
                let keeper = sharp.iter().max_by(|a, b| a.1.total_cmp(&b.1).then_with(|| better(&photos[a.0], &photos[b.0]))).unwrap().0;
                let n = run.len();
                groups.push(make_group(
                    DupKind::Burst,
                    photos,
                    run,
                    keeper,
                    format!("{n} near-identical shots seconds apart; suggesting the sharpest"),
                ));
            }
            run.clear();
        };
        for &(t, i) in &shots {
            if let Some(&prev) = run.last() {
                let pt = parse_dt(photos[prev].taken_at.as_deref().unwrap()).unwrap();
                let close_in_time = (t - pt).num_seconds() <= opts.burst_max_gap_secs;
                let looks_same = crate::hashing::hamming(photos[prev].phash.unwrap(), photos[i].phash.unwrap()) <= opts.burst_max_distance;
                if !(close_in_time && looks_same) {
                    flush(&mut run, &mut groups);
                }
            }
            run.push(i);
        }
        flush(&mut run, &mut groups);
    }

    groups
}

/// Two look-alikes are a re-share only if one is plausibly derived from the
/// other (resized, or camera metadata stripped, or an identical-moment re-save
/// filed elsewhere). Two camera originals from the same folder are a burst.
fn is_reshare_pair(a: &PhotoInfo, b: &PhotoInfo) -> bool {
    if a.kind == "raw" && b.kind == "raw" {
        return false; // nobody re-saves RAWs; these are separate exposures
    }
    let (pa, pb) = (a.pixels(), b.pixels());
    let resized = pa.min(pb) > 0 && (pa.min(pb) as f64) < 0.9 * pa.max(pb) as f64;
    let stripped = a.has_camera() != b.has_camera();
    let both_exif = a.taken_at_source.as_deref() == Some("exif") && b.taken_at_source.as_deref() == Some("exif");
    if both_exif {
        let gap = match (a.taken_at.as_deref(), b.taken_at.as_deref()) {
            (Some(ta), Some(tb)) => secs_between(ta, tb),
            _ => None,
        };
        if gap.is_none_or(|s| s > 2) {
            return false; // different moments
        }
        if !resized && !stripped {
            // Same camera, same size, same second: a burst if side by side,
            // a re-saved copy if it lives in another folder.
            return gap == Some(0) && a.folder() != b.folder();
        }
    }
    resized || stripped
}

/// Prefer the camera original: has camera EXIF, then most pixels, then
/// largest file, then folder/name quality.
fn original_first(a: &PhotoInfo, b: &PhotoInfo) -> std::cmp::Ordering {
    a.has_camera().cmp(&b.has_camera()).then(a.pixels().cmp(&b.pixels())).then(a.size.cmp(&b.size)).then_with(|| better(a, b))
}

fn make_group(kind: DupKind, photos: &[PhotoInfo], idxs: &[usize], keeper: usize, reason: String) -> Group {
    let mut members: Vec<PhotoInfo> = Vec::with_capacity(idxs.len());
    members.push(photos[keeper].clone());
    let mut rest: Vec<&PhotoInfo> = idxs.iter().filter(|&&i| i != keeper).map(|&i| &photos[i]).collect();
    rest.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    members.extend(rest.into_iter().cloned());
    let mut hashes: Vec<&str> = members.iter().map(|m| m.hash.as_str()).collect();
    hashes.sort();
    hashes.dedup();
    let key = format!("{}:{}", kind.as_str(), hashes.join(","));
    Group { kind, keeper: photos[keeper].id, members, reason, key }
}

fn parse_dt(s: &str) -> Option<NaiveDateTime> {
    NaiveDateTime::parse_from_str(s, DATE_FMT).ok()
}

fn secs_between(a: &str, b: &str) -> Option<i64> {
    Some((parse_dt(a)? - parse_dt(b)?).num_seconds().abs())
}

/// Variance of the Laplacian on the thumbnail: higher = sharper.
fn sharpness(thumbs: &ThumbStore, hash: &str) -> Option<f64> {
    let img = image::open(thumbs.path_for(hash)).ok()?.to_luma8();
    let (w, h) = img.dimensions();
    if w < 3 || h < 3 {
        return None;
    }
    let px = |x: u32, y: u32| img.get_pixel(x, y)[0] as f64;
    let (mut sum, mut sq, mut n) = (0.0, 0.0, 0.0);
    for y in 1..h - 1 {
        for x in 1..w - 1 {
            let l = px(x - 1, y) + px(x + 1, y) + px(x, y - 1) + px(x, y + 1) - 4.0 * px(x, y);
            sum += l;
            sq += l * l;
            n += 1.0;
        }
    }
    let mean = sum / n;
    Some(sq / n - mean * mean)
}

struct UnionFind {
    parent: Vec<usize>,
    linked: Vec<bool>,
}

impl UnionFind {
    fn new(n: usize) -> Self {
        Self { parent: (0..n).collect(), linked: vec![false; n] }
    }
    fn find(&mut self, x: usize) -> usize {
        let mut r = x;
        while self.parent[r] != r {
            r = self.parent[r];
        }
        let mut c = x;
        while self.parent[c] != r {
            let next = self.parent[c];
            self.parent[c] = r;
            c = next;
        }
        r
    }
    fn union(&mut self, a: usize, b: usize) {
        let (ra, rb) = (self.find(a), self.find(b));
        self.linked[a] = true;
        self.linked[b] = true;
        if ra != rb {
            self.parent[ra.max(rb)] = ra.min(rb);
        }
    }
    /// Connected sets of size > 1, in index order.
    fn components(&mut self) -> Vec<Vec<usize>> {
        let mut by_root: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        for i in 0..self.parent.len() {
            if self.linked[i] {
                let r = self.find(i);
                by_root.entry(r).or_default().push(i);
            }
        }
        by_root.into_values().filter(|v| v.len() > 1).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[allow(clippy::too_many_arguments)]
    fn photo(id: i64, path: &str, kind: &str, hash: &str, phash: i64, px: (u32, u32), taken: Option<&str>, cam: bool) -> PhotoInfo {
        PhotoInfo {
            id,
            rel_path: path.into(),
            kind: kind.into(),
            size: (px.0 * px.1) as i64 / 3,
            hash: hash.into(),
            phash: Some(phash),
            dhash: Some(phash),
            width: Some(px.0),
            height: Some(px.1),
            taken_at: taken.map(Into::into),
            taken_at_source: taken.map(|_| if cam { "exif" } else { "filename" }.into()),
            camera_make: cam.then(|| "Canon".into()),
            camera_model: cam.then(|| "PowerShot G7 X Mark II".into()),
            camera_serial: cam.then(|| "1".into()),
            first_seen: "2026-01-01T00:00:00Z".into(),
            sharpness: None,
        }
    }

    const FULL: (u32, u32) = (5472, 3648);
    const WA: (u32, u32) = (1600, 1067);

    fn kinds(groups: &[Group]) -> Vec<(DupKind, Vec<i64>, i64)> {
        groups.iter().map(|g| (g.kind, g.members.iter().map(|m| m.id).collect(), g.keeper)).collect()
    }

    #[test]
    fn each_rule_on_its_own_case() {
        let t = Some("2025-09-25T13:25:48");
        let photos = vec![
            // exact: same bytes in event folder and in uploads/
            photo(1, "2021-wedding/IMG_0001.JPG", "image", "h1", 0x0F0F, FULL, t, true),
            photo(2, "uploads/x/IMG_0001.JPG", "image", "h1", 0x0F0F, FULL, t, true),
            // raw+jpeg
            photo(3, "2025-09/IMG_5822.CR2", "raw", "h3", 0x00FF_00FF_0000, FULL, Some("2025-09-25T10:00:00"), true),
            photo(4, "2025-09/IMG_5822.JPG", "image", "h4", 0x00FF_00FF_0000, FULL, Some("2025-09-25T10:00:00"), true),
            // whatsapp re-share of photo 5
            photo(5, "2023-trip/IMG_7000.JPG", "image", "h5", 0x7777_0000_FFFF, FULL, Some("2023-01-05T12:00:00"), true),
            photo(6, "2023-trip/IMG-20230105-WA0001.jpg", "image", "h6", 0x7777_0000_FFFE, WA, Some("2023-01-05T00:00:00"), false),
            // burst: two RAW frames 1 s apart, near-identical
            photo(7, "2025-09/IMG_5830.CR2", "raw", "h7", 0x1234_5678_0000_0000u64 as i64, FULL, Some("2025-09-25T13:30:08"), true),
            photo(8, "2025-09/IMG_5831.CR2", "raw", "h8", 0x1234_5678_0000_0007u64 as i64, FULL, Some("2025-09-25T13:30:09"), true),
            // unrelated
            photo(9, "2025-09/IMG_5900.CR2", "raw", "h9", -1, FULL, Some("2025-09-25T15:00:00"), true),
        ];
        let got = kinds(&find_groups(&photos, &DupeOptions::default(), None));
        assert_eq!(
            got,
            vec![
                (DupKind::Exact, vec![1, 2], 1),
                (DupKind::RawJpeg, vec![4, 3], 4),
                (DupKind::Reshare, vec![5, 6], 5),
                (DupKind::Burst, vec![7, 8], 7),
            ]
        );
    }

    #[test]
    fn camera_jpegs_seconds_apart_are_bursts_not_reshares() {
        let a = photo(1, "e/IMG_1.JPG", "image", "a", 0x1000, FULL, Some("2025-01-01T10:00:00"), true);
        let b = photo(2, "e/IMG_2.JPG", "image", "b", 0x1001, FULL, Some("2025-01-01T10:00:01"), true);
        let c = photo(3, "e/IMG_3.JPG", "image", "c", 0x1003, FULL, Some("2025-01-01T10:00:01"), true);
        let got = kinds(&find_groups(&[a, b, c], &DupeOptions::default(), None));
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].0, DupKind::Burst);
        assert_eq!(got[0].1.len(), 3);
    }

    #[test]
    fn resaved_copy_in_other_folder_is_a_reshare() {
        let a = photo(1, "2021-wedding/IMG_1.JPG", "image", "a", 0x1000, FULL, Some("2021-05-01T10:00:00"), true);
        let b = photo(2, "2021-wedding 2/IMG_1.JPG", "image", "b", 0x1001, FULL, Some("2021-05-01T10:00:00"), true);
        let got = kinds(&find_groups(&[a, b], &DupeOptions::default(), None));
        assert_eq!(got, vec![(DupKind::Reshare, vec![1, 2], 1)]);
    }
}
