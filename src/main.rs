#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use eframe::egui;
use fototridic::duplicates::dhash_from_gray;
use fototridic::geocoder::OfflineGeocoder;
use fototridic::gui::FotoTridicApp;
use fototridic::metadata::compute_laplacian_variance;
use fototridic::sorter::{PhotoSorter, SortConfig};

static APP_ICON_ICO: &[u8] = include_bytes!("../assets/fototridic.ico");

fn load_window_icon() -> Option<egui::IconData> {
    let img = image::load_from_memory(APP_ICON_ICO).ok()?.into_rgba8();
    let (w, h) = img.dimensions();
    Some(egui::IconData {
        rgba: img.into_raw(),
        width: w,
        height: h,
    })
}

fn run_self_test() -> i32 {
    let geocoder = OfflineGeocoder::new();
    let Some(loc) = geocoder.lookup(Some((50.0875, 14.4213))) else {
        eprintln!("SELF-TEST FAIL: Geocoder vratil None pro Prahu");
        return 1;
    };
    if loc.country_code != "CZ" || loc.city.is_empty() || loc.country.is_empty() {
        eprintln!("SELF-TEST FAIL: Neocekavany vysledek geokoderu: {loc:?}");
        return 1;
    }

    // Ověření SIMD/image pipeline (dHash + 2D Laplacián ostrost)
    let mut gray = image::GrayImage::new(64, 64);
    for y in 0..64u32 {
        for x in 0..64u32 {
            let v = if ((x / 8) + (y / 8)) % 2 == 0 { 220u8 } else { 30u8 };
            gray.put_pixel(x, y, image::Luma([v]));
        }
    }
    let dh = dhash_from_gray(&gray);
    let sharp = compute_laplacian_variance(&gray).unwrap_or(0.0);
    if dh == 0 || sharp <= 10.0 {
        eprintln!("SELF-TEST FAIL: Obrazova analyza selhala (dh={dh}, sharp={sharp})");
        return 1;
    }

    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."));
    let ok_file = exe_dir.join("_selftest_ok.txt");
    let report = format!(
        "OK | FotoTridic {} | {} - {} ({}) | sharp={:.1}\n",
        fototridic::version(),
        loc.country,
        loc.city,
        loc.country_code,
        sharp
    );
    if let Err(e) = fs::write(&ok_file, report) {
        eprintln!("SELF-TEST FAIL: Nelze zapsat {}: {e}", ok_file.display());
        return 1;
    }
    0
}

fn run_benchmark(src_dir: &Path, out_txt: Option<&Path>) -> i32 {
    if !src_dir.exists() {
        eprintln!("BENCHMARK FAIL: Zdrojova slozka neexistuje: {}", src_dir.display());
        return 1;
    }
    let dst_dir = src_dir.with_file_name(format!(
        "{}_rust_bench_out",
        src_dir
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "bench".to_string())
    ));
    let _ = fs::remove_dir_all(&dst_dir);

    let cfg = SortConfig {
        source_dirs: vec![src_dir.to_path_buf()],
        dest_dir: dst_dir.clone(),
        primary_mode: "time_then_place".to_string(),
        time_format: "Y/M".to_string(),
        location_format: "country/city".to_string(),
        duplicate_detection: "exact_and_visual".to_string(),
        duplicate_action: "subfolder".to_string(),
        detect_blurry: true,
        detect_corrupt: true,
        separate_screenshots_chats: true,
        album_mode: "subfolder".to_string(),
        operation: "copy".to_string(),
        ..SortConfig::default()
    };

    // Zahřátí embedded KD-stromu v paměti stejně jako při běžící aplikaci
    let _ = OfflineGeocoder::new().lookup(Some((50.0875, 14.4213)));

    // 1) Běžné rychlé třídění (EXIF/GPS + přesné SHA-256 duplikáty + alba, hlavičkové čtení)
    let dst_fast = src_dir.with_file_name("bench_fast_out");
    let _ = fs::remove_dir_all(&dst_fast);
    let fast_sorter = PhotoSorter::new(SortConfig {
        source_dirs: vec![src_dir.to_path_buf()],
        dest_dir: dst_fast.clone(),
        primary_mode: "time_then_place".to_string(),
        time_format: "Y/M".to_string(),
        duplicate_detection: "exact".to_string(),
        album_mode: "subfolder".to_string(),
        operation: "copy".to_string(),
        ..SortConfig::default()
    });
    let tf0 = Instant::now();
    let (mut fplan, mut fstats) = fast_sorter.build_plan(None, None);
    let fast_plan_s = tf0.elapsed().as_secs_f64();
    let tf1 = Instant::now();
    fast_sorter.execute_plan(&mut fplan, &mut fstats, None, None);
    let fast_copy_s = tf1.elapsed().as_secs_f64();
    let fast_total_s = fast_plan_s + fast_copy_s;
    let _ = fs::remove_dir_all(&dst_fast);

    // 2) Plná pixelová analýza (SIMD JPEG + dHash + 2D Laplacián ostrost + poškozené + screenshoty)
    let sorter = PhotoSorter::new(cfg);

    let t0 = Instant::now();
    let (mut plan, mut stats) = sorter.build_plan(None, None);
    let plan_s = t0.elapsed().as_secs_f64();

    let t1 = Instant::now();
    sorter.execute_plan(&mut plan, &mut stats, None, None);
    let copy_s = t1.elapsed().as_secs_f64();
    let total_s = plan_s + copy_s;

    let exe_mb = std::env::current_exe()
        .ok()
        .and_then(|p| fs::metadata(p).ok())
        .map(|m| (m.len() as f64) / (1024.0 * 1024.0))
        .unwrap_or(0.0);

    let summary = format!(
        "files={} originals={} dups_exact={} dups_visual={} processed_ok={}\nfast_plan_s={:.4} fast_copy_s={:.4} fast_total_s={:.4} fast_fps={:.1}\nfull_plan_s={:.4} full_copy_s={:.4} full_total_s={:.4} full_fps={:.1}\nexe_mb={:.2}\n",
        stats.total_found,
        stats.originals_count,
        stats.duplicates_exact,
        stats.duplicates_visual,
        stats.processed_ok,
        fast_plan_s,
        fast_copy_s,
        fast_total_s,
        if fast_total_s > 0.0 { (fstats.total_found as f64) / fast_total_s } else { 0.0 },
        plan_s,
        copy_s,
        total_s,
        if total_s > 0.0 { (stats.total_found as f64) / total_s } else { 0.0 },
        exe_mb
    );

    println!("{summary}");
    if let Some(out_p) = out_txt {
        let _ = fs::write(out_p, &summary);
    }
    let _ = fs::remove_dir_all(&dst_dir);
    0
}

fn main() -> eframe::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--self-test") {
        std::process::exit(run_self_test());
    }
    if let Some(pos) = args.iter().position(|a| a == "--benchmark") {
        let Some(src_arg) = args.get(pos + 1) else {
            std::process::exit(2);
        };
        let out_arg = args.get(pos + 2).map(PathBuf::from);
        std::process::exit(run_benchmark(Path::new(src_arg), out_arg.as_deref()));
    }

    let mut viewport = egui::ViewportBuilder::default()
        .with_title(format!("FotoTřídič {}", fototridic::version()))
        .with_inner_size([1180.0, 800.0])
        .with_min_inner_size([920.0, 620.0])
        .with_drag_and_drop(true);

    if let Some(icon) = load_window_icon() {
        viewport = viewport.with_icon(std::sync::Arc::new(icon));
    }

    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    eframe::run_native(
        "FotoTřídič",
        options,
        Box::new(|cc| Ok(Box::new(FotoTridicApp::new(cc)))),
    )
}
