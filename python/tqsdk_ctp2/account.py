"""Public TqCtp2 account for an unmodified TqApi."""
import asyncio
import hashlib
import json

from tqsdk.tradeable.mixin import FutureMixin
from tqsdk.tradeable.tradeable import Tradeable

from .libraries import trader_library
from .snapshot import snapshot
from .notify import TradeNotifications


class Ctp2Error(RuntimeError):
    pass


class TqCtp2(Tradeable, FutureMixin):
    """Native CTP account. Passing it to TqApi starts the worker after TqAuth validation."""

    def __init__(self, account_id, password, front_broker, front_url, app_id, auth_code,
                 *, library_path=None, production_mode=True, timeout=45):
        self._account_id = account_id
        self._broker_id = front_broker
        self._front = front_url
        self._config = (front_url, front_broker, account_id, password, app_id, auth_code)
        self._library_path = library_path
        self._production = production_mode
        self._timeout = timeout
        self._running = False
        self.native_status = {"phase": "configured", "ready": False, "generation": 0}
        super().__init__()

    @property
    def _account_name(self):
        return self._account_id

    # An independent CTP provider uses the base Tradeable account declaration.
    # TqApi still performs TqAuth login and normal market-data authorization.

    def _get_account_key(self):
        return hashlib.sha256(json.dumps(["TqCtp2", self._broker_id, self._account_id, self._front]).encode()).hexdigest()

    def request_refresh(self):
        """Schedule or coalesce a full broker query. Inspect native_status.query_generation after wait_update."""
        if not self._running or not self.native_status["ready"]:
            raise Ctp2Error("native account is not ready")
        self._session.request_refresh()

    def _open(self):
        from ._native import NativeSession
        return NativeSession(*self._config, trader_library(self._library_path), self._production, self._timeout)

    async def _run(self, api, api_send_chan, api_recv_chan, md_send_chan, md_recv_chan):
        if self._running or getattr(api, "_backtest", None):
            raise Ctp2Error("TqCtp2 requires a single active live TqApi")
        self._api, self._md_tx, self._api_rx = api, md_send_chan, api_recv_chan
        self._running = True
        self._known = {}
        self._quotes = {}
        self._notices = TradeNotifications(self._account_id)
        self._generation = 0
        self.native_status = {"phase":"starting","ready":False,"generation":0}
        session = reader = None
        try:
            session = self._session = self._open()
            async def read_events():
                try:
                    while True:
                        raw = await asyncio.to_thread(session.recv)
                        if raw is None:
                            raise Ctp2Error("CTP worker closed unexpectedly")
                        event = json.loads(raw)
                        await api_send_chan.send({"aid":"_ctp2_event","_ctp2_event":event})
                        if event["kind"]=="error":
                            return
                except asyncio.CancelledError:
                    raise
                except Exception as exc:
                    await api_send_chan.send({"aid":"_ctp2_event","_ctp2_event":{"kind":"error","reason":type(exc).__name__}})
            reader=api.create_task(read_events())
            await super()._run(api,api_send_chan,api_recv_chan,md_send_chan,md_recv_chan)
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
            if pack["aid"] not in ("insert_order", "cancel_order"):
                raise Ctp2Error("unsupported TqCtp2 request: " + pack["aid"])
            if not self.native_status["ready"]:
                raise Ctp2Error("native account is not ready")
            if pack["aid"] == "insert_order":
                symbol = pack["exchange_id"] + "." + pack["instrument_id"]
                pack = dict(pack, instrument_class=self._api._data["quotes"][symbol].ins_class)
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

