"""Pravidlové rozpoznání specifických názvů složek (události/alba) od obecných složek."""

from __future__ import annotations

import re
import unicodedata
from pathlib import Path
from typing import List, Optional

from .geocoder import sanitize_folder_name


def _strip_accents(text: str) -> str:
    nfkd = unicodedata.normalize("NFKD", text)
    return "".join(ch for ch in nfkd if not unicodedata.combining(ch))


# Obecné / technické názvy složek (bez diakritiky, malými písmeny), které nepředstavují název události
_GENERIC_FOLDER_NAMES = {
    # Česky
    "foto",
    "fotka",
    "fotky",
    "fotografie",
    "obrazek",
    "obrazky",
    "videa",
    "video",
    "mobil",
    "telefon",
    "zaloha",
    "zalohy",
    "stazene",
    "stazene soubory",
    "nova slozka",
    "ostatni",
    "ostatni soubory",
    "ruzne",
    "smes",
    "vse",
    "vsechno",
    "trideni",
    "roztrizene",
    "neroztrizene",
    "duplikaty",
    "kamera",
    "fotak",
    "archiv",
    "sd karta",
    "karta",
    "pametova karta",
    "flashka",
    "usb",
    "disk",
    "plocha",
    "snimky obrazovky",
    "snimek obrazovky",
    "upraveno",
    "upravene",
    "originaly",
    "bez polohy",
    "bez data",
    "zdroj",
    "vstup",
    "cil",
    "vystup",
    "nove",
    "ke zpracovani",
    "rozmazane",
    "serie",
    "poskozene",
    "screenshoty",
    "zpravy a chaty",
    # Anglicky / systémy / mobily / aplikace
    "source",
    "input",
    "dcim",
    "camera",
    "camera roll",
    "pictures",
    "photos",
    "photo",
    "images",
    "image",
    "media",
    "videos",
    "movies",
    "download",
    "downloads",
    "backup",
    "backups",
    "import",
    "imports",
    "export",
    "exports",
    "phone",
    "iphone",
    "ipad",
    "android",
    "samsung",
    "xiaomi",
    "redmi",
    "huawei",
    "honor",
    "motorola",
    "nokia",
    "sony",
    "canon",
    "nikon",
    "fuji",
    "fujifilm",
    "olympus",
    "panasonic",
    "lumix",
    "gopro",
    "dji",
    "pixel",
    "apple",
    "sdcard",
    "storage",
    "internal storage",
    "external storage",
    "new folder",
    "untitled",
    "untitled folder",
    "misc",
    "other",
    "others",
    "temp",
    "tmp",
    "all",
    "desktop",
    "documents",
    "whatsapp",
    "whatsapp images",
    "whatsapp video",
    "whatsapp animated gifs",
    "whatsapp documents",
    "messenger",
    "facebook",
    "instagram",
    "telegram",
    "viber",
    "signal",
    "snapchat",
    "tiktok",
    "screenshots",
    "screenshot",
    "screenrecorder",
    "screen recordings",
    "saved pictures",
    "icloud",
    "icloud photos",
    "google photos",
    "fotky google",
    "onedrive",
    "dropbox",
    "raw",
    "jpg",
    "jpeg",
    "heic",
    "png",
    "mp4",
    "edited",
    "originals",
    "burst",
    "live",
}

_MONTH_WORDS = {
    "leden", "unor", "brezen", "duben", "kveten", "cerven",
    "cervenec", "srpen", "zari", "rijen", "listopad", "prosinec",
    "january", "february", "march", "april", "may", "june",
    "july", "august", "september", "october", "november", "december",
    "jan", "feb", "mar", "apr", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
}

# Např. 100APPLE, 101ANDRO, 100CANON, 102_PANA, 100MSDCF
_CAMERA_DIR_RE = re.compile(r"^\d{3}[a-z0-9_-]{2,10}$", re.IGNORECASE)

# Čistě čísla a datumové složky: 2024, 05, 2024-05, 2024_05_14, 14.05.2024, 20240514
_PURE_NUM_OR_DATE_RE = re.compile(
    r"^(?:"
    r"\d{1,8}"
    r"|(?:19|20)\d{2}[-_.\s]+(?:0?[1-9]|1[0-2])(?:[-_.\s]+(?:0?[1-9]|[12]\d|3[01]))?"
    r"|(?:0?[1-9]|[12]\d|3[01])[-_.\s]+(?:0?[1-9]|1[0-2])[-_.\s]+(?:19|20)\d{2}"
    r")$"
)

# Koncové číslování kopií složek: "Nová složka (2)" -> "Nová složka", "Záloha 2" -> "Záloha"
_TRAILING_COPY_NUM_RE = re.compile(r"[\s_-]*(?:\(\d+\)|\d{1,4})$")


def is_generic_folder_name(folder_name: str) -> bool:
    """Vrátí True, pokud je název složky obecný/technický/datumový a nemá se zachovávat jako událost."""
    raw = (folder_name or "").strip()
    if not raw or len(raw) <= 1:
        return True

    if _CAMERA_DIR_RE.match(raw) or _PURE_NUM_OR_DATE_RE.match(raw):
        return True

    # Normalizace bez diakritiky a bez oddělovačů
    norm = _strip_accents(raw).lower()
    norm_spaces = re.sub(r"[-_.]+", " ", norm)
    norm_spaces = re.sub(r"\s+", " ", norm_spaces).strip()

    if norm_spaces in _GENERIC_FOLDER_NAMES:
        return True

    # Kontrola po odříznutí koncového čísla/roku, např. "Zaloha 2024", "Nova slozka (2)", "Mobil_1"
    stripped = _TRAILING_COPY_NUM_RE.sub("", norm_spaces).strip()
    if stripped in _GENERIC_FOLDER_NAMES:
        return True

    # Čistě kalendářní složky nebo složeniny výhradně z obecných slov (např. "Záloha_Mobil", "Fotky 2024", "05 - Květen")
    tokens = [t for t in norm_spaces.split(" ") if t]
    if tokens and all(t.isdigit() or t in _MONTH_WORDS or t in _GENERIC_FOLDER_NAMES for t in tokens):
        return True

    return False


def extract_specific_album_name(
    file_path: Path,
    source_root: Path,
    include_root_name: bool = True,
) -> Optional[str]:
    """Vytáhne specifický název události/alba z nadřazených složek souboru.

    Obecné složky (DCIM, Záloha, Mobil, Obrázky, 2024, 05 - Květen…) automaticky odfiltruje.
    Pokud uživatel vybral přímo pojmenovanou složku události (např. D:\\Svatba), zachová i její název.
    """
    try:
        rel_parent = file_path.resolve().relative_to(source_root.resolve()).parent
    except ValueError:
        return None

    candidate_parts: List[str] = []
    if include_root_name and source_root.name:
        candidate_parts.append(source_root.name)
    if rel_parent != Path("."):
        candidate_parts.extend(rel_parent.parts)

    if not candidate_parts:
        return None

    specific_parts: List[str] = []
    for part in candidate_parts:
        if not is_generic_folder_name(part):
            cleaned = sanitize_folder_name(part, "")
            if cleaned and (not specific_parts or specific_parts[-1].lower() != cleaned.lower()):
                specific_parts.append(cleaned)

    if not specific_parts:
        return None

    # Pokud je více vnořených specifických názvů, vezmeme poslední 2, ať nevznikají extrémně dlouhé názvy
    chosen = specific_parts[-2:]
    combined = " - ".join(chosen)
    return sanitize_folder_name(combined, "") or None
