"""Account-independent CTP market data for a live TqApi."""
import asyncio
import json
import math
import os
import time
from datetime import date, datetime, timedelta, timezone
from functools import lru_cache
from http.client import HTTPException
from pathlib import Path
from types import MappingProxyType, SimpleNamespace
from urllib.request import urlopen
from uuid import uuid4

from tqsdk import TqTimeoutError
from tqsdk.diff import _get_obj

from .account import Ctp2Error
from .depth import Depth, _ensure, _subscription_deadline, _symbols
from .libraries import md_library
from .md_bridge import MdBridge, synchronous

_RULES = dict(SHFE="split", INE="split", CZCE="natural", DCE="trading",
              GFEX="trading", CFFEX="split")
_CST = timezone(timedelta(hours=8))
_HOLIDAY_URL = "https://files.shinnytech.com/shinny_chinese_holiday.json"


def _number(v, name, low, high):
    if type(v) not in (int, float) or not math.isfinite(v) or not low <= v <= high:
        raise ValueError(f"invalid {name}")
    return v


def _seconds(text):
    h, m, s = (int(x) for x in text.split(":"))
    if not (0 <= h < 48 and 0 <= m < 60 and 0 <= s < 60):
        raise ValueError("invalid trading time")
    return h * 3600 + m * 60 + s


def _periods(quote, key):
    periods = []
    for start, end in quote.trading_time.get(key, []):
        a, b = _seconds(start), _seconds(end)
        periods.append((a, b if b >= a else b + 86400))
    return periods


def _date(value):
    return datetime.strptime(str(value), "%Y%m%d").date()


@lru_cache(maxsize=1)
def _night_calendar(url, today):
    """Build the shared night-open -> trading-day map for one Shanghai date."""
    try:
        with urlopen(url, timeout=30) as response:
            rows = json.load(response)
        if not isinstance(rows, list) or not rows:
            raise ValueError("expected a non-empty list of holiday dates")
        holidays = {date.fromisoformat(day) for day in rows}
    except (OSError, HTTPException, TypeError, ValueError) as exc:
        raise Ctp2Error("cannot load CTP holiday calendar, check TQ_CHINESE_HOLIDAY_URL") from exc

    # The holiday file covers whole years. Never project past the last year.
    start = max(date(min(holidays).year, 1, 1), today - timedelta(days=14))
    end = date(max(holidays).year, 12, 31)
    sessions = {}
    while start < end:
        # Only a regular Friday can bridge a weekend. Never skip over a
        # holiday to reach the next trading day, even when it falls on Monday.
        if start.weekday() < 5 and start not in holidays:
            day = start + timedelta(days=3 if start.weekday() == 4 else 1)
            if day <= end and day not in holidays:
                sessions[start.strftime("%Y%m%d")] = day.strftime("%Y%m%d")
        start += timedelta(days=1)
    return sessions


def _load_calendar():
    url = os.getenv("TQ_CHINESE_HOLIDAY_URL", _HOLIDAY_URL)
    return _night_calendar(url, datetime.now(_CST).date())


def _ensure_calendar(bridge, deadline):
    if hasattr(bridge, "calendar"):
        return
    api = bridge.api
    job = api._loop.create_task(asyncio.to_thread(_load_calendar))
    try:
        while not job.done():
            left = deadline - time.monotonic()
            if left <= 0:
                raise TqTimeoutError("CTP night calendar timed out")
            api.wait_update(deadline=time.time() + min(left, .05), _task=job)
        bridge.calendar = job.result()
    finally:
        job.cancel()


class _View:
    def __init__(self, name):
        if not isinstance(name, str) or not name.strip() or not name.isprintable():
            raise ValueError("MD name must be non-empty printable text")
        self._name = name
        self._reset("configured")

    @property
    def name(self):
        return self._name

    def _reset(self, phase):
        self._phase = phase
        self._id = self._bridge = None
        self._versions = {}
        self._requested = set()
        self._refs = {}

    def _active(self):
        if self._bridge is None:
            raise Ctp2Error("attach this market data view to a TqApi first")
        self._bridge.check()
        return self._bridge

    @property
    def native_status(self):
        if self._bridge is None:
            return {"phase": self._phase, "ready": False}
        return json.loads(self._bridge.hub.status(self._id))

    def _bind(self, bridge, vid):
        self._bridge, self._id = bridge, vid
        self._mount = uuid4().hex
        bridge.views[vid] = self

    def _cursor(self, symbol, after, limit):
        if type(limit) is not int or not 1 <= limit <= 2048:
            raise ValueError("limit must be an integer between 1 and 2048")
        key = (self._mount, symbol, self._versions.get(symbol))
        if after is not None and (not isinstance(after, tuple) or len(after) != 4
                                  or after[:-1] != key or type(after[-1]) is not int or after[-1] < 0):
            raise ValueError("invalid or stale cursor")
        return key, after[-1] if after is not None else None

    @staticmethod
    def _page(key, data):
        return SimpleNamespace(rows=[SimpleNamespace(**row) for row in data["rows"]],
                               next_cursor=key + (data["next"],), lost=data["lost"], latest=data["latest"])

    def get_depth(self, symbol):
        """Read the live reference for a previously requested symbol."""
        return self._refs[_symbols(symbol)[0]]

    def _change(self, rows, subscribe):
        if not rows:
            return
        bridge = self._bridge
        bridge.hub.change(self._id, json.dumps(rows, allow_nan=False), subscribe)
        if subscribe:
            self._versions.update((s, row["revision"]) for s, row in rows.items())
            self._requested.update(rows)
        else:
            self._requested.difference_update(rows)

    def _ready(self, sym, status, wait_for):
        depth = self._refs[sym]
        current = depth.revision == self._versions[sym]
        if current and depth.state == "error":
            raise Ctp2Error(f"{self.name} {sym}: {depth.last_error}")
        if self._kind == "sources" and status["phase"] == "error":
            raise Ctp2Error(status["last_error"])
        if not (current and status["ready"]):
            return False
        live = depth.state == "live" and depth.seq > 0
        if self._kind == "sources":
            return depth.epoch == status["epoch"] and (
                live or (wait_for == "ack" and depth.state == "subscribed"))
        stream = status["symbols"].get(sym, {})
        if stream.get("revision") != depth.revision:
            return False
        if wait_for == "ack":
            return depth.state != "pending" and bool(stream["acknowledged_sources"])
        return live and stream["state"] == "live"

    def sub_market_data(self, symbols, *, timeout=30, wait_for="first_frame"):
        """Wait for a live snapshot or, with wait_for="ack", one source ACK per contract."""
        bridge = self._active()
        api = bridge.api
        deadline = _subscription_deadline(timeout, wait_for)
        ordered = _symbols(symbols)
        unique = list(dict.fromkeys(ordered))
        new = [s for s in unique if s not in self._requested]
        if new:
            _ensure(api, new, deadline)
            if any(s._calendar is None for s in self._sources) and any(
                    _periods(api._data["quotes"][sym], "night") for sym in new):
                _ensure_calendar(bridge, deadline)
        rows = {}
        prototypes = {}
        for symbol in new:
            quote = api._data["quotes"][symbol]
            specs = {str(src._id): src._spec(symbol, quote) for src in self._sources}
            # Amount conventions can differ between fronts. Timestamps always
            # retain UpdateMillisec, including zero.
            verified = all(spec["verified"] for spec in specs.values())
            for spec in specs.values():
                spec["verified"] = verified
            rows[symbol] = {"revision": next(bridge.next_id), "specs": specs}
            prototypes[symbol] = Depth(symbol, quote)
        if new and time.monotonic() >= deadline:
            raise TqTimeoutError("CTP contract setup timed out")
        # The hub validates the entire request before changing any route.
        # Install references only after acceptance, before the first API pump.
        self._change(rows, True)
        guard = api._loop.create_future()
        try:
            for symbol, prototype in prototypes.items():
                path = ["ctp2_md", self._kind, str(self._id), symbol]
                self._refs[symbol] = _get_obj(api._data, path, prototype)
            while True:
                bridge.check()
                status = self.native_status
                pending = [s for s in unique if not self._ready(s, status, wait_for)]
                if not pending:
                    refs = [self._refs[s] for s in ordered]
                    return refs[0] if isinstance(symbols, str) else refs
                left = deadline - time.monotonic()
                if left <= 0:
                    issues = {s: status.get("symbols", {}).get(s, {}).get("last_issue") for s in pending}
                    target = "subscription ack" if wait_for == "ack" else "first frame"
                    raise TqTimeoutError(f"{self.name} {target} timed out: {issues}")
                api.wait_update(deadline=time.time() + min(left, 0.25), _task=guard)
        except BaseException:
            if self._bridge:
                self._change(rows, False)
            raise
        finally:
            guard.cancel()

    def unsub_market_data(self, symbols):
        """Release this view's interest, retaining any other consumers."""
        self._active()
        self._change({s: {"revision": self._versions[s]} for s in _symbols(symbols)
                      if s in self._requested}, False)
        if self._kind == "sources":
            self._release_unused()

    def _unsubscribe_all(self):
        if self._requested:
            self._change({s: {"revision": self._versions[s]} for s in self._requested}, False)


class TqCtpMd(_View):
    """An independent MdApi connection. Multiple fronts belong to one connection."""
    _kind = "sources"

    def __init__(self, account_id, password, front_broker, md_front_url, *, name,
                 md_library_path=None, flow_path=None, production_mode=True,
                 timeout=45, user_product_info="", night_sessions=None, date_rules=None,
                 time_resolution=None, amount_mode=None, capture_capacity=0):
        from ._native import normalize_fronts
        super().__init__(name)
        fronts = tuple(normalize_fronts(md_front_url))
        # Some public market-data fronts accept a blank password.
        for field, cap, required in ((account_id, 12, True), (password, 40, False), (front_broker, 10, True)):
            if (not isinstance(field, str) or (required and not field) or not field.isascii()
                    or "\0" in field or len(field) > cap):
                raise ValueError("invalid CTP MD credential field length or encoding")
        if not isinstance(user_product_info, str) or not user_product_info.isascii():
            raise ValueError("user_product_info must be ASCII")
        if type(production_mode) is not bool:
            raise TypeError("production_mode must be bool")
        _number(timeout, "timeout", 1, 55)
        if type(capture_capacity) is not int or not 0 <= capture_capacity <= 65536:
            raise ValueError("capture_capacity must be an integer between 0 and 65536")
        for path in (flow_path, md_library_path):
            if path is not None and (not os.fspath(path) or "\0" in os.fspath(path)):
                raise ValueError("expected a non-empty path")
        flow = None if flow_path is None else str(Path(flow_path).expanduser().resolve())
        self._credentials = (front_broker, account_id, password)
        self.config = MappingProxyType(dict(md_front_url=fronts, md_library_path=md_library_path,
                                           flow_path=flow, production_mode=production_mode,
                                           timeout=timeout, user_product_info=user_product_info,
                                           capture_capacity=capture_capacity))
        self._dates = {**_RULES, **(date_rules or {})}
        if self._dates.keys() != _RULES.keys() or not set(self._dates.values()) <= {"split", "natural", "trading"}:
            raise ValueError("invalid MD date_rules")
        self._calendar = None
        if night_sessions is not None:
            self._calendar = {}
            for key, value in night_sessions.items():
                start, day = _date(key), _date(value)
                if start >= day:
                    raise ValueError("night session must precede its trading day")
                self._calendar[start.strftime("%Y%m%d")] = day.strftime("%Y%m%d")
        if time_resolution not in (None, "millisecond"):
            raise ValueError("CTP time_resolution is fixed at millisecond")
        if amount_mode not in (None, "diagnostic", "verified"):
            raise ValueError("invalid amount_mode")
        self._amount = amount_mode

    def _reset(self, phase):
        super()._reset(phase)
        self._group = None
        self._explicit = False

    @property
    def _sources(self):
        return (self,)

    def _spec(self, symbol, quote):
        exchange = symbol.split(".")[0]
        night = _periods(quote, "night")
        sessions = self._calendar
        if sessions is None:
            sessions = self._bridge.calendar if night else {}
        return dict(tick=quote.price_tick, day=_periods(quote, "day"), night=night,
                    date_rule=self._dates[exchange], sessions=sessions,
                    calendar_version="explicit" if self._calendar is not None else "tqsdk",
                    verified=(exchange != "CZCE" if self._amount is None else self._amount == "verified"))

    def _open(self, bridge):
        if self._bridge is bridge:
            return
        vid = next(bridge.next_id)
        cfg = self.config
        bridge.hub.register_source(vid, self.name, cfg["md_front_url"], *self._credentials,
                                   md_library(cfg["md_library_path"]), cfg["production_mode"],
                                   cfg["timeout"], cfg["user_product_info"], cfg["flow_path"],
                                   cfg["capture_capacity"])
        self._bind(bridge, vid)

    def read_frames(self, *, after=None, limit=100):
        """Read a bounded page of valid wire snapshots before display coalescing."""
        bridge = self._active()
        if not self.config["capture_capacity"]:
            raise Ctp2Error("set capture_capacity on TqCtpMd to record frames")
        key, cursor = self._cursor(None, after, limit)
        return self._page(key, json.loads(bridge.hub.frames(self._id, cursor or 0, limit)))

    def attach(self, api):
        """Attach after TqApi initialization. No trading connection is opened."""
        _validate(api, [self])
        self._open(MdBridge.get(api))
        self._explicit = True
        return self

    def _release_unused(self):
        if not (self._explicit or self._group or self._requested):
            self._bridge.remove(self)

    def detach(self):
        if self._bridge:
            self._active()
            self._unsubscribe_all()
            self._explicit = False
            self._release_unused()


def _validate(api, sources, group=None):
    synchronous(api)
    bridge = vars(api).get("_ctp2_md_bridge")
    existing = list(bridge.views.values()) if bridge else []
    paths = {acct.config["flow_path"] for acct in api._account._account_list
             if getattr(acct, "md_front_url", None) and hasattr(acct, "config")}
    for view in existing:
        if isinstance(view, TqCtpMd) and view not in sources:
            paths.add(view.config["flow_path"])
    for view in [*sources, *([group] if group else [])]:
        if view._bridge and view._bridge.api is not api:
            raise Ctp2Error("market data view already attached to another API")
        if any(v is not view and v._kind == view._kind and v.name == view.name for v in existing):
            raise ValueError(f"duplicate market data name: {view.name}")
        if isinstance(view, TqCtpMd):
            if group and view._group and view._group is not group:
                raise Ctp2Error("market data source already belongs to another group")
            root = view.config["flow_path"]
            if root and root in paths:
                raise ValueError("each MD connection needs a distinct flow_path")
            paths.add(root)


class TqMdGroup(_View):
    """First admissible CTP snapshot per contract, with independent arrival-time statistics."""
    _kind = "groups"

    def __init__(self, sources, *, name, profile="l1", match_window_ms=100, tie_us=0):
        super().__init__(name)
        self._sources = tuple(sources)
        if (len(self._sources) < 2 or not all(isinstance(s, TqCtpMd) for s in self._sources)
                or len(set(s.name for s in self._sources)) != len(self._sources)):
            raise ValueError("a group needs at least two distinct named TqCtpMd sources")
        if profile not in ("l1", "l5"):
            raise ValueError("profile must be l1 or l5")
        self.profile = profile
        self.match_window_ms = _number(match_window_ms, "match_window_ms", 0.001, 60000)
        self.tie_us = _number(tie_us, "tie_us", 0, 60_000_000)

    @property
    def sources(self):
        return self._sources

    def attach(self, api):
        _validate(api, self.sources, self)
        bridge = MdBridge.get(api)
        if self._bridge:
            return self
        created = []
        try:
            for s in self.sources:
                if not s._bridge:
                    s._open(bridge)
                    created.append(s)
            vid = next(bridge.next_id)
            bridge.hub.register_group(vid, [s._id for s in self.sources],
                                      round(self.match_window_ms * 1e6), round(self.tie_us * 1000),
                                      self.profile == "l5")
            self._bind(bridge, vid)
            for s in self.sources:
                s._group = self
        except BaseException:
            for s in created:
                bridge.remove(s)
            raise
        return self

    def detach(self):
        if self._bridge:
            self._active()
            self._unsubscribe_all()
            self._bridge.remove(self)
            for s in self.sources:
                s._group = None
                s._release_unused()

    def get_latency_stats(self, symbol, *, window=300):
        bridge = self._active()
        if type(window) is not int or not 1 <= window <= 300:
            raise ValueError("window must be an integer between 1 and 300 seconds")
        return json.loads(bridge.hub.report(self._id, _symbols(symbol)[0], window, 0))

    def read_slices(self, symbol, *, after=None, limit=100):
        """Read settled slices without consuming another reader's cursor."""
        bridge = self._active()
        symbol = _symbols(symbol)[0]
        if symbol not in self._requested:
            raise Ctp2Error("inactive group subscription")
        key, cursor = self._cursor(symbol, after, limit)
        return self._page(key, json.loads(bridge.hub.report(self._id, symbol, 0, limit, cursor)))
