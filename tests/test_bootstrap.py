"""Actual TqApi constructor, PyO3 extension, Rust worker and compiled CTP ABI fixture."""
from collections import Counter
import json
from pathlib import Path
import pytest
import sys
import time
import types
from unittest.mock import patch

from tqsdk import TqApi, TqAuth, TqChan, TqMultiAccount, TqNotify
from tqsdk_ctp2 import Ctp2Error, TqCtp2, ctp_symbol
from tqsdk.data_extension import DataExtension
from tqsdk.objs import Account, Position
from vendor_fixture import build, build_md


class Feed(list):
    def tick(self, price, stamp):
        self.channel.send_nowait({"aid": "rtn_data", "data": [{"quotes": {
            "DCE.m2705": {"datetime": "2026-12-11 " + stamp, "last_price": price}
        }}]})


@pytest.fixture
def offline_account_api(tmp_path, monkeypatch, request):
    if sys.platform == "win32":
        pytest.skip("the C++ mock uses the Unix toolchain")
    assert not hasattr(TqApi, "get_margin_rates")
    query_only = getattr(request, "param", False)
    md = None
    options = {}
    if query_only in ("md", "md-deny", "md-missing", "md-first", "md-last", "md-bad-flow"):
        options["md_front_url"] = ("tcp://deny:1" if query_only == "md-deny"
                                   else "tcp://md:1, tcp://md:1, tcp://backup:2")
        if query_only != "md-missing":
            md = build_md(tmp_path)
        options["md_library_path"] = md._name if md else str(tmp_path / "missing.so")
        if query_only == "md-bad-flow":
            options["flow_path"] = tmp_path
            (tmp_path / "md").touch()  # A file cannot be used as the MD directory.
    if query_only:
        fronts = ["tcp://offline:1", "tcp://backup:2", "tcp://backup:3"]
        lib = build(tmp_path, forbid_trade_requests=True, expected_fronts=fronts)
        front_url = ", ".join(fronts + [fronts[0]]) if query_only == "csv" else fronts
        account = TqCtp2("offline", "example", "9999", front_url=front_url,
                         app_id="app", auth_code="code", library_path=str(lib),
                         user_product_info="0123456789extra", **options)
    else:
        lib = build(tmp_path)
        account = TqCtp2("offline", "example", "9999", "tcp://offline:1", "app", "code",
                         library_path=str(lib), user_product_info="0123456789extra")
    assert account.native_status["phase"]=="configured"
    assert account._account_auth=={"feature":None,"account_id":None,"auto_add":False}
    requests=Feed()
    requests.charts = []
    requests.md = md
    accounts = [account]
    if query_only in ("md-first", "md-last"):
        peer_dir = tmp_path / "peer"
        peer_dir.mkdir()
        peer_lib = build(peer_dir, forbid_trade_requests=True, expected_fronts=["tcp://second:1"])
        requests.peer = TqCtp2("offline", "example", "9999", "tcp://second:1", "app", "code",
                               library_path=str(peer_lib), user_product_info="0123456789")
        accounts.insert(1 if query_only == "md-first" else 0, requests.peer)

    instruments = {"DCE.m2705":"FUTURE", "DCE.a2705":"FUTURE", "CFFEX.IF2703":"FUTURE",
                   "DCE.SP m2701&m2705":"COMBINE", "SHFE.SP au2610&au2704":"FUTURE_COMBINE"}
    quotes = {s: dict(price_tick=1, volume_multiple=10, ins_class=cls,
                      exchange_id=s.split(".")[0], instrument_id=s.split(".")[1])
              for s, cls in instruments.items()}

    def connections(api):
        # Replace external TQ transports and credentials only; the account class, worker,
        # query protocol, readiness gate, diff merger and close path are real.
        api._account=TqMultiAccount(accounts)
        assert api._check_account_auth(account)
        md_tx,md_rx,tx,rx=[TqChan(api) for _ in range(4)]
        requests.channel = md_rx
        api._account._setup_connection(api,tx,rx,md_tx,md_rx)
        api.create_task(DataExtension(api)._run(api._send_chan,api._recv_chan,tx,rx))
        async def market():
            first=True
            async for msg in md_tx:
                if msg["aid"]=="subscribe_quote":
                    requests.append(set(msg["ins_list"].split(",")))
                    await md_rx.send({"aid":"rtn_data","data":[{"quotes":{
                        sym: {"datetime":"2026-12-11 10:00:00.000000","last_price":100}
                        for sym in requests[-1]}}]})
                if msg["aid"] == "set_chart" and msg["ins_list"]:
                    requests.charts.append(dict(msg))
                    symbol, duration = msg["ins_list"], str(msg["duration"])
                    bar = {"datetime": 1796954400000000000, "open": 1, "high": 2, "low": 1, "close": 2,
                           "volume": 3, "open_oi": 4, "close_oi": 5}
                    await md_rx.send({"aid": "rtn_data", "data": [{
                        "charts": {msg["chart_id"]: {"state": msg, "left_id": 0, "right_id": 0, "ready": True}},
                        "klines": {symbol: {duration: {"last_id": 0, "data": {"0": bar}}}}
                    }]})
                if msg["aid"]=="peek_message" and first:
                    first=False
                    await md_rx.send({"aid":"rtn_data","data":[{"mdhis_more_data":False,"quotes":quotes}]})
        api.create_task(market())
    monkeypatch.setattr(TqApi,"_setup_connection",connections)
    monkeypatch.setitem(sys.modules,"tqsdk.changelog_notification", types.ModuleType("fixture"))
    auth=TqAuth("offline","offline")
    monkeypatch.setattr(auth,"_has_md_grants",lambda symbols:True)
    monkeypatch.setattr(auth,"_has_td_grants",lambda symbols:True)
    with patch("requests.sessions.Session.request",side_effect=AssertionError("network in fixture")):
        with TqApi(account=account,auth=auth,debug=False,disable_print=True) as api:
            yield api, account, requests
        assert account.native_status["phase"]=="closed"
        assert not hasattr(api, "sub_market_data") and not hasattr(api, "unsub_market_data")
        if md:
            assert md.md_count(3) == md.md_count(0)
        for name in ("get_margin_rates","get_margin_rate_details","get_commission_rates",
                     "get_order_commission_rates","get_position_details"):
            assert not hasattr(api, name)


@pytest.mark.parametrize("offline_account_api", ["csv"], indirect=True)
def test_comma_separated_fronts_registered_in_order(offline_account_api):
    _, account, _ = offline_account_api
    # The ABI fixture checks each RegisterFront argument, count and order before Init.
    assert account.native_status["ready"]
    assert account.front_url == "tcp://offline:1,tcp://backup:2,tcp://backup:3"


def test_terminal_ioc_callbacks_reach_tqnotify(offline_account_api):
    api, account, _ = offline_account_api
    notify = TqNotify(api)
    for oid, advanced, price, expected in [
        ("fok-expire", "FOK", 102, [328]),
        ("fok-reject", "FOK", 103, [330]),
        ("fak-partial", "FAK", 102, [328, 331]),
    ]:
        order = api.insert_order("DCE.a2705", "BUY", "OPEN", 2, limit_price=price,
                                 advanced=advanced, order_id=oid, account=account)
        deadline = time.time() + 5
        codes = []
        while order.status != "FINISHED" or len(codes) < len(expected):
            assert api.wait_update(deadline=deadline) and time.time() < deadline, codes
            codes.extend(n["code"] for n in notify.get_notifies() if n.get("order_id") == oid)
        # TqNotify discovers unread IDs by set difference within each update.
        assert Counter(codes) == Counter(expected)
        assert order.volume_left == (1 if advanced == "FAK" else 2)


def test_wait_update_marks_flat_and_reopen(offline_account_api, monkeypatch):
    api, account, feed = offline_account_api
    symbol = "DCE.m2705"
    pos, funds = api.get_position(symbol), api.get_account()
    emitted = {}
    collect = account._notices.collect

    def capture(event, data):
        # The SDK consumes and prunes unchanged diff members in place.
        emitted.update(Position=set(data["positions"][symbol]), Account=set(data["accounts"]["CNY"]))
        return collect(event, data)

    monkeypatch.setattr(account._notices, "collect", capture)

    def until(condition):
        end = time.time() + 16
        while not condition():
            assert api.wait_update(deadline=end) and time.time() < end, account.native_status

    until(lambda: pos.last_price == 100 and pos.position_price_long == pytest.approx(2900 / 30))
    assert pos.position_profit == 100
    assert pos.open_price_long == pytest.approx(2800 / 30)
    assert pos.float_profit == funds.float_profit == pytest.approx(200)
    assert (pos.volume_long_yd, pos.volume_long_frozen_his, pos.volume_long_frozen_today) == (2, 0, 0)
    assert pos.orders.keys() == {"1|2|17"}
    assert account.native_status["profit_algorithm"] == "1"
    assert account.native_status["valuation_ready"]
    assert not account.native_status["pending_trade_costs"]
    quote = api.get_quote(symbol)
    old = account.native_status["query_generation"]
    feed.tick(101, "10:01:00.000000")
    until(lambda: pos.last_price == 101)
    assert quote.last_price == 101
    assert api.is_changing(pos, "position_profit") and api.is_changing(funds, "balance")
    assert pos.last_price == 101
    assert pos.float_profit == funds.float_profit == pytest.approx(230)
    assert pos.position_profit == funds.position_profit == 130
    assert (funds.balance, funds.available, funds.ctp_balance, funds.ctp_available) == (131, 111, 131, 111)
    assert funds.risk_ratio == pytest.approx(18 / 131)
    assert account.native_status["query_generation"] == old
    api.insert_order(symbol, "SELL", "CLOSE", 3, limit_price=101)
    until(lambda: pos.pos_long == 0)
    assert api.get_position(symbol) is pos and pos.pos == pos.pos_short == 0
    # Live volume is already zero. Financials still refer to the query
    # for three lots, until the respective position and account end markers.
    assert pos.volume_long == 0 and account.native_status["pending_trade_costs"]
    assert (pos.open_cost_long, pos.position_cost_long, pos.margin) == (2800, 2900, 18)
    assert (pos.position_profit, pos.float_profit, pos.market_value) == pytest.approx((130, 230, 3030))
    assert (funds.balance, funds.close_profit, funds.margin, funds.available) == (131, 0, 18, 111)
    until(lambda: account.native_status["position_generation"] > old)
    assert account.native_status["funding_generation"] == old
    assert (funds.position_profit, funds.margin) == (130, 18)
    for field in ("margin", "position_profit", "float_profit", "market_value", "position_cost_long",
                  "open_cost_long", "margin_long", "volume_long_frozen", "volume_long_frozen_his",
                  "position_price_long", "open_price_long"):
        assert getattr(pos, field) == 0, field
    until(lambda: account.native_status["funding_generation"] > old)
    assert (funds.position_profit, funds.float_profit, funds.margin, funds.risk_ratio) == (0, 0, 0, 0)
    assert (funds.balance, funds.available, funds.close_profit, funds.frozen_margin) == (131, 129, 130, 2)
    assert not account.native_status["pending_trade_costs"]
    assert api.get_position()[symbol] is pos and pos.volume_long_yd == 2
    # The empty position result cannot supply per-symbol realized profit.
    assert pos.close_profit == pos.close_profit_by_open == pos.close_profit_by_open_long == 0
    # Compare actual outgoing keys, before the SDK supplies prototype defaults.
    schema = json.loads(Path(__file__).with_name("otg_fields.json").read_text())
    for cls in (Position, Account):
        keys = set(emitted[cls.__name__])
        assert set(schema[cls.__name__]["fields"]) == keys
        public = {k for k in vars(cls(None)) if not k.startswith("_")}
        assert public - keys == ({"pos", "pos_long", "pos_short"} if cls == Position else set())
    feed.tick(103, "10:02:00.000000")
    until(lambda: pos.last_price == 103)
    assert quote.last_price == 103
    assert pos.position_profit == pos.float_profit == pos.margin == 0
    assert not api.is_changing(pos, ["float_profit", "position_profit", "margin"])
    api.insert_order(symbol, "BUY", "OPEN", 1, limit_price=101)
    until(lambda: pos.pos_long == 1)
    assert pos.open_cost_long == pos.position_profit == pos.margin == 0
    assert funds.balance == 131
    until(lambda: pos.position_profit == 20)
    assert api.get_position(symbol) is pos and pos.open_price_long == 101
    assert pos.open_cost_long == pos.position_cost_long == 1010
    assert pos.float_profit == 20 and pos.margin == 6
    until(lambda: funds.margin == 6 and pos.volume_long == 1)
    assert funds.balance == 151 and funds.available == 143 and pos.margin_long == 6


def test_constructor_boots_native_account(offline_account_api):
    api, account, requests = offline_account_api
    assert account.native_status["phase"]=="ready"
    assert "get_margin_rates" in vars(api) and not hasattr(TqApi, "get_margin_rates")
    assert api.get_margin_rates("DCE.m2705") == [0.10125, 0.15678]
    details = api.get_margin_rate_details("DCE.m2705", account=account)
    assert (details["long_by_volume"], details["short_by_volume"]) == (1.5, 2.5)
    assert details["source_instrument"] == "m2705" and not details["is_relative"]
    with pytest.raises(Ctp2Error, match="relative"):
        api.get_margin_rates("DCE.a2705")
    assert api.get_margin_rate_details("DCE.a2705")["source_instrument"] == "a"
    with pytest.raises(Ctp2Error, match="ErrorID=84"):
        api.get_margin_rates("CFFEX.IF2703")
    assert api.get_margin_rates("DCE.m2705") == [0.10125, 0.15678]
    assert api.get_account().ctp_balance==101
    assert (api.get_position("DCE.m2705").pos_long,api.get_position("DCE.m2705").pos_long_his)==(3,2)
    order=api.get_order("1|2|17")
    assert (order.status,order.volume_left)==("ALIVE",2)
    assert next(iter(api.get_trade().values())).order_id==order.order_id
    if not requests:
        api.wait_update(deadline=time.time()+1)
    assert {"DCE.m2705"} in requests
    notify = TqNotify(api)
    notices = []
    changes = []
    def until(condition, timeout=18):
        end=time.time()+timeout
        while not condition():
            assert api.wait_update(deadline=end) and time.time()<end, account.native_status
            notices.extend(notify.get_notifies())
            if api.is_changing(live, "pos_long_today"):
                changes.append(live.pos_long_today)

    live=api.get_position("DCE.m2705")
    mine=api.insert_order("DCE.m2705","BUY","OPEN",10,limit_price=100,order_id="partial-test")
    # This working order alone must cause a funds-only query. The ABI
    # fixture emits a partial fill inside the next explicit position read.
    until(lambda: mine.last_msg == "已报单" and account.native_status["funding_generation"] > 1)
    assert account.native_status["position_generation"] == 1
    assert account.native_status["query_generation"] == 1
    assert account.native_status["refresh_errors"] == 0
    assert account.native_status["last_refresh_error"] is None
    account.request_refresh()
    until(lambda: mine.volume_left==7 and live.pos_long==6)
    assert mine.status=="ALIVE" and mine.volume_orign==10
    assert mine.last_msg=="已报单"
    assert (live.pos_long_today,live.pos_long_his)==(4,2)
    fills=[t for t in api.get_trade().values() if t.order_id=="partial-test"]
    assert len(fills)==1 and fills[0].volume==3 and fills[0].price==100
    assert account.native_status["pending_trade_costs"]
    assert live.volume_long == 6 and live.position_cost_long == 2900
    # A new quote arrives after the fill but before an admissible position
    # result. The 1-point move marks three financial lots, not six live lots.
    requests.tick(101, "10:01:00.000000")
    until(lambda: live.last_price == 101)
    assert api.is_changing(live, "position_profit") and api.is_changing(api.get_account(), "balance")
    assert (live.position_profit, api.get_account().balance) == (130, 131)
    until(lambda: account.native_status["query_generation"]>=2)
    assert live.volume_long==6 and live.pos_long==6 and mine.volume_left==7
    assert account.native_status["funding_generation"] >= 3
    assert account.native_status["pending_trade_costs"]
    assert api.get_account().margin == 36  # a later fill does not veto the funds reply
    assert account.native_status["query_stats"]["rate_limited"] > 0
    assert account.native_status["query_stats"]["merged"] >= 1
    assert (live.open_cost_long, live.position_cost_long, live.position_profit) == (2800, 2900, 130)
    assert api.get_account().balance == 131
    api.cancel_order(mine)
    until(lambda: "ErrorID=78" in mine.last_msg)
    assert mine.status=="ALIVE" and mine.volume_left==7
    api.cancel_order(mine)
    until(lambda: mine.status=="FINISHED")
    assert (live.pos_long,mine.volume_left)==(6,7)
    rejected=api.insert_order("DCE.m2705","BUY","OPEN",10,limit_price=100,order_id="reject-test")
    until(lambda: rejected.status=="FINISHED")
    assert rejected.volume_left==10 and "ErrorID=77" in rejected.last_msg
    until(lambda: live.volume_long==6 and live.position_cost_long==5900)
    assert live.position_profit == 160
    until(lambda: api.get_account().balance == 161)
    assert api.get_account().position_profit == 160
    assert live.pos_long==6 and mine.status=="FINISHED"
    old_batch=account.native_status["query_generation"]
    account.request_refresh()
    until(lambda: account.native_status["query_generation"]>old_batch)
    assert (live.pos_long,live.volume_long,mine.volume_left)==(6,6,7)
    assert 4 in changes
    notices.extend(notify.get_notifies())
    assert Counter(n["code"] for n in notices)=={328:1,331:1,78:1,329:1,77:1}
    for n in notices:
        assert n["type"]=="MESSAGE" and n["symbol"]=="DCE.m2705"
        assert n["level"]==("WARNING" if n["code"] in (77,78) else "INFO")
        assert n["order_id"]==("reject-test" if n["code"]==77 else "partial-test")
        assert isinstance(n["session_id"],int)
        if n["code"]==331:
            assert n["trade_id"] and "成交手数:3" in n["content"]
    for sym, price, extra, kind in [
        (ctp_symbol("SHFE.au2610-au2704"), -2, {"offset_leg2":"CLOSETODAY"}, "LIMIT"),
        ("DCE.SP m2701&m2705", 0, {"is_swap_order":True}, "LIMIT"),
        ("DCE.a2705", None, {}, "ANY"), ("CFFEX.IF2703", "BEST", {}, "BEST"),
        ("CFFEX.IF2703", "FIVELEVEL", {}, "FIVELEVEL"),
    ]:
        o=api.insert_order(sym,"BUY","OPEN",1,limit_price=price,account=account,**extra)
        until(lambda: o.status=="FINISHED")
        assert o.last_msg=="wire ok" and o.price_type==kind
        assert o.is_swap_order==extra.get("is_swap_order",False)
        assert o.offset_leg2==extra.get("offset_leg2","")
    assert api.get_settlement_info(20261210,account=account)=="  中  \r\n"
    assert api.get_settlement_info(20261210,account=account)=="  中  \r\n"
    with pytest.raises(Ctp2Error,match="ErrorID=83"):
        api.get_settlement_info(20261209,account=account)
    assert api.get_settlement_info(20261209,account=account)==""
    with pytest.raises(Ctp2Error):
        api.get_settlement_info(20260230,account=account)
    assert account.native_status["ready"]

@pytest.mark.parametrize("offline_account_api", [True], indirect=True)
def test_readonly_broker_queries(offline_account_api):
    api, acct, _ = offline_account_api
    # One serialized lane across startup, on-demand reads, -2/-3 retries and refreshes.
    assert api.get_margin_rates("DCE.m2705") == [0.10125, 0.15678]
    assert api.get_settlement_info(20261210,account=acct) == "  中  \r\n"
    previous_generation = acct.native_status["query_generation"]
    acct.request_refresh()
    assert all(name in vars(api) and not hasattr(TqApi, name)
               for name in ("get_commission_rates","get_order_commission_rates","get_position_details"))

    fees = api.get_commission_rates("DCE.m2705", account=acct)
    assert [(r["instrument_id"], r["scope"], r["invest_unit_id"]) for r in fees] == [
        ("m","product","unit-A"), ("m2705","contract","unit-B")]
    assert fees[0]["symbol"] == "DCE.m2705"
    assert [fees[0][key] for key in ("open_by_money","open_by_volume","close_by_money",
            "close_by_volume","close_today_by_money","close_today_by_volume")] == [
            0.000123,1.1,0.000234,2.2,0.000345,3.3]
    assert fees[1]["close_today_by_money"] == 0.0
    with pytest.raises(Ctp2Error, match="no matching"):
        api.get_commission_rates("DCE.a2705")

    orders = api.get_order_commission_rates("CFFEX.IF2703")
    assert [r["hedge_flag"] for r in orders] == ["1","3"]
    assert [orders[0][k] for k in ("order_by_volume","cancel_by_volume","order_by_trade","cancel_by_trade")] == [0.0,0.2,0.3,0.4]
    assert orders[1]["order_by_volume"] == 0.5
    with pytest.raises(Ctp2Error, match="ErrorID=86"):
        api.get_order_commission_rates("DCE.m2705", account=acct)

    all_lots = api.get_position_details(account=acct)
    assert [r["symbol"] for r in all_lots] == ["DCE.m2705","DCE.m2705","SHFE.rb2705"]
    assert all_lots[-1]["settlement_price"] is None
    lots = api.get_position_details("DCE.m2705")
    assert lots == all_lots[:2]
    assert [(r["trade_id"],r["open_date"],r["direction"],r["volume"]) for r in lots] == [
        ("shared","20261210","BUY",2), ("shared","20261211","SELL",1)]
    assert lots[0]["open_price"] == 3000.5 and lots[0]["margin"] == 82 and lots[0]["exchange_margin"] == 72
    assert lots[0]["close_volume"] == 1 and lots[0]["position_profit_by_date"] == -5
    assert api.get_position_details("DCE.a2705") == []
    assert api.get_position("DCE.m2705",account=acct).pos_long == 3
    assert acct.native_status["ready"] and acct.native_status["query_generation"] > previous_generation

@pytest.mark.parametrize("offline_account_api", [True], indirect=True)
def test_kline_without_explicit_quote(offline_account_api):
    api, account, feed = offline_account_api
    pos, funds = api.get_position("DCE.m2705"), api.get_account()
    # No get_quote() anywhere in this strategy. A chart for a second
    # contract needs its own Quote and must not replace the held symbol.
    series = api.get_kline_serial("DCE.a2705", 60, data_length=1)
    assert series.iloc[-1].close == 2
    deadline = time.time()+5
    while {"DCE.m2705","DCE.a2705"} not in feed or not account.native_status["valuation_ready"]:
        assert api.wait_update(deadline=deadline)
    assert set(account._quotes) == {"DCE.m2705","DCE.a2705"}
    assert account._market.tracked == {"DCE.m2705"}
    assert "DCE.a2705" not in api.get_position()
    assert feed.charts[0]["duration"] == 60_000_000_000
    assert feed.charts[0]["ins_list"] == "DCE.a2705"
    api.get_kline_serial("DCE.m2705", 60, data_length=1)
    api.get_kline_serial("DCE.a2705", 300, data_length=1)
    assert feed.count({"DCE.m2705","DCE.a2705"}) == 1
    assert pos.last_price == 100  # the chart close (2) is not a current quote
    feed.tick(102, "10:02:00.000000")
    deadline = time.time()+4
    while pos.last_price != 102:
        assert api.wait_update(deadline=deadline)
    assert pos.position_profit == 160 and funds.balance == 161
    assert api.is_changing(pos,"position_profit") and api.is_changing(funds,"balance")
