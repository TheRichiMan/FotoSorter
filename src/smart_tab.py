"""Záložka pokročilých chytrých funkcí v přehledném dvousloupcovém rozložení."""

from __future__ import annotations

import tkinter as tk
from tkinter import ttk
from typing import Callable, Dict

from .sorter import VIDEO_SEPARATE_LABELS


class SmartFeaturesTab(ttk.Frame):
    def __init__(self, parent: tk.Widget, on_change: Callable[[], None]) -> None:
        super().__init__(parent)
        self._on_change = on_change

        self._vid_key_to_lbl: Dict[str, str] = dict(VIDEO_SEPARATE_LABELS)
        self._vid_lbl_to_key: Dict[str, str] = {v: k for k, v in VIDEO_SEPARATE_LABELS.items()}

        # #1 Události a sériové snímky
        self.var_auto_events = tk.BooleanVar(value=False)
        self.var_event_gap_hours = tk.IntVar(value=6)
        self.var_event_min_photos = tk.IntVar(value=5)

        self.var_separate_bursts = tk.BooleanVar(value=False)
        self.var_burst_window_sec = tk.IntVar(value=2)
        self.var_burst_min_photos = tk.IntVar(value=3)
        self.var_burst_folder = tk.StringVar(value="série")

        # #2 Videa, RAW a fotoaparáty
        self.var_video_mode_lbl = tk.StringVar(value=VIDEO_SEPARATE_LABELS["none"])
        self.var_videos_folder = tk.StringVar(value="Videa")
        self.var_separate_raws = tk.BooleanVar(value=False)
        self.var_raws_folder = tk.StringVar(value="RAW")
        self.var_group_by_camera = tk.BooleanVar(value=False)

        # #3 Screenshoty a chaty
        self.var_separate_scr_chat = tk.BooleanVar(value=False)
        self.var_scr_folder = tk.StringVar(value="Screenshoty")
        self.var_chat_folder = tk.StringVar(value="Zprávy_a_chaty")

        # #4 Rozmazané a poškozené
        self.var_detect_corrupt = tk.BooleanVar(value=False)
        self.var_corrupt_folder = tk.StringVar(value="Poškozené")
        self.var_detect_blurry = tk.BooleanVar(value=False)
        self.var_blur_threshold = tk.IntVar(value=45)
        self.var_blurry_folder = tk.StringVar(value="rozmazané")

        # #5 Google Takeout JSON & Time Shift
        self.var_use_takeout_json = tk.BooleanVar(value=True)
        self.var_shift_hours = tk.IntVar(value=0)
        self.var_shift_minutes = tk.IntVar(value=0)
        self.var_shift_filter = tk.StringVar(value="")

        self._build_ui()
        self._refresh_states()

    def _build_ui(self) -> None:
        grid_wrap = ttk.Frame(self)
        grid_wrap.pack(fill="both", expand=True, padx=6, pady=6)
        grid_wrap.columnconfigure(0, weight=1)
        grid_wrap.columnconfigure(1, weight=1)

        # --- Karta 1 (vlevo nahoře): Události a sériové snímky ---
        c1 = ttk.LabelFrame(
            grid_wrap,
            text="  1. Automatické události a sériové snímky (Burst)  ",
            padding=(10, 6),
        )
        c1.grid(row=0, column=0, sticky="nsew", padx=(0, 5), pady=(0, 6))

        ttk.Checkbutton(
            c1,
            text="Seskupovat nepojmenované fotky do událostí podle mezer v čase",
            variable=self.var_auto_events,
            command=self._changed,
        ).pack(anchor="w", pady=(0, 3))

        ev_row = ttk.Frame(c1, style="Card.TFrame")
        ev_row.pack(fill="x", padx=(22, 0), pady=(0, 5))
        ttk.Label(ev_row, text="Pauza aspoň:", style="Muted.TLabel").pack(side="left", padx=(0, 5))
        self.sp_ev_gap = ttk.Spinbox(
            ev_row, from_=1, to=72, width=4, textvariable=self.var_event_gap_hours, command=self._changed
        )
        self.sp_ev_gap.pack(side="left")
        ttk.Label(ev_row, text="h   |   Min. fotek:", style="Muted.TLabel").pack(side="left", padx=(6, 5))
        self.sp_ev_min = ttk.Spinbox(
            ev_row, from_=2, to=100, width=4, textvariable=self.var_event_min_photos, command=self._changed
        )
        self.sp_ev_min.pack(side="left")

        ttk.Separator(c1, orient="horizontal").pack(fill="x", pady=4)

        ttk.Checkbutton(
            c1,
            text="Oddělit sériové snímky (nejostřejší zůstane hlavní, zbytek bokem)",
            variable=self.var_separate_bursts,
            command=self._changed,
        ).pack(anchor="w", pady=(2, 3))

        br_row = ttk.Frame(c1, style="Card.TFrame")
        br_row.pack(fill="x", padx=(22, 0))
        ttk.Label(br_row, text="Okno:", style="Muted.TLabel").pack(side="left", padx=(0, 4))
        self.sp_br_sec = ttk.Spinbox(
            br_row, from_=1, to=10, width=3, textvariable=self.var_burst_window_sec, command=self._changed
        )
        self.sp_br_sec.pack(side="left")
        ttk.Label(br_row, text="s  |  Min.:", style="Muted.TLabel").pack(side="left", padx=(5, 4))
        self.sp_br_min = ttk.Spinbox(
            br_row, from_=2, to=20, width=3, textvariable=self.var_burst_min_photos, command=self._changed
        )
        self.sp_br_min.pack(side="left")
        ttk.Label(br_row, text=" |  Složka:", style="Muted.TLabel").pack(side="left", padx=(5, 4))
        self.ent_br_folder = ttk.Entry(br_row, textvariable=self.var_burst_folder, width=11)
        self.ent_br_folder.pack(side="left")

        # --- Karta 2 (vpravo nahoře): Videa, RAW a fotoaparáty ---
        c2 = ttk.LabelFrame(
            grid_wrap,
            text="  2. Oddělení videí, RAW souborů a fotoaparátů  ",
            padding=(10, 6),
        )
        c2.grid(row=0, column=1, sticky="nsew", padx=(5, 0), pady=(0, 6))

        vid_row1 = ttk.Frame(c2, style="Card.TFrame")
        vid_row1.pack(fill="x", pady=(0, 3))
        ttk.Label(vid_row1, text="Videa:", style="Card.TLabel").pack(side="left", padx=(0, 6))
        self.combo_vid = ttk.Combobox(
            vid_row1,
            textvariable=self.var_video_mode_lbl,
            values=list(VIDEO_SEPARATE_LABELS.values()),
            state="readonly",
            width=44,
        )
        self.combo_vid.pack(side="left", fill="x", expand=True)
        self.combo_vid.bind("<<ComboboxSelected>>", lambda _e: self._changed())

        vid_row2 = ttk.Frame(c2, style="Card.TFrame")
        vid_row2.pack(fill="x", padx=(22, 0), pady=(0, 5))
        ttk.Label(vid_row2, text="Název složky pro videa:", style="Muted.TLabel").pack(side="left", padx=(0, 6))
        self.ent_vid_folder = ttk.Entry(vid_row2, textvariable=self.var_videos_folder, width=14)
        self.ent_vid_folder.pack(side="left")

        raw_row = ttk.Frame(c2, style="Card.TFrame")
        raw_row.pack(fill="x", pady=(1, 4))
        ttk.Checkbutton(
            raw_row,
            text="Oddělit RAW fotky (.CR2, .CR3, .NEF, .ARW, .DNG…) do podsložky:",
            variable=self.var_separate_raws,
            command=self._changed,
        ).pack(side="left")
        self.ent_raw_folder = ttk.Entry(raw_row, textvariable=self.var_raws_folder, width=10)
        self.ent_raw_folder.pack(side="left", padx=(6, 0))

        ttk.Checkbutton(
            c2,
            text="Přidat podsložku podle modelu fotoaparátu / telefonu z EXIFu (např. iPhone 15)",
            variable=self.var_group_by_camera,
            command=self._changed,
        ).pack(anchor="w", pady=(2, 0))

        # --- Karta 3 (vlevo uprostřed): Screenshoty a chaty ---
        c3 = ttk.LabelFrame(
            grid_wrap,
            text="  3. Snímky obrazovky a obrázky z chatů (WhatsApp, Messenger…)  ",
            padding=(10, 6),
        )
        c3.grid(row=1, column=0, sticky="nsew", padx=(0, 5), pady=(0, 6))

        ttk.Checkbutton(
            c3,
            text="Oddělit screenshoty a přeposlané soubory z chatů mimo běžné fotky",
            variable=self.var_separate_scr_chat,
            command=self._changed,
        ).pack(anchor="w", pady=(0, 4))

        sc_row1 = ttk.Frame(c3, style="Card.TFrame")
        sc_row1.pack(fill="x", padx=(22, 0), pady=(0, 3))
        ttk.Label(sc_row1, text="Složka pro screenshoty:", style="Muted.TLabel").pack(side="left", padx=(0, 6))
        self.ent_scr = ttk.Entry(sc_row1, textvariable=self.var_scr_folder, width=18)
        self.ent_scr.pack(side="left")

        sc_row2 = ttk.Frame(c3, style="Card.TFrame")
        sc_row2.pack(fill="x", padx=(22, 0))
        ttk.Label(sc_row2, text="Složka pro chaty (WhatsApp aj.):", style="Muted.TLabel").pack(side="left", padx=(0, 6))
        self.ent_chat = ttk.Entry(sc_row2, textvariable=self.var_chat_folder, width=18)
        self.ent_chat.pack(side="left")

        # --- Karta 4 (vpravo uprostřed): Rozmazané a poškozené fotky ---
        c4 = ttk.LabelFrame(
            grid_wrap,
            text="  4. Kontrola rozmazaných a poškozených fotek  ",
            padding=(10, 6),
        )
        c4.grid(row=1, column=1, sticky="nsew", padx=(5, 0), pady=(0, 6))

        cor_row = ttk.Frame(c4, style="Card.TFrame")
        cor_row.pack(fill="x", pady=(0, 4))
        ttk.Checkbutton(
            cor_row,
            text="Odložit poškozené / nečitelné obrázky do složky:",
            variable=self.var_detect_corrupt,
            command=self._changed,
        ).pack(side="left")
        self.ent_corrupt = ttk.Entry(cor_row, textvariable=self.var_corrupt_folder, width=14)
        self.ent_corrupt.pack(side="left", padx=(6, 0))

        ttk.Checkbutton(
            c4,
            text="Odložit silně rozmazané fotky do podsložky u daného měsíce",
            variable=self.var_detect_blurry,
            command=self._changed,
        ).pack(anchor="w", pady=(2, 3))

        bl_row = ttk.Frame(c4, style="Card.TFrame")
        bl_row.pack(fill="x", padx=(22, 0))
        ttk.Label(bl_row, text="Práh ostrosti (45 = doporučeno):", style="Muted.TLabel").pack(side="left", padx=(0, 6))
        self.sp_blur = ttk.Spinbox(
            bl_row, from_=5, to=300, increment=5, width=5, textvariable=self.var_blur_threshold, command=self._changed
        )
        self.sp_blur.pack(side="left")
        ttk.Label(bl_row, text="  |  Podsložka:", style="Muted.TLabel").pack(side="left", padx=(6, 6))
        self.ent_blur_folder = ttk.Entry(bl_row, textvariable=self.var_blurry_folder, width=13)
        self.ent_blur_folder.pack(side="left")

        # --- Karta 5 (dole přes oba sloupce): Google Takeout & Posun času (Time Shift) ---
        c5 = ttk.LabelFrame(
            grid_wrap,
            text="  5. Google Fotky (Takeout JSON) a oprava posunutého času z foťáku (Time Shift)  ",
            padding=(10, 6),
        )
        c5.grid(row=2, column=0, columnspan=2, sticky="ew")

        ttk.Checkbutton(
            c5,
            text="Automaticky obnovit chybějící datum pořízení a GPS souřadnice z Google Takeout (.json) souborů",
            variable=self.var_use_takeout_json,
            command=self._changed,
        ).pack(anchor="w", pady=(0, 5))

        ttk.Separator(c5, orient="horizontal").pack(fill="x", pady=4)

        ts_row = ttk.Frame(c5, style="Card.TFrame")
        ts_row.pack(fill="x", pady=(2, 0))
        ttk.Label(ts_row, text="Posunout čas pořízení o:", style="Card.TLabel").pack(side="left", padx=(0, 8))
        ttk.Label(ts_row, text="Hodiny:", style="Muted.TLabel").pack(side="left", padx=(0, 4))
        ttk.Spinbox(ts_row, from_=-720, to=720, width=5, textvariable=self.var_shift_hours, command=self._changed).pack(
            side="left", padx=(0, 10)
        )
        ttk.Label(ts_row, text="Minuty:", style="Muted.TLabel").pack(side="left", padx=(0, 4))
        ttk.Spinbox(ts_row, from_=-59, to=59, width=4, textvariable=self.var_shift_minutes, command=self._changed).pack(
            side="left", padx=(0, 10)
        )
        ttk.Button(
            ts_row,
            text="0:00",
            width=6,
            command=lambda: (self.var_shift_hours.set(0), self.var_shift_minutes.set(0), self._changed()),
        ).pack(side="left", padx=(0, 16))

        ttk.Label(ts_row, text="Jen pro zařízení/název:", style="Muted.TLabel").pack(side="left", padx=(0, 6))
        ttk.Entry(ts_row, textvariable=self.var_shift_filter, width=18).pack(side="left")
        ttk.Label(ts_row, text="(např. Canon, prázdné = vše)", style="Muted.TLabel").pack(side="left", padx=(6, 0))

    def _video_mode_key(self) -> str:
        return self._vid_lbl_to_key.get(self.var_video_mode_lbl.get(), "none")

    def _changed(self) -> None:
        self._refresh_states()
        self._on_change()

    def _refresh_states(self) -> None:
        ev_st = "normal" if self.var_auto_events.get() else "disabled"
        self.sp_ev_gap.configure(state=ev_st)
        self.sp_ev_min.configure(state=ev_st)

        br_st = "normal" if self.var_separate_bursts.get() else "disabled"
        self.sp_br_sec.configure(state=br_st)
        self.sp_br_min.configure(state=br_st)
        self.ent_br_folder.configure(state=br_st)

        self.ent_vid_folder.configure(state="normal" if self._video_mode_key() != "none" else "disabled")
        self.ent_raw_folder.configure(state="normal" if self.var_separate_raws.get() else "disabled")

        sc_st = "normal" if self.var_separate_scr_chat.get() else "disabled"
        self.ent_scr.configure(state=sc_st)
        self.ent_chat.configure(state=sc_st)

        self.ent_corrupt.configure(state="normal" if self.var_detect_corrupt.get() else "disabled")

        bl_st = "normal" if self.var_detect_blurry.get() else "disabled"
        self.sp_blur.configure(state=bl_st)
        self.ent_blur_folder.configure(state=bl_st)

    def active_summary(self) -> str:
        """Krátký souhrn zapnutých chytrých funkcí pro zobrazení na 1. záložce."""
        parts = []
        if self.var_use_takeout_json.get():
            parts.append("Google Takeout JSON")
        v_mode = self._video_mode_key()
        if v_mode == "subfolder":
            parts.append("Videa v podsložce")
        elif v_mode == "root":
            parts.append("Videa zvlášť")
        if self.var_separate_raws.get():
            parts.append("RAW zvlášť")
        if self.var_group_by_camera.get():
            parts.append("Podle fotoaparátu")
        if self.var_auto_events.get():
            parts.append("Události podle mezer")
        if self.var_separate_bursts.get():
            parts.append("Série (burst)")
        if self.var_separate_scr_chat.get():
            parts.append("Screenshoty/chaty")
        if self.var_detect_corrupt.get():
            parts.append("Poškozené")
        if self.var_detect_blurry.get():
            parts.append("Rozmazané")
        try:
            sh = int(self.var_shift_hours.get())
            sm = int(self.var_shift_minutes.get())
        except Exception:
            sh, sm = 0, 0
        if sh or sm:
            parts.append(f"Posun času {sh:+d}h {sm:+d}m")
        return ", ".join(parts) if parts else "žádné aktivní"

    def to_dict(self) -> Dict[str, object]:
        def _safe_int(var: tk.IntVar, default: int) -> int:
            try:
                return int(var.get())
            except Exception:
                return default

        return {
            "auto_events": self.var_auto_events.get(),
            "event_gap_hours": _safe_int(self.var_event_gap_hours, 6),
            "event_min_photos": _safe_int(self.var_event_min_photos, 5),
            "separate_bursts": self.var_separate_bursts.get(),
            "burst_window_sec": _safe_int(self.var_burst_window_sec, 2),
            "burst_min_photos": _safe_int(self.var_burst_min_photos, 3),
            "burst_folder": self.var_burst_folder.get().strip() or "série",
            "separate_videos_mode": self._video_mode_key(),
            "videos_folder": self.var_videos_folder.get().strip() or "Videa",
            "separate_raws": self.var_separate_raws.get(),
            "raws_folder": self.var_raws_folder.get().strip() or "RAW",
            "group_by_camera": self.var_group_by_camera.get(),
            "separate_scr_chat": self.var_separate_scr_chat.get(),
            "scr_folder": self.var_scr_folder.get().strip() or "Screenshoty",
            "chat_folder": self.var_chat_folder.get().strip() or "Zprávy_a_chaty",
            "detect_corrupt": self.var_detect_corrupt.get(),
            "corrupt_folder": self.var_corrupt_folder.get().strip() or "Poškozené",
            "detect_blurry": self.var_detect_blurry.get(),
            "blur_threshold": _safe_int(self.var_blur_threshold, 45),
            "blurry_folder": self.var_blurry_folder.get().strip() or "rozmazané",
            "use_takeout_json": self.var_use_takeout_json.get(),
            "shift_hours": _safe_int(self.var_shift_hours, 0),
            "shift_minutes": _safe_int(self.var_shift_minutes, 0),
            "shift_filter": self.var_shift_filter.get().strip(),
        }

    def from_dict(self, data: Dict[str, object]) -> None:
        self.var_auto_events.set(bool(data.get("auto_events", False)))
        self.var_event_gap_hours.set(int(data.get("event_gap_hours", 6)))  # type: ignore[arg-type]
        self.var_event_min_photos.set(int(data.get("event_min_photos", 5)))  # type: ignore[arg-type]
        self.var_separate_bursts.set(bool(data.get("separate_bursts", False)))
        self.var_burst_window_sec.set(int(data.get("burst_window_sec", 2)))  # type: ignore[arg-type]
        self.var_burst_min_photos.set(int(data.get("burst_min_photos", 3)))  # type: ignore[arg-type]
        self.var_burst_folder.set(str(data.get("burst_folder", "série")))

        vm = str(data.get("separate_videos_mode", "none"))
        if vm in self._vid_key_to_lbl:
            self.var_video_mode_lbl.set(self._vid_key_to_lbl[vm])
        self.var_videos_folder.set(str(data.get("videos_folder", "Videa")))
        self.var_separate_raws.set(bool(data.get("separate_raws", False)))
        self.var_raws_folder.set(str(data.get("raws_folder", "RAW")))
        self.var_group_by_camera.set(bool(data.get("group_by_camera", False)))

        self.var_separate_scr_chat.set(bool(data.get("separate_scr_chat", False)))
        self.var_scr_folder.set(str(data.get("scr_folder", "Screenshoty")))
        self.var_chat_folder.set(str(data.get("chat_folder", "Zprávy_a_chaty")))
        self.var_detect_corrupt.set(bool(data.get("detect_corrupt", False)))
        self.var_corrupt_folder.set(str(data.get("corrupt_folder", "Poškozené")))
        self.var_detect_blurry.set(bool(data.get("detect_blurry", False)))
        self.var_blur_threshold.set(int(data.get("blur_threshold", 45)))  # type: ignore[arg-type]
        self.var_blurry_folder.set(str(data.get("blurry_folder", "rozmazané")))
        self.var_use_takeout_json.set(bool(data.get("use_takeout_json", True)))
        self.var_shift_hours.set(int(data.get("shift_hours", 0)))  # type: ignore[arg-type]
        self.var_shift_minutes.set(int(data.get("shift_minutes", 0)))  # type: ignore[arg-type]
        self.var_shift_filter.set(str(data.get("shift_filter", "")))
        self._refresh_states()
