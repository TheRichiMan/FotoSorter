//! Pravidlové rozpoznání specifických názvů složek (události/alba) od obecných technických složek.

use std::collections::HashSet;
use std::path::Path;
use std::sync::OnceLock;

use regex::Regex;
use unicode_normalization::UnicodeNormalization;

use crate::geocoder::sanitize_folder_name;

pub fn strip_accents_lower(text: &str) -> String {
    text.nfd()
        .filter(|c| !unicode_normalization::char::is_combining_mark(*c))
        .flat_map(|c| c.to_lowercase())
        .collect()
}

fn generic_names_set() -> &'static HashSet<&'static str> {
    static SET: OnceLock<HashSet<&'static str>> = OnceLock::new();
    SET.get_or_init(|| {
        [
            // Česky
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
            "vyrazene",
            "screenshoty",
            "zpravy a chaty",
            // Anglicky / systémy / mobily / aplikace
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
        ]
        .into_iter()
        .collect()
    })
}

fn month_words_set() -> &'static HashSet<&'static str> {
    static SET: OnceLock<HashSet<&'static str>> = OnceLock::new();
    SET.get_or_init(|| {
        [
            "leden",
            "unor",
            "brezen",
            "duben",
            "kveten",
            "cerven",
            "cervenec",
            "srpen",
            "zari",
            "rijen",
            "listopad",
            "prosinec",
            "january",
            "february",
            "march",
            "april",
            "may",
            "june",
            "july",
            "august",
            "september",
            "october",
            "november",
            "december",
            "jan",
            "feb",
            "mar",
            "apr",
            "jun",
            "jul",
            "aug",
            "sep",
            "oct",
            "nov",
            "dec",
        ]
        .into_iter()
        .collect()
    })
}

pub fn is_generic_folder_name(folder_name: &str) -> bool {
    static CAM_RE: OnceLock<Regex> = OnceLock::new();
    static DATE_RE: OnceLock<Regex> = OnceLock::new();
    static COPY_NUM_RE: OnceLock<Regex> = OnceLock::new();
    static SEP_RE: OnceLock<Regex> = OnceLock::new();

    let raw = folder_name.trim();
    if raw.chars().count() <= 1 {
        return true;
    }

    let cam_re = CAM_RE.get_or_init(|| Regex::new(r"(?i)^\d{3}[a-z0-9_-]{2,10}$").unwrap());
    let date_re = DATE_RE.get_or_init(|| {
        Regex::new(r"^(?:\d{1,8}|(?:19|20)\d{2}[-_.\s]+(?:0?[1-9]|1[0-2])(?:[-_.\s]+(?:0?[1-9]|[12]\d|3[01]))?|(?:0?[1-9]|[12]\d|3[01])[-_.\s]+(?:0?[1-9]|1[0-2])[-_.\s]+(?:19|20)\d{2})$").unwrap()
    });

    if cam_re.is_match(raw) || date_re.is_match(raw) {
        return true;
    }

    let norm = strip_accents_lower(raw);
    let sep_re = SEP_RE.get_or_init(|| Regex::new(r"[-_.\s]+").unwrap());
    let norm_spaces = sep_re.replace_all(&norm, " ").trim().to_string();

    let generics = generic_names_set();
    let months = month_words_set();

    if generics.contains(norm_spaces.as_str()) {
        return true;
    }

    let copy_re = COPY_NUM_RE.get_or_init(|| Regex::new(r"[\s_-]*(?:\(\d+\)|\d{1,4})$").unwrap());
    let stripped = copy_re.replace(&norm_spaces, "").trim().to_string();
    if stripped.is_empty()
        || generics.contains(stripped.as_str())
        || months.contains(stripped.as_str())
    {
        return true;
    }

    let parts: Vec<&str> = norm_spaces.split_whitespace().collect();
    if parts.len() == 2
        && parts[0].chars().all(|c| c.is_ascii_digit())
        && months.contains(parts[1])
    {
        return true;
    }
    if parts.len() == 2
        && months.contains(parts[0])
        && parts[1].chars().all(|c| c.is_ascii_digit())
    {
        return true;
    }

    if !parts.is_empty()
        && parts.iter().all(|tok| {
            tok.chars().all(|c| c.is_ascii_digit())
                || generics.contains(tok)
                || months.contains(tok)
        })
    {
        return true;
    }

    false
}

pub fn extract_specific_album_name(
    media_path: &Path,
    source_root: &Path,
    include_root_name: bool,
) -> Option<String> {
    let rel_parent = media_path.strip_prefix(source_root).ok()?.parent()?;
    for comp in rel_parent.components().rev() {
        let part = comp.as_os_str().to_string_lossy();
        if part.is_empty() || part == "." {
            continue;
        }
        if !is_generic_folder_name(&part) {
            let cleaned = sanitize_folder_name(&part, "");
            if !cleaned.is_empty() {
                return Some(cleaned);
            }
        }
    }

    if include_root_name {
        if let Some(rname) = source_root.file_name().map(|n| n.to_string_lossy()) {
            if !rname.is_empty() && !is_generic_folder_name(&rname) {
                let cleaned = sanitize_folder_name(&rname, "");
                if !cleaned.is_empty() {
                    return Some(cleaned);
                }
            }
        }
    }

    None
}
