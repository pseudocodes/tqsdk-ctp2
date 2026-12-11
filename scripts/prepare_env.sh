#!/bin/sh
# Install the current project's locally built wheel into a development environment.
set -eu
root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
python=${PYTHON:-python3}
"$python" -m venv "$root/.venv"
venv="$root/.venv/bin/python"
wheel=$("$venv" - "$root/dist" <<'PY'
import sys
from pathlib import Path
from pip._vendor.packaging import tags
from pip._vendor.packaging.utils import parse_wheel_filename
supported = set(tags.sys_tags())
wheels = [p for p in Path(sys.argv[1]).glob("tqsdk_ctp2-*.whl")
          if parse_wheel_filename(p.name)[3] & supported]
if len(wheels) != 1:
    sys.exit("Build exactly one compatible project wheel in dist first.")
print(wheels[0])
PY
)
"$venv" -m pip install "${TQSDK_SRC:-tqsdk==3.10.6}"
"$venv" -m pip install --no-index --no-deps --force-reinstall "$wheel"
"$venv" "$root/scripts/check_wheel.py"
