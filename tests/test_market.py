import json
import math
from types import SimpleNamespace

from tqsdk_ctp2 import TqCtp2
from tqsdk_ctp2.market import MarketBridge, _valid_time
from tqsdk_ctp2.snapshot import mark_diff

SYMBOL = "DCE.m2705"


class Native:
    def __init__(self):
        self.frames = []

    def feed_market(self, quotes):
        self.frames.append(json.loads(quotes))


def packet(**fields):
    return [{"quotes": {SYMBOL: fields}}]


def test_quote_filtering_and_reconnect():
    session = Native()
    bridge = MarketBridge(session)
    cached = dict(ins_class="FUTURE", volume_multiple=10, last_price=3123,
                  datetime="2026-12-11 09:30:00.000000")
    bridge.watch({SYMBOL}, {SYMBOL: cached}, "20261211")
    assert session.frames[0][SYMBOL]["last_price"] == 3123
    bridge.submit([{"quotes": {"DCE.a2705": {"last_price": 7}}}])
    bridge.submit(packet(last_price=float("nan")))
    bridge.submit(packet(last_price=float("inf")))
    bridge.submit(packet(last_price=111, datetime="2026-12-10 09:45:00"))
    bridge.submit([{"charts": {"K1": {}}}])
    assert len(session.frames) == 1
    bridge.submit(packet(last_price=3125, datetime="2026-12-11 09:30:01.000000"))
    assert session.frames[-1][SYMBOL] == dict(last_price=3125, ins_class="FUTURE", volume_multiple=10)
    bridge.submit([{"notify": {"a": {"code": 2019112911, "conn_id": "md"}}}])
    assert session.frames[-1][SYMBOL] == {"reset": True}
    bridge.submit(packet(last_price=3120, datetime="2026-12-11 09:31:00"))
    assert session.frames[-1][SYMBOL]["volume_multiple"] == 10


def test_calendar_gate_and_split_metadata():
    session = Native()
    bridge = MarketBridge(session)
    cached = dict(datetime="2026-12-11 15:00:00", last_price=50, pre_settlement=45, volume_multiple=5)
    assert _valid_time("2026-12-11 21:30:00", "20261214")
    assert _valid_time("2026-12-12 01:00:00", "20261214")
    assert not _valid_time("2026-12-11 15:59:59", "20261214")
    assert _valid_time("2026-12-11 16:00:00", "20261214")
    bridge.watch({SYMBOL}, {SYMBOL: cached}, "20261214")
    assert session.frames[0][SYMBOL] == {"volume_multiple": 5}
    bridge.submit(packet(last_price=52))
    bridge.submit(packet(datetime="2026-12-11 21:30:00"))
    assert len(session.frames) == 1
    bridge.submit(packet(ins_class="OPTION") + packet(last_price=61))
    assert session.frames[-1][SYMBOL] == dict(ins_class="OPTION", last_price=61, volume_multiple=5)
    bridge.submit(packet(last_price=62) + [{"quotes": {SYMBOL: None}}])
    assert session.frames[-1][SYMBOL] == {"reset": True}


def test_chart_contracts_union_resizes_cancel_and_spread_names():
    calls = []
    def subscribe(symbols):
        calls.append(symbols)
        return [{} for _ in symbols]
    adapter = SimpleNamespace(_api=SimpleNamespace(get_quote_list=subscribe), _quotes={SYMBOL: {}})
    for syms in ["DCE.m2705,DCE.a2705,DCE.a2705,DCE.SP m2701&m2705", "DCE.a2705", "", "CFFEX.IF2703"]:
        pack = dict(aid="set_chart", chart_id="k", duration=0, ins_list=syms)
        TqCtp2._ensure_quotes(adapter, MarketBridge.chart_symbols(pack))
        assert pack["ins_list"] == syms
    assert calls == [["DCE.SP m2701&m2705", "DCE.a2705"], ["CFFEX.IF2703"]]
    assert not MarketBridge.chart_symbols(dict(aid="set_chart_data", ins_list="DCE.m2705"))
    assert not MarketBridge.chart_symbols(dict(aid="set_chart", ins_list=None))


def test_mark_null_is_numeric_nan_not_a_deletion():
    result = mark_diff({"positions": {SYMBOL: {"open_price_long": None, "margin_long": 0}},
                        "accounts": {"CNY": {"risk_ratio": None}}})
    assert math.isnan(result["positions"][SYMBOL]["open_price_long"])
    assert result["positions"][SYMBOL]["margin_long"] == 0
    assert math.isnan(result["accounts"]["CNY"]["risk_ratio"])
