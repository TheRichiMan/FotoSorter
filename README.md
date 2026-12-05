# FotoTřídič — 100% Offline Photo & Media Organizer

Desktopová aplikace pro Windows v Pythonu (`Tkinter`) určená k rychlému, deterministickému a **100% offline** třídění fotografií, videí a dokumentů **bez využití AI a bez jakéhokoliv síťového připojení** (ověřeno statickou AST analýzou nulových síťových importů v testech).

> **English summary:** Privacy-first, zero-network desktop photo & media organizer for Windows written in Python. Combines multi-format EXIF/QuickTime binary metadata extraction, offline KD-tree reverse geocoding (GeoNames), two-stage `SHA-256` + mathematical `dHash` perceptual deduplication, sidecar (`.xmp`/`.aae`) pairing, non-media folder structure preservation, transactional Undo journal, and a side-by-side duplicate cleaner with native Win32 Recycle Bin integration.

---

## Hlavní funkce a technické řešení

* **Flexibilní hierarchie třídění (čas × poloha × událost)**
  * Třídění podle času (8 formátů od `RRRR` přes `RRRR/RRRR-MM` až po dny a české názvy měsíců), podle polohy, nebo jejich kombinace (`Čas → Poloha`, `Poloha → Čas`).
  * **100% offline reverzní geokódování:** převod GPS souřadnic na české názvy zemí a měst pomocí lokálního KD-stromu nad databází GeoNames (~140 000+ měst) s prostorovou keší (~100m mřížka).
* **Víceúrovňové čtení metadat (bez externích CLI závislostí)**
  * Podpora běžných fotek (`JPG`, `PNG`, `WEBP`, `TIFF`, `BMP`, `GIF`), **Apple HEIC/HEIF** (`pillow-heif`), **RAW formátů** (`CR2`, `CR3`, `NEF`, `ARW`, `DNG`, `ORF`, `RW2` přes vlastní binární TIFF/EXIF parser) i **videí** (`MP4`, `MOV`, `M4V`, `3GP` – vlastní binární čtení `mvhd` časového razítka a ISO-6709 `©xyz` GPS atomu).
  * Záložní extrakce data z názvů souborů (regulární výrazy pro mobilní telefony, snímky obrazovky i WhatsApp `IMG-YYYYMMDD-WA...`).
* **Dvoustupňová detekce duplikátů (inspirováno nástrojem Czkawka, bez AI)**
  * **Přesné duplikáty:** rychlá filtrace `velikost souboru → částečný hash (první a poslední 64 KB) → plný SHA-256` s nulovým rizikem falešné shody.
  * **Vizuálně shodné kopie (volitelně):** čistě matematický 64bitový rozdílový hash (`dHash` + Hammingova vzdálenost) odhalí zmenšené nebo překomprimované kopie a automaticky zachová nejkvalitnější soubor (EXIF + GPS + nejvyšší rozlišení) jako originál.
  * Nalezené duplikáty se automaticky ukládají přímo k příslušnému originálu do podsložky `duplikáty/` (včetně inkrementálního porovnání vůči již existující cílové knihovně).
* **Chytré zachování specifických složek, sidecarů a ostatních souborů**
  * Pravidlový filtr odlišuje obecné/technické složky (`DCIM`, `100APPLE`, `Camera`, `Záloha`, `WhatsApp Images`, datumové složky) od skutečných názvů událostí (`Svatba`, `Chorvatsko`…) a zachová je buď jako podsložku uvnitř měsíce, nebo jako štítek v názvu souboru.
  * Automatické párování **sidecar souborů (`.xmp`, `.aae`)** z Lightroomu a iPhonu včetně synchronizovaného přejmenování podle data.
  * **Ostatní soubory mimo média** (`PDF`, `DOCX`, `XLSX`, `TXT`…) lze automaticky oddělit do složky `Ostatní_soubory/` při plném zachování jejich původní stromové struktury nadřazených složek.
* **Bezpečnost dat a vizuální správce duplikátů**
  * Režim **Náhled nanečisto (Dry-run)** s filtrováním a exportem do UTF-8 BOM CSV pro Excel.
  * Kontrola volného místa na cílovém disku před spuštěním operace.
  * Transakční JSON žurnál pro návrat celé operace jedním kliknutím (**Vrátit poslední akci / Undo**).
  * Samostatná záložka **Promazat duplikáty**: boční porovnání náhledů i metadat obou souborů, klávesové zkratky a bezpečné mazání přímo do **Koše Windows** přes nativní Win32 API (`shell32.SHFileOperationW` pomocí `ctypes`).

---

## Architektura projektu

```text
FotoTridic/
├── main.py                  # Vstupní bod aplikace + offline --self-test režim
├── src/
│   ├── gui.py               # Hlavní 3-záložkové Tkinter/ttk rozhraní (High-DPI)
│   ├── cleaner_tab.py       # Záložka bočního porovnání a čištění duplikátů
│   ├── sorter.py            # Plánovač třídění, dry-run, exekuce, kontrola disku a Undo
│   ├── metadata.py          # EXIF, HEIC, binární TIFF/RAW a MP4/MOV parser metadat
│   ├── duplicates.py        # Dvoustupňový SHA-256 index + 64bit dHash bez AI
│   ├── geocoder.py          # Offline reverzní geokodér s paměťovou keší
│   ├── albums.py            # Pravidlová detekce specifických vs. technických složek
│   ├── cleaner.py           # Párování duplikátů a integrace s Košem Windows (Win32)
│   └── countries_cz.py      # Lokalizační tabulky ISO-3166 zemí a měsíců
├── tests/
│   └── test_fototridic.py   # 12 end-to-end a jednotkových offline testů
├── build_icon.py            # Generátor víceúrovňové Windows ikony (.ico)
└── build_exe.bat            # Skript pro sestavení přenosného single-file FotoTridic.exe
```

---

## Spuštění ze zdrojového kódu

Požadavky: **Windows 10/11** a **Python 3.9+**.

```powershell
python -m venv .venv
.\.venv\Scripts\pip install -r requirements.txt
.\.venv\Scripts\python main.py
```

### Spuštění automatických testů

```powershell
.\.venv\Scripts\python -m unittest tests/test_fototridic.py -v
```

### Sestavení přenosného `FotoTridic.exe` (bez nutnosti Pythonu na cílovém PC)

```powershell
.\.venv\Scripts\pip install pyinstaller
.\build_exe.bat
```

Výsledný samostatný soubor `dist\FotoTridic.exe` obsahuje přibalenou offline databázi měst i podporu HEIC a ukládá konfiguraci `nastaveni.json` přenositelně vedle spustitelného souboru.

---

## Licence

Vydáno pod licencí [MIT](LICENSE).
