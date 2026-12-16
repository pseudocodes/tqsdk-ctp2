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
    assert old.front_url == first
    assert TqCtp2(*args, front_url=[first], app_id="app", auth_code="code")._account_key == expected_key
    source = [first, second, first]
    multi = TqCtp2(*args, source, "app", "code")
    source.clear()
    assert multi._config[0] == (first, second)
    assert multi.front_url == f"{first},{second}"
    assert TqCtp2(*args, f"{first},{second}", "app", "code")._account_key == multi._account_key
    assert multi._account_key != old._account_key
    assert multi._account_key == TqCtp2(*args, front_url=(second, first), app_id="app", auth_code="code")._account_key


def test_front_url_is_required_and_matches_tqctp():
    import inspect
    from tqsdk import TqCtp
    from tqsdk_ctp2 import TqCtp2
    params = inspect.signature(TqCtp2).parameters
    assert tuple(params)[:6] == tuple(inspect.signature(TqCtp).parameters)[:6]
    assert params["front_url"].default is inspect.Parameter.empty
    assert [name for name in params if name.startswith("front_")] == ["front_broker", "front_url"]


def test_string_fronts():
    from tqsdk_ctp2 import TqCtp2
    args = dict(account_id="offline", password="example", front_broker="9999",
                app_id="app", auth_code="code")
    first, second = "tcp://one:1", "tcp://[::1]:2"
    single = TqCtp2(**args, front_url=first)
    assert single.front_url == first
    assert single._config[0] == (first,)
    for value in (f" {first}, {second} , {first} ", [first, second], (first, second)):
        account = TqCtp2(**args, front_url=value)
        assert account._config[0] == (first, second)
        assert account.front_url == f"{first},{second}"
        assert account._account_key == TqCtp2(**args, front_url=[second, first])._account_key
    with pytest.raises(ValueError, match="index 1"):
        TqCtp2(**args, front_url=f"{first}, ,{second}")


def test_flow_config_is_optional_and_resolved_once(tmp_path, monkeypatch):
    from tqsdk_ctp2 import TqCtp2, _native

    args = ("offline", "example", "9999", "tcp://offline:1", "app", "code")
    monkeypatch.chdir(tmp_path)
    default = TqCtp2(*args)
    assert default.config["flow_path"] is None
    for invalid in ("", "bad\0path"):
        with pytest.raises(ValueError, match="flow_path"):
            TqCtp2(*args, flow_path=invalid)
    account = TqCtp2(*args, flow_path="flows", production_mode=False, timeout=9,
                     user_product_info="abc", md_front_url="tcp://md:1")
    assert account._account_key == default._account_key
    assert not (tmp_path / "flows").exists()
    monkeypatch.chdir(tmp_path.parent)
    monkeypatch.setattr(_native, "NativeSession", lambda *args, **kwargs: (args, kwargs))
    positional, options = account._open()
    assert positional[-2:] == (False, 9)
    assert options["user_product_info"] == "abc"
    assert options["flow_path"] == str(tmp_path.resolve() / "flows")
    assert options["md_front"] == ("tcp://md:1",)


@pytest.mark.parametrize("bad", [None, [], "", ["tcp://one:1", ""], ["tcp://one:1", 42],
                                  "http://one:1", "tcp://one", "tcp://:8", "tcp://one:99999",
                                  "tcp://one:1,", ",tcp://two:2", "tcp://one:1,,tcp://two:2",
                                  "tcp://1,tcp://2", "tcp://one:1,tcp://two:0",
                                  "tcp://one:1,http://two:2", "tcp://one:12\0ignored"])
def test_invalid_fronts_fail_before_connecting(bad):
    from tqsdk_ctp2 import TqCtp2
    from tqsdk_ctp2._native import NativeSession
    with pytest.raises((ValueError, TypeError)):
        TqCtp2("offline", "example", "9999", bad, "app", "code")
    with pytest.raises((ValueError, TypeError)):
        NativeSession(bad, "9999", "offline", "example", "app", "code", "unused", True, 4)
