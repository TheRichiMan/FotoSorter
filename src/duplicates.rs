//! Vysokorychlostní detekce přesných (SHA-256 s SHA-NI/AVX2) i vizuálních (64bit dHash s O(1) Multi-Indexem) duplikátů.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use image::imageops::FilterType;
use image::GrayImage;
use sha2::{Digest, Sha256};

pub const PARTIAL_CHUNK_SIZE: u64 = 64 * 1024;
pub const FULL_CHUNK_SIZE: usize = 1024 * 1024;

/// 9 disjunktních bloků (8×7 bitů + 1×8 bitů = 64 bitů).
/// Podle Dirichletova principu se každé dva 64bitové hashe s Hammingovou vzdáleností <= 8
/// shodují alespoň v jednom z těchto 9 bloků -> O(1) vyhledání kandidátů!
const DHASH_SLICES: [(u32, u64); 9] = [
    (0, 0x7F),
    (7, 0x7F),
    (14, 0x7F),
    (21, 0x7F),
    (28, 0x7F),
    (35, 0x7F),
    (42, 0x7F),
    (49, 0x7F),
    (56, 0xFF),
];

#[inline]
pub fn hamming_distance(a: u64, b: u64) -> u32 {
    (a ^ b).count_ones()
}

fn bytes_to_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        s.push(HEX[(b >> 4) as usize] as char);
        s.push(HEX[(b & 0x0F) as usize] as char);
    }
    s
}

pub fn compute_partial_hash_from_bytes(bytes: &[u8]) -> String {
    let file_size = bytes.len() as u64;
    let mut hasher = Sha256::new();
    hasher.update(file_size.to_string().as_bytes());
    let head_len = bytes.len().min(PARTIAL_CHUNK_SIZE as usize);
    hasher.update(&bytes[..head_len]);
    if file_size > PARTIAL_CHUNK_SIZE * 2 {
        let tail_start = bytes.len() - (PARTIAL_CHUNK_SIZE as usize);
        hasher.update(&bytes[tail_start..]);
    }
    bytes_to_hex(&hasher.finalize())
}

pub fn compute_full_sha256_from_bytes(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    bytes_to_hex(&hasher.finalize())
}

pub fn compute_partial_hash(path: &Path, file_size: u64) -> std::io::Result<String> {
    let mut hasher = Sha256::new();
    hasher.update(file_size.to_string().as_bytes());

    let mut f = File::open(path)?;
    let mut buf = vec![0u8; PARTIAL_CHUNK_SIZE as usize];
    let n_head = read_up_to(&mut f, &mut buf)?;
    hasher.update(&buf[..n_head]);

    if file_size > PARTIAL_CHUNK_SIZE * 2 {
        f.seek(SeekFrom::End(-(PARTIAL_CHUNK_SIZE as i64)))?;
        let n_tail = read_up_to(&mut f, &mut buf)?;
        hasher.update(&buf[..n_tail]);
    }
    Ok(bytes_to_hex(&hasher.finalize()))
}

fn read_up_to(f: &mut File, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut total = 0;
    while total < buf.len() {
        let n = f.read(&mut buf[total..])?;
        if n == 0 {
            break;
        }
        total += n;
    }
    Ok(total)
}

pub fn compute_full_sha256(path: &Path) -> std::io::Result<String> {
    let mut hasher = Sha256::new();
    let mut f = File::open(path)?;
    let mut buf = vec![0u8; FULL_CHUNK_SIZE];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(bytes_to_hex(&hasher.finalize()))
}

pub fn dhash_from_gray(gray: &GrayImage) -> u64 {
    // Kanonická normalizace na max 96 px zajistí 100% shodný dHash bez ohledu na to, zda volající dekódoval 1024 px (kvůli ostrosti) nebo 96 px!
    let norm_buf;
    let src = if gray.width() > 96 || gray.height() > 96 {
        let (gw, gh) = gray.dimensions();
        let m = gw.max(gh) as f32;
        let nw = ((gw as f32) * (96.0 / m)).round().max(9.0) as u32;
        let nh = ((gh as f32) * (96.0 / m)).round().max(8.0) as u32;
        norm_buf = crate::wic_win32::fast_downscale_gray(gray, nw, nh);
        &norm_buf
    } else {
        gray
    };
    let small = image::imageops::resize(src, 9, 8, FilterType::Triangle);
    let raw = small.as_raw();
    let mut bits = 0u64;
    for row in 0..8usize {
        let off = row * 9;
        for col in 0..8usize {
            bits = (bits << 1) | u64::from(raw[off + col] > raw[off + col + 1]);
        }
    }
    bits
}

pub fn compute_dhash(path: &Path) -> Option<u64> {
    let img = crate::wic_win32::decode_gray_fast(path, 96)?;
    Some(dhash_from_gray(&img))
}

/// V jednom čtení z disku dekóduje pixely a spočítá jak přesný otisk pixelů (pixel SHA-256 bez EXIFu),
/// tak 64bitový vizuální otisk (`dHash` pro zmenšené a přeuložené kopie).
pub fn compute_pixel_signatures(
    path: &Path,
    want_visual: bool,
) -> (Option<String>, Option<u64>) {
    let Ok(bytes) = std::fs::read(path) else {
        return (None, None);
    };
    let orientation = crate::metadata::quick_exif_orientation(&bytes);
    let Some((gray, _, _, pix_h)) =
        crate::wic_win32::decode_gray_from_bytes_or_path(&bytes, path, orientation, 96, true)
    else {
        return (None, None);
    };
    let dh = if want_visual {
        Some(dhash_from_gray(&gray))
    } else {
        None
    };
    (pix_h, dh)
}

#[derive(Debug, Clone)]
pub struct IndexedOriginal {
    pub source_path: PathBuf,
    pub target_folder: PathBuf,
    pub target_file: PathBuf,
    pub file_size: u64,
    pub partial_hash: Option<String>,
    pub full_hash: Option<String>,
    pub pixel_hash: Option<String>,
    pub dhash: Option<u64>,
    pub from_existing_dest: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchType {
    Exact,
    Visual,
}

pub struct DuplicateIndex {
    pub check_visual: bool,
    pub visual_threshold: u32,
    entries: Vec<IndexedOriginal>,
    by_size: HashMap<u64, Vec<usize>>,
    by_pixel_hash: HashMap<String, usize>,
    visual_indices: Vec<usize>,
    buckets: [HashMap<u64, Vec<usize>>; 9],
}

impl DuplicateIndex {
    pub fn new(check_visual: bool, visual_threshold: u32) -> Self {
        Self {
            check_visual,
            visual_threshold,
            entries: Vec::new(),
            by_size: HashMap::new(),
            by_pixel_hash: HashMap::new(),
            visual_indices: Vec::new(),
            buckets: std::array::from_fn(|_| HashMap::new()),
        }
    }

    pub fn get_entry(&self, idx: usize) -> &IndexedOriginal {
        &self.entries[idx]
    }

    pub fn has_size(&self, size: u64) -> bool {
        self.by_size.contains_key(&size)
    }

    fn ensure_partial(&mut self, idx: usize) -> Option<String> {
        if self.entries[idx].partial_hash.is_none() {
            let p = &self.entries[idx].source_path;
            let sz = self.entries[idx].file_size;
            self.entries[idx].partial_hash = compute_partial_hash(p, sz).ok();
        }
        self.entries[idx].partial_hash.clone()
    }

    fn ensure_full(&mut self, idx: usize) -> Option<String> {
        if self.entries[idx].full_hash.is_none() {
            let p = &self.entries[idx].source_path;
            self.entries[idx].full_hash = compute_full_sha256(p).ok();
        }
        self.entries[idx].full_hash.clone()
    }

    /// Vrací (index_originalu, typ_shody, partial_hash, full_hash, dhash).
    pub fn find_match(
        &mut self,
        path: &Path,
        file_size: u64,
        is_video: bool,
        precomputed_dhash: Option<u64>,
        precomputed_partial: Option<String>,
    ) -> (
        Option<(IndexedOriginal, MatchType)>,
        Option<String>,
        Option<String>,
        Option<u64>,
    ) {
        self.find_match_with_hashes(
            path,
            file_size,
            is_video,
            precomputed_dhash,
            precomputed_partial,
            None,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn find_match_with_hashes(
        &mut self,
        path: &Path,
        file_size: u64,
        is_video: bool,
        precomputed_dhash: Option<u64>,
        precomputed_partial: Option<String>,
        precomputed_full: Option<String>,
        precomputed_pixel_hash: Option<String>,
    ) -> (
        Option<(IndexedOriginal, MatchType)>,
        Option<String>,
        Option<String>,
        Option<u64>,
    ) {
        let mut partial_h = precomputed_partial;
        let mut full_h: Option<String> = precomputed_full;
        let mut dh = precomputed_dhash;

        // 1a) Přesná binární shoda souboru (pro bleskové přeskočení totožných souborů a videí)
        if let Some(same_size_indices) = self.by_size.get(&file_size).cloned() {
            if partial_h.is_none() {
                partial_h = compute_partial_hash(path, file_size).ok();
            }
            if let Some(ref ph) = partial_h {
                for idx in same_size_indices {
                    if self.ensure_partial(idx).as_deref() != Some(ph.as_str()) {
                        continue;
                    }
                    if full_h.is_none() {
                        full_h = compute_full_sha256(path).ok();
                    }
                    if let Some(ref fh) = full_h {
                        if self.ensure_full(idx).as_deref() == Some(fh.as_str()) {
                            return (
                                Some((self.entries[idx].clone(), MatchType::Exact)),
                                partial_h,
                                full_h,
                                dh,
                            );
                        }
                    }
                }
            }
        }

        // 1b) Přesná shoda dekódovaných PIXELŮ (100% totožný obraz, i když se liší EXIF hlavička, XMP tagy nebo velikost souboru!)
        if !is_video {
            if let Some(ref pix_h) = precomputed_pixel_hash {
                if let Some(&idx) = self.by_pixel_hash.get(pix_h) {
                    return (
                        Some((self.entries[idx].clone(), MatchType::Exact)),
                        partial_h,
                        full_h,
                        dh,
                    );
                }
            }
        }

        // 2) Vizuální duplikát přes 64bitový dHash s O(1) Multi-Indexem
        if self.check_visual && !is_video {
            if dh.is_none() {
                dh = compute_dhash(path);
            }
            // Ploché snímky bez struktury (černá/bílá tma v kapse, dHash ~ 0 nebo ~ MAX) nesmí falešně splývat jako vizuální duplikáty
            if let Some(q_dh) = dh.filter(|h| (2..=62).contains(&h.count_ones())) {
                let mut best_idx: Option<usize> = None;
                let mut best_dist = self.visual_threshold + 1;

                if self.visual_threshold <= 8 {
                    let mut seen = HashSet::with_capacity(16);
                    'outer: for (b_i, &(shift, mask)) in DHASH_SLICES.iter().enumerate() {
                        let key = (q_dh >> shift) & mask;
                        if let Some(bucket) = self.buckets[b_i].get(&key) {
                            for &idx in bucket {
                                if !seen.insert(idx) {
                                    continue;
                                }
                                if let Some(orig_dh) = self.entries[idx].dhash {
                                    let dist = hamming_distance(q_dh, orig_dh);
                                    if dist <= self.visual_threshold && dist < best_dist {
                                        best_dist = dist;
                                        best_idx = Some(idx);
                                        if dist == 0 {
                                            break 'outer;
                                        }
                                    }
                                }
                            }
                        }
                    }
                } else {
                    for &idx in &self.visual_indices {
                        if let Some(orig_dh) = self.entries[idx].dhash {
                            let dist = hamming_distance(q_dh, orig_dh);
                            if dist <= self.visual_threshold && dist < best_dist {
                                best_dist = dist;
                                best_idx = Some(idx);
                                if dist == 0 {
                                    break;
                                }
                            }
                        }
                    }
                }

                if let Some(idx) = best_idx {
                    return (
                        Some((self.entries[idx].clone(), MatchType::Visual)),
                        partial_h,
                        full_h,
                        dh,
                    );
                }
            }
        }

        (None, partial_h, full_h, dh)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn register_original(
        &mut self,
        source_path: PathBuf,
        target_folder: PathBuf,
        target_file: PathBuf,
        file_size: u64,
        is_video: bool,
        partial_hash: Option<String>,
        full_hash: Option<String>,
        pixel_hash: Option<String>,
        mut dhash: Option<u64>,
        from_existing_dest: bool,
    ) -> usize {
        if self.check_visual && !is_video && dhash.is_none() {
            dhash = compute_dhash(&source_path);
        }

        let idx = self.entries.len();
        if let Some(ref pix_h) = pixel_hash {
            self.by_pixel_hash.entry(pix_h.clone()).or_insert(idx);
        }
        self.entries.push(IndexedOriginal {
            source_path,
            target_folder,
            target_file,
            file_size,
            partial_hash,
            full_hash,
            pixel_hash,
            dhash,
            from_existing_dest,
        });
        self.by_size.entry(file_size).or_default().push(idx);

        if self.check_visual && !is_video {
            if let Some(dh_val) = dhash.filter(|h| (2..=62).contains(&h.count_ones())) {
                self.visual_indices.push(idx);
                for (b_i, &(shift, mask)) in DHASH_SLICES.iter().enumerate() {
                    let key = (dh_val >> shift) & mask;
                    self.buckets[b_i].entry(key).or_default().push(idx);
                }
            }
        }
        idx
    }
}
