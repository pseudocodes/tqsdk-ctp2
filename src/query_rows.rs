//! Collect a single broker response in callback order. Never merge position lots or fee schedules.
use serde_json::{json, Value};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowKind {
    Commission,
    OrderCommission,
    PositionDetails,
}
impl RowKind {
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "commission" => Some(Self::Commission),
            "order_commission" => Some(Self::OrderCommission),
            "position_details" => Some(Self::PositionDetails),
            _ => None,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::Commission => "commission",
            Self::OrderCommission => "order_commission",
            Self::PositionDetails => "position_details",
        }
    }
    pub fn valid_filter(self, exchange: &str, instrument: &str) -> bool {
        if exchange.is_empty() && instrument.is_empty() {
            return self == Self::PositionDetails;
        }
        matches!(exchange, "SHFE" | "INE" | "DCE" | "CZCE" | "CFFEX" | "GFEX")
            && !instrument.is_empty()
            && instrument.len() < 81
            && instrument
                .bytes()
                .all(|b| b.is_ascii_graphic() || b == b' ')
            && !instrument.trim().is_empty()
    }
}

pub struct RowQuery {
    pub token: u64,
    pub kind: RowKind,
    pub exchange: String,
    pub instrument: String,
    product: String,
    rows: Vec<Value>,
}
impl RowQuery {
    pub fn new(token: u64, kind: RowKind, exchange: &str, instrument: &str, product: &str) -> Self {
        Self {
            token,
            kind,
            exchange: exchange.into(),
            instrument: instrument.into(),
            product: product.into(),
            rows: Vec::new(),
        }
    }
    pub fn observe(&mut self, mut row: Value) -> Result<(), String> {
        let exchange = row["exchange_id"].as_str().unwrap_or_default();
        let instrument = row["instrument_id"].as_str().unwrap_or_default();
        if instrument.is_empty() {
            return Err("CTP returned a row without InstrumentID".into());
        }
        if !self.exchange.is_empty() && !exchange.is_empty() && exchange != self.exchange {
            return Ok(());
        }
        if self.kind == RowKind::PositionDetails {
            if !self.instrument.is_empty() && instrument != self.instrument {
                return Ok(());
            }
            let ex = if exchange.is_empty() {
                &self.exchange
            } else {
                exchange
            };
            row["symbol"] = if ex.is_empty() {
                Value::Null
            } else {
                json!(format!("{ex}.{instrument}"))
            };
        } else {
            let scope = if instrument == self.instrument {
                "contract"
            } else if instrument == self.product {
                "product"
            } else {
                return Ok(());
            };
            // The order-fee request has no exchange filter. Python resolves a blank exchange
            // against the instrument directory before exposing the result to the strategy.
            let needs_resolution = self.kind == RowKind::OrderCommission && exchange.is_empty();
            row["scope"] = json!(scope);
            row["symbol"] = if needs_resolution {
                Value::Null
            } else {
                json!(format!("{}.{}", self.exchange, self.instrument))
            };
        }
        self.rows.push(row);
        Ok(())
    }
    pub fn result(&mut self) -> Result<Value, String> {
        if self.rows.is_empty() && self.kind != RowKind::PositionDetails {
            return Err(format!("no matching CTP {} rate", self.kind.name()));
        }
        Ok(Value::Array(std::mem::take(&mut self.rows)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_explicit_position_query_can_read_all() {
        for kind in [
            RowKind::Commission,
            RowKind::OrderCommission,
            RowKind::PositionDetails,
        ] {
            assert_eq!(kind.valid_filter("", ""), kind == RowKind::PositionDetails);
            for (ex, ins) in [
                ("", "m2705"),
                ("DCE", ""),
                ("DCE", "m\0ALL"),
                ("KQ", "i@SHFE.rb"),
            ] {
                assert!(!kind.valid_filter(ex, ins));
            }
            assert!(kind.valid_filter("SHFE", "SP au2610&au2704"));
        }
    }
    #[test]
    fn verify_exchange_when_the_request_cannot_filter_it() {
        let mut q = RowQuery::new(1, RowKind::OrderCommission, "CFFEX", "IF2703", "IF");
        q.observe(json!({"exchange_id":"DCE","instrument_id":"IF"}))
            .unwrap();
        assert!(q.result().is_err());
        q.observe(json!({"exchange_id":"","instrument_id":"IF"}))
            .unwrap();
        let rows = q.result().unwrap();
        assert!(rows[0]["symbol"].is_null());
        assert_eq!(rows[0]["scope"], "product");
    }
}
