"""Chytré funkce pro třídění: posun času, screenshoty a chaty, ostrost/poškození, události a série."""

from __future__ import annotations

import os
import re
import unicodedata
from datetime import datetime, timedelta
from pathlib import Path
from typing import Dict, Iterable, List, Optional, Set, Tuple

import numpy as np
from PIL import Image, ImageOps

from .duplicates import dhash_from_gray_image
from .metadata import (
    VIDEO_EXTENSIONS,
    MediaMetadata,
    extract_metadata,
    finalize_metadata_fallbacks,
    parse_pillow_exif,
)

RASTER_IMAGE_EXTENSIONS = {
    ".jpg",
    ".jpeg",
    ".png",
    ".webp",
    ".bmp",
    ".gif",
    ".tif",
    ".tiff",
    ".heic",
    ".heif",
}

# Běžná rozlišení mobilních a PC obrazovek (šířka, výška — porovnává se v obou orientacích)
_COMMON_SCREEN_SIZES = {
    (720, 1280),
    (720, 1520),
    (720, 1600),
    (750, 1334),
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
    (1206, 2622),
    (1242, 2208),
    (1242, 2688),
    (1284, 2778),
    (1290, 2796),
    (1320, 2868),
    (1366, 768),
    (1440, 2560),
    (1440, 3088),
    (1440, 3120),
    (1440, 3200),
    (1536, 2048),
    (1668, 2388),
    (1920, 1080),
    (1920, 1200),
    (2048, 2732),
    (2560, 1440),
    (2560, 1600),
    (3440, 1440),
    (3840, 2160),
}

_SCREENSHOT_NAME_RE = re.compile(
    r"(?:screenshot|sn[ií]mek[\s_-]*obrazovky|screen[\s_-]*shot|screenrecorder|captura|^scr[_-])",
    re.IGNORECASE,
)

_CHAT_NAME_RE = re.compile(
    r"(?:"
    r"^(?:IMG|VID|PTT|AUD)-\d{8}-WA\d+"
    r"|whatsapp[\s_-]*(?:image|video|photo)"
    r"|^FB_IMG_\d+"
    r"|^received_\d{8,}"
    r"|^signal-\d{4}-\d{2}-\d{2}"
    r"|viber[\s_-]*image"
    r"|messenger[\s_-]*image"
    r")",
    re.IGNORECASE,
)

_SCREENSHOT_DIRS = {"screenshots", "screenshot", "snimky obrazovky", "screenrecorder", "screen recordings"}
_CHAT_DIRS = {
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
}


def _norm_dir(name: str) -> str:
    nfkd = unicodedata.normalize("NFKD", name or "")
    ascii_str = "".join(ch for ch in nfkd if not unicodedata.combining(ch)).lower()
    return re.sub(r"[\s_-]+", " ", ascii_str).strip()


# ------------------------------------------------------------------ #6 Posun času (Time Shift)
def apply_time_shift(
    dt: Optional[datetime],
    shift_hours: int,
    shift_minutes: int,
    device_filter: str,
    meta: MediaMetadata,
) -> Optional[datetime]:
    """Posune čas pořízení (např. při špatném zimním/letním čase ve foťáku)."""
    if dt is None or (shift_hours == 0 and shift_minutes == 0):
        return dt

    flt = (device_filter or "").strip().lower()
    if flt:
        haystack = f"{meta.camera_label} {meta.path.name}".lower()
        if flt not in haystack:
            return dt

    return dt + timedelta(hours=shift_hours, minutes=shift_minutes)


# ------------------------------------------------------------------ #3 Screenshoty a chaty
def classify_screenshot_or_chat(meta: MediaMetadata) -> Optional[str]:
    """Rozpozná snímek obrazovky ('screenshot') nebo obrázek z chatu ('chat')."""
    fname = meta.path.name

    # 1) Podle názvu nadřazených složek
    for part in reversed(meta.path.parent.parts[-3:]):
        np_name = _norm_dir(part)
        if np_name in _SCREENSHOT_DIRS:
            return "screenshot"
        if np_name in _CHAT_DIRS:
            return "chat"

    # 2) Podle EXIF poznámky / softwaru (iOS/Android ukládá "Screenshot" do UserComment)
    if "screenshot" in (meta.user_comment or "").lower() or "screenshot" in (meta.software or "").lower():
        return "screenshot"

    # 3) Podle vzorů v názvu souboru
    if _SCREENSHOT_NAME_RE.search(fname):
        return "screenshot"
    if _CHAT_NAME_RE.search(fname):
        return "chat"

    # 4) PNG bez EXIF foťáku v přesném rozlišení obrazovky telefonu/monitoru
    if (
        not meta.is_video
        and meta.path.suffix.lower() == ".png"
        and not meta.camera_make
        and not meta.camera_model
        and meta.width > 0
        and meta.height > 0
    ):
        pair = (min(meta.width, meta.height), max(meta.width, meta.height))
        norm_screens = {(min(a, b), max(a, b)) for a, b in _COMMON_SCREEN_SIZES}
        if pair in norm_screens:
            return "screenshot"

    return None


# ------------------------------------------------------------------ #4 Ostrost (Laplacian) a poškozené soubory
def analyze_image_fast(
    path: Path,
    compute_blur: bool = True,
    compute_visual_hash: bool = False,
) -> Tuple[bool, Optional[float], Optional[int]]:
    """Jednoprůchodová rychlá analýza: při jediném otevření a DCT dekódování
    zkontroluje čitelnost, spočítá ostrost (Laplacián) i 64bitový dHash.

    Vrací: (je_poskozeny, skore_ostrosti, dhash)
    """
    ext = path.suffix.lower()
    if ext not in RASTER_IMAGE_EXTENSIONS:
        return False, None, None

    try:
        with Image.open(path) as img:
            exif = img.getexif()
            orientation = exif.get(274, 1) if exif else 1
            if img.format == "JPEG":
                # libjpeg dekóduje přímo jen 1/8 DCT bloky v šedotónu -> až 10× rychlejší u velkých MPx fotek!
                try:
                    target_sz = (512, 512) if compute_blur else (64, 64)
                    img.draft("L", target_sz)
                except Exception:
                    pass
            img.load()  # Odhalí neúplné / poškozené JPEG/PNG bloky
            if not compute_blur and not compute_visual_hash:
                return False, None, None

            if orientation and orientation != 1:
                img = ImageOps.exif_transpose(img)
            gray = img if img.mode == "L" else img.convert("L")

            dh: Optional[int] = None
            if compute_visual_hash:
                dh = dhash_from_gray_image(gray)

            if not compute_blur:
                return False, None, dh

            w, h = gray.size
            if w < 8 or h < 8:
                return False, None, dh
            max_side = max(w, h)
            if max_side > 512:
                scale = 512.0 / max_side
                gray = gray.resize((max(8, int(w * scale)), max(8, int(h * scale))), Image.Resampling.BILINEAR)
            arr = np.asarray(gray, dtype=np.float32)
    except Exception:
        return True, None, None

    lap = (
        -4.0 * arr[1:-1, 1:-1]
        + arr[:-2, 1:-1]
        + arr[2:, 1:-1]
        + arr[1:-1, :-2]
        + arr[1:-1, 2:]
    )
    score = float(np.var(lap))
    return False, score, dh


def extract_and_analyze_single_pass(
    path: Path,
    use_mtime_fallback: bool = True,
    known_stat: Optional[os.stat_result] = None,
    check_corrupt: bool = False,
    compute_blur: bool = False,
    compute_visual_hash: bool = False,
    use_takeout_json: bool = True,
    takeout_json_cand: Optional[Path] = None,
    check_disk_for_takeout: bool = True,
) -> Tuple[MediaMetadata, bool, Optional[float], Optional[int]]:
    """Jediné otevření souboru pro vše najednou:
    EXIF + rozlišení + Google Takeout JSON + kontrola čitelnosti + ostrost (Laplacián) + 64bit dHash.

    Vrací: (MediaMetadata, je_poskozeny, skore_ostrosti, dhash)
    """
    ext = path.suffix.lower()
    need_pixels = check_corrupt or compute_blur or compute_visual_hash

    # Pro videa, RAW soubory nebo čistě EXIF režim bez dekódování pixelů použijeme přímý parser hlavičky
    if ext in VIDEO_EXTENSIONS or ext not in RASTER_IMAGE_EXTENSIONS or not need_pixels:
        meta = extract_metadata(
            path,
            use_mtime_fallback=use_mtime_fallback,
            known_stat=known_stat,
            use_takeout_json=use_takeout_json,
            takeout_json_cand=takeout_json_cand,
            check_disk_for_takeout=check_disk_for_takeout,
        )
        return meta, False, None, None

    try:
        stat = known_stat if known_stat is not None else path.stat()
        file_size = stat.st_size
        mtime = stat.st_mtime
    except OSError:
        file_size = 0
        mtime = None

    dt: Optional[datetime] = None
    gps: Optional[Tuple[float, float]] = None
    date_source = "Bez data"
    width, height = 0, 0
    make, model, software, user_comment = "", "", "", ""
    is_corrupt = False
    sharp_score: Optional[float] = None
    dh_val: Optional[int] = None
    arr = None

    try:
        with Image.open(path) as img:
            width, height = img.size
            dt, gps, make, model, software, user_comment, orientation = parse_pillow_exif(img.getexif())
            if dt is not None:
                date_source = "EXIF"

            if img.format == "JPEG":
                try:
                    target_sz = (512, 512) if compute_blur else (64, 64)
                    img.draft("L", target_sz)
                except Exception:
                    pass
            img.load()

            if compute_blur or compute_visual_hash:
                if orientation and orientation != 1:
                    img = ImageOps.exif_transpose(img)
                gray = img if img.mode == "L" else img.convert("L")
                if compute_visual_hash:
                    dh_val = dhash_from_gray_image(gray)
                if compute_blur:
                    gw, gh = gray.size
                    if gw >= 8 and gh >= 8:
                        max_side = max(gw, gh)
                        if max_side > 512:
                            scale = 512.0 / max_side
                            gray = gray.resize(
                                (max(8, int(gw * scale)), max(8, int(gh * scale))),
                                Image.Resampling.BILINEAR,
                            )
                        arr = np.asarray(gray, dtype=np.float32)
    except Exception:
        is_corrupt = True

    if not is_corrupt and arr is not None:
        lap = (
            -4.0 * arr[1:-1, 1:-1]
            + arr[:-2, 1:-1]
            + arr[2:, 1:-1]
            + arr[1:-1, :-2]
            + arr[1:-1, 2:]
        )
        sharp_score = float(np.var(lap))

    meta = finalize_metadata_fallbacks(
        path=path,
        is_video=False,
        file_size=file_size,
        mtime=mtime,
        dt=dt,
        date_source=date_source,
        gps=gps,
        width=width,
        height=height,
        make=make,
        model=model,
        software=software,
        user_comment=user_comment,
        use_mtime_fallback=use_mtime_fallback,
        use_takeout_json=use_takeout_json,
        takeout_json_cand=takeout_json_cand,
        check_disk_for_takeout=check_disk_for_takeout,
    )
    return meta, is_corrupt, sharp_score, dh_val


def analyze_image_quality(
    path: Path,
    compute_blur: bool = True,
) -> Tuple[bool, Optional[float]]:
    """Zkontroluje, zda je rastrový obrázek poškozený, a spočítá skóre ostrosti (rozptyl Laplaciánu)."""
    is_bad, score, _ = analyze_image_fast(path, compute_blur=compute_blur, compute_visual_hash=False)
    return is_bad, score


# ------------------------------------------------------------------ #1 Události podle časových mezer & Sériové snímky
def cluster_events_by_time_gap(
    metas: Iterable[MediaMetadata],
    skip_paths: Set[Path],
    gap_hours: float = 6.0,
    min_photos: int = 5,
) -> Dict[Path, str]:
    """Seskupí fotky bez pojmenované složky do událostí podle časových rozestupů mezi snímky."""
    candidates = [m for m in metas if m.capture_dt is not None and m.path not in skip_paths]
    if len(candidates) < min_photos:
        return {}

    candidates.sort(key=lambda m: (m.capture_dt, str(m.path).lower()))  # type: ignore[arg-type]
    max_gap = timedelta(hours=max(0.5, float(gap_hours)))

    clusters: List[List[MediaMetadata]] = []
    current_cluster: List[MediaMetadata] = [candidates[0]]

    for m in candidates[1:]:
        assert m.capture_dt is not None and current_cluster[-1].capture_dt is not None
        if (m.capture_dt - current_cluster[-1].capture_dt) <= max_gap:
            current_cluster.append(m)
        else:
            clusters.append(current_cluster)
            current_cluster = [m]
    clusters.append(current_cluster)

    valid_clusters = [c for c in clusters if len(c) >= max(2, int(min_photos))]
    if not valid_clusters:
        return {}

    # Spočítáme základní popisky a případné kolize v rámci stejného dne očíslujeme (1), (2)…
    base_labels: List[str] = []
    for c in valid_clusters:
        start = c[0].capture_dt
        end = c[-1].capture_dt
        assert start is not None and end is not None
        if start.date() == end.date():
            lbl = f"Událost {start:%d.%m.%Y}"
        elif start.year == end.year and start.month == end.month:
            lbl = f"Událost {start:%d.}–{end:%d.%m.%Y}"
        elif start.year == end.year:
            lbl = f"Událost {start:%d.%m.}–{end:%d.%m.%Y}"
        else:
            lbl = f"Událost {start:%d.%m.%Y}–{end:%d.%m.%Y}"
        base_labels.append(lbl)

    counts: Dict[str, int] = {}
    for lbl in base_labels:
        counts[lbl] = counts.get(lbl, 0) + 1

    seen_idx: Dict[str, int] = {}
    result: Dict[Path, str] = {}
    for c, lbl in zip(valid_clusters, base_labels):
        if counts[lbl] > 1:
            seen_idx[lbl] = seen_idx.get(lbl, 0) + 1
            final_lbl = f"{lbl} ({seen_idx[lbl]})"
        else:
            final_lbl = lbl
        for m in c:
            result[m.path] = final_lbl

    return result


def detect_burst_extras(
    metas: Iterable[MediaMetadata],
    skip_paths: Set[Path],
    window_seconds: float = 2.0,
    min_burst_size: int = 3,
    sharpness_by_path: Optional[Dict[Path, float]] = None,
) -> Set[Path]:
    """Najde sériové snímky (burst shots) vyfocené v rychlém sledu.

    Nejostřejší / nejkvalitnější snímek ze série ponechá jako hlavní a ostatní označí
    k přesunu do podsložky `série`.
    """
    photos = [
        m
        for m in metas
        if not m.is_video and m.capture_dt is not None and m.path not in skip_paths
    ]
    if len(photos) < min_burst_size:
        return set()

    photos.sort(key=lambda m: (m.capture_dt, str(m.path).lower()))  # type: ignore[arg-type]
    max_delta = timedelta(seconds=max(0.5, float(window_seconds)))
    sharp_map = sharpness_by_path or {}

    groups: List[List[MediaMetadata]] = []
    cur: List[MediaMetadata] = [photos[0]]

    for m in photos[1:]:
        prev = cur[-1]
        assert m.capture_dt is not None and prev.capture_dt is not None
        same_cam = (not m.camera_model or not prev.camera_model) or (m.camera_model == prev.camera_model)
        if same_cam and (m.capture_dt - prev.capture_dt) <= max_delta:
            cur.append(m)
        else:
            groups.append(cur)
            cur = [m]
    groups.append(cur)

    extras: Set[Path] = set()
    for grp in groups:
        if len(grp) < max(2, int(min_burst_size)):
            continue
        # Vybereme nejlepší snímek ze série (nejvyšší ostrost -> rozlišení -> velikost souboru)
        best = max(
            grp,
            key=lambda m: (
                sharp_map.get(m.path, 0.0),
                m.pixel_count,
                m.file_size,
            ),
        )
        for m in grp:
            if m.path != best.path:
                extras.add(m.path)

    return extras
