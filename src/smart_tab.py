"""Záložka pokročilých chytrých funkcí: události a série, screenshoty/chaty, ostrost/poškození a posun času."""

from __future__ import annotations

import tkinter as tk
from tkinter import ttk
from typing import Callable, Dict


class SmartFeaturesTab(ttk.Frame):
    def __init__(self, parent: tk.Widget, on_change: Callable[[], None]) -> None:
        super().__init__(parent)
        self._on_change = on_change

        # #1 Události a sériové snímky
        self.var_auto_events = tk.BooleanVar(value=False)
        self.var_event_gap_hours = tk.IntVar(value=6)
        self.var_event_min_photos = tk.IntVar(value=5)

        self.var_separate_bursts = tk.BooleanVar(value=False)
        self.var_burst_window_sec = tk.IntVar(value=2)
        self.var_burst_min_photos = tk.IntVar(value=3)
        self.var_burst_folder = tk.StringVar(value="série")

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

        # #6 Oprava posunutého času (Time Shift)
        self.var_shift_hours = tk.IntVar(value=0)
        self.var_shift_minutes = tk.IntVar(value=0)
        self.var_shift_filter = tk.StringVar(value="")

        self._build_ui()
        self._refresh_states()

    def _build_ui(self) -> None:
        # 1) Události podle časových mezer + Sériové snímky
        c1 = ttk.LabelFrame(
            self,
            text="  1. Automatické události a sériové snímky (Burst)  ",
            padding=(12, 8),
        )
        c1.pack(fill="x", padx=6, pady=(8, 5))

        ttk.Checkbutton(
            c1,
            text="Automaticky seskupovat fotky bez pojmenované složky do událostí podle mezer v čase",
            variable=self.var_auto_events,
            command=self._changed,
        ).pack(anchor="w", pady=(0, 3))

        ev_row = ttk.Frame(c1, style="Card.TFrame")
        ev_row.pack(fill="x", padx=(24, 0), pady=(0, 6))
        ttk.Label(ev_row, text="Nová událost po pauze alespoň:", style="Muted.TLabel").pack(side="left", padx=(0, 6))
        self.sp_ev_gap = ttk.Spinbox(ev_row, from_=1, to=72, width=4, textvariable=self.var_event_gap_hours)
        self.sp_ev_gap.pack(side="left")
        ttk.Label(ev_row, text="hodin   |   Minimálně fotek v události:", style="Muted.TLabel").pack(
            side="left", padx=(6, 6)
        )
        self.sp_ev_min = ttk.Spinbox(ev_row, from_=2, to=100, width=4, textvariable=self.var_event_min_photos)
        self.sp_ev_min.pack(side="left")

        ttk.Separator(c1, orient="horizontal").pack(fill="x", pady=5)

        ttk.Checkbutton(
            c1,
            text="Oddělit sériové snímky (rychlá sekvence) – nejostřejší zůstane hlavní, zbytek půjde bokem",
            variable=self.var_separate_bursts,
            command=self._changed,
        ).pack(anchor="w", pady=(2, 3))

        br_row = ttk.Frame(c1, style="Card.TFrame")
        br_row.pack(fill="x", padx=(24, 0))
        ttk.Label(br_row, text="Max. rozestup snímků:", style="Muted.TLabel").pack(side="left", padx=(0, 6))
        self.sp_br_sec = ttk.Spinbox(br_row, from_=1, to=10, width=4, textvariable=self.var_burst_window_sec)
        self.sp_br_sec.pack(side="left")
        ttk.Label(br_row, text="s   |   Min. snímků v sérii:", style="Muted.TLabel").pack(side="left", padx=(6, 6))
        self.sp_br_min = ttk.Spinbox(br_row, from_=2, to=20, width=4, textvariable=self.var_burst_min_photos)
        self.sp_br_min.pack(side="left")
        ttk.Label(br_row, text="   |   Podsložka:", style="Muted.TLabel").pack(side="left", padx=(6, 6))
        self.ent_br_folder = ttk.Entry(br_row, textvariable=self.var_burst_folder, width=14)
        self.ent_br_folder.pack(side="left")

        # 2) Screenshoty a chaty
        c2 = ttk.LabelFrame(
            self,
            text="  2. Oddělení snímků obrazovky a obrázků z chatů (WhatsApp, Messenger…)  ",
            padding=(12, 8),
        )
        c2.pack(fill="x", padx=6, pady=5)

        ttk.Checkbutton(
            c2,
            text="Oddělit snímky obrazovky (Screenshots) a přeposlané fotky z chatů mimo běžné fotky",
            variable=self.var_separate_scr_chat,
            command=self._changed,
        ).pack(anchor="w", pady=(0, 4))

        sc_row = ttk.Frame(c2, style="Card.TFrame")
        sc_row.pack(fill="x", padx=(24, 0))
        ttk.Label(sc_row, text="Složka pro snímky obrazovky:", style="Muted.TLabel").pack(side="left", padx=(0, 6))
        self.ent_scr = ttk.Entry(sc_row, textvariable=self.var_scr_folder, width=18)
        self.ent_scr.pack(side="left", padx=(0, 18))
        ttk.Label(sc_row, text="Složka pro chaty (WhatsApp aj.):", style="Muted.TLabel").pack(side="left", padx=(0, 6))
        self.ent_chat = ttk.Entry(sc_row, textvariable=self.var_chat_folder, width=18)
        self.ent_chat.pack(side="left")

        # 3) Detekce rozmazaných a poškozených fotek
        c3 = ttk.LabelFrame(
            self,
            text="  3. Kontrola rozmazaných a poškozených fotek  ",
            padding=(12, 8),
        )
        c3.pack(fill="x", padx=6, pady=5)

        cor_row = ttk.Frame(c3, style="Card.TFrame")
        cor_row.pack(fill="x", pady=(0, 4))
        ttk.Checkbutton(
            cor_row,
            text="Odložit poškozené nebo nečitelné obrázky do složky:",
            variable=self.var_detect_corrupt,
            command=self._changed,
        ).pack(side="left")
        self.ent_corrupt = ttk.Entry(cor_row, textvariable=self.var_corrupt_folder, width=16)
        self.ent_corrupt.pack(side="left", padx=(8, 0))

        ttk.Checkbutton(
            c3,
            text="Odložit silně rozmazané fotky do podsložky u daného měsíce/události",
            variable=self.var_detect_blurry,
            command=self._changed,
        ).pack(anchor="w", pady=(2, 3))

        bl_row = ttk.Frame(c3, style="Card.TFrame")
        bl_row.pack(fill="x", padx=(24, 0))
        ttk.Label(
            bl_row,
            text="Práh ostrosti (nižší = chytí jen silně rozmazané, 45 = doporučeno):",
            style="Muted.TLabel",
        ).pack(side="left", padx=(0, 6))
        self.sp_blur = ttk.Spinbox(bl_row, from_=5, to=300, increment=5, width=5, textvariable=self.var_blur_threshold)
        self.sp_blur.pack(side="left")
        ttk.Label(bl_row, text="   |   Podsložka:", style="Muted.TLabel").pack(side="left", padx=(6, 6))
        self.ent_blur_folder = ttk.Entry(bl_row, textvariable=self.var_blurry_folder, width=14)
        self.ent_blur_folder.pack(side="left")

        # 4) Oprava posunutého času z foťáku (Time Shift)
        c4 = ttk.LabelFrame(
            self,
            text="  4. Oprava posunutého času z foťáku (Time Shift)  ",
            padding=(12, 8),
        )
        c4.pack(fill="x", padx=6, pady=5)

        ts_row1 = ttk.Frame(c4, style="Card.TFrame")
        ts_row1.pack(fill="x", pady=(0, 4))
        ttk.Label(ts_row1, text="Posunout datum pořízení o:", style="Card.TLabel").pack(side="left", padx=(0, 8))
        ttk.Label(ts_row1, text="Hodiny:", style="Muted.TLabel").pack(side="left", padx=(0, 4))
        ttk.Spinbox(ts_row1, from_=-720, to=720, width=5, textvariable=self.var_shift_hours, command=self._changed).pack(
            side="left", padx=(0, 12)
        )
        ttk.Label(ts_row1, text="Minuty:", style="Muted.TLabel").pack(side="left", padx=(0, 4))
        ttk.Spinbox(ts_row1, from_=-59, to=59, width=5, textvariable=self.var_shift_minutes, command=self._changed).pack(
            side="left", padx=(0, 12)
        )
        ttk.Button(
            ts_row1,
            text="Vynulovat (0:00)",
            command=lambda: (self.var_shift_hours.set(0), self.var_shift_minutes.set(0), self._changed()),
        ).pack(side="left")

        ts_row2 = ttk.Frame(c4, style="Card.TFrame")
        ts_row2.pack(fill="x")
        ttk.Label(
            ts_row2,
            text="Použít jen na foťák / soubor obsahující text (prázdné = posunout všechny fotky):",
            style="Muted.TLabel",
        ).pack(side="left", padx=(0, 8))
        ttk.Entry(ts_row2, textvariable=self.var_shift_filter, width=22).pack(side="left")
        ttk.Label(ts_row2, text="(např. Canon, NIKON, DSC_)", style="Muted.TLabel").pack(side="left", padx=(6, 0))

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
        if self.var_auto_events.get():
            parts.append("Události podle mezer")
        if self.var_separate_bursts.get():
            parts.append("Série (burst)")
        if self.var_separate_scr_chat.get():
            parts.append("Screenshoty/chaty zvlášť")
        if self.var_detect_corrupt.get():
            parts.append("Poškozené zvlášť")
        if self.var_detect_blurry.get():
            parts.append("Rozmazané zvlášť")
        try:
            sh = int(self.var_shift_hours.get())
            sm = int(self.var_shift_minutes.get())
        except Exception:
            sh, sm = 0, 0
        if sh or sm:
            parts.append(f"Posun času {sh:+d}h {sm:+d}m")
        return ", ".join(parts) if parts else "žádné (lze zapnout v záložce 2. Chytré funkce)"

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
            "separate_scr_chat": self.var_separate_scr_chat.get(),
            "scr_folder": self.var_scr_folder.get().strip() or "Screenshoty",
            "chat_folder": self.var_chat_folder.get().strip() or "Zprávy_a_chaty",
            "detect_corrupt": self.var_detect_corrupt.get(),
            "corrupt_folder": self.var_corrupt_folder.get().strip() or "Poškozené",
            "detect_blurry": self.var_detect_blurry.get(),
            "blur_threshold": _safe_int(self.var_blur_threshold, 45),
            "blurry_folder": self.var_blurry_folder.get().strip() or "rozmazané",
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
        self.var_separate_scr_chat.set(bool(data.get("separate_scr_chat", False)))
        self.var_scr_folder.set(str(data.get("scr_folder", "Screenshoty")))
        self.var_chat_folder.set(str(data.get("chat_folder", "Zprávy_a_chaty")))
        self.var_detect_corrupt.set(bool(data.get("detect_corrupt", False)))
        self.var_corrupt_folder.set(str(data.get("corrupt_folder", "Poškozené")))
        self.var_detect_blurry.set(bool(data.get("detect_blurry", False)))
        self.var_blur_threshold.set(int(data.get("blur_threshold", 45)))  # type: ignore[arg-type]
        self.var_blurry_folder.set(str(data.get("blurry_folder", "rozmazané")))
        self.var_shift_hours.set(int(data.get("shift_hours", 0)))  # type: ignore[arg-type]
        self.var_shift_minutes.set(int(data.get("shift_minutes", 0)))  # type: ignore[arg-type]
        self.var_shift_filter.set(str(data.get("shift_filter", "")))
        self._refresh_states()
