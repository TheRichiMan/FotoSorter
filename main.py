"""Vstupní bod aplikace FotoTřídič (podporuje běžné spuštění i přenosné .exe)."""

import sys


def _run_self_test() -> int:
    from pathlib import Path
    import reverse_geocode
    from src.gui import ICON_FILE, FotoTridicApp
    from src.metadata import HEIF_AVAILABLE

    geo = reverse_geocode.get((50.0755, 14.4378))
    assert geo.get("country_code") == "CZ", f"Nečekaný výsledek geokodéru: {geo}"
    assert HEIF_AVAILABLE, "pillow_heif není aktivní"
    assert ICON_FILE.exists(), f"Chybí přibalená ikona: {ICON_FILE}"

    app = FotoTridicApp()
    app.withdraw()
    app._on_options_changed()
    app.destroy()

    # Zapíšeme výsledek i do souboru vedle exe (kvůli --windowed režimu bez stdout)
    report = Path(sys.executable).resolve().parent / "_selftest_ok.txt" if getattr(sys, "frozen", False) else Path("_selftest_ok.txt")
    report.write_text(
        f"OK | geo={geo.get('country_code')}/{geo.get('city')} | heif={HEIF_AVAILABLE} | icon={ICON_FILE.name}\n",
        encoding="utf-8",
    )
    return 0


def main() -> None:
    if "--self-test" in sys.argv:
        sys.exit(_run_self_test())
    from src.gui import run_app

    run_app()


if __name__ == "__main__":
    main()
