"""Watch a SimNow Position and standard TqSdk notifications. This example never trades."""
import argparse
import os

from tqsdk import TqApi, TqAuth, TqNotify
from tqsdk_ctp2 import TqCtp2

SYMBOL = "CFFEX.TL2703"
POSITION_FIELDS = ["pos_long_today", "pos_long_his", "pos_short_today", "pos_short_his",
                   "pos_long", "pos_short", "volume_long", "volume_short", "position_profit"]


def simnow_api():
    return TqApi(
        account=TqCtp2(
            account_id=os.environ["SIMNOW_USER_0"], password=os.environ["SIMNOW_PASS_0"],
            front_broker="9999", front_url="tcp://182.254.243.31:30002",
            app_id="simnow_client_test", auth_code="0000000000000000",
        ),
        auth=TqAuth(os.environ["TQ_AUTH_USER"], os.environ["TQ_AUTH_PASS"]),
        debug=False, disable_print=True,  # print each notification ourselves via TqNotify
    )


def main(symbol=SYMBOL, verify_flat=False):
    with simnow_api() as api:
        position = api.get_position(symbol)
        print(symbol, "initial long/short:", position.pos_long, position.pos_short, flush=True)
        if verify_flat:
            working = sum(o.status == "ALIVE" and o.exchange_id + "." + o.instrument_id == symbol
                          for o in api.get_order().values())
            print("verified", symbol, "live", position.pos_long, position.pos_short,
                  "query", position.volume_long, position.volume_short, "working", working, flush=True)
            if any((position.pos_long, position.pos_short, position.volume_long, position.volume_short, working)):
                raise RuntimeError("contract is not flat")
            return
        notices = TqNotify(api)
        while True:
            api.wait_update()
            for field in POSITION_FIELDS:
                if api.is_changing(position, field):
                    print(symbol, field, getattr(position, field), flush=True)
            for notice in notices.get_notifies():
                print(notice["code"], notice["level"], notice["content"], flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--symbol", default=SYMBOL)
    parser.add_argument("--verify-test-flat", action="store_true")
    args = parser.parse_args()
    main(args.symbol, args.verify_test_flat)

