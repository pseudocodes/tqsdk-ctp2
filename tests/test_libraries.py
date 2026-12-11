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


@pytest.mark.parametrize(("md", "ctp"), [
    ("SHFE.au2610-au2704", "SHFE.SP au2610&au2704"),
    ("SHFE.cu2609-al2609", "SHFE.SPC cu2609&al2609"),
    ("INE.sc2609-sc2610", "INE.SP sc2609&sc2610"),
    ("DCE.SP m2701&m2705", "DCE.SP m2701&m2705"),
    ("CZCE.SPD SR609&SR701", "CZCE.SPD SR609&SR701"),
    ("SHFE.cu2609", "SHFE.cu2609"),
    ("SHFE.au-au", "SHFE.au-au"),  # product filters are not dated contracts
])
def test_spread_symbol_spellings(md, ctp):
    from tqsdk_ctp2 import ctp_symbol, md_symbol
    assert ctp_symbol(md) == ctp_symbol(ctp) == ctp
    assert md_symbol(ctp) == md


def test_native_account_uses_its_own_front():
    from tqsdk import TqAccount
    from tqsdk_ctp2 import TqCtp2
    args = ("offline", "example", "9999", "tcp://offline:1", "app", "code")
    account = TqCtp2(*args)
    assert isinstance(account, TqAccount)
    assert account._connect_td(None, 0) is None
    account._update_otg_info(None)
    assert account._otg_capabilities["shfe_ine_combination"]
    assert account._account_auth == {"feature": None, "account_id": None, "auto_add": False}
    with pytest.raises(ValueError, match="ASCII"):
        TqCtp2(*args, user_product_info="中文")
