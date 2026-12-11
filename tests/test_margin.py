import asyncio
from types import MethodType, SimpleNamespace

import pytest
from tqsdk import TqApi, TqMultiAccount

from tqsdk_ctp2 import Ctp2Error, TqCtp2
from tqsdk_ctp2.api_queries import bind_query_methods


def test_binding_is_instance_scoped_shared_and_non_destructive():
    api, other = SimpleNamespace(), SimpleNamespace()
    original = object()
    api.get_margin_rate_details = original
    first = bind_query_methods(api)
    method = api.get_margin_rates
    second = bind_query_methods(api)
    assert api.get_margin_rates is method and method.__self__ is api
    assert not hasattr(TqApi, "get_margin_rates") and not hasattr(other, "get_margin_rates")
    first.release()
    assert api.get_margin_rates is method
    second.release()
    assert not hasattr(api, "get_margin_rates") and api.get_margin_rate_details is original
    binding = bind_query_methods(api)
    api.get_margin_rates = original
    binding.release()
    assert api.get_margin_rates is original


def test_margin_query_uses_the_selected_attached_account():
    accounts = [TqCtp2(user, "example", "9999", "tcp://offline:1", "app", "code")
                for user in ("first", "second")]
    loop = asyncio.new_event_loop()
    api = SimpleNamespace(_account=TqMultiAccount(accounts), _loop=loop,
                          _ensure_symbol=lambda symbol: None,
                          _data={"quotes": {"DCE.m2705": SimpleNamespace(ins_class="FUTURE")}})
    seen = []
    def records(self, token, kind, ex, ins, product):
        payload = [{"test_route": (self._account_id,kind,ex,ins,product), "exchange_id":ex}]
        self._query_waiters[token].set_result({"result": payload})
    def respond(self, token, ex, ins):
        seen.append((self, ex, ins))
        self._query_waiters[token].set_result({"result": {"is_relative":False,
                                               "long_by_money":0.10, "short_by_money":0.12}})
    try:
        for acct in accounts:
            acct._api, acct._running = api, True
            acct.native_status["ready"] = True
            acct._session = SimpleNamespace(query_margin_rates=MethodType(respond, acct),
                                            query_rows=MethodType(records, acct))
        binding = bind_query_methods(api)
        with pytest.raises(ValueError, match="multiple"):
            api.get_margin_rates("DCE.m2705")
        with pytest.raises(ValueError):
            api.get_margin_rates("DCE.m2705", account=object())
        assert api.get_margin_rates("DCE.m2705", account=accounts[1]) == [0.10, 0.12]
        assert seen == [(accounts[1], "DCE", "m2705")]
        for name, kind in (("get_commission_rates","commission"), ("get_order_commission_rates","order_commission"),
                           ("get_position_details","position_details")):
            read = getattr(api, name)
            with pytest.raises(ValueError, match="multiple"):
                read("DCE.m2705")
            assert read("DCE.m2705", account=accounts[1])[0]["test_route"] == (
                "second",kind,"DCE","m2705","" if kind=="position_details" else "m")
            for bad in ("", "DCE.", ".m2705"):
                with pytest.raises(ValueError):
                    read(bad, account=accounts[0])
        assert api.get_position_details(account=accounts[0])[0]["test_route"] == ("first","position_details","","","")
        assert not accounts[1]._query_waiters
        accounts[1]._running=False
        with pytest.raises(Ctp2Error, match="not ready"):
            api.get_margin_rates("DCE.m2705", account=accounts[1])
        binding.release()
    finally:
        loop.close()

def test_missing_fee_exchange_requires_unambiguous_contract_metadata():
    from tqsdk_ctp2.api_queries import _resolve_order_fee_exchange
    symbol = "CFFEX.IF2701"
    def resolve(universe, scope):
        def directory(**kwargs):
            assert kwargs["product_id"] == "IF" and kwargs["expired"] is False
            assert len(kwargs["exchange_id"]) == 6
            return universe
        return _resolve_order_fee_exchange(SimpleNamespace(query_quotes=directory), symbol, "IF", "FUTURE",
                                           [{"exchange_id":"","scope":scope}])[0]
    row = resolve([symbol, "CFFEX.IF2702"], "product")
    assert row["exchange_id"] == "" and row["resolved_exchange_id"] == "CFFEX"
    assert row["symbol"] == symbol and row["exchange_id_source"] == "tqsdk_contract_metadata"
    for universe, scope in [([symbol,"DCE.IF2702"], "product"), ([symbol,"DCE.IF2701"], "contract"),
                            (["CFFEX.IF2702"], "contract")]:
        with pytest.raises(Ctp2Error, match="uniquely"):
            resolve(universe, scope)
