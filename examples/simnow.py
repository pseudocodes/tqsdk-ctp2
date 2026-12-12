"""Watch a SimNow Position and standard TqSdk notifications. This example never trades."""
import argparse
import os

from tqsdk import TqApi, TqAuth, TqNotify
from tqsdk_ctp2 import TqCtp2

SYMBOL = "CFFEX.TL2703"
POSITION_FIELDS = ["pos_long_today", "pos_long_his", "pos_short_today", "pos_short_his",
                   "pos_long", "pos_short", "volume_long", "volume_short",
                   "open_price_long", "open_price_short", "position_price_long",
                   "position_price_short", "float_profit", "position_profit", "margin", "market_value"]
ACCOUNT_FIELDS = ["position_profit", "float_profit", "close_profit", "balance", "available",
                  "margin", "risk_ratio", "ctp_balance", "ctp_available"]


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
            long_lots = position.volume_long + position.get("volume_long_other", 0)
            print("verified", symbol, "long/short", long_lots, position.volume_short, "working", working, flush=True)
            if any((long_lots, position.volume_short, working)):
                raise RuntimeError("contract is not flat")
            return
        funds = api.get_account()
        print(funds.currency, "initial balance", funds.balance, "available", funds.available, flush=True)
        notices = TqNotify(api)
        while True:
            api.wait_update()
            for field in POSITION_FIELDS:
                if api.is_changing(position, field):
                    print(symbol, field, getattr(position, field), flush=True)
            for field in ACCOUNT_FIELDS:
                if api.is_changing(funds, field):
                    print(funds.currency, field, getattr(funds, field), flush=True)
            for notice in notices.get_notifies():
                print(notice["code"], notice["level"], notice["content"], flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--symbol", default=SYMBOL)
    parser.add_argument("--verify-test-flat", action="store_true")
    args = parser.parse_args()
    main(args.symbol, args.verify_test_flat)

