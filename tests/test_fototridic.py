"""Automatické testy FotoTřídiče (100% offline v sandboxu)."""

from __future__ import annotations

import ast
import shutil
import tempfile
import unittest
from pathlib import Path

from PIL import Image, ImageDraw, ImageFilter

from src.albums import extract_specific_album_name, is_generic_folder_name
from src.cleaner import (
    action_delete_duplicate,
    action_delete_original,
    action_keep_both,
    render_thumbnail,
    scan_duplicate_pairs,
)
from src.sorter import (
    SortConfig,
    build_sort_plan,
    check_disk_space,
    execute_sort_plan,
    export_plan_to_csv,
    format_target_filename,
    parse_user_date,
    preview_example_paths,
    undo_last_run,
)


def _deg_to_dms(val: float):
    v = abs(val)
    d = int(v)
    m_float = (v - d) * 60
    m = int(m_float)
    s = round((m_float - m) * 60, 4)
    return (float(d), float(m), float(s))


def _make_photo(
    path: Path,
    size=(400, 300),
    pattern: str = "stripes",
    dt_str: str | None = None,
    gps: tuple[float, float] | None = None,
    quality: int = 92,
    blur_radius: float = 0.0,
    camera_make: str | None = None,
    camera_model: str | None = None,
) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    img = Image.new("RGB", size, (30, 60, 120))
    draw = ImageDraw.Draw(img)
    w, h = size
    if pattern == "stripes":
        for x in range(0, w, max(1, w // 10)):
            draw.rectangle([x, 0, x + w // 20, h], fill=(230, 180, 40))
        draw.ellipse([w // 4, h // 4, 3 * w // 4, 3 * h // 4], fill=(20, 140, 80))
    elif pattern == "diagonal":
        draw.polygon([(0, 0), (w, 0), (0, h)], fill=(210, 50, 50))
        draw.rectangle([w // 2, h // 2, w - 10, h - 10], fill=(240, 240, 240))
    elif pattern == "checker":
        step = max(1, w // 12)
        for y in range(0, h, step):
            for x in range(0, w, step):
                if ((x // step) + (y // step)) % 2 == 0:
                    draw.rectangle([x, y, x + step, y + step], fill=(250, 250, 250))

    if blur_radius > 0:
        img = img.filter(ImageFilter.GaussianBlur(radius=blur_radius))

    exif = img.getexif()
    has_exif = False
    if dt_str:
        exif[306] = dt_str
        exif[36867] = dt_str
        has_exif = True
    if camera_make:
        exif[271] = camera_make
        has_exif = True
    if camera_model:
        exif[272] = camera_model
        has_exif = True
    if gps:
        lat, lon = gps
        gps_ifd = {
            1: "N" if lat >= 0 else "S",
            2: _deg_to_dms(lat),
            3: "E" if lon >= 0 else "W",
            4: _deg_to_dms(lon),
        }
        exif[0x8825] = gps_ifd
        has_exif = True

    img.save(path, format="JPEG", quality=quality, exif=exif.tobytes() if has_exif else b"")


class FotoTridicTests(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp(prefix="fototridic_test_"))
        self.src = self.tmp / "zdroj"
        self.dst = self.tmp / "cil"
        self.src.mkdir()

    def tearDown(self) -> None:
        shutil.rmtree(self.tmp, ignore_errors=True)

    def test_zero_network_imports_in_src(self) -> None:
        forbidden = {"urllib", "requests", "http", "socket", "httpx", "aiohttp", "ftplib", "smtplib"}
        src_root = Path(__file__).resolve().parent.parent / "src"
        for pyfile in src_root.glob("*.py"):
            tree = ast.parse(pyfile.read_text(encoding="utf-8"))
            for node in ast.walk(tree):
                if isinstance(node, ast.Import):
                    for alias in node.names:
                        top = alias.name.split(".")[0]
                        self.assertNotIn(top, forbidden, f"Zakázaný síťový import {top} v {pyfile.name}")
                elif isinstance(node, ast.ImportFrom) and node.module:
                    top = node.module.split(".")[0]
                    self.assertNotIn(top, forbidden, f"Zakázaný síťový import {top} v {pyfile.name}")

    def test_time_sorting_and_exact_duplicate_subfolder(self) -> None:
        # Originál z května 2024
        orig = self.src / "vylet" / "IMG_1001.jpg"
        _make_photo(orig, pattern="stripes", dt_str="2024:05:14 10:20:30")

        # Přesný duplikát v jiné podsložce pod jiným názvem
        dup = self.src / "zaloha" / "IMG_1001_kopie.jpg"
        dup.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(orig, dup)

        # Jiná fotka z října 2023 (datum pouze v názvu souboru — WhatsApp)
        wa = self.src / "IMG-20231002-WA0005.jpg"
        _make_photo(wa, pattern="diagonal", dt_str=None)

        cfg = SortConfig(
            source_dir=self.src,
            dest_dir=self.dst,
            primary_mode="time",
            time_format="Y/YM",
            operation="copy",
            duplicate_mode="exact",
            duplicate_action="subfolder",
        )
        plan = build_sort_plan(cfg)
        self.assertEqual(plan.originals_count, 2)
        self.assertEqual(plan.exact_dups_count, 1)

        res = execute_sort_plan(plan)
        self.assertEqual(res.errors, [])
        self.assertEqual(res.originals_done, 2)
        self.assertEqual(res.duplicates_done, 1)

        # Ověření přesné cílové struktury včetně podsložky duplikáty u originálu!
        self.assertTrue((self.dst / "2024" / "2024-05" / "IMG_1001.jpg").exists())
        self.assertTrue((self.dst / "2024" / "2024-05" / "duplikáty" / "IMG_1001_kopie.jpg").exists())
        self.assertTrue((self.dst / "2023" / "2023-10" / "IMG-20231002-WA0005.jpg").exists())

        # Export CSV
        csv_file = self.tmp / "report.csv"
        export_plan_to_csv(plan, csv_file)
        self.assertTrue(csv_file.exists())

    def test_offline_location_sorting_and_combinations(self) -> None:
        # Praha + Vídeň + bez GPS
        p_praha = self.src / "praha.jpg"
        p_viden = self.src / "viden.jpg"
        p_nogps = self.src / "doma.jpg"
        _make_photo(p_praha, pattern="stripes", dt_str="2024:07:20 12:00:00", gps=(50.0755, 14.4378))
        _make_photo(p_viden, pattern="diagonal", dt_str="2024:07:21 15:00:00", gps=(48.2082, 16.3738))
        _make_photo(p_nogps, pattern="checker", dt_str="2024:07:22 18:00:00", gps=None)

        # Duplikát fotky z Vídně
        p_viden_dup = self.src / "viden_kopie.jpg"
        shutil.copy2(p_viden, p_viden_dup)

        cfg = SortConfig(
            source_dir=self.src,
            dest_dir=self.dst,
            primary_mode="location_time",
            time_format="Y/M_name/D",
            location_format="country/city",
            no_gps_behavior="folder",
            operation="copy",
        )
        plan = build_sort_plan(cfg)
        res = execute_sort_plan(plan)
        self.assertEqual(res.errors, [])
        self.assertEqual(res.originals_done, 3)
        self.assertEqual(res.duplicates_done, 1)

        # Česko + Rakousko + Bez_polohy
        self.assertTrue((self.dst / "Česko").is_dir())
        self.assertTrue((self.dst / "Rakousko").is_dir())
        self.assertTrue((self.dst / "Bez_polohy" / "2024" / "07 - Červenec" / "22" / "doma.jpg").exists())

        # Duplikát z Vídně musí být v podsložce duplikáty přímo u originálu v Rakousku!
        viden_origs = list((self.dst / "Rakousko").rglob("viden.jpg"))
        self.assertEqual(len(viden_origs), 1)
        expected_dup = viden_origs[0].parent / "duplikáty" / "viden_kopie.jpg"
        self.assertTrue(expected_dup.exists(), f"Chybí duplikát na očekávané cestě: {expected_dup}")

    def test_visual_duplicate_keeps_higher_quality_as_original(self) -> None:
        # Plné rozlišení s EXIF
        hi_res = self.src / "foto_original.jpg"
        _make_photo(hi_res, size=(800, 600), pattern="stripes", dt_str="2024:03:10 09:00:00", quality=95)

        # Zmenšená, překomprimovaná kopie bez EXIF (jako po poslání přes chat)
        lo_res = self.src / "foto_zmensena.jpg"
        _make_photo(lo_res, size=(320, 240), pattern="stripes", dt_str=None, quality=65)

        # Úplně jiná fotka (nesmí se splést s duplikátem!)
        other = self.src / "jina_fotka.jpg"
        _make_photo(other, size=(640, 480), pattern="diagonal", dt_str="2024:03:11 11:00:00", quality=90)

        cfg = SortConfig(
            source_dir=self.src,
            dest_dir=self.dst,
            primary_mode="time",
            time_format="YM",
            duplicate_mode="exact_and_visual",
            visual_threshold=4,
            operation="copy",
        )
        plan = build_sort_plan(cfg)
        self.assertEqual(plan.originals_count, 2)
        self.assertEqual(plan.visual_dups_count, 1)

        res = execute_sort_plan(plan)
        self.assertEqual(res.errors, [])
        self.assertTrue((self.dst / "2024-03" / "foto_original.jpg").exists())
        self.assertTrue((self.dst / "2024-03" / "jina_fotka.jpg").exists())
        self.assertTrue((self.dst / "2024-03" / "duplikáty" / "foto_zmensena.jpg").exists())

    def test_incremental_rerun_and_move_undo(self) -> None:
        # 1. běh (přesun)
        f1 = self.src / "batch1" / "A.jpg"
        _make_photo(f1, pattern="stripes", dt_str="2025:01:05 08:00:00")

        cfg1 = SortConfig(
            source_dir=self.src,
            dest_dir=self.dst,
            primary_mode="time",
            time_format="Y/YM/YMD",
            operation="move",
            remove_empty_source_dirs=True,
        )
        plan1 = build_sort_plan(cfg1)
        res1 = execute_sort_plan(plan1)
        self.assertEqual(res1.errors, [])
        moved_target = self.dst / "2025" / "2025-01" / "2025-01-05" / "A.jpg"
        self.assertTrue(moved_target.exists())
        self.assertFalse(f1.exists())
        self.assertFalse((self.src / "batch1").exists())

        # Undo 1. běhu — soubor musí zpět na původní místo!
        assert res1.undo_journal_path is not None
        reverted, errs = undo_last_run(res1.undo_journal_path)
        self.assertEqual(errs, [])
        self.assertEqual(reverted, 1)
        self.assertTrue(f1.exists())
        self.assertFalse(moved_target.exists())

        # Znovu roztřídit (copy) a pak přidat do zdroje nový batch se shodným souborem -> musí do duplikátů v cíli!
        cfg2 = SortConfig(
            source_dir=self.src,
            dest_dir=self.dst,
            primary_mode="time",
            time_format="Y",
            operation="copy",
            scan_existing_dest=True,
        )
        execute_sort_plan(build_sort_plan(cfg2))
        self.assertTrue((self.dst / "2025" / "A.jpg").exists())

        src2 = self.tmp / "zdroj2"
        src2.mkdir()
        shutil.copy2(f1, src2 / "A_znovu.jpg")

        # A) Výchozí režim slučování (skip_already_in_dest=True): fotka již v cíli existuje -> přeskočí se (nemnoží duplikáty!)
        cfg3_merge = SortConfig(
            source_dir=src2,
            dest_dir=self.dst,
            primary_mode="time",
            time_format="Y",
            operation="copy",
            scan_existing_dest=True,
            skip_already_in_dest=True,
        )
        plan3_merge = build_sort_plan(cfg3_merge)
        self.assertEqual(plan3_merge.originals_count, 0)
        self.assertEqual(plan3_merge.exact_dups_count, 0)
        self.assertEqual(plan3_merge.already_in_dest_count, 1)
        execute_sort_plan(plan3_merge)
        self.assertFalse((self.dst / "2025" / "duplikáty" / "A_znovu.jpg").exists())

        # B) Volitelný režim (skip_already_in_dest=False): uloží duplikát oproti cíli do podsložky duplikáty
        cfg3 = SortConfig(
            source_dir=src2,
            dest_dir=self.dst,
            primary_mode="time",
            time_format="Y",
            operation="copy",
            scan_existing_dest=True,
            skip_already_in_dest=False,
        )
        plan3 = build_sort_plan(cfg3)
        self.assertEqual(plan3.originals_count, 0)
        self.assertEqual(plan3.exact_dups_count, 1)
        execute_sort_plan(plan3)
        self.assertTrue((self.dst / "2025" / "duplikáty" / "A_znovu.jpg").exists())

    def test_live_preview_examples(self) -> None:
        cfg = SortConfig(source_dir=self.src, dest_dir=self.dst, primary_mode="time_location", time_format="Y/M_name", location_format="country - city")
        orig, dup = preview_example_paths(cfg)
        self.assertIn("2024", orig)
        self.assertIn("05 - Květen", orig)
        self.assertIn("Česko - Praha", orig)
        self.assertIn("duplikáty", dup)

    def test_duplicate_cleaner_scan_and_actions(self) -> None:
        # 1) Připravíme roztříděnou složku s originálem + přesným duplikátem + vizuálním duplikátem
        p1 = self.src / "vylet1.jpg"
        _make_photo(p1, size=(800, 600), pattern="stripes", dt_str="2024:06:10 14:00:00", gps=(50.0755, 14.4378), quality=95)
        p1_exact = self.src / "vylet1_kopie.jpg"
        shutil.copy2(p1, p1_exact)

        p2 = self.src / "vylet2.jpg"
        _make_photo(p2, size=(800, 600), pattern="diagonal", dt_str="2024:06:11 10:00:00", quality=95)
        p2_small = self.src / "vylet2_mala.jpg"
        _make_photo(p2_small, size=(320, 240), pattern="diagonal", dt_str=None, quality=70)

        p3 = self.src / "vylet3.jpg"
        _make_photo(p3, size=(600, 450), pattern="checker", dt_str="2024:08:01 12:00:00", quality=92)
        p3_exact = self.src / "vylet3_kopie.jpg"
        shutil.copy2(p3, p3_exact)

        cfg = SortConfig(
            source_dir=self.src,
            dest_dir=self.dst,
            primary_mode="time",
            time_format="Y/YM",
            duplicate_mode="exact_and_visual",
            visual_threshold=4,
            operation="copy",
        )
        execute_sort_plan(build_sort_plan(cfg))

        # Sken podsložek duplikáty
        pairs = scan_duplicate_pairs(self.dst, dup_folder_name="duplikáty", scan_mode="subfolders")
        self.assertEqual(len(pairs), 3)

        by_dup_name = {p.duplicate_path.name: p for p in pairs}
        self.assertEqual(by_dup_name["vylet1_kopie.jpg"].match_type, "exact")
        self.assertEqual(by_dup_name["vylet2_mala.jpg"].match_type, "visual")
        self.assertEqual(by_dup_name["vylet3_kopie.jpg"].match_type, "exact")
        self.assertIn("Česko", by_dup_name["vylet1_kopie.jpg"].original_loc)

        # Test náhledu
        thumb = render_thumbnail(by_dup_name["vylet1_kopie.jpg"].original_path)
        self.assertIsNotNone(thumb)

        # Akce 1: Smazat duplikát (vpravo)
        action_delete_duplicate(by_dup_name["vylet1_kopie.jpg"], use_recycle_bin=False)
        self.assertFalse(by_dup_name["vylet1_kopie.jpg"].duplicate_path.exists())
        self.assertTrue(by_dup_name["vylet1_kopie.jpg"].original_path.exists())

        # Akce 2: Smazat originál (vlevo) a povýšit pravou fotku z podsložky duplikáty
        p2_pair = by_dup_name["vylet2_mala.jpg"]
        old_orig_p2 = p2_pair.original_path
        promoted = action_delete_original(p2_pair, promote_duplicate=True, use_recycle_bin=False)
        self.assertFalse(old_orig_p2.exists())
        self.assertIsNotNone(promoted)
        assert promoted is not None
        self.assertTrue(promoted.exists())
        self.assertEqual(promoted.parent, old_orig_p2.parent)
        # Podsložka 2024-06/duplikáty je teď prázdná -> musela se uklidit
        self.assertFalse((self.dst / "2024" / "2024-06" / "duplikáty").exists())

        # Akce 3: Zachovat obě a vyjmout z duplikátů k originálu
        p3_pair = by_dup_name["vylet3_kopie.jpg"]
        moved_p3 = action_keep_both(p3_pair, promote_out_of_dups=True)
        self.assertIsNotNone(moved_p3)
        assert moved_p3 is not None
        self.assertTrue(p3_pair.original_path.exists())
        self.assertTrue(moved_p3.exists())
        self.assertEqual(moved_p3.parent, p3_pair.original_path.parent)
        self.assertFalse((self.dst / "2024" / "2024-08" / "duplikáty").exists())

        # Sken režim "all" nad neroztříděnou zdrojovou složkou
        all_pairs = scan_duplicate_pairs(self.src, scan_mode="all", check_visual=True, visual_threshold=4)
        self.assertEqual(len(all_pairs), 3)

    def test_date_renaming_min_size_and_disk_check(self) -> None:
        from datetime import datetime

        dt = datetime(2024, 5, 14, 15, 30, 22)
        self.assertEqual(format_target_filename("IMG_1234.jpg", dt, "keep"), "IMG_1234.jpg")
        self.assertEqual(
            format_target_filename("IMG_1234.jpg", dt, "date_prefix"),
            "2024-05-14_15-30-22_IMG_1234.jpg",
        )
        # Nedvojí prefix, pokud už v názvu je
        self.assertEqual(
            format_target_filename("2024-05-14_15-30-22_IMG_1234.jpg", dt, "date_prefix"),
            "2024-05-14_15-30-22_IMG_1234.jpg",
        )
        self.assertEqual(
            format_target_filename("IMG_1234.jpg", dt, "date_only"),
            "2024-05-14_15-30-22.jpg",
        )

        # Velká fotka + malá miniatura (< 15 KB)
        big = self.src / "velka.jpg"
        _make_photo(big, size=(1200, 900), pattern="stripes", dt_str="2024:05:14 15:30:22", quality=98)
        tiny = self.src / "ikona.jpg"
        _make_photo(tiny, size=(32, 32), pattern="checker", dt_str="2024:05:14 15:30:22", quality=50)

        cfg = SortConfig(
            source_dir=self.src,
            dest_dir=self.dst,
            primary_mode="time",
            time_format="Y/YM",
            rename_mode="date_prefix",
            min_file_size_kb=15,
            operation="copy",
        )
        plan = build_sort_plan(cfg)
        self.assertEqual(plan.originals_count, 1)
        self.assertEqual(plan.skipped_count, 1)
        has_space, req_b, free_b = check_disk_space(plan)
        self.assertTrue(has_space)
        self.assertGreater(req_b, 0)
        self.assertGreater(free_b, 0)

        res = execute_sort_plan(plan)
        self.assertEqual(res.errors, [])
        self.assertTrue((self.dst / "2024" / "2024-05" / "2024-05-14_15-30-22_velka.jpg").exists())
        self.assertFalse((self.dst / "2024" / "2024-05" / "2024-05-14_15-30-22_ikona.jpg").exists())

    def test_sidecars_pairing_rename_undo_and_cleaner(self) -> None:
        # Fotka + .xmp + .AAE sidecar + duplikát se svým .AAE
        orig = self.src / "IMG_5000.jpg"
        _make_photo(orig, size=(600, 400), pattern="stripes", dt_str="2024:09:12 18:45:00")
        (self.src / "IMG_5000.xmp").write_text("<x:xmpmeta/>", encoding="utf-8")
        (self.src / "IMG_5000.AAE").write_text("<plist/>", encoding="utf-8")

        dup_dir = self.src / "kopie"
        dup_dir.mkdir()
        dup = dup_dir / "IMG_5000_dup.jpg"
        shutil.copy2(orig, dup)
        (dup_dir / "IMG_5000_dup.AAE").write_text("<plist>dup</plist>", encoding="utf-8")

        cfg = SortConfig(
            source_dir=self.src,
            dest_dir=self.dst,
            primary_mode="time",
            time_format="Y/YM",
            rename_mode="date_prefix",
            pair_sidecars=True,
            operation="move",
        )
        plan = build_sort_plan(cfg)
        self.assertEqual(plan.originals_count, 1)
        self.assertEqual(plan.exact_dups_count, 1)
        self.assertEqual(plan.sidecars_count, 3)

        res = execute_sort_plan(plan)
        self.assertEqual(res.errors, [])
        self.assertEqual(res.sidecars_done, 3)

        # Originál i jeho sidecary přejmenovány shodně!
        target_dir = self.dst / "2024" / "2024-09"
        self.assertTrue((target_dir / "2024-09-12_18-45-00_IMG_5000.jpg").exists())
        self.assertTrue((target_dir / "2024-09-12_18-45-00_IMG_5000.xmp").exists())
        self.assertTrue((target_dir / "2024-09-12_18-45-00_IMG_5000.AAE").exists())
        # Duplikát i jeho sidecar v podsložce duplikáty!
        self.assertTrue((target_dir / "duplikáty" / "IMG_5000_dup.jpg").exists())
        self.assertTrue((target_dir / "duplikáty" / "IMG_5000_dup.AAE").exists())

        # Cleaner smaže duplikát i jeho .AAE a uklidí prázdnou složku duplikáty!
        pairs = scan_duplicate_pairs(self.dst, dup_folder_name="duplikáty", scan_mode="subfolders")
        self.assertEqual(len(pairs), 1)
        action_delete_duplicate(pairs[0], use_recycle_bin=False)
        self.assertFalse((target_dir / "duplikáty").exists())

        # Undo vrátí zbývající originál i jeho .xmp a .AAE zpět do zdroje
        assert res.undo_journal_path is not None
        reverted, _ = undo_last_run(res.undo_journal_path)
        self.assertGreaterEqual(reverted, 3)
        self.assertTrue((self.src / "IMG_5000.jpg").exists())
        self.assertTrue((self.src / "IMG_5000.xmp").exists())
        self.assertTrue((self.src / "IMG_5000.AAE").exists())

    def test_date_range_filter(self) -> None:
        from datetime import date

        self.assertEqual(parse_user_date("2024", is_end=False), date(2024, 1, 1))
        self.assertEqual(parse_user_date("2024", is_end=True), date(2024, 12, 31))
        self.assertEqual(parse_user_date("2.2024", is_end=True), date(2024, 2, 29))  # přestupný rok!
        self.assertEqual(parse_user_date("14.5.2024"), date(2024, 5, 14))
        self.assertEqual(parse_user_date("2024-05-14"), date(2024, 5, 14))
        with self.assertRaises(ValueError):
            parse_user_date("nesmysl")

        _make_photo(self.src / "stara.jpg", pattern="stripes", dt_str="2023:12:31 23:59:00")
        _make_photo(self.src / "leto.jpg", pattern="diagonal", dt_str="2024:07:15 12:00:00")
        _make_photo(self.src / "nova.jpg", pattern="checker", dt_str="2025:01:02 08:00:00")

        cfg = SortConfig(
            source_dir=self.src,
            dest_dir=self.dst,
            primary_mode="time",
            time_format="Y/YM",
            date_from=parse_user_date("2024", is_end=False),
            date_to=parse_user_date("2024", is_end=True),
            operation="copy",
        )
        plan = build_sort_plan(cfg)
        self.assertEqual(plan.originals_count, 1)
        self.assertEqual(plan.skipped_count, 2)
        res = execute_sort_plan(plan)
        self.assertEqual(res.errors, [])
        self.assertTrue((self.dst / "2024" / "2024-07" / "leto.jpg").exists())
        self.assertFalse((self.dst / "2023").exists())
        self.assertFalse((self.dst / "2025").exists())

    def test_other_files_preserved_folder_structure_and_undo(self) -> None:
        # Přesně scénář uživatele: fotky v kořeni + 3 složky s PDF/XLSX a smíchanou fotkou uvnitř
        f1 = self.src / "foto1.jpg"
        f2 = self.src / "foto2.jpg"
        _make_photo(f1, pattern="stripes", dt_str="2024:05:10 10:00:00")
        (self.src / "foto1.xmp").write_text("<xmp/>", encoding="utf-8")
        _make_photo(f2, pattern="diagonal", dt_str="2024:05:11 11:00:00")
        (self.src / "poznamka.txt").write_text("poznámka", encoding="utf-8")

        # 3 různé složky s PDF / XLSX (a ve druhé je navíc i fotka!)
        d1 = self.src / "Slozka_Smlouvy"
        d2 = self.src / "Slozka_Dovca"
        d3 = self.src / "Slozka_Prace" / "Podslozka"
        d1.mkdir(parents=True)
        d2.mkdir(parents=True)
        d3.mkdir(parents=True)

        (d1 / "smlouva.pdf").write_bytes(b"%PDF-1.4 smlouva")
        (d2 / "letenka.pdf").write_bytes(b"%PDF-1.4 letenka")
        _make_photo(d2 / "foto_z_dovci.jpg", pattern="checker", dt_str="2024:07:03 15:00:00")
        (d3 / "vykaz.xlsx").write_bytes(b"PK\x03\x04 vykaz")

        cfg = SortConfig(
            source_dir=self.src,
            dest_dir=self.dst,
            primary_mode="time",
            time_format="Y/YM",
            pair_sidecars=True,
            move_other_files=True,
            other_folder_name="Ostatní_soubory",
            operation="move",
            remove_empty_source_dirs=True,
        )
        plan = build_sort_plan(cfg)
        self.assertEqual(plan.originals_count, 3)
        self.assertEqual(plan.others_count, 4)
        self.assertEqual(plan.sidecars_count, 1)

        res = execute_sort_plan(plan)
        self.assertEqual(res.errors, [])
        self.assertEqual(res.originals_done, 3)
        self.assertEqual(res.others_done, 4)
        self.assertEqual(res.sidecars_done, 1)

        # Všechny 3 fotky (včetně té ze Slozka_Dovca) se roztřídily podle měsíců
        self.assertTrue((self.dst / "2024" / "2024-05" / "foto1.jpg").exists())
        self.assertTrue((self.dst / "2024" / "2024-05" / "foto1.xmp").exists())
        self.assertTrue((self.dst / "2024" / "2024-05" / "foto2.jpg").exists())
        self.assertTrue((self.dst / "2024" / "2024-07" / "foto_z_dovci.jpg").exists())

        # Ostatní soubory jsou bokem v Ostatní_soubory se zachováním nadřazených složek!
        other_root = self.dst / "Ostatní_soubory"
        self.assertTrue((other_root / "poznamka.txt").exists())
        self.assertTrue((other_root / "Slozka_Smlouvy" / "smlouva.pdf").exists())
        self.assertTrue((other_root / "Slozka_Dovca" / "letenka.pdf").exists())
        self.assertFalse((other_root / "Slozka_Dovca" / "foto_z_dovci.jpg").exists())
        self.assertTrue((other_root / "Slozka_Prace" / "Podslozka" / "vykaz.xlsx").exists())
        # Sidecar patřící k fotce nesmí skončit v Ostatní_soubory
        self.assertFalse((other_root / "foto1.xmp").exists())

        # Vyprázdněné zdrojové složky byly uklizeny
        self.assertFalse(d1.exists())
        self.assertFalse(d2.exists())
        self.assertFalse((self.src / "Slozka_Prace").exists())

        # Undo vrátí zpět fotky, sidecar i všechny PDF/XLSX/TXT do původních složek!
        assert res.undo_journal_path is not None
        reverted, errs = undo_last_run(res.undo_journal_path)
        self.assertEqual(errs, [])
        self.assertEqual(reverted, 8)  # 3 fotky + 1 sidecar + 4 ostatní soubory
        self.assertTrue((d1 / "smlouva.pdf").exists())
        self.assertTrue((d2 / "letenka.pdf").exists())
        self.assertTrue((d2 / "foto_z_dovci.jpg").exists())
        self.assertTrue((d3 / "vykaz.xlsx").exists())
        self.assertTrue((self.src / "poznamka.txt").exists())
        self.assertTrue((self.src / "foto1.xmp").exists())
        self.assertFalse(other_root.exists())

    def test_specific_album_folders_vs_generic_folders(self) -> None:
        # 1) Pravidla obecných vs. specifických názvů
        for generic in ("DCIM", "100APPLE", "Camera", "Záloha 2024", "WhatsApp Images", "Nová složka (2)", "2024-05", "05 - Květen"):
            self.assertTrue(is_generic_folder_name(generic), f"Mělo být obecné: {generic}")
        for specific in ("Svatba Jana a Petr", "Chorvatsko", "Narozeniny babičky", "Vánoce u našich"):
            self.assertFalse(is_generic_folder_name(specific), f"Mělo být specifické: {specific}")

        # 2) Fotka v obecné složce DCIM vs. fotka ve specifické složce Svatba + duplikát v Záloha\DCIM
        p_dcim = self.src / "Záloha 2024" / "DCIM" / "100APPLE" / "IMG_001.jpg"
        _make_photo(p_dcim, pattern="stripes", dt_str="2024:07:10 10:00:00")
        self.assertIsNone(extract_specific_album_name(p_dcim, self.src))

        p_svatba = self.src / "2024" / "Svatba" / "DCIM" / "IMG_050.jpg"
        _make_photo(p_svatba, pattern="diagonal", dt_str="2024:07:20 14:00:00")
        self.assertEqual(extract_specific_album_name(p_svatba, self.src), "Svatba")

        # Přesná kopie svatební fotky ležící v nepořádku Záloha\Mobil
        p_svatba_dup = self.src / "Záloha" / "Mobil" / "IMG_050.jpg"
        p_svatba_dup.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(p_svatba, p_svatba_dup)

        # Varianta A: podsložka uvnitř měsíce
        dst_sub = self.tmp / "cil_sub"
        cfg_sub = SortConfig(
            source_dir=self.src,
            dest_dir=dst_sub,
            primary_mode="time",
            time_format="Y/YM",
            album_mode="subfolder",
            operation="copy",
        )
        res_sub = execute_sort_plan(build_sort_plan(cfg_sub))
        self.assertEqual(res_sub.errors, [])
        # Obecná DCIM fotka jde přímo do měsíce (bez podsložky DCIM/100APPLE!)
        self.assertTrue((dst_sub / "2024" / "2024-07" / "IMG_001.jpg").exists())
        # Specifická složka Svatba vytvoří čistou podsložku uvnitř měsíce a duplikát jde do Svatba\duplikáty!
        self.assertTrue((dst_sub / "2024" / "2024-07" / "Svatba" / "IMG_050.jpg").exists())
        self.assertTrue((dst_sub / "2024" / "2024-07" / "Svatba" / "duplikáty" / "IMG_050.jpg").exists())

        # Varianta B: štítek v názvu fotky (žádné podsložky navíc)
        dst_tag = self.tmp / "cil_tag"
        cfg_tag = SortConfig(
            source_dir=self.src,
            dest_dir=dst_tag,
            primary_mode="time",
            time_format="Y/YM",
            album_mode="filename_tag",
            operation="copy",
        )
        res_tag = execute_sort_plan(build_sort_plan(cfg_tag))
        self.assertEqual(res_tag.errors, [])
        self.assertTrue((dst_tag / "2024" / "2024-07" / "IMG_001.jpg").exists())
        self.assertTrue((dst_tag / "2024" / "2024-07" / "Svatba_IMG_050.jpg").exists())
        self.assertTrue((dst_tag / "2024" / "2024-07" / "duplikáty" / "IMG_050.jpg").exists())

        # Varianta C: Třídit JEN NA ROKY ("Y") + zachovat spešl názvy ("subfolder", "album_first", "standalone")
        dst_yr = self.tmp / "cil_year_sub"
        execute_sort_plan(build_sort_plan(SortConfig(
            source_dir=self.src, dest_dir=dst_yr, primary_mode="time", time_format="Y", album_mode="subfolder"
        )))
        self.assertTrue((dst_yr / "2024" / "IMG_001.jpg").exists())
        self.assertTrue((dst_yr / "2024" / "Svatba" / "IMG_050.jpg").exists())
        self.assertTrue((dst_yr / "2024" / "Svatba" / "duplikáty" / "IMG_050.jpg").exists())

        dst_af = self.tmp / "cil_album_first"
        execute_sort_plan(build_sort_plan(SortConfig(
            source_dir=self.src, dest_dir=dst_af, primary_mode="time", time_format="Y", album_mode="album_first"
        )))
        self.assertTrue((dst_af / "2024" / "IMG_001.jpg").exists())
        self.assertTrue((dst_af / "Svatba" / "2024" / "IMG_050.jpg").exists())

        dst_st = self.tmp / "cil_standalone"
        execute_sort_plan(build_sort_plan(SortConfig(
            source_dir=self.src, dest_dir=dst_st, primary_mode="time", time_format="Y", album_mode="standalone"
        )))
        self.assertTrue((dst_st / "2024" / "IMG_001.jpg").exists())
        self.assertTrue((dst_st / "Svatba" / "IMG_050.jpg").exists())

    def test_multiple_source_folders_dedup_albums_others_and_undo(self) -> None:
        dir_svatba = self.tmp / "Svatba"
        dir_chorvatsko = self.tmp / "Chorvatsko"
        dir_zaloha = self.tmp / "Záloha_Mobil"
        dir_svatba.mkdir()
        dir_chorvatsko.mkdir()
        dir_zaloha.mkdir()

        _make_photo(dir_svatba / "IMG_10.jpg", pattern="stripes", dt_str="2024:06:15 14:00:00")
        (dir_svatba / "pozvanka.pdf").write_bytes(b"%PDF pozvanka")

        _make_photo(dir_chorvatsko / "IMG_20.jpg", pattern="diagonal", dt_str="2024:08:02 11:00:00")
        (dir_chorvatsko / "ubytovani.pdf").write_bytes(b"%PDF ubytovani")

        # Duplikát ze Svatby pohozený v jiné vybrané složce Záloha_Mobil + další běžná fotka
        shutil.copy2(dir_svatba / "IMG_10.jpg", dir_zaloha / "IMG_10_dup.jpg")
        _make_photo(dir_zaloha / "IMG_30.jpg", pattern="checker", dt_str="2024:09:01 09:00:00")

        cfg = SortConfig(
            source_dirs=[dir_svatba, dir_chorvatsko, dir_zaloha],
            dest_dir=self.dst,
            primary_mode="time",
            time_format="Y",
            album_mode="subfolder",
            move_other_files=True,
            operation="move",
        )
        plan = build_sort_plan(cfg)
        self.assertEqual(plan.originals_count, 3)
        self.assertEqual(plan.exact_dups_count, 1)
        self.assertEqual(plan.others_count, 2)

        res = execute_sort_plan(plan)
        self.assertEqual(res.errors, [])

        # Ověření výsledné struktury ze 3 složek naráz
        self.assertTrue((self.dst / "2024" / "Svatba" / "IMG_10.jpg").exists())
        self.assertTrue((self.dst / "2024" / "Svatba" / "duplikáty" / "IMG_10_dup.jpg").exists())
        self.assertTrue((self.dst / "2024" / "Chorvatsko" / "IMG_20.jpg").exists())
        self.assertTrue((self.dst / "2024" / "IMG_30.jpg").exists())
        self.assertTrue((self.dst / "Ostatní_soubory" / "Svatba" / "pozvanka.pdf").exists())
        self.assertTrue((self.dst / "Ostatní_soubory" / "Chorvatsko" / "ubytovani.pdf").exists())

        # Undo vrátí vše zpět do všech 3 původních složek!
        assert res.undo_journal_path is not None
        reverted, errs = undo_last_run(res.undo_journal_path)
        self.assertEqual(errs, [])
        self.assertEqual(reverted, 6)
        self.assertTrue((dir_svatba / "IMG_10.jpg").exists())
        self.assertTrue((dir_svatba / "pozvanka.pdf").exists())
        self.assertTrue((dir_chorvatsko / "IMG_20.jpg").exists())
        self.assertTrue((dir_chorvatsko / "ubytovani.pdf").exists())
        self.assertTrue((dir_zaloha / "IMG_10_dup.jpg").exists())
        self.assertTrue((dir_zaloha / "IMG_30.jpg").exists())

    def test_smart_features_events_bursts_screenshots_blur_corrupt_timeshift_backup(self) -> None:
        # #6 Time Shift: Canon na Silvestra 23:30 (+1h jen pro Canon -> přeskočí do 2025!), iPhone zůstane 2024
        _make_photo(
            self.src / "canon_silvestr.jpg",
            pattern="checker",
            dt_str="2024:12:31 23:30:00",
            camera_make="Canon",
            camera_model="Canon EOS R6",
        )
        _make_photo(
            self.src / "iphone_silvestr.jpg",
            pattern="stripes",
            dt_str="2024:12:31 23:30:00",
            camera_make="Apple",
            camera_model="iPhone 15",
        )

        # #3 Screenshot + WhatsApp chat
        scr_img = Image.new("RGB", (1080, 2400), (20, 20, 20))
        scr_img.save(self.src / "Screenshot_20240510-091500.png", format="PNG")
        _make_photo(self.src / "IMG-20240510-WA0009.jpg", pattern="diagonal", dt_str=None)

        # #4 Poškozený soubor + silně rozmazaná fotka
        (self.src / "vadna.jpg").write_bytes(b"\xff\xd8\xff\xe0BROKEN_JPEG_DATA")
        _make_photo(self.src / "rozmazana_kapsa.jpg", pattern="stripes", dt_str="2024:08:10 12:00:00", blur_radius=14.0)

        # #1 Událost (4 fotky během hodiny) + sériové snímky (3 fotky během 2 sekund, prostřední nejostřejší!)
        _make_photo(self.src / "vylet_1.jpg", pattern="checker", dt_str="2024:06:20 10:00:00", blur_radius=1.0)
        _make_photo(self.src / "vylet_2_ostra.jpg", pattern="checker", dt_str="2024:06:20 10:00:01", blur_radius=0.0)
        _make_photo(self.src / "vylet_3.jpg", pattern="checker", dt_str="2024:06:20 10:00:02", blur_radius=1.0)
        _make_photo(self.src / "vylet_4.jpg", pattern="diagonal", dt_str="2024:06:20 10:30:00", blur_radius=0.0)

        backup_dir = self.tmp / "zaloha_2_kopie"

        cfg = SortConfig(
            source_dir=self.src,
            dest_dir=self.dst,
            backup_dest_dir=backup_dir,
            primary_mode="time",
            time_format="Y",
            duplicate_mode="exact",
            time_shift_hours=1,
            time_shift_filter="Canon",
            separate_screenshots_chats=True,
            detect_corrupt=True,
            detect_blurry=True,
            blur_threshold=45.0,
            auto_cluster_events=True,
            event_gap_hours=6.0,
            event_min_photos=4,
            separate_bursts=True,
            burst_window_sec=2.0,
            burst_min_photos=3,
            operation="copy",
        )
        plan = build_sort_plan(cfg)
        res = execute_sort_plan(plan)
        self.assertEqual(res.errors, [])

        # #6 Canon posunut do 2025, iPhone zůstal v 2024
        self.assertTrue((self.dst / "2025" / "canon_silvestr.jpg").exists())
        self.assertTrue((self.dst / "2024" / "iphone_silvestr.jpg").exists())

        # #3 Screenshot a WhatsApp odděleny do vlastních složek
        self.assertTrue((self.dst / "Screenshoty" / "2024" / "Screenshot_20240510-091500.png").exists())
        self.assertTrue((self.dst / "Zprávy_a_chaty" / "2024" / "IMG-20240510-WA0009.jpg").exists())

        # #4 Poškozený soubor v Poškozené, rozmazaná fotka v 2024\rozmazané
        self.assertTrue((self.dst / "Poškozené" / "vadna.jpg").exists())
        self.assertTrue((self.dst / "2024" / "rozmazané" / "rozmazana_kapsa.jpg").exists())

        # #1 Událost 20.06.2024 seskupena a ze 3 sériových snímků zůstal v hlavní složce ten nejostřejší!
        ev_dir = self.dst / "2024" / "Událost 20.06.2024"
        self.assertTrue((ev_dir / "vylet_2_ostra.jpg").exists())
        self.assertTrue((ev_dir / "vylet_4.jpg").exists())
        self.assertTrue((ev_dir / "série" / "vylet_1.jpg").exists())
        self.assertTrue((ev_dir / "série" / "vylet_3.jpg").exists())

        # #5 Druhá záložní kopie na druhém místě existuje se stejnou strukturou!
        self.assertTrue((backup_dir / "2025" / "canon_silvestr.jpg").exists())
        self.assertTrue((backup_dir / "2024" / "Událost 20.06.2024" / "vylet_2_ostra.jpg").exists())

        # Undo uklidí jak hlavní cíl, tak 2. záložní kopii!
        assert res.undo_journal_path is not None
        undo_last_run(res.undo_journal_path)
        self.assertFalse((self.dst / "2025" / "canon_silvestr.jpg").exists())
        self.assertFalse((backup_dir / "2025" / "canon_silvestr.jpg").exists())

    def test_seamless_incremental_merge_into_existing_archive(self) -> None:
        # 1. BĚH: Uživatel už má vytříděný základ archivu (květen 2024 + Událost 20.06.2024 + PDF dokument)
        batch1 = self.tmp / "mobil_kveten"
        batch1.mkdir()
        _make_photo(batch1 / "IMG_001.jpg", pattern="stripes", dt_str="2024:05:10 10:00:00")
        (batch1 / "Smlouvy").mkdir()
        (batch1 / "Smlouvy" / "smlouva1.pdf").write_bytes(b"%PDF-1.4 smlouva1")

        # 4 fotky z výletu 20.06.2024 -> vytvoří složku Událost 20.06.2024
        for idx in range(4):
            _make_photo(
                batch1 / f"vylet_0{idx + 1}.jpg",
                pattern="checker" if idx % 2 == 0 else "diagonal",
                dt_str=f"2024:06:20 10:{idx * 10:02d}:00",
            )

        cfg_base = SortConfig(
            source_dir=batch1,
            dest_dir=self.dst,
            primary_mode="time",
            time_format="Y/YM",
            move_other_files=True,
            auto_cluster_events=True,
            event_gap_hours=6.0,
            event_min_photos=4,
            separate_bursts=True,
            burst_window_sec=2.0,
            burst_min_photos=3,
            operation="copy",
        )
        res1 = execute_sort_plan(build_sort_plan(cfg_base))
        self.assertEqual(res1.errors, [])
        self.assertTrue((self.dst / "2024" / "2024-05" / "IMG_001.jpg").exists())
        self.assertTrue((self.dst / "2024" / "2024-06" / "Událost 20.06.2024" / "vylet_01.jpg").exists())
        self.assertTrue((self.dst / "Ostatní_soubory" / "Smlouvy" / "smlouva1.pdf").exists())

        # 2. BĚH (MERGE ze stejné karty + nové fotky):
        # - IMG_001.jpg a smlouva1.pdf na kartě stále zůstaly -> musí se čistě přeskočit!
        # - Nová fotka z května se zařadí do již existující složky 2024\2024-05 (a kolize názvu IMG_001.jpg s JINÝM obsahem nepřepíše originál!)
        # - 1 zapomenutá fotka z 20.06.2024 11:15 se automaticky sloučí do již existující složky Událost 20.06.2024!
        # - 2 boční snímky série kolem již vytříděné vylet_01.jpg (10:00:00) půjdou rovnou do podsložky série!
        # - Nová smlouva2.pdf se přidá do Ostatní_soubory\Smlouvy vedle smlouva1.pdf!
        _make_photo(batch1 / "jina_kveten.jpg", size=(500, 400), pattern="diagonal", dt_str="2024:05:18 14:00:00")
        other_cam = self.tmp / "druhy_fotak"
        other_cam.mkdir()
        # Stejný název IMG_001.jpg, ale úplně jiná fotka ze stejného měsíce -> uloží se jako IMG_001_1.jpg bez přepsání!
        _make_photo(other_cam / "IMG_001.jpg", size=(640, 480), pattern="checker", dt_str="2024:05:20 16:00:00")
        # 1 zapomenutá fotka ze stejné události 20.06.2024
        _make_photo(other_cam / "zapomenuta_z_vyletu.jpg", size=(700, 500), pattern="stripes", dt_str="2024:06:20 11:15:00")
        # 2 boční snímky ze stejné vteřiny kolem vylet_01.jpg (2024:06:20 10:00:00)
        _make_photo(other_cam / "burst_a.jpg", size=(420, 310), pattern="stripes", dt_str="2024:06:20 10:00:01", blur_radius=2.0)
        _make_photo(other_cam / "burst_b.jpg", size=(430, 320), pattern="diagonal", dt_str="2024:06:20 10:00:02", blur_radius=2.0)
        (batch1 / "Smlouvy" / "smlouva2.pdf").write_bytes(b"%PDF-1.4 smlouva2")

        cfg_merge = SortConfig(
            source_dirs=[batch1, other_cam],
            dest_dir=self.dst,
            primary_mode="time",
            time_format="Y/YM",
            move_other_files=True,
            auto_cluster_events=True,
            event_gap_hours=6.0,
            event_min_photos=4,
            separate_bursts=True,
            burst_window_sec=2.0,
            burst_min_photos=3,
            operation="copy",
        )
        plan_merge = build_sort_plan(cfg_merge)
        # 5 starých fotek + 1 staré PDF přeskočeno jako již v cíli!
        self.assertEqual(plan_merge.already_in_dest_count, 6)
        res_merge = execute_sort_plan(plan_merge)
        self.assertEqual(res_merge.errors, [])

        # Ověření čistého sloučení (merge):
        self.assertFalse((self.dst / "2024" / "2024-05" / "duplikáty").exists())
        self.assertTrue((self.dst / "2024" / "2024-05" / "IMG_001.jpg").exists())
        self.assertTrue((self.dst / "2024" / "2024-05" / "IMG_001_1.jpg").exists())
        self.assertTrue((self.dst / "2024" / "2024-05" / "jina_kveten.jpg").exists())
        ev_folder = self.dst / "2024" / "2024-06" / "Událost 20.06.2024"
        self.assertTrue((ev_folder / "zapomenuta_z_vyletu.jpg").exists())
        self.assertTrue((ev_folder / "série" / "burst_a.jpg").exists())
        self.assertTrue((ev_folder / "série" / "burst_b.jpg").exists())

        # Undo 2. běhu vrátí POUZE nově přidané soubory a původní vytříděný archiv zůstane 100% netknutý!
        assert res_merge.undo_journal_path is not None
        undo_last_run(res_merge.undo_journal_path)
        self.assertTrue((self.dst / "2024" / "2024-05" / "IMG_001.jpg").exists())
        self.assertFalse((self.dst / "2024" / "2024-05" / "jina_kveten.jpg").exists())
        self.assertTrue((ev_folder / "vylet_01.jpg").exists())
        self.assertFalse((ev_folder / "zapomenuta_z_vyletu.jpg").exists())

        # 3. BĚH: Podsložka s novými fotkami ležící PŘÍMO UVNITŘ cílového archivu (např. D:\Fotky\Nové -> D:\Fotky)
        inbox_inside_dest = self.dst / "Nové"
        inbox_inside_dest.mkdir()
        _make_photo(inbox_inside_dest / "cerstvy_unor.jpg", pattern="stripes", dt_str="2025:02:14 18:00:00")
        cfg_inbox = SortConfig(
            source_dir=inbox_inside_dest,
            dest_dir=self.dst,
            primary_mode="time",
            time_format="Y/YM",
            operation="move",
            remove_empty_source_dirs=True,
        )
        plan_inbox = build_sort_plan(cfg_inbox)
        self.assertEqual(plan_inbox.originals_count, 1)
        res_inbox = execute_sort_plan(plan_inbox)
        self.assertEqual(res_inbox.errors, [])
        self.assertTrue((self.dst / "2025" / "2025-02" / "cerstvy_unor.jpg").exists())
        self.assertFalse((inbox_inside_dest / "cerstvy_unor.jpg").exists())

    def test_multi_index_dhash_equivalence(self) -> None:
        import random
        from src.duplicates import DuplicateIndex, hamming_distance

        rng = random.Random(42)
        idx = DuplicateIndex(check_visual=True, visual_threshold=6)
        stored = []
        for i in range(150):
            h = rng.getrandbits(64)
            p = Path(f"orig_{i}.jpg")
            idx.register_original(p, Path("."), p, file_size=1000 + i, is_video=False, dhash=h)
            stored.append((p, h))

        for q_i in range(80):
            if q_i % 2 == 0:
                base_h = stored[q_i][1]
                # Otočíme náhodně 0..8 bitů
                flips = rng.sample(range(64), q_i % 9)
                qh = base_h
                for bit in flips:
                    qh ^= 1 << bit
            else:
                qh = rng.getrandbits(64)

            best_brute = min(hamming_distance(qh, h) for _, h in stored)
            matched, mtype, _, _, _ = idx.find_match(
                Path(f"q_{q_i}.jpg"),
                file_size=999999 + q_i,
                is_video=False,
                precomputed_dhash=qh,
            )
            if best_brute <= 6:
                self.assertIsNotNone(matched)
                self.assertEqual(mtype, "visual")
                assert matched is not None and matched.dhash is not None
                self.assertEqual(hamming_distance(qh, matched.dhash), best_brute)
            else:
                self.assertIsNone(matched)

    def test_eta_estimator_and_czech_duration_format(self) -> None:
        from src.sorter import EtaEstimator, format_duration_cz, format_elapsed_precise_cz

        self.assertEqual(format_duration_cz(0.4), "< 1 s")
        self.assertEqual(format_duration_cz(14.2), "14 s")
        self.assertEqual(format_duration_cz(125.0), "2 min 05 s")
        self.assertEqual(format_duration_cz(3725.0), "1 h 02 min")
        self.assertEqual(format_elapsed_precise_cz(0.42), "0,4 s")

        # 1) Běh bez kopírování (náhled nanečisto): 50 ze 100 souborů za 5 sekund -> zbývá cca 5 s (10 soub./s)
        est_dry = EtaEstimator(copy_weight_ratio=0.0, start_ts=100.0)
        pct0, eta0, spd0 = est_dry.update("Vícevláknová analýza", 1, 100, now=100.05)
        self.assertIn("počítám", eta0)
        self.assertEqual(spd0, "")

        pct50, eta50, spd50 = est_dry.update("Vícevláknová analýza", 50, 100, now=105.0)
        self.assertEqual(pct50, 50)
        self.assertEqual(eta50, "zbývá cca 5 s")
        self.assertEqual(spd50, "10 soub./s")

        # 2) Ostrý běh s kopírováním: jednotný postup 0..100 % napříč analýzou i kopírováním
        est_run = EtaEstimator(copy_weight_ratio=1.0, start_ts=200.0)
        p_a, eta_a, _ = est_run.update("Vícevláknová analýza", 50, 100, now=205.0)
        self.assertGreater(p_a, 20)
        self.assertLess(p_a, 50)
        # Zbývá 5 s analýzy + cca 10 s odhadovaného kopírování = cca 15 s
        self.assertEqual(eta_a, "zbývá cca 15 s")

        # Přechod do fáze Kopírování souborů -> přepočítá se podle reálné rychlosti disku
        est_run.update("Vícevláknová analýza", 100, 100, now=210.0)
        p_c, eta_c, spd_c = est_run.update("Kopírování souborů", 50, 100, now=212.0)
        self.assertEqual(p_c, 75)
        self.assertEqual(eta_c, "zbývá cca 2 s")
        self.assertEqual(spd_c, "25 soub./s")

    def test_year_month_direct_takeout_json_raw_video_and_camera(self) -> None:
        import json

        # 1) Přímá struktura Rok \ Měsíc \ rovnou fotky (Y/M -> 2024\05\foto.jpg a Y/M_cz -> 2024\Květen\foto.jpg)
        _make_photo(
            self.src / "Svatba" / "IMG_99.jpg",
            pattern="stripes",
            dt_str="2024:05:14 15:30:00",
            camera_make="Canon",
            camera_model="Canon EOS R6",
        )
        dst_ym = self.tmp / "cil_ym_direct"
        cfg_ym = SortConfig(
            source_dir=self.src,
            dest_dir=dst_ym,
            primary_mode="time",
            time_format="Y/M",
            album_mode="ignore",
            operation="copy",
        )
        execute_sort_plan(build_sort_plan(cfg_ym))
        self.assertTrue((dst_ym / "2024" / "05" / "IMG_99.jpg").exists())
        self.assertFalse((dst_ym / "2024" / "05" / "Svatba").exists())

        dst_ym_cz = self.tmp / "cil_ym_cz"
        execute_sort_plan(
            build_sort_plan(
                SortConfig(
                    source_dir=self.src,
                    dest_dir=dst_ym_cz,
                    primary_mode="time",
                    time_format="Y/M_cz",
                    album_mode="ignore",
                    operation="copy",
                )
            )
        )
        self.assertTrue((dst_ym_cz / "2024" / "Květen" / "IMG_99.jpg").exists())

        # 2) Google Takeout JSON (obnova chybějícího data a GPS souřadnic Prahy) + RAW + Video + Přejmenování s foťákem
        tk_photo = self.src / "bez_exifu.jpg"
        _make_photo(tk_photo, pattern="diagonal", dt_str=None, gps=None)
        # Timestamp 1715693400 = 2024-05-14 UTC/CEST + GPS Praha (50.0755, 14.4378)
        (self.src / "bez_exifu.jpg.json").write_text(
            json.dumps(
                {
                    "title": "bez_exifu.jpg",
                    "photoTakenTime": {"timestamp": "1715693400"},
                    "geoData": {"latitude": 50.0755, "longitude": 14.4378},
                }
            ),
            encoding="utf-8",
        )
        # Běžný dokument PDF musí do Ostatní_soubory, zatímco použitý .jpg.json sidecar z Takeoutu ji nezaplevelí!
        (self.src / "faktura.pdf").write_bytes(b"%PDF-1.4 faktura")

        # RAW soubor (.CR3) a Video (.mp4) ze stejného měsíce
        raw_file = self.src / "2024-05-14_15-30-00_RAW.CR3"
        raw_file.write_bytes(b"FAKE_CR3_RAW_CONTENT_12345")
        vid_file = self.src / "2024-05-14_16-00-00_klip.mp4"
        vid_file.write_bytes(b"\x00\x00\x00\x18ftypmp42FAKE_VIDEO")

        dst_full = self.tmp / "cil_full_features"
        cfg_full = SortConfig(
            source_dir=self.src,
            dest_dir=dst_full,
            primary_mode="location_time",
            location_format="country",
            time_format="Y/M",
            no_gps_behavior="date_fallback",
            album_mode="ignore",
            rename_mode="date_camera",
            use_takeout_json=True,
            separate_raws=True,
            separate_videos_mode="subfolder",
            group_by_camera=True,
            move_other_files=True,
            operation="copy",
        )
        plan_full = build_sort_plan(cfg_full)
        res_full = execute_sort_plan(plan_full)
        self.assertEqual(res_full.errors, [])

        # Fotka z Google Takeoutu získala GPS Prahy (Česko) i květen 2024 z .json!
        tk_matches = list((dst_full / "Česko" / "2024" / "05").glob("*bez_exifu.jpg"))
        self.assertEqual(len(tk_matches), 1)
        # Canon fotka má podsložku Canon EOS R6 i název s modelem fotoaparátu
        self.assertTrue(
            (dst_full / "2024" / "05" / "Canon EOS R6" / "2024-05-14_15-30-00_Canon-EOS-R6_IMG_99.jpg").exists()
        )
        # RAW šel do podsložky RAW a Video do podsložky Videa
        self.assertTrue((dst_full / "2024" / "05" / "RAW" / "2024-05-14_15-30-00_RAW.CR3").exists())
        self.assertTrue((dst_full / "2024" / "05" / "Videa" / "2024-05-14_16-00-00_klip.mp4").exists())
        # PDF šlo do Ostatní_soubory, ale použitý Google Takeout .jpg.json ji nezaplevelil
        self.assertTrue((dst_full / "Ostatní_soubory" / "faktura.pdf").exists())
        self.assertFalse((dst_full / "Ostatní_soubory" / "bez_exifu.jpg.json").exists())


if __name__ == "__main__":
    unittest.main(verbosity=2)
