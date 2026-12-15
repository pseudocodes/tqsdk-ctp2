//! CTP reports live lots and query-based financials on different clocks.
//! No trade price, provisional fee or estimated margin enters the query basis.
#[path = "market_time.rs"]
pub(crate) mod market_time;

#[cfg(test)]
#[path = "market_time_tests.rs"]
mod market_time_tests;

use crate::book::{n, query_lots, s, LotKey};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

type Quantities = BTreeMap<LotKey, (i64, i64)>;
fn number(v: &Value, k: &str) -> f64 {
    v[k].as_f64()
        .filter(|x| x.abs() < 1e300)
        .unwrap_or(f64::NAN)
}
fn symbol(key: &LotKey) -> String {
    format!("{}.{}", key.0, key.1)
}
// long speculation, long other, short speculation, short other
fn group(long: bool, hedge: &str) -> usize {
    2 * usize::from(!long) + usize::from(hedge != "1")
}

#[derive(Default, Clone, Copy, PartialEq)]
struct Lots {
    today: i64,
    history: i64,
    frozen: [i64; 2],
}

#[derive(Default, Clone)]
struct Side {
    lots: Lots,
    yd: i64,
    exercise: i64,
    // For SHFE/INE, slot 0 is today, slot 1 is history. Merged rows
    // contain their entire cash amounts in slot 0.
    quantity: i64,
    open: [f64; 2],
    held: [f64; 2],
    margin: f64,
    closed: f64,
    broker_profit: f64,
    float: f64,
    profit: f64,
    market: f64,
    open_price: f64,
    position_price: f64,
}
impl Side {
    fn seed(&mut self, row: &Value) {
        let (td, his) = query_lots(row);
        let split = matches!(s(row, "exchange"), "SHFE" | "INE");
        let bucket = usize::from(split && s(row, "date") == "2");
        if !split || bucket == 1 {
            self.yd += n(row, "yd");
        }
        self.closed += number(row, "close_profit");
        if td + his == 0 {
            return;
        }
        self.quantity += td + his;
        self.open[bucket] += number(row, "open_cost");
        self.held[bucket] += number(row, "position_cost");
        self.margin += number(row, "margin");
        self.broker_profit += number(row, "position_profit");
        self.exercise += n(row, "strike_frozen");
        // Outright order freezes are driven by the order book. Combination
        // parents carry the split on their position query instead.
        if s(row, "instrument").contains('&') {
            let frozen = n(
                row,
                if s(row, "direction") == "2" {
                    "short_frozen"
                } else {
                    "long_frozen"
                },
            );
            self.lots.frozen[1] += his.min(frozen);
            self.lots.frozen[0] += (frozen - his).max(0);
        }
    }
    fn price(&mut self, q: &Quote, sign: f64, combo: bool) {
        let qty = self.quantity as f64;
        let mult = q.multiple.unwrap_or(0.);
        if qty <= 0. || mult <= 1e-5 {
            self.open_price = 0.;
            self.position_price = 0.;
        } else {
            self.open_price = (self.open[0] + self.open[1]) / qty / mult;
            self.position_price = (self.held[0] + self.held[1]) / qty / mult;
        }
        if combo || qty == 0. {
            self.profit = 0.;
            self.float = 0.;
            self.market = 0.;
            return;
        }
        if let Some(price) = q.price.filter(|p| mult > 1e-5 && p.abs() >= f64::EPSILON) {
            self.market = price * mult * qty;
            self.profit = sign * (self.market - self.held[0] - self.held[1]);
            if self.open_price.is_nan() || self.open_price.abs() >= f64::EPSILON {
                self.float = sign * (self.market - self.open_price * mult * qty);
            }
        } else {
            self.profit = self.broker_profit;
            self.market = self.position_price * mult * qty + sign * self.profit;
            self.float = sign * (self.market - self.open_price * mult * qty);
        }
        if q.option() {
            self.market *= sign;
        }
    }
    fn fields(&self, p: &mut Value, side: &str, other: bool) {
        let suffix = if other { "_other" } else { "" };
        let l = self.lots;
        for (field, value) in [
            ("today", l.today),
            ("his", l.history),
            ("yd", self.yd),
            ("frozen_today", l.frozen[0]),
            ("frozen_his", l.frozen[1]),
            ("frozen", l.frozen[0] + l.frozen[1] + self.exercise),
        ] {
            p[format!("volume_{side}_{field}{suffix}")] = json!(value);
        }
        p[format!("pos_{side}_his{suffix}")] = json!(l.history);
        if side == "long" && other {
            p["pos_long_other"] = json!(l.today);
        } else {
            p[format!("pos_{side}_today{suffix}")] = json!(l.today);
        }
        if side == "long" {
            p[format!("volume_long{suffix}")] = json!(l.today + l.history);
        }
        for (field, value) in [
            ("open_cost", self.open[0]),
            ("position_cost", self.held[0]),
            ("open_price", self.open_price),
            ("position_price", self.position_price),
            ("float_profit", self.float),
            ("position_profit", self.profit),
            ("margin", self.margin),
            ("market_value", self.market),
            ("close_profit", self.closed),
            ("close_profit_by_open", 0.),
        ] {
            p[format!("{field}_{side}{suffix}")] = json!(value);
        }
    }
}

#[derive(Default, Clone, PartialEq)]
struct Quote {
    price: Option<f64>,
    multiple: Option<f64>,
    class: String,
    pre_settlement: Option<f64>,
}
impl Quote {
    fn option(&self) -> bool {
        self.class.ends_with("OPTION")
    }
    fn apply(&mut self, delta: &Value) {
        if let Some(class) = delta["ins_class"].as_str() {
            self.class = class.into();
        }
        for (field, dest) in [
            ("volume_multiple", &mut self.multiple),
            ("pre_settlement", &mut self.pre_settlement),
            ("last_price", &mut self.price),
        ] {
            let value = number(delta, field);
            if value.abs() < 1e20 && (field == "last_price" || value > 0.) {
                *dest = Some(value);
            }
        }
    }
}

#[derive(Default)]
struct Position {
    sides: [Side; 4],
    quote: Quote,
    marked: Option<Quote>,
    disconnected: bool,
    from_query: bool,
    // Yesterday's option value is fixed at the initial cut. Metadata may
    // arrive asynchronously after the first position response.
    previous_value: Option<f64>,
    profit: f64,
    float: f64,
    market: f64,
    fields: Value,
}
impl Position {
    fn combo(&self, sym: &str) -> bool {
        sym.contains('&') || self.quote.class.ends_with("COMBINE")
    }
    fn calculate(&mut self, sym: &str) {
        let combo = self.combo(sym);
        let q = &self.quote;
        let mut p = json!({"last_price":q.price});
        for (i, b) in self.sides.iter_mut().enumerate() {
            b.price(q, if i < 2 { 1. } else { -1. }, combo);
            b.fields(&mut p, if i < 2 { "long" } else { "short" }, i % 2 == 1);
        }
        let [a, b, c, d] = &self.sides;
        p["volume_short"] = json!(c.lots.today + c.lots.history + d.lots.today + d.lots.history);
        let profit = a.profit + b.profit + c.profit + d.profit;
        let float = a.float + b.float + c.float + d.float;
        let spec = a.market + c.market;
        let other = b.market + d.market;
        if q.option() && self.previous_value.is_none() {
            let yd = a.yd + b.yd - c.yd - d.yd;
            if yd == 0 {
                self.previous_value = Some(0.);
            } else if let (Some(m), Some(pre)) = (q.multiple, q.pre_settlement) {
                self.previous_value = Some(yd as f64 * pre * m);
            }
        }
        p["float_profit"] = json!(float);
        p["position_profit"] = json!(profit);
        p["margin"] = json!(a.margin + b.margin + c.margin + d.margin);
        p["close_profit"] = json!(a.closed + b.closed + c.closed + d.closed);
        // This field is separate from the broker's CloseProfitByTrade.
        p["close_profit_by_open"] = json!(0.);
        p["market_value"] = json!(spec);
        p["market_value_other"] = json!(other);
        self.marked = Some(q.clone());
        // The query path compares a candidate record with the published
        // record. Never apply this tolerance to ordinary quote changes.
        if std::mem::take(&mut self.from_query)
            && self.fields.as_object().is_some_and(|old| {
                old.iter().all(|(k, v)| {
                    v == &p[k]
                        || v.as_f64()
                            .zip(p[k].as_f64())
                            .is_some_and(|(x, y)| (x - y).abs() <= 1e-5)
                })
            })
        {
            return;
        }
        self.profit = profit;
        self.float = float;
        self.market = (a.market + b.market) + (c.market + d.market);
        self.fields = p;
    }
    fn missing(&self) -> bool {
        self.sides
            .iter()
            .any(|v| v.quantity > 0 || v.lots.today + v.lots.history > 0)
            && (self.disconnected
                || self
                    .quote
                    .price
                    .is_none_or(|price| price.abs() < f64::EPSILON)
                || self.quote.multiple.is_none_or(|m| m <= 1e-5)
                || self.quote.class.is_empty()
                || !self.profit.is_finite()
                || !self.float.is_finite())
    }
}

#[derive(Default)]
struct Totals {
    profit: f64,
    float: f64,
    market: f64,
    previous: f64,
}

#[derive(Default)]
struct Account {
    balance: f64,     // client equity
    ctp_balance: f64, // client equity plus signed option value
    available: f64,
    profit: f64,
    margin: f64,
    market: f64,
    risk: f64,
    fields: Value,
}
impl Account {
    fn query(&mut self, row: &Value) {
        self.balance = number(row, "ctp_balance");
        self.ctp_balance = self.balance + self.market;
        self.available = number(row, "ctp_available");
        self.profit = number(row, "position_profit");
        self.margin = number(row, "margin");
        if self.balance > 0. {
            self.risk = self.margin / self.balance;
        }
    }
    fn update(&mut self, t: Totals, algorithm: Option<char>) {
        self.ctp_balance += t.market - self.market;
        self.market = t.market;
        let delta = t.profit - self.profit;
        if delta.abs() > 0.01 {
            self.balance += delta;
            self.ctp_balance += delta;
            if self.balance > 0. {
                self.risk = self.margin / self.balance;
            }
            self.available = match algorithm {
                None | Some('1') => self.available + delta,
                Some('2') => self.available - self.profit.min(0.) + t.profit.min(0.),
                Some('3') => self.available - self.profit.max(0.) + t.profit.max(0.),
                _ => self.available,
            };
            self.profit = t.profit;
        }
        self.fields = json!({"balance":self.balance,"ctp_balance":self.ctp_balance,
            "available":self.available,"ctp_available":self.available,"risk_ratio":self.risk,
            "position_profit":self.profit,"float_profit":t.float,"market_value":self.market,
            "pre_option_market_value":t.previous,"margin":self.margin});
    }
}

#[derive(Default)]
pub(crate) struct Valuation {
    prices: Option<market_time::Prices>,
    positions: BTreeMap<String, Position>,
    dirty: BTreeSet<String>,
    pending_quotes: BTreeSet<String>,
    account: Option<Account>,
    pub algorithm: Option<char>,
    pending_trades: bool,
    account_dirty: bool,
    status_changed: bool,
}
impl Valuation {
    fn ensure_position(&mut self, sym: &str) {
        if !self.positions.contains_key(sym) {
            self.positions.insert(sym.to_owned(), Position::default());
            self.seed_price(sym);
        }
    }
    pub fn trade(&mut self, k: &LotKey) {
        let sym = symbol(k);
        self.ensure_position(&sym);
        self.dirty.insert(sym);
        self.pending_trades = true;
    }
    pub fn positions(&mut self, rows: &[Value], live: &Quantities, pending: bool) {
        // Missing rows during an overlapping read must not zero an active
        // side. Replace reported groups independently, clearing only those
        // missing groups whose live quantity is already zero.
        let mut active = BTreeSet::new();
        for (k, lots) in live {
            let sym = symbol(k);
            self.ensure_position(&sym);
            if *lots != (0, 0) {
                active.insert((sym, group(k.4, &k.2)));
            }
        }
        let mut reported = BTreeSet::new();
        for r in rows {
            let sym = format!("{}.{}", s(r, "exchange"), s(r, "instrument"));
            let i = group(s(r, "direction") == "2", s(r, "hedge"));
            self.ensure_position(&sym);
            let pos = self.positions.get_mut(&sym).unwrap();
            let b = &mut pos.sides[i];
            if reported.insert((sym, i)) {
                *b = Side::default();
            }
            b.seed(r);
        }
        for (sym, pos) in &mut self.positions {
            pos.from_query = true;
            for (i, b) in pos.sides.iter_mut().enumerate() {
                let key = (sym.clone(), i);
                if !reported.contains(&key) && !active.contains(&key) {
                    *b = Side {
                        yd: b.yd,
                        closed: b.closed,
                        ..Default::default()
                    };
                }
            }
            self.dirty.insert(sym.clone());
        }
        self.pending_trades = pending;
    }
    pub fn funds(&mut self, rows: &[Value]) {
        if let Some(a) = rows.iter().find(|v| matches!(s(v, "currency"), "" | "CNY")) {
            self.account.get_or_insert_with(Account::default).query(a);
            self.account_dirty = true;
        } else {
            self.account = None;
        }
    }
    pub fn revalue_account(&mut self) {
        self.account_dirty = true;
    }
    pub fn sync_live(&mut self, orders: &BTreeMap<String, Value>, live: &Quantities) {
        let mut lots = BTreeMap::<String, [Lots; 4]>::new();
        for (k, (td, his)) in live {
            let l = &mut lots.entry(symbol(k)).or_default()[group(k.4, &k.2)];
            l.today += td;
            l.history += his;
        }
        for o in orders.values() {
            if crate::book::terminal(o)
                || !matches!(s(o, "offset"), "1" | "3" | "4")
                || s(o, "hedge").is_empty()
            {
                continue;
            }
            let sym = format!("{}.{}", s(o, "exchange"), s(o, "instrument"));
            if let Some(entry) = lots.get_mut(&sym) {
                let l = &mut entry[group(s(o, "direction") == "1", s(o, "hedge"))];
                let split = matches!(s(o, "exchange"), "SHFE" | "INE");
                l.frozen[usize::from(split && s(o, "offset") != "3")] +=
                    n(o, "volume") - n(o, "traded");
            }
        }
        for (sym, mut groups) in lots {
            let Some(p) = self.positions.get_mut(&sym) else {
                continue;
            };
            for (l, sub) in groups.iter_mut().zip(&mut p.sides) {
                if sym.contains('&') {
                    l.frozen = sub.lots.frozen;
                } else if !sym.starts_with("SHFE.") && !sym.starts_with("INE.") {
                    l.frozen[1] = l.history.min(l.frozen[0]);
                    l.frozen[0] -= l.frozen[1];
                }
                if sub.lots != *l {
                    sub.lots = *l;
                    self.dirty.insert(sym.clone());
                }
            }
        }
    }
    pub fn feed(&mut self, quotes: &Value) {
        if let Some(deltas) = quotes.as_object() {
            for (sym, delta) in deltas {
                if self.prices.is_some() {
                    self.timed_quote(sym, delta);
                    continue;
                }
                if let Some(p) = self.positions.get_mut(sym) {
                    // No valid new quote means no synthetic move back to the
                    // query price. Keep the last mark until pricing resumes.
                    let disconnected = p.disconnected;
                    if delta.is_null() || delta["reset"] == true {
                        p.disconnected = true;
                        p.quote.price = p.marked.as_ref().and_then(|q| q.price);
                    }
                    if number(delta, "last_price").abs() < 1e20 {
                        p.disconnected = false;
                    }
                    self.status_changed |= disconnected != p.disconnected;
                    p.quote.apply(delta);
                    self.pending_quotes.insert(sym.clone());
                }
            }
        }
    }
    pub fn refresh_quotes(&mut self) -> Option<Value> {
        for sym in std::mem::take(&mut self.pending_quotes) {
            let p = &self.positions[&sym];
            if !p.disconnected && p.marked.as_ref() != Some(&p.quote) && !p.combo(&sym) {
                self.dirty.insert(sym);
            }
        }
        if self.dirty.is_empty() && !self.status_changed {
            return None;
        }
        Some(self.publish(false))
    }
    pub fn publish(&mut self, full: bool) -> Value {
        let dirty = std::mem::take(&mut self.dirty);
        for sym in &dirty {
            self.positions.get_mut(sym).unwrap().calculate(sym);
        }
        let mut positions = json!({});
        let mut missing = Vec::new();
        let mut totals = Totals::default();
        for (sym, v) in &self.positions {
            if full || dirty.contains(sym) {
                positions[sym] = v.fields.clone();
            }
            if v.combo(sym) {
                continue;
            }
            if v.missing() {
                missing.push(sym);
            }
            if !v.float.is_nan() {
                totals.float += v.float;
            }
            if v.quote.option() {
                totals.market += v.market;
                totals.previous += v.previous_value.unwrap_or(0.);
            } else if !v.profit.is_nan() {
                totals.profit += v.profit;
            }
        }
        let mut accounts = json!({});
        if let Some(a) = self.account.as_mut().filter(|_| full || !dirty.is_empty()) {
            // Repricing uses deltas. Only funds() replaces the broker baseline.
            if !full || self.account_dirty {
                a.update(totals, self.algorithm);
            }
            accounts["CNY"] = a.fields.clone();
        }
        self.account_dirty = false;
        self.status_changed = false;
        json!({"positions":positions,"accounts":accounts,"missing":missing,"pending_trades":self.pending_trades})
    }
}
