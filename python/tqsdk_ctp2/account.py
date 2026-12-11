"""Public TqCtp2 account for an unmodified TqApi."""
import asyncio
import hashlib
import json
from datetime import date
from itertools import count

from tqsdk.tradeable.otg.tqaccount import TqAccount
from tqsdk.tradeable.tradeable import Tradeable

from .libraries import trader_library
from .symbols import ctp_symbol
from .snapshot import snapshot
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
    """Native CTP account. Passing it to TqApi starts the worker after TqAuth validation."""

    def __init__(self, account_id, password, front_broker, front_url=None, app_id=None, auth_code=None,
                 *, front_addr=None, library_path=None, production_mode=True, timeout=45, user_product_info=""):
        if front_url is None and front_addr is None:
            raise TypeError("front_url or front_addr is required")
        if front_url is not None and front_addr is not None:
            raise TypeError("pass only one of front_url and front_addr")
        if app_id is None or auth_code is None:
            raise TypeError("app_id and auth_code are required")
        from ._native import normalize_fronts
        fronts = tuple(normalize_fronts(front_addr if front_addr is not None else front_url))
        # Keep the account key used by existing single-front configurations.
        self._front = fronts[0] if len(fronts) == 1 else fronts
        self._config = (fronts, front_broker, account_id, password, app_id, auth_code)
        if not isinstance(user_product_info, str):
            raise TypeError("user_product_info must be a string")
        if not user_product_info.partition("\0")[0].isascii():
            raise ValueError("user_product_info must be ASCII")
        self._user_product_info = user_product_info
        self._library_path = library_path
        self._production = production_mode
        self._timeout = timeout
        self._running = False
        self.native_status = {"phase": "configured", "ready": False, "generation": 0}
        super().__init__(front_broker, account_id, password, front_broker=front_broker, front_url=fronts[0])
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
    def _account_name(self):
        return self._account_id

    def _get_account_key(self):
        endpoints = self._front if isinstance(self._front, str) else sorted(self._front)
        return hashlib.sha256(json.dumps(["TqCtp2", self._broker_id, self._account_id, endpoints]).encode()).hexdigest()

    def request_refresh(self):
        """Schedule or coalesce a full broker query. Inspect native_status.query_generation after wait_update."""
        if not self._running or not self.native_status["ready"]:
            raise Ctp2Error("native account is not ready")
        self._session.request_refresh()

    def _open(self):
        from ._native import NativeSession
        return NativeSession(*self._config, trader_library(self._library_path), self._production, self._timeout,
                             user_product_info=self._user_product_info)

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
        self.native_status = {"phase":"starting","ready":False,"generation":0}
        from .api_queries import bind_query_methods
        session = reader = bindings = None
        try:
            session = self._session = self._open()
            bindings = bind_query_methods(api)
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
                    await asyncio.to_thread(session.close)
                if reader is not None:
                    await api._cancel_task(reader)
            finally:
                if bindings is not None:
                    bindings.release()
                for future in self._query_waiters.values():
                    if not future.done():
                        future.set_result({"error": "CTP session closed during query"})
                self._query_waiters.clear()
                self._session=None
                self._running=False
                self.native_status["ready"]=False
                if self.native_status["phase"]!="error":self.native_status["phase"]="closed"

    async def _handle_req_data(self, pack):
        if "_ctp2_event" in pack:
            event=pack["_ctp2_event"]
            kind=event["kind"]
            if kind=="error":
                self.native_status.update(phase="error",ready=False, last_error=event["reason"])
                raise Ctp2Error(event["reason"])
            if kind=="phase":
                self.native_status["phase"]=event["phase"]
                return
            if kind=="command_notice":
                self.native_status["last_command_error"] = event["reason"]
                self._diffs.append({"notify":self._notices.command_notice(event)})
                return
            if kind!="snapshot":raise Ctp2Error("unexpected native event")
            if event["generation"] <= self._generation:return
            data, wanted=snapshot(event)
            notices=self._notices.collect(event,data)
            for table, old in self._known.items():
                for missing in old-data[table].keys():data[table][missing]=None
            self._known={k:{s for s,row in v.items() if row is not None} for k,v in data.items()}
            new=sorted(wanted-self._quotes.keys())
            if new:
                # Never await the first tick inside the account pump.
                self._quotes.update(zip(new,self._api.get_quote_list(new)))
            self._generation=event["generation"]
            self.native_status.update(phase="ready",ready=True,trading_day=event["day"],generation=self._generation,query_generation=event["query_generation"])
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
            await self._md_tx.send(pack)

    async def _handle_recv_data(self, pack, chan):
        if pack.get("aid") == "rtn_data":
            self._diffs.extend(pack.get("data",[]))
        else:
            await self._api_rx.send(pack)

