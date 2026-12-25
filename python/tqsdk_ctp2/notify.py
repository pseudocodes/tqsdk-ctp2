"""Project CTP confirmations into standard TqSdk rtn_data.notify records."""
from uuid import uuid4


class TradeNotifications:
    def __init__(self, account_name):
        self.account_name = account_name
        self.submitted = set()
        self.acknowledged = set()
        self.cancel_requests = set()
        self.rejected = set()
        self.reported_fills = set()
        self.cancelled = set()

    def requested(self, pack):
        oid = pack["order_id"]
        if pack["aid"] == "insert_order":
            self.submitted.add(oid)
        elif pack["aid"] == "cancel_order":
            self.cancel_requests.add(oid)


    def command_notice(self, event):
        oid, code = event["order_id"], event["code"]
        if code == 354:
            self.cancel_requests.discard(oid)
        title = {354: "撤单指定的订单不存在", 357: "报单编号重复"}.get(code, "下单失败")
        return {uuid4().hex: dict(type="MESSAGE", level="WARNING", code=code,
                                  session_id=event["session_id"], order_id=oid,
                                  content=f"{title}，报单编号:{oid}，{event['reason']}",
                                  _account_name=self.account_name)}

    def collect(self, snapshot, projected):
        result = {}
        orders = projected["orders"]
        raw = {o.get("id") or f'{o["front"]}|{o["session"]}|{o["reference"]}': o
               for o in snapshot["orders"]}

        def emit(code, title, oid, row, volume, price, level="INFO", trade_id=None):
            side = {"BUY": "买", "SELL": "卖"}.get(row["direction"], row["direction"])
            offset = {"OPEN": "开仓", "CLOSE": "平仓", "CLOSETODAY": "平今"}.get(row["offset"], row["offset"])
            symbol = f'{row["exchange_id"]}.{row["instrument_id"]}'
            text = f"{title}，合约代码:{symbol}，下单方向:{side}，开平标志:{offset}"
            label = "成交" if trade_id is not None else "委托"
            text += f"，{label}价格:{price:g}，{label}手数:{volume}"
            if level == "WARNING":
                text += "，" + str(row.get("last_msg", ""))
            item = dict(type="MESSAGE", level=level, code=code, content=text,
                        session_id=snapshot.get("session_id",raw[oid]["session"]), order_id=oid, symbol=symbol,
                        _account_name=self.account_name)
            if trade_id is not None:
                item["trade_id"] = trade_id
            result[uuid4().hex] = item

        for error in snapshot.get("command_errors", ()):
            oid = error["order_id"]
            cancel = error["cancel"]
            if oid not in orders or (cancel and oid not in self.cancel_requests):
                continue
            if not cancel and (oid not in self.submitted or oid in self.rejected):
                continue
            order = dict(orders[oid], last_msg=error["reason"])
            emit(error["code"], "撤单失败" if cancel else "下单失败", oid, order,
                 order["volume_orign"], order["limit_price"], "WARNING")
            if cancel:
                self.cancel_requests.discard(oid)
            else:
                self.rejected.add(oid)

        for oid, order in orders.items():
            status = raw[oid]["status"]
            if oid in self.submitted and oid not in self.acknowledged and oid not in self.rejected:
                # An IOC can go straight to a terminal callback. A fill or an
                # accepted IOC confirms the insert even when the remainder expires.
                submit = raw[oid].get("submit_status")
                has_exchange_id = bool(order["exchange_order_id"])
                filled = order["volume_left"] < order["volume_orign"]
                ioc_end = order.get("time_condition") == "IOC" and status in ("2", "4", "5")
                accepted = (filled or (has_exchange_id and status in ("0", "1", "3"))
                            or (ioc_end and (has_exchange_id or submit == "accepted")))
                if submit != "rejected" and accepted:
                    emit(328, "下单成功", oid, order, order["volume_orign"], order["limit_price"])
                    self.acknowledged.add(oid)
                elif order["status"] == "FINISHED" and (submit == "rejected" or not has_exchange_id or
                        (status == "5" and oid not in self.cancel_requests and order["volume_left"]>0)):
                    emit(330, "下单失败", oid, order, order["volume_orign"], order["limit_price"], "WARNING")
                    self.rejected.add(oid)
            if oid in self.cancel_requests:
                if status == "5" and order["volume_left"] > 0 and oid not in self.cancelled:
                    emit(329, "撤单成功", oid, order, order["volume_orign"], order["limit_price"])
                    self.cancelled.add(oid)
                    self.cancel_requests.discard(oid)
                elif order["status"] == "FINISHED":
                    self.cancel_requests.discard(oid)
        for tid, trade in projected["trades"].items():
            oid = trade["order_id"]
            if oid in self.submitted and oid in raw and tid not in self.reported_fills:
                emit(331, "成交通知", oid, trade, trade["volume"], trade["price"], trade_id=tid)
                self.reported_fills.add(tid)
        return result

