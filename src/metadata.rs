//! Vysokorychlostní extrakce EXIF, GPS, rozlišení, MP4/MOV atomů a Google Takeout JSONu
//! + jednoprůchodová SIMD analýza ostrosti (2D Laplacián) a 64bitového dHash v paměti.

use std::fs::{self, File};
use std::io::{Cursor, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::UNIX_EPOCH;

use chrono::{DateTime, Datelike, Local, NaiveDate, NaiveDateTime, TimeZone};
use exif::{In, Reader as ExifReader, Tag, Value};
use image::GrayImage;
use regex::Regex;

use crate::duplicates::{
    compute_full_sha256_from_bytes, compute_partial_hash, compute_partial_hash_from_bytes,
    dhash_from_gray,
};
use crate::wic_win32::decode_gray_from_bytes_or_path;

pub const RAW_EXTENSIONS: &[&str] = &[
    "cr2", "cr3", "nef", "arw", "dng", "orf", "rw2", "pef", "srw",
];

pub const RASTER_EXTENSIONS: &[&str] = &[
    "jpg", "jpeg", "png", "webp", "tif", "tiff", "bmp", "gif", "heic", "heif",
];

pub const VIDEO_EXTENSIONS: &[&str] = &[
    "mp4", "mov", "m4v", "avi", "mkv", "3gp", "wmv", "mts", "m2ts",
];

pub const SIDECAR_EXTENSIONS: &[&str] = &["xmp", "aae"];

#[inline]
pub fn ext_lower(path: &Path) -> String {
    path.extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
}

#[inline]
pub fn is_photo_ext(ext: &str) -> bool {
    RASTER_EXTENSIONS.contains(&ext) || RAW_EXTENSIONS.contains(&ext)
}

#[inline]
pub fn is_video_ext(ext: &str) -> bool {
    VIDEO_EXTENSIONS.contains(&ext)
}

#[inline]
pub fn is_raw_ext(ext: &str) -> bool {
    RAW_EXTENSIONS.contains(&ext)
}

#[inline]
pub fn is_raster_ext(ext: &str) -> bool {
    RASTER_EXTENSIONS.contains(&ext)
}

#[inline]
pub fn is_sidecar_ext(ext: &str) -> bool {
    SIDECAR_EXTENSIONS.contains(&ext)
}

pub fn is_supported_media(path: &Path, include_videos: bool) -> bool {
    let ext = ext_lower(path);
    is_photo_ext(&ext) || (include_videos && is_video_ext(&ext))
}

/// Systémové složky, Koš Windows a keše miniatur, které se při výběru celého disku (např. `D:\`) nesmí vtahovat do fotoarchivu!
pub fn is_ignored_system_dir(dir_name: &str) -> bool {
    let l = dir_name.trim().to_lowercase();
    matches!(
        l.as_str(),
        "$recycle.bin"
            | "recycler"
            | "recycled"
            | "system volume information"
            | "$extend"
            | "config.msi"
            | "msocache"
            | "perflogs"
            | "recovery"
            | ".trash"
            | ".trash-1000"
            | "__macosx"
            | "@eadir"
            | ".thumbnails"
            | ".thumbcache"
            | ".picasaoriginals"
    ) || (l.starts_with("found.") && l[6..].chars().all(|c| c.is_ascii_digit()))
}

/// Systémové pseudosoubory (macOS `._*` resource forky na USB discích, `Thumbs.db`, `desktop.ini`), které nejsou reálné dokumenty ani fotky.
pub fn is_ignored_system_file(file_name: &str) -> bool {
    if file_name.starts_with("._") {
        return true;
    }
    let l = file_name.to_lowercase();
    matches!(
        l.as_str(),
        "thumbs.db" | "ehthumbs.db" | "ehthumbs_vista.db" | "desktop.ini" | ".ds_store" | ".picasa.ini"
    )
}

/// Najde párové .xmp / .aae sidecar soubory ve stejné složce.
pub fn find_sidecars_for_media(media_path: &Path) -> Vec<PathBuf> {
    let Some(parent) = media_path.parent() else {
        return Vec::new();
    };
    let stem_l = media_path
        .file_stem()
        .map(|s| s.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let name_l = media_path
        .file_name()
        .map(|s| s.to_string_lossy().to_lowercase())
        .unwrap_or_default();

    let mut found = Vec::new();
    if let Ok(rd) = fs::read_dir(parent) {
        for entry in rd.flatten() {
            let fname = entry.file_name();
            let nl = fname.to_string_lossy().to_lowercase();
            let Some(dot) = nl.rfind('.') else {
                continue;
            };
            if dot == 0 || !is_sidecar_ext(&nl[dot + 1..]) {
                continue;
            }
            let estem = &nl[..dot];
            if (estem == stem_l || estem == name_l)
                && entry.file_type().map(|t| t.is_file()).unwrap_or(false)
            {
                found.push(entry.path());
            }
        }
    }
    found.sort_by_key(|p| {
        p.file_name()
            .map(|n| n.to_string_lossy().to_lowercase())
            .unwrap_or_default()
    });
    found
}

#[derive(Debug, Clone)]
pub struct MediaMetadata {
    pub path: PathBuf,
    pub is_video: bool,
    pub is_raw: bool,
    pub file_size: u64,
    pub capture_dt: Option<NaiveDateTime>,
    pub date_source: String,
    pub gps: Option<(f64, f64)>,
    pub width: u32,
    pub height: u32,
    pub camera_make: String,
    pub camera_model: String,
    pub software: String,
    pub user_comment: String,
    pub takeout_json: Option<PathBuf>,
}

impl MediaMetadata {
    #[inline]
    pub fn pixel_count(&self) -> u64 {
        (self.width as u64) * (self.height as u64)
    }

    pub fn camera_label(&self) -> String {
        let make = self.camera_make.trim();
        let model = self.camera_model.trim();
        if !make.is_empty() && !model.is_empty() {
            if model.to_lowercase().starts_with(&make.to_lowercase()) {
                return model.to_string();
            }
            return format!("{make} {model}");
        }
        if !model.is_empty() {
            model.to_string()
        } else {
            make.to_string()
        }
    }
}

pub fn quick_exif_orientation(bytes: &[u8]) -> u32 {
    let reader = ExifReader::new();
    let slice = if bytes.len() > 256 * 1024 {
        &bytes[..256 * 1024]
    } else {
        bytes
    };
    if let Ok(exif) = reader.read_from_container(&mut Cursor::new(slice)) {
        if let Some(f) = exif.get_field(Tag::Orientation, In::PRIMARY) {
            if let Some(v) = f.value.get_uint(0) {
                if (1..=8).contains(&v) {
                    return v;
                }
            }
        }
    }
    1
}

fn parse_exif_datetime_str(raw: &str) -> Option<NaiveDateTime> {
    let text = raw.trim().trim_matches('\0').trim();
    if text.len() < 10 || text.starts_with("0000") {
        return None;
    }
    let prefix = if text.len() >= 19 { &text[..19] } else { text };
    for fmt in [
        "%Y:%m:%d %H:%M:%S",
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%dT%H:%M:%S",
    ] {
        if let Ok(dt) = NaiveDateTime::parse_from_str(prefix, fmt) {
            if (1970..=2100).contains(&dt.year()) {
                return Some(dt);
            }
        }
    }
    if text.len() >= 10 {
        for dfmt in ["%Y:%m:%d", "%Y-%m-%d"] {
            if let Ok(d) = NaiveDate::parse_from_str(&text[..10], dfmt) {
                if let Some(dt) = d.and_hms_opt(0, 0, 0) {
                    if (1970..=2100).contains(&d.year()) {
                        return Some(dt);
                    }
                }
            }
        }
    }
    None
}

fn clean_exif_field_str(val: &Value) -> String {
    match val {
        Value::Ascii(vec) => {
            let mut parts = Vec::new();
            for s in vec {
                let txt = String::from_utf8_lossy(s)
                    .replace('\0', "")
                    .trim()
                    .to_string();
                if !txt.is_empty() {
                    parts.push(txt);
                }
            }
            parts.join(" ")
        }
        Value::Undefined(bytes, _) | Value::Byte(bytes) => {
            let slice = if bytes.starts_with(b"ASCII\0\0\0") && bytes.len() > 8 {
                &bytes[8..]
            } else if bytes.starts_with(b"UNICODE\0") && bytes.len() > 8 {
                &bytes[8..]
            } else {
                bytes.as_slice()
            };
            String::from_utf8_lossy(slice)
                .replace('\0', "")
                .trim()
                .to_string()
        }
        _ => String::new(),
    }
}

fn rational_dms_to_deg(val: &Value, ref_str: &str) -> Option<f64> {
    let Value::Rational(rats) = val else {
        return None;
    };
    if rats.len() < 3 || rats[0].denom == 0 || rats[1].denom == 0 || rats[2].denom == 0 {
        return None;
    }
    let d = (rats[0].num as f64) / (rats[0].denom as f64);
    let m = (rats[1].num as f64) / (rats[1].denom as f64);
    let s = (rats[2].num as f64) / (rats[2].denom as f64);
    let mut dec = d + (m / 60.0) + (s / 3600.0);
    let r = ref_str.trim().to_ascii_uppercase();
    if r == "S" || r == "W" {
        dec = -dec.abs();
    }
    Some(dec)
}

#[derive(Default)]
struct ParsedHeaderExif {
    dt: Option<NaiveDateTime>,
    gps: Option<(f64, f64)>,
    width: u32,
    height: u32,
    make: String,
    model: String,
    software: String,
    user_comment: String,
    orientation: u32,
}

fn parse_exif_from_bytes(bytes: &[u8]) -> ParsedHeaderExif {
    let mut out = ParsedHeaderExif {
        orientation: 1,
        ..Default::default()
    };

    let slice = if bytes.len() > 512 * 1024 {
        &bytes[..512 * 1024]
    } else {
        bytes
    };

    let reader = ExifReader::new();
    let exif_res = reader.read_from_container(&mut Cursor::new(slice)).or_else(|_| {
        // Fallback pro RAW soubory začínající přímo TIFF hlavičkou II / MM
        if slice.len() > 16 && (&slice[0..2] == b"II" || &slice[0..2] == b"MM") {
            ExifReader::new().read_raw(slice.to_vec())
        } else if let Some(idx) = slice.windows(6).position(|w| w == b"Exif\0\0") {
            ExifReader::new().read_raw(slice[idx + 6..].to_vec())
        } else {
            Err(exif::Error::NotFound("No EXIF"))
        }
    });

    if let Ok(exif) = exif_res {
        if let Some(f) = exif.get_field(Tag::Orientation, In::PRIMARY) {
            if let Some(v) = f.value.get_uint(0) {
                if (1..=8).contains(&v) {
                    out.orientation = v;
                }
            }
        }
        if let Some(f) = exif.get_field(Tag::Make, In::PRIMARY) {
            out.make = clean_exif_field_str(&f.value);
        }
        if let Some(f) = exif.get_field(Tag::Model, In::PRIMARY) {
            out.model = clean_exif_field_str(&f.value);
        }
        if let Some(f) = exif.get_field(Tag::Software, In::PRIMARY) {
            out.software = clean_exif_field_str(&f.value);
        }
        if let Some(f) = exif.get_field(Tag::UserComment, In::PRIMARY) {
            out.user_comment = clean_exif_field_str(&f.value);
        }

        for tag in [
            Tag::DateTimeOriginal,
            Tag::DateTimeDigitized,
            Tag::DateTime,
        ] {
            if let Some(f) = exif.get_field(tag, In::PRIMARY) {
                let s = clean_exif_field_str(&f.value);
                if let Some(dt) = parse_exif_datetime_str(&s) {
                    out.dt = Some(dt);
                    break;
                }
            }
        }
        // Fallback pro nestandardní EXIF programy, které zapíší tag 0x9003/0x9004/0x0132 přímo do IFD0 místo ExifIFD
        if out.dt.is_none() {
            for target_num in [0x9003u16, 0x9004u16, 0x0132u16] {
                if let Some(dt) = exif
                    .fields()
                    .filter(|f| f.tag.number() == target_num)
                    .find_map(|f| parse_exif_datetime_str(&clean_exif_field_str(&f.value)))
                {
                    out.dt = Some(dt);
                    break;
                }
            }
        }

        for (w_tag, h_tag) in [
            (Tag::PixelXDimension, Tag::PixelYDimension),
            (Tag::ImageWidth, Tag::ImageLength),
        ] {
            if out.width == 0 || out.height == 0 {
                let w = exif
                    .get_field(w_tag, In::PRIMARY)
                    .and_then(|f| f.value.get_uint(0))
                    .unwrap_or(0);
                let h = exif
                    .get_field(h_tag, In::PRIMARY)
                    .and_then(|f| f.value.get_uint(0))
                    .unwrap_or(0);
                if w > 0 && h > 0 {
                    out.width = w;
                    out.height = h;
                }
            }
        }

        let lat_ref = exif
            .get_field(Tag::GPSLatitudeRef, In::PRIMARY)
            .map(|f| clean_exif_field_str(&f.value))
            .unwrap_or_default();
        let lon_ref = exif
            .get_field(Tag::GPSLongitudeRef, In::PRIMARY)
            .map(|f| clean_exif_field_str(&f.value))
            .unwrap_or_default();

        if let (Some(lat_f), Some(lon_f)) = (
            exif.get_field(Tag::GPSLatitude, In::PRIMARY),
            exif.get_field(Tag::GPSLongitude, In::PRIMARY),
        ) {
            if let (Some(lat), Some(lon)) = (
                rational_dms_to_deg(&lat_f.value, &lat_ref),
                rational_dms_to_deg(&lon_f.value, &lon_ref),
            ) {
                if (-90.0..=90.0).contains(&lat)
                    && (-180.0..=180.0).contains(&lon)
                    && !(lat.abs() < 1e-7 && lon.abs() < 1e-7)
                {
                    out.gps = Some((lat, lon));
                }
            }
        }
    }

    // Skutečné rozměry z hlavičky obrazového kontejneru bez dekódování pixelů (SOF0 u JPEG, IHDR u PNG, VP8 u WebP…).
    // Chrání před případy, kdy IFD0 ImageWidth/ImageLength v EXIFu obsahuje jen rozměr 160×120 miniatury!
    if let Ok(reader) = image::ImageReader::new(Cursor::new(bytes)).with_guessed_format() {
        if let Ok((w, h)) = reader.into_dimensions() {
            if (w as u64) * (h as u64) > (out.width as u64) * (out.height as u64) {
                out.width = w;
                out.height = h;
            }
        }
    }

    if matches!(out.orientation, 5..=8) && out.width > 0 && out.height > 0 {
        std::mem::swap(&mut out.width, &mut out.height);
    }

    out
}

/// Čte mvhd časové razítko a ISO-6709 GPS (©xyz) z MP4/MOV/M4V/3GP videí lokálně bez externích nástrojů.
fn extract_mp4_mov_metadata(path: &Path, file_size: u64) -> (Option<NaiveDateTime>, Option<(f64, f64)>) {
    static ISO_RE: OnceLock<Regex> = OnceLock::new();
    let mut f = match File::open(path) {
        Ok(file) => file,
        Err(_) => return (None, None),
    };

    let mut pos = 0u64;
    let mut moov_data = Vec::new();
    let mut hdr = [0u8; 8];

    while pos + 8 <= file_size {
        if f.seek(SeekFrom::Start(pos)).is_err() || f.read_exact(&mut hdr).is_err() {
            break;
        }
        let mut atom_size = u32::from_be_bytes(hdr[0..4].try_into().unwrap()) as u64;
        let atom_type = &hdr[4..8];

        if atom_size == 1 {
            let mut ext = [0u8; 8];
            if f.read_exact(&mut ext).is_err() {
                break;
            }
            atom_size = u64::from_be_bytes(ext);
        } else if atom_size == 0 {
            atom_size = file_size - pos;
        }
        if atom_size < 8 {
            break;
        }
        if atom_type == b"moov" {
            let read_len = (atom_size.saturating_sub(8)).min(2 * 1024 * 1024) as usize;
            moov_data.resize(read_len, 0);
            let _ = f.read(&mut moov_data);
            break;
        }
        pos += atom_size;
    }

    if moov_data.is_empty() {
        return (None, None);
    }

    let mut dt: Option<NaiveDateTime> = None;
    let mut gps: Option<(f64, f64)> = None;

    if let Some(mvhd_idx) = moov_data.windows(4).position(|w| w == b"mvhd") {
        if mvhd_idx + 16 < moov_data.len() {
            let version = moov_data[mvhd_idx + 4];
            let creation_secs = if version == 0 {
                u32::from_be_bytes(moov_data[mvhd_idx + 8..mvhd_idx + 12].try_into().unwrap()) as u64
            } else if version == 1 && mvhd_idx + 24 < moov_data.len() {
                u64::from_be_bytes(moov_data[mvhd_idx + 8..mvhd_idx + 16].try_into().unwrap())
            } else {
                0
            };

            // Sekundy od 1904-01-01 UTC -> Unix epoch (rozdíl 2 082 844 800 s)
            if creation_secs > 2_082_844_800 {
                let unix_secs = (creation_secs - 2_082_844_800) as i64;
                if let Some(utc_dt) = DateTime::from_timestamp(unix_secs, 0) {
                    let local_dt = utc_dt.with_timezone(&Local).naive_local();
                    if (1970..=2100).contains(&local_dt.year()) {
                        dt = Some(local_dt);
                    }
                }
            }
        }
    }

    let search_slice = if let Some(xyz_idx) = moov_data.windows(4).position(|w| w == b"\xa9xyz") {
        let end = (xyz_idx + 128).min(moov_data.len());
        &moov_data[xyz_idx..end]
    } else {
        moov_data.as_slice()
    };

    let text_lossy = String::from_utf8_lossy(search_slice);
    let iso_re = ISO_RE
        .get_or_init(|| Regex::new(r"([+-]\d{2}(?:\.\d+)?)([+-]\d{3}(?:\.\d+)?)").unwrap());
    if let Some(caps) = iso_re.captures(&text_lossy) {
        if let (Ok(lat), Ok(lon)) = (caps[1].parse::<f64>(), caps[2].parse::<f64>()) {
            if (-90.0..=90.0).contains(&lat)
                && (-180.0..=180.0).contains(&lon)
                && !(lat.abs() < 1e-7 && lon.abs() < 1e-7)
            {
                gps = Some((lat, lon));
            }
        }
    }

    (dt, gps)
}

pub fn parse_date_from_filename(filename: &str) -> Option<NaiveDateTime> {
    static PAT1: OnceLock<Regex> = OnceLock::new();
    static PAT2: OnceLock<Regex> = OnceLock::new();
    static PAT3: OnceLock<Regex> = OnceLock::new();
    static PAT4: OnceLock<Regex> = OnceLock::new();

    let p1 = PAT1.get_or_init(|| {
        Regex::new(r"(?:^|\D)(19\d{2}|20\d{2})[-_.]?(0[1-9]|1[0-2])[-_.]?(0[1-9]|[12]\d|3[01])[-_ T]([01]\d|2[0-3])[-_.:]?([0-5]\d)[-_.:]?([0-5]\d)(?:\D|$)").unwrap()
    });
    if let Some(c) = p1.captures(filename) {
        let d = NaiveDate::from_ymd_opt(
            c[1].parse().ok()?,
            c[2].parse().ok()?,
            c[3].parse().ok()?,
        )?;
        let dt = d.and_hms_opt(
            c[4].parse().ok()?,
            c[5].parse().ok()?,
            c[6].parse().ok()?,
        )?;
        return Some(dt);
    }

    let p2 = PAT2.get_or_init(|| {
        Regex::new(r"(?i)(?:IMG|VID|PTT|AUD)-(19\d{2}|20\d{2})(0[1-9]|1[0-2])(0[1-9]|[12]\d|3[01])-WA")
            .unwrap()
    });
    if let Some(c) = p2.captures(filename) {
        let d = NaiveDate::from_ymd_opt(
            c[1].parse().ok()?,
            c[2].parse().ok()?,
            c[3].parse().ok()?,
        )?;
        return d.and_hms_opt(0, 0, 0);
    }

    let p3 = PAT3.get_or_init(|| {
        Regex::new(r"(?:^|\D)(19\d{2}|20\d{2})[-_.](0[1-9]|1[0-2])[-_.](0[1-9]|[12]\d|3[01])(?:\D|$)")
            .unwrap()
    });
    if let Some(c) = p3.captures(filename) {
        let d = NaiveDate::from_ymd_opt(
            c[1].parse().ok()?,
            c[2].parse().ok()?,
            c[3].parse().ok()?,
        )?;
        return d.and_hms_opt(0, 0, 0);
    }

    let p4 = PAT4.get_or_init(|| {
        Regex::new(r"(?:^|\D)(19\d{2}|20\d{2})(0[1-9]|1[0-2])(0[1-9]|[12]\d|3[01])(?:\D|$)").unwrap()
    });
    if let Some(c) = p4.captures(filename) {
        let d = NaiveDate::from_ymd_opt(
            c[1].parse().ok()?,
            c[2].parse().ok()?,
            c[3].parse().ok()?,
        )?;
        return d.and_hms_opt(0, 0, 0);
    }

    None
}

pub fn find_google_takeout_json_on_disk(media_path: &Path) -> Option<PathBuf> {
    static EDITED_RE: OnceLock<Regex> = OnceLock::new();
    let parent = media_path.parent()?;
    let name = media_path.file_name()?.to_string_lossy();
    let stem = media_path.file_stem()?.to_string_lossy();

    let mut cands = vec![
        parent.join(format!("{name}.json")),
        parent.join(format!("{name}.supplemental-metadata.json")),
        parent.join(format!("{stem}.json")),
    ];

    let ed_re = EDITED_RE.get_or_init(|| Regex::new(r"(?i)[-_](?:edited|upraveno|edit)$").unwrap());
    let clean_stem = ed_re.replace(&stem, "");
    if clean_stem != stem {
        let ext = media_path
            .extension()
            .map(|e| format!(".{}", e.to_string_lossy()))
            .unwrap_or_default();
        cands.push(parent.join(format!("{clean_stem}{ext}.json")));
        cands.push(parent.join(format!("{clean_stem}.json")));
    }

    cands.into_iter().find(|p| p.is_file())
}

pub fn parse_google_takeout_json(
    json_path: &Path,
) -> (Option<NaiveDateTime>, Option<(f64, f64)>, bool) {
    let Ok(meta) = fs::metadata(json_path) else {
        return (None, None, false);
    };
    if meta.len() > 256 * 1024 {
        return (None, None, false);
    }
    let Ok(content) = fs::read_to_string(json_path) else {
        return (None, None, false);
    };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&content) else {
        return (None, None, false);
    };
    let Some(obj) = v.as_object() else {
        return (None, None, false);
    };

    let is_tk = obj.contains_key("photoTakenTime")
        || obj.contains_key("geoData")
        || obj.contains_key("geoDataExif");
    if !is_tk {
        return (None, None, false);
    }

    let mut dt: Option<NaiveDateTime> = None;
    for tkey in ["photoTakenTime", "creationTime"] {
        if let Some(ts_val) = obj.get(tkey).and_then(|o| o.get("timestamp")) {
            let ts_opt = ts_val
                .as_str()
                .and_then(|s| s.parse::<i64>().ok())
                .or_else(|| ts_val.as_i64());
            if let Some(ts) = ts_opt {
                if let Some(local_dt) = Local.timestamp_opt(ts, 0).single() {
                    let ndt = local_dt.naive_local();
                    if (1970..=2100).contains(&ndt.year()) {
                        dt = Some(ndt);
                        break;
                    }
                }
            }
        }
    }

    let mut gps: Option<(f64, f64)> = None;
    for gkey in ["geoData", "geoDataExif"] {
        if let Some(gobj) = obj.get(gkey) {
            let lat = gobj.get("latitude").and_then(|x| x.as_f64()).unwrap_or(0.0);
            let lon = gobj.get("longitude").and_then(|x| x.as_f64()).unwrap_or(0.0);
            if (-90.0..=90.0).contains(&lat)
                && (-180.0..=180.0).contains(&lon)
                && !(lat.abs() < 1e-6 && lon.abs() < 1e-6)
            {
                gps = Some((lat, lon));
                break;
            }
        }
    }

    (dt, gps, true)
}

/// Rychlý auto-vektorizovaný výpočet rozptylu 2D Laplaciánu (ostrost hran) v čistém Rustu bez alokací!
pub fn compute_laplacian_variance(gray: &GrayImage) -> Option<f64> {
    let w = gray.width() as usize;
    let h = gray.height() as usize;
    if w < 8 || h < 8 {
        return None;
    }
    let raw = gray.as_raw();
    let count = ((w - 2) * (h - 2)) as f64;
    let mut sum = 0.0f64;
    let mut sum_sq = 0.0f64;

    for y in 1..(h - 1) {
        let row_prev = (y - 1) * w;
        let row_cur = y * w;
        let row_next = (y + 1) * w;
        for x in 1..(w - 1) {
            let center = raw[row_cur + x] as i32;
            let lap = (-4 * center
                + (raw[row_prev + x] as i32)
                + (raw[row_next + x] as i32)
                + (raw[row_cur + x - 1] as i32)
                + (raw[row_cur + x + 1] as i32)) as f64;
            sum += lap;
            sum_sq += lap * lap;
        }
    }

    let mean = sum / count;
    Some((sum_sq / count) - (mean * mean))
}

#[allow(clippy::too_many_arguments)]
fn finalize_fallbacks(
    path: PathBuf,
    is_video: bool,
    is_raw: bool,
    file_size: u64,
    mtime_secs: Option<i64>,
    mut dt: Option<NaiveDateTime>,
    mut date_source: String,
    mut gps: Option<(f64, f64)>,
    width: u32,
    height: u32,
    make: String,
    model: String,
    software: String,
    user_comment: String,
    use_mtime_fallback: bool,
    use_takeout_json: bool,
    takeout_json_cand: Option<PathBuf>,
    check_disk_for_takeout: bool,
) -> MediaMetadata {
    let mut matched_tk: Option<PathBuf> = None;

    if use_takeout_json {
        let cand = takeout_json_cand.or_else(|| {
            if check_disk_for_takeout && (dt.is_none() || gps.is_none()) {
                find_google_takeout_json_on_disk(&path)
            } else {
                None
            }
        });
        if let Some(jp) = cand {
            let (tk_dt, tk_gps, is_tk) = parse_google_takeout_json(&jp);
            if is_tk {
                matched_tk = Some(jp);
                if dt.is_none() {
                    if let Some(d) = tk_dt {
                        dt = Some(d);
                        date_source = "Google Takeout".to_string();
                    }
                }
                if gps.is_none() && tk_gps.is_some() {
                    gps = tk_gps;
                }
            }
        }
    }

    if dt.is_none() {
        if let Some(fname) = path.file_name().map(|n| n.to_string_lossy()) {
            if let Some(fn_dt) = parse_date_from_filename(&fname) {
                dt = Some(fn_dt);
                date_source = "Název souboru".to_string();
            }
        }
    }

    if dt.is_none() && use_mtime_fallback {
        if let Some(secs) = mtime_secs {
            if let Some(local_dt) = Local.timestamp_opt(secs, 0).single() {
                dt = Some(local_dt.naive_local());
                date_source = "Datum souboru".to_string();
            }
        }
    }

    MediaMetadata {
        path,
        is_video,
        is_raw,
        file_size,
        capture_dt: dt,
        date_source,
        gps,
        width,
        height,
        camera_make: make,
        camera_model: model,
        software,
        user_comment,
        takeout_json: matched_tk,
    }
}

pub fn extract_metadata(path: &Path, use_mtime_fallback: bool) -> MediaMetadata {
    let (meta, _, _, _, _) = extract_and_analyze_single_pass(
        path,
        use_mtime_fallback,
        None,
        None,
        false,
        false,
        false,
        false,
        true,
        None,
        true,
    );
    meta
}

/// Jednoprůchodová extrakce a SIMD pixelová analýza:
/// - Pokud není potřeba dekódovat pixely (duplikáty vypnuté), přečte POUZE prvních 256 KB hlavičky souboru!
/// - Jinak načte soubor jednou do paměti, vytáhne EXIF i rozměry, dekóduje přímo Luma kanál
///   a spočítá přesný SHA-256 nad pixely, 64bit dHash i ostrost (Laplacián).
#[allow(clippy::too_many_arguments)]
pub fn extract_and_analyze_single_pass(
    path: &Path,
    use_mtime_fallback: bool,
    known_size: Option<u64>,
    known_mtime_secs: Option<i64>,
    check_corrupt: bool,
    compute_blur: bool,
    compute_pixel_hash: bool,
    compute_visual_hash: bool,
    use_takeout_json: bool,
    takeout_json_cand: Option<PathBuf>,
    check_disk_for_takeout: bool,
) -> (
    MediaMetadata,
    bool,
    Option<f64>,
    Option<String>,
    Option<u64>,
) {
    let ext = ext_lower(path);
    let is_video = is_video_ext(&ext);
    let is_raw = is_raw_ext(&ext);
    let is_raster = is_raster_ext(&ext);

    let (file_size, mtime_secs) = match (known_size, known_mtime_secs) {
        (Some(sz), Some(mt)) => (sz, Some(mt)),
        _ => match fs::metadata(path) {
            Ok(md) => {
                let mt = md
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_secs() as i64);
                (md.len(), mt)
            }
            Err(_) => (0, None),
        },
    };

    if is_video {
        let (mut dt, mut gps) = (None, None);
        let mut date_source = "Bez data".to_string();
        if matches!(ext.as_str(), "mp4" | "mov" | "m4v" | "3gp") && file_size >= 16 {
            let (vdt, vgps) = extract_mp4_mov_metadata(path, file_size);
            dt = vdt;
            gps = vgps;
            if dt.is_some() {
                date_source = "Video".to_string();
            }
        }
        let meta = finalize_fallbacks(
            path.to_path_buf(),
            true,
            false,
            file_size,
            mtime_secs,
            dt,
            date_source,
            gps,
            0,
            0,
            String::new(),
            String::new(),
            String::new(),
            String::new(),
            use_mtime_fallback,
            use_takeout_json,
            takeout_json_cand,
            check_disk_for_takeout,
        );
        return (meta, false, None, None, None);
    }

    let need_pixels =
        is_raster && (check_corrupt || compute_blur || compute_pixel_hash || compute_visual_hash);

    if !need_pixels {
        // Blesková cesta: čteme jen prvních 256 KB hlavičky souboru (100× méně čtení z disku!)
        let mut head = vec![0u8; (file_size.min(256 * 1024)) as usize];
        if let Ok(mut f) = File::open(path) {
            let n = f.read(&mut head).unwrap_or(0);
            head.truncate(n);
        } else {
            head.clear();
        }
        let parsed = parse_exif_from_bytes(&head);
        let date_source = if parsed.dt.is_some() {
            "EXIF".to_string()
        } else {
            "Bez data".to_string()
        };
        let meta = finalize_fallbacks(
            path.to_path_buf(),
            false,
            is_raw,
            file_size,
            mtime_secs,
            parsed.dt,
            date_source,
            parsed.gps,
            parsed.width,
            parsed.height,
            parsed.make,
            parsed.model,
            parsed.software,
            parsed.user_comment,
            use_mtime_fallback,
            use_takeout_json,
            takeout_json_cand,
            check_disk_for_takeout,
        );
        return (meta, false, None, None, None);
    }

    // Jednoprůchodová pixelová analýza v paměti
    let Ok(bytes) = fs::read(path) else {
        let meta = finalize_fallbacks(
            path.to_path_buf(),
            false,
            is_raw,
            file_size,
            mtime_secs,
            None,
            "Bez data".to_string(),
            None,
            0,
            0,
            String::new(),
            String::new(),
            String::new(),
            String::new(),
            use_mtime_fallback,
            use_takeout_json,
            takeout_json_cand,
            check_disk_for_takeout,
        );
        return (meta, true, None, None, None);
    };

    let mut parsed = parse_exif_from_bytes(&bytes);
    let max_decode_side = if compute_blur { 1024 } else { 96 };

    let mut is_corrupt = false;
    let mut sharp_score: Option<f64> = None;
    let mut pixel_hash_val: Option<String> = None;
    let mut dhash_val: Option<u64> = None;

    match decode_gray_from_bytes_or_path(
        &bytes,
        path,
        parsed.orientation,
        max_decode_side,
        compute_pixel_hash,
    ) {
        Some((gray, ow, oh, pix_h)) => {
            if (ow as u64) * (oh as u64) > (parsed.width as u64) * (parsed.height as u64) {
                parsed.width = ow;
                parsed.height = oh;
            }
            pixel_hash_val = pix_h;
            if compute_visual_hash {
                dhash_val = Some(dhash_from_gray(&gray));
            }
            if compute_blur {
                sharp_score = compute_laplacian_variance(&gray);
            }
        }
        None => {
            // Pokud na Windows chybí volitelný HEIF kodek pro .heic/.heif, ale soubor má platnou ISO ftyp hlavičku, neoznačovat falešně za poškozený
            let valid_heic_header = matches!(ext.as_str(), "heic" | "heif")
                && bytes.len() > 32
                && &bytes[4..8] == b"ftyp";
            is_corrupt = !valid_heic_header;
        }
    }

    let date_source = if parsed.dt.is_some() {
        "EXIF".to_string()
    } else {
        "Bez data".to_string()
    };

    let meta = finalize_fallbacks(
        path.to_path_buf(),
        false,
        is_raw,
        file_size,
        mtime_secs,
        parsed.dt,
        date_source,
        parsed.gps,
        parsed.width,
        parsed.height,
        parsed.make,
        parsed.model,
        parsed.software,
        parsed.user_comment,
        use_mtime_fallback,
        use_takeout_json,
        takeout_json_cand,
        check_disk_for_takeout,
    );

    (meta, is_corrupt, sharp_score, pixel_hash_val, dhash_val)
}

/// Specializovaná jednoprůchodová analýza pro Předčištění:
/// Přečte soubor z disku POUZE JEDNOU a z téhož RAM bufferu spočítá EXIF, 1024px ostrost,
/// pixelový SHA-256, 64bit dHash I přesné souborové hashe, takže na USB disku
/// nedochází k žádnému druhému čtení ani zamrznutí na 100 %!
pub fn extract_and_analyze_for_preclean(
    path: &Path,
    known_size: u64,
    known_mtime_secs: Option<i64>,
    compute_blur: bool,
    compute_pixel_hash: bool,
    compute_visual_hash: bool,
    has_size_collision: bool,
) -> (
    MediaMetadata,
    bool,
    Option<f64>,
    Option<String>,
    Option<u64>,
    Option<String>,
    Option<String>,
) {
    let ext = ext_lower(path);
    let is_video = is_video_ext(&ext);
    let is_raw = is_raw_ext(&ext);
    let is_raster = is_raster_ext(&ext);

    let need_pixels = is_raster && (compute_blur || compute_pixel_hash || compute_visual_hash);

    if !need_pixels {
        let (meta, is_corrupt, sharp, pix_h, dhash) = extract_and_analyze_single_pass(
            path,
            true,
            Some(known_size),
            known_mtime_secs,
            false,
            false,
            false,
            false,
            false,
            None,
            false,
        );
        let partial_h = if has_size_collision && known_size > 0 {
            compute_partial_hash(path, known_size).ok()
        } else {
            None
        };
        return (meta, is_corrupt, sharp, pix_h, dhash, partial_h, None);
    }

    if known_size == 0 {
        let meta = finalize_fallbacks(
            path.to_path_buf(),
            is_video,
            is_raw,
            0,
            known_mtime_secs,
            None,
            "Bez data".to_string(),
            None,
            0,
            0,
            String::new(),
            String::new(),
            String::new(),
            String::new(),
            true,
            false,
            None,
            false,
        );
        return (meta, true, None, None, None, None, None);
    }

    let Ok(bytes) = fs::read(path) else {
        let meta = finalize_fallbacks(
            path.to_path_buf(),
            false,
            is_raw,
            known_size,
            known_mtime_secs,
            None,
            "Bez data".to_string(),
            None,
            0,
            0,
            String::new(),
            String::new(),
            String::new(),
            String::new(),
            true,
            false,
            None,
            false,
        );
        return (meta, true, None, None, None, None, None);
    };

    let (partial_h, full_h) = if has_size_collision {
        (
            Some(compute_partial_hash_from_bytes(&bytes)),
            Some(compute_full_sha256_from_bytes(&bytes)),
        )
    } else {
        (None, None)
    };

    let mut parsed = parse_exif_from_bytes(&bytes);
    let max_decode_side = if compute_blur { 1024 } else { 96 };
    let mut is_corrupt = false;
    let mut sharp_score: Option<f64> = None;
    let mut pixel_hash_val: Option<String> = None;
    let mut dhash_val: Option<u64> = None;

    match decode_gray_from_bytes_or_path(
        &bytes,
        path,
        parsed.orientation,
        max_decode_side,
        compute_pixel_hash,
    ) {
        Some((gray, ow, oh, pix_h)) => {
            if (ow as u64) * (oh as u64) > (parsed.width as u64) * (parsed.height as u64) {
                parsed.width = ow;
                parsed.height = oh;
            }
            pixel_hash_val = pix_h;
            if compute_visual_hash {
                dhash_val = Some(dhash_from_gray(&gray));
            }
            if compute_blur {
                sharp_score = compute_laplacian_variance(&gray);
            }
        }
        None => {
            let valid_heic_header = matches!(ext.as_str(), "heic" | "heif")
                && bytes.len() > 32
                && &bytes[4..8] == b"ftyp";
            is_corrupt = !valid_heic_header;
        }
    }

    let date_source = if parsed.dt.is_some() {
        "EXIF".to_string()
    } else {
        "Bez data".to_string()
    };

    let meta = finalize_fallbacks(
        path.to_path_buf(),
        false,
        is_raw,
        bytes.len() as u64,
        known_mtime_secs,
        parsed.dt,
        date_source,
        parsed.gps,
        parsed.width,
        parsed.height,
        parsed.make,
        parsed.model,
        parsed.software,
        parsed.user_comment,
        true,
        false,
        None,
        false,
    );

    (
        meta,
        is_corrupt,
        sharp_score,
        pixel_hash_val,
        dhash_val,
        partial_h,
        full_h,
    )
}
