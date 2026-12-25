//! Live quantities and broker-query quantities have independent writers.
use super::{orders, turnover_consistent, valuation::Valuation, Rows};
use crate::common::ch;
use ctp2rs::v1alpha1::*;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

pub fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or("")
}
pub fn n(v: &Value, k: &str) -> i64 {
    v[k].as_i64().unwrap_or(0)
}
fn native_key(v: &Value) -> String {
    format!(
        "{}|{}|{}",
        n(v, "front"),
        n(v, "session"),
        s(v, "reference")
    )
}
pub(crate) type LotKey = (String, String, String, String, bool); // exchange, instrument, hedge, unit, long
pub(crate) fn key(v: &Value, long: bool) -> LotKey {
    (
        s(v, "exchange").into(),
        s(v, "instrument").into(),
        s(v, "hedge").into(),
        s(v, "unit").into(),
        long,
    )
}
pub(crate) fn query_lots(p: &Value) -> (i64, i64) {
    let total = n(p, "quantity");
    let today = match (s(p, "exchange"), s(p, "date")) {
        ("SHFE" | "INE", "2") => 0,
        ("SHFE" | "INE", "1") => total,
        _ => n(p, "today"),
    };
    (today, total - today)
}

pub fn trade_key(day: &str, v: &Value) -> String {
    format!(
        "{}|{}|{}|{}|{}|{}",
        day,
        s(v, "exchange"),
        s(v, "trade"),
        s(v, "sys_id"),
        s(v, "direction"),
        s(v, "instrument")
    )
}
fn sys(v: &Value) -> (String, String) {
    (s(v, "exchange").into(), s(v, "sys_id").into())
}
pub fn terminal(v: &Value) -> bool {
    matches!(s(v, "status"), "0" | "2" | "4" | "5")
}
#[derive(Default)]
pub struct Book {
    pub day: String,
    pub front: i64,
    pub session: i64,
    pub max_ref: i64,
    pub initialized: bool,
    seq: u64,
    // Highest joint refresh demand covered by each independent response.
    covered: [u64; 2],
    position_seq: u64,
    funding_seq: u64,
    retrying_position: bool,
    command_errors: Vec<Value>,
    seen_errors: HashSet<(String, bool, i32)>,
    rows: Rows,
    pub(crate) valuation: Valuation,
    live: BTreeMap<LotKey, (i64, i64)>,
    pub orders: BTreeMap<String, Value>,
    trades: BTreeMap<String, Value>,
    aliases: HashMap<String, String>,
    sys_alias: HashMap<(String, String), String>,
    fill_totals: HashMap<(String, String, String), i64>,
    pub requests: HashMap<i32, (String, bool)>,
    pub cancel_pending: HashSet<String>,
    observed: BTreeMap<LotKey, (i64, i64)>,
    pub different: BTreeSet<String>,
    previous_quiet: BTreeSet<String>,
    pub blocked: BTreeSet<String>,
}
impl Book {
    pub fn login(&mut self, r: &Value) -> Result<(), String> {
        self.front = n(r, "front");
        self.session = n(r, "session");
        let raw = s(r, "max_ref").trim();
        self.max_ref = if raw.is_empty() {
            0
        } else {
            raw.parse().map_err(|_| "invalid MaxOrderRef")?
        };
        self.day = s(r, "day").into();
        Ok(())
    }
    pub fn insert_intent(&mut self, p: &Value) -> Result<String, String> {
        let id = s(p, "order_id");
        if id.is_empty() || self.orders.contains_key(id) {
            return Err("duplicate or empty client order id".into());
        }
        self.max_ref = self
            .max_ref
            .checked_add(1)
            .filter(|v| *v > 0 && *v <= 999_999_999_999)
            .ok_or("OrderRef exhausted")?;
        let r = self.max_ref.to_string();
        // Pending rows use the same single-character fields as order callbacks.
        let row = json!({
            "id":id, "front":self.front, "session":self.session, "reference":r, "sys_id":"",
            "exchange":p["exchange_id"], "instrument":p["instrument_id"],
            "direction":ch(if s(p,"direction")=="BUY" {THOST_FTDC_D_Buy} else {THOST_FTDC_D_Sell}),
            "offset":ch(orders::offset(s(p,"offset")).unwrap_or(THOST_FTDC_OF_Close)),
            "offset2":orders::offset(s(p,"offset_leg2")).map(|v| ch(v).to_string()).unwrap_or_default(),
            "swap":p["is_swap_order"]==true, "volume":p["volume"], "traded":0,
            "status":ch(THOST_FTDC_OST_Unknown), "price":p["limit_price"],
            "price_type":ch(match s(p,"price_type") {
                "ANY"=>THOST_FTDC_OPT_AnyPrice, "BEST"=>THOST_FTDC_OPT_BestPrice,
                "FIVELEVEL"=>THOST_FTDC_OPT_FiveLevelPrice, _=>THOST_FTDC_OPT_LimitPrice,
            }),
            "time_condition":ch(if s(p,"time_condition")=="IOC" {THOST_FTDC_TC_IOC} else {THOST_FTDC_TC_GFD}),
            "volume_condition":ch(if s(p,"volume_condition")=="ALL" {THOST_FTDC_VC_CV} else {THOST_FTDC_VC_AV}),
            "date":"", "time":"", "msg":"pending submission"
        });
        self.aliases.insert(native_key(&row), id.to_owned());
        self.orders.insert(id.into(), row);
        Ok(r)
    }
    pub fn order(&mut self, mut row: Value, query: bool) -> Result<(), String> {
        if !s(&row, "day").is_empty() && s(&row, "day") != self.day {
            return Err("order trading day mismatch".into());
        }
        if !(0..=n(&row, "volume")).contains(&n(&row, "traded")) {
            return Err("invalid order traded quantity".into());
        }
        if n(&row, "front") == self.front && n(&row, "session") == self.session {
            if let Ok(r) = s(&row, "reference").parse::<i64>() {
                self.max_ref = self.max_ref.max(r);
            }
        }
        let local = native_key(&row);
        let id = self
            .aliases
            .get(&local)
            .cloned()
            .or_else(|| self.sys_alias.get(&sys(&row)).cloned())
            .unwrap_or_else(|| local.clone());
        self.aliases.insert(local, id.clone());
        if !s(&row, "sys_id").is_empty() {
            self.sys_alias.insert(sys(&row), id.clone());
        }
        if let Some(old) = self.orders.get(&id) {
            if n(old, "volume") != n(&row, "volume") {
                return Err("conflicting order volume".into());
            }
            // Older query rows or an out-of-order working report cannot resurrect terminal orders.
            if terminal(old) && (!terminal(&row) || query) {
                return Ok(());
            }
            if s(&row, "sys_id").is_empty() && !s(old, "sys_id").is_empty() {
                row["sys_id"] = old["sys_id"].clone();
            }
            row["traded"] = json!(n(old, "traded").max(n(&row, "traded")));
        }
        row["traded"] = json!(n(&row, "traded").max(
            *self
                .fill_totals
                .get(&(
                    s(&row, "exchange").into(),
                    s(&row, "sys_id").into(),
                    s(&row, "instrument").into()
                ))
                .unwrap_or(&0)
        ));
        if n(&row, "traded") > n(&row, "volume") {
            return Err("order fills exceed original quantity".into());
        }
        if n(&row, "volume") > 0 && n(&row, "traded") == n(&row, "volume") {
            row["status"] = json!(ch(THOST_FTDC_OST_AllTraded));
        }
        if terminal(&row) {
            self.cancel_pending.remove(&id);
        }
        row["id"] = json!(id);
        self.orders.insert(id, row);
        Ok(())
    }
    pub fn error(&mut self, id: &str, cancel: bool, req: i32, code: i32, reason: &str) {
        if !self.seen_errors.insert((id.into(), cancel, req)) {
            return;
        }
        self.command_errors.push(
            json!({"order_id":id,"cancel":cancel,"code":code,"request_id":req,"reason":reason}),
        );
        if cancel {
            self.cancel_pending.remove(id);
        }
        if let Some(o) = self.orders.get_mut(id) {
            o["msg"] = json!(reason);
            if !cancel && s(o, "sys_id").is_empty() && n(o, "traded") == 0 {
                o["status"] = json!(ch(THOST_FTDC_OST_NoTradeNotQueueing));
            }
        }
    }
    pub fn reject_ref(&mut self, reference: &str, req: i32, cancel: bool, code: i32, reason: &str) {
        let id = self
            .requests
            .get(&req)
            .filter(|(_, c)| *c == cancel)
            .map(|(i, _)| i.clone())
            .or_else(|| {
                self.aliases
                    .get(&format!("{}|{}|{}", self.front, self.session, reference))
                    .cloned()
            });
        if let Some(id) = id {
            self.error(&id, cancel, req, code, reason);
        }
    }
    pub fn trade(&mut self, t: Value, apply: bool) -> Result<bool, String> {
        if let Some(d) = t["day"].as_str() {
            if !d.is_empty() && d != self.day {
                return Err("trade belongs to a different trading day".into());
            }
        }
        if s(&t, "trade").is_empty()
            || s(&t, "exchange").is_empty()
            || s(&t, "instrument").is_empty()
            || t["price"].as_f64().is_none()
            || n(&t, "volume") <= 0
        {
            return Err("invalid CTP trade identity or quantity".into());
        }
        let k = trade_key(&self.day, &t);
        if let Some(old) = self.trades.get(&k) {
            if ["volume", "price", "offset", "hedge", "unit"]
                .iter()
                .any(|f| old[*f] != t[*f])
            {
                return Err("conflicting duplicate trade".into());
            }
            return Ok(false);
        }
        let qty = n(&t, "volume");
        let open = s(&t, "offset") == "0";
        let buy = match s(&t, "direction") {
            "0" => true,
            "1" => false,
            _ => return Err("unsupported trade direction".into()),
        };
        if apply && !s(&t, "instrument").contains('&') {
            let k = key(&t, if open { buy } else { !buy });
            if open {
                self.live.entry(k.clone()).or_default().0 += qty;
            } else if k.0 == "CZCE" && matches!(s(&t, "offset"), "1" | "4") {
                // CZCE allocates a close to speculation first, then the
                // other group. Within each group close history first.
                let mut keys: Vec<_> = self
                    .live
                    .keys()
                    .filter(|id| id.0 == k.0 && id.1 == k.1 && id.3 == k.3 && id.4 == k.4)
                    .cloned()
                    .collect();
                keys.sort_by_key(|id| id.2 != "1");
                let mut left = qty;
                for id in keys {
                    let lot = self.live.get_mut(&id).unwrap();
                    let take = left.min(lot.0 + lot.1);
                    let hist = take.min(lot.1);
                    lot.1 -= hist;
                    lot.0 -= take - hist;
                    left -= take;
                    if left == 0 {
                        break;
                    }
                }
                if left != 0 {
                    return Err("negative live position; account reconciliation required".into());
                }
            } else {
                let lot = self.live.entry(k.clone()).or_default();
                match s(&t, "offset") {
                    "3" => lot.0 -= qty,
                    "1" | "4" if matches!(k.0.as_str(), "SHFE" | "INE") => lot.1 -= qty,
                    "1" | "4" => {
                        let hist = qty.min(lot.1);
                        lot.1 -= hist;
                        lot.0 -= qty - hist;
                    }
                    _ => {
                        return Err(
                            "unsupported CTP close offset; account reconciliation required".into(),
                        )
                    }
                }
                if lot.0 < 0 || lot.1 < 0 {
                    return Err("negative live position; account reconciliation required".into());
                }
            }
            self.valuation.trade(&k);
        }
        let sys = sys(&t);
        if !sys.1.is_empty() {
            let sum = self
                .fill_totals
                .entry((sys.0.clone(), sys.1.clone(), s(&t, "instrument").into()))
                .or_default();
            *sum += qty;
            if let Some(o) = self
                .sys_alias
                .get(&sys)
                .and_then(|id| self.orders.get_mut(id))
                .filter(|o| s(o, "instrument") == s(&t, "instrument"))
            {
                let total = (*sum).max(n(o, "traded"));
                if total > n(o, "volume") {
                    return Err("trade total exceeds original quantity".into());
                }
                o["traded"] = json!(total);
                if total == n(o, "volume") {
                    o["status"] = json!(ch(THOST_FTDC_OST_AllTraded));
                }
            }
        }
        self.trades.insert(k, t);
        Ok(true)
    }
    fn observe(&mut self, positions: &[Value]) -> Result<(), String> {
        self.observed.clear();
        for p in positions {
            if s(p, "exchange").is_empty() || s(p, "instrument").is_empty() {
                return Err("CTP position has no canonical symbol".into());
            }
            let long = match s(p, "direction") {
                "2" => true,
                "3" => false,
                _ => return Err("unsupported CTP position direction".into()),
            };
            let lot = self.observed.entry(key(p, long)).or_default();
            let total = n(p, "quantity");
            let (today, _) = query_lots(p);
            if !(0..=total).contains(&today) {
                return Err("invalid position row".into());
            }
            lot.0 += today;
            lot.1 += total - today;
        }
        Ok(())
    }
    fn sync_combinations(&mut self) {
        // Spread parents are reported by the query. Only legs have a
        // trade-driven quantity, so a parent must not block leg reconciliation.
        for (key, lots) in &mut self.live {
            if key.1.contains('&') {
                *lots = self.observed.get(key).copied().unwrap_or_default();
            }
        }
        for (key, lots) in &self.observed {
            if key.1.contains('&') {
                self.live.insert(key.clone(), *lots);
            }
        }
    }
    fn aligned(&self) -> bool {
        self.live
            .iter()
            .all(|(k, q)| self.observed.get(k).copied().unwrap_or_default() == *q)
            && self
                .observed
                .iter()
                .all(|(k, q)| self.live.get(k).copied().unwrap_or_default() == *q)
    }
    pub fn initialize(&mut self, mut rows: Rows) -> Result<(), String> {
        if self.initialized {
            return Err("duplicate account initialization".into());
        }
        if rows.funds.is_empty() {
            return Err("CTP funds query returned no account".into());
        }
        self.observe(&rows.positions)?;
        self.live = self.observed.clone();
        for order in rows.orders.drain(..) {
            self.order(order, true)?;
        }
        // QUICK history is already reflected in the opening cut.
        for trade in rows.trades.drain(..) {
            self.trade(trade, false)?;
        }
        self.valuation.positions(&rows.positions, &self.live, false);
        self.valuation.funds(&rows.funds);
        self.rows = rows;
        self.position_seq = 1;
        self.funding_seq = 1;
        self.covered = [1, 1];
        self.initialized = true;
        Ok(())
    }
    pub fn trade_count(&self) -> usize {
        self.trades.len()
    }

    /// Apply a complete position response only to the broker financials.
    /// Comparing against fills is diagnostic; it cannot veto a funds reply.
    pub fn position_end(
        &mut self,
        positions: Vec<Value>,
        pair: u64,
        trades_at_send: usize,
    ) -> Result<bool, String> {
        self.observe(&positions)?;
        self.sync_combinations();
        let quiet = trades_at_send == self.trades.len();
        let aligned = self.aligned();
        let behind = !aligned || !turnover_consistent(&positions, self.trades.values(), true);
        self.valuation.positions(&positions, &self.live, behind);
        self.position_seq += 1;
        self.covered[0] = self.covered[0].max(pair);
        // A queued funds request can cover a later fill before the
        // corresponding position request runs. Finish the valuation even
        // if there will be no further funds response or price change.
        if self.covered[1] >= self.covered[0] {
            self.valuation.revalue_account();
        }
        self.rows.positions = positions;
        let confirm = self.audit(quiet);
        // Same quantity can hide a close and reopen. Limit confirmation to
        // one additional position read and never gate the other query.
        self.retrying_position = quiet && aligned && behind && !self.retrying_position;
        Ok(confirm || self.retrying_position)
    }
    pub fn funds_end(&mut self, funds: Vec<Value>, pair: u64) {
        self.valuation.funds(&funds);
        self.rows.funds = funds;
        self.funding_seq += 1;
        self.covered[1] = self.covered[1].max(pair);
    }
    /// Compare both date buckets per direction, hedge and unit, after consuming the batch.
    /// An in-flight fill can explain a mismatch in a dirty round. Only consecutive
    /// quiet discrepancies disable new orders; a cancellation remains available.
    pub fn audit(&mut self, quiet: bool) -> bool {
        let mut diff = BTreeSet::new();
        for k in self.observed.keys().chain(self.live.keys()) {
            if self.observed.get(k).copied().unwrap_or_default()
                != self.live.get(k).copied().unwrap_or_default()
            {
                diff.insert(format!("{}.{}", k.0, k.1));
            }
        }
        self.different = diff;
        if !quiet {
            return false;
        }
        self.blocked = self
            .previous_quiet
            .intersection(&self.different)
            .cloned()
            .collect();
        self.previous_quiet = self.different.clone();
        self.different != self.blocked
    }
    pub fn generation(&self) -> u64 {
        self.seq
    }
    pub fn publish(&mut self) -> Value {
        self.seq += 1;
        self.valuation.sync_live(&self.orders, &self.live);
        let mut live: BTreeMap<String, [i64; 4]> = BTreeMap::new();
        for ((ex, ins, _, _, long), (today, his)) in &self.live {
            let a = live.entry(format!("{ex}.{ins}")).or_default();
            let i = if *long { 0 } else { 2 };
            a[i] += today;
            a[i + 1] += his;
        }
        json!({
            "kind":"snapshot", "marks":self.valuation.publish(true),
            "profit_algorithm":self.valuation.algorithm,
            "command_errors":std::mem::take(&mut self.command_errors),
            "session_id":self.session, "day":self.day, "generation":self.seq,
            "query_generation":self.covered[0].min(self.covered[1]), "position_generation":self.position_seq, "funding_generation":self.funding_seq,
            "position_discrepancies":self.different, "blocked_symbols":self.blocked,
            "funds":self.rows.funds, "positions":self.rows.positions, "live":live,
            "orders":self.orders.values().collect::<Vec<_>>(),
            "trades":self.trades.values().collect::<Vec<_>>()
        })
    }
}
