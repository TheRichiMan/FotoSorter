//! Vestavěný GPU-akcelerovaný Prohlížeč fotek (OpenGL textury, asynchronní SIMD/WIC dekodér s LRU cache a prefetchem,
//! zoom kolečkem ke kurzoru, posun tažením, rotace, EXIF HUD a mazání do Koše Windows).

use std::collections::{HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

use eframe::egui::{self, Color32, ColorImage, Pos2, Rect, RichText, Sense, Stroke, TextureHandle, TextureOptions, Vec2};
use image::RgbaImage;

use crate::geocoder::OfflineGeocoder;
use crate::metadata::{ext_lower, extract_metadata, is_photo_ext, MediaMetadata};
use crate::smart_features::norm_path_key;
use crate::wic_win32::{decode_rgba_for_viewer, send_to_recycle_bin};

const MAX_CACHE_ENTRIES: usize = 6;
const VIEWER_DECODE_MAX_SIDE: u32 = 2560;

struct DecodedPayload {
    path: PathBuf,
    rgba: Option<RgbaImage>,
    orig_dims: (u32, u32),
    meta: MediaMetadata,
    location_text: Option<String>,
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

pub struct PhotoViewerState {
    pub folder: Option<PathBuf>,
    pub files: Vec<PathBuf>,
    pub index: usize,
    pub fit_mode: bool,
    pub zoom: f32,
    pub pan: Vec2,
    pub rotation_steps: u8,
    pub show_exif_hud: bool,
    pub status_msg: String,

    cache: VecDeque<CachedPhoto>,
    failed_keys: HashSet<String>,
    pending_keys: HashSet<String>,
    req_tx: Sender<(PathBuf, egui::Context)>,
    res_rx: Receiver<DecodedPayload>,
}

impl Default for PhotoViewerState {
    fn default() -> Self {
        Self::new()
    }
}

impl PhotoViewerState {
    pub fn new() -> Self {
        let (req_tx, req_rx) = mpsc::channel::<(PathBuf, egui::Context)>();
        let (res_tx, res_rx) = mpsc::channel::<DecodedPayload>();

        thread::spawn(move || {
            let geocoder = OfflineGeocoder::new();
            while let Ok((path, ctx)) = req_rx.recv() {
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
                });
                ctx.request_repaint();
            }
        });

        Self {
            folder: None,
            files: Vec::new(),
            index: 0,
            fit_mode: true,
            zoom: 1.0,
            pan: Vec2::ZERO,
            rotation_steps: 0,
            show_exif_hud: true,
            status_msg: String::new(),
            cache: VecDeque::with_capacity(MAX_CACHE_ENTRIES),
            failed_keys: HashSet::new(),
            pending_keys: HashSet::new(),
            req_tx,
            res_rx,
        }
    }

    /// Rekurzivně (nebo v dané složce a podsložkách do rozumného limitu) načte fotky pro plynulé prohlížení.
    fn collect_photos_from_dir(dir: &Path) -> Vec<PathBuf> {
        let mut direct = Vec::new();
        if let Ok(rd) = fs::read_dir(dir) {
            for e in rd.flatten() {
                if e.file_type().map(|t| t.is_file()).unwrap_or(false) {
                    let p = e.path();
                    if is_photo_ext(&ext_lower(&p)) {
                        direct.push(p);
                    }
                }
            }
        }
        if !direct.is_empty() {
            direct.sort_by(|a, b| {
                a.file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_lowercase()
                    .cmp(
                        &b.file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .to_lowercase(),
                    )
            });
            return direct;
        }

        // Pokud kořenová složka obsahuje jen podsložky (např. cílový archiv 2024\05\...), projdeme podsložky!
        let mut nested = Vec::new();
        let mut stack = vec![dir.to_path_buf()];
        while let Some(cur) = stack.pop() {
            if nested.len() >= 25_000 {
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
                let p = e.path();
                if ft.is_dir() {
                    subdirs.push(p);
                } else if ft.is_file() && is_photo_ext(&ext_lower(&p)) {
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

        nested.sort_by(|a, b| {
            a.to_string_lossy()
                .to_lowercase()
                .cmp(&b.to_string_lossy().to_lowercase())
        });
        nested
    }

    pub fn open_folder(&mut self, dir: &Path, ctx: &egui::Context) {
        if !dir.exists() {
            self.status_msg = format!("Složka neexistuje: {}", dir.display());
            return;
        }
        self.folder = Some(dir.to_path_buf());
        self.files = Self::collect_photos_from_dir(dir);
        self.index = 0;
        self.reset_view();
        self.failed_keys.clear();
        if self.files.is_empty() {
            self.status_msg = "Ve vybrané složce nebyly nalezeny žádné podporované fotky.".to_string();
        } else {
            self.status_msg = format!("Načteno {} fotek.", self.files.len());
            self.ensure_current_and_neighbors_requested(ctx);
        }
    }

    pub fn open_file(&mut self, path: &Path, ctx: &egui::Context) {
        if !path.exists() {
            self.status_msg = format!("Soubor neexistuje: {}", path.display());
            return;
        }
        if let Some(parent) = path.parent() {
            self.folder = Some(parent.to_path_buf());
            let mut list = Self::collect_photos_from_dir(parent);
            let target_key = norm_path_key(path);
            let pos = list.iter().position(|p| norm_path_key(p) == target_key);
            if let Some(idx) = pos {
                self.files = list;
                self.index = idx;
            } else {
                list.insert(0, path.to_path_buf());
                self.files = list;
                self.index = 0;
            }
        } else {
            self.files = vec![path.to_path_buf()];
            self.index = 0;
        }
        self.reset_view();
        self.failed_keys.clear();
        self.status_msg.clear();
        self.ensure_current_and_neighbors_requested(ctx);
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
            return;
        }
        let len = self.files.len() as isize;
        let next = (self.index as isize + delta).rem_euclid(len) as usize;
        if next != self.index {
            self.index = next;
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

    fn ensure_current_and_neighbors_requested(&mut self, ctx: &egui::Context) {
        if self.files.is_empty() {
            return;
        }
        let cur = self.files[self.index].clone();
        self.request_decode(&cur, ctx);

        if self.files.len() > 1 {
            let next_i = (self.index + 1) % self.files.len();
            let next_p = self.files[next_i].clone();
            self.request_decode(&next_p, ctx);
        }
        if self.files.len() > 2 {
            let prev_i = (self.index + self.files.len() - 1) % self.files.len();
            let prev_p = self.files[prev_i].clone();
            self.request_decode(&prev_p, ctx);
        }
    }

    fn poll_decoded(&mut self, ctx: &egui::Context) {
        while let Ok(payload) = self.res_rx.try_recv() {
            let key = norm_path_key(&payload.path);
            self.pending_keys.remove(&key);

            if let Some(rgba) = payload.rgba {
                let cimg = rgba_to_color_image(&rgba, 0);
                let tex = ctx.load_texture(
                    format!("viewer:{key}"),
                    cimg,
                    TextureOptions::LINEAR,
                );
                self.cache.retain(|c| c.key != key);
                if self.cache.len() >= MAX_CACHE_ENTRIES {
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
    }

    fn delete_current_to_recycle_bin(&mut self, ctx: &egui::Context) {
        let Some(cur) = self.current_path().map(|p| p.to_path_buf()) else {
            return;
        };
        let fname = cur
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        match send_to_recycle_bin(&cur) {
            Ok(()) => {
                let key = norm_path_key(&cur);
                self.cache.retain(|c| c.key != key);
                self.files.remove(self.index);
                if self.index >= self.files.len() && !self.files.is_empty() {
                    self.index = self.files.len() - 1;
                }
                self.reset_view();
                self.status_msg = format!("Přesunuto do Koše Windows: {fname}");
                self.ensure_current_and_neighbors_requested(ctx);
            }
            Err(e) => {
                self.status_msg = format!("Chyba při přesunu do Koše: {e}");
            }
        }
    }

    pub fn show_ui(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        dest_dir_shortcut: Option<&Path>,
        show_folder_bar: bool,
    ) {
        self.poll_decoded(ctx);
        self.ensure_current_and_neighbors_requested(ctx);

        // Klávesové zkratky (pokud uživatel právě nepíše do textového pole)
        if !ctx.wants_keyboard_input() && !self.files.is_empty() {
            let (left, right, rot, info, fit, one, del) = ctx.input(|i| {
                (
                    i.key_pressed(egui::Key::ArrowLeft),
                    i.key_pressed(egui::Key::ArrowRight),
                    i.key_pressed(egui::Key::R),
                    i.key_pressed(egui::Key::I),
                    i.key_pressed(egui::Key::F) || i.key_pressed(egui::Key::Num0),
                    i.key_pressed(egui::Key::Num1),
                    i.key_pressed(egui::Key::Delete),
                )
            });
            if left {
                self.step_index(-1, ctx);
            }
            if right {
                self.step_index(1, ctx);
            }
            if rot {
                self.rotation_steps = (self.rotation_steps + 1) % 4;
            }
            if info {
                self.show_exif_hud = !self.show_exif_hud;
            }
            if fit {
                self.fit_mode = true;
                self.pan = Vec2::ZERO;
            }
            if one {
                self.fit_mode = false;
                self.zoom = 1.0;
                self.pan = Vec2::ZERO;
            }
            if del {
                self.delete_current_to_recycle_bin(ctx);
            }
        }

        // Horní ovládací lišta
        ui.horizontal_wrapped(|ui| {
            if show_folder_bar {
                if ui.button("📂 Otevřít složku…").clicked() {
                    if let Some(dir) = rfd::FileDialog::new()
                        .set_title("Vyberte složku s fotkami k prohlížení")
                        .pick_folder()
                    {
                        self.open_folder(&dir, ctx);
                    }
                }
                if ui.button("🖼 Otevřít fotku…").clicked() {
                    if let Some(file) = rfd::FileDialog::new()
                        .set_title("Vyberte fotku")
                        .pick_file()
                    {
                        self.open_file(&file, ctx);
                    }
                }
                if let Some(ddir) = dest_dir_shortcut {
                    if !ddir.as_os_str().is_empty() && ddir.exists() {
                        if ui
                            .button("🎯 Otevřít cíl třídění")
                            .on_hover_text(ddir.to_string_lossy())
                            .clicked()
                        {
                            self.open_folder(ddir, ctx);
                        }
                    }
                }
                ui.separator();
            }

            let has_files = !self.files.is_empty();
            if ui.add_enabled(has_files, egui::Button::new("◀ Předchozí")).clicked() {
                self.step_index(-1, ctx);
            }
            let counter_txt = if has_files {
                format!("{} / {}", self.index + 1, self.files.len())
            } else {
                "0 / 0".to_string()
            };
            ui.label(RichText::new(counter_txt).strong());
            if ui.add_enabled(has_files, egui::Button::new("Další ▶")).clicked() {
                self.step_index(1, ctx);
            }

            ui.separator();
            if ui.add_enabled(has_files, egui::Button::new("➖")).clicked() {
                self.fit_mode = false;
                self.zoom = (self.zoom / 1.25).clamp(0.05, 16.0);
            }
            if ui
                .selectable_label(self.fit_mode, "Přizpůsobit (F)")
                .clicked()
            {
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
                self.zoom = (self.zoom * 1.25).clamp(0.05, 16.0);
            }

            ui.separator();
            if ui
                .add_enabled(has_files, egui::Button::new("⟳ Otočit (R)"))
                .clicked()
            {
                self.rotation_steps = (self.rotation_steps + 1) % 4;
            }
            ui.toggle_value(&mut self.show_exif_hud, "ℹ EXIF (I)");

            if let Some(cur) = self.current_path().map(|p| p.to_path_buf()) {
                if ui
                    .button("📁 Průzkumník")
                    .on_hover_text("Zobrazit soubor v Průzkumníku Windows")
                    .clicked()
                {
                    let _ = std::process::Command::new("explorer.exe")
                        .arg(format!("/select,{}", cur.display()))
                        .spawn();
                }
                if ui
                    .button(RichText::new("🗑 Koš (Del)").color(Color32::from_rgb(185, 28, 28)))
                    .on_hover_text("Přesunout aktuální fotku do Koše Windows")
                    .clicked()
                {
                    self.delete_current_to_recycle_bin(ctx);
                }
            }

            if !self.status_msg.is_empty() {
                ui.separator();
                ui.label(RichText::new(&self.status_msg).italics());
            }
        });

        ui.add_space(4.0);

        // Hlavní GPU plátno prohlížeče
        let avail = ui.available_size_before_wrap();
        let canvas_size = Vec2::new(avail.x.max(100.0), (avail.y - 2.0).max(160.0));
        let (rect, resp) = ui.allocate_exact_size(canvas_size, Sense::click_and_drag());
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 6.0, Color32::from_rgb(18, 20, 24));

        if self.files.is_empty() {
            painter.text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                "Přetáhněte sem složku / fotku nebo klikněte na „Otevřít složku…“\nKolečko myši = Zoom ke kurzoru  |  Tažení = Posun  |  ←/→ = Navigace  |  R = Otočit  |  Del = Koš",
                egui::FontId::proportional(15.0),
                Color32::from_rgb(180, 188, 200),
            );
            return;
        }

        let cur_path = self.files[self.index].clone();
        let cur_key = norm_path_key(&cur_path);

        // Ujistíme se, že textura odpovídá aktuálnímu otočení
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

            // Dvojklik přepíná Fit <-> 1:1
            if resp.double_clicked() {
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

            // Zoom kolečkem myši centrovaný přesně pod kurzor!
            if resp.hovered() {
                let (scroll_y, pinch) = ui.input(|i| (i.raw_scroll_delta.y, i.zoom_delta()));
                if scroll_y.abs() > 0.1 || (pinch - 1.0).abs() > 0.001 {
                    let factor = (scroll_y * 0.0014).exp() * pinch;
                    let new_scale = (eff_scale * factor).clamp(0.04, 20.0);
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

            // Poloprůhledný EXIF HUD v levém dolním rohu
            if self.show_exif_hud {
                let fname = entry
                    .path
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default();
                let size_mb = (entry.meta.file_size as f64) / (1024.0 * 1024.0);
                let dt_str = entry
                    .meta
                    .capture_dt
                    .map(|d| d.format("%d.%m.%Y %H:%M:%S").to_string())
                    .unwrap_or_else(|| "Neznámé datum".to_string());
                let cam = entry.meta.camera_label();
                let zoom_pct = (eff_scale * 100.0).round() as i32;

                let mut lines = vec![
                    format!("{fname}"),
                    format!(
                        "{} × {} px  |  {size_mb:.2} MB  |  Zoom: {zoom_pct}%",
                        entry.orig_dims.0, entry.orig_dims.1
                    ),
                    format!("Datum: {dt_str} ({})", entry.meta.date_source),
                ];
                if !cam.is_empty() {
                    lines.push(format!("Fotoaparát: {cam}"));
                }
                if let Some(ref loc) = entry.location_text {
                    lines.push(format!("Místo: {loc}"));
                } else if let Some((lat, lon)) = entry.meta.gps {
                    lines.push(format!("GPS: {lat:.5}, {lon:.5}"));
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
                "Načítám fotku ve vysokém rozlišení…",
                egui::FontId::proportional(15.0),
                Color32::from_rgb(200, 208, 220),
            );
        }
    }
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
