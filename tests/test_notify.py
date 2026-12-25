import pytest

from tqsdk_ctp2.notify import TradeNotifications


def test_history_orphans_replays_and_cancel_retries():
    observer=TradeNotifications("sim")
    raw={"id":"o","session":7,"status":"3"}
    batch={"orders":[raw],"session_id":7}
    order=dict(exchange_id="CFFEX",instrument_id="TL2703",direction="BUY",offset="OPEN",
               exchange_order_id="SYS",volume_orign=4,volume_left=4,status="ALIVE",
               limit_price=100.,last_msg="")
    fill=dict(order,order_id="",price=99.,volume=1)
    data={"orders":{"o":order},"trades":{"t":fill}}
    def read():
        notes=list(observer.collect(batch,data).values())
        return [(v["code"],v["level"]) for v in notes]
    assert not read()  # initial history
    observer.requested({"aid":"insert_order","order_id":"o"})
    assert read()==[(328,"INFO")]
    assert not read()
    fill["order_id"]="o"
    assert read()==[(331,"INFO")]
    data["trades"]["t2"]=dict(fill,volume=2)
    assert read()==[(331,"INFO")]
    observer.requested({"aid":"cancel_order","order_id":"o"})
    batch["command_errors"]=[dict(order_id="o",cancel=True,code=78,reason="test rejection")]
    assert read()==[(78,"WARNING")]
    batch["command_errors"]=[]
    observer.requested({"aid":"cancel_order","order_id":"o"})
    assert not read()
    raw["status"]="5";order.update(status="FINISHED",volume_left=1)
    assert read()==[(329,"INFO")]
    assert not read()

def test_unknown_cancel_is_a_standard_warning():
    observer=TradeNotifications("sim")
    observer.requested({"aid":"cancel_order","order_id":"missing"})
    note=next(iter(observer.command_notice({"order_id":"missing","code":354,"session_id":7,
                                            "reason":"unknown order id"}).values()))
    assert (note["type"],note["level"],note["code"])==("MESSAGE","WARNING",354)
    assert "missing" not in observer.cancel_requests


@pytest.mark.parametrize("status,condition,filled,submit,expected", [
    ("5", "ANY", 1, "", [328, 331]),  # FAK partial, no intermediate acknowledgement
    ("2", "ANY", 1, "accepted", [328, 331]),
    ("5", "ALL", 0, "", [328]),       # FOK expired without a fill
    ("4", "ALL", 0, "accepted", [328]),
    ("5", "ALL", 0, "rejected", [330]),
])
def test_ioc_terminal_report_without_intermediate_ack(status, condition, filled, submit, expected):
    observer = TradeNotifications("offline")
    observer.requested({"aid": "insert_order", "order_id": "o"})
    raw = dict(id="o", session=7, status=status, submit_status=submit)
    order = dict(exchange_id="DCE", instrument_id="m2705", direction="BUY", offset="OPEN",
                 exchange_order_id="SYS", volume_orign=2, volume_left=2-filled, status="FINISHED",
                 time_condition="IOC", volume_condition=condition, limit_price=100., last_msg="")
    trades = {"t": dict(order, order_id="o", price=100., volume=filled)} if filled else {}
    projected = dict(orders={"o": order}, trades=trades)
    batch = dict(orders=[raw])
    assert [n["code"] for n in observer.collect(batch, projected).values()] == expected
    assert not observer.collect(batch, projected)


def test_ioc_explicit_error_takes_precedence():
    observer = TradeNotifications("offline")
    observer.requested({"aid": "insert_order", "order_id": "o"})
    order = dict(exchange_id="DCE", instrument_id="m2705", direction="BUY", offset="OPEN",
                 exchange_order_id="", volume_orign=2, volume_left=2, status="FINISHED",
                 time_condition="IOC", limit_price=100.)
    batch = dict(orders=[dict(id="o", session=7, status="5", submit_status="rejected")],
                 command_errors=[dict(order_id="o", code=42, cancel=False, reason="reject")])
    projected = dict(orders={"o": order}, trades={})
    assert [n["code"] for n in observer.collect(batch, projected).values()] == [42]
    assert not observer.collect(batch, projected)
