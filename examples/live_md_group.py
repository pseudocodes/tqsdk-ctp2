"""Watch an actual CTP position against the selected top of book.

Login confirms the settlement statement. This example never places or cancels
orders. See README.md for the environment variables and example output.
"""
import argparse
import os
import time

from tqsdk import TqApi, TqAuth
from tqsdk_ctp2 import TqCtp2, TqCtpMd, TqMdGroup


def show_position(position, depth, trading_day):
    if depth.state != "live" or depth.session_day != trading_day:
        print("等待本交易日的有效行情", depth.symbol, depth.state, depth.session_day)
        return
    # A position update may arrive while there is no recent quote.
    if not 0 <= time.time_ns() - depth.received_at_ns <= 3_000_000_000:
        print("盘口接收时间异常或已超过 3 秒，跳过本次检查")
        return

    print(depth.datetime, depth.symbol, "来源", depth.source,
          "多仓", position.pos_long, "买一量", depth.bid_volume1,
          "空仓", position.pos_short, "卖一量", depth.ask_volume1)
    if depth.degraded:
        print("部分行情源未就绪，使用仍可用的盘口")
    if position.pos_long > depth.bid_volume1:
        print("买一量比多仓少", position.pos_long - depth.bid_volume1, "手")
    if position.pos_short > depth.ask_volume1:
        print("卖一量比空仓少", position.pos_short - depth.ask_volume1, "手")


def watch(api, acct, group, symbol):
    group.attach(api)
    try:
        position = api.get_position(symbol, account=acct)
        depth = group.sub_market_data(symbol)
        show_position(position, depth, acct.native_status["trading_day"])
        while api.wait_update():
            if (api.is_changing(depth, ["seq", "state", "degraded"])
                    or api.is_changing(position, ["pos_long", "pos_short"])):
                show_position(position, depth, acct.native_status["trading_day"])
    finally:
        group.detach()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--symbol", required=True, help="A listed futures contract, e.g. SHFE.rb2705")
    args = parser.parse_args()
    env = os.environ
    auth = TqAuth(env["TQ_AUTH_USER"], env["TQ_AUTH_PASS"])

    # One trading account. Both market connections below are independent.
    acct = TqCtp2(
        account_id=env["CTP_ACCOUNT_ID"], password=env["CTP_PASSWORD"],
        front_broker=env["CTP_BROKER_ID"], front_url=env["CTP_TD_FRONT"],
        app_id=env["CTP_APP_ID"], auth_code=env["CTP_AUTH_CODE"],
    )
    md_a = TqCtpMd(
        account_id=env["MD_A_USER"], password=env["MD_A_PASS"],
        front_broker=env["MD_A_BROKER"], md_front_url=env["MD_A_FRONT"],
        name="A", md_library_path=env.get("MD_A_LIBRARY"),
    )
    md_b = TqCtpMd(
        account_id=env["MD_B_USER"], password=env["MD_B_PASS"],
        front_broker=env["MD_B_BROKER"], md_front_url=env["MD_B_FRONT"],
        name="B", md_library_path=env.get("MD_B_LIBRARY"),
    )
    group = TqMdGroup([md_a, md_b], name="best")
    with TqApi(account=acct, auth=auth) as api:
        watch(api, acct, group, args.symbol)


if __name__ == "__main__":
    main()
