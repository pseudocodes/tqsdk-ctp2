"""Translate whole, successful CTP query batches into TqSdk business objects."""
from datetime import datetime, timedelta, timezone

NAN = float("nan")
OFFSETS = {"0": "OPEN", "1": "CLOSE", "2": "CLOSE", "3": "CLOSETODAY", "4": "CLOSE",
           "5": "CLOSE", "6": "CLOSE"}

def amount(row, field):
    x = row.get(field)
    return NAN if x is None else float(x)

def timestamp(date, tm):
    try:
        t = datetime.strptime(date + tm, "%Y%m%d%H:%M:%S")
        return int(t.replace(tzinfo=timezone(timedelta(hours=8))).timestamp()) * 10**9
    except (TypeError, ValueError):
        return 0

def mark_diff(marks):
    # serde_json writes non-finite floats as null. For numeric fields TqSdk
    # needs NaN: None is a key deletion and would break a live reference.
    return {
        table: {
            key: {k: NAN if v is None else v for k, v in fields.items()}
            for key, fields in marks[table].items()
        }
        for table in ("positions", "accounts")
    }


def empty_position(symbol):
    exchange, instrument = symbol.split(".", 1)
    p = {"exchange_id": exchange, "instrument_id": instrument}
    for side in ("long", "short"):
        for part in ("today", "his"):
            p[f"pos_{side}_{part}"] = 0
            p[f"volume_{side}_{part}"] = 0
            p[f"volume_{side}_frozen_{part}"] = 0
        for suffix in ("", "_yd", "_frozen"):
            p[f"volume_{side}{suffix}"] = 0
        for field in ("open_price", "position_price"):
            p[f"{field}_{side}"] = 0.0
        for field in ("open_cost", "position_cost", "margin", "position_profit",
                      "float_profit", "market_value"):
            p[f"{field}_{side}"] = 0.0
    for field in ("margin", "position_profit", "float_profit", "market_value"):
        p[field] = 0.0
    return p


def snapshot(data):
    pos, accounts, orders, trades, sys_ids, wanted = {}, {}, {}, {}, {}, set()
    marks = data.get("marks")
    for r in data["funds"]:
        currency = r["currency"] or "CNY"
        a = {k: amount(r, k) for k in r if k != "currency"}
        a["currency"] = currency
        a.setdefault("static_balance", a["pre_balance"] + a["deposit"] - a["withdraw"])
        a.update(balance=a["ctp_balance"], available=a["ctp_available"])
        a["ctp_balance"] += a["market_value"]
        a["risk_ratio"] = a["margin"] / a["balance"] if a["balance"] > 0 else NAN
        if currency in accounts:
            raise ValueError("multiple CTP funding rows for one currency require reconciliation")
        accounts[currency] = a
    for r in data["positions"]:
        exchange, instrument = r["exchange"], r["instrument"]
        if not exchange or not instrument:
            raise ValueError("CTP position has no canonical symbol")
        symbol = exchange + "." + instrument
        qty, today = r["quantity"], r["today"]
        if not 0 <= today <= qty:
            raise ValueError("invalid CTP position quantity")
        if qty:
            wanted.add(symbol)
        if marks:
            continue
        # Standalone query translation has no native book or live prices.
        side = {"2": "long", "3": "short"}.get(r["direction"])
        if side is None:
            raise ValueError("unsupported CTP net-position direction")
        if symbol not in pos:
            pos[symbol] = empty_position(symbol)
        p = pos[symbol]
        split = exchange in ("SHFE", "INE")
        if split:
            today = qty if r["date"] == "1" else 0
        p[f"volume_{side}"] += qty
        for part, lots in (("today", today), ("his", qty - today)):
            p[f"volume_{side}_{part}"] += lots
            p[f"pos_{side}_{part}"] += lots
        if qty:
            for field in ("margin", "position_profit"):
                value = amount(r, field)
                p[f"{field}_{side}"] += value
                p[field] += value
            if not split or r["date"] == "1":
                for field in ("open_cost", "position_cost"):
                    p[f"{field}_{side}"] += amount(r, field)
    for symbol, lots in data.get("live", {}).items():
        if any(lots):
            wanted.add(symbol)
    if marks:
        # Live lots, query financials and the four investment groups are
        # projected by the native writer. Do not overwrite them with raw rows.
        delta = mark_diff(marks)
        pos = delta["positions"]
        for symbol, values in pos.items():
            values["exchange_id"], values["instrument_id"] = symbol.split(".", 1)
        for currency, values in delta["accounts"].items():
            accounts[currency].update(values)
    for r in data["orders"]:
        sysid=r["sys_id"]
        key=r.get("id") or f'{r["front"]}|{r["session"]}|{r["reference"]}'
        if sysid:sys_ids[(r["exchange"],sysid)]=key
        # CTP 0 all traded, 2 partial/no longer queueing, 4 no-trade/not queueing, 5 canceled.
        status="FINISHED" if r["status"] in {"0","2","4","5"} else "ALIVE"
        orders[key]={"order_id":key,"exchange_order_id":sysid,"exchange_id":r["exchange"],
                     "instrument_id":r["instrument"],"direction":"BUY" if r["direction"]=="0" else "SELL",
                     "offset":OFFSETS.get(r["offset"],""),"volume_orign":r["volume"],
                     "offset_leg2":OFFSETS.get(r.get("offset2"),""), "is_swap_order":bool(r.get("swap", False)),
                     "volume_left":r["volume"]-r["traded"],"status":status,"last_msg":r["msg"],
                     "price_type":{"1":"ANY","2":"LIMIT","3":"BEST","G":"FIVELEVEL"}.get(r["price_type"],""),
                     "time_condition":{"1":"IOC","2":"GFS","3":"GFD","4":"GTD","5":"GTC","6":"GFA"}.get(r["time_condition"],""),
                     "volume_condition":{"1":"ANY","2":"MIN","3":"ALL"}.get(r["volume_condition"],""),
                     "insert_date_time":timestamp(r["date"],r["time"]),"limit_price":amount(r,"price") if r["price_type"] == "2" else NAN}
        if status=="ALIVE":wanted.add(r["exchange"]+"."+r["instrument"])
    for r in data["trades"]:
        exchange=r["exchange"]
        key="|".join((data["day"],exchange,r["trade"],r["sys_id"],r["direction"],r["instrument"]))
        trade={"order_id":sys_ids.get((exchange,r["sys_id"]),""),"trade_id":key,
               "exchange_trade_id":r["trade"],"exchange_id":exchange,"instrument_id":r["instrument"],
               "direction":"BUY" if r["direction"]=="0" else "SELL","offset":OFFSETS.get(r["offset"],""),
               "price":amount(r,"price"),"volume":r["volume"],"trade_date_time":timestamp(r["date"],r["time"])}
        if key in trades and trades[key]!=trade:raise ValueError("conflicting CTP trade identity")
        trades[key]=trade
    return {"accounts":accounts,"positions":pos,"orders":orders,"trades":trades},wanted

