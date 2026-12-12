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
