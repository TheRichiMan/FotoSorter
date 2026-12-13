"""Grafické rozhraní pro FotoTřídič."""

from __future__ import annotations

import ctypes
import json
import os
import sys
import threading
import time
import tkinter as tk
from pathlib import Path
from tkinter import filedialog, messagebox, ttk
from typing import Dict, List, Optional

from PIL import ImageTk

from .cleaner import format_file_size, render_thumbnail
from .cleaner_tab import DuplicateCleanerTab
from .smart_tab import SmartFeaturesTab
from .sorter import (
    ALBUM_MODE_LABELS,
    LOCATION_FORMAT_LABELS,
    PRIMARY_MODE_LABELS,
    RENAME_MODE_LABELS,
    TIME_FORMAT_LABELS,
    UNDO_FILENAME,
    EtaEstimator,
    ExecutionResult,
    PlannedAction,
    SortConfig,
    SortPlan,
    build_sort_plan,
    check_disk_space,
    execute_sort_plan,
    export_plan_to_csv,
    format_duration_cz,
    format_elapsed_precise_cz,
    format_source_rel,
    parse_user_date,
    preview_example_paths,
    preview_other_example,
    undo_last_run,
)
from .win_dnd import enable_windows_dropfiles

APP_TITLE = "FotoTřídič — Třídění fotek, videí a duplikátů"


def _get_app_dir() -> Path:
    """Vrátí složku vedle .exe (přenositelné na flashce) nebo kořen projektu."""
    if getattr(sys, "frozen", False):
        return Path(sys.executable).resolve().parent
    return Path(__file__).resolve().parent.parent


def _get_resource_path(rel_path: str) -> Path:
    """Najde přibalený soubor (např. ikonu) v PyInstaller bundle i při vývoji."""
    base = Path(getattr(sys, "_MEIPASS", Path(__file__).resolve().parent.parent))
    return base / rel_path


SETTINGS_FILE = _get_app_dir() / "nastaveni.json"
ICON_FILE = _get_resource_path("assets/fototridic.ico")


def _enable_dpi_awareness() -> None:
    try:
        ctypes.windll.shcore.SetProcessDpiAwareness(1)
    except Exception:
        pass


class FotoTridicApp(tk.Tk):
    def __init__(self) -> None:
        _enable_dpi_awareness()
        super().__init__()
        self.title(APP_TITLE)
        self.geometry("1040x830")
        self.minsize(900, 680)
        self.configure(bg="#F3F5F8")
        if ICON_FILE.exists():
            try:
                self.iconbitmap(str(ICON_FILE))
            except Exception:
                pass

        self._worker_thread: Optional[threading.Thread] = None
        self._cancel_event = threading.Event()
        self._current_plan: Optional[SortPlan] = None
        self._last_undo_journal: Optional[Path] = None
        self._last_ui_tick: float = 0.0

        self._setup_styles()
        self._init_vars()
        self._build_ui()
        self._load_settings()
        self._on_options_changed()
        self.after(150, lambda: enable_windows_dropfiles(self, self._on_files_dropped))

    # ------------------------------------------------------------------ Styl
    def _setup_styles(self) -> None:
        style = ttk.Style(self)
        for theme in ("vista", "clam", "default"):
            if theme in style.theme_names():
                style.theme_use(theme)
                break

        style.configure(".", font=("Segoe UI", 9))
        style.configure("TFrame", background="#F3F5F8")
        style.configure("Card.TFrame", background="#FFFFFF")
        style.configure("TLabelframe", background="#FFFFFF", borderwidth=1, relief="solid")
        style.configure(
            "TLabelframe.Label",
            background="#FFFFFF",
            foreground="#1F2937",
            font=("Segoe UI", 10, "bold"),
        )
        style.configure("TLabel", background="#F3F5F8", foreground="#1F2937")
        style.configure("Card.TLabel", background="#FFFFFF", foreground="#1F2937")
        style.configure("Muted.TLabel", background="#FFFFFF", foreground="#5B6573", font=("Segoe UI", 9))
        style.configure("TRadiobutton", background="#FFFFFF", foreground="#1F2937")
        style.configure("TCheckbutton", background="#FFFFFF", foreground="#1F2937")
        style.configure("Primary.TButton", font=("Segoe UI", 10, "bold"), padding=(14, 7))
        style.configure("Action.TButton", font=("Segoe UI", 10), padding=(12, 7))
        style.configure("Treeview", rowheight=24, font=("Segoe UI", 9))
        style.configure("Treeview.Heading", font=("Segoe UI", 9, "bold"))

    # ------------------------------------------------------------------ Proměnné
    def _init_vars(self) -> None:
        self._source_folders: List[str] = []
        self._last_browse_dir: str = ""
        self.var_sources_label = tk.StringVar(value="Zdrojové složky (0):")
        self.var_dest = tk.StringVar()
        self.var_backup_dest = tk.StringVar()
        self.var_smart_summary = tk.StringVar(value="")
        self.var_recursive = tk.BooleanVar(value=True)
        self.var_include_videos = tk.BooleanVar(value=True)
        self.var_scan_existing = tk.BooleanVar(value=True)
        self.var_skip_already_in_dest = tk.BooleanVar(value=True)

        self.var_primary_mode = tk.StringVar(value="time")
        self.var_time_format_label = tk.StringVar(value=TIME_FORMAT_LABELS["Y/M"])
        self.var_location_format_label = tk.StringVar(value=LOCATION_FORMAT_LABELS["country/city"])
        self.var_no_gps_label = tk.StringVar(value="Složka Bez_polohy")
        self.var_rename_label = tk.StringVar(value=RENAME_MODE_LABELS["keep"])
        self.var_album_label = tk.StringVar(value=ALBUM_MODE_LABELS["ignore"])
        self.var_mtime_fallback = tk.BooleanVar(value=True)
        self.var_skip_small = tk.BooleanVar(value=False)
        self.var_pair_sidecars = tk.BooleanVar(value=True)
        self.var_date_from = tk.StringVar(value="")
        self.var_date_to = tk.StringVar(value="")

        self.var_dup_mode = tk.StringVar(value="exact")
        self.var_visual_threshold = tk.IntVar(value=4)
        self.var_dup_action = tk.StringVar(value="subfolder")
        self.var_dup_folder = tk.StringVar(value="duplikáty")
        self.var_move_other = tk.BooleanVar(value=True)
        self.var_other_folder = tk.StringVar(value="Ostatní_soubory")

        self.var_operation = tk.StringVar(value="copy")
        self.var_remove_empty = tk.BooleanVar(value=False)

        self.var_example_orig = tk.StringVar()
        self.var_example_dup = tk.StringVar()
        self.var_example_other = tk.StringVar()
        self.var_status = tk.StringVar(value="Připraveno. Vyber zdrojovou a cílovou složku.")
        self.var_phase = tk.StringVar(value="Připraveno")
        self.var_pct_text = tk.StringVar(value="0 %")
        self.var_current_item = tk.StringVar(value="—")
        self.var_current_dest = tk.StringVar(value="Vyber zdrojovou a cílovou složku a klikni na Náhled nanečisto nebo Spustit třídění.")
        self.var_filter = tk.StringVar(value="all")
        self.var_search = tk.StringVar(value="")
        self._row_action_by_iid: Dict[str, PlannedAction] = {}
        self._preview_thumb_ref: Optional[ImageTk.PhotoImage] = None
        self._selected_preview_action: Optional[PlannedAction] = None

        # Mapy label -> klíč
        self._time_label_to_key: Dict[str, str] = {v: k for k, v in TIME_FORMAT_LABELS.items()}
        self._loc_label_to_key: Dict[str, str] = {v: k for k, v in LOCATION_FORMAT_LABELS.items()}
        self._rename_label_to_key: Dict[str, str] = {v: k for k, v in RENAME_MODE_LABELS.items()}
        self._album_label_to_key: Dict[str, str] = {v: k for k, v in ALBUM_MODE_LABELS.items()}
        self._no_gps_label_to_key: Dict[str, str] = {
            "Složka Bez_polohy": "folder",
            "Bez polohy zařadit podle data (nebo vynechat podsložku)": "date_fallback",
        }
        self._no_gps_key_to_label: Dict[str, str] = {v: k for k, v in self._no_gps_label_to_key.items()}

    # ------------------------------------------------------------------ UI
    def _build_ui(self) -> None:
        # 1) Hlavička nahoře
        header = tk.Frame(self, bg="#1E3A5F", height=50)
        header.pack(fill="x", side="top")
        header.pack_propagate(False)

        tk.Label(
            header,
            text="  FotoTřídič",
            bg="#1E3A5F",
            fg="#FFFFFF",
            font=("Segoe UI", 14, "bold"),
        ).pack(side="left", padx=(12, 8), pady=8)

        tk.Label(
            header,
            text="Třídění fotek, videí a dokumentů podle času, polohy a složek + správa duplikátů",
            bg="#1E3A5F",
            fg="#CBD5E1",
            font=("Segoe UI", 10),
        ).pack(side="left", pady=10)

        # 2) Spodní panel s tlačítky, progressbarem a živým detailem VŽDY ukotvený dole!
        self._build_bottom_bar()

        # 3) Notebook se čtyřmi záložkami uprostřed
        self.notebook = ttk.Notebook(self)
        self.notebook.pack(fill="both", expand=True, padx=14, pady=(8, 6))

        self.tab_settings = ttk.Frame(self.notebook)
        self.tab_smart = SmartFeaturesTab(self.notebook, on_change=self._on_options_changed)
        self.tab_preview = ttk.Frame(self.notebook)
        self.tab_cleaner = DuplicateCleanerTab(
            self.notebook,
            get_default_folder=lambda: self.var_dest.get() or (self._source_folders[0] if self._source_folders else ""),
            get_dup_folder_name=lambda: self.var_dup_folder.get().strip() or "duplikáty",
            get_include_videos=lambda: self.var_include_videos.get(),
            set_status=self._set_cleaner_status,
            set_progress=self._set_cleaner_progress,
        )
        self.notebook.add(self.tab_settings, text="  1. Základní nastavení  ")
        self.notebook.add(self.tab_smart, text="  2. Chytré funkce  ")
        self.notebook.add(self.tab_preview, text="  3. Průběh, náhled a výsledky  ")
        self.notebook.add(self.tab_cleaner, text="  4. Promazat duplikáty  ")

        self._build_settings_tab()
        self._build_preview_tab()

        self.notebook.bind("<<NotebookTabChanged>>", self._on_tab_changed)
        self.bind("<Key>", self._on_global_key)

    def _build_settings_tab(self) -> None:
        parent = self.tab_settings

        # --- Karta 1: Složky ---
        card_folders = ttk.LabelFrame(
            parent,
            text="  Složky (lze vybrat více složek naráz nebo je sem přetáhnout myší z Průzkumníka)  ",
            padding=(12, 5),
        )
        card_folders.pack(fill="x", padx=6, pady=(4, 4))
        card_folders.columnconfigure(1, weight=1)

        ttk.Label(card_folders, textvariable=self.var_sources_label, style="Card.TLabel").grid(
            row=0, column=0, sticky="nw", pady=4, padx=(0, 8)
        )

        src_list_frame = tk.Frame(card_folders, bg="#FFFFFF", highlightbackground="#CBD5E1", highlightthickness=1)
        src_list_frame.grid(row=0, column=1, sticky="ew", pady=2)
        self.lst_sources = tk.Listbox(
            src_list_frame,
            height=3,
            selectmode="extended",
            bg="#F8FAFC",
            fg="#0F172A",
            font=("Segoe UI", 9),
            bd=0,
            highlightthickness=0,
            activestyle="dotbox",
        )
        src_sb = ttk.Scrollbar(src_list_frame, orient="vertical", command=self.lst_sources.yview)
        self.lst_sources.configure(yscrollcommand=src_sb.set)
        self.lst_sources.pack(side="left", fill="both", expand=True)
        src_sb.pack(side="right", fill="y")
        self.lst_sources.bind("<Delete>", lambda _e: self._remove_selected_sources())

        src_btns = ttk.Frame(card_folders, style="Card.TFrame")
        src_btns.grid(row=0, column=2, sticky="nw", padx=(8, 0), pady=2)
        src_btns_top = ttk.Frame(src_btns, style="Card.TFrame")
        src_btns_top.pack(fill="x", pady=(0, 3))
        ttk.Button(src_btns_top, text="+ Přidat složku…", command=self._add_single_source).pack(
            side="left", padx=(0, 4)
        )
        ttk.Button(src_btns_top, text="+ Více najednou…", command=self._add_multiple_subfolders_dialog).pack(
            side="left"
        )
        src_btns_bot = ttk.Frame(src_btns, style="Card.TFrame")
        src_btns_bot.pack(fill="x")
        ttk.Button(src_btns_bot, text="Odebrat vybrané", command=self._remove_selected_sources).pack(
            side="left", padx=(0, 4)
        )
        ttk.Button(src_btns_bot, text="Vyčistit", command=self._clear_sources).pack(side="left")

        ttk.Label(card_folders, text="Cílová složka (kam):", style="Card.TLabel").grid(
            row=1, column=0, sticky="w", pady=2, padx=(0, 8)
        )
        ttk.Entry(card_folders, textvariable=self.var_dest).grid(row=1, column=1, sticky="ew", pady=2)
        ttk.Button(card_folders, text="Vybrat…", command=self._browse_dest).grid(
            row=1, column=2, sticky="w", padx=(8, 0), pady=2
        )

        ttk.Label(card_folders, text="2. záložní cíl (volitelně):", style="Card.TLabel").grid(
            row=2, column=0, sticky="w", pady=2, padx=(0, 8)
        )
        ttk.Entry(card_folders, textvariable=self.var_backup_dest).grid(row=2, column=1, sticky="ew", pady=2)
        bkp_btns = ttk.Frame(card_folders, style="Card.TFrame")
        bkp_btns.grid(row=2, column=2, sticky="w", padx=(8, 0), pady=2)
        ttk.Button(bkp_btns, text="Vybrat…", command=self._browse_backup_dest).pack(side="left", padx=(0, 4))
        ttk.Button(bkp_btns, text="✕", width=3, command=lambda: self.var_backup_dest.set("")).pack(side="left")

        opts_row = ttk.Frame(card_folders, style="Card.TFrame")
        opts_row.grid(row=3, column=0, columnspan=3, sticky="w", pady=(4, 1))
        ttk.Checkbutton(opts_row, text="Procházet i podsložky", variable=self.var_recursive).pack(
            side="left", padx=(0, 14)
        )
        ttk.Checkbutton(opts_row, text="Zahrnout videa (MP4, MOV…)", variable=self.var_include_videos).pack(
            side="left", padx=(0, 14)
        )
        ttk.Checkbutton(
            opts_row,
            text="Párovat sidecar (.xmp, .aae)",
            variable=self.var_pair_sidecars,
        ).pack(side="left", padx=(0, 14))
        ttk.Checkbutton(
            opts_row,
            text="Přeskočit miniatury (< 15 KB)",
            variable=self.var_skip_small,
        ).pack(side="left")

        opts_row2 = ttk.Frame(card_folders, style="Card.TFrame")
        opts_row2.grid(row=4, column=0, columnspan=3, sticky="ew", pady=(2, 1))
        ttk.Checkbutton(
            opts_row2,
            text="Porovnat duplikáty i s již existujícími fotkami v cíli",
            variable=self.var_scan_existing,
        ).pack(side="left", padx=(0, 18))

        ttk.Label(opts_row2, text="Období (volitelně):  Od", style="Card.TLabel").pack(side="left", padx=(0, 4))
        ttk.Entry(opts_row2, textvariable=self.var_date_from, width=11).pack(side="left")
        ttk.Label(opts_row2, text="Do", style="Card.TLabel").pack(side="left", padx=(8, 4))
        ttk.Entry(opts_row2, textvariable=self.var_date_to, width=11).pack(side="left")
        ttk.Button(
            opts_row2,
            text="✕",
            width=3,
            command=lambda: (self.var_date_from.set(""), self.var_date_to.set("")),
        ).pack(side="left", padx=(4, 6))
        ttk.Label(opts_row2, text="(např. 2024 nebo 1.5.2024)", style="Muted.TLabel").pack(side="left")

        # --- Karta 2: Způsob řazení ---
        card_order = ttk.LabelFrame(parent, text="  Struktura cílových složek (jak fotky roztřídit)  ", padding=(12, 6))
        card_order.pack(fill="x", padx=6, pady=4)
        card_order.columnconfigure(1, weight=1)
        card_order.columnconfigure(3, weight=1)

        # Rychlé šablony struktury na 1 kliknutí
        preset_row = ttk.Frame(card_order, style="Card.TFrame")
        preset_row.grid(row=0, column=0, columnspan=4, sticky="ew", pady=(0, 6))
        ttk.Label(preset_row, text="Rychlá šablona:", style="Card.TLabel", font=("Segoe UI", 9, "bold")).pack(
            side="left", padx=(0, 8)
        )
        for p_lbl, p_mode, p_tf, p_alb in (
            ("Rok \\ Měsíc \\ fotky  (2024\\05)", "time", "Y/M", "ignore"),
            ("Rok \\ 05 - Květen \\ fotky", "time", "Y/M_name", "ignore"),
            ("Rok \\ Květen \\ fotky", "time", "Y/M_cz", "ignore"),
            ("Rok \\ Měsíc \\ Akce", "time", "Y/M", "subfolder"),
            ("Jen Rok \\ fotky", "time", "Y", "ignore"),
            ("Země \\ Město \\ Rok", "location_time", "Y", "ignore"),
        ):
            ttk.Button(
                preset_row,
                text=p_lbl,
                command=lambda m=p_mode, tf=p_tf, al=p_alb: self._apply_structure_preset(m, tf, al),
            ).pack(side="left", padx=(0, 5))

        mode_row = ttk.Frame(card_order, style="Card.TFrame")
        mode_row.grid(row=1, column=0, columnspan=4, sticky="w", pady=(0, 5))
        ttk.Label(mode_row, text="Režim:", style="Card.TLabel", font=("Segoe UI", 9, "bold")).pack(
            side="left", padx=(0, 12)
        )
        for key, label in PRIMARY_MODE_LABELS.items():
            ttk.Radiobutton(
                mode_row,
                text=label,
                value=key,
                variable=self.var_primary_mode,
                command=self._on_options_changed,
            ).pack(side="left", padx=(0, 16))

        ttk.Label(card_order, text="Rozdělení času:", style="Card.TLabel").grid(
            row=2, column=0, sticky="w", pady=3, padx=(0, 8)
        )
        self.combo_time = ttk.Combobox(
            card_order,
            textvariable=self.var_time_format_label,
            values=list(TIME_FORMAT_LABELS.values()),
            state="readonly",
            width=46,
        )
        self.combo_time.grid(row=2, column=1, sticky="ew", pady=3, padx=(0, 18))
        self.combo_time.bind("<<ComboboxSelected>>", lambda _e: self._on_options_changed())

        ttk.Label(card_order, text="Rozdělení polohy:", style="Card.TLabel").grid(
            row=2, column=2, sticky="w", pady=3, padx=(0, 8)
        )
        self.combo_loc = ttk.Combobox(
            card_order,
            textvariable=self.var_location_format_label,
            values=list(LOCATION_FORMAT_LABELS.values()),
            state="readonly",
            width=30,
        )
        self.combo_loc.grid(row=2, column=3, sticky="ew", pady=3)
        self.combo_loc.bind("<<ComboboxSelected>>", lambda _e: self._on_options_changed())

        ttk.Label(card_order, text="Fotka bez GPS:", style="Card.TLabel").grid(
            row=3, column=0, sticky="w", pady=3, padx=(0, 8)
        )
        self.combo_no_gps = ttk.Combobox(
            card_order,
            textvariable=self.var_no_gps_label,
            values=list(self._no_gps_label_to_key.keys()),
            state="readonly",
        )
        self.combo_no_gps.grid(row=3, column=1, sticky="ew", pady=3, padx=(0, 18))
        self.combo_no_gps.bind("<<ComboboxSelected>>", lambda _e: self._on_options_changed())

        ttk.Checkbutton(
            card_order,
            text="Bez EXIF/názvu použít datum souboru (jinak Bez_data)",
            variable=self.var_mtime_fallback,
        ).grid(row=3, column=2, columnspan=2, sticky="w", pady=3)

        ttk.Label(card_order, text="Přejmenování:", style="Card.TLabel").grid(
            row=4, column=0, sticky="w", pady=3, padx=(0, 8)
        )
        self.combo_rename = ttk.Combobox(
            card_order,
            textvariable=self.var_rename_label,
            values=list(RENAME_MODE_LABELS.values()),
            state="readonly",
        )
        self.combo_rename.grid(row=4, column=1, sticky="ew", pady=3, padx=(0, 18))
        self.combo_rename.bind("<<ComboboxSelected>>", lambda _e: self._on_options_changed())

        ttk.Label(card_order, text="Původní složky:", style="Card.TLabel").grid(
            row=4, column=2, sticky="w", pady=3, padx=(0, 8)
        )
        self.combo_album = ttk.Combobox(
            card_order,
            textvariable=self.var_album_label,
            values=list(ALBUM_MODE_LABELS.values()),
            state="readonly",
        )
        self.combo_album.grid(row=4, column=3, sticky="ew", pady=3)
        self.combo_album.bind("<<ComboboxSelected>>", lambda _e: self._on_options_changed())

        # Živý náhled výsledné cesty + přehled zapnutých chytrých funkcí
        preview_box = tk.Frame(card_order, bg="#EEF4FB", highlightbackground="#C5D7EC", highlightthickness=1)
        preview_box.grid(row=5, column=0, columnspan=4, sticky="ew", pady=(8, 2))
        preview_box.columnconfigure(1, weight=1)

        tk.Label(
            preview_box,
            text="Živá ukázka výsledné cesty:",
            bg="#EEF4FB",
            fg="#1E3A5F",
            font=("Segoe UI", 9, "bold"),
        ).grid(row=0, column=0, sticky="w", padx=10, pady=(5, 1), columnspan=2)

        tk.Label(preview_box, text="Originál:", bg="#EEF4FB", fg="#334155", font=("Segoe UI", 9)).grid(
            row=1, column=0, sticky="w", padx=(10, 6), pady=1
        )
        tk.Label(
            preview_box,
            textvariable=self.var_example_orig,
            bg="#EEF4FB",
            fg="#0F172A",
            font=("Consolas", 10, "bold"),
        ).grid(row=1, column=1, sticky="w", pady=1)

        tk.Label(preview_box, text="Duplikát:", bg="#EEF4FB", fg="#334155", font=("Segoe UI", 9)).grid(
            row=2, column=0, sticky="w", padx=(10, 6), pady=1
        )
        tk.Label(
            preview_box,
            textvariable=self.var_example_dup,
            bg="#EEF4FB",
            fg="#9A3412",
            font=("Consolas", 10),
        ).grid(row=2, column=1, sticky="w", pady=1)

        tk.Label(preview_box, text="Ostatní:", bg="#EEF4FB", fg="#334155", font=("Segoe UI", 9)).grid(
            row=3, column=0, sticky="w", padx=(10, 6), pady=(1, 4)
        )
        tk.Label(
            preview_box,
            textvariable=self.var_example_other,
            bg="#EEF4FB",
            fg="#1D4ED8",
            font=("Consolas", 10),
        ).grid(row=3, column=1, sticky="w", pady=(1, 4))

        smart_strip = tk.Frame(preview_box, bg="#E2ECF8")
        smart_strip.grid(row=4, column=0, columnspan=3, sticky="ew")
        tk.Label(
            smart_strip,
            textvariable=self.var_smart_summary,
            bg="#E2ECF8",
            fg="#1E3A5F",
            font=("Segoe UI", 8),
            anchor="w",
        ).pack(side="left", padx=10, pady=3)
        ttk.Button(
            smart_strip,
            text="Upravit chytré funkce →",
            command=lambda: self.notebook.select(self.tab_smart),
        ).pack(side="right", padx=6, pady=2)

        # --- Spodní řada: dvě karty vedle sebe (Duplikáty | Způsob provedení) ---
        bottom_cards = ttk.Frame(parent)
        bottom_cards.pack(fill="both", expand=True, padx=6, pady=6)
        bottom_cards.columnconfigure(0, weight=3)
        bottom_cards.columnconfigure(1, weight=2)

        # Karta 3: Duplikáty
        card_dups = ttk.LabelFrame(bottom_cards, text="  Duplikáty  ", padding=(12, 6))
        card_dups.grid(row=0, column=0, sticky="nsew", padx=(0, 6))

        ttk.Radiobutton(
            card_dups,
            text="Jen 100% totožné soubory (SHA-256 – nejrychlejší, nulové riziko omylu)",
            value="exact",
            variable=self.var_dup_mode,
            command=self._on_options_changed,
        ).pack(anchor="w", pady=2)

        vis_row = ttk.Frame(card_dups, style="Card.TFrame")
        vis_row.pack(fill="x", pady=2)
        ttk.Radiobutton(
            vis_row,
            text="Totožné + vizuálně shodné fotky (matematický dHash – např. zmenšené kopie)",
            value="exact_and_visual",
            variable=self.var_dup_mode,
            command=self._on_options_changed,
        ).pack(side="left")

        thresh_row = ttk.Frame(card_dups, style="Card.TFrame")
        thresh_row.pack(fill="x", padx=(24, 0), pady=(0, 6))
        ttk.Label(thresh_row, text="Tolerance dHash (0 = nejpřísnější, 4 = doporučeno):", style="Muted.TLabel").pack(
            side="left", padx=(0, 8)
        )
        self.spin_thresh = ttk.Spinbox(
            thresh_row,
            from_=0,
            to=8,
            width=4,
            textvariable=self.var_visual_threshold,
            state="readonly",
        )
        self.spin_thresh.pack(side="left")

        ttk.Separator(card_dups, orient="horizontal").pack(fill="x", pady=6)

        act_row = ttk.Frame(card_dups, style="Card.TFrame")
        act_row.pack(fill="x", pady=2)
        ttk.Radiobutton(
            act_row,
            text="Zařadit do podsložky u originálu:",
            value="subfolder",
            variable=self.var_dup_action,
            command=self._on_options_changed,
        ).pack(side="left")
        self.entry_dup_folder = ttk.Entry(act_row, textvariable=self.var_dup_folder, width=16)
        self.entry_dup_folder.pack(side="left", padx=(8, 0))
        self.var_dup_folder.trace_add("write", lambda *_: self._update_live_preview())

        ttk.Radiobutton(
            card_dups,
            text="Duplikáty přeskočit (neukládat do cíle)",
            value="skip",
            variable=self.var_dup_action,
            command=self._on_options_changed,
        ).pack(anchor="w", pady=(4, 2))

        ttk.Checkbutton(
            card_dups,
            text="Při dotřiďování přeskočit fotky, které už v cíli existují (nedávat znovu do duplikátů)",
            variable=self.var_skip_already_in_dest,
        ).pack(anchor="w", pady=(2, 0))

        # Karta 4: Operace (Kopírovat vs Přesunout)
        card_op = ttk.LabelFrame(bottom_cards, text="  Způsob provedení  ", padding=(12, 8))
        card_op.grid(row=0, column=1, sticky="nsew", padx=(6, 0))

        ttk.Radiobutton(
            card_op,
            text="Kopírovat (doporučeno – původní fotky zůstanou)",
            value="copy",
            variable=self.var_operation,
            command=self._on_options_changed,
        ).pack(anchor="w", pady=3)

        ttk.Radiobutton(
            card_op,
            text="Přesunout (přemístí soubory do cílové struktury)",
            value="move",
            variable=self.var_operation,
            command=self._on_options_changed,
        ).pack(anchor="w", pady=3)

        self.chk_remove_empty = ttk.Checkbutton(
            card_op,
            text="Po přesunu smazat prázdné zdrojové složky",
            variable=self.var_remove_empty,
        )
        self.chk_remove_empty.pack(anchor="w", padx=(20, 0), pady=(2, 6))

        ttk.Separator(card_op, orient="horizontal").pack(fill="x", pady=5)

        ttk.Checkbutton(
            card_op,
            text="Ostatní soubory (PDF, DOC…) odložit bokem\n(zachová původní nadřazené složky)",
            variable=self.var_move_other,
            command=self._on_options_changed,
        ).pack(anchor="w", pady=(2, 2))

        other_row = ttk.Frame(card_op, style="Card.TFrame")
        other_row.pack(fill="x", padx=(20, 0), pady=(2, 4))
        ttk.Label(other_row, text="Název složky:", style="Muted.TLabel").pack(side="left", padx=(0, 6))
        self.entry_other_folder = ttk.Entry(other_row, textvariable=self.var_other_folder, width=18)
        self.entry_other_folder.pack(side="left")
        self.var_other_folder.trace_add("write", lambda *_: self._update_live_preview())

        ttk.Label(
            card_op,
            text="Tip: Nejprve použij „Náhled nanečisto“. Funguje i „Vrátit poslední akci“.",
            style="Muted.TLabel",
            justify="left",
        ).pack(anchor="w", pady=(4, 0))

    def _build_preview_tab(self) -> None:
        parent = self.tab_preview

        # Souhrn + filtry
        top_bar = tk.Frame(parent, bg="#FFFFFF", highlightbackground="#D8DFE8", highlightthickness=1)
        top_bar.pack(fill="x", padx=6, pady=(8, 6))

        self.lbl_summary = tk.Label(
            top_bar,
            text="Zatím nebyl spuštěn náhled ani třídění. Klikni dole na „Náhled nanečisto“.",
            bg="#FFFFFF",
            fg="#1F2937",
            font=("Segoe UI", 10, "bold"),
            anchor="w",
        )
        self.lbl_summary.pack(side="left", padx=12, pady=8, fill="x", expand=True)

        filter_bar = ttk.Frame(parent)
        filter_bar.pack(fill="x", padx=6, pady=(0, 6))

        ttk.Label(filter_bar, text="Filtr:").pack(side="left", padx=(0, 6))
        for val, text in (
            ("all", "Vše"),
            ("original", "Originály"),
            ("duplicates", "Duplikáty"),
            ("quality", "Rozmazané/Série/Vadné"),
            ("other", "Ostatní"),
            ("skip", "Přeskočené"),
        ):
            ttk.Radiobutton(
                filter_bar,
                text=text,
                value=val,
                variable=self.var_filter,
                command=self._refresh_preview_table,
            ).pack(side="left", padx=(0, 8))

        ttk.Label(filter_bar, text="Hledat:").pack(side="left", padx=(8, 4))
        ent_search = ttk.Entry(filter_bar, textvariable=self.var_search, width=18)
        ent_search.pack(side="left")
        ent_search.bind("<KeyRelease>", lambda _e: self._refresh_preview_table())
        ttk.Button(
            filter_bar,
            text="✕",
            width=3,
            command=lambda: (self.var_search.set(""), self._refresh_preview_table()),
        ).pack(side="left", padx=(3, 6))

        ttk.Button(filter_bar, text="Promazat duplikáty →", command=self._open_cleaner_from_dest).pack(
            side="right", padx=(6, 0)
        )
        ttk.Button(filter_bar, text="Otevřít cíl", command=self._open_dest_folder).pack(
            side="right", padx=(6, 0)
        )
        self.btn_export_csv = ttk.Button(
            filter_bar, text="Export CSV", command=self._export_csv, state="disabled"
        )
        self.btn_export_csv.pack(side="right")

        # Živý průběžný výpis operací (vidíš v reálném čase každou fotku a přesun)
        log_frame = ttk.LabelFrame(parent, text="  Živý průběh operací  ", padding=(8, 3))
        log_frame.pack(fill="x", padx=6, pady=(0, 6))
        self.live_log = tk.Listbox(
            log_frame,
            height=3,
            bg="#F8FAFC",
            fg="#0F172A",
            font=("Consolas", 9),
            bd=0,
            highlightthickness=0,
            activestyle="none",
        )
        log_sb = ttk.Scrollbar(log_frame, orient="vertical", command=self.live_log.yview)
        self.live_log.configure(yscrollcommand=log_sb.set)
        self.live_log.pack(side="left", fill="x", expand=True)
        log_sb.pack(side="right", fill="y")

        # Hlavní oblast: vlevo tabulka náhledu, vpravo rychlý inspektor vybrané fotky
        content_split = ttk.Frame(parent)
        content_split.pack(fill="both", expand=True, padx=6, pady=(0, 6))
        content_split.columnconfigure(0, weight=1)
        content_split.rowconfigure(0, weight=1)

        table_frame = ttk.Frame(content_split)
        table_frame.grid(row=0, column=0, sticky="nsew", padx=(0, 6))

        columns = ("typ", "zdroj", "cil", "datum", "poloha", "poznamka")
        self.tree = ttk.Treeview(table_frame, columns=columns, show="headings", selectmode="browse")
        self.tree.heading("typ", text="Typ")
        self.tree.heading("zdroj", text="Zdrojový soubor")
        self.tree.heading("cil", text="Cílová cesta")
        self.tree.heading("datum", text="Datum (zdroj)")
        self.tree.heading("poloha", text="Poloha")
        self.tree.heading("poznamka", text="Poznámka")

        self.tree.column("typ", width=105, anchor="center", stretch=False)
        self.tree.column("zdroj", width=190, anchor="w")
        self.tree.column("cil", width=260, anchor="w")
        self.tree.column("datum", width=145, anchor="w", stretch=False)
        self.tree.column("poloha", width=120, anchor="w")
        self.tree.column("poznamka", width=155, anchor="w")

        self.tree.tag_configure("original", background="#FFFFFF")
        self.tree.tag_configure("dup_exact", background="#FEF3C7")
        self.tree.tag_configure("dup_visual", background="#FFEDD5")
        self.tree.tag_configure("other", background="#EFF6FF", foreground="#1E3A8A")
        self.tree.tag_configure("blurry", background="#FCE7F3", foreground="#831843")
        self.tree.tag_configure("corrupt", background="#FEE2E2", foreground="#991B1B")
        self.tree.tag_configure("burst", background="#F3E8FF", foreground="#581C87")
        self.tree.tag_configure("skip", background="#F1F5F9", foreground="#64748B")

        vsb = ttk.Scrollbar(table_frame, orient="vertical", command=self.tree.yview)
        hsb = ttk.Scrollbar(table_frame, orient="horizontal", command=self.tree.xview)
        self.tree.configure(yscrollcommand=vsb.set, xscrollcommand=hsb.set)

        self.tree.grid(row=0, column=0, sticky="nsew")
        vsb.grid(row=0, column=1, sticky="ns")
        hsb.grid(row=1, column=0, sticky="ew")
        table_frame.rowconfigure(0, weight=1)
        table_frame.columnconfigure(0, weight=1)

        self.tree.bind("<<TreeviewSelect>>", self._on_preview_row_selected)
        self.tree.bind("<Double-1>", lambda _e: self._open_selected_preview_file())

        # Pravý panel: Rychlý náhled vybraného souboru
        insp = tk.Frame(content_split, bg="#FFFFFF", highlightbackground="#CBD5E1", highlightthickness=1, width=250)
        insp.grid(row=0, column=1, sticky="ns")
        insp.grid_propagate(False)
        insp.columnconfigure(0, weight=1)
        insp.rowconfigure(1, weight=1)

        tk.Label(
            insp,
            text="Náhled vybrané položky",
            bg="#EEF4FB",
            fg="#1E3A5F",
            font=("Segoe UI", 9, "bold"),
            anchor="w",
            padx=8,
            pady=5,
        ).grid(row=0, column=0, sticky="ew")

        self.lbl_insp_img = tk.Label(
            insp,
            text="Klikni na řádek v tabulce\npro zobrazení náhledu fotky\n(dvojklik otevře soubor)",
            bg="#F8FAFC",
            fg="#64748B",
            font=("Segoe UI", 8),
            justify="center",
        )
        self.lbl_insp_img.grid(row=1, column=0, sticky="nsew", padx=6, pady=6)

        self.lbl_insp_meta = tk.Label(
            insp,
            text="—",
            bg="#FFFFFF",
            fg="#334155",
            font=("Segoe UI", 8),
            justify="left",
            anchor="w",
            wraplength=232,
        )
        self.lbl_insp_meta.grid(row=2, column=0, sticky="ew", padx=8, pady=(0, 6))

        insp_btns = ttk.Frame(insp, style="Card.TFrame")
        insp_btns.grid(row=3, column=0, sticky="ew", padx=8, pady=(0, 8))
        self.btn_insp_open = ttk.Button(
            insp_btns, text="Otevřít soubor", command=self._open_selected_preview_file, state="disabled"
        )
        self.btn_insp_open.pack(side="left", fill="x", expand=True, padx=(0, 4))
        self.btn_insp_dir = ttk.Button(
            insp_btns, text="Složka", command=self._open_selected_preview_dir, state="disabled"
        )
        self.btn_insp_dir.pack(side="left")

    def _build_bottom_bar(self) -> None:
        bar = tk.Frame(self, bg="#E8EDF3", highlightbackground="#CBD5E1", highlightthickness=1)
        bar.pack(fill="x", side="bottom")

        btn_row = tk.Frame(bar, bg="#E8EDF3")
        btn_row.pack(fill="x", padx=14, pady=(8, 6))

        self.btn_dry_run = ttk.Button(
            btn_row,
            text="Náhled nanečisto",
            style="Action.TButton",
            command=self._start_dry_run,
        )
        self.btn_dry_run.pack(side="left", padx=(0, 8))

        self.btn_run = ttk.Button(
            btn_row,
            text="Spustit třídění",
            style="Primary.TButton",
            command=self._start_run,
        )
        self.btn_run.pack(side="left", padx=(0, 8))

        self.btn_cancel = ttk.Button(
            btn_row,
            text="Zrušit",
            style="Action.TButton",
            command=self._cancel_work,
            state="disabled",
        )
        self.btn_cancel.pack(side="left", padx=(0, 8))

        self.btn_undo = ttk.Button(
            btn_row,
            text="Vrátit poslední akci",
            style="Action.TButton",
            command=self._run_undo,
            state="disabled",
        )
        self.btn_undo.pack(side="right")

        # Řádek s názvem fáze + procenta a počet souborů
        prog_hdr = tk.Frame(bar, bg="#E8EDF3")
        prog_hdr.pack(fill="x", padx=14, pady=(0, 2))

        tk.Label(
            prog_hdr,
            textvariable=self.var_phase,
            bg="#E8EDF3",
            fg="#0F172A",
            font=("Segoe UI", 9, "bold"),
            anchor="w",
        ).pack(side="left")

        tk.Label(
            prog_hdr,
            textvariable=self.var_pct_text,
            bg="#E8EDF3",
            fg="#1E3A8A",
            font=("Segoe UI", 9, "bold"),
            anchor="e",
        ).pack(side="right")

        # Výrazný progressbar
        prog_row = tk.Frame(bar, bg="#E8EDF3")
        prog_row.pack(fill="x", padx=14, pady=(0, 6))

        self.progress = ttk.Progressbar(prog_row, mode="determinate", maximum=100)
        self.progress.pack(fill="x", ipady=3)

        # Bílý box s detailem: jaká fotka/soubor se právě řeší a kam se přesouvá
        detail_box = tk.Frame(bar, bg="#FFFFFF", highlightbackground="#CBD5E1", highlightthickness=1)
        detail_box.pack(fill="x", padx=14, pady=(0, 8))
        detail_box.columnconfigure(1, weight=1)

        tk.Label(
            detail_box,
            text="Právě zpracovávám:",
            bg="#FFFFFF",
            fg="#475569",
            font=("Segoe UI", 9),
        ).grid(row=0, column=0, sticky="w", padx=(10, 8), pady=(4, 1))
        tk.Label(
            detail_box,
            textvariable=self.var_current_item,
            bg="#FFFFFF",
            fg="#0F172A",
            font=("Consolas", 9, "bold"),
            anchor="w",
        ).grid(row=0, column=1, sticky="ew", padx=(0, 10), pady=(4, 1))

        tk.Label(
            detail_box,
            text="Kam / co se děje:",
            bg="#FFFFFF",
            fg="#475569",
            font=("Segoe UI", 9),
        ).grid(row=1, column=0, sticky="w", padx=(10, 8), pady=(1, 4))
        tk.Label(
            detail_box,
            textvariable=self.var_current_dest,
            bg="#FFFFFF",
            fg="#1D4ED8",
            font=("Consolas", 9),
            anchor="w",
        ).grid(row=1, column=1, sticky="ew", padx=(0, 10), pady=(1, 4))

    # ------------------------------------------------------------------ Interakce
    def _refresh_sources_listbox(self) -> None:
        self.lst_sources.delete(0, "end")
        for path_str in self._source_folders:
            self.lst_sources.insert("end", path_str)
        self.var_sources_label.set(f"Zdrojové složky ({len(self._source_folders)}):")

    def _append_source_folder(self, folder: str) -> bool:
        norm = os.path.abspath(folder)
        existing_lower = {os.path.abspath(p).lower() for p in self._source_folders if p}
        if norm.lower() in existing_lower:
            return False
        self._source_folders.append(norm)
        self._last_browse_dir = str(Path(norm).parent)
        return True

    def _add_single_source(self) -> None:
        init_dir = self._last_browse_dir or (self._source_folders[-1] if self._source_folders else "")
        chosen = filedialog.askdirectory(
            title="Přidat zdrojovou složku s fotkami",
            initialdir=init_dir or None,
        )
        if chosen:
            self._append_source_folder(chosen)
            self._refresh_sources_listbox()
            self._save_settings()

    def _add_multiple_subfolders_dialog(self) -> None:
        """Umožní zaškrtat libovolný počet složek uvnitř zvolené nadřazené složky naráz."""
        init_dir = self._last_browse_dir or (self._source_folders[-1] if self._source_folders else "")
        parent_dir = filedialog.askdirectory(
            title="Vyber nadřazenou složku, ze které chceš označit více podsložek naráz",
            initialdir=init_dir or None,
        )
        if not parent_dir:
            return
        parent_path = Path(parent_dir)
        self._last_browse_dir = str(parent_path)
        try:
            subdirs = sorted([p for p in parent_path.iterdir() if p.is_dir()], key=lambda p: p.name.lower())
        except OSError as exc:
            messagebox.showerror("Chyba čtení složky", str(exc))
            return

        if not subdirs:
            if messagebox.askyesno(
                "Žádné podsložky",
                f"Ve složce „{parent_path.name}“ nejsou žádné podsložky.\nChceš přidat přímo tuto složku?",
            ):
                self._append_source_folder(str(parent_path))
                self._refresh_sources_listbox()
                self._save_settings()
            return

        dlg = tk.Toplevel(self)
        dlg.title(f"Vybrat více složek z: {parent_path}")
        dlg.geometry("540x460")
        dlg.minsize(420, 320)
        dlg.transient(self)
        dlg.grab_set()
        dlg.configure(bg="#F3F5F8")

        tk.Label(
            dlg,
            text=f"Zaškrtni složky, které chceš přidat ({len(subdirs)} nalezeno):",
            bg="#F3F5F8",
            fg="#0F172A",
            font=("Segoe UI", 10, "bold"),
            anchor="w",
        ).pack(fill="x", padx=12, pady=(10, 6))

        list_wrap = tk.Frame(dlg, bg="#FFFFFF", highlightbackground="#CBD5E1", highlightthickness=1)
        list_wrap.pack(fill="both", expand=True, padx=12, pady=(0, 8))

        canvas = tk.Canvas(list_wrap, bg="#FFFFFF", highlightthickness=0)
        sb = ttk.Scrollbar(list_wrap, orient="vertical", command=canvas.yview)
        inner = tk.Frame(canvas, bg="#FFFFFF")
        inner.bind("<Configure>", lambda _e: canvas.configure(scrollregion=canvas.bbox("all")))
        canvas.create_window((0, 0), window=inner, anchor="nw")
        canvas.configure(yscrollcommand=sb.set)
        canvas.pack(side="left", fill="both", expand=True)
        sb.pack(side="right", fill="y")

        vars_and_paths: List[tuple[tk.BooleanVar, Path]] = []
        existing_lower = {os.path.abspath(p).lower() for p in self._source_folders if p}
        for sd in subdirs:
            already = os.path.abspath(str(sd)).lower() in existing_lower
            v = tk.BooleanVar(value=already)
            cb = tk.Checkbutton(
                inner,
                text=sd.name + ("  (již přidáno)" if already else ""),
                variable=v,
                bg="#FFFFFF",
                fg="#0F172A",
                activebackground="#FFFFFF",
                font=("Segoe UI", 9),
                anchor="w",
            )
            cb.pack(fill="x", padx=8, pady=1)
            vars_and_paths.append((v, sd))

        btn_bar = tk.Frame(dlg, bg="#F3F5F8")
        btn_bar.pack(fill="x", padx=12, pady=(0, 10))

        ttk.Button(
            btn_bar,
            text="Označit vše",
            command=lambda: [v.set(True) for v, _ in vars_and_paths],
        ).pack(side="left", padx=(0, 6))
        ttk.Button(
            btn_bar,
            text="Zrušit označení",
            command=lambda: [v.set(False) for v, _ in vars_and_paths],
        ).pack(side="left")

        def _confirm() -> None:
            added = 0
            for v, p in vars_and_paths:
                if v.get() and self._append_source_folder(str(p)):
                    added += 1
            self._refresh_sources_listbox()
            if added:
                self._save_settings()
            dlg.destroy()

        ttk.Button(btn_bar, text="Zrušit", command=dlg.destroy).pack(side="right")
        ttk.Button(btn_bar, text="Přidat vybrané", style="Primary.TButton", command=_confirm).pack(
            side="right", padx=(0, 6)
        )

    def _remove_selected_sources(self) -> None:
        sel = list(self.lst_sources.curselection())
        if not sel:
            return
        for idx in reversed(sel):
            if 0 <= idx < len(self._source_folders):
                self._source_folders.pop(idx)
        self._refresh_sources_listbox()
        self._save_settings()

    def _clear_sources(self) -> None:
        if not self._source_folders:
            return
        self._source_folders.clear()
        self._refresh_sources_listbox()
        self._save_settings()

    def _browse_dest(self) -> None:
        chosen = filedialog.askdirectory(title="Vyber cílovou složku pro roztříděné fotky")
        if chosen:
            self.var_dest.set(chosen)
            self._refresh_undo_button()
            self._save_settings()

    def _browse_backup_dest(self) -> None:
        chosen = filedialog.askdirectory(title="Vyber 2. záložní cílovou složku (např. externí disk)")
        if chosen:
            self.var_backup_dest.set(chosen)
            self._save_settings()

    def _on_files_dropped(self, paths: List[Path]) -> None:
        """Zpracuje složky/soubory přetažené myší z Průzkumníka Windows (Drag & Drop)."""
        added = 0
        for p in paths:
            folder = p if p.is_dir() else p.parent
            if folder.exists() and self._append_source_folder(str(folder)):
                added += 1
        if added:
            self._refresh_sources_listbox()
            self._save_settings()
            self.var_phase.set(f"Přetaženo myší: přidáno {added} zdrojových složek")
            self.var_current_dest.set(f"Celkem vybráno zdrojových složek: {len(self._source_folders)}")

    def _apply_structure_preset(self, primary_mode: str, time_format: str, album_mode: str) -> None:
        self.var_primary_mode.set(primary_mode)
        if time_format in TIME_FORMAT_LABELS:
            self.var_time_format_label.set(TIME_FORMAT_LABELS[time_format])
        if album_mode in ALBUM_MODE_LABELS:
            self.var_album_label.set(ALBUM_MODE_LABELS[album_mode])
        self._on_options_changed()

    def _on_options_changed(self) -> None:
        mode = self.var_primary_mode.get()
        uses_time = mode in ("time", "time_location", "location_time") or (
            mode == "location" and self._no_gps_label_to_key.get(self.var_no_gps_label.get()) == "date_fallback"
        )
        uses_loc = mode in ("location", "time_location", "location_time")

        self.combo_time.configure(state="readonly" if uses_time else "disabled")
        self.combo_loc.configure(state="readonly" if uses_loc else "disabled")
        self.combo_no_gps.configure(state="readonly" if uses_loc else "disabled")

        self.spin_thresh.configure(
            state="readonly" if self.var_dup_mode.get() == "exact_and_visual" else "disabled"
        )
        self.entry_dup_folder.configure(
            state="normal" if self.var_dup_action.get() == "subfolder" else "disabled"
        )
        self.entry_other_folder.configure(
            state="normal" if self.var_move_other.get() else "disabled"
        )
        self.chk_remove_empty.configure(
            state="normal" if self.var_operation.get() == "move" else "disabled"
        )

        self._update_live_preview()
        self._refresh_undo_button()

    def _build_config(self, date_from=None, date_to=None) -> SortConfig:
        srcs = [Path(p) for p in self._source_folders if p.strip()] or [Path(".")]
        dst = Path(self.var_dest.get().strip() or ".")
        bkp_str = self.var_backup_dest.get().strip()
        bkp_path = Path(bkp_str) if bkp_str else None
        sm = self.tab_smart.to_dict()

        return SortConfig(
            source_dir=srcs[0],
            source_dirs=srcs,
            dest_dir=dst,
            recursive=self.var_recursive.get(),
            include_videos=self.var_include_videos.get(),
            operation=self.var_operation.get(),
            primary_mode=self.var_primary_mode.get(),
            time_format=self._time_label_to_key.get(self.var_time_format_label.get(), "Y/M"),
            location_format=self._loc_label_to_key.get(self.var_location_format_label.get(), "country/city"),
            no_gps_behavior=self._no_gps_label_to_key.get(self.var_no_gps_label.get(), "folder"),
            use_mtime_fallback=self.var_mtime_fallback.get(),
            rename_mode=self._rename_label_to_key.get(self.var_rename_label.get(), "keep"),
            album_mode=self._album_label_to_key.get(self.var_album_label.get(), "ignore"),
            min_file_size_kb=15 if self.var_skip_small.get() else 0,
            pair_sidecars=self.var_pair_sidecars.get(),
            date_from=date_from,
            date_to=date_to,
            duplicate_mode=self.var_dup_mode.get(),
            visual_threshold=int(self.var_visual_threshold.get()),
            duplicate_action=self.var_dup_action.get(),
            duplicates_folder_name=self.var_dup_folder.get().strip() or "duplikáty",
            move_other_files=self.var_move_other.get(),
            other_folder_name=self.var_other_folder.get().strip() or "Ostatní_soubory",
            scan_existing_dest=self.var_scan_existing.get(),
            skip_already_in_dest=self.var_skip_already_in_dest.get(),
            remove_empty_source_dirs=self.var_remove_empty.get(),
            backup_dest_dir=bkp_path,
            time_shift_hours=int(sm["shift_hours"]),  # type: ignore[arg-type]
            time_shift_minutes=int(sm["shift_minutes"]),  # type: ignore[arg-type]
            time_shift_filter=str(sm["shift_filter"]),
            separate_screenshots_chats=bool(sm["separate_scr_chat"]),
            screenshots_folder_name=str(sm["scr_folder"]),
            chats_folder_name=str(sm["chat_folder"]),
            detect_corrupt=bool(sm["detect_corrupt"]),
            corrupt_folder_name=str(sm["corrupt_folder"]),
            detect_blurry=bool(sm["detect_blurry"]),
            blur_threshold=float(sm["blur_threshold"]),  # type: ignore[arg-type]
            blurry_folder_name=str(sm["blurry_folder"]),
            auto_cluster_events=bool(sm["auto_events"]),
            event_gap_hours=float(sm["event_gap_hours"]),  # type: ignore[arg-type]
            event_min_photos=int(sm["event_min_photos"]),  # type: ignore[arg-type]
            separate_bursts=bool(sm["separate_bursts"]),
            burst_window_sec=float(sm["burst_window_sec"]),  # type: ignore[arg-type]
            burst_min_photos=int(sm["burst_min_photos"]),  # type: ignore[arg-type]
            burst_folder_name=str(sm["burst_folder"]),
            use_takeout_json=bool(sm["use_takeout_json"]),
            separate_videos_mode=str(sm["separate_videos_mode"]),
            videos_folder_name=str(sm["videos_folder"]),
            separate_raws=bool(sm["separate_raws"]),
            raws_folder_name=str(sm["raws_folder"]),
            group_by_camera=bool(sm["group_by_camera"]),
        )

    def _update_live_preview(self) -> None:
        cfg = self._build_config()
        orig, dup = preview_example_paths(cfg)
        other = preview_other_example(cfg)
        self.var_example_orig.set(f"Cíl\\{orig}")
        self.var_example_dup.set(f"Cíl\\{dup}" if not dup.startswith("(") else dup)
        self.var_example_other.set(f"Cíl\\{other}" if not other.startswith("(") else other)
        self.var_smart_summary.set(f"Chytré funkce (záložka 2):  {self.tab_smart.active_summary()}")

    def _validate_folders(self) -> Optional[SortConfig]:
        valid_srcs = [p for p in self._source_folders if p.strip() and Path(p).is_dir()]
        dst_str = self.var_dest.get().strip()
        if not valid_srcs:
            messagebox.showwarning(
                "Chybí zdrojové složky",
                "Přidej prosím alespoň jednu existující zdrojovou složku pomocí „+ Přidat složku…“ nebo „+ Více najednou…“.",
            )
            return None
        if not dst_str:
            messagebox.showwarning("Chybí cílová složka", "Vyber prosím cílovou složku, kam se fotky uloží.")
            return None
        try:
            d_from = parse_user_date(self.var_date_from.get(), is_end=False)
            d_to = parse_user_date(self.var_date_to.get(), is_end=True)
        except ValueError as exc:
            messagebox.showwarning("Neplatné období", str(exc))
            return None
        if d_from and d_to and d_from > d_to:
            messagebox.showwarning("Neplatné období", "Datum „Od“ nemůže být pozdější než datum „Do“.")
            return None
        self._save_settings()
        return self._build_config(date_from=d_from, date_to=d_to)

    def _set_busy(self, busy: bool) -> None:
        state_idle = "disabled" if busy else "normal"
        self.btn_dry_run.configure(state=state_idle)
        self.btn_run.configure(state=state_idle)
        self.btn_cancel.configure(state="normal" if busy else "disabled")
        if busy:
            self.btn_undo.configure(state="disabled")
        else:
            self._refresh_undo_button()

    def _refresh_undo_button(self) -> None:
        dst_str = self.var_dest.get().strip()
        journal = Path(dst_str) / UNDO_FILENAME if dst_str else None
        if journal and journal.exists():
            self._last_undo_journal = journal
            if not (self._worker_thread and self._worker_thread.is_alive()):
                self.btn_undo.configure(state="normal")
        else:
            self._last_undo_journal = None
            self.btn_undo.configure(state="disabled")

    def _set_cleaner_status(self, msg: str) -> None:
        self.var_status.set(msg)
        self.var_phase.set("Správa duplikátů")
        self.var_current_dest.set(msg)

    def _set_cleaner_progress(self, pct: int, eta_label: str = "") -> None:
        val = max(0, min(100, pct))
        self.progress["value"] = val
        if eta_label:
            self.var_pct_text.set(f"{val} %   •   {eta_label}")
        else:
            self.var_pct_text.set(f"{val} %")

    def _append_live_log(self, line: str) -> None:
        try:
            if self.live_log.size() >= 400:
                self.live_log.delete(0, 99)
            self.live_log.insert("end", line)
            self.live_log.yview_moveto(1.0)
        except Exception:
            pass

    def _reset_live_progress(self, start_phase: str, copy_weight_ratio: float = 0.0) -> None:
        self._last_ui_tick = 0.0
        self._eta_estimator = EtaEstimator(copy_weight_ratio=copy_weight_ratio)
        self.progress["value"] = 0
        self.var_phase.set(start_phase)
        self.var_pct_text.set("0 %   •   zbývá cca: počítám…")
        self.var_current_item.set("Zahajuji…")
        self.var_current_dest.set("Čekej prosím…")
        try:
            self.live_log.delete(0, "end")
        except Exception:
            pass

    def _update_progress_safe(self, current: int, total: int, message: str) -> None:
        def _apply() -> None:
            self.var_status.set(message)

        self.after(0, _apply)

    def _update_detail_safe(
        self,
        phase: str,
        current: int,
        total: int,
        item_text: str,
        action_text: str,
    ) -> None:
        now = time.monotonic()
        is_edge = current <= 1 or current >= total
        if not is_edge and (now - self._last_ui_tick) < 0.03:
            return
        self._last_ui_tick = now

        def _apply() -> None:
            est = getattr(self, "_eta_estimator", None)
            if est is None:
                est = EtaEstimator()
                self._eta_estimator = est
            pct, eta_str, speed_str = est.update(phase, current, total)
            elapsed_sec = est.elapsed()
            elapsed_lbl = f"   (běží {format_duration_cz(elapsed_sec)})" if elapsed_sec >= 1.0 else ""

            self.progress["value"] = pct
            self.var_phase.set(f"{phase}   •   {speed_str}" if speed_str else phase)
            self.var_pct_text.set(f"{pct} %   ({current} / {total})   •   {eta_str}{elapsed_lbl}")
            self.var_current_item.set(item_text)
            self.var_current_dest.set(action_text)
            if current > 0:
                self._append_live_log(f"[{current}/{total}] {phase}:  {item_text}   |   {action_text}")

        self.after(0, _apply)

    def _cancel_work(self) -> None:
        self._cancel_event.set()
        self.var_phase.set("Ruším operaci…")
        self.var_current_dest.set("Čekám na dokončení rozpracovaného souboru…")

    # ------------------------------------------------------------------ Dry-run
    def _start_dry_run(self) -> None:
        cfg = self._validate_folders()
        if not cfg:
            return
        self._cancel_event.clear()
        self._set_busy(True)
        self._reset_live_progress("Náhled nanečisto — zahajuji…")
        self.notebook.select(self.tab_preview)

        def _worker() -> None:
            try:
                plan = build_sort_plan(
                    cfg,
                    progress_cb=self._update_progress_safe,
                    cancel_check=self._cancel_event.is_set,
                    detail_cb=self._update_detail_safe,
                )
                self.after(0, lambda: self._on_dry_run_finished(plan))
            except Exception as exc:
                self.after(0, lambda: self._on_worker_error(str(exc)))

        self._worker_thread = threading.Thread(target=_worker, daemon=True)
        self._worker_thread.start()

    def _on_dry_run_finished(self, plan: SortPlan) -> None:
        self._set_busy(False)
        self._current_plan = plan
        self._refresh_preview_table()
        self.btn_export_csv.configure(state="normal" if plan.actions else "disabled")

        if plan.cancelled:
            self.progress["value"] = 0
            self.var_phase.set("Náhled zrušen")
            self.var_pct_text.set("0 %")
            self.var_current_item.set("—")
            self.var_current_dest.set("Operace byla zrušena uživatelem.")
            return

        self.progress["value"] = 100
        est = getattr(self, "_eta_estimator", None)
        took_str = format_elapsed_precise_cz(est.elapsed()) if est is not None else ""
        took_suffix = f"   •   hotovo za {took_str}" if took_str else ""
        total_dups = plan.exact_dups_count + plan.visual_dups_count
        summary = (
            f"Originály: {plan.originals_count}, duplikáty: {total_dups}, "
            f"ostatní: {plan.others_count}, přeskočeno: {plan.skipped_count} (zatím nic nepřesunuto)."
        )
        self.var_phase.set("Náhled nanečisto dokončen")
        self.var_pct_text.set(f"100 %   ({plan.total_scanned} souborů){took_suffix}")
        self.var_current_item.set("Kontrola dokončena")
        self.var_current_dest.set(summary)
        self._append_live_log(f"✓ HOTOVO (náhled): {summary}")

    # ------------------------------------------------------------------ Ostrý běh
    def _start_run(self) -> None:
        cfg = self._validate_folders()
        if not cfg:
            return

        if cfg.operation == "move":
            confirm = messagebox.askyesno(
                "Potvrdit přesun souborů",
                "Zvolil(a) jsi režim PŘESUNOUT.\n"
                "Soubory budou přemístěny ze zdrojové složky do cílové struktury\n"
                "(duplikáty půjdou do podsložky „" + cfg.duplicates_folder_name + "“ u originálu).\n\n"
                "Chceš pokračovat?",
            )
            if not confirm:
                return

        copy_ratio = 0.2 if cfg.operation == "move" else 0.75
        if cfg.backup_dest_dir is not None:
            copy_ratio += 0.75

        self._cancel_event.clear()
        self._set_busy(True)
        self._reset_live_progress("Příprava třídění…", copy_weight_ratio=copy_ratio)
        self.notebook.select(self.tab_preview)

        def _worker() -> None:
            try:
                plan = build_sort_plan(
                    cfg,
                    progress_cb=self._update_progress_safe,
                    cancel_check=self._cancel_event.is_set,
                    detail_cb=self._update_detail_safe,
                )
                if plan.cancelled:
                    self.after(0, lambda: self._on_run_finished(plan, ExecutionResult(cancelled=True)))
                    return
                has_space, req_b, free_b = check_disk_space(plan)
                if not has_space:
                    err_msg = (
                        f"Na cílovém disku není dostatek volného místa!\n"
                        f"• Potřeba: {format_file_size(req_b)}\n"
                        f"• Volné místo: {format_file_size(free_b)}\n\n"
                        f"Uvolni prosím místo na disku nebo zvol jinou cílovou složku."
                    )
                    self.after(0, lambda: self._on_worker_error(err_msg))
                    return
                res = execute_sort_plan(
                    plan,
                    progress_cb=self._update_progress_safe,
                    cancel_check=self._cancel_event.is_set,
                    detail_cb=self._update_detail_safe,
                )
                self.after(0, lambda: self._on_run_finished(plan, res))
            except Exception as exc:
                self.after(0, lambda: self._on_worker_error(str(exc)))

        self._worker_thread = threading.Thread(target=_worker, daemon=True)
        self._worker_thread.start()

    def _on_run_finished(self, plan: SortPlan, res: ExecutionResult) -> None:
        self._set_busy(False)
        self._current_plan = plan
        self._refresh_preview_table()
        self.btn_export_csv.configure(state="normal" if plan.actions else "disabled")
        self._refresh_undo_button()

        if res.cancelled:
            self.var_phase.set("Třídění přerušeno")
            self.var_current_item.set("—")
            self.var_current_dest.set(f"Přerušeno uživatelem po zpracování {res.processed} souborů.")
            return

        self.progress["value"] = 100
        est = getattr(self, "_eta_estimator", None)
        took_str = format_elapsed_precise_cz(est.elapsed()) if est is not None else ""
        took_suffix = f"   •   hotovo za {took_str}" if took_str else ""
        verb = "přesunuto" if plan.config.operation == "move" else "zkopírováno"
        self.var_phase.set("Třídění dokončeno")
        self.var_pct_text.set(f"100 %   ({res.processed} zpracováno){took_suffix}")
        already_note = f" (z toho již v cíli: {plan.already_in_dest_count})" if plan.already_in_dest_count else ""
        msg = (
            f"Hotovo! Celkem {verb}: {res.processed} souborů\n"
            f"• Originály: {res.originals_done}\n"
            f"• Duplikáty (ve složce {plan.config.duplicates_folder_name}): {res.duplicates_done}\n"
            f"• Přeskočeno / již na místě: {res.skipped}{already_note}"
        )
        if res.others_done:
            msg += f"\n• Ostatní soubory (ve složce {plan.config.other_folder_name}): {res.others_done}"
        if res.blurry_done:
            msg += f"\n• Rozmazané fotky (ve složce {plan.config.blurry_folder_name}): {res.blurry_done}"
        if res.burst_done:
            msg += f"\n• Sériové snímky (ve složce {plan.config.burst_folder_name}): {res.burst_done}"
        if res.corrupt_done:
            msg += f"\n• Poškozené soubory (ve složce {plan.config.corrupt_folder_name}): {res.corrupt_done}"
        if res.sidecars_done:
            msg += f"\n• Párové sidecar soubory (.xmp/.aae): {res.sidecars_done}"
        if res.backups_done:
            msg += f"\n• Záložní 2. kopie vytvořených souborů: {res.backups_done}"
        if res.errors:
            msg += f"\n• Chyby: {len(res.errors)} (první: {res.errors[0]})"

        done_summary = (
            f"Celkem {verb}: {res.processed}  |  Originály: {res.originals_done}  |  "
            f"Duplikáty: {res.duplicates_done}  |  Ostatní: {res.others_done}  |  Chyby: {len(res.errors)}"
        )
        self.var_phase.set("Třídění dokončeno")
        self.var_pct_text.set(f"100 %   ({res.processed} zpracováno){took_suffix}")
        self.var_current_item.set("Hotovo")
        self.var_current_dest.set(done_summary)
        self._append_live_log(f"✓ HOTOVO: {done_summary}")
        messagebox.showinfo("Třídění dokončeno", msg)

    def _on_worker_error(self, err: str) -> None:
        self._set_busy(False)
        self.var_phase.set("Chyba")
        self.var_current_dest.set(err)
        messagebox.showerror("Chyba při zpracování", err)

    # ------------------------------------------------------------------ Undo
    def _run_undo(self) -> None:
        if not self._last_undo_journal or not self._last_undo_journal.exists():
            messagebox.showinfo("Nelze vrátit", "Nebyl nalezen záznam poslední akce v cílové složce.")
            return
        ok = messagebox.askyesno(
            "Vrátit poslední akci",
            "Opravdu chceš vrátit poslední třídění?\n"
            "• Pokud se přesouvalo, soubory se vrátí zpět do původních složek.\n"
            "• Pokud se kopírovalo, nově vytvořené kopie v cíli se smažou (původní soubory zůstanou).",
        )
        if not ok:
            return

        reverted, errors = undo_last_run(self._last_undo_journal)
        self._refresh_undo_button()
        text = f"Vráceno souborů: {reverted}."
        if errors:
            text += f"\nChyby ({len(errors)}): {errors[0]}"
        self.var_status.set(f"Akce vrácena ({reverted} souborů).")
        messagebox.showinfo("Vrácení dokončeno", text)

    # ------------------------------------------------------------------ Tabulka náhledu + inspektor fotky
    def _refresh_preview_table(self) -> None:
        self.tree.delete(*self.tree.get_children())
        self._row_action_by_iid.clear()
        self._selected_preview_action = None
        self._preview_thumb_ref = None
        self.lbl_insp_img.configure(
            image="",
            text="Klikni na řádek v tabulce\npro zobrazení náhledu fotky\n(dvojklik otevře soubor)",
        )
        self.lbl_insp_meta.configure(text="—")
        self.btn_insp_open.configure(state="disabled")
        self.btn_insp_dir.configure(state="disabled")

        plan = self._current_plan
        if not plan:
            return

        total_dups = plan.exact_dups_count + plan.visual_dups_count
        other_part = f"   |   Ostatní: {plan.others_count}" if plan.others_count else ""
        sc_part = f"   |   Sidecary: {plan.sidecars_count}" if plan.sidecars_count else ""
        self.lbl_summary.configure(
            text=(
                f"Nalezeno: {plan.total_scanned} ({format_file_size(plan.total_bytes)})   |   "
                f"Originály: {plan.originals_count}   |   "
                f"Duplikáty: {total_dups} ({format_file_size(plan.duplicates_bytes)}){other_part}   |   "
                f"Přeskočeno: {plan.skipped_count}   |   "
                f"Bez GPS: {plan.no_gps_count}{sc_part}"
            )
        )

        flt = self.var_filter.get()
        query = self.var_search.get().strip().lower()
        dest_root = plan.config.dest_dir

        shown = 0
        max_rows = 3000  # Aby tabulka zůstala blesková i u 50 000 fotek
        for a in plan.actions:
            if flt == "original" and a.kind != "original":
                continue
            if flt == "duplicates" and a.kind not in ("duplicate_exact", "duplicate_visual"):
                continue
            if flt == "quality" and a.kind not in ("blurry", "corrupt", "burst"):
                continue
            if flt == "other" and a.kind != "other":
                continue
            if flt == "skip" and a.kind not in ("skip", "in_place"):
                continue

            typ_label, tag = self._format_kind(a)
            src_rel = format_source_rel(a.source, plan.config.source_dirs)

            if a.destination:
                try:
                    dst_rel = str(a.destination.relative_to(dest_root))
                except ValueError:
                    dst_rel = str(a.destination)
            else:
                dst_rel = "—"

            if query:
                hay = f"{src_rel} {dst_rel} {a.location_label} {a.reason} {a.date_source}".lower()
                if query not in hay:
                    continue

            if shown >= max_rows:
                self.tree.insert(
                    "",
                    "end",
                    values=("…", f"Zobrazeno prvních {max_rows} položek (pro celý seznam použij Export CSV)", "", "", "", ""),
                    tags=("skip",),
                )
                break

            dt_str = a.capture_dt.strftime("%Y-%m-%d %H:%M") if a.capture_dt else "—"
            dt_col = "—" if a.kind == "other" else f"{dt_str} ({a.date_source})"

            iid = self.tree.insert(
                "",
                "end",
                values=(typ_label, src_rel, dst_rel, dt_col, a.location_label or "—", a.reason),
                tags=(tag,),
            )
            self._row_action_by_iid[iid] = a
            shown += 1

    def _resolve_existing_action_path(self, act: PlannedAction) -> Optional[Path]:
        """Vrátí aktuálně existující cestu k souboru (zdroj před přesunem, nebo cíl po přesunu)."""
        if act.source.exists():
            return act.source
        if act.destination and act.destination.exists():
            return act.destination
        return None

    def _on_preview_row_selected(self, _event=None) -> None:
        sel = self.tree.selection()
        if not sel:
            return
        act = self._row_action_by_iid.get(sel[0])
        if act is None:
            return
        self._selected_preview_action = act
        real_p = self._resolve_existing_action_path(act)

        has_file = real_p is not None
        self.btn_insp_open.configure(state="normal" if has_file else "disabled")
        self.btn_insp_dir.configure(state="normal" if has_file else "disabled")

        dt_txt = act.capture_dt.strftime("%d.%m.%Y %H:%M:%S") if act.capture_dt else "Neznámé"
        dst_txt = str(act.destination.name) if act.destination else "(přeskočeno)"
        info = (
            f"Soubor: {act.source.name}\n"
            f"Velikost: {format_file_size(act.file_size)}\n"
            f"Datum: {dt_txt} ({act.date_source})\n"
            f"Cíl: {dst_txt}\n"
            f"Stav: {act.reason}"
        )
        self.lbl_insp_meta.configure(text=info)

        if real_p is not None:
            thumb = render_thumbnail(real_p, max_size=(225, 175))
            if thumb is not None:
                self._preview_thumb_ref = ImageTk.PhotoImage(thumb)
                self.lbl_insp_img.configure(image=self._preview_thumb_ref, text="")
                return
        self._preview_thumb_ref = None
        self.lbl_insp_img.configure(image="", text=f"[{act.source.suffix.upper() or 'Soubor'}]\nNáhled není k dispozici")

    def _open_selected_preview_file(self) -> None:
        act = self._selected_preview_action
        if not act:
            return
        real_p = self._resolve_existing_action_path(act)
        if real_p is not None:
            try:
                os.startfile(str(real_p))
            except OSError:
                pass

    def _open_selected_preview_dir(self) -> None:
        act = self._selected_preview_action
        if not act:
            return
        real_p = self._resolve_existing_action_path(act)
        if real_p is not None and real_p.parent.exists():
            try:
                os.startfile(str(real_p.parent))
            except OSError:
                pass

    @staticmethod
    def _format_kind(a: PlannedAction) -> tuple:
        if a.kind == "original":
            return "Originál", "original"
        if a.kind == "duplicate_exact":
            return "Duplikát", "dup_exact"
        if a.kind == "duplicate_visual":
            return "Vizuální dup.", "dup_visual"
        if a.kind == "other":
            return "Ostatní", "other"
        if a.kind == "blurry":
            return "Rozmazaná", "blurry"
        if a.kind == "corrupt":
            return "Poškozená", "corrupt"
        if a.kind == "burst":
            return "Série (burst)", "burst"
        if a.kind == "in_place":
            return "Na místě", "skip"
        return "Přeskočeno", "skip"

    def _export_csv(self) -> None:
        if not self._current_plan:
            return
        path = filedialog.asksaveasfilename(
            title="Uložit seznam do CSV",
            defaultextension=".csv",
            initialfile="fototridic_prehled.csv",
            filetypes=[("CSV soubory (Excel)", "*.csv")],
        )
        if not path:
            return
        try:
            export_plan_to_csv(self._current_plan, Path(path))
            messagebox.showinfo("Export hotov", f"Seznam uložen do:\n{path}")
        except Exception as exc:
            messagebox.showerror("Chyba exportu", str(exc))

    def _open_dest_folder(self) -> None:
        dst = self.var_dest.get().strip()
        if dst and Path(dst).exists():
            os.startfile(dst)
        else:
            messagebox.showinfo("Složka neexistuje", "Cílová složka zatím neexistuje nebo není vybraná.")

    def _open_cleaner_from_dest(self) -> None:
        dst = self.var_dest.get().strip()
        self.notebook.select(self.tab_cleaner)
        if dst and Path(dst).is_dir():
            self.tab_cleaner.prefill_and_scan(dst, scan_mode="subfolders")
        else:
            self.tab_cleaner.sync_default_folder_if_empty()

    def _on_tab_changed(self, _event=None) -> None:
        try:
            current = self.notebook.nametowidget(self.notebook.select())
            if current is self.tab_cleaner:
                self.tab_cleaner.sync_default_folder_if_empty()
        except Exception:
            pass

    def _on_global_key(self, event) -> None:
        try:
            current = self.notebook.nametowidget(self.notebook.select())
            if current is not self.tab_cleaner:
                return
            focused = self.focus_get()
            if isinstance(focused, (tk.Entry, ttk.Entry, ttk.Combobox, ttk.Spinbox)):
                return
            self.tab_cleaner.handle_keypress(event.keysym)
        except Exception:
            pass

    # ------------------------------------------------------------------ Ukládání nastavení
    def _save_settings(self) -> None:
        data = {
            "sources": list(self._source_folders),
            "source": self._source_folders[0] if self._source_folders else "",
            "dest": self.var_dest.get(),
            "backup_dest": self.var_backup_dest.get(),
            "smart": self.tab_smart.to_dict(),
            "recursive": self.var_recursive.get(),
            "include_videos": self.var_include_videos.get(),
            "scan_existing": self.var_scan_existing.get(),
            "skip_already_in_dest": self.var_skip_already_in_dest.get(),
            "primary_mode": self.var_primary_mode.get(),
            "time_format": self._time_label_to_key.get(self.var_time_format_label.get(), "Y/M"),
            "location_format": self._loc_label_to_key.get(self.var_location_format_label.get(), "country/city"),
            "no_gps": self._no_gps_label_to_key.get(self.var_no_gps_label.get(), "folder"),
            "rename_mode": self._rename_label_to_key.get(self.var_rename_label.get(), "keep"),
            "album_mode": self._album_label_to_key.get(self.var_album_label.get(), "ignore"),
            "mtime_fallback": self.var_mtime_fallback.get(),
            "skip_small": self.var_skip_small.get(),
            "pair_sidecars": self.var_pair_sidecars.get(),
            "date_from": self.var_date_from.get().strip(),
            "date_to": self.var_date_to.get().strip(),
            "dup_mode": self.var_dup_mode.get(),
            "visual_threshold": int(self.var_visual_threshold.get()),
            "dup_action": self.var_dup_action.get(),
            "dup_folder": self.var_dup_folder.get(),
            "move_other": self.var_move_other.get(),
            "other_folder": self.var_other_folder.get(),
            "operation": self.var_operation.get(),
            "remove_empty": self.var_remove_empty.get(),
        }
        try:
            SETTINGS_FILE.write_text(json.dumps(data, ensure_ascii=False, indent=2), encoding="utf-8")
        except Exception:
            pass

    def _load_settings(self) -> None:
        if not SETTINGS_FILE.exists():
            return
        try:
            data = json.loads(SETTINGS_FILE.read_text(encoding="utf-8"))
        except Exception:
            return
        saved_sources = data.get("sources")
        if isinstance(saved_sources, list):
            self._source_folders = [str(p) for p in saved_sources if p]
        elif data.get("source"):
            self._source_folders = [str(data["source"])]
        self._refresh_sources_listbox()
        self.var_dest.set(data.get("dest", ""))
        self.var_backup_dest.set(data.get("backup_dest", ""))
        if isinstance(data.get("smart"), dict):
            self.tab_smart.from_dict(data["smart"])
        self.var_recursive.set(bool(data.get("recursive", True)))
        self.var_include_videos.set(bool(data.get("include_videos", True)))
        self.var_scan_existing.set(bool(data.get("scan_existing", True)))
        self.var_skip_already_in_dest.set(bool(data.get("skip_already_in_dest", True)))
        self.var_primary_mode.set(data.get("primary_mode", "time"))

        tf = data.get("time_format", "Y/M")
        if tf in TIME_FORMAT_LABELS:
            self.var_time_format_label.set(TIME_FORMAT_LABELS[tf])
        lf = data.get("location_format", "country/city")
        if lf in LOCATION_FORMAT_LABELS:
            self.var_location_format_label.set(LOCATION_FORMAT_LABELS[lf])
        ng = data.get("no_gps", "folder")
        if ng in self._no_gps_key_to_label:
            self.var_no_gps_label.set(self._no_gps_key_to_label[ng])
        rm = data.get("rename_mode", "keep")
        if rm in RENAME_MODE_LABELS:
            self.var_rename_label.set(RENAME_MODE_LABELS[rm])
        am = data.get("album_mode", "ignore")
        if am in ALBUM_MODE_LABELS:
            self.var_album_label.set(ALBUM_MODE_LABELS[am])

        self.var_mtime_fallback.set(bool(data.get("mtime_fallback", True)))
        self.var_skip_small.set(bool(data.get("skip_small", False)))
        self.var_pair_sidecars.set(bool(data.get("pair_sidecars", True)))
        self.var_date_from.set(data.get("date_from", ""))
        self.var_date_to.set(data.get("date_to", ""))
        self.var_dup_mode.set(data.get("dup_mode", "exact"))
        self.var_visual_threshold.set(int(data.get("visual_threshold", 4)))
        self.var_dup_action.set(data.get("dup_action", "subfolder"))
        self.var_dup_folder.set(data.get("dup_folder", "duplikáty"))
        self.var_move_other.set(bool(data.get("move_other", True)))
        self.var_other_folder.set(data.get("other_folder", "Ostatní_soubory"))
        self.var_operation.set(data.get("operation", "copy"))
        self.var_remove_empty.set(bool(data.get("remove_empty", False)))


def run_app() -> None:
    app = FotoTridicApp()
    app.mainloop()
