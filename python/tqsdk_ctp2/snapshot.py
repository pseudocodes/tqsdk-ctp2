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

def snapshot(data):
    pos, accounts, orders, trades, sys_ids, wanted = {}, {}, {}, {}, {}, set()
    for r in data["funds"]:
        currency = r["currency"] or "CNY"
        a = {k: amount(r, k) for k in r if k != "currency"}
        a.update(currency=currency, static_balance=a["pre_balance"]+a["deposit"]-a["withdraw"],
                 balance=a["ctp_balance"]+a["market_value"], available=a["ctp_available"])
        a["risk_ratio"] = a["margin"]/a["balance"] if a["balance"] else NAN
        if currency in accounts:
            raise ValueError("multiple CTP funding rows for one currency require reconciliation")
        accounts[currency] = a
    for r in data["positions"]:
        exchange, instrument = r["exchange"], r["instrument"]
        if not exchange or not instrument:
            raise ValueError("CTP position has no canonical symbol")
        symbol = exchange+"."+instrument
        if symbol not in pos:
            p = pos[symbol] = {"exchange_id":exchange, "instrument_id":instrument}
            for side in ("long","short"):
                for f in ("pos_{}_today","pos_{}_his","volume_{}", "volume_{}_today",
                          "volume_{}_his","volume_{}_frozen","open_cost_{}","position_cost_{}",
                          "margin_{}","position_profit_{}"):
                    p[f.format(side)] = 0
        p=pos[symbol]
        side={"2":"long","3":"short"}.get(r["direction"])
        if side is None:
            raise ValueError("unsupported CTP net-position direction")
        n, td = r["quantity"], r["today"]
        if not 0 <= td <= n:
            raise ValueError("invalid CTP position quantity")
        if exchange in ("SHFE","INE") and r["date"] in ("1","2"):
            td = n if r["date"]=="1" else 0
        for k,v in [(f"pos_{side}_today",td),(f"pos_{side}_his",n-td),(f"volume_{side}",n),
                    (f"volume_{side}_today",td),(f"volume_{side}_his",n-td),
                    (f"volume_{side}_frozen",r["short_frozen" if side=="long" else "long_frozen"])]:
            p[k]+=v
        for key in ("margin","open_cost","position_cost","position_profit"):
            p[f"{key}_{side}"]+=amount(r,key)
        p["position_profit"]=p["position_profit_long"]+p["position_profit_short"]
        p["margin"]=p["margin_long"]+p["margin_short"]
        if n: wanted.add(symbol)
    # Ordinary query rows own volume_*; only the trade-driven book owns pos_* after bootstrap.
    for symbol, (lt, lh, st, sh) in data.get("live", {}).items():
        exchange, instrument = symbol.split(".", 1)
        p = pos.setdefault(symbol, {"exchange_id": exchange, "instrument_id": instrument,
                                    "volume_long":0, "volume_short":0, "volume_long_today":0,
                                    "volume_short_today":0, "volume_long_his":0, "volume_short_his":0,
                                    "volume_long_frozen":0, "volume_short_frozen":0})
        p.update(pos_long_today=lt, pos_long_his=lh, pos_short_today=st, pos_short_his=sh)
        if lt + lh + st + sh:
            wanted.add(symbol)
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

