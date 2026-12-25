//! Offline trader session, query replay, position accounting and valuation scenarios.
use super::*;

mod bootstrap {
    use super::*;
    use crossbeam_channel::unbounded;
    use std::cell::Cell;
    struct Fake {
        events: Sender<SpiEvent>,
        tries: Cell<u32>,
        retry: bool,
        error: bool,
    }
    impl Driver for Fake {
        fn records(&self, _: RowKind, _: &str, _: &str, _: i32) -> i32 {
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
        fn request(&self, p: Phase, id: i32) -> i32 {
            let send = |e| self.events.send(e).unwrap();
            let row = match p {
                Phase::Login => Some(json!({"day":"20261211"})),
                Phase::Funds => Some(json!({"currency":"CNY","ctp_balance":20})),
                Phase::Positions => {
                    self.tries.set(self.tries.get() + 1);
                    if self.retry && self.tries.get() == 1 {
                        return -2;
                    }
                    if self.retry && self.tries.get() == 2 {
                        send(SpiEvent::Order(json!({})));
                    }
                    send(SpiEvent::Reply(p, id - 1, true, 123, None));
                    send(SpiEvent::Reply(
                        p,
                        id,
                        false,
                        0,
                        Some(
                            json!({"n":self.tries.get(),"direction":"2","exchange":"DCE","instrument":"m2705"}),
                        ),
                    ));
                    None
                }
                _ => None,
            };
            send(SpiEvent::Reply(
                p,
                id,
                true,
                if self.error && p == Phase::Settlement {
                    42
                } else {
                    0
                },
                row,
            ));
            0
        }
    }
    #[test]
    fn snapshot_only_after_all_queries_and_stable_round() {
        let (tx, rx) = unbounded();
        let (o, events) = unbounded();
        let (stop, quit) = unbounded();
        tx.send(SpiEvent::Connected).unwrap();
        let join = std::thread::spawn(move || {
            let f = Fake {
                events: tx,
                tries: Cell::new(0),
                retry: true,
                error: false,
            };
            drive(
                &f,
                &rx,
                &quit,
                &o,
                &crossbeam_channel::never(),
                Duration::from_secs(2),
                Duration::from_millis(1),
            )
        });
        let mut phases = vec![];
        loop {
            let e = events.recv_timeout(Duration::from_secs(2)).unwrap();
            if e["kind"] == "phase" {
                phases.push(e["phase"].as_str().unwrap().to_owned());
                continue;
            }
            assert_eq!(
                e["positions"],
                json!([{"n":3,"direction":"2","exchange":"DCE","instrument":"m2705"}])
            );
            assert_eq!(e["orders"], json!([]));
            assert_eq!(e["generation"], 1);
            break;
        }
        assert_eq!(
            phases,
            [
                "connect",
                "authenticate",
                "login",
                "settlement_confirm",
                "positions",
                "funds",
                "trading_params",
                "orders",
                "trades",
                "positions",
                "funds",
                "orders",
                "trades"
            ]
        );
        stop.send(()).unwrap();
        assert!(join.join().unwrap().is_ok());
    }
    #[test]
    fn settlement_error_is_fatal_and_never_ready() {
        let (tx, rx) = unbounded();
        let (o, events) = unbounded();
        let (_stop, quit) = unbounded();
        tx.send(SpiEvent::Connected).unwrap();
        let e = drive(
            &Fake {
                events: tx,
                tries: Cell::new(0),
                retry: false,
                error: true,
            },
            &rx,
            &quit,
            &o,
            &crossbeam_channel::never(),
            Duration::from_secs(2),
            Duration::ZERO,
        )
        .unwrap_err();
        assert_eq!(e, "CTP settlement_confirm ErrorID=42");
        assert!(!events.try_iter().any(|v| v["kind"] == "snapshot"));
    }
}

mod schedule {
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
        fn records(&self, _: RowKind, _: &str, _: &str, _: i32) -> i32 {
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
                let pending =
                    stats["cooling"].as_u64().unwrap() + stats["queued"].as_u64().unwrap();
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
            if latest["marks"]["positions"]["DCE.m2705"]["position_cost_long"]
                == (lots * 1000) as f64
            {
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
}

mod account {
    use super::{json, Rows, Value};
    use crate::trader::book::Book;

    fn row(today: i32, his: i32) -> Value {
        json!({"exchange":"SHFE","instrument":"rb2701","hedge":"1","unit":"","direction":"2","quantity":today+his,"today":today})
    }
    fn rows(pos: Vec<Value>, orders: Vec<Value>, trades: Vec<Value>) -> Rows {
        Rows {
            positions: pos,
            funds: vec![json!({"currency":"CNY"})],
            orders,
            trades,
        }
    }
    fn fill(id: &str, qty: i32, offset: &str) -> Value {
        json!({"day":"20261211","exchange":"SHFE","instrument":"rb2701","direction":if offset=="0"{"0"}else{"1"},"offset":offset,"hedge":"1","unit":"","sys_id":"S","trade":id,"volume":qty,"price":100.0})
    }
    fn order(r: &str, traded: i32, status: &str) -> Value {
        json!({"day":"20261211","front":2,"session":3,"reference":r,"exchange":"SHFE","instrument":"rb2701","sys_id":"S","volume":10,"traded":traded,"status":status})
    }
    fn book() -> Book {
        let mut b = Book::default();
        b.login(&json!({"day":"20261211","front":2,"session":3,"max_ref":"20"}))
            .unwrap();
        b
    }
    fn live(b: &mut Book) -> Value {
        b.publish()["live"]["SHFE.rb2701"].clone()
    }
    #[test]
    fn pending_order_flags_remain_ctp_characters_in_json() {
        let mut b = book();
        b.insert_intent(&json!({
            "order_id":"spread", "exchange_id":"SHFE", "instrument_id":"SP au2610&au2704",
            "direction":"SELL", "offset":"OPEN", "offset_leg2":"CLOSETODAY",
            "volume":2, "price_type":"LIMIT", "limit_price":1,
            "time_condition":"IOC", "volume_condition":"ALL"
        }))
        .unwrap();
        let pending = &b.orders["spread"];
        for (field, expected) in [
            ("direction", "1"),
            ("offset", "0"),
            ("offset2", "3"),
            ("status", "a"),
            ("price_type", "2"),
            ("time_condition", "1"),
            ("volume_condition", "3"),
        ] {
            assert_eq!(pending[field], expected, "{field}");
        }
    }

    #[test]
    fn fills_before_order_and_older_order_reports_converge() {
        let mut b = book();
        b.initialize(rows(vec![row(0, 5)], vec![], vec![])).unwrap();
        let r = b
            .insert_intent(
                &json!({"order_id":"mine","volume":10,"exchange_id":"SHFE","instrument_id":"rb2701"}),
            )
            .unwrap();
        b.trade(fill("T1", 3, "0"), true).unwrap();
        b.order(order(&r, 0, "3"), false).unwrap();
        assert_eq!(b.orders["mine"]["traded"], 3);
        b.order(order(&r, 5, "1"), false).unwrap();
        b.trade(fill("T2", 2, "0"), true).unwrap();
        assert_eq!(b.orders["mine"]["traded"], 5);
        assert_eq!(live(&mut b), json!([5, 5, 0, 0]));
        b.order(order(&r, 5, "5"), false).unwrap();
        b.order(order(&r, 0, "3"), false).unwrap();
        assert!(!b.trade(fill("T1", 3, "0"), true).unwrap());
        b.position_end(vec![row(0, 5)], 2, 0).unwrap();
        assert_eq!(b.orders["mine"]["status"], "5");
        assert_eq!(b.orders["mine"]["traded"], 5);
        assert_eq!(live(&mut b), json!([5, 5, 0, 0]));
    }
    #[test]
    fn closing_fills_apply_only_once_across_query_and_push() {
        let mut b = book();
        b.initialize(rows(vec![row(2, 5)], vec![], vec![])).unwrap();
        b.trade(fill("Y", 3, "1"), true).unwrap();
        b.position_end(vec![row(2, 5)], 2, 0).unwrap();
        assert!(!b.trade(fill("Y", 3, "1"), true).unwrap());
        b.trade(fill("T", 1, "3"), true).unwrap();
        assert!(!b.trade(fill("T", 1, "3"), true).unwrap());
        assert_eq!(live(&mut b), json!([1, 2, 0, 0]));
    }
    #[test]
    fn initial_history_seeds_ids_without_adding_fills_to_current_positions() {
        let mut b = book();
        b.initialize(rows(
            vec![row(3, 0)],
            vec![order("15", 3, "1")],
            vec![fill("old", 3, "0")],
        ))
        .unwrap();
        assert_eq!(live(&mut b), json!([3, 0, 0, 0]));
        assert!(!b.trade(fill("old", 3, "0"), true).unwrap());
        assert_eq!(live(&mut b), json!([3, 0, 0, 0]));
        assert!(b.trade(fill("old", 4, "0"), true).is_err());
    }

    #[test]
    fn persistent_query_discrepancies_are_visible_without_replacing_live_quantities() {
        let mut b = book();
        b.initialize(rows(vec![row(0, 5)], vec![], vec![])).unwrap();
        b.trade(fill("T1", 2, "0"), true).unwrap();
        for (quiet, followup, blocked) in [
            (false, false, false),
            (true, true, false),
            (true, false, true),
        ] {
            assert_eq!(
                b.position_end(vec![row(0, 5)], 2, usize::from(quiet))
                    .unwrap(),
                followup
            );
            assert_eq!(b.blocked.contains("SHFE.rb2701"), blocked);
            assert_eq!(live(&mut b), json!([2, 5, 0, 0]));
        }
        let mut corrected = row(2, 5);
        corrected["opened"] = json!(2);
        assert!(!b.position_end(vec![corrected], 3, 1).unwrap());
        assert!(b.blocked.is_empty());
    }

    #[test]
    fn two_spread_legs_do_not_count_as_two_parent_lots() {
        let mut b = book();
        b.initialize(rows(vec![], vec![], vec![])).unwrap();
        // Each leg can carry the same exchange order id and trade id.
        let mut left = fill("F", 1, "0");
        let mut right = left.clone();
        right["instrument"] = json!("rb2705");
        right["direction"] = json!("1");
        b.trade(left.clone(), true).unwrap();
        let mut parent = order("24", 0, "3");
        parent["instrument"] = json!("SP rb2701&rb2705");
        parent["volume"] = json!(1);
        b.order(parent.clone(), false).unwrap();
        b.trade(right.clone(), true).unwrap();
        assert!(!b.trade(right, true).unwrap());
        assert_eq!(b.publish()["orders"][0]["traded"], 0);
        parent["traded"] = json!(1);
        parent["status"] = json!("0");
        b.order(parent, false).unwrap();
        left["instrument"] = json!("SP rb2701&rb2705");
        b.trade(left, true).unwrap();
        let snapshot = b.publish();
        assert_eq!(snapshot["orders"][0]["traded"], 1);
        assert_eq!(snapshot["live"]["SHFE.rb2701"], json!([1, 0, 0, 0]));
        assert_eq!(snapshot["live"]["SHFE.rb2705"], json!([0, 0, 1, 0]));
        assert!(snapshot["live"].get("SHFE.SP rb2701&rb2705").is_none());
    }

    mod valuation {
        use super::*;

        const RB: &str = "SHFE.rb2701";

        fn baseline(positions: Vec<Value>, margin: f64, profit: f64) -> Rows {
            let mut r = rows(positions, vec![], vec![]);
            r.funds = vec![
                json!({"currency":"CNY","ctp_balance":10000.+profit,"ctp_available":10000.+profit-margin,
                               "margin":margin,"position_profit":profit,"close_profit":0.,"market_value":0.}),
                json!({"currency":"USD","ctp_balance":150.}),
            ];
            r
        }
        fn mark(b: &mut Book, quotes: Value) -> Value {
            b.valuation.feed(&quotes);
            b.valuation.refresh_quotes().unwrap_or_default()
        }
        fn tick(b: &mut Book, price: i64) -> Value {
            mark(
                b,
                json!({RB:{"ins_class":"FUTURE","last_price":price,"volume_multiple":10}}),
            )
        }
        fn priced(id: &str, qty: i32, offset: &str, price: i32) -> Value {
            let mut t = fill(id, qty, offset);
            t["price"] = json!(price);
            t
        }
        fn historical() -> Value {
            json!({"exchange":"SHFE","instrument":"rb2701","hedge":"1","unit":"","direction":"2",
            "date":"2","quantity":2,"today":0,"yd":2,"open_cost":70000.,"position_cost":72000.,
            "margin":6000.,"position_profit":100.,"close_profit":0.})
        }
        fn start() -> Book {
            let mut b = book();
            b.initialize(baseline(vec![historical()], 6000., 100.))
                .unwrap();
            b.publish();
            b
        }

        #[test]
        fn history_cost_slots_and_query_price_fallback() {
            let mut b = start();
            let initial = b.publish();
            let p = &initial["marks"]["positions"][RB];
            assert_eq!(p["position_profit"], 100.);
            assert_eq!(initial["marks"]["missing"], json!([RB]));
            let a = mark(
                &mut b,
                json!({RB:{"volume_multiple":10,"ins_class":"FUTURE"}}),
            );
            let p = &a["positions"][RB];
            assert_eq!(p["market_value"], 72100.);
            assert_eq!(p["float_profit"], 2100.);
            let a = tick(&mut b, 3610);
            let p = &a["positions"][RB];
            // Only slot zero is serialized. Averages and P&L use both.
            assert_eq!(p["open_cost_long"], 0.);
            assert_eq!(p["position_cost_long"], 0.);
            assert_eq!(p["open_price_long"], 3500.);
            assert_eq!(p["position_price_long"], 3600.);
            assert_eq!(p["float_profit"], 2200.);
            assert_eq!(p["position_profit"], 200.);
            assert_eq!(p["market_value"], 72200.);
            let x = &a["accounts"]["CNY"];
            assert_eq!(x["balance"], 10200.);
            assert_eq!(x["ctp_balance"], 10200.);
            assert_eq!(x["market_value"], 0.);
            assert!(a["accounts"].get("USD").is_none());
            assert!(tick(&mut b, 3610).is_null());
            let fallback = tick(&mut b, 0);
            assert_eq!(fallback["positions"][RB]["position_profit"], 100.);
            assert_eq!(fallback["positions"][RB]["float_profit"], 2100.);
            assert_eq!(fallback["accounts"]["CNY"]["balance"], 10100.);
            assert_eq!(fallback["missing"], json!([RB]));
        }

        #[test]
        fn partial_fill_then_position_end_then_funds_end() {
            let mut b = start();
            tick(&mut b, 3620);
            let trade = priced("half", 1, "1", 3615);
            b.trade(trade.clone(), true).unwrap();
            assert!(!b.trade(trade.clone(), true).unwrap());
            let a = b.publish();
            let p = &a["marks"]["positions"][RB];
            assert_eq!(p["pos_long_his"], 1);
            assert_eq!(p["volume_long"], 1);
            assert_eq!(p["position_profit"], 400.);
            assert_eq!(p["margin"], 6000.);
            assert_eq!(p["close_profit"], 0.);
            assert_eq!(a["marks"]["accounts"]["CNY"]["balance"], 10400.);
            // A stale in-flight response doesn't restore two live lots. Price
            // changes until a valid new query still mark TWO broker financial lots.
            let old = baseline(vec![historical()], 6000., 100.);
            assert!(!b.position_end(old.positions, 2, 0).unwrap());
            assert_eq!(b.publish()["marks"]["pending_trades"], true);
            let a = tick(&mut b, 3630);
            assert_eq!(a["positions"][RB]["position_profit"], 600.);
            assert_eq!(a["positions"][RB]["volume_long"], 1);
            assert_eq!(a["accounts"]["CNY"]["balance"], 10600.);
            let mut h = historical();
            for (key, v) in [
                ("quantity", json!(1)),
                ("closed", json!(1)),
                ("open_cost", json!(35000.)),
                ("position_cost", json!(36000.)),
                ("position_profit", json!(300.)),
                ("margin", json!(3000.)),
                ("close_profit", json!(150.)),
            ] {
                h[key] = v;
            }
            let mut r = baseline(vec![h], 3000., 300.);
            r.funds[0]["ctp_balance"] = json!(10448.);
            r.funds[0]["close_profit"] = json!(150.);
            r.trades.push(trade);
            b.position_end(r.positions, 3, b.trade_count()).unwrap();
            let a = b.publish();
            let p = &a["marks"]["positions"][RB];
            assert_eq!(p["position_profit"], 300.);
            assert_eq!(p["float_profit"], 1300.);
            assert_eq!(p["close_profit"], 150.);
            assert_eq!(p["close_profit_by_open"], 0.);
            assert_eq!(a["marks"]["accounts"]["CNY"]["balance"], 10600.);
            assert_eq!(a["position_generation"], 3);
            assert_eq!(a["funding_generation"], 1);
            b.funds_end(r.funds, 3);
            assert_eq!(b.publish()["marks"]["accounts"]["CNY"]["balance"], 10448.);
            // A repeat tick must not be applied twice.
            let a = tick(&mut b, 3640);
            assert_eq!(a["accounts"]["CNY"]["balance"], 10548.);
            assert!(tick(&mut b, 3640).is_null());
            assert_eq!(b.publish()["marks"]["accounts"]["CNY"]["balance"], 10548.);
        }

        #[test]
        fn new_position_and_equal_volume_reopen_dont_install_execution_prices() {
            let mut b = book();
            b.initialize(baseline(vec![], 0., 0.)).unwrap();
            b.publish();
            let first = priced("A", 1, "0", 100);
            b.trade(first.clone(), true).unwrap();
            let a = b.publish();
            assert_eq!(a["marks"]["positions"][RB]["volume_long"], 1);
            let a = tick(&mut b, 105);
            let p = &a["positions"][RB];
            assert_eq!(p["open_cost_long"], 0.);
            assert_eq!(p["open_price_long"], 0.);
            assert_eq!(p["position_profit"], 0.);
            assert_eq!(a["accounts"]["CNY"]["balance"], 10000.);
            let row = json!({"exchange":"SHFE","instrument":"rb2701","hedge":"1","direction":"2","date":"1",
                "opened":1,"quantity":1,"today":1,"open_cost":1000.,"position_cost":1000.,"margin":50.,
                "position_profit":50.,"close_profit":0.});
            let mut batch = baseline(vec![row.clone()], 50., 50.);
            batch.trades.push(first.clone());
            b.position_end(batch.positions, 2, 1).unwrap();
            b.funds_end(batch.funds, 2);
            assert_eq!(
                b.publish()["marks"]["positions"][RB]["position_profit"],
                50.
            );
            b.trade(priced("B", 1, "3", 105), true).unwrap();
            b.trade(priced("C", 1, "0", 102), true).unwrap();
            let mut stale = baseline(vec![row.clone()], 50., 50.);
            stale.trades.push(first);
            assert!(b.position_end(stale.positions, 3, b.trade_count()).unwrap());
            let a = b.publish();
            assert_eq!(a["funding_generation"], 2);
            assert_eq!(a["marks"]["positions"][RB]["open_price_long"], 100.);
            assert_eq!(a["marks"]["pending_trades"], true);
            assert!(!b.position_end(vec![row], 4, b.trade_count()).unwrap());
            assert_eq!(b.publish()["marks"]["accounts"]["CNY"]["balance"], 10050.);
        }

        #[test]
        fn mixed_hedge_groups_and_order_frozen() {
            let mut b = book();
            let mut other = historical();
            other["hedge"] = json!("3");
            other["strike_frozen"] = json!(1);
            let mut short = other.clone();
            short["direction"] = json!("3");
            let mut o = order("10", 0, "3");
            o["offset"] = json!("1");
            o["direction"] = json!("1");
            o["hedge"] = json!("1");
            o["volume"] = json!(2);
            let mut batch = baseline(vec![historical(), other, short], 6000., 100.);
            batch.orders.push(o.clone());
            b.initialize(batch).unwrap();
            b.publish();
            let a = tick(&mut b, 3610);
            let p = &a["positions"][RB];
            assert_eq!(p["pos_long_his"], 2);
            assert_eq!(p["volume_long"], 2);
            assert_eq!(p["volume_long_other"], 2);
            assert_eq!(p["volume_short"], 2);
            assert_eq!(p["pos_short_his"], 0);
            assert!(p.get("volume_short_other").is_none());
            assert_eq!(p["volume_long_frozen_his"], 2);
            assert_eq!(p["volume_long_frozen_other"], 1);
            assert_eq!(p["float_profit_short_other"], -2200.);
            assert_eq!(p["market_value_other"], 144400.);
            assert_eq!(p["margin"], 18000.);
            assert_eq!(a["accounts"]["CNY"]["margin"], 6000.);
            o["status"] = json!("5");
            b.order(o, false).unwrap();
            assert_eq!(
                b.publish()["marks"]["positions"][RB]["volume_long_frozen"],
                0
            );
        }

        #[test]
        fn option_profit_excluded_from_equity_but_included_in_position() {
            let mut b = book();
            let opt = "DCE.m2705-C-3000";
            let mut call = json!({"exchange":"DCE","instrument":"m2705-C-3000","hedge":"1","direction":"2",
                "quantity":2,"today":1,"yd":1,"open_cost":400.,"position_cost":410.,"margin":0.,
                "position_profit":0.,"close_profit":0.});
            let long = call.clone();
            call["direction"] = json!("3");
            call["quantity"] = json!(1);
            call["yd"] = json!(0);
            call["open_cost"] = json!(220.);
            call["position_cost"] = json!(220.);
            b.initialize(baseline(vec![historical(), long, call], 6000., 100.))
                .unwrap();
            b.publish();
            let a = mark(
                &mut b,
                json!({RB:{"last_price":3610,"ins_class":"FUTURE","volume_multiple":10},
                opt:{"last_price":25,"volume_multiple":10,"ins_class":"OPTION","pre_settlement":19}}),
            );
            let p = &a["positions"][opt];
            assert_eq!(p["market_value_long"], 500.);
            assert_eq!(p["market_value_short"], -250.);
            assert_eq!(p["position_profit"], 60.);
            assert_eq!(p["float_profit"], 70.);
            let f = &a["accounts"]["CNY"];
            assert_eq!(f["position_profit"], 200.);
            assert_eq!(f["float_profit"], 2270.);
            assert_eq!(f["pre_option_market_value"], 190.);
            assert_eq!(f["balance"], 10200.);
            assert_eq!(f["ctp_balance"], 10450.);
            assert_eq!(f["available"], 4200.);
            assert_eq!(f["ctp_available"], 4200.);
            let a = mark(&mut b, json!({opt:{"last_price":30,"pre_settlement":20}}));
            assert_eq!(a["positions"].as_object().unwrap().len(), 1);
            let f = &a["accounts"]["CNY"];
            assert_eq!(f["balance"], 10200.);
            assert_eq!(f["ctp_balance"], 10500.);
            assert_eq!(f["pre_option_market_value"], 190.);
        }

        #[test]
        fn available_algorithms_and_price_coalescing() {
            for (algo, expected) in [
                (None, 3800.),
                (Some('1'), 3800.),
                (Some('2'), 3900.),
                (Some('3'), 4000.),
                (Some('4'), 4100.),
            ] {
                let mut b = start();
                b.valuation.algorithm = algo;
                b.valuation.feed(
                    &json!({RB:{"ins_class":"FUTURE","volume_multiple":10,"last_price":3610}}),
                );
                b.valuation.feed(&json!({RB:{"last_price":3590}}));
                let a = b.valuation.refresh_quotes().unwrap();
                assert_eq!(a["accounts"]["CNY"]["available"], expected);
                assert_eq!(a["accounts"]["CNY"]["ctp_available"], expected);
                assert_eq!(a["accounts"]["CNY"]["balance"], 9800.);
                assert!(b.valuation.refresh_quotes().is_none());
            }
        }

        #[test]
        fn one_cent_threshold_uses_last_accepted_profit() {
            let mut b = start();
            tick(&mut b, 3600);
            for (p, accepted) in [(3600.00025, false), (3600.00045, false), (3600.00075, true)] {
                let a = mark(&mut b, json!({RB:{"last_price":p}}));
                assert_eq!(a["accounts"]["CNY"]["balance"] != 10000., accepted);
                assert!(a["positions"][RB]["position_profit"].as_f64().unwrap() > 0.);
            }
        }

        #[test]
        fn disconnect_and_identical_reconnect_keep_financials() {
            let mut b = start();
            tick(&mut b, 3610);
            let lost = mark(&mut b, json!({RB:{"reset":true}}));
            assert_eq!(lost["missing"], json!([RB]));
            assert_eq!(lost["accounts"], json!({}));
            assert_eq!(lost["positions"], json!({}));
            let same = tick(&mut b, 3610);
            assert_eq!(same["missing"], json!([]));
            assert_eq!(same["accounts"], json!({}));
            assert_eq!(b.publish()["marks"]["accounts"]["CNY"]["balance"], 10200.);
            assert_eq!(tick(&mut b, 3620)["accounts"]["CNY"]["balance"], 10400.);
        }

        #[test]
        fn merged_funds_before_last_position_reprices_without_a_tick_or_extra_funds() {
            let mut b = start();
            tick(&mut b, 3610);
            b.trade(priced("open", 1, "0", 3600), true).unwrap();
            let today = json!({"exchange":"SHFE","instrument":"rb2701","hedge":"1","direction":"2",
                "date":"1","opened":1,"quantity":1,"today":1,"open_cost":36000.,
                "position_cost":36000.,"margin":3000.,"position_profit":100.,"close_profit":0.});
            let fresh = baseline(vec![historical(), today], 9000., 300.);
            b.funds_end(fresh.funds, 3);
            let early = b.publish();
            assert_eq!(early["marks"]["accounts"]["CNY"]["balance"], 10200.);
            assert_eq!(early["marks"]["accounts"]["CNY"]["margin"], 9000.);
            assert_eq!(early["query_generation"], 1);
            b.position_end(fresh.positions, 3, b.trade_count()).unwrap();
            let last = b.publish();
            assert_eq!(last["query_generation"], 3);
            assert_eq!(last["funding_generation"], early["funding_generation"]);
            assert_eq!(last["marks"]["accounts"]["CNY"]["position_profit"], 300.);
            assert_eq!(last["marks"]["accounts"]["CNY"]["balance"], 10300.);
            assert_eq!(last["marks"]["accounts"]["CNY"]["available"], 1300.);
            assert_eq!(b.publish()["marks"]["accounts"]["CNY"]["balance"], 10300.);
        }

        #[test]
        fn same_side_two_dates_and_an_intervening_fill_between_end_markers() {
            let mut today = historical();
            today["date"] = json!("1");
            today["today"] = json!(2);
            today["open_cost"] = json!(72400.);
            today["position_cost"] = json!(72400.);
            let mut b = book();
            b.initialize(baseline(vec![historical(), today.clone()], 12000., 200.))
                .unwrap();
            b.publish();
            let a = tick(&mut b, 3630);
            let p = &a["positions"][RB];
            assert_eq!(p["open_cost_long"], 72400.);
            assert_eq!(p["position_cost_long"], 72400.);
            assert_eq!(p["open_price_long"], 3560.);
            assert_eq!(p["position_price_long"], 3610.);
            assert_eq!(p["position_profit"], 800.);
            assert_eq!(p["float_profit"], 2800.);
            let mut r = baseline(vec![historical(), today], 12000., 200.);
            r.funds[0]["ctp_balance"] = json!(80000.);
            b.position_end(r.positions, 3, b.trade_count()).unwrap();
            b.publish();
            b.trade(priced("late", 1, "3", 3630), true).unwrap();
            b.funds_end(r.funds, 3);
            let a = b.publish();
            assert_eq!(a["marks"]["positions"][RB]["pos_long_today"], 1);
            // Independent funding is accepted, then marked against the most recent
            // complete position response (800 vs broker 200).
            assert_eq!(a["marks"]["accounts"]["CNY"]["balance"], 80600.);
            assert_eq!(a["funding_generation"], 2);
            assert_eq!(a["marks"]["pending_trades"], true);
        }

        #[test]
        fn czce_close_can_span_both_hedge_groups() {
            let mut spec = historical();
            spec["exchange"] = json!("CZCE");
            spec["instrument"] = json!("SR705");
            let mut hedge = spec.clone();
            hedge["hedge"] = json!("3");
            let mut b = book();
            b.initialize(baseline(vec![spec.clone(), hedge.clone()], 12000., 200.))
                .unwrap();
            b.publish();
            let mut t = priced("close", 3, "1", 3610);
            t["exchange"] = json!("CZCE");
            t["instrument"] = json!("SR705");
            t["hedge"] = json!("3");
            b.trade(t, true).unwrap();
            let a = b.publish();
            let p = &a["marks"]["positions"]["CZCE.SR705"];
            assert_eq!(p["volume_long"], 0);
            assert_eq!(p["volume_long_other"], 1);
            assert_eq!(p["margin"], 12000.);
            spec["quantity"] = json!(0);
            spec["closed"] = json!(2);
            hedge["quantity"] = json!(1);
            hedge["closed"] = json!(1);
            hedge["margin"] = json!(3000.);
            let r = baseline(vec![spec, hedge], 3000., 100.);
            b.position_end(r.positions, 3, b.trade_count()).unwrap();
            let a = b.publish();
            assert_eq!(a["marks"]["positions"]["CZCE.SR705"]["margin"], 3000.);
        }

        #[test]
        fn empty_position_and_stale_zero_row_do_not_resurrect_financials() {
            let mut b = start();
            tick(&mut b, 3610);
            b.trade(priced("close", 2, "1", 3610), true).unwrap();
            let mut old = historical();
            old["quantity"] = json!(0);
            old["closed"] = json!(2);
            old["close_profit"] = json!(200.);
            old["close_profit_by_open"] = json!(999.);
            let r = baseline(vec![old], 0., 0.);
            b.position_end(r.positions, 3, b.trade_count()).unwrap();
            let a = b.publish();
            let p = &a["marks"]["positions"][RB];
            for field in [
                "position_profit",
                "float_profit",
                "market_value",
                "margin",
                "position_price_long",
                "open_price_long",
                "close_profit_by_open",
            ] {
                assert_eq!(p[field], 0., "{field}");
            }
            assert_eq!(p["close_profit"], 200.);
            assert_eq!(a["marks"]["accounts"]["CNY"]["margin"], 6000.);
            b.funds_end(r.funds, 3);
            assert_eq!(b.publish()["marks"]["accounts"]["CNY"]["margin"], 0.);
        }

        #[test]
        fn empty_late_response_preserves_live_financials_but_not_a_funding_barrier() {
            let mut b = start();
            tick(&mut b, 3610);
            b.trade(priced("late", 1, "0", 3610), true).unwrap();
            b.position_end(Vec::new(), 2, 0).unwrap();
            let pending = b.publish();
            let p = &pending["marks"]["positions"][RB];
            assert_eq!(p["volume_long"], 3);
            assert_eq!(p["position_profit"], 200.);
            assert_eq!(p["margin"], 6000.);
            assert_eq!(pending["marks"]["pending_trades"], true);
            let mut r = baseline(Vec::new(), 6400., 200.);
            r.funds[0]["commission"] = json!(5.);
            b.funds_end(r.funds, 2);
            let a = b.publish();
            assert_eq!(a["marks"]["accounts"]["CNY"]["margin"], 6400.);
            assert_eq!(a["funds"][0]["commission"], 5.);
            assert_eq!(a["query_generation"], 2);
        }
    }
}
