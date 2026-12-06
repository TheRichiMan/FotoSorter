"""Rychlá detekce přesných (SHA-256) i vizuálně shodných (dHash) duplikátů s O(1) indexem."""

from __future__ import annotations

import hashlib
from dataclasses import dataclass
from pathlib import Path
from typing import Dict, List, Optional, Set, Tuple

from PIL import Image, ImageOps

PARTIAL_CHUNK_SIZE = 64 * 1024  # 64 KB ze začátku a 64 KB z konce (jako Czkawka)
FULL_CHUNK_SIZE = 1024 * 1024   # 1 MB bloky pro rychlé SHA-256

# Rozdělení 64 bitů na 9 disjunktních bloků (8×7 bitů + 1×8 bitů = 64 bitů).
# Podle Dirichletova principu (Pigeonhole Principle) se jakákoliv dvojice 64bitových čísel
# s Hammingovou vzdáleností <= 8 MUSÍ shodovat alespoň v jednom z těchto 9 bloků!
_DHASH_SLICES: Tuple[Tuple[int, int], ...] = (
    (0, 0x7F),
    (7, 0x7F),
    (14, 0x7F),
    (21, 0x7F),
    (28, 0x7F),
    (35, 0x7F),
    (42, 0x7F),
    (49, 0x7F),
    (56, 0xFF),
)


def compute_partial_hash(path: Path, file_size: int) -> str:
    """Rychlý předvýběrový otisk: začátek + konec souboru + velikost."""
    h = hashlib.sha256()
    h.update(str(file_size).encode("ascii"))
    with open(path, "rb") as f:
        head = f.read(PARTIAL_CHUNK_SIZE)
        h.update(head)
        if file_size > PARTIAL_CHUNK_SIZE * 2:
            f.seek(-PARTIAL_CHUNK_SIZE, 2)
            h.update(f.read(PARTIAL_CHUNK_SIZE))
    return h.hexdigest()


def compute_full_sha256(path: Path) -> str:
    """Plný kryptografický otisk SHA-256 — 100% spolehlivost bez falešných shod."""
    h = hashlib.sha256()
    with open(path, "rb") as f:
        while True:
            chunk = f.read(FULL_CHUNK_SIZE)
            if not chunk:
                break
            h.update(chunk)
    return h.hexdigest()


def dhash_from_gray_image(gray_img: Image.Image, hash_size: int = 8) -> int:
    """Vypočítá 64bitový dHash z již načteného a otočeného grayscale obrázku."""
    small = gray_img.resize((hash_size + 1, hash_size), Image.Resampling.BILINEAR)
    pixels = list(small.getdata())
    bits = 0
    row_width = hash_size + 1
    for row in range(hash_size):
        offset = row * row_width
        for col in range(hash_size):
            bits = (bits << 1) | (1 if pixels[offset + col] > pixels[offset + col + 1] else 0)
    return bits


def compute_dhash(path: Path, hash_size: int = 8) -> Optional[int]:
    """Klasický matematický 64bitový dHash s rychlým DCT podvzorkováním pro JPEG."""
    try:
        with Image.open(path) as img:
            exif = img.getexif()
            orientation = exif.get(274, 1) if exif else 1
            if img.format == "JPEG":
                try:
                    img.draft("L", (64, 64))
                except Exception:
                    pass
            if orientation and orientation != 1:
                img = ImageOps.exif_transpose(img)
            gray = img if img.mode == "L" else img.convert("L")
            return dhash_from_gray_image(gray, hash_size=hash_size)
    except Exception:
        return None


def hamming_distance(a: int, b: int) -> int:
    return (a ^ b).bit_count() if hasattr(int, "bit_count") else bin(a ^ b).count("1")


@dataclass
class IndexedOriginal:
    source_path: Path
    target_folder: Path
    target_file: Path
    file_size: int
    partial_hash: Optional[str] = None
    full_hash: Optional[str] = None
    dhash: Optional[int] = None
    from_existing_dest: bool = False


class DuplicateIndex:
    """Dvoustupňový index duplikátů s víceindexovým O(1) vyhledáváním pro dHash."""

    def __init__(self, check_visual: bool = False, visual_threshold: int = 4) -> None:
        self.check_visual = check_visual
        self.visual_threshold = visual_threshold
        self._by_size: Dict[int, List[IndexedOriginal]] = {}
        self._visual_entries: List[IndexedOriginal] = []
        # 9 hashovacích tabulek podle bloků bitů (Multi-Index Hashing pro Hamming <= 8)
        self._buckets: List[Dict[int, List[IndexedOriginal]]] = [{} for _ in _DHASH_SLICES]

    def _index_visual_entry(self, entry: IndexedOriginal) -> None:
        dh = entry.dhash
        if dh is None:
            return
        self._visual_entries.append(entry)
        for idx, (shift, mask) in enumerate(_DHASH_SLICES):
            key = (dh >> shift) & mask
            self._buckets[idx].setdefault(key, []).append(entry)

    def _ensure_partial(self, entry: IndexedOriginal) -> Optional[str]:
        if entry.partial_hash is None:
            try:
                entry.partial_hash = compute_partial_hash(entry.source_path, entry.file_size)
            except OSError:
                return None
        return entry.partial_hash

    def _ensure_full(self, entry: IndexedOriginal) -> Optional[str]:
        if entry.full_hash is None:
            try:
                entry.full_hash = compute_full_sha256(entry.source_path)
            except OSError:
                return None
        return entry.full_hash

    def find_match(
        self,
        path: Path,
        file_size: int,
        is_video: bool,
        precomputed_dhash: Optional[int] = None,
        precomputed_partial: Optional[str] = None,
    ) -> Tuple[Optional[IndexedOriginal], str, Optional[str], Optional[str], Optional[int]]:
        """Hledá shodu v indexu.

        Vrací: (originál nebo None, typ_shody 'exact'|'visual'|'', partial_hash, full_hash, dhash)
        """
        partial_h: Optional[str] = precomputed_partial
        full_h: Optional[str] = None
        dh: Optional[int] = precomputed_dhash

        # 1) Přesný duplikát (velikost -> partial hash -> full SHA-256)
        same_size = self._by_size.get(file_size)
        if same_size:
            if partial_h is None:
                try:
                    partial_h = compute_partial_hash(path, file_size)
                except OSError:
                    partial_h = None

            if partial_h is not None:
                for orig in same_size:
                    if self._ensure_partial(orig) != partial_h:
                        continue
                    if full_h is None:
                        try:
                            full_h = compute_full_sha256(path)
                        except OSError:
                            full_h = None
                    if full_h is not None and self._ensure_full(orig) == full_h:
                        return orig, "exact", partial_h, full_h, dh

        # 2) Volitelný vizuální duplikát (pouze pro fotky, O(1) Multi-Index dHash)
        if self.check_visual and not is_video:
            if dh is None:
                dh = compute_dhash(path)
            if dh is not None:
                best_orig: Optional[IndexedOriginal] = None
                best_dist = self.visual_threshold + 1

                if self.visual_threshold <= 8:
                    seen_ids: Set[int] = set()
                    for idx, (shift, mask) in enumerate(_DHASH_SLICES):
                        bucket = self._buckets[idx].get((dh >> shift) & mask)
                        if not bucket:
                            continue
                        for orig in bucket:
                            oid = id(orig)
                            if oid in seen_ids:
                                continue
                            seen_ids.add(oid)
                            assert orig.dhash is not None
                            dist = hamming_distance(dh, orig.dhash)
                            if dist <= self.visual_threshold and dist < best_dist:
                                best_dist = dist
                                best_orig = orig
                                if dist == 0:
                                    break
                        if best_dist == 0:
                            break
                else:
                    for orig in self._visual_entries:
                        if orig.dhash is None:
                            continue
                        dist = hamming_distance(dh, orig.dhash)
                        if dist <= self.visual_threshold and dist < best_dist:
                            best_dist = dist
                            best_orig = orig
                            if dist == 0:
                                break

                if best_orig is not None:
                    return best_orig, "visual", partial_h, full_h, dh

        return None, "", partial_h, full_h, dh

    def register_original(
        self,
        source_path: Path,
        target_folder: Path,
        target_file: Path,
        file_size: int,
        is_video: bool,
        partial_hash: Optional[str] = None,
        full_hash: Optional[str] = None,
        dhash: Optional[int] = None,
        from_existing_dest: bool = False,
    ) -> IndexedOriginal:
        if self.check_visual and not is_video and dhash is None:
            dhash = compute_dhash(source_path)

        entry = IndexedOriginal(
            source_path=source_path,
            target_folder=target_folder,
            target_file=target_file,
            file_size=file_size,
            partial_hash=partial_hash,
            full_hash=full_hash,
            dhash=dhash,
            from_existing_dest=from_existing_dest,
        )
        self._by_size.setdefault(file_size, []).append(entry)
        if self.check_visual and not is_video and dhash is not None:
            self._index_visual_entry(entry)
        return entry
