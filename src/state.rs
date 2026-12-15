//! Single writer for the initial account cut. Native callbacks never publish partial rows.
use crate::pacing::QueryPacer;
use crossbeam_channel::{Receiver, Sender};
use serde_json::{json, Value};
use std::time::{Duration, Instant};

// Minimum spacing before any flow-control feedback from the SDK.
pub const QUERY_POLL: Duration = Duration::from_millis(10);
const MARK_INTERVAL: Duration = Duration::from_millis(500);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Connect,
    Authenticate,
    Login,
    Settlement,
    Positions,
    Funds,
    TradingParams,
    Orders,
    Trades,
}
impl Phase {
    pub fn name(self) -> &'static str {
        match self {
            Self::Connect => "connect",
            Self::Authenticate => "authenticate",
            Self::Login => "login",
            Self::Settlement => "settlement_confirm",
            Self::Positions => "positions",
            Self::Funds => "funds",
            Self::TradingParams => "trading_params",
            Self::Orders => "orders",
            Self::Trades => "trades",
        }
    }
    fn next(self) -> Self {
        use Phase::*;
        match self {
            Connect => Authenticate,
            Authenticate => Login,
            Login => Settlement,
            Settlement => Positions,
            Positions => Funds,
            Funds | TradingParams => Orders,
            Orders => Trades,
            Trades => unreachable!("the initial cut ends at Trades"),
        }
    }
    pub(crate) fn query(self) -> bool {
        matches!(
            self,
            Self::Positions | Self::Funds | Self::TradingParams | Self::Orders | Self::Trades
        )
    }
}
pub enum SpiEvent {
    Statement(i32, bool, i32, Option<crate::queries::Part>),
    Margin(i32, bool, i32, Option<crate::margin::MarginRow>),
    Records(crate::query_rows::RowKind, i32, bool, i32, Option<Value>),
    Connected,
    Disconnected(i32),
    Order(Value),
    Trade(Value),
    Reject(i32, String, bool, i32, String),
    Reply(Phase, i32, bool, i32, Option<Value>),
    Error(i32, i32),
}
pub trait Driver {
    fn md(&self) -> Option<&crate::md::Link> {
        None
    }
    fn request(&self, phase: Phase, id: i32) -> i32;
    fn margin(&self, exchange: &str, instrument: &str, id: i32) -> i32;
    fn records(
        &self,
        kind: crate::query_rows::RowKind,
        exchange: &str,
        instrument: &str,
        id: i32,
    ) -> i32;
    fn statement(&self, date: u32, id: i32) -> i32;
    fn place(&self, p: &Value, reference: &str, id: i32) -> Result<i32, String>;
    fn cancel(&self, o: &Value, id: i32) -> Result<i32, String>;
}
#[derive(Default)]
pub struct Rows {
    pub positions: Vec<Value>,
    pub funds: Vec<Value>,
    pub orders: Vec<Value>,
    pub trades: Vec<Value>,
}
impl Rows {
    fn add(&mut self, p: Phase, v: Value) {
        match p {
            Phase::Positions => self.positions.push(v),
            Phase::Funds => self.funds.push(v),
            Phase::Orders => self.orders.push(v),
            Phase::Trades => self.trades.push(v),
            _ => (),
        }
    }
}
// QUICK needs one consistent opening cut. After it is published the
// runtime cannot transition back into the order/trade history phases.
fn bootstrap<D: Driver>(
    d: &D,
    incoming: &Receiver<SpiEvent>,
    stop: &Receiver<()>,
    out: &Sender<Value>,
    timeout: Duration,
    gap: Duration,
) -> Result<Option<(crate::book::Book, i32, QueryPacer)>, String> {
    use Phase::*;
    let mut book = crate::book::Book::default();
    let mut phase = Connect;
    let mut id = 0i32;
    let mut pace = QueryPacer::new(gap);
    let deadline = pace.next + timeout;
    let mut rows = Rows::default();
    let mut dirty = false;
    let mut seen = std::collections::HashSet::new();
    let mut params_requested = false;
    loop {
        if out
            .send(json!({"kind":"phase","phase":phase.name()}))
            .is_err()
        {
            return Ok(None);
        }
        let mut accepted = phase == Connect;
        if !accepted {
            id = id
                .checked_add(1)
                .filter(|v| *v < 1_000_000_000)
                .ok_or("request id exhausted")?;
        }
        loop {
            if stop.try_recv().is_ok() {
                return Ok(None);
            }
            let now = Instant::now();
            if now >= deadline {
                return Err(format!("CTP {} timed out", phase.name()));
            }
            if !accepted && now >= pace.next {
                let rc = d.request(phase, id);
                if phase.query() {
                    pace.record(rc, Instant::now());
                }
                match rc {
                    0 => accepted = true,
                    -2 | -3 if phase.query() => (), // Same request ID, deferred by the pacer.
                    _ if phase == TradingParams => break,
                    _ => return Err(format!("CTP {} local return {rc}", phase.name())),
                }
            }
            let wake = if accepted {
                deadline
            } else {
                pace.next.min(deadline)
            };
            let ev = crossbeam_channel::select! {
                recv(stop)->_=>return Ok(None),
                recv(incoming)->v=>v.map_err(|_|"CTP callback stream closed")?,
                default(wake.saturating_duration_since(Instant::now()))=>continue
            };
            match ev {
                SpiEvent::Connected if phase == Connect => break,
                SpiEvent::Disconnected(code) => {
                    return Err(format!(
                        "CTP disconnected during {} (reason {})",
                        phase.name(),
                        code
                    ))
                }
                SpiEvent::Order(_) => dirty |= phase.query(),
                SpiEvent::Trade(t) => {
                    seen.insert(crate::book::trade_key("", &t));
                    dirty |= phase.query();
                }
                SpiEvent::Error(n, code) if accepted && n == id && code != 0 => {
                    if phase == TradingParams {
                        book.valuation.algorithm = None;
                        break;
                    }
                    return Err(format!("CTP {} ErrorID={code}", phase.name()));
                }
                SpiEvent::Reply(p, n, last, code, row) if accepted && p == phase && n == id => {
                    if code != 0 {
                        if p == TradingParams {
                            book.valuation.algorithm = None;
                            break;
                        }
                        return Err(format!("CTP {} ErrorID={code}", phase.name()));
                    }
                    if let Some(v) = row {
                        match p {
                            TradingParams => {
                                book.valuation.algorithm =
                                    crate::book::s(&v, "algorithm").chars().next()
                            }
                            Login => book.login(&v)?,
                            _ => rows.add(p, v),
                        }
                    }
                    if last {
                        break;
                    }
                }
                _ => (),
            }
        }
        if phase == Login && (book.day.len() != 8 || !book.day.bytes().all(|b| b.is_ascii_digit()))
        {
            return Err("CTP login returned no valid trading day".into());
        }
        phase = match phase {
            Funds if !params_requested => {
                params_requested = true;
                TradingParams
            }
            Trades => {
                let covered = seen.iter().all(|k| {
                    rows.trades
                        .iter()
                        .any(|t| crate::book::trade_key("", t) == *k)
                });
                if !dirty && covered && turnover_consistent(&rows.positions, &rows.trades, false) {
                    book.initialize(rows)?;
                    return Ok(Some((book, id, pace)));
                }
                rows = Rows::default();
                dirty = false;
                Positions
            }
            _ => phase.next(),
        };
    }
}

fn runtime_snapshot(book: &mut crate::book::Book, queries: &crate::queries::Queries) -> Value {
    let mut snapshot = book.publish();
    snapshot["query_stats"] = queries.stats();
    snapshot
}

pub fn drive<D: Driver>(
    d: &D,
    incoming: &Receiver<SpiEvent>,
    stop: &Receiver<()>,
    out: &Sender<Value>,
    commands: &Receiver<Value>,
    timeout: Duration,
    gap: Duration,
) -> Result<(), String> {
    use crate::queries::{Queries, Refresh};
    let Some((mut book, mut id, mut pace)) = bootstrap(d, incoming, stop, out, timeout, gap)?
    else {
        return Ok(());
    };
    let mut command_id = 1_000_000_000i32;
    let mut reads = Queries::default();
    if out.send(runtime_snapshot(&mut book, &reads)).is_err() {
        return Ok(());
    }
    let md = d.md();
    let _worker = md.and_then(|link| {
        book.valuation.enable_timed_prices(&book.day);
        link.start(book.day.parse().expect("validated TD day"))
    });
    let disabled = crossbeam_channel::never();
    let prices = md.map_or(&disabled, |link| &link.prices_ready);
    let mut next_mark = Instant::now() + MARK_INTERVAL;
    loop {
        if stop.try_recv().is_ok() {
            return Ok(());
        }
        let now = Instant::now();
        if now >= next_mark {
            if let Some(marks) = book.valuation.refresh_quotes() {
                if let Some(link) = md {
                    link.send_mark(out, book.generation(), marks)?;
                } else if out.send(json!({"kind":"mark","marks":marks})).is_err() {
                    return Ok(());
                }
            }
            next_mark = Instant::now() + MARK_INTERVAL;
        }
        reads.tick(d, book.trade_count(), &mut pace, &mut id, out)?;
        let wake = reads
            .wake(pace.next)
            .map_or(next_mark, |t| t.min(next_mark));
        let wait = wake.saturating_duration_since(Instant::now());
        let ev = crossbeam_channel::select! {
            recv(stop)->_=>return Ok(()),
            recv(prices)->_=>{
                if let Some(link)=md {link.feed(&mut book.valuation);}
                continue;
            },
            recv(commands)->v=>{
                let p=v.map_err(|_| "native command channel closed")?;
                if p["aid"]=="market" {
                    book.valuation.feed(&p["quotes"]);
                    continue;
                }
                if p["aid"]=="qry_rows" {
                    use crate::{book::s,query_rows::{RowKind,RowQuery}};
                    let kind=RowKind::parse(s(&p,"query")).ok_or("unknown row query")?;
                    let query=RowQuery::new(p["token"].as_u64().ok_or("missing query token")?,kind,
                        s(&p,"exchange"),s(&p,"instrument"),s(&p,"product"));
                    reads.records(query,Instant::now(),timeout);
                    continue;
                }
                if p["aid"]=="qry_margin_rate" {
                    let query=crate::margin::MarginQuery::new(
                        p["token"].as_u64().ok_or("missing margin request token")?,
                        crate::book::s(&p,"exchange"),crate::book::s(&p,"instrument"));
                    reads.margin(query,Instant::now(),timeout);
                    continue;
                }
                if p["aid"]=="qry_settlement_info" {
                    let date=p["date"].as_u64().and_then(|v|u32::try_from(v).ok()).ok_or("invalid query date")?;
                    reads.statement(date,Instant::now(),timeout);
                    continue;
                }
                if p["aid"]=="refresh" {
                    reads.refresh(Instant::now());
                    continue;
                }
                dispatch_command(&mut command_id,&mut book,d,p,out)?;
                continue;
            },
            recv(incoming)->v=>v.map_err(|_| "CTP callback stream closed")?,
            default(wait)=>continue
        };
        match ev {
            SpiEvent::Records(kind, req, last, code, row) => {
                reads.records_reply(kind, req, last, code, row, out)
            }
            SpiEvent::Margin(req, last, code, row) => reads.margin_reply(req, last, code, row, out),
            SpiEvent::Statement(req, last, code, part) => {
                reads.statement_reply(req, last, code, part, out)
            }
            SpiEvent::Connected => (),
            SpiEvent::Disconnected(code) => {
                return Err(format!("CTP disconnected during ready (reason {code})"))
            }
            SpiEvent::Error(req, code) => {
                if code != 0 && !reads.error(req, code, out) {
                    if let Some((client, cancel)) = book.requests.get(&req).cloned() {
                        book.error(&client, cancel, req, code, &format!("CTP ErrorID={code}"));
                        let _ = out.send(runtime_snapshot(&mut book, &reads));
                    }
                }
            }
            SpiEvent::Reject(req, r, cancel, code, message) => {
                book.reject_ref(
                    &r,
                    req,
                    cancel,
                    code,
                    &format!(
                        "CTP {} ErrorID={code} {message}",
                        if cancel { "cancel" } else { "insert" }
                    ),
                );
                let _ = out.send(runtime_snapshot(&mut book, &reads));
            }
            SpiEvent::Order(o) => {
                book.order(o, false)?;
                reads.funds(Instant::now());
                let _ = out.send(runtime_snapshot(&mut book, &reads));
            }
            SpiEvent::Trade(t) => {
                if book.trade(t, true)? {
                    reads.refresh(Instant::now());
                    let _ = out.send(runtime_snapshot(&mut book, &reads));
                }
            }
            SpiEvent::Reply(p, n, last, err, row) => {
                let Some(result) = reads.reply(p, n, last, err, row, out) else {
                    continue;
                };
                match result.kind {
                    Refresh::Positions => {
                        if book.position_end(result.rows, result.pair, result.trades_at_send)? {
                            reads.confirm_positions(Instant::now());
                        }
                    }
                    Refresh::Funds => {
                        if result.rows.is_empty() {
                            let _=out.send(json!({"kind":"refresh_error","query":"funds","error":"CTP funds query returned no account"}));
                            continue;
                        }
                        book.funds_end(result.rows, result.pair);
                    }
                }
                if out.send(runtime_snapshot(&mut book, &reads)).is_err() {
                    return Ok(());
                }
            }
        }
    }
}
// Opening and closing turnover by side, hedge and unit protects the initial baseline.
// Querying trade history again cannot make an already delivered fill new.
pub(crate) fn turnover_consistent<'a>(
    positions: &[Value],
    trades: impl IntoIterator<Item = &'a Value>,
    initialized: bool,
) -> bool {
    use crate::book::{key, n, s, trade_key};
    use std::collections::{BTreeMap, HashSet};
    let mut expected = BTreeMap::new();
    let mut actual = BTreeMap::new();
    let mut seen = HashSet::new();
    // A CZCE closing report can be split across speculation and other
    // groups. The original hedge label alone cannot reconcile that split.
    // Actual remaining quantities are still checked per key in Book.
    let turnover_key = |v: &Value, long: bool| {
        let mut id = key(v, long);
        if id.0 == "CZCE" {
            id.2.clear();
        }
        id
    };
    for row in positions {
        if s(row, "instrument").contains('&') {
            continue;
        }
        let e = expected
            .entry(turnover_key(row, s(row, "direction") == "2"))
            .or_insert((0, 0));
        e.0 += n(row, "opened");
        e.1 += n(row, "closed");
    }
    for t in trades {
        if s(t, "instrument").contains('&') || !seen.insert(trade_key("", t)) {
            continue;
        }
        let open = s(t, "offset") == "0";
        let long = (s(t, "direction") == "0") == open;
        let e = actual.entry(turnover_key(t, long)).or_insert((0, 0));
        if open {
            e.0 += n(t, "volume");
        } else {
            e.1 += n(t, "volume");
        }
    }
    // After startup a fully closed side may be omitted. Book also verifies
    // both live buckets are flat and that no known fill is missing.
    actual.retain(|k, v| *v != (0, 0) && (!initialized || expected.contains_key(k) || v.0 > v.1));
    expected.retain(|_, v| *v != (0, 0));
    actual == expected
}

fn dispatch_command<D: Driver>(
    counter: &mut i32,
    book: &mut crate::book::Book,
    d: &D,
    p: Value,
    out: &Sender<Value>,
) -> Result<(), String> {
    use crate::book::s;
    *counter = counter
        .checked_add(1)
        .ok_or("command request id exhausted")?;
    let id = *counter;
    let client = s(&p, "order_id").to_owned();
    let cancel = s(&p, "aid") == "cancel_order";
    let session_id = book.session;
    let notice = |msg: &str| {
        let _ = out.send(json!({"kind":"command_notice","order_id":client,"reason":msg,"session_id":session_id,"code":if cancel{354}else if msg=="duplicate or empty client order id"{357}else{330}}));
    };
    let result = if cancel {
        let Some(o) = book.orders.get(&client) else {
            notice("unknown order id");
            return Ok(());
        };
        if crate::book::terminal(o) || !book.cancel_pending.insert(client.clone()) {
            return Ok(());
        }
        d.cancel(o, id)
    } else {
        let reference = match book.insert_intent(&p) {
            Ok(r) => r,
            Err(e) => {
                notice(&e);
                let _ = out.send(book.publish());
                return Ok(());
            }
        };
        let exchange = s(&p, "exchange_id");
        let instrument = s(&p, "instrument_id");
        let blocked = |ins: &str| book.blocked.contains(&format!("{exchange}.{ins}"));
        if blocked(instrument)
            || crate::orders::legs(instrument).is_some_and(|(a, b)| blocked(a) || blocked(b))
        {
            Err("unresolved broker position discrepancy; insert disabled for this symbol".into())
        } else {
            d.place(&p, &reference, id)
        }
    };
    match result {
        Ok(0) => {
            book.requests.insert(id, (client.clone(), cancel));
        }
        Ok(rc) => book.error(&client, cancel, id, rc, &format!("CTP local return {rc}")),
        Err(e) => book.error(&client, cancel, id, if cancel { -1 } else { 330 }, &e),
    }
    let _ = out.send(book.publish());
    Ok(())
}

#[cfg(test)]
#[path = "state_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "schedule_tests.rs"]
mod schedule_tests;
