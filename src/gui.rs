//! Kompletní 5-záložkové české GPU GUI FotoTřídiče (eframe / egui OpenGL):
//! 1. Základní nastavení  |  2. Chytré funkce  |  3. Průběh a výsledky  |  4. Promazat duplikáty  |  5. Prohlížeč fotek

use std::collections::{HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Instant;

use chrono::{NaiveDate, NaiveDateTime};
use eframe::egui::{
    self, Color32, ColorImage, FontData, FontDefinitions, FontFamily, RichText, Rounding, Stroke,
    TextureHandle, TextureOptions, Vec2,
};
use egui_extras::{Column, TableBuilder};
use image::RgbaImage;
use serde::{Deserialize, Serialize};

use crate::cleaner::{
    action_delete_duplicate, action_delete_files_bulk, action_delete_original, action_keep_both,
    action_separate_file_aside, action_separate_files_bulk, action_separate_original_aside,
    scan_preclean, BlurryPhotoItem, DuplicatePair, PreCleanScanResult, QUARANTINE_DIRNAME,
};
use crate::duplicates::MatchType;
use crate::geocoder::OfflineLocation;
use crate::metadata::{ext_lower, is_photo_ext};
use crate::smart_features::norm_path_key;
use crate::sorter::{
    build_relative_folder, export_plan_to_csv, format_desired_filename, format_eta_cz,
    parse_user_date, undo_last_run, EtaEstimator, PhotoSorter, PlannedItem, ProgressInfo,
    SortConfig, SortStats,
};
use crate::viewer::PhotoViewerState;
use crate::wic_win32::decode_rgba_for_viewer;

const SETTINGS_FILENAME: &str = "nastaveni.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ActiveTab {
    Basic,
    Smart,
    Results,
    Cleaner,
    Viewer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RunningJob {
    Sorting,
    Undo,
    PreClean,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CleanerSubView {
    Duplicates,
    Blurry,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
struct AppSettings {
    config: SortConfig,
    date_from_text: String,
    date_to_text: String,
    backup_dest_text: String,
    cleaner_dirs: Vec<PathBuf>,
    cleaner_dir_text: String,
    cleaner_aside_dir_text: String,
    cleaner_mode: String,
    cleaner_find_duplicates: bool,
    cleaner_check_visual: bool,
    cleaner_visual_threshold: u32,
    cleaner_find_blurry: bool,
    cleaner_blur_threshold: f64,
    cleaner_use_recycle_bin: bool,
    cleaner_click_discard_mode: String,
    dark_mode: bool,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            config: SortConfig::default(),
            date_from_text: String::new(),
            date_to_text: String::new(),
            backup_dest_text: String::new(),
            cleaner_dirs: Vec::new(),
            cleaner_dir_text: String::new(),
            cleaner_aside_dir_text: String::new(),
            cleaner_mode: "all".to_string(),
            cleaner_find_duplicates: true,
            cleaner_check_visual: true,
            cleaner_visual_threshold: 5,
            cleaner_find_blurry: true,
            cleaner_blur_threshold: 100.0,
            cleaner_use_recycle_bin: true,
            cleaner_click_discard_mode: "aside".to_string(),
            dark_mode: false,
        }
    }
}

enum WorkerEvent {
    Progress(ProgressInfo),
    Log(String),
    SortFinished {
        plan: Vec<PlannedItem>,
        stats: SortStats,
        dry_run: bool,
        elapsed_secs: f64,
        cancelled: bool,
    },
    UndoFinished {
        message: String,
    },
    CleanerProgress {
        current: usize,
        total: usize,
        label: String,
        eta_seconds: Option<f64>,
        speed_items_per_sec: Option<f64>,
    },
    CleanerFinished {
        result: PreCleanScanResult,
        elapsed_secs: f64,
        cancelled: bool,
        auto_separated: bool,
        auto_moved_dups: usize,
        auto_moved_blurry: usize,
    },
}

struct SubfolderPickerModal {
    parent_dir: PathBuf,
    entries: Vec<(PathBuf, String, bool)>,
}

struct ThumbEntry {
    key: String,
    texture: TextureHandle,
    orig_dims: (u32, u32),
}

struct AsyncThumbCache {
    entries: VecDeque<ThumbEntry>,
    pending: HashSet<String>,
    failed: HashSet<String>,
    tx: Sender<(PathBuf, egui::Context)>,
    rx: Receiver<(PathBuf, Option<(RgbaImage, u32, u32)>, bool)>,
}

impl AsyncThumbCache {
    fn new() -> Self {
        let (tx, req_rx) = mpsc::channel::<(PathBuf, egui::Context)>();
        let (res_tx, rx) = mpsc::channel::<(PathBuf, Option<(RgbaImage, u32, u32)>, bool)>();

        thread::spawn(move || {
            let mut local_q: VecDeque<(PathBuf, egui::Context)> = VecDeque::with_capacity(16);
            loop {
                if local_q.is_empty() {
                    match req_rx.recv() {
                        Ok(it) => local_q.push_back(it),
                        Err(_) => break,
                    }
                }
                while let Ok(newer) = req_rx.try_recv() {
                    local_q.push_back(newer);
                }
                while local_q.len() > 8 {
                    if let Some((stale_p, _)) = local_q.pop_front() {
                        let _ = res_tx.send((stale_p, None, true));
                    }
                }
                let Some((path, ctx)) = local_q.pop_back() else {
                    continue;
                };
                let decoded = decode_rgba_for_viewer(&path, Some(720));
                let _ = res_tx.send((path, decoded, false));
                ctx.request_repaint();
            }
        });

        Self {
            entries: VecDeque::with_capacity(16),
            pending: HashSet::new(),
            failed: HashSet::new(),
            tx,
            rx,
        }
    }

    fn poll(&mut self, ctx: &egui::Context) {
        while let Ok((path, res, skipped)) = self.rx.try_recv() {
            let key = norm_path_key(&path);
            self.pending.remove(&key);
            if skipped {
                continue;
            }
            if let Some((rgba, ow, oh)) = res {
                let cimg = ColorImage::from_rgba_unmultiplied(
                    [rgba.width() as usize, rgba.height() as usize],
                    rgba.as_raw(),
                );
                let tex = ctx.load_texture(format!("thumb:{key}"), cimg, TextureOptions::LINEAR);
                self.entries.retain(|e| e.key != key);
                if self.entries.len() >= 16 {
                    self.entries.pop_front();
                }
                self.entries.push_back(ThumbEntry {
                    key,
                    texture: tex,
                    orig_dims: (ow, oh),
                });
            } else {
                self.failed.insert(key);
            }
        }
    }

    fn get_or_request(
        &mut self,
        path: &Path,
        ctx: &egui::Context,
    ) -> Option<(&TextureHandle, (u32, u32))> {
        let ext = ext_lower(path);
        if !is_photo_ext(&ext) {
            return None;
        }
        let key = norm_path_key(path);
        if !self.pending.contains(&key)
            && !self.failed.contains(&key)
            && !self.entries.iter().any(|e| e.key == key)
        {
            self.pending.insert(key.clone());
            let _ = self.tx.send((path.to_path_buf(), ctx.clone()));
        }
        self.entries
            .iter()
            .find(|e| e.key == key)
            .map(|e| (&e.texture, e.orig_dims))
    }

    fn is_failed(&self, path: &Path) -> bool {
        self.failed.contains(&norm_path_key(path))
    }
}

pub struct FotoTridicApp {
    tab: ActiveTab,
    settings: AppSettings,
    dest_dir_text: String,

    // Stav běhu na pozadí
    is_running: bool,
    running_job: Option<RunningJob>,
    cancel_flag: Arc<AtomicBool>,
    worker_tx: Sender<WorkerEvent>,
    worker_rx: Receiver<WorkerEvent>,

    // Živý ukazatel průběhu
    progress_fraction: f32,
    progress_headline: String,
    progress_detail: String,
    progress_eta_speed: String,

    // Výsledky třídění (záložka 3)
    plan: Vec<PlannedItem>,
    stats: SortStats,
    results_filter: String,
    results_search: String,
    filtered_indices: Vec<usize>,
    filter_dirty: bool,
    selected_plan_idx: Option<usize>,
    logs: Vec<String>,
    show_logs: bool,

    // Předčištění: duplikáty a rozmazané fotky (záložka 4)
    cleaner_subview: CleanerSubView,
    cleaner_pairs: Vec<DuplicatePair>,
    cleaner_idx: usize,
    cleaner_scored_photos: Vec<BlurryPhotoItem>,
    cleaner_blur_idx: usize,
    cleaner_total_scanned: usize,
    cleaner_finished_once: bool,
    cleaner_last_cancelled: bool,
    cleaner_status: String,
    confirm_perm_delete_action: Option<&'static str>,

    // GPU Prohlížeč fotek (záložka 5)
    viewer: PhotoViewerState,

    // Modální dialog pro hromadný výběr podsložek + cache náhledů
    subfolder_modal: Option<SubfolderPickerModal>,
    thumbs: AsyncThumbCache,
    status_banner: Option<(String, bool)>,
}

impl FotoTridicApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        configure_czech_fonts(&cc.egui_ctx);
        thread::spawn(|| {
            let _ = crate::geocoder::OfflineGeocoder::new().lookup(Some((50.0875, 14.4213)));
        });

        let settings = load_settings_from_disk();
        apply_visual_theme(&cc.egui_ctx, settings.dark_mode);

        let dest_dir_text = settings.config.dest_dir.to_string_lossy().to_string();
        let (worker_tx, worker_rx) = mpsc::channel();

        Self {
            tab: ActiveTab::Basic,
            settings,
            dest_dir_text,
            is_running: false,
            running_job: None,
            cancel_flag: Arc::new(AtomicBool::new(false)),
            worker_tx,
            worker_rx,
            progress_fraction: 0.0,
            progress_headline: "Připraveno".to_string(),
            progress_detail: "Vyberte zdrojové složky a cílovou složku.".to_string(),
            progress_eta_speed: String::new(),
            plan: Vec::new(),
            stats: SortStats::default(),
            results_filter: "all".to_string(),
            results_search: String::new(),
            filtered_indices: Vec::new(),
            filter_dirty: true,
            selected_plan_idx: None,
            logs: Vec::new(),
            show_logs: false,
            cleaner_subview: CleanerSubView::Duplicates,
            cleaner_pairs: Vec::new(),
            cleaner_idx: 0,
            cleaner_scored_photos: Vec::new(),
            cleaner_blur_idx: 0,
            cleaner_total_scanned: 0,
            cleaner_finished_once: false,
            cleaner_last_cancelled: false,
            cleaner_status: String::new(),
            confirm_perm_delete_action: None,
            viewer: PhotoViewerState::new(),
            subfolder_modal: None,
            thumbs: AsyncThumbCache::new(),
            status_banner: None,
        }
    }

    fn settings_file_path() -> PathBuf {
        std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.join(SETTINGS_FILENAME)))
            .unwrap_or_else(|| PathBuf::from(SETTINGS_FILENAME))
    }

    fn sync_text_fields_into_config(&mut self) -> Result<(), String> {
        self.settings.config.dest_dir = PathBuf::from(self.dest_dir_text.trim());
        let btxt = self.settings.backup_dest_text.trim();
        self.settings.config.backup_dest_dir = if btxt.is_empty() {
            None
        } else {
            Some(PathBuf::from(btxt))
        };
        self.settings.config.date_from = parse_user_date(&self.settings.date_from_text)?;
        self.settings.config.date_to = parse_user_date(&self.settings.date_to_text)?;
        if let (Some(df), Some(dt)) = (self.settings.config.date_from, self.settings.config.date_to)
        {
            if df > dt {
                return Err("Datum „Od“ nesmí být novější než datum „Do“.".to_string());
            }
        }
        Ok(())
    }

    pub fn save_settings(&mut self) {
        let _ = self.sync_text_fields_into_config();
        if let Ok(json) = serde_json::to_string_pretty(&self.settings) {
            let _ = fs::write(Self::settings_file_path(), json);
        }
    }

    fn add_source_folder(&mut self, dir: PathBuf) {
        if !dir.exists() || !dir.is_dir() {
            return;
        }
        let key = norm_path_key(&dir);
        if !self
            .settings
            .config
            .source_dirs
            .iter()
            .any(|p| norm_path_key(p) == key)
        {
            self.settings.config.source_dirs.push(dir);
        }
    }

    fn add_cleaner_folder(&mut self, dir: PathBuf) {
        if !dir.exists() || !dir.is_dir() {
            return;
        }
        let key = norm_path_key(&dir);
        if !self
            .settings
            .cleaner_dirs
            .iter()
            .any(|p| norm_path_key(p) == key)
        {
            self.settings.cleaner_dirs.push(dir);
        }
    }

    fn active_blurry_count(&self) -> usize {
        let th = self.settings.cleaner_blur_threshold;
        self.cleaner_scored_photos
            .iter()
            .take_while(|p| p.is_corrupt || p.sharpness < th)
            .count()
    }

    fn open_subfolder_picker(&mut self) {
        let Some(parent) = rfd::FileDialog::new()
            .set_title("Vyberte nadřazenou složku, jejíž podsložky chcete vybrat")
            .pick_folder()
        else {
            return;
        };
        let mut entries = Vec::new();
        if let Ok(rd) = fs::read_dir(&parent) {
            for e in rd.flatten() {
                if e.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                    let p = e.path();
                    let name = e.file_name().to_string_lossy().to_string();
                    entries.push((p, name, true));
                }
            }
        }
        entries.sort_by(|a, b| a.1.to_lowercase().cmp(&b.1.to_lowercase()));
        if entries.is_empty() {
            self.add_source_folder(parent);
            self.status_banner = Some((
                "Vybraná složka nemá žádné podsložky — byla přidána přímo.".to_string(),
                false,
            ));
        } else {
            self.subfolder_modal = Some(SubfolderPickerModal {
                parent_dir: parent,
                entries,
            });
        }
    }

    fn start_sorting(&mut self, dry_run: bool, ctx: &egui::Context) {
        if self.is_running {
            return;
        }
        if let Err(msg) = self.sync_text_fields_into_config() {
            self.status_banner = Some((msg, true));
            return;
        }
        let sources = self.settings.config.normalized_sources();
        if sources.is_empty() {
            self.status_banner = Some(("Vyberte alespoň jednu zdrojovou složku.".to_string(), true));
            return;
        }
        if self.settings.config.dest_dir.as_os_str().is_empty() {
            self.status_banner = Some(("Vyberte cílovou složku pro vytříděné fotky.".to_string(), true));
            return;
        }
        self.save_settings();

        let mut cfg = self.settings.config.clone();
        cfg.dry_run = dry_run;

        self.is_running = true;
        self.running_job = Some(RunningJob::Sorting);
        self.status_banner = None;
        self.logs.clear();
        self.progress_fraction = 0.0;
        self.progress_headline = if dry_run {
            "Připravuji náhled nanečisto…".to_string()
        } else {
            "Spouštím třídění…".to_string()
        };
        self.progress_detail.clear();
        self.progress_eta_speed.clear();
        self.tab = ActiveTab::Results;

        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel_flag = cancel.clone();
        let tx = self.worker_tx.clone();
        let ctx_clone = ctx.clone();

        thread::spawn(move || {
            let t0 = Instant::now();
            let mut sorter = PhotoSorter::new(cfg);
            sorter.cancel_requested = cancel.clone();

            let tx_p = tx.clone();
            let ctx_p = ctx_clone.clone();
            let progress_cb = move |info: ProgressInfo| {
                let _ = tx_p.send(WorkerEvent::Progress(info));
                ctx_p.request_repaint();
            };

            let tx_l = tx.clone();
            let ctx_l = ctx_clone.clone();
            let log_cb = move |msg: String| {
                let _ = tx_l.send(WorkerEvent::Log(msg));
                ctx_l.request_repaint();
            };

            let (mut plan, mut stats) = sorter.build_plan(Some(&progress_cb), Some(&log_cb));
            if !dry_run && !cancel.load(Ordering::Relaxed) {
                sorter.execute_plan(&mut plan, &mut stats, Some(&progress_cb), Some(&log_cb));
            }

            let elapsed = t0.elapsed().as_secs_f64();
            let cancelled = cancel.load(Ordering::Relaxed);
            let _ = tx.send(WorkerEvent::SortFinished {
                plan,
                stats,
                dry_run,
                elapsed_secs: elapsed,
                cancelled,
            });
            ctx_clone.request_repaint();
        });
    }

    fn start_undo(&mut self, ctx: &egui::Context) {
        if self.is_running {
            return;
        }
        let _ = self.sync_text_fields_into_config();
        let dest = self.settings.config.dest_dir.clone();
        if dest.as_os_str().is_empty() || !dest.exists() {
            self.status_banner = Some(("Cílová složka neexistuje.".to_string(), true));
            return;
        }

        self.is_running = true;
        self.running_job = Some(RunningJob::Undo);
        self.progress_fraction = 0.5;
        self.progress_headline = "Vracím poslední akci…".to_string();
        self.progress_detail = dest.to_string_lossy().to_string();
        self.progress_eta_speed.clear();

        let tx = self.worker_tx.clone();
        let ctx_clone = ctx.clone();

        thread::spawn(move || {
            let tx_l = tx.clone();
            let log_cb = move |msg: String| {
                let _ = tx_l.send(WorkerEvent::Log(msg));
            };
            let (_, _, message) = undo_last_run(&dest, Some(&log_cb));
            let _ = tx.send(WorkerEvent::UndoFinished { message });
            ctx_clone.request_repaint();
        });
    }

    fn start_cleaner_scan(&mut self, auto_separate: bool, ctx: &egui::Context) {
        if self.is_running {
            return;
        }
        if self.settings.cleaner_dirs.is_empty() {
            if !self.settings.cleaner_dir_text.trim().is_empty() {
                let p = PathBuf::from(self.settings.cleaner_dir_text.trim());
                if p.exists() {
                    self.add_cleaner_folder(p);
                }
            } else if !self.settings.config.source_dirs.is_empty() {
                let srcs = self.settings.config.source_dirs.clone();
                for s in srcs {
                    self.add_cleaner_folder(s);
                }
            } else if !self.dest_dir_text.trim().is_empty() {
                let p = PathBuf::from(self.dest_dir_text.trim());
                if p.exists() {
                    self.add_cleaner_folder(p);
                }
            }
        }

        let roots: Vec<PathBuf> = self
            .settings
            .cleaner_dirs
            .iter()
            .filter(|p| p.exists() && p.is_dir())
            .cloned()
            .collect();
        if roots.is_empty() {
            self.cleaner_status =
                "Přidejte alespoň jednu složku ke kontrole (nebo klikněte na „Načíst zdrojové z 1. záložky“)."
                    .to_string();
            return;
        }
        if !self.settings.cleaner_find_duplicates && !self.settings.cleaner_find_blurry {
            self.cleaner_status =
                "Zaškrtněte alespoň jednu volbu: Duplikáty nebo Rozmazané a vadné."
                    .to_string();
            return;
        }
        self.save_settings();

        self.is_running = true;
        self.running_job = Some(RunningJob::PreClean);
        self.cleaner_finished_once = false;
        self.cleaner_last_cancelled = false;
        self.confirm_perm_delete_action = None;
        self.cleaner_pairs.clear();
        self.cleaner_idx = 0;
        self.cleaner_scored_photos.clear();
        self.cleaner_blur_idx = 0;
        self.cleaner_total_scanned = 0;
        self.cleaner_status = format!("Spuštěno prohledávání {} složek…", roots.len());
        self.progress_fraction = 0.02;
        self.progress_headline = "Prohledávání podsložek…".to_string();
        self.progress_detail.clear();
        self.progress_eta_speed.clear();

        let mode = self.settings.cleaner_mode.clone();
        let dup_folder = self.settings.config.duplicates_folder_name.clone();
        let find_dups = self.settings.cleaner_find_duplicates;
        let check_vis = self.settings.cleaner_check_visual;
        let vis_th = self.settings.cleaner_visual_threshold;
        let find_blur = self.settings.cleaner_find_blurry;
        let blur_th = self.settings.cleaner_blur_threshold;
        let inc_vid = self.settings.config.include_videos;
        let multi_roots = roots.len() > 1;
        let aside_opt = if self.settings.cleaner_aside_dir_text.trim().is_empty() {
            None
        } else {
            Some(PathBuf::from(self.settings.cleaner_aside_dir_text.trim()))
        };

        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel_flag = cancel.clone();
        let tx = self.worker_tx.clone();
        let ctx_clone = ctx.clone();

        thread::spawn(move || {
            let t0 = Instant::now();
            let tx_p = tx.clone();
            let ctx_p = ctx_clone.clone();
            let eta_state = Mutex::new((EtaEstimator::new(0), 0usize));

            let prog_cb = move |cur: usize, tot: usize, lbl: &str| {
                let (eta_seconds, speed_items_per_sec) = if tot > 0 {
                    if let Ok(mut guard) = eta_state.lock() {
                        if guard.1 != tot {
                            guard.0.reset(tot);
                            guard.1 = tot;
                        }
                        guard.0.update(cur)
                    } else {
                        (None, None)
                    }
                } else {
                    (None, None)
                };
                let _ = tx_p.send(WorkerEvent::CleanerProgress {
                    current: cur,
                    total: tot,
                    label: lbl.to_string(),
                    eta_seconds,
                    speed_items_per_sec,
                });
                ctx_p.request_repaint();
            };

            let mut result = scan_preclean(
                &roots,
                &mode,
                &dup_folder,
                find_dups,
                check_vis,
                vis_th,
                find_blur,
                inc_vid,
                aside_opt.as_deref(),
                Some(&cancel),
                Some(&prog_cb),
            );

            let mut auto_moved_dups = 0usize;
            let mut auto_moved_blurry = 0usize;
            let cancelled = cancel.load(Ordering::Relaxed);

            if auto_separate && !cancelled {
                let dup_items: Vec<(PathBuf, Option<PathBuf>)> = result
                    .duplicate_pairs
                    .drain(..)
                    .map(|p| (p.duplicate_path, p.dup_root))
                    .collect();
                if !dup_items.is_empty() {
                    let _ = tx.send(WorkerEvent::CleanerProgress {
                        current: 0,
                        total: dup_items.len(),
                        label: format!("Odděluji {} duplikátů bokem do _Vyřazené…", dup_items.len()),
                        eta_seconds: None,
                        speed_items_per_sec: None,
                    });
                    ctx_clone.request_repaint();
                    let (moved, _, _) = action_separate_files_bulk(
                        &dup_items,
                        aside_opt.as_deref(),
                        "Duplikáty",
                        multi_roots,
                    );
                    auto_moved_dups = moved;
                }

                // Odebrat soubory, které už byly přesunuty jako duplikáty, a oddělit rozmazané / poškozené
                let mut kept_scored = Vec::with_capacity(result.scored_photos.len());
                for it in result.scored_photos {
                    if !it.path.exists() {
                        continue;
                    }
                    if it.is_corrupt || it.sharpness < blur_th {
                        let cat = if it.is_corrupt {
                            "Poškozené"
                        } else {
                            "Rozmazané"
                        };
                        if action_separate_file_aside(
                            &it.path,
                            Some(&it.root_dir),
                            aside_opt.as_deref(),
                            cat,
                            multi_roots,
                        )
                        .is_ok()
                        {
                            auto_moved_blurry += 1;
                            continue;
                        }
                    }
                    kept_scored.push(it);
                }
                result.scored_photos = kept_scored;
            }

            let elapsed = t0.elapsed().as_secs_f64();
            let _ = tx.send(WorkerEvent::CleanerFinished {
                result,
                elapsed_secs: elapsed,
                cancelled,
                auto_separated: auto_separate,
                auto_moved_dups,
                auto_moved_blurry,
            });
            ctx_clone.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(
                egui::UserAttentionType::Informational,
            ));
            ctx_clone.request_repaint();
        });
    }

    fn poll_worker_events(&mut self) {
        while let Ok(ev) = self.worker_rx.try_recv() {
            match ev {
                WorkerEvent::Progress(info) => {
                    self.progress_fraction = if info.total > 0 {
                        (info.current as f32 / info.total as f32).clamp(0.0, 1.0)
                    } else {
                        0.15
                    };
                    self.progress_headline = if info.total > 0 {
                        format!("{} ({} / {})", info.status_label, info.current, info.total)
                    } else {
                        info.status_label
                    };
                    self.progress_detail = if info.target_rel.is_empty() {
                        info.filename
                    } else {
                        format!("{}  →  {}", info.filename, info.target_rel)
                    };

                    let mut parts = Vec::new();
                    let eta_txt = format_eta_cz(info.eta_seconds);
                    if !eta_txt.is_empty() {
                        parts.push(eta_txt);
                    }
                    if let Some(spd) = info.speed_items_per_sec {
                        if spd >= 0.1 {
                            parts.push(format!("{spd:.0} soub./s"));
                        }
                    }
                    self.progress_eta_speed = parts.join("  •  ");
                }
                WorkerEvent::Log(msg) => {
                    self.logs.push(msg);
                    if self.logs.len() > 500 {
                        self.logs.drain(0..100);
                    }
                }
                WorkerEvent::SortFinished {
                    plan,
                    stats,
                    dry_run,
                    elapsed_secs,
                    cancelled,
                } => {
                    self.is_running = false;
                    self.running_job = None;
                    self.progress_fraction = if cancelled { 0.0 } else { 1.0 };
                    self.progress_eta_speed = format!("hotovo za {elapsed_secs:.2} s");
                    if cancelled {
                        self.progress_headline = "Operace byla zrušena uživatelem.".to_string();
                        self.status_banner =
                            Some(("Operace byla zastavena.".to_string(), true));
                    } else if dry_run {
                        self.progress_headline = format!(
                            "Náhled nanečisto hotov ({} položek za {elapsed_secs:.2} s)",
                            plan.len()
                        );
                        self.status_banner = Some((
                            format!(
                                "Náhled připraven: {} originálů, {} duplikátů, {} již v cíli ({elapsed_secs:.2} s). Nic nebylo zkopírováno.",
                                stats.originals_count,
                                stats.duplicates_exact + stats.duplicates_visual,
                                stats.already_in_dest_count
                            ),
                            false,
                        ));
                    } else {
                        self.progress_headline = format!(
                            "Třídění dokončeno: {} souborů zpracováno za {elapsed_secs:.2} s",
                            stats.processed_ok
                        );
                        self.status_banner = Some((
                            format!(
                                "Hotovo za {elapsed_secs:.2} s! Zpracováno {} souborů, přeskočeno {} již v cíli, chyby: {}.",
                                stats.processed_ok, stats.already_in_dest_count, stats.errors_count
                            ),
                            stats.errors_count > 0,
                        ));
                    }
                    self.plan = plan;
                    self.stats = stats;
                    self.filter_dirty = true;
                    self.selected_plan_idx = if self.plan.is_empty() { None } else { Some(0) };
                }
                WorkerEvent::UndoFinished { message } => {
                    self.is_running = false;
                    self.running_job = None;
                    self.progress_fraction = 1.0;
                    self.progress_headline = message.clone();
                    self.progress_detail.clear();
                    self.progress_eta_speed.clear();
                    self.status_banner = Some((message, false));
                }
                WorkerEvent::CleanerProgress {
                    current,
                    total,
                    label,
                    eta_seconds,
                    speed_items_per_sec,
                } => {
                    self.progress_fraction = if total > 0 {
                        // Max 99 % během čtení, aby 100 % naskočilo až ve chvíli, kdy je VŠE skutečně hotové!
                        ((current as f32 / total as f32) * 0.99).clamp(0.01, 0.99)
                    } else {
                        0.05
                    };
                    self.progress_headline = if total > 0 {
                        format!("Analýza duplikátů a ostrosti ({current} / {total})")
                    } else {
                        label.clone()
                    };
                    self.progress_detail = if total > 0 { label } else { String::new() };

                    let mut parts = Vec::new();
                    let eta_txt = format_eta_cz(eta_seconds);
                    if !eta_txt.is_empty() {
                        parts.push(eta_txt);
                    }
                    if let Some(spd) = speed_items_per_sec {
                        if spd >= 0.1 {
                            parts.push(format!("{spd:.0} soub./s"));
                        }
                    }
                    self.progress_eta_speed = parts.join("  •  ");
                }
                WorkerEvent::CleanerFinished {
                    result,
                    elapsed_secs,
                    cancelled,
                    auto_separated,
                    auto_moved_dups,
                    auto_moved_blurry,
                } => {
                    self.is_running = false;
                    self.running_job = None;
                    self.cleaner_finished_once = !cancelled;
                    self.cleaner_last_cancelled = cancelled;
                    self.progress_fraction = if cancelled { 0.0 } else { 1.0 };
                    self.progress_eta_speed = format!("hotovo za {elapsed_secs:.1} s");
                    self.cleaner_total_scanned = result.total_scanned;
                    self.cleaner_pairs = result.duplicate_pairs;
                    self.cleaner_idx = 0;
                    self.cleaner_scored_photos = result.scored_photos;
                    self.cleaner_blur_idx = 0;

                    if cancelled {
                        self.cleaner_status = "Předčištění bylo zastaveno uživatelem.".to_string();
                        self.progress_headline = self.cleaner_status.clone();
                        self.progress_detail.clear();
                    } else if auto_separated {
                        self.cleaner_status = format!(
                            "DOKONČENO za {elapsed_secs:.1} s (prohledáno {} souborů) — rovnou odděleno bokem do _Vyřazené: {auto_moved_dups} duplikátů a {auto_moved_blurry} rozmazaných/vadných fotek!",
                            self.cleaner_total_scanned
                        );
                        self.progress_headline = self.cleaner_status.clone();
                        self.progress_detail.clear();
                        self.status_banner = Some((self.cleaner_status.clone(), false));
                    } else {
                        let dup_cnt = self.cleaner_pairs.len();
                        let blur_cnt = self.active_blurry_count();
                        if dup_cnt == 0 && blur_cnt > 0 {
                            self.cleaner_subview = CleanerSubView::Blurry;
                        } else if dup_cnt > 0 && !self.settings.cleaner_find_blurry {
                            self.cleaner_subview = CleanerSubView::Duplicates;
                        }
                        self.cleaner_status = format!(
                            "DOKONČENO za {elapsed_secs:.1} s (prohledáno {} souborů) — nalezeno {dup_cnt} duplikátů a {blur_cnt} rozmazaných/vadných fotek ke kontrole.",
                            self.cleaner_total_scanned
                        );
                        self.progress_headline = self.cleaner_status.clone();
                        self.progress_detail.clear();
                        self.status_banner = Some((self.cleaner_status.clone(), false));
                    }
                }
            }
        }
    }

    fn rebuild_filtered_results(&mut self) {
        if !self.filter_dirty {
            return;
        }
        let q = self.results_search.trim().to_lowercase();
        let flt = self.results_filter.as_str();

        self.filtered_indices = self
            .plan
            .iter()
            .enumerate()
            .filter(|(_, it)| {
                let ok_flt = match flt {
                    "originals" => it.status == "planned" || (it.status == "done" && !it.is_duplicate && !it.is_other_file),
                    "duplicates" => it.is_duplicate && it.status != "already_in_dest",
                    "already" => it.status == "already_in_dest",
                    "other" => it.is_other_file,
                    "special" => {
                        it.special_tag.is_some()
                            || it.status == "corrupt"
                            || it.status == "error"
                            || it.status == "filtered"
                    }
                    _ => true,
                };
                if !ok_flt {
                    return false;
                }
                if q.is_empty() {
                    return true;
                }
                let src_s = it.source_path.to_string_lossy().to_lowercase();
                let dst_s = it
                    .target_path
                    .as_ref()
                    .map(|p| p.to_string_lossy().to_lowercase())
                    .unwrap_or_default();
                let loc_s = it.location_label.to_lowercase();
                let alb_s = it
                    .album_name
                    .as_deref()
                    .unwrap_or("")
                    .to_lowercase();
                let tag_s = it
                    .special_tag
                    .as_deref()
                    .unwrap_or("")
                    .to_lowercase();
                src_s.contains(&q)
                    || dst_s.contains(&q)
                    || loc_s.contains(&q)
                    || alb_s.contains(&q)
                    || tag_s.contains(&q)
            })
            .map(|(i, _)| i)
            .collect();

        self.filter_dirty = false;
    }

    fn handle_drag_and_drop(&mut self, ctx: &egui::Context) {
        let dropped = ctx.input(|i| i.raw.dropped_files.clone());
        if dropped.is_empty() {
            return;
        }
        for df in dropped {
            let Some(path) = df.path else {
                continue;
            };
            if self.tab == ActiveTab::Viewer {
                if path.is_dir() {
                    self.viewer.open_folder(&path, ctx);
                } else if path.is_file() {
                    self.viewer.open_file(&path, ctx);
                }
            } else if self.tab == ActiveTab::Cleaner && path.is_dir() {
                self.add_cleaner_folder(path);
            } else if path.is_dir() {
                self.add_source_folder(path);
            } else if path.is_file() && is_photo_ext(&ext_lower(&path)) {
                self.tab = ActiveTab::Viewer;
                self.viewer.open_file(&path, ctx);
            }
        }
    }

    fn show_top_bar(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.horizontal(|ui| {
            ui.heading(RichText::new("📷 FotoTřídič 2.0").strong());
            ui.add_space(12.0);

            ui.selectable_value(&mut self.tab, ActiveTab::Basic, "1. Základní nastavení");
            ui.selectable_value(&mut self.tab, ActiveTab::Smart, "2. Chytré funkce");
            let res_lbl = if self.plan.is_empty() {
                "3. Průběh a výsledky".to_string()
            } else {
                format!("3. Průběh a výsledky ({})", self.plan.len())
            };
            ui.selectable_value(&mut self.tab, ActiveTab::Results, res_lbl);
            let blur_cnt = self.active_blurry_count();
            let cln_total = self.cleaner_pairs.len() + blur_cnt;
            let cln_lbl = if cln_total == 0 {
                "4. Předčištění (Duplikáty & Rozmazané)".to_string()
            } else {
                format!("4. Předčištění ({cln_total})")
            };
            ui.selectable_value(&mut self.tab, ActiveTab::Cleaner, cln_lbl);
            ui.selectable_value(&mut self.tab, ActiveTab::Viewer, "5. Prohlížeč fotek");

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let theme_lbl = if self.settings.dark_mode {
                    "☀ Světlý"
                } else {
                    "🌙 Tmavý"
                };
                if ui.button(theme_lbl).clicked() {
                    self.settings.dark_mode = !self.settings.dark_mode;
                    apply_visual_theme(ctx, self.settings.dark_mode);
                    self.save_settings();
                }
            });
        });

        if let Some((msg, is_err)) = self.status_banner.clone() {
            ui.add_space(4.0);
            let bg = if is_err {
                Color32::from_rgba_unmultiplied(185, 28, 28, 35)
            } else {
                Color32::from_rgba_unmultiplied(21, 128, 61, 35)
            };
            let fg = if is_err {
                Color32::from_rgb(220, 38, 38)
            } else if self.settings.dark_mode {
                Color32::from_rgb(74, 222, 128)
            } else {
                Color32::from_rgb(21, 128, 61)
            };
            egui::Frame::none()
                .fill(bg)
                .rounding(Rounding::same(5.0))
                .inner_margin(egui::Margin::symmetric(10.0, 5.0))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(msg).color(fg).strong());
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("✕").clicked() {
                                self.status_banner = None;
                            }
                        });
                    });
                });
        }
    }

    fn show_bottom_bar(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.horizontal(|ui| {
            let can_run = !self.is_running;
            if ui
                .add_enabled(
                    can_run,
                    egui::Button::new(RichText::new("🔍 Náhled nanečisto").strong())
                        .min_size(Vec2::new(145.0, 32.0)),
                )
                .on_hover_text("Analyzuje fotky a ukáže přesný plán cílových cest bez kopírování")
                .clicked()
            {
                self.start_sorting(true, ctx);
            }

            let go_btn = egui::Button::new(
                RichText::new("▶ Spustit třídění")
                    .color(Color32::WHITE)
                    .strong(),
            )
            .fill(Color32::from_rgb(29, 78, 216))
            .min_size(Vec2::new(155.0, 32.0));
            if ui.add_enabled(can_run, go_btn).clicked() {
                self.start_sorting(false, ctx);
            }

            if ui
                .add_enabled(
                    self.is_running,
                    egui::Button::new(RichText::new("⏹ Zrušit").color(Color32::from_rgb(185, 28, 28)))
                        .min_size(Vec2::new(90.0, 32.0)),
                )
                .clicked()
            {
                self.cancel_flag.store(true, Ordering::Relaxed);
            }

            if ui
                .add_enabled(
                    can_run,
                    egui::Button::new("↩ Vrátit poslední akci").min_size(Vec2::new(145.0, 32.0)),
                )
                .on_hover_text("Vrátí poslední spuštěné kopírování nebo přesun podle žurnálu v cílové složce")
                .clicked()
            {
                self.start_undo(ctx);
            }

            ui.separator();

            ui.vertical(|ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(&self.progress_headline).strong());
                    if !self.progress_eta_speed.is_empty() {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.label(
                                RichText::new(&self.progress_eta_speed)
                                    .color(Color32::from_rgb(37, 99, 235))
                                    .strong(),
                            );
                        });
                    }
                });

                let pct = (self.progress_fraction * 100.0).round();
                let bar_txt = if self.is_running || self.progress_fraction > 0.0 {
                    format!("{pct:.0} %  {}", self.progress_detail)
                } else {
                    self.progress_detail.clone()
                };
                ui.add(
                    egui::ProgressBar::new(self.progress_fraction)
                        .text(bar_txt)
                        .animate(self.is_running),
                );
            });
        });
    }

    fn show_tab_basic(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                // 1) Zdrojové a cílové složky
                ui.columns(2, |cols| {
                    egui::Frame::group(cols[0].style()).show(&mut cols[0], |ui| {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("📥 Zdrojové složky (lze přetáhnout i myší)").strong());
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if !self.settings.config.source_dirs.is_empty()
                                    && ui.small_button("Vyčistit vše").clicked()
                                {
                                    self.settings.config.source_dirs.clear();
                                }
                            });
                        });

                        ui.horizontal_wrapped(|ui| {
                            if ui.button("➕ Přidat složku…").clicked() {
                                if let Some(d) = rfd::FileDialog::new()
                                    .set_title("Vyberte zdrojovou složku s fotkami")
                                    .pick_folder()
                                {
                                    self.add_source_folder(d);
                                }
                            }
                            if ui
                                .button("📚 Více složek…")
                                .on_hover_text("Vyberte více složek najednou (Ctrl / Shift v dialogu)")
                                .clicked()
                            {
                                if let Some(dirs) = rfd::FileDialog::new()
                                    .set_title("Vyberte více zdrojových složek")
                                    .pick_folders()
                                {
                                    for d in dirs {
                                        self.add_source_folder(d);
                                    }
                                }
                            }
                            if ui
                                .button("🗂 Podsložky najednou…")
                                .on_hover_text("Otevře přehledný zaškrtávací seznam podsložek vybraného disku nebo složky")
                                .clicked()
                            {
                                self.open_subfolder_picker();
                            }
                        });

                        ui.add_space(4.0);
                        egui::ScrollArea::vertical()
                            .id_salt("sources_scroll")
                            .max_height(105.0)
                            .show(ui, |ui| {
                                if self.settings.config.source_dirs.is_empty() {
                                    ui.label(
                                        RichText::new("Zatím není vybrána žádná zdrojová složka.")
                                            .italics()
                                            .weak(),
                                    );
                                } else {
                                    let mut remove_idx = None;
                                    for (i, p) in
                                        self.settings.config.source_dirs.iter().enumerate()
                                    {
                                        ui.horizontal(|ui| {
                                            if ui.small_button("✕").clicked() {
                                                remove_idx = Some(i);
                                            }
                                            ui.label(p.to_string_lossy());
                                        });
                                    }
                                    if let Some(idx) = remove_idx {
                                        self.settings.config.source_dirs.remove(idx);
                                    }
                                }
                            });

                        if !self.settings.config.source_dirs.is_empty() {
                            ui.add_space(4.0);
                            if ui
                                .button(
                                    RichText::new(
                                        "🧹 Nejprve předčistit vybrané složky (duplikáty a rozmazané) →",
                                    )
                                    .color(Color32::from_rgb(180, 83, 9))
                                    .strong(),
                                )
                                .on_hover_text(
                                    "Přepne do 4. záložky s těmito složkami, kde je můžete prohledat nebo rovnou automaticky oddělit bokem do _Vyřazené",
                                )
                                .clicked()
                            {
                                self.settings.cleaner_dirs =
                                    self.settings.config.source_dirs.clone();
                                self.settings.cleaner_mode = "all".to_string();
                                self.settings.cleaner_find_duplicates = true;
                                self.settings.cleaner_find_blurry = true;
                                self.tab = ActiveTab::Cleaner;
                            }
                        }
                    });

                    egui::Frame::group(cols[1].style()).show(&mut cols[1], |ui| {
                        ui.label(RichText::new("🎯 Cílová složka (může již obsahovat dříve vytříděné fotky)").strong());
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::TextEdit::singleline(&mut self.dest_dir_text)
                                    .hint_text("Např. D:\\FotoArchiv")
                                    .desired_width(ui.available_width() - 145.0),
                            );
                            if ui.button("Vybrat…").clicked() {
                                if let Some(d) = rfd::FileDialog::new()
                                    .set_title("Vyberte cílovou složku")
                                    .pick_folder()
                                {
                                    self.dest_dir_text = d.to_string_lossy().to_string();
                                }
                            }
                            if ui.button("Otevřít").clicked() {
                                let p = PathBuf::from(self.dest_dir_text.trim());
                                if p.exists() {
                                    let _ = std::process::Command::new("explorer.exe")
                                        .arg(p)
                                        .spawn();
                                }
                            }
                        });

                        ui.add_space(6.0);
                        ui.label("Volitelná 2. záložní kopie na jiný disk (NAS / externí HDD):");
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::TextEdit::singleline(&mut self.settings.backup_dest_text)
                                    .hint_text("Nepovinné — např. E:\\ZalohaFotek")
                                    .desired_width(ui.available_width() - 80.0),
                            );
                            if ui.button("Vybrat…").clicked() {
                                if let Some(d) = rfd::FileDialog::new()
                                    .set_title("Vyberte složku pro 2. záložní kopii")
                                    .pick_folder()
                                {
                                    self.settings.backup_dest_text =
                                        d.to_string_lossy().to_string();
                                }
                            }
                        });

                        ui.add_space(6.0);
                        if !self.dest_dir_text.trim().is_empty()
                            && Path::new(self.dest_dir_text.trim()).exists()
                        {
                            if ui.button("🖼 Prohlédnout cílovou složku v Prohlížeči fotek").clicked()
                            {
                                let d = PathBuf::from(self.dest_dir_text.trim());
                                self.viewer.open_folder(&d, ctx);
                                self.tab = ActiveTab::Viewer;
                            }
                        }
                    });
                });

                ui.add_space(6.0);

                // 2) Rychlé šablony na 1 klik + živý náhled struktury
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new("⚡ Rychlá šablona:").strong());
                        if ui
                            .button("Rok \\ Měsíc \\ fotky (2024\\05)")
                            .on_hover_text("Vytvoří Rok -> Měsíc -> a rovnou fotky (specifické názvy alb zachová jako podsložku)")
                            .clicked()
                        {
                            self.settings.config.primary_mode = "time_only".to_string();
                            self.settings.config.time_format = "Y/M".to_string();
                            self.settings.config.album_mode = "subfolder".to_string();
                        }
                        if ui
                            .button("Rok \\ Měsíc slovně (2024\\Květen)")
                            .clicked()
                        {
                            self.settings.config.primary_mode = "time_only".to_string();
                            self.settings.config.time_format = "Y/M_cz".to_string();
                            self.settings.config.album_mode = "subfolder".to_string();
                        }
                        if ui
                            .button("Rok \\ Měsíc \\ Země \\ Město")
                            .clicked()
                        {
                            self.settings.config.primary_mode = "time_then_place".to_string();
                            self.settings.config.time_format = "Y/M_name".to_string();
                            self.settings.config.location_format = "country/city".to_string();
                            self.settings.config.album_mode = "subfolder".to_string();
                        }
                        if ui
                            .button("Jen roky + názvy alb (2024 - Dovolená)")
                            .clicked()
                        {
                            self.settings.config.primary_mode = "time_only".to_string();
                            self.settings.config.time_format = "Y".to_string();
                            self.settings.config.album_mode = "year_prefix".to_string();
                        }
                        if ui
                            .button("Země \\ Město \\ Rok")
                            .clicked()
                        {
                            self.settings.config.primary_mode = "place_then_time".to_string();
                            self.settings.config.time_format = "Y".to_string();
                            self.settings.config.location_format = "country/city".to_string();
                            self.settings.config.album_mode = "subfolder".to_string();
                        }
                    });

                    // Živý výpočet ukázkové cesty
                    let sample_dt = NaiveDate::from_ymd_opt(2024, 5, 18)
                        .and_then(|d| d.and_hms_opt(14, 32, 10));
                    let sample_loc = OfflineLocation {
                        country: "Česko".to_string(),
                        city: "Praha".to_string(),
                        state: "Praha".to_string(),
                        country_code: "CZ".to_string(),
                    };
                    let mut preview_cfg = self.settings.config.clone();
                    let root_disp = if self.dest_dir_text.trim().is_empty() {
                        PathBuf::from("C:\\FotoArchiv")
                    } else {
                        PathBuf::from(self.dest_dir_text.trim())
                    };
                    preview_cfg.dest_dir = root_disp.clone();

                    let rel_plain = build_relative_folder(
                        sample_dt,
                        Some(&sample_loc),
                        &preview_cfg,
                        None,
                        false,
                        false,
                        "Canon EOS R6",
                    );
                    let rel_album = build_relative_folder(
                        sample_dt,
                        Some(&sample_loc),
                        &preview_cfg,
                        if preview_cfg.album_mode == "ignore" {
                            None
                        } else {
                            Some("Dovolená_Itálie")
                        },
                        false,
                        false,
                        "Canon EOS R6",
                    );
                    let (sample_fname, always_num) = format_desired_filename(
                        Path::new("IMG_1234.JPG"),
                        sample_dt,
                        Some(&sample_loc),
                        &preview_cfg.rename_mode,
                        "Canon EOS R6",
                    );
                    let fname_disp = if always_num {
                        let p = Path::new(&sample_fname);
                        format!(
                            "{}_001.{}",
                            p.file_stem().unwrap_or_default().to_string_lossy(),
                            p.extension().unwrap_or_default().to_string_lossy()
                        )
                    } else {
                        sample_fname
                    };

                    let p_plain = root_disp.join(rel_plain).join(&fname_disp);
                    let p_album = root_disp.join(rel_album).join(&fname_disp);

                    ui.add_space(4.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new("Ukázka běžné fotky:").weak());
                        ui.monospace(p_plain.to_string_lossy());
                        if p_album != p_plain {
                            ui.separator();
                            ui.label(RichText::new("Ze specifické složky:").weak());
                            ui.monospace(p_album.to_string_lossy());
                        }
                    });
                });

                ui.add_space(6.0);

                // 3) Podrobné nastavení struktury, duplikátů a provedení
                ui.columns(2, |cols| {
                    egui::Frame::group(cols[0].style()).show(&mut cols[0], |ui| {
                        ui.label(RichText::new("🗂 Struktura složek, názvy alb a přejmenování").strong());
                        egui::Grid::new("grid_structure")
                            .num_columns(2)
                            .spacing([10.0, 6.0])
                            .show(ui, |ui| {
                                ui.label("Hlavní režim třídění:");
                                combo_choice(
                                    ui,
                                    "cb_primary",
                                    &mut self.settings.config.primary_mode,
                                    &[
                                        ("time_only", "Pouze podle času (Rok / Měsíc…)"),
                                        ("time_then_place", "Čas → Místo (GPS město a země)"),
                                        ("place_then_time", "Místo → Čas"),
                                        ("place_only", "Pouze podle místa (GPS)"),
                                    ],
                                );
                                ui.end_row();

                                ui.label("Formát data (složky):");
                                combo_choice(
                                    ui,
                                    "cb_time",
                                    &mut self.settings.config.time_format,
                                    &[
                                        ("Y/M", "Rok \\ Měsíc číselně (2024\\05)"),
                                        ("Y/M_cz", "Rok \\ Měsíc česky (2024\\Květen)"),
                                        ("Y/M_name", "Rok \\ 05 - Květen (2024\\05 - Květen)"),
                                        ("Y", "Pouze roky (2024)"),
                                        ("Y/M/D", "Rok \\ Měsíc \\ Den (2024\\05\\18)"),
                                        ("Y/Y-M-D", "Rok \\ 2024-05-18"),
                                        ("Y-M", "Jedna úroveň: 2024-05"),
                                        ("Y-M-D", "Jedna úroveň: 2024-05-18"),
                                        ("Y_M_cz", "Jedna úroveň: 2024 - Květen"),
                                    ],
                                );
                                ui.end_row();

                                if self.settings.config.primary_mode != "time_only" {
                                    ui.label("Formát místa (GPS):");
                                    combo_choice(
                                        ui,
                                        "cb_loc",
                                        &mut self.settings.config.location_format,
                                        &[
                                            ("country/city", "Země \\ Město (Česko\\Praha)"),
                                            ("country - city", "Země - Město (Česko - Praha)"),
                                            ("country/state/city", "Země \\ Kraj \\ Město"),
                                            ("city", "Pouze město (Praha)"),
                                            ("country", "Pouze země (Česko)"),
                                        ],
                                    );
                                    ui.end_row();
                                }

                                ui.label("Specifické názvy složek:");
                                combo_choice(
                                    ui,
                                    "cb_album",
                                    &mut self.settings.config.album_mode,
                                    &[
                                        ("subfolder", "Podsložka v datu (2024\\05\\Dovolená)"),
                                        ("year_prefix", "Připojit k roku (2024 - Dovolená)"),
                                        ("date_suffix", "Připojit k měsíci (05 - Dovolená)"),
                                        ("separate", "Samostatná složka Alba\\2024 - Dovolená"),
                                        ("ignore", "Ignorovat původní názvy složek"),
                                    ],
                                );
                                ui.end_row();

                                ui.label("Přejmenování souborů:");
                                combo_choice(
                                    ui,
                                    "cb_rename",
                                    &mut self.settings.config.rename_mode,
                                    &[
                                        ("keep", "Ponechat původní názvy (IMG_1234.jpg)"),
                                        ("date_original", "Datum + původní název (2024-05-18_14-32-10_IMG_1234.jpg)"),
                                        ("date_seq", "Datum + pořadí (2024-05-18_14-32-10_001.jpg)"),
                                        ("date_place", "Datum + město (2024-05-18_14-32-10_Praha_001.jpg)"),
                                        ("date_camera", "Datum + fotoaparát (2024-05-18_14-32-10_Canon_001.jpg)"),
                                    ],
                                );
                                ui.end_row();
                            });

                        ui.add_space(6.0);
                        ui.checkbox(
                            &mut self.settings.config.include_videos,
                            "Zahrnout i videa (MP4, MOV, AVI, MKV, 3GP, MTS…)",
                        );
                        ui.checkbox(
                            &mut self.settings.config.pair_sidecars,
                            "Párovat .xmp a .aae sidecar soubory společně s fotkou",
                        );
                        ui.checkbox(
                            &mut self.settings.config.use_mtime_fallback,
                            "Když chybí EXIF i datum v názvu, použít datum změny souboru",
                        );
                        ui.horizontal(|ui| {
                            ui.checkbox(
                                &mut self.settings.config.move_other_files,
                                "Ostatní soubory mimo fotek (PDF, DOCX, ZIP…) uložit bokem do:",
                            );
                            ui.add(
                                egui::TextEdit::singleline(
                                    &mut self.settings.config.other_files_folder_name,
                                )
                                .desired_width(120.0),
                            );
                        });
                    });

                    egui::Frame::group(cols[1].style()).show(&mut cols[1], |ui| {
                        ui.label(RichText::new("🧬 Duplikáty, sloučení s archivem a způsob provedení").strong());
                        egui::Grid::new("grid_dups")
                            .num_columns(2)
                            .spacing([10.0, 6.0])
                            .show(ui, |ui| {
                                ui.label("Hledání duplikátů:");
                                combo_choice(
                                    ui,
                                    "cb_dup_det",
                                    &mut self.settings.config.duplicate_detection,
                                    &[
                                        ("exact", "Přesné kopie (bleskový SHA-256)"),
                                        ("exact_and_visual", "Přesné + vizuálně podobné fotky (64bit dHash)"),
                                        ("off", "Nekontrolovat duplikáty"),
                                    ],
                                );
                                ui.end_row();

                                if self.settings.config.duplicate_detection != "off" {
                                    ui.label("Co s duplikáty:");
                                    combo_choice(
                                        ui,
                                        "cb_dup_act",
                                        &mut self.settings.config.duplicate_action,
                                        &[
                                            ("subfolder", "Oddělit do podsložky „duplikáty“ u originálu"),
                                            ("root_duplicates", "Oddělit do centrální složky „duplikáty“ v cíli"),
                                            ("skip", "Přeskočit (vůbec nekopírovat)"),
                                            ("keep", "Ponechat normálně s číselnou příponou"),
                                        ],
                                    );
                                    ui.end_row();
                                }

                                if self.settings.config.duplicate_detection == "exact_and_visual" {
                                    ui.label("Citlivost podobnosti:");
                                    ui.add(
                                        egui::Slider::new(
                                            &mut self.settings.config.visual_threshold,
                                            1..=12,
                                        )
                                        .text("bitů (5 = doporučeno)"),
                                    );
                                    ui.end_row();
                                }
                            });

                        if self.settings.config.duplicate_detection == "exact" {
                            ui.add_space(3.0);
                            ui.horizontal_wrapped(|ui| {
                                ui.small(
                                    RichText::new(
                                        "⚠ Režim „Přesné kopie“ pozná jen 100% shodné bajty — fotky s jiným EXIFem, rozlišením či kompresí propustí!",
                                    )
                                    .color(Color32::from_rgb(180, 83, 9)),
                                );
                                if ui
                                    .small_button("✨ Zapnout Přesné + podobné")
                                    .clicked()
                                {
                                    self.settings.config.duplicate_detection =
                                        "exact_and_visual".to_string();
                                }
                            });
                        }

                        ui.add_space(4.0);
                        ui.checkbox(
                            &mut self.settings.config.skip_already_in_dest,
                            "Plynulé sloučení: přeskočit fotky i dokumenty, které už v cílové složce jsou",
                        );

                        ui.separator();
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("Režim operace:").strong());
                            ui.radio_value(
                                &mut self.settings.config.operation,
                                "copy".to_string(),
                                "Kopírovat (původní soubory zůstanou nedotčeny)",
                            );
                            ui.radio_value(
                                &mut self.settings.config.operation,
                                "move".to_string(),
                                "Přesunout",
                            );
                        });
                        if self.settings.config.operation == "move" {
                            ui.checkbox(
                                &mut self.settings.config.remove_empty_source_dirs,
                                "Po přesunu smazat prázdné podsložky ve zdroji",
                            );
                        }

                        ui.separator();
                        ui.horizontal_wrapped(|ui| {
                            ui.label("Min. velikost (KB):");
                            ui.add(
                                egui::DragValue::new(&mut self.settings.config.min_file_size_kb)
                                    .range(0..=100_000)
                                    .speed(5.0),
                            );
                            ui.separator();
                            ui.label("Datum od:");
                            ui.add(
                                egui::TextEdit::singleline(&mut self.settings.date_from_text)
                                    .hint_text("01.01.2020")
                                    .desired_width(85.0),
                            );
                            ui.label("do:");
                            ui.add(
                                egui::TextEdit::singleline(&mut self.settings.date_to_text)
                                    .hint_text("31.12.2026")
                                    .desired_width(85.0),
                            );
                        });
                    });
                });
            });
    }

    fn show_tab_smart(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.columns(2, |cols| {
                    // Levý sloupec
                    egui::Frame::group(cols[0].style()).show(&mut cols[0], |ui| {
                        ui.checkbox(
                            &mut self.settings.config.auto_cluster_events,
                            RichText::new("📅 Automaticky seskupit bezejmenné fotky do Událostí podle časových mezer")
                                .strong(),
                        );
                        ui.label("Když fotky nejsou v pojmenované složce, seskupí souvislé focení (např. víkendový výlet) do podsložky Událost DD.MM.RRRR.");
                        ui.horizontal(|ui| {
                            ui.label("Nová událost po pauze (hod):");
                            ui.add(
                                egui::DragValue::new(&mut self.settings.config.event_gap_hours)
                                    .range(0.5..=72.0)
                                    .speed(0.5),
                            );
                            ui.label("Min. fotek:");
                            ui.add(
                                egui::DragValue::new(&mut self.settings.config.event_min_photos)
                                    .range(2..=100),
                            );
                        });
                    });

                    cols[0].add_space(6.0);

                    egui::Frame::group(cols[0].style()).show(&mut cols[0], |ui| {
                        ui.checkbox(
                            &mut self.settings.config.separate_bursts,
                            RichText::new("⚡ Oddělit sériové snímky (Burst) a hlavní nechat nejostřejší fotku")
                                .strong(),
                        );
                        ui.label("Ze sekvence vyfocené během pár sekund vybere pomocí 2D Laplaciánu nejostřejší záběr a ostatní odloží do podsložky.");
                        ui.horizontal(|ui| {
                            ui.label("Okno (s):");
                            ui.add(
                                egui::DragValue::new(&mut self.settings.config.burst_window_seconds)
                                    .range(0.5..=15.0)
                                    .speed(0.2),
                            );
                            ui.label("Min. v sérii:");
                            ui.add(
                                egui::DragValue::new(&mut self.settings.config.burst_min_photos)
                                    .range(2..=30),
                            );
                            ui.label("Složka:");
                            ui.add(
                                egui::TextEdit::singleline(&mut self.settings.config.burst_folder_name)
                                    .desired_width(90.0),
                            );
                        });
                    });

                    cols[0].add_space(6.0);

                    egui::Frame::group(cols[0].style()).show(&mut cols[0], |ui| {
                        ui.label(RichText::new("🎬 Oddělení videí, RAW souborů a fotoaparátů").strong());
                        ui.horizontal(|ui| {
                            ui.label("Videa:");
                            combo_choice(
                                ui,
                                "cb_vid_sep",
                                &mut self.settings.config.separate_videos_mode,
                                &[
                                    ("none", "Nechat společně s fotkami"),
                                    ("subfolder", "Do podsložky Videa v daném datu"),
                                    ("root", "Do samostatné hlavní složky Videa"),
                                ],
                            );
                        });
                        ui.horizontal(|ui| {
                            ui.checkbox(
                                &mut self.settings.config.separate_raws,
                                "Oddělit RAW soubory (.CR2, .CR3, .NEF, .ARW, .DNG…) do podsložky:",
                            );
                            ui.add(
                                egui::TextEdit::singleline(&mut self.settings.config.raws_folder_name)
                                    .desired_width(75.0),
                            );
                        });
                        ui.checkbox(
                            &mut self.settings.config.group_by_camera,
                            "Rozdělit podsložky také podle modelu fotoaparátu / telefonu z EXIFu",
                        );
                    });

                    // Pravý sloupec
                    egui::Frame::group(cols[1].style()).show(&mut cols[1], |ui| {
                        ui.checkbox(
                            &mut self.settings.config.separate_screenshots_chats,
                            RichText::new("📱 Oddělit snímky obrazovky (Screenshoty) a obrázky z chatů (WhatsApp, Messenger…)")
                                .strong(),
                        );
                        ui.horizontal(|ui| {
                            ui.label("Složka screenshotů:");
                            ui.add(
                                egui::TextEdit::singleline(
                                    &mut self.settings.config.screenshots_folder_name,
                                )
                                .desired_width(110.0),
                            );
                            ui.label("Složka chatů:");
                            ui.add(
                                egui::TextEdit::singleline(&mut self.settings.config.chats_folder_name)
                                    .desired_width(120.0),
                            );
                        });
                    });

                    cols[1].add_space(6.0);

                    egui::Frame::group(cols[1].style()).show(&mut cols[1], |ui| {
                        ui.checkbox(
                            &mut self.settings.config.detect_blurry,
                            RichText::new("🔍 Rozpoznat rozmazané fotky a přesunout je do podsložky")
                                .strong(),
                        );
                        ui.horizontal(|ui| {
                            ui.label("Práh ostrosti:");
                            ui.add(
                                egui::Slider::new(
                                    &mut self.settings.config.blur_threshold,
                                    15.0..=200.0,
                                ),
                            );
                            ui.label("Složka:");
                            ui.add(
                                egui::TextEdit::singleline(&mut self.settings.config.blurry_folder_name)
                                    .desired_width(95.0),
                            );
                        });
                        ui.separator();
                        ui.horizontal(|ui| {
                            ui.checkbox(
                                &mut self.settings.config.detect_corrupt,
                                "Zachytit poškozené / nečitelné obrázky bokem do složky:",
                            );
                            ui.add(
                                egui::TextEdit::singleline(
                                    &mut self.settings.config.corrupt_folder_name,
                                )
                                .desired_width(100.0),
                            );
                        });
                    });

                    cols[1].add_space(6.0);

                    egui::Frame::group(cols[1].style()).show(&mut cols[1], |ui| {
                        ui.label(RichText::new("🕒 Google Takeout JSON & korekce posunu času").strong());
                        ui.checkbox(
                            &mut self.settings.config.use_takeout_json,
                            "Načítat datum pořízení a GPS z přiložených .json souborů (export Google Fotky / Takeout)",
                        );
                        ui.separator();
                        ui.checkbox(
                            &mut self.settings.config.time_shift_enabled,
                            "Posunout čas pořízení (např. špatně nastavené časové pásmo ve fotoaparátu)",
                        );
                        if self.settings.config.time_shift_enabled {
                            ui.horizontal(|ui| {
                                ui.label("Hodiny (+/-):");
                                ui.add(
                                    egui::DragValue::new(&mut self.settings.config.time_shift_hours)
                                        .range(-48..=48),
                                );
                                ui.label("Minuty (+/-):");
                                ui.add(
                                    egui::DragValue::new(
                                        &mut self.settings.config.time_shift_minutes,
                                    )
                                    .range(-59..=59),
                                );
                                ui.label("Jen zařízení:");
                                ui.add(
                                    egui::TextEdit::singleline(
                                        &mut self.settings.config.time_shift_device_filter,
                                    )
                                    .hint_text("např. Canon (prázdné = vše)")
                                    .desired_width(140.0),
                                );
                            });
                        }
                    });
                });
            });
    }

    fn show_tab_results(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        self.rebuild_filtered_results();

        // Souhrnný pás statistik + export CSV
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new(format!("Celkem: {}", self.stats.total_found)).strong(),
            );
            ui.separator();
            ui.label(
                RichText::new(format!("Originály: {}", self.stats.originals_count))
                    .color(Color32::from_rgb(21, 128, 61))
                    .strong(),
            );
            ui.label(
                RichText::new(format!(
                    "Duplikáty: {} přesné / {} podobné",
                    self.stats.duplicates_exact, self.stats.duplicates_visual
                ))
                .color(Color32::from_rgb(180, 83, 9)),
            );
            if self.stats.already_in_dest_count > 0 {
                ui.label(
                    RichText::new(format!("Už v cíli: {}", self.stats.already_in_dest_count))
                        .color(Color32::from_rgb(37, 99, 235)),
                );
            }
            if self.stats.other_planned_count > 0 {
                ui.label(format!("Ostatní: {}", self.stats.other_planned_count));
            }
            if self.stats.albums_detected_count > 0 || self.stats.events_detected_count > 0 {
                ui.label(format!(
                    "Alba/Události: {}/{}",
                    self.stats.albums_detected_count, self.stats.events_detected_count
                ));
            }
            if self.stats.errors_count > 0 {
                ui.label(
                    RichText::new(format!("Chyby: {}", self.stats.errors_count))
                        .color(Color32::from_rgb(185, 28, 28))
                        .strong(),
                );
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.toggle_value(&mut self.show_logs, format!("📋 Log ({})", self.logs.len()));
                if !self.plan.is_empty() && ui.button("💾 Exportovat CSV…").clicked() {
                    if let Some(csv_p) = rfd::FileDialog::new()
                        .set_title("Uložit přehled třídění do CSV")
                        .set_file_name("plan_trideni.csv")
                        .add_filter("CSV tabulka", &["csv"])
                        .save_file()
                    {
                        match export_plan_to_csv(
                            &self.plan,
                            &self.settings.config.dest_dir,
                            &csv_p,
                        ) {
                            Ok(()) => {
                                self.status_banner = Some((
                                    format!("CSV uloženo do {}", csv_p.display()),
                                    false,
                                ));
                            }
                            Err(e) => {
                                self.status_banner =
                                    Some((format!("Chyba při ukládání CSV: {e}"), true));
                            }
                        }
                    }
                }
            });
        });

        ui.add_space(4.0);

        // Filtr + rychlé vyhledávání
        ui.horizontal(|ui| {
            for (code, lbl) in [
                ("all", "Vše"),
                ("originals", "Originály"),
                ("duplicates", "Duplikáty"),
                ("already", "Už v cíli"),
                ("other", "Ostatní soubory"),
                ("special", "Speciální / Chyby"),
            ] {
                if ui
                    .selectable_label(self.results_filter == code, lbl)
                    .clicked()
                {
                    self.results_filter = code.to_string();
                    self.filter_dirty = true;
                }
            }
            ui.separator();
            ui.label("🔎");
            let resp = ui.add(
                egui::TextEdit::singleline(&mut self.results_search)
                    .hint_text("Hledat název, město, album, štítek…")
                    .desired_width(240.0),
            );
            if resp.changed() {
                self.filter_dirty = true;
            }
            if !self.results_search.is_empty() && ui.small_button("✕").clicked() {
                self.results_search.clear();
                self.filter_dirty = true;
            }
            ui.label(RichText::new(format!("Zobrazeno: {}", self.filtered_indices.len())).weak());
        });

        if self.filter_dirty {
            self.rebuild_filtered_results();
        }

        ui.add_space(4.0);

        if self.show_logs && !self.logs.is_empty() {
            egui::Frame::group(ui.style()).show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("logs_area")
                    .max_height(85.0)
                    .stick_to_bottom(true)
                    .show(ui, |ui| {
                        for line in &self.logs {
                            ui.monospace(line);
                        }
                    });
            });
            ui.add_space(4.0);
        }

        // Pravý GPU inspektor vybrané položky + virtualizovaná tabulka vlevo
        let mut open_in_viewer: Option<PathBuf> = None;

        egui::SidePanel::right("results_inspector_panel")
            .resizable(true)
            .default_width(275.0)
            .min_width(220.0)
            .show_inside(ui, |ui| {
                ui.label(RichText::new("🖼 Náhled vybrané položky").strong());
                ui.separator();
                if let Some(sel_idx) = self.selected_plan_idx {
                    if let Some(item) = self.plan.get(sel_idx) {
                        let preview_path = if item.status == "done" {
                            item.target_path
                                .as_ref()
                                .filter(|p| p.exists())
                                .unwrap_or(&item.source_path)
                        } else if item.source_path.exists() {
                            &item.source_path
                        } else {
                            item.target_path.as_ref().unwrap_or(&item.source_path)
                        };

                        if let Some((tex, (ow, oh))) =
                            self.thumbs.get_or_request(preview_path, ctx)
                        {
                            let avail_w = ui.available_width().max(80.0);
                            let tsize = tex.size_vec2();
                            let scale = (avail_w / tsize.x).min(185.0 / tsize.y).min(1.0);
                            ui.image((tex.id(), tsize * scale));
                            ui.small(format!("Rozlišení: {ow} × {oh} px"));
                        } else if is_photo_ext(&ext_lower(preview_path)) {
                            if self.thumbs.is_failed(preview_path) {
                                ui.colored_label(
                                    Color32::from_rgb(185, 28, 28),
                                    "Nelze dekódovat náhled.",
                                );
                            } else {
                                ui.label("Načítám náhled…");
                            }
                        } else {
                            ui.label("Náhled je dostupný pro fotky.");
                        }

                        ui.add_space(6.0);
                        let fname = item
                            .source_path
                            .file_name()
                            .map(|n| n.to_string_lossy().to_string())
                            .unwrap_or_default();
                        ui.label(RichText::new(fname).strong());
                        ui.small(format!(
                            "Velikost: {:.1} KB  |  Datum: {}",
                            (item.file_size as f64) / 1024.0,
                            item.date_label
                        ));
                        ui.small(format!("Zdroj data: {}", item.date_source));
                        if item.location_label != "—" {
                            ui.small(format!("Místo: {}", item.location_label));
                        }
                        if let Some(ref alb) = item.album_name {
                            ui.small(format!("Album / Událost: {alb}"));
                        }
                        if let Some(ref tag) = item.special_tag {
                            ui.small(format!("Štítek: {tag}"));
                        }

                        ui.add_space(8.0);
                        if is_photo_ext(&ext_lower(preview_path)) && preview_path.exists() {
                            if ui.button("🔍 Otevřít v Prohlížeči fotek").clicked() {
                                open_in_viewer = Some(preview_path.to_path_buf());
                            }
                        }
                        if preview_path.exists() && ui.button("📁 Zobrazit v Průzkumníku").clicked()
                        {
                            let _ = std::process::Command::new("explorer.exe")
                                .arg(format!("/select,{}", preview_path.display()))
                                .spawn();
                        }
                    }
                } else {
                    ui.label(
                        RichText::new("Klikněte na řádek v tabulce pro zobrazení náhledu.\nDvojklikem otevřete fotku přímo v GPU Prohlížeči.")
                            .weak(),
                    );
                }
            });

        // Virtualizovaná tabulka pro 100 000+ řádků při 60+ FPS
        let dest_root = self.settings.config.dest_dir.clone();
        let row_count = self.filtered_indices.len();

        TableBuilder::new(ui)
            .striped(true)
            .resizable(true)
            .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
            .sense(egui::Sense::click())
            .column(Column::initial(105.0).at_least(80.0))
            .column(Column::initial(175.0).at_least(110.0))
            .column(Column::remainder().at_least(180.0))
            .column(Column::initial(135.0).at_least(100.0))
            .column(Column::initial(125.0).at_least(80.0))
            .column(Column::initial(120.0).at_least(80.0))
            .header(24.0, |mut header| {
                header.col(|ui| {
                    ui.strong("Stav");
                });
                header.col(|ui| {
                    ui.strong("Zdrojový soubor");
                });
                header.col(|ui| {
                    ui.strong("Cílová cesta");
                });
                header.col(|ui| {
                    ui.strong("Datum");
                });
                header.col(|ui| {
                    ui.strong("Místo");
                });
                header.col(|ui| {
                    ui.strong("Album / Štítek");
                });
            })
            .body(|body| {
                body.rows(22.0, row_count, |mut row| {
                    let plan_idx = self.filtered_indices[row.index()];
                    let item = &self.plan[plan_idx];
                    let is_sel = self.selected_plan_idx == Some(plan_idx);
                    row.set_selected(is_sel);

                    row.col(|ui| {
                        let (lbl, col) = status_badge(item);
                        ui.label(RichText::new(lbl).color(col).strong());
                    });
                    row.col(|ui| {
                        let fname = item
                            .source_path
                            .file_name()
                            .map(|n| n.to_string_lossy().to_string())
                            .unwrap_or_default();
                        ui.label(fname);
                    });
                    row.col(|ui| {
                        let rel = match &item.target_path {
                            Some(tp) => tp
                                .strip_prefix(&dest_root)
                                .unwrap_or(tp)
                                .to_string_lossy()
                                .to_string(),
                            None => "—".to_string(),
                        };
                        ui.label(rel);
                    });
                    row.col(|ui| {
                        ui.label(&item.date_label);
                    });
                    row.col(|ui| {
                        ui.label(&item.location_label);
                    });
                    row.col(|ui| {
                        let tag = item
                            .special_tag
                            .as_deref()
                            .or(item.album_name.as_deref())
                            .unwrap_or("—");
                        ui.label(tag);
                    });

                    let r = row.response();
                    if r.clicked() {
                        self.selected_plan_idx = Some(plan_idx);
                    }
                    if r.double_clicked() {
                        let p = if item.status == "done" {
                            item.target_path
                                .as_ref()
                                .filter(|tp| tp.exists())
                                .unwrap_or(&item.source_path)
                                .clone()
                        } else {
                            item.source_path.clone()
                        };
                        if p.exists() && is_photo_ext(&ext_lower(&p)) {
                            open_in_viewer = Some(p);
                        }
                    }
                });
            });

        if let Some(p) = open_in_viewer {
            self.viewer.open_file(&p, ctx);
            self.tab = ActiveTab::Viewer;
        }
    }

    fn show_tab_cleaner(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        // 1) Horní panel: výběr složek k předčištění + nastavení skenu + složka pro oddělení bokem
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("📂 Složky k předčištění / kontrole:").strong());
                if ui
                    .button("➕ Přidat složky…")
                    .on_hover_text("Vyberte jednu nebo více složek s fotkami (lze i přetáhnout myší)")
                    .clicked()
                {
                    if let Some(dirs) = rfd::FileDialog::new()
                        .set_title("Vyberte složky k vyčištění duplikátů a rozmazaných fotek")
                        .pick_folders()
                    {
                        for d in dirs {
                            self.add_cleaner_folder(d);
                        }
                    }
                }
                if !self.settings.config.source_dirs.is_empty()
                    && ui
                        .button(format!(
                            "📥 Načíst zdrojové z 1. záložky ({})",
                            self.settings.config.source_dirs.len()
                        ))
                        .clicked()
                {
                    self.settings.cleaner_dirs.clear();
                    let srcs = self.settings.config.source_dirs.clone();
                    for s in srcs {
                        self.add_cleaner_folder(s);
                    }
                }
                if !self.dest_dir_text.trim().is_empty()
                    && Path::new(self.dest_dir_text.trim()).exists()
                    && ui.button("🎯 Načíst cílovou složku").clicked()
                {
                    self.settings.cleaner_dirs.clear();
                    self.add_cleaner_folder(PathBuf::from(self.dest_dir_text.trim()));
                }
                if !self.settings.cleaner_dirs.is_empty() && ui.small_button("Vyčistit seznam").clicked()
                {
                    self.settings.cleaner_dirs.clear();
                }

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if !self.settings.cleaner_dirs.is_empty()
                        && ui
                            .button(
                                RichText::new("▶ Přejít k třídění těchto složek →")
                                    .color(Color32::from_rgb(21, 128, 61))
                                    .strong(),
                            )
                            .on_hover_text("Nastaví tyto předčištěné složky jako zdrojové v 1. záložce (složky _Vyřazené se při třídění automaticky přeskočí)")
                            .clicked()
                    {
                        self.settings.config.source_dirs = self.settings.cleaner_dirs.clone();
                        self.tab = ActiveTab::Basic;
                    }
                });
            });

            if self.settings.cleaner_dirs.is_empty() {
                ui.small(
                    RichText::new(
                        "Tip: Přetáhněte sem složky myší nebo klikněte na „Přidat složky…“ / „Načíst zdrojové z 1. záložky“.",
                    )
                    .italics()
                    .weak(),
                );
            } else {
                ui.horizontal_wrapped(|ui| {
                    let mut rem = None;
                    for (i, d) in self.settings.cleaner_dirs.iter().enumerate() {
                        ui.horizontal(|ui| {
                            if ui.small_button("✕").clicked() {
                                rem = Some(i);
                            }
                            ui.monospace(d.to_string_lossy());
                        });
                        ui.separator();
                    }
                    if let Some(idx) = rem {
                        self.settings.cleaner_dirs.remove(idx);
                    }
                });
            }

            ui.separator();

            // Druhý řádek: co hledat + práh ostrosti + kam oddělovat + tlačítko Skenovat
            ui.horizontal_wrapped(|ui| {
                ui.checkbox(
                    &mut self.settings.cleaner_find_duplicates,
                    RichText::new("Duplikáty").strong(),
                );
                if self.settings.cleaner_find_duplicates {
                    combo_choice(
                        ui,
                        "cb_cln_mode",
                        &mut self.settings.cleaner_mode,
                        &[
                            ("all", "Celé složky (před tříděním)"),
                            ("subfolders", "Jen podsložky „duplikáty“"),
                        ],
                    );
                    ui.checkbox(&mut self.settings.cleaner_check_visual, "I podobné");
                    if self.settings.cleaner_check_visual {
                        ui.add(
                            egui::DragValue::new(&mut self.settings.cleaner_visual_threshold)
                                .range(1..=12)
                                .prefix("práh "),
                        );
                    }
                }

                ui.separator();
                ui.checkbox(
                    &mut self.settings.cleaner_find_blurry,
                    RichText::new("Rozmazané a vadné").strong(),
                );
                if self.settings.cleaner_find_blurry {
                    ui.label("Práh ostrosti:");
                    if ui
                        .add(
                            egui::Slider::new(
                                &mut self.settings.cleaner_blur_threshold,
                                10.0..=500.0,
                            )
                            .max_decimals(0),
                        )
                        .on_hover_text("Vyšší číslo zachytí i mírně neostré fotky (výchozí 100 pro 12–48 MPx). Funguje živě i po skončení skenu!")
                        .changed()
                    {
                        let cnt = self.active_blurry_count();
                        if self.cleaner_blur_idx >= cnt && cnt > 0 {
                            self.cleaner_blur_idx = cnt - 1;
                        }
                    }
                }

                ui.separator();
                if ui
                    .checkbox(
                        &mut self.settings.cleaner_use_recycle_bin,
                        "Mazat do Koše Windows",
                    )
                    .changed()
                {
                    self.confirm_perm_delete_action = None;
                }
            });

            ui.horizontal_wrapped(|ui| {
                ui.label("📦 Kam oddělovat bokem (bez mazání):");
                ui.add(
                    egui::TextEdit::singleline(&mut self.settings.cleaner_aside_dir_text)
                        .hint_text(format!(
                            "Prázdné = automaticky podsložka {QUARANTINE_DIRNAME} (při třídění se přeskočí)"
                        ))
                        .desired_width(300.0),
                );
                if ui.button("Vybrat jinou…").clicked() {
                    if let Some(d) = rfd::FileDialog::new()
                        .set_title("Vyberte složku, kam se mají odkládat vyřazené duplikáty a rozmazané fotky")
                        .pick_folder()
                    {
                        self.settings.cleaner_aside_dir_text = d.to_string_lossy().to_string();
                    }
                }
                if !self.settings.cleaner_aside_dir_text.is_empty()
                    && ui.small_button("Výchozí").clicked()
                {
                    self.settings.cleaner_aside_dir_text.clear();
                }
                if ui
                    .button("📁 Otevřít _Vyřazené")
                    .on_hover_text("Otevře složku s oddělenými fotkami v Průzkumníku Windows")
                    .clicked()
                {
                    let target_open = if !self.settings.cleaner_aside_dir_text.trim().is_empty() {
                        Some(PathBuf::from(self.settings.cleaner_aside_dir_text.trim()))
                    } else {
                        self.settings
                            .cleaner_dirs
                            .first()
                            .map(|r| r.join(QUARANTINE_DIRNAME))
                    };
                    if let Some(p) = target_open {
                        let _ = fs::create_dir_all(&p);
                        let _ = std::process::Command::new("explorer.exe").arg(p).spawn();
                    }
                }
            });

            ui.add_space(4.0);

            // Hlavní akční tlačítka předčištění (jasný rozdíl mezi pouhým skenem a okamžitým oddělením bokem!)
            ui.horizontal_wrapped(|ui| {
                let scan_btn = egui::Button::new(
                    RichText::new("🔎 1. Jen prohledat (ukázat ke kontrole)")
                        .color(Color32::WHITE)
                        .strong(),
                )
                .fill(Color32::from_rgb(29, 78, 216))
                .min_size(Vec2::new(240.0, 32.0));
                if ui
                    .add_enabled(!self.is_running, scan_btn)
                    .on_hover_text("Najde duplikáty a rozmazané fotky a ukáže je níže, abyste si je prošli nebo hromadně smazali/oddělili")
                    .clicked()
                {
                    self.start_cleaner_scan(false, ctx);
                }

                let auto_btn = egui::Button::new(
                    RichText::new("⚡ 2. Prohledat a ROVNOU ODDĚLIT bokem do _Vyřazené")
                        .color(Color32::WHITE)
                        .strong(),
                )
                .fill(Color32::from_rgb(21, 128, 61))
                .min_size(Vec2::new(340.0, 32.0));
                if ui
                    .add_enabled(!self.is_running, auto_btn)
                    .on_hover_text("Nic nemaže — najde duplikáty i rozmazané/vadné fotky a po skončení je rovnou přesune bokem do _Vyřazené, aby zdrojová složka zůstala čistá pro třídění!")
                    .clicked()
                {
                    self.start_cleaner_scan(true, ctx);
                }

                if self.is_running
                    && ui
                        .add(
                            egui::Button::new(
                                RichText::new("⏹ Zrušit běh")
                                    .color(Color32::from_rgb(220, 38, 38))
                                    .strong(),
                            )
                            .min_size(Vec2::new(110.0, 32.0)),
                        )
                        .clicked()
                {
                    self.cancel_flag.store(true, Ordering::Relaxed);
                }
            });
        });

        ui.add_space(4.0);

        // NEPŘEHLÉDNUTELNÝ PANEL STAVU: BĚŽÍ vs. HOTOVO!
        if self.is_running && self.running_job == Some(RunningJob::PreClean) {
            egui::Frame::none()
                .fill(Color32::from_rgba_unmultiplied(29, 78, 216, 40))
                .stroke(Stroke::new(2.0_f32, Color32::from_rgb(59, 130, 246)))
                .rounding(Rounding::same(6.0))
                .inner_margin(egui::Margin::symmetric(12.0, 8.0))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(
                            RichText::new(format!(
                                "⏳ PROBÍHÁ PŘEDČIŠTĚNÍ (ještě nedojelo) — {}",
                                self.progress_headline
                            ))
                            .size(15.0)
                            .strong(),
                        );
                        if !self.progress_eta_speed.is_empty() {
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.label(
                                    RichText::new(&self.progress_eta_speed)
                                        .size(14.5)
                                        .color(Color32::from_rgb(96, 165, 250))
                                        .strong(),
                                );
                            });
                        }
                    });
                    let pct = (self.progress_fraction * 100.0).floor();
                    ui.add(
                        egui::ProgressBar::new(self.progress_fraction)
                            .text(format!("{pct:.0} %   {}", self.progress_detail))
                            .animate(true),
                    );
                });
            ui.add_space(4.0);
        } else if self.is_running {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Na pozadí právě probíhá hlavní třídění (průběh najdete ve 3. záložce).");
            });
            ui.add_space(4.0);
        } else if self.cleaner_finished_once {
            egui::Frame::none()
                .fill(Color32::from_rgba_unmultiplied(21, 128, 61, 45))
                .stroke(Stroke::new(2.0_f32, Color32::from_rgb(34, 197, 94)))
                .rounding(Rounding::same(6.0))
                .inner_margin(egui::Margin::symmetric(12.0, 8.0))
                .show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            RichText::new(format!("✅ HOTOVO (DOJELO): {}", self.cleaner_status))
                                .size(15.0)
                                .color(if self.settings.dark_mode {
                                    Color32::from_rgb(74, 222, 128)
                                } else {
                                    Color32::from_rgb(21, 128, 61)
                                })
                                .strong(),
                        );
                    });
                });
            ui.add_space(4.0);
        } else if self.cleaner_last_cancelled {
            ui.colored_label(
                Color32::from_rgb(220, 38, 38),
                "⏹ Předčištění bylo zastaveno před dokončením.",
            );
            ui.add_space(4.0);
        }

        // 2) Přepínač pod-režimů: Duplikáty vs. Rozmazané a vadné fotky
        let dup_cnt = self.cleaner_pairs.len();
        let blur_cnt = self.active_blurry_count();
        ui.horizontal_wrapped(|ui| {
            if ui
                .selectable_value(
                    &mut self.cleaner_subview,
                    CleanerSubView::Duplicates,
                    RichText::new(format!("🧬 Duplikáty ({dup_cnt} párů)")).strong(),
                )
                .changed()
            {
                self.confirm_perm_delete_action = None;
            }
            if ui
                .selectable_value(
                    &mut self.cleaner_subview,
                    CleanerSubView::Blurry,
                    RichText::new(format!(
                        "🔍 Rozmazané a vadné ({blur_cnt} pod prahem {:.0})",
                        self.settings.cleaner_blur_threshold
                    ))
                    .strong(),
                )
                .changed()
            {
                self.confirm_perm_delete_action = None;
            }
        });
        ui.separator();

        match self.cleaner_subview {
            CleanerSubView::Duplicates => self.show_cleaner_duplicates_pane(ui, ctx),
            CleanerSubView::Blurry => self.show_cleaner_blurry_pane(ui, ctx),
        }
    }

    fn custom_aside_path(&self) -> Option<PathBuf> {
        let t = self.settings.cleaner_aside_dir_text.trim();
        if t.is_empty() {
            None
        } else {
            Some(PathBuf::from(t))
        }
    }

    fn show_cleaner_duplicates_pane(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        if self.cleaner_pairs.is_empty() {
            ui.centered_and_justified(|ui| {
                ui.label(
                    RichText::new(
                        "Žádné duplikáty k zobrazení. Vyberte složky nahoře a klikněte na „Skenovat složky“.",
                    )
                    .size(15.0)
                    .weak(),
                );
            });
            return;
        }

        let multi_roots = self.settings.cleaner_dirs.len() > 1;
        let aside_opt = self.custom_aside_path();
        let recycle = self.settings.cleaner_use_recycle_bin;

        // Klávesové zkratky pro duplikáty
        let mut act_dup = false;
        let mut act_aside = false;
        let mut act_orig = false;
        let mut act_aside_orig = false;
        let mut act_keep = false;
        let mut clicked_keep_left = false;
        let mut clicked_keep_right = false;
        if !ctx.wants_keyboard_input() && !self.is_running {
            ctx.input(|i| {
                if i.key_pressed(egui::Key::ArrowLeft) && self.cleaner_idx > 0 {
                    self.cleaner_idx -= 1;
                }
                if i.key_pressed(egui::Key::ArrowRight)
                    && self.cleaner_idx + 1 < self.cleaner_pairs.len()
                {
                    self.cleaner_idx += 1;
                }
                if i.key_pressed(egui::Key::Num1) {
                    clicked_keep_left = true;
                }
                if i.key_pressed(egui::Key::Num2) {
                    clicked_keep_right = true;
                }
                if i.key_pressed(egui::Key::D) || i.key_pressed(egui::Key::Delete) {
                    act_dup = true;
                }
                if i.key_pressed(egui::Key::M) {
                    act_aside = true;
                }
                if i.key_pressed(egui::Key::O) {
                    act_orig = true;
                }
                if i.key_pressed(egui::Key::K) {
                    act_keep = true;
                }
            });
        }

        // Hromadné 1-klikové akce (oddělení bokem nebo smazání)
        let exact_cnt = self.cleaner_pairs.iter().filter(|p| p.is_exact()).count();
        let all_cnt = self.cleaner_pairs.len();

        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Hromadně:").strong());
            if exact_cnt > 0
                && ui
                    .button(format!("📦 Oddělit všechny přesné bokem ({exact_cnt})"))
                    .clicked()
            {
                let mut to_move = Vec::with_capacity(exact_cnt);
                let mut remaining = Vec::new();
                for p in self.cleaner_pairs.drain(..) {
                    if p.is_exact() {
                        to_move.push((p.duplicate_path, p.dup_root));
                    } else {
                        remaining.push(p);
                    }
                }
                let (moved, errs, _) = action_separate_files_bulk(
                    &to_move,
                    aside_opt.as_deref(),
                    "Duplikáty",
                    multi_roots,
                );
                self.cleaner_pairs = remaining;
                self.cleaner_scored_photos.retain(|it| it.path.exists());
                self.cleaner_idx = self.cleaner_idx.min(self.cleaner_pairs.len().saturating_sub(1));
                self.cleaner_status =
                    format!("Odděleno bokem {moved} přesných duplikátů (chyby: {errs}).");
                return;
            }

            if all_cnt > 0
                && ui
                    .button(format!("📦 Oddělit VŠECHNY duplikáty bokem ({all_cnt})"))
                    .clicked()
            {
                let to_move: Vec<(PathBuf, Option<PathBuf>)> = self
                    .cleaner_pairs
                    .drain(..)
                    .map(|p| (p.duplicate_path, p.dup_root))
                    .collect();
                let (moved, errs, _) = action_separate_files_bulk(
                    &to_move,
                    aside_opt.as_deref(),
                    "Duplikáty",
                    multi_roots,
                );
                self.cleaner_scored_photos.retain(|it| it.path.exists());
                self.cleaner_idx = 0;
                self.cleaner_status =
                    format!("Odděleno bokem {moved} duplikátů (chyby: {errs}).");
                return;
            }

            ui.separator();

            if exact_cnt > 0 {
                let awaiting_confirm = !recycle && self.confirm_perm_delete_action == Some("exact_dups");
                let btn_lbl = if recycle {
                    format!("🗑 Do Koše: všechny přesné ({exact_cnt})")
                } else if awaiting_confirm {
                    format!("⚠ POTVRDIT trvalé smazání přesných ({exact_cnt})!")
                } else {
                    format!("⚠ Trvale smazat přesné ({exact_cnt})")
                };
                if ui
                    .button(RichText::new(btn_lbl).color(Color32::from_rgb(185, 28, 28)).strong())
                    .clicked()
                {
                    if !recycle && !awaiting_confirm {
                        self.confirm_perm_delete_action = Some("exact_dups");
                    } else {
                        self.confirm_perm_delete_action = None;
                        let mut to_del = Vec::with_capacity(exact_cnt);
                        let mut remaining = Vec::new();
                        for p in self.cleaner_pairs.drain(..) {
                            if p.is_exact() {
                                to_del.push(p.duplicate_path);
                            } else {
                                remaining.push(p);
                            }
                        }
                        let (del_cnt, errs) = action_delete_files_bulk(&to_del, recycle);
                        self.cleaner_pairs = remaining;
                        self.cleaner_scored_photos.retain(|it| it.path.exists());
                        self.cleaner_idx =
                            self.cleaner_idx.min(self.cleaner_pairs.len().saturating_sub(1));
                        self.cleaner_status =
                            format!("Odstraněno {del_cnt} přesných duplikátů (chyby: {errs}).");
                        return;
                    }
                }
                if awaiting_confirm && ui.small_button("Zrušit").clicked() {
                    self.confirm_perm_delete_action = None;
                }
            }

            if all_cnt > exact_cnt {
                let awaiting_confirm = !recycle && self.confirm_perm_delete_action == Some("all_dups");
                let btn_lbl = if recycle {
                    format!("🗑 Do Koše: VŠECHNY vč. podobných ({all_cnt})")
                } else if awaiting_confirm {
                    format!("⚠ POTVRDIT trvalé smazání VŠECH ({all_cnt})!")
                } else {
                    format!("⚠ Trvale smazat VŠECHNY vč. podobných ({all_cnt})")
                };
                if ui
                    .button(RichText::new(btn_lbl).color(Color32::from_rgb(185, 28, 28)).strong())
                    .clicked()
                {
                    if !recycle && !awaiting_confirm {
                        self.confirm_perm_delete_action = Some("all_dups");
                    } else {
                        self.confirm_perm_delete_action = None;
                        let to_del: Vec<PathBuf> = self
                            .cleaner_pairs
                            .drain(..)
                            .map(|p| p.duplicate_path)
                            .collect();
                        let (del_cnt, errs) = action_delete_files_bulk(&to_del, recycle);
                        self.cleaner_scored_photos.retain(|it| it.path.exists());
                        self.cleaner_idx = 0;
                        self.cleaner_status =
                            format!("Odstraněno všech {del_cnt} duplikátů (chyby: {errs}).");
                        return;
                    }
                }
                if awaiting_confirm && ui.small_button("Zrušit").clicked() {
                    self.confirm_perm_delete_action = None;
                }
            }
        });

        if self.cleaner_pairs.is_empty() {
            return;
        }
        if self.cleaner_idx >= self.cleaner_pairs.len() {
            self.cleaner_idx = self.cleaner_pairs.len() - 1;
        }
        let pair = self.cleaner_pairs[self.cleaner_idx].clone();

        // Ovládací lišta aktuálního páru
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(self.cleaner_idx > 0, egui::Button::new("◀"))
                .clicked()
            {
                self.cleaner_idx -= 1;
            }
            ui.label(
                RichText::new(format!(
                    "Pár {} / {}  —  {}",
                    self.cleaner_idx + 1,
                    self.cleaner_pairs.len(),
                    pair.match_type
                ))
                .strong(),
            );
            if ui
                .add_enabled(
                    self.cleaner_idx + 1 < self.cleaner_pairs.len(),
                    egui::Button::new("▶"),
                )
                .clicked()
            {
                self.cleaner_idx += 1;
            }

            ui.separator();
            let single_del_lbl = if recycle {
                "🗑 Do Koše duplikát [D]"
            } else {
                "🗑 Trvale smazat duplikát [D]"
            };
            let del_btn = egui::Button::new(
                RichText::new(single_del_lbl)
                    .color(Color32::WHITE)
                    .strong(),
            )
            .fill(Color32::from_rgb(185, 28, 28));
            if ui.add(del_btn).clicked() {
                act_dup = true;
            }
            if ui.button("📦 Oddělit duplikát bokem [M]").clicked() {
                act_aside = true;
            }
            if ui.button("🔄 Smazat originál [O]").clicked() {
                act_orig = true;
            }
            if ui.button("✅ Ponechat oba [K]").clicked() {
                act_keep = true;
            }
            ui.separator();
            ui.label(RichText::new(pair.recommendation()).color(Color32::from_rgb(37, 99, 235)));
        });

        // Přímá volba kliknutím na fotku: přepínač, co udělat s druhou (nevybranou) fotkou
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new("👆 Rychlý výběr: klikněte přímo na fotku, kterou chcete NECHAT — druhá se:")
                    .strong(),
            );
            if ui
                .selectable_value(
                    &mut self.settings.cleaner_click_discard_mode,
                    "aside".to_string(),
                    "📦 oddělí bokem (_Vyřazené)",
                )
                .on_hover_text("Bezpečný režim: nevybraná fotka z páru se nesmaže, ale odloží do _Vyřazené\\Duplikáty")
                .changed()
            {
                self.save_settings();
            }
            let del_mode_lbl = if recycle {
                "🗑 přesune do Koše"
            } else {
                "🗑 trvale smaže"
            };
            if ui
                .selectable_value(
                    &mut self.settings.cleaner_click_discard_mode,
                    "delete".to_string(),
                    del_mode_lbl,
                )
                .on_hover_text("Nevybraná fotka z páru se rovnou odstraní podle nastavení Koše výše")
                .changed()
            {
                self.save_settings();
            }
            ui.weak("(klávesy: [1] = nechat levou, [2] = nechat pravou, pravé tlačítko = detail 1:1)");
        });

        ui.add_space(2.0);

        let discard_verb = if self.settings.cleaner_click_discard_mode == "delete" {
            if recycle {
                "druhá půjde do Koše"
            } else {
                "druhá se trvale smaže"
            }
        } else {
            "druhá se oddělí do _Vyřazené"
        };
        let left_hint = format!("👆 Klikni = NECHAT tuto [1] ({discard_verb})");
        let right_hint = format!("👆 Klikni = NECHAT tuto [2] ({discard_verb})");

        let mut open_dup_in_viewer: Option<PathBuf> = None;
        let avail_h = (ui.available_height() - 115.0).max(150.0);
        ui.columns(2, |cols| {
            let (keep_l, view_l) = render_cleaner_card(
                &mut cols[0],
                ctx,
                &mut self.thumbs,
                "✅ ORIGINÁL (doporučeno nechat — lepší kvalita / ostrost)",
                Color32::from_rgb(21, 128, 61),
                &pair.original_path,
                pair.orig_size,
                pair.orig_res,
                pair.orig_dt,
                &pair.orig_camera,
                avail_h,
                Some(&left_hint),
            );
            if keep_l {
                clicked_keep_left = true;
            }
            if view_l {
                open_dup_in_viewer = Some(pair.original_path.clone());
            }

            let (keep_r, view_r) = render_cleaner_card(
                &mut cols[1],
                ctx,
                &mut self.thumbs,
                "⚠ DUPLIKÁT (nebo klikněte sem, pokud chcete nechat tuto)",
                Color32::from_rgb(180, 83, 9),
                &pair.duplicate_path,
                pair.dup_size,
                pair.dup_res,
                pair.dup_dt,
                &pair.dup_camera,
                avail_h,
                Some(&right_hint),
            );
            if keep_r {
                clicked_keep_right = true;
            }
            if view_r {
                open_dup_in_viewer = Some(pair.duplicate_path.clone());
            }
        });

        if let Some(vp) = open_dup_in_viewer {
            if vp.exists() && is_photo_ext(&ext_lower(&vp)) {
                self.viewer.open_file(&vp, ctx);
                self.tab = ActiveTab::Viewer;
                return;
            }
        }

        if clicked_keep_left {
            if self.settings.cleaner_click_discard_mode == "delete" {
                act_dup = true;
            } else {
                act_aside = true;
            }
        } else if clicked_keep_right {
            if self.settings.cleaner_click_discard_mode == "delete" {
                act_orig = true;
            } else {
                act_aside_orig = true;
            }
        }

        if act_dup {
            match action_delete_duplicate(&pair, recycle) {
                Ok(()) => {
                    self.cleaner_pairs.remove(self.cleaner_idx);
                    self.cleaner_scored_photos.retain(|it| it.path.exists());
                    self.cleaner_status = "Ponechána levá fotka (pravý duplikát odstraněn).".to_string();
                }
                Err(e) => self.cleaner_status = format!("Chyba: {e}"),
            }
        } else if act_aside {
            match action_separate_file_aside(
                &pair.duplicate_path,
                pair.dup_root.as_deref(),
                aside_opt.as_deref(),
                "Duplikáty",
                multi_roots,
            ) {
                Ok(dst) => {
                    self.cleaner_pairs.remove(self.cleaner_idx);
                    self.cleaner_scored_photos.retain(|it| it.path.exists());
                    self.cleaner_status =
                        format!("Ponechána levá fotka (druhá oddělena do {}).", dst.display());
                }
                Err(e) => self.cleaner_status = format!("Chyba: {e}"),
            }
        } else if act_orig || act_aside_orig {
            let old_orig_key = norm_path_key(&pair.original_path);
            let old_dup_key = norm_path_key(&pair.duplicate_path);
            let res = if act_aside_orig {
                action_separate_original_aside(&pair, aside_opt.as_deref(), multi_roots)
                    .map(|(sep_dst, surv)| {
                        (
                            surv,
                            format!(
                                "Ponechána pravá fotka (původní levá oddělena do {}).",
                                sep_dst.display()
                            ),
                        )
                    })
            } else {
                action_delete_original(&pair, recycle).map(|surv| {
                    (
                        surv,
                        "Ponechána pravá fotka (původní levá odstraněna).".to_string(),
                    )
                })
            };

            match res {
                Ok((surviving_orig, msg)) => {
                    self.cleaner_pairs.remove(self.cleaner_idx);
                    // Pokud byl původní originál sdílený ještě s dalšími kopiemi (3+ duplikáty), přesměrovat je na nově vybranou fotku!
                    for rem in &mut self.cleaner_pairs {
                        if norm_path_key(&rem.original_path) == old_orig_key {
                            rem.original_path = surviving_orig.clone();
                            rem.orig_root = pair.dup_root.clone();
                            rem.orig_size = pair.dup_size;
                            rem.orig_res = pair.dup_res;
                            rem.orig_dt = pair.dup_dt;
                            rem.orig_camera = pair.dup_camera.clone();
                        }
                    }
                    for sc in &mut self.cleaner_scored_photos {
                        if norm_path_key(&sc.path) == old_dup_key {
                            sc.path = surviving_orig.clone();
                        }
                    }
                    self.cleaner_scored_photos.retain(|it| it.path.exists());
                    self.cleaner_status = msg;
                }
                Err(e) => self.cleaner_status = format!("Chyba: {e}"),
            }
        } else if act_keep {
            match action_keep_both(&pair) {
                Ok(_) => {
                    self.cleaner_pairs.remove(self.cleaner_idx);
                    self.cleaner_status = "Oba soubory ponechány.".to_string();
                }
                Err(e) => self.cleaner_status = format!("Chyba: {e}"),
            }
        }
    }

    fn show_cleaner_blurry_pane(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let blur_cnt = self.active_blurry_count();
        if blur_cnt == 0 {
            ui.vertical_centered(|ui| {
                ui.add_space(24.0);
                if self.cleaner_scored_photos.is_empty() {
                    ui.label(
                        RichText::new(
                            "Zatím žádné ohodnocené fotky. Klikněte nahoře na „Jen prohledat“ nebo „Prohledat a rovnou oddělit bokem“.",
                        )
                        .size(15.0)
                        .weak(),
                    );
                } else {
                    let worst = self.cleaner_scored_photos[0].sharpness;
                    ui.label(
                        RichText::new(format!(
                            "Pod aktuálním prahem {:.0} nejsou žádné fotky (nejnižší naměřená ostrost ve složce je {worst:.1}).",
                            self.settings.cleaner_blur_threshold
                        ))
                        .size(15.0),
                    );
                    ui.add_space(8.0);
                    let pick_n = self.cleaner_scored_photos.len().min(30);
                    if ui
                        .button(
                            RichText::new(format!(
                                "🎯 Nastavit práh automaticky na {pick_n} nejvíce rozmazaných fotek ve složce"
                            ))
                            .strong(),
                        )
                        .clicked()
                    {
                        let target_sh = self.cleaner_scored_photos[pick_n - 1].sharpness;
                        self.settings.cleaner_blur_threshold = (target_sh + 1.0).ceil();
                        self.cleaner_blur_idx = 0;
                    }
                }
            });
            return;
        }

        if self.cleaner_blur_idx >= blur_cnt {
            self.cleaner_blur_idx = blur_cnt - 1;
        }

        let multi_roots = self.settings.cleaner_dirs.len() > 1;
        let aside_opt = self.custom_aside_path();
        let recycle = self.settings.cleaner_use_recycle_bin;

        // Klávesové zkratky pro procházení rozmazaných fotek
        let mut act_del = false;
        let mut act_aside = false;
        let mut act_keep = false;
        if !ctx.wants_keyboard_input() && !self.is_running {
            ctx.input(|i| {
                if (i.key_pressed(egui::Key::ArrowLeft) || i.key_pressed(egui::Key::ArrowUp))
                    && self.cleaner_blur_idx > 0
                {
                    self.cleaner_blur_idx -= 1;
                }
                if (i.key_pressed(egui::Key::ArrowRight) || i.key_pressed(egui::Key::ArrowDown))
                    && self.cleaner_blur_idx + 1 < blur_cnt
                {
                    self.cleaner_blur_idx += 1;
                }
                if i.key_pressed(egui::Key::D) || i.key_pressed(egui::Key::Delete) {
                    act_del = true;
                }
                if i.key_pressed(egui::Key::M) {
                    act_aside = true;
                }
                if i.key_pressed(egui::Key::K) {
                    act_keep = true;
                }
            });
        }

        let corrupt_cnt = self.cleaner_scored_photos[..blur_cnt]
            .iter()
            .filter(|p| p.is_corrupt)
            .count();

        // Hromadná lišta pro rozmazané a poškozené fotky
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Hromadně:").strong());
            if ui
                .button(
                    RichText::new(format!(
                        "📦 Oddělit všechny rozmazané/vadné bokem ({blur_cnt})"
                    ))
                    .strong(),
                )
                .clicked()
            {
                let active: Vec<BlurryPhotoItem> =
                    self.cleaner_scored_photos.drain(..blur_cnt).collect();
                let mut moved_total = 0usize;
                let mut errs_total = 0usize;
                for it in active {
                    let cat = if it.is_corrupt {
                        "Poškozené"
                    } else {
                        "Rozmazané"
                    };
                    match action_separate_file_aside(
                        &it.path,
                        Some(&it.root_dir),
                        aside_opt.as_deref(),
                        cat,
                        multi_roots,
                    ) {
                        Ok(_) => moved_total += 1,
                        Err(_) => errs_total += 1,
                    }
                }
                // Odebrat případné smazané/přesunuté položky i ze seznamu duplikátů
                self.cleaner_pairs
                    .retain(|p| p.duplicate_path.exists() && p.original_path.exists());
                self.cleaner_blur_idx = 0;
                self.cleaner_status = format!(
                    "Odděleno bokem {moved_total} rozmazaných/vadných fotek (chyby: {errs_total})."
                );
                return;
            }

            if corrupt_cnt > 0
                && corrupt_cnt < blur_cnt
                && ui
                    .button(format!("📦 Oddělit jen poškozené ({corrupt_cnt})"))
                    .clicked()
            {
                let mut to_move = Vec::with_capacity(corrupt_cnt);
                let mut kept = Vec::with_capacity(self.cleaner_scored_photos.len());
                for it in self.cleaner_scored_photos.drain(..) {
                    if it.is_corrupt {
                        to_move.push((it.path, Some(it.root_dir)));
                    } else {
                        kept.push(it);
                    }
                }
                self.cleaner_scored_photos = kept;
                let (moved, errs, _) = action_separate_files_bulk(
                    &to_move,
                    aside_opt.as_deref(),
                    "Poškozené",
                    multi_roots,
                );
                self.cleaner_blur_idx = 0;
                self.cleaner_status =
                    format!("Odděleno bokem {moved} poškozených souborů (chyby: {errs}).");
                return;
            }

            ui.separator();

            let awaiting_confirm = !recycle && self.confirm_perm_delete_action == Some("all_blurry");
            let bulk_blur_lbl = if recycle {
                format!("🗑 Do Koše: všechny rozmazané/vadné ({blur_cnt})")
            } else if awaiting_confirm {
                format!("⚠ POTVRDIT trvalé smazání rozmazaných/vadných ({blur_cnt})!")
            } else {
                format!("⚠ Trvale smazat všechny rozmazané/vadné ({blur_cnt})")
            };
            if ui
                .button(RichText::new(bulk_blur_lbl).color(Color32::from_rgb(185, 28, 28)).strong())
                .clicked()
            {
                if !recycle && !awaiting_confirm {
                    self.confirm_perm_delete_action = Some("all_blurry");
                } else {
                    self.confirm_perm_delete_action = None;
                    let active: Vec<PathBuf> = self
                        .cleaner_scored_photos
                        .drain(..blur_cnt)
                        .map(|it| it.path)
                        .collect();
                    let (del_cnt, errs) = action_delete_files_bulk(&active, recycle);
                    self.cleaner_pairs
                        .retain(|p| p.duplicate_path.exists() && p.original_path.exists());
                    self.cleaner_blur_idx = 0;
                    self.cleaner_status = format!(
                        "Odstraněno {del_cnt} rozmazaných/vadných fotek (chyby: {errs})."
                    );
                    return;
                }
            }
            if awaiting_confirm && ui.small_button("Zrušit").clicked() {
                self.confirm_perm_delete_action = None;
            }
        });

        let blur_cnt = self.active_blurry_count();
        if blur_cnt == 0 {
            return;
        }
        if self.cleaner_blur_idx >= blur_cnt {
            self.cleaner_blur_idx = blur_cnt - 1;
        }

        let current_item = self.cleaner_scored_photos[self.cleaner_blur_idx].clone();
        let mut open_viewer_path: Option<PathBuf> = None;

        if act_del {
            let (del_cnt, _) = action_delete_files_bulk(&[current_item.path.clone()], recycle);
            if del_cnt > 0 {
                self.cleaner_scored_photos.remove(self.cleaner_blur_idx);
                self.cleaner_pairs
                    .retain(|p| p.duplicate_path.exists() && p.original_path.exists());
                self.cleaner_status = "Rozmazaná fotka odstraněna.".to_string();
                return;
            }
        } else if act_aside {
            let cat = if current_item.is_corrupt {
                "Poškozené"
            } else {
                "Rozmazané"
            };
            match action_separate_file_aside(
                &current_item.path,
                Some(&current_item.root_dir),
                aside_opt.as_deref(),
                cat,
                multi_roots,
            ) {
                Ok(dst) => {
                    self.cleaner_scored_photos.remove(self.cleaner_blur_idx);
                    self.cleaner_pairs
                        .retain(|p| p.duplicate_path.exists() && p.original_path.exists());
                    self.cleaner_status = format!("Fotka oddělena do {}", dst.display());
                    return;
                }
                Err(e) => self.cleaner_status = format!("Chyba: {e}"),
            }
        } else if act_keep {
            self.cleaner_scored_photos.remove(self.cleaner_blur_idx);
            self.cleaner_status = "Fotka ponechána (vyřazena ze seznamu rozmazaných).".to_string();
            return;
        }

        ui.add_space(4.0);

        // Levý seznam seřazený od nejvíce rozmazané fotky + pravý velký GPU náhled
        egui::SidePanel::left("blurry_list_panel")
            .resizable(true)
            .default_width(320.0)
            .min_width(230.0)
            .show_inside(ui, |ui| {
                ui.label(
                    RichText::new("Seřazeno od nejhorší ostrosti:")
                        .strong()
                        .small(),
                );
                TableBuilder::new(ui)
                    .striped(true)
                    .resizable(true)
                    .sense(egui::Sense::click())
                    .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                    .column(Column::initial(72.0).at_least(58.0))
                    .column(Column::remainder().at_least(120.0))
                    .header(22.0, |mut h| {
                        h.col(|ui| {
                            ui.strong("Ostrost");
                        });
                        h.col(|ui| {
                            ui.strong("Soubor");
                        });
                    })
                    .body(|body| {
                        body.rows(22.0, blur_cnt, |mut row| {
                            let r_idx = row.index();
                            let it = &self.cleaner_scored_photos[r_idx];
                            row.set_selected(self.cleaner_blur_idx == r_idx);

                            row.col(|ui| {
                                if it.is_corrupt {
                                    ui.label(
                                        RichText::new("Vadný")
                                            .color(Color32::from_rgb(185, 28, 28))
                                            .strong(),
                                    );
                                } else {
                                    let col = if it.sharpness < 20.0 {
                                        Color32::from_rgb(185, 28, 28)
                                    } else {
                                        Color32::from_rgb(180, 83, 9)
                                    };
                                    ui.label(
                                        RichText::new(format!("{:.1}", it.sharpness))
                                            .color(col)
                                            .strong(),
                                    );
                                }
                            });
                            row.col(|ui| {
                                let fname = it
                                    .path
                                    .file_name()
                                    .map(|n| n.to_string_lossy().to_string())
                                    .unwrap_or_default();
                                ui.label(fname);
                            });

                            let resp = row.response();
                            if resp.clicked() {
                                self.cleaner_blur_idx = r_idx;
                            }
                            if resp.double_clicked() && !it.is_corrupt && it.path.exists() {
                                open_viewer_path = Some(it.path.clone());
                            }
                        });
                    });
            });

        // Pravý panel s velkým GPU náhledem vybrané rozmazané fotky
        ui.vertical(|ui| {
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add_enabled(self.cleaner_blur_idx > 0, egui::Button::new("◀"))
                    .clicked()
                {
                    self.cleaner_blur_idx -= 1;
                }
                ui.label(
                    RichText::new(format!("{} / {blur_cnt}", self.cleaner_blur_idx + 1)).strong(),
                );
                if ui
                    .add_enabled(
                        self.cleaner_blur_idx + 1 < blur_cnt,
                        egui::Button::new("▶"),
                    )
                    .clicked()
                {
                    self.cleaner_blur_idx += 1;
                }

                ui.separator();
                let blur_del_lbl = if recycle {
                    "🗑 Do Koše [D / Del]"
                } else {
                    "🗑 Trvale smazat [D / Del]"
                };
                let del_btn = egui::Button::new(
                    RichText::new(blur_del_lbl)
                        .color(Color32::WHITE)
                        .strong(),
                )
                .fill(Color32::from_rgb(185, 28, 28));
                if ui.add(del_btn).clicked() {
                    let (del_cnt, _) =
                        action_delete_files_bulk(&[current_item.path.clone()], recycle);
                    if del_cnt > 0 {
                        self.cleaner_scored_photos.remove(self.cleaner_blur_idx);
                        self.cleaner_pairs
                            .retain(|p| p.duplicate_path.exists() && p.original_path.exists());
                        self.cleaner_status = "Fotka odstraněna.".to_string();
                        return;
                    }
                }
                if ui.button("📦 Oddělit bokem [M]").clicked() {
                    let cat = if current_item.is_corrupt {
                        "Poškozené"
                    } else {
                        "Rozmazané"
                    };
                    if let Ok(dst) = action_separate_file_aside(
                        &current_item.path,
                        Some(&current_item.root_dir),
                        aside_opt.as_deref(),
                        cat,
                        multi_roots,
                    ) {
                        self.cleaner_scored_photos.remove(self.cleaner_blur_idx);
                        self.cleaner_pairs
                            .retain(|p| p.duplicate_path.exists() && p.original_path.exists());
                        self.cleaner_status = format!("Fotka oddělena do {}", dst.display());
                        return;
                    }
                }
                if ui.button("✅ Ponechat (je v pořádku) [K]").clicked() {
                    self.cleaner_scored_photos.remove(self.cleaner_blur_idx);
                    return;
                }
                if !current_item.is_corrupt
                    && current_item.path.exists()
                    && ui
                        .button("🔍 Detail 1:1 v Prohlížeči")
                        .on_hover_text("Otevře fotku ve vestavěném GPU prohlížeči s přiblížením kolečkem myši")
                        .clicked()
                {
                    open_viewer_path = Some(current_item.path.clone());
                }
            });

            let badge = if current_item.is_corrupt {
                "⚠️ POŠKOZENÝ / NEČITELNÝ SOUBOR".to_string()
            } else if current_item.sharpness < 20.0 {
                format!("🔴 Silně rozmazaná fotka (ostrost {:.1})", current_item.sharpness)
            } else {
                format!("🟠 Neostrá fotka (ostrost {:.1})", current_item.sharpness)
            };

            let avail_h = (ui.available_height() - 95.0).max(150.0);
            let (_, view_blur) = render_cleaner_card(
                ui,
                ctx,
                &mut self.thumbs,
                &badge,
                if current_item.is_corrupt || current_item.sharpness < 20.0 {
                    Color32::from_rgb(185, 28, 28)
                } else {
                    Color32::from_rgb(180, 83, 9)
                },
                &current_item.path,
                current_item.file_size,
                current_item.res,
                current_item.capture_dt,
                &current_item.camera,
                avail_h,
                None,
            );
            if view_blur && !current_item.is_corrupt && current_item.path.exists() {
                open_viewer_path = Some(current_item.path.clone());
            }
        });

        if let Some(p) = open_viewer_path {
            self.viewer.open_file(&p, ctx);
            self.tab = ActiveTab::Viewer;
        }
    }

    fn show_subfolder_modal(&mut self, ctx: &egui::Context) {
        let Some(mut modal) = self.subfolder_modal.take() else {
            return;
        };
        let mut keep_open = true;
        let mut confirm = false;

        egui::Window::new("🗂 Vyberte podsložky k přidání")
            .collapsible(false)
            .resizable(true)
            .default_size([520.0, 420.0])
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.label(
                    RichText::new(format!("Nadřazená složka: {}", modal.parent_dir.display()))
                        .strong(),
                );
                ui.horizontal(|ui| {
                    if ui.button("Vybrat vše").clicked() {
                        for e in &mut modal.entries {
                            e.2 = true;
                        }
                    }
                    if ui.button("Zrušit výběr").clicked() {
                        for e in &mut modal.entries {
                            e.2 = false;
                        }
                    }
                });
                ui.separator();
                egui::ScrollArea::vertical()
                    .max_height(280.0)
                    .show(ui, |ui| {
                        for (_, name, checked) in &mut modal.entries {
                            ui.checkbox(checked, name.as_str());
                        }
                    });
                ui.separator();
                let sel_cnt = modal.entries.iter().filter(|e| e.2).count();
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(
                            sel_cnt > 0,
                            egui::Button::new(
                                RichText::new(format!("➕ Přidat vybrané ({sel_cnt})")).strong(),
                            ),
                        )
                        .clicked()
                    {
                        confirm = true;
                        keep_open = false;
                    }
                    if ui.button("Zavřít").clicked() {
                        keep_open = false;
                    }
                });
            });

        if confirm {
            for (path, _, checked) in modal.entries {
                if checked {
                    self.add_source_folder(path);
                }
            }
        } else if keep_open {
            self.subfolder_modal = Some(modal);
        }
    }
}

impl eframe::App for FotoTridicApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_worker_events();
        self.thumbs.poll(ctx);
        self.handle_drag_and_drop(ctx);

        egui::TopBottomPanel::top("top_nav_panel")
            .frame(
                egui::Frame::side_top_panel(&ctx.style())
                    .inner_margin(egui::Margin::symmetric(12.0, 8.0)),
            )
            .show(ctx, |ui| {
                self.show_top_bar(ui, ctx);
            });

        if self.tab != ActiveTab::Viewer && self.tab != ActiveTab::Cleaner {
            egui::TopBottomPanel::bottom("bottom_action_panel")
                .frame(
                    egui::Frame::side_top_panel(&ctx.style())
                        .inner_margin(egui::Margin::symmetric(12.0, 8.0)),
                )
                .show(ctx, |ui| {
                    self.show_bottom_bar(ui, ctx);
                });
        }

        egui::CentralPanel::default()
            .frame(
                egui::Frame::central_panel(&ctx.style())
                    .inner_margin(egui::Margin::symmetric(12.0, 8.0)),
            )
            .show(ctx, |ui| match self.tab {
                ActiveTab::Basic => self.show_tab_basic(ui, ctx),
                ActiveTab::Smart => self.show_tab_smart(ui),
                ActiveTab::Results => self.show_tab_results(ui, ctx),
                ActiveTab::Cleaner => self.show_tab_cleaner(ui, ctx),
                ActiveTab::Viewer => {
                    let dest_p = PathBuf::from(self.dest_dir_text.trim());
                    let shortcut = if dest_p.as_os_str().is_empty() {
                        None
                    } else {
                        Some(dest_p.as_path())
                    };
                    let mut extra_roots = self.settings.config.source_dirs.clone();
                    for cd in &self.settings.cleaner_dirs {
                        if !extra_roots.iter().any(|p| norm_path_key(p) == norm_path_key(cd)) {
                            extra_roots.push(cd.clone());
                        }
                    }
                    self.viewer
                        .show_ui(ui, ctx, shortcut, &extra_roots, true);
                }
            });

        self.show_subfolder_modal(ctx);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.save_settings();
    }
}

fn combo_choice(
    ui: &mut egui::Ui,
    id: &str,
    current: &mut String,
    options: &[(&str, &str)],
) {
    let selected_label = options
        .iter()
        .find(|(k, _)| *k == current.as_str())
        .map(|(_, v)| *v)
        .unwrap_or(current.as_str());

    egui::ComboBox::from_id_salt(id)
        .selected_text(selected_label)
        .width(260.0)
        .show_ui(ui, |ui| {
            for (k, lbl) in options {
                ui.selectable_value(current, (*k).to_string(), *lbl);
            }
        });
}

fn status_badge(item: &PlannedItem) -> (&'static str, Color32) {
    match item.status.as_str() {
        "done" => ("✓ Hotovo", Color32::from_rgb(21, 128, 61)),
        "planned" => ("Originál", Color32::from_rgb(22, 101, 52)),
        "duplicate" => match item.duplicate_type {
            Some(MatchType::Visual) => ("Duplikát (podob.)", Color32::from_rgb(180, 83, 9)),
            _ => ("Duplikát (přesný)", Color32::from_rgb(180, 83, 9)),
        },
        "skipped_dup" => ("Přeskočený dup.", Color32::from_rgb(161, 98, 7)),
        "already_in_dest" => ("Už v cíli", Color32::from_rgb(37, 99, 235)),
        "other_file" => ("Ostatní soubor", Color32::from_rgb(100, 116, 139)),
        "corrupt" => ("Poškozený", Color32::from_rgb(185, 28, 28)),
        "filtered" => ("Vyfiltrováno", Color32::from_rgb(113, 113, 122)),
        "error" => ("Chyba", Color32::from_rgb(220, 38, 38)),
        _ => ("Plán", Color32::GRAY),
    }
}

#[allow(clippy::too_many_arguments)]
fn render_cleaner_card(
    ui: &mut egui::Ui,
    ctx: &egui::Context,
    thumbs: &mut AsyncThumbCache,
    title: &str,
    accent: Color32,
    path: &Path,
    size_bytes: u64,
    res: (u32, u32),
    dt: Option<NaiveDateTime>,
    camera: &str,
    img_area_h: f32,
    click_to_keep_hint: Option<&str>,
) -> (bool, bool) {
    let mut clicked_keep = false;
    let mut open_viewer = false;

    egui::Frame::group(ui.style())
        .stroke(Stroke::new(1.5_f32, accent))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(title).color(accent).strong());
                if is_photo_ext(&ext_lower(path)) && path.exists() {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .small_button("🔍 1:1")
                            .on_hover_text("Otevřít v Prohlížeči fotek s přiblížením kolečkem (nebo klikněte pravým tlačítkem na fotku)")
                            .clicked()
                        {
                            open_viewer = true;
                        }
                    });
                }
            });

            let avail_w = ui.available_width().max(120.0);
            let (rect, resp) =
                ui.allocate_exact_size(Vec2::new(avail_w, img_area_h), egui::Sense::click());
            let painter = ui.painter_at(rect);
            painter.rect_filled(rect, 4.0, Color32::from_rgb(22, 24, 29));

            if let Some((tex, _)) = thumbs.get_or_request(path, ctx) {
                let tsize = tex.size_vec2();
                let scale = ((rect.width() - 8.0) / tsize.x)
                    .min((rect.height() - 8.0) / tsize.y)
                    .min(1.0);
                let draw_rect = egui::Rect::from_center_size(rect.center(), tsize * scale);
                painter.image(
                    tex.id(),
                    draw_rect,
                    egui::Rect::from_min_max(egui::Pos2::ZERO, egui::Pos2::new(1.0, 1.0)),
                    Color32::WHITE,
                );
            } else {
                painter.text(
                    rect.center(),
                    egui::Align2::CENTER_CENTER,
                    if is_photo_ext(&ext_lower(path)) {
                        "Načítám náhled…"
                    } else {
                        "Video / bez obrazového náhledu"
                    },
                    egui::FontId::proportional(14.0),
                    Color32::LIGHT_GRAY,
                );
            }

            if let Some(hint) = click_to_keep_hint {
                let is_hov = resp.hovered();
                if is_hov {
                    ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
                    painter.rect(
                        rect,
                        Rounding::same(4.0),
                        Color32::from_rgba_unmultiplied(34, 197, 94, 18),
                        Stroke::new(3.0_f32, Color32::from_rgb(34, 197, 94)),
                    );
                }

                let badge_text = if is_hov {
                    format!("✓ {hint}")
                } else {
                    "👆 Kliknutím NECHAT tuto fotku".to_string()
                };
                let galley = painter.layout_no_wrap(
                    badge_text,
                    egui::FontId::proportional(if is_hov { 13.5 } else { 12.0 }),
                    Color32::WHITE,
                );
                let pad = Vec2::new(10.0, 5.0);
                let bsize = galley.size() + pad * 2.0;
                let bpos = egui::Pos2::new(
                    rect.center().x - bsize.x * 0.5,
                    (rect.bottom() - bsize.y - 8.0).max(rect.top() + 4.0),
                );
                let brect = egui::Rect::from_min_size(bpos, bsize);
                painter.rect(
                    brect,
                    Rounding::same(6.0),
                    if is_hov {
                        Color32::from_rgba_unmultiplied(21, 128, 61, 235)
                    } else {
                        Color32::from_rgba_unmultiplied(15, 23, 42, 195)
                    },
                    Stroke::new(
                        1.0_f32,
                        if is_hov {
                            Color32::from_rgb(74, 222, 128)
                        } else {
                            Color32::from_rgba_unmultiplied(255, 255, 255, 45)
                        },
                    ),
                );
                painter.galley(bpos + pad, galley, Color32::WHITE);

                if resp.clicked() {
                    clicked_keep = true;
                }
                if resp.secondary_clicked() {
                    open_viewer = true;
                }
            } else if resp.double_clicked() || resp.secondary_clicked() {
                open_viewer = true;
            }

            let fname = path
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            ui.label(RichText::new(fname).strong());
            let mb = (size_bytes as f64) / (1024.0 * 1024.0);
            let dt_s = dt
                .map(|d| d.format("%d.%m.%Y %H:%M:%S").to_string())
                .unwrap_or_else(|| "Neznámé datum".to_string());
            ui.small(format!(
                "Rozlišení: {} × {} px  |  Velikost: {mb:.2} MB  |  Datum: {dt_s}",
                res.0, res.1
            ));
            if !camera.is_empty() {
                ui.small(format!("Fotoaparát: {camera}"));
            }
            ui.small(path.to_string_lossy());
        });

    (clicked_keep, open_viewer)
}

fn configure_czech_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();

    for cand in [
        r"C:\Windows\Fonts\segoeui.ttf",
        r"C:\Windows\Fonts\arial.ttf",
    ] {
        if let Ok(bytes) = fs::read(cand) {
            fonts
                .font_data
                .insert("win_sans".to_owned(), FontData::from_owned(bytes).into());
            if let Some(fam) = fonts.families.get_mut(&FontFamily::Proportional) {
                fam.insert(0, "win_sans".to_owned());
            }
            break;
        }
    }

    if let Ok(bytes) = fs::read(r"C:\Windows\Fonts\consola.ttf") {
        fonts
            .font_data
            .insert("win_mono".to_owned(), FontData::from_owned(bytes).into());
        if let Some(fam) = fonts.families.get_mut(&FontFamily::Monospace) {
            fam.insert(0, "win_mono".to_owned());
        }
    }

    ctx.set_fonts(fonts);
}

fn apply_visual_theme(ctx: &egui::Context, dark_mode: bool) {
    let mut visuals = if dark_mode {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
    };
    visuals.widgets.noninteractive.rounding = Rounding::same(6.0);
    visuals.widgets.inactive.rounding = Rounding::same(6.0);
    visuals.widgets.hovered.rounding = Rounding::same(6.0);
    visuals.widgets.active.rounding = Rounding::same(6.0);
    ctx.set_visuals(visuals);

    let mut style = (*ctx.style()).clone();
    style.spacing.item_spacing = Vec2::new(8.0, 6.0);
    style.spacing.button_padding = Vec2::new(10.0, 5.0);
    ctx.set_style(style);
}

fn load_settings_from_disk() -> AppSettings {
    let p = FotoTridicApp::settings_file_path();
    if let Ok(txt) = fs::read_to_string(p) {
        if let Ok(s) = serde_json::from_str::<AppSettings>(&txt) {
            return s;
        }
    }
    AppSettings::default()
}
