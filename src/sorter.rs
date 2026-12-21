//! Vysokovýkonné paralelní jádro FotoTřídiče (Rayon + O(1) indexace + přírůstkový merge + Win32 CopyFileW + Undo žurnál).

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Instant, UNIX_EPOCH};

use chrono::{Datelike, Local, NaiveDate, NaiveDateTime};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::albums::extract_specific_album_name;
use crate::duplicates::{compute_partial_hash, DuplicateIndex, MatchType};
use crate::geocoder::{month_name_cz, sanitize_folder_name, OfflineGeocoder, OfflineLocation};
use crate::metadata::{
    ext_lower, extract_and_analyze_single_pass, is_ignored_system_dir, is_ignored_system_file,
    is_photo_ext, is_sidecar_ext, is_video_ext, parse_google_takeout_json, MediaMetadata,
};
use crate::smart_features::{
    apply_time_shift, classify_screenshot_or_chat, cluster_events_by_time_gap, detect_burst_extras,
    norm_path_key, SpecialCategory,
};
use crate::wic_win32::{fast_copy_file, get_disk_free_bytes};

pub const UNDO_LOG_FILENAME: &str = ".fototridic_posledni_akce.json";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SortConfig {
    pub source_dirs: Vec<PathBuf>,
    pub dest_dir: PathBuf,
    pub primary_mode: String,
    pub time_format: String,
    pub location_format: String,
    pub include_videos: bool,
    pub use_mtime_fallback: bool,
    pub use_takeout_json: bool,
    pub operation: String,
    pub dry_run: bool,

    pub duplicate_detection: String,
    pub duplicate_action: String,
    pub duplicates_folder_name: String,
    pub visual_threshold: u32,

    pub unknown_date_folder: String,
    pub unknown_location_folder: String,

    pub move_other_files: bool,
    pub other_files_folder_name: String,

    pub album_mode: String,
    pub albums_root_folder_name: String,

    pub rename_mode: String,

    pub separate_videos_mode: String,
    pub videos_folder_name: String,
    pub separate_raws: bool,
    pub raws_folder_name: String,
    pub group_by_camera: bool,

    pub pair_sidecars: bool,
    pub min_file_size_kb: u64,
    pub date_from: Option<NaiveDate>,
    pub date_to: Option<NaiveDate>,
    pub scan_existing_dest: bool,
    pub skip_already_in_dest: bool,
    pub remove_empty_source_dirs: bool,

    pub auto_cluster_events: bool,
    pub event_gap_hours: f64,
    pub event_min_photos: usize,

    pub separate_screenshots_chats: bool,
    pub screenshots_folder_name: String,
    pub chats_folder_name: String,

    pub detect_blurry: bool,
    pub blur_threshold: f64,
    pub blurry_folder_name: String,

    pub separate_bursts: bool,
    pub burst_window_seconds: f64,
    pub burst_min_photos: usize,
    pub burst_folder_name: String,

    pub detect_corrupt: bool,
    pub corrupt_folder_name: String,

    pub time_shift_enabled: bool,
    pub time_shift_hours: i32,
    pub time_shift_minutes: i32,
    pub time_shift_device_filter: String,

    pub backup_dest_dir: Option<PathBuf>,
}

impl Default for SortConfig {
    fn default() -> Self {
        Self {
            source_dirs: Vec::new(),
            dest_dir: PathBuf::new(),
            primary_mode: "time_then_place".to_string(),
            time_format: "Y/M".to_string(),
            location_format: "country/city".to_string(),
            include_videos: true,
            use_mtime_fallback: true,
            use_takeout_json: true,
            operation: "copy".to_string(),
            dry_run: false,

            duplicate_detection: "exact_and_visual".to_string(),
            duplicate_action: "subfolder".to_string(),
            duplicates_folder_name: "duplikáty".to_string(),
            visual_threshold: 5,

            unknown_date_folder: "Neznámé_datum".to_string(),
            unknown_location_folder: "Bez_polohy".to_string(),

            move_other_files: true,
            other_files_folder_name: "Ostatní_soubory".to_string(),

            album_mode: "subfolder".to_string(),
            albums_root_folder_name: "Alba".to_string(),

            rename_mode: "keep".to_string(),

            separate_videos_mode: "none".to_string(),
            videos_folder_name: "Videa".to_string(),
            separate_raws: false,
            raws_folder_name: "RAW".to_string(),
            group_by_camera: false,

            pair_sidecars: true,
            min_file_size_kb: 0,
            date_from: None,
            date_to: None,
            scan_existing_dest: true,
            skip_already_in_dest: true,
            remove_empty_source_dirs: false,

            auto_cluster_events: false,
            event_gap_hours: 6.0,
            event_min_photos: 5,

            separate_screenshots_chats: false,
            screenshots_folder_name: "Screenshoty".to_string(),
            chats_folder_name: "Zprávy_a_chaty".to_string(),

            detect_blurry: false,
            blur_threshold: 65.0,
            blurry_folder_name: "Rozmazané".to_string(),

            separate_bursts: false,
            burst_window_seconds: 2.0,
            burst_min_photos: 3,
            burst_folder_name: "Série".to_string(),

            detect_corrupt: false,
            corrupt_folder_name: "Poškozené".to_string(),

            time_shift_enabled: false,
            time_shift_hours: 0,
            time_shift_minutes: 0,
            time_shift_device_filter: String::new(),

            backup_dest_dir: None,
        }
    }
}

impl SortConfig {
    pub fn normalized_sources(&self) -> Vec<PathBuf> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for p in &self.source_dirs {
            if p.as_os_str().is_empty() {
                continue;
            }
            let key = norm_path_key(p);
            if seen.insert(key) {
                out.push(p.clone());
            }
        }
        out
    }
}

#[derive(Debug, Clone)]
pub struct PlannedItem {
    pub source_path: PathBuf,
    pub target_path: Option<PathBuf>,
    pub sidecars: Vec<(PathBuf, PathBuf)>,
    pub status: String, // "planned", "duplicate", "other_file", "skipped_dup", "already_in_dest", "filtered", "corrupt", "done", "error"
    pub is_duplicate: bool,
    pub duplicate_type: Option<MatchType>,
    pub duplicate_of: Option<PathBuf>,
    pub is_other_file: bool,
    pub album_name: Option<String>,
    pub special_tag: Option<String>,
    pub sharpness_score: Option<f64>,
    pub date_label: String,
    pub date_source: String,
    pub location_label: String,
    pub file_size: u64,
    pub error_message: String,
}

#[derive(Debug, Clone, Default)]
pub struct SortStats {
    pub total_found: usize,
    pub media_found: usize,
    pub other_found: usize,
    pub sidecars_paired: usize,
    pub filtered_out: usize,
    pub already_in_dest_count: usize,
    pub originals_count: usize,
    pub albums_detected_count: usize,
    pub events_detected_count: usize,
    pub takeout_matched_count: usize,
    pub videos_separated_count: usize,
    pub raws_separated_count: usize,
    pub screenshots_count: usize,
    pub chats_count: usize,
    pub blurry_count: usize,
    pub burst_extras_count: usize,
    pub corrupt_count: usize,
    pub other_planned_count: usize,
    pub duplicates_exact: usize,
    pub duplicates_visual: usize,
    pub skipped_duplicates: usize,
    pub processed_ok: usize,
    pub backup_copied_ok: usize,
    pub empty_dirs_removed: usize,
    pub errors_count: usize,
    pub total_bytes_planned: u64,
}

#[derive(Debug, Clone)]
pub struct ProgressInfo {
    pub phase: String, // "scan", "index_dest", "analyze", "execute"
    pub current: usize,
    pub total: usize,
    pub filename: String,
    pub target_rel: String,
    pub status_label: String,
    pub eta_seconds: Option<f64>,
    pub speed_items_per_sec: Option<f64>,
}

pub fn format_eta_cz(seconds: Option<f64>) -> String {
    let Some(s) = seconds else {
        return String::new();
    };
    if !s.is_finite() || s < 0.0 {
        return String::new();
    }
    let total = s.round() as u64;
    if total <= 1 {
        return "zbývá < 1 s".to_string();
    }
    if total < 60 {
        return format!("zbývá cca {total} s");
    }
    let mins = total / 60;
    let secs = total % 60;
    if mins < 60 {
        if secs == 0 || mins >= 15 {
            format!("zbývá cca {mins} min")
        } else {
            format!("zbývá cca {mins} min {secs:02} s")
        }
    } else {
        let hours = mins / 60;
        let rem_m = mins % 60;
        if rem_m == 0 {
            format!("zbývá cca {hours} hod")
        } else {
            format!("zbývá cca {hours} hod {rem_m} min")
        }
    }
}

pub struct EtaEstimator {
    total_items: usize,
    start_time: Instant,
    samples: VecDeque<(Instant, usize)>,
    ema_rate: Option<f64>,
    window_secs: f64,
}

impl EtaEstimator {
    pub fn new(total_items: usize) -> Self {
        let now = Instant::now();
        let mut samples = VecDeque::with_capacity(32);
        samples.push_back((now, 0));
        Self {
            total_items,
            start_time: now,
            samples,
            ema_rate: None,
            window_secs: 6.0,
        }
    }

    pub fn reset(&mut self, total_items: usize) {
        *self = Self::new(total_items);
    }

    pub fn update(&mut self, completed_items: usize) -> (Option<f64>, Option<f64>) {
        let now = Instant::now();
        let elapsed_total = now.duration_since(self.start_time).as_secs_f64();
        self.samples.push_back((now, completed_items));

        while self.samples.len() > 2 {
            let first_t = self.samples.front().unwrap().0;
            if now.duration_since(first_t).as_secs_f64() > self.window_secs {
                self.samples.pop_front();
            } else {
                break;
            }
        }

        if self.total_items == 0 || completed_items == 0 {
            return (None, None);
        }
        if completed_items >= self.total_items {
            let avg = if elapsed_total > 0.001 {
                Some((completed_items as f64) / elapsed_total)
            } else {
                None
            };
            return (Some(0.0), avg);
        }

        if elapsed_total < 0.20 && completed_items < 3 {
            return (None, None);
        }

        let (t0, c0) = *self.samples.front().unwrap();
        let dt_win = now.duration_since(t0).as_secs_f64();
        let dc_win = completed_items.saturating_sub(c0);

        let win_rate = if dt_win >= 0.15 && dc_win > 0 {
            (dc_win as f64) / dt_win
        } else if elapsed_total > 0.001 {
            (completed_items as f64) / elapsed_total
        } else {
            0.0
        };

        if win_rate <= 0.0 {
            return (None, None);
        }

        let rate = match self.ema_rate {
            None => win_rate,
            Some(prev) => 0.35 * win_rate + 0.65 * prev,
        };
        self.ema_rate = Some(rate);

        let remaining = (self.total_items - completed_items) as f64;
        (Some((remaining / rate).max(0.0)), Some(rate))
    }
}

pub fn parse_user_date(raw: &str) -> Result<Option<NaiveDate>, String> {
    let text = raw.trim();
    if text.is_empty() {
        return Ok(None);
    }
    let normalized: String = text.split_whitespace().collect();
    for fmt in [
        "%d.%m.%Y",
        "%Y-%m-%d",
        "%d/%m/%Y",
        "%Y/%m/%d",
        "%d-%m-%Y",
    ] {
        if let Ok(d) = NaiveDate::parse_from_str(&normalized, fmt) {
            return Ok(Some(d));
        }
    }
    // Podpora 1.5.2024 bez úvodních nul
    let parts_dot: Vec<&str> = normalized.split('.').filter(|s| !s.is_empty()).collect();
    if parts_dot.len() == 3 {
        if let (Ok(d), Ok(m), Ok(y)) = (
            parts_dot[0].parse::<u32>(),
            parts_dot[1].parse::<u32>(),
            parts_dot[2].parse::<i32>(),
        ) {
            if let Some(nd) = NaiveDate::from_ymd_opt(y, m, d) {
                return Ok(Some(nd));
            }
        }
    }
    Err(format!(
        "Neplatné datum '{text}'. Použijte např. 01.05.2023 nebo 2023-05-01."
    ))
}

pub fn check_disk_space(
    dest_dir: &Path,
    required_bytes: u64,
    operation: &str,
    source_dirs: &[PathBuf],
) -> (bool, u64, String) {
    if required_bytes == 0 {
        return (true, 0, String::new());
    }
    let Some(free_bytes) = get_disk_free_bytes(dest_dir) else {
        return (true, 0, String::new());
    };

    if operation == "move" && !source_dirs.is_empty() {
        let dst_drive = dest_dir
            .components()
            .next()
            .map(|c| c.as_os_str().to_string_lossy().to_lowercase());
        let all_same_drive = source_dirs.iter().all(|s| {
            s.components()
                .next()
                .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
                == dst_drive
        });
        if all_same_drive {
            return (true, free_bytes, String::new());
        }
    }

    let safety = 32 * 1024 * 1024;
    if free_bytes < required_bytes.saturating_add(safety) {
        let need_mb = (required_bytes as f64) / (1024.0 * 1024.0);
        let free_mb = (free_bytes as f64) / (1024.0 * 1024.0);
        return (
            false,
            free_bytes,
            format!(
                "Nedostatek místa na cílovém disku! Potřeba: {need_mb:.1} MB, volné místo: {free_mb:.1} MB."
            ),
        );
    }
    (true, free_bytes, String::new())
}

pub fn format_time_parts(
    dt: Option<NaiveDateTime>,
    style: &str,
    unknown_folder: &str,
    album: Option<&str>,
    album_mode: &str,
) -> Vec<String> {
    if style == "none" {
        return match (album, album_mode) {
            (Some(alb), "year_prefix" | "date_suffix") => vec![alb.to_string()],
            _ => Vec::new(),
        };
    }

    let Some(dt) = dt else {
        let unk = sanitize_folder_name(unknown_folder, "Neznámé_datum");
        return match (album, album_mode) {
            (Some(alb), "year_prefix" | "date_suffix") => {
                vec![sanitize_folder_name(&format!("{unk} - {alb}"), &unk)]
            }
            _ => vec![unk],
        };
    };

    let y = format!("{:04}", dt.year());
    let m = format!("{:02}", dt.month());
    let d = format!("{:02}", dt.day());
    let m_cz = month_name_cz(dt.month());

    let mut parts = match style {
        "Y" => vec![y],
        "Y/M" => vec![y, m],
        "Y/M_cz" => vec![y, m_cz.to_string()],
        "Y/M_name" => vec![y, format!("{m} - {m_cz}")],
        "Y/M/D" => vec![y, m, d],
        "Y/Y-M-D" => vec![y.clone(), format!("{y}-{m}-{d}")],
        "Y-M" => vec![format!("{y}-{m}")],
        "Y-M-D" => vec![format!("{y}-{m}-{d}")],
        "Y_M_cz" => vec![format!("{y} - {m_cz}")],
        _ => vec![y, m],
    };

    if let Some(alb) = album {
        if !parts.is_empty() {
            if album_mode == "year_prefix" {
                parts[0] = sanitize_folder_name(&format!("{} - {}", parts[0], alb), &parts[0]);
            } else if album_mode == "date_suffix" {
                let last = parts.len() - 1;
                parts[last] =
                    sanitize_folder_name(&format!("{} - {}", parts[last], alb), &parts[last]);
            }
        }
    }

    parts
}

pub fn build_relative_folder(
    dt: Option<NaiveDateTime>,
    location: Option<&OfflineLocation>,
    cfg: &SortConfig,
    album: Option<&str>,
    is_video: bool,
    is_raw: bool,
    camera_label: &str,
) -> PathBuf {
    if cfg.separate_videos_mode == "root" && is_video {
        let v_root = sanitize_folder_name(&cfg.videos_folder_name, "Videa");
        let t_parts = format_time_parts(
            dt,
            &cfg.time_format,
            &cfg.unknown_date_folder,
            album,
            &cfg.album_mode,
        );
        let mut out = PathBuf::from(v_root);
        for p in t_parts {
            out.push(p);
        }
        if cfg.album_mode == "subfolder" {
            if let Some(alb) = album {
                out.push(alb);
            }
        }
        return out;
    }

    if let (Some(alb), "separate") = (album, cfg.album_mode.as_str()) {
        let root_alb = sanitize_folder_name(&cfg.albums_root_folder_name, "Alba");
        let mut out = PathBuf::from(root_alb);
        if let Some(d) = dt {
            out.push(sanitize_folder_name(
                &format!("{:04} - {}", d.year(), alb),
                alb,
            ));
        } else {
            out.push(alb);
        }
        if cfg.separate_videos_mode == "subfolder" && is_video {
            out.push(sanitize_folder_name(&cfg.videos_folder_name, "Videa"));
        } else if cfg.separate_raws && is_raw {
            out.push(sanitize_folder_name(&cfg.raws_folder_name, "RAW"));
        }
        return out;
    }

    let t_parts = format_time_parts(
        dt,
        &cfg.time_format,
        &cfg.unknown_date_folder,
        album,
        &cfg.album_mode,
    );
    let l_parts = match location {
        Some(loc) => loc.format_parts(&cfg.location_format),
        None => vec![sanitize_folder_name(
            &cfg.unknown_location_folder,
            "Bez_polohy",
        )],
    };

    let mut parts = match cfg.primary_mode.as_str() {
        "time_only" => t_parts,
        "place_only" => l_parts,
        "place_then_time" => {
            let mut v = l_parts;
            v.extend(t_parts);
            v
        }
        _ => {
            let mut v = t_parts;
            v.extend(l_parts);
            v
        }
    };

    if cfg.album_mode == "subfolder" {
        if let Some(alb) = album {
            parts.push(alb.to_string());
        }
    }

    if cfg.group_by_camera && !camera_label.is_empty() {
        let cam_clean = sanitize_folder_name(camera_label, "");
        if !cam_clean.is_empty() {
            parts.push(cam_clean);
        }
    }

    if cfg.separate_videos_mode == "subfolder" && is_video {
        parts.push(sanitize_folder_name(&cfg.videos_folder_name, "Videa"));
    } else if cfg.separate_raws && is_raw {
        parts.push(sanitize_folder_name(&cfg.raws_folder_name, "RAW"));
    }

    if parts.is_empty() {
        PathBuf::from(".")
    } else {
        let mut p = PathBuf::new();
        for seg in parts {
            p.push(seg);
        }
        p
    }
}

pub fn format_desired_filename(
    source_path: &Path,
    dt: Option<NaiveDateTime>,
    location: Option<&OfflineLocation>,
    rename_mode: &str,
    camera_label: &str,
) -> (String, bool) {
    let orig_name = source_path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "soubor".to_string());

    if rename_mode == "keep" || dt.is_none() {
        return (orig_name, false);
    }
    let dt = dt.unwrap();
    let ext = source_path
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy().to_lowercase()))
        .unwrap_or_default();
    let stamp = dt.format("%Y-%m-%d_%H-%M-%S").to_string();

    if rename_mode == "date_original" {
        let stem = source_path
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        if stem.starts_with(&stamp) || stem.starts_with(&dt.format("%Y%m%d_%H%M%S").to_string()) {
            return (format!("{stem}{ext}"), false);
        }
        let clean_stem = sanitize_folder_name(&stem, "foto");
        return (format!("{stamp}_{clean_stem}{ext}"), false);
    }

    if rename_mode == "date_place" {
        if let Some(loc) = location {
            if !loc.city.is_empty() {
                let city = sanitize_folder_name(&loc.city, "").replace(' ', "-");
                if !city.is_empty() {
                    return (format!("{stamp}_{city}{ext}"), true);
                }
            }
        }
        return (format!("{stamp}{ext}"), true);
    }

    if rename_mode == "date_camera" {
        if !camera_label.is_empty() {
            let cam = sanitize_folder_name(camera_label, "").replace(' ', "-");
            if !cam.is_empty() {
                return (format!("{stamp}_{cam}{ext}"), true);
            }
        }
        return (format!("{stamp}{ext}"), true);
    }

    // date_seq
    (format!("{stamp}{ext}"), true)
}

struct TargetDirNameCache {
    reserved_by_dir: HashMap<String, HashSet<String>>,
}

impl TargetDirNameCache {
    fn new() -> Self {
        Self {
            reserved_by_dir: HashMap::new(),
        }
    }

    fn ensure_dir_loaded(&mut self, target_dir: &Path) -> &mut HashSet<String> {
        let key = norm_path_key(target_dir);
        self.reserved_by_dir.entry(key).or_insert_with(|| {
            let mut names = HashSet::new();
            if let Ok(rd) = fs::read_dir(target_dir) {
                for entry in rd.flatten() {
                    names.insert(entry.file_name().to_string_lossy().to_lowercase());
                }
            }
            names
        })
    }

    fn reserve(&mut self, target_dir: &Path, desired_name: &str, always_number: bool) -> PathBuf {
        let reserved = self.ensure_dir_loaded(target_dir);
        let p = Path::new(desired_name);
        let stem = p
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| desired_name.to_string());
        let suffix = p
            .extension()
            .map(|e| format!(".{}", e.to_string_lossy()))
            .unwrap_or_default();

        if !always_number {
            let kl = desired_name.to_lowercase();
            if !reserved.contains(&kl) {
                reserved.insert(kl);
                return target_dir.join(desired_name);
            }
            let mut counter = 2usize;
            loop {
                let cand = format!("{stem}_{counter}{suffix}");
                let cl = cand.to_lowercase();
                if !reserved.contains(&cl) {
                    reserved.insert(cl);
                    return target_dir.join(cand);
                }
                counter += 1;
            }
        } else {
            let mut counter = 1usize;
            loop {
                let cand = format!("{stem}_{counter:03}{suffix}");
                let cl = cand.to_lowercase();
                if !reserved.contains(&cl) {
                    reserved.insert(cl);
                    return target_dir.join(cand);
                }
                counter += 1;
            }
        }
    }
}

#[derive(Clone)]
struct ScannedMediaEntry {
    path: PathBuf,
    root: PathBuf,
    size: u64,
    mtime_secs: Option<i64>,
    sidecars: Vec<PathBuf>,
    takeout_cand: Option<PathBuf>,
}

#[derive(Clone)]
struct ScannedOtherEntry {
    path: PathBuf,
    root: PathBuf,
    size: u64,
}

#[derive(Clone)]
struct AnalyzedMedia {
    entry: ScannedMediaEntry,
    meta: MediaMetadata,
    is_corrupt: bool,
    sharpness: Option<f64>,
    pixel_h: Option<String>,
    dhash: Option<u64>,
    partial_h: Option<String>,
    full_h: Option<String>,
}

fn is_path_inside(child: &Path, parent: &Path) -> bool {
    let ck = norm_path_key(child);
    let mut pk = norm_path_key(parent);
    if ck == pk {
        return true;
    }
    if !pk.ends_with('\\') && !pk.ends_with('/') {
        pk.push(std::path::MAIN_SEPARATOR);
    }
    ck.starts_with(&pk)
}

#[derive(Debug, Serialize, Deserialize)]
struct UndoRecord {
    src: String,
    dst: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct UndoJournal {
    timestamp: String,
    operation: String,
    dest_dir: String,
    records: Vec<UndoRecord>,
}

pub struct PhotoSorter {
    pub config: SortConfig,
    pub cancel_requested: Arc<AtomicBool>,
    geocoder: OfflineGeocoder,
}

impl PhotoSorter {
    pub fn new(config: SortConfig) -> Self {
        Self {
            config,
            cancel_requested: Arc::new(AtomicBool::new(false)),
            geocoder: OfflineGeocoder::new(),
        }
    }

    pub fn request_cancel(&self) {
        self.cancel_requested.store(true, Ordering::Relaxed);
    }

    fn is_cancelled(&self) -> bool {
        self.cancel_requested.load(Ordering::Relaxed)
    }

    fn scan_sources(
        &self,
        sources: &[PathBuf],
        progress_cb: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
    ) -> (Vec<ScannedMediaEntry>, Vec<ScannedOtherEntry>, usize) {
        let dest_abs = &self.config.dest_dir;
        let skip_dest_subtree = !dest_abs.as_os_str().is_empty()
            && sources
                .iter()
                .any(|s| norm_path_key(dest_abs) != norm_path_key(s) && is_path_inside(dest_abs, s));

        let mut media_entries = Vec::new();
        let mut other_entries = Vec::new();
        let mut paired_sidecars_total = 0usize;
        let mut seen_files = HashSet::new();
        let mut scanned_dirs = 0usize;

        let edited_re =
            regex::Regex::new(r"(?i)[-_](?:edited|upraveno|edit)$").expect("valid regex");

        for sroot in sources {
            if !sroot.exists() {
                continue;
            }
            let mut stack = vec![sroot.clone()];
            while let Some(cur_dir) = stack.pop() {
                if self.is_cancelled() {
                    return (media_entries, other_entries, paired_sidecars_total);
                }
                if skip_dest_subtree && is_path_inside(&cur_dir, dest_abs) {
                    continue;
                }

                let Ok(rd) = fs::read_dir(&cur_dir) else {
                    continue;
                };
                scanned_dirs += 1;

                let mut subdirs = Vec::new();
                let mut dir_media: Vec<(PathBuf, String, String, u64, Option<i64>)> = Vec::new();
                let mut dir_sidecars: Vec<(PathBuf, String)> = Vec::new();
                let mut dir_jsons: HashMap<String, PathBuf> = HashMap::new();
                let mut dir_others: Vec<(PathBuf, u64)> = Vec::new();

                for entry in rd.flatten() {
                    let fname_os = entry.file_name();
                    let fname = fname_os.to_string_lossy();
                    if fname == UNDO_LOG_FILENAME {
                        continue;
                    }
                    let Ok(ft) = entry.file_type() else {
                        continue;
                    };
                    let fpath = entry.path();
                    if ft.is_dir() {
                        let fl = fname.to_lowercase();
                        if fl == "_vyřazené" || fl == "_vyrazene" || is_ignored_system_dir(&fname) {
                            continue;
                        }
                        if !(skip_dest_subtree && is_path_inside(&fpath, dest_abs)) {
                            subdirs.push(fpath);
                        }
                        continue;
                    }
                    if !ft.is_file() || is_ignored_system_file(&fname) {
                        continue;
                    }

                    let fk = norm_path_key(&fpath);
                    if !seen_files.insert(fk) {
                        continue;
                    }

                    let (sz, mt) = match entry.metadata() {
                        Ok(md) => {
                            let m = md
                                .modified()
                                .ok()
                                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                                .map(|d| d.as_secs() as i64);
                            (md.len(), m)
                        }
                        Err(_) => (0, None),
                    };

                    let name_l = fname.to_lowercase();
                    let ext = ext_lower(&fpath);
                    if is_photo_ext(&ext) || (self.config.include_videos && is_video_ext(&ext)) {
                        let stem_l = fpath
                            .file_stem()
                            .map(|s| s.to_string_lossy().to_lowercase())
                            .unwrap_or_default();
                        dir_media.push((fpath, name_l, stem_l, sz, mt));
                    } else if self.config.pair_sidecars && is_sidecar_ext(&ext) {
                        let stem_l = fpath
                            .file_stem()
                            .map(|s| s.to_string_lossy().to_lowercase())
                            .unwrap_or_default();
                        dir_sidecars.push((fpath, stem_l));
                    } else if ext == "json" {
                        dir_jsons.insert(name_l, fpath);
                    } else {
                        dir_others.push((fpath, sz));
                    }
                }

                subdirs.sort_by(|a, b| {
                    b.file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .to_lowercase()
                        .cmp(
                            &a.file_name()
                                .unwrap_or_default()
                                .to_string_lossy()
                                .to_lowercase(),
                        )
                });
                stack.extend(subdirs);

                dir_media.sort_by(|a, b| a.1.cmp(&b.1));

                let mut sc_map: HashMap<String, Vec<PathBuf>> = HashMap::new();
                for (scp, sc_stem) in &dir_sidecars {
                    sc_map.entry(sc_stem.clone()).or_default().push(scp.clone());
                }

                let mut claimed_sc: HashSet<PathBuf> = HashSet::new();
                let mut claimed_jsons: HashSet<PathBuf> = HashSet::new();

                for (mpath, mname_l, mstem_l, msize, mmtime) in dir_media {
                    let mut my_sc = Vec::new();
                    if self.config.pair_sidecars {
                        if let Some(list) = sc_map.get(&mstem_l) {
                            for p in list {
                                my_sc.push(p.clone());
                                claimed_sc.insert(p.clone());
                            }
                        }
                        if let Some(list) = sc_map.get(&mname_l) {
                            for p in list {
                                if !my_sc.contains(p) {
                                    my_sc.push(p.clone());
                                    claimed_sc.insert(p.clone());
                                }
                            }
                        }
                        paired_sidecars_total += my_sc.len();
                    }

                    let mut tk_cand: Option<PathBuf> = None;
                    if self.config.use_takeout_json && !dir_jsons.is_empty() {
                        let mut cands = vec![
                            format!("{mname_l}.json"),
                            format!("{mname_l}.supplemental-metadata.json"),
                            format!("{mstem_l}.json"),
                        ];
                        let clean_stem = edited_re.replace(&mstem_l, "");
                        if clean_stem != mstem_l {
                            let dot_ext = mpath
                                .extension()
                                .map(|e| format!(".{}", e.to_string_lossy().to_lowercase()))
                                .unwrap_or_default();
                            cands.push(format!("{clean_stem}{dot_ext}.json"));
                            cands.push(format!("{clean_stem}.json"));
                        }
                        for ck in cands {
                            if let Some(jp) = dir_jsons.get(&ck) {
                                tk_cand = Some(jp.clone());
                                claimed_jsons.insert(jp.clone());
                                break;
                            }
                        }
                    }

                    media_entries.push(ScannedMediaEntry {
                        path: mpath,
                        root: sroot.clone(),
                        size: msize,
                        mtime_secs: mmtime,
                        sidecars: my_sc,
                        takeout_cand: tk_cand,
                    });
                }

                for (scp, _) in dir_sidecars {
                    if !claimed_sc.contains(&scp) {
                        let sz = fs::metadata(&scp).map(|m| m.len()).unwrap_or(0);
                        other_entries.push(ScannedOtherEntry {
                            path: scp,
                            root: sroot.clone(),
                            size: sz,
                        });
                    }
                }

                for (_, jp) in dir_jsons {
                    if claimed_jsons.contains(&jp) {
                        let (_, _, is_tk) = parse_google_takeout_json(&jp);
                        if is_tk {
                            continue;
                        }
                    }
                    let sz = fs::metadata(&jp).map(|m| m.len()).unwrap_or(0);
                    other_entries.push(ScannedOtherEntry {
                        path: jp,
                        root: sroot.clone(),
                        size: sz,
                    });
                }

                for (op, osz) in dir_others {
                    other_entries.push(ScannedOtherEntry {
                        path: op,
                        root: sroot.clone(),
                        size: osz,
                    });
                }

                if scanned_dirs % 20 == 0 {
                    if let Some(cb) = progress_cb {
                        cb(ProgressInfo {
                            phase: "scan".to_string(),
                            current: media_entries.len() + other_entries.len(),
                            total: 0,
                            filename: cur_dir
                                .file_name()
                                .map(|n| n.to_string_lossy().to_string())
                                .unwrap_or_default(),
                            target_rel: String::new(),
                            status_label: format!(
                                "Prohledávání složek ({} fotek/videí)…",
                                media_entries.len()
                            ),
                            eta_seconds: None,
                            speed_items_per_sec: None,
                        });
                    }
                }
            }
        }

        other_entries.sort_by(|a, b| {
            a.path
                .to_string_lossy()
                .to_lowercase()
                .cmp(&b.path.to_string_lossy().to_lowercase())
        });

        (media_entries, other_entries, paired_sidecars_total)
    }

    fn index_existing_destination(
        &self,
        dup_index: &mut DuplicateIndex,
        sources: &[PathBuf],
        progress_cb: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
    ) -> usize {
        let dest = &self.config.dest_dir;
        if dest.as_os_str().is_empty() || !dest.exists() {
            return 0;
        }

        let inbox_roots: Vec<PathBuf> = sources
            .iter()
            .filter(|s| norm_path_key(s) != norm_path_key(dest) && is_path_inside(s, dest))
            .cloned()
            .collect();

        let skip_folders: HashSet<String> = [
            self.config.duplicates_folder_name.to_lowercase(),
            self.config.other_files_folder_name.to_lowercase(),
            self.config.corrupt_folder_name.to_lowercase(),
            "_vyřazené".to_string(),
            "_vyrazene".to_string(),
        ]
        .into_iter()
        .collect();

        let mut existing_files: Vec<(PathBuf, u64, bool)> = Vec::new();
        let mut stack = vec![dest.clone()];

        while let Some(cur) = stack.pop() {
            if self.is_cancelled() {
                return 0;
            }
            if inbox_roots.iter().any(|ib| is_path_inside(&cur, ib)) {
                continue;
            }
            let Ok(rd) = fs::read_dir(&cur) else {
                continue;
            };
            for entry in rd.flatten() {
                let fname = entry.file_name();
                let name_str = fname.to_string_lossy();
                if name_str == UNDO_LOG_FILENAME {
                    continue;
                }
                let Ok(ft) = entry.file_type() else {
                    continue;
                };
                let p = entry.path();
                if ft.is_dir() {
                    if skip_folders.contains(&name_str.to_lowercase())
                        || is_ignored_system_dir(&name_str)
                    {
                        continue;
                    }
                    if inbox_roots.iter().any(|ib| is_path_inside(&p, ib)) {
                        continue;
                    }
                    stack.push(p);
                } else if ft.is_file() && !is_ignored_system_file(&name_str) {
                    let ext = ext_lower(&p);
                    let is_vid = is_video_ext(&ext);
                    if is_photo_ext(&ext) || (self.config.include_videos && is_vid) {
                        let sz = entry.metadata().map(|m| m.len()).unwrap_or(0);
                        existing_files.push((p, sz, is_vid));
                    }
                }
            }
        }

        if existing_files.is_empty() {
            return 0;
        }

        existing_files.sort_by(|a, b| {
            a.0.to_string_lossy()
                .to_lowercase()
                .cmp(&b.0.to_string_lossy().to_lowercase())
        });

        let total = existing_files.len();
        let check_vis = dup_index.check_visual;
        let done_counter = AtomicUsize::new(0);
        let eta_mutex = Mutex::new(EtaEstimator::new(total));

        let computed: Vec<(PathBuf, u64, bool, Option<String>, Option<u64>)> = existing_files
            .into_par_iter()
            .map(|(p, sz, is_vid)| {
                if self.is_cancelled() {
                    return (p, sz, is_vid, None, None);
                }
                let (pix_h, dh) = if !is_vid {
                    crate::duplicates::compute_pixel_signatures(&p, check_vis)
                } else {
                    (None, None)
                };
                let done = done_counter.fetch_add(1, Ordering::Relaxed) + 1;
                if done == 1 || done == total || done % 25 == 0 {
                    if let Some(cb) = progress_cb {
                        let (eta, spd) = eta_mutex
                            .lock()
                            .map(|mut e| e.update(done))
                            .unwrap_or((None, None));
                        cb(ProgressInfo {
                            phase: "index_dest".to_string(),
                            current: done,
                            total,
                            filename: p
                                .file_name()
                                .map(|n| n.to_string_lossy().to_string())
                                .unwrap_or_default(),
                            target_rel: "Cílový archiv".to_string(),
                            status_label: "Kontrola existujícího cíle (analýza pixelů)".to_string(),
                            eta_seconds: eta,
                            speed_items_per_sec: spd,
                        });
                    }
                }
                (p, sz, is_vid, pix_h, dh)
            })
            .collect();

        let mut indexed = 0usize;
        for (p, sz, is_vid, pix_h, dh) in computed {
            if self.is_cancelled() {
                break;
            }
            let parent = p.parent().unwrap_or(dest).to_path_buf();
            dup_index.register_original(
                p.clone(),
                parent,
                p,
                sz,
                is_vid,
                None,
                None,
                pix_h,
                dh,
                true,
            );
            indexed += 1;
        }
        indexed
    }

    pub fn build_plan(
        &self,
        progress_cb: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        log_cb: Option<&(dyn Fn(String) + Send + Sync)>,
    ) -> (Vec<PlannedItem>, SortStats) {
        self.cancel_requested.store(false, Ordering::Relaxed);
        let mut stats = SortStats::default();
        let mut plan: Vec<PlannedItem> = Vec::new();
        let mut name_cache = TargetDirNameCache::new();

        let sources = self.config.normalized_sources();
        if sources.is_empty() {
            return (plan, stats);
        }

        if let Some(lcb) = log_cb {
            lcb(format!(
                "Prohledávám {} zdrojových složek…",
                sources.len()
            ));
        }

        let (media_entries, other_entries, paired_sc) = self.scan_sources(&sources, progress_cb);
        stats.media_found = media_entries.len();
        stats.other_found = other_entries.len();
        stats.sidecars_paired = paired_sc;
        stats.total_found = stats.media_found + stats.other_found;

        if self.is_cancelled() {
            return (plan, stats);
        }

        let check_dups = self.config.duplicate_detection != "off"
            || (self.config.skip_already_in_dest && self.config.dest_dir.exists());
        let check_visual = self.config.duplicate_detection == "exact_and_visual";
        let mut dup_index = DuplicateIndex::new(check_visual, self.config.visual_threshold);

        if (self.config.scan_existing_dest || self.config.skip_already_in_dest)
            && check_dups
            && self.config.dest_dir.exists()
        {
            let existing_cnt =
                self.index_existing_destination(&mut dup_index, &sources, progress_cb);
            if existing_cnt > 0 {
                if let Some(lcb) = log_cb {
                    lcb(format!(
                        "V cílové složce nalezeno {existing_cnt} již vytříděných souborů — nové fotky se plynule sloučí."
                    ));
                }
            }
        }

        let total_to_analyze = media_entries.len() + other_entries.len();
        if total_to_analyze == 0 {
            return (plan, stats);
        }

        let min_bytes = self.config.min_file_size_kb * 1024;
        let mut entries_to_extract = Vec::with_capacity(media_entries.len());

        for entry in media_entries {
            if min_bytes > 0 && entry.size < min_bytes {
                stats.filtered_out += 1;
                plan.push(PlannedItem {
                    source_path: entry.path,
                    target_path: None,
                    sidecars: Vec::new(),
                    status: "filtered".to_string(),
                    is_duplicate: false,
                    duplicate_type: None,
                    duplicate_of: None,
                    is_other_file: false,
                    album_name: None,
                    special_tag: None,
                    sharpness_score: None,
                    date_label: "—".to_string(),
                    date_source: format!("Menší než {} KB", self.config.min_file_size_kb),
                    location_label: "—".to_string(),
                    file_size: entry.size,
                    error_message: String::new(),
                });
            } else {
                entries_to_extract.push(entry);
            }
        }

        // FÁZE 1: Plně paralelní extrakce EXIF + GPS + Takeout JSON + SIMD Luma ostrost + 64bit dHash na všech jádrech CPU!
        let need_blur = self.config.detect_blurry || self.config.separate_bursts;
        let need_corrupt = self.config.detect_corrupt;
        let use_mtime = self.config.use_mtime_fallback;
        let use_tk = self.config.use_takeout_json;
        let ts_enabled = self.config.time_shift_enabled
            && (self.config.time_shift_hours != 0 || self.config.time_shift_minutes != 0);
        let ts_h = self.config.time_shift_hours;
        let ts_m = self.config.time_shift_minutes;
        let ts_flt = self.config.time_shift_device_filter.clone();

        let ext_total = entries_to_extract.len();
        let done_counter = AtomicUsize::new(0);
        let eta_mutex = Mutex::new(EtaEstimator::new(total_to_analyze));

        // Zjistit kolize velikostí dopředu (mezi zdroji i vůči existujícímu cíli), aby se 128KB partial hash
        // spočítal plně paralelně ve Fázi 1 a nemusel čekat jednovláknově ve Fázi 2!
        let mut collision_sizes: HashSet<u64> = HashSet::new();
        if check_dups {
            let mut size_counts: HashMap<u64, usize> =
                HashMap::with_capacity(entries_to_extract.len());
            for e in &entries_to_extract {
                if e.size > 0 {
                    let cnt = size_counts.entry(e.size).or_insert(0);
                    *cnt += 1;
                    if *cnt >= 2 || dup_index.has_size(e.size) {
                        collision_sizes.insert(e.size);
                    }
                }
            }
        }

        let analyzed: Vec<AnalyzedMedia> = entries_to_extract
            .into_par_iter()
            .map(|entry| {
                if self.is_cancelled() {
                    let dummy = MediaMetadata {
                        path: entry.path.clone(),
                        is_video: false,
                        is_raw: false,
                        file_size: entry.size,
                        capture_dt: None,
                        date_source: String::new(),
                        gps: None,
                        width: 0,
                        height: 0,
                        camera_make: String::new(),
                        camera_model: String::new(),
                        software: String::new(),
                        user_comment: String::new(),
                        takeout_json: None,
                    };
                    return AnalyzedMedia {
                        entry,
                        meta: dummy,
                        is_corrupt: false,
                        sharpness: None,
                        pixel_h: None,
                        dhash: None,
                        partial_h: None,
                        full_h: None,
                    };
                }

                let (mut meta, is_corrupt, sharp, pixel_h, dhash) = extract_and_analyze_single_pass(
                    &entry.path,
                    use_mtime,
                    Some(entry.size),
                    entry.mtime_secs,
                    need_corrupt,
                    need_blur,
                    check_dups,
                    check_visual,
                    use_tk,
                    entry.takeout_cand.clone(),
                    false,
                );

                let partial_h = if !is_corrupt && collision_sizes.contains(&meta.file_size) {
                    compute_partial_hash(&entry.path, meta.file_size).ok()
                } else {
                    None
                };

                // Předehřátí offline GPS cache paralelně ve vláknech!
                if meta.gps.is_some() {
                    let _ = self.geocoder.lookup(meta.gps);
                }

                if ts_enabled && meta.capture_dt.is_some() {
                    let shifted = apply_time_shift(meta.capture_dt, ts_h, ts_m, &ts_flt, &meta);
                    if shifted != meta.capture_dt {
                        meta.capture_dt = shifted;
                        meta.date_source = format!("{} (posun)", meta.date_source);
                    }
                }

                let done = done_counter.fetch_add(1, Ordering::Relaxed) + 1;
                if done == 1 || done == ext_total || done % 16 == 0 {
                    if let Some(cb) = progress_cb {
                        let (eta, spd) = eta_mutex
                            .lock()
                            .map(|mut e| e.update(done))
                            .unwrap_or((None, None));
                        cb(ProgressInfo {
                            phase: "analyze".to_string(),
                            current: done,
                            total: total_to_analyze,
                            filename: entry
                                .path
                                .file_name()
                                .map(|n| n.to_string_lossy().to_string())
                                .unwrap_or_default(),
                            target_rel: String::new(),
                            status_label: "Paralelní analýza fotek a metadat".to_string(),
                            eta_seconds: eta,
                            speed_items_per_sec: spd,
                        });
                    }
                }

                AnalyzedMedia {
                    entry,
                    meta,
                    is_corrupt,
                    sharpness: sharp,
                    pixel_h,
                    dhash,
                    partial_h,
                    full_h: None,
                }
            })
            .collect();

        if self.is_cancelled() {
            return (plan, stats);
        }

        // Datumový filtr + sběr metadat pro události a série
        let mut active_items: Vec<AnalyzedMedia> = Vec::with_capacity(analyzed.len());
        let mut corrupt_paths: HashSet<PathBuf> = HashSet::new();
        let mut sharpness_map: HashMap<PathBuf, f64> = HashMap::new();
        let mut special_cat_map: HashMap<PathBuf, SpecialCategory> = HashMap::new();

        for item in analyzed {
            if self.config.date_from.is_some() || self.config.date_to.is_some() {
                let d_opt = item.meta.capture_dt.map(|dt| dt.date());
                let out_of_range = match d_opt {
                    None => true,
                    Some(d) => {
                        self.config.date_from.map(|df| d < df).unwrap_or(false)
                            || self.config.date_to.map(|dt_to| d > dt_to).unwrap_or(false)
                    }
                };
                if out_of_range {
                    stats.filtered_out += 1;
                    let dl = item
                        .meta
                        .capture_dt
                        .map(|d| d.format("%Y-%m-%d %H:%M:%S").to_string())
                        .unwrap_or_else(|| "Neznámé".to_string());
                    plan.push(PlannedItem {
                        source_path: item.entry.path,
                        target_path: None,
                        sidecars: Vec::new(),
                        status: "filtered".to_string(),
                        is_duplicate: false,
                        duplicate_type: None,
                        duplicate_of: None,
                        is_other_file: false,
                        album_name: None,
                        special_tag: None,
                        sharpness_score: None,
                        date_label: dl,
                        date_source: "Mimo vybrané období".to_string(),
                        location_label: "—".to_string(),
                        file_size: item.entry.size,
                        error_message: String::new(),
                    });
                    continue;
                }
            }

            if item.meta.takeout_json.is_some() {
                stats.takeout_matched_count += 1;
            }
            if need_corrupt && item.is_corrupt {
                corrupt_paths.insert(item.entry.path.clone());
            }
            if let Some(sh) = item.sharpness {
                sharpness_map.insert(item.entry.path.clone(), sh);
            }
            if self.config.separate_screenshots_chats && !corrupt_paths.contains(&item.entry.path)
            {
                if let Some(cat) = classify_screenshot_or_chat(&item.meta) {
                    special_cat_map.insert(item.entry.path.clone(), cat);
                }
            }
            active_items.push(item);
        }

        // Seřadit kandidáty tak, aby nejkvalitnější originál (rozlišení -> velikost -> EXIF) vyhrál!
        if self.config.duplicate_detection != "off" {
            active_items.sort_by(|a, b| {
                let ac = corrupt_paths.contains(&a.entry.path);
                let bc = corrupt_paths.contains(&b.entry.path);
                ac.cmp(&bc)
                    .then_with(|| b.meta.pixel_count().cmp(&a.meta.pixel_count()))
                    .then_with(|| b.meta.file_size.cmp(&a.meta.file_size))
                    .then_with(|| {
                        let ae = a.meta.date_source.starts_with("EXIF");
                        let be = b.meta.date_source.starts_with("EXIF");
                        be.cmp(&ae)
                    })
                    .then_with(|| {
                        a.entry
                            .path
                            .to_string_lossy()
                            .to_lowercase()
                            .cmp(&b.entry.path.to_string_lossy().to_lowercase())
                    })
            });
        }

        // Před-průchod pro přesné rozpoznání již existujících fotek v cíli před výpočtem událostí a sérií
        // (uloží vypočtené hashe přímo do položky, aby se soubor nečetl z disku podruhé!)
        let mut prematched_existing: HashMap<PathBuf, PathBuf> = HashMap::new();
        if self.config.skip_already_in_dest && check_dups && self.config.dest_dir.exists() {
            for item in &mut active_items {
                if corrupt_paths.contains(&item.entry.path) {
                    continue;
                }
                if norm_path_key(&item.entry.path).starts_with(&format!(
                    "{}{}",
                    norm_path_key(&self.config.dest_dir),
                    std::path::MAIN_SEPARATOR
                )) && norm_path_key(&item.entry.root) == norm_path_key(&self.config.dest_dir)
                {
                    prematched_existing.insert(item.entry.path.clone(), item.entry.path.clone());
                    continue;
                }
                let (m_opt, ph, fh, d_out) = dup_index.find_match_with_hashes(
                    &item.entry.path,
                    item.meta.file_size,
                    item.meta.is_video,
                    item.dhash,
                    item.partial_h.take(),
                    item.full_h.take(),
                    item.pixel_h.clone(),
                );
                item.partial_h = ph;
                item.full_h = fh;
                item.dhash = d_out;
                if let Some((orig, _)) = m_opt {
                    if orig.from_existing_dest {
                        prematched_existing.insert(item.entry.path.clone(), orig.target_file);
                    }
                }
            }
        }

        let all_metas: Vec<MediaMetadata> = active_items.iter().map(|i| i.meta.clone()).collect();

        let mut skip_for_events = corrupt_paths.clone();
        skip_for_events.extend(special_cat_map.keys().cloned());
        skip_for_events.extend(prematched_existing.keys().cloned());

        let event_labels = if self.config.auto_cluster_events {
            let map = cluster_events_by_time_gap(
                &all_metas,
                &skip_for_events,
                self.config.event_gap_hours,
                self.config.event_min_photos,
            );
            let uniq: HashSet<&String> = map.values().collect();
            stats.events_detected_count = uniq.len();
            map
        } else {
            HashMap::new()
        };

        let burst_extras = if self.config.separate_bursts {
            detect_burst_extras(
                &all_metas,
                &skip_for_events,
                self.config.burst_window_seconds,
                self.config.burst_min_photos,
                &sharpness_map,
            )
        } else {
            HashSet::new()
        };

        let multi_sources = sources.len() > 1;
        let needs_loc = self.config.primary_mode != "time_only"
            || self.config.rename_mode == "date_place";

        // FÁZE 2: Sestavení cílových cest, detekce duplikátů a rezervace unikátních názvů
        for item in active_items {
            if self.is_cancelled() {
                break;
            }
            let path = item.entry.path.clone();
            let sroot = item.entry.root.clone();
            let meta = item.meta;
            let sharpness = item.sharpness;

            // 0) Poškozený soubor
            if corrupt_paths.contains(&path) {
                let c_dir = self.config.dest_dir.join(sanitize_folder_name(
                    &self.config.corrupt_folder_name,
                    "Poškozené",
                ));
                let orig_name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| "poskozeny".to_string());
                let target_file = name_cache.reserve(&c_dir, &orig_name, false);
                let sc_pairs = Self::plan_sidecars(&item.entry.sidecars, &target_file, &mut name_cache);
                stats.corrupt_count += 1;
                stats.total_bytes_planned +=
                    meta.file_size + Self::sum_sidecars_bytes(&sc_pairs);

                plan.push(PlannedItem {
                    source_path: path,
                    target_path: Some(target_file),
                    sidecars: sc_pairs,
                    status: "corrupt".to_string(),
                    is_duplicate: false,
                    duplicate_type: None,
                    duplicate_of: None,
                    is_other_file: false,
                    album_name: None,
                    special_tag: Some("Poškozený soubor".to_string()),
                    sharpness_score: None,
                    date_label: "Poškozený".to_string(),
                    date_source: "Nelze dekódovat".to_string(),
                    location_label: "—".to_string(),
                    file_size: meta.file_size,
                    error_message: String::new(),
                });
                continue;
            }

            let location = if needs_loc && meta.gps.is_some() {
                self.geocoder.lookup(meta.gps)
            } else {
                None
            };

            let date_label = meta
                .capture_dt
                .map(|d| d.format("%Y-%m-%d %H:%M:%S").to_string())
                .unwrap_or_else(|| "Neznámé".to_string());
            let loc_label = match &location {
                Some(loc) => loc.label(),
                None if self.config.primary_mode == "time_only" => "—".to_string(),
                None => "Bez GPS".to_string(),
            };

            // Již v cílovém archivu (z před-průchodu při přírůstkovém sloučení)
            if let Some(existing_target) = prematched_existing.get(&path) {
                stats.already_in_dest_count += 1;
                plan.push(PlannedItem {
                    source_path: path,
                    target_path: None,
                    sidecars: Vec::new(),
                    status: "already_in_dest".to_string(),
                    is_duplicate: true,
                    duplicate_type: Some(MatchType::Exact),
                    duplicate_of: Some(existing_target.clone()),
                    is_other_file: false,
                    album_name: None,
                    special_tag: Some("Už v cílové složce".to_string()),
                    sharpness_score: sharpness,
                    date_label,
                    date_source: meta.date_source,
                    location_label: loc_label,
                    file_size: meta.file_size,
                    error_message: String::new(),
                });
                continue;
            }

            let mut album_name = if self.config.album_mode != "ignore" {
                extract_specific_album_name(&path, &sroot, multi_sources)
            } else {
                None
            };
            if album_name.is_none() {
                if let Some(ev) = event_labels.get(&path) {
                    album_name = Some(ev.clone());
                }
            }

            let cam_lbl = meta.camera_label();
            let mut special_tag: Option<String> = None;

            let rel_folder = if let Some(spec_cat) = special_cat_map.get(&path) {
                let (cat_root, tag_lbl) = match spec_cat {
                    SpecialCategory::Screenshot => {
                        stats.screenshots_count += 1;
                        (
                            sanitize_folder_name(&self.config.screenshots_folder_name, "Screenshoty"),
                            "Screenshot",
                        )
                    }
                    SpecialCategory::Chat => {
                        stats.chats_count += 1;
                        (
                            sanitize_folder_name(&self.config.chats_folder_name, "Zprávy_a_chaty"),
                            "Chat / sociální sítě",
                        )
                    }
                };
                special_tag = Some(tag_lbl.to_string());
                let t_parts = format_time_parts(
                    meta.capture_dt,
                    &self.config.time_format,
                    &self.config.unknown_date_folder,
                    None,
                    "ignore",
                );
                let mut p = PathBuf::from(cat_root);
                for seg in t_parts {
                    p.push(seg);
                }
                p
            } else {
                let mut rf = build_relative_folder(
                    meta.capture_dt,
                    location.as_ref(),
                    &self.config,
                    album_name.as_deref(),
                    meta.is_video,
                    meta.is_raw,
                    &cam_lbl,
                );
                if self.config.separate_videos_mode != "none" && meta.is_video {
                    stats.videos_separated_count += 1;
                } else if self.config.separate_raws && meta.is_raw {
                    stats.raws_separated_count += 1;
                }
                if burst_extras.contains(&path) {
                    rf.push(sanitize_folder_name(&self.config.burst_folder_name, "Série"));
                    special_tag = Some("Série (vedlejší)".to_string());
                    stats.burst_extras_count += 1;
                } else if self.config.detect_blurry && !meta.is_video {
                    if let Some(sh) = sharpness {
                        if sh < self.config.blur_threshold {
                            rf.push(sanitize_folder_name(
                                &self.config.blurry_folder_name,
                                "Rozmazané",
                            ));
                            special_tag = Some(format!("Rozmazané ({sh:.0})"));
                            stats.blurry_count += 1;
                        }
                    }
                }
                rf
            };

            let base_target_folder = if rel_folder == Path::new(".") {
                self.config.dest_dir.clone()
            } else {
                self.config.dest_dir.join(&rel_folder)
            };

            let mut matched_orig = None;
            let mut match_type = None;
            let mut partial_h = item.partial_h;
            let mut full_h = item.full_h;
            let pixel_h = item.pixel_h;
            let mut dh = item.dhash;

            if check_dups {
                let (m_res, ph, fh, d_out) = dup_index.find_match_with_hashes(
                    &path,
                    meta.file_size,
                    meta.is_video,
                    dh,
                    partial_h,
                    full_h,
                    pixel_h.clone(),
                );
                partial_h = ph;
                full_h = fh;
                dh = d_out;
                if let Some((orig, mt)) = m_res {
                    matched_orig = Some(orig);
                    match_type = Some(mt);
                }
            }

            if let (Some(orig), Some(mt)) = (matched_orig.as_ref(), match_type) {
                if self.config.skip_already_in_dest && orig.from_existing_dest {
                    stats.already_in_dest_count += 1;
                    plan.push(PlannedItem {
                        source_path: path,
                        target_path: None,
                        sidecars: Vec::new(),
                        status: "already_in_dest".to_string(),
                        is_duplicate: true,
                        duplicate_type: Some(mt),
                        duplicate_of: Some(orig.target_file.clone()),
                        is_other_file: false,
                        album_name,
                        special_tag: Some("Už v cílové složce".to_string()),
                        sharpness_score: sharpness,
                        date_label,
                        date_source: meta.date_source,
                        location_label: loc_label,
                        file_size: meta.file_size,
                        error_message: String::new(),
                    });
                    continue;
                }
            }

            if let (Some(orig), Some(mt)) = (matched_orig, match_type) {
                if self.config.duplicate_detection != "off" && self.config.duplicate_action != "keep"
                {
                    if mt == MatchType::Exact {
                        stats.duplicates_exact += 1;
                    } else {
                        stats.duplicates_visual += 1;
                    }

                    if self.config.duplicate_action == "skip" {
                        stats.skipped_duplicates += 1;
                        plan.push(PlannedItem {
                            source_path: path,
                            target_path: None,
                            sidecars: Vec::new(),
                            status: "skipped_dup".to_string(),
                            is_duplicate: true,
                            duplicate_type: Some(mt),
                            duplicate_of: Some(orig.source_path),
                            is_other_file: false,
                            album_name,
                            special_tag,
                            sharpness_score: sharpness,
                            date_label,
                            date_source: meta.date_source,
                            location_label: loc_label,
                            file_size: meta.file_size,
                            error_message: String::new(),
                        });
                        continue;
                    }

                    let dup_folder_clean =
                        sanitize_folder_name(&self.config.duplicates_folder_name, "duplikáty");
                    let dup_dir = if self.config.duplicate_action == "subfolder" {
                        orig.target_folder.join(dup_folder_clean)
                    } else {
                        let rel_orig = orig
                            .target_folder
                            .strip_prefix(&self.config.dest_dir)
                            .unwrap_or(Path::new("."));
                        if rel_orig == Path::new(".") || rel_orig.as_os_str().is_empty() {
                            self.config.dest_dir.join(dup_folder_clean)
                        } else {
                            self.config.dest_dir.join(dup_folder_clean).join(rel_orig)
                        }
                    };

                    let (desired_name, always_num) = format_desired_filename(
                        &path,
                        meta.capture_dt,
                        location.as_ref(),
                        &self.config.rename_mode,
                        &cam_lbl,
                    );
                    let target_file = name_cache.reserve(&dup_dir, &desired_name, always_num);
                    let sc_pairs =
                        Self::plan_sidecars(&item.entry.sidecars, &target_file, &mut name_cache);
                    stats.total_bytes_planned +=
                        meta.file_size + Self::sum_sidecars_bytes(&sc_pairs);

                    plan.push(PlannedItem {
                        source_path: path,
                        target_path: Some(target_file),
                        sidecars: sc_pairs,
                        status: "duplicate".to_string(),
                        is_duplicate: true,
                        duplicate_type: Some(mt),
                        duplicate_of: Some(orig.source_path),
                        is_other_file: false,
                        album_name,
                        special_tag,
                        sharpness_score: sharpness,
                        date_label,
                        date_source: meta.date_source,
                        location_label: loc_label,
                        file_size: meta.file_size,
                        error_message: String::new(),
                    });
                    continue;
                }
            }

            // Unikátní originál
            let (desired_name, always_num) = format_desired_filename(
                &path,
                meta.capture_dt,
                location.as_ref(),
                &self.config.rename_mode,
                &cam_lbl,
            );
            let target_file = name_cache.reserve(&base_target_folder, &desired_name, always_num);
            let sc_pairs = Self::plan_sidecars(&item.entry.sidecars, &target_file, &mut name_cache);

            if check_dups {
                dup_index.register_original(
                    path.clone(),
                    base_target_folder,
                    target_file.clone(),
                    meta.file_size,
                    meta.is_video,
                    partial_h,
                    full_h,
                    pixel_h,
                    dh,
                    false,
                );
            }

            stats.originals_count += 1;
            if album_name.is_some() && self.config.album_mode != "ignore" {
                stats.albums_detected_count += 1;
            }
            stats.total_bytes_planned += meta.file_size + Self::sum_sidecars_bytes(&sc_pairs);

            plan.push(PlannedItem {
                source_path: path,
                target_path: Some(target_file),
                sidecars: sc_pairs,
                status: "planned".to_string(),
                is_duplicate: false,
                duplicate_type: None,
                duplicate_of: None,
                is_other_file: false,
                album_name,
                special_tag,
                sharpness_score: sharpness,
                date_label,
                date_source: meta.date_source,
                location_label: loc_label,
                file_size: meta.file_size,
                error_message: String::new(),
            });
        }

        // FÁZE 3: Ostatní soubory mimo fotek a videí (PDF, ZIP, DOCX…) se zachováním struktury složek
        if self.config.move_other_files && !other_entries.is_empty() && !self.is_cancelled() {
            let other_root = self.config.dest_dir.join(sanitize_folder_name(
                &self.config.other_files_folder_name,
                "Ostatní_soubory",
            ));

            for oe in other_entries {
                if self.is_cancelled() {
                    break;
                }
                let rel_parent = oe
                    .path
                    .strip_prefix(&oe.root)
                    .ok()
                    .and_then(|r| r.parent())
                    .unwrap_or(Path::new("."));
                let rel_label = if rel_parent == Path::new(".") || rel_parent.as_os_str().is_empty() {
                    "(kořen)".to_string()
                } else {
                    rel_parent.to_string_lossy().to_string()
                };

                let base_sub = if multi_sources {
                    let rname = oe
                        .root
                        .file_name()
                        .map(|n| sanitize_folder_name(&n.to_string_lossy(), "Zdroj"))
                        .unwrap_or_else(|| "Zdroj".to_string());
                    other_root.join(rname)
                } else {
                    other_root.clone()
                };

                let target_dir = if rel_parent == Path::new(".") || rel_parent.as_os_str().is_empty()
                {
                    base_sub
                } else {
                    base_sub.join(rel_parent)
                };

                let fname = oe
                    .path
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| "soubor".to_string());

                // Kontrola, zda identický ostatní soubor už v cíli neleží (včetně přechodu 1 zdroj -> více zdrojů)
                if self.config.skip_already_in_dest {
                    let mut cands = vec![target_dir.join(&fname)];
                    let direct_cand =
                        if rel_parent == Path::new(".") || rel_parent.as_os_str().is_empty() {
                            other_root.join(&fname)
                        } else {
                            other_root.join(rel_parent).join(&fname)
                        };
                    if !cands.contains(&direct_cand) {
                        cands.push(direct_cand);
                    }

                    let mut found_existing = None;
                    for cand in cands {
                        if norm_path_key(&oe.path) == norm_path_key(&cand) {
                            found_existing = Some(cand);
                            break;
                        }
                        if let Ok(md) = fs::metadata(&cand) {
                            if md.is_file() && md.len() == oe.size {
                                if let (Ok(h1), Ok(h2)) = (
                                    compute_partial_hash(&oe.path, oe.size),
                                    compute_partial_hash(&cand, oe.size),
                                ) {
                                    if h1 == h2 {
                                        found_existing = Some(cand);
                                        break;
                                    }
                                }
                            }
                        }
                    }

                    if let Some(ex) = found_existing {
                        stats.already_in_dest_count += 1;
                        plan.push(PlannedItem {
                            source_path: oe.path,
                            target_path: None,
                            sidecars: Vec::new(),
                            status: "already_in_dest".to_string(),
                            is_duplicate: true,
                            duplicate_type: Some(MatchType::Exact),
                            duplicate_of: Some(ex),
                            is_other_file: true,
                            album_name: None,
                            special_tag: Some("Už v cílové složce".to_string()),
                            sharpness_score: None,
                            date_label: "—".to_string(),
                            date_source: "Ostatní soubor".to_string(),
                            location_label: rel_label,
                            file_size: oe.size,
                            error_message: String::new(),
                        });
                        continue;
                    }
                }

                let target_file = name_cache.reserve(&target_dir, &fname, false);
                stats.other_planned_count += 1;
                stats.total_bytes_planned += oe.size;

                let ext_label = oe
                    .path
                    .extension()
                    .map(|e| e.to_string_lossy().to_uppercase())
                    .unwrap_or_else(|| "SOUBOR".to_string());

                plan.push(PlannedItem {
                    source_path: oe.path,
                    target_path: Some(target_file),
                    sidecars: Vec::new(),
                    status: "other_file".to_string(),
                    is_duplicate: false,
                    duplicate_type: None,
                    duplicate_of: None,
                    is_other_file: true,
                    album_name: None,
                    special_tag: None,
                    sharpness_score: None,
                    date_label: "—".to_string(),
                    date_source: format!("Ostatní ({ext_label})"),
                    location_label: rel_label,
                    file_size: oe.size,
                    error_message: String::new(),
                });
            }
        }

        (plan, stats)
    }

    fn plan_sidecars(
        sidecars: &[PathBuf],
        target_media_file: &Path,
        name_cache: &mut TargetDirNameCache,
    ) -> Vec<(PathBuf, PathBuf)> {
        if sidecars.is_empty() {
            return Vec::new();
        }
        let target_dir = target_media_file
            .parent()
            .unwrap_or_else(|| Path::new("."));
        let media_stem = target_media_file
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();

        let mut out = Vec::with_capacity(sidecars.len());
        for sc in sidecars {
            let ext = sc
                .extension()
                .map(|e| format!(".{}", e.to_string_lossy().to_lowercase()))
                .unwrap_or_default();
            let desired = format!("{media_stem}{ext}");
            let sc_dst = name_cache.reserve(target_dir, &desired, false);
            out.push((sc.clone(), sc_dst));
        }
        out
    }

    fn sum_sidecars_bytes(pairs: &[(PathBuf, PathBuf)]) -> u64 {
        pairs
            .iter()
            .map(|(src, _)| fs::metadata(src).map(|m| m.len()).unwrap_or(0))
            .sum()
    }

    pub fn execute_plan(
        &self,
        plan: &mut [PlannedItem],
        stats: &mut SortStats,
        progress_cb: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        log_cb: Option<&(dyn Fn(String) + Send + Sync)>,
    ) {
        let actionable_indices: Vec<usize> = plan
            .iter()
            .enumerate()
            .filter(|(_, it)| it.target_path.is_some())
            .map(|(i, _)| i)
            .collect();

        let total = actionable_indices.len();
        if self.config.dry_run || total == 0 {
            return;
        }

        let sources = self.config.normalized_sources();
        let (ok_space, _, space_msg) = check_disk_space(
            &self.config.dest_dir,
            stats.total_bytes_planned,
            &self.config.operation,
            &sources,
        );
        if !ok_space {
            if let Some(lcb) = log_cb {
                lcb(format!("CHYBA: {space_msg}"));
            }
            stats.errors_count += 1;
            return;
        }

        let backup_root = self
            .config
            .backup_dest_dir
            .as_ref()
            .filter(|b| !b.as_os_str().is_empty() && norm_path_key(b) != norm_path_key(&self.config.dest_dir))
            .cloned();

        // Předvytvoření všech cílových složek v jednom průchodu (žádné opakované syscally při kopírování!)
        let mut unique_dirs: HashSet<PathBuf> = HashSet::new();
        for &idx in &actionable_indices {
            let item = &plan[idx];
            let tp = item.target_path.as_ref().unwrap();
            if let Some(p) = tp.parent() {
                unique_dirs.insert(p.to_path_buf());
                if let Some(ref broot) = backup_root {
                    if let Ok(rel) = p.strip_prefix(&self.config.dest_dir) {
                        unique_dirs.insert(broot.join(rel));
                    }
                }
            }
            for (_, sc_dst) in &item.sidecars {
                if let Some(p) = sc_dst.parent() {
                    unique_dirs.insert(p.to_path_buf());
                }
            }
        }
        for d in &unique_dirs {
            let _ = fs::create_dir_all(d);
        }

        let is_move = self.config.operation == "move";
        let dest_dir = self.config.dest_dir.clone();
        let done_counter = AtomicUsize::new(0);
        let eta_mutex = Mutex::new(EtaEstimator::new(total));

        // Paralelní I/O přes Rayon + Win32 CopyFileW!
        let results: Vec<(
            usize,
            Result<(Vec<UndoRecord>, usize), String>,
        )> = actionable_indices
            .par_iter()
            .map(|&idx| {
                if self.is_cancelled() {
                    return (idx, Err("Zrušeno".to_string()));
                }
                let item = &plan[idx];
                let dst = item.target_path.as_ref().unwrap();

                if norm_path_key(&item.source_path) == norm_path_key(dst) {
                    return (idx, Ok((Vec::new(), 0)));
                }

                let mut undo_recs = Vec::with_capacity(1 + item.sidecars.len());
                let mut backup_cnt = 0usize;

                // Volitelná 2. záloha na druhý disk ještě před případným přesunem
                if let Some(ref broot) = backup_root {
                    if let Ok(rel) = dst.strip_prefix(&dest_dir) {
                        let b_target = broot.join(rel);
                        if fast_copy_file(&item.source_path, &b_target).is_ok() {
                            backup_cnt += 1;
                        }
                        for (sc_src, sc_dst) in &item.sidecars {
                            if let Ok(sc_rel) = sc_dst.strip_prefix(&dest_dir) {
                                let _ = fast_copy_file(sc_src, &broot.join(sc_rel));
                            }
                        }
                    }
                }

                let op_res = if is_move {
                    fs::rename(&item.source_path, dst).or_else(|_| {
                        fast_copy_file(&item.source_path, dst)?;
                        fs::remove_file(&item.source_path)
                    })
                } else {
                    fast_copy_file(&item.source_path, dst)
                };

                if let Err(e) = op_res {
                    return (idx, Err(e.to_string()));
                }

                undo_recs.push(UndoRecord {
                    src: item.source_path.to_string_lossy().to_string(),
                    dst: dst.to_string_lossy().to_string(),
                });

                for (sc_src, sc_dst) in &item.sidecars {
                    if sc_src.exists() {
                        let sc_ok = if is_move {
                            fs::rename(sc_src, sc_dst)
                                .or_else(|_| {
                                    fast_copy_file(sc_src, sc_dst)?;
                                    fs::remove_file(sc_src)
                                })
                                .is_ok()
                        } else {
                            fast_copy_file(sc_src, sc_dst).is_ok()
                        };
                        if sc_ok {
                            undo_recs.push(UndoRecord {
                                src: sc_src.to_string_lossy().to_string(),
                                dst: sc_dst.to_string_lossy().to_string(),
                            });
                        }
                    }
                }

                let done = done_counter.fetch_add(1, Ordering::Relaxed) + 1;
                if done == 1 || done == total || done % 8 == 0 {
                    if let Some(cb) = progress_cb {
                        let (eta, spd) = eta_mutex
                            .lock()
                            .map(|mut e| e.update(done))
                            .unwrap_or((None, None));
                        let rel_str = dst
                            .strip_prefix(&dest_dir)
                            .unwrap_or(dst)
                            .to_string_lossy()
                            .to_string();
                        let st_lbl = if is_move {
                            "Přesouvám"
                        } else {
                            "Kopíruji"
                        };
                        cb(ProgressInfo {
                            phase: "execute".to_string(),
                            current: done,
                            total,
                            filename: item
                                .source_path
                                .file_name()
                                .map(|n| n.to_string_lossy().to_string())
                                .unwrap_or_default(),
                            target_rel: rel_str,
                            status_label: st_lbl.to_string(),
                            eta_seconds: eta,
                            speed_items_per_sec: spd,
                        });
                    }
                }

                (idx, Ok((undo_recs, backup_cnt)))
            })
            .collect();

        let mut all_undo_records = Vec::with_capacity(total);
        for (idx, res) in results {
            match res {
                Ok((recs, bcnt)) => {
                    plan[idx].status = "done".to_string();
                    stats.processed_ok += 1;
                    stats.backup_copied_ok += bcnt;
                    all_undo_records.extend(recs);
                }
                Err(err_msg) => {
                    if err_msg != "Zrušeno" {
                        plan[idx].status = "error".to_string();
                        plan[idx].error_message = err_msg.clone();
                        stats.errors_count += 1;
                        if let Some(lcb) = log_cb {
                            let fname = plan[idx]
                                .source_path
                                .file_name()
                                .map(|n| n.to_string_lossy().to_string())
                                .unwrap_or_default();
                            lcb(format!("CHYBA u {fname}: {err_msg}"));
                        }
                    }
                }
            }
        }

        if !all_undo_records.is_empty() {
            self.write_undo_journal(all_undo_records);
        }

        if is_move && self.config.remove_empty_source_dirs && !self.is_cancelled() {
            stats.empty_dirs_removed = Self::cleanup_empty_dirs(&sources, &self.config.dest_dir);
        }
    }

    fn write_undo_journal(&self, records: Vec<UndoRecord>) {
        let _ = fs::create_dir_all(&self.config.dest_dir);
        let log_path = self.config.dest_dir.join(UNDO_LOG_FILENAME);
        let journal = UndoJournal {
            timestamp: Local::now().to_rfc3339(),
            operation: self.config.operation.clone(),
            dest_dir: self.config.dest_dir.to_string_lossy().to_string(),
            records,
        };
        if let Ok(json) = serde_json::to_string_pretty(&journal) {
            let _ = fs::write(log_path, json);
        }
    }

    fn cleanup_empty_dirs(sources: &[PathBuf], dest_dir: &Path) -> usize {
        let mut removed = 0usize;
        for sroot in sources {
            if !sroot.exists() {
                continue;
            }
            let mut dirs = Vec::new();
            let mut stack = vec![sroot.clone()];
            while let Some(cur) = stack.pop() {
                if let Ok(rd) = fs::read_dir(&cur) {
                    for e in rd.flatten() {
                        if e.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                            let p = e.path();
                            if !is_path_inside(&p, dest_dir) {
                                stack.push(p.clone());
                                dirs.push(p);
                            }
                        }
                    }
                }
            }
            // Od nejhlubších podsložek nahoru (samotnou kořenovou zdrojovou složku nemažeme)
            dirs.sort_by_key(|p| std::cmp::Reverse(p.components().count()));
            for d in dirs {
                if fs::remove_dir(&d).is_ok() {
                    removed += 1;
                }
            }
        }
        removed
    }
}

pub fn export_plan_to_csv(
    plan: &[PlannedItem],
    dest_dir: &Path,
    csv_path: &Path,
) -> std::io::Result<()> {
    let f = File::create(csv_path)?;
    let mut w = BufWriter::new(f);
    // UTF-8 BOM pro bezchybné otevření české diakritiky v MS Excelu
    w.write_all(&[0xEF, 0xBB, 0xBF])?;
    writeln!(
        w,
        "Stav;Zdrojový soubor;Cílová cesta;Sidecary;Datum pořízení;Zdroj data;Místo (GPS);Událost / Album;Kategorie / Ostrost;Velikost (KB);Poznámka"
    )?;

    for item in plan {
        let target_rel = match &item.target_path {
            Some(tp) => tp
                .strip_prefix(dest_dir)
                .unwrap_or(tp)
                .to_string_lossy()
                .to_string(),
            None => "—".to_string(),
        };
        let sc_names = if item.sidecars.is_empty() {
            "—".to_string()
        } else {
            item.sidecars
                .iter()
                .filter_map(|(s, _)| s.file_name().map(|n| n.to_string_lossy().to_string()))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let note = if !item.error_message.is_empty() {
            item.error_message.clone()
        } else if let Some(ref dof) = item.duplicate_of {
            let fname = dof
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            if item.status == "already_in_dest" {
                format!("Už v cíli: {fname}")
            } else {
                format!("Duplikát k: {fname}")
            }
        } else {
            String::new()
        };

        let cols = [
            csv_escape(&item.status),
            csv_escape(&item.source_path.to_string_lossy()),
            csv_escape(&target_rel),
            csv_escape(&sc_names),
            csv_escape(&item.date_label),
            csv_escape(&item.date_source),
            csv_escape(&item.location_label),
            csv_escape(item.album_name.as_deref().unwrap_or("—")),
            csv_escape(item.special_tag.as_deref().unwrap_or("—")),
            format!("{:.1}", (item.file_size as f64) / 1024.0),
            csv_escape(&note),
        ];
        writeln!(w, "{}", cols.join(";"))?;
    }
    w.flush()
}

fn csv_escape(s: &str) -> String {
    if s.contains(';') || s.contains('"') || s.contains('\n') || s.contains('\r') {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

pub fn undo_last_run(
    dest_dir: &Path,
    log_cb: Option<&(dyn Fn(String) + Send + Sync)>,
) -> (usize, usize, String) {
    let log_path = dest_dir.join(UNDO_LOG_FILENAME);
    if !log_path.exists() {
        return (
            0,
            0,
            "V cílové složce nebyl nalezen žádný záznam poslední akce pro vrácení zpět."
                .to_string(),
        );
    }

    let content = match fs::read_to_string(&log_path) {
        Ok(c) => c,
        Err(e) => return (0, 1, format!("Nelze přečíst žurnál pro vrácení zpět: {e}")),
    };

    let journal: UndoJournal = match serde_json::from_str(&content) {
        Ok(j) => j,
        Err(e) => return (0, 1, format!("Poškozený žurnál pro vrácení zpět: {e}")),
    };

    let mut restored = 0usize;
    let mut errors = 0usize;
    let mut touched_dirs: HashSet<PathBuf> = HashSet::new();

    for rec in journal.records.iter().rev() {
        let src = PathBuf::from(&rec.src);
        let dst = PathBuf::from(&rec.dst);
        if !dst.exists() {
            continue;
        }
        if let Some(p) = dst.parent() {
            touched_dirs.insert(p.to_path_buf());
        }

        let res = if journal.operation == "move" {
            if let Some(sp) = src.parent() {
                let _ = fs::create_dir_all(sp);
            }
            if src.exists() {
                Err(std::io::Error::new(
                    std::io::ErrorKind::AlreadyExists,
                    "Původní umístění již obsahuje soubor",
                ))
            } else {
                fs::rename(&dst, &src).or_else(|_| {
                    fast_copy_file(&dst, &src)?;
                    fs::remove_file(&dst)
                })
            }
        } else {
            fs::remove_file(&dst)
        };

        match res {
            Ok(()) => restored += 1,
            Err(e) => {
                errors += 1;
                if let Some(lcb) = log_cb {
                    lcb(format!("Nelze vrátit {}: {e}", dst.display()));
                }
            }
        }
    }

    // Odstranit prázdné cílové podsložky
    let mut dirs_vec: Vec<PathBuf> = touched_dirs.into_iter().collect();
    dirs_vec.sort_by_key(|p| std::cmp::Reverse(p.components().count()));
    for mut d in dirs_vec {
        while d != dest_dir && is_path_inside(&d, dest_dir) {
            if fs::remove_dir(&d).is_ok() {
                if let Some(p) = d.parent() {
                    d = p.to_path_buf();
                } else {
                    break;
                }
            } else {
                break;
            }
        }
    }

    if errors == 0 {
        let _ = fs::remove_file(&log_path);
    }

    let op_lbl = if journal.operation == "move" {
        "přesunuto zpět na původní místo"
    } else {
        "odstraněno z cílové složky (původní kopie zůstaly nedotčeny)"
    };
    let msg = format!("Vráceno {restored} souborů ({op_lbl}), chyby: {errors}.");
    (restored, errors, msg)
}
