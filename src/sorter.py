"""Jádro třídění fotek, náhledu nanečisto (dry-run), spouštění a návratu (Undo)."""

from __future__ import annotations

import calendar
from concurrent.futures import ThreadPoolExecutor, as_completed
import csv
import ctypes
import json
import os
import re
import shutil
import time
from dataclasses import dataclass, field
from datetime import date, datetime, timedelta
from pathlib import Path
from typing import Callable, Dict, List, Optional, Set, Tuple

from .albums import extract_specific_album_name
from .countries_cz import MONTHS_CZ
from .duplicates import DuplicateIndex, compute_dhash, compute_full_sha256, compute_partial_hash
from .geocoder import OfflineGeocoder, OfflineLocation, sanitize_folder_name
from .metadata import (
    PHOTO_EXTENSIONS,
    SIDECAR_EXTENSIONS,
    VIDEO_EXTENSIONS,
    MediaMetadata,
    extract_metadata,
    find_sidecars_for_media,
    is_supported_media,
)
from .smart_features import (
    analyze_image_fast,
    analyze_image_quality,
    apply_time_shift,
    classify_screenshot_or_chat,
    cluster_events_by_time_gap,
    detect_burst_extras,
    extract_and_analyze_single_pass,
)

_WORKER_THREADS = min(12, max(4, (os.cpu_count() or 4) * 2))
_COPY_THREADS = min(6, max(2, os.cpu_count() or 4))

if os.name == "nt":
    try:
        _WIN32_COPY_FILE_W = ctypes.windll.kernel32.CopyFileW
        _WIN32_COPY_FILE_W.argtypes = [ctypes.c_wchar_p, ctypes.c_wchar_p, ctypes.c_int]
        _WIN32_COPY_FILE_W.restype = ctypes.c_int
    except Exception:
        _WIN32_COPY_FILE_W = None
else:
    _WIN32_COPY_FILE_W = None


def _fast_copy_file(src_str: str, dst_str: str) -> None:
    """Rychlé jaderné kopírování na Windows (CopyFileW zachovává časy i atributy bez režie Python smyčky)."""
    if _WIN32_COPY_FILE_W is not None and len(src_str) < 248 and len(dst_str) < 248:
        if _WIN32_COPY_FILE_W(src_str, dst_str, 0) != 0:
            return
    shutil.copy2(src_str, dst_str)


def _norm_key(p: Path | str) -> str:
    """Rychlá normalizace cesty v paměti bez drahého otevírání handle přes Path.resolve()."""
    return os.path.normcase(os.path.abspath(str(p)))


def format_duration_cz(seconds: float) -> str:
    """Naformátuje časový úsek česky (např. '< 1 s', '14 s', '2 min 05 s', '1 h 12 min')."""
    if seconds < 1.0:
        return "< 1 s"
    total_sec = int(round(seconds))
    if total_sec < 60:
        return f"{total_sec} s"
    if total_sec < 3600:
        m, s = divmod(total_sec, 60)
        return f"{m} min {s:02d} s"
    h, rem = divmod(total_sec, 3600)
    m = rem // 60
    return f"{h} h {m:02d} min"


def format_elapsed_precise_cz(seconds: float) -> str:
    """Naformátuje celkovou dobu trvání operace (u krátkých běhů s přesností na desetiny sekundy)."""
    if seconds < 0.05:
        return "< 0,1 s"
    if seconds < 10.0:
        return f"{seconds:.1f} s".replace(".", ",")
    return format_duration_cz(seconds)


class EtaEstimator:
    """Plynulý výpočet odhadovaného zbývajícího času (ETA) a rychlosti zpracování bez skákání hodnot."""

    def __init__(self, copy_weight_ratio: float = 0.0, start_ts: Optional[float] = None) -> None:
        self.copy_weight_ratio = max(0.0, float(copy_weight_ratio))
        self.job_start: float = time.monotonic() if start_ts is None else start_ts
        self._phase: str = ""
        self._phase_start: float = self.job_start
        self._prev_ts: float = self.job_start
        self._smoothed_eta: Optional[float] = None

    def elapsed(self, now: Optional[float] = None) -> float:
        ts = time.monotonic() if now is None else now
        return max(0.0, ts - self.job_start)

    def update(
        self,
        phase: str,
        current: int,
        total: int,
        now: Optional[float] = None,
    ) -> Tuple[int, str, str]:
        """Vrátí (celkove_procento_0_100, text_zbyva_cca, text_rychlosti)."""
        ts = time.monotonic() if now is None else now
        tot = max(total, 1)
        cur = max(0, min(current, tot))
        is_transfer = phase.startswith(("Kopírování", "Přesouvání"))
        is_planning = phase.startswith(("Přiřazování", "Zařazování"))

        if phase != self._phase:
            self._phase = phase
            self._phase_start = self._prev_ts if cur >= 1 else ts
            if is_transfer:
                self._smoothed_eta = None
        self._prev_ts = ts

        if self.copy_weight_ratio <= 0.0:
            overall_pct = int((cur / tot) * 100)
        else:
            a_share = 1.0 / (1.0 + self.copy_weight_ratio)
            if is_transfer:
                overall_pct = int((a_share + (cur / tot) * (1.0 - a_share)) * 100)
            elif is_planning:
                overall_pct = int((a_share * 0.92 + (cur / tot) * a_share * 0.08) * 100)
            else:
                overall_pct = int((cur / tot) * a_share * 0.92 * 100)
        overall_pct = max(0, min(100, overall_pct))

        phase_elapsed = max(0.0, ts - self._phase_start)
        job_elapsed = max(0.0, ts - self.job_start)
        if cur <= 0 or phase_elapsed < 0.12:
            return overall_pct, "zbývá cca: počítám…", ""

        rate = cur / phase_elapsed
        rem_phase = max(0.0, (tot - cur) / rate)

        if self.copy_weight_ratio > 0.0 and not is_transfer:
            est_analysis_total = max(job_elapsed, tot / rate)
            raw_eta = rem_phase + (est_analysis_total * self.copy_weight_ratio)
        else:
            raw_eta = rem_phase

        if cur >= tot and (is_transfer or self.copy_weight_ratio <= 0.0):
            eta_text = "zbývá < 1 s"
        else:
            if self._smoothed_eta is None:
                self._smoothed_eta = raw_eta
            else:
                self._smoothed_eta = 0.35 * raw_eta + 0.65 * self._smoothed_eta
            eta_text = f"zbývá cca {format_duration_cz(self._smoothed_eta)}"

        speed_text = f"{rate:.0f} soub./s" if rate >= 10.0 else f"{rate:.1f} soub./s".replace(".", ",")
        return overall_pct, eta_text, speed_text

ProgressCallback = Callable[[int, int, str], None]
DetailProgressCallback = Callable[[str, int, int, str, str], None]
CancelCheck = Callable[[], bool]

UNDO_FILENAME = ".fototridic_posledni_akce.json"

TIME_FORMAT_LABELS: Dict[str, str] = {
    "Y/M": "Rok / Měsíc číslem → rovnou fotky  (2024 \\ 05 \\ foto.jpg)",
    "Y/M_name": "Rok / Číslo a měsíc → rovnou fotky  (2024 \\ 05 - Květen \\ foto.jpg)",
    "Y/M_cz": "Rok / Měsíc slovně → rovnou fotky  (2024 \\ Květen \\ foto.jpg)",
    "Y/YM": "Rok / Rok-Měsíc → rovnou fotky  (2024 \\ 2024-05 \\ foto.jpg)",
    "Y": "Jen Rok → rovnou fotky  (2024 \\ foto.jpg)",
    "YM": "Jen Rok-Měsíc → rovnou fotky  (2024-05 \\ foto.jpg)",
    "Y/M/D": "Rok / Měsíc / Den  (2024 \\ 05 \\ 14 \\ foto.jpg)",
    "Y/M_name/D": "Rok / Měsíc název / Den  (2024 \\ 05 - Květen \\ 14 \\ foto.jpg)",
    "Y/YM/YMD": "Rok / Rok-Měsíc / Datum  (2024 \\ 2024-05 \\ 2024-05-14 \\ foto.jpg)",
    "YMD": "Jen Rok-Měsíc-Den  (2024-05-14 \\ foto.jpg)",
}

LOCATION_FORMAT_LABELS: Dict[str, str] = {
    "country/city": "Země / Město  (Česko / Praha)",
    "country - city": "Země - Město  (Česko - Praha)",
    "country/state/city": "Země / Oblast / Město",
    "city": "Jen město  (Praha)",
    "country": "Jen země  (Česko)",
}

PRIMARY_MODE_LABELS: Dict[str, str] = {
    "time": "Podle času",
    "location": "Podle polohy (GPS)",
    "time_location": "Čas → Poloha",
    "location_time": "Poloha → Čas",
}

RENAME_MODE_LABELS: Dict[str, str] = {
    "keep": "Zachovat původní název  (IMG_1234.jpg)",
    "date_prefix": "Datum před název  (2024-05-14_15-30-00_IMG_1234.jpg)",
    "date_camera": "Datum + fotoaparát + název  (2024-05-14_15-30-00_iPhone-15_IMG_1234.jpg)",
    "date_only": "Čistě datum a čas  (2024-05-14_15-30-00.jpg)",
}

ALBUM_MODE_LABELS: Dict[str, str] = {
    "ignore": "Rovnou fotky do roku/měsíce (bez podsložek původních složek)",
    "subfolder": "Podsložka akce v roce/měsíci  (např. 2024\\05\\Svatba\\foto.jpg)",
    "album_first": "Spešl složka nahoře → pak rok/měsíc  (např. Svatba\\2024\\05\\foto.jpg)",
    "standalone": "Spešl složka samostatně v kořeni  (Svatba\\foto.jpg, běžné do 2024\\…)",
    "filename_tag": "Štítek akce před názvem fotky  (např. 2024\\05\\Svatba_foto.jpg)",
}

VIDEO_SEPARATE_LABELS: Dict[str, str] = {
    "none": "Nechat videa společně s fotkami v daném měsíci/roce",
    "subfolder": "Podsložka Videa uvnitř měsíce/roku  (např. 2024\\05\\Videa\\klip.mp4)",
    "root": "Samostatná hlavní složka Videa  (např. Videa\\2024\\05\\klip.mp4)",
}

_DATE_PREFIX_RE = re.compile(r"^\d{4}-\d{2}-\d{2}_\d{2}-\d{2}-\d{2}_")


@dataclass
class SortConfig:
    source_dir: Path = field(default_factory=lambda: Path("."))
    dest_dir: Path = field(default_factory=lambda: Path("."))
    source_dirs: List[Path] = field(default_factory=list)
    recursive: bool = True
    include_videos: bool = True
    operation: str = "copy"               # "copy" | "move"
    primary_mode: str = "time"            # "time" | "location" | "time_location" | "location_time"
    time_format: str = "Y/YM"
    location_format: str = "country/city"
    no_gps_behavior: str = "folder"       # "folder" (Bez_polohy) | "date_fallback"
    use_mtime_fallback: bool = True       # Pokud chybí EXIF i datum v názvu, použít datum souboru
    rename_mode: str = "keep"             # "keep" | "date_prefix" | "date_only"
    album_mode: str = "ignore"            # "ignore" | "subfolder" | "album_first" | "standalone" | "filename_tag"
    min_file_size_kb: int = 0             # 0 = vypnuto, jinak přeskočí miniatury/ikony pod danou velikost
    pair_sidecars: bool = True            # Přesouvat/kopírovat i párové .xmp a .aae soubory
    date_from: Optional[date] = None      # Volitelný filtr období OD (včetně)
    date_to: Optional[date] = None        # Volitelný filtr období DO (včetně)
    duplicate_mode: str = "exact"         # "exact" (SHA-256) | "exact_and_visual" (SHA-256 + dHash)
    visual_threshold: int = 4             # Hammingova vzdálenost 0..8 (čím nižší, tím přísnější)
    duplicate_action: str = "subfolder"   # "subfolder" (<originál>/duplikáty) | "skip"
    duplicates_folder_name: str = "duplikáty"
    move_other_files: bool = False        # Ostatní soubory (PDF, DOC…) dát bokem se zachováním původních složek
    other_folder_name: str = "Ostatní_soubory"
    scan_existing_dest: bool = True       # Zahrnout již existující fotky v cíli do kontroly duplikátů
    skip_already_in_dest: bool = True     # Při slučování přeskočit soubory, které už v cíli leží (nedávat znovu do duplikátů)
    remove_empty_source_dirs: bool = False  # Po přesunu smazat prázdné zdrojové podsložky

    # --- Chytré funkce (#1, #3, #4, #5, #6) ---
    backup_dest_dir: Optional[Path] = None        # #5 Druhá záložní cílová složka (kopie na druhé místo naráz)
    time_shift_hours: int = 0                     # #6 Posun času (hodiny, např. +1 nebo -1)
    time_shift_minutes: int = 0                   # #6 Posun času (minuty)
    time_shift_filter: str = ""                   # #6 Prázdné = vše, jinak jen daný foťák/prefix (např. "Canon")
    separate_screenshots_chats: bool = False      # #3 Oddělit snímky obrazovky a obrázky z chatů
    screenshots_folder_name: str = "Screenshoty"
    chats_folder_name: str = "Zprávy_a_chaty"
    detect_corrupt: bool = False                  # #4 Odložit poškozené/nečitelné obrázky do složky Poškozené
    corrupt_folder_name: str = "Poškozené"
    detect_blurry: bool = False                   # #4 Odložit rozmazané fotky do podsložky rozmazané
    blur_threshold: float = 45.0                  # #4 Práh ostrosti (Laplacian variance)
    blurry_folder_name: str = "rozmazané"
    auto_cluster_events: bool = False             # #1 Seskupit události podle časových mezer
    event_gap_hours: float = 6.0
    event_min_photos: int = 5
    separate_bursts: bool = False                 # #1 Oddělit sériové snímky (burst) do podsložky série
    burst_window_sec: float = 2.0
    burst_min_photos: int = 3
    burst_folder_name: str = "série"
    use_takeout_json: bool = True                 # #7 Dočíst chybějící datum a GPS z Google Takeout .json sidecarů
    separate_videos_mode: str = "none"            # #8 "none" | "subfolder" (2024\05\Videa) | "root" (Videa\2024\05)
    videos_folder_name: str = "Videa"
    separate_raws: bool = False                   # #8 Oddělit RAW soubory (.CR2, .CR3, .NEF, .ARW…) do podsložky RAW
    raws_folder_name: str = "RAW"
    group_by_camera: bool = False                 # #9 Přidat podsložku podle modelu fotoaparátu/telefonu z EXIFu

    def __post_init__(self) -> None:
        if self.source_dirs:
            unique: List[Path] = []
            seen: Set[str] = set()
            for p in self.source_dirs:
                key = os.path.abspath(str(p)).lower()
                if key not in seen:
                    seen.add(key)
                    unique.append(p)
            self.source_dirs = unique
            self.source_dir = self.source_dirs[0]
        else:
            self.source_dirs = [self.source_dir]


@dataclass
class PlannedAction:
    source: Path
    destination: Optional[Path]
    kind: str                             # "original" | "duplicate_exact" | "duplicate_visual" | "other" | "skip" | "in_place"
    file_size: int
    date_source: str
    capture_dt: Optional[datetime]
    location_label: str
    original_ref: Optional[Path] = None
    reason: str = ""
    sidecars: List[Tuple[Path, Path]] = field(default_factory=list)


_ACTIONABLE_KINDS = {
    "original",
    "duplicate_exact",
    "duplicate_visual",
    "other",
    "blurry",
    "corrupt",
    "burst",
}


@dataclass
class SortPlan:
    config: SortConfig
    actions: List[PlannedAction] = field(default_factory=list)
    total_scanned: int = 0
    existing_dest_indexed: int = 0
    cancelled: bool = False
    _cached_len: int = field(default=-1, init=False, repr=False)
    _cached_stats: Dict[str, int] = field(default_factory=dict, init=False, repr=False)

    def _stats(self) -> Dict[str, int]:
        cur_len = len(self.actions)
        if self._cached_len == cur_len and self._cached_stats:
            return self._cached_stats
        st = {
            "original": 0,
            "duplicate_exact": 0,
            "duplicate_visual": 0,
            "other": 0,
            "blurry": 0,
            "corrupt": 0,
            "burst": 0,
            "skipped": 0,
            "already_in_dest": 0,
            "no_gps": 0,
            "no_exif": 0,
            "total_bytes": 0,
            "others_bytes": 0,
            "dup_bytes": 0,
            "sidecars": 0,
        }
        for a in self.actions:
            k = a.kind
            sz = a.file_size
            st["total_bytes"] += sz
            st["sidecars"] += len(a.sidecars)
            if k in st:
                st[k] += 1
            if k in ("duplicate_exact", "duplicate_visual"):
                st["dup_bytes"] += sz
            elif k == "other":
                st["others_bytes"] += sz
            elif k in ("skip", "in_place"):
                st["skipped"] += 1
                if k == "skip" and a.original_ref is not None and "v cíli" in a.reason.lower():
                    st["already_in_dest"] += 1
            if k != "other":
                if not a.location_label:
                    st["no_gps"] += 1
                if not a.date_source.startswith(("EXIF", "Video", "Google Takeout")):
                    st["no_exif"] += 1
        self._cached_len = cur_len
        self._cached_stats = st
        return st

    @property
    def originals_count(self) -> int:
        return self._stats()["original"]

    @property
    def exact_dups_count(self) -> int:
        return self._stats()["duplicate_exact"]

    @property
    def visual_dups_count(self) -> int:
        return self._stats()["duplicate_visual"]

    @property
    def others_count(self) -> int:
        return self._stats()["other"]

    @property
    def blurry_count(self) -> int:
        return self._stats()["blurry"]

    @property
    def corrupt_count(self) -> int:
        return self._stats()["corrupt"]

    @property
    def burst_count(self) -> int:
        return self._stats()["burst"]

    @property
    def others_bytes(self) -> int:
        return self._stats()["others_bytes"]

    @property
    def skipped_count(self) -> int:
        return self._stats()["skipped"]

    @property
    def already_in_dest_count(self) -> int:
        return self._stats()["already_in_dest"]

    @property
    def no_gps_count(self) -> int:
        return self._stats()["no_gps"]

    @property
    def no_exif_date_count(self) -> int:
        return self._stats()["no_exif"]

    @property
    def total_bytes(self) -> int:
        return self._stats()["total_bytes"]

    @property
    def duplicates_bytes(self) -> int:
        return self._stats()["dup_bytes"]

    @property
    def sidecars_count(self) -> int:
        return self._stats()["sidecars"]

    @property
    def required_copy_bytes(self) -> int:
        total = 0
        for a in self.actions:
            if a.kind in _ACTIONABLE_KINDS and a.destination is not None:
                total += a.file_size
                for sc_src, _ in a.sidecars:
                    try:
                        total += sc_src.stat().st_size
                    except OSError:
                        pass
        return total


def parse_user_date(text: str, is_end: bool = False) -> Optional[date]:
    """Parsuje české i ISO datum z pole filtru období.

    Podporuje:
    - celý rok: '2024' -> 2024-01-01 (od) nebo 2024-12-31 (do)
    - rok a měsíc: '2024-05', '5.2024', '05.2024' -> 1. nebo poslední den měsíce
    - celé datum: '2024-05-14', '14.5.2024', '14.05.2024'
    """
    raw = (text or "").strip()
    if not raw:
        return None

    # Jen rok: YYYY
    m_year = re.fullmatch(r"(\d{4})", raw)
    if m_year:
        y = int(m_year.group(1))
        return date(y, 12, 31) if is_end else date(y, 1, 1)

    # ISO YYYY-MM
    m_ym = re.fullmatch(r"(\d{4})[-/.](\d{1,2})", raw)
    if m_ym:
        y, mo = int(m_ym.group(1)), int(m_ym.group(2))
        last_day = calendar.monthrange(y, mo)[1]
        return date(y, mo, last_day) if is_end else date(y, mo, 1)

    # České MM.YYYY
    m_my = re.fullmatch(r"(\d{1,2})[.](\d{4})", raw)
    if m_my:
        mo, y = int(m_my.group(1)), int(m_my.group(2))
        last_day = calendar.monthrange(y, mo)[1]
        return date(y, mo, last_day) if is_end else date(y, mo, 1)

    # ISO YYYY-MM-DD
    m_iso = re.fullmatch(r"(\d{4})[-/.](\d{1,2})[-/.](\d{1,2})", raw)
    if m_iso:
        return date(int(m_iso.group(1)), int(m_iso.group(2)), int(m_iso.group(3)))

    # České DD.MM.YYYY
    m_cz = re.fullmatch(r"(\d{1,2})[.]\s*(\d{1,2})[.]\s*(\d{4})", raw)
    if m_cz:
        return date(int(m_cz.group(3)), int(m_cz.group(2)), int(m_cz.group(1)))

    raise ValueError(
        f"Neplatný formát data „{raw}“. Použij např. 2024, 05.2024, 14.5.2024 nebo 2024-05-14."
    )


def check_disk_space(plan: SortPlan) -> Tuple[bool, int, int]:
    """Ověří volné místo na cílovém disku (včetně přesunu mezi různými disky). Vrací (je_dostatek, potřebné_B, volné_B)."""
    probe = plan.config.dest_dir
    while not probe.exists() and probe.parent != probe:
        probe = probe.parent
    try:
        free_bytes = shutil.disk_usage(probe).free
    except OSError:
        return True, 0, 0

    if plan.config.operation == "move":
        dst_drive = probe.resolve().drive.lower()
        required = 0
        for a in plan.actions:
            if a.kind in _ACTIONABLE_KINDS and a.destination is not None:
                try:
                    src_drive = a.source.resolve().drive.lower()
                except OSError:
                    src_drive = ""
                if not src_drive or src_drive != dst_drive:
                    required += a.file_size
                    for sc_src, _ in a.sidecars:
                        try:
                            required += sc_src.stat().st_size
                        except OSError:
                            pass
    else:
        required = plan.required_copy_bytes

    # Kontrola volného místa i na záložním disku (pokud je zvolena 2. kopie)
    if plan.config.backup_dest_dir is not None:
        bprobe = plan.config.backup_dest_dir
        while not bprobe.exists() and bprobe.parent != bprobe:
            bprobe = bprobe.parent
        try:
            bfree = shutil.disk_usage(bprobe).free
            b_req = plan.required_copy_bytes
            if bprobe.resolve().drive.lower() == probe.resolve().drive.lower():
                required += b_req
            elif bfree < b_req + 50 * 1024 * 1024:
                return False, b_req, bfree
        except OSError:
            pass

    if required == 0:
        return True, 0, free_bytes
    # Necháme rezervu 50 MB
    return free_bytes >= required + 50 * 1024 * 1024, required, free_bytes


def format_target_filename(
    original_name: str,
    dt: Optional[datetime],
    rename_mode: str,
    album_tag: Optional[str] = None,
    camera_label: str = "",
) -> str:
    """Volitelně přejmenuje soubor podle data pořízení, modelu fotoaparátu a/nebo přidá štítek specifické složky."""
    clean_tag = sanitize_folder_name(album_tag, "") if album_tag else ""
    base_name = original_name

    if clean_tag and clean_tag.lower() not in original_name.lower():
        if rename_mode == "date_only" and dt is not None:
            stamp = dt.strftime("%Y-%m-%d_%H-%M-%S")
            suffix = Path(original_name).suffix
            return f"{stamp}_{clean_tag}{suffix}"
        base_name = f"{clean_tag}_{original_name}"

    if rename_mode == "keep" or dt is None:
        return base_name
    stamp = dt.strftime("%Y-%m-%d_%H-%M-%S")
    suffix = Path(base_name).suffix
    if rename_mode == "date_only":
        return f"{stamp}{suffix}"
    if rename_mode == "date_camera":
        cam_clean = re.sub(r"\s+", "-", sanitize_folder_name(camera_label, "")).strip("-_")
        if _DATE_PREFIX_RE.match(original_name):
            return base_name
        if cam_clean and cam_clean.lower() not in base_name.lower():
            return f"{stamp}_{cam_clean}_{base_name}"
        return f"{stamp}_{base_name}"
    if rename_mode == "date_prefix":
        if _DATE_PREFIX_RE.match(original_name):
            return base_name
        return f"{stamp}_{base_name}"
    return base_name


@dataclass
class ExecutionResult:
    processed: int = 0
    originals_done: int = 0
    duplicates_done: int = 0
    others_done: int = 0
    sidecars_done: int = 0
    backups_done: int = 0
    blurry_done: int = 0
    corrupt_done: int = 0
    burst_done: int = 0
    skipped: int = 0
    errors: List[str] = field(default_factory=list)
    cancelled: bool = False
    undo_journal_path: Optional[Path] = None


def format_time_parts(dt: Optional[datetime], time_format: str) -> Tuple[str, ...]:
    if dt is None:
        return ("Bez_data",)
    y = f"{dt.year:04d}"
    m = f"{dt.month:02d}"
    d = f"{dt.day:02d}"
    m_cz = MONTHS_CZ.get(dt.month, m)
    m_name = f"{m} - {m_cz}"

    if time_format == "Y":
        return (y,)
    if time_format == "Y/M":
        return (y, m)
    if time_format == "Y/M_cz":
        return (y, m_cz)
    if time_format == "Y/YM":
        return (y, f"{y}-{m}")
    if time_format == "Y/M_name":
        return (y, m_name)
    if time_format == "YM":
        return (f"{y}-{m}",)
    if time_format == "Y/YM/YMD":
        return (y, f"{y}-{m}", f"{y}-{m}-{d}")
    if time_format == "Y/M/D":
        return (y, m, d)
    if time_format == "Y/M_name/D":
        return (y, m_name, d)
    if time_format == "YMD":
        return (f"{y}-{m}-{d}",)
    return (y, m)


def compute_relative_folder_parts(
    dt: Optional[datetime],
    location: Optional[OfflineLocation],
    config: SortConfig,
    album_name: Optional[str] = None,
) -> Tuple[str, ...]:
    time_parts = format_time_parts(dt, config.time_format)
    loc_parts = location.format_parts(config.location_format) if location else None

    if config.primary_mode == "time":
        base = time_parts
    elif config.primary_mode == "location":
        if loc_parts:
            base = loc_parts
        elif config.no_gps_behavior == "date_fallback":
            base = ("Bez_polohy",) + time_parts
        else:
            base = ("Bez_polohy",)
    elif config.primary_mode == "time_location":
        if loc_parts:
            base = time_parts + loc_parts
        elif config.no_gps_behavior == "date_fallback":
            base = time_parts
        else:
            base = time_parts + ("Bez_polohy",)
    elif config.primary_mode == "location_time":
        if loc_parts:
            base = loc_parts + time_parts
        elif config.no_gps_behavior == "date_fallback":
            base = time_parts
        else:
            base = ("Bez_polohy",) + time_parts
    else:
        base = time_parts

    # Zachování specifických ("spešl") názvů původních složek (bez duplikování stejného názvu)
    if album_name:
        existing_lower = {p.lower() for p in base}
        if config.album_mode == "subfolder":
            if album_name.lower() not in existing_lower:
                base = base + (album_name,)
        elif config.album_mode == "album_first":
            if album_name.lower() not in existing_lower:
                base = (album_name,) + base
        elif config.album_mode == "standalone":
            base = (album_name,)

    return base


def preview_example_paths(config: SortConfig) -> Tuple[str, str]:
    """Vrátí ukázkovou cestu originálu a duplikátu pro živý náhled v GUI."""
    sample_dt = datetime(2024, 5, 14, 15, 30, 0)
    sample_loc = OfflineLocation(country="Česko", city="Praha", state="Hlavní město Praha", country_code="CZ")
    sample_album = "Svatba" if config.album_mode != "ignore" else None
    parts = compute_relative_folder_parts(sample_dt, sample_loc, config, album_name=sample_album)
    if config.group_by_camera:
        parts = parts + ("iPhone 15",)
    dup_folder = sanitize_folder_name(config.duplicates_folder_name, "duplikáty")
    base = Path(*parts)
    tag_for_file = sample_album if config.album_mode == "filename_tag" else None
    orig_name = format_target_filename(
        "IMG_1234.jpg",
        sample_dt,
        config.rename_mode,
        album_tag=tag_for_file,
        camera_label="iPhone 15",
    )
    orig_example = str(base / orig_name)
    if config.duplicate_action == "skip":
        dup_example = "(duplikát bude přeskočen)"
    else:
        dup_example = str(base / dup_folder / "IMG_1234_kopie.jpg")
    return orig_example, dup_example


def preview_other_example(config: SortConfig) -> str:
    """Vrátí ukázkovou cestu pro ostatní (ne-foto) soubory se zachováním nadřazené složky."""
    if not config.move_other_files:
        return "(zůstanou na původním místě)"
    other_folder = sanitize_folder_name(config.other_folder_name, "Ostatní_soubory")
    return str(Path(other_folder) / "Složka_s_PDF" / "dokument.pdf")


_IGNORED_SYSTEM_FILES = {UNDO_FILENAME.lower(), "thumbs.db", "desktop.ini", ".ds_store"}


class _SidecarDirectoryCache:
    """Rychlá O(1) vyhledávací mezipaměť párových .xmp/.aae souborů (každou složku prohledá nejvýše jednou)."""

    def __init__(self) -> None:
        self._by_dir: Dict[str, Dict[str, List[Path]]] = {}

    def find(self, media_path: Path) -> List[Path]:
        parent = media_path.parent
        dkey = _norm_key(parent)
        bucket = self._by_dir.get(dkey)
        if bucket is None:
            bucket = {}
            try:
                with os.scandir(parent) as it:
                    for entry in it:
                        ename_lower = entry.name.lower()
                        dot = ename_lower.rfind(".")
                        if dot <= 0 or ename_lower[dot:] not in SIDECAR_EXTENSIONS:
                            continue
                        if entry.is_file():
                            estem = ename_lower[:dot]
                            bucket.setdefault(estem, []).append(Path(entry.path))
            except OSError:
                pass
            self._by_dir[dkey] = bucket

        if not bucket:
            return []
        stem_l = media_path.stem.lower()
        name_l = media_path.name.lower()
        res: List[Path] = []
        if stem_l in bucket:
            res.extend(bucket[stem_l])
        if name_l != stem_l and name_l in bucket:
            res.extend(bucket[name_l])
        if len(res) > 1:
            res.sort(key=lambda p: p.name.lower())
        return res


class _TargetDirCache:
    """Mezipaměť existujících názvů souborů v cílových složkách (1× os.scandir na složku místo tisíců Path.exists())."""

    def __init__(self) -> None:
        self._by_dir: Dict[str, Set[str]] = {}

    def has_file(self, folder: Path, filename_lower: str) -> bool:
        dkey = _norm_key(folder)
        names = self._by_dir.get(dkey)
        if names is None:
            names = set()
            try:
                with os.scandir(folder) as it:
                    for entry in it:
                        names.add(entry.name.lower())
            except OSError:
                pass
            self._by_dir[dkey] = names
        return filename_lower in names


_TAKEOUT_EDITED_RE = re.compile(r"[-_](?:edited|upraveno|edit)$", re.IGNORECASE)


def _lookup_takeout_json_in_map(media_path: Path, json_by_dir: Dict[str, Dict[str, Path]]) -> Optional[Path]:
    """Najde v O(1) paměťové tabulce Google Takeout .json sidecar patřící k dané fotce/videu (0 diskových dotazů)."""
    if not json_by_dir:
        return None
    bucket = json_by_dir.get(_norm_key(media_path.parent))
    if not bucket:
        return None
    nl = media_path.name.lower()
    sl = media_path.stem.lower()
    for cand_name in (f"{nl}.json", f"{nl}.supplemental-metadata.json", f"{sl}.json"):
        found = bucket.get(cand_name)
        if found is not None:
            return found
    clean_stem = _TAKEOUT_EDITED_RE.sub("", sl)
    if clean_stem != sl:
        for cand_name in (f"{clean_stem}{media_path.suffix.lower()}.json", f"{clean_stem}.json"):
            found = bucket.get(cand_name)
            if found is not None:
                return found
    # Zkrácené názvy v novějším Google Takeoutu (např. IMG_1234.jpg.suppl.json)
    prefix = f"{nl}.suppl"
    for k_name, p_val in bucket.items():
        if k_name.startswith(prefix):
            return p_val
    return None


def _collect_source_entries(
    root: Path,
    recursive: bool,
    include_videos: bool,
    collect_others: bool = False,
    exclude_dir: Optional[Path] = None,
    skip_folder_names_lower: Optional[Set[str]] = None,
    exclude_dirs_keys: Optional[Set[str]] = None,
    json_by_dir_out: Optional[Dict[str, Dict[str, Path]]] = None,
) -> Tuple[List[Tuple[Path, Optional[os.stat_result]]], List[Tuple[Path, Optional[os.stat_result]]]]:
    """Rychlý jednoprůchodový sken přes os.scandir — rovnou vrací i uložený stat (velikost a mtime bez extra syscallů)."""
    media_entries: List[Tuple[Path, Optional[os.stat_result]]] = []
    other_entries: List[Tuple[Path, Optional[os.stat_result]]] = []
    if not root.exists():
        return media_entries, other_entries

    excluded_keys: Set[str] = set(exclude_dirs_keys) if exclude_dirs_keys else set()
    if exclude_dir is not None:
        excluded_keys.add(_norm_key(exclude_dir))
    skip_dirs = skip_folder_names_lower or set()

    def _scan_dir(current_dir: str) -> None:
        cur_key = _norm_key(current_dir)
        if excluded_keys and cur_key in excluded_keys:
            return
        try:
            with os.scandir(current_dir) as it:
                entries = sorted(it, key=lambda e: e.name.lower())
        except OSError:
            return

        subdirs: List[str] = []
        for entry in entries:
            name_lower = entry.name.lower()
            try:
                if entry.is_dir(follow_symlinks=False):
                    if not recursive:
                        continue
                    if name_lower in skip_dirs:
                        continue
                    if excluded_keys and _norm_key(entry.path) in excluded_keys:
                        continue
                    subdirs.append(entry.path)
                    continue
                if not entry.is_file(follow_symlinks=False):
                    continue
            except OSError:
                continue

            if name_lower in _IGNORED_SYSTEM_FILES:
                continue

            dot = name_lower.rfind(".")
            ext = name_lower[dot:] if dot >= 0 else ""
            is_media = (ext in PHOTO_EXTENSIONS) or (include_videos and ext in VIDEO_EXTENSIONS)
            if is_media:
                try:
                    st = entry.stat(follow_symlinks=False)
                except OSError:
                    st = None
                media_entries.append((Path(entry.path), st))
            else:
                if ext == ".json" and json_by_dir_out is not None:
                    json_by_dir_out.setdefault(cur_key, {})[name_lower] = Path(entry.path)
                if collect_others:
                    try:
                        st = entry.stat(follow_symlinks=False)
                    except OSError:
                        st = None
                    other_entries.append((Path(entry.path), st))

        for sd in subdirs:
            _scan_dir(sd)

    _scan_dir(str(root))
    return media_entries, other_entries


def _collect_source_files(
    root: Path,
    recursive: bool,
    include_videos: bool,
    collect_others: bool = False,
    exclude_dir: Optional[Path] = None,
    skip_folder_names_lower: Optional[Set[str]] = None,
) -> Tuple[List[Path], List[Path]]:
    """Vrátí (media_soubory, ostatni_soubory) při jednom průchodu složkou."""
    m_entries, o_entries = _collect_source_entries(
        root,
        recursive=recursive,
        include_videos=include_videos,
        collect_others=collect_others,
        exclude_dir=exclude_dir,
        skip_folder_names_lower=skip_folder_names_lower,
    )
    return [p for p, _ in m_entries], [p for p, _ in o_entries]


def _is_subpath(child: Path, parent: Path) -> bool:
    try:
        Path(os.path.abspath(str(child))).relative_to(Path(os.path.abspath(str(parent))))
        return True
    except ValueError:
        return False


def _collect_media_files(
    root: Path,
    recursive: bool,
    include_videos: bool,
    exclude_dir: Optional[Path] = None,
    skip_folder_name_lower: Optional[str] = None,
) -> List[Path]:
    skip_set = {skip_folder_name_lower} if skip_folder_name_lower else None
    m_entries, _ = _collect_source_entries(
        root,
        recursive=recursive,
        include_videos=include_videos,
        collect_others=False,
        exclude_dir=exclude_dir,
        skip_folder_names_lower=skip_set,
    )
    return [p for p, _ in m_entries]


def _reserve_unique_path(
    folder: Path,
    filename: str,
    reserved: Set[str],
    dir_cache: Optional[_TargetDirCache] = None,
) -> Path:
    """Najde bezpečný cílový název souboru bez přepsání existujících souborů (v O(1) přes _TargetDirCache)."""
    stem = Path(filename).stem
    suffix = Path(filename).suffix
    cand_name = filename
    candidate = folder / cand_name
    idx = 1
    while True:
        cand_key = str(candidate).lower()
        if cand_key not in reserved:
            on_disk = (
                dir_cache.has_file(folder, cand_name.lower())
                if dir_cache is not None
                else candidate.exists()
            )
            if not on_disk:
                reserved.add(cand_key)
                return candidate
        cand_name = f"{stem}_{idx}{suffix}"
        candidate = folder / cand_name
        idx += 1


def _plan_sidecars(
    media_src: Path,
    media_dst: Path,
    claimed_sidecars: Set[str],
    reserved_paths: Set[str],
    is_move: bool,
    sidecar_cache: Optional[_SidecarDirectoryCache] = None,
    dir_cache: Optional[_TargetDirCache] = None,
) -> List[Tuple[Path, Path]]:
    """Naplánuje párové .xmp/.aae sidecar soubory tak, aby odpovídaly i případně přejmenované fotce."""
    planned: List[Tuple[Path, Path]] = []
    candidates = sidecar_cache.find(media_src) if sidecar_cache is not None else find_sidecars_for_media(media_src)
    for sc in candidates:
        sc_key = _norm_key(sc)
        # Při přesunu lze každý sidecar přesunout jen jednou (např. sdílený RAW+JPG .xmp)
        if is_move and sc_key in claimed_sidecars:
            continue
        # Zachováme styl pojmenování: IMG_1234.CR2.xmp vs IMG_1234.xmp
        if sc.stem.lower() == media_src.name.lower():
            dst_name = f"{media_dst.name}{sc.suffix}"
        else:
            dst_name = f"{media_dst.stem}{sc.suffix}"
        dst_sc = _reserve_unique_path(media_dst.parent, dst_name, reserved_paths, dir_cache)
        claimed_sidecars.add(sc_key)
        planned.append((sc, dst_sc))
    return planned


def _quality_sort_key(meta: MediaMetadata) -> Tuple[int, int, int, int, int, str]:
    """Seřadí soubory tak, aby nejkvalitnější originál (EXIF + GPS + rozlišení + velikost) byl první."""
    has_real_date = 0 if meta.date_source in ("EXIF", "Video") else 1
    has_gps = 0 if meta.gps is not None else 1
    # Záporná čísla = větší hodnota má přednost
    neg_pixels = -meta.pixel_count
    neg_size = -meta.file_size
    name_len = len(meta.path.name)
    return (has_real_date, has_gps, neg_pixels, neg_size, name_len, str(meta.path).lower())


def _rel_display(path: Path, root: Path) -> str:
    try:
        return str(Path(os.path.abspath(str(path))).relative_to(Path(os.path.abspath(str(root)))))
    except ValueError:
        return str(path)


def format_source_rel(path: Path, source_dirs: List[Path]) -> str:
    """Zobrazí čitelnou relativní cestu souboru (při více složkách i s názvem zdrojové složky)."""
    multi = len(source_dirs) > 1
    p_abs = Path(os.path.abspath(str(path)))
    best_root: Optional[Path] = None
    for sroot in source_dirs:
        try:
            s_abs = Path(os.path.abspath(str(sroot)))
            p_abs.relative_to(s_abs)
            if best_root is None or len(str(s_abs)) > len(str(best_root)):
                best_root = s_abs
        except ValueError:
            continue
    if best_root is None:
        return str(path)
    rel = str(p_abs.relative_to(best_root))
    if multi and best_root.name:
        return f"{best_root.name}\\{rel}"
    return rel


def build_sort_plan(
    config: SortConfig,
    progress_cb: Optional[ProgressCallback] = None,
    cancel_check: Optional[CancelCheck] = None,
    detail_cb: Optional[DetailProgressCallback] = None,
) -> SortPlan:
    """Sestaví kompletní plán třídění napříč jednou nebo více zdrojovými složkami."""
    plan = SortPlan(config=config)
    dup_folder_name = sanitize_folder_name(config.duplicates_folder_name, "duplikáty")
    other_folder_name = sanitize_folder_name(config.other_folder_name, "Ostatní_soubory")
    corrupt_folder_name = sanitize_folder_name(config.corrupt_folder_name, "Poškozené")
    blurry_folder_name = sanitize_folder_name(config.blurry_folder_name, "rozmazané")
    burst_folder_name = sanitize_folder_name(config.burst_folder_name, "série")
    videos_folder_name = sanitize_folder_name(config.videos_folder_name, "Videa")
    raws_folder_name = sanitize_folder_name(config.raws_folder_name, "RAW")
    dest_key = _norm_key(config.dest_dir)
    multi_sources = len(config.source_dirs) > 1

    if progress_cb:
        progress_cb(0, 1, "Vyhledávám fotky, videa a ostatní soubory...")
    if detail_cb:
        roots_lbl = ", ".join(p.name or str(p) for p in config.source_dirs)
        detail_cb("Prohledávání zdrojových složek", 0, 1, roots_lbl, "Hledám soubory ve vybraných složkách…")

    source_entries: List[Tuple[Path, Optional[os.stat_result]]] = []
    other_entries: List[Tuple[Path, Optional[os.stat_result]]] = []
    json_by_dir: Dict[str, Dict[str, Path]] = {}
    owner_root_by_file: Dict[Path, Path] = {}
    seen_files: Set[str] = set()
    any_same_root = False
    system_skip_folders = {
        dup_folder_name.lower(),
        other_folder_name.lower(),
        corrupt_folder_name.lower(),
    }

    for sroot in config.source_dirs:
        if not sroot.exists():
            continue
        is_same = _norm_key(sroot) == dest_key
        if is_same:
            any_same_root = True
        exclude_dir = None if is_same else config.dest_dir
        skip_names = system_skip_folders if is_same else None

        m_list, o_list = _collect_source_entries(
            sroot,
            recursive=config.recursive,
            include_videos=config.include_videos,
            collect_others=config.move_other_files,
            exclude_dir=exclude_dir,
            skip_folder_names_lower=skip_names,
            json_by_dir_out=json_by_dir if config.use_takeout_json else None,
        )
        for mf, mst in m_list:
            k = _norm_key(mf)
            if k not in seen_files:
                seen_files.add(k)
                source_entries.append((mf, mst))
                owner_root_by_file[mf] = sroot
        for of, ost in o_list:
            k = _norm_key(of)
            if k not in seen_files:
                seen_files.add(k)
                other_entries.append((of, ost))
                owner_root_by_file[of] = sroot

    plan.total_scanned = len(source_entries)

    check_visual = config.duplicate_mode == "exact_and_visual"
    dup_index = DuplicateIndex(
        check_visual=check_visual,
        visual_threshold=config.visual_threshold,
    )
    reserved_paths: Set[str] = set()

    # Tabulka četnosti velikostí souborů — částečný hash počítáme jen když existují >= 2 soubory se stejnou velikostí!
    size_counts: Dict[int, int] = {}
    for _, mst in source_entries:
        if mst is not None and mst.st_size > 0:
            size_counts[mst.st_size] = size_counts.get(mst.st_size, 0) + 1

    # 1) Volitelně naindexujeme existující originály v cílové složce (pro čisté slučování / merge!)
    existing_metas: List[MediaMetadata] = []
    if config.scan_existing_dest and config.dest_dir.exists() and not any_same_root:
        # DŮLEŽITÉ: pokud některá zdrojová složka leží UVNITŘ cílové složky (např. D:\Fotky\Nové -> D:\Fotky),
        # nesmíme ji při indexaci cíle považovat za již vytříděnou!
        exclude_src_in_dest = {_norm_key(sr) for sr in config.source_dirs if _norm_key(sr) != dest_key}
        existing_entries, _ = _collect_source_entries(
            config.dest_dir,
            recursive=True,
            include_videos=config.include_videos,
            collect_others=False,
            skip_folder_names_lower=system_skip_folders,
            exclude_dirs_keys=exclude_src_in_dest,
        )
        total_ex = len(existing_entries)
        for _, est in existing_entries:
            if est is not None and est.st_size > 0:
                size_counts[est.st_size] = size_counts.get(est.st_size, 0) + 1

        need_ex_meta = config.auto_cluster_events or config.separate_bursts
        existing_dhashes: Dict[Path, Optional[int]] = {}

        if total_ex > 0 and (check_visual or need_ex_meta):
            def _analyze_existing(ent: Tuple[Path, Optional[os.stat_result]]):
                ef_p, ef_st = ent
                ex_m = (
                    extract_metadata(ef_p, use_mtime_fallback=config.use_mtime_fallback, known_stat=ef_st)
                    if need_ex_meta
                    else None
                )
                ex_dh: Optional[int] = None
                if check_visual and ef_p.suffix.lower() not in VIDEO_EXTENSIONS:
                    ex_dh = compute_dhash(ef_p)
                return ef_p, ex_m, ex_dh

            with ThreadPoolExecutor(max_workers=_WORKER_THREADS) as ex_pool:
                fut_list = [ex_pool.submit(_analyze_existing, ent) for ent in existing_entries]
                done_cnt = 0
                for fut in as_completed(fut_list):
                    if cancel_check and cancel_check():
                        ex_pool.shutdown(wait=False, cancel_futures=True)
                        plan.cancelled = True
                        return plan
                    ef_done, ex_m_val, ex_dh_val = fut.result()
                    if ex_m_val is not None:
                        existing_metas.append(ex_m_val)
                    if ex_dh_val is not None:
                        existing_dhashes[ef_done] = ex_dh_val
                    done_cnt += 1
                    if progress_cb and (done_cnt == 1 or done_cnt % 25 == 0 or done_cnt == total_ex):
                        progress_cb(
                            done_cnt,
                            max(total_ex, 1),
                            f"Indexuji existující cílovou složku ({done_cnt}/{total_ex})...",
                        )

        sub_aux_names = {
            blurry_folder_name.lower(),
            burst_folder_name.lower(),
            raws_folder_name.lower(),
        }
        if config.separate_videos_mode == "subfolder":
            sub_aux_names.add(videos_folder_name.lower())
        for i, (ef, est) in enumerate(existing_entries, start=1):
            if cancel_check and cancel_check():
                plan.cancelled = True
                return plan
            if progress_cb and (i == 1 or i % 50 == 0 or i == total_ex):
                progress_cb(i, max(total_ex, 1), f"Indexuji existující cílovou složku ({i}/{total_ex})...")
            if detail_cb and (i == 1 or i % 25 == 0 or i == total_ex):
                detail_cb(
                    "Kontrola již vytříděných souborů v cíli",
                    i,
                    max(total_ex, 1),
                    _rel_display(ef, config.dest_dir),
                    "Registruji již roztříděný soubor pro plynulé sloučení…",
                )
            try:
                sz = est.st_size if est is not None else ef.stat().st_size
            except OSError:
                continue
            reserved_paths.add(str(ef).lower())
            is_vid = ef.suffix.lower() in VIDEO_EXTENSIONS
            # Pokud leží již vytříděná fotka v podsložce rozmazané/série, hlavní složkou pro případné duplikáty je její rodič
            orig_folder = ef.parent
            if orig_folder.name.lower() in sub_aux_names and _norm_key(orig_folder) != dest_key:
                orig_folder = orig_folder.parent
            dup_index.register_original(
                source_path=ef,
                target_folder=orig_folder,
                target_file=ef,
                file_size=sz,
                is_video=is_vid,
                dhash=existing_dhashes.get(ef),
                from_existing_dest=True,
            )
            plan.existing_dest_indexed += 1

    # 2) Vícevláknová jednoprůchodová analýza zdrojových souborů:
    #    EXIF/metadata + Time Shift + (čitelnost, ostrost a 64bit dHash z 1 otevření) + selektivní partial hash
    metas: List[MediaMetadata] = []
    corrupt_paths: Set[Path] = set()
    sharpness_by_path: Dict[Path, float] = {}
    dhash_by_path: Dict[Path, int] = {}
    partial_by_path: Dict[Path, str] = {}

    total_src = len(source_entries)
    need_quality = config.detect_corrupt or config.detect_blurry or config.separate_bursts
    compute_blur = config.detect_blurry or config.separate_bursts
    has_shift = bool(config.time_shift_hours or config.time_shift_minutes)

    def _analyze_one(item: Tuple[Path, Optional[os.stat_result]]):
        path, st = item
        tk_cand = _lookup_takeout_json_in_map(path, json_by_dir) if config.use_takeout_json else None
        meta_item, is_bad, sharp_score, dh_val = extract_and_analyze_single_pass(
            path,
            use_mtime_fallback=config.use_mtime_fallback,
            known_stat=st,
            check_corrupt=need_quality,
            compute_blur=compute_blur,
            compute_visual_hash=check_visual,
            use_takeout_json=config.use_takeout_json,
            takeout_json_cand=tk_cand,
            check_disk_for_takeout=False,
        )
        if has_shift:
            shifted = apply_time_shift(
                meta_item.capture_dt,
                config.time_shift_hours,
                config.time_shift_minutes,
                config.time_shift_filter,
                meta_item,
            )
            if shifted != meta_item.capture_dt:
                meta_item.capture_dt = shifted
                meta_item.date_source = f"{meta_item.date_source} (posun)"

        partial_val: Optional[str] = None
        if meta_item.file_size > 0 and size_counts.get(meta_item.file_size, 0) > 1:
            if not (config.detect_corrupt and is_bad):
                try:
                    partial_val = compute_partial_hash(path, meta_item.file_size)
                except OSError:
                    partial_val = None

        return meta_item, is_bad, sharp_score, dh_val, partial_val

    if total_src > 0:
        ui_step = 1 if total_src <= 40 else max(5, total_src // 60)
        if total_src == 1:
            if cancel_check and cancel_check():
                plan.cancelled = True
                return plan
            p0 = source_entries[0][0]
            if progress_cb:
                progress_cb(1, 1, f"Analyzuji ({1}/{1}): {p0.name}")
            if detail_cb:
                kind_lbl = "Video" if p0.suffix.lower() in VIDEO_EXTENSIONS else "Fotka"
                detail_cb(
                    "Analýza metadat, kvality a otisků",
                    1,
                    1,
                    f"{format_source_rel(p0, config.source_dirs)}  [{kind_lbl}]",
                    "Čtu EXIF, GPS a kontroluji obraz…",
                )
            m_it, bad_it, sh_it, dh_it, pa_it = _analyze_one(source_entries[0])
            metas.append(m_it)
            if bad_it:
                corrupt_paths.add(m_it.path)
            elif sh_it is not None:
                sharpness_by_path[m_it.path] = sh_it
            if dh_it is not None:
                dhash_by_path[m_it.path] = dh_it
            if pa_it is not None:
                partial_by_path[m_it.path] = pa_it
        else:
            with ThreadPoolExecutor(max_workers=_WORKER_THREADS) as pool:
                futures = [pool.submit(_analyze_one, ent) for ent in source_entries]
                completed = 0
                for fut in as_completed(futures):
                    if cancel_check and cancel_check():
                        pool.shutdown(wait=False, cancel_futures=True)
                        plan.cancelled = True
                        return plan
                    m_it, bad_it, sh_it, dh_it, pa_it = fut.result()
                    metas.append(m_it)
                    if bad_it:
                        corrupt_paths.add(m_it.path)
                    elif sh_it is not None:
                        sharpness_by_path[m_it.path] = sh_it
                    if dh_it is not None:
                        dhash_by_path[m_it.path] = dh_it
                    if pa_it is not None:
                        partial_by_path[m_it.path] = pa_it

                    completed += 1
                    if completed == 1 or completed % ui_step == 0 or completed == total_src:
                        if progress_cb:
                            progress_cb(
                                completed,
                                total_src,
                                f"Analyzuji fotky a metadata ({completed}/{total_src}): {m_it.path.name}",
                            )
                        if detail_cb:
                            kind_lbl = "Video" if m_it.is_video else "Fotka"
                            detail_cb(
                                "Vícevláknová analýza EXIF, ostrosti a otisků",
                                completed,
                                total_src,
                                f"{format_source_rel(m_it.path, config.source_dirs)}  [{kind_lbl}]",
                                "Čtu EXIF, GPS a kontroluji otisk obrazu…",
                            )

    # #3 Volitelné rozpoznání snímků obrazovky a obrázků z chatů
    special_cat_by_path: Dict[Path, str] = {}
    if config.separate_screenshots_chats:
        for m in metas:
            if m.path in corrupt_paths:
                continue
            cat = classify_screenshot_or_chat(m)
            if cat:
                special_cat_by_path[m.path] = cat

    # Předpočítáme specifické názvy původních složek (pokud je funkce zapnutá)
    album_by_path: Dict[Path, Optional[str]] = {}
    if config.album_mode != "ignore":
        for m in metas:
            owner_root = owner_root_by_file.get(m.path, config.source_dir)
            album_by_path[m.path] = extract_specific_album_name(
                m.path,
                owner_root,
                include_root_name=True,
            )

    # #1 Volitelné automatické seskupení událostí podle časových mezer (včetně plynulého sloučení do již existujících Událostí v cíli!)
    clustered_event_by_path: Dict[Path, str] = {}
    if config.auto_cluster_events:
        skip_for_events: Set[Path] = set(corrupt_paths) | set(special_cat_by_path.keys())
        for p, alb in album_by_path.items():
            if alb:
                skip_for_events.add(p)

        # Najdeme již existující složky "Událost ..." v cílové složce a jejich časová rozpětí
        existing_event_spans: Dict[str, Tuple[datetime, datetime]] = {}
        loose_existing_metas: List[MediaMetadata] = []
        dest_abs_p = Path(os.path.abspath(str(config.dest_dir)))
        for ex_m in existing_metas:
            if ex_m.capture_dt is None:
                continue
            try:
                rel_p = Path(os.path.abspath(str(ex_m.path))).relative_to(dest_abs_p)
                rel_dirs = rel_p.parts[:-1]
            except ValueError:
                rel_dirs = ()
            ev_folder: Optional[str] = None
            for part in rel_dirs:
                plow = part.lower()
                if plow.startswith("událost ") or plow.startswith("udalost "):
                    ev_folder = part
                    break
            if ev_folder:
                if ev_folder in existing_event_spans:
                    mn, mx = existing_event_spans[ev_folder]
                    existing_event_spans[ev_folder] = (min(mn, ex_m.capture_dt), max(mx, ex_m.capture_dt))
                else:
                    existing_event_spans[ev_folder] = (ex_m.capture_dt, ex_m.capture_dt)
            else:
                loose_existing_metas.append(ex_m)

        # 1a) Nové fotky spadající do časového okna již existující složky Událost se rovnou sloučí do ní!
        gap_td = timedelta(hours=max(0.5, float(config.event_gap_hours)))
        if existing_event_spans:
            for m in metas:
                if m.path in skip_for_events or m.capture_dt is None:
                    continue
                best_ev: Optional[str] = None
                best_gap: Optional[timedelta] = None
                for ev_name, (mn, mx) in existing_event_spans.items():
                    if (mn - gap_td) <= m.capture_dt <= (mx + gap_td):
                        dist = (
                            timedelta(0)
                            if mn <= m.capture_dt <= mx
                            else min(abs(m.capture_dt - mn), abs(m.capture_dt - mx))
                        )
                        if best_gap is None or dist < best_gap:
                            best_gap = dist
                            best_ev = ev_name
                if best_ev is not None:
                    clustered_event_by_path[m.path] = best_ev
                    skip_for_events.add(m.path)

        # 1b) Zbývající nové fotky (+ případné volné fotky v cíli) seskupíme podle časových mezer
        src_paths_set = {m.path for m in metas}
        raw_clusters = cluster_events_by_time_gap(
            list(metas) + loose_existing_metas,
            skip_paths=skip_for_events,
            gap_hours=config.event_gap_hours,
            min_photos=config.event_min_photos,
        )
        # Ošetříme případnou kolizi názvu nové události s jinou existující událostí ze stejného dne
        existing_ev_lower = {k.lower() for k in existing_event_spans}
        remapped_labels: Dict[str, str] = {}
        for p, lbl in raw_clusters.items():
            if p not in src_paths_set:
                continue
            if lbl not in remapped_labels:
                cand_lbl = lbl
                idx_lbl = 2
                while cand_lbl.lower() in existing_ev_lower:
                    cand_lbl = f"{lbl} ({idx_lbl})"
                    idx_lbl += 1
                remapped_labels[lbl] = cand_lbl
                existing_ev_lower.add(cand_lbl.lower())
            clustered_event_by_path[p] = remapped_labels[lbl]

    # #1 Volitelné oddělení sériových snímků (burst shots) — nejostřejší (nebo již vytříděný hlavní) zůstane hlavní
    burst_extra_paths: Set[Path] = set()
    if config.separate_bursts:
        src_paths_set = {m.path for m in metas}
        sub_aux_lower = {blurry_folder_name.lower(), burst_folder_name.lower()}
        existing_main_photos = [
            ex_m
            for ex_m in existing_metas
            if not ex_m.is_video and ex_m.path.parent.name.lower() not in sub_aux_lower
        ]
        merged_sharpness = dict(sharpness_by_path)
        for ex_m in existing_main_photos:
            # Již vytříděná hlavní fotka v cíli má přednost, aby nově přidané boční záběry ze stejné vteřiny šly do série
            merged_sharpness[ex_m.path] = 1_000_000_000.0
        all_extras = detect_burst_extras(
            list(metas) + existing_main_photos,
            skip_paths=set(corrupt_paths) | set(special_cat_by_path.keys()),
            window_seconds=config.burst_window_sec,
            min_burst_size=config.burst_min_photos,
            sharpness_by_path=merged_sharpness,
        )
        burst_extra_paths = {p for p in all_extras if p in src_paths_set}

    def _in_place_priority(m: MediaMetadata) -> int:
        if not any_same_root:
            return 1
        ow = owner_root_by_file.get(m.path, config.source_dir)
        if _norm_key(ow) == dest_key and _norm_key(m.path.parent) != dest_key:
            return 0
        return 1

    # Seřadíme deterministicky od nejkvalitnějších originálů (nepoškozené -> EXIF -> GPS -> ostrost/rozlišení -> již vytříděné)
    metas.sort(
        key=lambda m: (
            1 if m.path in corrupt_paths else 0,
            1 if m.path in burst_extra_paths else 0,
            0 if m.date_source.startswith(("EXIF", "Video", "Google Takeout")) else 1,
            0 if m.gps is not None else 1,
            -m.pixel_count,
            -sharpness_by_path.get(m.path, 0.0),
            -m.file_size,
            0 if album_by_path.get(m.path) else 1,
            _in_place_priority(m),
            len(m.path.name),
            str(m.path).lower(),
        )
    )

    # 3) Vyhodnocení duplikátů (O(1) multi-index v paměti) a výpočet cílových cest
    need_geocoder = config.primary_mode in ("location", "time_location", "location_time")
    geocoder = OfflineGeocoder() if need_geocoder else None

    min_bytes = max(0, int(config.min_file_size_kb)) * 1024
    claimed_sidecars: Set[str] = set()
    claimed_takeout_jsons: Set[str] = set()
    for m in metas:
        if m.takeout_json is not None:
            claimed_takeout_jsons.add(_norm_key(m.takeout_json))

    sidecar_cache = _SidecarDirectoryCache() if config.pair_sidecars else None
    target_dir_cache = _TargetDirCache()
    is_move = config.operation == "move"
    plan_step = 1 if total_src <= 40 else max(10, total_src // 40)

    for i, meta in enumerate(metas, start=1):
        if cancel_check and cancel_check():
            plan.cancelled = True
            return plan
        if i == 1 or i % plan_step == 0 or i == total_src:
            if progress_cb:
                progress_cb(i, max(total_src, 1), f"Vyhodnocuji duplikáty a cílové cesty ({i}/{total_src}): {meta.path.name}")
            if detail_cb:
                detail_cb(
                    "Přiřazování cílových složek a kontrola duplikátů",
                    i,
                    max(total_src, 1),
                    format_source_rel(meta.path, config.source_dirs),
                    "Kontroluji otisk souboru a cílovou složku…",
                )

        # #4 Poškozené soubory (odložíme bokem do složky Poškozené, neregistrujeme jako originál)
        if config.detect_corrupt and meta.path in corrupt_paths:
            corrupt_dir = config.dest_dir / corrupt_folder_name
            existing_corrupt = corrupt_dir / meta.path.name
            if (
                config.scan_existing_dest
                and config.skip_already_in_dest
                and str(existing_corrupt).lower() not in reserved_paths
                and target_dir_cache.has_file(corrupt_dir, meta.path.name.lower())
            ):
                try:
                    if existing_corrupt.stat().st_size == meta.file_size and compute_full_sha256(existing_corrupt) == compute_full_sha256(meta.path):
                        plan.actions.append(
                            PlannedAction(
                                source=meta.path,
                                destination=None,
                                kind="skip",
                                file_size=meta.file_size,
                                date_source=meta.date_source,
                                capture_dt=meta.capture_dt,
                                location_label="",
                                original_ref=existing_corrupt,
                                reason="Poškozený soubor již v cíli existuje – přeskočeno",
                            )
                        )
                        continue
                except OSError:
                    pass
            dest_path = _reserve_unique_path(corrupt_dir, meta.path.name, reserved_paths, target_dir_cache)
            plan.actions.append(
                PlannedAction(
                    source=meta.path,
                    destination=dest_path,
                    kind="corrupt",
                    file_size=meta.file_size,
                    date_source=meta.date_source,
                    capture_dt=meta.capture_dt,
                    location_label="",
                    reason="Poškozený nebo nečitelný obrázek",
                )
            )
            continue

        # Přeskočení nulových nebo příliš malých souborů (ikony, miniatury)
        if meta.file_size == 0 or (min_bytes > 0 and meta.file_size < min_bytes):
            plan.actions.append(
                PlannedAction(
                    source=meta.path,
                    destination=None,
                    kind="skip",
                    file_size=meta.file_size,
                    date_source=meta.date_source,
                    capture_dt=meta.capture_dt,
                    location_label="",
                    reason="Prázdný soubor (0 B)" if meta.file_size == 0 else f"Malý soubor (< {config.min_file_size_kb} KB)",
                )
            )
            continue

        # Volitelný filtr období (od–do)
        if config.date_from is not None or config.date_to is not None:
            file_day = meta.capture_dt.date() if meta.capture_dt else None
            out_of_range = (
                file_day is None
                or (config.date_from is not None and file_day < config.date_from)
                or (config.date_to is not None and file_day > config.date_to)
            )
            if out_of_range:
                plan.actions.append(
                    PlannedAction(
                        source=meta.path,
                        destination=None,
                        kind="skip",
                        file_size=meta.file_size,
                        date_source=meta.date_source,
                        capture_dt=meta.capture_dt,
                        location_label="",
                        reason="Mimo zvolené období",
                    )
                )
                continue

        location: Optional[OfflineLocation] = None
        loc_label = ""
        if geocoder is not None and meta.gps is not None:
            location = geocoder.lookup(meta.gps)
            if location:
                loc_label = location.label

        matched_orig, match_type, partial_h, full_h, dhash = dup_index.find_match(
            meta.path,
            meta.file_size,
            meta.is_video,
            precomputed_dhash=dhash_by_path.get(meta.path),
            precomputed_partial=partial_by_path.get(meta.path),
        )

        if matched_orig is not None:
            kind = "duplicate_exact" if match_type == "exact" else "duplicate_visual"
            reason = "Přesný duplikát (SHA-256)" if match_type == "exact" else "Vizuálně shodná fotka (dHash)"
            # Při postupném dotřiďování (slučování) přeskočíme fotky, které už v cílovém archivu leží!
            if matched_orig.from_existing_dest and config.skip_already_in_dest:
                if config.pair_sidecars and sidecar_cache is not None:
                    for sc in sidecar_cache.find(meta.path):
                        claimed_sidecars.add(_norm_key(sc))
                plan.actions.append(
                    PlannedAction(
                        source=meta.path,
                        destination=None,
                        kind="skip",
                        file_size=meta.file_size,
                        date_source=meta.date_source,
                        capture_dt=meta.capture_dt,
                        location_label=loc_label,
                        original_ref=matched_orig.target_file,
                        reason="Již vytříděno v cíli – přeskočeno",
                    )
                )
            elif config.duplicate_action == "skip":
                if config.pair_sidecars and sidecar_cache is not None:
                    for sc in sidecar_cache.find(meta.path):
                        claimed_sidecars.add(_norm_key(sc))
                plan.actions.append(
                    PlannedAction(
                        source=meta.path,
                        destination=None,
                        kind="skip",
                        file_size=meta.file_size,
                        date_source=meta.date_source,
                        capture_dt=meta.capture_dt,
                        location_label=loc_label,
                        original_ref=matched_orig.target_file,
                        reason=f"{reason} – přeskočeno",
                    )
                )
            else:
                # KLÍČOVÉ PRAVIDLO: duplikát jde do stejné složky jako originál, do podsložky duplikáty
                dup_dir = matched_orig.target_folder / dup_folder_name
                existing_dup_cand = dup_dir / meta.path.name
                # Ochrana proti nekonečnému množení _1, _2 v podsložce duplikáty při opakovaném spuštění
                if str(existing_dup_cand).lower() not in reserved_paths and target_dir_cache.has_file(dup_dir, meta.path.name.lower()):
                    try:
                        if existing_dup_cand.stat().st_size == meta.file_size and compute_full_sha256(existing_dup_cand) == compute_full_sha256(meta.path):
                            if config.pair_sidecars and sidecar_cache is not None:
                                for sc in sidecar_cache.find(meta.path):
                                    claimed_sidecars.add(_norm_key(sc))
                            plan.actions.append(
                                PlannedAction(
                                    source=meta.path,
                                    destination=None,
                                    kind="skip",
                                    file_size=meta.file_size,
                                    date_source=meta.date_source,
                                    capture_dt=meta.capture_dt,
                                    location_label=loc_label,
                                    original_ref=existing_dup_cand,
                                    reason="Duplikát již v podsložce duplikáty existuje – přeskočeno",
                                )
                            )
                            continue
                    except OSError:
                        pass

                dest_path = _reserve_unique_path(dup_dir, meta.path.name, reserved_paths, target_dir_cache)
                sc_list = (
                    _plan_sidecars(meta.path, dest_path, claimed_sidecars, reserved_paths, is_move, sidecar_cache, target_dir_cache)
                    if config.pair_sidecars
                    else []
                )
                dup_reason = f"{reason} (+{len(sc_list)} sidecar)" if sc_list else reason
                plan.actions.append(
                    PlannedAction(
                        source=meta.path,
                        destination=dest_path,
                        kind=kind,
                        file_size=meta.file_size,
                        date_source=meta.date_source,
                        capture_dt=meta.capture_dt,
                        location_label=loc_label,
                        original_ref=matched_orig.target_file,
                        reason=dup_reason,
                        sidecars=sc_list,
                    )
                )
            continue

        # Originál — určíme jeho cílovou složku a případně přejmenovaný název
        special_cat = special_cat_by_path.get(meta.path)
        album_name = album_by_path.get(meta.path)
        event_cluster = clustered_event_by_path.get(meta.path)

        if special_cat == "screenshot":
            scr_root = sanitize_folder_name(config.screenshots_folder_name, "Screenshoty")
            rel_parts = (scr_root,) + format_time_parts(meta.capture_dt, config.time_format)
            tag_for_file = None
        elif special_cat == "chat":
            chat_root = sanitize_folder_name(config.chats_folder_name, "Zprávy_a_chaty")
            rel_parts = (chat_root,) + format_time_parts(meta.capture_dt, config.time_format)
            tag_for_file = None
        else:
            if album_name:
                rel_parts = compute_relative_folder_parts(meta.capture_dt, location, config, album_name=album_name)
                tag_for_file = album_name if config.album_mode == "filename_tag" else None
            else:
                rel_parts = compute_relative_folder_parts(meta.capture_dt, location, config, album_name=None)
                if event_cluster:
                    rel_parts = rel_parts + (sanitize_folder_name(event_cluster, "Událost"),)
                tag_for_file = None

            # #8 Volitelná hlavní složka Videa nahoře (Videa\2024\05\klip.mp4)
            if meta.is_video and config.separate_videos_mode == "root":
                rel_parts = (videos_folder_name,) + rel_parts

            # #9 Volitelná podsložka podle modelu fotoaparátu / telefonu
            if config.group_by_camera and meta.camera_label:
                cam_folder = sanitize_folder_name(meta.camera_label, "")
                if cam_folder and cam_folder.lower() not in {p.lower() for p in rel_parts}:
                    rel_parts = rel_parts + (cam_folder,)

        main_target_folder = config.dest_dir.joinpath(*rel_parts)
        sharp_score = sharpness_by_path.get(meta.path)
        is_blurry = (
            config.detect_blurry
            and not meta.is_video
            and special_cat is None
            and sharp_score is not None
            and sharp_score < float(config.blur_threshold)
        )
        is_burst_extra = config.separate_bursts and (meta.path in burst_extra_paths)

        if is_blurry:
            target_folder = main_target_folder / blurry_folder_name
            item_kind = "blurry"
            base_reason = f"Rozmazaná fotka (ostrost {sharp_score:.0f})"
        elif is_burst_extra:
            target_folder = main_target_folder / burst_folder_name
            item_kind = "burst"
            base_reason = "Sériový snímek (vedlejší záběr)"
        elif meta.is_video and special_cat is None and config.separate_videos_mode == "subfolder":
            target_folder = main_target_folder / videos_folder_name
            item_kind = "original"
            base_reason = "Video (v podsložce Videa)"
        elif meta.is_raw and special_cat is None and config.separate_raws:
            target_folder = main_target_folder / raws_folder_name
            item_kind = "original"
            base_reason = "RAW snímek (v podsložce RAW)"
        else:
            target_folder = main_target_folder
            item_kind = "original"
            if special_cat == "screenshot":
                base_reason = "Snímek obrazovky"
            elif special_cat == "chat":
                base_reason = "Obrázek/video z chatu"
            elif event_cluster and not album_name:
                base_reason = f"Originál ({event_cluster})"
            else:
                base_reason = "Originál"

        target_filename = format_target_filename(
            meta.path.name,
            meta.capture_dt,
            config.rename_mode,
            album_tag=tag_for_file,
            camera_label=meta.camera_label,
        )

        # Pokud třídíme na místě a soubor už přesně v té složce (a se stejným názvem) je, neduplikujme ho
        owner_root = owner_root_by_file.get(meta.path, config.source_dir)
        same_this_root = _norm_key(owner_root) == dest_key
        if same_this_root and _norm_key(meta.path.parent) == _norm_key(target_folder) and meta.path.name == target_filename:
            reserved_paths.add(str(meta.path).lower())
            if config.pair_sidecars and sidecar_cache is not None:
                for sc in sidecar_cache.find(meta.path):
                    claimed_sidecars.add(_norm_key(sc))
            dup_index.register_original(
                source_path=meta.path,
                target_folder=main_target_folder,
                target_file=meta.path,
                file_size=meta.file_size,
                is_video=meta.is_video,
                partial_hash=partial_h,
                full_hash=full_h,
                dhash=dhash,
            )
            plan.actions.append(
                PlannedAction(
                    source=meta.path,
                    destination=meta.path,
                    kind="in_place",
                    file_size=meta.file_size,
                    date_source=meta.date_source,
                    capture_dt=meta.capture_dt,
                    location_label=loc_label,
                    reason="Již ve správné složce",
                )
            )
            continue

        dest_path = _reserve_unique_path(target_folder, target_filename, reserved_paths, target_dir_cache)
        sc_list = (
            _plan_sidecars(meta.path, dest_path, claimed_sidecars, reserved_paths, is_move, sidecar_cache, target_dir_cache)
            if config.pair_sidecars
            else []
        )
        orig_reason = f"{base_reason} (+{len(sc_list)} sidecar)" if sc_list else base_reason
        dup_index.register_original(
            source_path=meta.path,
            target_folder=main_target_folder,
            target_file=dest_path,
            file_size=meta.file_size,
            is_video=meta.is_video,
            partial_hash=partial_h,
            full_hash=full_h,
            dhash=dhash,
        )
        plan.actions.append(
            PlannedAction(
                source=meta.path,
                destination=dest_path,
                kind=item_kind,
                file_size=meta.file_size,
                date_source=meta.date_source,
                capture_dt=meta.capture_dt,
                location_label=loc_label,
                reason=orig_reason,
                sidecars=sc_list,
            )
        )

    # 4) Ostatní soubory mimo fotky/videa (PDF, dokumenty…) -> do složky bokem se zachováním nadřazených složek
    if config.move_other_files and other_entries:
        other_root = config.dest_dir / other_folder_name
        total_other = len(other_entries)
        for idx, (of, ost) in enumerate(other_entries, start=1):
            if cancel_check and cancel_check():
                plan.cancelled = True
                return plan
            if progress_cb and (idx == 1 or idx % 20 == 0 or idx == total_other):
                progress_cb(idx, max(total_other, 1), f"Zařazuji ostatní soubory ({idx}/{total_other}): {of.name}")
            if detail_cb and (idx == 1 or idx % 10 == 0 or idx == total_other):
                detail_cb(
                    "Zařazování ostatních souborů (PDF, dokumenty…)",
                    idx,
                    max(total_other, 1),
                    f"{format_source_rel(of, config.source_dirs)}  [Ostatní]",
                    f"Cíl  →  {other_folder_name}",
                )

            # Nepřesouvat sidecar soubory ani již použité Google Takeout .json metadata (při kopírování)
            of_key = _norm_key(of)
            if of_key in claimed_sidecars:
                continue
            if not is_move and of_key in claimed_takeout_jsons:
                continue

            if ost is not None:
                sz = ost.st_size
            else:
                try:
                    sz = of.stat().st_size
                except OSError:
                    sz = 0

            owner_root = owner_root_by_file.get(of, config.source_dir)
            try:
                rel_parent = Path(os.path.abspath(str(of))).relative_to(Path(os.path.abspath(str(owner_root)))).parent
            except ValueError:
                rel_parent = Path(".")

            base_other = (
                other_root / sanitize_folder_name(owner_root.name, "Složka")
                if multi_sources and owner_root.name
                else other_root
            )
            target_dir = base_other / rel_parent if rel_parent != Path(".") else base_other
            existing_other = target_dir / of.name

            # Pokud třídíme na místě a ostatní soubor už leží přesně v Ostatní_soubory, necháme ho na místě
            if of_key == _norm_key(existing_other):
                reserved_paths.add(str(of).lower())
                plan.actions.append(
                    PlannedAction(
                        source=of,
                        destination=of,
                        kind="in_place",
                        file_size=sz,
                        date_source="—",
                        capture_dt=None,
                        location_label="",
                        reason="Již ve složce ostatních souborů",
                    )
                )
                plan.total_scanned += 1
                continue

            # Při slučování (merge) neduplikujeme 100% totožný PDF/DOC soubor jako dokument_1.pdf
            # (kontrolujeme jak cestu s prefixem složky při multi-source, tak přímou cestu v Ostatní_soubory)
            alt_dir = (other_root / rel_parent) if rel_parent != Path(".") else other_root
            alt_existing_other = alt_dir / of.name
            if config.scan_existing_dest and config.skip_already_in_dest:
                matched_existing_other: Optional[Path] = None
                for cand_dir, cand_other in ((target_dir, existing_other), (alt_dir, alt_existing_other)):
                    if str(cand_other).lower() in reserved_paths or not target_dir_cache.has_file(cand_dir, of.name.lower()):
                        continue
                    try:
                        if cand_other.stat().st_size == sz and compute_full_sha256(cand_other) == compute_full_sha256(of):
                            matched_existing_other = cand_other
                            break
                    except OSError:
                        pass
                if matched_existing_other is not None:
                    plan.actions.append(
                        PlannedAction(
                            source=of,
                            destination=None,
                            kind="skip",
                            file_size=sz,
                            date_source="—",
                            capture_dt=None,
                            location_label="",
                            original_ref=matched_existing_other,
                            reason="Ostatní soubor již v cíli existuje – přeskočeno",
                        )
                    )
                    plan.total_scanned += 1
                    continue

            dest_path = _reserve_unique_path(target_dir, of.name, reserved_paths, target_dir_cache)
            plan.actions.append(
                PlannedAction(
                    source=of,
                    destination=dest_path,
                    kind="other",
                    file_size=sz,
                    date_source="—",
                    capture_dt=None,
                    location_label="",
                    reason="Ostatní soubor (zachovaná struktura složek)",
                )
            )
            plan.total_scanned += 1

    return plan


def execute_sort_plan(
    plan: SortPlan,
    progress_cb: Optional[ProgressCallback] = None,
    cancel_check: Optional[CancelCheck] = None,
    detail_cb: Optional[DetailProgressCallback] = None,
) -> ExecutionResult:
    """Provede naplánované kopírování nebo přesun (u kopírování vícevláknově přes Win32 CopyFileW) a uloží žurnál Undo."""
    result = ExecutionResult()
    config = plan.config
    actionable = [a for a in plan.actions if a.kind in _ACTIONABLE_KINDS and a.destination]
    total = len(actionable)
    undo_records: List[Dict[str, str]] = []
    backup_files_created: List[str] = []
    backup_root = Path(os.path.abspath(str(config.backup_dest_dir))) if config.backup_dest_dir else None
    dest_root_abs = Path(os.path.abspath(str(config.dest_dir)))
    created_dirs: Set[str] = set()

    def _ensure_dir(folder: Path) -> None:
        dkey = _norm_key(folder)
        if dkey not in created_dirs:
            folder.mkdir(parents=True, exist_ok=True)
            created_dirs.add(dkey)

    # Předvytvoříme všechny unikátní cílové složky naráz (odpadají kontroly mkdir v každém kroku i zámky mezi vlákny)
    for act in actionable:
        assert act.destination is not None
        _ensure_dir(act.destination.parent)
        if backup_root is not None:
            try:
                rel_dir = Path(os.path.abspath(str(act.destination.parent))).relative_to(dest_root_abs)
                _ensure_dir(backup_root / rel_dir)
            except ValueError:
                pass
        for _, sc_dst in act.sidecars:
            _ensure_dir(sc_dst.parent)

    phase_title = "Přesouvání souborů" if config.operation == "move" else "Kopírování souborů"
    verb = "Přesouvám" if config.operation == "move" else "Kopíruji"
    is_move = config.operation == "move"
    ui_step = 1 if total <= 40 else max(5, total // 60)
    kind_names = {
        "original": "Originál",
        "duplicate_exact": "Duplikát",
        "duplicate_visual": "Vizuální duplikát",
        "other": "Ostatní soubor",
        "blurry": "Rozmazaná fotka",
        "corrupt": "Poškozený soubor",
        "burst": "Sériový snímek",
    }

    def _process_single_action(act: PlannedAction):
        assert act.destination is not None
        local_undo: List[Dict[str, str]] = []
        local_backups: List[str] = []
        local_errs: List[str] = []
        sc_cnt = 0
        bkp_cnt = 0

        def _backup_one(final_dest_file: Path) -> None:
            nonlocal bkp_cnt
            if backup_root is None:
                return
            try:
                final_abs = Path(os.path.abspath(str(final_dest_file)))
                rel = final_abs.relative_to(dest_root_abs)
                b_target = backup_root / rel
                if _norm_key(b_target) == _norm_key(final_abs):
                    return
                b_target.parent.mkdir(parents=True, exist_ok=True)
                _fast_copy_file(str(final_dest_file), str(b_target))
                local_backups.append(str(b_target))
                bkp_cnt += 1
            except Exception as b_exc:
                local_errs.append(f"Záloha {final_dest_file.name}: {b_exc}")

        try:
            if is_move:
                shutil.move(str(act.source), str(act.destination))
            else:
                _fast_copy_file(str(act.source), str(act.destination))
            local_undo.append({"source": str(act.source), "destination": str(act.destination)})
            _backup_one(act.destination)

            for sc_src, sc_dst in act.sidecars:
                try:
                    if not sc_src.exists():
                        continue
                    if is_move:
                        shutil.move(str(sc_src), str(sc_dst))
                    else:
                        _fast_copy_file(str(sc_src), str(sc_dst))
                    local_undo.append({"source": str(sc_src), "destination": str(sc_dst)})
                    sc_cnt += 1
                    _backup_one(sc_dst)
                except Exception as sc_exc:
                    local_errs.append(f"{sc_src.name}: {sc_exc}")
            return act, True, sc_cnt, bkp_cnt, local_undo, local_backups, local_errs
        except Exception as exc:
            local_errs.append(f"{act.source.name}: {exc}")
            return act, False, 0, 0, local_undo, local_backups, local_errs

    def _record_completed(
        idx_done: int,
        act: PlannedAction,
        ok: bool,
        sc_cnt: int,
        bkp_cnt: int,
        l_undo: List[Dict[str, str]],
        l_bkp: List[str],
        l_err: List[str],
    ) -> None:
        assert act.destination is not None
        if idx_done == 1 or idx_done % ui_step == 0 or idx_done == total:
            if progress_cb:
                progress_cb(idx_done, max(total, 1), f"{verb} ({idx_done}/{total}): {act.source.name}")
            if detail_cb:
                k_lbl = kind_names.get(act.kind, act.kind)
                src_rel = format_source_rel(act.source, config.source_dirs)
                dst_rel = _rel_display(act.destination, config.dest_dir)
                b_note = "  (+ 2. kopie do zálohy)" if backup_root is not None else ""
                detail_cb(
                    phase_title,
                    idx_done,
                    max(total, 1),
                    f"{src_rel}  [{k_lbl}]",
                    f"{verb} do  →  {dst_rel}{b_note}",
                )
        undo_records.extend(l_undo)
        backup_files_created.extend(l_bkp)
        result.errors.extend(l_err)
        result.sidecars_done += sc_cnt
        result.backups_done += bkp_cnt
        if ok:
            result.processed += 1
            if act.kind == "original":
                result.originals_done += 1
            elif act.kind == "other":
                result.others_done += 1
            elif act.kind == "blurry":
                result.blurry_done += 1
            elif act.kind == "corrupt":
                result.corrupt_done += 1
            elif act.kind == "burst":
                result.burst_done += 1
            else:
                result.duplicates_done += 1

    # U kopírování většího počtu souborů paralelizujeme I/O přes vlákna (na NVMe/SSD výrazně snižuje latenci NTFS operací)
    if not is_move and total >= 8:
        with ThreadPoolExecutor(max_workers=_COPY_THREADS) as copy_pool:
            futs = [copy_pool.submit(_process_single_action, act) for act in actionable]
            done_i = 0
            for fut in as_completed(futs):
                if cancel_check and cancel_check():
                    copy_pool.shutdown(wait=False, cancel_futures=True)
                    result.cancelled = True
                    break
                act_r, ok_r, sc_r, bkp_r, u_r, b_r, e_r = fut.result()
                done_i += 1
                _record_completed(done_i, act_r, ok_r, sc_r, bkp_r, u_r, b_r, e_r)
    else:
        for i, act in enumerate(actionable, start=1):
            if cancel_check and cancel_check():
                result.cancelled = True
                break
            act_r, ok_r, sc_r, bkp_r, u_r, b_r, e_r = _process_single_action(act)
            _record_completed(i, act_r, ok_r, sc_r, bkp_r, u_r, b_r, e_r)

    result.skipped = plan.skipped_count

    # Volitelně smazat vyprázdněné podsložky ve všech zdrojových složkách po přesunu
    if is_move and config.remove_empty_source_dirs and not result.cancelled:
        for sdir in config.source_dirs:
            _cleanup_empty_dirs(sdir, keep_root=True)

    # Uložení Undo žurnálu
    if undo_records:
        try:
            _ensure_dir(config.dest_dir)
            journal_path = config.dest_dir / UNDO_FILENAME
            payload = {
                "timestamp": datetime.now().isoformat(timespec="seconds"),
                "operation": config.operation,
                "source_dir": str(config.source_dir),
                "source_dirs": [str(p) for p in config.source_dirs],
                "dest_dir": str(config.dest_dir),
                "backup_dest_dir": str(config.backup_dest_dir) if config.backup_dest_dir else "",
                "backup_files": backup_files_created,
                "records": undo_records,
            }
            journal_path.write_text(json.dumps(payload, ensure_ascii=False, indent=2), encoding="utf-8")
            result.undo_journal_path = journal_path
        except Exception:
            pass

    return result


def undo_last_run(journal_path: Path) -> Tuple[int, List[str]]:
    """Vrátí poslední akci podle uloženého žurnálu (včetně případné 2. záložní kopie)."""
    if not journal_path.exists():
        return 0, ["Žurnál poslední akce nebyl nalezen."]

    data = json.loads(journal_path.read_text(encoding="utf-8"))
    operation = data.get("operation", "copy")
    records = data.get("records", [])
    backup_files = data.get("backup_files", [])
    backup_dest_str = data.get("backup_dest_dir", "")
    dest_dir = Path(data.get("dest_dir", journal_path.parent))

    reverted = 0
    errors: List[str] = []

    # Odstraníme 2. záložní kopie vytvořené při posledním běhu
    for bf_str in reversed(backup_files):
        bf = Path(bf_str)
        try:
            if bf.exists():
                bf.unlink()
        except Exception as exc:
            errors.append(f"Záloha {bf.name}: {exc}")

    for rec in reversed(records):
        src = Path(rec["source"])
        dst = Path(rec["destination"])
        try:
            if operation == "move":
                if dst.exists():
                    src.parent.mkdir(parents=True, exist_ok=True)
                    shutil.move(str(dst), str(src))
                    reverted += 1
            else:
                # U kopírování smažeme kopii v cíli jen pokud originál stále existuje
                if dst.exists() and src.exists():
                    dst.unlink()
                    reverted += 1
        except Exception as exc:
            errors.append(f"{dst.name}: {exc}")

    try:
        journal_path.unlink(missing_ok=True)
    except Exception:
        pass

    _cleanup_empty_dirs(dest_dir, keep_root=True)
    if backup_dest_str:
        _cleanup_empty_dirs(Path(backup_dest_str), keep_root=True)
    return reverted, errors


def _cleanup_empty_dirs(root: Path, keep_root: bool = True) -> None:
    if not root.exists():
        return
    for dirpath, dirnames, filenames in os.walk(root, topdown=False):
        current = Path(dirpath)
        if keep_root and current.resolve() == root.resolve():
            continue
        try:
            if not any(current.iterdir()):
                current.rmdir()
        except OSError:
            pass


def export_plan_to_csv(plan: SortPlan, csv_path: Path) -> None:
    """Exportuje plán/výsledky do CSV s UTF-8 BOM (správná česká diakritika v Excelu)."""
    with open(csv_path, "w", encoding="utf-8-sig", newline="") as f:
        writer = csv.writer(f, delimiter=";")
        writer.writerow([
            "Typ",
            "Zdrojový soubor",
            "Cílový soubor",
            "Zdroj data",
            "Datum pořízení",
            "Poloha",
            "Velikost (B)",
            "Poznámka",
            "Původní originál",
        ])
        for a in plan.actions:
            writer.writerow([
                a.kind,
                str(a.source),
                str(a.destination) if a.destination else "",
                a.date_source,
                a.capture_dt.strftime("%Y-%m-%d %H:%M:%S") if a.capture_dt else "",
                a.location_label,
                a.file_size,
                a.reason,
                str(a.original_ref) if a.original_ref else "",
            ])
