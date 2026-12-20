//! Vestavěný GPU-akcelerovaný Prohlížeč fotek 2.0:
//! - Levý strom a vyhledávač všech složek s fotkami, klikací drobečková navigace (breadcrumbs),
//!   skoky mezi složkami (PgUp / PgDn) a plynulý přechod do další složky na konci alba
//! - Spodní GPU filmový pás miniatur (asynchronní miniatury 160 px s 96-položkovou LRU cache) + posuvník pozice
//! - Hlavní 2560px SIMD/WIC asynchronní dekodér s prefetchem, zoomem kolečkem pod kurzor, posunem, rotací (R),
//!   prezentací (S), celoobrazovkovým režimem (F11), EXIF HUDem (I), oddělením bokem do `_Vyřazené` (M) a Košem (Del).

use std::collections::{HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant, UNIX_EPOCH};

use eframe::egui::{
    self, Color32, ColorImage, Pos2, Rect, RichText, Rounding, Sense, Stroke, TextureHandle,
    TextureOptions, Vec2,
};
use image::RgbaImage;

use crate::cleaner::{action_delete_files_bulk, action_separate_file_aside, QUARANTINE_DIRNAME};
use crate::geocoder::OfflineGeocoder;
use crate::metadata::{
    ext_lower, extract_metadata, is_ignored_system_dir, is_ignored_system_file, is_photo_ext,
    MediaMetadata,
};
use crate::smart_features::norm_path_key;
use crate::wic_win32::decode_rgba_for_viewer;

const MAX_MAIN_CACHE: usize = 8;
const MAX_FILMSTRIP_CACHE: usize = 96;
const VIEWER_DECODE_MAX_SIDE: u32 = 2560;
const FILMSTRIP_THUMB_SIDE: u32 = 160;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewerSortOrder {
    NameAsc,
    NameDesc,
    DateAsc,
    DateDesc,
    SizeDesc,
}

#[derive(Debug, Clone)]
pub struct FolderEntry {
    pub path: PathBuf,
    pub key: String,
    pub rel_display: String,
    pub photo_count: usize,
}

struct DecodedPayload {
    path: PathBuf,
    rgba: Option<RgbaImage>,
    orig_dims: (u32, u32),
    meta: MediaMetadata,
    location_text: Option<String>,
    skipped: bool,
}

struct CachedPhoto {
    path: PathBuf,
    key: String,
    base_rgba: RgbaImage,
    applied_rotation: u8,
    texture: TextureHandle,
    orig_dims: (u32, u32),
    meta: MediaMetadata,
    location_text: Option<String>,
}

struct FilmstripThumb {
    key: String,
    texture: TextureHandle,
}

struct FolderTreeScanResult {
    scan_gen: u64,
    root: PathBuf,
    folders: Vec<FolderEntry>,
}

pub struct PhotoViewerState {
    pub root_folder: Option<PathBuf>,
    pub folder: Option<PathBuf>,
    pub immediate_subdirs: Vec<(PathBuf, String)>,
    pub discovered_folders: Vec<FolderEntry>,
    pub folder_search: String,
    pub folder_scanning: bool,

    pub files: Vec<PathBuf>,
    pub index: usize,
    pub include_subfolders: bool,
    pub auto_advance_folder: bool,
    pub sort_order: ViewerSortOrder,

    pub show_sidebar: bool,
    pub show_filmstrip: bool,
    pub fit_mode: bool,
    pub zoom: f32,
    pub pan: Vec2,
    pub rotation_steps: u8,
    pub show_exif_hud: bool,
    pub slideshow_active: bool,
    pub slideshow_interval_secs: f32,
    last_slide_tick: Instant,
    pub status_msg: String,

    // Hlavní 2560px dekodér
    cache: VecDeque<CachedPhoto>,
    failed_keys: HashSet<String>,
    pending_keys: HashSet<String>,
    req_tx: Sender<(PathBuf, egui::Context)>,
    res_rx: Receiver<DecodedPayload>,

    // Rychlý dekodér miniatur pro filmový pás
    thumb_cache: VecDeque<FilmstripThumb>,
    thumb_pending: HashSet<String>,
    thumb_failed: HashSet<String>,
    thumb_req_tx: Sender<(PathBuf, egui::Context)>,
    thumb_res_rx: Receiver<(PathBuf, Option<RgbaImage>, bool)>,

    // Asynchronní skener stromu složek pod kořenem
    scan_gen: u64,
    tree_req_tx: Sender<(u64, PathBuf, egui::Context)>,
    tree_res_rx: Receiver<FolderTreeScanResult>,
}

impl Default for PhotoViewerState {
    fn default() -> Self {
        Self::new()
    }
}

impl PhotoViewerState {
    pub fn new() -> Self {
        // 1) Vlákno pro plné rozlišení + EXIF + offline GPS město (LIFO fronta s ořezáním zastaralých požadavků při rychlém posouvání!)
        let (req_tx, req_rx) = mpsc::channel::<(PathBuf, egui::Context)>();
        let (res_tx, res_rx) = mpsc::channel::<DecodedPayload>();
        thread::spawn(move || {
            let geocoder = OfflineGeocoder::new();
            let mut local_q: VecDeque<(PathBuf, egui::Context)> = VecDeque::with_capacity(16);
            loop {
                if local_q.is_empty() {
                    match req_rx.recv() {
                        Ok(item) => local_q.push_back(item),
                        Err(_) => break,
                    }
                }
                while let Ok(newer) = req_rx.try_recv() {
                    local_q.push_back(newer);
                }
                // Při rychlém tažení posuvníkem přes stovky fotek zahodíme staré mezikroky a dekódujeme ihned nejnovější fotku!
                while local_q.len() > 4 {
                    if let Some((stale_path, _)) = local_q.pop_front() {
                        let _ = res_tx.send(DecodedPayload {
                            path: stale_path.clone(),
                            rgba: None,
                            orig_dims: (0, 0),
                            meta: MediaMetadata {
                                path: stale_path,
                                is_video: false,
                                is_raw: false,
                                file_size: 0,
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
                            },
                            location_text: None,
                            skipped: true,
                        });
                    }
                }
                let Some((path, ctx)) = local_q.pop_back() else {
                    continue;
                };
                let meta = extract_metadata(&path, true);
                let loc_txt = geocoder.lookup(meta.gps).map(|l| l.label());
                let decoded = decode_rgba_for_viewer(&path, Some(VIEWER_DECODE_MAX_SIDE));
                let (rgba, orig_dims) = match decoded {
                    Some((img, ow, oh)) => (Some(img), (ow, oh)),
                    None => (None, (meta.width, meta.height)),
                };
                let _ = res_tx.send(DecodedPayload {
                    path,
                    rgba,
                    orig_dims,
                    meta,
                    location_text: loc_txt,
                    skipped: false,
                });
                ctx.request_repaint();
            }
        });

        // 2) Vlákno pro bleskové miniatury filmového pásu (160 px, LIFO ořezání na max 24 aktuálně viditelných miniatur)
        let (thumb_req_tx, thumb_req_rx) = mpsc::channel::<(PathBuf, egui::Context)>();
        let (thumb_res_tx, thumb_res_rx) = mpsc::channel::<(PathBuf, Option<RgbaImage>, bool)>();
        thread::spawn(move || {
            let mut local_q: VecDeque<(PathBuf, egui::Context)> = VecDeque::with_capacity(32);
            loop {
                if local_q.is_empty() {
                    match thumb_req_rx.recv() {
                        Ok(item) => local_q.push_back(item),
                        Err(_) => break,
                    }
                }
                while let Ok(newer) = thumb_req_rx.try_recv() {
                    local_q.push_back(newer);
                }
                while local_q.len() > 24 {
                    if let Some((stale_path, _)) = local_q.pop_front() {
                        let _ = thumb_res_tx.send((stale_path, None, true));
                    }
                }
                let Some((path, ctx)) = local_q.pop_back() else {
                    continue;
                };
                let rgba = decode_rgba_for_viewer(&path, Some(FILMSTRIP_THUMB_SIDE)).map(|t| t.0);
                let _ = thumb_res_tx.send((path, rgba, false));
                ctx.request_repaint();
            }
        });

        // 3) Vlákno pro zmapování všech podsložek s fotkami pod otevřeným kořenem
        let (tree_req_tx, tree_req_rx) = mpsc::channel::<(u64, PathBuf, egui::Context)>();
        let (tree_res_tx, tree_res_rx) = mpsc::channel::<FolderTreeScanResult>();
        thread::spawn(move || {
            while let Ok((gen_id, root, ctx)) = tree_req_rx.recv() {
                let folders = scan_photo_folders_tree(&root, 4_000);
                let _ = tree_res_tx.send(FolderTreeScanResult {
                    scan_gen: gen_id,
                    root,
                    folders,
                });
                ctx.request_repaint();
            }
        });

        Self {
            root_folder: None,
            folder: None,
            immediate_subdirs: Vec::new(),
            discovered_folders: Vec::new(),
            folder_search: String::new(),
            folder_scanning: false,
            files: Vec::new(),
            index: 0,
            include_subfolders: false,
            auto_advance_folder: true,
            sort_order: ViewerSortOrder::NameAsc,
            show_sidebar: true,
            show_filmstrip: true,
            fit_mode: true,
            zoom: 1.0,
            pan: Vec2::ZERO,
            rotation_steps: 0,
            show_exif_hud: true,
            slideshow_active: false,
            slideshow_interval_secs: 3.0,
            last_slide_tick: Instant::now(),
            status_msg: String::new(),
            cache: VecDeque::with_capacity(MAX_MAIN_CACHE),
            failed_keys: HashSet::new(),
            pending_keys: HashSet::new(),
            req_tx,
            res_rx,
            thumb_cache: VecDeque::with_capacity(MAX_FILMSTRIP_CACHE),
            thumb_pending: HashSet::new(),
            thumb_failed: HashSet::new(),
            thumb_req_tx,
            thumb_res_rx,
            scan_gen: 0,
            tree_req_tx,
            tree_res_rx,
        }
    }

    /// Otevře novou kořenovou složku (např. celý archiv `D:\FotoArchiv` nebo `E:\FOTKY záloha`),
    /// zmapuje její podsložky s fotkami v levém stromu a zobrazí snímky.
    pub fn open_folder(&mut self, dir: &Path, ctx: &egui::Context) {
        if !dir.exists() {
            self.status_msg = format!("Složka neexistuje: {}", dir.display());
            return;
        }
        self.root_folder = Some(dir.to_path_buf());
        self.discovered_folders.clear();
        self.trigger_folder_tree_scan(dir, ctx);
        self.select_subfolder_internal(dir, None, ctx);
    }

    /// Otevře konkrétní soubor — nastaví nadřazenou složku (nebo zachová stávající kořen, pokud je soubor uvnitř něj)
    /// a přesně skočí na danou fotku.
    pub fn open_file(&mut self, path: &Path, ctx: &egui::Context) {
        if !path.exists() {
            self.status_msg = format!("Soubor neexistuje: {}", path.display());
            return;
        }
        let parent = path
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| PathBuf::from("."));

        let inside_existing_root = self
            .root_folder
            .as_ref()
            .map(|r| is_path_inside_or_eq(&parent, r))
            .unwrap_or(false);

        if !inside_existing_root {
            // Pokud má rodič ještě nadřazenou složku (např. 2024\05 -> 2024), vezmeme rodiče (nebo jeho nadsložku)
            let smart_root = parent
                .parent()
                .filter(|gp| gp.parent().is_some())
                .map(|gp| gp.to_path_buf())
                .unwrap_or_else(|| parent.clone());
            self.root_folder = Some(smart_root.clone());
            self.discovered_folders.clear();
            self.trigger_folder_tree_scan(&smart_root, ctx);
        }

        self.select_subfolder_internal(&parent, Some(path), ctx);
    }

    fn trigger_folder_tree_scan(&mut self, root: &Path, ctx: &egui::Context) {
        self.scan_gen = self.scan_gen.wrapping_add(1);
        self.folder_scanning = true;
        let _ = self
            .tree_req_tx
            .send((self.scan_gen, root.to_path_buf(), ctx.clone()));
    }

    fn select_subfolder_internal(
        &mut self,
        dir: &Path,
        jump_to_file: Option<&Path>,
        ctx: &egui::Context,
    ) {
        if !dir.exists() {
            return;
        }
        self.folder = Some(dir.to_path_buf());
        self.immediate_subdirs = list_immediate_subdirs(dir);
        self.reload_current_folder_files(jump_to_file, ctx);
    }

    fn reload_current_folder_files(&mut self, jump_to_file: Option<&Path>, ctx: &egui::Context) {
        let Some(dir) = self.folder.clone() else {
            return;
        };
        let mut list = collect_photos_in_folder(&dir, self.include_subfolders);
        sort_photo_paths(&mut list, self.sort_order);

        let target_idx = jump_to_file
            .and_then(|target| {
                let tk = norm_path_key(target);
                list.iter().position(|p| norm_path_key(p) == tk)
            })
            .unwrap_or(0);

        self.files = list;
        self.index = if self.files.is_empty() {
            0
        } else {
            target_idx.min(self.files.len() - 1)
        };
        self.reset_view();
        self.failed_keys.clear();

        if self.files.is_empty() {
            if self.folder_scanning {
                self.status_msg = "Hledám podsložky s fotkami…".to_string();
            } else if !self.immediate_subdirs.is_empty() {
                self.status_msg = format!(
                    "Složka obsahuje {} podsložek — vyberte podsložku vlevo nebo zapněte „Včetně podsložek“.",
                    self.immediate_subdirs.len()
                );
            } else {
                self.status_msg = "V této složce nejsou žádné podporované fotky.".to_string();
            }
        } else {
            let dname = dir
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| dir.to_string_lossy().to_string());
            self.status_msg = format!("{dname}: {} fotek", self.files.len());
            self.ensure_current_and_neighbors_requested(ctx);
        }
    }

    fn go_up_one_level(&mut self, ctx: &egui::Context) {
        let Some(cur) = self.folder.clone() else {
            return;
        };
        let Some(parent) = cur.parent().map(|p| p.to_path_buf()) else {
            return;
        };
        if parent == cur {
            return;
        }
        // Pokud vystoupáme nad dosavadní root_folder, posuneme i root_folder výš, aby strom složek dával smysl
        let expand_root = self
            .root_folder
            .as_ref()
            .map(|r| !is_path_inside_or_eq(&parent, r))
            .unwrap_or(true);
        if expand_root {
            self.root_folder = Some(parent.clone());
            self.discovered_folders.clear();
            self.trigger_folder_tree_scan(&parent, ctx);
        }
        self.select_subfolder_internal(&parent, None, ctx);
    }

    /// Přesune se na předchozí (`delta = -1`) nebo další (`delta = +1`) složku s fotkami!
    fn step_folder(&mut self, delta: isize, jump_to_last_photo: bool, ctx: &egui::Context) -> bool {
        let Some(cur_dir) = self.folder.clone() else {
            return false;
        };
        let cur_key = norm_path_key(&cur_dir);

        if !self.discovered_folders.is_empty() {
            let len = self.discovered_folders.len() as isize;
            let next_pos = if let Some(pos) = self
                .discovered_folders
                .iter()
                .position(|f| f.key == cur_key)
            {
                let cand = (pos as isize) + delta;
                if cand < 0 || cand >= len {
                    return false;
                }
                cand as usize
            } else if delta > 0 {
                0
            } else {
                (len - 1) as usize
            };

            let next_dir = self.discovered_folders[next_pos].path.clone();
            let rel_lbl = self.discovered_folders[next_pos].rel_display.clone();
            self.select_subfolder_internal(&next_dir, None, ctx);
            if jump_to_last_photo && !self.files.is_empty() {
                self.index = self.files.len() - 1;
                self.ensure_current_and_neighbors_requested(ctx);
            }
            self.status_msg = format!("Složka: {rel_lbl} ({} fotek)", self.files.len());
            return true;
        }

        // Fallback: sourozenecké podsložky v rodičovském adresáři
        if let Some(parent) = cur_dir.parent() {
            let siblings = list_immediate_subdirs(parent);
            if let Some(pos) = siblings.iter().position(|(p, _)| norm_path_key(p) == cur_key) {
                let cand = (pos as isize) + delta;
                if cand >= 0 && (cand as usize) < siblings.len() {
                    let next_dir = siblings[cand as usize].0.clone();
                    self.select_subfolder_internal(&next_dir, None, ctx);
                    if jump_to_last_photo && !self.files.is_empty() {
                        self.index = self.files.len() - 1;
                        self.ensure_current_and_neighbors_requested(ctx);
                    }
                    return true;
                }
            }
        }
        false
    }

    fn reset_view(&mut self) {
        self.fit_mode = true;
        self.zoom = 1.0;
        self.pan = Vec2::ZERO;
        self.rotation_steps = 0;
    }

    pub fn current_path(&self) -> Option<&Path> {
        self.files.get(self.index).map(|p| p.as_path())
    }

    fn step_index(&mut self, delta: isize, ctx: &egui::Context) {
        if self.files.is_empty() {
            if delta > 0 {
                let _ = self.step_folder(1, false, ctx);
            } else if delta < 0 {
                let _ = self.step_folder(-1, true, ctx);
            }
            return;
        }

        let len = self.files.len() as isize;
        let raw_next = (self.index as isize) + delta;

        if self.auto_advance_folder && !self.include_subfolders && self.discovered_folders.len() > 1
        {
            if raw_next >= len {
                if self.step_folder(1, false, ctx) {
                    return;
                }
            } else if raw_next < 0 {
                if self.step_folder(-1, true, ctx) {
                    return;
                }
            }
        }

        let next = raw_next.rem_euclid(len) as usize;
        if next != self.index {
            self.index = next;
            self.reset_view();
            self.ensure_current_and_neighbors_requested(ctx);
        }
    }

    fn jump_to_index(&mut self, new_idx: usize, ctx: &egui::Context) {
        if new_idx < self.files.len() && new_idx != self.index {
            self.index = new_idx;
            self.reset_view();
            self.ensure_current_and_neighbors_requested(ctx);
        }
    }

    fn request_decode(&mut self, path: &Path, ctx: &egui::Context) {
        let key = norm_path_key(path);
        if self.pending_keys.contains(&key)
            || self.failed_keys.contains(&key)
            || self.cache.iter().any(|c| c.key == key)
        {
            return;
        }
        self.pending_keys.insert(key);
        let _ = self.req_tx.send((path.to_path_buf(), ctx.clone()));
    }

    fn request_filmstrip_thumb(&mut self, path: &Path, ctx: &egui::Context) {
        let key = norm_path_key(path);
        if self.thumb_pending.contains(&key)
            || self.thumb_failed.contains(&key)
            || self.thumb_cache.iter().any(|c| c.key == key)
        {
            return;
        }
        self.thumb_pending.insert(key);
        let _ = self.thumb_req_tx.send((path.to_path_buf(), ctx.clone()));
    }

    fn ensure_current_and_neighbors_requested(&mut self, ctx: &egui::Context) {
        if self.files.is_empty() {
            return;
        }
        let cur = self.files[self.index].clone();
        self.request_decode(&cur, ctx);

        for offset in [1usize, 2usize] {
            if self.files.len() > offset {
                let next_i = (self.index + offset) % self.files.len();
                let p = self.files[next_i].clone();
                if offset == 1 {
                    self.request_decode(&p, ctx);
                }
            }
        }
        if self.files.len() > 2 {
            let prev_i = (self.index + self.files.len() - 1) % self.files.len();
            let prev_p = self.files[prev_i].clone();
            self.request_decode(&prev_p, ctx);
        }
    }

    fn poll_workers(&mut self, ctx: &egui::Context) {
        // 1) Hlavní fotky
        while let Ok(payload) = self.res_rx.try_recv() {
            let key = norm_path_key(&payload.path);
            self.pending_keys.remove(&key);
            if payload.skipped {
                continue;
            }

            if let Some(rgba) = payload.rgba {
                let cimg = rgba_to_color_image(&rgba, 0);
                let tex =
                    ctx.load_texture(format!("viewer:{key}"), cimg, TextureOptions::LINEAR);
                self.cache.retain(|c| c.key != key);
                if self.cache.len() >= MAX_MAIN_CACHE {
                    self.cache.pop_front();
                }
                self.cache.push_back(CachedPhoto {
                    path: payload.path,
                    key,
                    base_rgba: rgba,
                    applied_rotation: 0,
                    texture: tex,
                    orig_dims: payload.orig_dims,
                    meta: payload.meta,
                    location_text: payload.location_text,
                });
            } else {
                self.failed_keys.insert(key);
            }
        }

        // 2) Miniatury filmového pásu
        while let Ok((path, rgba_opt, skipped)) = self.thumb_res_rx.try_recv() {
            let key = norm_path_key(&path);
            self.thumb_pending.remove(&key);
            if skipped {
                continue;
            }
            if let Some(rgba) = rgba_opt {
                let cimg = ColorImage::from_rgba_unmultiplied(
                    [rgba.width() as usize, rgba.height() as usize],
                    rgba.as_raw(),
                );
                let tex =
                    ctx.load_texture(format!("vthumb:{key}"), cimg, TextureOptions::LINEAR);
                self.thumb_cache.retain(|t| t.key != key);
                if self.thumb_cache.len() >= MAX_FILMSTRIP_CACHE {
                    self.thumb_cache.pop_front();
                }
                self.thumb_cache.push_back(FilmstripThumb { key, texture: tex });
            } else {
                self.thumb_failed.insert(key);
            }
        }

        // 3) Výsledek skenu stromu složek
        while let Ok(res) = self.tree_res_rx.try_recv() {
            if res.scan_gen != self.scan_gen {
                continue;
            }
            self.folder_scanning = false;
            self.discovered_folders = res.folders;

            // Pokud otevřená kořenová složka sama o sobě neobsahuje přímé fotky (např. D:\Archiv\2024\05),
            // automaticky skočíme do první nalezené podsložky s fotkami!
            if self.files.is_empty()
                && !self.discovered_folders.is_empty()
                && self.folder.as_deref() == Some(res.root.as_path())
            {
                let first_dir = self.discovered_folders[0].path.clone();
                if norm_path_key(&first_dir) != norm_path_key(&res.root) {
                    self.select_subfolder_internal(&first_dir, None, ctx);
                }
            }
        }
    }

    fn delete_current_to_recycle_bin(&mut self, ctx: &egui::Context) {
        let Some(cur) = self.current_path().map(|p| p.to_path_buf()) else {
            return;
        };
        let fname = cur
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        let (deleted, errs) = action_delete_files_bulk(&[cur.clone()], true);
        if deleted > 0 && errs == 0 {
            self.remove_current_from_list_after_move_or_delete(&cur, ctx);
            self.status_msg = format!("Přesunuto do Koše Windows: {fname}");
        } else {
            self.status_msg = format!("Nepodařilo se přesunout do Koše: {fname}");
        }
    }

    fn separate_current_aside(&mut self, ctx: &egui::Context) {
        let Some(cur) = self.current_path().map(|p| p.to_path_buf()) else {
            return;
        };
        let root_hint = self.root_folder.as_deref().or(self.folder.as_deref());
        match action_separate_file_aside(&cur, root_hint, None, "Vyřazeno_z_prohlížeče", false) {
            Ok(dst) => {
                self.remove_current_from_list_after_move_or_delete(&cur, ctx);
                self.status_msg = format!(
                    "Odděleno bokem do {}: {}",
                    QUARANTINE_DIRNAME,
                    dst.file_name().unwrap_or_default().to_string_lossy()
                );
            }
            Err(e) => {
                self.status_msg = format!("Chyba při oddělení bokem: {e}");
            }
        }
    }

    fn remove_current_from_list_after_move_or_delete(
        &mut self,
        removed_path: &Path,
        ctx: &egui::Context,
    ) {
        let key = norm_path_key(removed_path);
        self.cache.retain(|c| c.key != key);
        self.thumb_cache.retain(|t| t.key != key);
        if self.index < self.files.len() {
            self.files.remove(self.index);
        }
        if let Some(cur_dir) = &self.folder {
            let dk = norm_path_key(cur_dir);
            if let Some(fe) = self.discovered_folders.iter_mut().find(|f| f.key == dk) {
                fe.photo_count = fe.photo_count.saturating_sub(1);
            }
        }
        if self.index >= self.files.len() && !self.files.is_empty() {
            self.index = self.files.len() - 1;
        }
        self.reset_view();
        self.ensure_current_and_neighbors_requested(ctx);
    }

    pub fn show_ui(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        dest_dir_shortcut: Option<&Path>,
        extra_roots: &[PathBuf],
        show_folder_bar: bool,
    ) {
        self.poll_workers(ctx);
        self.ensure_current_and_neighbors_requested(ctx);

        // Automatický posun při aktivní prezentaci (Slideshow)
        if self.slideshow_active && !self.files.is_empty() {
            let dur = Duration::from_secs_f32(self.slideshow_interval_secs.max(1.0));
            if self.last_slide_tick.elapsed() >= dur {
                self.last_slide_tick = Instant::now();
                self.step_index(1, ctx);
            }
            ctx.request_repaint_after(Duration::from_millis(200));
        }

        // Klávesové zkratky (pokud uživatel právě nepíše do vyhledávání složek)
        if !ctx.wants_keyboard_input() {
            let mut k_prev = false;
            let mut k_next = false;
            let mut k_home = false;
            let mut k_end = false;
            let mut k_prev_dir = false;
            let mut k_next_dir = false;
            let mut k_up_dir = false;
            let mut k_rot_cw = false;
            let mut k_rot_ccw = false;
            let mut k_info = false;
            let mut k_fit = false;
            let mut k_one = false;
            let mut k_del = false;
            let mut k_aside = false;
            let mut k_sidebar = false;
            let mut k_filmstrip = false;
            let mut k_slide = false;
            let mut k_fullscreen = false;

            ctx.input(|i| {
                k_prev = i.key_pressed(egui::Key::ArrowLeft);
                k_next = i.key_pressed(egui::Key::ArrowRight) || i.key_pressed(egui::Key::Space);
                k_home = i.key_pressed(egui::Key::Home);
                k_end = i.key_pressed(egui::Key::End);
                k_prev_dir = i.key_pressed(egui::Key::PageUp);
                k_next_dir = i.key_pressed(egui::Key::PageDown);
                k_up_dir = i.key_pressed(egui::Key::Backspace)
                    || (i.modifiers.alt && i.key_pressed(egui::Key::ArrowUp));
                if i.key_pressed(egui::Key::R) {
                    if i.modifiers.shift {
                        k_rot_ccw = true;
                    } else {
                        k_rot_cw = true;
                    }
                }
                k_info = i.key_pressed(egui::Key::I);
                k_fit = i.key_pressed(egui::Key::F) || i.key_pressed(egui::Key::Num0);
                k_one = i.key_pressed(egui::Key::Num1);
                k_del = i.key_pressed(egui::Key::Delete);
                k_aside = i.key_pressed(egui::Key::M);
                k_sidebar = i.key_pressed(egui::Key::B);
                k_filmstrip = i.key_pressed(egui::Key::T);
                k_slide = i.key_pressed(egui::Key::S);
                k_fullscreen = i.key_pressed(egui::Key::F11);
            });

            if k_prev {
                self.step_index(-1, ctx);
            }
            if k_next {
                self.step_index(1, ctx);
            }
            if k_home && !self.files.is_empty() {
                self.jump_to_index(0, ctx);
            }
            if k_end && !self.files.is_empty() {
                self.jump_to_index(self.files.len() - 1, ctx);
            }
            if k_prev_dir {
                let _ = self.step_folder(-1, false, ctx);
            }
            if k_next_dir {
                let _ = self.step_folder(1, false, ctx);
            }
            if k_up_dir {
                self.go_up_one_level(ctx);
            }
            if k_rot_cw {
                self.rotation_steps = (self.rotation_steps + 1) % 4;
            }
            if k_rot_ccw {
                self.rotation_steps = (self.rotation_steps + 3) % 4;
            }
            if k_info {
                self.show_exif_hud = !self.show_exif_hud;
            }
            if k_fit {
                self.fit_mode = true;
                self.pan = Vec2::ZERO;
            }
            if k_one {
                self.fit_mode = false;
                self.zoom = 1.0;
                self.pan = Vec2::ZERO;
            }
            if k_del && !self.files.is_empty() {
                self.delete_current_to_recycle_bin(ctx);
            }
            if k_aside && !self.files.is_empty() {
                self.separate_current_aside(ctx);
            }
            if k_sidebar {
                self.show_sidebar = !self.show_sidebar;
            }
            if k_filmstrip {
                self.show_filmstrip = !self.show_filmstrip;
            }
            if k_slide && !self.files.is_empty() {
                self.slideshow_active = !self.slideshow_active;
                self.last_slide_tick = Instant::now();
            }
            if k_fullscreen {
                let cur_fs = ctx.input(|i| i.viewport().fullscreen.unwrap_or(false));
                ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(!cur_fs));
            }
        }

        // Horní ovládací lišta
        self.render_top_toolbar(ui, ctx, dest_dir_shortcut, show_folder_bar);
        ui.add_space(4.0);

        // Levý panel navigace složek (pokud je zapnutý)
        if self.show_sidebar {
            egui::SidePanel::left("viewer_folders_sidebar")
                .resizable(true)
                .default_width(260.0)
                .min_width(195.0)
                .max_width(480.0)
                .show_inside(ui, |ui| {
                    self.render_folders_sidebar(ui, ctx, dest_dir_shortcut, extra_roots);
                });
        }

        // Spodní GPU filmový pás miniatur + posuvník pozice
        if self.show_filmstrip && !self.files.is_empty() {
            egui::TopBottomPanel::bottom("viewer_filmstrip_panel")
                .resizable(false)
                .exact_height(104.0)
                .show_inside(ui, |ui| {
                    self.render_filmstrip(ui, ctx);
                });
        }

        // Hlavní GPU plátno
        self.render_main_canvas(ui, ctx);
    }

    fn render_top_toolbar(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        dest_dir_shortcut: Option<&Path>,
        show_folder_bar: bool,
    ) {
        ui.horizontal_wrapped(|ui| {
            ui.toggle_value(&mut self.show_sidebar, "🗂 Složky (B)")
                .on_hover_text("Zobrazit/skrýt postranní strom složek a alb");
            ui.toggle_value(&mut self.show_filmstrip, "🎞 Miniatury (T)")
                .on_hover_text("Zobrazit/skrýt spodní filmový pás miniatur");

            if show_folder_bar {
                if ui.button("📂 Otevřít složku…").clicked() {
                    if let Some(dir) = rfd::FileDialog::new()
                        .set_title("Vyberte složku nebo celý fotoarchiv k prohlížení")
                        .pick_folder()
                    {
                        self.open_folder(&dir, ctx);
                    }
                }
                if let Some(ddir) = dest_dir_shortcut {
                    if !ddir.as_os_str().is_empty() && ddir.exists() {
                        if ui
                            .button("🎯 Cíl třídění")
                            .on_hover_text(ddir.to_string_lossy())
                            .clicked()
                        {
                            self.open_folder(ddir, ctx);
                        }
                    }
                }
            }

            ui.separator();

            // Přepínání mezi složkami!
            let can_step_dir =
                self.discovered_folders.len() > 1 || self.folder.as_ref().and_then(|f| f.parent()).is_some();
            if ui
                .add_enabled(can_step_dir, egui::Button::new("⏮ Složka"))
                .on_hover_text("Předchozí složka s fotkami (PageUp)")
                .clicked()
            {
                let _ = self.step_folder(-1, false, ctx);
            }
            if ui
                .add_enabled(self.folder.is_some(), egui::Button::new("⬆ Výš"))
                .on_hover_text("O úroveň výš do nadřazené složky (Backspace)")
                .clicked()
            {
                self.go_up_one_level(ctx);
            }
            if ui
                .add_enabled(can_step_dir, egui::Button::new("Složka ⏭"))
                .on_hover_text("Další složka s fotkami (PageDown)")
                .clicked()
            {
                let _ = self.step_folder(1, false, ctx);
            }

            ui.separator();

            let has_files = !self.files.is_empty();
            if ui
                .add_enabled(has_files || can_step_dir, egui::Button::new("◀"))
                .on_hover_text("Předchozí fotka (←)")
                .clicked()
            {
                self.step_index(-1, ctx);
            }
            let counter_txt = if has_files {
                format!("{} / {}", self.index + 1, self.files.len())
            } else {
                "0 / 0".to_string()
            };
            ui.label(RichText::new(counter_txt).strong());
            if ui
                .add_enabled(has_files || can_step_dir, egui::Button::new("▶"))
                .on_hover_text("Další fotka (→ nebo Mezerník)")
                .clicked()
            {
                self.step_index(1, ctx);
            }

            ui.separator();
            if ui.add_enabled(has_files, egui::Button::new("➖")).clicked() {
                self.fit_mode = false;
                self.zoom = (self.zoom / 1.25).clamp(0.05, 20.0);
            }
            if ui.selectable_label(self.fit_mode, "Přizpůsobit (F)").clicked() {
                self.fit_mode = true;
                self.pan = Vec2::ZERO;
            }
            if ui
                .selectable_label(!self.fit_mode && (self.zoom - 1.0).abs() < 0.01, "1:1 (1)")
                .clicked()
            {
                self.fit_mode = false;
                self.zoom = 1.0;
                self.pan = Vec2::ZERO;
            }
            if ui.add_enabled(has_files, egui::Button::new("➕")).clicked() {
                self.fit_mode = false;
                self.zoom = (self.zoom * 1.25).clamp(0.05, 20.0);
            }

            ui.separator();
            if ui
                .add_enabled(has_files, egui::Button::new("⟳ (R)"))
                .on_hover_text("Otočit o 90° doprava (R), doleva (Shift+R)")
                .clicked()
            {
                self.rotation_steps = (self.rotation_steps + 1) % 4;
            }
            if ui
                .selectable_label(self.slideshow_active, "▶ Prezentace (S)")
                .clicked()
            {
                self.slideshow_active = !self.slideshow_active;
                self.last_slide_tick = Instant::now();
            }
            ui.toggle_value(&mut self.show_exif_hud, "ℹ EXIF (I)");

            if let Some(cur) = self.current_path().map(|p| p.to_path_buf()) {
                if ui
                    .button("📦 Bokem (M)")
                    .on_hover_text("Oddělit aktuální fotku bokem do složky _Vyřazené (bez mazání)")
                    .clicked()
                {
                    self.separate_current_aside(ctx);
                }
                if ui
                    .button(RichText::new("🗑 Koš (Del)").color(Color32::from_rgb(185, 28, 28)))
                    .on_hover_text("Přesunout aktuální fotku (vč. sidecarů) do Koše Windows")
                    .clicked()
                {
                    self.delete_current_to_recycle_bin(ctx);
                }
                if ui
                    .button("📁")
                    .on_hover_text("Zobrazit v Průzkumníku Windows")
                    .clicked()
                {
                    let _ = std::process::Command::new("explorer.exe")
                        .arg(format!("/select,{}", cur.display()))
                        .spawn();
                }
            }
        });
    }

    fn render_folders_sidebar(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        dest_dir_shortcut: Option<&Path>,
        extra_roots: &[PathBuf],
    ) {
        // 1) Rychlé kořenové složky z 1. a 4. záložky
        let mut quick_roots: Vec<(PathBuf, String)> = Vec::new();
        let mut seen_q = HashSet::new();
        if let Some(dd) = dest_dir_shortcut {
            if dd.exists() && dd.is_dir() && seen_q.insert(norm_path_key(dd)) {
                let lbl = dd
                    .file_name()
                    .map(|n| format!("🎯 {}", n.to_string_lossy()))
                    .unwrap_or_else(|| format!("🎯 {}", dd.display()));
                quick_roots.push((dd.to_path_buf(), lbl));
            }
        }
        for er in extra_roots {
            if er.exists() && er.is_dir() && seen_q.insert(norm_path_key(er)) {
                let lbl = er
                    .file_name()
                    .map(|n| format!("📥 {}", n.to_string_lossy()))
                    .unwrap_or_else(|| format!("📥 {}", er.display()));
                quick_roots.push((er.clone(), lbl));
            }
        }

        if !quick_roots.is_empty() {
            ui.label(RichText::new("Rychlé přepnutí složky:").small().strong());
            ui.horizontal_wrapped(|ui| {
                for (qp, qlbl) in quick_roots {
                    let is_active_root = self
                        .root_folder
                        .as_ref()
                        .map(|r| norm_path_key(r) == norm_path_key(&qp))
                        .unwrap_or(false);
                    if ui
                        .selectable_label(is_active_root, qlbl)
                        .on_hover_text(qp.to_string_lossy())
                        .clicked()
                    {
                        self.open_folder(&qp, ctx);
                    }
                }
            });
            ui.separator();
        }

        // 2) Klikací drobečková cesta (Breadcrumbs) aktuální složky (vč. korektního kořene disku E:\ na Windows!)
        if let Some(cur_dir) = self.folder.clone() {
            ui.horizontal_wrapped(|ui| {
                let mut acc = PathBuf::new();
                let mut crumbs: Vec<(String, PathBuf)> = Vec::new();
                for comp in cur_dir.components() {
                    match comp {
                        std::path::Component::Prefix(pref) => {
                            let label = pref.as_os_str().to_string_lossy().to_string();
                            acc.push(pref.as_os_str());
                            acc.push(std::path::MAIN_SEPARATOR_STR);
                            crumbs.push((label, acc.clone()));
                        }
                        std::path::Component::RootDir => {
                            if acc.as_os_str().is_empty() {
                                acc.push(std::path::MAIN_SEPARATOR_STR);
                                crumbs.push((std::path::MAIN_SEPARATOR_STR.to_string(), acc.clone()));
                            }
                        }
                        std::path::Component::Normal(seg) => {
                            acc.push(seg);
                            crumbs.push((seg.to_string_lossy().to_string(), acc.clone()));
                        }
                        _ => {}
                    }
                }
                let mut jump_dir: Option<PathBuf> = None;
                for (i, (seg_txt, target_p)) in crumbs.iter().enumerate() {
                    let is_last = i + 1 == crumbs.len();
                    if ui
                        .small_button(if is_last {
                            RichText::new(seg_txt.as_str()).strong()
                        } else {
                            RichText::new(seg_txt.as_str())
                        })
                        .clicked()
                    {
                        jump_dir = Some(target_p.clone());
                    }
                    if !is_last {
                        ui.weak("›");
                    }
                }
                if let Some(jd) = jump_dir {
                    let inside_root = self
                        .root_folder
                        .as_ref()
                        .map(|r| is_path_inside_or_eq(&jd, r))
                        .unwrap_or(false);
                    if inside_root {
                        self.select_subfolder_internal(&jd, None, ctx);
                    } else {
                        self.open_folder(&jd, ctx);
                    }
                }
            });
            ui.separator();
        }

        // 3) Možnosti zobrazení a řazení ve složce
        let mut need_reload = false;
        ui.horizontal(|ui| {
            if ui
                .checkbox(&mut self.include_subfolders, "Včetně podsložek")
                .on_hover_text("Zobrazit všechny fotky i z vnořených podsložek najednou")
                .changed()
            {
                need_reload = true;
            }
            ui.checkbox(&mut self.auto_advance_folder, "Plynule další")
                .on_hover_text("Na konci složky šipkou → automaticky přejde do další složky");
        });

        ui.horizontal(|ui| {
            ui.small("Řazení:");
            let sort_lbl = match self.sort_order {
                ViewerSortOrder::NameAsc => "Název A–Z",
                ViewerSortOrder::NameDesc => "Název Z–A",
                ViewerSortOrder::DateAsc => "Nejstarší",
                ViewerSortOrder::DateDesc => "Nejnovější",
                ViewerSortOrder::SizeDesc => "Největší",
            };
            egui::ComboBox::from_id_salt("viewer_sort_cb")
                .selected_text(sort_lbl)
                .width(130.0)
                .show_ui(ui, |ui| {
                    for (val, txt) in [
                        (ViewerSortOrder::NameAsc, "Název A–Z"),
                        (ViewerSortOrder::NameDesc, "Název Z–A"),
                        (ViewerSortOrder::DateAsc, "Datum (nejstarší)"),
                        (ViewerSortOrder::DateDesc, "Datum (nejnovější)"),
                        (ViewerSortOrder::SizeDesc, "Velikost (největší)"),
                    ] {
                        if ui.selectable_value(&mut self.sort_order, val, txt).changed() {
                            need_reload = true;
                        }
                    }
                });
        });

        if need_reload {
            let cur_file = self.current_path().map(|p| p.to_path_buf());
            self.reload_current_folder_files(cur_file.as_deref(), ctx);
        }

        ui.separator();

        // 4) Vyhledávání a kompletní seznam podsložek s fotkami
        ui.horizontal(|ui| {
            ui.label("🔎");
            ui.add(
                egui::TextEdit::singleline(&mut self.folder_search)
                    .hint_text("Filtrovat složky (např. 2024, Dovolená…)")
                    .desired_width(ui.available_width() - 28.0),
            );
            if !self.folder_search.is_empty() && ui.small_button("✕").clicked() {
                self.folder_search.clear();
            }
        });

        if self.folder_scanning {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.small("Mapuji podsložky s fotkami…");
            });
        }

        let cur_dir_key = self
            .folder
            .as_ref()
            .map(|p| norm_path_key(p))
            .unwrap_or_default();
        let q = self.folder_search.trim().to_lowercase();
        let mut jump_to_subfolder: Option<PathBuf> = None;

        egui::ScrollArea::vertical()
            .id_salt("viewer_folder_tree_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                // Přímé podsložky aktuální složky (pro rychlé proklikávání po úrovních)
                if q.is_empty() && !self.immediate_subdirs.is_empty() {
                    egui::CollapsingHeader::new(
                        RichText::new(format!(
                            "Přímé podsložky ({})",
                            self.immediate_subdirs.len()
                        ))
                        .small()
                        .strong(),
                    )
                    .default_open(self.discovered_folders.len() > 40 || self.discovered_folders.is_empty())
                    .show(ui, |ui| {
                        for (sub_p, sub_name) in &self.immediate_subdirs {
                            if ui
                                .selectable_label(false, format!("📁 {sub_name}"))
                                .clicked()
                            {
                                jump_to_subfolder = Some(sub_p.clone());
                            }
                        }
                    });
                }

                // Všechny nalezené složky s fotkami v celém kořeni (přeskakování mezi roky/měsíci na 1 klik!)
                if !self.discovered_folders.is_empty() {
                    ui.label(
                        RichText::new(format!(
                            "Složky s fotkami ({}) — PgUp / PgDn:",
                            self.discovered_folders.len()
                        ))
                        .small()
                        .strong(),
                    );
                    for fe in &self.discovered_folders {
                        if !q.is_empty() && !fe.rel_display.to_lowercase().contains(&q) {
                            continue;
                        }
                        let is_cur = fe.key == cur_dir_key;
                        let lbl = format!("📂 {}  ({})", fe.rel_display, fe.photo_count);
                        let resp = ui.selectable_label(is_cur, lbl);
                        if resp.clicked() {
                            jump_to_subfolder = Some(fe.path.clone());
                        }
                    }
                } else if !self.folder_scanning && self.folder.is_none() {
                    ui.weak("Otevřete složku tlačítkem nahoře nebo ji sem přetáhněte myší.");
                }
            });

        if let Some(target) = jump_to_subfolder {
            self.select_subfolder_internal(&target, None, ctx);
        }
    }

    fn render_filmstrip(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let total = self.files.len();
        if total == 0 {
            return;
        }

        // Rychlý posuvník (scrubber) přes celou složku
        if total > 1 {
            ui.horizontal(|ui| {
                let fname = self.files[self.index]
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default();
                ui.small(RichText::new(fname).strong());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let mut pos_1based = self.index + 1;
                    if ui
                        .add(
                            egui::Slider::new(&mut pos_1based, 1..=total)
                                .show_value(true)
                                .suffix(format!(" / {total}")),
                        )
                        .changed()
                    {
                        self.jump_to_index(pos_1based - 1, ctx);
                    }
                });
            });
        }

        // Okno miniatur centrované kolem aktuální fotky (funguje bleskově i pro 10 000 fotek ve složce!)
        let half_win = 10usize;
        let start_i = self.index.saturating_sub(half_win);
        let end_i = (start_i + half_win * 2 + 1).min(total);
        let start_i = end_i.saturating_sub(half_win * 2 + 1);

        let mut clicked_idx: Option<usize> = None;

        egui::ScrollArea::horizontal()
            .id_salt("viewer_filmstrip_scroll")
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    if start_i > 0 && ui.button("⏪ -15").clicked() {
                        clicked_idx = Some(self.index.saturating_sub(15));
                    }

                    for idx in start_i..end_i {
                        let p = self.files[idx].clone();
                        let key = norm_path_key(&p);
                        self.request_filmstrip_thumb(&p, ctx);

                        let is_sel = idx == self.index;
                        let box_size = Vec2::new(82.0, 62.0);
                        let (rect, resp) = ui.allocate_exact_size(box_size, Sense::click());
                        let painter = ui.painter_at(rect);

                        painter.rect_filled(
                            rect,
                            Rounding::same(4.0),
                            if is_sel {
                                Color32::from_rgb(30, 58, 138)
                            } else {
                                Color32::from_rgb(24, 27, 34)
                            },
                        );

                        if let Some(th) = self.thumb_cache.iter().find(|t| t.key == key) {
                            let tsize = th.texture.size_vec2();
                            let scale = ((rect.width() - 6.0) / tsize.x)
                                .min((rect.height() - 6.0) / tsize.y)
                                .min(1.0);
                            let drect = Rect::from_center_size(rect.center(), tsize * scale);
                            painter.image(
                                th.texture.id(),
                                drect,
                                Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                                Color32::WHITE,
                            );
                        } else {
                            painter.text(
                                rect.center(),
                                egui::Align2::CENTER_CENTER,
                                format!("{}", idx + 1),
                                egui::FontId::proportional(11.0),
                                Color32::GRAY,
                            );
                        }

                        if is_sel {
                            painter.rect(
                                rect,
                                Rounding::same(4.0),
                                Color32::TRANSPARENT,
                                Stroke::new(2.5_f32, Color32::from_rgb(59, 130, 246)),
                            );
                        } else if resp.hovered() {
                            painter.rect(
                                rect,
                                Rounding::same(4.0),
                                Color32::TRANSPARENT,
                                Stroke::new(1.2_f32, Color32::from_rgb(148, 163, 184)),
                            );
                        }

                        let fname = p
                            .file_name()
                            .map(|n| n.to_string_lossy().to_string())
                            .unwrap_or_default();
                        if resp.on_hover_text(format!("{}. {fname}", idx + 1)).clicked() {
                            clicked_idx = Some(idx);
                        }
                    }

                    if end_i < total && ui.button("+15 ⏩").clicked() {
                        clicked_idx = Some((self.index + 15).min(total - 1));
                    }
                });
            });

        if let Some(ci) = clicked_idx {
            self.jump_to_index(ci, ctx);
        }
    }

    fn render_main_canvas(&mut self, ui: &mut egui::Ui, _ctx: &egui::Context) {
        let avail = ui.available_size_before_wrap();
        let canvas_size = Vec2::new(avail.x.max(100.0), (avail.y - 2.0).max(120.0));
        let (rect, resp) = ui.allocate_exact_size(canvas_size, Sense::click_and_drag());
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 6.0, Color32::from_rgb(18, 20, 24));

        if self.files.is_empty() {
            let hint = if !self.status_msg.is_empty() {
                format!(
                    "{}\n\nKolečko myši = Zoom ke kurzoru  |  ←/→ = Fotky  |  PgUp/PgDn = Další složka  |  Backspace = Složka výš  |  M = Oddělit bokem  |  Del = Koš",
                    self.status_msg
                )
            } else {
                "Přetáhněte sem složku / celý archiv nebo klikněte na „Otevřít složku…“\nKolečko myši = Zoom ke kurzoru  |  ←/→ = Fotky  |  PgUp/PgDn = Další složka  |  M = Oddělit bokem  |  Del = Koš".to_string()
            };
            painter.text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                hint,
                egui::FontId::proportional(14.5),
                Color32::from_rgb(180, 188, 200),
            );
            return;
        }

        let cur_path = self.files[self.index].clone();
        let cur_key = norm_path_key(&cur_path);

        if let Some(entry) = self.cache.iter_mut().find(|c| c.key == cur_key) {
            if entry.applied_rotation != self.rotation_steps {
                let cimg = rgba_to_color_image(&entry.base_rgba, self.rotation_steps);
                entry.texture.set(cimg, TextureOptions::LINEAR);
                entry.applied_rotation = self.rotation_steps;
            }
        }

        if let Some(entry) = self.cache.iter().find(|c| c.key == cur_key) {
            let tex_size = entry.texture.size_vec2();
            let fit_scale = if tex_size.x > 0.0 && tex_size.y > 0.0 {
                ((rect.width() - 16.0) / tex_size.x)
                    .min((rect.height() - 16.0) / tex_size.y)
                    .min(1.0)
                    .max(0.02)
            } else {
                1.0
            };

            let mut eff_scale = if self.fit_mode { fit_scale } else { self.zoom };

            if resp.double_clicked() || resp.middle_clicked() {
                if self.fit_mode {
                    self.fit_mode = false;
                    self.zoom = 1.0;
                    self.pan = Vec2::ZERO;
                    eff_scale = 1.0;
                } else {
                    self.fit_mode = true;
                    self.pan = Vec2::ZERO;
                    eff_scale = fit_scale;
                }
            }

            if resp.hovered() {
                let (scroll_y, pinch) = ui.input(|i| (i.raw_scroll_delta.y, i.zoom_delta()));
                if scroll_y.abs() > 0.1 || (pinch - 1.0).abs() > 0.001 {
                    let factor = (scroll_y * 0.0014).exp() * pinch;
                    let new_scale = (eff_scale * factor).clamp(0.04, 24.0);
                    if let Some(hover_pos) = resp.hover_pos() {
                        let rel = hover_pos - rect.center();
                        self.pan = rel - (rel - self.pan) * (new_scale / eff_scale);
                    }
                    self.fit_mode = false;
                    self.zoom = new_scale;
                    eff_scale = new_scale;
                }
            }

            if resp.dragged() {
                self.pan += resp.drag_delta();
            }

            let draw_size = tex_size * eff_scale;
            let img_rect = Rect::from_center_size(rect.center() + self.pan, draw_size);
            painter.image(
                entry.texture.id(),
                img_rect,
                Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                Color32::WHITE,
            );

            if self.show_exif_hud {
                let fname = entry
                    .path
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default();
                let folder_lbl = entry
                    .path
                    .parent()
                    .and_then(|p| {
                        self.root_folder
                            .as_ref()
                            .and_then(|r| p.strip_prefix(r).ok())
                            .filter(|rel| !rel.as_os_str().is_empty())
                            .map(|rel| rel.to_string_lossy().to_string())
                            .or_else(|| p.file_name().map(|n| n.to_string_lossy().to_string()))
                    })
                    .unwrap_or_default();
                let size_mb = (entry.meta.file_size as f64) / (1024.0 * 1024.0);
                let dt_str = entry
                    .meta
                    .capture_dt
                    .map(|d| d.format("%d.%m.%Y %H:%M:%S").to_string())
                    .unwrap_or_else(|| "Neznámé datum".to_string());
                let cam = entry.meta.camera_label();
                let zoom_pct = (eff_scale * 100.0).round() as i32;

                let mut lines = vec![format!("📂 {folder_lbl}  ›  {fname}")];
                lines.push(format!(
                    "{} × {} px  |  {size_mb:.2} MB  |  Zoom: {zoom_pct}%",
                    entry.orig_dims.0, entry.orig_dims.1
                ));
                lines.push(format!("Datum: {dt_str} ({})", entry.meta.date_source));
                if !cam.is_empty() {
                    lines.push(format!("Fotoaparát: {cam}"));
                }
                if let Some(ref loc) = entry.location_text {
                    lines.push(format!("Místo: {loc}"));
                } else if let Some((lat, lon)) = entry.meta.gps {
                    lines.push(format!("GPS: {lat:.5}, {lon:.5}"));
                }
                if !self.status_msg.is_empty() {
                    lines.push(self.status_msg.clone());
                }

                let hud_text = lines.join("\n");
                let galley = painter.layout_no_wrap(
                    hud_text,
                    egui::FontId::proportional(13.0),
                    Color32::from_rgb(240, 244, 248),
                );
                let pad = Vec2::new(12.0, 8.0);
                let box_size = galley.size() + pad * 2.0;
                let box_min = Pos2::new(rect.left() + 12.0, rect.bottom() - box_size.y - 12.0);
                let box_rect = Rect::from_min_size(box_min, box_size);

                painter.rect(
                    box_rect,
                    6.0,
                    Color32::from_rgba_unmultiplied(12, 14, 18, 210),
                    Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 35)),
                );
                painter.galley(box_min + pad, galley, Color32::WHITE);
            }
        } else if self.failed_keys.contains(&cur_key) {
            painter.text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                format!("Nelze dekódovat náhled souboru:\n{}", cur_path.display()),
                egui::FontId::proportional(15.0),
                Color32::from_rgb(248, 113, 113),
            );
        } else {
            painter.text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                "Načítám fotku…",
                egui::FontId::proportional(15.0),
                Color32::from_rgb(200, 208, 220),
            );
        }
    }
}

fn is_path_inside_or_eq(child: &Path, parent: &Path) -> bool {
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

fn list_immediate_subdirs(dir: &Path) -> Vec<(PathBuf, String)> {
    let mut out = Vec::new();
    if let Ok(rd) = fs::read_dir(dir) {
        for e in rd.flatten() {
            if e.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                let name = e.file_name().to_string_lossy().to_string();
                if !is_ignored_system_dir(&name) {
                    out.push((e.path(), name));
                }
            }
        }
    }
    out.sort_by(|a, b| a.1.to_lowercase().cmp(&b.1.to_lowercase()));
    out
}

fn collect_photos_in_folder(dir: &Path, include_subfolders: bool) -> Vec<PathBuf> {
    if !include_subfolders {
        let mut direct = Vec::new();
        if let Ok(rd) = fs::read_dir(dir) {
            for e in rd.flatten() {
                if e.file_type().map(|t| t.is_file()).unwrap_or(false) {
                    let fname = e.file_name();
                    if is_ignored_system_file(&fname.to_string_lossy()) {
                        continue;
                    }
                    let p = e.path();
                    if is_photo_ext(&ext_lower(&p)) {
                        direct.push(p);
                    }
                }
            }
        }
        return direct;
    }

    let mut nested = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(cur) = stack.pop() {
        if nested.len() >= 30_000 {
            break;
        }
        let Ok(rd) = fs::read_dir(&cur) else {
            continue;
        };
        let mut subdirs = Vec::new();
        for e in rd.flatten() {
            let Ok(ft) = e.file_type() else {
                continue;
            };
            let fname = e.file_name();
            let fname_s = fname.to_string_lossy();
            let p = e.path();
            if ft.is_dir() {
                if !is_ignored_system_dir(&fname_s) {
                    subdirs.push(p);
                }
            } else if ft.is_file() && !is_ignored_system_file(&fname_s) && is_photo_ext(&ext_lower(&p)) {
                nested.push(p);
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
    }
    nested
}

fn sort_photo_paths(paths: &mut [PathBuf], order: ViewerSortOrder) {
    match order {
        ViewerSortOrder::NameAsc => {
            paths.sort_by(|a, b| {
                a.to_string_lossy()
                    .to_lowercase()
                    .cmp(&b.to_string_lossy().to_lowercase())
            });
        }
        ViewerSortOrder::NameDesc => {
            paths.sort_by(|a, b| {
                b.to_string_lossy()
                    .to_lowercase()
                    .cmp(&a.to_string_lossy().to_lowercase())
            });
        }
        ViewerSortOrder::DateAsc | ViewerSortOrder::DateDesc => {
            let mut keyed: Vec<(PathBuf, u64)> = paths
                .iter()
                .map(|p| {
                    let mt = fs::metadata(p)
                        .ok()
                        .and_then(|m| m.modified().ok())
                        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                        .map(|d| d.as_secs())
                        .unwrap_or(0);
                    (p.clone(), mt)
                })
                .collect();
            if order == ViewerSortOrder::DateAsc {
                keyed.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
            } else {
                keyed.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            }
            for (slot, (p, _)) in paths.iter_mut().zip(keyed) {
                *slot = p;
            }
        }
        ViewerSortOrder::SizeDesc => {
            let mut keyed: Vec<(PathBuf, u64)> = paths
                .iter()
                .map(|p| {
                    let sz = fs::metadata(p).map(|m| m.len()).unwrap_or(0);
                    (p.clone(), sz)
                })
                .collect();
            keyed.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            for (slot, (p, _)) in paths.iter_mut().zip(keyed) {
                *slot = p;
            }
        }
    }
}

/// Zmapuje strom všech složek s fotkami pod `root` (až `max_folders` složek) pro bleskové přeskakování mezi alby/měsíci.
pub fn scan_photo_folders_tree(root: &Path, max_folders: usize) -> Vec<FolderEntry> {
    let mut found = Vec::new();
    let mut stack = vec![root.to_path_buf()];

    while let Some(cur) = stack.pop() {
        if found.len() >= max_folders {
            break;
        }
        let Ok(rd) = fs::read_dir(&cur) else {
            continue;
        };
        let mut subdirs = Vec::new();
        let mut photo_cnt = 0usize;

        for e in rd.flatten() {
            let Ok(ft) = e.file_type() else {
                continue;
            };
            let fname = e.file_name();
            let fname_s = fname.to_string_lossy();
            if ft.is_dir() {
                if !is_ignored_system_dir(&fname_s) {
                    subdirs.push(e.path());
                }
            } else if ft.is_file() && !is_ignored_system_file(&fname_s) {
                let p = e.path();
                if is_photo_ext(&ext_lower(&p)) {
                    photo_cnt += 1;
                }
            }
        }

        if photo_cnt > 0 {
            let rel_display = cur
                .strip_prefix(root)
                .ok()
                .filter(|r| !r.as_os_str().is_empty())
                .map(|r| r.to_string_lossy().to_string())
                .unwrap_or_else(|| {
                    root.file_name()
                        .map(|n| format!("{} (kořen)", n.to_string_lossy()))
                        .unwrap_or_else(|| "(kořen)".to_string())
                });
            found.push(FolderEntry {
                key: norm_path_key(&cur),
                path: cur,
                rel_display,
                photo_count: photo_cnt,
            });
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
    }

    found.sort_by(|a, b| {
        let a_is_root = a.path == root;
        let b_is_root = b.path == root;
        b_is_root.cmp(&a_is_root).then_with(|| {
            a.path
                .to_string_lossy()
                .to_lowercase()
                .cmp(&b.path.to_string_lossy().to_lowercase())
        })
    });
    found
}

fn rgba_to_color_image(base: &RgbaImage, rotation_steps: u8) -> ColorImage {
    let rotated;
    let img_ref = match rotation_steps % 4 {
        1 => {
            rotated = image::imageops::rotate90(base);
            &rotated
        }
        2 => {
            rotated = image::imageops::rotate180(base);
            &rotated
        }
        3 => {
            rotated = image::imageops::rotate270(base);
            &rotated
        }
        _ => base,
    };
    ColorImage::from_rgba_unmultiplied(
        [img_ref.width() as usize, img_ref.height() as usize],
        img_ref.as_raw(),
    )
}
