"""Per-instance TqApi methods for the native CTP account."""
import time
from types import MethodType

from .account import Ctp2Error, TqCtp2
from .symbols import ctp_symbol


_CTP_EXCHANGES = ("SHFE", "INE", "DCE", "CZCE", "CFFEX", "GFEX")


def _resolve_order_fee_exchange(api, symbol, product, ins_class, rows):
    """Preserve raw ExchangeID; verify ambiguous SimNow rows against the contract directory."""
    exchange, instrument = symbol.split(".", 1)
    if any(not row["exchange_id"] for row in rows):
        if not product:
            raise Ctp2Error("cannot resolve the order fee exchange without a product")
        instruments = set(api.query_quotes(ins_class="FUTURE" if ins_class == "FUTURE" else "COMBINE",
                                          product_id=product, exchange_id=list(_CTP_EXCHANGES), expired=False))
        listed = [s.split(".", 1) for s in instruments if "." in s]
        product_exchanges = {ex for ex, _ in listed}
        contract_exchanges = {ex for ex, ins in listed if ins == instrument}
        for row in rows:
            if not row["exchange_id"]:
                candidates = contract_exchanges if row["scope"] == "contract" else product_exchanges
                if symbol not in instruments or candidates != {exchange}:
                    raise Ctp2Error("cannot uniquely resolve the order fee exchange")
    for row in rows:
        row["resolved_exchange_id"] = row["exchange_id"] or exchange
        row["exchange_id_source"] = "ctp" if row["exchange_id"] else "tqsdk_contract_metadata"
        row["symbol"] = symbol
    return rows


def _query(api, kind, symbol, account):
    selected = api._account._check_valid(account)
    if selected is None:
        raise ValueError("select an attached account; account= is required with multiple accounts")
    if not isinstance(selected, TqCtp2):
        raise TypeError("this CTP query requires a TqCtp2 account")
    if api._loop.is_running():
        raise Ctp2Error("this CTP query is synchronous; call it outside the API event loop")
    if not selected._running or not selected.native_status["ready"] or selected._api is not api:
        raise Ctp2Error("native account is not ready")
    product = ""
    if symbol is None and kind == "position_details":
        exchange, instrument = "", ""
    else:
        if not isinstance(symbol, str) or symbol.count(".") != 1:
            raise ValueError("expected an exchange-qualified contract, e.g. SHFE.cu2701")
        symbol = ctp_symbol(symbol)
        exchange, instrument = symbol.split(".")
        if not exchange or not instrument.strip():
            raise ValueError("exchange and contract are both required")
        if kind != "position_details":
            api._ensure_symbol(symbol)
            quote = api._data["quotes"][symbol]
            classes = {"FUTURE"} if kind == "margin_rate" else {"FUTURE", "COMBINE", "FUTURE_COMBINE"}
            if quote.ins_class not in classes:
                raise ValueError(f"unsupported contract class for {kind}: {quote.ins_class}")
            product = getattr(quote, "product_id", "") or (
                instrument.rstrip("0123456789") if quote.ins_class == "FUTURE" else "")

    token = next(selected._query_tokens)
    future = api._loop.create_future()
    selected._query_waiters[token] = future
    try:
        if kind == "margin_rate":
            selected._session.query_margin_rates(token, exchange, instrument)
        else:
            selected._session.query_rows(token, kind, exchange, instrument, product)
        deadline = time.monotonic() + 30
        while not future.done():
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise Ctp2Error(f"CTP {kind} query timed out")
            # A query reply need not produce a quote or account diff. Poll the future
            # while preserving pending strategy updates using TqApi's internal _task mode.
            api.wait_update(deadline=time.time() + min(0.25, remaining), _task=future)
        event = future.result()
        if "error" in event:
            raise Ctp2Error(event["error"])
        if kind == "order_commission":
            return _resolve_order_fee_exchange(api, symbol, product, quote.ins_class, event["result"])
        return event["result"]
    finally:
        selected._query_waiters.pop(token, None)
        future.cancel()


def get_commission_rates(api, symbol: str, account=None) -> list:
    """Return matching CTP commission rows for opening, closing and closing today."""
    return _query(api, "commission", symbol, account)


def get_order_commission_rates(api, symbol: str, account=None) -> list:
    """Return matching CTP order and cancellation fee rows, including their hedge flags."""
    return _query(api, "order_commission", symbol, account)


def get_position_details(api, symbol=None, account=None) -> list:
    """Return one snapshot of CTP position lots. Omit symbol to read the selected account."""
    return _query(api, "position_details", symbol, account)


def get_margin_rate_details(api, symbol: str, account=None) -> dict:
    """Return the account's speculation rate components for a listed future."""
    return _query(api, "margin_rate", symbol, account)


def get_margin_rates(api, symbol: str, account=None) -> list:
    """Return [long, short] speculation ratios by money. Fixed amounts per lot are separate."""
    detail = get_margin_rate_details(api, symbol, account)
    if detail["is_relative"]:
        raise Ctp2Error("CTP flagged the returned rates as relative; inspect get_margin_rate_details()")
    return [detail["long_by_money"], detail["short_by_money"]]


class _Bindings:
    def __init__(self, api):
        self.api = api
        self.users = 0
        self.md_users = 0
        self.md_methods = {}
        self.installed = {}
        for func in (get_margin_rates, get_margin_rate_details, get_commission_rates,
                     get_order_commission_rates, get_position_details):
            name = func.__name__
            if not hasattr(api, name):
                bound = MethodType(func, api)
                setattr(api, name, bound)
                self.installed[name] = bound

    def enable_md(self):
        from .depth import sub_market_data, unsub_market_data
        if not self.md_users:
            names = (sub_market_data, unsub_market_data)
            if any(hasattr(self.api, fn.__name__) for fn in names):
                raise Ctp2Error("TqApi already has a market data method")
            for fn in names:
                bound = MethodType(fn, self.api)
                setattr(self.api, fn.__name__, bound)
                self.md_methods[fn.__name__] = bound
        self.md_users += 1

    def release(self, md=False):
        if md:
            self.md_users -= 1
            if not self.md_users:
                for name, bound in self.md_methods.items():
                    if vars(self.api).get(name) is bound:
                        delattr(self.api, name)
                self.md_methods.clear()
        self.users -= 1
        if self.users == 0:
            for name, bound in self.installed.items():
                if vars(self.api).get(name) is bound:
                    delattr(self.api, name)
            if vars(self.api).get("_tqsdk_ctp2_query_bindings") is self:
                del self.api._tqsdk_ctp2_query_bindings


def bind_query_methods(api, md=False):
    bindings = vars(api).get("_tqsdk_ctp2_query_bindings")
    if bindings is None:
        bindings = _Bindings(api)
        api._tqsdk_ctp2_query_bindings = bindings
    bindings.users += 1
    if md:
        try:
            bindings.enable_md()
        except Exception:
            bindings.release()
            raise
    return bindings
