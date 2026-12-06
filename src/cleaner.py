"""Prohlížení a bezpečné promazávání duplikátů (včetně Koše Windows)."""

from __future__ import annotations

from concurrent.futures import ThreadPoolExecutor, as_completed
import ctypes
import os
import shutil
from ctypes import wintypes
from dataclasses import dataclass
from pathlib import Path
from typing import Callable, Dict, List, Optional, Tuple

from PIL import Image, ImageOps

from .duplicates import DuplicateIndex, compute_dhash, compute_full_sha256, compute_partial_hash, hamming_distance
from .geocoder import OfflineGeocoder, sanitize_folder_name
from .metadata import PHOTO_EXTENSIONS, VIDEO_EXTENSIONS, MediaMetadata, extract_metadata, find_sidecars_for_media, is_supported_media

_CLEANER_WORKERS = min(12, max(4, (os.cpu_count() or 4) * 2))

ProgressCallback = Callable[[int, int, str], None]
CancelCheck = Callable[[], bool]

# Windows SHFileOperationW konstanty pro bezpečné mazání do Koše
_FO_DELETE = 3
_FOF_SILENT = 0x0004
_FOF_NOCONFIRMATION = 0x0010
_FOF_ALLOWUNDO = 0x0040
_FOF_NOERRORUI = 0x0400


class _SHFILEOPSTRUCTW(ctypes.Structure):
    _fields_ = [
        ("hwnd", wintypes.HWND),
        ("wFunc", wintypes.UINT),
        ("pFrom", wintypes.LPCWSTR),
        ("pTo", wintypes.LPCWSTR),
        ("fFlags", ctypes.c_uint16),
        ("fAnyOperationsAborted", wintypes.BOOL),
        ("hNameMappings", ctypes.c_void_p),
        ("lpszProgressTitle", wintypes.LPCWSTR),
    ]


def send_to_recycle_bin(path: Path) -> None:
    """Bezpečně přesune soubor do Koše Windows (bez externích knihoven)."""
    resolved = str(path.resolve())
    if not os.path.exists(resolved):
        return
    op = _SHFILEOPSTRUCTW()
    op.hwnd = None
    op.wFunc = _FO_DELETE
    op.pFrom = resolved + "\0\0"
    op.pTo = None
    op.fFlags = _FOF_ALLOWUNDO | _FOF_NOCONFIRMATION | _FOF_SILENT | _FOF_NOERRORUI
    res = ctypes.windll.shell32.SHFileOperationW(ctypes.byref(op))
    if res != 0 or op.fAnyOperationsAborted:
        raise OSError(f"Nepodařilo se přesunout do Koše (kód {res}).")


def delete_file_safely(path: Path, use_recycle_bin: bool = True) -> None:
    if not path.exists():
        return
    if use_recycle_bin:
        send_to_recycle_bin(path)
    else:
        path.unlink()


def format_file_size(num_bytes: int) -> str:
    if num_bytes < 1024:
        return f"{num_bytes} B"
    kb = num_bytes / 1024.0
    if kb < 1024:
        return f"{kb:.1f} KB"
    mb = kb / 1024.0
    if mb < 1024:
        return f"{mb:.2f} MB"
    return f"{mb / 1024.0:.2f} GB"


def format_resolution(width: int, height: int) -> str:
    if width <= 0 or height <= 0:
        return "Neznámé"
    mpx = (width * height) / 1_000_000.0
    return f"{width} × {height} px ({mpx:.1f} Mpx)"


def render_thumbnail(path: Path, max_size: Tuple[int, int] = (380, 260)) -> Optional[Image.Image]:
    """Vytvoří správně otočený náhled fotky (EXIF orientace) pro zobrazení v GUI."""
    try:
        with Image.open(path) as img:
            img = ImageOps.exif_transpose(img)
            if img.mode not in ("RGB", "RGBA"):
                img = img.convert("RGB")
            img.thumbnail(max_size, Image.Resampling.LANCZOS)
            return img.copy()
    except Exception:
        return None


@dataclass
class DuplicatePair:
    original_path: Path
    duplicate_path: Path
    match_type: str  # "exact" | "visual" | "subfolder"
    original_meta: MediaMetadata
    duplicate_meta: MediaMetadata
    original_loc: str = ""
    duplicate_loc: str = ""
    in_dup_subfolder: bool = False
    status: str = "pending"  # "pending" | "deleted_dup" | "deleted_orig" | "kept_both" | "kept_promoted" | "skipped"

    @property
    def match_label(self) -> str:
        if self.match_type == "exact":
            return "100% TOTOŽNÝ SOUBOR (SHA-256)"
        if self.match_type == "visual":
            return "VIZUÁLNĚ SHODNÁ FOTKA (dHash)"
        return "DUPLIKÁT VE SLOŽCE DUPLIKÁTY"


def _cleanup_if_empty(folder: Path) -> None:
    try:
        if folder.exists() and folder.is_dir() and not any(folder.iterdir()):
            folder.rmdir()
    except OSError:
        pass


def _unique_path_in_folder(folder: Path, filename: str) -> Path:
    stem = Path(filename).stem
    suffix = Path(filename).suffix
    cand = folder / filename
    idx = 1
    while cand.exists():
        cand = folder / f"{stem}_{idx}{suffix}"
        idx += 1
    return cand


def _resolve_loc_label(geocoder: OfflineGeocoder, meta: MediaMetadata) -> str:
    if meta.gps is None:
        return "Bez GPS"
    loc = geocoder.lookup(meta.gps)
    return loc.label if loc else f"{meta.gps[0]:.4f}, {meta.gps[1]:.4f}"


def _scan_subfolders_mode(
    root_dir: Path,
    dup_folder_name: str,
    include_videos: bool,
    visual_threshold: int,
    progress_cb: Optional[ProgressCallback],
    cancel_check: Optional[CancelCheck],
) -> List[DuplicatePair]:
    """Najde všechny podsložky `duplikáty` a spáruje každý duplikát s jeho originálem v nadřazené složce."""
    dup_name_lower = sanitize_folder_name(dup_folder_name, "duplikáty").lower()
    dup_dirs: List[Path] = []

    for dirpath, dirnames, _ in os.walk(root_dir):
        for d in dirnames:
            if d.lower() == dup_name_lower:
                dup_dirs.append(Path(dirpath) / d)

    # Spočítáme celkový počet souborů v podsložkách duplikáty
    dup_items: List[Tuple[Path, Path]] = []  # (parent_folder, dup_file)
    for ddir in dup_dirs:
        parent = ddir.parent
        try:
            for entry in sorted(ddir.iterdir()):
                if entry.is_file() and is_supported_media(entry, include_videos):
                    dup_items.append((parent, entry))
        except OSError:
            continue

    pairs: List[DuplicatePair] = []
    geocoder = OfflineGeocoder()
    parent_cache: Dict[Path, List[Path]] = {}
    sha_cache: Dict[Path, Optional[str]] = {}
    dhash_cache: Dict[Path, Optional[int]] = {}
    meta_cache: Dict[Path, MediaMetadata] = {}

    def get_meta(p: Path) -> MediaMetadata:
        if p not in meta_cache:
            meta_cache[p] = extract_metadata(p, use_mtime_fallback=True)
        return meta_cache[p]

    def get_sha(p: Path) -> Optional[str]:
        if p not in sha_cache:
            try:
                sha_cache[p] = compute_full_sha256(p)
            except OSError:
                sha_cache[p] = None
        return sha_cache[p]

    def get_dh(p: Path, is_vid: bool) -> Optional[int]:
        if is_vid:
            return None
        if p not in dhash_cache:
            dhash_cache[p] = compute_dhash(p)
        return dhash_cache[p]

    total = len(dup_items)
    for idx, (parent, dup_file) in enumerate(dup_items, start=1):
        if cancel_check and cancel_check():
            break
        if progress_cb and (idx == 1 or idx % 5 == 0 or idx == total):
            progress_cb(idx, max(total, 1), f"Páruji duplikáty ({idx}/{total}): {dup_file.name}")

        if parent not in parent_cache:
            try:
                parent_cache[parent] = [
                    p for p in sorted(parent.iterdir())
                    if p.is_file() and is_supported_media(p, include_videos)
                ]
            except OSError:
                parent_cache[parent] = []

        originals = parent_cache[parent]
        if not originals:
            continue

        dup_meta = get_meta(dup_file)
        matched_orig: Optional[Path] = None
        match_type = "subfolder"

        # 1) Přesná shoda velikost + SHA-256
        same_size = [o for o in originals if get_meta(o).file_size == dup_meta.file_size]
        if same_size:
            d_sha = get_sha(dup_file)
            if d_sha:
                for o in same_size:
                    if get_sha(o) == d_sha:
                        matched_orig = o
                        match_type = "exact"
                        break

        # 2) Vizuální shoda (dHash) pro fotky
        if matched_orig is None and not dup_meta.is_video:
            d_dh = get_dh(dup_file, False)
            if d_dh is not None:
                best_o: Optional[Path] = None
                best_dist = visual_threshold + 1
                for o in originals:
                    o_meta = get_meta(o)
                    if o_meta.is_video:
                        continue
                    o_dh = get_dh(o, False)
                    if o_dh is None:
                        continue
                    dist = hamming_distance(d_dh, o_dh)
                    if dist <= visual_threshold and dist < best_dist:
                        best_dist = dist
                        best_o = o
                if best_o is not None:
                    matched_orig = best_o
                    match_type = "visual"

        # 3) Záložní shoda podle podobného názvu souboru v nadřazené složce
        if matched_orig is None:
            dup_stem = dup_file.stem.lower()
            for o in originals:
                o_stem = o.stem.lower()
                if o_stem == dup_stem or dup_stem.startswith(o_stem) or o_stem.startswith(dup_stem):
                    matched_orig = o
                    match_type = "subfolder"
                    break

        if matched_orig is None:
            matched_orig = originals[0]
            match_type = "subfolder"

        orig_meta = get_meta(matched_orig)
        pairs.append(
            DuplicatePair(
                original_path=matched_orig,
                duplicate_path=dup_file,
                match_type=match_type,
                original_meta=orig_meta,
                duplicate_meta=dup_meta,
                original_loc=_resolve_loc_label(geocoder, orig_meta),
                duplicate_loc=_resolve_loc_label(geocoder, dup_meta),
                in_dup_subfolder=True,
            )
        )

    return pairs


def _scan_all_folder_mode(
    root_dir: Path,
    include_videos: bool,
    check_visual: bool,
    visual_threshold: int,
    progress_cb: Optional[ProgressCallback],
    cancel_check: Optional[CancelCheck],
) -> List[DuplicatePair]:
    """Vyhledá duplikáty napříč celou vybranou složkou (vícevláknově přes os.scandir + O(1) dHash)."""
    entries_list: List[Tuple[Path, Optional[os.stat_result]]] = []

    def _walk_fast(cur_dir: str) -> None:
        try:
            with os.scandir(cur_dir) as it:
                items = sorted(it, key=lambda e: e.name.lower())
        except OSError:
            return
        subdirs: List[str] = []
        for entry in items:
            try:
                if entry.is_dir(follow_symlinks=False):
                    subdirs.append(entry.path)
                    continue
                if not entry.is_file(follow_symlinks=False):
                    continue
            except OSError:
                continue
            nl = entry.name.lower()
            dot = nl.rfind(".")
            ext = nl[dot:] if dot >= 0 else ""
            if (ext in PHOTO_EXTENSIONS) or (include_videos and ext in VIDEO_EXTENSIONS):
                try:
                    st = entry.stat(follow_symlinks=False)
                except OSError:
                    st = None
                entries_list.append((Path(entry.path), st))
        for sd in subdirs:
            _walk_fast(sd)

    _walk_fast(str(root_dir))
    total = len(entries_list)
    if total == 0:
        return []

    size_counts: Dict[int, int] = {}
    for _, st in entries_list:
        if st is not None and st.st_size > 0:
            size_counts[st.st_size] = size_counts.get(st.st_size, 0) + 1

    metas: List[MediaMetadata] = []
    dhash_by_path: Dict[Path, int] = {}
    partial_by_path: Dict[Path, str] = {}

    def _worker(ent: Tuple[Path, Optional[os.stat_result]]):
        p, st = ent
        m = extract_metadata(p, use_mtime_fallback=True, known_stat=st)
        dh_v = compute_dhash(p) if (check_visual and not m.is_video) else None
        ph_v: Optional[str] = None
        if m.file_size > 0 and size_counts.get(m.file_size, 0) > 1:
            try:
                ph_v = compute_partial_hash(p, m.file_size)
            except OSError:
                ph_v = None
        return m, dh_v, ph_v

    with ThreadPoolExecutor(max_workers=_CLEANER_WORKERS) as pool:
        futs = [pool.submit(_worker, ent) for ent in entries_list]
        done = 0
        for fut in as_completed(futs):
            if cancel_check and cancel_check():
                pool.shutdown(wait=False, cancel_futures=True)
                return []
            m_it, dh_it, ph_it = fut.result()
            metas.append(m_it)
            if dh_it is not None:
                dhash_by_path[m_it.path] = dh_it
            if ph_it is not None:
                partial_by_path[m_it.path] = ph_it
            done += 1
            if progress_cb and (done == 1 or done % 15 == 0 or done == total):
                progress_cb(done, max(total, 1), f"Analyzuji metadata a otisky ({done}/{total}): {m_it.path.name}")

    # Nejkvalitnější originál vždy vlevo
    metas.sort(
        key=lambda m: (
            0 if m.date_source in ("EXIF", "Video") else 1,
            0 if m.gps is not None else 1,
            -m.pixel_count,
            -m.file_size,
            len(m.path.name),
            str(m.path).lower(),
        )
    )

    index = DuplicateIndex(check_visual=check_visual, visual_threshold=visual_threshold)
    geocoder = OfflineGeocoder()
    meta_by_path = {m.path: m for m in metas}
    pairs: List[DuplicatePair] = []

    for i, meta in enumerate(metas, start=1):
        if cancel_check and cancel_check():
            break
        if progress_cb and (i == 1 or i % 25 == 0 or i == total):
            progress_cb(i, max(total, 1), f"Páruji duplikáty ({i}/{total}): {meta.path.name}")

        orig, mtype, ph, fh, dh = index.find_match(
            meta.path,
            meta.file_size,
            meta.is_video,
            precomputed_dhash=dhash_by_path.get(meta.path),
            precomputed_partial=partial_by_path.get(meta.path),
        )
        if orig is not None:
            orig_meta = meta_by_path[orig.source_path]
            pairs.append(
                DuplicatePair(
                    original_path=orig.source_path,
                    duplicate_path=meta.path,
                    match_type=mtype,
                    original_meta=orig_meta,
                    duplicate_meta=meta,
                    original_loc=_resolve_loc_label(geocoder, orig_meta),
                    duplicate_loc=_resolve_loc_label(geocoder, meta),
                    in_dup_subfolder=False,
                )
            )
        else:
            index.register_original(
                source_path=meta.path,
                target_folder=meta.path.parent,
                target_file=meta.path,
                file_size=meta.file_size,
                is_video=meta.is_video,
                partial_hash=ph,
                full_hash=fh,
                dhash=dh,
            )

    return pairs


def scan_duplicate_pairs(
    root_dir: Path,
    dup_folder_name: str = "duplikáty",
    scan_mode: str = "subfolders",  # "subfolders" | "all"
    include_videos: bool = True,
    check_visual: bool = True,
    visual_threshold: int = 5,
    progress_cb: Optional[ProgressCallback] = None,
    cancel_check: Optional[CancelCheck] = None,
) -> List[DuplicatePair]:
    if not root_dir.exists():
        return []
    if scan_mode == "all":
        return _scan_all_folder_mode(
            root_dir=root_dir,
            include_videos=include_videos,
            check_visual=check_visual,
            visual_threshold=visual_threshold,
            progress_cb=progress_cb,
            cancel_check=cancel_check,
        )
    return _scan_subfolders_mode(
        root_dir=root_dir,
        dup_folder_name=dup_folder_name,
        include_videos=include_videos,
        visual_threshold=visual_threshold,
        progress_cb=progress_cb,
        cancel_check=cancel_check,
    )


def _move_sidecars_with_media(old_media: Path, new_media: Path) -> None:
    for sc in find_sidecars_for_media(old_media):
        if sc.stem.lower() == old_media.name.lower():
            dst_name = f"{new_media.name}{sc.suffix}"
        else:
            dst_name = f"{new_media.stem}{sc.suffix}"
        dst_sc = _unique_path_in_folder(new_media.parent, dst_name)
        try:
            shutil.move(str(sc), str(dst_sc))
        except OSError:
            pass


def _delete_sidecars_with_media(media_path: Path, use_recycle_bin: bool) -> None:
    for sc in find_sidecars_for_media(media_path):
        try:
            delete_file_safely(sc, use_recycle_bin=use_recycle_bin)
        except OSError:
            pass


def action_delete_duplicate(pair: DuplicatePair, use_recycle_bin: bool = True) -> None:
    """Smaže pravý soubor (duplikát) včetně případných sidecarů (.xmp/.aae) a uklidí prázdnou složku."""
    dup_parent = pair.duplicate_path.parent
    _delete_sidecars_with_media(pair.duplicate_path, use_recycle_bin=use_recycle_bin)
    delete_file_safely(pair.duplicate_path, use_recycle_bin=use_recycle_bin)
    if pair.in_dup_subfolder:
        _cleanup_if_empty(dup_parent)
    pair.status = "deleted_dup"


def action_delete_original(
    pair: DuplicatePair,
    promote_duplicate: bool = True,
    use_recycle_bin: bool = True,
) -> Optional[Path]:
    """Smaže levý soubor (originál) včetně sidecarů. Pokud byl duplikát v podsložce duplikáty, přesune ho nahoru."""
    orig_parent = pair.original_path.parent
    dup_parent = pair.duplicate_path.parent
    _delete_sidecars_with_media(pair.original_path, use_recycle_bin=use_recycle_bin)
    delete_file_safely(pair.original_path, use_recycle_bin=use_recycle_bin)

    new_loc: Optional[Path] = pair.duplicate_path
    if promote_duplicate and pair.in_dup_subfolder and pair.duplicate_path.exists():
        old_dup = pair.duplicate_path
        dest = _unique_path_in_folder(orig_parent, old_dup.name)
        shutil.move(str(old_dup), str(dest))
        _move_sidecars_with_media(old_dup, dest)
        pair.duplicate_path = dest
        new_loc = dest
        _cleanup_if_empty(dup_parent)

    pair.status = "deleted_orig"
    return new_loc


def action_keep_both(pair: DuplicatePair, promote_out_of_dups: bool = False) -> Optional[Path]:
    """Zachová oba soubory; volitelně vyjme duplikát i se sidecary z podsložky duplikáty vedle originálu."""
    new_loc: Optional[Path] = pair.duplicate_path
    if promote_out_of_dups and pair.in_dup_subfolder and pair.duplicate_path.exists():
        old_dup = pair.duplicate_path
        dup_parent = old_dup.parent
        dest = _unique_path_in_folder(pair.original_path.parent, old_dup.name)
        shutil.move(str(old_dup), str(dest))
        _move_sidecars_with_media(old_dup, dest)
        pair.duplicate_path = dest
        new_loc = dest
        _cleanup_if_empty(dup_parent)
        pair.status = "kept_promoted"
    else:
        pair.status = "kept_both"
    return new_loc
