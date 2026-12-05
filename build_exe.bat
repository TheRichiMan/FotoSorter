@echo off
cd /d "%~dp0"
echo === Sestavuji prenosny FotoTridic.exe ===
".venv\Scripts\python.exe" build_icon.py
".venv\Scripts\pyinstaller.exe" --noconfirm --clean --onefile --windowed ^
  --name FotoTridic ^
  --icon "assets\fototridic.ico" ^
  --add-data "assets\fototridic.ico;assets" ^
  --collect-data reverse_geocode ^
  --collect-all pillow_heif ^
  --hidden-import PIL._tkinter_finder ^
  --exclude-module matplotlib ^
  --exclude-module pytest ^
  main.py
echo.
if exist "dist\FotoTridic.exe" (
    echo HOTOVO: dist\FotoTridic.exe
) else (
    echo CHYBA pri sestavovani!
)
