//! Chytré funkce: posun času (Time Shift), rozpoznání screenshotů a chatů,
//! automatické události podle časových mezer a oddělení sériových snímků (Burst).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use chrono::{Datelike, Duration, NaiveDateTime};
use regex::Regex;

use crate::albums::strip_accents_lower;
use crate::metadata::{ext_lower, MediaMetadata};

const COMMON_SCREEN_SIZES: &[(u32, u32)] = &[
    (720, 1280),
    (720, 1520),
    (720, 1600),
    (750, 1334),
    (768, 1366),
    (828, 1792),
    (1080, 1920),
    (1080, 2160),
    (1080, 2280),
    (1080, 2340),
    (1080, 2400),
    (1080, 2412),
    (1125, 2436),
    (1170, 2532),
    (1179, 2556),
    (1200, 1920),
    (1206, 2622),
    (1242, 2208),
    (1242, 2688),
    (1284, 2778),
    (1290, 2796),
    (1320, 2868),
    (1440, 2560),
    (1440, 3088),
    (1440, 3120),
    (1440, 3200),
    (1440, 3440),
    (1536, 2048),
    (1600, 2560),
    (1668, 2388),
    (2048, 2732),
    (2160, 3840),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpecialCategory {
    Screenshot,
    Chat,
}

fn norm_dir(name: &str) -> String {
    static WS_RE: OnceLock<Regex> = OnceLock::new();
    let s = strip_accents_lower(name);
    let re = WS_RE.get_or_init(|| Regex::new(r"[\s_-]+").unwrap());
    re.replace_all(&s, " ").trim().to_string()
}

pub fn apply_time_shift(
    dt: Option<NaiveDateTime>,
    shift_hours: i32,
    shift_minutes: i32,
    device_filter: &str,
    meta: &MediaMetadata,
) -> Option<NaiveDateTime> {
    let base_dt = dt?;
    if shift_hours == 0 && shift_minutes == 0 {
        return Some(base_dt);
    }
    let flt = device_filter.trim().to_lowercase();
    if !flt.is_empty() {
        let fname = meta
            .path
            .file_name()
            .map(|n| n.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        let cam = meta.camera_label().to_lowercase();
        let hay = format!("{cam} {fname}");
        if !hay.contains(&flt) {
            return Some(base_dt);
        }
    }
    let total_mins = (shift_hours as i64) * 60 + (shift_minutes as i64);
    Some(base_dt + Duration::minutes(total_mins))
}

pub fn classify_screenshot_or_chat(meta: &MediaMetadata) -> Option<SpecialCategory> {
    static SCR_RE: OnceLock<Regex> = OnceLock::new();
    static CHAT_RE: OnceLock<Regex> = OnceLock::new();

    let scr_dirs = [
        "screenshots",
        "screenshot",
        "snimky obrazovky",
        "screenrecorder",
        "screen recordings",
    ];
    let chat_dirs = [
        "whatsapp",
        "whatsapp images",
        "whatsapp video",
        "messenger",
        "facebook",
        "telegram",
        "viber",
        "signal",
        "snapchat",
        "instagram",
    ];

    if let Some(parent) = meta.path.parent() {
        let comps: Vec<_> = parent.components().collect();
        for comp in comps.iter().rev().take(3) {
            let nd = norm_dir(&comp.as_os_str().to_string_lossy());
            if scr_dirs.contains(&nd.as_str()) {
                return Some(SpecialCategory::Screenshot);
            }
            if chat_dirs.contains(&nd.as_str()) {
                return Some(SpecialCategory::Chat);
            }
        }
    }

    if meta.user_comment.to_lowercase().contains("screenshot")
        || meta.software.to_lowercase().contains("screenshot")
    {
        return Some(SpecialCategory::Screenshot);
    }

    let fname = meta
        .path
        .file_name()
        .map(|n| n.to_string_lossy())
        .unwrap_or_default();

    let scr_re = SCR_RE.get_or_init(|| {
        Regex::new(r"(?i)(?:screenshot|sn[ií]mek[\s_-]*obrazovky|screen[\s_-]*shot|screenrecorder|captura|^scr[_-])").unwrap()
    });
    if scr_re.is_match(&fname) {
        return Some(SpecialCategory::Screenshot);
    }

    let chat_re = CHAT_RE.get_or_init(|| {
        Regex::new(r"(?i)(?:^(?:IMG|VID|PTT|AUD)-\d{8}-WA\d+|whatsapp[\s_-]*(?:image|video|photo)|^FB_IMG_\d+|^received_\d{8,}|^signal-\d{4}-\d{2}-\d{2}|viber[\s_-]*image|messenger[\s_-]*image)").unwrap()
    });
    if chat_re.is_match(&fname) {
        return Some(SpecialCategory::Chat);
    }

    if !meta.is_video
        && ext_lower(&meta.path) == "png"
        && meta.camera_make.is_empty()
        && meta.camera_model.is_empty()
        && meta.width > 0
        && meta.height > 0
    {
        let pair = (meta.width.min(meta.height), meta.width.max(meta.height));
        if COMMON_SCREEN_SIZES.contains(&pair) {
            return Some(SpecialCategory::Screenshot);
        }
    }

    None
}

pub fn cluster_events_by_time_gap(
    metas: &[MediaMetadata],
    skip_paths: &HashSet<PathBuf>,
    gap_hours: f64,
    min_photos: usize,
) -> HashMap<PathBuf, String> {
    let mut candidates: Vec<&MediaMetadata> = metas
        .iter()
        .filter(|m| m.capture_dt.is_some() && !skip_paths.contains(&m.path))
        .collect();

    let min_req = min_photos.max(2);
    if candidates.len() < min_req {
        return HashMap::new();
    }

    candidates.sort_by(|a, b| {
        a.capture_dt
            .cmp(&b.capture_dt)
            .then_with(|| a.path.to_string_lossy().to_lowercase().cmp(&b.path.to_string_lossy().to_lowercase()))
    });

    let max_gap = Duration::seconds((gap_hours.max(0.5) * 3600.0) as i64);
    let mut clusters: Vec<Vec<&MediaMetadata>> = Vec::new();
    let mut cur: Vec<&MediaMetadata> = vec![candidates[0]];

    for &m in &candidates[1..] {
        let prev_dt = cur.last().unwrap().capture_dt.unwrap();
        let cur_dt = m.capture_dt.unwrap();
        if (cur_dt - prev_dt) <= max_gap {
            cur.push(m);
        } else {
            clusters.push(cur);
            cur = vec![m];
        }
    }
    clusters.push(cur);

    let valid: Vec<Vec<&MediaMetadata>> = clusters
        .into_iter()
        .filter(|c| c.len() >= min_req)
        .collect();
    if valid.is_empty() {
        return HashMap::new();
    }

    let mut base_labels = Vec::with_capacity(valid.len());
    let mut counts: HashMap<String, usize> = HashMap::new();

    for c in &valid {
        let start = c.first().unwrap().capture_dt.unwrap();
        let end = c.last().unwrap().capture_dt.unwrap();
        let lbl = if start.date() == end.date() {
            format!("Událost {:02}.{:02}.{:04}", start.day(), start.month(), start.year())
        } else if start.year() == end.year() && start.month() == end.month() {
            format!(
                "Událost {:02}.–{:02}.{:02}.{:04}",
                start.day(),
                end.day(),
                end.month(),
                end.year()
            )
        } else if start.year() == end.year() {
            format!(
                "Událost {:02}.{:02}.–{:02}.{:02}.{:04}",
                start.day(),
                start.month(),
                end.day(),
                end.month(),
                end.year()
            )
        } else {
            format!(
                "Událost {:02}.{:02}.{:04}–{:02}.{:02}.{:04}",
                start.day(),
                start.month(),
                start.year(),
                end.day(),
                end.month(),
                end.year()
            )
        };
        *counts.entry(lbl.clone()).or_insert(0) += 1;
        base_labels.push(lbl);
    }

    let mut seen_idx: HashMap<String, usize> = HashMap::new();
    let mut result = HashMap::new();

    for (c, lbl) in valid.into_iter().zip(base_labels) {
        let final_lbl = if counts.get(&lbl).copied().unwrap_or(0) > 1 {
            let idx = seen_idx.entry(lbl.clone()).or_insert(0);
            *idx += 1;
            format!("{lbl} ({idx})")
        } else {
            lbl
        };
        for m in c {
            result.insert(m.path.clone(), final_lbl.clone());
        }
    }

    result
}

pub fn detect_burst_extras(
    metas: &[MediaMetadata],
    skip_paths: &HashSet<PathBuf>,
    window_seconds: f64,
    min_burst_size: usize,
    sharpness_by_path: &HashMap<PathBuf, f64>,
) -> HashSet<PathBuf> {
    let mut photos: Vec<&MediaMetadata> = metas
        .iter()
        .filter(|m| !m.is_video && m.capture_dt.is_some() && !skip_paths.contains(&m.path))
        .collect();

    let min_req = min_burst_size.max(2);
    if photos.len() < min_req {
        return HashSet::new();
    }

    photos.sort_by(|a, b| {
        a.capture_dt
            .cmp(&b.capture_dt)
            .then_with(|| a.path.to_string_lossy().to_lowercase().cmp(&b.path.to_string_lossy().to_lowercase()))
    });

    let max_delta = Duration::milliseconds((window_seconds.max(0.5) * 1000.0) as i64);
    let mut groups: Vec<Vec<&MediaMetadata>> = Vec::new();
    let mut cur: Vec<&MediaMetadata> = vec![photos[0]];

    for &m in &photos[1..] {
        let prev = *cur.last().unwrap();
        let same_cam = prev.camera_model.is_empty()
            || m.camera_model.is_empty()
            || prev.camera_model == m.camera_model;
        if same_cam && (m.capture_dt.unwrap() - prev.capture_dt.unwrap()) <= max_delta {
            cur.push(m);
        } else {
            groups.push(cur);
            cur = vec![m];
        }
    }
    groups.push(cur);

    let mut extras = HashSet::new();
    for grp in groups {
        if grp.len() < min_req {
            continue;
        }
        let best = grp
            .iter()
            .copied()
            .max_by(|a, b| {
                let sa = sharpness_by_path.get(&a.path).copied().unwrap_or(0.0);
                let sb = sharpness_by_path.get(&b.path).copied().unwrap_or(0.0);
                sa.partial_cmp(&sb)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| a.pixel_count().cmp(&b.pixel_count()))
                    .then_with(|| a.file_size.cmp(&b.file_size))
            })
            .unwrap();

        for m in grp {
            if m.path != best.path {
                extras.insert(m.path.clone());
            }
        }
    }

    extras
}

pub fn norm_path_key(p: &Path) -> String {
    let abs = if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|c| c.join(p))
            .unwrap_or_else(|_| p.to_path_buf())
    };
    let mut cleaned = PathBuf::new();
    for comp in abs.components() {
        match comp {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                cleaned.pop();
            }
            other => cleaned.push(other.as_os_str()),
        }
    }
    cleaned.to_string_lossy().to_lowercase()
}
