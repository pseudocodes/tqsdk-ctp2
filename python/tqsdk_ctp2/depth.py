"""Independent CTP depth references. Only TqApi merges their dynamic fields."""
import json
import math
import time

from tqsdk import TqTimeoutError
from tqsdk.diff import _get_obj
from tqsdk.entity import Entity

from .account import Ctp2Error, TqCtp2
from .symbols import ctp_symbol


class Depth(Entity):
    """Live MdApi snapshot for one account and one exchange-qualified contract.

    Observe state and seq via TqApi.is_changing. A last snapshot can remain on
    the object after disconnection or unsubscribe. Only live denotes this stream.
    """

    def __init__(self, symbol, quote):
        self.symbol = symbol
        self.exchange_id, self.instrument_id = symbol.split(".", 1)
        for key in ("ins_class", "product_id", "price_tick", "price_decs", "volume_multiple"):
            self[key] = getattr(quote, key)
        self.state = "pending"
        self.last_error = ""
        self.trading_day = self.action_day = self.update_time = self.datetime = ""
        self.update_millisec = self.received_at_ns = self.seq = self.epoch = self.revision = 0
        self.volume = 0
        for key in ("last_price", "open_interest", "pre_open_interest", "amount", "average_price_raw",
                    "open", "highest", "lowest", "close", "pre_close", "pre_settlement", "settlement",
                    "upper_limit", "lower_limit"):
            self[key] = math.nan
        for side in ("bid", "ask"):
            for level in range(1, 6):
                self[f"{side}_price{level}"] = math.nan
                self[f"{side}_volume{level}"] = 0


def _select(api, account):
    selected = api._account._check_valid(account)
    if selected is None:
        raise ValueError("select an attached account; account= is required with multiple accounts")
    if not isinstance(selected, TqCtp2) or not selected.md_front_url:
        raise TypeError("this account has no CTP MD front")
    if api._loop.is_running():
        raise Ctp2Error("market data subscriptions are synchronous; call outside the API event loop")
    if not selected._running or not selected.native_status["ready"] or selected._api is not api:
        raise Ctp2Error("native account is not ready")
    return selected


def _symbols(symbols):
    if isinstance(symbols, str):
        symbols = [symbols]
    if not isinstance(symbols, (tuple, list)) or not symbols:
        raise ValueError("expected a contract or a non-empty list/tuple of contracts")
    result = []
    for sym in symbols:
        if (not isinstance(sym, str) or sym.count(".") != 1 or not sym.isascii()
                or "," in sym or any(not c.isprintable() for c in sym)):
            raise ValueError("expected exchange.contract")
        sym = ctp_symbol(sym)
        ex, code = sym.split(".")
        if (ex not in {"SHFE", "INE", "DCE", "CZCE", "CFFEX", "GFEX"} or
                not code or code != code.strip() or len(code) > 80):
            raise ValueError("invalid CTP exchange or instrument")
        result.append(sym)
    return result


def _change(acct, rows, subscribe):
    if not rows:
        return
    try:
        acct._session.change_md(list(rows.items()), subscribe)
    except RuntimeError as exc:
        raise Ctp2Error(str(exc)) from exc
    if subscribe:
        acct._md_versions.update(rows)
        acct._md_requested.update(rows)
    else:
        acct._md_requested.difference_update(rows)


def _ensure(api, symbols, deadline):
    task = api._loop.create_task(api._ensure_symbol_async(symbols))
    try:
        while not task.done():
            remaining = deadline - time.monotonic()
            if remaining <= 0 or not api.wait_update(deadline=time.time() + remaining, _task=task):
                raise TqTimeoutError(f"CTP contract metadata timed out: {symbols}")
        task.result()
    finally:
        task.cancel()
    api._auth._has_md_grants(symbols)
    for symbol in symbols:
        quote = api._data["quotes"][symbol]
        if quote.ins_class not in {"FUTURE", "OPTION", "FUTURE_OPTION", "COMBINE", "FUTURE_COMBINE"}:
            raise ValueError(f"unsupported CTP instrument class: {quote.ins_class}")
        if quote.exchange_id and quote.exchange_id != symbol.partition(".")[0]:
            raise ValueError("contract metadata exchange mismatch")


def sub_market_data(api, symbols, account=None, *, timeout=30):
    """Wait for MD confirmation and the first merged frame. Return Depth or a list in input order."""
    acct = _select(api, account)
    if type(timeout) not in (int, float) or not math.isfinite(timeout) or timeout <= 0:
        raise ValueError("timeout must be positive and finite")
    deadline = time.monotonic() + timeout
    ordered = _symbols(symbols)
    unique = list(dict.fromkeys(ordered))
    new = [sym for sym in unique if sym not in acct._md_requested]
    if new:
        _ensure(api, new, deadline)
    prototypes = {sym: Depth(sym, api._data["quotes"][sym]) for sym in unique}
    added = {sym: next(acct._md_tokens) for sym in new}
    _change(acct, added, True)
    guard = api._loop.create_future()
    try:
        refs = {sym: _get_obj(api._data, ["ctp2_depth", acct._account_key, sym], prototype)
                for sym, prototype in prototypes.items()}
        while True:
            status = acct.native_status["md"]
            if status["phase"] == "error":
                raise Ctp2Error(status["last_error"])
            ready, epoch, _ = acct._session.md_progress()
            pending = []
            for sym, depth in refs.items():
                current = depth.revision == acct._md_versions[sym]
                if current and depth.state == "error":
                    raise Ctp2Error(f"{sym}: {depth.last_error}")
                if not (current and ready and depth.epoch == epoch
                        and depth.state == "live" and depth.seq > 0):
                    pending.append(sym)
            if not pending:
                return refs[ordered[0]] if isinstance(symbols, str) else [refs[s] for s in ordered]
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                states = {s: refs[s].state for s in pending}
                raise TqTimeoutError(f"CTP MD first frame timed out ({status['phase']}): {states}")
            api.wait_update(deadline=time.time() + min(0.25, remaining), _task=guard)
    except BaseException:
        if acct._running:
            _change(acct, added, False)
        raise
    finally:
        guard.cancel()


def unsub_market_data(api, symbols, account=None):
    """Cancel explicit CTP subscriptions without altering TqSdk quotes or chart subscriptions."""
    acct = _select(api, account)
    _change(acct, {s: acct._md_versions[s] for s in _symbols(symbols) if s in acct._md_requested}, False)


def drain_depth(acct):
    """Called by the account task at the peek boundary, never by an SPI thread."""
    packet = json.loads(acct._session.drain_md())
    acct.native_status["md"].update(packet["status"])
    rows = {}
    for sym, fields in packet["rows"].items():
        if fields["revision"] != acct._md_versions.get(sym):
            continue
        if fields["state"] == "live" and sym not in acct._md_requested:
            continue
        if fields["state"] == "error":
            acct._md_requested.discard(sym)
        rows[sym] = {k: math.nan if v is None else v for k, v in fields.items()}
    if rows:
        acct._diffs.append({"ctp2_depth": {acct._account_key: rows}})
