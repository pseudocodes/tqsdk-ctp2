use super::*;
#[path = "valuation_tests.rs"]
mod valuation;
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
