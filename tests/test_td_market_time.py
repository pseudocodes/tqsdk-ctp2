"""Real native MD and TD workers, offline C++ APIs and a real TqApi diff loop."""
import ctypes
import json
import math
import os
import sys
import time
from contextlib import closing
from pathlib import Path
from types import SimpleNamespace

import pytest

from tqsdk import TqApi, TqTimeoutError
from tqsdk_ctp2 import Ctp2Error, Depth, TqCtp2
from tqsdk_ctp2.market import MarketBridge

from test_bootstrap import offline_account_api
from vendor_fixture import build, build_md

SYMBOL = "DCE.m2705"
OTHER = "DCE.a2705"


def until(api, condition, timeout=5):
    deadline = time.time() + timeout
    while not condition():
        assert time.time() < deadline and api.wait_update(deadline=deadline)


@pytest.mark.skipif(sys.platform == "win32", reason="the C++ mock uses the Unix toolchain")
def test_flow_directories_at_vendor_boundary(tmp_path):
    td = ctypes.CDLL(str(build(tmp_path, forbid_trade_requests=True)))
    md = build_md(tmp_path)
    td.td_flow_path.restype = md.md_flow_path.restype = ctypes.c_char_p
    args = ("offline", "example", "9999", "tcp://offline:1", "app", "code")
    common = dict(library_path=td._name, user_product_info="0123456789", timeout=5)
    market = dict(md_front_url="tcp://md:1,tcp://backup:2", md_library_path=md._name)
    root = tmp_path.resolve() / "账户 flows" / "session"

    def paths(session, epoch):
        deadline = time.monotonic() + 5
        while session.md_progress()[:2] != (True, epoch):
            assert time.monotonic() < deadline, session.drain_md()
            time.sleep(0.01)
        raw = [os.fsdecode(td.td_flow_path()), os.fsdecode(md.md_flow_path())]
        assert all(p.endswith(os.sep) and Path(p).is_dir() for p in raw)
        return tuple(map(Path, raw))

    blocked = tmp_path / "blocked"
    blocked.touch()
    with closing(TqCtp2(*args, **common, flow_path=blocked)._open()) as session:
        event = json.loads(session.recv())
        assert event["kind"] == "error" and "td flow directory" in event["reason"]

    with closing(TqCtp2(*args, **common, flow_path=root)._open()) as session:
        while (event := json.loads(session.recv()))["kind"] != "snapshot":
            assert event["kind"] != "error", event
        assert os.fsdecode(td.td_flow_path()) == str(root / "td") + os.sep
        assert not (root / "md").exists()
    marker = root / "td" / "keep.con"
    marker.write_bytes(b"td")

    with closing(TqCtp2(*args, **common, **market, flow_path=root)._open()) as session:
        assert paths(session, 1) == (root / "td", root / "md")
        (root / "md" / "keep.con").write_bytes(b"md")
        md.md_disconnect()
        assert paths(session, 2) == (root / "td", root / "md")
    assert marker.read_bytes() == b"td"
    assert (root / "md" / "keep.con").read_bytes() == b"md"

    with closing(TqCtp2(*args, **common, **market)._open()) as session:
        td_tmp, md_tmp = paths(session, 1)
        assert td_tmp != md_tmp
        md.md_disconnect()
        td_again, md_again = paths(session, 2)
        assert td_again == td_tmp and md_again != md_tmp and not md_tmp.exists()
    assert not td_tmp.exists() and not md_again.exists()


def test_quote_precision_and_no_python_price_selection():
    forwarder = MarketBridge(None, timed=True)
    stamp = "2026-12-11 10:00:02.100001"
    newer = forwarder._quote(SYMBOL, {"datetime": stamp, "last_price": 103})
    older = forwarder._quote(SYMBOL, {"datetime": "2026-12-11T02:00:02.100+00:00",
                                     "last_price": 99})
    assert newer == {"timestamp_us": 1_796_954_402_100_001, "last_price": 103}
    assert older == {"timestamp_us": newer["timestamp_us"] - 1, "last_price": 99}
    assert forwarder._quote(SYMBOL, {"volume_multiple": 10}) == {"volume_multiple": 10}


def test_timed_settlement_metadata_preserves_time_without_consuming_it():
    bridge = MarketBridge(None, timed=True)
    assert bridge._quote(SYMBOL, {"datetime": "", "pre_settlement": 95}) == {"pre_settlement": 95}
    assert bridge._quote(SYMBOL, {"datetime": "bad", "pre_settlement": 91}) == {}
    assert bridge._quote(SYMBOL, {"datetime": "2026-12-11 10:00:02.100001"}) == {}
    assert bridge._quote(SYMBOL, {"pre_settlement": 95}) == {
        "pre_settlement": 95, "timestamp_us": 1_796_954_402_100_001}
    assert bridge._quote(SYMBOL, {"last_price": 103}) == {
        "last_price": 103, "timestamp_us": 1_796_954_402_100_001}


def test_quote_fragments_and_reconnect():
    frames = []
    session = SimpleNamespace(feed_market=lambda packet: frames.append(json.loads(packet)[SYMBOL]))
    bridge = MarketBridge(session, timed=True)
    bridge.watch({SYMBOL}, {SYMBOL: {"ins_class": "FUTURE", "volume_multiple": 10}}, "20261211")
    bridge.submit([{"quotes": {SYMBOL: fields}} for fields in (
        {"datetime": "2026-12-11 10:00:02.100001"},
        {"last_price": 103},
        {"datetime": "2026-12-11 10:00:01.950000", "last_price": 99},
    )])
    assert frames[1:] == [{"timestamp_us": 1_796_954_402_100_001, "last_price": 103},
                          {"timestamp_us": 1_796_954_401_950_000, "last_price": 99}]
    bridge.submit([{"quotes": {SYMBOL: {"datetime": "2026-12-11 10:00:04.000000"}}},
                   {"notify": {"id": {"conn_id": "md", "code": 2019112902}}},
                   {"quotes": {SYMBOL: {"last_price": 105}}}])
    assert frames[-2:] == [{"reset": True}, {"last_price": 105}]


@pytest.mark.parametrize("offline_account_api", ["md"], indirect=True)
def test_native_subscribe_and_valuation(offline_account_api):
    api, acct, feed = offline_account_api
    quote, pos, funds = api.get_quote(SYMBOL), api.get_position(SYMBOL), api.get_account()
    until(api, lambda: pos.last_price == 100)
    refs = api.sub_market_data([SYMBOL, OTHER, SYMBOL], account=acct, timeout=4)
    d, b, again = refs
    assert d is again and isinstance(d, Depth) and d is not quote
    assert acct.native_status["md"]["login_response"] == [0, True]
    assert d is api._data["ctp2_depth"][acct._account_key][SYMBOL]
    assert d.trading_day == "20261211" and d.datetime == "2026-12-11 10:00:02.100000"
    assert d.price_tick == 1 and d.volume_multiple == 10 and d.instrument_id == "m2705"
    assert (d.last_price, d.bid_price5, d.bid_volume5, d.amount) == (102, 97, 10, 321.5)
    assert math.isnan(d.ask_price2) and d.ask_volume2 == 0 and b.last_price == 104
    assert feed.md.md_count(1) == 2 and feed.md.md_count(4) == 1
    assert api.sub_market_data(SYMBOL) is d and feed.md.md_count(1) == 2
    for invalid in ([], "", "KQ.m@SHFE.cu", "DCE.m2705\0", "DCE.m2705,DCE.a2705"):
        with pytest.raises(ValueError):
            api.sub_market_data(invalid)
    with pytest.raises(ValueError):
        api.sub_market_data(OTHER, timeout=math.nan)
    until(api, lambda: pos.last_price == 102)
    assert quote.last_price == 100 and funds.balance == 161
    feed.tick(99, "10:00:01.950000")
    until(api, lambda: quote.last_price == 99)
    assert d.last_price == pos.last_price == 102
    feed.tick(103, "10:00:02.100001")
    until(api, lambda: pos.last_price == 103)
    updates = api.register_update_notify(d)
    feed.md.md_tick(b"m2705", b"10:00:02", 100, 96, b"20261211")
    until(api, lambda: d.last_price == 96)
    assert not updates.empty() and api.is_changing(d, "last_price")
    assert not api.is_changing(quote, "last_price")
    seq = d.seq
    feed.md.md_tick(b"m2705", b"10:00:02", 100, 96, b"20261211")
    until(api, lambda: d.seq > seq)
    assert api.is_changing(d, "seq") and not api.is_changing(d, "last_price")
    assert quote.last_price == 103 and funds.balance == 191
    assert acct.native_status["query_generation"] == 1
    api.unsub_market_data(SYMBOL)
    api.unsub_market_data(SYMBOL)
    until(api, lambda: d.state == "unsubscribed")
    assert d.last_price == 96 and feed.md.md_count(2) == 1
    feed.md.md_tick(b"a2705", b"10:00:03", 0, 108, b"20261211")
    until(api, lambda: b.last_price == 108)
    assert d.last_price == 96 and quote.last_price == 103
    revision = d.revision
    assert api.sub_market_data(SYMBOL, timeout=3) is d and d.revision > revision
    assert api.get_margin_rates(SYMBOL) == [0.10125, 0.15678]


@pytest.mark.parametrize("offline_account_api", ["md"], indirect=True)
def test_account_ack_before_first_tick_and_retry(offline_account_api):
    api, acct, feed = offline_account_api
    sym = "CFFEX.IF2703"
    with pytest.raises(ValueError, match="wait_for"):
        api.sub_market_data(sym, wait_for="invalid")
    d = api.sub_market_data(sym, wait_for="ack", account=acct, timeout=3)
    assert d.state == "subscribed" and d.seq == 0 and math.isnan(d.last_price)
    assert d.source == d.session_day == d.event_date == "" and not d.degraded
    with pytest.raises(TqTimeoutError, match="first frame"):
        api.sub_market_data(sym, timeout=.05)
    assert acct._md_requested == {sym}
    feed.md.md_tick(b"IF2703", b"10:00:03", 500, 105, b"20261211")
    assert api.sub_market_data(sym, timeout=2) is d
    assert d.state == "live" and d.last_price == 105
    api.unsub_market_data(sym)
    until(api, lambda: d.state == "unsubscribed")
    assert api.sub_market_data(sym, wait_for="ack", timeout=2) is d
    assert d.state == "subscribed" and d.seq == 0 and math.isnan(d.last_price)
    with pytest.raises(Ctp2Error, match="42"):
        api.sub_market_data("DCE.SP m2701&m2705", wait_for="ack", timeout=2)


@pytest.mark.parametrize("offline_account_api", ["md"], indirect=True)
def test_partial_failure_timeout_and_retry(offline_account_api):
    api, acct, feed = offline_account_api
    first = api.sub_market_data(SYMBOL)
    with pytest.raises(Ctp2Error, match="42"):
        api.sub_market_data([SYMBOL, OTHER, "DCE.SP m2701&m2705"], timeout=3)
    assert acct._md_requested == {SYMBOL}
    until(api, lambda: feed.md.md_count(2) >= 1)
    with pytest.raises(TqTimeoutError):
        api.sub_market_data([SYMBOL, "CFFEX.IF2703"], timeout=0.3)
    assert acct._md_requested == {SYMBOL}
    assert api.sub_market_data(SYMBOL) is first
    other = api.sub_market_data(OTHER, timeout=3)
    assert other.last_price == 104
    spread = api.sub_market_data("SHFE.au2610-au2704", timeout=3)
    assert spread.instrument_id == "SP au2610&au2704"
    assert math.isnan(spread.last_price) and spread.ask_price1 == 103
    assert not any(OTHER in request for request in feed)
    api.unsub_market_data([SYMBOL, OTHER, "SHFE.au2610-au2704"])
    until(api, lambda: all(d.state == "unsubscribed" for d in (first, other, spread)))


@pytest.mark.parametrize("offline_account_api", ["md"], indirect=True)
def test_reconnect_and_source_reset(offline_account_api):
    api, acct, feed = offline_account_api
    d, b = api.sub_market_data([SYMBOL, OTHER])
    pos = api.get_position(SYMBOL)
    until(api, lambda: pos.last_price == 102)
    epoch = d.epoch
    api.unsub_market_data(OTHER)
    until(api, lambda: b.state == "unsubscribed")
    feed.md.md_disconnect()
    until(api, lambda: d.state == "disconnected")
    until(api, lambda: SYMBOL in acct.native_status["missing_quotes"])
    assert pos.last_price == 102
    until(api, lambda: d.epoch > epoch and d.state == "live")
    assert feed.md.md_count(0) == 2 and feed.md.md_count(1) == 3
    assert b.state == "unsubscribed"
    # The restored subscription repeats a stale price. Only a newer tick may recover TD.
    feed.tick(101, "10:00:03.000000")
    until(api, lambda: pos.last_price == 101)
    api.unsub_market_data(SYMBOL)
    until(api, lambda: d.state == "unsubscribed")
    assert acct.native_status["valuation_ready"] and pos.last_price == 101


@pytest.mark.parametrize("offline_account_api", ["md-deny", "md-missing", "md-bad-flow"], indirect=True)
def test_md_failure_keeps_td_usable(offline_account_api):
    api, acct, _ = offline_account_api
    with pytest.raises(Ctp2Error, match="ErrorID=3|library not found|md flow directory"):
        api.sub_market_data(SYMBOL, timeout=3)
    assert acct.native_status["ready"]
    assert api.get_margin_rates(SYMBOL) == [0.10125, 0.15678]


@pytest.mark.parametrize("offline_account_api", ["md"], indirect=True)
def test_native_burst_with_paused_strategy(offline_account_api):
    api, acct, feed = offline_account_api
    d = api.sub_market_data(SYMBOL)
    pos, funds = api.get_position(SYMBOL), api.get_account()
    until(api, lambda: pos.last_price == 102)
    count = acct._session.md_progress()[2]
    for i in range(800):
        feed.md.md_tick(b"m2705", b"10:00:03", i, 110 + i % 2, b"20261211")
    # Last display arrival is older. The best price must already be on the TD path.
    feed.md.md_tick(b"m2705", b"10:00:01", 0, 94, b"20261211")
    # Observe the native counter without driving asyncio or consuming any events.
    end = time.monotonic() + 3
    while acct._session.md_progress()[2] == count and time.monotonic() < end:
        time.sleep(0.01)
    assert acct._session.md_progress()[2] > count
    assert d.last_price == pos.last_price == 102
    until(api, lambda: d.last_price == 94 and pos.last_price == 111)
    assert funds.balance == 431 and acct.native_status["md"]["coalesced"] > 0
    assert d.seq == 802
    feed.md.md_tick(b"m2705", b"10:00:04", 0, 112, b"20261214")
    until(api, lambda: d.last_price == 112)
    feed.tick(105, "10:00:03.900000")
    until(api, lambda: pos.last_price == 105)
    assert api.get_quote(SYMBOL).last_price == 105 and d.last_price == 112


@pytest.mark.parametrize("offline_account_api", ["md-first", "md-last"], indirect=True)
def test_depth_price_is_local_in_both_account_orders(offline_account_api):
    api, acct, feed = offline_account_api
    peer = feed.peer
    first = api.get_position(SYMBOL, account=acct)
    second = api.get_position(SYMBOL, account=peer)
    until(api, lambda: first.last_price == second.last_price == 100)
    with pytest.raises(ValueError):
        api.sub_market_data(SYMBOL)
    with pytest.raises(TypeError):
        api.sub_market_data(SYMBOL, account=peer)
    with pytest.raises(TypeError):
        api.unsub_market_data(SYMBOL, account=peer)
    depth = api.sub_market_data(SYMBOL, account=acct, timeout=4)
    until(api, lambda: first.last_price == 102)
    assert second.last_price == 100 and depth.last_price == 102
    feed.tick(101, "10:00:01.000000")
    until(api, lambda: second.last_price == 101)
    assert first.last_price == 102 and api.get_quote(SYMBOL).last_price == 101
    assert api.get_account(account=acct).balance == 161
    assert api.get_account(account=peer).balance == 131
    api.unsub_market_data(SYMBOL, account=acct)
    until(api, lambda: depth.state == "unsubscribed")


def test_configuration_and_method_boundaries():
    args = ("offline", "example", "9999", "tcp://offline:1", "app", "code")
    td = TqCtp2(*args)
    fronts = ["tcp://md:1", "tcp://md:1", "tcp://backup:2"]
    both = TqCtp2(*args, md_front_url=fronts, timeout=10)
    fronts.clear()
    assert both.md_front_url == "tcp://md:1,tcp://backup:2"
    assert td._account_key == both._account_key
    assert td.config["timeout"] == 45 and both.config["timeout"] == 10
    assert "password" not in both.config and "auth_code" not in both.config
    with pytest.raises(TypeError):
        both.config["timeout"] = 5
    with pytest.raises(TypeError, match="md_front_urll"):
        TqCtp2(*args, md_front_urll="tcp://bad:1")
    with pytest.raises(ValueError):
        TqCtp2(*args, md_library_path="/unused")
    with pytest.raises((TypeError, ValueError)):
        TqCtp2("u", "p", "9999", None, "app", "code", md_front_url="tcp://md:1")
    assert not hasattr(TqApi, "sub_market_data")


@pytest.mark.parametrize("offline_account_api", ["md"], indirect=True)
def test_independent_feed_alongside_builtin_md_and_td_queries(offline_account_api):
    from tqsdk_ctp2 import TqCtpMd

    api, acct, feed = offline_account_api
    builtin = api.sub_market_data(SYMBOL, timeout=3)
    independent = TqCtpMd("offline", "example", "9999", "tcp://source1:1",
                          name="observer", md_library_path=feed.md._name,
                          user_product_info="0123456789", night_sessions={}).attach(api)
    raw = independent.sub_market_data(SYMBOL, timeout=3)
    assert raw is not builtin and raw.last_price == builtin.last_price == 102
    assert set(api._data["trade"]) == {acct._account_key}
    feed.md.md_tick(b"m2705", b"10:00:04", 0, 110, b"20261211")
    pos = api.get_position(SYMBOL)
    until(api, lambda: builtin.last_price == pos.last_price == 110)
    assert raw.last_price == 102
    assert api.get_margin_rates(SYMBOL) == [0.10125, 0.15678]
    independent.detach()
    until(api, lambda: raw.state == "unsubscribed")
    assert api.sub_market_data(SYMBOL) is builtin
