//! Exercise the production time selector without a vendor connection.
use super::{
    market_time::{Source, Tick},
    Valuation,
};
use crate::book::Book;
use crate::state::Rows;
use serde_json::{json, Value};

const SYMBOL: &str = "DCE.m2705";
const DAY: u32 = 20261211;
const OPEN_US: i64 = 1_796_954_400_000_000; // 2026-12-11 10:00:00 +08:00

fn md(ms: i64, price: f64) -> Tick {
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
fn newer_only_under_reordering_and_equal_prices() {
    let mut book = account();
    let v = &mut book.valuation;
    v.enable_timed_prices("20261211");
    v.feed(&json!({SYMBOL:{"timestamp_us":OPEN_US,"last_price":100,"volume_multiple":10,"ins_class":"FUTURE"}}));
    verify_mark(&v.refresh_quotes().unwrap(), 100., 101.);
    v.price(SYMBOL, Source::Md, md(2100, 102.));
    verify_mark(&v.refresh_quotes().unwrap(), 102., 161.);
    v.timed_quote(SYMBOL, &quote(1_950_000, 99.));
    v.timed_quote(SYMBOL, &quote(2_100_000, 98.));
    assert!(v.refresh_quotes().is_none());
    v.timed_quote(SYMBOL, &quote(2_100_001, 103.));
    v.price(SYMBOL, Source::Md, md(2100, 96.));
    verify_mark(&v.refresh_quotes().unwrap(), 103., 191.);
    // Same price advances time without repricing.
    v.price(SYMBOL, Source::Md, md(3000, 103.));
    v.timed_quote(SYMBOL, &quote(2_999_999, 150.));
    assert!(v.refresh_quotes().is_none());
    v.reset_source(SYMBOL, Source::Quote);
    assert!(v.refresh_quotes().is_none());
    v.reset_source(SYMBOL, Source::Md);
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
        assert!(!md(1, bad).valid(DAY));
    }
    assert!(!md(1000, 100.).valid(20261214));
    assert!(!Tick { us: 0, ..md(0, 1.) }.valid(DAY));
    assert!(!Tick {
        day: 20261214,
        ..md(0, 1.)
    }
    .valid(20261214));
    let mut a = account();
    let mut b = account();
    for book in [&mut a, &mut b] {
        book.valuation.enable_timed_prices("20261211");
        book.valuation
            .feed(&json!({SYMBOL:{"volume_multiple":10,"ins_class":"FUTURE"}}));
    }
    a.valuation.price(SYMBOL, Source::Md, md(2100, 102.));
    b.valuation.price(SYMBOL, Source::Md, md(1000, 101.));
    a.valuation.price("DCE.a2705", Source::Md, md(1000, 50.));
    assert!(!a.valuation.positions.contains_key("DCE.a2705"));
    verify_mark(&a.valuation.refresh_quotes().unwrap(), 102., 161.);
    verify_mark(&b.valuation.refresh_quotes().unwrap(), 101., 131.);
    let v = &mut a.valuation;
    v.enable_timed_prices("20261214");
    // Friday night and Saturday morning belong to the same trading day.
    let night = Tick {
        day: 20261214,
        us: 1_796_994_000_000_000,
        ..md(0, 105.)
    };
    v.price(SYMBOL, Source::Md, night);
    verify_mark(&v.refresh_quotes().unwrap(), 105., 251.);
    v.timed_quote(
        SYMBOL,
        &json!({"timestamp_us":1_797_004_860_000_000_i64,"last_price":106}),
    );
    v.price(SYMBOL, Source::Md, night);
    verify_mark(&v.refresh_quotes().unwrap(), 106., 281.);
}

#[test]
fn md_before_position_and_late_contract_metadata() {
    let mut v = Valuation::default();
    v.enable_timed_prices("20261211");
    v.price(SYMBOL, Source::Md, md(2100, 102.));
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
