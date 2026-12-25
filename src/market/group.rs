//! One ordered worker per group. The first admissible snapshot is delivered
//! immediately. Callback-time ranking has its own, strictly bounded lifetime.
use super::{
    hub::Display,
    stats::{Slice, Stats, MAX_PENDING, SECOND},
    time::{Book, Frame, Key},
};
use crate::common::{clock_ns, txt};
use crossbeam_channel::{bounded, Receiver, Sender};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    Arc, Mutex,
};
use std::thread::{self, JoinHandle};
use std::time::Duration;

pub enum Event {
    State(u64, &'static str, String),
    Data(Arc<Frame>),
}
struct Message {
    generation: u64,
    symbol: String,
    revision: u64,
    event: Event,
}
#[derive(Clone)]
pub struct Input {
    tx: Sender<Message>,
    wake: Sender<()>,
    dropped: Arc<AtomicU64>,
    high: Arc<AtomicU64>,
}
impl Input {
    pub fn send(&self, sym: &str, revision: u64, event: Event) {
        let generation = self.dropped.load(Ordering::Acquire);
        if self
            .tx
            .try_send(Message {
                generation,
                symbol: sym.to_owned(),
                revision,
                event,
            })
            .is_err()
        {
            self.dropped.fetch_add(1, Ordering::Release);
        }
        self.high.fetch_max(self.tx.len() as u64, Ordering::Relaxed);
        let _ = self.wake.try_send(());
    }
}

struct Member {
    epoch: u64,
    subscribed: bool,
    warm: bool,
    error: Option<String>,
    terminal: bool,
}
#[derive(Clone, Copy)]
struct Options {
    id: u64,
    window: u64,
    tie: u64,
    five: bool,
}
struct Stream {
    revision: u64,
    members: Vec<Member>,
    seq: u64,
    head: Option<(Key, usize, u64, Book)>,
    pending: BTreeMap<Key, Slice>,
    stats: Stats,
    day_votes: Vec<(usize, Arc<Frame>)>,
    state: &'static str,
    degraded: bool,
    last_error: String,
    last_issue: &'static str,
}

impl Stream {
    // Recompute only on member transitions. A healthy source's next price
    // must carry any errors still outstanding on the other sources.
    fn refresh_health(&mut self) {
        self.degraded = self.members.iter().any(|m| !m.warm);
        self.state = if self.members.iter().all(|m| m.terminal) {
            "error"
        } else if self.head.is_none() {
            if self.members.iter().any(|m| m.subscribed) {
                "subscribed"
            } else {
                "pending"
            }
        } else if self.members.iter().any(|m| m.warm) {
            "live"
        } else {
            "disconnected"
        };
        self.last_error = self
            .members
            .iter()
            .filter_map(|m| m.error.as_deref())
            .collect::<Vec<_>>()
            .join(", ");
    }

    fn health(&self) -> Value {
        json!({"state":self.state,"degraded":self.degraded,"last_error":self.last_error})
    }
}

struct Engine {
    options: Options,
    output: Arc<Display>,
    names: Vec<String>,
    streams: BTreeMap<String, Stream>,
    expiry: BTreeSet<(u64, String, Key)>,
    capacity: usize,
}
impl Engine {
    fn interrupt(&mut self, sym: &str, now: u64) {
        let stream = self.streams.get_mut(sym).unwrap();
        for (k, b) in std::mem::take(&mut stream.pending) {
            self.expiry.remove(&(b.deadline, sym.into(), k));
            stream
                .stats
                .close(b, now, self.options.tie, true, self.capacity);
        }
    }
    fn expire(&mut self, now: u64) {
        while self.expiry.first().is_some_and(|(t, ..)| *t <= now) {
            let (_, sym, key) = self.expiry.pop_first().unwrap();
            if let Some(stream) = self.streams.get_mut(&sym) {
                if let Some(b) = stream.pending.remove(&key) {
                    stream
                        .stats
                        .close(b, now, self.options.tie, false, self.capacity);
                }
            }
        }
    }
    fn state(
        &mut self,
        sym: &str,
        i: usize,
        epoch: u64,
        phase: &'static str,
        reason: String,
        now: u64,
    ) {
        let s = self.streams.get_mut(sym).unwrap();
        if epoch < s.members[i].epoch {
            return;
        }
        if s.members[i].warm || (s.members[i].epoch != 0 && s.members[i].epoch != epoch) {
            self.interrupt(sym, now);
        }
        let s = self.streams.get_mut(sym).unwrap();
        s.day_votes.retain(|(source, _)| *source != i);
        let member = &mut s.members[i];
        member.epoch = epoch;
        member.subscribed = phase == "subscribed";
        member.warm = false;
        member.terminal = phase == "error";
        if !reason.is_empty() {
            member.error = Some(format!("{} ({reason})", self.names[i]));
        }
        s.refresh_health();
        self.output
            .publish(self.options.id, sym, s.revision, None, s.health());
    }
    fn event(&mut self, i: usize, m: Message, now: u64) {
        self.expire(now);
        let sym = &m.symbol;
        let Some(s) = self
            .streams
            .get_mut(sym)
            .filter(|s| s.revision == m.revision)
        else {
            return;
        };
        match m.event {
            Event::State(epoch, phase, reason) => self.state(sym, i, epoch, phase, reason, now),
            Event::Data(f) => {
                if f.epoch < s.members[i].epoch || s.members[i].terminal {
                    return;
                }
                let n = self.names.len();
                let (key, book) = match f.candidate(self.options.five) {
                    Ok(pair) => pair,
                    Err(err) => {
                        s.last_issue = err;
                        s.stats.mark(now, n, i, err);
                        return;
                    }
                };
                if let Some((head, ..)) = s.head {
                    if key.day < head.day {
                        s.stats.mark(now, n, i, "old_day");
                        return;
                    }
                    if key.day > head.day {
                        s.last_issue = "day_pending";
                        // Keep the original admission order while a peer confirms
                        // the new day. Repeated frames from one feed cannot vote twice.
                        let confirmed = s
                            .day_votes
                            .iter()
                            .any(|(peer, v)| *peer != i && v.time.unwrap().0 == key.day);
                        if s.day_votes.len() == 64 {
                            s.day_votes.remove(0);
                            s.stats.mark(now, n, i, "day_buffer_overflow");
                        }
                        s.day_votes.push((i, f.clone()));
                        if !confirmed
                            && !(f.login_day == key.day
                                && s.members.iter().enumerate().all(|(j, m)| j == i || !m.warm))
                        {
                            return;
                        }
                        self.interrupt(sym, now);
                        let s = self.streams.get_mut(sym).unwrap();
                        let held = std::mem::take(&mut s.day_votes)
                            .into_iter()
                            .filter(|(_, v)| v.time.unwrap().0 == key.day)
                            .collect::<Vec<_>>();
                        s.head = None;
                        s.stats.begin_day();
                        for m in &mut s.members {
                            m.warm = false;
                        }
                        for (idx, frame) in held {
                            let (k, b) = frame.candidate(self.options.five).unwrap();
                            self.accept(sym, idx, frame, (k, b), now, true);
                        }
                        return;
                    }
                }
                self.accept(sym, i, f, (key, book), now, false);
            }
        }
    }
    fn accept(
        &mut self,
        sym: &str,
        i: usize,
        f: Arc<Frame>,
        (key, book): (Key, Book),
        now: u64,
        held: bool,
    ) {
        let opts = self.options;
        let s = self.streams.get_mut(sym).unwrap();
        let n = s.members.len();
        let eligible =
            !held && !f.raw.pre_ack && s.day_votes.is_empty() && s.members.iter().all(|m| m.warm);
        let new_key = s.head.is_none_or(|(h, ..)| key.advances(h));
        // Reconnect snapshots can restore health without moving the watermark.
        // Neither a regression nor a different book at the same key is proof.
        let recovered = !s.members[i].warm
            && (new_key || s.head.is_some_and(|(h, _, _, b)| key == h && book == b));
        let mut publish = new_key;
        if new_key {
            if let Some((h, ..)) = s.head {
                if key.amount.is_some() && (key.volume > h.volume) != (key.amount > h.amount) {
                    s.stats.mark(now, n, i, "single_counter_advance");
                }
            }
            s.last_issue = "";
            if s.pending.len() >= MAX_PENDING || self.expiry.len() >= 65536 {
                s.stats.count(now, n, "stats_overflow");
            } else {
                let until = now + opts.window;
                let czce_zero_ms = f.czce_zero_ms();
                let deadline = until + if czce_zero_ms { SECOND } else { 0 };
                let ambiguous =
                    czce_zero_ms && !s.head.is_some_and(|(h, ..)| key.volume > h.volume);
                s.pending.insert(
                    key,
                    Slice {
                        until,
                        deadline,
                        key,
                        adopted: i,
                        seq: s.seq + 1,
                        first: book,
                        eligible,
                        czce_zero_ms,
                        conflict: false,
                        ambiguous,
                        stamps: vec![None; n],
                        seen: vec![false; n],
                        raw_day: txt(&f.raw.row.TradingDay),
                        raw_action: txt(&f.raw.row.ActionDay),
                    },
                );
                self.expiry.insert((deadline, sym.into(), key));
                s.stats.count(now, n, "opened");
            }
        } else if let Some((head, leader, epoch, previous)) = s.head {
            if head == key {
                publish = (leader, epoch) == (i, f.epoch) && book != previous;
                s.stats.mark(
                    now,
                    n,
                    i,
                    if book == previous {
                        "duplicate"
                    } else {
                        "conflict"
                    },
                );
            } else {
                let issue = if key.ms >= head.ms
                    && (key.volume < head.volume || key.amount < head.amount)
                {
                    "counter_regression"
                } else if key.ms < head.ms && key.volume > head.volume {
                    "time_regression"
                } else {
                    "stale"
                };
                s.last_issue = issue;
                s.stats.mark(now, n, i, issue);
            }
        }
        if publish {
            s.seq += 1;
            s.head = Some((key, i, f.epoch, book));
        }
        if recovered {
            s.members[i] = Member {
                epoch: f.epoch,
                subscribed: true,
                warm: true,
                terminal: false,
                error: None,
            };
            s.refresh_health();
        }
        if publish {
            self.output.publish(
                opts.id,
                sym,
                s.revision,
                Some(f.clone()),
                json!({
                "accepted_ns":now,"epoch":opts.id,"seq":s.seq,"degraded":s.degraded,
                "last_error":s.last_error,
                "profile":if opts.five{"l5"}else{"l1"}}),
            );
        } else if recovered {
            self.output
                .publish(opts.id, sym, s.revision, None, s.health());
        }
        if let Some(bucket) = s.pending.get_mut(&key) {
            if now >= bucket.until {
                s.stats.mark(now, n, i, "late");
            } else if f.raw.pre_ack {
                // Also exclude a pre-ACK frame joining another source's slice.
                bucket.eligible = false;
            }
            bucket.observe(i, now, f.raw.callback_ns, book);
        } else if !new_key {
            s.stats.mark(now, n, i, "late_or_unopened");
        }
    }
}

pub struct Group {
    pub ids: Vec<u64>,
    pub inputs: Vec<Input>,
    engine: Arc<Mutex<Engine>>,
    wake: Sender<()>,
    stopped: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}
impl Group {
    pub fn start(
        id: u64,
        members: Vec<(u64, String)>,
        window: u64,
        tie: u64,
        five: bool,
        output: Arc<Display>,
    ) -> Result<Self, String> {
        let (ids, names): (Vec<_>, Vec<_>) = members.into_iter().unzip();
        let (wake, ready) = bounded(1);
        let mut inputs = vec![];
        let mut queues = vec![];
        for _ in &ids {
            let (tx, rx) = bounded(4096);
            queues.push(rx);
            inputs.push(Input {
                tx,
                wake: wake.clone(),
                dropped: Default::default(),
                high: Default::default(),
            });
        }
        let engine = Arc::new(Mutex::new(Engine {
            names,
            output,
            options: Options {
                id,
                window,
                tie,
                five,
            },
            streams: Default::default(),
            expiry: Default::default(),
            capacity: 1024,
        }));
        let stopped = Arc::new(AtomicBool::new(false));
        let state = engine.clone();
        let quit = stopped.clone();
        let gaps = inputs.iter().map(|p| p.dropped.clone()).collect::<Vec<_>>();
        let worker = thread::Builder::new()
            .name("tq-md-group".into())
            .spawn(move || run(state, queues, gaps, ready, quit))
            .map_err(|e| e.to_string())?;
        Ok(Self {
            ids,
            inputs,
            engine,
            wake,
            stopped,
            worker: Some(worker),
        })
    }
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
        let _ = self.wake.try_send(());
    }
    pub fn subscribe(&self, sym: &str, revision: u64) {
        let mut e = self.engine.lock().unwrap();
        let n = e.names.len();
        e.streams.insert(
            sym.into(),
            Stream {
                revision,
                seq: 0,
                members: (0..n)
                    .map(|_| Member {
                        epoch: 0,
                        subscribed: false,
                        warm: false,
                        terminal: false,
                        error: None,
                    })
                    .collect(),
                head: None,
                pending: Default::default(),
                stats: Default::default(),
                day_votes: Default::default(),
                state: "pending",
                degraded: true,
                last_error: String::new(),
                last_issue: "",
            },
        );
        let cap = (65536 / n / e.streams.len()).clamp(1, 2048);
        if cap < e.capacity {
            e.capacity = cap;
            for stream in e.streams.values_mut() {
                stream.stats.trim(cap);
            }
        }
    }
    pub fn remove(&self, sym: &str) {
        let mut e = self.engine.lock().unwrap();
        if let Some(s) = e.streams.remove(sym) {
            for (k, b) in s.pending {
                e.expiry.remove(&(b.deadline, sym.into(), k));
            }
        }
    }
    pub fn report(
        &self,
        sym: &str,
        window: u64,
        after: Option<u64>,
        limit: usize,
    ) -> Result<Value, String> {
        let e = self.engine.lock().unwrap();
        let stream = e.streams.get(sym).ok_or("inactive group subscription")?;
        let stats = stream.stats.snapshot(limit > 0);
        let pending = stream.pending.len();
        let day = stream.head.map(|(key, ..)| key.day.to_string());
        let revision = stream.revision;
        let opts = e.options;
        let names = e.names.clone();
        drop(e);
        let mut v = if limit > 0 {
            stats.page(&names, after, limit)?
        } else {
            stats.report(&names, window, clock_ns(), pending)
        };
        v["revision"] = json!(revision);
        v["session_day"] = json!(day);
        v["match_window_ms"] = json!(opts.window as f64 / 1_000_000.);
        v["tie_us"] = json!(opts.tie as f64 / 1000.);
        v["profile"] = json!(if opts.five { "l5" } else { "l1" });
        Ok(v)
    }
    pub fn status(&self, epochs: &[Option<u64>]) -> Value {
        let e = self.engine.lock().unwrap();
        let mut statuses = json!({});
        for (sym, s) in &e.streams {
            // A disconnect can already be visible to the transport while the
            // group worker is still processing events from the previous epoch.
            let acknowledged: Vec<_> = s
                .members
                .iter()
                .zip(epochs)
                .zip(&e.names)
                .filter_map(|((m, epoch), name)| {
                    (m.subscribed && Some(m.epoch) == *epoch).then_some(name)
                })
                .collect();
            statuses[sym] = json!({"state":s.state,"seq":s.seq,"degraded":s.degraded,"last_issue":s.last_issue,
                "acknowledged_sources":acknowledged,
                "last_error":s.last_error,"pending":s.pending.len(),"revision":s.revision});
        }
        let mut queues = json!({});
        for (name, p) in e.names.iter().zip(&self.inputs) {
            queues[name] = json!({"depth":p.tx.len(),"high_water":p.high.load(Ordering::Relaxed),
                 "dropped":p.dropped.load(Ordering::Acquire)});
        }
        json!({"symbols":statuses,"queues":queues,"subscriptions":e.streams.len(),"record_capacity":e.capacity})
    }
}
impl Drop for Group {
    fn drop(&mut self) {
        self.stop();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
fn run(
    engine: Arc<Mutex<Engine>>,
    queues: Vec<Receiver<Message>>,
    gaps: Vec<Arc<AtomicU64>>,
    ready: Receiver<()>,
    stop: Arc<AtomicBool>,
) {
    let mut generations = vec![0; queues.len()];
    let mut start = 0;
    while !stop.load(Ordering::Acquire) {
        let mut busy = false;
        for offset in 0..queues.len() {
            let i = (start + offset) % queues.len();
            for _ in 0..32 {
                let current = gaps[i].load(Ordering::Acquire);
                if current != generations[i] {
                    generations[i] = current;
                    let mut e = engine.lock().unwrap();
                    let now = clock_ns();
                    e.expire(now);
                    for sym in e.streams.keys().cloned().collect::<Vec<_>>() {
                        let epoch = e.streams[&sym].members[i].epoch;
                        e.state(
                            &sym,
                            i,
                            epoch,
                            "disconnected",
                            "group input overflow".into(),
                            now,
                        );
                    }
                }
                let Ok(msg) = queues[i].try_recv() else { break };
                busy = true;
                if msg.generation == current {
                    engine.lock().unwrap().event(i, msg, clock_ns());
                }
            }
        }
        start = (start + 1) % queues.len();
        let deadline = {
            let mut e = engine.lock().unwrap();
            e.expire(clock_ns());
            e.expiry.first().map(|t| t.0)
        };
        if !busy && !stop.load(Ordering::Acquire) {
            if let Some(end) = deadline {
                let _ = ready.recv_timeout(Duration::from_nanos(end.saturating_sub(clock_ns())));
            } else {
                let _ = ready.recv();
            }
        }
    }
}
