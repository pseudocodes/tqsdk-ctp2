//! Resolve CTP's exchange-specific dates without using the host date.
use super::{fields, price, volume, Raw, Stamped};
use crate::common::{clock_ns, txt};
use chrono::{DateTime, Datelike, NaiveDate, NaiveTime, Timelike};
use serde_json::{json, Value};
use std::collections::BTreeMap;

/// Minimal price candidate for account valuation. Independent of the group slice key.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Tick {
    pub day: u32,
    pub us: i64,
    pub price: f64,
    pub pre_settlement: f64,
}

impl Tick {
    // Both transports supply UTC epoch microseconds. Calendar checks use
    // Shanghai local time. Night sessions may have an earlier action day.
    pub fn valid(&self, trading_day: u32) -> bool {
        self.day == trading_day
            && (f64::EPSILON..1e20).contains(&self.price.abs())
            && Self::valid_time(self.us, trading_day)
    }

    pub(crate) fn valid_time(us: i64, trading_day: u32) -> bool {
        if us <= 0 {
            return false;
        }
        let Some(local) = us
            .checked_add(8 * 3600 * 1_000_000)
            .and_then(DateTime::from_timestamp_micros)
        else {
            return false;
        };
        let date = local.year() as i64 * 10000 + local.month() as i64 * 100 + local.day() as i64;
        date == i64::from(trading_day)
            || (date < i64::from(trading_day) && !(9..=15).contains(&local.hour()))
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Dates {
    Split,
    Trading,
    Natural,
}
impl Dates {
    fn name(self) -> &'static str {
        match self {
            Self::Split => "split",
            Self::Trading => "trading",
            Self::Natural => "natural",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Hash)]
pub(crate) struct Key {
    pub day: u32,
    pub ms: i64,
    pub volume: i32,
    pub amount: Option<i128>,
}
impl Key {
    pub fn advances(self, old: Self) -> bool {
        self.day == old.day
            && self != old
            && self.ms >= old.ms
            && self.volume >= old.volume
            && match (self.amount, old.amount) {
                (Some(a), Some(b)) => a >= b,
                (None, None) => true,
                _ => false,
            }
    }
}

fn date(s: &str) -> Option<NaiveDate> {
    if s.len() != 8 {
        return None;
    }
    NaiveDate::parse_from_str(s, "%Y%m%d").ok()
}
fn code(d: NaiveDate) -> u32 {
    (d.year() as u32) * 10000 + d.month() * 100 + d.day()
}
pub(crate) fn datetime(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms + 28_800_000)
        .map(|t| t.format("%Y-%m-%d %H:%M:%S%.6f").to_string())
        .unwrap_or_default()
}

#[derive(Clone, Debug)]
pub(crate) struct Spec {
    pub tick: f64,
    czce: bool,
    pub verified: bool,
    dates: Dates,
    provisional: bool,
    allow_blank_day: bool,
    allow_blank_night: bool,
    day: Vec<(u32, u32)>,
    night: Vec<(u32, u32)>,
    // Trading-date-only feeds index by settlement day. Other feeds index by
    // the actual night open date. Never scan the calendar on the hot path.
    sessions: BTreeMap<NaiveDate, NaiveDate>,
    version: String,
}

impl Spec {
    pub fn parse(symbol: &str, data: &Value) -> Result<Self, String> {
        let exchange = symbol.split_once('.').ok_or("invalid symbol")?.0;
        let tick = data["tick"]
            .as_f64()
            .filter(|x| x.is_finite() && *x > 0.)
            .ok_or("invalid price_tick")?;
        let dates = match data["date_rule"].as_str() {
            Some("trading") => Dates::Trading,
            Some("natural") => Dates::Natural,
            Some("split") => Dates::Split,
            _ => return Err("invalid date rule".into()),
        };
        let periods = |key: &str| -> Result<Vec<(u32, u32)>, String> {
            let mut rows = vec![];
            for p in data[key].as_array().ok_or("missing trading hours")? {
                let start = p[0]
                    .as_u64()
                    .filter(|&t| t < 86400)
                    .ok_or("invalid session start")?;
                let end = p[1]
                    .as_u64()
                    .filter(|&t| t >= start && t < 172800)
                    .ok_or("invalid session end")?;
                rows.push((start as u32, end as u32));
            }
            Ok(rows)
        };
        let mut sessions = BTreeMap::new();
        for (start, day) in data["sessions"]
            .as_object()
            .ok_or("invalid night calendar")?
        {
            let start = date(start).ok_or("invalid night date")?;
            let day = day
                .as_str()
                .and_then(date)
                .filter(|d| *d > start)
                .ok_or("invalid trading day")?;
            let (from, to) = if dates == Dates::Trading {
                (day, start)
            } else {
                (start, day)
            };
            if sessions.insert(from, to).is_some() {
                return Err("ambiguous night calendar".into());
            }
        }
        let mut night = periods("night")?;
        // For a scheduled 21:00 night open, the matching minute belongs to
        // the same session. Keep the calendar, day breaks and close unchanged.
        if matches!(exchange, "SHFE" | "INE" | "DCE" | "CZCE") {
            for (start, _) in &mut night {
                if *start == 21 * 3600 {
                    *start -= 60;
                }
            }
        }
        Ok(Self {
            tick,
            dates,
            provisional: exchange == "GFEX" && dates == Dates::Trading,
            allow_blank_day: matches!(exchange, "DCE" | "CFFEX"),
            allow_blank_night: exchange == "DCE" && dates == Dates::Trading,
            czce: exchange == "CZCE",
            verified: data["verified"] == true,
            day: periods("day")?,
            night,
            sessions,
            version: data["calendar_version"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
        })
    }

    fn resolve(
        &self,
        trading_day: &str,
        action_day: &str,
        time: &str,
        ms: i32,
        login_day: u32,
    ) -> Option<(u32, i64)> {
        let action_day = date(action_day)?;
        let t = NaiveTime::parse_from_str(time, "%H:%M:%S").ok()?;
        if !(0..1000).contains(&ms) || t.nanosecond() != 0 {
            return None;
        }
        let sec = t.num_seconds_from_midnight();
        let daytime = self.day.iter().any(|&(a, b)| (a..=b).contains(&sec));
        // A blank TradingDay is usable only with this connection's login day.
        // DCE night frames still need a unique trading-day -> night-open
        // mapping below. ActionDay is not the natural date on those frames.
        let inferred = trading_day.is_empty();
        let trading_day = if inferred {
            let allowed = if daytime {
                self.allow_blank_day
            } else {
                self.allow_blank_night
            };
            if !allowed || code(action_day) != login_day {
                return None;
            }
            action_day
        } else {
            date(trading_day)?
        };
        let mut hit = None;
        if trading_day == action_day && daytime {
            hit = Some((trading_day, action_day));
        }
        for &(a, b) in &self.night {
            for offset in [0, 86400] {
                if !(a..=b).contains(&(sec + offset)) {
                    continue;
                }
                let (start, day) = match self.dates {
                    Dates::Trading => {
                        if trading_day != action_day {
                            continue;
                        }
                        (*self.sessions.get(&trading_day)?, trading_day)
                    }
                    _ => {
                        let start = if offset > 0 {
                            action_day.pred_opt()?
                        } else {
                            action_day
                        };
                        (start, *self.sessions.get(&start)?)
                    }
                };
                let natural = if offset > 0 { start.succ_opt()? } else { start };
                let expected = match self.dates {
                    Dates::Trading => (day, day),
                    Dates::Natural => (natural, natural),
                    Dates::Split => (day, natural),
                };
                if (trading_day, action_day) != expected || hit.is_some() {
                    return None;
                }
                hit = Some((day, natural));
            }
        }
        let (day, natural) = hit?;
        let stamp = natural.and_time(t).and_utc().timestamp_millis() - 28_800_000;
        Some((code(day), stamp + i64::from(ms)))
    }
}

fn levels(r: &Raw) -> [(f64, i32); 10] {
    [
        (r.BidPrice1, r.BidVolume1),
        (r.AskPrice1, r.AskVolume1),
        (r.BidPrice2, r.BidVolume2),
        (r.AskPrice2, r.AskVolume2),
        (r.BidPrice3, r.BidVolume3),
        (r.AskPrice3, r.AskVolume3),
        (r.BidPrice4, r.BidVolume4),
        (r.AskPrice4, r.AskVolume4),
        (r.BidPrice5, r.BidVolume5),
        (r.AskPrice5, r.AskVolume5),
    ]
}

pub(crate) type Book = [i64; 22];
const EMPTY: i64 = i64::MIN;
pub(crate) struct Frame {
    pub raw: Stamped,
    pub source: String,
    pub seq: u64,
    pub epoch: u64,
    pub login_day: u32,
    pub ready: u64,
    pub time: Option<(u32, i64)>,
    pub spec: std::sync::Arc<Spec>,
}
impl Frame {
    pub fn valid(r: &Raw) -> bool {
        price(r.LastPrice).is_some()
            || levels(r)
                .iter()
                .any(|&(p, n)| volume(n) > 0 && price(p).is_some())
    }
    pub fn new(
        raw: &Stamped,
        source: &str,
        seq: u64,
        epoch: u64,
        login_day: u32,
        spec: std::sync::Arc<Spec>,
    ) -> Self {
        let r = &raw.row;
        let time = spec.resolve(
            &txt(&r.TradingDay),
            &txt(&r.ActionDay),
            &txt(&r.UpdateTime),
            r.UpdateMillisec,
            login_day,
        );
        Self {
            raw: *raw,
            source: source.into(),
            seq,
            epoch,
            login_day,
            time,
            spec,
            ready: clock_ns(),
        }
    }
    // A CZCE zero can cover several updates. This only affects ranking,
    // never the precision of this or any other instrument's event key.
    pub fn czce_zero_ms(&self) -> bool {
        self.spec.czce && self.raw.row.UpdateMillisec == 0
    }
    pub fn candidate(&self, five: bool) -> Result<(Key, Book), &'static str> {
        let (day, ms) = self.time.ok_or("unresolved_session")?;
        let r = &self.raw.row;
        if r.Volume < 0 || r.Volume == i32::MAX {
            return Err("invalid_volume");
        }
        let amount = if self.spec.verified {
            let v = price(r.Turnover)
                .filter(|v| *v >= 0.)
                .ok_or("invalid_turnover")?;
            Some((v * 10_000.).round_ties_even() as i128)
        } else {
            None
        };
        let key = Key {
            day,
            ms,
            volume: r.Volume,
            amount,
        };
        let mut book = [EMPTY; 22];
        let normalize = |price: f64| -> Result<i64, &'static str> {
            let n = price / self.spec.tick;
            if n.abs() >= i64::MAX as f64 || (n - n.round()).abs() > 1e-5 {
                Err("off_tick")
            } else {
                Ok(n.round() as i64)
            }
        };
        if let Some(last) = price(r.LastPrice) {
            book[0] = normalize(last)?;
        }
        if let Some(oi) = price(r.OpenInterest) {
            book[1] = (oi * 10000.).round_ties_even() as i64;
        }
        for (i, (px, n)) in levels(r)
            .into_iter()
            .take(if five { 10 } else { 2 })
            .enumerate()
        {
            if let Some(px) = price(px).filter(|_| volume(n) > 0) {
                book[2 + i * 2] = normalize(px)?;
                book[3 + i * 2] = i64::from(n);
            }
        }
        Ok((key, book))
    }
    pub fn display(&self) -> Value {
        let (mut data, _) = fields(&self.raw, self.seq).expect("validated MD frame");
        let stamp = self.time.map(|(_, ms)| datetime(ms)).unwrap_or_default();
        data["event_date"] = json!(stamp.get(..10).unwrap_or_default().replace('-', ""));
        data["datetime"] = json!(stamp);
        data["session_day_inferred"] = json!(self.time.is_some() && data["trading_day"] == "");
        data["session_day"] = json!(self
            .time
            .map(|(day, _)| day.to_string())
            .unwrap_or_default());
        data["time_resolution"] = json!("millisecond");
        data["czce_zero_ms"] = json!(self.czce_zero_ms());
        data["amount_mode"] = json!(if self.spec.verified {
            "verified"
        } else {
            "diagnostic"
        });
        data["date_rule"] = json!(self.spec.dates.name());
        data["provisional"] = json!(self.spec.provisional);
        data["calendar_version"] = json!(self.spec.version);
        data["source"] = json!(self.source);
        data["source_seq"] = json!(self.seq);
        data["source_epoch"] = json!(self.epoch);
        data["callback_ns"] = json!(self.raw.callback_ns);
        data["ready_ns"] = json!(self.ready);
        data
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(exchange: &str, dates: &str) -> Spec {
        Spec::parse(
            &format!("{exchange}.test"),
            &json!({
                "tick": 1., "date_rule":dates, "verified":exchange!="CZCE",
                "day":[[32400,54000]], "night":[[75600,95400]],
                "sessions":{"20190830":"20190902"}
            }),
        )
        .unwrap()
    }

    #[test]
    fn friday_and_post_midnight_use_the_actual_session_date() {
        let (fri, sat, mon) = ("20190830", "20190831", "20190902");
        for (exchange, rule, trading_day, action_day) in [
            ("SHFE", "split", mon, fri),
            ("DCE", "trading", mon, mon),
            ("GFEX", "trading", mon, mon),
            ("CZCE", "natural", fri, fri),
        ] {
            let s = spec(exchange, rule);
            let (day, ms) = s
                .resolve(trading_day, action_day, "21:00:00", 500, 20190902)
                .unwrap();
            assert_eq!(day, 20190902);
            assert_eq!(datetime(ms), "2019-08-30 21:00:00.500000");
            let (day_open, open) = s.resolve(mon, mon, "09:00:00", 0, 20190902).unwrap();
            assert_eq!(day_open, day);
            assert!(open > ms);
            assert_eq!(s.provisional, exchange == "GFEX");
            assert!(s
                .resolve(trading_day, action_day, "18:00:00", 0, 20190902)
                .is_none());
        }
        let after = spec("INE", "split")
            .resolve(mon, sat, "00:10:00", 0, 20190902)
            .unwrap();
        assert_eq!(datetime(after.1), "2019-08-31 00:10:00.000000");
        assert_eq!(after.0, 20190902);
        let mut gf = spec("GFEX", "trading");
        gf.night.clear();
        assert!(gf.resolve(mon, mon, "21:00:00", 0, 20190902).is_none());
    }

    #[test]
    fn friday_auction_match_uses_the_scheduled_night_only() {
        let (fri, mon) = ("20261225", "20261228");
        for (exchange, rule, trading, action, ms) in [
            ("SHFE", "split", mon, fri, 500),
            ("INE", "split", mon, fri, 500),
            ("DCE", "trading", mon, mon, 8),
            ("DCE", "trading", "", mon, 8),
            ("CZCE", "natural", fri, fri, 0),
        ] {
            let mut s = Spec::parse(
                &format!("{exchange}.option"),
                &json!({
                    "tick":0.01, "date_rule":rule, "day":[[32400,54000]],
                    "night":[[75600,82800]], "sessions":{ "20261225":"20261228" }
                }),
            )
            .unwrap();
            let resolve = |time, ms| s.resolve(trading, action, time, ms, 20261228);
            let opening = resolve("20:59:00", ms).unwrap();
            assert_eq!(opening.0, 20261228);
            assert_eq!(
                datetime(opening.1),
                format!("2026-12-25 20:59:00.{ms:03}000")
            );
            assert!(resolve("20:58:59", 999).is_none());
            assert!(resolve("19:11:04", 0).is_none());
            assert!(resolve("08:59:59", 999).is_none());
            assert_eq!(
                resolve("20:59:59", 999).unwrap().1 + 1,
                resolve("21:00:00", 0).unwrap().1
            );
            assert!(resolve("23:00:01", 0).is_none());
            s.sessions.clear();
            assert!(s
                .resolve(trading, action, "20:59:00", ms, 20261228)
                .is_none());
        }
    }

    #[test]
    fn no_auction_extension_without_an_applicable_21h_open() {
        for (exchange, night) in [
            ("DCE", json!([])),
            ("DCE", json!([[77400, 82800]])),
            ("GFEX", json!([[75600, 82800]])),
            ("CFFEX", json!([])),
        ] {
            let s = Spec::parse(
                &format!("{exchange}.test"),
                &json!({
                    "tick":1, "date_rule":"trading", "day":[[32400,54000]],
                    "night":night, "sessions":{"20261225":"20261228"}
                }),
            )
            .unwrap();
            assert!(s
                .resolve("20261228", "20261228", "20:59:00", 0, 20261228)
                .is_none());
        }
    }

    #[test]
    fn blank_trading_day_in_day_session_requires_matching_login() {
        for (ex, rule) in [("DCE", "trading"), ("CFFEX", "split")] {
            let s = spec(ex, rule);
            let d = "20190902";
            let expected = s.resolve(d, d, "14:43:01", 679, 20190902).unwrap();
            assert_eq!(s.resolve("", d, "14:43:01", 679, 20190902), Some(expected));
            assert!(s.resolve("", d, "14:43:01", 679, 20190903).is_none());
            assert!(s.resolve("bad", d, "14:43:01", 0, 20190902).is_none());
        }
        assert!(spec("CZCE", "natural")
            .resolve("", "20190902", "14:43:01", 0, 20190902)
            .is_none());
    }

    #[test]
    fn blank_night_trading_day_requires_dce_trading_rule_login_and_calendar() {
        let d = "20190902";
        let mut s = spec("DCE", "trading");
        s.night = vec![(21 * 3600, 23 * 3600)];
        for (time, ms, expected) in [
            ("22:59:59", 880, "2019-08-30 22:59:59.880000"),
            ("23:00:00", 30, "2019-08-30 23:00:00.030000"),
        ] {
            let resolved = s.resolve("", d, time, ms, 20190902).unwrap();
            assert_eq!(Some(resolved), s.resolve(d, d, time, ms, 20190902));
            assert_eq!(resolved.0, 20190902);
            assert_eq!(datetime(resolved.1), expected);
        }
        for (day, action, time, login) in [
            ("", d, "23:00:01", 20190902),
            ("", d, "21:00:00", 20190830),
            ("", "20190830", "21:00:00", 20190830),
            ("", "", "21:00:00", 20190902),
            ("bad", d, "21:00:00", 20190902),
        ] {
            assert!(s.resolve(day, action, time, 0, login).is_none());
        }
        for (ex, rule) in [
            ("GFEX", "trading"),
            ("CFFEX", "split"),
            ("CZCE", "natural"),
            ("SHFE", "split"),
            ("DCE", "split"),
            ("DCE", "natural"),
        ] {
            assert!(spec(ex, rule)
                .resolve("", d, "21:00:00", 0, 20190902)
                .is_none());
        }
        s.sessions.clear();
        assert!(s.resolve("", d, "21:00:00", 0, 20190902).is_none());
    }

    #[test]
    fn compare_each_frame_to_the_last_accepted_progress() {
        // A rejection never lowers the reference for the next candidate.
        for verified in [true, false] {
            let mut head = None;
            for (ms, volume, amount, expected) in [
                (500, 100, 30000, true),
                (500, 101, 30300, true),
                (1000, 101, 30300, true),
                (1000, 99, 29900, false),
                (400, 102, 30600, false),
                (500, 101, 29900, false),
                (1000, 100, 30000, false), // 101 -> 100 at the same time
                (1500, 100, 30400, false), // even a later time and larger amount cannot override volume
                (1500, 101, 30300, true),  // unchanged volume and amount, later time
            ] {
                let key = Key {
                    day: 20261211,
                    ms,
                    volume,
                    amount: verified.then_some(amount),
                };
                let accept = head.is_none_or(|old| key.advances(old));
                assert_eq!(accept, expected, "{key:?} after {head:?}");
                if accept {
                    head = Some(key);
                }
            }
        }
    }

    #[test]
    fn progress_is_componentwise_and_never_compares_across_days() {
        let head = Key {
            day: 20261211,
            ms: 100,
            volume: 10,
            amount: Some(1000),
        };
        let mut advances = 0;
        for ms in 99..=101 {
            for volume in 9..=11 {
                for m in 999..=1001 {
                    let k = Key {
                        ms,
                        volume,
                        amount: Some(m),
                        ..head
                    };
                    let ok = k.advances(head);
                    if ok {
                        assert!(ms >= 100 && volume >= 10 && m >= 1000 && k != head);
                        advances += 1;
                    }
                }
            }
        }
        assert_eq!(advances, 7);
        assert!(!Key {
            day: 20261214,
            ms: 101,
            ..head
        }
        .advances(head));
        assert!(!Key {
            ms: 101,
            amount: None,
            ..head
        }
        .advances(head));
    }
}
