"""No network. Only query methods exist on this fake."""
import importlib.util
import json
from pathlib import Path
from types import SimpleNamespace

from tqsdk_ctp2 import Ctp2Error

path = Path(__file__).resolve().parents[1] / "examples" / "simnow_7x24_queries.py"
spec = importlib.util.spec_from_file_location("simnow_query_example", path)
example = importlib.util.module_from_spec(spec)
spec.loader.exec_module(example)


def test_continues_after_query_error_without_printing_account_data(capsys):
    calls = []
    def query(name, result):
        def run(*args, **kwargs):
            calls.append(name)
            if isinstance(result, Exception):
                raise result
            return result
        return run
    api = SimpleNamespace(
        get_margin_rates=query("margin", [0.1, 0.12]),
        get_commission_rates=query("commission", Ctp2Error("CTP commission ErrorID=73")),
        get_order_commission_rates=query("order_commission", [dict.fromkeys(example.ORDER_FEE_FIELDS, 0)]),
        get_position_details=query("position_details", [{"investor_id": "private-account"}]),
    )
    assert not example.run_batch(api, object(), "SHFE.cu2701", "CFFEX.IF2701")
    output = capsys.readouterr().out
    rows = [json.loads(s.removeprefix("SIMNOW_QUERY ")) for s in output.splitlines()]
    assert calls == [r["query"] for r in rows] == ["margin", "commission", "order_commission", "position_details"]
    assert rows[1]["ctp_code"] == 73 and rows[3]["rows"] == 1
    assert "private-account" not in output
