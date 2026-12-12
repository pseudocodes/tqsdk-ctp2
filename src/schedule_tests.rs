//! Offline end-to-end replay through the actual single-writer event loop.
use super::*;
use crossbeam_channel::unbounded;
use std::cell::Cell;
use std::sync::{
    atomic::{AtomicI64, Ordering},
    Arc,
};

struct Replay {
    spi: Sender<SpiEvent>,
    requests: Sender<(Phase, i32, i64)>,
    started: Cell<bool>,
    broker_lots: Arc<AtomicI64>,
    gap: Duration,
    next: Cell<Instant>,
    attempts: Cell<usize>,
    accepted: Cell<usize>,
}

fn account(margin: i64) -> Value {
    json!({"currency":"CNY","ctp_balance":1000000.,"ctp_available":1000000-margin,
        "position_profit":0.,"margin":margin})
}
fn position(n: i64) -> Value {
    json!({"exchange":"DCE","instrument":"m2705","direction":"2","hedge":"1",
           "quantity":n,"today":n,"opened":n,"open_cost":1000*n,"position_cost":1000*n,
           "margin":50*n,"position_profit":0.,"close_profit":0.})
}
fn fill(i: i64) -> Value {
    json!({"exchange":"DCE","instrument":"m2705","direction":"0","hedge":"1",
           "sys_id":"large","trade":i.to_string(),"price":100.,"offset":"0","volume":1})
}
impl Driver for Replay {
    fn request(&self, p: Phase, id: i32) -> i32 {
        if !self.started.get() {
            let row = match p {
                Phase::Login => Some(json!({"day":"20261211"})),
                Phase::Funds => Some(account(0)),
                Phase::Trades => {
                    self.started.set(true);
                    None
                }
                _ => None,
            };
            self.spi.send(SpiEvent::Reply(p, id, true, 0, row)).unwrap();
            return 0;
        }
        // No history requests may escape into the continuous-trading path.
        assert!(matches!(p, Phase::Positions | Phase::Funds));
        self.attempts.set(self.attempts.get() + 1);
        let now = Instant::now();
        if now < self.next.get() {
            return -3;
        }
        self.next.set(now + self.gap);
        self.accepted.set(self.accepted.get() + 1);
        // Capture the broker cut at admission, even when its last fragment
        // will not be delivered until after another burst of fills.
        self.requests
            .send((p, id, self.broker_lots.load(Ordering::SeqCst)))
            .unwrap();
        0
    }
    fn records(&self, _: crate::query_rows::RowKind, _: &str, _: &str, _: i32) -> i32 {
        unreachable!()
    }
    fn margin(&self, _: &str, _: &str, _: i32) -> i32 {
        unreachable!()
    }
    fn statement(&self, _: u32, _: i32) -> i32 {
        unreachable!()
    }
    fn place(&self, _: &Value, _: &str, _: i32) -> Result<i32, String> {
        unreachable!()
    }
    fn cancel(&self, _: &Value, _: i32) -> Result<i32, String> {
        unreachable!()
    }
}

struct Session {
    spi: Sender<SpiEvent>,
    requests: Receiver<(Phase, i32, i64)>,
    events: Receiver<Value>,
    stop: Sender<()>,
    broker_lots: Arc<AtomicI64>,
    worker: std::thread::JoinHandle<(Result<(), String>, usize, usize)>,
}
impl Session {
    fn start(timeout: Duration, gap: Duration) -> Self {
        let (spi, rx) = unbounded();
        let (r, requests) = unbounded();
        let (o, events) = unbounded();
        let (stop, quit) = unbounded();
        let tx = spi.clone();
        let broker_lots = Arc::new(AtomicI64::new(0));
        let control = broker_lots.clone();
        let worker = std::thread::spawn(move || {
            let d = Replay {
                spi: tx,
                broker_lots: control,
                requests: r,
                started: Cell::new(false),
                gap,
                next: Cell::new(Instant::now()),
                attempts: Cell::new(0),
                accepted: Cell::new(0),
            };
            let res = drive(
                &d,
                &rx,
                &quit,
                &o,
                &crossbeam_channel::never(),
                timeout,
                QUERY_POLL,
            );
            (res, d.attempts.get(), d.accepted.get())
        });
        spi.send(SpiEvent::Connected).unwrap();
        let s = Self {
            spi,
            requests,
            events,
            stop,
            worker,
            broker_lots,
        };
        let init = s.snapshot();
        assert_eq!(init["query_generation"], 1);
        s
    }
    fn snapshot(&self) -> Value {
        loop {
            let e = self.events.recv_timeout(Duration::from_secs(3)).unwrap();
            match e["kind"].as_str() {
                Some("snapshot") => return e,
                Some("phase") => continue,
                _ => panic!("unexpected {e}"),
            }
        }
    }
    fn next(&self, phase: Phase) -> i32 {
        let (p, id, _) = self.requests.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(p, phase);
        id
    }
    fn finish(self) -> (usize, usize) {
        self.stop.send(()).unwrap();
        let (result, attempts, accepted) = self.worker.join().unwrap();
        result.unwrap();
        (attempts, accepted)
    }
    fn report(&self, phase: Phase, id: i32, last: bool, row: Option<Value>) {
        self.spi
            .send(SpiEvent::Reply(phase, id, last, 0, row))
            .unwrap();
    }
}

fn continuous(bursts: i64, period: Duration, quota: Duration, login_timeout: Duration) {
    let s = Session::start(login_timeout, quota);
    let start = Instant::now();
    s.spi.send(SpiEvent::Order(json!({"exchange":"DCE","instrument":"m2705","front":1,"session":1,
        "reference":"11","sys_id":"large","status":"3","direction":"0","offset":"0","volume":1000,"traded":0}))).unwrap();
    s.snapshot();
    let mut latest = Value::Null;
    let mut lots = 0;
    let mut last_fill = start;
    let mut max_pending = 0;
    let mut positions = 0;
    let mut funds = 0;
    for i in 0..bursts {
        let due = start + period * i as u32;
        std::thread::sleep(due.saturating_duration_since(Instant::now()));
        // Hold each accepted response across more fills. Both query kinds
        // must still advance, and the old quantity must never replace live.
        let active = s.requests.try_recv().ok();
        for _ in 0..4 {
            lots += 1;
            let report = SpiEvent::Trade(fill(lots));
            s.broker_lots.store(lots, Ordering::SeqCst);
            last_fill = Instant::now();
            s.spi.send(report).unwrap();
            latest = s.snapshot();
            let stats = &latest["query_stats"];
            let pending = stats["cooling"].as_u64().unwrap() + stats["queued"].as_u64().unwrap();
            max_pending = max_pending.max(pending);
            assert!(pending <= 2, "{stats}");
            assert_eq!(latest["live"]["DCE.m2705"][0], lots);
            assert_eq!(latest["orders"][0]["traded"], lots);
        }
        s.spi.send(SpiEvent::Trade(fill(lots))).unwrap(); // duplicate
        if let Some((p, id, old)) = active {
            assert!(s.requests.is_empty());
            let row = match p {
                Phase::Positions => {
                    positions += 1;
                    position(old)
                }
                Phase::Funds => {
                    funds += 1;
                    account(old * 50)
                }
                _ => unreachable!(),
            };
            s.report(p, id, true, Some(row));
            latest = s.snapshot();
            assert_eq!(latest["live"]["DCE.m2705"][0], lots);
            if p == Phase::Positions {
                assert_eq!(
                    latest["marks"]["positions"]["DCE.m2705"]["position_cost_long"],
                    (old * 1000) as f64
                );
            } else {
                assert_eq!(
                    latest["marks"]["accounts"]["CNY"]["margin"],
                    (old * 50) as f64
                );
            }
        }
    }
    assert!(start.elapsed() > login_timeout);
    assert_eq!(latest["position_generation"], positions + 1);
    assert_eq!(latest["funding_generation"], funds + 1);
    assert!(positions >= 2 && funds >= 2);
    assert_eq!(latest["trades"].as_array().unwrap().len(), lots as usize);
    assert_eq!(latest["orders"][0]["status"], "3");
    assert_eq!(latest["blocked_symbols"], json!([]));
    let stats = &latest["query_stats"];
    let merged = stats["merged"].as_i64().unwrap();
    let backlog = stats["queued"].as_i64().unwrap()
        + stats["cooling"].as_i64().unwrap()
        + i64::from(!stats["inflight"].is_null());
    assert!(merged > 0 && backlog > 0);
    assert_eq!(2 * lots + 1, merged + backlog + positions + funds);
    assert!(backlog <= 3); // at most one in flight, plus one pending per kind
    println!("input={:.3}s fills={lots} unfilled={} positions={positions} funds={funds} merged={merged} outstanding={backlog} peak_pending={max_pending} gap_ms={}",
        last_fill.duration_since(start).as_secs_f64(),1000-lots,quota.as_millis());
    // Leave the very same rate limiter in place until both broker results
    // cover the final fill. No synthetic request and no additional quote.
    let mut pos_after = None;
    let mut funds_after = None;
    for _ in 0..backlog {
        let (p, id, cut) = s.requests.recv_timeout(Duration::from_secs(3)).unwrap();
        let row = match p {
            Phase::Positions => position(cut),
            Phase::Funds => account(50 * cut),
            _ => unreachable!(),
        };
        s.report(p, id, true, Some(row));
        latest = s.snapshot();
        let elapsed = last_fill.elapsed();
        if latest["marks"]["positions"]["DCE.m2705"]["position_cost_long"] == (lots * 1000) as f64 {
            pos_after.get_or_insert(elapsed);
        }
        if latest["marks"]["accounts"]["CNY"]["margin"] == (lots * 50) as f64 {
            funds_after.get_or_insert(elapsed);
        }
    }
    let pos_after = pos_after.unwrap();
    let funds_after = funds_after.unwrap();
    let converged = pos_after.max(funds_after);
    assert!(converged < quota * 3 + Duration::from_secs(1));
    assert_eq!(latest["query_stats"]["queued"], 0);
    assert_eq!(latest["query_stats"]["cooling"], 0);
    assert!(latest["query_stats"]["inflight"].is_null());
    assert_eq!(latest["marks"]["pending_trades"], false);
    assert_eq!(
        latest["marks"]["positions"]["DCE.m2705"]["position_cost_long"],
        (lots * 1000) as f64
    );
    assert_eq!(
        latest["marks"]["accounts"]["CNY"]["margin"],
        (50 * lots) as f64
    );
    assert_eq!(latest["live"]["DCE.m2705"][0], lots);
    let (attempts, accepted) = s.finish();
    assert!(attempts > accepted);
    assert_eq!(accepted as i64, positions + funds + backlog);
    // The replay's only simulated refusal is -3. A stable one-second
    // quota should need just the initial probes, not a retry per poll.
    assert_eq!(latest["query_stats"]["busy"], 0);
    assert_eq!(latest["query_stats"]["rate_limited"], attempts - accepted);
    if quota == Duration::from_secs(1) {
        assert!(attempts - accepted <= 6, "repeated rate-limit probing");
    }
    println!(
        "positions_after={:.3}s funds_after={:.3}s converged_after={:.3}s drained_at={:.3}s admitted={accepted} throttled={} balance_margin={}",
        pos_after.as_secs_f64(),funds_after.as_secs_f64(),converged.as_secs_f64(),start.elapsed().as_secs_f64(),
        attempts - accepted,
        latest["marks"]["accounts"]["CNY"]["margin"]
    );
}

#[test]
fn partial_fills_outlive_the_startup_timeout() {
    continuous(
        14,
        Duration::from_millis(80),
        Duration::from_millis(140),
        Duration::from_millis(500),
    );
}

#[test]
#[ignore = "wall-clock stress replay spanning the 45 second login budget"]
fn full_length_partial_fill_replay() {
    continuous(
        231,
        Duration::from_millis(200),
        Duration::from_secs(1),
        Duration::from_secs(45),
    );
}

#[test]
fn a_stalled_response_only_expires_that_request() {
    let s = Session::start(Duration::from_secs(2), Duration::ZERO);
    s.spi.send(SpiEvent::Trade(fill(1))).unwrap();
    s.snapshot();
    let req = s.next(Phase::Positions);
    s.report(Phase::Positions, req, false, Some(position(1)));
    assert!(s.requests.recv_timeout(Duration::from_secs(3)).is_err());
    // A non-final fragment renews the five second deadline.
    s.report(Phase::Positions, req, false, None);
    assert!(s
        .requests
        .recv_timeout(Duration::from_millis(2400))
        .is_err());
    s.report(Phase::Funds, req, true, Some(account(99)));
    s.report(Phase::Positions, req + 9, true, None);
    let err = s.events.recv_timeout(Duration::from_secs(4)).unwrap();
    assert_eq!(err["kind"], "refresh_error");
    assert_eq!(err["query"], "positions");
    assert!(err["error"].as_str().unwrap().contains("timed out"));
    let funds = s.next(Phase::Funds);
    // Expired fragments, errors and late end markers cannot finish funds.
    s.report(Phase::Positions, req, true, None);
    s.spi.send(SpiEvent::Error(req, 42)).unwrap();
    s.report(Phase::Funds, funds, true, Some(account(50)));
    let current = s.snapshot();
    assert_eq!(current["position_generation"], 1);
    assert_eq!(current["funding_generation"], 2);
    assert_eq!(current["marks"]["accounts"]["CNY"]["margin"], 50.);
    assert_eq!(
        current["marks"]["positions"]["DCE.m2705"]["open_cost_long"],
        0.
    );
    s.spi.send(SpiEvent::Trade(fill(2))).unwrap();
    assert_eq!(s.snapshot()["live"]["DCE.m2705"][0], 2);
    assert_ne!(s.next(Phase::Positions), req);
    s.finish();
}

#[test]
fn two_contracts_share_one_query_and_keep_advancing_during_a_multipart_result() {
    use Phase::{Funds, Positions};
    let s = Session::start(Duration::from_secs(2), Duration::ZERO);
    let a = "DCE.a2705";
    let m = "DCE.m2705";
    let mut other = fill(2);
    other["instrument"] = json!("a2705");
    s.spi.send(SpiEvent::Trade(fill(1))).unwrap();
    s.spi.send(SpiEvent::Trade(other)).unwrap();
    s.snapshot();
    let initial = s.snapshot();
    assert_eq!(initial["query_stats"]["merged"], 2);
    let p = s.next(Positions);
    let mut second = position(1);
    second["instrument"] = json!("a2705");
    s.report(Positions, p, false, Some(position(1)));
    s.spi.send(SpiEvent::Trade(fill(3))).unwrap();
    let during = s.snapshot();
    assert_eq!(during["position_generation"], 1);
    assert_eq!(during["live"][m][0], 2);
    assert_eq!(during["marks"]["positions"][m]["open_cost_long"], 0.);
    s.report(Positions, p, true, Some(second.clone()));
    let partial = s.snapshot();
    assert_eq!(partial["position_generation"], 2);
    assert_eq!(partial["live"][m][0], 2);
    assert_eq!(partial["live"][a][0], 1);
    assert_eq!(partial["marks"]["positions"][m]["open_cost_long"], 1000.);
    assert_eq!(partial["marks"]["positions"][a]["open_cost_long"], 1000.);
    assert_eq!(partial["marks"]["pending_trades"], true);
    let f = s.next(Funds);
    s.report(Funds, f, true, Some(account(150)));
    let funded = s.snapshot();
    assert_eq!(funded["funding_generation"], 2);
    assert_eq!(funded["marks"]["accounts"]["CNY"]["margin"], 150.);
    let p = s.next(Positions);
    s.report(Positions, p, false, Some(second));
    s.report(Positions, p, true, Some(position(2)));
    let reconciled = s.snapshot();
    assert_eq!(reconciled["marks"]["pending_trades"], false);
    assert_eq!(reconciled["marks"]["positions"][m]["open_cost_long"], 2000.);
    // The queued funds request already covered the late fill. Only the
    // in-flight position request needed a successor.
    assert_eq!(reconciled["query_generation"], 3);
    assert_eq!(reconciled["query_stats"]["queued"], 0);
    assert_eq!(reconciled["query_stats"]["cooling"], 0);
    assert_eq!(s.finish(), (3, 3));
}
