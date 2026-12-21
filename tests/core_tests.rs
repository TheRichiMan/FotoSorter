use std::fs;
use std::path::{Path, PathBuf};

use chrono::NaiveDate;
use fototridic::albums::{extract_specific_album_name, is_generic_folder_name};
use fototridic::cleaner::{
    action_delete_duplicate, action_delete_files_bulk, action_delete_original, action_keep_both,
    action_separate_file_aside, action_separate_files_bulk, action_separate_original_aside,
    scan_duplicate_pairs, scan_preclean, QUARANTINE_DIRNAME,
};
use fototridic::geocoder::{OfflineGeocoder, OfflineLocation};
use fototridic::metadata::extract_metadata;
use fototridic::sorter::{
    build_relative_folder, export_plan_to_csv, undo_last_run, PhotoSorter, SortConfig,
};
use fototridic::viewer::scan_photo_folders_tree;
use fototridic::wic_win32::{decode_rgba_for_viewer, fast_copy_file};
use image::{ImageFormat, Rgb, RgbImage};

struct TempTestDir {
    path: PathBuf,
}

impl TempTestDir {
    fn new(name: &str) -> Self {
        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test_tmp")
            .join(format!("{name}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).expect("create temp test dir");
        Self { path: base }
    }
}

impl Drop for TempTestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Vytvoří ostrý testovací JPEG s unikátní velkoplošnou kompozicí podle `seed` i ostrými hranami (vysoký Laplacián).
fn write_sharp_jpeg(path: &Path, w: u32, h: u32, seed: u32) {
    if let Some(p) = path.parent() {
        fs::create_dir_all(p).unwrap();
    }
    let mut img = RgbImage::new(w, h);
    let cx = (((seed.wrapping_mul(73)) % 70) + 15) as f32 / 100.0;
    let cy = (((seed.wrapping_mul(41)) % 70) + 15) as f32 / 100.0;
    let freq_x = ((seed % 5) + 2) as f32;
    let freq_y = (((seed / 3) % 5) + 2) as f32;
    let inv = (seed & 1) == 1;

    for y in 0..h {
        let fy = (y as f32) / (h.max(1) as f32);
        for x in 0..w {
            let fx = (x as f32) / (w.max(1) as f32);
            let dx = fx - cx;
            let dy = fy - cy;
            let spot = ((dx * dx + dy * dy).sqrt() < 0.26) ^ inv;
            let wave = ((fx * freq_x * std::f32::consts::PI).cos()
                * (fy * freq_y * std::f32::consts::PI).sin())
                > 0.0;
            let fine = (((x / 10) + (y / 10) + seed) & 1) == 0;
            let base: u8 = match (spot, wave, fine) {
                (true, true, true) => 245,
                (true, true, false) => 195,
                (true, false, true) => 170,
                (true, false, false) => 125,
                (false, true, true) => 130,
                (false, true, false) => 80,
                (false, false, true) => 65,
                (false, false, false) => 18,
            };
            let r = base;
            let g = base.saturating_sub(((seed * 13) % 40) as u8);
            let b = base.saturating_add(((seed * 7) % 30) as u8);
            img.put_pixel(x, y, Rgb([r, g, b]));
        }
    }
    img.save_with_format(path, ImageFormat::Jpeg).unwrap();
}

/// Vytvoří zcela hladký/rozmazaný JPEG (nízký rozptyl Laplaciánu ~ 0).
fn write_blurry_jpeg(path: &Path, w: u32, h: u32, shade: u8) {
    if let Some(p) = path.parent() {
        fs::create_dir_all(p).unwrap();
    }
    let mut img = RgbImage::new(w, h);
    for y in 0..h {
        for x in 0..w {
            img.put_pixel(x, y, Rgb([shade, shade, shade.saturating_add(3)]));
        }
    }
    img.save_with_format(path, ImageFormat::Jpeg).unwrap();
}

#[test]
fn test_offline_geocoder_czech_names_and_formats() {
    let geo = OfflineGeocoder::new();

    let prague = geo.lookup(Some((50.0875, 14.4213))).expect("Prague lookup");
    assert_eq!(prague.country_code, "CZ");
    assert!(
        prague.country.contains("Česk"),
        "Neočekávaný název země pro CZ: {}",
        prague.country
    );
    assert!(!prague.city.is_empty());

    let paris = geo.lookup(Some((48.8566, 2.3522))).expect("Paris lookup");
    assert_eq!(paris.country_code, "FR");
    assert_eq!(paris.country, "Francie");

    let tokyo = geo.lookup(Some((35.6762, 139.6503))).expect("Tokyo lookup");
    assert_eq!(tokyo.country_code, "JP");
    assert_eq!(tokyo.country, "Japonsko");

    let loc = OfflineLocation {
        country: "Česko".to_string(),
        city: "Praha".to_string(),
        state: "Hlavní město Praha".to_string(),
        country_code: "CZ".to_string(),
    };
    assert_eq!(loc.format_parts("country/city"), vec!["Česko", "Praha"]);
    assert_eq!(loc.format_parts("country - city"), vec!["Česko - Praha"]);
    assert_eq!(loc.format_parts("city"), vec!["Praha"]);
    assert_eq!(loc.format_parts("country"), vec!["Česko"]);
}

#[test]
fn test_time_formats_direct_year_month_and_albums() {
    let dt = NaiveDate::from_ymd_opt(2024, 5, 18).and_then(|d| d.and_hms_opt(14, 20, 0));

    let mut cfg = SortConfig {
        primary_mode: "time_only".to_string(),
        time_format: "Y/M".to_string(),
        album_mode: "subfolder".to_string(),
        ..SortConfig::default()
    };

    // Rok -> Měsíc -> rovnou fotky
    let rel_plain = build_relative_folder(dt, None, &cfg, None, false, false, "");
    assert_eq!(rel_plain, PathBuf::from("2024").join("05"));

    // Rok -> Měsíc česky -> rovnou fotky
    cfg.time_format = "Y/M_cz".to_string();
    let rel_cz = build_relative_folder(dt, None, &cfg, None, false, false, "");
    assert_eq!(rel_cz, PathBuf::from("2024").join("Květen"));

    // Jen roky + zachování názvu alba u roku
    cfg.time_format = "Y".to_string();
    cfg.album_mode = "year_prefix".to_string();
    let rel_alb = build_relative_folder(dt, None, &cfg, Some("Dovolená Chorvatsko"), false, false, "");
    assert_eq!(rel_alb, PathBuf::from("2024 - Dovolená Chorvatsko"));
}

#[test]
fn test_specific_album_vs_generic_folder_detection() {
    assert!(is_generic_folder_name("DCIM"));
    assert!(is_generic_folder_name("100APPLE"));
    assert!(is_generic_folder_name("102CANON"));
    assert!(is_generic_folder_name("Záloha_Mobil"));
    assert!(is_generic_folder_name("Fotky (2)"));
    assert!(is_generic_folder_name("2024-05"));
    assert!(is_generic_folder_name("2024 Květen"));

    assert!(!is_generic_folder_name("Svatba Jana a Petr"));
    assert!(!is_generic_folder_name("Chorvatsko 2024"));

    let root = Path::new(r"C:\Zdroj");
    let p1 = Path::new(r"C:\Zdroj\DCIM\100APPLE\IMG_0001.JPG");
    assert_eq!(extract_specific_album_name(p1, root, false), None);

    let p2 = Path::new(r"C:\Zdroj\Záloha_Mobil\Dovolená Itálie\DCIM\IMG_0002.JPG");
    assert_eq!(
        extract_specific_album_name(p2, root, false),
        Some("Dovolená Itálie".to_string())
    );
}

#[test]
fn test_exact_and_visual_duplicates_and_csv_export() {
    let tmp = TempTestDir::new("dups_visual");
    let src = tmp.path.join("src");
    let dst = tmp.path.join("dst");

    let hi_res = src.join("2024-05-10_12-00-00_high.jpg");
    write_sharp_jpeg(&hi_res, 800, 600, 3);

    // Přesná binární kopie
    let exact_dup = src.join("kopie").join("2024-05-10_12-00-00_copy.jpg");
    fs::create_dir_all(exact_dup.parent().unwrap()).unwrap();
    fs::copy(&hi_res, &exact_dup).unwrap();

    // Zmenšený vizuální duplikát stejného vzoru (nižší rozlišení)
    let orig_img = image::open(&hi_res).unwrap();
    let small_img = orig_img.resize_exact(400, 300, image::imageops::FilterType::Triangle);
    let vis_dup = src.join("2024-05-10_12-00-00_resized.jpg");
    small_img.save_with_format(&vis_dup, ImageFormat::Jpeg).unwrap();

    // Odlišná fotka
    let other_photo = src.join("2024-06-15_09-30-00_unique.jpg");
    write_sharp_jpeg(&other_photo, 640, 480, 99);

    let cfg = SortConfig {
        source_dirs: vec![src],
        dest_dir: dst.clone(),
        primary_mode: "time_only".to_string(),
        time_format: "Y/M".to_string(),
        duplicate_detection: "exact_and_visual".to_string(),
        duplicate_action: "subfolder".to_string(),
        operation: "copy".to_string(),
        ..SortConfig::default()
    };

    let sorter = PhotoSorter::new(cfg);
    let (mut plan, mut stats) = sorter.build_plan(None, None);
    sorter.execute_plan(&mut plan, &mut stats, None, None);

    assert_eq!(stats.originals_count, 2);
    assert_eq!(stats.duplicates_exact, 1);
    assert_eq!(stats.duplicates_visual, 1);
    assert_eq!(stats.processed_ok, 4);

    // Nejkvalitnější originál (800x600) skončil v hlavní složce 2024\05
    assert!(dst.join("2024").join("05").join("2024-05-10_12-00-00_high.jpg").exists());
    // Oba duplikáty skončily v 2024\05\duplikáty
    let dup_dir = dst.join("2024").join("05").join("duplikáty");
    assert!(dup_dir.join("2024-05-10_12-00-00_copy.jpg").exists());
    assert!(dup_dir.join("2024-05-10_12-00-00_resized.jpg").exists());

    let csv_p = tmp.path.join("export.csv");
    export_plan_to_csv(&plan, &dst, &csv_p).unwrap();
    let csv_bytes = fs::read(&csv_p).unwrap();
    assert_eq!(&csv_bytes[..3], &[0xEF, 0xBB, 0xBF]);
}

#[test]
fn test_seamless_incremental_merge_and_inbox_inside_dest() {
    let tmp = TempTestDir::new("merge_inc");
    let src1 = tmp.path.join("mobil_kveten");
    let src2 = tmp.path.join("mobil_cerven");
    let dst = tmp.path.join("archiv");

    write_sharp_jpeg(&src1.join("2024-05-01_10-00-00_a.jpg"), 320, 240, 11);
    write_sharp_jpeg(&src1.join("2024-05-02_10-00-00_b.jpg"), 320, 240, 22);
    fs::create_dir_all(src1.join("Smlouvy")).unwrap();
    fs::write(src1.join("Smlouvy").join("smlouva1.pdf"), b"PDF-CONTENT-12345").unwrap();

    // 1. běh: vytřídit první složku
    let cfg1 = SortConfig {
        source_dirs: vec![src1.clone()],
        dest_dir: dst.clone(),
        primary_mode: "time_only".to_string(),
        time_format: "Y/M".to_string(),
        album_mode: "ignore".to_string(),
        ..SortConfig::default()
    };
    let s1 = PhotoSorter::new(cfg1);
    let (mut p1, mut st1) = s1.build_plan(None, None);
    s1.execute_plan(&mut p1, &mut st1, None, None);
    assert_eq!(st1.originals_count, 2);
    assert_eq!(st1.other_planned_count, 1);

    // Připravit 2. složku: 1 překrývající se fotka, 1 nová fotka a stejné PDF
    fs::create_dir_all(src2.join("Smlouvy")).unwrap();
    fs::copy(
        src1.join("2024-05-01_10-00-00_a.jpg"),
        src2.join("2024-05-01_10-00-00_a.jpg"),
    )
    .unwrap();
    write_sharp_jpeg(&src2.join("2024-06-10_15-00-00_new.jpg"), 320, 240, 77);
    fs::write(src2.join("Smlouvy").join("smlouva1.pdf"), b"PDF-CONTENT-12345").unwrap();

    // 2. běh: obě složky najednou do již existujícího archivu -> zkopíruje se JEN 1 nová fotka!
    let cfg2 = SortConfig {
        source_dirs: vec![src1, src2],
        dest_dir: dst.clone(),
        primary_mode: "time_only".to_string(),
        time_format: "Y/M".to_string(),
        album_mode: "ignore".to_string(),
        skip_already_in_dest: true,
        ..SortConfig::default()
    };
    let s2 = PhotoSorter::new(cfg2);
    let (mut p2, mut st2) = s2.build_plan(None, None);
    s2.execute_plan(&mut p2, &mut st2, None, None);

    assert_eq!(st2.originals_count, 1);
    assert_eq!(st2.other_planned_count, 0);
    assert_eq!(st2.already_in_dest_count, 5);
    assert!(dst.join("2024").join("06").join("2024-06-10_15-00-00_new.jpg").exists());

    // 3. běh: inbox podsložka přímo uvnitř cílového archivu!
    let inbox = dst.join("_Ke_zpracovani");
    write_sharp_jpeg(&inbox.join("2024-07-04_18-00-00_inbox.jpg"), 320, 240, 155);
    let cfg3 = SortConfig {
        source_dirs: vec![inbox],
        dest_dir: dst.clone(),
        primary_mode: "time_only".to_string(),
        time_format: "Y/M".to_string(),
        skip_already_in_dest: true,
        ..SortConfig::default()
    };
    let s3 = PhotoSorter::new(cfg3);
    let (mut p3, mut st3) = s3.build_plan(None, None);
    s3.execute_plan(&mut p3, &mut st3, None, None);
    assert_eq!(st3.originals_count, 1);
    assert!(dst.join("2024").join("07").join("2024-07-04_18-00-00_inbox.jpg").exists());
}

#[test]
fn test_takeout_json_sidecars_video_and_raw_separation() {
    let tmp = TempTestDir::new("takeout_sidecars");
    let src = tmp.path.join("takeout");
    let dst = tmp.path.join("out");

    let photo = src.join("IMG_9999.jpg");
    write_sharp_jpeg(&photo, 300, 200, 5);
    // Google Takeout JSON (2023-07-15 UTC + GPS Praha)
    let tk_json = r#"{
        "title": "IMG_9999.jpg",
        "photoTakenTime": { "timestamp": "1689422400" },
        "geoData": { "latitude": 50.0875, "longitude": 14.4213, "altitude": 200.0 }
    }"#;
    fs::write(src.join("IMG_9999.jpg.json"), tk_json).unwrap();
    // Párový XMP sidecar
    fs::write(src.join("IMG_9999.xmp"), b"<x:xmpmeta/>").unwrap();

    // Video a RAW
    fs::write(src.join("2023-07-15_14-00-00_clip.mp4"), b"0000000000000000").unwrap();
    fs::write(src.join("2023-07-15_14-00-00_raw.cr3"), b"RAWDATA").unwrap();

    let cfg = SortConfig {
        source_dirs: vec![src],
        dest_dir: dst.clone(),
        primary_mode: "time_then_place".to_string(),
        time_format: "Y/M".to_string(),
        location_format: "country".to_string(),
        use_takeout_json: true,
        pair_sidecars: true,
        separate_videos_mode: "subfolder".to_string(),
        separate_raws: true,
        ..SortConfig::default()
    };

    let sorter = PhotoSorter::new(cfg);
    let (mut plan, mut stats) = sorter.build_plan(None, None);
    sorter.execute_plan(&mut plan, &mut stats, None, None);

    assert_eq!(stats.takeout_matched_count, 1);
    assert_eq!(stats.sidecars_paired, 1);
    assert_eq!(stats.videos_separated_count, 1);
    assert_eq!(stats.raws_separated_count, 1);
    // Google Takeout JSON se nesmí přesunout jako odpad do Ostatní_soubory
    assert_eq!(stats.other_planned_count, 0);

    let cz_dir = dst.join("2023").join("07").join("Česko");
    assert!(cz_dir.join("IMG_9999.jpg").exists());
    assert!(cz_dir.join("IMG_9999.xmp").exists());
}

#[test]
fn test_smart_features_events_bursts_blur_corrupt_screenshots_and_backup() {
    let tmp = TempTestDir::new("smart_all");
    let src = tmp.path.join("src");
    let dst = tmp.path.join("dst");
    let backup = tmp.path.join("backup");

    // 3 sériové snímky během 1 sekundy (1 ostrý + 2 rozmazané) -> tvoří i událost
    write_blurry_jpeg(&src.join("2024-08-10_10-00-00_b1.jpg"), 320, 240, 100);
    write_sharp_jpeg(&src.join("2024-08-10_10-00-01_sharp.jpg"), 320, 240, 42);
    write_blurry_jpeg(&src.join("2024-08-10_10-00-01_b2.jpg"), 320, 240, 120);

    // Samostatná rozmazaná fotka o 20 minut později (stále stejná událost)
    write_blurry_jpeg(&src.join("2024-08-10_10-20-00_blurry.jpg"), 320, 240, 150);

    // Screenshot a WhatsApp obrázek
    write_sharp_jpeg(&src.join("Screenshot_2024-08-10_11-00-00.jpg"), 320, 240, 88);
    write_sharp_jpeg(&src.join("IMG-20240810-WA0001.jpg"), 320, 240, 89);

    // Poškozený soubor
    fs::write(src.join("2024-08-10_12-00-00_broken.jpg"), b"NOT_A_VALID_JPEG_DATA").unwrap();

    let cfg = SortConfig {
        source_dirs: vec![src],
        dest_dir: dst.clone(),
        backup_dest_dir: Some(backup.clone()),
        primary_mode: "time_only".to_string(),
        time_format: "Y/M".to_string(),
        duplicate_detection: "exact".to_string(),
        auto_cluster_events: true,
        event_gap_hours: 4.0,
        event_min_photos: 3,
        separate_bursts: true,
        burst_window_seconds: 2.0,
        burst_min_photos: 3,
        detect_blurry: true,
        blur_threshold: 50.0,
        detect_corrupt: true,
        separate_screenshots_chats: true,
        ..SortConfig::default()
    };

    let sorter = PhotoSorter::new(cfg);
    let (mut plan, mut stats) = sorter.build_plan(None, None);
    sorter.execute_plan(&mut plan, &mut stats, None, None);

    assert_eq!(stats.events_detected_count, 1);
    assert_eq!(stats.burst_extras_count, 2);
    assert_eq!(stats.blurry_count, 1);
    assert_eq!(stats.screenshots_count, 1);
    assert_eq!(stats.chats_count, 1);
    assert_eq!(stats.corrupt_count, 1);
    assert_eq!(stats.backup_copied_ok, 7);

    let ev_dir = dst.join("2024").join("08").join("Událost 10.08.2024");
    assert!(ev_dir.join("2024-08-10_10-00-01_sharp.jpg").exists());
    assert!(ev_dir.join("Série").join("2024-08-10_10-00-00_b1.jpg").exists());
    assert!(ev_dir.join("Rozmazané").join("2024-08-10_10-20-00_blurry.jpg").exists());
    assert!(dst.join("Screenshoty").join("2024").join("08").join("Screenshot_2024-08-10_11-00-00.jpg").exists());
    assert!(dst.join("Zprávy_a_chaty").join("2024").join("08").join("IMG-20240810-WA0001.jpg").exists());
    assert!(dst.join("Poškozené").join("2024-08-10_12-00-00_broken.jpg").exists());
    assert!(backup.join("2024").join("08").join("Událost 10.08.2024").join("2024-08-10_10-00-01_sharp.jpg").exists());
}

#[test]
fn test_undo_move_restores_original_locations() {
    let tmp = TempTestDir::new("undo_move");
    let src = tmp.path.join("src");
    let dst = tmp.path.join("dst");

    let f1 = src.join("Podslozka").join("2024-05-01_12-00-00_foto.jpg");
    write_sharp_jpeg(&f1, 240, 180, 19);

    let cfg = SortConfig {
        source_dirs: vec![src.clone()],
        dest_dir: dst.clone(),
        primary_mode: "time_only".to_string(),
        time_format: "Y/M".to_string(),
        operation: "move".to_string(),
        remove_empty_source_dirs: true,
        ..SortConfig::default()
    };

    let sorter = PhotoSorter::new(cfg);
    let (mut plan, mut stats) = sorter.build_plan(None, None);
    sorter.execute_plan(&mut plan, &mut stats, None, None);

    assert!(!f1.exists());
    assert!(dst.join("2024").join("05").join("Podslozka").join("2024-05-01_12-00-00_foto.jpg").exists());

    let (restored, errors, _) = undo_last_run(&dst, None);
    assert_eq!(restored, 1);
    assert_eq!(errors, 0);
    assert!(f1.exists());
}

#[test]
fn test_duplicate_cleaner_scan_and_promotion_actions() {
    let tmp = TempTestDir::new("cleaner_ops");
    let root = tmp.path.join("archiv").join("2024").join("05");
    let dup_sub = root.join("duplikáty");

    let orig1 = root.join("foto1.jpg");
    let dup1 = dup_sub.join("foto1_kopie.jpg");
    write_sharp_jpeg(&orig1, 320, 240, 51);
    fs::create_dir_all(&dup_sub).unwrap();
    fs::copy(&orig1, &dup1).unwrap();

    let orig2 = root.join("foto2.jpg");
    let dup2 = dup_sub.join("foto2_lepsi.jpg");
    write_sharp_jpeg(&orig2, 320, 240, 52);
    fs::copy(&orig2, &dup2).unwrap();
    fs::write(dup_sub.join("foto2_lepsi.xmp"), b"<xmp/>").unwrap();

    let orig3 = root.join("foto3.jpg");
    let dup3 = dup_sub.join("foto3_alt.jpg");
    write_sharp_jpeg(&orig3, 320, 240, 53);
    fs::copy(&orig3, &dup3).unwrap();

    let archive_root = tmp.path.join("archiv");
    let pairs = scan_duplicate_pairs(
        &archive_root,
        "subfolders",
        "duplikáty",
        true,
        5,
        true,
        None,
        None,
    );
    assert_eq!(pairs.len(), 3);

    // 1) Smazat duplikát
    let p1 = pairs.iter().find(|p| p.duplicate_path == dup1).unwrap();
    action_delete_duplicate(p1, false).unwrap();
    assert!(!dup1.exists());
    assert!(orig1.exists());

    // 2) Smazat originál -> duplikát + jeho .xmp sidecar se povýší do hlavní složky!
    let p2 = pairs.iter().find(|p| p.duplicate_path == dup2).unwrap();
    action_delete_original(p2, false).unwrap();
    assert!(!orig2.exists());
    assert!(!dup2.exists());
    assert!(root.join("foto2_lepsi.jpg").exists());
    assert!(root.join("foto2_lepsi.xmp").exists());

    // 3) Ponechat oba -> duplikát se přesune z podsložky duplikáty nahoru a prázdná složka duplikáty zmizí!
    let p3 = pairs.iter().find(|p| p.duplicate_path == dup3).unwrap();
    let promoted = action_keep_both(p3).unwrap();
    assert!(promoted.exists());
    assert_eq!(promoted.parent(), Some(root.as_path()));
    assert!(!dup_sub.exists());
}

#[test]
fn test_preclean_duplicates_and_blurry_before_sorting() {
    let tmp = TempTestDir::new("preclean_flow");
    let raw1 = tmp.path.join("zaloha_1");
    let raw2 = tmp.path.join("zaloha_2");
    let sorted_dst = tmp.path.join("vytrizeno");

    // 2 ostré unikátní fotky
    let sharp1 = raw1.join("2024-05-10_10-00-00_hlavni1.jpg");
    let sharp2 = raw2.join("2024-05-12_14-30-00_hlavni2.jpg");
    write_sharp_jpeg(&sharp1, 800, 600, 17);
    write_sharp_jpeg(&sharp2, 800, 600, 29);

    // Přesný duplikát napříč dvěma různými složkami + sidecar .xmp
    let exact_dup = raw2.join("DCIM").join("2024-05-10_10-00-00_kopie.jpg");
    fs::create_dir_all(exact_dup.parent().unwrap()).unwrap();
    fs::copy(&sharp1, &exact_dup).unwrap();
    fs::write(raw2.join("DCIM").join("2024-05-10_10-00-00_kopie.xmp"), b"<xmp/>").unwrap();

    // Zmenšený vizuální duplikát napříč složkami
    let small_vis = image::open(&sharp2)
        .unwrap()
        .resize_exact(400, 300, image::imageops::FilterType::Triangle);
    let vis_dup = raw1.join("2024-05-12_14-30-00_mensikopie.jpg");
    small_vis.save_with_format(&vis_dup, ImageFormat::Jpeg).unwrap();

    // 2 rozmazané fotky + 1 poškozený soubor
    let blurry_aside = raw1.join("Podslozka").join("2024-05-15_09-00-00_mazanice1.jpg");
    let blurry_del = raw2.join("2024-05-16_09-00-00_mazanice2.jpg");
    write_blurry_jpeg(&blurry_aside, 640, 480, 110);
    fs::write(
        raw1.join("Podslozka").join("2024-05-15_09-00-00_mazanice1.xmp"),
        b"<xmp-blur/>",
    )
    .unwrap();
    write_blurry_jpeg(&blurry_del, 640, 480, 130);

    let broken = raw2.join("2024-05-17_09-00-00_vadny.jpg");
    fs::write(&broken, b"CORRUPT_NOT_JPEG").unwrap();

    // Jednoprůchodový sken předčištění přes obě složky najednou
    let scan = scan_preclean(
        &[raw1.clone(), raw2.clone()],
        "all",
        "duplikáty",
        true,
        true,
        5,
        true,
        true,
        None,
        None,
        None,
    );

    assert_eq!(scan.total_scanned, 7);
    assert_eq!(scan.duplicate_pairs.len(), 2);

    // Ověření živého prahu ostrosti (poškozený + 2 rozmazané pod prahem 65, zatímco ostré mají >> 500)
    let active_blur: Vec<_> = scan
        .scored_photos
        .iter()
        .take_while(|p| p.is_corrupt || p.sharpness < 65.0)
        .collect();
    assert_eq!(active_blur.len(), 3);
    assert!(active_blur[0].is_corrupt);

    // 1) Hromadně oddělit všechny duplikáty bokem do _Vyřazené\Duplikáty
    let dup_to_move: Vec<_> = scan
        .duplicate_pairs
        .iter()
        .map(|p| (p.duplicate_path.clone(), p.dup_root.clone()))
        .collect();
    let (moved_dups, dup_errs, _) =
        action_separate_files_bulk(&dup_to_move, None, "Duplikáty", true);
    assert_eq!(moved_dups, 2);
    assert_eq!(dup_errs, 0);
    assert!(!exact_dup.exists());
    assert!(!vis_dup.exists());
    assert!(
        raw2.join(QUARANTINE_DIRNAME)
            .join("Duplikáty")
            .join("DCIM")
            .join("2024-05-10_10-00-00_kopie.jpg")
            .exists()
    );
    assert!(
        raw2.join(QUARANTINE_DIRNAME)
            .join("Duplikáty")
            .join("DCIM")
            .join("2024-05-10_10-00-00_kopie.xmp")
            .exists()
    );

    // 2) Oddělit první rozmazanou fotku + poškozenou fotku bokem, druhou rozmazanou smazat
    action_separate_file_aside(&blurry_aside, Some(&raw1), None, "Rozmazané", true).unwrap();
    action_separate_file_aside(&broken, Some(&raw2), None, "Poškozené", true).unwrap();
    let (del_cnt, del_errs) = action_delete_files_bulk(&[blurry_del.clone()], false);
    assert_eq!(del_cnt, 1);
    assert_eq!(del_errs, 0);
    assert!(!blurry_del.exists());
    assert!(
        raw1.join(QUARANTINE_DIRNAME)
            .join("Rozmazané")
            .join("Podslozka")
            .join("2024-05-15_09-00-00_mazanice1.xmp")
            .exists()
    );

    // 3) Následné běžné třídění automaticky přeskočí složky _Vyřazené a vytřídí jen čisté originály!
    let sorter = PhotoSorter::new(SortConfig {
        source_dirs: vec![raw1, raw2],
        dest_dir: sorted_dst.clone(),
        primary_mode: "time_only".to_string(),
        time_format: "Y/M".to_string(),
        album_mode: "ignore".to_string(),
        ..SortConfig::default()
    });
    let (mut plan, mut stats) = sorter.build_plan(None, None);
    sorter.execute_plan(&mut plan, &mut stats, None, None);

    assert_eq!(stats.total_found, 2);
    assert_eq!(stats.originals_count, 2);
    assert_eq!(stats.processed_ok, 2);
    assert!(sorted_dst.join("2024").join("05").join("2024-05-10_10-00-00_hlavni1.jpg").exists());
    assert!(sorted_dst.join("2024").join("05").join("2024-05-12_14-30-00_hlavni2.jpg").exists());
}

#[test]
fn test_viewer_folder_tree_and_rgba_decoder_thumbnails() {
    let tmp = TempTestDir::new("viewer_tree");
    let archive = tmp.path.join("archiv");

    let p1 = archive.join("2023").join("12").join("vanoce1.jpg");
    let p2 = archive.join("2024").join("05").join("kveten1.jpg");
    let p3 = archive.join("2024").join("05").join("kveten2.jpg");
    let p4 = archive.join("2024").join("06").join("Dovolená").join("more.jpg");
    fs::create_dir_all(archive.join("Prazdna_slozka")).unwrap();

    write_sharp_jpeg(&p1, 1200, 800, 1);
    write_sharp_jpeg(&p2, 1200, 800, 2);
    write_sharp_jpeg(&p3, 1200, 800, 3);
    write_sharp_jpeg(&p4, 1200, 800, 4);

    let folders = scan_photo_folders_tree(&archive, 500);
    assert_eq!(folders.len(), 3);
    assert_eq!(folders[0].rel_display, r"2023\12");
    assert_eq!(folders[0].photo_count, 1);
    assert_eq!(folders[1].rel_display, r"2024\05");
    assert_eq!(folders[1].photo_count, 2);
    assert_eq!(folders[2].rel_display, r"2024\06\Dovolená");
    assert_eq!(folders[2].photo_count, 1);

    // Ověření rychlého dekódování filmové miniatury (160 px) i plného náhledu (2560 px)
    let (thumb_rgba, ow, oh) = decode_rgba_for_viewer(&p1, Some(160)).expect("thumb decode");
    assert_eq!((ow, oh), (1200, 800));
    assert_eq!(thumb_rgba.width(), 160);
    assert_eq!(thumb_rgba.height(), 107);

    let (full_rgba, ow2, oh2) = decode_rgba_for_viewer(&p1, Some(2560)).expect("full decode");
    assert_eq!((ow2, oh2), (1200, 800));
    assert_eq!(full_rgba.dimensions(), (1200, 800));
}

#[test]
fn test_high_res_motion_blur_detection_and_copy_overwrite_protection() {
    let tmp = TempTestDir::new("hires_blur_safety");
    let dir = tmp.path.join("photos");
    fs::create_dir_all(&dir).unwrap();

    // Ostrá 2400×1800 fotka s kontrastními objekty vs. tatáž scéna rozmazaná pohybem (blur)
    let sharp_p = dir.join("sharp_hires.jpg");
    let blur_p = dir.join("motion_blur_hires.jpg");

    let mut sharp_img = RgbImage::new(2400, 1800);
    for y in 0..1800u32 {
        for x in 0..2400u32 {
            let v = if ((x / 40) + (y / 40)) % 2 == 0 { 220u8 } else { 40u8 };
            sharp_img.put_pixel(x, y, Rgb([v, v.saturating_sub(15), v]));
        }
    }
    sharp_img.save_with_format(&sharp_p, ImageFormat::Jpeg).unwrap();

    let dyn_blur = image::DynamicImage::ImageRgb8(sharp_img).blur(12.0);
    dyn_blur.save_with_format(&blur_p, ImageFormat::Jpeg).unwrap();

    let scan = scan_preclean(
        &[dir.clone()],
        "all",
        "duplikáty",
        false,
        false,
        5,
        true,
        false,
        None,
        None,
        None,
    );
    assert_eq!(scan.scored_photos.len(), 2);
    assert_eq!(scan.scored_photos[0].path, blur_p);
    assert!(
        scan.scored_photos[0].sharpness < 100.0,
        "Rozmazaná 4MPx fotka musí mít ostrost pod 100, naměřeno: {}",
        scan.scored_photos[0].sharpness
    );
    assert!(
        scan.scored_photos[1].sharpness > 300.0,
        "Ostrá 4MPx fotka musí mít ostrost nad 300, naměřeno: {}",
        scan.scored_photos[1].sharpness
    );

    // Ověření, že fast_copy_file nikdy nepřepíše již existující cílový soubor
    let existing_dst = tmp.path.join("existing.jpg");
    fs::write(&existing_dst, b"ORIGINAL_PROTECTED_BYTES").unwrap();
    assert!(fast_copy_file(&sharp_p, &existing_dst).is_err());
    assert_eq!(fs::read(&existing_dst).unwrap(), b"ORIGINAL_PROTECTED_BYTES");
}

/// Vloží do JPEGu APP1 EXIF blok s malým IFD0 ImageWidth/ImageLength (160×120 miniatura),
/// EXIF Orientation = 6 (otočeno o 90° na výšku), Model = `model` a DateTimeOriginal.
fn inject_test_exif_app1(jpeg_path: &Path, orientation: u16, ifd0_w: u32, ifd0_h: u32, model: &str) {
    let orig = fs::read(jpeg_path).unwrap();
    assert_eq!(&orig[0..2], &[0xFF, 0xD8]);

    let dt_bytes = b"2024:05:20 14:00:00\0"; // 20 B
    let mut model_bytes = model.as_bytes().to_vec();
    model_bytes.push(0);
    while model_bytes.len() < 4 {
        model_bytes.push(0);
    }

    // Little-endian TIFF v APP1: Exif\0\0 + II + 0x002A + offset IFD0 (8)
    let mut tiff = Vec::new();
    tiff.extend_from_slice(b"II");
    tiff.extend_from_slice(&42u16.to_le_bytes());
    tiff.extend_from_slice(&8u32.to_le_bytes());

    // IFD0: 5 položek (0x0100 ImageWidth, 0x0101 ImageLength, 0x0110 Model, 0x0112 Orientation, 0x9003 DateTimeOriginal)
    let entry_count = 5u16;
    tiff.extend_from_slice(&entry_count.to_le_bytes());
    let data_start = 8u32 + 2 + (entry_count as u32) * 12 + 4;

    // 1) ImageWidth (0x0100, LONG=4, count=1)
    tiff.extend_from_slice(&0x0100u16.to_le_bytes());
    tiff.extend_from_slice(&4u16.to_le_bytes());
    tiff.extend_from_slice(&1u32.to_le_bytes());
    tiff.extend_from_slice(&ifd0_w.to_le_bytes());

    // 2) ImageLength (0x0101, LONG=4, count=1)
    tiff.extend_from_slice(&0x0101u16.to_le_bytes());
    tiff.extend_from_slice(&4u16.to_le_bytes());
    tiff.extend_from_slice(&1u32.to_le_bytes());
    tiff.extend_from_slice(&ifd0_h.to_le_bytes());

    // 3) Model (0x0110, ASCII=2)
    let model_off = data_start;
    tiff.extend_from_slice(&0x0110u16.to_le_bytes());
    tiff.extend_from_slice(&2u16.to_le_bytes());
    tiff.extend_from_slice(&(model_bytes.len() as u32).to_le_bytes());
    tiff.extend_from_slice(&model_off.to_le_bytes());

    // 4) Orientation (0x0112, SHORT=3, count=1)
    tiff.extend_from_slice(&0x0112u16.to_le_bytes());
    tiff.extend_from_slice(&3u16.to_le_bytes());
    tiff.extend_from_slice(&1u32.to_le_bytes());
    tiff.extend_from_slice(&orientation.to_le_bytes());
    tiff.extend_from_slice(&0u16.to_le_bytes());

    // 5) DateTimeOriginal (0x9003, ASCII=2, count=20)
    let dt_off = model_off + (model_bytes.len() as u32);
    tiff.extend_from_slice(&0x9003u16.to_le_bytes());
    tiff.extend_from_slice(&2u16.to_le_bytes());
    tiff.extend_from_slice(&(dt_bytes.len() as u32).to_le_bytes());
    tiff.extend_from_slice(&dt_off.to_le_bytes());

    // Next IFD offset = 0
    tiff.extend_from_slice(&0u32.to_le_bytes());
    tiff.extend_from_slice(&model_bytes);
    tiff.extend_from_slice(dt_bytes);

    let mut payload = Vec::with_capacity(6 + tiff.len());
    payload.extend_from_slice(b"Exif\0\0");
    payload.extend_from_slice(&tiff);
    let seg_len = (payload.len() + 2) as u16;

    let mut out = Vec::with_capacity(orig.len() + payload.len() + 4);
    out.extend_from_slice(&[0xFF, 0xD8, 0xFF, 0xE1]);
    out.extend_from_slice(&seg_len.to_be_bytes());
    out.extend_from_slice(&payload);
    out.extend_from_slice(&orig[2..]);
    fs::write(jpeg_path, out).unwrap();
}

#[test]
fn test_exif_portrait_dimensions_thumbnail_override_and_device_timeshift() {
    let tmp = TempTestDir::new("exif_portrait_timeshift");
    let src = tmp.path.join("src");
    let dst = tmp.path.join("dst");

    // 1200×800 JPEG s klamným IFD0 160×120 (EXIF miniatura) a Orientation = 6 (90° CW -> výsledně 800×1200!)
    let canon_p = src.join("canon_portrait.jpg");
    write_sharp_jpeg(&canon_p, 1200, 800, 61);
    inject_test_exif_app1(&canon_p, 6, 160, 120, "Canon EOS R6");

    let iphone_p = src.join("iphone_landscape.jpg");
    write_sharp_jpeg(&iphone_p, 1000, 750, 62);
    inject_test_exif_app1(&iphone_p, 1, 160, 120, "iPhone 15 Pro");

    let meta_canon = extract_metadata(&canon_p, true);
    assert_eq!(
        (meta_canon.width, meta_canon.height),
        (800, 1200),
        "Musí vzít skutečný SOF0 rámec 1200×800 místo 160×120 EXIF miniatury a prohodit strany pro Orientation=6!"
    );

    let (viewer_rgba, vw, vh) = decode_rgba_for_viewer(&canon_p, Some(600)).unwrap();
    assert_eq!((vw, vh), (800, 1200));
    assert_eq!(viewer_rgba.dimensions(), (400, 600));

    // Třídění s posunem času +2 h POUZE pro zařízení "Canon": iPhone nesmí dostat štítek "(posun)"!
    let sorter = PhotoSorter::new(SortConfig {
        source_dirs: vec![src],
        dest_dir: dst,
        primary_mode: "time_only".to_string(),
        time_format: "Y/M".to_string(),
        time_shift_enabled: true,
        time_shift_hours: 2,
        time_shift_device_filter: "Canon".to_string(),
        dry_run: true,
        ..SortConfig::default()
    });
    let (plan, _) = sorter.build_plan(None, None);
    let canon_item = plan.iter().find(|i| i.source_path == canon_p).unwrap();
    let iphone_item = plan.iter().find(|i| i.source_path == iphone_p).unwrap();

    assert_eq!(canon_item.date_label, "2024-05-20 16:00:00");
    assert_eq!(canon_item.date_source, "EXIF (posun)");
    assert_eq!(iphone_item.date_label, "2024-05-20 14:00:00");
    assert_eq!(iphone_item.date_source, "EXIF");
}

#[test]
fn test_click_to_keep_right_duplicate_separates_left_original_aside() {
    let tmp = TempTestDir::new("click_keep_right");
    let root_a = tmp.path.join("disk_a");
    let root_b = tmp.path.join("disk_b");

    let left_orig = root_a.join("2024-05-01_10-00-00_orig.jpg");
    let right_dup = root_b.join("2024-05-01_10-00-00_vybrana.jpg");
    write_sharp_jpeg(&left_orig, 640, 480, 71);
    fs::create_dir_all(&root_b).unwrap();
    fs::copy(&left_orig, &right_dup).unwrap();
    fs::write(root_a.join("2024-05-01_10-00-00_orig.xmp"), b"<xmp-orig/>").unwrap();

    let scan = scan_preclean(
        &[root_a.clone(), root_b.clone()],
        "all",
        "duplikáty",
        true,
        false,
        5,
        false,
        false,
        None,
        None,
        None,
    );
    assert_eq!(scan.duplicate_pairs.len(), 1);
    let pair = &scan.duplicate_pairs[0];
    assert_eq!(pair.original_path, left_orig);
    assert_eq!(pair.duplicate_path, right_dup);

    // Simulace kliknutí na pravou fotku (ponechat pravou, levou včetně sidecaru odložit do _Vyřazené jejího vlastního kořene!)
    let (sep_dst, kept_path) = action_separate_original_aside(pair, None, true).unwrap();
    assert_eq!(kept_path, right_dup);
    assert!(right_dup.exists());
    assert!(!left_orig.exists());
    assert!(sep_dst.exists());
    assert!(
        root_a
            .join(QUARANTINE_DIRNAME)
            .join("Duplikáty")
            .join("2024-05-01_10-00-00_orig.xmp")
            .exists()
    );
}

#[test]
fn test_drive_root_skips_recycle_bin_thumb_caches_and_filters_exif_modified_copies() {
    let tmp = TempTestDir::new("drive_root_13copies");
    let fake_d_drive = tmp.path.join("D_drive");
    let sorted_e = tmp.path.join("E_Fotky_Tridene");

    // 1) Smazané fotky v $RECYCLE.BIN, Synology @eaDir miniatury, Android .thumbnails a macOS ._ soubory -> musí se 100% ignorovat!
    write_sharp_jpeg(
        &fake_d_drive.join("$RECYCLE.BIN").join("S-1-5-21").join("$R123456.jpg"),
        800,
        600,
        91,
    );
    write_sharp_jpeg(
        &fake_d_drive.join("System Volume Information").join("restore.jpg"),
        800,
        600,
        92,
    );
    write_sharp_jpeg(
        &fake_d_drive.join("Zaloha").join("@eaDir").join("SYNOPHOTO_THUMB_M.jpg"),
        640,
        480,
        93,
    );
    write_sharp_jpeg(
        &fake_d_drive.join("Mobil").join(".thumbnails").join("thumb_01.jpg"),
        320,
        240,
        94,
    );
    fs::write(fake_d_drive.join("Zaloha").join("._pes.jpg"), b"APPLEDOUBLE_RESOURCE").unwrap();
    fs::write(fake_d_drive.join("Zaloha").join("Thumbs.db"), b"WIN_THUMBS_DB").unwrap();

    // 2) 13 kopií realistické scény (tmavé pozadí vlevo, světlý objekt uprostřed, světlý parapet dole, závěs vpravo)
    // rozesetých v různých zálohách s RŮZNÝMI EXIF hlavičkami / velikostmi v bajtech / rozlišením
    let master = fake_d_drive.join("Zaloha_Hlavni").join("2024-05-20_14-00-00_master.jpg");
    fs::create_dir_all(master.parent().unwrap()).unwrap();
    let (mw, mh) = (1200u32, 900u32);
    let mut scene = RgbImage::new(mw, mh);
    for y in 0..mh {
        for x in 0..mw {
            let fx = (x as f32) / (mw as f32);
            let fy = (y as f32) / (mh as f32);
            let dx = fx - 0.50;
            let dy = fy - 0.45;
            let dist = (dx * dx + dy * dy).sqrt();
            let px = if fy > 0.72 {
                // Světlý parapet dole
                Rgb([225, 222, 215])
            } else if dist < 0.23 {
                // Světlý pes uprostřed
                let shade = (215.0 - dist * 260.0).clamp(120.0, 230.0) as u8;
                Rgb([shade, shade.saturating_sub(25), shade.saturating_sub(65)])
            } else if fx > 0.72 {
                // Závěs vpravo
                let fold = (((fx * 45.0).sin() * 25.0) + 95.0) as u8;
                Rgb([fold, fold + 10, fold + 15])
            } else {
                // Tmavá místnost vlevo
                Rgb([18, 20, 16])
            };
            scene.put_pixel(x, y, px);
        }
    }
    scene.save_with_format(&master, ImageFormat::Jpeg).unwrap();
    inject_test_exif_app1(&master, 1, 1200, 900, "Canon PowerShot");

    let orig_img = image::open(&master).unwrap();
    for i in 1..=12u32 {
        let copy_p = fake_d_drive
            .join(format!("Stara_zaloha_{i}"))
            .join(format!("pes_kopie_{i}.jpg"));
        fs::create_dir_all(copy_p.parent().unwrap()).unwrap();
        if i % 3 == 0 {
            let resized = orig_img.resize_exact(640, 480, image::imageops::FilterType::Triangle);
            resized.save_with_format(&copy_p, ImageFormat::Jpeg).unwrap();
        } else {
            orig_img.save_with_format(&copy_p, ImageFormat::Jpeg).unwrap();
        }
        // Každá kopie má odlišný EXIF řetězec -> odlišná velikost souboru i zcela jiný SHA-256!
        inject_test_exif_app1(&copy_p, 1, 640, 480, &format!("Edited_Copy_Tag_{i}_padding_{}", i * 137));
    }

    // Výchozí SortConfig nyní používá exact_and_visual, takže všech 12 upravených/zmenšených kopií odfiltruje!
    let sorter = PhotoSorter::new(SortConfig {
        source_dirs: vec![fake_d_drive],
        dest_dir: sorted_e.clone(),
        primary_mode: "time_only".to_string(),
        time_format: "Y/M".to_string(),
        duplicate_action: "skip".to_string(),
        rename_mode: "date_seq".to_string(),
        ..SortConfig::default()
    });
    let (mut plan, mut stats) = sorter.build_plan(None, None);
    sorter.execute_plan(&mut plan, &mut stats, None, None);

    assert_eq!(stats.other_found, 0, "Thumbs.db a ._pes.jpg musí být ignorovány");
    assert_eq!(stats.media_found, 13, "$RECYCLE.BIN, @eaDir a .thumbnails musí být ignorovány");
    assert_eq!(stats.originals_count, 1, "Z 13 kopií s různým EXIFem/rozlišením smí zůstat jen 1 originál!");
    assert_eq!(stats.skipped_duplicates, 12);
    assert_eq!(stats.processed_ok, 1);

    // 3) Ověření čistě pixelové shody: i v režimu "exact" (bez dHash) musí fotka s odlišným EXIFem a jinou velikostí v bajtech
    // splynout jako 100% přesný pixelový duplikát!
    let px_dir = tmp.path.join("pixel_exact_src");
    let px_dst = tmp.path.join("pixel_exact_dst");
    let px_a = px_dir.join("a.jpg");
    let px_b = px_dir.join("b_different_exif.jpg");
    write_sharp_jpeg(&px_a, 640, 480, 44);
    fs::copy(&px_a, &px_b).unwrap();
    inject_test_exif_app1(&px_a, 1, 640, 480, "Short");
    inject_test_exif_app1(
        &px_b,
        1,
        160,
        120,
        "Completely_Different_Long_EXIF_Header_Changing_File_Size_And_SHA256",
    );
    assert_ne!(
        fs::metadata(&px_a).unwrap().len(),
        fs::metadata(&px_b).unwrap().len()
    );

    let px_sorter = PhotoSorter::new(SortConfig {
        source_dirs: vec![px_dir],
        dest_dir: px_dst,
        primary_mode: "time_only".to_string(),
        time_format: "Y/M".to_string(),
        duplicate_detection: "exact".to_string(),
        duplicate_action: "skip".to_string(),
        dry_run: true,
        ..SortConfig::default()
    });
    let (_, px_stats) = px_sorter.build_plan(None, None);
    assert_eq!(px_stats.originals_count, 1);
    assert_eq!(px_stats.duplicates_exact, 1);
    assert_eq!(px_stats.skipped_duplicates, 1);
}
