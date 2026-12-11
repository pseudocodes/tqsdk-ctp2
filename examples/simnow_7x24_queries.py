"""Run four read-only CTP queries back-to-back on SimNow's fixed 7x24 front."""
import argparse
import json
import os
import re
import time
from datetime import datetime
from zoneinfo import ZoneInfo

from tqsdk import TqApi, TqAuth
from tqsdk_ctp2 import Ctp2Error, TqCtp2, default_library

FRONT = "tcp://182.254.243.31:40001"
FEE_FIELDS = ("scope", "open_by_money", "open_by_volume", "close_by_money",
              "close_by_volume", "close_today_by_money", "close_today_by_volume")
ORDER_FEE_FIELDS = ("scope", "resolved_exchange_id", "exchange_id_source", "hedge_flag", "order_by_volume", "cancel_by_volume",
                    "order_by_trade", "cancel_by_trade")


def report(**fields):
    print("SIMNOW_QUERY " + json.dumps(fields, ensure_ascii=False, allow_nan=False), flush=True)


def error_summary(exc):
    # Broker/SDK exception text can contain a login name, session payload or URL.
    info = {"error_type": type(exc).__name__}
    if isinstance(exc, Ctp2Error):
        text = str(exc)
        code = re.search(r"(?:ErrorID=|local return )(-?\d+)\b", text)
        if code:
            info["ctp_code"] = int(code[1])
        if text.startswith("no matching CTP"):
            info["reason"] = "no_matching_row"
        elif "relative" in text:
            info["reason"] = "relative_rate"
        elif "timed out" in text:
            info["reason"] = "timeout"
        elif "did not identify the exchange" in text:
            info["reason"] = "missing_exchange_id"
    return info


def fee_summary(rows, fields):
    # Show fee values only. Rows can also contain broker, user and investment-unit IDs.
    return {"rows": len(rows), "first_row": {key: rows[0][key] for key in fields}}


def run_batch(api, account, symbol, order_symbol):
    checks = (
        ("margin", symbol, lambda: api.get_margin_rates(symbol, account=account),
         lambda rates: {"long_by_money": rates[0], "short_by_money": rates[1]}),
        ("commission", symbol, lambda: api.get_commission_rates(symbol, account=account),
         lambda rows: fee_summary(rows, FEE_FIELDS)),
        ("order_commission", order_symbol, lambda: api.get_order_commission_rates(order_symbol, account=account),
         lambda rows: fee_summary(rows, ORDER_FEE_FIELDS)),
        ("position_details", "all", lambda: api.get_position_details(account=account),
         lambda lots: {"rows": len(lots)}),
    )
    ok = True
    for name, scope, query, summarize in checks:
        started = time.monotonic()
        try:
            result = query()
            fields = dict(status="ok", **summarize(result))
        except Exception as exc:
            fields = dict(status="error", **error_summary(exc))
            ok = False
        report(query=name, scope=scope, elapsed_s=round(time.monotonic()-started, 4), **fields)
    return ok


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--symbol", default="SHFE.cu2701", help="listed future for margin and commission")
    parser.add_argument("--order-symbol", default="CFFEX.IF2701", help="listed future for order/cancel fees")
    parser.add_argument("--trace", action="store_true", help="emit per-CTP-call request ID, spacing and return code")
    args = parser.parse_args()
    if args.trace:
        os.environ["TQCTP2_TRACE_QUERIES"] = "1"
    report(stage="start", front=FRONT, shanghai=datetime.now(ZoneInfo("Asia/Shanghai")).isoformat(timespec="seconds"))
    try:
        acct = TqCtp2(os.environ["SIMNOW_USER_0"], os.environ["SIMNOW_PASS_0"], "9999", FRONT,
                      "simnow_client_test", "0000000000000000", library_path=default_library(),
                      timeout=25)
        auth = TqAuth(os.environ["TQ_AUTH_USER"], os.environ["TQ_AUTH_PASS"])
        with TqApi(account=acct, auth=auth, debug=False, disable_print=True) as api:
            report(stage="ready", trading_day=acct.native_status["trading_day"])
            ok = run_batch(api, acct, args.symbol, args.order_symbol)
    except Exception as exc:
        report(stage="session_error", **error_summary(exc))
        return 2
    report(stage="closed", all_queries_ok=ok)
    return 0 if ok else 1


if __name__ == "__main__":
    raise SystemExit(main())
