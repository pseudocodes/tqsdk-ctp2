"""Direct driver qualification. No TqApi, TqAuth or market data; never sends trading instructions."""
import json
import os
from tqsdk_ctp2._native import NativeSession, default_library


def main():
    session = NativeSession("tcp://182.254.243.31:30002", "9999",
                            os.environ["SIMNOW_USER_0"], os.environ["SIMNOW_PASS_0"],
                            "simnow_client_test", "0000000000000000",
                            os.getenv("TQCTP2_TRADER_LIBRARY") or default_library(), True, 45)
    try:
        while True:
            raw = session.recv()
            if raw is None:
                raise RuntimeError("worker exited without a snapshot")
            ev = json.loads(raw)
            if ev["kind"] == "phase":
                print("phase", ev["phase"], flush=True)
            elif ev["kind"] == "error":
                print("failed", ev["reason"], flush=True)
                return 1
            else:
                print("snapshot", ev["day"], "generation", ev["generation"],
                      *(f"{k}={len(ev[k])}" for k in ("funds","positions","orders","trades")), flush=True)
                return 0
    finally:
        session.close()

if __name__ == "__main__":
    raise SystemExit(main())

