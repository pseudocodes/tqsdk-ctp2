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
