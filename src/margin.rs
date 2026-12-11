//! Account speculation rates. Keep by-money, by-volume and IsRelative distinct.
use serde_json::{json, Value};

pub fn valid_contract(exchange: &str, instrument: &str) -> bool {
    let product = instrument.trim_end_matches(|c: char| c.is_ascii_digit());
    matches!(exchange, "SHFE" | "INE" | "DCE" | "CZCE" | "CFFEX" | "GFEX")
        && !product.is_empty()
        && product.bytes().all(|b| b.is_ascii_alphabetic())
        && matches!(instrument.len() - product.len(), 3 | 4)
        && instrument.len() < 81
}
#[derive(Debug, PartialEq)]
pub struct MarginRow {
    pub exchange: String,
    pub instrument: String,
    pub rates: [f64; 4],
    pub relative: bool,
}
pub struct MarginQuery {
    pub token: u64,
    pub exchange: String,
    pub instrument: String,
    selected: Option<(u8, MarginRow)>,
    conflict: bool,
}
impl MarginQuery {
    pub fn new(token: u64, exchange: &str, instrument: &str) -> Self {
        Self {
            token,
            exchange: exchange.into(),
            instrument: instrument.into(),
            selected: None,
            conflict: false,
        }
    }
    pub fn observe(&mut self, row: MarginRow) {
        if !row.exchange.is_empty() && row.exchange != self.exchange {
            return;
        }
        // Some fronts return a product-wide default for an explicit contract query.
        let rank = if row.instrument == self.instrument {
            2
        } else if row.instrument
            == self
                .instrument
                .trim_end_matches(|c: char| c.is_ascii_digit())
        {
            1
        } else {
            return;
        };
        match &self.selected {
            Some((old, _)) if *old > rank => (),
            Some((old, prev)) if *old == rank => {
                self.conflict |= prev.rates != row.rates || prev.relative != row.relative
            }
            _ => {
                self.selected = Some((rank, row));
                self.conflict = false;
            }
        }
    }
    pub fn result(&self) -> Result<Value, String> {
        let (_, row) = self
            .selected
            .as_ref()
            .ok_or("no matching CTP speculation margin rate")?;
        if self.conflict {
            return Err("conflicting CTP margin rates for this contract".into());
        }
        if row
            .rates
            .iter()
            .any(|&v| !v.is_finite() || v.abs() >= 1e300 || (!row.relative && v < 0.0))
        {
            return Err("invalid CTP margin rate".into());
        }
        Ok(
            json!({"symbol":format!("{}.{}",self.exchange,self.instrument),"source_instrument":row.instrument,
            "long_by_money":row.rates[0],"short_by_money":row.rates[1],
            "long_by_volume":row.rates[2],"short_by_volume":row.rates[3],"is_relative":row.relative}),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn row(ex: &str, instrument: &str, ratio: f64) -> MarginRow {
        MarginRow {
            exchange: ex.into(),
            instrument: instrument.into(),
            rates: [ratio, ratio, 0., 0.],
            relative: false,
        }
    }
    #[test]
    fn rejects_missing_conflicting_or_sentinel_rates() {
        let mut q = MarginQuery::new(1, "DCE", "m2705");
        q.observe(row("SHFE", "m2705", 0.2));
        q.observe(row("DCE", "other", 0.1));
        assert!(q.result().is_err());
        q.observe(row("", "m", 0.12));
        q.observe(row("DCE", "m", 0.14));
        assert!(q.result().is_err());
        q.observe(row("DCE", "m2705", 0.15));
        q.observe(row("DCE", "m", 0.18));
        assert_eq!(q.result().unwrap()["long_by_money"], 0.15);
        let mut bad = MarginQuery::new(2, "DCE", "m2705");
        bad.observe(row("", "m2705", f64::MAX));
        assert!(bad.result().is_err());
    }
}
