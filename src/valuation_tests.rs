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
        b.valuation
            .feed(&json!({RB:{"ins_class":"FUTURE","volume_multiple":10,"last_price":3610}}));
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
