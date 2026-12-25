//! Shared MdApi transport for account-bound and independent feeds. It neither calls Python nor borrows the TD book.
mod group;
mod hub;
mod stats;
mod time;

use crate::common::{clock_ns, txt, Config, FlowDir};
use chrono::{NaiveDate, NaiveTime};
use crossbeam_channel::{bounded, Receiver, Sender};
use ctp2rs::{ffi::SetString, v1alpha1::*};
pub(crate) use hub::NativeMdHub;
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
pub(crate) use time::Tick;

pub(crate) type Raw = CThostFtdcDepthMarketDataField;

#[derive(Clone, PartialEq, Eq)]
struct Interest {
    symbol: String,
    revision: u64,
}

type Interests = BTreeMap<String, Interest>; // bare instrument -> qualified contract

#[derive(Default)]
struct Change {
    reset: bool,
    tick: Option<Tick>,
}

#[derive(Default)]
struct Shared {
    marks: BTreeMap<u64, Value>,
    desired: Interests,
    removing: Interests,
    prices: BTreeMap<String, Change>,
    display: BTreeMap<String, Value>,
    phase: &'static str,
    login_response: Option<(i32, bool)>,
    error: Option<String>,
    epoch: u64,
    day: String,
    failed: bool,
    notified: bool,
    received: u64,
    coalesced: u64,
    sub_acks: u64,
    unsub_acks: u64,
    partial_last: u64,
    mark_count: u64,
}

struct Bus {
    port: Option<Arc<hub::Port>>,
    inner: Mutex<Shared>,
    trader: Sender<()>,
    ui: Sender<()>,
    changed: Sender<()>,
}

impl Bus {
    fn notify(&self, s: &mut Shared) {
        if !s.notified {
            s.notified = true;
            let _ = self.ui.try_send(());
        }
    }

    fn reset(&self, s: &mut Shared, symbol: &str) {
        if self.port.is_some() {
            return; // Independent feeds have no TD valuation consumer.
        }
        s.prices.insert(
            symbol.to_owned(),
            Change {
                reset: true,
                tick: None,
            },
        );
        let _ = self.trader.try_send(());
    }

    fn status(&self, phase: &'static str, day: Option<String>) {
        let mut s = self.inner.lock().unwrap();
        s.phase = phase;
        s.error = None;
        if let Some(day) = day {
            s.day = day;
            s.epoch += 1;
        }
        self.notify(&mut s);
    }

    fn state(&self, s: &mut Shared, item: &Interest, state: &'static str, error: &str) {
        if let Some(port) = &self.port {
            port.state(&item.symbol, item.revision, s.epoch, state, error);
            return;
        }
        s.display.insert(
            item.symbol.clone(),
            json!({"revision":item.revision,"epoch":s.epoch,
            "state":state,"last_error":error}),
        );
        self.notify(s);
    }

    fn offline(&self, reason: String, terminal: bool) {
        let mut s = self.inner.lock().unwrap();
        s.phase = if terminal { "error" } else { "disconnected" };
        s.error = Some(reason.clone());
        s.failed = terminal;
        let phase = s.phase;
        for item in s.desired.clone().values() {
            self.reset(&mut s, &item.symbol);
            self.state(&mut s, item, phase, &reason);
        }
        for item in std::mem::take(&mut s.removing).values() {
            self.state(&mut s, item, "unsubscribed", "");
        }
        self.notify(&mut s);
    }
}

pub(crate) struct Client {
    bus: Arc<Bus>,
    pub display_ready: Receiver<()>,
}

impl Client {
    pub fn resolve(&self, event: Value) -> Value {
        let Some(seq) = event["pending_mark"].as_u64() else {
            return event;
        };
        let marks = self
            .bus
            .inner
            .lock()
            .unwrap()
            .marks
            .remove(&seq)
            .expect("queued mark");
        json!({"kind":"mark","marks":marks})
    }

    pub fn change(&self, rows: Vec<(String, u64)>, subscribe: bool) -> Result<(), String> {
        let mut s = self.bus.inner.lock().unwrap();
        if subscribe && s.failed {
            return Err(s.error.clone().unwrap_or_else(|| "MD unavailable".into()));
        }
        let mut unique = Interests::new();
        for (symbol, revision) in rows {
            let (exchange, id) = symbol.split_once('.').ok_or("expected exchange.contract")?;
            if exchange.is_empty()
                || id.is_empty()
                || id.len() > 80
                || !symbol.is_ascii()
                || id.contains(['.', ',', '\0'])
                || exchange.contains(['\0', ','])
            {
                return Err("invalid MD contract".into());
            }
            let id = id.to_owned();
            if let Some(other) = unique
                .get(&id)
                .or_else(|| s.desired.get(&id))
                .or_else(|| s.removing.get(&id))
            {
                if other.symbol != symbol {
                    return Err("ambiguous MD instrument ID".into());
                }
            }
            unique.insert(id, Interest { symbol, revision });
        }
        for (id, item) in unique {
            if subscribe {
                s.removing.remove(&id);
                self.bus.state(&mut s, &item, "pending", "");
                s.desired.insert(id, item);
            } else if s.desired.get(&id) == Some(&item) {
                s.desired.remove(&id);
                self.bus.reset(&mut s, &item.symbol);
                if s.phase != "ready" {
                    self.bus.state(&mut s, &item, "unsubscribed", "");
                } else {
                    self.bus.state(&mut s, &item, "unsubscribing", "");
                    s.removing.insert(id, item);
                }
            }
        }
        let _ = self.bus.changed.try_send(());
        Ok(())
    }

    pub fn progress(&self) -> (bool, u64, u64) {
        let s = self.bus.inner.lock().unwrap();
        (s.phase == "ready", s.epoch, s.mark_count)
    }

    pub fn drain(&self) -> Value {
        let mut s = self.bus.inner.lock().unwrap();
        s.notified = false;
        let rows = std::mem::take(&mut s.display);
        let status = json!({"phase":s.phase,"ready":s.phase=="ready","epoch":s.epoch,
          "trading_day":s.day,"last_error":s.error,"subscriptions":s.desired.len(),
          "sub_acks":s.sub_acks,"unsub_acks":s.unsub_acks,"partial_last":s.partial_last,
          "login_response":s.login_response,"received":s.received,"coalesced":s.coalesced});
        drop(s);
        json!({"status":status,"rows":rows})
    }
}

#[derive(Clone)]
pub(crate) struct Settings {
    pub fronts: Vec<String>,
    pub library: PathBuf,
    pub flow_path: Option<PathBuf>,
    pub production: bool,
    pub broker: String,
    pub user: String,
    pub password: String,
    pub product: TThostFtdcProductInfoType,
    pub timeout: Duration,
}
pub(crate) struct Link {
    cfg: Settings,
    bus: Arc<Bus>,
    pub prices_ready: Receiver<()>,
    commands: Receiver<()>,
}

pub(crate) fn link(c: &Config, fronts: Vec<String>, library: PathBuf) -> (Client, Link) {
    let cfg = Settings {
        fronts,
        library,
        flow_path: c.flow_path.clone(),
        production: c.production,
        broker: c.broker.clone(),
        user: c.user.clone(),
        password: c.password.clone(),
        product: c.user_product_info,
        timeout: c.timeout,
    };
    make_link(cfg, None)
}

pub(crate) fn make_link(cfg: Settings, port: Option<Arc<hub::Port>>) -> (Client, Link) {
    let (trader, prices_ready) = bounded(1);
    let (ui, display_ready) = bounded(1);
    let (changed, commands) = bounded(1);
    let bus = Arc::new(Bus {
        port,
        inner: Mutex::new(Shared {
            phase: "starting",
            ..Default::default()
        }),
        trader,
        ui,
        changed,
    });
    (
        Client {
            bus: bus.clone(),
            display_ready,
        },
        Link {
            cfg,
            bus,
            prices_ready,
            commands,
        },
    )
}

pub(crate) struct Worker {
    stop: Sender<()>,
    join: Option<JoinHandle<()>>,
}
impl Worker {
    pub fn stop(&self) {
        let _ = self.stop.try_send(());
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.stop.try_send(());
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}
impl Link {
    // Merge pending price-only deltas within one book generation. A full
    // snapshot is an ordering barrier and always gets its own queue entry.
    pub fn send_mark(&self, out: &Sender<Value>, seq: u64, mut marks: Value) -> Result<(), String> {
        let mut s = self.bus.inner.lock().unwrap();
        s.mark_count += 1;
        if let Some(old) = s.marks.get_mut(&seq) {
            for table in ["positions", "accounts"] {
                if let (Some(prev), Some(next)) =
                    (old[table].as_object_mut(), marks[table].as_object_mut())
                {
                    for (k, v) in std::mem::take(prev) {
                        next.entry(k).or_insert(v);
                    }
                }
            }
            *old = marks;
            Ok(())
        } else {
            s.marks.insert(seq, marks);
            out.send(json!({"pending_mark":seq}))
                .map_err(|_| "event reader closed".into())
        }
    }

    /// Drain a batch while the subscription versions are stable. The
    /// consumer decides how to apply a reset followed by an optional tick.
    pub(crate) fn drain_prices(&self, mut apply: impl FnMut(&str, bool, Option<Tick>)) {
        let mut s = self.bus.inner.lock().unwrap();
        for (symbol, change) in std::mem::take(&mut s.prices) {
            apply(&symbol, change.reset, change.tick);
        }
    }

    pub fn start(&self, day: u32) -> Option<Worker> {
        let (stop, quit) = bounded(1);
        let bus = self.bus.clone();
        let cfg = self.cfg.clone();
        let commands = self.commands.clone();
        let join = thread::Builder::new()
            .name("tq-ctp2-md".into())
            .spawn(move || {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    run(cfg, &bus, commands, quit, day)
                }));
                match result {
                    Ok(Ok(())) => (),
                    Ok(Err(reason)) => bus.offline(reason, true),
                    Err(_) => bus.offline("MD worker panicked".into(), true),
                }
            });
        match join {
            Ok(join) => Some(Worker {
                stop,
                join: Some(join),
            }),
            Err(_) => {
                self.bus.offline("cannot start MD worker".into(), true);
                None
            }
        }
    }
}

fn code(e: Option<&CThostFtdcRspInfoField>) -> i32 {
    e.map_or(0, |e| e.ErrorID)
}

#[derive(Clone, Copy)]
pub(crate) struct Stamped {
    pub row: Raw,
    pub callback_ns: u64,
    pub received_at_ns: u64,
    pub pre_ack: bool,
}

enum Event {
    Connected,
    Disconnected(i32),
    Login(i32, bool, i32, String),
    Ack(bool, String, i32, bool),
    Error(i32),
    Depth(Box<Stamped>),
}
struct Spi {
    events: Sender<Event>,
    overflow: Arc<AtomicBool>,
}
impl Spi {
    fn push(&self, event: Event) {
        if self.events.try_send(event).is_err() {
            self.overflow.store(true, Ordering::Release);
        }
    }
}
impl MdSpi for Spi {
    fn on_front_connected(&mut self) {
        self.push(Event::Connected);
    }
    fn on_front_disconnected(&mut self, n: i32) {
        self.push(Event::Disconnected(n));
    }
    fn on_rsp_user_login(
        &mut self,
        r: Option<&CThostFtdcRspUserLoginField>,
        e: Option<&CThostFtdcRspInfoField>,
        id: i32,
        last: bool,
    ) {
        if last || code(e) != 0 {
            self.push(Event::Login(
                id,
                last,
                code(e),
                r.map(|r| txt(&r.TradingDay)).unwrap_or_default(),
            ));
        }
    }
    fn on_rsp_error(&mut self, e: Option<&CThostFtdcRspInfoField>, _: i32, _: bool) {
        self.push(Event::Error(code(e)));
    }
    fn on_rsp_sub_market_data(
        &mut self,
        r: Option<&CThostFtdcSpecificInstrumentField>,
        e: Option<&CThostFtdcRspInfoField>,
        _: i32,
        last: bool,
    ) {
        self.push(Event::Ack(
            true,
            r.map(|r| txt(&r.InstrumentID)).unwrap_or_default(),
            code(e),
            last,
        ));
    }
    fn on_rsp_unsub_market_data(
        &mut self,
        r: Option<&CThostFtdcSpecificInstrumentField>,
        e: Option<&CThostFtdcRspInfoField>,
        _: i32,
        last: bool,
    ) {
        self.push(Event::Ack(
            false,
            r.map(|r| txt(&r.InstrumentID)).unwrap_or_default(),
            code(e),
            last,
        ));
    }
    fn on_rtn_depth_market_data(&mut self, row: Option<&Raw>) {
        let callback_ns = clock_ns();
        if let Some(r) = row {
            let received_at_ns = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos() as u64;
            self.push(Event::Depth(Box::new(Stamped {
                row: *r,
                callback_ns,
                received_at_ns,
                pre_ack: false,
            })));
        }
    }
}

fn timestamp(action: &str, time: &str, ms: i32) -> Option<i64> {
    if !(0..1000).contains(&ms) || action.len() != 8 || time.len() != 8 {
        return None;
    }
    let date = NaiveDate::parse_from_str(action, "%Y%m%d").ok()?;
    let local = NaiveTime::parse_from_str(time, "%H:%M:%S").ok()?;
    Some(
        date.and_time(local).and_utc().timestamp_micros() - 8 * 3600 * 1_000_000
            + i64::from(ms) * 1000,
    )
}

pub(crate) fn price(v: f64) -> Option<f64> {
    (v.abs() < 1e20).then_some(v)
}
pub(crate) fn volume(v: i32) -> i32 {
    if v < 0 || v == i32::MAX {
        0
    } else {
        v
    }
}
pub(crate) fn fields(frame: &Stamped, seq: u64) -> Option<(Value, Tick)> {
    let r = &frame.row;
    let day = txt(&r.TradingDay);
    let action = txt(&r.ActionDay);
    let time = txt(&r.UpdateTime);
    let ms = r.UpdateMillisec;
    let us = timestamp(&action, &time, ms);
    let stamp = if us.is_some() {
        format!(
            "{}-{}-{} {time}.{ms:03}000",
            &action[..4],
            &action[4..6],
            &action[6..]
        )
    } else {
        String::new()
    };
    let mut data = json!({
        "state":"live","last_error":"","seq":seq,"datetime":stamp,"trading_day":day,
        "action_day":action,"update_time":time,"update_millisec":ms,
        "received_at_ns":frame.received_at_ns,
        "last_price":price(r.LastPrice),"volume":volume(r.Volume),"amount":price(r.Turnover),
        "open_interest":price(r.OpenInterest),"pre_open_interest":price(r.PreOpenInterest),
        "average_price_raw":price(r.AveragePrice),"open":price(r.OpenPrice),"highest":price(r.HighestPrice),
        "lowest":price(r.LowestPrice),"close":price(r.ClosePrice),"pre_close":price(r.PreClosePrice),
        "pre_settlement":price(r.PreSettlementPrice),"settlement":price(r.SettlementPrice),
        "upper_limit":price(r.UpperLimitPrice),"lower_limit":price(r.LowerLimitPrice)
    });
    let mut valid = price(r.LastPrice).is_some();
    macro_rules! level {
        ($n:literal,$bid:ident,$bv:ident,$ask:ident,$av:ident) => {{
            let bv = volume(r.$bv);
            let av = volume(r.$av);
            let bid = price(r.$bid).filter(|_| bv > 0);
            let ask = price(r.$ask).filter(|_| av > 0);
            valid |= bid.is_some() || ask.is_some();
            data[concat!("bid_price", $n)] = json!(bid);
            data[concat!("ask_price", $n)] = json!(ask);
            data[concat!("bid_volume", $n)] = json!(if bid.is_some() { bv } else { 0 });
            data[concat!("ask_volume", $n)] = json!(if ask.is_some() { av } else { 0 });
        }};
    }
    level!("1", BidPrice1, BidVolume1, AskPrice1, AskVolume1);
    level!("2", BidPrice2, BidVolume2, AskPrice2, AskVolume2);
    level!("3", BidPrice3, BidVolume3, AskPrice3, AskVolume3);
    level!("4", BidPrice4, BidVolume4, AskPrice4, AskVolume4);
    level!("5", BidPrice5, BidVolume5, AskPrice5, AskVolume5);
    valid.then_some((
        data,
        Tick {
            day: day.parse().unwrap_or(0),
            us: us.unwrap_or(0),
            price: r.LastPrice,
            pre_settlement: r.PreSettlementPrice,
        },
    ))
}

struct Active {
    item: Interest,
    seq: u64,
}
struct Batch {
    subscribe: bool,
    awaiting: Interests,
    early: BTreeMap<String, Vec<Stamped>>,
    deadline: Instant,
}

struct Connection<'a> {
    bus: &'a Bus,
    day: u32,
    active: BTreeMap<String, Active>,
    batch: Option<Batch>,
}

impl Connection<'_> {
    fn depth(&mut self, frame: &Stamped) -> Result<(), String> {
        let row = &frame.row;
        let id = txt(&row.InstrumentID);
        let Some(a) = self.active.get_mut(&id) else {
            if let Some(batch) = self
                .batch
                .as_mut()
                .filter(|b| b.subscribe && b.awaiting.contains_key(&id))
            {
                let frames = batch.early.entry(id).or_default();
                if frames.len() >= 64 {
                    return Err("MD early frame limit exceeded".into());
                }
                frames.push(Stamped {
                    pre_ack: true,
                    ..*frame
                });
            }
            return Ok(());
        };
        let ex = txt(&row.ExchangeID);
        let sym = &a.item.symbol;
        if !ex.is_empty() && sym.split_once('.').unwrap().0 != ex {
            return Ok(());
        }
        if let Some(port) = &self.bus.port {
            let mut s = self.bus.inner.lock().unwrap();
            if s.desired.get(&id) != Some(&a.item) {
                return Ok(());
            }
            s.received += 1;
            let epoch = s.epoch;
            let day = s.day.parse().unwrap_or_default();
            drop(s);
            port.depth(sym, a.item.revision, epoch, day, frame);
            return Ok(());
        }
        let Some((mut data, tick)) = fields(frame, a.seq + 1) else {
            return Ok(());
        };
        let mut s = self.bus.inner.lock().unwrap();
        if s.desired.get(&id) != Some(&a.item) {
            return Ok(());
        }
        a.seq += 1;
        s.received += 1;
        // Only a typed price crosses into TD. The notification is a hint,
        // the locked map retains the best candidate even if the wakeup is full.
        if tick.valid(self.day) {
            let change = s.prices.entry(sym.clone()).or_default();
            if change.tick.is_none_or(|old| tick.us > old.us) {
                change.tick = Some(tick);
                let _ = self.bus.trader.try_send(());
            }
        }
        data["revision"] = json!(a.item.revision);
        data["epoch"] = json!(s.epoch);
        if s.display
            .insert(sym.clone(), data)
            .is_some_and(|old| old["state"] == "live")
        {
            s.coalesced += 1;
        }
        self.bus.notify(&mut s);
        Ok(())
    }

    fn reject(&self, id: &str, item: &Interest, reason: &str) {
        let mut s = self.bus.inner.lock().unwrap();
        if s.desired.get(id) == Some(item) {
            s.desired.remove(id);
            self.bus.state(&mut s, item, "error", reason);
        }
    }

    fn reconcile(&mut self, api: &MdApi, timeout: Duration) -> Result<(), String> {
        if self.batch.is_some() {
            return Ok(());
        }
        let mut s = self.bus.inner.lock().unwrap();
        let done: Vec<_> = s
            .removing
            .keys()
            .filter(|id| !self.active.contains_key(*id))
            .cloned()
            .collect();
        for id in done {
            let item = s.removing.remove(&id).unwrap();
            self.bus.state(&mut s, &item, "unsubscribed", "");
        }
        let mut rows: Interests = self
            .active
            .iter()
            .filter(|(id, a)| s.desired.get(*id) != Some(&a.item))
            .take(100)
            .map(|(id, a)| (id.clone(), a.item.clone()))
            .collect();
        let subscribe = rows.is_empty();
        if subscribe {
            rows = s
                .desired
                .iter()
                .filter(|(id, _)| !self.active.contains_key(*id))
                .take(100)
                .map(|(id, item)| (id.clone(), item.clone()))
                .collect();
        }
        drop(s);
        if rows.is_empty() {
            return Ok(());
        }
        let ids: Vec<_> = rows.keys().collect();
        let rc = if subscribe {
            api.subscribe_market_data(&ids)
        } else {
            api.unsubscribe_market_data(&ids)
        };
        if rc != 0 {
            if !subscribe {
                return Err(format!("MD unsubscribe local return {rc}"));
            }
            for (id, item) in rows {
                self.reject(&id, &item, &format!("MD subscribe local return {rc}"));
            }
            let _ = self.bus.changed.try_send(());
            return Ok(());
        }
        self.batch = Some(Batch {
            subscribe,
            awaiting: rows,
            early: BTreeMap::new(),
            deadline: Instant::now() + timeout.min(Duration::from_secs(5)),
        });
        Ok(())
    }

    // A single MdApi call can produce multiple bIsLast markers, even on a
    // duplicate ID. Only the outstanding IDs of this direction close the batch.
    fn ack(&mut self, subscribe: bool, id: String, err: i32, last: bool) -> Result<bool, String> {
        let Some(batch) = self.batch.as_mut().filter(|b| b.subscribe == subscribe) else {
            return Ok(false);
        };
        let item = batch.awaiting.remove(&id);
        let complete = batch.awaiting.is_empty();
        if last && !complete {
            self.bus.inner.lock().unwrap().partial_last += 1;
        }
        let Some(item) = item else {
            if err != 0 {
                return Err(format!("MD response ErrorID={err}"));
            }
            return Ok(false);
        };
        let early = batch.early.remove(&id);
        if complete {
            self.batch = None;
        }
        if subscribe && err == 0 {
            let mut s = self.bus.inner.lock().unwrap();
            s.sub_acks += 1;
            if s.desired.get(&id) == Some(&item) {
                self.bus.state(&mut s, &item, "subscribed", "");
            }
            drop(s);
            self.active.insert(id, Active { item, seq: 0 });
            for row in early.iter().flatten() {
                self.depth(row)?;
            }
        } else if subscribe {
            self.reject(&id, &item, &format!("MD subscribe ErrorID={err}"));
        } else if err == 0 {
            self.active.remove(&id);
            self.bus.inner.lock().unwrap().unsub_acks += 1;
        } else {
            return Err(format!("MD unsubscribe ErrorID={err}"));
        }
        Ok(complete)
    }
}

fn run(
    cfg: Settings,
    bus: &Bus,
    commands: Receiver<()>,
    quit: Receiver<()>,
    day: u32,
) -> Result<(), String> {
    if !cfg.library.is_file() {
        return Err("MD library not found".into());
    }
    let mut retries = 0;
    loop {
        let before = bus.inner.lock().unwrap().received;
        let result = {
            let flow = FlowDir::market(cfg.flow_path.as_deref())?;
            connect(&cfg, bus, &commands, &quit, day, &flow)
        };
        if bus.inner.lock().unwrap().received != before {
            retries = 0;
        }
        let Err(reason) = result else { return Ok(()) };
        if reason.starts_with("MD login") || retries >= 3 {
            return Err(reason);
        }
        bus.offline(reason, false);
        if quit.recv_timeout(Duration::from_secs(1 << retries)).is_ok() {
            return Ok(());
        }
        retries += 1;
    }
}

// A fresh API and callback queue form the boundary between connection epochs.
// Drop the API (including Release) before the SPI and the flow directory.
fn connect(
    cfg: &Settings,
    bus: &Bus,
    commands: &Receiver<()>,
    quit: &Receiver<()>,
    day: u32,
    flow: &FlowDir,
) -> Result<(), String> {
    bus.status("connecting", None);
    clock_ns();
    let (events, rx) = bounded(8192);
    let overflow = Arc::new(AtomicBool::new(false));
    let mut spi = Box::new(Spi {
        events,
        overflow: overflow.clone(),
    });
    let api = MdApi::create_api(&cfg.library, &flow.path, false, false, cfg.production);
    if api.api_ptr.is_null() {
        return Err("MD creation returned null".into());
    }
    api.register_spi(&mut *spi as *mut dyn MdSpi);
    for front in &cfg.fronts {
        api.register_front(front);
    }
    api.init();
    let mut conn = Connection {
        bus,
        day,
        active: BTreeMap::new(),
        batch: None,
    };
    let login_deadline = Instant::now() + cfg.timeout;
    let mut ready = false;
    let mut logging_in = false;
    let mut reconcile = false;
    loop {
        if quit.try_recv().is_ok() {
            return Ok(());
        }
        if overflow.load(Ordering::Acquire) {
            if let Some(port) = &bus.port {
                port.overflow();
            }
            return Err("MD callback queue overflow".into());
        }
        if ready && reconcile {
            conn.reconcile(&api, cfg.timeout)?;
            reconcile = false;
        }
        let deadline = if ready {
            conn.batch.as_ref().map(|b| b.deadline)
        } else {
            Some(login_deadline)
        };
        let timer = if let Some(end) = deadline {
            if Instant::now() >= end {
                return Err("MD response timed out".into());
            }
            crossbeam_channel::at(end)
        } else {
            crossbeam_channel::never()
        };
        let event = crossbeam_channel::select! {
            recv(quit)->_=>return Ok(()),
            recv(commands)->_=>{reconcile=true;continue;},
            recv(timer)->_=>return Err("MD response timed out".into()),
            recv(rx)->msg=>msg.map_err(|_|"MD callback channel closed")?,
        };
        match event {
            Event::Connected if !logging_in && !ready => {
                bus.status("login", None);
                let mut q = CThostFtdcReqUserLoginField::default();
                q.BrokerID.set_str(&cfg.broker);
                q.UserID.set_str(&cfg.user);
                q.Password.set_str(&cfg.password);
                q.UserProductInfo = cfg.product;
                let rc = api.req_user_login(&mut q, 1);
                if rc != 0 {
                    return Err(format!("MD login local return {rc}"));
                }
                logging_in = true;
            }
            // Only one login per SPI lifetime. MD fronts need not echo our request ID.
            Event::Login(id @ (0 | 1), last, err, day) if logging_in => {
                bus.inner.lock().unwrap().login_response = Some((id, last));
                if err != 0 {
                    return Err(format!("MD login ErrorID={err}"));
                }
                ready = true;
                logging_in = false;
                bus.status("ready", Some(day));
                reconcile = true;
            }
            Event::Disconnected(code) => return Err(format!("MD disconnected ({code})")),
            Event::Error(code) if code != 0 => return Err(format!("MD response ErrorID={code}")),
            Event::Ack(sub, id, err, last) if ready => {
                reconcile = conn.ack(sub, id, err, last)?;
            }
            Event::Depth(row) if ready => conn.depth(&row)?,
            _ => (),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamps_are_shanghai_microseconds() {
        assert_eq!(
            timestamp("20261211", "10:00:02", 100),
            Some(1_796_954_402_100_000)
        );
        for (day, time, ms) in [
            ("", "10:00:00", 0),
            ("20260230", "10:00:00", 0),
            ("20261211", "24:00:00", 0),
            ("20261211", "10:00:00", 1000),
            ("20261211", "10:00:00", -1),
        ] {
            assert_eq!(timestamp(day, time, ms), None);
        }
    }

    fn offline_link() -> (Client, Link) {
        let config = Config {
            fronts: vec![],
            broker: "9999".into(),
            user: "offline".into(),
            password: String::new(),
            app: String::new(),
            code: String::new(),
            user_product_info: Default::default(),
            library: PathBuf::new(),
            flow_path: None,
            production: true,
            timeout: Duration::from_secs(2),
        };
        link(&config, vec![], PathBuf::new())
    }

    #[test]
    fn partial_last_does_not_ack_missing_ids_or_extend_the_deadline() {
        let (reader, link) = offline_link();
        reader
            .change(vec![("DCE.a2705".into(), 1), ("DCE.m2705".into(), 2)], true)
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(1);
        let mut conn = Connection {
            bus: &link.bus,
            day: 20261218,
            active: BTreeMap::new(),
            batch: Some(Batch {
                subscribe: true,
                awaiting: link.bus.inner.lock().unwrap().desired.clone(),
                early: BTreeMap::new(),
                deadline,
            }),
        };
        for (sub, id) in [
            (true, "a2705"),
            (true, "a2705"),
            (false, "m2705"),
            (true, ""),
            (true, "foreign"),
        ] {
            assert!(!conn.ack(sub, id.into(), 0, true).unwrap());
            let batch = conn.batch.as_ref().unwrap();
            assert_eq!(batch.deadline, deadline);
            assert_eq!(batch.awaiting.len(), 1);
            assert!(batch.awaiting.contains_key("m2705"));
        }
        // An explicit rejection resolves just that ID, even without bIsLast.
        assert!(conn.ack(true, "m2705".into(), 42, false).unwrap());
        assert!(conn.batch.is_none());
        assert!(!conn.ack(true, "".into(), 0, true).unwrap());
        let result = reader.drain();
        assert_eq!(result["status"]["sub_acks"], 1);
        assert_eq!(result["rows"]["DCE.a2705"]["state"], "subscribed");
        assert_eq!(result["rows"]["DCE.m2705"]["state"], "error");
    }

    #[test]
    fn coalesced_marks_respect_snapshot_boundaries() {
        let (reader, trader) = offline_link();
        let (tx, rx) = crossbeam_channel::unbounded();
        trader
            .send_mark(
                &tx,
                1,
                json!({"positions":{"A":{"last_price":100},"B":{"last_price":101}},
            "accounts":{"CNY":{"balance":20}},"missing":["A"]}),
            )
            .unwrap();
        trader
            .send_mark(
                &tx,
                1,
                json!({"positions":{"A":{"last_price":103}},
            "accounts":{"CNY":{"balance":30}},"missing":[]}),
            )
            .unwrap();
        tx.send(json!({"kind":"snapshot","generation":2})).unwrap();
        trader
            .send_mark(
                &tx,
                2,
                json!({"positions":{"B":{"last_price":104}},
            "accounts":{"CNY":{"balance":40}},"missing":[]}),
            )
            .unwrap();
        assert_eq!(rx.len(), 3);
        let first = reader.resolve(rx.recv().unwrap());
        assert_eq!(first["marks"]["positions"]["A"]["last_price"], 103);
        assert_eq!(first["marks"]["positions"]["B"]["last_price"], 101);
        assert_eq!(first["marks"]["accounts"]["CNY"]["balance"], 30);
        assert_eq!(first["marks"]["missing"], json!([]));
        assert_eq!(reader.resolve(rx.recv().unwrap())["generation"], 2);
        let last = reader.resolve(rx.recv().unwrap());
        assert_eq!(last["marks"]["positions"]["B"]["last_price"], 104);
        assert!(last["marks"]["positions"].get("A").is_none());
    }
}
