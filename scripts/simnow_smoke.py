"""Read-only SimNow startup check for the installed wheel. Never send a trading command."""
from datetime import datetime, timedelta
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
from zoneinfo import ZoneInfo

SHANGHAI = ZoneInfo("Asia/Shanghai")
STANDARD = (30001, 30002, 30003)
EXTENDED = 40001
HOST = "182.254.243.31"
SCRIPT = Path(__file__).resolve()


def trading_day(day):
    from chinese_calendar import is_workday
    return day.weekday() < 5 and is_workday(day)


def eligible_ports(now, is_trading_day=trading_day):
    local = now.astimezone(SHANGHAI)
    day, minute = local.date(), local.hour * 60 + local.minute
    regular = False
    if 540 <= minute < 690 or 780 <= minute < 915:
        regular = is_trading_day(day)
    elif minute >= 1260 or minute < 150:
        evening = day if minute >= 1260 else day - timedelta(days=1)
        next_weekday = evening + timedelta(days=1)
        while next_weekday.weekday() >= 5:
            next_weekday += timedelta(days=1)
        regular = is_trading_day(evening) and is_trading_day(next_weekday)
    ports = STANDARD if regular else ()
    return ports + ((EXTENDED,) if minute >= 960 else ())


def startup(port):
    from tqsdk_ctp2 import TqCtp2, default_library
    # Use the same session factory as TqCtp2._run. No TqAuth, market-data transport,
    # order API or command queue is needed for this account initialization check.
    account = TqCtp2(os.environ["SIMNOW_USER_0"], os.environ["SIMNOW_PASS_0"],
                     "9999", f"tcp://{HOST}:{port}", "simnow_client_test", "0000000000000000",
                     library_path=default_library(), timeout=20)
    session = account._open()
    try:
        while True:
            raw = session.recv()
            if raw is None:
                return False
            event = json.loads(raw)
            if event["kind"] == "snapshot":
                return event["generation"] > 0
            if event["kind"] == "error":
                return False
    finally:
        session.close()


def attempt(port):
    # Keep even C/C++ stderr, crash output, private flow files and snapshots out of Actions logs.
    with tempfile.TemporaryDirectory() as temp:
        env = {key: os.environ[key] for key in ("PATH", "LANG", "SYSTEMROOT", "SIMNOW_USER_0",
                                                "SIMNOW_PASS_0") if key in os.environ}
        env.update(HOME=temp, TMPDIR=temp, TEMP=temp, TMP=temp)
        try:
            proc = subprocess.run([sys.executable, "-I", SCRIPT, "--child", str(port)],
                                  cwd=temp, env=env, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                                  stderr=subprocess.DEVNULL, timeout=55)
        except subprocess.TimeoutExpired:
            return False
        return proc.returncode == 0


def report(status, message):
    line = f"SimNow {status} — {message}"
    print(("::warning::" if status in {"UNAVAILABLE", "NO_SECRETS", "CALENDAR_UNKNOWN"}
           else "::notice::") + line)
    if os.getenv("GITHUB_STEP_SUMMARY"):
        with open(os.environ["GITHUB_STEP_SUMMARY"], "a", encoding="utf-8") as stream:
            print(line, file=stream)
    return status


def probe(now, has_credentials, connect=attempt, is_trading_day=trading_day):
    try:
        ports = eligible_ports(now, is_trading_day)
    except NotImplementedError:  # The installed calendar has no data for this year.
        report("CALENDAR_UNKNOWN", "calendar coverage is missing for the standard session")
        ports = (EXTENDED,) if now.astimezone(SHANGHAI).hour >= 16 else ()
        if not ports:
            return "CALENDAR_UNKNOWN"
    if not ports:
        return report("OUTSIDE_WINDOW", "no endpoint is eligible at this Shanghai time")
    if not has_credentials:
        return report("NO_SECRETS", "missing SimNow test credentials; no connection attempted")
    for port in ports:
        if connect(port):
            return report("READY", f"first account snapshot received on port {port}; session closed")
    return report("UNAVAILABLE", "no first account snapshot on eligible ports " + ", ".join(map(str, ports)))


if __name__ == "__main__":
    if len(sys.argv) == 3 and sys.argv[1] == "--child" and int(sys.argv[2]) in (*STANDARD, EXTENDED):
        raise SystemExit(0 if startup(int(sys.argv[2])) else 1)
    if len(sys.argv) != 1:
        raise SystemExit("unexpected arguments")
    # Operational warnings are advisory. Code/import/setup failures still fail the job.
    probe(datetime.now(SHANGHAI), all(os.getenv(k) for k in ("SIMNOW_USER_0", "SIMNOW_PASS_0")))
