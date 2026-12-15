//! Dual-source pricing. Only the owner of Valuation (the TD worker) selects prices.
use super::{number, Valuation};
use chrono::{DateTime, Datelike, Timelike};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Source {
    Quote,
    Md,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Tick {
    pub day: u32,
    pub us: i64,
    pub price: f64,
    pub pre_settlement: f64,
}

impl Tick {
    // Both transports supply UTC epoch microseconds. Calendar checks use
    // Shanghai local time. Night sessions may have an earlier action day.
    pub fn valid(&self, trading_day: u32) -> bool {
        if self.day != trading_day
            || self.us <= 0
            || !(f64::EPSILON..1e20).contains(&self.price.abs())
        {
            return false;
        }
        let Some(local) = self
            .us
            .checked_add(8 * 3600 * 1_000_000)
            .and_then(DateTime::from_timestamp_micros)
        else {
            return false;
        };
        let date = local.year() as i64 * 10000 + local.month() as i64 * 100 + local.day() as i64;
        date == i64::from(trading_day)
            || (date < i64::from(trading_day) && !(9..=15).contains(&local.hour()))
    }
}

struct Selected {
    source: Source,
    tick: Tick,
    valid: bool,
}

// Separate from Quote::PartialEq: a newer time with the same price only
// advances the watermark. One Valuation belongs to one TD login.
pub(super) struct Prices {
    day: u32,
    latest: BTreeMap<String, Selected>,
}

impl Valuation {
    pub(crate) fn enable_timed_prices(&mut self, day: &str) {
        self.prices = Some(Prices {
            day: day.parse().expect("validated TD trading day"),
            latest: BTreeMap::new(),
        });
    }

    pub(crate) fn price(&mut self, symbol: &str, source: Source, tick: Tick) {
        let Some(prices) = self.prices.as_mut() else {
            return;
        };
        if !tick.valid(prices.day)
            || prices
                .latest
                .get(symbol)
                .is_some_and(|old| old.tick.us >= tick.us)
        {
            return;
        }
        prices.latest.insert(
            symbol.to_owned(),
            Selected {
                source,
                tick,
                valid: true,
            },
        );
        self.seed_price(symbol);
    }

    // MD can precede a position. Never create a position from a tick.
    pub(super) fn seed_price(&mut self, symbol: &str) {
        let Some(best) = self.prices.as_ref().and_then(|p| p.latest.get(symbol)) else {
            return;
        };
        let Some(p) = self.positions.get_mut(symbol) else {
            return;
        };
        if !best.valid {
            return;
        }
        self.status_changed |= p.disconnected;
        p.disconnected = false;
        p.quote.price = Some(best.tick.price);
        let pre = best.tick.pre_settlement;
        if pre > 0. && pre < 1e20 {
            p.quote.pre_settlement = Some(pre);
        }
        self.pending_quotes.insert(symbol.to_owned());
    }

    pub(crate) fn reset_source(&mut self, symbol: &str, source: Source) {
        let Some(last) = self.prices.as_mut().and_then(|p| p.latest.get_mut(symbol)) else {
            return;
        };
        if last.source != source || !last.valid {
            return;
        }
        last.valid = false; // Retain the time across disconnects and unsubscribes.
        if let Some(p) = self.positions.get_mut(symbol) {
            self.status_changed |= !p.disconnected;
            p.disconnected = true;
            p.quote.price = p.marked.as_ref().and_then(|q| q.price);
            self.pending_quotes.insert(symbol.to_owned());
        }
    }

    pub(super) fn timed_quote(&mut self, symbol: &str, fields: &Value) {
        if fields.is_null() || fields["reset"] == true {
            self.reset_source(symbol, Source::Quote);
        }
        if let Some(p) = self.positions.get_mut(symbol) {
            // Static fields are useful even when this quote loses to MD.
            if let Some(class) = fields["ins_class"].as_str().filter(|c| !c.is_empty()) {
                p.quote.class = class.into();
            }
            let mult = number(fields, "volume_multiple");
            if mult > 0. && mult < 1e20 {
                p.quote.multiple = Some(mult);
            }
            self.pending_quotes.insert(symbol.to_owned());
        }
        if let Some(us) = fields["timestamp_us"].as_i64() {
            self.price(
                symbol,
                Source::Quote,
                Tick {
                    day: self.prices.as_ref().unwrap().day,
                    us,
                    price: number(fields, "last_price"),
                    pre_settlement: number(fields, "pre_settlement"),
                },
            );
        }
    }
}
