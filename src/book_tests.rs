use super::*;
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
    b.refresh(rows(vec![row(0, 5)], vec![], vec![])).unwrap();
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
    b.refresh(rows(
        vec![row(0, 5)],
        vec![order(&r, 0, "3")],
        vec![fill("T1", 3, "0")],
    ))
    .unwrap();
    assert_eq!(b.orders["mine"]["status"], "5");
    assert_eq!(b.orders["mine"]["traded"], 5);
    assert_eq!(live(&mut b), json!([5, 5, 0, 0]));
}
#[test]
fn closing_fills_apply_only_once_across_query_and_push() {
    let mut b = book();
    b.refresh(rows(vec![row(2, 5)], vec![], vec![])).unwrap();
    b.trade(fill("Y", 3, "1"), true).unwrap();
    b.refresh(rows(
        vec![row(2, 5)],
        vec![],
        vec![fill("Y", 3, "1"), fill("T", 1, "3")],
    ))
    .unwrap();
    assert!(!b.trade(fill("T", 1, "3"), true).unwrap());
    assert_eq!(live(&mut b), json!([1, 2, 0, 0]));
}
#[test]
fn initial_history_seeds_ids_without_adding_fills_to_current_positions() {
    let mut b = book();
    b.refresh(rows(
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
    b.refresh(rows(vec![row(0, 5)], vec![], vec![])).unwrap();
    b.trade(fill("T1", 2, "0"), true).unwrap();
    for (quiet, followup, blocked) in [
        (false, false, false),
        (true, true, false),
        (true, false, true),
    ] {
        b.refresh(rows(vec![row(0, 5)], vec![], vec![])).unwrap();
        assert_eq!(b.audit(quiet), followup);
        assert_eq!(b.blocked.contains("SHFE.rb2701"), blocked);
        assert_eq!(live(&mut b), json!([2, 5, 0, 0]));
    }
    b.refresh(rows(vec![row(2, 5)], vec![], vec![])).unwrap();
    assert!(!b.audit(true));
    assert!(b.blocked.is_empty());
}
