"""Per-instance TqSdk 3.10.6 adapter. Own one outstanding peek on each side."""
import asyncio
import json
import threading
from itertools import count

from tqsdk import TqApi, TqChan, __version__

from .account import Ctp2Error
from .depth import _depth_delta

_UP = object()
_WAKE = object()
_END = object()


def synchronous(api):
    if not isinstance(api, TqApi) or __version__ != "3.10.6":
        raise Ctp2Error("independent MD requires TqSdk 3.10.6")
    if api._is_slave or api._backtest or api._loop.is_closed() or api._loop.is_running():
        raise Ctp2Error("call independent MD methods between wait_update calls on the live primary API")


class MdBridge:
    @classmethod
    def get(cls, api):
        synchronous(api)
        bridge = vars(api).get("_ctp2_md_bridge")
        if bridge is None:
            if not (isinstance(api._send_chan, TqChan) and isinstance(api._recv_chan, TqChan)
                    and type(api._pending_peek) is bool):
                raise Ctp2Error("incompatible TqApi channels")
            bridge = cls(api)
            api._ctp2_md_bridge = bridge
        bridge.check()
        return bridge

    def __init__(self, api):
        from ._native import NativeMdHub
        self.api = api
        self.owner = threading.get_ident()
        self.next_id = count(1)
        self.views = {}
        self.hub = NativeMdHub()
        self.failure = None
        self.tx, self.rx = api._send_chan, api._recv_chan
        self.inbox, self.out = TqChan(api), TqChan(api)
        # A previous timed-out wait_update can leave both peeks outstanding.
        self.up = self.down = api._pending_peek
        self.task = api.create_task(self._run())
        api._send_chan, api._recv_chan = self.inbox, self.out

    def check(self):
        synchronous(self.api)
        if self.owner != threading.get_ident() or self.task.done():
            raise Ctp2Error("MD bridge is closed or owned by another thread")
        if self.failure:
            raise Ctp2Error(self.failure)

    def remove(self, view):
        # Keep the SDK-facing bridge installed. An upstream reply can still be in flight.
        vid = view._id
        self.hub.unregister(vid)
        self.views.pop(vid)
        if view._versions:
            rows = {sym: dict(state="unsubscribed", revision=rev, last_error="")
                    for sym, rev in view._versions.items()}
            self.inbox.send_nowait((_END, {"ctp2_md": {view._kind: {str(vid): rows}}}))
        view._reset("detached")

    async def _receive(self):
        async for packet in self.rx:
            self.inbox.send_nowait((_UP, packet))

    async def _reader(self):
        try:
            while await asyncio.to_thread(self.hub.recv_ready):
                self.inbox.send_nowait(_WAKE)
        except asyncio.CancelledError:
            raise
        except Exception as exc:
            self.failure = f"MD reader failed: {type(exc).__name__}"
            self.inbox.send_nowait(_WAKE)

    def _drain(self):
        rows = {}
        try:
            packet = json.loads(self.hub.drain())
            for key, changes in packet.items():
                view = self.views.get(int(key))
                if view is None:
                    continue
                for sym, fields in changes.items():
                    if fields["revision"] != view._versions.get(sym):
                        continue
                    if sym not in view._requested and fields.get("state") != "unsubscribed":
                        continue
                    row = _depth_delta(view._refs.get(sym), fields)
                    rows.setdefault(view._kind, {}).setdefault(key, {})[sym] = row
        except Exception as exc:
            self.failure = f"MD drain failed: {type(exc).__name__}"
        if self.failure:
            for key, view in self.views.items():
                for sym in view._requested:
                    rows.setdefault(view._kind, {}).setdefault(str(key), {})[sym] = dict(
                        revision=view._versions[sym], state="error", last_error=self.failure)
        return rows

    async def _run(self):
        receiver = self.api.create_task(self._receive())
        reader = self.api.create_task(self._reader())
        dirty = False
        data = []
        try:
            async for msg in self.inbox:
                if msg is _WAKE:
                    dirty = True
                elif isinstance(msg, tuple) and msg[0] is _END:
                    data.append(msg[1])
                elif isinstance(msg, tuple) and msg[0] is _UP:
                    self.up = False
                    data.extend(msg[1]["data"])
                elif msg["aid"] == "peek_message":
                    self.down = True
                else:
                    self.tx.send_nowait(msg)
                if not self.down:
                    continue
                if not self.up and not data:
                    self.tx.send_nowait({"aid": "peek_message"})
                    self.up = True
                if dirty:
                    rows = self._drain()
                    if rows:
                        data.append({"ctp2_md": rows})
                    dirty = False
                if data:
                    self.out.send_nowait({"aid": "rtn_data", "data": data})
                    self.down = False
                    data = []
        finally:
            self.hub.request_stop()
            try:
                await self.api._cancel_tasks(reader, receiver)
            finally:
                await asyncio.to_thread(self.hub.close)
                for view in self.views.values():
                    view._reset("closed")
                self.views.clear()
                if vars(self.api).get("_ctp2_md_bridge") is self:
                    del self.api._ctp2_md_bridge
