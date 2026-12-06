"""Záložka pro boční porovnání a bezpečné promazávání duplikátů."""

from __future__ import annotations

import os
import subprocess
import threading
import tkinter as tk
from pathlib import Path
from tkinter import filedialog, messagebox, ttk
from typing import Callable, List, Optional

from PIL import ImageTk

from .cleaner import (
    DuplicatePair,
    action_delete_duplicate,
    action_delete_original,
    action_keep_both,
    format_file_size,
    format_resolution,
    render_thumbnail,
    scan_duplicate_pairs,
)
from .metadata import extract_metadata
from .sorter import EtaEstimator, format_elapsed_precise_cz


class DuplicateCleanerTab(ttk.Frame):
    """Kompletní rozhraní pro vizuální porovnání obou fotek a rozhodnutí o duplikátech."""

    def __init__(
        self,
        parent: tk.Widget,
        get_default_folder: Callable[[], str],
        get_dup_folder_name: Callable[[], str],
        get_include_videos: Callable[[], bool],
        set_status: Callable[[str], None],
        set_progress: Callable[[int], None],
    ) -> None:
        super().__init__(parent)
        self._get_default_folder = get_default_folder
        self._get_dup_folder_name = get_dup_folder_name
        self._get_include_videos = get_include_videos
        self._set_status = set_status
        self._set_progress = set_progress

        self._pairs: List[DuplicatePair] = []
        self._current_idx: int = 0
        self._freed_bytes: int = 0
        self._scan_thread: Optional[threading.Thread] = None
        self._cancel_event = threading.Event()

        # Reference na PhotoImage, aby je GC nesmazal
        self._photo_left: Optional[ImageTk.PhotoImage] = None
        self._photo_right: Optional[ImageTk.PhotoImage] = None

        self.var_folder = tk.StringVar()
        self.var_scan_mode = tk.StringVar(value="subfolders")
        self.var_recycle_bin = tk.BooleanVar(value=True)
        self.var_counter = tk.StringVar(value="Žádné duplikáty zatím nejsou načteny.")
        self.var_match_badge = tk.StringVar(value="")
        self.var_pair_status = tk.StringVar(value="")

        self._build_ui()
        self._show_empty_state()

    # ------------------------------------------------------------------ UI
    def _build_ui(self) -> None:
        # 1) Horní lišta výběru složky a skenu
        top = tk.Frame(self, bg="#FFFFFF", highlightbackground="#D8DFE8", highlightthickness=1)
        top.pack(fill="x", padx=6, pady=(8, 6))

        row1 = tk.Frame(top, bg="#FFFFFF")
        row1.pack(fill="x", padx=10, pady=(8, 4))

        tk.Label(row1, text="Složka ke kontrole:", bg="#FFFFFF", fg="#1F2937", font=("Segoe UI", 9, "bold")).pack(
            side="left", padx=(0, 8)
        )
        ttk.Entry(row1, textvariable=self.var_folder).pack(side="left", fill="x", expand=True)
        ttk.Button(row1, text="Vybrat…", command=self._browse_folder).pack(side="left", padx=(6, 8))
        self.btn_scan = ttk.Button(
            row1, text="Načíst duplikáty", style="Primary.TButton", command=self.start_scan
        )
        self.btn_scan.pack(side="left")

        row2 = tk.Frame(top, bg="#FFFFFF")
        row2.pack(fill="x", padx=10, pady=(2, 8))

        tk.Label(row2, text="Hledat:", bg="#FFFFFF", fg="#475569", font=("Segoe UI", 9)).pack(
            side="left", padx=(0, 8)
        )
        ttk.Radiobutton(
            row2,
            text="V podsložkách „duplikáty“ (po třídění)",
            value="subfolders",
            variable=self.var_scan_mode,
        ).pack(side="left", padx=(0, 14))
        ttk.Radiobutton(
            row2,
            text="V celé složce (i neroztříděné)",
            value="all",
            variable=self.var_scan_mode,
        ).pack(side="left", padx=(0, 18))

        ttk.Checkbutton(
            row2,
            text="Mazat bezpečně do Koše Windows",
            variable=self.var_recycle_bin,
        ).pack(side="left")

        self.btn_bulk_exact = ttk.Button(
            row2,
            text="Smazat všechny 100% totožné…",
            command=self._bulk_delete_exact,
            state="disabled",
        )
        self.btn_bulk_exact.pack(side="right")

        # 2) Stavový řádek páru
        info_bar = tk.Frame(self, bg="#EEF2F7", highlightbackground="#D8DFE8", highlightthickness=1)
        info_bar.pack(fill="x", padx=6, pady=(0, 6))

        tk.Label(
            info_bar,
            textvariable=self.var_counter,
            bg="#EEF2F7",
            fg="#1E293B",
            font=("Segoe UI", 9, "bold"),
        ).pack(side="left", padx=10, pady=6)

        self.lbl_pair_status = tk.Label(
            info_bar,
            textvariable=self.var_pair_status,
            bg="#EEF2F7",
            fg="#334155",
            font=("Segoe UI", 9, "bold"),
            padx=8,
            pady=2,
        )
        self.lbl_pair_status.pack(side="right", padx=10, pady=5)

        self.lbl_match_badge = tk.Label(
            info_bar,
            textvariable=self.var_match_badge,
            bg="#EEF2F7",
            fg="#9A3412",
            font=("Segoe UI", 9, "bold"),
            padx=8,
            pady=2,
        )
        self.lbl_match_badge.pack(side="right", padx=6, pady=5)

        # 3) Porovnání dvou fotek vedle sebe
        compare_frame = ttk.Frame(self)
        compare_frame.pack(fill="both", expand=True, padx=6, pady=(0, 6))
        compare_frame.columnconfigure(0, weight=1, uniform="side")
        compare_frame.columnconfigure(1, weight=1, uniform="side")
        compare_frame.rowconfigure(0, weight=1)

        self._left_ui = self._build_side_card(
            compare_frame,
            col=0,
            title="ORIGINÁL (Původní fotka)",
            header_bg="#DCFCE7",
            header_fg="#166534",
            is_left=True,
        )
        self._right_ui = self._build_side_card(
            compare_frame,
            col=1,
            title="DUPLIKÁT",
            header_bg="#FEF3C7",
            header_fg="#92400E",
            is_left=False,
        )

        # 4) Akční tlačítka pro aktuální pár
        actions = tk.Frame(self, bg="#FFFFFF", highlightbackground="#D8DFE8", highlightthickness=1)
        actions.pack(fill="x", padx=6, pady=(0, 4))

        btn_row = tk.Frame(actions, bg="#FFFFFF")
        btn_row.pack(fill="x", padx=10, pady=(8, 4))

        self.btn_prev = ttk.Button(btn_row, text="← Předchozí", command=self.prev_pair)
        self.btn_prev.pack(side="left", padx=(0, 8))

        self.btn_del_dup = ttk.Button(
            btn_row,
            text="Smazat duplikát (vpravo)",
            style="Primary.TButton",
            command=self.do_delete_duplicate,
        )
        self.btn_del_dup.pack(side="left", padx=(0, 6))

        self.btn_del_orig = ttk.Button(
            btn_row,
            text="Smazat originál (vlevo)",
            command=self.do_delete_original,
        )
        self.btn_del_orig.pack(side="left", padx=(0, 6))

        self.btn_keep_both = ttk.Button(
            btn_row,
            text="Zachovat obě",
            command=lambda: self.do_keep_both(promote=False),
        )
        self.btn_keep_both.pack(side="left", padx=(0, 6))

        self.btn_keep_promote = ttk.Button(
            btn_row,
            text="Zachovat obě + vyjmout z „duplikátů“",
            command=lambda: self.do_keep_both(promote=True),
        )
        self.btn_keep_promote.pack(side="left", padx=(0, 6))

        self.btn_next = ttk.Button(btn_row, text="Přeskočit →", command=self.next_pair)
        self.btn_next.pack(side="right")

        tk.Label(
            actions,
            text="Klávesové zkratky:  [D] Smazat duplikát   •   [O] Smazat originál   •   [K] Zachovat obě   •   [← / →] Přepnout pár",
            bg="#FFFFFF",
            fg="#64748B",
            font=("Segoe UI", 8),
        ).pack(anchor="w", padx=12, pady=(0, 6))

    def _build_side_card(
        self,
        parent: tk.Widget,
        col: int,
        title: str,
        header_bg: str,
        header_fg: str,
        is_left: bool,
    ) -> dict:
        pad = (0, 5) if is_left else (5, 0)
        card = tk.Frame(parent, bg="#FFFFFF", highlightbackground="#CBD5E1", highlightthickness=1)
        card.grid(row=0, column=col, sticky="nsew", padx=pad)
        card.rowconfigure(1, weight=1)
        card.columnconfigure(0, weight=1)

        # Barevná hlavička karty
        hdr = tk.Frame(card, bg=header_bg, height=30)
        hdr.grid(row=0, column=0, sticky="ew")
        hdr.pack_propagate(False)
        tk.Label(hdr, text=title, bg=header_bg, fg=header_fg, font=("Segoe UI", 9, "bold")).pack(
            side="left", padx=10, pady=4
        )

        # Náhled fotky
        img_box = tk.Frame(card, bg="#F8FAFC", height=255)
        img_box.grid(row=1, column=0, sticky="nsew", padx=8, pady=(8, 6))
        img_box.pack_propagate(False)

        img_lbl = tk.Label(
            img_box,
            text="Náhled fotky",
            bg="#F8FAFC",
            fg="#64748B",
            font=("Segoe UI", 9),
            cursor="hand2",
        )
        img_lbl.pack(fill="both", expand=True)
        img_lbl.bind("<Button-1>", lambda _e, left=is_left: self._open_current_file(left))

        # Podrobnosti o souboru
        details = tk.Frame(card, bg="#FFFFFF")
        details.grid(row=2, column=0, sticky="ew", padx=10, pady=(0, 6))
        details.columnconfigure(1, weight=1)

        fields = {}
        rows = [
            ("name", "Soubor:"),
            ("folder", "Složka:"),
            ("res", "Rozlišení:"),
            ("size", "Velikost:"),
            ("date", "Datum:"),
            ("loc", "Poloha:"),
        ]
        for r_idx, (key, caption) in enumerate(rows):
            tk.Label(details, text=caption, bg="#FFFFFF", fg="#64748B", font=("Segoe UI", 9)).grid(
                row=r_idx, column=0, sticky="w", padx=(0, 8), pady=1
            )
            val_lbl = tk.Label(
                details,
                text="—",
                bg="#FFFFFF",
                fg="#0F172A",
                font=("Segoe UI", 9, "bold" if key == "name" else "normal"),
                anchor="w",
                justify="left",
            )
            val_lbl.grid(row=r_idx, column=1, sticky="ew", pady=1)
            fields[key] = val_lbl

        # Tlačítka pro otevření fotky / složky
        open_row = tk.Frame(card, bg="#FFFFFF")
        open_row.grid(row=3, column=0, sticky="ew", padx=10, pady=(2, 8))
        btn_open_img = ttk.Button(
            open_row, text="Otevřít fotku", command=lambda left=is_left: self._open_current_file(left)
        )
        btn_open_img.pack(side="left", padx=(0, 6))
        btn_open_dir = ttk.Button(
            open_row, text="Zobrazit ve složce", command=lambda left=is_left: self._reveal_in_explorer(left)
        )
        btn_open_dir.pack(side="left")

        return {
            "img": img_lbl,
            "fields": fields,
            "btn_open_img": btn_open_img,
            "btn_open_dir": btn_open_dir,
        }

    # ------------------------------------------------------------------ Veřejné metody
    def prefill_and_scan(self, folder: str, scan_mode: str = "subfolders") -> None:
        if folder:
            self.var_folder.set(folder)
        self.var_scan_mode.set(scan_mode)
        self.start_scan()

    def sync_default_folder_if_empty(self) -> None:
        if not self.var_folder.get().strip():
            default = self._get_default_folder().strip()
            if default:
                self.var_folder.set(default)

    def handle_keypress(self, keysym: str) -> None:
        if not self._pairs:
            return
        k = keysym.lower()
        if k == "left":
            self.prev_pair()
        elif k == "right":
            self.next_pair()
        elif k == "d":
            self.do_delete_duplicate()
        elif k == "o":
            self.do_delete_original()
        elif k == "k":
            self.do_keep_both(promote=False)

    # ------------------------------------------------------------------ Skenování
    def _browse_folder(self) -> None:
        chosen = filedialog.askdirectory(title="Vyber složku ke kontrole duplikátů")
        if chosen:
            self.var_folder.set(chosen)

    def start_scan(self) -> None:
        self.sync_default_folder_if_empty()
        folder_str = self.var_folder.get().strip()
        if not folder_str or not Path(folder_str).is_dir():
            messagebox.showwarning(
                "Chybí složka",
                "Vyber prosím existující složku (obvykle cílovou složku po roztřídění fotek).",
            )
            return

        if self._scan_thread and self._scan_thread.is_alive():
            return

        self._cancel_event.clear()
        self.btn_scan.configure(state="disabled")
        self.btn_bulk_exact.configure(state="disabled")
        self._set_buttons_enabled(False)
        self._scan_eta = EtaEstimator(copy_weight_ratio=0.0)
        self._set_progress(0)
        self._set_status("Hledám a páruji duplikáty...")

        root_dir = Path(folder_str)
        scan_mode = self.var_scan_mode.get()
        dup_name = self._get_dup_folder_name()
        inc_videos = self._get_include_videos()

        def _prog(cur: int, tot: int, msg: str) -> None:
            pct, eta_str, speed_str = self._scan_eta.update("Hledání duplikátů", cur, tot)
            extra = f"   •   {eta_str}" + (f" ({speed_str})" if speed_str else "")
            self.after(0, lambda: (self._set_progress(pct, eta_str), self._set_status(f"{msg}{extra}")))

        def _worker() -> None:
            try:
                pairs = scan_duplicate_pairs(
                    root_dir=root_dir,
                    dup_folder_name=dup_name,
                    scan_mode=scan_mode,
                    include_videos=inc_videos,
                    check_visual=True,
                    visual_threshold=5,
                    progress_cb=_prog,
                    cancel_check=self._cancel_event.is_set,
                )
                self.after(0, lambda: self._on_scan_done(pairs))
            except Exception as exc:
                self.after(0, lambda: self._on_scan_error(str(exc)))

        self._scan_thread = threading.Thread(target=_worker, daemon=True)
        self._scan_thread.start()

    def _on_scan_done(self, pairs: List[DuplicatePair]) -> None:
        self.btn_scan.configure(state="normal")
        self._pairs = pairs
        self._current_idx = 0
        self._freed_bytes = 0
        took = format_elapsed_precise_cz(self._scan_eta.elapsed()) if hasattr(self, "_scan_eta") else ""
        took_lbl = f"hotovo za {took}" if took else ""
        self._set_progress(100, took_lbl)

        if not pairs:
            self._show_empty_state(
                "V této složce nebyly nalezeny žádné duplikáty.\n\n"
                "Tip: Pokud chceš hledat duplikáty v ještě neroztříděné složce,\n"
                "přepni nahoře volbu na „V celé složce (i neroztříděné)“."
            )
            self._set_status("Nenalezeny žádné duplikáty ke kontrole.")
            return

        self._set_status(f"Načteno {len(pairs)} párů duplikátů k ručnímu porovnání.")
        self._render_current_pair()

    def _on_scan_error(self, err: str) -> None:
        self.btn_scan.configure(state="normal")
        self._set_status(f"Chyba při hledání duplikátů: {err}")
        messagebox.showerror("Chyba", err)

    # ------------------------------------------------------------------ Zobrazení páru
    def _show_empty_state(self, message: str = "Vyber složku a klikni na „Načíst duplikáty“.") -> None:
        self._photo_left = None
        self._photo_right = None
        self.var_counter.set("Žádné duplikáty k zobrazení.")
        self.var_match_badge.set("")
        self.var_pair_status.set("")
        self.lbl_match_badge.configure(bg="#EEF2F7")
        self.lbl_pair_status.configure(bg="#EEF2F7")

        for ui in (self._left_ui, self._right_ui):
            ui["img"].configure(image="", text=message)
            for lbl in ui["fields"].values():
                lbl.configure(text="—", fg="#64748B")
        self._set_buttons_enabled(False)
        self.btn_bulk_exact.configure(state="disabled")

    def _set_buttons_enabled(self, enabled: bool) -> None:
        st = "normal" if enabled else "disabled"
        for b in (
            self.btn_prev,
            self.btn_next,
            self.btn_del_dup,
            self.btn_del_orig,
            self.btn_keep_both,
            self.btn_keep_promote,
        ):
            b.configure(state=st)
        for ui in (self._left_ui, self._right_ui):
            ui["btn_open_img"].configure(state=st)
            ui["btn_open_dir"].configure(state=st)

    def _update_counters_and_bulk(self) -> None:
        total = len(self._pairs)
        resolved = sum(1 for p in self._pairs if p.status != "pending")
        pending_exact = [p for p in self._pairs if p.status == "pending" and p.match_type == "exact"]

        self.var_counter.set(
            f"Pár {self._current_idx + 1} z {total}   •   Vyřešeno: {resolved}/{total}   •   "
            f"Uvolněno: {format_file_size(self._freed_bytes)}"
        )
        self.btn_bulk_exact.configure(state="normal" if pending_exact else "disabled")

    def _render_current_pair(self) -> None:
        if not self._pairs:
            self._show_empty_state()
            return

        self._current_idx = max(0, min(self._current_idx, len(self._pairs) - 1))
        pair = self._pairs[self._current_idx]
        self._update_counters_and_bulk()

        # Badge typu shody
        self.var_match_badge.set(f"  {pair.match_label}  ")
        if pair.match_type == "exact":
            self.lbl_match_badge.configure(bg="#FEE2E2", fg="#991B1B")
        elif pair.match_type == "visual":
            self.lbl_match_badge.configure(bg="#FFEDD5", fg="#9A3412")
        else:
            self.lbl_match_badge.configure(bg="#E0E7FF", fg="#3730A3")

        # Badge stavu páru
        status_map = {
            "pending": ("Čeká na rozhodnutí", "#E2E8F0", "#334155"),
            "deleted_dup": ("Smazán duplikát", "#DCFCE7", "#166534"),
            "deleted_orig": ("Smazán originál", "#DCFCE7", "#166534"),
            "kept_both": ("Zachovány obě", "#DBEAFE", "#1E40AF"),
            "kept_promoted": ("Zachovány obě (vyjmuto z duplikátů)", "#DBEAFE", "#1E40AF"),
            "skipped": ("Přeskočeno", "#F1F5F9", "#64748B"),
        }
        st_txt, st_bg, st_fg = status_map.get(pair.status, ("", "#EEF2F7", "#334155"))
        self.var_pair_status.set(f"  {st_txt}  ")
        self.lbl_pair_status.configure(bg=st_bg, fg=st_fg)

        # Náhledy
        self._load_side(self._left_ui, pair.original_path, pair.original_meta, pair.original_loc, pair.duplicate_meta, True)
        self._load_side(self._right_ui, pair.duplicate_path, pair.duplicate_meta, pair.duplicate_loc, pair.original_meta, False)

        # Aktivace tlačítek podle stavu
        is_pending = pair.status in ("pending", "skipped")
        self.btn_prev.configure(state="normal" if self._current_idx > 0 else "disabled")
        self.btn_next.configure(state="normal" if self._current_idx < len(self._pairs) - 1 else "disabled")

        orig_exists = pair.original_path.exists()
        dup_exists = pair.duplicate_path.exists()

        self.btn_del_dup.configure(state="normal" if (is_pending and dup_exists) else "disabled")
        self.btn_del_orig.configure(state="normal" if (is_pending and orig_exists) else "disabled")
        self.btn_keep_both.configure(state="normal" if is_pending else "disabled")
        self.btn_keep_promote.configure(
            state="normal" if (is_pending and pair.in_dup_subfolder and dup_exists) else "disabled"
        )
        self._left_ui["btn_open_img"].configure(state="normal" if orig_exists else "disabled")
        self._left_ui["btn_open_dir"].configure(state="normal" if orig_exists else "disabled")
        self._right_ui["btn_open_img"].configure(state="normal" if dup_exists else "disabled")
        self._right_ui["btn_open_dir"].configure(state="normal" if dup_exists else "disabled")

    def _load_side(
        self,
        ui: dict,
        path: Path,
        meta,
        loc_text: str,
        other_meta,
        is_left: bool,
    ) -> None:
        # Náhled obrázku
        if not path.exists():
            ui["img"].configure(image="", text="(Soubor již byl smazán nebo přesunut)")
            if is_left:
                self._photo_left = None
            else:
                self._photo_right = None
        elif meta.is_video:
            ui["img"].configure(
                image="",
                text=f"Video soubor ({path.suffix.upper()})\n\nKliknutím otevřeš v přehrávači",
            )
            if is_left:
                self._photo_left = None
            else:
                self._photo_right = None
        else:
            thumb = render_thumbnail(path, max_size=(390, 245))
            if thumb is not None:
                photo = ImageTk.PhotoImage(thumb)
                if is_left:
                    self._photo_left = photo
                else:
                    self._photo_right = photo
                ui["img"].configure(image=photo, text="")
            else:
                ui["img"].configure(image="", text=f"Náhled nedostupný ({path.suffix.upper()})\nKliknutím otevřeš")
                if is_left:
                    self._photo_left = None
                else:
                    self._photo_right = None

        # Vyplnění podrobností + zelené zvýraznění lepší hodnoty
        fields = ui["fields"]
        fields["name"].configure(text=path.name, fg="#0F172A")

        folder_str = str(path.parent)
        if len(folder_str) > 52:
            folder_str = "…" + folder_str[-51:]
        fields["folder"].configure(text=folder_str, fg="#334155")

        res_better = meta.pixel_count > other_meta.pixel_count and meta.pixel_count > 0
        fields["res"].configure(
            text=format_resolution(meta.width, meta.height) + ("  ★ vyšší" if res_better else ""),
            fg="#15803D" if res_better else "#0F172A",
            font=("Segoe UI", 9, "bold" if res_better else "normal"),
        )

        size_better = meta.file_size > other_meta.file_size
        fields["size"].configure(
            text=format_file_size(meta.file_size) + ("  ★ větší" if size_better else ""),
            fg="#15803D" if size_better else "#0F172A",
            font=("Segoe UI", 9, "bold" if size_better else "normal"),
        )

        dt_str = meta.capture_dt.strftime("%Y-%m-%d %H:%M:%S") if meta.capture_dt else "Bez data"
        has_real_exif = meta.date_source in ("EXIF", "Video")
        other_real_exif = other_meta.date_source in ("EXIF", "Video")
        date_better = has_real_exif and not other_real_exif
        fields["date"].configure(
            text=f"{dt_str} ({meta.date_source})",
            fg="#15803D" if date_better else "#0F172A",
            font=("Segoe UI", 9, "bold" if date_better else "normal"),
        )

        gps_better = (meta.gps is not None) and (other_meta.gps is None)
        fields["loc"].configure(
            text=loc_text or "Bez GPS",
            fg="#15803D" if gps_better else "#0F172A",
            font=("Segoe UI", 9, "bold" if gps_better else "normal"),
        )

    # ------------------------------------------------------------------ Rozhodování
    def _advance_to_next_pending(self) -> None:
        if not self._pairs:
            return
        total = len(self._pairs)
        for offset in range(1, total + 1):
            idx = (self._current_idx + offset) % total
            if self._pairs[idx].status == "pending":
                self._current_idx = idx
                self._render_current_pair()
                return
        # Vše vyřešeno
        self._render_current_pair()
        self._set_status(
            f"Všechny duplikáty ({total}) vyřešeny! Celkem uvolněno: {format_file_size(self._freed_bytes)}."
        )
        messagebox.showinfo(
            "Hotovo",
            f"Všech {total} párů duplikátů je vyřešeno.\n"
            f"Uvolněné místo: {format_file_size(self._freed_bytes)}",
        )

    def prev_pair(self) -> None:
        if self._pairs and self._current_idx > 0:
            self._current_idx -= 1
            self._render_current_pair()

    def next_pair(self) -> None:
        if not self._pairs:
            return
        pair = self._pairs[self._current_idx]
        if pair.status == "pending":
            pair.status = "skipped"
        if self._current_idx < len(self._pairs) - 1:
            self._current_idx += 1
        self._render_current_pair()

    def do_delete_duplicate(self) -> None:
        if not self._pairs:
            return
        pair = self._pairs[self._current_idx]
        if pair.status not in ("pending", "skipped") or not pair.duplicate_path.exists():
            return
        try:
            sz = pair.duplicate_meta.file_size
            action_delete_duplicate(pair, use_recycle_bin=self.var_recycle_bin.get())
            self._freed_bytes += sz
            where = "do Koše" if self.var_recycle_bin.get() else "trvale"
            self._set_status(f"Smazán duplikát ({where}): {pair.duplicate_path.name}")
            self._advance_to_next_pending()
        except Exception as exc:
            messagebox.showerror("Chyba mazání", str(exc))

    def do_delete_original(self) -> None:
        if not self._pairs:
            return
        pair = self._pairs[self._current_idx]
        if pair.status not in ("pending", "skipped") or not pair.original_path.exists():
            return
        try:
            old_orig = pair.original_path
            sz = pair.original_meta.file_size
            new_kept = action_delete_original(
                pair,
                promote_duplicate=True,
                use_recycle_bin=self.var_recycle_bin.get(),
            )
            self._freed_bytes += sz

            # Pokud na stejný originál odkazují další čekající páry, aktualizujeme je na novou zachovanou fotku
            if new_kept and new_kept.exists():
                new_meta = extract_metadata(new_kept, use_mtime_fallback=True)
                for other in self._pairs:
                    if other is not pair and other.original_path == old_orig and other.status in ("pending", "skipped"):
                        other.original_path = new_kept
                        other.original_meta = new_meta
                        other.original_loc = pair.duplicate_loc

            where = "do Koše" if self.var_recycle_bin.get() else "trvale"
            self._set_status(f"Smazán originál ({where}): {old_orig.name} (nahrazen pravou fotkou)")
            self._advance_to_next_pending()
        except Exception as exc:
            messagebox.showerror("Chyba mazání", str(exc))

    def do_keep_both(self, promote: bool = False) -> None:
        if not self._pairs:
            return
        pair = self._pairs[self._current_idx]
        if pair.status not in ("pending", "skipped"):
            return
        try:
            action_keep_both(pair, promote_out_of_dups=promote)
            if promote:
                self._set_status(f"Zachovány obě, fotka přesunuta z duplikátů k originálu: {pair.duplicate_path.name}")
            else:
                self._set_status(f"Zachovány obě fotky: {pair.original_path.name} + {pair.duplicate_path.name}")
            self._advance_to_next_pending()
        except Exception as exc:
            messagebox.showerror("Chyba", str(exc))

    def _bulk_delete_exact(self) -> None:
        pending_exact = [p for p in self._pairs if p.status == "pending" and p.match_type == "exact"]
        if not pending_exact:
            return
        total_bytes = sum(p.duplicate_meta.file_size for p in pending_exact)
        where = "přesunuty do Koše Windows" if self.var_recycle_bin.get() else "TRVALE smazány"
        ok = messagebox.askyesno(
            "Hromadné promazání 100% totožných duplikátů",
            f"Opravdu chceš smazat všech {len(pending_exact)} zbývajících 100% totožných (SHA-256) duplikátů?\n"
            f"• Soubory budou {where}.\n"
            f"• Originály zůstanou nedotčené.\n"
            f"• Vizuálně podobné fotky (dHash) zůstanou k tvému ručnímu rozhodnutí.\n"
            f"• Uvolní se celkem: {format_file_size(total_bytes)}",
        )
        if not ok:
            return

        deleted = 0
        errors = []
        for p in pending_exact:
            try:
                sz = p.duplicate_meta.file_size
                action_delete_duplicate(p, use_recycle_bin=self.var_recycle_bin.get())
                self._freed_bytes += sz
                deleted += 1
            except Exception as exc:
                errors.append(f"{p.duplicate_path.name}: {exc}")

        msg = f"Smazáno {deleted} totožných duplikátů ({format_file_size(total_bytes)})."
        if errors:
            msg += f"\nChyby ({len(errors)}): {errors[0]}"
        self._set_status(msg)
        self._advance_to_next_pending()
        if errors:
            messagebox.showwarning("Dokončeno s chybami", msg)

    # ------------------------------------------------------------------ Otevírání souborů
    def _open_current_file(self, is_left: bool) -> None:
        if not self._pairs:
            return
        pair = self._pairs[self._current_idx]
        p = pair.original_path if is_left else pair.duplicate_path
        if p.exists():
            try:
                os.startfile(str(p))
            except Exception as exc:
                messagebox.showerror("Nelze otevřít", str(exc))

    def _reveal_in_explorer(self, is_left: bool) -> None:
        if not self._pairs:
            return
        pair = self._pairs[self._current_idx]
        p = pair.original_path if is_left else pair.duplicate_path
        if p.exists():
            try:
                subprocess.Popen(["explorer", "/select,", str(p.resolve())])
            except Exception:
                os.startfile(str(p.parent))
