"""Public TqCtp2 account for an unmodified TqApi."""
import asyncio
import hashlib
import json
import os
from datetime import date
from itertools import count
from pathlib import Path
from types import MappingProxyType

from tqsdk.tradeable.otg.tqaccount import TqAccount
from tqsdk.tradeable.tradeable import Tradeable

from .libraries import md_library, trader_library
from .symbols import ctp_symbol
from .snapshot import snapshot, mark_diff
from .market import MarketBridge
from .notify import TradeNotifications


class Ctp2Error(RuntimeError):
    pass


class _Statements(dict):
    """TqApi indexes this cache synchronously. Surface query errors only to that caller."""
    def __getitem__(self, day):
        result = super().__getitem__(day)
        if isinstance(result, Ctp2Error):
            del self[day]  # retry the broker on the next call
            raise result
        return result


class TqCtp2(TqAccount):
    """Native CTP account. Passing it to TqApi starts the worker after TqAuth validation.

    Pass a tcp://host:port string, comma-separated addresses, list or tuple
    as front_url (the fourth TqCtp argument). Provide md_front_url to add
    CTP depth subscriptions. The trader front and credentials remain required.
    Set flow_path to keep CTP files in td/ and md/ under a per-account
    directory. By default, each API uses a private temporary directory.
    """

    DEFAULT_CONFIG = MappingProxyType(dict(
        library_path=None, md_front_url=None, md_library_path=None, flow_path=None,
        production_mode=True, timeout=45, user_product_info="",
    ))

    def __init__(self, account_id, password, front_broker, front_url, app_id, auth_code, **configs):
        unknown = configs.keys() - self.DEFAULT_CONFIG.keys()
        if unknown:
            raise TypeError(f"unknown TqCtp2 options: {', '.join(sorted(unknown))}")
        options = {**self.DEFAULT_CONFIG, **configs}
        user_product_info = options["user_product_info"]
        if app_id is None or auth_code is None:
            raise TypeError("app_id and auth_code are required")
        from ._native import normalize_fronts
        fronts = tuple(normalize_fronts(front_url))
        if options["md_front_url"] is not None:
            options["md_front_url"] = tuple(normalize_fronts(options["md_front_url"]))
        elif options["md_library_path"] is not None:
            raise ValueError("md_library_path requires md_front_url")
        if options["md_library_path"] is not None and not options["md_library_path"]:
            raise ValueError("md_library_path must be a non-empty path")
        if options["flow_path"] is not None:
            root = os.fspath(options["flow_path"])
            if not isinstance(root, str):
                raise TypeError("flow_path must be a string or text path")
            if not root or "\0" in root:
                raise ValueError("flow_path must be a non-empty path without null bytes")
            options["flow_path"] = str(Path(root).expanduser().resolve())
        self.config = MappingProxyType(options)
        self._md_tokens = count(1)
        # Keep the account key used by existing single-front configurations.
        self._front = fronts[0] if len(fronts) == 1 else fronts
        self._config = (fronts, front_broker, account_id, password, app_id, auth_code)
        if not isinstance(user_product_info, str):
            raise TypeError("user_product_info must be a string")
        if not user_product_info.partition("\0")[0].isascii():
            raise ValueError("user_product_info must be ASCII")
        self._running = False
        self.native_status = {"phase": "configured", "ready": False, "generation": 0}
        super().__init__(front_broker, account_id, password, front_broker=front_broker, front_url=",".join(fronts))
        self._otg_capabilities = {"shfe_ine_combination": True}
        self._settlement_info = _Statements()
        self._query_tokens = count(1)
        self._query_waiters = {}

    # This account owns its native transport, just as it did before inheriting
    # the 3.10.6 TqAccount interfaces for spread orders and dated statements.
    _account_auth = Tradeable._account_auth
    _account_info = Tradeable._account_info
    _connect_td = Tradeable._connect_td

    def _update_otg_info(self, api):
        pass  # front/broker were supplied by the caller, no OTG address discovery

    @property
    def front_url(self) -> str:
        """Normalized front addresses in CTP registration order, separated by commas."""
        return self._front_url

    @property
    def md_front_url(self):
        """Normalized MD addresses, or None when only TD is enabled."""
        fronts = self.config["md_front_url"]
        return ",".join(fronts) if fronts else None

    @property
    def _account_name(self):
        return self._account_id

    def _get_account_key(self):
        endpoints = self._front if isinstance(self._front, str) else sorted(self._front)
        return hashlib.sha256(json.dumps(["TqCtp2", self._broker_id, self._account_id, endpoints]).encode()).hexdigest()

    def request_refresh(self):
        """Request positions and funds. Their individual generations advance independently."""
        if not self._running or not self.native_status["ready"]:
            raise Ctp2Error("native account is not ready")
        self._session.request_refresh()

    def _open(self):
        from ._native import NativeSession
        cfg = self.config
        return NativeSession(
            *self._config, trader_library(cfg["library_path"]), cfg["production_mode"], cfg["timeout"],
            user_product_info=cfg["user_product_info"], flow_path=cfg["flow_path"],
            md_front=cfg["md_front_url"],
            md_library=md_library(cfg["md_library_path"]) if cfg["md_front_url"] else None,
        )

    async def _run(self, api, api_send_chan, api_recv_chan, md_send_chan, md_recv_chan):
        if self._running or getattr(api, "_backtest", None):
            raise Ctp2Error("TqCtp2 requires a single active live TqApi")
        self._api, self._md_tx, self._api_rx = api, md_send_chan, api_recv_chan
        self._running = True
        self._settlement_info.clear()
        self._known = {}
        self._quotes = {}
        self._notices = TradeNotifications(self._account_id)
        self._generation = 0
        self.native_status = {"phase":"starting","ready":False,"generation":0,
                              "refresh_errors":0, "last_refresh_error":None}
        self._md_dirty = False
        self._md_versions = {}
        self._md_requested = set()
        if self.md_front_url:
            self.native_status["md"] = dict(phase="starting", ready=False, epoch=0, last_error=None)
        from .api_queries import bind_query_methods
        session = reader = bindings = None
        try:
            session = self._session = self._open()
            self._market = MarketBridge(session, timed=bool(self.md_front_url))
            bindings = bind_query_methods(api, md=bool(self.md_front_url))
            async def read_events():
                try:
                    while True:
                        raw = await asyncio.to_thread(session.recv)
                        if raw is None:
                            raise Ctp2Error("CTP worker closed unexpectedly")
                        event = json.loads(raw)
                        if event["kind"] == "query_result":
                            future = self._query_waiters.get(event["token"])
                            if future is not None and not future.done():
                                future.set_result(event)
                            continue
                        if event["kind"] == "statement":
                            self._settlement_info[event["date"]] = (
                                Ctp2Error(event["error"]) if "error" in event else event["text"])
                            continue
                        await api_send_chan.send({"aid":"_ctp2_event","_ctp2_event":event})
                        if event["kind"]=="error":
                            return
                except asyncio.CancelledError:
                    raise
                except Exception as exc:
                    await api_send_chan.send({"aid":"_ctp2_event","_ctp2_event":{"kind":"error","reason":type(exc).__name__}})
            reader=api.create_task(read_events())
            await Tradeable._run(self,api,api_send_chan,api_recv_chan,md_send_chan,md_recv_chan)
        except asyncio.CancelledError:
            raise
        except Exception as exc:
            if self.native_status["phase"] != "error":
                self.native_status.update(phase="error", ready=False, last_error=type(exc).__name__)
            raise
        finally:
            try:
                if session is not None:
                    # Wake blocking readers before scheduling the join on the same executor.
                    session.request_stop()
                    await asyncio.to_thread(session.close)
                if reader is not None:
                    await api._cancel_task(reader)
            finally:
                if bindings is not None:
                    bindings.release(md=bool(self.md_front_url))
                for future in self._query_waiters.values():
                    if not future.done():
                        future.set_result({"error": "CTP session closed during query"})
                self._query_waiters.clear()
                self._market = None
                self._session=None
                self._running=False
                if self.md_front_url:
                    self.native_status["md"].update(phase="closed", ready=False)
                self.native_status["ready"]=False
                if self.native_status["phase"]!="error":self.native_status["phase"]="closed"

    async def _send_diff(self, api_recv_chan):
        if self._md_dirty and self._pending_peek:
            from .depth import drain_depth
            self._md_dirty = False
            drain_depth(self)
        await super()._send_diff(api_recv_chan)

    async def _handle_req_data(self, pack):
        if "_ctp2_event" in pack:
            event=pack["_ctp2_event"]
            kind=event["kind"]
            if kind == "md_dirty":
                self._md_dirty = True
                return
            if kind=="error":
                self.native_status.update(phase="error",ready=False, last_error=event["reason"])
                raise Ctp2Error(event["reason"])
            if kind=="phase":
                self.native_status["phase"]=event["phase"]
                return
            if kind == "refresh_error":
                # A failed refresh leaves the last good snapshot and the
                # private order/trade stream intact.
                self.native_status["refresh_errors"] += 1
                self.native_status["last_refresh_error"] = {
                    "query": event["query"], "message": event["error"]
                }
                return
            if kind=="command_notice":
                self.native_status["last_command_error"] = event["reason"]
                self._diffs.append({"notify":self._notices.command_notice(event)})
                return
            if kind == "mark":
                self._valuation_status(event["marks"])
                delta = mark_diff(event["marks"])
                if delta["positions"] or delta["accounts"]:
                    self._diffs.append({"trade": {self._account_key: delta}})
                return
            if kind!="snapshot":raise Ctp2Error("unexpected native event")
            if event["generation"] <= self._generation:return
            data, wanted=snapshot(event)
            for table in ("positions", "accounts"):
                for obj in data[table].values():
                    obj["user_id"] = self._account_id
            notices=self._notices.collect(event,data)
            for table, old in self._known.items():
                for missing in old-data[table].keys():data[table][missing]=None
            self._known={k:{s for s,row in v.items() if row is not None} for k,v in data.items()}
            self._ensure_quotes(wanted)
            self._market.watch(event["live"].keys() & self._quotes.keys(), self._quotes, event["day"])
            self._valuation_status(event["marks"])
            self._generation=event["generation"]
            if "query_stats" in event:
                self.native_status["query_stats"] = event["query_stats"]
            self.native_status.update(phase="ready", ready=True, trading_day=event["day"],
                                      generation=self._generation, query_generation=event["query_generation"],
                                      position_generation=event["position_generation"],
                                      profit_algorithm=event["profit_algorithm"],
                                      funding_generation=event["funding_generation"])
            self.native_status.update(position_discrepancies=event["position_discrepancies"],
                                      blocked_symbols=event["blocked_symbols"])
            data.update(trade_more_data=False)
            diff={"trade":{self._account_key:data}}
            if notices:
                diff["notify"]=notices
            self._diffs.append(diff)
        elif self._is_self_trade_pack(pack):
            if pack["aid"] == "qry_settlement_info":
                day = pack["trading_day"]
                try:
                    if type(day) is not int or len(str(day)) != 8:
                        raise ValueError("expected YYYYMMDD")
                    date(day // 10000, day // 100 % 100, day % 100)
                    if not self.native_status["ready"]:
                        raise Ctp2Error("native account is not ready")
                    self._session.query_statement(day)
                except (ValueError, RuntimeError) as exc:
                    self._settlement_info[day] = Ctp2Error(str(exc))
                return
            if pack["aid"] not in ("insert_order", "cancel_order"):
                raise Ctp2Error("unsupported TqCtp2 request: " + pack["aid"])
            if not self.native_status["ready"]:
                raise Ctp2Error("native account is not ready")
            if pack["aid"] == "insert_order":
                symbol = ctp_symbol(pack["exchange_id"] + "." + pack["instrument_id"])
                pack = dict(pack, instrument_id=symbol.split(".", 1)[1],
                            instrument_class=self._api._data["quotes"][symbol].ins_class)
            self._session.submit(json.dumps(pack, allow_nan=False))
            if pack["aid"] == "cancel_order" or pack["order_id"] not in self._known.get("orders", set()):
                self._notices.requested(pack)
        else:
            if pack.get("aid") == "set_chart":
                # Both K-line and tick charts use comma-separated ins_list.
                # Forward the original chart and any resize/cancellation unchanged.
                self._ensure_quotes(self._market.chart_symbols(pack))
            await self._md_tx.send(pack)

    def _ensure_quotes(self, symbols):
        new = sorted(symbols - self._quotes.keys())
        if new:
            # QuoteList merges this into the shared subscription. Never await
            # the first tick in the same task that has to forward it.
            self._quotes.update(zip(new, self._api.get_quote_list(new)))

    def _valuation_status(self, marks):
        self.native_status.update(valuation_ready=not marks["missing"],
                                  missing_quotes=marks["missing"],
                                  pending_trade_costs=marks["pending_trades"])

    async def _handle_recv_data(self, pack, chan):
        if pack.get("aid") == "rtn_data":
            data = pack.get("data", [])
            self._market.submit(data)
            self._diffs.extend(data)
        else:
            await self._api_rx.send(pack)

