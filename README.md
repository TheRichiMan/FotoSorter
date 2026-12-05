# FotoTřídič — Photo & Media Organizer

Desktopová aplikace pro Windows určená k rychlému třídění fotografií, videí a dokumentů podle času, polohy a názvů složek, včetně správy duplikátů — lokálně a bez nutnosti instalovat Python.

> **English summary:** Local Windows desktop photo & media organizer distributed as a standalone portable `.exe` (no Python required). Combines multi-format EXIF/QuickTime binary metadata extraction, local KD-tree reverse geocoding (GeoNames), two-stage `SHA-256` + mathematical `dHash` perceptual deduplication, smart preservation of special event folder names, sidecar (`.xmp`/`.aae`) pairing, non-media folder structure preservation, live file-by-file progress tracking, transactional Undo journal, and a side-by-side duplicate cleaner with native Win32 Recycle Bin integration.

---

## Stažení a spuštění BEZ Pythonu (Windows 10/11)

Pro běžné používání na jakémkoliv počítači **nepotřebuješ Python ani nic instalovat**:

1. **[Stáhnout přenosný FotoTridic.exe (nejnovější verze)](https://github.com/TheRichiMan/FotoSorter/releases/latest/download/FotoTridic.exe)** *(nebo sekce **Releases** vpravo na GitHubu)*
2. Zkopíruj tento jediný soubor `FotoTridic.exe` kamkoliv (na plochu, na flashku nebo na jiný počítač) a **dvakrát klikni**.
3. Své nastavení (`nastaveni.json`) si ukládá přímo vedle `.exe`, takže si ho přenášíš s sebou.

---

## Hlavní funkce a technické řešení

* **Flexibilní hierarchie třídění (roky / měsíce / dny × poloha × spešl názvy složek)**
  * Třídění **jen na roky** (`2024`), po měsících (`2024/2024-05` nebo `2024/05 - Květen`), po dnech, podle polohy, nebo jejich kombinace (`Čas → Poloha`, `Poloha → Čas`).
  * **Chytré zachování specifických („spešl“) názvů složek:** pravidlový filtr automaticky ignoruje technické a obecné složky (`DCIM`, `100APPLE`, `Camera`, `Záloha`, `Mobil`, `WhatsApp Images`, datumové složky) a zachová jen smysluplné názvy akcí (`Svatba`, `Chorvatsko`…) — na výběr jako podsložka v roce/měsíci (`2024\Svatba\foto.jpg`), nadřazená složka (`Svatba\2024\foto.jpg`), samostatná složka v kořeni (`Svatba\foto.jpg`), nebo štítek v názvu souboru (`2024\Svatba_foto.jpg`).
  * **Lokální reverzní geokódování:** převod GPS souřadnic na české názvy zemí a měst pomocí lokálního KD-stromu nad databází GeoNames (~140 000+ měst) s prostorovou keší (~100m mřížka).
* **Víceúrovňové čtení metadat (bez externích CLI závislostí)**
  * Podpora běžných fotek (`JPG`, `PNG`, `WEBP`, `TIFF`, `BMP`, `GIF`), **Apple HEIC/HEIF** (`pillow-heif`), **RAW formátů** (`CR2`, `CR3`, `NEF`, `ARW`, `DNG`, `ORF`, `RW2` přes vlastní binární TIFF/EXIF parser) i **videí** (`MP4`, `MOV`, `M4V`, `3GP` – vlastní binární čtení `mvhd` časového razítka a ISO-6709 `©xyz` GPS atomu).
  * Záložní extrakce data z názvů souborů (mobily, snímky obrazovky i WhatsApp `IMG-YYYYMMDD-WA...`) a volitelný filtr období (`Od – Do`).
* **Dvoustupňová detekce duplikátů (inspirováno nástrojem Czkawka)**
  * **Přesné duplikáty:** rychlá filtrace `velikost souboru → částečný hash (první a poslední 64 KB) → plný SHA-256` s nulovým rizikem falešné shody.
  * **Vizuálně shodné kopie (volitelně):** čistě matematický 64bitový rozdílový hash (`dHash` + Hammingova vzdálenost) odhalí zmenšené nebo překomprimované kopie a automaticky zachová nejkvalitnější soubor jako originál.
  * Nalezené duplikáty se ukládají přímo k příslušnému originálu do podsložky `duplikáty/` (včetně porovnání vůči již existující cílové složce).
* **Chytré funkce (záložka 2. Chytré funkce)**
  * **Automatické seskupování událostí a sériových snímků (Burst):** seskupí nepojmenované fotky podle časových mezer do událostí a u rychlých sekvencí snímků ponechá nejostřejší záběr jako hlavní a ostatní odloží do `série/`.
  * **Oddělení snímků obrazovky a chatů:** automaticky rozpozná `Screenshots` a přeposlané soubory z aplikací `WhatsApp`, `Messenger`, `Telegram`, `Signal` či `Viber` do samostatných složek mimo běžné rodinné fotky.
  * **Detekce rozmazaných a poškozených fotek:** měření ostrosti hran přes rozptyl 2D Laplaciánu (`numpy`) + kontrola integrity obrazových dat (poškozené soubory jdou do `Poškozené/`, silně rozmazané do `rozmazané/`).
  * **Oprava posunutého času z foťáku (Time Shift):** posun času pořízení o hodiny/minuty (volitelně omezený jen na vybraný model fotoaparátu v EXIFu, např. `Canon`).
  * **Výběr více složek naráz, Drag & Drop a dvojitá záloha (3-2-1):** přetažení složek myší přímo z Průzkumníka Windows (`WM_DROPFILES`), hromadné zaškrtávací okno podsložek a volitelný zápis 2. záložní kopie na externí disk v jednom průchodu.
* **Párování sidecarů a oddělení ostatních souborů**
  * Automatické párování **sidecar souborů (`.xmp`, `.aae`)** z Lightroomu a iPhonu včetně synchronizovaného přejmenování podle data.
  * **Ostatní soubory mimo média** (`PDF`, `DOCX`, `XLSX`, `TXT`…) lze automaticky odložit do složky `Ostatní_soubory/` při plném zachování jejich původních nadřazených složek.
* **Bezpečnost dat a vizuální správce duplikátů**
  * Režim **Náhled nanečisto (Dry-run)** s filtrováním a exportem do UTF-8 BOM CSV pro Excel + kontrola volného místa na disku.
  * Transakční JSON žurnál pro návrat celé operace jedním kliknutím (**Vrátit poslední akci / Undo**).
  * Záložka **Promazat duplikáty**: boční porovnání náhledů i metadat obou souborů, klávesové zkratky a bezpečné mazání přímo do **Koše Windows** přes nativní Win32 API (`shell32.SHFileOperationW` pomocí `ctypes`).

---

## Architektura projektu

```text
FotoSorter/
├── main.py                  # Vstupní bod aplikace + --self-test režim
├── src/
│   ├── gui.py               # Hlavní 3-záložkové Tkinter/ttk rozhraní s živým průběhem
│   ├── cleaner_tab.py       # Záložka bočního porovnání a čištění duplikátů
│   ├── sorter.py            # Plánovač třídění, dry-run, exekuce, kontrola disku a Undo
│   ├── metadata.py          # EXIF, HEIC, binární TIFF/RAW a MP4/MOV parser metadat
│   ├── duplicates.py        # Dvoustupňový SHA-256 index + 64bit dHash
│   ├── geocoder.py          # Reverzní geokodér s paměťovou keší
│   ├── albums.py            # Pravidlová detekce specifických vs. technických složek
│   ├── cleaner.py           # Párování duplikátů a integrace s Košem Windows (Win32)
│   └── countries_cz.py      # Lokalizační tabulky ISO-3166 zemí a měsíců
├── tests/
│   └── test_fototridic.py   # Automatizované end-to-end a jednotkové testy
├── build_icon.py            # Generátor víceúrovňové Windows ikony (.ico)
└── build_exe.bat            # Lokální sestavení přenosného single-file FotoTridic.exe
```

---

## Vývoj a sestavení ze zdrojového kódu (pro vývojáře)

Pokud chceš upravovat zdrojový kód v Pythonu (3.9+):

```powershell
python -m venv .venv
.\.venv\Scripts\pip install -r requirements.txt
.\.venv\Scripts\python main.py
```

Spuštění testů a lokální sestavení `.exe`:

```powershell
.\.venv\Scripts\python -m unittest tests/test_fototridic.py -v
.\.venv\Scripts\pip install pyinstaller
.\build_exe.bat
```

*(Při každém `git push` do větve `main` navíc GitHub Actions automaticky spustí testy, zkompiluje čerstvý `FotoTridic.exe` a publikuje ho do sekce **Releases**.)*

---

## Licence

Vydáno pod licencí [MIT](LICENSE).
