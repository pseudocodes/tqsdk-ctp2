"""Check the installed runtime offline, including both vendor version functions."""
import ctypes
from importlib import metadata
from pathlib import Path
import sys
import sysconfig

from tqsdk_ctp2 import TqCtp2, default_library
from tqsdk_ctp2 import _native


def check():
    account = TqCtp2("offline", "offline", "9999", "tcp://offline:1", "test", "test")
    if account.native_status["phase"] != "configured":
        raise RuntimeError("could not construct a TqCtp2 account offline")
    dist = metadata.distribution("tqsdk-ctp2")
    bundled = dist.locate_file("tqsdk_ctp2/_vendor/6.7.13").resolve()
    if not Path(_native.__file__).resolve().is_relative_to(bundled.parents[1]):
        raise RuntimeError("extension and CTP libraries must come from the same installation")
    if Path(_native.__file__).name != "_native" + sysconfig.get_config_var("EXT_SUFFIX"):
        raise RuntimeError("native extension must use the running CPython interpreter's ABI")
    if default_library() != _native.default_library():
        raise RuntimeError("native and Python trader paths disagree")
    for kind, api in [("trader", "CThostFtdcTraderApi"), ("md", "CThostFtdcMdApi")]:
        path = Path(default_library(kind))
        if not path.is_relative_to(bundled):
            raise RuntimeError(f"{kind} library is outside the installed wheel")
        lib = ctypes.CDLL(str(path))
        symbol = (f"?GetApiVersion@{api}@@SAPEBDXZ" if sys.platform == "win32"
                  else f"_ZN{len(api)}{api}13GetApiVersionEv")
        version_fn = getattr(lib, symbol)
        version_fn.argtypes, version_fn.restype = [], ctypes.c_char_p
        version = version_fn().decode("ascii")
        if "6.7.13" not in version:
            raise RuntimeError(f"Unexpected {kind} API version: {version}")
        print(f"{kind}: {version} ({path.name})")


if __name__ == "__main__":
    check()
