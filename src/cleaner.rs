//! Modul pro rychlé vizuální porovnání a promazání duplikátů (ze složek `duplikáty` i celé knihovny)
//! s bezpečným přesunem do Koše Windows a automatickou správou `.xmp` / `.aae` sidecarů.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use chrono::NaiveDateTime;
use rayon::prelude::*;

use crate::duplicates::{
    compute_dhash, compute_full_sha256, compute_partial_hash, hamming_distance, DuplicateIndex,
    MatchType,
};
use crate::metadata::{
    ext_lower, extract_metadata, find_sidecars_for_media, is_photo_ext, is_video_ext, MediaMetadata,
};
use crate::sorter::UNDO_LOG_FILENAME;
use crate::wic_win32::{fast_copy_file, send_to_recycle_bin};

#[derive(Debug, Clone)]
pub struct DuplicatePair {
    pub duplicate_path: PathBuf,
    pub original_path: PathBuf,
    pub match_type: String,
    pub distance: u32,
    pub dup_size: u64,
    pub orig_size: u64,
    pub dup_res: (u32, u32),
    pub orig_res: (u32, u32),
    pub dup_dt: Option<NaiveDateTime>,
    pub orig_dt: Option<NaiveDateTime>,
    pub dup_camera: String,
    pub orig_camera: String,
    pub in_dup_subfolder: bool,
}

impl DuplicatePair {
    pub fn recommendation(&self) -> &'static str {
        let dp = (self.dup_res.0 as u64) * (self.dup_res.1 as u64);
        let op = (self.orig_res.0 as u64) * (self.orig_res.1 as u64);
        if dp > op {
            return "Pozor: Duplikát má vyšší rozlišení než originál!";
        }
        if dp == op && self.dup_size > self.orig_size + 50 * 1024 {
            return "Duplikát má stejné rozlišení, ale větší datovou velikost (méně komprese).";
        }
        "Doporučeno: Smazat duplikát (originál má stejnou nebo lepší kvalitu)."
    }
}

fn delete_file_with_sidecars(path: &Path, use_recycle_bin: bool) -> std::io::Result<()> {
    let sidecars = find_sidecars_for_media(path);
    if path.exists() {
        if use_recycle_bin {
            send_to_recycle_bin(path)?;
        } else {
            fs::remove_file(path)?;
        }
    }
    for sc in sidecars {
        if sc.exists() {
            if use_recycle_bin {
                let _ = send_to_recycle_bin(&sc);
            } else {
                let _ = fs::remove_file(&sc);
            }
        }
    }
    Ok(())
}

fn move_file_with_sidecars_unique(src: &Path, target_dir: &Path) -> std::io::Result<PathBuf> {
    fs::create_dir_all(target_dir)?;
    let sidecars = find_sidecars_for_media(src);

    let orig_name = src
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "foto".to_string());
    let stem = src
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "foto".to_string());
    let ext = src
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();

    let mut dst = target_dir.join(&orig_name);
    let mut counter = 2usize;
    while dst.exists() {
        dst = target_dir.join(format!("{stem}_{counter}{ext}"));
        counter += 1;
    }

    fs::rename(src, &dst).or_else(|_| {
        fast_copy_file(src, &dst)?;
        fs::remove_file(src)
    })?;

    let new_stem = dst
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or(stem);

    for sc in sidecars {
        if sc.exists() {
            let sc_ext = sc
                .extension()
                .map(|e| format!(".{}", e.to_string_lossy()))
                .unwrap_or_default();
            let mut sc_dst = target_dir.join(format!("{new_stem}{sc_ext}"));
            let mut sc_i = 2usize;
            while sc_dst.exists() {
                sc_dst = target_dir.join(format!("{new_stem}_{sc_i}{sc_ext}"));
                sc_i += 1;
            }
            let _ = fs::rename(&sc, &sc_dst).or_else(|_| {
                fast_copy_file(&sc, &sc_dst)?;
                fs::remove_file(&sc)
            });
        }
    }

    Ok(dst)
}

fn remove_dir_if_empty(dir: Option<&Path>) {
    if let Some(d) = dir {
        let _ = fs::remove_dir(d);
    }
}

pub fn action_delete_duplicate(pair: &DuplicatePair, use_recycle_bin: bool) -> std::io::Result<()> {
    let parent = pair.duplicate_path.parent().map(|p| p.to_path_buf());
    delete_file_with_sidecars(&pair.duplicate_path, use_recycle_bin)?;
    if pair.in_dup_subfolder {
        remove_dir_if_empty(parent.as_deref());
    }
    Ok(())
}

pub fn action_delete_original(pair: &DuplicatePair, use_recycle_bin: bool) -> std::io::Result<()> {
    let orig_parent = pair
        .original_path
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."));
    delete_file_with_sidecars(&pair.original_path, use_recycle_bin)?;

    if pair.in_dup_subfolder && pair.duplicate_path.exists() {
        let dup_parent = pair.duplicate_path.parent().map(|p| p.to_path_buf());
        let _ = move_file_with_sidecars_unique(&pair.duplicate_path, &orig_parent)?;
        remove_dir_if_empty(dup_parent.as_deref());
    }
    Ok(())
}

pub fn action_keep_both(pair: &DuplicatePair) -> std::io::Result<PathBuf> {
    if pair.in_dup_subfolder && pair.duplicate_path.exists() {
        let dup_parent = pair.duplicate_path.parent().map(|p| p.to_path_buf());
        let target_dir = dup_parent
            .as_deref()
            .and_then(|p| p.parent())
            .map(|p| p.to_path_buf())
            .or_else(|| pair.original_path.parent().map(|p| p.to_path_buf()))
            .unwrap_or_else(|| PathBuf::from("."));
        let new_path = move_file_with_sidecars_unique(&pair.duplicate_path, &target_dir)?;
        remove_dir_if_empty(dup_parent.as_deref());
        return Ok(new_path);
    }
    Ok(pair.duplicate_path.clone())
}

#[allow(clippy::too_many_arguments)]
pub fn scan_duplicate_pairs(
    root_dir: &Path,
    mode: &str, // "subfolders" nebo "all"
    dup_folder_name: &str,
    check_visual: bool,
    visual_threshold: u32,
    include_videos: bool,
    cancel_flag: Option<&AtomicBool>,
    progress_cb: Option<&(dyn Fn(usize, usize, &str) + Send + Sync)>,
) -> Vec<DuplicatePair> {
    if !root_dir.exists() {
        return Vec::new();
    }
    let is_cancelled = || cancel_flag.map(|f| f.load(Ordering::Relaxed)).unwrap_or(false);

    if mode == "subfolders" {
        scan_dup_subfolders(
            root_dir,
            dup_folder_name,
            check_visual,
            visual_threshold,
            include_videos,
            &is_cancelled,
            progress_cb,
        )
    } else {
        scan_entire_folder(
            root_dir,
            dup_folder_name,
            check_visual,
            visual_threshold,
            include_videos,
            &is_cancelled,
            progress_cb,
        )
    }
}

fn collect_media_in_dir(dir: &Path, include_videos: bool, recursive: bool) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(cur) = stack.pop() {
        let Ok(rd) = fs::read_dir(&cur) else {
            continue;
        };
        for e in rd.flatten() {
            let fname = e.file_name();
            if fname.to_string_lossy() == UNDO_LOG_FILENAME {
                continue;
            }
            let Ok(ft) = e.file_type() else {
                continue;
            };
            let p = e.path();
            if ft.is_dir() && recursive {
                stack.push(p);
            } else if ft.is_file() {
                let ext = ext_lower(&p);
                if is_photo_ext(&ext) || (include_videos && is_video_ext(&ext)) {
                    out.push(p);
                }
            }
        }
    }
    out.sort_by(|a, b| {
        a.to_string_lossy()
            .to_lowercase()
            .cmp(&b.to_string_lossy().to_lowercase())
    });
    out
}

fn scan_dup_subfolders(
    root_dir: &Path,
    dup_folder_name: &str,
    check_visual: bool,
    visual_threshold: u32,
    include_videos: bool,
    is_cancelled: &dyn Fn() -> bool,
    progress_cb: Option<&(dyn Fn(usize, usize, &str) + Send + Sync)>,
) -> Vec<DuplicatePair> {
    let dup_l = dup_folder_name.trim().to_lowercase();
    let mut dup_dirs = Vec::new();
    let mut stack = vec![root_dir.to_path_buf()];

    while let Some(cur) = stack.pop() {
        if is_cancelled() {
            return Vec::new();
        }
        let Ok(rd) = fs::read_dir(&cur) else {
            continue;
        };
        for e in rd.flatten() {
            if e.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                let p = e.path();
                if e.file_name().to_string_lossy().to_lowercase() == dup_l {
                    dup_dirs.push(p);
                } else {
                    stack.push(p);
                }
            }
        }
    }

    dup_dirs.sort();
    let mut pairs = Vec::new();
    let total_dirs = dup_dirs.len();

    for (idx, ddir) in dup_dirs.into_iter().enumerate() {
        if is_cancelled() {
            break;
        }
        if let Some(cb) = progress_cb {
            cb(
                idx + 1,
                total_dirs.max(1),
                &ddir.to_string_lossy(),
            );
        }

        let is_root_dups = ddir.parent() == Some(root_dir);
        let dup_files = collect_media_in_dir(&ddir, include_videos, true);

        for df in dup_files {
            if is_cancelled() {
                break;
            }
            let cand_parent = if is_root_dups {
                let rel = df
                    .parent()
                    .and_then(|p| p.strip_prefix(&ddir).ok())
                    .unwrap_or(Path::new("."));
                if rel == Path::new(".") || rel.as_os_str().is_empty() {
                    root_dir.to_path_buf()
                } else {
                    root_dir.join(rel)
                }
            } else {
                ddir.parent().unwrap_or(root_dir).to_path_buf()
            };

            let candidates: Vec<PathBuf> = collect_media_in_dir(&cand_parent, include_videos, false)
                .into_iter()
                .filter(|p| p != &df)
                .collect();
            if candidates.is_empty() {
                continue;
            }

            let d_meta = extract_metadata(&df, true);
            if let Some((best_orig, o_meta, m_label, dist)) =
                find_best_original_for_dup(&df, &d_meta, &candidates, check_visual, visual_threshold)
            {
                pairs.push(DuplicatePair {
                    duplicate_path: df,
                    original_path: best_orig,
                    match_type: m_label,
                    distance: dist,
                    dup_size: d_meta.file_size,
                    orig_size: o_meta.file_size,
                    dup_res: (d_meta.width, d_meta.height),
                    orig_res: (o_meta.width, o_meta.height),
                    dup_dt: d_meta.capture_dt,
                    orig_dt: o_meta.capture_dt,
                    dup_camera: d_meta.camera_label(),
                    orig_camera: o_meta.camera_label(),
                    in_dup_subfolder: true,
                });
            }
        }
    }

    pairs
}

fn find_best_original_for_dup(
    dup_path: &Path,
    dup_meta: &MediaMetadata,
    candidates: &[PathBuf],
    check_visual: bool,
    visual_threshold: u32,
) -> Option<(PathBuf, MediaMetadata, String, u32)> {
    // 1) Přesný SHA-256 duplikát
    let same_size: Vec<&PathBuf> = candidates
        .iter()
        .filter(|c| fs::metadata(c).map(|m| m.len()).unwrap_or(u64::MAX) == dup_meta.file_size)
        .collect();

    if !same_size.is_empty() {
        if let Ok(dp_part) = compute_partial_hash(dup_path, dup_meta.file_size) {
            let mut dp_full: Option<String> = None;
            for cand in same_size {
                if compute_partial_hash(cand, dup_meta.file_size).ok().as_deref()
                    == Some(dp_part.as_str())
                {
                    if dp_full.is_none() {
                        dp_full = compute_full_sha256(dup_path).ok();
                    }
                    if let Some(ref dfh) = dp_full {
                        if compute_full_sha256(cand).ok().as_deref() == Some(dfh.as_str()) {
                            let om = extract_metadata(cand, true);
                            return Some((
                                cand.clone(),
                                om,
                                "Přesný (SHA-256)".to_string(),
                                0,
                            ));
                        }
                    }
                }
            }
        }
    }

    // 2) Vizuální dHash
    if check_visual && !dup_meta.is_video {
        if let Some(d_hash) = compute_dhash(dup_path) {
            let mut best_cand: Option<PathBuf> = None;
            let mut best_dist = visual_threshold + 1;
            for cand in candidates {
                if is_video_ext(&ext_lower(cand)) {
                    continue;
                }
                if let Some(c_hash) = compute_dhash(cand) {
                    let dist = hamming_distance(d_hash, c_hash);
                    if dist <= visual_threshold && dist < best_dist {
                        best_dist = dist;
                        best_cand = Some(cand.clone());
                        if dist == 0 {
                            break;
                        }
                    }
                }
            }
            if let Some(bc) = best_cand {
                let om = extract_metadata(&bc, true);
                return Some((
                    bc,
                    om,
                    format!("Podobný (vzd. {best_dist})"),
                    best_dist,
                ));
            }
        }
    }

    // 3) Fallback ve složce duplikáty — podle stejného prefixu jména nebo prvního kandidáta
    let dstem = dup_path
        .file_stem()
        .map(|s| s.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let base_stem = regex::Regex::new(r"_\d+$")
        .ok()
        .map(|re| re.replace(&dstem, "").to_string())
        .unwrap_or(dstem);

    for cand in candidates {
        let cstem = cand
            .file_stem()
            .map(|s| s.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        if cstem == base_stem || base_stem.starts_with(&cstem) || cstem.starts_with(&base_stem) {
            let om = extract_metadata(cand, true);
            return Some((
                cand.clone(),
                om,
                "Ve složce duplikátů".to_string(),
                0,
            ));
        }
    }

    let first = candidates.first()?.clone();
    let om = extract_metadata(&first, true);
    Some((first, om, "Ve složce duplikátů".to_string(), 0))
}

fn scan_entire_folder(
    root_dir: &Path,
    dup_folder_name: &str,
    check_visual: bool,
    visual_threshold: u32,
    include_videos: bool,
    is_cancelled: &dyn Fn() -> bool,
    progress_cb: Option<&(dyn Fn(usize, usize, &str) + Send + Sync)>,
) -> Vec<DuplicatePair> {
    let dup_l = dup_folder_name.trim().to_lowercase();
    let all_files = collect_media_in_dir(root_dir, include_videos, true);
    if all_files.is_empty() {
        return Vec::new();
    }

    let total = all_files.len();
    let done_cnt = AtomicUsize::new(0);

    // Paralelní extrakce metadat + dHash na všech jádrech CPU!
    let mut analyzed: Vec<(PathBuf, MediaMetadata, Option<u64>, bool)> = all_files
        .into_par_iter()
        .map(|p| {
            let meta = extract_metadata(&p, true);
            let dh = if check_visual && !meta.is_video {
                compute_dhash(&p)
            } else {
                None
            };
            let in_dup = p.ancestors().skip(1).any(|a| {
                a.file_name()
                    .map(|n| n.to_string_lossy().to_lowercase() == dup_l)
                    .unwrap_or(false)
            });
            let done = done_cnt.fetch_add(1, Ordering::Relaxed) + 1;
            if done == 1 || done == total || done % 20 == 0 {
                if let Some(cb) = progress_cb {
                    let fname = p
                        .file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_default();
                    cb(done, total, &fname);
                }
            }
            (p, meta, dh, in_dup)
        })
        .collect();

    if is_cancelled() {
        return Vec::new();
    }

    // Soubory mimo složku `duplikáty` a s nejvyšším rozlišením mají přednost jako originály
    analyzed.sort_by(|a, b| {
        a.3.cmp(&b.3)
            .then_with(|| b.1.pixel_count().cmp(&a.1.pixel_count()))
            .then_with(|| b.1.file_size.cmp(&a.1.file_size))
            .then_with(|| {
                a.0.to_string_lossy()
                    .to_lowercase()
                    .cmp(&b.0.to_string_lossy().to_lowercase())
            })
    });

    let mut dup_idx = DuplicateIndex::new(check_visual, visual_threshold);
    let mut meta_by_path: std::collections::HashMap<PathBuf, (MediaMetadata, Option<u64>)> =
        std::collections::HashMap::with_capacity(analyzed.len());
    let mut seen_dups = HashSet::new();
    let mut pairs = Vec::new();

    for (p, meta, dh, in_dup) in analyzed {
        if is_cancelled() {
            break;
        }
        let (m_opt, ph, fh, d_out) =
            dup_idx.find_match(&p, meta.file_size, meta.is_video, dh, None);

        if let Some((orig, mt)) = m_opt {
            if seen_dups.insert(p.clone()) {
                let (o_meta, o_dh) = meta_by_path
                    .get(&orig.source_path)
                    .cloned()
                    .unwrap_or_else(|| (extract_metadata(&orig.source_path, true), orig.dhash));
                let (lbl, dist) = if mt == MatchType::Exact {
                    ("Přesný (SHA-256)".to_string(), 0)
                } else {
                    let d = match (d_out, o_dh) {
                        (Some(a), Some(b)) => hamming_distance(a, b),
                        _ => 0,
                    };
                    (format!("Podobný (vzd. {d})"), d)
                };
                pairs.push(DuplicatePair {
                    duplicate_path: p,
                    original_path: orig.source_path,
                    match_type: lbl,
                    distance: dist,
                    dup_size: meta.file_size,
                    orig_size: o_meta.file_size,
                    dup_res: (meta.width, meta.height),
                    orig_res: (o_meta.width, o_meta.height),
                    dup_dt: meta.capture_dt,
                    orig_dt: o_meta.capture_dt,
                    dup_camera: meta.camera_label(),
                    orig_camera: o_meta.camera_label(),
                    in_dup_subfolder: in_dup,
                });
            }
        } else {
            let parent = p.parent().unwrap_or(root_dir).to_path_buf();
            dup_idx.register_original(
                p.clone(),
                parent,
                p.clone(),
                meta.file_size,
                meta.is_video,
                ph,
                fh,
                d_out,
                false,
            );
            meta_by_path.insert(p, (meta, d_out));
        }
    }

    pairs
}
