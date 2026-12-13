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

* **Flexibilní hierarchie třídění a rychlé šablony na 1 kliknutí**
  * Přímá struktura **Rok \ Měsíc \ rovnou fotky** (`2024\05\foto.jpg`, `2024\05 - Květen\foto.jpg` nebo `2024\Květen\foto.jpg`), **jen roky** (`2024\foto.jpg`), po dnech, podle polohy, nebo kombinace (`Čas → Poloha`, `Poloha → Čas`) včetně jednoklikových předvoleb.
  * **Chytré zachování specifických („spešl“) názvů složek:** pravidlový filtr automaticky ignoruje technické a obecné složky (`DCIM`, `100APPLE`, `Camera`, `Záloha`, `Mobil`, `WhatsApp Images`, datumové složky) a zachová jen smysluplné názvy akcí (`Svatba`, `Chorvatsko`…) — volitelně jako podsložka, nadřazená složka, samostatně v kořeni nebo štítek v názvu souboru.
  * **Lokální reverzní geokódování:** převod GPS souřadnic na české názvy zemí a měst pomocí lokálního KD-stromu nad databází GeoNames (~140 000+ měst) s prostorovou keší (~100m mřížka).
* **Víceúrovňové čtení metadat a obnova Google Takeout (.json)**
  * Podpora běžných fotek (`JPG`, `PNG`, `WEBP`, `TIFF`, `BMP`, `GIF`), **Apple HEIC/HEIF** (`pillow-heif`), **RAW formátů** (`CR2`, `CR3`, `NEF`, `ARW`, `DNG`, `ORF`, `RW2` přes vlastní binární TIFF/EXIF parser) i **videí** (`MP4`, `MOV`, `M4V`, `3GP` – vlastní binární čtení `mvhd` časového razítka a ISO-6709 `©xyz` GPS atomu).
  * **Obnova metadat z Google Fotek (Google Takeout `.json`):** automaticky dočte chybějící datum pořízení (`photoTakenTime`) i GPS souřadnice (`geoData`) z párových `.json` / `.supplemental-metadata.json` souborů bez zaplevelení složky ostatních souborů.
  * Záložní extrakce data z názvů souborů (mobily, snímky obrazovky i WhatsApp `IMG-YYYYMMDD-WA...`) a volitelný filtr období (`Od – Do`).
* **Dvoustupňová detekce duplikátů (inspirováno nástrojem Czkawka)**
  * **Přesné duplikáty:** rychlá filtrace `velikost souboru → částečný hash (první a poslední 64 KB) → plný SHA-256` s nulovým rizikem falešné shody.
  * **Vizuálně shodné kopie (volitelně):** čistě matematický 64bitový rozdílový hash (`dHash` + Hammingova vzdálenost) s víceindexovým `O(1)` vyhledáváním (Multi-Index Hashing podle Dirichletova principu) odhalí zmenšené nebo překomprimované kopie a automaticky zachová nejkvalitnější soubor jako originál.
  * **Plynulé dotřiďování do již vytříděného archivu (Incremental Merge):** při přidávání nových fotek do již roztříděné cílové složky se nové snímky plynule zařadí do existujících ročních/měsíčních/událostních složek, zatímco dříve vytříděné fotky (např. při opakovaném připojení stejné SD karty nebo telefonu) se automaticky přeskočí bez vytváření zbytečných kopií v `duplikáty/`.
* **Vysoká rychlost zpracování**
  * Vícevláknová jednoprůchodová analýza (`ThreadPoolExecutor`), přímé podvzorkování JPEG DCT bloků (`libjpeg draft`), rychlý průchod adresářů přes `os.scandir` s O(1) mezipamětí sidecarů, odložené načítání geokodéru a jaderné kopírování přes Win32 `CopyFileW`.
* **Chytré funkce (záložka 2. Chytré funkce)**
  * **Oddělení videí, RAW snímků a podle fotoaparátu:** volitelné směrování videí (`2024\05\Videa\` nebo `Videa\2024\05\`), oddělení RAW souborů (`2024\05\RAW\`) při focení `RAW + JPG`, rozdělení do podsložek podle modelu fotoaparátu/telefonu z EXIFu i přejmenování s názvem zařízení.
  * **Automatické seskupování událostí a sériových snímků (Burst):** seskupí nepojmenované fotky podle časových mezer do událostí a u rychlých sekvencí snímků ponechá nejostřejší záběr jako hlavní a ostatní odloží do `série/`.
  * **Oddělení snímků obrazovky a chatů:** automaticky rozpozná `Screenshots` a přeposlané soubory z aplikací `WhatsApp`, `Messenger`, `Telegram`, `Signal` či `Viber` do samostatných složek mimo běžné rodinné fotky.
  * **Detekce rozmazaných a poškozených fotek:** měření ostrosti hran přes rozptyl 2D Laplaciánu (`numpy`) + kontrola integrity obrazových dat (poškozené soubory jdou do `Poškozené/`, silně rozmazané do `rozmazané/`).
  * **Oprava posunutého času z foťáku (Time Shift):** posun času pořízení o hodiny/minuty (volitelně omezený jen na vybraný model fotoaparátu v EXIFu, např. `Canon`).
  * **Výběr více složek naráz, Drag & Drop a dvojitá záloha (3-2-1):** přetažení složek myší přímo z Průzkumníka Windows (`WM_DROPFILES`), hromadné zaškrtávací okno podsložek a volitelný zápis 2. záložní kopie na externí disk v jednom průchodu.
* **Párování sidecarů a oddělení ostatních souborů**
  * Automatické párování **sidecar souborů (`.xmp`, `.aae`)** z Lightroomu a iPhonu včetně synchronizovaného přejmenování podle data.
  * **Ostatní soubory mimo média** (`PDF`, `DOCX`, `XLSX`, `TXT`…) lze automaticky odložit do složky `Ostatní_soubory/` při plném zachování jejich původních nadřazených složek.
* **Bezpečnost dat, živý inspektor a vizuální správce duplikátů**
  * Režim **Náhled nanečisto (Dry-run)** s okamžitým textovým vyhledáváním, bočním náhledem vybrané fotky, odhadem zbývajícího času (ETA), exportem do UTF-8 BOM CSV pro Excel a kontrolou volného místa na disku.
  * Transakční JSON žurnál pro návrat celé operace jedním kliknutím (**Vrátit poslední akci / Undo**).
  * Záložka **Promazat duplikáty**: boční porovnání náhledů i metadat obou souborů, klávesové zkratky a bezpečné mazání přímo do **Koše Windows** přes nativní Win32 API (`shell32.SHFileOperationW` pomocí `ctypes`).

---

## Architektura projektu

```text
FotoSorter/
├── main.py                  # Vstupní bod aplikace + --self-test režim
├── src/
│   ├── gui.py               # Hlavní 4-záložkové Tkinter/ttk rozhraní s živým průběhem
│   ├── smart_tab.py         # Záložka chytrých funkcí (události, série, ostrost, posun času)
│   ├── cleaner_tab.py       # Záložka bočního porovnání a čištění duplikátů
│   ├── sorter.py            # Vícevláknový plánovač třídění, merge, dry-run, Win32 copy a Undo
│   ├── smart_features.py    # Jednoprůchodová analýza obrazu (DCT, Laplacián, dHash), události a série
│   ├── metadata.py          # EXIF, HEIC, binární TIFF/RAW a MP4/MOV parser metadat
│   ├── duplicates.py        # Dvoustupňový SHA-256 index + O(1) Multi-Index 64bit dHash
│   ├── geocoder.py          # Odloženě načítaný reverzní geokodér s paměťovou keší
│   ├── albums.py            # Pravidlová detekce specifických vs. technických složek
│   ├── cleaner.py           # Vícevláknové párování duplikátů a Koš Windows (Win32)
│   ├── win_dnd.py           # Nativní 64bit Win32 Drag & Drop složek (WM_DROPFILES)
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
