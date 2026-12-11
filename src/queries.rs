//! Serialize on-demand reads on the same rate-limited lane as account refreshes.
use crate::{
    margin::{MarginQuery, MarginRow},
    query_rows::{RowKind, RowQuery},
    state::Driver,
};
use crossbeam_channel::Sender;
use encoding_rs::GB18030;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, VecDeque},
    time::{Duration, Instant},
};

pub struct Part {
    pub day: String,
    pub seq: i32,
    pub content: Vec<u8>,
}
enum Read {
    Statement {
        date: u32,
        parts: BTreeMap<i32, Vec<u8>>,
    },
    Margin(MarginQuery),
    Records(RowQuery),
}
impl Read {
    fn name(&self) -> &'static str {
        match self {
            Self::Statement { .. } => "settlement statement",
            Self::Margin(_) => "margin rate",
            Self::Records(q) => q.kind.name(),
        }
    }
    fn complete(self, result: Result<Value, String>, out: &Sender<Value>) {
        let (mut event, field) = match self {
            Self::Statement { date, .. } => (json!({"kind":"statement","date":date}), "text"),
            Self::Margin(m) => (json!({"kind":"query_result","token":m.token}), "result"),
            Self::Records(q) => (json!({"kind":"query_result","token":q.token}), "result"),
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
    deadline: Instant,
    id: Option<i32>,
}
#[derive(Default)]
pub struct Queries(VecDeque<Pending>);
impl Queries {
    fn queue(&mut self, read: Read, now: Instant, timeout: Duration) {
        self.0.push_back(Pending {
            read,
            deadline: now + timeout.min(Duration::from_secs(25)),
            id: None,
        });
    }
    pub fn statement(&mut self, date: u32, now: Instant, timeout: Duration) {
        if !self
            .0
            .iter()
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
    pub fn inflight(&self) -> bool {
        self.0.front().is_some_and(|p| p.id.is_some())
    }
    pub fn wake(&self, ready: bool, next: Instant) -> Option<Instant> {
        self.0.front().map(|p| {
            if ready && p.id.is_none() {
                next.min(p.deadline)
            } else {
                p.deadline
            }
        })
    }
    fn finish(&mut self, result: Result<Value, String>, out: &Sender<Value>) {
        if let Some(p) = self.0.pop_front() {
            p.read.complete(result, out);
        }
    }
    pub fn tick<D: Driver>(
        &mut self,
        d: &D,
        ready: bool,
        next: &mut Instant,
        gap: Duration,
        id: &mut i32,
        out: &Sender<Value>,
    ) -> Result<(), String> {
        let Some(p) = self.0.front_mut() else {
            return Ok(());
        };
        let now = Instant::now();
        let name = p.read.name();
        if now >= p.deadline {
            self.finish(Err(format!("CTP {name} timed out")), out);
        } else if ready && p.id.is_none() && now >= *next {
            *id = id
                .checked_add(1)
                .filter(|n| *n < 1_000_000_000)
                .ok_or("query request id exhausted")?;
            let rc = match &p.read {
                Read::Statement { date, .. } => d.statement(*date, *id),
                Read::Margin(m) => d.margin(&m.exchange, &m.instrument, *id),
                Read::Records(q) => d.records(q.kind, &q.exchange, &q.instrument, *id),
            };
            *next = Instant::now() + gap;
            match rc {
                0 => p.id = Some(*id),
                -2 | -3 => (),
                _ => self.finish(Err(format!("CTP {name} local return {rc}")), out),
            }
        }
        Ok(())
    }
    pub fn error(&mut self, id: i32, code: i32, out: &Sender<Value>) -> bool {
        if code != 0 {
            if let Some(p) = self.0.front().filter(|p| p.id == Some(id)) {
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
        }) = self.0.front_mut().filter(|p| p.id == Some(id))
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
        }) = self.0.front_mut().filter(|p| p.id == Some(id))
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
        }) = self.0.front_mut().filter(|p| p.id == Some(id))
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
        fn request(&self, _: crate::state::Phase, _: i32) -> i32 {
            unreachable!()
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
        let mut next = Instant::now();
        let mut id = 10;
        let d = Mock(Cell::new(0));
        let kind = RowKind::PositionDetails;
        for token in [17, 18] {
            q.records(
                RowQuery::new(token, kind, "", "", ""),
                next,
                Duration::from_secs(3),
            );
        }
        q.tick(&d, true, &mut next, Duration::ZERO, &mut id, &out)
            .unwrap();
        let row = json!({"exchange_id":"DCE","instrument_id":"m2705","trade_id":"same"});
        q.records_reply(kind, id - 1, true, 0, None, &out);
        q.records_reply(RowKind::Commission, id, true, 5, None, &out);
        q.records_reply(kind, id, false, 0, Some(row.clone()), &out);
        assert!(rx.try_recv().is_err());
        q.records_reply(kind, id, true, 97, None, &out);
        let failed = rx.recv().unwrap();
        assert_eq!(failed["token"], 17);
        assert!(failed["error"].as_str().unwrap().contains("97") && failed.get("result").is_none());
        q.tick(&d, true, &mut next, Duration::ZERO, &mut id, &out)
            .unwrap();
        q.records_reply(kind, id - 1, true, 0, Some(row), &out);
        q.records_reply(kind, id, true, 0, None, &out);
        let ok = rx.recv().unwrap();
        assert_eq!(ok["token"], 18);
        assert_eq!(ok["result"], json!([]));
    }
    #[test]
    fn waits_for_ready_and_retries_only_flow_control_errors() {
        let (out, rx) = crossbeam_channel::unbounded();
        let mut pending = Queries::default();
        let mut next = Instant::now();
        let d = Mock(Cell::new(-3));
        let mut id = 40;
        pending.statement(20261210, next, Duration::from_secs(3));
        pending
            .tick(&d, false, &mut next, Duration::ZERO, &mut id, &out)
            .unwrap();
        assert_eq!(id, 40);
        pending
            .tick(&d, true, &mut next, Duration::from_secs(1), &mut id, &out)
            .unwrap();
        assert!(!pending.inflight());
        pending
            .tick(&d, true, &mut next, Duration::ZERO, &mut id, &out)
            .unwrap();
        assert_eq!(id, 41);
        next = Instant::now();
        pending
            .tick(&d, true, &mut next, Duration::ZERO, &mut id, &out)
            .unwrap();
        assert!(pending.inflight());
        pending.statement_reply(41, true, 1, None, &out);
        assert!(rx.try_recv().is_err());
        pending.statement_reply(
            42,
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
        pending.statement_reply(42, true, 0, None, &out);
        assert!(rx.try_recv().is_err());
        pending.statement(20261210, Instant::now(), Duration::ZERO);
        pending
            .tick(&d, false, &mut next, Duration::ZERO, &mut id, &out)
            .unwrap();
        assert!(rx.recv().unwrap()["error"]
            .as_str()
            .unwrap()
            .contains("timed out"));
    }
}
