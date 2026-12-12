"""One-lot TL SimNow test. Watch position fields and read TqNotify inside the update loop."""
import argparse
import math
import time
from datetime import datetime, timedelta, timezone
from collections import Counter

from tqsdk import TqNotify
from examples.simnow import SYMBOL, POSITION_FIELDS, simnow_api

TZ = timezone(timedelta(hours=8))


def show_changes(api, position, notices):
    for field in POSITION_FIELDS:
        if api.is_changing(position, field):
            print("position", field, getattr(position, field), flush=True)
    received = notices.get_notifies()
    for notice in received:
        print("notify", notice["code"], notice["level"], notice["content"], flush=True)
    return received


def check_quote(q, opening):
    now = datetime.now(TZ)
    t = now.strftime("%H:%M:%S")
    if not any(start <= t < end for start, end in q.trading_time.day):
        raise RuntimeError("outside contract trading hours")
    if opening and "15:13:30" <= t:
        raise RuntimeError("insufficient time to open and close the test lot")
    stamp = datetime.fromisoformat(q.datetime).replace(tzinfo=TZ)
    if abs((now-stamp).total_seconds()) > 30:
        raise RuntimeError("stale quote")
    if not all(math.isfinite(x) and x>0 for x in
               (q.price_tick,q.bid_price1,q.ask_price1,q.lower_limit,q.upper_limit)):
        raise RuntimeError("no two-sided quote")
    if not q.lower_limit <= q.bid_price1 <= q.ask_price1 <= q.upper_limit:
        raise RuntimeError("inconsistent quote")


def run():
    with simnow_api() as api:
        q = api.get_quote(SYMBOL)
        p = api.get_position(SYMBOL)
        notices = TqNotify(api)
        if any((p.pos_long,p.pos_short,p.volume_long,p.volume_short,p.get("volume_long_other", 0))) or any(
                o.status=="ALIVE" and o.exchange_id+"."+o.instrument_id==SYMBOL for o in api.get_order().values()):
            raise RuntimeError("existing position or working order on test contract")
        check_quote(q, True)
        if q.bid_price1-q.lower_limit < 10*q.price_tick:
            raise RuntimeError("insufficient room for passive test")
        def place(side, offset, px, advanced=None):
            # Limit precision is fixed by this contract's tick.
            return api.insert_order(SYMBOL,side,offset,1,limit_price=round(px,q.price_decs),advanced=advanced)
        phase = "passive"
        passive = place("BUY","OPEN",max(q.lower_limit,q.bid_price1-10*q.price_tick))
        opened = closed = None
        seen = Counter()
        own = {passive.order_id}
        got_long = got_flat = False
        close_attempts = 0
        due = time.monotonic()+20
        print("started",SYMBOL,"bid/ask",q.bid_price1,q.ask_price1,flush=True)
        try:
            while True:
                api.wait_update(deadline=time.time()+1)
                for notice in show_changes(api,p,notices):
                    if notice.get("order_id") in own:
                        seen[(notice["order_id"],notice["code"])]+=1
                if api.is_changing(p,"pos_long_today"):
                    got_long |= p.pos_long_today==1
                    got_flat |= got_long and p.pos_long_today==0
                if time.monotonic()>due:
                    raise RuntimeError("timeout during "+phase)
                if phase=="passive" and (passive.exchange_order_id or passive.status=="FINISHED"):
                    if passive.status!="FINISHED":
                        api.cancel_order(passive)
                    phase="cancel"
                if phase=="cancel" and passive.status=="FINISHED":
                    if not passive.exchange_order_id:
                        raise RuntimeError("passive order rejected: "+passive.last_msg)
                    if passive.volume_left==0:
                        opened=passive
                    else:
                        check_quote(q, True)
                        opened=place("BUY","OPEN",min(q.upper_limit,q.ask_price1+2*q.price_tick),"FAK")
                        own.add(opened.order_id)
                    phase="open"; due=time.monotonic()+20
                if phase=="open" and opened.status=="FINISHED":
                    if opened.volume_left:
                        raise RuntimeError("opening IOC not filled: "+opened.last_msg)
                    if p.pos_long_today==1 and any(t.order_id==opened.order_id for t in api.get_trade().values()):
                        phase="send_close"
                if phase=="send_close":
                    check_quote(q, False)
                    if p.pos_long_today!=1 or p.pos_short or close_attempts>=3:
                        raise RuntimeError("cannot safely close the confirmed test lot")
                    closed=place("SELL","CLOSE",max(q.lower_limit,q.bid_price1-3*q.price_tick),"FAK")
                    own.add(closed.order_id);close_attempts+=1
                    phase="close";due=time.monotonic()+20
                if phase=="close" and closed.status=="FINISHED":
                    if closed.volume_left:
                        phase="send_close"
                    elif p.pos_long==0 and any(t.order_id==closed.order_id for t in api.get_trade().values()):
                        phase="verify";due=time.monotonic()+15
                if phase=="verify" and seen[(opened.order_id,331)] and seen[(closed.order_id,331)]:
                    assert got_long and got_flat
                    assert all(seen[(oid,328)]==1 for oid in {passive.order_id,opened.order_id,closed.order_id})
                    assert seen[(opened.order_id,331)]==seen[(closed.order_id,331)]==1
                    if passive.volume_left: assert seen[(passive.order_id,329)]==1
                    counts={c:sum(v for (_,code),v in seen.items() if code==c) for c in (328,329,331)}
                    print("verified",SYMBOL,"long/short",p.pos_long,p.pos_short,"notify",counts,flush=True)
                    break
        finally:
            # The opening and closing marketable limits are IOC. Only this GFD order can rest.
            if passive.status!="FINISHED":
                api.cancel_order(passive)
                end=time.time()+10
                while passive.status!="FINISHED" and time.time()<end:
                    api.wait_update(deadline=end)
                if passive.status!="FINISHED": print("CHECK WORKING PASSIVE ORDER",flush=True)
            if p.pos_long or p.pos_short:print("CHECK REMAINING SIMNOW POSITION",p.pos_long,p.pos_short,flush=True)


if __name__=="__main__":
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--execute",action="store_true",required=True)
    parser.parse_args()
    run()

