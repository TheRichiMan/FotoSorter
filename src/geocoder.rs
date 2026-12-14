//! Rychlý lokální převod GPS souřadnic na české názvy zemí a měst nad vloženým 3D KD-stromem (155k+ měst).

use std::collections::HashMap;
use std::io::Read;
use std::sync::{OnceLock, RwLock};

use flate2::read::ZlibDecoder;

static KDTREE_COMPRESSED: &[u8] = include_bytes!("../assets/cities_kdtree.zz");
static GLOBAL_KDTREE: OnceLock<CityKdTree> = OnceLock::new();

pub fn month_name_cz(month: u32) -> &'static str {
    match month {
        1 => "Leden",
        2 => "Únor",
        3 => "Březen",
        4 => "Duben",
        5 => "Květen",
        6 => "Červen",
        7 => "Červenec",
        8 => "Srpen",
        9 => "Září",
        10 => "Říjen",
        11 => "Listopad",
        12 => "Prosinec",
        _ => "Neznámý",
    }
}

pub fn sanitize_folder_name(name: &str, fallback: &str) -> String {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return fallback.to_string();
    }

    let mut out = String::with_capacity(trimmed.len());
    let mut prev_space = false;
    for ch in trimmed.chars() {
        let invalid = matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
            || (ch as u32) < 0x20;
        if invalid {
            out.push('_');
            prev_space = false;
        } else if ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }

    let cleaned = out.trim_matches(|c: char| c == ' ' || c == '.').to_string();
    if cleaned.is_empty() {
        return fallback.to_string();
    }

    let upper = cleaned.to_ascii_uppercase();
    let is_reserved = matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    );

    let prefixed = if is_reserved {
        format!("_{cleaned}")
    } else {
        cleaned
    };

    prefixed.chars().take(80).collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OfflineLocation {
    pub country: String,
    pub city: String,
    pub state: String,
    pub country_code: String,
}

impl OfflineLocation {
    pub fn format_parts(&self, style: &str) -> Vec<String> {
        let c = sanitize_folder_name(&self.country, "Neznámá_země");
        let m = sanitize_folder_name(&self.city, "Neznámé_město");
        let s = sanitize_folder_name(&self.state, "");

        match style {
            "country/city" => vec![c, m],
            "country - city" => vec![sanitize_folder_name(&format!("{c} - {m}"), "Neznámé")],
            "country/state/city" => {
                if !s.is_empty()
                    && !s.eq_ignore_ascii_case(&m)
                    && !s.eq_ignore_ascii_case(&c)
                    && s.to_lowercase() != m.to_lowercase()
                    && s.to_lowercase() != c.to_lowercase()
                {
                    vec![c, s, m]
                } else {
                    vec![c, m]
                }
            }
            "city" => vec![m],
            "country" => vec![c],
            _ => vec![c, m],
        }
    }

    pub fn label(&self) -> String {
        format!("{} – {}", self.country, self.city)
    }
}

#[derive(Clone, Copy)]
struct KdNode {
    coords: [f32; 3],
    city_off: u32,
    state_off: u32,
    country_off: u32,
    city_len: u16,
    state_len: u16,
    country_len: u16,
    code: [u8; 2],
}

struct CityKdTree {
    nodes: Vec<KdNode>,
    strings: Vec<u8>,
}

impl CityKdTree {
    fn load_embedded() -> Self {
        let mut decoder = ZlibDecoder::new(KDTREE_COMPRESSED);
        let mut raw = Vec::with_capacity(6 * 1024 * 1024 + 512 * 1024);
        decoder
            .read_to_end(&mut raw)
            .expect("Chyba při dekompresi vložené databáze měst");

        assert!(raw.len() >= 16 && &raw[0..4] == b"FTKD", "Neplatná hlavička FTKD");
        let count = u32::from_le_bytes(raw[8..12].try_into().unwrap()) as usize;
        let str_len = u32::from_le_bytes(raw[12..16].try_into().unwrap()) as usize;

        let nodes_bytes = count * 32;
        assert!(raw.len() >= 16 + nodes_bytes + str_len, "Poškozená databáze FTKD");

        let mut nodes = Vec::with_capacity(count);
        let mut pos = 16;
        for _ in 0..count {
            let chunk = &raw[pos..pos + 32];
            let x = f32::from_le_bytes(chunk[0..4].try_into().unwrap());
            let y = f32::from_le_bytes(chunk[4..8].try_into().unwrap());
            let z = f32::from_le_bytes(chunk[8..12].try_into().unwrap());
            let city_off = u32::from_le_bytes(chunk[12..16].try_into().unwrap());
            let state_off = u32::from_le_bytes(chunk[16..20].try_into().unwrap());
            let country_off = u32::from_le_bytes(chunk[20..24].try_into().unwrap());
            let city_len = u16::from_le_bytes(chunk[24..26].try_into().unwrap());
            let state_len = u16::from_le_bytes(chunk[26..28].try_into().unwrap());
            let country_len = u16::from_le_bytes(chunk[28..30].try_into().unwrap());
            let code = [chunk[30], chunk[31]];
            nodes.push(KdNode {
                coords: [x, y, z],
                city_off,
                state_off,
                country_off,
                city_len,
                state_len,
                country_len,
                code,
            });
            pos += 32;
        }

        let strings = raw[pos..pos + str_len].to_vec();
        Self { nodes, strings }
    }

    #[inline]
    fn get_str(&self, off: u32, len: u16) -> String {
        let s = off as usize;
        let e = s + (len as usize);
        if e <= self.strings.len() {
            String::from_utf8_lossy(&self.strings[s..e]).into_owned()
        } else {
            String::new()
        }
    }

    fn nearest(&self, target: [f32; 3]) -> Option<OfflineLocation> {
        if self.nodes.is_empty() {
            return None;
        }
        let mut best_idx = 0usize;
        let mut best_dist_sq = f32::INFINITY;
        self.search_range(0, self.nodes.len(), 0, target, &mut best_idx, &mut best_dist_sq);

        let n = &self.nodes[best_idx];
        let code_str = std::str::from_utf8(&n.code).unwrap_or("").trim().to_string();
        Some(OfflineLocation {
            country: self.get_str(n.country_off, n.country_len),
            city: self.get_str(n.city_off, n.city_len),
            state: self.get_str(n.state_off, n.state_len),
            country_code: code_str,
        })
    }

    fn search_range(
        &self,
        lo: usize,
        hi: usize,
        depth: usize,
        target: [f32; 3],
        best_idx: &mut usize,
        best_dist_sq: &mut f32,
    ) {
        if lo >= hi {
            return;
        }
        let mid = (lo + hi) / 2;
        let node = &self.nodes[mid];

        let dx = target[0] - node.coords[0];
        let dy = target[1] - node.coords[1];
        let dz = target[2] - node.coords[2];
        let dist_sq = dx * dx + dy * dy + dz * dz;
        if dist_sq < *best_dist_sq {
            *best_dist_sq = dist_sq;
            *best_idx = mid;
        }

        let axis = depth % 3;
        let diff = target[axis] - node.coords[axis];
        let (first_lo, first_hi, second_lo, second_hi) = if diff <= 0.0 {
            (lo, mid, mid + 1, hi)
        } else {
            (mid + 1, hi, lo, mid)
        };

        self.search_range(first_lo, first_hi, depth + 1, target, best_idx, best_dist_sq);
        if diff * diff < *best_dist_sq {
            self.search_range(second_lo, second_hi, depth + 1, target, best_idx, best_dist_sq);
        }
    }
}

pub struct OfflineGeocoder {
    cache: RwLock<HashMap<(i32, i32), Option<OfflineLocation>>>,
}

impl Default for OfflineGeocoder {
    fn default() -> Self {
        Self::new()
    }
}

impl OfflineGeocoder {
    pub fn new() -> Self {
        Self {
            cache: RwLock::new(HashMap::with_capacity(256)),
        }
    }

    pub fn lookup(&self, gps: Option<(f64, f64)>) -> Option<OfflineLocation> {
        let (lat, lon) = gps?;
        if !(-90.0..=90.0).contains(&lat) || !(-180.0..=180.0).contains(&lon) {
            return None;
        }
        let key = ((lat * 1000.0).round() as i32, (lon * 1000.0).round() as i32);
        if let Ok(guard) = self.cache.read() {
            if let Some(found) = guard.get(&key) {
                return found.clone();
            }
        }

        let tree = GLOBAL_KDTREE.get_or_init(CityKdTree::load_embedded);
        let rlat = (lat as f32).to_radians();
        let rlon = (lon as f32).to_radians();
        let clat = rlat.cos();
        let target = [clat * rlon.cos(), clat * rlon.sin(), rlat.sin()];
        let loc = tree.nearest(target);

        if let Ok(mut guard) = self.cache.write() {
            guard.insert(key, loc.clone());
        }
        loc
    }
}
