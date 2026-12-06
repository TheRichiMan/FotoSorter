"""100% offline převod GPS souřadnic na zemi a město pomocí lokální databáze GeoNames."""

from __future__ import annotations

import re
from dataclasses import dataclass
from typing import Any, Dict, Optional, Tuple

from .countries_cz import country_name_cz

_rg_module: Any = None


def _get_rg():
    """Odložený import reverse_geocode až při prvním skutečném dotazu na GPS (okamžitý start aplikace)."""
    global _rg_module
    if _rg_module is None:
        import reverse_geocode as rg

        _rg_module = rg
    return _rg_module

_INVALID_WIN_CHARS = re.compile(r'[<>:"/\\|?*\x00-\x1f]')
_RESERVED_WIN_NAMES = {
    "CON", "PRN", "AUX", "NUL",
    "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8", "COM9",
    "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
}


def sanitize_folder_name(name: str, fallback: str = "Neznámé") -> str:
    """Vyčistí text pro bezpečné použití jako název složky ve Windows."""
    cleaned = _INVALID_WIN_CHARS.sub("_", (name or "").strip())
    cleaned = re.sub(r"\s+", " ", cleaned).strip(" .")
    if not cleaned:
        return fallback
    if cleaned.upper() in _RESERVED_WIN_NAMES:
        cleaned = f"_{cleaned}"
    return cleaned[:80]


@dataclass(frozen=True)
class OfflineLocation:
    country: str
    city: str
    state: str
    country_code: str

    def format_parts(self, style: str) -> Tuple[str, ...]:
        """Vrátí seznam podsložek podle zvoleného formátu polohy."""
        c = sanitize_folder_name(self.country, "Neznámá_země")
        m = sanitize_folder_name(self.city, "Neznámé_město")
        s = sanitize_folder_name(self.state, "")

        if style == "country/city":
            return (c, m)
        if style == "country - city":
            return (sanitize_folder_name(f"{c} - {m}"),)
        if style == "country/state/city":
            if s and s.lower() != m.lower() and s.lower() != c.lower():
                return (c, s, m)
            return (c, m)
        if style == "city":
            return (m,)
        if style == "country":
            return (c,)
        return (c, m)

    @property
    def label(self) -> str:
        return f"{self.country} – {self.city}"


class OfflineGeocoder:
    """Rychlý offline reverzní geokodér s paměťovou keší (~100 m mřížka)."""

    def __init__(self) -> None:
        self._cache: Dict[Tuple[float, float], Optional[OfflineLocation]] = {}

    def lookup(self, gps: Optional[Tuple[float, float]]) -> Optional[OfflineLocation]:
        if gps is None:
            return None
        lat, lon = gps
        key = (round(lat, 3), round(lon, 3))
        if key in self._cache:
            return self._cache[key]

        try:
            res = _get_rg().get((lat, lon))
            code = res.get("country_code", "")
            country = country_name_cz(code, res.get("country", ""))
            city = res.get("city") or res.get("county") or "Neznámé_město"
            state = res.get("state") or ""
            loc = OfflineLocation(
                country=country,
                city=city,
                state=state,
                country_code=code,
            )
        except Exception:
            loc = None

        self._cache[key] = loc
        return loc
