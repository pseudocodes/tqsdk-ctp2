"""Actual TqApi and MdApi ABI, with no remote authentication or market data."""
import ctypes
import math
import sys
import time
from types import ModuleType
from unittest.mock import patch

import pytest

from tqsdk import TqApi, TqAuth, TqMultiAccount, TqSim, TqTimeoutError
from tqsdk.connect import TqConnect
from tqsdk_ctp2 import Ctp2Error, TqCtp2, TqCtpMd, TqMdGroup, Depth

from vendor_fixture import build_md

SYMBOL = "DCE.m2705"
OTHER = "DCE.a2705"
CZCE = "CZCE.SR705"
GFEX = "GFEX.si2705"


@pytest.fixture
def wire(tmp_path):
    if sys.platform == "win32":
        pytest.skip("C++ fixture requires the Unix toolchain")
    lib = build_md(tmp_path)
    s, i, d = ctypes.c_char_p, ctypes.c_int, ctypes.c_double
    lib.source_tick.argtypes = [i, s, s, i, d, s, s, i, d, d]
    lib.source_tick.restype = lib.source_disconnect.restype = None
    lib.source_disconnect.argtypes = [i]
    lib.source_count.argtypes = [i, i]
    return lib


def tick(lib, i, ms, vol, *, symbol=SYMBOL, px=103, stamp="10:00:03",
         day="20261211", action="20261211", amount=None, ask=104):
    lib.source_tick(i, symbol.split(".")[1].encode(), stamp.encode(), ms, px, day.encode(),
                    action.encode(), vol, vol * 10 if amount is None else amount, ask)


def source(lib, i, **kwargs):
    return TqCtpMd("offline", "example", "9999", f"tcp://source{i}:1", name=f"S{i}",
                   md_library_path=lib._name, user_product_info="0123456789",
                   night_sessions={"20261211": "20261214"}, **kwargs)


@pytest.fixture
def connect(monkeypatch):
    async def market(self, api, url, requests, replies):
        quotes = {s: dict(exchange_id=s.split(".")[0], instrument_id=s, ins_class="FUTURE",
                          price_tick=1, volume_multiple=10, commission=1, margin=30,
                          trading_time={"day": [["09:00:00", "15:00:00"]],
                                        "night": [["21:00:00", "23:00:00"]]})
                  for s in (SYMBOL, OTHER, CZCE, GFEX, "CFFEX.IF2703", "DCE.SP m2701&m2705")}
        await replies.send({"aid": "rtn_data", "data": [
            {"mdhis_more_data": False, "quotes": quotes}]})
        async for request in requests:
            if request["aid"] == "subscribe_quote":
                row = dict(datetime="2026-12-11 10:00:00.000000", last_price=100,
                           ask_price1=101, bid_price1=99)
                await replies.send({"aid": "rtn_data", "data": [{"quotes": {SYMBOL: row}}]})

    auth = TqAuth("offline", "offline")
    monkeypatch.setattr(auth, "login", lambda: None)
    monkeypatch.setattr(auth, "_has_md_grants", lambda symbols: True)
    monkeypatch.setattr(auth, "_has_td_grants", lambda symbols: True)
    monkeypatch.setattr(TqConnect, "_run", market)
    monkeypatch.setitem(sys.modules, "tqsdk.changelog_notification", ModuleType("fixture"))
    with patch("requests.sessions.Session.request", side_effect=AssertionError("unexpected HTTP")), \
            patch.object(TqCtp2, "_open", side_effect=AssertionError("unexpected TD")):
        yield lambda account: TqApi(account=account, auth=auth, _md_url="ws://offline",
                                    debug=False, disable_print=True)


def until(check, api=None, timeout=4):
    deadline = time.monotonic() + timeout
    while not check():
        assert time.monotonic() < deadline
        if api is None:
            time.sleep(.005)
        else:
            api.wait_update(deadline=time.time() + .05)


def test_attach_after_timeout_and_keep_sim_isolated(connect, wire):
    a, b = TqSim(account_id="A"), TqSim(account_id="B")
    with connect(TqMultiAccount([a, b])) as api:
        assert not api.wait_update(deadline=time.time()+.03)
        md = source(wire, 1).attach(api)
        assert md.attach(api) is md
        refs = md.sub_market_data([SYMBOL, OTHER, SYMBOL], timeout=3)
        depth = refs[0]
        assert refs[2] is depth is md.get_depth(SYMBOL)
        assert isinstance(depth, Depth) and depth.last_price == 102
        assert depth.source == "S1" and depth.session_day == "20261211"
        assert depth.callback_ns <= depth.ready_ns <= depth.accepted_ns
        assert math.isnan(api._data["quotes"][SYMBOL].last_price)
        assert not hasattr(api, "sub_market_data")
        quote = api.get_quote(SYMBOL)
        order = api.insert_order(SYMBOL, "BUY", "OPEN", 1, limit_price=100, account=b)
        tick(wire, 1, 0, 124, ask=90)
        until(lambda: b.get_account().frozen_margin == 30 and depth.ask_price1 == 90, api)
        assert order.status == "ALIVE" and quote.ask_price1 == 101
        assert not api.get_order(account=a) and not api.get_trade(account=b)
        api.cancel_order(order, account=b)
        until(lambda: order.status == "FINISHED", api)
        assert order.volume_left == 1
        md.detach()
        until(lambda: depth.state == "unsubscribed", api)
        assert wire.source_count(1, 3) == 1
        md.attach(api)
        assert md.sub_market_data(SYMBOL, timeout=2) is not depth
    assert wire.source_count(1, 3) == 2
    assert md.native_status["phase"] == "closed"


def test_three_sources_rank_without_python_pump_and_share_wire(connect, wire):
    sources = [source(wire, i) for i in (1,2,3)]
    group = TqMdGroup(sources, name="best", match_window_ms=60)
    with connect(TqSim()) as api:
        group.attach(api)
        depth = group.sub_market_data(SYMBOL, timeout=3)
        until(lambda: not depth.degraded, api)
        assert depth.seq == 1
        assert not api.get_order() and len(api._data["trade"]) == 1
        assert "sources" not in api._data["ctp2_md"]
        # No wait_update until all three buckets have expired.
        for v, leader in [(124, 2), (125, 1)]:
            tick(wire, leader, 0, v)
            time.sleep(.005)
            for peer in range(1,4):
                if peer != leader:
                    tick(wire, peer, 0, v)
        tick(wire, 3, 500, 126)
        until(lambda: group.get_latency_stats(SYMBOL)["closed"] == 4)
        stats = group.get_latency_stats(SYMBOL)
        assert stats["matched"] == 2 and stats["missing"] == stats["ineligible"] == 1
        assert stats["sources"]["S2"]["win_rate"] == .5
        assert stats["sources"]["S1"]["missing_rate"] == pytest.approx(1/3)
        assert stats["sources"]["S3"]["p99_lag_us"] > 0
        page = group.read_slices(SYMBOL, limit=2)
        assert page.rows[1].leaders == ["S2"] and page.rows[1].lag_us["S2"] == 0
        rest = group.read_slices(SYMBOL, after=page.next_cursor)
        assert rest.rows[0].leaders == ["S1"]
        assert rest.rows[1].missing_sources == ["S1", "S2"]
        assert depth.seq == 1
        until(lambda: depth.seq == 4, api)
        assert depth.source == "S3" and depth.volume == 126
        with pytest.raises(TqTimeoutError):
            sources[0].sub_market_data(SYMBOL, timeout=.05)
        assert wire.source_count(1, 1) == 1 and wire.source_count(1, 2) == 0
        api._loop.call_later(.02, tick, wire, 1, 600, 127)
        raw = sources[0].sub_market_data(SYMBOL, timeout=2)
        assert raw.volume == 127 and wire.source_count(1, 1) == 1
        group.unsub_market_data(SYMBOL)
        until(lambda: depth.state == "unsubscribed", api)
        assert wire.source_count(1, 2) == 0
        tick(wire, 1, 700, 128)
        until(lambda: raw.volume == 128, api)
        assert depth.volume != 128
        api._loop.call_later(.03, tick, wire, 1, 800, 129)
        assert group.sub_market_data(SYMBOL, timeout=2) is depth
        with pytest.raises(ValueError):
            group.read_slices(SYMBOL, after=page.next_cursor)
        group.detach()
        assert sources[0].native_status["ready"]
        sources[0].unsub_market_data(SYMBOL)
        assert sources[0].native_status["phase"] == "detached"


def test_unavailable_member_and_batch_rollback(connect, wire):
    with connect(TqSim()) as api:
        a,b = source(wire,1),source(wire,4)
        g = TqMdGroup([a,b], name="market").attach(api)
        d = g.sub_market_data(SYMBOL, timeout=2)
        assert d.degraded and d.source == "S1"
        with pytest.raises(Ctp2Error, match="ErrorID"):
            g.sub_market_data([SYMBOL, OTHER, "DCE.SP m2701&m2705"], timeout=2)
        assert g.get_depth(SYMBOL) is d
        assert a.native_status["subscriptions"] == 1
        assert g.native_status["subscriptions"] == 1
        with pytest.raises(Ctp2Error):
            b.sub_market_data(SYMBOL, timeout=2)
        assert api.get_account().balance == 1e7
        g.detach()
        assert api.get_quote(SYMBOL).last_price == 100


def test_czce_same_second_and_gfex_night(connect, wire):
    with connect(TqSim()) as api:
        a, b = source(wire,1),source(wire,2)
        g = TqMdGroup([a,b], name="g", match_window_ms=40).attach(api)
        cz, gf = g.sub_market_data([CZCE, GFEX], timeout=3)
        until(lambda: not cz.degraded and not gf.degraded, api)
        for i in (1,2):
            tick(wire,i,0,124,symbol=CZCE,amount=100*i)
        until(lambda: cz.volume == 124,api)
        leader=int(cz.source[-1])
        tick(wire,leader,0,124,symbol=CZCE,ask=107)
        until(lambda: cz.ask_price1==107,api)
        for i in (1,2):
            tick(wire,i,0,125,symbol=CZCE,amount=110*i)
        until(lambda: cz.volume == 125,api)
        assert cz.amount_mode == "diagnostic" and cz.time_resolution == "millisecond"
        assert cz.czce_zero_ms and cz.update_millisec == 0
        # The same two sources concurrently deliver real milliseconds for GFEX.
        for i in (1, 2):
            tick(wire, i, 0, 124, symbol=GFEX)
        until(lambda: gf.volume == 124, api)
        assert not gf.czce_zero_ms
        for i in (1, 2):
            tick(wire, i, 375, 124, symbol=GFEX)
        until(lambda: gf.update_millisec == 375, api)
        assert gf.datetime.endswith(".375000") and not gf.czce_zero_ms
        until(lambda:g.get_latency_stats(CZCE)["closed"]==3)
        cz_rows = g.read_slices(CZCE).rows
        assert [row.status for row in cz_rows] == ["ineligible", "conflict", "matched"]
        assert all(row.czce_zero_ms for row in cz_rows[1:])
        gf_rows = g.read_slices(GFEX).rows
        assert [row.datetime[-6:] for row in gf_rows[-2:]] == ["000000", "375000"]
        assert all(not row.czce_zero_ms for row in gf_rows)
        for i in (1,2):
            tick(wire,i,0,1,symbol=GFEX,stamp="21:00:00",day="20261214",action="20261214")
            tick(wire,i,0,1,symbol=CZCE,stamp="21:00:00")
        until(lambda: gf.session_day == cz.session_day == "20261214",api)
        assert gf.event_date == cz.event_date == "20261211"
        assert gf.provisional and gf.action_day=="20261214"
        assert cz.trading_day=="20261211"
        assert gf.datetime=="2026-12-11 21:00:00.000000"


def test_slower_source_cannot_lower_group_volume_or_open_an_extra_slice(connect, wire):
    with connect(TqSim()) as api:
        a, b = source(wire, 1), source(wire, 2)
        g = TqMdGroup([a, b], name="volume", match_window_ms=40).attach(api)
        d = g.sub_market_data(SYMBOL, timeout=3)
        until(lambda: not d.degraded, api)
        # Both wires individually advance from the fixture's initial volume of 123.
        tick(wire, 1, 500, 125)
        until(lambda: d.volume == 125, api)
        tick(wire, 1, 0, 125, stamp="10:00:04")
        until(lambda: d.update_time == "10:00:04", api)
        seq = d.seq
        # B is behind A in volume even though its timestamp is equal or later.
        tick(wire, 2, 0, 124, stamp="10:00:04", ask=90)
        tick(wire, 2, 500, 124, stamp="10:00:04", ask=91)
        until(lambda: g.get_latency_stats(SYMBOL)["sources"]["S2"]["diagnostics"].get(
            "counter_regression") == 2)
        assert g.native_status["symbols"][SYMBOL]["seq"] == seq
        assert g.get_latency_stats(SYMBOL)["opened"] == 3
        # Only once B catches up can it lead the later no-trade update.
        tick(wire, 2, 500, 125, stamp="10:00:04", ask=105)
        until(lambda: d.seq == seq + 1, api)
        assert (d.source, d.volume, d.ask_price1) == ("S2", 125, 105)
        until(lambda: g.get_latency_stats(SYMBOL)["closed"] == 4)
        assert [row.volume for row in g.read_slices(SYMBOL).rows] == [123, 125, 125, 125]


def test_disconnect_and_no_replay(connect, wire):
    with connect(TqSim()) as api:
        a, b = source(wire,1),source(wire,2)
        g = TqMdGroup([a,b], name="g").attach(api)
        d = g.sub_market_data(SYMBOL,timeout=3)
        until(lambda: not d.degraded,api)
        tick(wire,1,400,200)
        until(lambda:d.volume==200,api)
        wire.source_disconnect(1)
        until(lambda:d.degraded,api)
        tick(wire,2,500,201)
        until(lambda:d.volume==201,api)
        assert d.source=="S2"
        until(lambda:a.native_status["epoch"] == 2)
        tick(wire,1,600,199)
        tick(wire,2,700,202)
        until(lambda:d.volume==202,api)
        assert d.source=="S2" and wire.source_count(1,1)==2


def test_configuration_and_early_close(connect,wire,tmp_path):
    a,b=source(wire,1,flow_path=tmp_path),source(wire,2,flow_path=tmp_path)
    with pytest.raises(ValueError):
        TqMdGroup([a,a],name="bad")
    with connect(TqSim()) as api:
        with pytest.raises(ValueError,match="flow_path"):
            TqMdGroup([a,b],name="bad").attach(api)
        assert not hasattr(api,"_ctp2_md_bridge")
        a.attach(api)
        with pytest.raises(ValueError,match="duplicate"):
            source(wire,1).attach(api)
    assert wire.source_count(1,3)==1


def test_amount_mode_does_not_change_timestamp_precision_or_source_ownership(connect, wire):
    with connect(TqSim()) as api:
        a = source(wire, 1).attach(api)
        with pytest.raises(ValueError, match="millisecond"):
            source(wire, 2, time_resolution="second")
        b = source(wire, 2, amount_mode="diagnostic")
        raw = a.sub_market_data(SYMBOL, timeout=2)
        group = TqMdGroup([a, b], name="shared").attach(api)
        assert group.attach(api) is group
        with pytest.raises(Ctp2Error, match="already belongs"):
            TqMdGroup([a, source(wire, 3)], name="other").attach(api)
        d = group.sub_market_data(SYMBOL, timeout=2)
        tick(wire, 1, 500, 124)
        tick(wire, 2, 500, 124, amount=999)
        until(lambda: d.volume == raw.volume == 124 and not d.degraded, api)
        assert raw.time_resolution == "millisecond" and raw.datetime.endswith("500000")
        assert d.time_resolution == "millisecond" and d.datetime.endswith("500000")
        assert d.amount_mode == "diagnostic" and raw.amount_mode == "verified"
        group.detach()
        assert a.native_status["ready"] and b.native_status["phase"] == "detached"
        tick(wire, 1, 600, 125)
        until(lambda: raw.volume == 125, api)


def test_unusable_md_only_affects_that_view(connect, tmp_path):
    with connect(TqSim()) as api:
        md = TqCtpMd("offline", "example", "9999", "tcp://offline:1", name="missing",
                     md_library_path=tmp_path / "missing", night_sessions={}).attach(api)
        with pytest.raises(Ctp2Error, match="MD library not found"):
            md.sub_market_data(SYMBOL, timeout=2)
        assert api.get_quote(SYMBOL).last_price == 100
        assert not api.get_order()
        md.detach()
        md.detach()


def test_blank_md_password_and_missing_daytime_trading_day(connect, wire):
    # A blank password is allowed only for an independent market feed.
    def public(user="72617031", password="", broker="9999"):
        return TqCtpMd(user, password, broker, "tcp://source2:1", name="public",
                       md_library_path=wire._name, night_sessions={})

    for bad in (dict(user=""), dict(password=None), dict(password="\0"),
                dict(broker=""), dict(password="p" * 41)):
        with pytest.raises(ValueError):
            public(**bad)

    with connect(TqSim()) as api:
        a, b = source(wire, 1), public().attach(api)
        raw = b.sub_market_data(SYMBOL, timeout=3)
        group = TqMdGroup([a, b], name="day").attach(api)
        merged = group.sub_market_data(SYMBOL, timeout=3)
        tick(wire, 2, 179, 124, day="")
        until(lambda: raw.volume == merged.volume == 124, api)
        for d in (raw, merged):
            assert d.trading_day == ""
            assert d.session_day == d.action_day == "20261211"
            assert d.session_day_inferred and d.datetime.endswith(".179000")
        tick(wire, 2, 679, 125, day="", action="20261210")
        until(lambda: raw.volume == 125, api)
        assert raw.session_day == "" and not raw.session_day_inferred
        assert merged.volume == 124


def test_captured_frames_have_independent_cursors_and_report_overwrites(connect, wire):
    with connect(TqSim()) as api:
        a = source(wire, 1, capture_capacity=3).attach(api)
        d = a.sub_market_data(SYMBOL, timeout=3)
        first = a.read_frames()
        assert first.rows[0].volume == 123
        for vol in range(124, 129):
            tick(wire, 1, 0, vol)
        until(lambda: a.read_frames().latest == 6)
        assert d.volume == 123
        page = a.read_frames(after=first.next_cursor, limit=2)
        assert page.lost == 2 and [row.volume for row in page.rows] == [126, 127]
        assert a.read_frames(after=first.next_cursor).rows[0].volume == 126
        last = a.read_frames(after=page.next_cursor)
        assert last.lost == 0 and last.rows[0].volume == 128
        assert last.rows[0].update_millisec == 0 and last.rows[0].login_day == 20261211
        until(lambda: d.volume == 128, api)
        a.detach()
        a.attach(api)
        with pytest.raises(ValueError, match="stale"):
            a.read_frames(after=first.next_cursor)


def test_readonly_example_with_two_sources(connect, wire, monkeypatch, capsys):
    import importlib.util
    import json
    from pathlib import Path

    path = Path(__file__).parents[1] / "examples" / "independent_md.py"
    definition = importlib.util.spec_from_file_location("independent_md", path)
    example = importlib.util.module_from_spec(definition)
    definition.loader.exec_module(example)
    monkeypatch.setattr(example, "TqApi", lambda account, **kw: connect(account))
    for i, name in enumerate(("A", "B"), 1):
        for key, value in dict(USER="offline", PASS="example", BROKER="9999",
                               FRONT=f"tcp://source{i}:1", LIBRARY=wire._name).items():
            monkeypatch.setenv(f"MD_{name}_{key}", value)
    monkeypatch.setenv("TQ_AUTH_USER", "offline")
    monkeypatch.setenv("TQ_AUTH_PASS", "example")
    monkeypatch.setattr(sys, "argv", [str(path), "--source", "A", "B", "--symbol", SYMBOL,
                                     "--seconds", "1", "--night-session", "20261211=20261214"])
    example.main()
    output = capsys.readouterr().out
    assert "example" not in output
    rows = [json.loads(line) for line in output.splitlines() if line.startswith("{")]
    assert {r["source"] for r in rows if r["kind"] == "frame"} == {"A", "B"}
    assert any(r["kind"] == "stats" and r["data"]["ineligible"] for r in rows)
    assert wire.source_count(1, 3) == wire.source_count(2, 3) == 1
