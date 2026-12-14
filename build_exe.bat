@echo off
setlocal
cd /d "%~dp0"
echo === Sestavuji nativni FotoTridic.exe (Rust Release + LTO) ===

if exist "%USERPROFILE%\.cargo\bin\cargo.exe" (
    set "PATH=%USERPROFILE%\.cargo\bin;%PATH%"
)

set "GNU_BIN=%USERPROFILE%\.rustup\toolchains\stable-x86_64-pc-windows-gnu\lib\rustlib\x86_64-pc-windows-gnu\bin"
if exist "%GNU_BIN%\llvm-ar.exe" (
    if not exist "target\llvm-tools" mkdir "target\llvm-tools"
    if not exist "target\llvm-tools\llvm-dlltool.exe" copy /Y "%GNU_BIN%\llvm-ar.exe" "target\llvm-tools\llvm-dlltool.exe" >nul
    if not exist "target\llvm-tools\ld.exe" copy /Y "%GNU_BIN%\rust-lld.exe" "target\llvm-tools\ld.exe" >nul
    set "PATH=%GNU_BIN%;%GNU_BIN%\self-contained;%PATH%"
    set "RUSTFLAGS=-C dlltool=%CD%\target\llvm-tools\llvm-dlltool.exe -C link-arg=-B%CD%/target/llvm-tools/"
)

cargo build --release
if errorlevel 1 (
    echo CHYBA pri kompilaci!
    exit /b 1
)

if not exist "dist" mkdir "dist"
copy /Y "target\release\FotoTridic.exe" "dist\FotoTridic.exe" >nul

echo.
if exist "dist\FotoTridic.exe" (
    echo HOTOVO: dist\FotoTridic.exe
) else (
    echo CHYBA: dist\FotoTridic.exe nebyl vytvoren!
    exit /b 1
)
