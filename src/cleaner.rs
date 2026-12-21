//! Modul pro rychlé předčištění a promazání / oddělení duplikátů i rozmazaných či poškozených fotek
//! ještě PŘED samotným tříděním (nebo v již vytříděném archivu), s dávkovým přesunem do Koše Windows,
//! oddělením bokem do složky `_Vyřazené` a automatickou správou `.xmp` / `.aae` sidecarů.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::UNIX_EPOCH;

use chrono::NaiveDateTime;
use rayon::prelude::*;

use crate::duplicates::{
    compute_dhash, compute_full_sha256, compute_partial_hash, compute_pixel_signatures,
    hamming_distance, DuplicateIndex, MatchType,
};
use crate::geocoder::sanitize_folder_name;
use crate::metadata::{
    ext_lower, extract_and_analyze_for_preclean, extract_metadata, find_sidecars_for_media,
    is_ignored_system_dir, is_ignored_system_file, is_photo_ext, is_raster_ext, is_video_ext,
    MediaMetadata,
};
use crate::smart_features::norm_path_key;
use crate::sorter::UNDO_LOG_FILENAME;
use crate::wic_win32::{fast_copy_file, send_many_to_recycle_bin, send_to_recycle_bin};

pub const QUARANTINE_DIRNAME: &str = "_Vyřazené";

#[derive(Debug, Clone)]
pub struct DuplicatePair {
    pub duplicate_path: PathBuf,
    pub original_path: PathBuf,
    pub dup_root: Option<PathBuf>,
    pub orig_root: Option<PathBuf>,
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
    pub fn is_exact(&self) -> bool {
        self.match_type.starts_with("Přesný")
    }

    pub fn recommendation(&self) -> &'static str {
        let dp = (self.dup_res.0 as u64) * (self.dup_res.1 as u64);
        let op = (self.orig_res.0 as u64) * (self.orig_res.1 as u64);
        if dp > op {
            return "Pozor: Duplikát má vyšší rozlišení než originál!";
        }
        if dp == op && self.dup_size > self.orig_size + 50 * 1024 {
            return "Duplikát má stejné rozlišení, ale větší datovou velikost (méně komprese).";
        }
        "Doporučeno: Smazat nebo oddělit duplikát (originál má stejnou či lepší kvalitu)."
    }
}

#[derive(Debug, Clone)]
pub struct BlurryPhotoItem {
    pub path: PathBuf,
    pub root_dir: PathBuf,
    pub sharpness: f64,
    pub is_corrupt: bool,
    pub file_size: u64,
    pub res: (u32, u32),
    pub capture_dt: Option<NaiveDateTime>,
    pub camera: String,
}

#[derive(Debug, Clone, Default)]
pub struct PreCleanScanResult {
    pub total_scanned: usize,
    pub duplicate_pairs: Vec<DuplicatePair>,
    /// Všechny rastrové fotky seřazené od nejhorší (poškozené / nejnižší ostrost) po nejostřejší,
    /// takže posuvník prahu ostrosti v GUI filtruje okamžitě v paměti (0 ms) bez nového skenu!
    pub scored_photos: Vec<BlurryPhotoItem>,
}

fn is_quarantine_dir_name(name: &str) -> bool {
    let l = name.trim().to_lowercase();
    l == "_vyřazené" || l == "_vyrazene"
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
    if norm_path_key(src) == norm_path_key(&dst) {
        return Ok(dst);
    }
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

/// Určí cílovou složku pro oddělení souboru bokem (buď do zvolené vlastní složky, nebo do `<kořen>\_Vyřazené\<kategorie>`).
/// Zachovává i relativní podsložku ze zdrojového kořene, aby zůstalo jasné, odkud vyřazená fotka pochází.
pub fn resolve_aside_target_dir(
    file_path: &Path,
    root_hint: Option<&Path>,
    custom_aside_dir: Option<&Path>,
    category_subfolder: &str,
    multi_roots: bool,
) -> PathBuf {
    let cat = sanitize_folder_name(category_subfolder, "Vyřazené");
    let base_quarantine = match custom_aside_dir.filter(|p| !p.as_os_str().is_empty()) {
        Some(custom) => custom.join(&cat),
        None => {
            let r = root_hint
                .or_else(|| file_path.parent())
                .unwrap_or_else(|| Path::new("."));
            r.join(QUARANTINE_DIRNAME).join(&cat)
        }
    };

    if let Some(r) = root_hint {
        let with_root = if multi_roots && custom_aside_dir.filter(|p| !p.as_os_str().is_empty()).is_some() {
            let rname = r
                .file_name()
                .map(|n| sanitize_folder_name(&n.to_string_lossy(), "Zdroj"))
                .unwrap_or_else(|| "Zdroj".to_string());
            base_quarantine.join(rname)
        } else {
            base_quarantine
        };

        if let Ok(rel) = file_path.strip_prefix(r) {
            if let Some(rel_parent) = rel.parent() {
                if !rel_parent.as_os_str().is_empty() && rel_parent != Path::new(".") {
                    return with_root.join(rel_parent);
                }
            }
        }
        return with_root;
    }

    base_quarantine
}

/// Oddělí jeden soubor (duplikát nebo rozmazanou fotku) včetně `.xmp`/`.aae` sidecarů bokem do karanténní složky.
pub fn action_separate_file_aside(
    file_path: &Path,
    root_hint: Option<&Path>,
    custom_aside_dir: Option<&Path>,
    category_subfolder: &str,
    multi_roots: bool,
) -> std::io::Result<PathBuf> {
    let old_parent = file_path.parent().map(|p| p.to_path_buf());
    let target_dir = resolve_aside_target_dir(
        file_path,
        root_hint,
        custom_aside_dir,
        category_subfolder,
        multi_roots,
    );
    let dst = move_file_with_sidecars_unique(file_path, &target_dir)?;
    remove_dir_if_empty(old_parent.as_deref());
    Ok(dst)
}

/// Dávkově smaže (nebo přesune do Koše Windows v jediném rychlém volání) seznam souborů včetně jejich sidecarů.
/// Vrací `(počet_smazaných_hlavních_souborů, počet_chyb)`.
pub fn action_delete_files_bulk(paths: &[PathBuf], use_recycle_bin: bool) -> (usize, usize) {
    let mut existing_main = Vec::with_capacity(paths.len());
    let mut all_to_delete = Vec::with_capacity(paths.len() + 16);
    let mut parents_to_clean = HashSet::new();

    for p in paths {
        if p.exists() {
            existing_main.push(p.clone());
            if let Some(par) = p.parent() {
                parents_to_clean.insert(par.to_path_buf());
            }
            let scs = find_sidecars_for_media(p);
            all_to_delete.push(p.clone());
            for sc in scs {
                if sc.exists() {
                    all_to_delete.push(sc);
                }
            }
        }
    }

    if existing_main.is_empty() {
        return (0, 0);
    }

    let mut deleted = 0usize;
    let mut errors = 0usize;

    if use_recycle_bin {
        match send_many_to_recycle_bin(&all_to_delete) {
            Ok(()) => {
                deleted = existing_main.len();
            }
            Err(_) => {
                // Fallback po jednotlivých souborech, pokud by některý soubor byl zamčený
                for p in &existing_main {
                    match delete_file_with_sidecars(p, true) {
                        Ok(()) => deleted += 1,
                        Err(_) => errors += 1,
                    }
                }
            }
        }
    } else {
        for p in &existing_main {
            match delete_file_with_sidecars(p, false) {
                Ok(()) => deleted += 1,
                Err(_) => errors += 1,
            }
        }
    }

    for par in parents_to_clean {
        let _ = fs::remove_dir(&par);
    }

    (deleted, errors)
}

/// Dávkově přesune seznam `(cesta_k_souboru, kořenová_složka)` bokem do `_Vyřazené\<kategorie>` nebo vlastní složky.
/// Vrací `(počet_přesunutých, počet_chyb, ukázková_cílová_složka)`.
pub fn action_separate_files_bulk(
    items: &[(PathBuf, Option<PathBuf>)],
    custom_aside_dir: Option<&Path>,
    category_subfolder: &str,
    multi_roots: bool,
) -> (usize, usize, Option<PathBuf>) {
    let mut moved = 0usize;
    let mut errors = 0usize;
    let mut first_dest_root: Option<PathBuf> = None;

    for (path, root_opt) in items {
        if !path.exists() {
            continue;
        }
        match action_separate_file_aside(
            path,
            root_opt.as_deref(),
            custom_aside_dir,
            category_subfolder,
            multi_roots,
        ) {
            Ok(dst) => {
                moved += 1;
                if first_dest_root.is_none() {
                    first_dest_root = dst.parent().map(|p| p.to_path_buf());
                }
            }
            Err(_) => errors += 1,
        }
    }

    (moved, errors, first_dest_root)
}

pub fn action_delete_duplicate(pair: &DuplicatePair, use_recycle_bin: bool) -> std::io::Result<()> {
    let parent = pair.duplicate_path.parent().map(|p| p.to_path_buf());
    delete_file_with_sidecars(&pair.duplicate_path, use_recycle_bin)?;
    if pair.in_dup_subfolder {
        remove_dir_if_empty(parent.as_deref());
    }
    Ok(())
}

pub fn action_delete_original(
    pair: &DuplicatePair,
    use_recycle_bin: bool,
) -> std::io::Result<PathBuf> {
    let orig_parent = pair
        .original_path
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."));
    delete_file_with_sidecars(&pair.original_path, use_recycle_bin)?;

    if pair.in_dup_subfolder && pair.duplicate_path.exists() {
        let dup_parent = pair.duplicate_path.parent().map(|p| p.to_path_buf());
        let promoted = move_file_with_sidecars_unique(&pair.duplicate_path, &orig_parent)?;
        remove_dir_if_empty(dup_parent.as_deref());
        return Ok(promoted);
    }
    Ok(pair.duplicate_path.clone())
}

/// Ponechá pravou fotku (duplikát) a levou fotku (původní originál) bezpečně oddělí bokem do `_Vyřazené\Duplikáty`.
/// Pokud byl duplikát v podsložce `duplikáty`, povýší jej do hlavní složky. Vrací `(cesta_odloženého_originálu, cesta_ponechané_fotky)`.
pub fn action_separate_original_aside(
    pair: &DuplicatePair,
    custom_aside_dir: Option<&Path>,
    multi_roots: bool,
) -> std::io::Result<(PathBuf, PathBuf)> {
    let orig_parent = pair
        .original_path
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."));
    let root_hint = pair.orig_root.as_deref().or(pair.dup_root.as_deref());
    let separated_dst = action_separate_file_aside(
        &pair.original_path,
        root_hint,
        custom_aside_dir,
        "Duplikáty",
        multi_roots,
    )?;

    if pair.in_dup_subfolder && pair.duplicate_path.exists() {
        let dup_parent = pair.duplicate_path.parent().map(|p| p.to_path_buf());
        let promoted = move_file_with_sidecars_unique(&pair.duplicate_path, &orig_parent)?;
        remove_dir_if_empty(dup_parent.as_deref());
        return Ok((separated_dst, promoted));
    }
    Ok((separated_dst, pair.duplicate_path.clone()))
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

/// Jednoprůchodový paralelní skener pro PŘEDČIŠTĚNÍ jedné či více složek najednou:
/// - v jediném čtení spočítá jak duplikáty (přesné SHA-256 i vizuální `dHash` napříč všemi složkami),
///   tak ostrost všech fotek (2D Laplacián) a odhalí neotevíratelné poškozené soubory.
#[allow(clippy::too_many_arguments)]
pub fn scan_preclean(
    roots: &[PathBuf],
    mode: &str, // "all" (celé složky před tříděním) nebo "subfolders" (jen podsložky duplikáty)
    dup_folder_name: &str,
    find_duplicates: bool,
    check_visual: bool,
    visual_threshold: u32,
    find_blurry: bool,
    include_videos: bool,
    custom_aside_dir: Option<&Path>,
    cancel_flag: Option<&AtomicBool>,
    progress_cb: Option<&(dyn Fn(usize, usize, &str) + Send + Sync)>,
) -> PreCleanScanResult {
    let is_cancelled = || cancel_flag.map(|f| f.load(Ordering::Relaxed)).unwrap_or(false);

    let mut clean_roots = Vec::new();
    let mut seen_roots = HashSet::new();
    for r in roots {
        if r.exists() && r.is_dir() && seen_roots.insert(norm_path_key(r)) {
            clean_roots.push(r.clone());
        }
    }
    if clean_roots.is_empty() {
        return PreCleanScanResult::default();
    }

    if mode == "subfolders" && !find_blurry {
        let mut all_pairs = Vec::new();
        let mut inspected_total = 0usize;
        for r in &clean_roots {
            if is_cancelled() {
                break;
            }
            let (mut p, inspected) = scan_dup_subfolders(
                r,
                dup_folder_name,
                check_visual,
                visual_threshold,
                include_videos,
                &is_cancelled,
                progress_cb,
            );
            inspected_total += inspected;
            all_pairs.append(&mut p);
        }
        return PreCleanScanResult {
            total_scanned: inspected_total.max(all_pairs.len()),
            duplicate_pairs: all_pairs,
            scored_photos: Vec::new(),
        };
    }

    // Režim "all" (nebo když chceme zároveň najít rozmazané fotky): nasbírat všechny soubory napříč všemi složkami
    let skip_aside = custom_aside_dir.filter(|p| !p.as_os_str().is_empty());
    let mut all_files: Vec<(PathBuf, PathBuf, u64, Option<i64>)> = Vec::new();
    let mut seen_files = HashSet::new();

    for r in &clean_roots {
        let mut stack = vec![r.clone()];
        while let Some(cur) = stack.pop() {
            if is_cancelled() {
                return PreCleanScanResult::default();
            }
            if let Some(aside) = skip_aside {
                if norm_path_key(aside) != norm_path_key(r) && is_path_inside(&cur, aside) {
                    continue;
                }
            }
            let Ok(rd) = fs::read_dir(&cur) else {
                continue;
            };
            for e in rd.flatten() {
                let fname = e.file_name();
                let fname_s = fname.to_string_lossy();
                if fname_s == UNDO_LOG_FILENAME {
                    continue;
                }
                let Ok(ft) = e.file_type() else {
                    continue;
                };
                let p = e.path();
                if ft.is_dir() {
                    if is_quarantine_dir_name(&fname_s) || is_ignored_system_dir(&fname_s) {
                        continue;
                    }
                    if let Some(aside) = skip_aside {
                        if norm_path_key(aside) != norm_path_key(r) && is_path_inside(&p, aside) {
                            continue;
                        }
                    }
                    stack.push(p);
                } else if ft.is_file() && !is_ignored_system_file(&fname_s) {
                    let ext = ext_lower(&p);
                    if is_photo_ext(&ext) || (include_videos && is_video_ext(&ext)) {
                        if seen_files.insert(norm_path_key(&p)) {
                            let (sz, mt) = match e.metadata() {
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
                            all_files.push((p, r.clone(), sz, mt));
                            if all_files.len() % 250 == 0 {
                                if let Some(cb) = progress_cb {
                                    cb(
                                        0,
                                        0,
                                        &format!(
                                            "Prohledávání podsložek (nalezeno {} souborů)…",
                                            all_files.len()
                                        ),
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    if all_files.is_empty() {
        return PreCleanScanResult::default();
    }

    all_files.sort_by(|a, b| {
        a.0.to_string_lossy()
            .to_lowercase()
            .cmp(&b.0.to_string_lossy().to_lowercase())
    });

    // Předfiltr velikostí: 90 % souborů má unikátní velikost v bajtech a nikdy nepotřebuje SHA-256!
    let mut size_freq: HashMap<u64, usize> = HashMap::with_capacity(all_files.len());
    if find_duplicates {
        for &(_, _, sz, _) in &all_files {
            if sz > 0 {
                *size_freq.entry(sz).or_insert(0) += 1;
            }
        }
    }

    let total = all_files.len();
    let done_cnt = AtomicUsize::new(0);
    let dup_l = dup_folder_name.trim().to_lowercase();
    let want_vis_hash = find_duplicates && check_visual;

    #[derive(Clone)]
    struct AnalyzedCleanItem {
        path: PathBuf,
        root: PathBuf,
        meta: MediaMetadata,
        is_corrupt: bool,
        sharpness: Option<f64>,
        pixel_h: Option<String>,
        dhash: Option<u64>,
        partial_h: Option<String>,
        full_h: Option<String>,
        in_dup: bool,
    }

    // Jednoprůchodová paralelní SIMD analýza na všech jádrech CPU (včetně pixel SHA-256 i dHash přímo z paměti bez druhého čtení z disku!)
    let mut analyzed: Vec<AnalyzedCleanItem> = all_files
        .into_par_iter()
        .map(|(p, root, sz, mtime)| {
            if is_cancelled() {
                let dummy = MediaMetadata {
                    path: p.clone(),
                    is_video: false,
                    is_raw: false,
                    file_size: sz,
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
                return AnalyzedCleanItem {
                    path: p,
                    root,
                    meta: dummy,
                    is_corrupt: false,
                    sharpness: None,
                    pixel_h: None,
                    dhash: None,
                    partial_h: None,
                    full_h: None,
                    in_dup: false,
                };
            }

            let has_size_collision =
                find_duplicates && size_freq.get(&sz).copied().unwrap_or(0) >= 2;

            let (meta, is_corrupt, sharpness, pixel_h, dhash, partial_h, full_h) =
                extract_and_analyze_for_preclean(
                    &p,
                    sz,
                    mtime,
                    find_blurry,
                    find_duplicates,
                    want_vis_hash,
                    has_size_collision,
                );

            let in_dup = p.ancestors().skip(1).any(|a| {
                a.file_name()
                    .map(|n| n.to_string_lossy().to_lowercase() == dup_l)
                    .unwrap_or(false)
            });

            let done = done_cnt.fetch_add(1, Ordering::Relaxed) + 1;
            if done == 1 || done == total || done % 16 == 0 {
                if let Some(cb) = progress_cb {
                    let fname = p
                        .file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_default();
                    cb(done, total, &fname);
                }
            }

            AnalyzedCleanItem {
                path: p,
                root,
                meta,
                is_corrupt,
                sharpness,
                pixel_h,
                dhash,
                partial_h,
                full_h,
                in_dup,
            }
        })
        .collect();

    if is_cancelled() {
        return PreCleanScanResult::default();
    }

    // Pokud zbývají velká videa / RAW soubory, které se shodují jak velikostí, tak 128KB partial hashem,
    // dopočítat jejich plný SHA-256 PARALELNĚ (nikdy ne jednovláknově po dosažení 100 %!)
    if find_duplicates {
        let mut partial_freq: HashMap<(u64, String), usize> = HashMap::new();
        for it in &analyzed {
            if let Some(ref ph) = it.partial_h {
                *partial_freq
                    .entry((it.meta.file_size, ph.clone()))
                    .or_insert(0) += 1;
            }
        }
        let need_full_indices: Vec<usize> = analyzed
            .iter()
            .enumerate()
            .filter(|(_, it)| {
                it.full_h.is_none()
                    && it
                        .partial_h
                        .as_ref()
                        .map(|ph| {
                            partial_freq
                                .get(&(it.meta.file_size, ph.clone()))
                                .copied()
                                .unwrap_or(0)
                                >= 2
                        })
                        .unwrap_or(false)
            })
            .map(|(i, _)| i)
            .collect();

        if !need_full_indices.is_empty() {
            let v_tot = need_full_indices.len();
            let v_done = AtomicUsize::new(0);
            let computed_full: Vec<(usize, Option<String>)> = need_full_indices
                .into_par_iter()
                .map(|idx| {
                    if is_cancelled() {
                        return (idx, None);
                    }
                    let p = &analyzed[idx].path;
                    let fh = compute_full_sha256(p).ok();
                    let d = v_done.fetch_add(1, Ordering::Relaxed) + 1;
                    if let Some(cb) = progress_cb {
                        let fname = p
                            .file_name()
                            .map(|n| n.to_string_lossy().to_string())
                            .unwrap_or_default();
                        cb(
                            d,
                            v_tot,
                            &format!("Ověřování velkých binárních duplikátů: {fname}"),
                        );
                    }
                    (idx, fh)
                })
                .collect();
            for (idx, fh) in computed_full {
                analyzed[idx].full_h = fh;
            }
        }
    }

    // 1) Sestavit seznam ohodnocených fotek podle ostrosti (od nejhorší po nejostřejší)
    let mut scored_photos = Vec::new();
    if find_blurry {
        for it in &analyzed {
            if it.meta.is_video || !is_raster_ext(&ext_lower(&it.path)) {
                continue;
            }
            if it.is_corrupt {
                scored_photos.push(BlurryPhotoItem {
                    path: it.path.clone(),
                    root_dir: it.root.clone(),
                    sharpness: -1.0,
                    is_corrupt: true,
                    file_size: it.meta.file_size,
                    res: (it.meta.width, it.meta.height),
                    capture_dt: it.meta.capture_dt,
                    camera: it.meta.camera_label(),
                });
            } else if let Some(sh) = it.sharpness {
                scored_photos.push(BlurryPhotoItem {
                    path: it.path.clone(),
                    root_dir: it.root.clone(),
                    sharpness: sh,
                    is_corrupt: false,
                    file_size: it.meta.file_size,
                    res: (it.meta.width, it.meta.height),
                    capture_dt: it.meta.capture_dt,
                    camera: it.meta.camera_label(),
                });
            }
        }
        scored_photos.sort_by(|a, b| {
            b.is_corrupt
                .cmp(&a.is_corrupt)
                .then_with(|| {
                    a.sharpness
                        .partial_cmp(&b.sharpness)
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
                .then_with(|| {
                    a.path
                        .to_string_lossy()
                        .to_lowercase()
                        .cmp(&b.path.to_string_lossy().to_lowercase())
                })
        });
    }

    // 2) Sestavit páry duplikátů (nejostřejší a největší fotka mimo `duplikáty` vždy vyhraje jako Originál!)
    let mut duplicate_pairs = Vec::new();
    if find_duplicates {
        if mode == "subfolders" {
            for r in &clean_roots {
                if is_cancelled() {
                    break;
                }
                let (mut p, _) = scan_dup_subfolders(
                    r,
                    dup_folder_name,
                    check_visual,
                    visual_threshold,
                    include_videos,
                    &is_cancelled,
                    None,
                );
                duplicate_pairs.append(&mut p);
            }
        } else {
            analyzed.sort_by(|a, b| {
                a.in_dup
                    .cmp(&b.in_dup)
                    .then_with(|| a.is_corrupt.cmp(&b.is_corrupt))
                    .then_with(|| b.meta.pixel_count().cmp(&a.meta.pixel_count()))
                    .then_with(|| {
                        let sa = a.sharpness.unwrap_or(0.0);
                        let sb = b.sharpness.unwrap_or(0.0);
                        sb.partial_cmp(&sa).unwrap_or(std::cmp::Ordering::Equal)
                    })
                    .then_with(|| b.meta.file_size.cmp(&a.meta.file_size))
                    .then_with(|| {
                        a.path
                            .to_string_lossy()
                            .to_lowercase()
                            .cmp(&b.path.to_string_lossy().to_lowercase())
                    })
            });

            let mut dup_idx = DuplicateIndex::new(check_visual, visual_threshold);
            let mut meta_by_path: HashMap<PathBuf, (MediaMetadata, Option<u64>, PathBuf)> =
                HashMap::with_capacity(analyzed.len());
            let mut seen_dups = HashSet::new();

            for it in analyzed {
                if is_cancelled() {
                    break;
                }
                if it.is_corrupt {
                    continue;
                }
                let (m_opt, ph, fh, d_out) = dup_idx.find_match_with_hashes(
                    &it.path,
                    it.meta.file_size,
                    it.meta.is_video,
                    it.dhash,
                    it.partial_h,
                    it.full_h,
                    it.pixel_h.clone(),
                );

                if let Some((orig, mt)) = m_opt {
                    if seen_dups.insert(it.path.clone()) {
                        let (o_meta, o_dh, o_root) = meta_by_path
                            .get(&orig.source_path)
                            .cloned()
                            .unwrap_or_else(|| {
                                (
                                    extract_metadata(&orig.source_path, true),
                                    orig.dhash,
                                    it.root.clone(),
                                )
                            });
                        let (lbl, dist) = if mt == MatchType::Exact {
                            ("Přesný (pixely)".to_string(), 0)
                        } else {
                            let d = match (d_out, o_dh) {
                                (Some(a), Some(b)) => hamming_distance(a, b),
                                _ => 0,
                            };
                            (format!("Podobný (vzd. {d})"), d)
                        };
                        duplicate_pairs.push(DuplicatePair {
                            duplicate_path: it.path,
                            original_path: orig.source_path,
                            dup_root: Some(it.root),
                            orig_root: Some(o_root),
                            match_type: lbl,
                            distance: dist,
                            dup_size: it.meta.file_size,
                            orig_size: o_meta.file_size,
                            dup_res: (it.meta.width, it.meta.height),
                            orig_res: (o_meta.width, o_meta.height),
                            dup_dt: it.meta.capture_dt,
                            orig_dt: o_meta.capture_dt,
                            dup_camera: it.meta.camera_label(),
                            orig_camera: o_meta.camera_label(),
                            in_dup_subfolder: it.in_dup,
                        });
                    }
                } else {
                    let parent = it.path.parent().unwrap_or(&it.root).to_path_buf();
                    dup_idx.register_original(
                        it.path.clone(),
                        parent,
                        it.path.clone(),
                        it.meta.file_size,
                        it.meta.is_video,
                        ph,
                        fh,
                        it.pixel_h,
                        d_out,
                        false,
                    );
                    meta_by_path.insert(it.path, (it.meta, d_out, it.root));
                }
            }
        }
    }

    PreCleanScanResult {
        total_scanned: total,
        duplicate_pairs,
        scored_photos,
    }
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
    scan_preclean(
        &[root_dir.to_path_buf()],
        mode,
        dup_folder_name,
        true,
        check_visual,
        visual_threshold,
        false,
        include_videos,
        None,
        cancel_flag,
        progress_cb,
    )
    .duplicate_pairs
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
            let fname_s = fname.to_string_lossy();
            if fname_s == UNDO_LOG_FILENAME {
                continue;
            }
            let Ok(ft) = e.file_type() else {
                continue;
            };
            let p = e.path();
            if ft.is_dir() && recursive {
                if !is_quarantine_dir_name(&fname_s) && !is_ignored_system_dir(&fname_s) {
                    stack.push(p);
                }
            } else if ft.is_file() && !is_ignored_system_file(&fname_s) {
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
) -> (Vec<DuplicatePair>, usize) {
    let dup_l = dup_folder_name.trim().to_lowercase();
    let mut dup_dirs = Vec::new();
    let mut stack = vec![root_dir.to_path_buf()];

    while let Some(cur) = stack.pop() {
        if is_cancelled() {
            return (Vec::new(), 0);
        }
        let Ok(rd) = fs::read_dir(&cur) else {
            continue;
        };
        for e in rd.flatten() {
            if e.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                let p = e.path();
                let nl = e.file_name().to_string_lossy().to_lowercase();
                if is_quarantine_dir_name(&nl) || is_ignored_system_dir(&nl) {
                    continue;
                }
                if nl == dup_l {
                    dup_dirs.push(p);
                } else {
                    stack.push(p);
                }
            }
        }
    }

    dup_dirs.sort();
    let mut pairs = Vec::new();
    let mut inspected_files = 0usize;
    let total_dirs = dup_dirs.len();

    for (idx, ddir) in dup_dirs.into_iter().enumerate() {
        if is_cancelled() {
            break;
        }
        if let Some(cb) = progress_cb {
            cb(idx + 1, total_dirs.max(1), &ddir.to_string_lossy());
        }

        let is_root_dups = ddir.parent() == Some(root_dir);
        let dup_files = collect_media_in_dir(&ddir, include_videos, true);
        inspected_files += dup_files.len();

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
                    dup_root: Some(root_dir.to_path_buf()),
                    orig_root: Some(root_dir.to_path_buf()),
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

    (pairs, inspected_files)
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

    // 1b) Přesný pixelový duplikát (totožné pixely s rozdílnou EXIF hlavičkou)
    if !dup_meta.is_video {
        if let (Some(d_pix), _) = compute_pixel_signatures(dup_path, false) {
            for cand in candidates {
                if is_video_ext(&ext_lower(cand)) {
                    continue;
                }
                if compute_pixel_signatures(cand, false).0.as_deref() == Some(d_pix.as_str()) {
                    let om = extract_metadata(cand, true);
                    return Some((
                        cand.clone(),
                        om,
                        "Přesný (pixely)".to_string(),
                        0,
                    ));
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
