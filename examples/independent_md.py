"""Read-only independent CTP capture. One or more sets of MD_<name>_* variables."""
import argparse
import json
import os
import time

from tqsdk import TqApi, TqAuth, TqSim
from tqsdk_ctp2 import TqCtpMd, TqMdGroup


def make_source(name, sessions):
    prefix = f"MD_{name}_"
    return TqCtpMd(
        os.environ[prefix + "USER"], os.environ[prefix + "PASS"],
        os.environ[prefix + "BROKER"], os.environ[prefix + "FRONT"],
        name=name, night_sessions=sessions, capture_capacity=4096,
        md_library_path=os.getenv(prefix + "LIBRARY"),
    )


def emit(kind, **fields):
    print(json.dumps({"kind": kind, **fields}, ensure_ascii=False, allow_nan=False), flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", nargs="+", required=True, help="environment variable prefixes, e.g. A B")
    parser.add_argument("--symbol", nargs="+", required=True, help="exchange-qualified contracts")
    parser.add_argument("--seconds", type=int, default=60)
    parser.add_argument("--night-session", action="append", metavar="YYYYMMDD=YYYYMMDD",
                        help="explicit night open date to trading day (repeatable)")
    args = parser.parse_args()
    if args.seconds < 1:
        parser.error("--seconds must be positive")
    sessions = dict(s.split("=") for s in args.night_session) if args.night_session else None
    sources = [make_source(name, sessions) for name in args.source]
    group = TqMdGroup(sources, name="best") if len(sources) > 1 else None
    view = group or sources[0]
    cursors = {}

    def capture():
        for src in sources:
            while True:
                page = src.read_frames(after=cursors.get(src.name), limit=512)
                cursors[src.name] = page.next_cursor
                if page.lost:
                    emit("capture_overrun", source=src.name, lost=page.lost)
                for frame in page.rows:
                    emit("frame", **vars(frame))
                if len(page.rows) < 512:
                    break

    auth = TqAuth(os.environ["TQ_AUTH_USER"], os.environ["TQ_AUTH_PASS"])
    with TqApi(account=TqSim(), auth=auth, debug=False, disable_print=True) as api:
        view.attach(api)
        try:
            refs = view.sub_market_data(args.symbol)
            end = time.monotonic() + args.seconds
            while time.monotonic() < end:
                api.wait_update(deadline=time.time() + min(0.25, end - time.monotonic()))
                capture()
            if group:
                for ref in refs:
                    emit("stats", symbol=ref.symbol, data=group.get_latency_stats(ref.symbol))
        finally:
            try:
                capture()
                for src in sources:
                    emit("status", source=src.name, data=src.native_status)
            finally:
                view.detach()


if __name__ == "__main__":
    main()
