//! CTP reports live lots and query-based financials on different clocks.
//! No trade price, provisional fee or estimated margin enters the query basis.
use super::book::{n, query_lots, s, terminal, LotKey};
use crate::market::{Link, Tick};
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
        let (today, his) = query_lots(row);
        let split = matches!(s(row, "exchange"), "SHFE" | "INE");
        let bucket = usize::from(split && s(row, "date") == "2");
        if !split || bucket == 1 {
            self.yd += n(row, "yd");
        }
        self.closed += number(row, "close_profit");
        if today + his == 0 {
            return;
        }
        self.quantity += today + his;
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
    prices: Option<Prices>,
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
        for (k, (today, his)) in live {
            let l = &mut lots.entry(symbol(k)).or_default()[group(k.4, &k.2)];
            l.today += today;
            l.history += his;
        }
        for o in orders.values() {
            if terminal(o) || !matches!(s(o, "offset"), "1" | "3" | "4") || s(o, "hedge").is_empty()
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

// Dual-source pricing. Only the owner of Valuation (the TD worker) selects prices.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Source {
    Quote,
    Ctp,
}

struct Selected {
    source: Source,
    tick: Tick,
    valid: bool,
}

// Separate from Quote::PartialEq: a newer time with the same price only
// advances the watermark. One Valuation belongs to one TD login.
struct Prices {
    day: u32,
    latest: BTreeMap<String, Selected>,
}

impl Valuation {
    pub(super) fn feed_market(&mut self, link: &Link) {
        link.drain_prices(|symbol, reset, tick| {
            if reset {
                self.reset_source(symbol, Source::Ctp);
            }
            if let Some(tick) = tick {
                self.price(symbol, Source::Ctp, tick);
            }
        });
    }

    pub(crate) fn enable_timed_prices(&mut self, day: &str) {
        self.prices = Some(Prices {
            day: day.parse().expect("validated TD trading day"),
            latest: BTreeMap::new(),
        });
    }

    fn price(&mut self, symbol: &str, source: Source, tick: Tick) {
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
    fn seed_price(&mut self, symbol: &str) {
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

    fn reset_source(&mut self, symbol: &str, source: Source) {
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

    fn timed_quote(&mut self, symbol: &str, fields: &Value) {
        let day = self
            .prices
            .as_ref()
            .expect("dual-source prices enabled")
            .day;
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
            // A static or slower Quote can supply a missing settlement basis.
            // It must never replace the selected price or rebase yesterday's lots.
            let pre = number(fields, "pre_settlement");
            if p.quote.pre_settlement.is_none()
                && p.previous_value.is_none()
                && pre > 0.
                && pre < 1e20
                && fields
                    .get("timestamp_us")
                    .is_none_or(|t| t.as_i64().is_some_and(|us| Tick::valid_time(us, day)))
            {
                p.quote.pre_settlement = Some(pre);
            }
            self.pending_quotes.insert(symbol.to_owned());
        }
        if let Some(us) = fields["timestamp_us"].as_i64() {
            self.price(
                symbol,
                Source::Quote,
                Tick {
                    day,
                    us,
                    price: number(fields, "last_price"),
                    pre_settlement: number(fields, "pre_settlement"),
                },
            );
        }
    }
}

#[cfg(test)]
mod tests {
    //! Exercise the production time selector without a vendor connection.
    use super::{Source, Tick, Valuation};
    use crate::trader::{book::Book, Rows};
    use serde_json::{json, Value};

    const SYMBOL: &str = "DCE.m2705";
    const DAY: u32 = 20261211;
    const OPEN_US: i64 = 1_796_954_400_000_000; // 2026-12-11 10:00:00 +08:00

    fn ctp_tick(ms: i64, price: f64) -> Tick {
        Tick {
            day: DAY,
            us: OPEN_US + ms * 1000,
            price,
            pre_settlement: 95.,
        }
    }

    fn account() -> Book {
        let mut book = Book::default();
        book.login(&json!({"day":DAY.to_string()})).unwrap();
        book.initialize(Rows {
            positions: vec![
                json!({"exchange":"DCE","instrument":"m2705","hedge":"1","direction":"2",
                "quantity":3,"today":1,"yd":2,"open_cost":2800,"position_cost":2900,
                "margin":18,"position_profit":100,"close_profit":0}),
            ],
            funds: vec![
                json!({"currency":"CNY","ctp_balance":101,"ctp_available":81,
                "margin":18,"position_profit":100}),
            ],
            ..Rows::default()
        })
        .unwrap();
        book.publish();
        book
    }

    fn quote(us: i64, last_price: f64) -> Value {
        json!({"timestamp_us":OPEN_US + us,"last_price":last_price})
    }

    fn verify_mark(marks: &Value, price: f64, balance: f64) {
        let position = &marks["positions"][SYMBOL];
        let funds = &marks["accounts"]["CNY"];
        assert_eq!(position["last_price"], price);
        assert_eq!(position["pos_long_today"], 1);
        assert_eq!(position["pos_long_his"], 2);
        assert_eq!(position["position_profit"], 30. * price - 2900.);
        assert_eq!(funds["balance"], balance);
        assert_eq!(funds["available"], balance - 20.);
        assert_eq!(funds["margin"], 18.);
    }

    #[test]
    fn option_settlement_is_independent_of_the_latest_price() {
        for stamp in [None, Some(OPEN_US), Some(OPEN_US + 2_000_000)] {
            let mut book = account();
            let v = &mut book.valuation;
            v.enable_timed_prices("20261211");
            let mut best = ctp_tick(2000, 102.);
            best.pre_settlement = f64::NAN;
            v.price(SYMBOL, Source::Ctp, best);
            v.timed_quote(SYMBOL, &json!({"ins_class":"OPTION", "volume_multiple":10}));
            assert_eq!(
                v.refresh_quotes().unwrap()["accounts"]["CNY"]["pre_option_market_value"],
                0.
            );
            // Yesterday's day-session quote cannot set today's settlement basis.
            v.timed_quote(
                SYMBOL,
                &json!({"timestamp_us":OPEN_US-86_400_000_000_i64,
                                          "last_price":80, "pre_settlement":80}),
            );
            v.timed_quote(SYMBOL, &json!({"pre_settlement":-1}));
            assert!(v.refresh_quotes().is_none());
            let mut fields = json!({"pre_settlement":95});
            if let Some(us) = stamp {
                fields["timestamp_us"] = json!(us);
                fields["last_price"] = json!(91);
            }
            v.timed_quote(SYMBOL, &fields);
            let mark = v.refresh_quotes().unwrap();
            assert_eq!(mark["positions"][SYMBOL]["last_price"], 102.);
            assert_eq!(mark["accounts"]["CNY"]["pre_option_market_value"], 1900.);
            v.timed_quote(
                SYMBOL,
                &json!({"timestamp_us": OPEN_US+3_000_000, "last_price":103,
                                          "pre_settlement":99}),
            );
            let newer = v.refresh_quotes().unwrap();
            assert_eq!(newer["accounts"]["CNY"]["pre_option_market_value"], 1900.);
            assert_eq!(newer["positions"][SYMBOL]["last_price"], 103.);
        }
    }

    #[test]
    fn newer_only_under_reordering_and_equal_prices() {
        let mut book = account();
        let v = &mut book.valuation;
        v.enable_timed_prices("20261211");
        v.feed(&json!({SYMBOL:{"timestamp_us":OPEN_US,"last_price":100,"volume_multiple":10,"ins_class":"FUTURE"}}));
        verify_mark(&v.refresh_quotes().unwrap(), 100., 101.);
        v.price(SYMBOL, Source::Ctp, ctp_tick(2100, 102.));
        verify_mark(&v.refresh_quotes().unwrap(), 102., 161.);
        v.timed_quote(SYMBOL, &quote(1_950_000, 99.));
        v.timed_quote(SYMBOL, &quote(2_100_000, 98.));
        assert!(v.refresh_quotes().is_none());
        v.timed_quote(SYMBOL, &quote(2_100_001, 103.));
        v.price(SYMBOL, Source::Ctp, ctp_tick(2100, 96.));
        verify_mark(&v.refresh_quotes().unwrap(), 103., 191.);
        // Same price advances time without repricing.
        v.price(SYMBOL, Source::Ctp, ctp_tick(3000, 103.));
        v.timed_quote(SYMBOL, &quote(2_999_999, 150.));
        assert!(v.refresh_quotes().is_none());
        v.reset_source(SYMBOL, Source::Quote);
        assert!(v.refresh_quotes().is_none());
        v.reset_source(SYMBOL, Source::Ctp);
        assert_eq!(v.refresh_quotes().unwrap()["missing"], json!([SYMBOL]));
        v.timed_quote(SYMBOL, &quote(2_999_999, 150.));
        assert!(v.refresh_quotes().is_none());
        v.timed_quote(SYMBOL, &quote(3_000_001, 104.));
        verify_mark(&v.refresh_quotes().unwrap(), 104., 221.);
        assert_eq!(book.publish()["query_generation"], 1);
    }

    #[test]
    fn independent_sessions_days_and_symbols_reject_bad_ticks() {
        for bad in [f64::NAN, f64::INFINITY, f64::MAX, 0.] {
            assert!(!ctp_tick(1, bad).valid(DAY));
        }
        assert!(!ctp_tick(1000, 100.).valid(20261214));
        assert!(!Tick {
            us: 0,
            ..ctp_tick(0, 1.)
        }
        .valid(DAY));
        assert!(!Tick {
            day: 20261214,
            ..ctp_tick(0, 1.)
        }
        .valid(20261214));
        let mut a = account();
        let mut b = account();
        for book in [&mut a, &mut b] {
            book.valuation.enable_timed_prices("20261211");
            book.valuation
                .feed(&json!({SYMBOL:{"volume_multiple":10,"ins_class":"FUTURE"}}));
        }
        a.valuation.price(SYMBOL, Source::Ctp, ctp_tick(2100, 102.));
        b.valuation.price(SYMBOL, Source::Ctp, ctp_tick(1000, 101.));
        a.valuation
            .price("DCE.a2705", Source::Ctp, ctp_tick(1000, 50.));
        assert!(!a.valuation.positions.contains_key("DCE.a2705"));
        verify_mark(&a.valuation.refresh_quotes().unwrap(), 102., 161.);
        verify_mark(&b.valuation.refresh_quotes().unwrap(), 101., 131.);
        let v = &mut a.valuation;
        v.enable_timed_prices("20261214");
        // Friday night and Saturday morning belong to the same trading day.
        let night = Tick {
            day: 20261214,
            us: 1_796_994_000_000_000,
            ..ctp_tick(0, 105.)
        };
        v.price(SYMBOL, Source::Ctp, night);
        verify_mark(&v.refresh_quotes().unwrap(), 105., 251.);
        v.timed_quote(
            SYMBOL,
            &json!({"timestamp_us":1_797_004_860_000_000_i64,"last_price":106}),
        );
        v.price(SYMBOL, Source::Ctp, night);
        verify_mark(&v.refresh_quotes().unwrap(), 106., 281.);
    }

    #[test]
    fn md_before_position_and_late_contract_metadata() {
        let mut v = Valuation::default();
        v.enable_timed_prices("20261211");
        v.price(SYMBOL, Source::Ctp, ctp_tick(2100, 102.));
        assert!(v.positions.is_empty());
        v.trade(&(
            "DCE".into(),
            "m2705".into(),
            "1".into(),
            String::new(),
            true,
        ));
        v.timed_quote(
            SYMBOL,
            &json!({"last_price":99,"timestamp_us":OPEN_US,"volume_multiple":10,"ins_class":"FUTURE"}),
        );
        v.timed_quote(SYMBOL, &json!({"last_price":150}));
        v.timed_quote(SYMBOL, &json!({"timestamp_us":OPEN_US+10_000_000}));
        let p = &v.positions[SYMBOL];
        assert_eq!(p.quote.price, Some(102.));
        assert_eq!(p.quote.multiple, Some(10.));
        assert_eq!(p.quote.class, "FUTURE");
    }
}
