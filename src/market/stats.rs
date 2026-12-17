//! Online matching and bounded per-symbol statistics. Times are offsets from
//! the common SPI clock, never exchange timestamps.
use super::time::{datetime, Book, Key};
use serde_json::{json, Value};
use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;

pub const SECOND: u64 = 1_000_000_000;
pub const MAX_PENDING: usize = 4096;

pub struct Slice {
    pub until: u64,
    pub deadline: u64,
    pub key: Key,
    pub adopted: usize,
    pub seq: u64,
    pub first: Book,
    pub eligible: bool,
    pub czce_zero_ms: bool,
    pub conflict: bool,
    pub ambiguous: bool,
    pub stamps: Vec<Option<u64>>,
    pub seen: Vec<bool>,
    pub raw_day: String,
    pub raw_action: String,
}
impl Slice {
    pub fn observe(&mut self, i: usize, now: u64, cb: u64, book: Book) {
        self.conflict |= self.first != book;
        self.ambiguous |= self.czce_zero_ms && self.seen[i];
        self.seen[i] = true;
        if now < self.until {
            self.stamps[i] = Some(self.stamps[i].map_or(cb, |v| v.min(cb)));
        }
    }
    fn status(&self, interrupted: bool) -> &'static str {
        if interrupted {
            "interrupted"
        } else if !self.eligible {
            "ineligible"
        } else if self.conflict {
            "conflict"
        } else if self.ambiguous {
            "ambiguous"
        } else if self.stamps.iter().any(Option::is_none) {
            "missing"
        } else {
            "matched"
        }
    }
}

#[derive(Default, Clone)]
struct Member {
    adopted: u64,
    wins: u64,
    missing: u64,
    mismatch: u64,
    sum: u128,
    histogram: BTreeMap<u64, u64>,
    diagnostic: BTreeMap<&'static str, u64>,
}
#[derive(Default, Clone)]
struct Counts {
    second: u64,
    buckets: BTreeMap<&'static str, u64>,
    sources: Vec<Member>,
}

fn quantile(hist: &BTreeMap<u64, u64>, n: u64, p: u64) -> Option<f64> {
    if n == 0 {
        return None;
    }
    let mut left = (n * p).div_ceil(100);
    for (&value, &count) in hist {
        if left <= count {
            return Some(value as f64 / 1000.);
        }
        left -= count;
    }
    None
}
fn rate(n: u64, total: u64) -> Option<f64> {
    (total > 0).then(|| n as f64 / total as f64)
}

#[derive(Clone)]
struct Record {
    cursor: u64,
    key: Key,
    seq: u64,
    czce_zero_ms: bool,
    source: usize,
    stamps: Vec<Option<u64>>,
    status: &'static str,
    leaders: Vec<usize>,
    raw_day: String,
    raw_action: String,
}
impl Record {
    fn value(&self, names: &[String]) -> Value {
        let mut callbacks = json!({});
        let mut lag = json!({});
        let mut missing = vec![];
        let first = self.stamps.iter().flatten().min().copied().unwrap_or(0);
        for (name, t) in names.iter().zip(&self.stamps) {
            if let Some(t) = t {
                callbacks[name] = json!(t);
                if self.status == "matched" {
                    lag[name] = json!((t - first) as f64 / 1000.);
                }
            } else {
                missing.push(name);
            }
        }
        json!({"cursor":self.cursor,"seq":self.seq,"session_day":self.key.day.to_string(),
               "trading_day":self.raw_day,"action_day":self.raw_action,
               "datetime":datetime(self.key.ms),"volume":self.key.volume,
               "amount":self.key.amount.map(|a|a as f64/10000.),
               "amount_mode":if self.key.amount.is_some(){"verified"}else{"diagnostic"},
               "time_resolution":"millisecond","czce_zero_ms":self.czce_zero_ms,
               "adopted_source":names[self.source],"status":self.status,
               "callback_ns":callbacks,"lag_us":lag,"missing_sources":missing,
               "leaders":self.leaders.iter().map(|i|&names[*i]).collect::<Vec<_>>()})
    }
}

#[derive(Default)]
pub struct Stats {
    series: VecDeque<Arc<Counts>>,
    records: VecDeque<Arc<Record>>,
    pub serial: u64,
    pub last_close: u64,
}
impl Stats {
    pub fn begin_day(&mut self) {
        // Keep the detail cursor continuous, partition the rolling ranks.
        self.series.clear();
        self.last_close = 0;
    }
    // Copy handles only. Formatting a large page or merging histograms must
    // never hold up the next market event.
    pub fn snapshot(&self, details: bool) -> Self {
        Self {
            series: if details {
                VecDeque::new()
            } else {
                self.series.clone()
            },
            records: if details {
                self.records.clone()
            } else {
                VecDeque::new()
            },
            serial: self.serial,
            last_close: self.last_close,
        }
    }

    fn current(&mut self, now: u64, n: usize) -> &mut Counts {
        let second = now / SECOND;
        if self.series.back().is_none_or(|c| c.second != second) {
            while self
                .series
                .front()
                .is_some_and(|c| c.second + 300 <= second)
            {
                self.series.pop_front();
            }
            self.series.push_back(Arc::new(Counts {
                second,
                sources: vec![Member::default(); n],
                ..Default::default()
            }));
        }
        Arc::make_mut(self.series.back_mut().unwrap())
    }
    pub fn count(&mut self, now: u64, n: usize, key: &'static str) {
        *self.current(now, n).buckets.entry(key).or_default() += 1;
    }
    pub fn mark(&mut self, now: u64, n: usize, i: usize, key: &'static str) {
        *self.current(now, n).sources[i]
            .diagnostic
            .entry(key)
            .or_default() += 1;
    }
    pub fn close(&mut self, s: Slice, now: u64, tie: u64, interrupted: bool, capacity: usize) {
        let status = s.status(interrupted);
        let c = self.current(now, s.stamps.len());
        *c.buckets.entry("closed").or_default() += 1;
        *c.buckets.entry(status).or_default() += 1;
        c.sources[s.adopted].adopted += 1;
        if !interrupted && s.eligible {
            *c.buckets.entry("eligible").or_default() += 1;
            for (member, stamp) in c.sources.iter_mut().zip(&s.stamps) {
                member.missing += u64::from(stamp.is_none());
            }
        }
        let mut leaders = vec![];
        if status == "matched" {
            let t0 = *s.stamps.iter().flatten().min().unwrap();
            for (i, member) in c.sources.iter_mut().enumerate() {
                let lag = s.stamps[i].unwrap() - t0;
                if lag <= tie {
                    leaders.push(i);
                }
                member.sum += u128::from(lag);
                // Keep six significant binary digits, including exact zero.
                let shift = (64 - lag.leading_zeros()).saturating_sub(6);
                *member.histogram.entry((lag >> shift) << shift).or_default() += 1;
            }
            if leaders.len() == 1 {
                c.sources[leaders[0]].wins += 1;
                c.sources[s.adopted].mismatch += u64::from(leaders[0] != s.adopted);
            } else {
                *c.buckets.entry("ties").or_default() += 1;
            }
        }
        self.serial += 1;
        self.last_close = now;
        self.records.push_back(Arc::new(Record {
            cursor: self.serial,
            key: s.key,
            seq: s.seq,
            czce_zero_ms: s.czce_zero_ms,
            source: s.adopted,
            stamps: s.stamps,
            status,
            leaders,
            raw_day: s.raw_day,
            raw_action: s.raw_action,
        }));
        self.trim(capacity);
    }
    pub fn trim(&mut self, capacity: usize) {
        while self.records.len() > capacity {
            self.records.pop_front();
        }
    }
    pub fn page(
        &self,
        names: &[String],
        after: Option<u64>,
        limit: usize,
    ) -> Result<Value, String> {
        let oldest = self.serial - self.records.len() as u64;
        let start = after.unwrap_or(oldest);
        if start > self.serial {
            return Err("cursor is ahead of this stream".into());
        }
        let lost = oldest.saturating_sub(start);
        let rows = self
            .records
            .iter()
            .skip(start.saturating_sub(oldest) as usize)
            .take(limit)
            .map(|r| r.value(names))
            .collect::<Vec<_>>();
        Ok(
            json!({"next":start+lost+rows.len() as u64,"lost":lost,"rows":rows,"latest":self.serial}),
        )
    }
    pub fn report(&self, names: &[String], window: u64, now: u64, pending: usize) -> Value {
        let mut total = Counts {
            sources: vec![Member::default(); names.len()],
            ..Default::default()
        };
        for c in self
            .series
            .iter()
            .filter(|c| c.second + window > now / SECOND)
        {
            for (&k, &v) in &c.buckets {
                *total.buckets.entry(k).or_default() += v;
            }
            for (dst, src) in total.sources.iter_mut().zip(&c.sources) {
                dst.adopted += src.adopted;
                dst.missing += src.missing;
                dst.wins += src.wins;
                dst.mismatch += src.mismatch;
                dst.sum += src.sum;
                for (&k, &v) in &src.histogram {
                    *dst.histogram.entry(k).or_default() += v;
                }
                for (&k, &v) in &src.diagnostic {
                    *dst.diagnostic.entry(k).or_default() += v;
                }
            }
        }
        let count = |k: &str| total.buckets.get(k).copied().unwrap_or(0);
        let n = count("matched");
        let mut sources = json!({});
        for (name, m) in names.iter().zip(&total.sources) {
            sources[name] = json!({"adopted":m.adopted,"callback_wins":m.wins,"win_rate":rate(m.wins,n),
                "adoption_mismatch":m.mismatch,"missing":m.missing,"missing_rate":rate(m.missing,count("eligible")),
                "mean_lag_us":if n==0{None}else{Some(m.sum as f64/n as f64/1000.)},
                "p50_lag_us":quantile(&m.histogram,n,50),"p95_lag_us":quantile(&m.histogram,n,95),
                "p99_lag_us":quantile(&m.histogram,n,99),"diagnostics":m.diagnostic});
        }
        json!({"window":window,"last_close_ns":self.last_close,"opened":count("opened"),
            "closed":count("closed"),"matched":n,"pending":pending,"coverage":rate(n,count("closed")),
            "conflicts":count("conflict"),"ambiguous":count("ambiguous"),"missing":count("missing"),
            "ties":count("ties"),"tie_rate":rate(count("ties"),n),"interrupted":count("interrupted"),
            "ineligible":count("ineligible"),"stats_overflow":count("stats_overflow"),
            "histogram_bits":6,"sources":sources})
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sample(seq: u64) -> Slice {
        Slice {
            until: 2000,
            deadline: 2000,
            key: Key {
                day: 20261211,
                ms: 100,
                volume: 1,
                amount: Some(10),
            },
            adopted: 0,
            seq,
            first: [0; 22],
            eligible: true,
            czce_zero_ms: false,
            conflict: false,
            ambiguous: false,
            stamps: vec![None; 2],
            seen: vec![false; 2],
            raw_day: "20261211".into(),
            raw_action: "20261211".into(),
        }
    }

    #[test]
    fn winner_uses_callback_time_and_cursor_loss_does_not_change_statistics() {
        let mut stats = Stats::default();
        let names = vec!["A".into(), "B".into()];
        for seq in 1..=3 {
            let mut s = sample(seq);
            s.observe(0, 1600, 1500, [0; 22]);
            s.observe(1, 1800, 1000, [0; 22]);
            s.observe(1, 1900, 1800, [0; 22]);
            stats.close(s, 2000, if seq == 3 { 500 } else { 0 }, false, 2);
        }
        let result = stats.report(&names, 1, 2001, 0);
        assert_eq!(result["sources"]["A"]["adoption_mismatch"], 2);
        assert_eq!(result["sources"]["B"]["callback_wins"], 2);
        assert_eq!(result["ties"], 1);
        let page = stats.page(&names, Some(0), 2).unwrap();
        assert_eq!(page["lost"], 1);
        assert_eq!(page["rows"][0]["leaders"], json!(["B"]));
        assert_eq!(page["rows"][0]["lag_us"]["A"], 0.5);
        assert_eq!(page["rows"][1]["leaders"], json!(["A", "B"]));
        assert_eq!(stats.report(&names, 1, SECOND + 1, 0)["matched"], 0);
    }

    #[test]
    fn ambiguity_guard_does_not_admit_late_sources() {
        let mut s = sample(1);
        s.czce_zero_ms = true;
        s.deadline += SECOND;
        s.observe(0, 1000, 999, [0; 22]);
        s.observe(1, 2000, 1990, [0; 22]);
        assert_eq!(s.status(false), "missing");
        s.observe(0, 3000, 2990, [0; 22]);
        assert_eq!(s.status(false), "ambiguous");
        s.observe(1, 4000, 3990, [1; 22]);
        assert_eq!(s.status(false), "conflict");
        assert_eq!(s.status(true), "interrupted");
    }
}
