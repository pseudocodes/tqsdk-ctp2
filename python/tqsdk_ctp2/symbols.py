"""SHFE/INE spread spelling used by the TqSdk 3.10.6 market-data and trading APIs."""
from tqsdk import translator


def ctp_symbol(symbol: str) -> str:
    """Normalize an exchange-qualified market-data spread for get_quote or insert_order."""
    exchange, dot, instrument = symbol.partition(".")
    if dot and exchange in ("SHFE", "INE"):
        # The upstream rules operate on delimited JSON strings, including the right boundary.
        value = translator.loads(translator.dumps(instrument), rules=translator.MD_TO_CTP)
        candidate = f"{exchange}.{value}"
        if md_symbol(candidate) == symbol:
            return candidate
    return symbol


def md_symbol(symbol: str) -> str:
    """Return the market-data spelling of an exchange-qualified CTP spread."""
    return translator.translate(symbol, translator.CTP_TO_MD)
