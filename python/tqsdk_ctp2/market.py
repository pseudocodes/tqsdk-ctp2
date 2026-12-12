"""Select account quotes without holding up the shared TqSdk data stream."""
import json
from datetime import datetime


def _valid_time(stamp, day):
    # TqSdk quote timestamps are local China time. Outside the daytime
    # validation window the calendar date may differ from the trading day.
    try:
        local = datetime.fromisoformat(stamp)
    except (TypeError, ValueError):
        return False
    return not 9 <= local.hour <= 15 or local.strftime("%Y%m%d") == day


class MarketBridge:
    def __init__(self, session):
        self.session = session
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
            self.invalid_time.discard(symbol)
            return {"reset": True}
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
                    updates = {sym: {"reset": True} for sym in self.tracked}
            for symbol, fields in (diff.get("quotes") or {}).items():
                if symbol not in self.tracked:
                    continue
                delta = self._quote(symbol, fields)
                if fields is None:
                    updates[symbol] = delta
                elif delta:
                    updates.setdefault(symbol, {}).update(delta)
        self._send(updates)
