"""Actual TqApi constructor, PyO3 extension, Rust worker and compiled CTP ABI fixture."""
from collections import Counter
import pytest
import sys
import time
import types
from unittest.mock import patch

from tqsdk import TqApi, TqAuth, TqChan, TqMultiAccount, TqNotify
from tqsdk_ctp2 import Ctp2Error, TqCtp2, ctp_symbol
from tqsdk.data_extension import DataExtension
from vendor_fixture import build


@pytest.fixture
def offline_account_api(tmp_path, monkeypatch, request):
    if sys.platform == "win32":
        pytest.skip("the C++ mock uses the Unix toolchain")
    assert not hasattr(TqApi, "get_margin_rates")
    query_only = getattr(request, "param", False)
    if query_only:
        fronts = ["tcp://offline:1", "tcp://backup:2", "tcp://backup:3"]
        lib = build(tmp_path, forbid_trade_requests=True, expected_fronts=fronts)
        account = TqCtp2("offline", "example", "9999", front_addr=fronts,
                         app_id="app", auth_code="code", library_path=str(lib),
                         user_product_info="0123456789extra")
    else:
        lib = build(tmp_path)
        account = TqCtp2("offline", "example", "9999", "tcp://offline:1", "app", "code",
                         library_path=str(lib), user_product_info="0123456789extra")
    assert account.native_status["phase"]=="configured"
    assert account._account_auth=={"feature":None,"account_id":None,"auto_add":False}
    requests=[]

    instruments = {"DCE.m2705":"FUTURE", "DCE.a2705":"FUTURE", "CFFEX.IF2703":"FUTURE",
                   "DCE.SP m2701&m2705":"COMBINE", "SHFE.SP au2610&au2704":"FUTURE_COMBINE"}
    quotes = {s: dict(price_tick=1, volume_multiple=10, ins_class=cls,
                      exchange_id=s.split(".")[0], instrument_id=s.split(".")[1])
              for s, cls in instruments.items()}

    def connections(api):
        # Replace external TQ transports and credentials only; the account class, worker,
        # query protocol, readiness gate, diff merger and close path are real.
        api._account=TqMultiAccount([api._account])
        assert api._check_account_auth(account)
        md_tx,md_rx,tx,rx=[TqChan(api) for _ in range(4)]
        api._account._setup_connection(api,tx,rx,md_tx,md_rx)
        api.create_task(DataExtension(api)._run(api._send_chan,api._recv_chan,tx,rx))
        async def market():
            first=True
            async for msg in md_tx:
                if msg["aid"]=="subscribe_quote":
                    requests.append(set(msg["ins_list"].split(",")))
                    await md_rx.send({"aid":"rtn_data","data":[{"quotes":{"DCE.m2705":{"datetime":"2026-12-11 10:00:00.000000","last_price":100}}}]})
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
        for name in ("get_margin_rates","get_margin_rate_details","get_commission_rates",
                     "get_order_commission_rates","get_position_details"):
            assert not hasattr(api, name)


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
    # Real Rust worker and SPI ABI, no strategy-level injection of trade diffs.
    until(lambda: mine.volume_left==7 and live.pos_long==6)
    assert mine.status=="ALIVE" and mine.volume_orign==10
    assert mine.last_msg=="已报单"
    assert (live.pos_long_today,live.pos_long_his)==(4,2)
    fills=[t for t in api.get_trade().values() if t.order_id=="partial-test"]
    assert len(fills)==1 and fills[0].volume==3 and fills[0].price==100
    until(lambda: account.native_status["query_generation"]>=2)
    assert live.volume_long==3 and live.pos_long==6 and mine.volume_left==7
    api.cancel_order(mine)
    until(lambda: "ErrorID=78" in mine.last_msg)
    assert mine.status=="ALIVE" and mine.volume_left==7
    api.cancel_order(mine)
    until(lambda: mine.status=="FINISHED")
    assert (live.pos_long,mine.volume_left)==(6,7)
    rejected=api.insert_order("DCE.m2705","BUY","OPEN",10,limit_price=100,order_id="reject-test")
    until(lambda: rejected.status=="FINISHED")
    assert rejected.volume_left==10 and "ErrorID=77" in rejected.last_msg
    until(lambda: live.volume_long==6)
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
    # One pacing budget across baseline reads, on-demand reads, -2/-3 retries and refreshes.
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
