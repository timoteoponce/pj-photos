//! EXIF reading and fallbacks for photos without EXIF (WhatsApp, screenshots).

use chrono::{NaiveDate, NaiveDateTime, NaiveTime};
use exif::{Exif, In, Tag, Value};
use regex::Regex;
use std::io::Cursor;
use std::sync::LazyLock;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Metadata {
    pub taken_at: Option<NaiveDateTime>,
    pub make: Option<String>,
    pub model: Option<String>,
    pub serial: Option<String>,
    pub lat: Option<f64>,
    pub lon: Option<f64>,
    /// EXIF orientation 1..=8.
    pub orientation: Option<u8>,
}

/// Where `taken_at` came from, best first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DateSource {
    Exif,
    Filename,
    FileTime,
}

impl DateSource {
    pub fn as_str(self) -> &'static str {
        match self {
            DateSource::Exif => "exif",
            DateSource::Filename => "filename",
            DateSource::FileTime => "mtime",
        }
    }
}

/// Parse EXIF from any container kamadak-exif understands (JPEG, TIFF-based RAW
/// like CR2/NEF/DNG, HEIF, PNG, WebP).
pub fn read_exif(bytes: &[u8]) -> Option<Exif> {
    exif::Reader::new()
        .read_from_container(&mut Cursor::new(bytes))
        .ok()
}

pub fn from_exif(exif: &Exif) -> Metadata {
    let taken_at = [Tag::DateTimeOriginal, Tag::DateTimeDigitized, Tag::DateTime]
        .into_iter()
        .find_map(|t| exif_datetime(exif, t));
    Metadata {
        taken_at,
        make: ascii(exif, Tag::Make),
        model: ascii(exif, Tag::Model),
        serial: ascii(exif, Tag::BodySerialNumber),
        lat: gps_coord(exif, Tag::GPSLatitude, Tag::GPSLatitudeRef, b'S'),
        lon: gps_coord(exif, Tag::GPSLongitude, Tag::GPSLongitudeRef, b'W'),
        orientation: exif
            .get_field(Tag::Orientation, In::PRIMARY)
            .and_then(|f| f.value.get_uint(0))
            .and_then(|v| u8::try_from(v).ok())
            .filter(|v| (1..=8).contains(v)),
    }
}

fn ascii(exif: &Exif, tag: Tag) -> Option<String> {
    let field = exif.get_field(tag, In::PRIMARY)?;
    let Value::Ascii(ref parts) = field.value else { return None };
    let s = String::from_utf8_lossy(parts.first()?);
    let s = s.trim_matches(|c: char| c == '\0' || c.is_whitespace());
    (!s.is_empty()).then(|| s.to_string())
}

fn exif_datetime(exif: &Exif, tag: Tag) -> Option<NaiveDateTime> {
    let field = exif.get_field(tag, In::PRIMARY)?;
    let Value::Ascii(ref parts) = field.value else { return None };
    let dt = exif::DateTime::from_ascii(parts.first()?).ok()?;
    let date = NaiveDate::from_ymd_opt(dt.year.into(), dt.month.into(), dt.day.into())?;
    // Cameras with an unset clock write 0000:00:00 / 1970 / 2000-01-01; treat as unknown.
    if dt.year < 1990 {
        return None;
    }
    let time = NaiveTime::from_hms_opt(dt.hour.into(), dt.minute.into(), dt.second.into())?;
    Some(date.and_time(time))
}

fn gps_coord(exif: &Exif, tag: Tag, ref_tag: Tag, negative: u8) -> Option<f64> {
    let field = exif.get_field(tag, In::PRIMARY)?;
    let Value::Rational(ref r) = field.value else { return None };
    if r.len() < 3 || r.iter().any(|x| x.denom == 0) {
        return None;
    }
    let mut v = r[0].to_f64() + r[1].to_f64() / 60.0 + r[2].to_f64() / 3600.0;
    if let Some(f) = exif.get_field(ref_tag, In::PRIMARY) {
        if let Value::Ascii(ref parts) = f.value {
            if parts.first().and_then(|p| p.first()) == Some(&negative) {
                v = -v;
            }
        }
    }
    // 0,0 is what some phones write when they have no fix.
    (v != 0.0 && v.is_finite()).then_some(v)
}

static FILENAME_DATE: LazyLock<Regex> = LazyLock::new(|| {
    // IMG-20210512-WA0003, IMG_20210512_134501, 20210512_134501, Screenshot 2021-05-12 at 13.45.01,
    // PXL_20210512_134501123, signal-2021-05-12-134501
    Regex::new(
        r"(?x)(?:^|[^0-9])
          (?P<y>(?:19|20)\d{2})[-_.]?(?P<m>0[1-9]|1[0-2])[-_.]?(?P<d>0[1-9]|[12]\d|3[01])
          (?:[-_\sT]?(?:at\s)?(?P<H>[01]\d|2[0-3])[-_.:]?(?P<M>[0-5]\d)[-_.:]?(?P<S>[0-5]\d))?
          (?:[^0-9]|$|\d{3}(?:[^0-9]|$))",
    )
    .unwrap()
});

/// Best-effort capture date from a file name, for files without EXIF.
pub fn date_from_filename(name: &str) -> Option<NaiveDateTime> {
    let c = FILENAME_DATE.captures(name)?;
    let num = |k: &str| c.name(k).map(|m| m.as_str().parse::<u32>().unwrap());
    let date = NaiveDate::from_ymd_opt(num("y")? as i32, num("m")?, num("d")?)?;
    let time = match (num("H"), num("M"), num("S")) {
        (Some(h), Some(m), Some(s)) => NaiveTime::from_hms_opt(h, m, s)?,
        _ => NaiveTime::MIN,
    };
    Some(date.and_time(time))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> NaiveDateTime {
        NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S").unwrap()
    }

    #[test]
    fn whatsapp_names() {
        assert_eq!(date_from_filename("IMG-20210512-WA0003.jpg"), Some(d("2021-05-12 00:00:00")));
        assert_eq!(date_from_filename("VID-20191231-WA0010.mp4"), Some(d("2019-12-31 00:00:00")));
    }

    #[test]
    fn phone_names() {
        assert_eq!(date_from_filename("IMG_20210512_134501.jpg"), Some(d("2021-05-12 13:45:01")));
        assert_eq!(date_from_filename("20210512_134501.jpg"), Some(d("2021-05-12 13:45:01")));
        assert_eq!(date_from_filename("PXL_20210512_134501123.jpg"), Some(d("2021-05-12 13:45:01")));
        assert_eq!(
            date_from_filename("Screenshot 2021-05-12 at 13.45.01.png"),
            Some(d("2021-05-12 13:45:01"))
        );
    }

    #[test]
    fn camera_names_have_no_date() {
        assert_eq!(date_from_filename("IMG_5822.JPG"), None);
        assert_eq!(date_from_filename("DSCN1234.JPG"), None);
        assert_eq!(date_from_filename("IMG_5822 2.JPG"), None);
    }

    #[test]
    fn rejects_impossible_dates() {
        assert_eq!(date_from_filename("IMG-20211345-WA0001.jpg"), None);
        assert_eq!(date_from_filename("photo_123420210512999.jpg"), None);
    }
}
