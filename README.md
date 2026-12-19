# FotoTřídič 2.0 (Rust + OpenGL GPU)

Vysokovýkonný nativní program v jazyce **Rust** pro Windows 10/11 k bleskovému třídění velkých fotoarchivů, videí, RAW souborů a dokumentů, plynulému slučování nových fotek do existujícího archivu, čištění přesných i vizuálně podobných duplikátů a prohlížení fotek přímo na GPU.

---

## Hlavní přednosti a funkce

- **Extrémní výkon na všech jádrech CPU (`Rayon` + `SIMD` + `Win32`)**
  - Hlavičkové čtení EXIF/GPS (prvních 256 KB souboru), když není nutná pixelová analýza (**~1 880 fotek/s**).
  - Přímé dekódování Luma kanálu přes AVX2 SIMD (`zune-jpeg`) a systémové kodeky **Windows Imaging Component (WIC)** pro Apple **HEIC/HEIF** i **RAW** (`.CR2`, `.CR3`, `.NEF`, `.ARW`, `.DNG`, `.ORF`, `.RW2`).
  - Hardwarově akcelerovaný **SHA-256** (s předfiltrem velikosti a 64KB head+tail) a **64bitový `dHash`** s 9blokovým `O(1)` Multi-Indexem pro okamžité odhalení i zmenšených nebo přeuložených duplikátů.
  - Paralelní kopírování přímo přes jaderné Win32 `CopyFileW` se zachováním metadat a časových razítek.
- **Vložená databáze 155 210 světových měst (3D KD-strom)**
  - Převod GPS souřadnic z EXIFu, MP4/MOV (`©xyz`) nebo Google Takeout `.json` na české názvy zemí a měst v čase `~150 ns` na dotaz přímo z paměti.
- **Flexibilní struktura složek a 1-klikové šablony**
  - `Rok \ Měsíc \ fotky` (`2024\05` nebo `2024\Květen` či `2024\05 - Květen`), pouze roky (`2024`), kombinace času a místa (`Čas → Místo`, `Místo → Čas`) i přejmenování souborů podle data, města či fotoaparátu.
  - Automatické rozpoznání a zachování specifických názvů složek/alb (např. `Dovolená Chorvatsko`, `Svatba`) s odfiltrováním technických složek (`DCIM`, `100APPLE`, `Camera`, `Záloha_Mobil` apod.).
- **Plynulé slučování do existujícího archivu**
  - Do již vytříděné cílové složky lze kdykoliv přidávat další dávky fotek — existující soubory se bezpečně přeskočí a zkopírují se pouze nové snímky.
- **Chytré funkce**
  - Automatické seskupení bezejmenných fotek do **Událostí** podle časových mezer.
  - Detekce **sériových snímků (Burst)** s automatickým výběrem nejostřejší fotky (2D Laplacián) a oddělením rozmazaných či poškozených souborů.
  - Oddělení **Screenshotů** a obrázků z chatů (**WhatsApp, Messenger, Instagram, Telegram…**).
  - Obnova data a GPS z přiložených **Google Takeout `.json`** souborů, párování **`.xmp` / `.aae`** sidecarů, posun času (Time Shift) a volitelná **2. záložní kopie** na další disk.
  - Oddělení ostatních souborů mimo fotek a videí (`PDF`, `DOCX`, `ZIP`…) do složky `Ostatní_soubory` se zachováním původní stromové struktury podsložek.
- **Předčištění před tříděním (Duplikáty & Rozmazané fotky) + GPU Prohlížeč fotek**
  - V jediném paralelním průchodu prohledá libovolný počet surových složek ještě **před samotným tříděním** a najde přesné i podobné duplikáty napříč složkami spolu s rozmazanými a nečitelnými fotkami.
  - Posuvník **Práh ostrosti** filtruje rozmazané snímky okamžitě v reálném čase (`0 ms`) bez nového čtení z disku; duplikáty i rozmazané fotky lze **1 klikem hromadně oddělit bokem** do složky `_Vyřazené` (kterou následné třídění automaticky přeskočí) nebo hromadně přesunout do **Koše Windows**, případně projít ručně vedle sebe (`D` / `M` / `O` / `K`).
  - Vestavěný OpenGL **Prohlížeč fotek 2.0** s levým stromem a vyhledávačem všech složek s fotkami, skoky mezi složkami (`PgUp` / `PgDn`), klikací drobečkovou cestou, spodním GPU filmovým pásem miniatur a posuvníkem pozice, zoomem kolečkem pod kurzor, rotací (`R`), prezentací (`S`), oddělením bokem do `_Vyřazené` (`M`) a mazáním do Koše (`Del`).
- **Živý přehled průběhu, ETA a žurnál pro vrácení zpět (Undo)**
  - Virtualizovaná tabulka zvládající 100 000+ položek při 60+ FPS, výpočet zbývajícího času (`zbývá cca …`) a rychlosti (`soub./s`), export do CSV (UTF-8 BOM pro Excel) a návrat poslední operace jedním klikem.

---

## Naměřené srovnání výkonu (120× JPEG `1600×1200`)

| Verze | Režim třídění | Analýza + plán | Kopírování | Celkem | Rychlost | Velikost `.exe` |
|---|---|---:|---:|---:|---:|---:|
| Původní Python | Plná analýza (`dHash` + ostrost) | — | — | `5,590 s` | `21 fotek/s` | `69,7 MB` |
| Optimalizovaný Python | Plná analýza (`dHash` + ostrost) | `0,251 s` | `0,038 s` | `0,289 s` | `415 fotek/s` | `69,7 MB` |
| **Nativní Rust 2.0** | **Plná analýza (`dHash` + ostrost)** | **`0,097 s`** | **`0,052 s`** | **`0,148 s`** | **`810 fotek/s`** | **`10,8 MB`** |
| **Nativní Rust 2.0** | **Standardní třídění (EXIF/GPS + SHA-256)** | **`0,028 s`** | **`0,036 s`** | **`0,064 s`** | **`1 884 fotek/s`** | **`10,8 MB`** |

---

## Spuštění a sestavení ze zdrojových kódů

### Hotový přenosný program (`.exe`)
Stáhni si `FotoTridic.exe` ze sekce **Releases** (nebo ze složky `dist\FotoTridic.exe` po lokálním sestavení) a rovnou ho spusť na Windows 10/11 (64-bit). Nastavení se ukládá přenosně do `nastaveni.json` vedle `.exe`.

### Sestavení z Rustu
```bat
cargo test --release
build_exe.bat
```
Výsledný samostatný spustitelný soubor najdeš v `dist\FotoTridic.exe`.

---

## Architektura projektu

- `src/main.rs` — vstupní bod aplikace, ikona okna, CLI přepínače `--self-test` a `--benchmark`
- `src/gui.rs` — 5-záložkové české GPU rozhraní (`eframe` / `egui`), šablony, Drag & Drop, virtualizovaná tabulka
- `src/viewer.rs` — GPU Prohlížeč fotek s asynchronním dekodérem, LRU cache, zoomem ke kurzoru a EXIF HUDem
- `src/sorter.rs` — paralelní plánovač a exekutor třídění (`Rayon`), přírůstkové sloučení, ETA, CSV export a Undo žurnál
- `src/metadata.rs` — extrakce EXIF, GPS, MP4/MOV atomů, Google Takeout `.json` a 2D Laplacián ostrosti
- `src/duplicates.rs` — SHA-256 (s 64KB předfiltrem) a 64bitový `dHash` s `O(1)` 9blokovým Multi-Indexem
- `src/geocoder.rs` — komprimovaný binární 3D KD-strom 155 210 měst (`assets/cities_kdtree.zz`) s českými názvy zemí
- `src/albums.rs` — rozpoznání specifických názvů alb a událostí od technických složek
- `src/smart_features.rs` — časové shlukování událostí, detekce sérií (Burst), screenshotů/chatů a posun času
- `src/cleaner.rs` — skener a správce duplikátů s povýšením fotek, správou sidecarů a Košem Windows
- `src/wic_win32.rs` — nativní Win32 API (`CopyFileW`, `SHFileOperationW`, `GetDiskFreeSpaceExW`) a SIMD/WIC dekodéry
- `tests/core_tests.rs` — integrační testy všech režimů třídění, slučování, duplikátů, chytrých funkcí a čističe
