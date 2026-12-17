//! One query lane per TraderApi session. Live reports never wait on this lane.
use super::{Driver, Phase};
use crossbeam_channel::Sender;
use encoding_rs::GB18030;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, VecDeque},
    time::{Duration, Instant},
};

const COOLING: Duration = Duration::from_millis(50);
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(5);

pub struct Part {
    pub day: String,
    pub seq: i32,
    pub content: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refresh {
    Positions,
    Funds,
}
impl Refresh {
    pub fn phase(self) -> Phase {
        match self {
            Self::Positions => Phase::Positions,
            Self::Funds => Phase::Funds,
        }
    }
}

struct Cooling {
    due: Instant,
    kind: Refresh,
    pair: u64,
}

pub struct RefreshTask {
    pub kind: Refresh,
    pub rows: Vec<Value>,
    pub pair: u64,
    pub trades_at_send: usize,
}

enum Read {
    Statement {
        date: u32,
        parts: BTreeMap<i32, Vec<u8>>,
    },
    Margin(MarginQuery),
    Records(RowQuery),
    Account(RefreshTask),
}
impl Read {
    fn priority(&self) -> u8 {
        match self {
            Self::Statement { .. } => 0,
            Self::Records(q) if q.kind == RowKind::PositionDetails => 0,
            Self::Account(_) => 1,
            Self::Margin(_) | Self::Records(_) => 3,
        }
    }
    fn name(&self) -> &'static str {
        match self {
            Self::Statement { .. } => "settlement statement",
            Self::Margin(_) => "margin rate",
            Self::Records(q) => q.kind.name(),
            Self::Account(q) => q.kind.phase().name(),
        }
    }
    fn complete(self, result: Result<Value, String>, out: &Sender<Value>) {
        let (mut event, field) = match self {
            Self::Statement { date, .. } => (json!({"kind":"statement","date":date}), "text"),
            Self::Margin(m) => (json!({"kind":"query_result","token":m.token}), "result"),
            Self::Records(q) => (json!({"kind":"query_result","token":q.token}), "result"),
            Self::Account(q) => (
                json!({"kind":"refresh_error","query":q.kind.phase().name()}),
                "result",
            ),
        };
        match result {
            Ok(v) => event[field] = v,
            Err(e) => event["error"] = json!(e),
        }
        let _ = out.send(event);
    }
}

struct Pending {
    read: Read,
    // Interactive reads have a caller budget. Internal refreshes acquire
    // their idle timeout only on successful submission to TraderApi.
    deadline: Option<Instant>,
    id: i32,
}

#[derive(Default)]
pub struct Queries {
    cooling: Vec<Cooling>,
    waiting: VecDeque<Pending>,
    running: Option<Pending>,
    next_expiry: Option<Instant>,
    pair: u64,
    merged: u64,
    busy: u64,
    limited: u64,
}

impl Queries {
    pub fn stats(&self) -> Value {
        json!({
            "cooling":self.cooling.len(), "queued":self.waiting.len(),
            "inflight":self.running.as_ref().map(|p|p.read.name()),
            "merged":self.merged, "busy":self.busy, "rate_limited":self.limited
        })
    }
    fn enqueue(&mut self, read: Read, deadline: Option<Instant>) {
        if let Some(t) = deadline {
            self.next_expiry = Some(self.next_expiry.map_or(t, |old| old.min(t)));
        }
        let priority = read.priority();
        let index = self
            .waiting
            .partition_point(|p| p.read.priority() <= priority);
        self.waiting.insert(
            index,
            Pending {
                read,
                deadline,
                id: 0,
            },
        );
    }
    fn queue(&mut self, read: Read, now: Instant, timeout: Duration) {
        self.enqueue(read, Some(now + timeout.min(Duration::from_secs(25))));
    }

    // The cooling window and the queue share one pending slot per kind.
    // A running request has already taken its cut; it cannot cover new fills.
    fn pending_pair(&self, kind: Refresh) -> Option<u64> {
        self.cooling
            .iter()
            .find(|q| q.kind == kind)
            .map(|q| q.pair)
            .or_else(|| {
                self.waiting.iter().find_map(|p| match &p.read {
                    Read::Account(q) if q.kind == kind => Some(q.pair),
                    _ => None,
                })
            })
    }

    fn release(&mut self, now: Instant) {
        while self.cooling.first().is_some_and(|q| q.due <= now) {
            let q = self.cooling.remove(0);
            self.enqueue(
                Read::Account(RefreshTask {
                    kind: q.kind,
                    pair: q.pair,
                    rows: Vec::new(),
                    trades_at_send: 0,
                }),
                None,
            );
        }
    }
    fn require(&mut self, kind: Refresh, pair: u64, now: Instant) {
        // This also covers a task requeued after -2/-3. It will read the
        // latest state when admitted. Preserve its place and request ID.
        for pending in &mut self.waiting {
            if let Read::Account(q) = &mut pending.read {
                if q.kind == kind {
                    q.pair = q.pair.max(pair);
                    self.merged += 1;
                    return;
                }
            }
        }
        let due = now + COOLING;
        if let Some(old) = self.cooling.iter_mut().find(|q| q.kind == kind) {
            self.merged += 1;
            old.due = due;
            old.pair = old.pair.max(pair);
        } else {
            self.cooling.push(Cooling { kind, pair, due });
        }
        self.cooling
            .sort_by_key(|q| (q.due, q.kind == Refresh::Funds));
    }
    pub fn funds(&mut self, now: Instant) {
        self.release(now);
        self.require(Refresh::Funds, 0, now);
    }
    pub fn refresh(&mut self, now: Instant) {
        self.release(now);
        // Generation 1 is the initial QUICK snapshot. This tag is for
        // progress reporting only; neither reply waits for its partner.
        let positions = self.pending_pair(Refresh::Positions);
        let funds = self.pending_pair(Refresh::Funds);
        if positions.is_none_or(|pair| pair == 0 || Some(pair) != funds) {
            self.pair = self.pair.max(1) + 1;
        }
        self.require(Refresh::Positions, self.pair, now);
        self.require(Refresh::Funds, self.pair, now);
    }
    pub fn confirm_positions(&mut self, now: Instant) {
        if self.pending_pair(Refresh::Positions).is_none() {
            self.require(Refresh::Positions, 0, now);
        }
    }
    pub fn statement(&mut self, date: u32, now: Instant, timeout: Duration) {
        if !self
            .running
            .iter()
            .chain(&self.waiting)
            .any(|p| matches!(p.read, Read::Statement{date:d,..} if date==d))
        {
            self.queue(
                Read::Statement {
                    date,
                    parts: BTreeMap::new(),
                },
                now,
                timeout,
            );
        }
    }
    pub fn margin(&mut self, query: MarginQuery, now: Instant, timeout: Duration) {
        self.queue(Read::Margin(query), now, timeout);
    }
    pub fn records(&mut self, q: RowQuery, now: Instant, timeout: Duration) {
        self.queue(Read::Records(q), now, timeout);
    }
    pub fn wake(&self, next: Instant) -> Option<Instant> {
        let due = self.cooling.first().map(|q| q.due);
        let active = self.running.as_ref().and_then(|p| p.deadline);
        let slot = (self.running.is_none() && !self.waiting.is_empty()).then_some(next);
        [due, active, slot, self.next_expiry]
            .into_iter()
            .flatten()
            .min()
    }
    fn finish(&mut self, result: Result<Value, String>, out: &Sender<Value>) {
        if let Some(p) = self.running.take() {
            p.read.complete(result, out);
        }
    }

    pub fn tick<D: Driver>(
        &mut self,
        d: &D,
        trades: usize,
        pace: &mut QueryPacer,
        id: &mut i32,
        out: &Sender<Value>,
    ) -> Result<(), String> {
        let now = Instant::now();
        self.release(now);
        if let Some(active) = self
            .running
            .as_ref()
            .filter(|p| p.deadline.is_some_and(|t| now >= t))
        {
            let reason = format!("CTP {} timed out", active.read.name());
            self.finish(Err(reason), out);
        }
        // Most queued work has no deadline. Do not scan the entire
        // backlog for every incoming fill or SDK refusal.
        if self.next_expiry.is_some_and(|t| now >= t) {
            self.next_expiry = None;
            let mut i = 0;
            while i < self.waiting.len() {
                if let Some(t) = self.waiting[i].deadline {
                    if t <= now {
                        let p = self.waiting.remove(i).unwrap();
                        let reason = format!("CTP {} timed out", p.read.name());
                        p.read.complete(Err(reason), out);
                        continue;
                    }
                    self.next_expiry = Some(self.next_expiry.map_or(t, |old| old.min(t)));
                }
                i += 1;
            }
        }
        if self.running.is_some() || now < pace.next {
            return Ok(());
        }
        let Some(mut p) = self.waiting.pop_front() else {
            return Ok(());
        };
        if p.id == 0 {
            *id = id
                .checked_add(1)
                .filter(|n| *n < 1_000_000_000)
                .ok_or("query request id exhausted")?;
            p.id = *id;
        }
        let rc = match &mut p.read {
            Read::Statement { date, .. } => d.statement(*date, p.id),
            Read::Margin(m) => d.margin(&m.exchange, &m.instrument, p.id),
            Read::Records(q) => d.records(q.kind, &q.exchange, &q.instrument, p.id),
            Read::Account(q) => {
                q.trades_at_send = trades;
                d.request(q.kind.phase(), p.id)
            }
        };
        let sent = Instant::now();
        pace.record(rc, sent);
        match rc {
            0 => {
                if matches!(p.read, Read::Account(_)) {
                    p.deadline = Some(sent + RESPONSE_TIMEOUT);
                }
                self.running = Some(p);
            }
            -2 | -3 => {
                if rc == -2 {
                    self.busy += 1;
                } else {
                    self.limited += 1;
                }
                self.waiting.push_front(p);
            }
            _ => {
                let reason = format!("CTP {} local return {rc}", p.read.name());
                p.read.complete(Err(reason), out);
            }
        }
        Ok(())
    }
    pub fn reply(
        &mut self,
        phase: Phase,
        id: i32,
        last: bool,
        code: i32,
        row: Option<Value>,
        out: &Sender<Value>,
    ) -> Option<RefreshTask> {
        let p = self.running.as_mut().filter(|p| p.id == id)?;
        let Read::Account(q) = &mut p.read else {
            return None;
        };
        if q.kind.phase() != phase {
            return None;
        }
        if code != 0 {
            self.error(id, code, out);
            return None;
        }
        if let Some(row) = row {
            q.rows.push(row);
        }
        if !last {
            p.deadline = Some(Instant::now() + RESPONSE_TIMEOUT);
            return None;
        }
        let Read::Account(q) = self.running.take()?.read else {
            unreachable!()
        };
        Some(q)
    }
    pub fn error(&mut self, id: i32, code: i32, out: &Sender<Value>) -> bool {
        if code != 0 {
            if let Some(p) = self.running.as_ref().filter(|p| p.id == id) {
                let e = format!("CTP {} ErrorID={code}", p.read.name());
                self.finish(Err(e), out);
                return true;
            }
        }
        false
    }
    pub fn statement_reply(
        &mut self,
        id: i32,
        last: bool,
        code: i32,
        part: Option<Part>,
        out: &Sender<Value>,
    ) {
        let Some(Pending {
            read: Read::Statement { date, parts },
            ..
        }) = self.running.as_mut().filter(|p| p.id == id)
        else {
            return;
        };
        if code != 0 {
            self.error(id, code, out);
            return;
        }
        if let Some(part) = part {
            if !part.day.is_empty() && part.day != date.to_string() {
                self.finish(Err("CTP returned a different statement date".into()), out);
                return;
            }
            if let Some(previous) = parts.get(&part.seq) {
                if previous != &part.content {
                    self.finish(
                        Err("conflicting CTP settlement statement fragment".into()),
                        out,
                    );
                    return;
                }
            } else {
                parts.insert(part.seq, part.content);
            }
        }
        if last {
            let bytes: Vec<u8> = std::mem::take(parts).into_values().flatten().collect();
            let result = GB18030
                .decode_without_bom_handling_and_without_replacement(&bytes)
                .map(|v| json!(v))
                .ok_or_else(|| "invalid CTP settlement statement encoding".to_owned());
            self.finish(result, out);
        }
    }
    pub fn records_reply(
        &mut self,
        kind: RowKind,
        id: i32,
        last: bool,
        code: i32,
        row: Option<Value>,
        out: &Sender<Value>,
    ) {
        let Some(Pending {
            read: Read::Records(q),
            ..
        }) = self.running.as_mut().filter(|p| p.id == id)
        else {
            return;
        };
        if q.kind != kind {
            return;
        }
        if code != 0 {
            self.error(id, code, out);
            return;
        }
        if let Some(row) = row {
            if let Err(e) = q.observe(row) {
                self.finish(Err(e), out);
                return;
            }
        }
        if last {
            let result = q.result();
            self.finish(result, out);
        }
    }
    pub fn margin_reply(
        &mut self,
        id: i32,
        last: bool,
        code: i32,
        row: Option<MarginRow>,
        out: &Sender<Value>,
    ) {
        let Some(Pending {
            read: Read::Margin(query),
            ..
        }) = self.running.as_mut().filter(|p| p.id == id)
        else {
            return;
        };
        if code != 0 {
            self.error(id, code, out);
            return;
        }
        if let Some(row) = row {
            query.observe(row);
        }
        if last {
            let result = query.result();
            self.finish(result, out);
        }
    }
}

// Per-TraderApi query timing. Only the query lane observes this clock.

const RATE_WINDOW: Duration = Duration::from_secs(1);
const IDLE_RESET: Duration = Duration::from_secs(2);
const BUSY_MIN: Duration = Duration::from_millis(50);
const BUSY_MAX: Duration = Duration::from_millis(800);

pub(crate) struct QueryPacer {
    pub next: Instant,
    floor: Duration,
    spacing: Duration,
    last_accepted: Option<Instant>,
    busy_delay: Duration,
    rate_refusals: u8,
}

impl QueryPacer {
    pub fn new(floor: Duration) -> Self {
        Self {
            next: Instant::now(),
            floor,
            spacing: floor,
            last_accepted: None,
            busy_delay: Duration::ZERO,
            rate_refusals: 0,
        }
    }

    pub fn record(&mut self, rc: i32, now: Instant) {
        let elapsed = self.last_accepted.map(|t| now.saturating_duration_since(t));
        let delay = match rc {
            -2 => {
                // The SDK still has an outstanding request. Do not learn a
                // throughput limit from how long that request takes to clear.
                self.rate_refusals = 0;
                self.busy_delay = (self.busy_delay * 2).clamp(BUSY_MIN, BUSY_MAX);
                self.busy_delay
            }
            -3 => {
                // Probe short quotas first. On continued throttling aim at
                // one second from the last acceptance, not from each refusal.
                self.busy_delay = Duration::ZERO;
                self.rate_refusals = self.rate_refusals.saturating_add(1);
                let probe = match self.rate_refusals {
                    1 => Duration::from_millis(150),
                    2 => Duration::from_millis(300),
                    _ => RATE_WINDOW,
                };
                let remaining = elapsed
                    .filter(|&t| t < RATE_WINDOW)
                    .map_or(RATE_WINDOW, |t| RATE_WINDOW - t);
                probe.min(remaining).max(Duration::from_millis(100))
            }
            _ => {
                if rc == 0 {
                    // Pace subsequent queries in the same burst, including
                    // other query kinds. An idle session may probe again.
                    if let Some(interval) = elapsed {
                        if interval >= IDLE_RESET {
                            self.spacing = self.floor;
                        } else if self.rate_refusals > 0 {
                            self.spacing = interval.min(RATE_WINDOW);
                        }
                    }
                    self.last_accepted = Some(now);
                }
                self.busy_delay = Duration::ZERO;
                self.rate_refusals = 0;
                self.spacing
            }
        };
        self.next = now + delay.max(self.floor);
    }
}

// Collect a single broker response in callback order. Never merge position lots or fee schedules.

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

// Account speculation rates. Keep by-money, by-volume and IsRelative distinct.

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
    use std::cell::Cell;

    struct Mock(Cell<i32>);
    impl Driver for Mock {
        fn records(&self, _: RowKind, _: &str, _: &str, _: i32) -> i32 {
            self.0.replace(0)
        }
        fn margin(&self, _: &str, _: &str, _: i32) -> i32 {
            unreachable!()
        }
        fn statement(&self, _: u32, _: i32) -> i32 {
            self.0.replace(0)
        }
        fn request(&self, phase: Phase, _: i32) -> i32 {
            assert!(matches!(phase, Phase::Positions | Phase::Funds));
            self.0.replace(0)
        }
        fn place(&self, _: &Value, _: &str, _: i32) -> Result<i32, String> {
            unreachable!()
        }
        fn cancel(&self, _: &Value, _: i32) -> Result<i32, String> {
            unreachable!()
        }
    }

    #[test]
    fn record_streams_require_matching_id_kind_and_completion() {
        let (out, rx) = crossbeam_channel::unbounded();
        let mut q = Queries::default();
        let mut pace = QueryPacer::new(Duration::ZERO);
        let mut id = 10;
        let d = Mock(Cell::new(0));
        let kind = RowKind::PositionDetails;
        for token in [17, 18] {
            q.records(
                RowQuery::new(token, kind, "", "", ""),
                pace.next,
                Duration::from_secs(3),
            );
        }
        q.tick(&d, 0, &mut pace, &mut id, &out).unwrap();
        let row = json!({"exchange_id":"DCE","instrument_id":"m2705","trade_id":"same"});
        q.records_reply(kind, id - 1, true, 0, None, &out);
        q.records_reply(RowKind::Commission, id, true, 5, None, &out);
        q.records_reply(kind, id, false, 0, Some(row.clone()), &out);
        assert!(rx.try_recv().is_err());
        q.records_reply(kind, id, true, 97, None, &out);
        let failed = rx.recv().unwrap();
        assert_eq!(failed["token"], 17);
        assert!(failed["error"].as_str().unwrap().contains("97") && failed.get("result").is_none());
        q.tick(&d, 0, &mut pace, &mut id, &out).unwrap();
        q.records_reply(kind, id - 1, true, 0, Some(row), &out);
        q.records_reply(kind, id, true, 0, None, &out);
        let ok = rx.recv().unwrap();
        assert_eq!(ok["token"], 18);
        assert_eq!(ok["result"], json!([]));
    }
    #[test]
    fn waits_for_slot_and_retries_only_flow_control_errors() {
        let (out, rx) = crossbeam_channel::unbounded();
        let mut pending = Queries::default();
        let mut pace = QueryPacer::new(Duration::ZERO);
        let d = Mock(Cell::new(-3));
        let mut id = 40;
        pending.statement(20261210, pace.next, Duration::from_secs(3));
        pace.next += Duration::from_secs(1);
        pending.tick(&d, 0, &mut pace, &mut id, &out).unwrap();
        assert_eq!(id, 40);
        pace.next = Instant::now();
        pending.tick(&d, 0, &mut pace, &mut id, &out).unwrap();
        assert!(pending.running.is_none());
        pending.tick(&d, 0, &mut pace, &mut id, &out).unwrap();
        assert_eq!(id, 41);
        pace.next = Instant::now();
        pending.tick(&d, 0, &mut pace, &mut id, &out).unwrap();
        assert!(pending.running.is_some());
        pending.statement_reply(40, true, 1, None, &out);
        assert!(rx.try_recv().is_err());
        pending.statement_reply(
            41,
            false,
            0,
            Some(Part {
                day: "20261211".into(),
                seq: 1,
                content: vec![b'a'],
            }),
            &out,
        );
        assert!(rx.recv().unwrap()["error"]
            .as_str()
            .unwrap()
            .contains("different"));
        pending.statement_reply(41, true, 0, None, &out);
        assert!(rx.try_recv().is_err());
        pending.statement(20261210, Instant::now(), Duration::ZERO);
        pending.tick(&d, 0, &mut pace, &mut id, &out).unwrap();
        assert!(rx.recv().unwrap()["error"]
            .as_str()
            .unwrap()
            .contains("timed out"));
    }

    #[test]
    fn sliding_windows_are_independent_even_while_blocked() {
        let mut q = Queries::default();
        let start = Instant::now();
        let at = |n| start + Duration::from_millis(n);
        // 50 consecutive reports at 20 ms intervals produce one pair.
        for i in 0..50 {
            q.refresh(at(i * 20));
        }
        assert!(q.waiting.is_empty());
        assert_eq!(q.cooling.len(), 2);
        assert_eq!(q.wake(start), Some(at(1030)));
        q.funds(at(1010)); // an order keeps only the funds window open
        q.release(at(1029));
        assert!(q.waiting.is_empty());
        q.release(at(1030));
        assert_eq!(q.waiting[0].read.name(), "positions");
        q.release(at(1059));
        assert_eq!(q.waiting.len(), 1);
        q.release(at(1060));
        assert_eq!(q.waiting[1].read.name(), "funds");
        for p in &q.waiting {
            assert!(matches!(&p.read,Read::Account(r) if r.pair==2));
            assert!(p.deadline.is_none());
        }
        // Five later bursts merge into the same two unsent tasks.
        for i in 0..5 {
            q.refresh(at(1200 + 200 * i));
        }
        q.release(at(2050));
        assert!(q.cooling.is_empty());
        assert_eq!(q.waiting.len(), 2);
        assert_eq!(q.merged, 109);
        assert_eq!(q.pair, 2);
        for (i, p) in q.waiting.iter().enumerate() {
            assert_eq!(
                p.read.name(),
                if i % 2 == 0 { "positions" } else { "funds" }
            );
        }
    }

    #[test]
    fn follow_up_is_unique_during_each_kind_of_inflight_request() {
        let mut q = Queries::default();
        let (out, _rx) = crossbeam_channel::unbounded();
        let d = Mock(Cell::new(0));
        let mut id = 0;
        let mut pace = QueryPacer::new(Duration::ZERO);
        let start = pace.next - Duration::from_secs(60);
        q.refresh(start);
        q.tick(&d, 0, &mut pace, &mut id, &out).unwrap();
        for (n, phase) in [Phase::Positions, Phase::Funds].into_iter().enumerate() {
            let active = id;
            let mut last_pair = 0;
            for i in 1..=100 {
                let now = start + Duration::from_millis(n as u64 * 20000 + i * 100);
                q.refresh(now);
                q.confirm_positions(now);
                q.funds(now);
                q.release(now + COOLING);
                assert_eq!(q.running.as_ref().unwrap().id, active);
                assert_eq!(q.waiting.len(), 2);
                assert!(q.cooling.is_empty());
                assert_eq!(q.pending_pair(Refresh::Positions), Some(q.pair));
                assert_eq!(q.pending_pair(Refresh::Funds), Some(q.pair));
                if i > 1 {
                    assert_eq!(q.pair, last_pair);
                }
                last_pair = q.pair;
            }
            let done = q.reply(phase, active, true, 0, None, &out).unwrap();
            assert!(done.pair < last_pair);
            q.tick(&d, 100, &mut pace, &mut id, &out).unwrap();
            assert_eq!(q.waiting.len(), 1);
        }
    }

    #[test]
    fn busy_lane_defers_all_kinds_but_still_merges_new_fills() {
        let (out, events) = crossbeam_channel::unbounded();
        let mut q = Queries::default();
        let mut pace = QueryPacer::new(Duration::ZERO);
        let d = Mock(Cell::new(0));
        let mut id = 10;
        q.refresh(pace.next - Duration::from_secs(1));
        for delay in [50, 100, 200, 400, 800, 800] {
            d.0.set(-2);
            let start = Instant::now();
            pace.next = start;
            q.tick(&d, 1, &mut pace, &mut id, &out).unwrap();
            assert!(pace.next >= start + Duration::from_millis(delay));
            assert_eq!(q.wake(pace.next), Some(pace.next));
            assert_eq!(q.waiting[0].id, 11);
            assert!(q.running.is_none());
            q.refresh(Instant::now());
            assert_eq!(q.waiting.len(), 2);
            assert!(q.cooling.is_empty());
        }
        assert_eq!(q.stats()["busy"], 6);
        assert_eq!(q.stats()["rate_limited"], 0);
        // A newly queued high-priority command must obey the same gate.
        q.statement(20261210, Instant::now(), Duration::from_secs(5));
        q.tick(&d, 6, &mut pace, &mut id, &out).unwrap();
        assert!(q.running.is_none());
        pace.next = Instant::now();
        q.tick(&d, 6, &mut pace, &mut id, &out).unwrap();
        assert_eq!(id, 12);
        q.statement_reply(id, true, 0, None, &out);
        assert_eq!(events.recv().unwrap()["kind"], "statement");
        q.tick(&d, 7, &mut pace, &mut id, &out).unwrap();
        let done = q.reply(Phase::Positions, 11, true, 0, None, &out).unwrap();
        assert_eq!(done.trades_at_send, 7);
    }

    #[test]
    fn flow_control_does_not_consume_the_response_budget_or_change_id() {
        let (out, events) = crossbeam_channel::unbounded();
        let mut q = Queries::default();
        let mut pace = QueryPacer::new(Duration::ZERO);
        q.refresh(pace.next - Duration::from_secs(60));
        let d = Mock(Cell::new(-2));
        let mut id = 40;
        q.tick(&d, 0, &mut pace, &mut id, &out).unwrap();
        assert_eq!(id, 41);
        assert!(q.running.is_none());
        d.0.set(-3);
        q.tick(&d, 0, &mut pace, &mut id, &out).unwrap();
        assert_eq!(d.0.get(), -3);
        pace.next = Instant::now();
        q.tick(&d, 1, &mut pace, &mut id, &out).unwrap();
        assert!(q.running.is_none());
        assert_eq!(q.waiting[0].id, 41);
        assert!(q.waiting[0].deadline.is_none());
        q.refresh(Instant::now());
        assert!(q.cooling.is_empty());
        assert_eq!(q.waiting.len(), 2);
        assert_eq!(q.waiting[0].id, 41);
        assert_eq!(q.merged, 2);
        pace.next = Instant::now();
        q.tick(&d, 2, &mut pace, &mut id, &out).unwrap();
        assert_eq!(q.running.as_ref().unwrap().id, 41);
        assert_eq!(id, 41);
        assert_eq!(q.waiting.len(), 1);
        // An in-flight query cannot be preempted by a high-priority read.
        q.statement(20261210, Instant::now(), Duration::from_secs(3));
        q.tick(&d, 2, &mut pace, &mut id, &out).unwrap();
        assert_eq!(id, 41);
        let done = q.reply(Phase::Positions, id, true, 0, None, &out).unwrap();
        assert_eq!(done.trades_at_send, 2);
        assert!(events.is_empty());
        q.tick(&d, 2, &mut pace, &mut id, &out).unwrap();
        assert_eq!(
            q.running.as_ref().unwrap().read.name(),
            "settlement statement"
        );
        q.statement_reply(id, true, 0, None, &out);
        assert_eq!(events.recv().unwrap()["kind"], "statement");
        q.tick(&d, 2, &mut pace, &mut id, &out).unwrap();
        assert_eq!(q.running.as_ref().unwrap().read.name(), "funds");
        assert!(!q.error(id - 1, 77, &out));
        assert!(q
            .reply(
                Phase::Funds,
                id,
                false,
                0,
                Some(json!({"ctp_balance":1})),
                &out
            )
            .is_none());
        assert!(q.reply(Phase::Funds, id, true, 77, None, &out).is_none());
        let e = events.recv().unwrap();
        assert_eq!(e["kind"], "refresh_error");
        assert_eq!(e["query"], "funds");
        assert!(q.running.is_none() && q.waiting.is_empty());
        assert!(e.get("result").is_none());
    }

    #[test]
    fn busy_wait_is_bounded_and_clears_on_admission() {
        let mut pace = QueryPacer::new(Duration::from_millis(10));
        for delay in [50, 100, 200, 400, 800, 800, 800] {
            let now = pace.next;
            pace.record(-2, now);
            assert_eq!(pace.next - now, Duration::from_millis(delay));
        }
        let ready = pace.next;
        pace.record(0, ready);
        assert_eq!(pace.next - ready, Duration::from_millis(10));
        let start = pace.next;
        pace.record(-2, start);
        assert_eq!(pace.next - start, BUSY_MIN);
    }

    #[test]
    fn rate_limit_learns_from_last_admission_then_expires_after_idle() {
        let mut pace = QueryPacer::new(Duration::from_millis(10));
        let start = pace.next;
        pace.record(0, start);
        for offset in [160, 460, 1000] {
            pace.record(-3, pace.next);
            assert_eq!(pace.next - start, Duration::from_millis(offset));
        }
        for sec in 1..=5 {
            pace.record(0, pace.next);
            assert_eq!(pace.next - start, Duration::from_secs(sec + 1));
        }
        let after_idle = start + Duration::from_secs(9);
        pace.record(0, after_idle);
        assert_eq!(pace.next - after_idle, Duration::from_millis(10));
    }

    #[test]
    fn short_quota_and_busy_rejections_do_not_impose_a_one_second_floor() {
        let mut pace = QueryPacer::new(Duration::from_millis(10));
        let start = pace.next;
        pace.record(0, start);
        pace.record(-3, start + Duration::from_millis(100));
        pace.record(0, pace.next);
        assert_eq!(pace.next, start + Duration::from_millis(500));
        let busy = pace.next;
        pace.record(-2, busy);
        pace.record(0, pace.next);
        assert_eq!(pace.next, busy + BUSY_MIN + Duration::from_millis(250));
    }

    #[test]
    fn repeated_refusals_without_an_admission_still_back_off() {
        let mut pace = QueryPacer::new(Duration::from_millis(10));
        for delay in [150, 300, 1000, 1000] {
            let now = pace.next;
            pace.record(-3, now);
            assert_eq!(pace.next - now, Duration::from_millis(delay));
        }
        let busy = pace.next;
        pace.record(-2, busy);
        assert_eq!(pace.next - busy, BUSY_MIN);
        let limited = pace.next;
        pace.record(-3, limited);
        assert_eq!(pace.next - limited, Duration::from_millis(150));
    }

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
