"""Locate the CTP runtime distributed inside an installed platform wheel."""
import os
from pathlib import Path
import sys


def _bundled_path(kind):
    """Return the absolute path of the bundled trader or market-data (md) library."""
    stems = {"trader": "thosttraderapi_se", "md": "thostmduserapi_se"}
    if kind not in stems:
        raise ValueError("kind must be 'trader' or 'md'")
    suffix = {"darwin": ".dylib", "linux": ".so", "win32": ".dll"}.get(sys.platform)
    if suffix is None:
        raise OSError(f"CTP 6.7.13 is unavailable on {sys.platform}")
    stem = stems[kind]
    root = Path(__file__).resolve().parent / "_vendor" / "6.7.13"
    path = (root / (stem + ".framework") / "Versions" / "A" / stem
            if sys.platform == "darwin" else root / (stem + suffix))
    return path


def default_library(kind="trader"):
    """Return the absolute path of the bundled trader or MD library."""
    path = _bundled_path(kind)
    if not path.is_file():
        raise FileNotFoundError(f"CTP library is missing from this installation: {path}")
    return str(path)


def trader_library(explicit=None):
    configured = explicit or os.environ.get("TQCTP2_TRADER_LIBRARY")
    return str(Path(configured).expanduser().resolve()) if configured else default_library()


def md_library(explicit=None):
    # Check existence inside the MD worker so a missing MD library cannot
    # prevent a healthy trading session from starting.
    configured = explicit or os.environ.get("TQCTP2_MD_LIBRARY")
    return str(Path(configured).expanduser().resolve()) if configured else str(_bundled_path("md"))
