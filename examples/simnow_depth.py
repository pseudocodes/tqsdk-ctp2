"""Read-only SimNow MD/TD check. Never sends order or cancellation requests."""
import argparse
import json
import os
import re
import time

from tqsdk import TqApi, TqAuth
from tqsdk_ctp2 import Ctp2Error, Depth, TqCtp2


def report(stage, **fields):
    print(json.dumps(dict(stage=stage, **fields), ensure_ascii=False, allow_nan=False), flush=True)


def wait_for(api, predicate, timeout):
    deadline = time.time() + timeout
    while not predicate():
        if time.time() >= deadline or not api.wait_update(deadline=deadline):
            raise TimeoutError("MD observation timed out")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--symbol", nargs="+", default=["SHFE.au2702"], help="active listed contracts")
    parser.add_argument("--timeout", type=float, default=20)
    args = parser.parse_args()
    stage = "startup"
    acct = None
    try:
        acct = TqCtp2(
            os.environ["SIMNOW_USER_0"], os.environ["SIMNOW_PASS_0"], "9999",
            "tcp://182.254.243.31:30001", "simnow_client_test", "0000000000000000",
            md_front_url="tcp://182.254.243.31:30011", timeout=30,
            flow_path="./flow",
        )
        auth = TqAuth(os.environ["TQ_AUTH_USER"], os.environ["TQ_AUTH_PASS"])
        with TqApi(account=acct, auth=auth, debug=False, disable_print=True) as api:
            report("td_ready", day=acct.native_status["trading_day"])
            stage = "subscribe"
            depths = api.sub_market_data(args.symbol, account=acct, timeout=args.timeout)
            for d in depths:
                assert isinstance(d, Depth)
                report("first", symbol=d.symbol, day=d.trading_day,
                       datetime=d.datetime, seq=d.seq, epoch=d.epoch)
            stage = "updates"
            initial = [d.seq for d in depths]
            wait_for(api, lambda: all(d.seq > n for d, n in zip(depths, initial)), args.timeout)
            report(stage, seq=[d.seq for d in depths])
            stage = "unsubscribe"
            api.unsub_market_data(args.symbol, account=acct)
            wait_for(api, lambda: all(d.state == "unsubscribed" for d in depths), args.timeout)
            report(stage, confirmed=len(depths))
            stage = "resubscribe"
            depth = depths[0]
            revision = depth.revision
            same = api.sub_market_data(depth.symbol, account=acct, timeout=args.timeout)
            if same is not depth or depth.revision <= revision:
                raise RuntimeError("unexpected resubscription")
            report(stage, symbol=depth.symbol, revision=depth.revision, state=depth.state)
            stage = "unsubscribe_again"
            api.unsub_market_data(depth.symbol, account=acct)
            wait_for(api, lambda: depth.state == "unsubscribed", args.timeout)
            report(stage, state=depth.state)
            time.sleep(10)
        report("closed")
        return 0
    except Exception as exc:
        # Never expose raw login errors, credentials or account snapshots.
        detail = {"error": type(exc).__name__}
        if acct is not None:
            status = acct.native_status.get("md", {})
            detail.update({k: status.get(k) for k in ("epoch", "received", "trading_day")})
        if isinstance(exc, Ctp2Error):
            code = re.search(r"(?:ErrorID=|local return )(-?\d+)", str(exc))
            if code:
                detail["ctp_code"] = int(code[1])
        report(stage, **detail)
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
