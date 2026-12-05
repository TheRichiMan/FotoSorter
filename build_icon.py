"""Vygeneruje čistou ikonu assets/fototridic.ico pro aplikaci a .exe soubor."""

from pathlib import Path
from PIL import Image, ImageDraw


def make_icon() -> None:
    out = Path(__file__).resolve().parent / "assets" / "fototridic.ico"
    out.parent.mkdir(parents=True, exist_ok=True)

    size = 256
    img = Image.new("RGBA", (size, size), (0, 0, 0, 0))
    d = ImageDraw.Draw(img)

    # Tmavě modré pozadí se zaoblenými rohy
    d.rounded_rectangle([12, 22, 244, 244], radius=44, fill=(30, 58, 95, 255))
    # Ouškem složky nahoře
    d.rounded_rectangle([24, 14, 118, 64], radius=16, fill=(30, 58, 95, 255))

    # Bílá fotka uvnitř složky
    d.rounded_rectangle([42, 62, 214, 198], radius=18, fill=(255, 255, 255, 255))
    # Modrá obloha uvnitř rámečku fotky
    d.rounded_rectangle([54, 74, 202, 168], radius=10, fill=(147, 197, 253, 255))
    # Slunce
    d.ellipse([152, 86, 184, 118], fill=(251, 191, 36, 255))
    # Hory
    d.polygon([(54, 168), (104, 112), (146, 168)], fill=(30, 64, 175, 255))
    d.polygon([(112, 168), (154, 122), (202, 168)], fill=(37, 99, 235, 255))

    # Zelený offline/hotovo odznak vpravo dole
    d.ellipse([166, 166, 242, 242], fill=(21, 128, 61, 255), outline=(255, 255, 255, 255), width=7)
    d.line([(188, 204), (200, 218), (222, 190)], fill=(255, 255, 255, 255), width=9, joint="curve")

    img.save(out, format="ICO", sizes=[(256, 256), (128, 128), (64, 64), (48, 48), (32, 32), (16, 16)])
    print(f"Ikona uložena: {out}")


if __name__ == "__main__":
    make_icon()
