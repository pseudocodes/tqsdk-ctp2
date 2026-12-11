from datetime import datetime
import importlib.util
from pathlib import Path
from types import SimpleNamespace

import pytest

spec = importlib.util.spec_from_file_location("simnow_smoke", Path(__file__).resolve().parents[1] / "scripts/simnow_smoke.py")
smoke = importlib.util.module_from_spec(spec)
spec.loader.exec_module(smoke)


def when(value):
    return datetime.fromisoformat(value).replace(tzinfo=smoke.SHANGHAI)


@pytest.mark.parametrize(("stamp", "ports"), [
    ("2026-12-11 09:00", smoke.STANDARD), ("2026-12-11 11:30", ()),
    ("2026-12-11 13:00", smoke.STANDARD), ("2026-12-11 15:14", smoke.STANDARD),
    ("2026-12-11 15:15", ()), ("2026-12-11 15:59", ()), ("2026-12-11 16:00", (40001,)),
    ("2026-12-11 21:00", (*smoke.STANDARD, 40001)), ("2026-12-12 02:29", smoke.STANDARD),
    ("2026-12-12 02:30", ()), ("2026-12-13 21:00", (40001,)), ("2026-12-14 01:10", ()),
    ("2026-10-01 09:30", ()), ("2026-09-30 21:15", (40001,)),
])
def test_time_windows(stamp, ports):
    market_open = lambda day: day.weekday() < 5 and day.isoformat() != "2026-10-01"
    assert smoke.eligible_ports(when(stamp), market_open) == ports
    assert smoke.eligible_ports(when(stamp).astimezone(smoke.ZoneInfo("UTC")), market_open) == ports


def test_retry_warning_and_skip(monkeypatch, tmp_path):
    summary = tmp_path / "summary"
    monkeypatch.setenv("GITHUB_STEP_SUMMARY", str(summary))
    now = when("2026-12-11 21:30")
    called = []
    def connect(port):
        called.append(port)
        return port == 40001
    assert smoke.probe(now, True, connect, lambda _: True) == "READY"
    assert called == [30001, 30002, 30003, 40001]
    assert smoke.probe(now, True, lambda _: False, lambda _: True) == "UNAVAILABLE"
    assert smoke.probe(now, False, lambda _: pytest.fail("must not connect"), lambda _: True) == "NO_SECRETS"
    assert "UNAVAILABLE" in summary.read_text()


def test_only_start_receive_and_close(monkeypatch):
    import tqsdk_ctp2
    closed = []
    events = iter(['{"kind":"phase","phase":"login"}', '{"kind":"snapshot","generation":1}'])
    session = SimpleNamespace(recv=lambda: next(events), close=lambda: closed.append(True))
    monkeypatch.setattr(tqsdk_ctp2, "TqCtp2", lambda *a, **kw: SimpleNamespace(_open=lambda: session))
    for k in ("SIMNOW_USER_0", "SIMNOW_PASS_0"):
        monkeypatch.setenv(k, "fixture")
    assert smoke.startup(30003)
    assert closed == [True]
