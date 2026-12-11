from pathlib import Path

import pytest

from tqsdk_ctp2 import default_library
from tqsdk_ctp2 import libraries


def test_trader_selection(tmp_path, monkeypatch):
    monkeypatch.delenv("TQCTP2_TRADER_LIBRARY", raising=False)
    assert libraries.trader_library() == default_library()
    assert Path(default_library()).is_file()
    assert Path(default_library("md")).is_file()
    configured, explicit = tmp_path / "configured", tmp_path / "explicit"
    monkeypatch.setenv("TQCTP2_TRADER_LIBRARY", str(configured))
    assert libraries.trader_library() == str(configured)
    assert libraries.trader_library(explicit) == str(explicit)


def test_missing_library_and_unknown_kind(tmp_path, monkeypatch):
    monkeypatch.setattr(libraries, "__file__", str(tmp_path / "libraries.py"))
    with pytest.raises(FileNotFoundError, match="missing"):
        default_library()
    with pytest.raises(ValueError, match="kind"):
        default_library("unknown")
