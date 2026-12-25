"""Actual TqApi and MdApi ABI, with no remote authentication or market data."""
import csv
import ctypes
import math
import sys
import time
from datetime import date, datetime
from pathlib import Path
from types import ModuleType
from unittest.mock import patch

import pytest

from tqsdk import TqApi, TqAuth, TqMultiAccount, TqSim, TqTimeoutError
from tqsdk.connect import TqConnect
from tqsdk_ctp2 import Ctp2Error, TqCtp2, TqCtpMd, TqMdGroup, Depth
from tqsdk_ctp2 import md as md_impl

from vendor_fixture import build_md

SYMBOL = "DCE.m2705"
OTHER = "DCE.a2705"
CZCE = "CZCE.SR705"
GFEX = "GFEX.si2705"
QUIET = "CFFEX.IF2703"


@pytest.fixture
def wire(tmp_path):
    if sys.platform == "win32":
        pytest.skip("C++ fixture requires the Unix toolchain")
    lib = build_md(tmp_path)
    s, i, d = ctypes.c_char_p, ctypes.c_int, ctypes.c_double
    lib.source_tick.argtypes = [i, s, s, i, d, s, s, i, d, d]
    lib.source_tick.restype = lib.source_disconnect.restype = None
    lib.source_disconnect.argtypes = [i]
    lib.acknowledge_if2703.restype = None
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
def extra_quotes():
    return {}


@pytest.fixture
def connect(monkeypatch, extra_quotes):
    def open_api(account):
        return TqApi(account=account, auth=auth, _md_url="ws://offline",
                     debug=False, disable_print=True)

    async def market(self, api, url, requests, replies):
        quotes = {s: dict(exchange_id=s.split(".")[0], instrument_id=s, ins_class="FUTURE",
                          price_tick=1, volume_multiple=10, commission=1, margin=30,
                          trading_time={"day": [["09:00:00", "15:00:00"]],
                                        "night": [["21:00:00", "23:00:00"]]})
                  for s in (SYMBOL, OTHER, CZCE, GFEX, "CFFEX.IF2703", "DCE.eg2705", "DCE.SP m2701&m2705")}
        quotes.update(extra_quotes)

        def send_quote(stamp):
            row = dict(datetime=stamp, last_price=100, ask_price1=101, bid_price1=99)
            replies.send_nowait({"aid": "rtn_data", "data": [{"quotes": {SYMBOL: row}}]})

        open_api.send_quote = send_quote
        await replies.send({"aid": "rtn_data", "data": [
            {"mdhis_more_data": False, "quotes": quotes}]})
        async for request in requests:
            if request["aid"] == "subscribe_quote":
                send_quote("2026-12-11 10:00:00.000000")

    auth = TqAuth("offline", "offline")
    monkeypatch.setattr(auth, "login", lambda: None)
    monkeypatch.setattr(auth, "_has_md_grants", lambda symbols: True)
    monkeypatch.setattr(auth, "_has_td_grants", lambda symbols: True)
    monkeypatch.setattr(TqConnect, "_run", market)
    monkeypatch.setitem(sys.modules, "tqsdk.changelog_notification", ModuleType("fixture"))
    with patch("requests.sessions.Session.request", side_effect=AssertionError("unexpected HTTP")), \
            patch.object(TqCtp2, "_open", side_effect=AssertionError("unexpected TD")):
        yield open_api


def until(check, api=None, timeout=4):
    deadline = time.monotonic() + timeout
    while not check():
        assert time.monotonic() < deadline
        if api is None:
            time.sleep(.005)
        else:
            api.wait_update(deadline=time.time() + .05)


@pytest.fixture
def night_replay(wire, extra_quotes):
    """L1 fields captured on Fri Dec 25, including the three different front clocks."""
    with Path(__file__).with_name("auction_20261225.csv").open(newline="") as data:
        rows = list(csv.DictReader(data))
    for r in rows:
        sym = r["symbol"]
        # The fixture uses a common fine tick to isolate session and slice logic.
        extra_quotes[sym] = dict(exchange_id=sym.split(".")[0], instrument_id=sym,
                                 ins_class="FUTURE" if sym == "CZCE.MA705" else "OPTION",
                                 price_tick=.01, volume_multiple=10, commission=1, margin=30,
                                 trading_time={"day": [["09:00:00", "15:00:00"]],
                                               "night": [["21:00:00", r["night_end"]]]})
    s, i, d = ctypes.c_char_p, ctypes.c_int, ctypes.c_double
    wire.md_replay_day.argtypes = [s]
    wire.md_replay_day.restype = wire.md_replay_depth.restype = None
    wire.md_replay_depth.argtypes = [i, s, s, s, s, i, i, d, d, d, d, d, i, d, i]
    wire.md_replay_day(b"20261228")
    ids = {"HY": 1, "ZXJT": 2, "XZ": 3}
    feeds = [TqCtpMd("offline", "example", "9999", f"tcp://source{idx}:1", name=name,
                     md_library_path=wire._name, night_sessions={"20261225": "20261228"},
                     capture_capacity=128) for name, idx in ids.items()]

    def replay(r):
        wire.md_replay_depth(ids[r["source"]], r["symbol"].split(".")[1].encode(),
                             r["trading_day"].encode(), r["action_day"].encode(),
                             r["update_time"].encode(), int(r["update_millisec"]), int(r["volume"]),
                             float(r["amount"]), float(r["last_price"]), float(r["pre_settlement"]),
                             float(r["open_interest"]), float(r["bid_price1"] or sys.float_info.max),
                             int(r["bid_volume1"]), float(r["ask_price1"] or sys.float_info.max),
                             int(r["ask_volume1"]))

    return rows, feeds, replay


def test_night_auction_three_front_snapshots(connect, night_replay):
    rows, feeds, replay = night_replay
    options = [r for r in rows if r["symbol"] != "CZCE.MA705"]
    symbols = sorted({r["symbol"] for r in options})
    assert len(options) == 102 and len(symbols) == 34
    with connect(TqSim()) as api:
        g = TqMdGroup(feeds, name="opening").attach(api)
        refs = g.sub_market_data(symbols, wait_for="ack", timeout=3)
        assert all(d.state == "subscribed" and d.seq == 0 for d in refs)
        until(lambda: all(len(s["acknowledged_sources"]) == 3 for s in g.native_status["symbols"].values()))
        # Deliver XZ first to exercise the 20:59 -> 21:00 transition. The
        # subscription snapshots give no evidence of actual auction latency.
        for r in options:
            if r["source"] == "XZ":
                replay(r)
        until(lambda: sum(d.state == "live" for d in refs) == 33, api)
        old = g.get_depth("CZCE.OI709C8200")
        assert old.seq == 0 and old.state == "subscribed"
        for r in options:
            if r["source"] != "XZ":
                replay(r)
        assert g.sub_market_data(symbols, timeout=3) == refs
        until(lambda: all(d.datetime.startswith("2026-12-25 21:") for d in refs
                          if d.exchange_id in ("SHFE", "INE")), api)
        assert all(d.session_day == "20261228" and d.event_date == "20261225" for d in refs)
        assert sum(d.update_time == "20:59:00" for d in refs) == 13
        assert all(d.seq == 1 for d in refs if d.exchange_id in ("CZCE", "DCE"))
        assert old.source in ("HY", "ZXJT") and old.update_millisec == 0
        iron = g.get_depth("DCE.i2702-C-920")
        assert iron.source == "XZ" and iron.trading_day == "" and iron.session_day_inferred
        assert iron.datetime == "2026-12-25 20:59:00.008000" and iron.ask_volume1 == 18
        copper = g.get_depth("INE.bc2703C73000")
        assert copper.datetime == "2026-12-25 21:00:00.500000" and copper.seq == 2
        assert copper.volume == 0 and copper.bid_volume1 == 1
        until(lambda: all(s.read_frames(limit=128).latest == 34 for s in feeds))
        captured = [f for s in feeds for f in s.read_frames(limit=128).rows]
        matching = [f for f in captured if f.update_time == "20:59:00"]
        assert len(matching) == 59
        assert all(f.session_day == "20261228" and f.event_date == "20261225"
                   and f.volume == f.amount == 0 and f.last_price == f.pre_settlement for f in matching)
        assert sum(f.bid_volume1 == f.ask_volume1 == 0 for f in matching) == 14
        assert [f.update_time for f in captured if not f.session_day] == ["19:11:04"]


def test_czce_live_same_second_replay(connect, night_replay):
    rows, feeds, replay = night_replay
    sym = "CZCE.MA705"
    by_source = [[r for r in rows if r["symbol"] == sym and r["source"] == s.name] for s in feeds]
    assert all(len(series) == 5 for series in by_source)
    with connect(TqSim()) as api:
        g = TqMdGroup(feeds, name="same-second", match_window_ms=300).attach(api)
        depth = g.sub_market_data(sym, wait_for="ack", timeout=3)
        until(lambda: len(g.native_status["symbols"][sym]["acknowledged_sources"]) == 3)
        for index, (volume, bid_size) in enumerate([(75770, 51), (75770, 55), (75770, 63),
                                                   (75771, 77), (75776, 72)]):
            # Reproduce each source's order. HY leads the two 22:01:18 books.
            replay(by_source[0][index])
            until(lambda: depth.seq == index + 1, api)
            for other in by_source[1:]:
                replay(other[index])
            if index == 0:
                until(lambda: not depth.degraded, api)
            assert depth.czce_zero_ms and depth.update_millisec == 0
            assert (depth.volume, depth.bid_volume1) == (volume, bid_size)
        until(lambda: g.get_latency_stats(sym)["closed"] == 4)
        assert [r.status for r in g.read_slices(sym).rows] == [
            "ineligible", "conflict", "matched", "matched"]
        assert depth.seq == 5


def test_night_auction_does_not_reset_progress_at_2100(connect, night_replay):
    rows, feeds, replay = night_replay
    sym = "CZCE.MA705"
    # Synthetic boundaries around the opening volumes observed in MA705 history.
    frame = next(r for r in rows if r["symbol"] == sym)
    with connect(TqSim()) as api:
        g = TqMdGroup(feeds, name="opening-progress").attach(api)
        d = g.sub_market_data(sym, wait_for="ack", timeout=3)
        until(lambda: len(g.native_status["symbols"][sym]["acknowledged_sources"]) == 3)
        replay(dict(frame, update_time="20:58:59", volume=0, amount=0))
        until(lambda: g.native_status["symbols"][sym]["last_issue"] == "unresolved_session", api)
        assert d.seq == 0
        replay(dict(frame, update_time="20:59:00", volume=208, amount=6198400, last_price=2980))
        until(lambda: d.seq == 1, api)
        assert d.session_day == "20261228" and d.volume == 208
        replay(dict(frame, update_time="21:00:00", volume=207, amount=6198400))
        until(lambda: g.native_status["symbols"][sym]["last_issue"] == "counter_regression", api)
        assert d.seq == 1 and d.volume == 208
        replay(dict(frame, update_time="21:00:00", volume=659, amount=19618430, last_price=2977))
        until(lambda: d.seq == 2, api)
        assert d.volume == 659 and d.session_day == "20261228"


def test_wait_for_ack_shared_wire_and_resubscription(connect, wire):
    with connect(TqSim()) as api:
        a, b = source(wire, 1).attach(api), source(wire, 2)
        with pytest.raises(ValueError, match="wait_for"):
            a.sub_market_data(QUIET, wait_for="login")
        raw = a.sub_market_data(QUIET, wait_for="ack", timeout=2)
        assert raw.state == "subscribed" and raw.seq == 0 and math.isnan(raw.last_price)
        assert raw.source == raw.session_day == raw.event_date == raw.profile == ""
        assert raw.time_resolution == raw.amount_mode == raw.date_rule == raw.calendar_version == ""
        assert raw.source_epoch == raw.source_seq == raw.callback_ns == raw.ready_ns == raw.accepted_ns == 0
        assert not any((raw.session_day_inferred, raw.czce_zero_ms, raw.provisional, raw.degraded))
        # Join an existing wire in both directions without a new frame or a second CTP request.
        g = TqMdGroup([a, b], name="shared-ack").attach(api)
        refs = g.sub_market_data([QUIET, QUIET], wait_for="ack", timeout=2)
        depth = refs[0]
        assert refs[1] is depth and depth.state == "subscribed" and depth.seq == 0
        until(lambda: g.native_status["symbols"][QUIET]["acknowledged_sources"] == ["S1", "S2"])
        peer = b.sub_market_data(QUIET, wait_for="ack", timeout=2)
        assert peer.state == "subscribed" and wire.source_count(1, 1) == wire.source_count(2, 1) == 1
        assert g.get_latency_stats(QUIET)["opened"] == 0
        with pytest.raises(TqTimeoutError, match="first frame"):
            g.sub_market_data(QUIET, timeout=.05)
        assert g.native_status["subscriptions"] == 1
        for i in (1, 2):
            tick(wire, i, 100, 130, symbol=QUIET)
        assert g.sub_market_data(QUIET, wait_for="first_frame", timeout=2) is depth
        until(lambda: raw.seq == peer.seq == depth.seq == 1, api)
        revision = raw.revision
        a.unsub_market_data(QUIET)
        again = a.sub_market_data(QUIET, wait_for="ack", timeout=2)
        assert again is raw and raw.revision > revision and raw.state == "subscribed"
        assert raw.seq == raw.source_seq == 0 and math.isnan(raw.last_price)
        assert wire.source_count(1, 1) == 1 and depth.state == "live"


def test_ack_requires_each_contract_and_handles_degraded_group(connect, wire):
    with connect(TqSim()) as api:
        a, b = source(wire, 1), source(wire, 3).attach(api)
        # Source 3 has logged in, but withholds the ACK for IF2703.
        live = b.sub_market_data(SYMBOL, timeout=3)
        with pytest.raises(TqTimeoutError, match="subscription ack"):
            b.sub_market_data([SYMBOL, OTHER, QUIET], wait_for="ack", timeout=.2)
        assert b.native_status["subscriptions"] == 1 and live.state == "live"
        wire.acknowledge_if2703()
        until(lambda: b.native_status["unsub_acks"] == 2)
        g = TqMdGroup([a, b], name="one-ack").attach(api)
        depth = g.sub_market_data(QUIET, wait_for="ack", timeout=2)
        assert depth.state == "subscribed" and depth.seq == 0
        assert g.native_status["symbols"][QUIET]["acknowledged_sources"] == ["S1"]
        until(lambda: wire.source_count(3, 1) == 4)
        wire.acknowledge_if2703()
        until(lambda: g.native_status["symbols"][QUIET]["acknowledged_sources"] == ["S1", "S3"])
        with pytest.raises(Ctp2Error, match="42"):
            g.sub_market_data([QUIET, "DCE.SP m2701&m2705"], wait_for="ack", timeout=2)
        assert g.native_status["subscriptions"] == 1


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
        until(lambda: b.get_account().frozen_margin == 30, api)
        tick(wire, 1, 0, 124, ask=90)
        until(lambda: b.get_account().frozen_margin == 30 and depth.ask_price1 == 90, api)
        assert order.status == "ALIVE" and quote.ask_price1 == 101
        assert not api.get_order(account=a) and not api.get_trade(account=b)
        api.cancel_order(order, account=b)
        # A depth update can leave the upstream peek outstanding. TqSim
        # processes cancels asynchronously and flushes on its next market event.
        api.wait_update(deadline=time.time() + .05)
        stamp = "2026-12-11 10:00:04.000000"
        connect.send_quote(stamp)
        until(lambda: order.status == "FINISHED" and quote.datetime == stamp, api)
        assert order.volume_left == 1 and b.get_account().frozen_margin == 0
        assert quote.ask_price1 == 101 and depth.ask_price1 == 90 and not api.get_trade(account=b)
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


def test_setup_failure_does_not_register_phantom_depth(connect, wire):
    with connect(TqSim()) as api:
        md = TqCtpMd("offline", "example", "9999", "tcp://source1:1", name="bad-calendar",
                     md_library_path=wire._name,
                     night_sessions={"20261210": "20261214", "20261211": "20261214"}).attach(api)
        old = md.sub_market_data(CZCE, timeout=3)
        with pytest.raises(ValueError, match="ambiguous night calendar"):
            md.sub_market_data([CZCE, SYMBOL, OTHER], timeout=3)
        assert md.get_depth(CZCE) is old and old.state == "live"
        assert md.native_status["subscriptions"] == 1
        for symbol in (SYMBOL, OTHER):
            with pytest.raises(KeyError):
                md.get_depth(symbol)


def test_first_frame_timeout_retains_terminal_reference_for_retry(connect, wire):
    with connect(TqSim()) as api:
        md = source(wire, 1).attach(api)
        with pytest.raises(TqTimeoutError, match="first frame"):
            md.sub_market_data(QUIET, timeout=.3)
        old = md.get_depth(QUIET)
        until(lambda: old.state == "unsubscribed", api)
        until(lambda: md.native_status["unsub_acks"] == 1)
        assert md.native_status["subscriptions"] == 0
        api._loop.call_later(.1, lambda: tick(wire, 1, 100, 130, symbol=QUIET))
        assert md.sub_market_data(QUIET, timeout=3) is old
        assert old.state == "live" and old.volume == 130


def _subscribe_quiet(api, group, wire):
    # Wait for the wire to exist before sending the first snapshot.
    def first():
        if not all(wire.source_count(i, 1) for i in group_ids):
            api._loop.call_later(.01, first)
            return
        for i in group_ids:
            if i != 3:  # S3 is controlled by acknowledge_if2703().
                tick(wire, i, 100, 130, symbol=QUIET)
    group_ids = [int(src.name[1:]) for src in group.sources]
    api._loop.call_soon(first)
    return group.sub_market_data(QUIET, timeout=3)


def test_all_sources_recover_only_on_matching_or_newer_depth(connect, wire):
    with connect(TqSim()) as api:
        a, b = source(wire, 1), source(wire, 2)
        g = TqMdGroup([a, b], name="recovery").attach(api)
        depth = _subscribe_quiet(api, g, wire)
        until(lambda: not depth.degraded, api)
        original = depth.seq, depth.source, depth.callback_ns, depth.accepted_ns
        for i in (1, 2):
            wire.source_disconnect(i)
        until(lambda: depth.state == "disconnected", api)
        until(lambda: all(s.native_status["sub_acks"] == 2 for s in (a, b)), api)
        # A stale frame and a same-key conflict cannot prove recovery.
        tick(wire, 1, 90, 129, symbol=QUIET)
        tick(wire, 2, 100, 130, symbol=QUIET, ask=106)
        until(lambda: g.get_latency_stats(QUIET)["sources"]["S2"]["diagnostics"].get("conflict"), api)
        state = g.native_status["symbols"][QUIET]
        assert state["state"] == "disconnected" and state["degraded"]
        tick(wire, 1, 100, 130, symbol=QUIET)
        until(lambda: depth.state == "live", api)
        assert depth.degraded
        tick(wire, 2, 100, 130, symbol=QUIET)
        until(lambda: not depth.degraded, api)
        assert not depth.last_error
        assert (depth.seq, depth.source, depth.callback_ns, depth.accepted_ns) == original
        assert g.sub_market_data(QUIET, timeout=.3) is depth
        tick(wire, 2, 200, 131, symbol=QUIET)
        until(lambda: depth.seq == original[0] + 1, api)
        assert depth.volume == 131 and depth.source == "S2"


def test_recovery_preserves_undrained_winning_depth(connect, wire):
    with connect(TqSim()) as api:
        a, b = source(wire, 1), source(wire, 2)
        group = TqMdGroup([a, b], name="paused").attach(api)
        depth = _subscribe_quiet(api, group, wire)
        until(lambda: not depth.degraded, api)

        def status():
            return group.native_status["symbols"][QUIET]

        # Do not pump Python between the winning frame and the two recoveries.
        tick(wire, 1, 200, 131, symbol=QUIET)
        until(lambda: status()["seq"] == 2)
        for i in (1, 2):
            wire.source_disconnect(i)
        until(lambda: status()["state"] == "disconnected")
        until(lambda: all(s.native_status["sub_acks"] == 2 for s in (a, b)))
        for i in (2, 1):
            tick(wire, i, 200, 131, symbol=QUIET)
        until(lambda: not status()["degraded"])
        assert depth.seq == 1
        until(lambda: depth.seq == 2, api)
        assert depth.state == "live" and not depth.degraded
        assert depth.source == "S1" and depth.source_epoch == 1 and depth.volume == 131


def test_group_error_survives_prices_and_partial_recovery(connect, wire):
    with connect(TqSim()) as api:
        a, b, denied = [source(wire, i) for i in (1, 2, 4)]
        g = TqMdGroup([a, b, denied], name="health").attach(api)
        d = g.sub_market_data(SYMBOL, timeout=3)
        until(lambda: "ErrorID=3" in d.last_error, api)
        tick(wire, 1, 100, 124)
        until(lambda: d.volume == 124, api)
        assert d.degraded and "ErrorID=3" in d.last_error
        wire.source_disconnect(2)
        until(lambda: "disconnected" in d.last_error, api)
        assert "ErrorID=3" in d.last_error
        until(lambda: b.native_status["sub_acks"] == 2, api)
        tick(wire, 2, 100, 124)
        until(lambda: "disconnected" not in d.last_error, api)
        assert d.degraded and "ErrorID=3" in d.last_error and d.seq == 2


def test_multiple_pre_ack_frames_never_rank(connect, wire):
    with connect(TqSim()) as api:
        a, b = source(wire, 1), source(wire, 3, capture_capacity=8)
        g = TqMdGroup([a, b], name="early", match_window_ms=250).attach(api)
        depth = _subscribe_quiet(api, g, wire)
        for ms, volume in [(100, 130), (200, 131)]:
            tick(wire, 3, ms, volume, symbol=QUIET)
        assert not b.read_frames().rows and b.native_status["sub_acks"] == 0
        wire.acknowledge_if2703()
        until(lambda: depth.volume == 131, api)
        assert depth.source == "S3" and not depth.degraded
        assert depth.callback_ns == b.read_frames().rows[-1].callback_ns
        tick(wire, 1, 200, 131, symbol=QUIET)
        for i in (1, 3):
            tick(wire, i, 300, 132, symbol=QUIET)
        until(lambda: g.get_latency_stats(QUIET)["closed"] == 3)
        assert [s.status for s in g.read_slices(QUIET).rows] == ["ineligible", "ineligible", "matched"]
        assert g.get_latency_stats(QUIET)["matched"] == 1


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


def test_segmented_sub_and_unsub_wait_for_each_instrument(connect, wire):
    with connect(TqSim()) as api:
        md = source(wire, 3).attach(api)
        # The second ID has a depth callback before its ACK, after bIsLast.
        refs = md.sub_market_data([OTHER, SYMBOL], timeout=3)
        assert [d.last_price for d in refs] == [104, 102]
        assert md.native_status["sub_acks"] == 2
        md.unsub_market_data([OTHER, SYMBOL])
        until(lambda: md.native_status["unsub_acks"] == 2)
        assert md.native_status["partial_last"] == 2
        assert md.sub_market_data(SYMBOL, timeout=3).last_price == 102
        assert md.native_status["epoch"] == wire.source_count(3, 0) == 1
        assert wire.source_count(3, 4) == 2


def test_night_calendar_boundaries_and_cache(tmp_path):
    path = tmp_path / "holidays.json"
    path.write_text('["2026-01-01", "2026-12-28", "2027-01-01"]')
    today = date(2026, 12, 24)
    with patch.object(md_impl, "urlopen", wraps=md_impl.urlopen) as read:
        sessions = md_impl._night_calendar(path.as_uri(), today)
        assert md_impl._night_calendar(path.as_uri(), today) == sessions
        assert read.call_count == 1
        tomorrow = md_impl._night_calendar(path.as_uri(), date(2026, 12, 25))
        assert read.call_count == 2
    assert min(sessions) == "20261210" and min(tomorrow) == "20261211"
    assert sessions["20261211"] == "20261214"
    assert sessions["20261230"] == "20261231"
    assert sessions["20270104"] == "20270105"
    # Weekend, Friday before a Monday holiday, holiday, year end and coverage limit.
    for day in ("20261212", "20261225", "20261228", "20261231", "20270101", "20271231"):
        assert day not in sessions
    assert max(sessions.values()) == "20271231"


def test_bad_holiday_calendar_is_not_cached(tmp_path):
    path = tmp_path / "holidays.json"
    today = date(2026, 12, 11)
    for payload in (None, "invalid JSON", "[]", "{}", "[null]", '["2026-02-30"]'):
        if payload is not None:
            path.write_text(payload)
        with pytest.raises(Ctp2Error, match="TQ_CHINESE_HOLIDAY_URL"):
            md_impl._night_calendar(path.as_uri(), today)
    path.write_text('["2026-01-01"]')
    assert md_impl._night_calendar(path.as_uri(), today)["20261211"] == "20261214"


@pytest.mark.parametrize("automatic", [False, True])
def test_blank_dce_night_keeps_raw_day_and_matches_peer(connect, wire, monkeypatch, tmp_path, automatic):
    symbol = "DCE.eg2705"
    path = tmp_path / "holidays.json"
    if automatic:
        path.write_text('["2026-01-01"]')
    monkeypatch.setenv("TQ_CHINESE_HOLIDAY_URL", path.as_uri())
    monkeypatch.setitem(sys.modules, "tqsdk.calendar", None)
    sessions = None if automatic else {"20261210": "20261211"}
    feeds = [TqCtpMd("offline", "example", "9999", f"tcp://source{i}:1", name=f"S{i}",
                     md_library_path=wire._name, night_sessions=sessions,
                     capture_capacity=8) for i in (1, 2)]
    with connect(TqSim()) as api:
        group = TqMdGroup(feeds, name="night", match_window_ms=200).attach(api)
        with patch.object(md_impl, "datetime", wraps=datetime) as clock:
            clock.now.return_value = datetime(2026, 12, 11, tzinfo=md_impl._CST)
            depth = group.sub_market_data(symbol, timeout=3)
        until(lambda: not depth.degraded, api)
        raw = feeds[1].read_frames().rows[0]
        assert raw.trading_day == "" and raw.session_day_inferred
        assert raw.action_day == raw.session_day == depth.session_day == "20261211"
        assert raw.event_date == "20261210" and raw.datetime == "2026-12-10 22:59:59.880000"
        tick(wire, 2, 30, 124, symbol=symbol, stamp="23:00:00", day="")
        until(lambda: depth.volume == 124, api)
        assert depth.source == "S2" and depth.trading_day == "" and depth.session_day_inferred
        assert depth.datetime == "2026-12-10 23:00:00.030000"
        tick(wire, 1, 30, 124, symbol=symbol, stamp="23:00:00")
        until(lambda: group.get_latency_stats(symbol)["matched"] == 1)
        assert group.read_slices(symbol).rows[-1].missing_sources == []
        assert depth.seq == 2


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
