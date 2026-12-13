"""Extrakce EXIF, GPS a datumu z fotek, RAW i videí."""

from __future__ import annotations

import json
import os
import re
import struct
from dataclasses import dataclass
from datetime import datetime, timedelta, timezone
from pathlib import Path
from typing import Any, Optional, Tuple

from PIL import ExifTags, Image

try:
    import pillow_heif

    pillow_heif.register_heif_opener()
    HEIF_AVAILABLE = True
except Exception:
    HEIF_AVAILABLE = False


RAW_PHOTO_EXTENSIONS = {
    ".cr2",
    ".cr3",
    ".nef",
    ".arw",
    ".dng",
    ".orf",
    ".rw2",
    ".pef",
    ".srw",
}

PHOTO_EXTENSIONS = {
    ".jpg",
    ".jpeg",
    ".png",
    ".webp",
    ".tif",
    ".tiff",
    ".bmp",
    ".gif",
    ".heic",
    ".heif",
    *RAW_PHOTO_EXTENSIONS,
}

VIDEO_EXTENSIONS = {
    ".mp4",
    ".mov",
    ".m4v",
    ".avi",
    ".mkv",
    ".3gp",
    ".wmv",
    ".mts",
    ".m2ts",
}

SIDECAR_EXTENSIONS = {
    ".xmp",
    ".aae",
}


def find_sidecars_for_media(media_path: Path) -> list[Path]:
    """Najde párové sidecar soubory (.xmp, .aae) ve stejné složce jako fotka/video.

    Podporuje oba standardy:
    - stejný základ názvu: IMG_1234.CR2 -> IMG_1234.xmp / IMG_1234.AAE
    - celý název + přípona: IMG_1234.CR2 -> IMG_1234.CR2.xmp
    """
    parent = media_path.parent
    stem_lower = media_path.stem.lower()
    name_lower = media_path.name.lower()
    found: list[Path] = []
    try:
        with os.scandir(parent) as it:
            for entry in it:
                ename_lower = entry.name.lower()
                dot = ename_lower.rfind(".")
                if dot <= 0 or ename_lower[dot:] not in SIDECAR_EXTENSIONS:
                    continue
                e_stem = ename_lower[:dot]
                if (e_stem == stem_lower or e_stem == name_lower) and entry.is_file():
                    found.append(Path(entry.path))
    except OSError:
        pass
    if len(found) > 1:
        found.sort(key=lambda p: p.name.lower())
    return found

EXIF_IFD_TAG = 0x8769
GPS_IFD_TAG = 0x8825

TAG_MAKE = 271
TAG_MODEL = 272
TAG_SOFTWARE = 305
TAG_DATETIME = 306
TAG_DATETIME_ORIGINAL = 36867
TAG_DATETIME_DIGITIZED = 36868
TAG_USER_COMMENT = 37510

# Vzory datumu v názvech souborů (mobily, WhatsApp, snímky obrazovky, foťáky)
_FILENAME_PATTERNS = [
    # YYYY-MM-DD HH.MM.SS / YYYY_MM_DD_HH_MM_SS
    re.compile(
        r"(?<!\d)(19\d{2}|20\d{2})[-_.]?(0[1-9]|1[0-2])[-_.]?(0[1-9]|[12]\d|3[01])"
        r"[-_ T]([01]\d|2[0-3])[-_.:]?([0-5]\d)[-_.:]?([0-5]\d)(?!\d)"
    ),
    # WhatsApp: IMG-20240514-WA0001 / VID-20240514-WA0002
    re.compile(
        r"(?:IMG|VID|PTT|AUD)-(19\d{2}|20\d{2})(0[1-9]|1[0-2])(0[1-9]|[12]\d|3[01])-WA",
        re.IGNORECASE,
    ),
    # YYYY-MM-DD nebo YYYY_MM_DD
    re.compile(
        r"(?<!\d)(19\d{2}|20\d{2})[-_.](0[1-9]|1[0-2])[-_.](0[1-9]|[12]\d|3[01])(?!\d)"
    ),
    # Samostatné YYYYMMDD (např. 20240514_001.jpg)
    re.compile(
        r"(?<!\d)(19\d{2}|20\d{2})(0[1-9]|1[0-2])(0[1-9]|[12]\d|3[01])(?!\d)"
    ),
]

_ISO6709_RE = re.compile(rb"([+-]\d{2}(?:\.\d+)?)([+-]\d{3}(?:\.\d+)?)")


@dataclass
class MediaMetadata:
    path: Path
    is_video: bool
    file_size: int
    capture_dt: Optional[datetime]
    date_source: str
    gps: Optional[Tuple[float, float]] = None
    width: int = 0
    height: int = 0
    camera_make: str = ""
    camera_model: str = ""
    software: str = ""
    user_comment: str = ""
    takeout_json: Optional[Path] = None

    @property
    def is_raw(self) -> bool:
        return self.path.suffix.lower() in RAW_PHOTO_EXTENSIONS

    @property
    def pixel_count(self) -> int:
        return self.width * self.height

    @property
    def camera_label(self) -> str:
        make = self.camera_make.strip()
        model = self.camera_model.strip()
        if make and model:
            if model.lower().startswith(make.lower()):
                return model
            return f"{make} {model}"
        return model or make


def is_supported_media(path: Path, include_videos: bool = True) -> bool:
    ext = path.suffix.lower()
    if ext in PHOTO_EXTENSIONS:
        return True
    if include_videos and ext in VIDEO_EXTENSIONS:
        return True
    return False


def _parse_exif_datetime(raw: Any) -> Optional[datetime]:
    if not raw:
        return None
    if isinstance(raw, bytes):
        raw = raw.decode("ascii", errors="ignore")
    text = str(raw).strip().replace("\x00", "")
    if not text or text.startswith("0000"):
        return None
    for fmt in (
        "%Y:%m:%d %H:%M:%S",
        "%Y-%m-%d %H:%M:%S",
        "%Y:%m:%d %H:%M:%S%z",
        "%Y-%m-%dT%H:%M:%S",
        "%Y:%m:%d",
    ):
        try:
            dt = datetime.strptime(text[:19], fmt[: len(fmt)])
            if 1970 <= dt.year <= 2100:
                return dt.replace(tzinfo=None)
        except ValueError:
            continue
    return None


def _to_float(val: Any) -> Optional[float]:
    try:
        if isinstance(val, tuple) and len(val) == 2:
            num, den = val
            return float(num) / float(den) if den else None
        return float(val)
    except Exception:
        return None


def _dms_to_decimal(dms: Any, ref: Any) -> Optional[float]:
    if not dms or len(dms) < 3:
        return None
    deg = _to_float(dms[0])
    minutes = _to_float(dms[1])
    seconds = _to_float(dms[2])
    if deg is None or minutes is None or seconds is None:
        return None
    dec = deg + (minutes / 60.0) + (seconds / 3600.0)
    if isinstance(ref, bytes):
        ref = ref.decode("ascii", errors="ignore")
    ref_str = str(ref or "").strip().upper()
    if ref_str in ("S", "W"):
        dec = -abs(dec)
    return dec


def _extract_gps_from_ifd(gps_ifd: dict) -> Optional[Tuple[float, float]]:
    if not gps_ifd:
        return None
    # GPS tag IDs: 1=LatRef, 2=Lat, 3=LonRef, 4=Lon
    lat_ref = gps_ifd.get(1) or gps_ifd.get("GPSLatitudeRef")
    lat_dms = gps_ifd.get(2) or gps_ifd.get("GPSLatitude")
    lon_ref = gps_ifd.get(3) or gps_ifd.get("GPSLongitudeRef")
    lon_dms = gps_ifd.get(4) or gps_ifd.get("GPSLongitude")
    lat = _dms_to_decimal(lat_dms, lat_ref)
    lon = _dms_to_decimal(lon_dms, lon_ref)
    if lat is None or lon is None:
        return None
    if -90.0 <= lat <= 90.0 and -180.0 <= lon <= 180.0 and not (lat == 0.0 and lon == 0.0):
        return (lat, lon)
    return None


def _clean_exif_str(val: Any) -> str:
    if not val:
        return ""
    if isinstance(val, bytes):
        # EXIF UserComment mívá 8bajtový prefix kódování (ASCII\0\0\0 nebo UNICODE\0)
        if val.startswith(b"ASCII\x00\x00\x00"):
            val = val[8:]
        elif val.startswith(b"UNICODE\x00"):
            return val[8:].decode("utf-16", errors="ignore").replace("\x00", "").strip()
        val = val.decode("utf-8", errors="ignore")
    return str(val).replace("\x00", "").strip()


def parse_pillow_exif(
    exif: Any,
) -> Tuple[Optional[datetime], Optional[Tuple[float, float]], str, str, str, str, int]:
    """Rozparsuje již načtený Pillow EXIF objekt (vrací dt, gps, make, model, software, user_comment, orientation)."""
    dt: Optional[datetime] = None
    gps: Optional[Tuple[float, float]] = None
    make, model, software, user_comment = "", "", "", ""
    orientation = 1

    if not exif:
        return dt, gps, make, model, software, user_comment, orientation

    try:
        orientation = int(exif.get(274, 1) or 1)
    except Exception:
        orientation = 1

    make = _clean_exif_str(exif.get(TAG_MAKE))
    model = _clean_exif_str(exif.get(TAG_MODEL))
    software = _clean_exif_str(exif.get(TAG_SOFTWARE))

    exif_ifd = {}
    try:
        exif_ifd = exif.get_ifd(EXIF_IFD_TAG) or {}
    except Exception:
        pass

    user_comment = _clean_exif_str(exif_ifd.get(TAG_USER_COMMENT))

    for candidate in (
        exif_ifd.get(TAG_DATETIME_ORIGINAL),
        exif_ifd.get(TAG_DATETIME_DIGITIZED),
        exif.get(TAG_DATETIME_ORIGINAL),
        exif.get(TAG_DATETIME_DIGITIZED),
        exif.get(TAG_DATETIME),
    ):
        dt = _parse_exif_datetime(candidate)
        if dt:
            break

    gps_ifd = {}
    try:
        gps_ifd = exif.get_ifd(GPS_IFD_TAG) or {}
    except Exception:
        pass
    if not gps_ifd:
        raw_gps = exif.get(GPS_IFD_TAG)
        if isinstance(raw_gps, dict):
            gps_ifd = raw_gps
    gps = _extract_gps_from_ifd(gps_ifd)
    return dt, gps, make, model, software, user_comment, orientation


def _extract_via_pillow(
    path: Path,
) -> Tuple[Optional[datetime], Optional[Tuple[float, float]], int, int, str, str, str, str]:
    dt: Optional[datetime] = None
    gps: Optional[Tuple[float, float]] = None
    width, height = 0, 0
    make, model, software, user_comment = "", "", "", ""

    try:
        with Image.open(path) as img:
            width, height = img.size
            dt, gps, make, model, software, user_comment, _ = parse_pillow_exif(img.getexif())
    except Exception:
        pass

    return dt, gps, width, height, make, model, software, user_comment


def _parse_tiff_exif_raw(data: bytes) -> Tuple[Optional[datetime], Optional[Tuple[float, float]]]:
    """Jednoduchý čistě lokální parser TIFF/EXIF hlavičky (záložní pro RAW soubory)."""
    if len(data) < 16:
        return None, None
    byte_order = data[:2]
    if byte_order == b"II":
        endian = "<"
    elif byte_order == b"MM":
        endian = ">"
    else:
        return None, None

    try:
        ifd0_offset = struct.unpack(endian + "I", data[4:8])[0]
    except struct.error:
        return None, None

    def read_ifd(offset: int) -> dict:
        result = {}
        if offset <= 0 or offset + 2 > len(data):
            return result
        try:
            count = struct.unpack(endian + "H", data[offset : offset + 2])[0]
        except struct.error:
            return result
        pos = offset + 2
        type_sizes = {1: 1, 2: 1, 3: 2, 4: 4, 5: 8, 7: 1, 9: 4, 10: 8}
        for _ in range(min(count, 200)):
            if pos + 12 > len(data):
                break
            tag, typ, cnt, val_off = struct.unpack(endian + "HHII", data[pos : pos + 12])
            size = type_sizes.get(typ, 1) * cnt
            if size <= 4:
                raw_val = data[pos + 8 : pos + 8 + size]
            else:
                if val_off + size > len(data):
                    pos += 12
                    continue
                raw_val = data[val_off : val_off + size]

            if typ == 2:  # ASCII
                result[tag] = raw_val.decode("ascii", errors="ignore").rstrip("\x00")
            elif typ == 4 and cnt == 1:
                result[tag] = struct.unpack(endian + "I", raw_val[:4])[0]
            elif typ == 5:  # RATIONAL
                vals = []
                for i in range(cnt):
                    num, den = struct.unpack(endian + "II", raw_val[i * 8 : (i + 1) * 8])
                    vals.append((num, den))
                result[tag] = vals[0] if cnt == 1 else tuple(vals)
            pos += 12
        return result

    ifd0 = read_ifd(ifd0_offset)
    exif_ifd = read_ifd(ifd0[EXIF_IFD_TAG]) if isinstance(ifd0.get(EXIF_IFD_TAG), int) else {}
    gps_ifd = read_ifd(ifd0[GPS_IFD_TAG]) if isinstance(ifd0.get(GPS_IFD_TAG), int) else {}

    dt = None
    for candidate in (
        exif_ifd.get(TAG_DATETIME_ORIGINAL),
        exif_ifd.get(TAG_DATETIME_DIGITIZED),
        ifd0.get(TAG_DATETIME),
    ):
        dt = _parse_exif_datetime(candidate)
        if dt:
            break

    gps = _extract_gps_from_ifd(gps_ifd)
    return dt, gps


def _extract_raw_photo_fallback(path: Path) -> Tuple[Optional[datetime], Optional[Tuple[float, float]]]:
    try:
        with open(path, "rb") as f:
            head = f.read(256 * 1024)
        if head[:2] in (b"II", b"MM"):
            return _parse_tiff_exif_raw(head)
        idx = head.find(b"Exif\x00\x00")
        if idx != -1:
            return _parse_tiff_exif_raw(head[idx + 6 :])
    except Exception:
        pass
    return None, None


def _extract_mp4_mov_metadata(path: Path) -> Tuple[Optional[datetime], Optional[Tuple[float, float]]]:
    """Čte datum (mvhd) a GPS (ISO 6709 ©xyz) z MP4/MOV/3GP videí lokálně."""
    dt: Optional[datetime] = None
    gps: Optional[Tuple[float, float]] = None
    try:
        file_size = path.stat().st_size
        with open(path, "rb") as f:
            # Najdeme moov atom (může být na začátku nebo na konci souboru)
            pos = 0
            moov_data = b""
            while pos + 8 <= file_size:
                f.seek(pos)
                header = f.read(8)
                if len(header) < 8:
                    break
                atom_size, atom_type = struct.unpack(">I4s", header)
                if atom_size == 1:
                    ext = f.read(8)
                    if len(ext) < 8:
                        break
                    atom_size = struct.unpack(">Q", ext)[0]
                elif atom_size == 0:
                    atom_size = file_size - pos

                if atom_size < 8:
                    break

                if atom_type == b"moov":
                    read_len = min(atom_size, 2 * 1024 * 1024)
                    moov_data = f.read(read_len)
                    break
                pos += atom_size

        if moov_data:
            # 1) mvhd creation_time (sekundy od 1904-01-01 UTC)
            mvhd_idx = moov_data.find(b"mvhd")
            if mvhd_idx != -1 and mvhd_idx + 16 < len(moov_data):
                version = moov_data[mvhd_idx + 4]
                if version == 0:
                    creation_secs = struct.unpack(">I", moov_data[mvhd_idx + 8 : mvhd_idx + 12])[0]
                elif version == 1 and mvhd_idx + 24 < len(moov_data):
                    creation_secs = struct.unpack(">Q", moov_data[mvhd_idx + 8 : mvhd_idx + 16])[0]
                else:
                    creation_secs = 0
                if creation_secs > 2_082_844_800:  # > 1970-01-01
                    epoch_1904 = datetime(1904, 1, 1, tzinfo=timezone.utc)
                    utc_dt = epoch_1904 + timedelta(seconds=creation_secs)
                    local_dt = utc_dt.astimezone().replace(tzinfo=None)
                    if 1970 <= local_dt.year <= 2100:
                        dt = local_dt

            # 2) ISO 6709 GPS (©xyz nebo com.apple.quicktime.location.ISO6709)
            xyz_idx = moov_data.find(b"\xa9xyz")
            search_slice = moov_data[xyz_idx : xyz_idx + 128] if xyz_idx != -1 else moov_data
            match = _ISO6709_RE.search(search_slice)
            if match:
                lat = float(match.group(1))
                lon = float(match.group(2))
                if -90.0 <= lat <= 90.0 and -180.0 <= lon <= 180.0 and not (lat == 0.0 and lon == 0.0):
                    gps = (lat, lon)
    except Exception:
        pass
    return dt, gps


def parse_date_from_filename(filename: str) -> Optional[datetime]:
    for idx, pattern in enumerate(_FILENAME_PATTERNS):
        m = pattern.search(filename)
        if not m:
            continue
        try:
            groups = [int(g) for g in m.groups()]
            if len(groups) == 6:
                dt = datetime(groups[0], groups[1], groups[2], groups[3], groups[4], groups[5])
            else:
                dt = datetime(groups[0], groups[1], groups[2])
            if 1970 <= dt.year <= 2100:
                return dt
        except ValueError:
            continue
    return None


_EDITED_SUFFIX_RE = re.compile(r"[-_](?:edited|upraveno|edit)$", re.IGNORECASE)


def find_google_takeout_json(media_path: Path) -> Optional[Path]:
    """Najde párový Google Takeout .json metadata soubor (pokud ve stejné složce existuje)."""
    parent = media_path.parent
    name = media_path.name
    stem = media_path.stem
    candidates = [
        parent / f"{name}.json",
        parent / f"{name}.supplemental-metadata.json",
        parent / f"{stem}.json",
    ]
    clean_stem = _EDITED_SUFFIX_RE.sub("", stem)
    if clean_stem != stem:
        candidates.append(parent / f"{clean_stem}{media_path.suffix}.json")
        candidates.append(parent / f"{clean_stem}.json")

    for cand in candidates:
        try:
            if cand.is_file():
                return cand
        except OSError:
            continue
    return None


def parse_google_takeout_json(json_path: Path) -> Tuple[Optional[datetime], Optional[Tuple[float, float]], bool]:
    """Přečte datum pořízení (photoTakenTime) a GPS (geoData) z Google Takeout JSONu.

    Vrací (dt, gps, je_skutecne_takeout_json).
    """
    try:
        if json_path.stat().st_size > 256 * 1024:
            return None, None, False
        data = json.loads(json_path.read_text(encoding="utf-8", errors="ignore"))
    except Exception:
        return None, None, False

    if not isinstance(data, dict):
        return None, None, False

    is_takeout = ("photoTakenTime" in data) or ("geoData" in data) or ("geoDataExif" in data)
    if not is_takeout:
        return None, None, False

    dt: Optional[datetime] = None
    for time_key in ("photoTakenTime", "creationTime"):
        t_obj = data.get(time_key)
        if isinstance(t_obj, dict) and t_obj.get("timestamp"):
            try:
                ts = int(t_obj["timestamp"])
                cand_dt = datetime.fromtimestamp(ts)
                if 1970 <= cand_dt.year <= 2100:
                    dt = cand_dt
                    break
            except Exception:
                continue

    gps: Optional[Tuple[float, float]] = None
    for geo_key in ("geoData", "geoDataExif"):
        g_obj = data.get(geo_key)
        if isinstance(g_obj, dict):
            try:
                lat = float(g_obj.get("latitude", 0.0) or 0.0)
                lon = float(g_obj.get("longitude", 0.0) or 0.0)
                if -90.0 <= lat <= 90.0 and -180.0 <= lon <= 180.0 and not (abs(lat) < 1e-6 and abs(lon) < 1e-6):
                    gps = (lat, lon)
                    break
            except Exception:
                continue

    return dt, gps, True


def finalize_metadata_fallbacks(
    path: Path,
    is_video: bool,
    file_size: int,
    mtime: Optional[float],
    dt: Optional[datetime],
    date_source: str,
    gps: Optional[Tuple[float, float]],
    width: int,
    height: int,
    make: str,
    model: str,
    software: str,
    user_comment: str,
    use_mtime_fallback: bool = True,
    use_takeout_json: bool = True,
    takeout_json_cand: Optional[Path] = None,
    check_disk_for_takeout: bool = True,
) -> MediaMetadata:
    """Doplní chybějící datum/GPS z Google Takeout JSONu, názvu souboru nebo mtime."""
    matched_takeout: Optional[Path] = None
    if use_takeout_json:
        j_cand = takeout_json_cand
        if j_cand is None and check_disk_for_takeout and (dt is None or gps is None):
            j_cand = find_google_takeout_json(path)
        if j_cand is not None:
            tk_dt, tk_gps, is_tk = parse_google_takeout_json(j_cand)
            if is_tk:
                matched_takeout = j_cand
                if dt is None and tk_dt is not None:
                    dt = tk_dt
                    date_source = "Google Takeout"
                if gps is None and tk_gps is not None:
                    gps = tk_gps

    if dt is None:
        fn_dt = parse_date_from_filename(path.name)
        if fn_dt is not None:
            dt = fn_dt
            date_source = "Název souboru"

    if dt is None and use_mtime_fallback and mtime is not None:
        try:
            dt = datetime.fromtimestamp(mtime)
            date_source = "Datum souboru"
        except Exception:
            pass

    return MediaMetadata(
        path=path,
        is_video=is_video,
        file_size=file_size,
        capture_dt=dt,
        date_source=date_source,
        gps=gps,
        width=width,
        height=height,
        camera_make=make,
        camera_model=model,
        software=software,
        user_comment=user_comment,
        takeout_json=matched_takeout,
    )


def extract_metadata(
    path: Path,
    use_mtime_fallback: bool = True,
    known_stat: Optional[os.stat_result] = None,
    use_takeout_json: bool = True,
    takeout_json_cand: Optional[Path] = None,
    check_disk_for_takeout: bool = True,
) -> MediaMetadata:
    ext = path.suffix.lower()
    is_video = ext in VIDEO_EXTENSIONS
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

    if is_video:
        if ext in (".mp4", ".mov", ".m4v", ".3gp"):
            dt, gps = _extract_mp4_mov_metadata(path)
            if dt:
                date_source = "Video"
    else:
        dt, gps, width, height, make, model, software, user_comment = _extract_via_pillow(path)
        if dt:
            date_source = "EXIF"
        # Záložní binární parser TIFF/EXIF spouštíme jen u RAW formátů, které Pillow neotevřel (width == 0)
        if width == 0 and (dt is None or gps is None):
            raw_dt, raw_gps = _extract_raw_photo_fallback(path)
            if dt is None and raw_dt is not None:
                dt = raw_dt
                date_source = "EXIF"
            if gps is None and raw_gps is not None:
                gps = raw_gps

    return finalize_metadata_fallbacks(
        path=path,
        is_video=is_video,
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
