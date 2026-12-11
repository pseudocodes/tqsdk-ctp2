//! Single writer for the initial account cut. Native callbacks never publish partial rows.
use crossbeam_channel::{Receiver, Sender};
use serde_json::{json, Value};
use std::time::{Duration, Instant};

// Shared by all broker reads in one logged-in TraderApi session.
pub const QUERY_INTERVAL: Duration = Duration::from_millis(1100);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Connect,
    Authenticate,
    Login,
    Settlement,
    Positions,
    Funds,
    Orders,
    Trades,
    Ready,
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
            Self::Orders => "orders",
            Self::Trades => "trades",
            Self::Ready => "ready",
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
            Funds => Orders,
            Orders => Trades,
            Trades => Ready,
            Ready => Positions,
        }
    }
    pub(crate) fn query(self) -> bool {
        matches!(
            self,
            Self::Positions | Self::Funds | Self::Orders | Self::Trades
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
pub fn drive<D: Driver>(
    d: &D,
    incoming: &Receiver<SpiEvent>,
    stop: &Receiver<()>,
    out: &Sender<Value>,
    commands: &Receiver<Value>,
    timeout: Duration,
    gap: Duration,
) -> Result<(), String> {
    use Phase::*;
    let phase_msg = |p: Phase| {
        let _ = out.send(json!({"kind":"phase","phase":p.name()}));
    };
    let mut phase = Connect;
    phase_msg(phase);
    let mut id = 0i32;
    let mut command_id = 1_000_000_000i32;
    let mut scheduled: Option<Instant> = None;
    let mut inflight = false;
    let mut deadline = Instant::now() + timeout;
    let mut next_query = Instant::now();
    let mut rows = Rows::default();
    let mut dirty = false;
    let mut day = String::new();
    let mut book = crate::book::Book::default();
    let mut startup_fills = std::collections::HashSet::new();
    let mut reads = crate::queries::Queries::default();
    let mut deferred_refresh = false;
    loop {
        if stop.try_recv().is_ok() {
            return Ok(());
        }
        let now = Instant::now();
        reads.tick(
            d,
            phase == Ready && !deferred_refresh,
            &mut next_query,
            gap,
            &mut id,
            out,
        )?;
        if deferred_refresh && phase == Ready && !reads.inflight() {
            deferred_refresh = false;
            phase = Positions;
            deadline = now + timeout;
            dirty = false;
            rows = Rows::default();
            phase_msg(phase);
            scheduled = Some(next_query.max(now));
        }
        if phase != Ready && now >= deadline {
            return Err(format!("CTP {} timed out", phase.name()));
        }
        if scheduled.is_some_and(|t| now >= t) {
            scheduled = None;
            id = id
                .checked_add(1)
                .filter(|v| *v < 1_000_000_000)
                .ok_or("request id exhausted")?;
            let rc = d.request(phase, id);
            if phase.query() {
                next_query = Instant::now() + gap;
            }
            if phase.query() && matches!(rc, -2 | -3) {
                scheduled = Some(next_query);
            } else if rc != 0 {
                return Err(format!("CTP {} local return {}", phase.name(), rc));
            } else {
                inflight = true;
            }
        }
        let wait = if phase == Ready {
            Duration::from_secs(3600)
        } else {
            scheduled
                .unwrap_or(deadline)
                .min(deadline)
                .saturating_duration_since(Instant::now())
        };
        let wait = reads.wake(phase == Ready, next_query).map_or(wait, |t| {
            wait.min(t.saturating_duration_since(Instant::now()))
        });
        let ev = crossbeam_channel::select! {
            recv(stop)->_=>return Ok(()),
            recv(commands)->v=>{
                let p=v.map_err(|_| "native command channel closed")?;
                if !book.initialized{return Err("command before account initialization".into());}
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
                    if reads.inflight(){deferred_refresh=true;continue}
                    if phase==Ready {
                        phase=Positions;deadline=Instant::now()+timeout;dirty=false;rows=Rows::default();
                        phase_msg(phase);scheduled=Some(next_query.max(Instant::now()));
                    }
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
                reads.records_reply(kind, req, last, code, row, out);
                continue;
            }
            SpiEvent::Margin(req, last, code, row) => {
                reads.margin_reply(req, last, code, row, out);
                continue;
            }
            SpiEvent::Statement(req, last, code, part) => {
                reads.statement_reply(req, last, code, part, out);
                continue;
            }
            SpiEvent::Error(req, code) if reads.error(req, code, out) => continue,
            SpiEvent::Connected if phase == Connect => phase = Authenticate,
            SpiEvent::Connected => continue,
            // Never continue using an old session as a synchronized account.
            SpiEvent::Disconnected(code) => {
                return Err(format!(
                    "CTP disconnected during {} (reason {})",
                    phase.name(),
                    code
                ))
            }
            SpiEvent::Error(n, code) if inflight && n == id && code != 0 => {
                return Err(format!("CTP {} ErrorID={}", phase.name(), code))
            }
            SpiEvent::Error(req, code) => {
                if code != 0 {
                    if let Some((client, cancel)) = book.requests.get(&req).cloned() {
                        book.error(&client, cancel, req, code, &format!("CTP ErrorID={code}"));
                        let _ = out.send(book.publish());
                    }
                }
                continue;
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
                if book.initialized {
                    let _ = out.send(book.publish());
                }
                continue;
            }
            event @ (SpiEvent::Order(_) | SpiEvent::Trade(_)) => {
                if book.initialized {
                    match event {
                        SpiEvent::Order(o) => book.order(o, false)?,
                        SpiEvent::Trade(t) => {
                            if !book.trade(t, true)? {
                                continue;
                            }
                        }
                        _ => unreachable!(),
                    }
                    let _ = out.send(book.publish());
                } else if let SpiEvent::Trade(t) = event {
                    startup_fills.insert(crate::book::trade_key("", &t));
                }
                if reads.inflight() {
                    deferred_refresh = true;
                    continue;
                }
                if phase == Ready {
                    deadline = Instant::now() + timeout;
                    phase = Positions;
                    rows = Rows::default();
                    dirty = false;
                } else {
                    if phase.query() {
                        dirty = true;
                    }
                    continue;
                }
            }
            SpiEvent::Reply(p, n, last, err, row) => {
                if !inflight || p != phase || n != id {
                    continue;
                }
                if err != 0 {
                    return Err(format!("CTP {} ErrorID={}", p.name(), err));
                }
                if let Some(v) = row {
                    if p == Login {
                        book.login(&v)?;
                        day = v["day"].as_str().unwrap_or_default().into();
                    } else {
                        rows.add(p, v);
                    }
                }
                if !last {
                    continue;
                }
                if p == Login && (day.len() != 8 || !day.bytes().all(|b| b.is_ascii_digit())) {
                    return Err("CTP login returned no valid trading day".into());
                }
                inflight = false;
                if p == Trades {
                    if !book.initialized
                        && (dirty
                            || !startup_fills.iter().all(|k| {
                                rows.trades
                                    .iter()
                                    .any(|t| crate::book::trade_key("", t) == *k)
                            })
                            || !startup_consistent(&rows))
                    {
                        dirty = false;
                        rows = Rows::default();
                        phase = Positions;
                    } else {
                        book.refresh(std::mem::take(&mut rows))?;
                        let confirm = book.audit(!dirty);
                        if out.send(book.publish()).is_err() {
                            return Ok(());
                        }
                        if dirty || confirm {
                            dirty = false;
                            phase = Positions;
                        } else {
                            phase = Ready;
                            continue;
                        }
                    }
                } else {
                    phase = phase.next();
                }
            }
        }
        phase_msg(phase);
        scheduled = Some(if phase.query() {
            next_query.max(Instant::now())
        } else {
            Instant::now()
        });
    }
}

// Opening and closing turnover by side, hedge and unit protects the initial baseline.
// Querying trade history again cannot make an already delivered fill new.
fn startup_consistent(r: &Rows) -> bool {
    use crate::book::{n, s, trade_key};
    use std::collections::{BTreeMap, HashSet};
    let mut expected = BTreeMap::new();
    let mut actual = BTreeMap::new();
    let mut seen = HashSet::new();
    let key = |v: &Value, long: bool| {
        (
            s(v, "exchange").to_string(),
            s(v, "instrument").to_string(),
            s(v, "hedge").to_string(),
            s(v, "unit").to_string(),
            long,
        )
    };
    for row in &r.positions {
        if s(row, "instrument").contains('&') {
            continue;
        }
        let e = expected
            .entry(key(row, s(row, "direction") == "2"))
            .or_insert((0, 0));
        e.0 += n(row, "opened");
        e.1 += n(row, "closed");
    }
    for t in &r.trades {
        if s(t, "instrument").contains('&') || !seen.insert(trade_key("", t)) {
            continue;
        }
        let open = s(t, "offset") == "0";
        let long = (s(t, "direction") == "0") == open;
        let e = actual.entry(key(t, long)).or_insert((0, 0));
        if open {
            e.0 += n(t, "volume");
        } else {
            e.1 += n(t, "volume");
        }
    }
    actual.retain(|_, v| *v != (0, 0));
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
