"""Select account quotes without holding up the shared TqSdk data stream."""
import json
import math
from datetime import datetime, timedelta, timezone

_CST = timezone(timedelta(hours=8))
_EPOCH = datetime(1970, 1, 1, tzinfo=timezone.utc)


def _timestamp_us(value):
    try:
        if not isinstance(value, str) or len(value) < 19:
            return None
        local = datetime.fromisoformat(value)
        if local.tzinfo is None:
            local = local.replace(tzinfo=_CST)
        return (local - _EPOCH) // timedelta(microseconds=1)
    except (ValueError, OverflowError):
        return None


def _valid_time(stamp, day):
    # TqSdk quote timestamps are local China time. Outside the daytime
    # validation window the calendar date may differ from the trading day.
    try:
        local = datetime.fromisoformat(stamp)
    except (TypeError, ValueError):
        return False
    return not 9 <= local.hour <= 15 or local.strftime("%Y%m%d") == day


class MarketBridge:
    def __init__(self, session, *, timed=False):
        self.session = session
        self.timed = timed
        self._pending_time = {}
        self.tracked = set()
        self.metadata = {}
        self.invalid_time = set()
        self.day = None

    @staticmethod
    def chart_symbols(pack):
        if pack.get("aid") != "set_chart":
            return set()
        return {s.strip() for s in (pack.get("ins_list") or "").split(",") if s.strip()}

    def _send(self, quotes):
        if quotes:
            self.session.feed_market(json.dumps(quotes, allow_nan=False))

    def _quote(self, symbol, fields):
        if fields is None:
            self._pending_time.pop(symbol, None)
            self.invalid_time.discard(symbol)
            return {"reset": True}
        if self.timed:
            # Do not compare or replace prices here. A timestamp-only fragment
            # can timestamp a following price, never the previous price.
            if "datetime" in fields:
                if fields["datetime"] == "":
                    self._pending_time.pop(symbol, None)  # Static metadata before the first tick.
                else:
                    self._pending_time[symbol] = _timestamp_us(fields["datetime"])
            delta = {}
            if fields.get("ins_class"):
                delta["ins_class"] = fields["ins_class"]
            for key in ("volume_multiple", "pre_settlement", "last_price"):
                value = fields.get(key)
                if type(value) in (int, float) and math.isfinite(value):
                    delta[key] = value
            # Settlement metadata can arrive separately. Preserve its date
            # for validation without consuming a timestamp for a later price.
            stamp = self._pending_time.get(symbol)
            if stamp is not None and ("last_price" in delta or "pre_settlement" in delta):
                delta["timestamp_us"] = stamp
            elif symbol in self._pending_time and stamp is None:
                delta.pop("pre_settlement", None)
            if "last_price" in fields:
                self._pending_time.pop(symbol, None)
            return delta
        stamp = fields.get("datetime")
        if stamp:
            if _valid_time(stamp, self.day):
                self.invalid_time.discard(symbol)
            else:
                self.invalid_time.add(symbol)
        values = self.metadata.setdefault(symbol, {})
        old = values.copy()
        if fields.get("ins_class"):
            values["ins_class"] = fields["ins_class"]
        for key in ("pre_settlement", "volume_multiple"):
            if key == "pre_settlement" and symbol in self.invalid_time:
                continue
            value = fields.get(key)
            if isinstance(value, (int, float)) and 0 < value < 1e20:
                values[key] = value
        price = fields.get("last_price")
        if symbol not in self.invalid_time and isinstance(price, (int, float)) and abs(price) < 1e20:
            return dict(values, last_price=price)
        return values.copy() if old != values else {}

    def watch(self, symbols, refs, day):
        self.day = day
        # A chart or strategy may already have supplied the quote before
        # this account acquired a position. Seed only newly tracked symbols.
        new = (symbols & refs.keys()) - self.tracked
        self.tracked.update(new)
        self._send({sym: self._quote(sym, refs[sym]) for sym in new})

    def submit(self, data):
        updates = {}
        for diff in data:
            for notice in (diff.get("notify") or {}).values():
                if notice and notice.get("conn_id") == "md" and notice.get("code") in (2019112902, 2019112911):
                    self.invalid_time.clear()
                    self._pending_time.clear()
                    updates = {sym: {"reset": True} for sym in self.tracked}
            for symbol, fields in (diff.get("quotes") or {}).items():
                if symbol not in self.tracked:
                    continue
                delta = self._quote(symbol, fields)
                if fields is None:
                    updates[symbol] = delta
                elif delta:
                    updates.setdefault(symbol, {}).update(delta)
            if self.timed and updates:
                # Preserve multiple out-of-order candidates in a single rtn_data.
                self._send(updates)
                updates = {}
        self._send(updates)
