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


def test_front_configuration_is_stable_and_backward_compatible():
    import hashlib
    import json
    from tqsdk_ctp2 import TqCtp2
    args = ("offline", "example", "9999")
    first, second = "tcp://offline:1", "tcp://[::1]:2"
    old = TqCtp2(*args, first, "app", "code")
    expected_key = hashlib.sha256(json.dumps(["TqCtp2", "9999", "offline", first]).encode()).hexdigest()
    assert old._account_key == expected_key
    assert TqCtp2(*args, front_addr=[first], app_id="app", auth_code="code")._account_key == expected_key
    source = [first, second, first]
    multi = TqCtp2(*args, source, "app", "code")
    source.clear()
    assert multi._config[0] == (first, second)
    assert multi._account_key != old._account_key
    assert multi._account_key == TqCtp2(*args, front_addr=(second, first), app_id="app", auth_code="code")._account_key
    with pytest.raises(TypeError, match="only one"):
        TqCtp2(*args, first, "app", "code", front_addr=second)


@pytest.mark.parametrize("bad", [None, [], "", ["tcp://one:1", ""], ["tcp://one:1", 42],
                                  "http://one:1", "tcp://one", "tcp://:8", "tcp://one:99999",
                                  "tcp://one:1,tcp://two:2", "tcp://one:12\0ignored"])
def test_invalid_fronts_fail_before_connecting(bad):
    from tqsdk_ctp2 import TqCtp2
    from tqsdk_ctp2._native import NativeSession
    with pytest.raises((ValueError, TypeError)):
        TqCtp2("offline", "example", "9999", bad, "app", "code")
    with pytest.raises((ValueError, TypeError)):
        NativeSession(bad, "9999", "offline", "example", "app", "code", "unused", True, 4)
