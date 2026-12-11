"""Actual TqApi constructor, PyO3 extension, Rust worker and compiled CTP ABI fixture."""
from collections import Counter
import pytest
import sys
import time
import types
from unittest.mock import patch

from tqsdk import TqApi, TqAuth, TqChan, TqMultiAccount, TqNotify
from tqsdk_ctp2 import TqCtp2
from tqsdk.data_extension import DataExtension
from vendor_fixture import build


@pytest.mark.skipif(sys.platform == "win32", reason="the C++ mock uses the Unix toolchain")
def test_constructor_boots_native_account(tmp_path, monkeypatch):
    lib=build(tmp_path)
    account=TqCtp2("offline","example","9999","tcp://offline:1","app","code",library_path=str(lib))
    assert account.native_status["phase"]=="configured"
    assert account._account_auth=={"feature":None,"account_id":None,"auto_add":False}
    requests=[]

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
                    await md_rx.send({"aid":"rtn_data","data":[{"mdhis_more_data":False,"quotes":{"DCE.m2705":{"price_tick":1,"volume_multiple":10,"ins_class":"FUTURE","exchange_id":"DCE","instrument_id":"m2705"}}}]})
        api.create_task(market())
    monkeypatch.setattr(TqApi,"_setup_connection",connections)
    monkeypatch.setitem(sys.modules,"tqsdk.changelog_notification", types.ModuleType("fixture"))
    auth=TqAuth("offline","offline")
    monkeypatch.setattr(auth,"_has_md_grants",lambda symbols:True)
    monkeypatch.setattr(auth,"_has_td_grants",lambda symbols:True)
    with patch("requests.sessions.Session.request",side_effect=AssertionError("network in fixture")):
        with TqApi(account=account,auth=auth,debug=False,disable_print=True) as api:
            assert account.native_status["phase"]=="ready"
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
        assert account.native_status["phase"]=="closed"

