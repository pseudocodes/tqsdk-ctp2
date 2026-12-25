//! Independent market data. One hub per TqApi. The hub owns the workers;
//! callbacks only hold their port and the shared display, never the registry.
use super::{
    group::{Event, Group, Input},
    make_link,
    time::{Frame, Spec},
    Client, Settings, Stamped, Worker,
};
use crate::common::{clock_ns, product_info, FrontAddresses};
use crossbeam_channel::{bounded, Receiver, Sender};
use pyo3::{
    exceptions::{PyRuntimeError, PyValueError},
    prelude::*,
};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

struct Update {
    revision: u64,
    frame: Option<Arc<Frame>>,
    delta: Value,
}
type Rows = BTreeMap<(u64, String), Update>;
pub struct Display {
    rows: Mutex<Rows>,
    wake: Sender<()>,
    coalesced: AtomicU64,
}
impl Display {
    pub fn publish(
        &self,
        id: u64,
        sym: &str,
        revision: u64,
        frame: Option<Arc<Frame>>,
        mut delta: Value,
    ) {
        let mut rows = self.rows.lock().unwrap();
        let notify = rows.is_empty();
        let key = (id, sym.to_string());
        if let Some(prev) = rows.get_mut(&key) {
            if prev.revision > revision {
                return;
            }
            // A peer's login or disconnect can change group health in the
            // same peek as the winner. Keep the complete winning snapshot.
            if prev.revision == revision
                && frame.is_none()
                && (delta.get("state").is_none()
                    || delta["state"] == "live"
                    || (delta["state"] == "disconnected" && delta.get("degraded").is_some()))
            {
                prev.delta
                    .as_object_mut()
                    .unwrap()
                    .append(delta.as_object_mut().unwrap());
                return;
            }
            if frame.is_some() && prev.frame.is_some() {
                self.coalesced.fetch_add(1, Ordering::Relaxed);
            }
        }
        rows.insert(
            key,
            Update {
                revision,
                frame,
                delta,
            },
        );
        if notify {
            let _ = self.wake.try_send(());
        }
    }
    fn drain(&self) -> Value {
        let rows = std::mem::take(&mut *self.rows.lock().unwrap());
        let mut data = json!({});
        for ((id, sym), mut change) in rows {
            let mut row = change
                .frame
                .map(|f| f.display())
                .unwrap_or_else(|| json!({}));
            row.as_object_mut()
                .unwrap()
                .append(change.delta.as_object_mut().unwrap());
            row["revision"] = json!(change.revision);
            data[id.to_string()][&sym] = row;
        }
        data
    }
}

struct Route {
    wire: u64,
    ack_epoch: Option<u64>,
    spec: Arc<Spec>,
    raw: Option<(u64, u64, u64)>, // revision, callback barrier, public sequence
    group: Option<(u64, u64, Input, Arc<Spec>)>,
    seq: u64,
    error: Option<String>,
}

#[derive(Default)]
struct Capture {
    serial: u64,
    frames: VecDeque<(String, u64, Arc<Frame>)>,
}

pub struct Port {
    id: u64,
    name: String,
    output: Arc<Display>,
    routes: Mutex<BTreeMap<String, Route>>,
    overflow: AtomicU64,
    capture_capacity: usize,
    capture: Mutex<Capture>,
}
impl Port {
    pub fn overflow(&self) {
        self.overflow.fetch_add(1, Ordering::Relaxed);
    }
    fn raw_state(&self, sym: &str, rev: u64, epoch: u64, state: &str, message: &str) {
        self.output.publish(
            self.id,
            sym,
            rev,
            None,
            json!({"state":state,"epoch":epoch,"last_error":message}),
        );
    }
    pub fn state(&self, sym: &str, wire: u64, epoch: u64, state: &'static str, message: &str) {
        let mut routes = self.routes.lock().unwrap();
        let Some(r) = routes.get_mut(sym).filter(|r| r.wire == wire) else {
            return;
        };
        r.ack_epoch = (state == "subscribed").then_some(epoch);
        if state == "error" {
            r.error = Some(message.to_string());
        }
        if let Some((rev, _, _)) = r.raw {
            self.raw_state(sym, rev, epoch, state, message);
        }
        if let Some((rev, _, input, _)) = &r.group {
            input.send(sym, *rev, Event::State(epoch, state, message.to_string()));
        }
    }
    pub fn depth(&self, sym: &str, wire: u64, epoch: u64, day: u32, raw: &Stamped) {
        if !Frame::valid(&raw.row) {
            return;
        }
        let mut routes = self.routes.lock().unwrap();
        let Some(r) = routes
            .get_mut(sym)
            .filter(|r| r.wire == wire && r.error.is_none())
        else {
            return;
        };
        r.seq += 1;
        let frame = |spec: &Arc<Spec>| {
            Arc::new(Frame::new(raw, &self.name, r.seq, epoch, day, spec.clone()))
        };
        let mut observed = None;
        if let Some((rev, start, input, spec)) = &r.group {
            if raw.callback_ns >= *start {
                let f = frame(spec);
                input.send(sym, *rev, Event::Data(f.clone()));
                observed = Some(f);
            }
        }
        if let Some((rev, start, seq)) = &mut r.raw {
            if raw.callback_ns >= *start {
                *seq += 1;
                let f = frame(&r.spec);
                self.output.publish(
                    self.id,
                    sym,
                    *rev,
                    Some(f.clone()),
                    json!({"epoch":epoch,"seq":*seq,"accepted_ns":clock_ns()}),
                );
                observed = Some(f);
            }
        }
        if self.capture_capacity > 0 {
            if let Some(f) = observed {
                let mut capture = self.capture.lock().unwrap();
                if capture.frames.len() >= self.capture_capacity {
                    capture.frames.pop_front();
                }
                capture.serial += 1;
                capture.frames.push_back((sym.into(), wire, f));
            }
        }
    }
}

struct Source {
    client: Client,
    worker: Worker,
    port: Arc<Port>,
}
type Request = (String, u64, Arc<Spec>);
impl Source {
    fn change(&self, input: Option<&Input>, rows: &[Request], subscribe: bool) {
        let mut wire = vec![];
        let mut errors = vec![];
        {
            let mut routes = self.port.routes.lock().unwrap();
            let barrier = clock_ns();
            for (sym, rev, spec) in rows {
                if subscribe {
                    let r = routes.entry(sym.clone()).or_insert_with(|| {
                        wire.push((sym.clone(), *rev));
                        Route {
                            wire: *rev,
                            ack_epoch: None,
                            spec: spec.clone(),
                            raw: None,
                            group: None,
                            seq: 0,
                            error: None,
                        }
                    });
                    // Joining an existing wire needs its current ACK, never a
                    // cached quote. Notify only the new view under the route lock
                    // so a fresh frame cannot be overwritten by the replayed ACK.
                    if let Some(tx) = input {
                        r.group = Some((*rev, barrier, tx.clone(), spec.clone()));
                        if let Some(epoch) = r.ack_epoch {
                            tx.send(sym, *rev, Event::State(epoch, "subscribed", String::new()));
                        }
                    } else {
                        r.spec = spec.clone();
                        r.raw = Some((*rev, barrier, 0));
                        if let Some(epoch) = r.ack_epoch {
                            self.port.raw_state(sym, *rev, epoch, "subscribed", "");
                        }
                    }
                    if let Some(reason) = &r.error {
                        errors.push((sym.clone(), r.wire, reason.clone()));
                    }
                } else if let Some(r) = routes.get_mut(sym) {
                    if input.is_some() {
                        if r.group.as_ref().is_some_and(|p| p.0 == *rev) {
                            r.group = None;
                        }
                    } else if r.raw.is_some_and(|p| p.0 == *rev) {
                        r.raw = None;
                    }
                    if r.group.is_none() && r.raw.is_none() {
                        wire.push((sym.clone(), r.wire));
                        routes.remove(sym);
                    }
                }
            }
        }
        // Never acquire the transport mutex while holding the routing mutex.
        if !wire.is_empty() {
            if let Err(reason) = self.client.change(wire.clone(), subscribe) {
                errors.extend(wire.into_iter().map(|(s, w)| (s, w, reason.clone())));
            }
        }
        for (sym, w, err) in errors {
            self.port
                .state(&sym, w, self.client.progress().1, "error", &err);
        }
    }
}
#[derive(Default)]
struct Registry {
    sources: BTreeMap<u64, Source>,
    groups: BTreeMap<u64, Group>,
}
impl Registry {
    fn stop(&self) {
        for s in self.sources.values() {
            s.worker.stop();
        }
        for g in self.groups.values() {
            g.stop();
        }
    }
}

#[pyclass]
pub(crate) struct NativeMdHub {
    registry: Mutex<Registry>,
    display: Arc<Display>,
    ready: Receiver<()>,
    stopped: AtomicBool,
}
fn invalid(s: impl Into<String>) -> PyErr {
    PyValueError::new_err(s.into())
}
fn failed(s: impl Into<String>) -> PyErr {
    PyRuntimeError::new_err(s.into())
}
#[pymethods]
impl NativeMdHub {
    #[new]
    fn new() -> Self {
        let (wake, ready) = bounded(1);
        Self {
            registry: Mutex::default(),
            display: Arc::new(Display {
                rows: Mutex::default(),
                wake,
                coalesced: AtomicU64::new(0),
            }),
            ready,
            stopped: AtomicBool::new(false),
        }
    }
    #[allow(clippy::too_many_arguments)]
    #[pyo3(signature=(id,name,fronts,broker,user,password,library,production,timeout,product,flow_path=None,capture_capacity=0))]
    fn register_source(
        &self,
        id: u64,
        name: String,
        fronts: Vec<String>,
        broker: String,
        user: String,
        password: String,
        library: PathBuf,
        production: bool,
        timeout: f64,
        product: &str,
        flow_path: Option<PathBuf>,
        capture_capacity: usize,
    ) -> PyResult<()> {
        let mut reg = self.registry.lock().unwrap();
        if self.stopped.load(Ordering::Acquire) || reg.sources.contains_key(&id) {
            return Err(failed("inactive hub or duplicate MD source"));
        }
        for (field, cap, required) in [
            (&user, 12, true),
            (&broker, 10, true),
            (&password, 40, false),
        ] {
            if (required && field.is_empty())
                || !field.is_ascii()
                || field.contains('\0')
                || field.len() > cap
            {
                return Err(invalid(
                    "invalid CTP MD credential field length or encoding",
                ));
            }
        }
        if !(1.0..=55.0).contains(&timeout) {
            return Err(invalid("invalid MD timeout"));
        }
        let cfg = Settings {
            fronts: FrontAddresses::Multiple(fronts).normalized()?,
            library,
            production,
            flow_path,
            broker,
            user,
            password,
            product: product_info(product).map_err(invalid)?,
            timeout: Duration::from_secs_f64(timeout),
        };
        let port = Arc::new(Port {
            id,
            name,
            output: self.display.clone(),
            routes: Mutex::default(),
            overflow: AtomicU64::new(0),
            capture_capacity,
            capture: Mutex::default(),
        });
        let (client, link) = make_link(cfg, Some(port.clone()));
        let worker = link
            .start(0)
            .ok_or_else(|| failed("cannot start independent MD worker"))?;
        reg.sources.insert(
            id,
            Source {
                client,
                worker,
                port,
            },
        );
        Ok(())
    }
    fn frames(&self, py: Python<'_>, id: u64, after: u64, limit: usize) -> PyResult<String> {
        py.detach(|| {
            let port=self.registry.lock().unwrap().sources.get(&id)
                .ok_or_else(||invalid("inactive MD source"))?.port.clone();
            let capture=port.capture.lock().unwrap();
            let latest=capture.serial;
            if after>latest{return Err(invalid("invalid frame cursor"))}
            let oldest=latest-capture.frames.len() as u64;
            let lost=oldest.saturating_sub(after);
            let frames=capture.frames.iter().skip(after.saturating_sub(oldest) as usize)
                .take(limit).cloned().collect::<Vec<_>>();
            drop(capture);
            let rows=frames.into_iter().map(|(sym,wire,f)|{
                let mut data=f.display();
                data["symbol"]=json!(sym);
                data["wire_revision"]=json!(wire);
                data["login_day"]=json!(f.login_day);
                data
            }).collect::<Vec<_>>();
            Ok(json!({"rows":rows,"latest":latest,"next":after+lost+rows.len() as u64,"lost":lost}).to_string())
        })
    }
    fn register_group(
        &self,
        id: u64,
        sources: Vec<u64>,
        window_ns: u64,
        tie_ns: u64,
        five: bool,
    ) -> PyResult<()> {
        let mut reg = self.registry.lock().unwrap();
        if !(1..=60_000_000_000).contains(&window_ns)
            || sources.len() < 2
            || sources.iter().collect::<BTreeSet<_>>().len() != sources.len()
            || reg.groups.contains_key(&id)
            || reg
                .groups
                .values()
                .any(|g| g.ids.iter().any(|i| sources.contains(i)))
        {
            return Err(invalid("invalid or overlapping MD group"));
        }
        let members = sources
            .iter()
            .map(|i| {
                reg.sources
                    .get(i)
                    .map(|s| (*i, s.port.name.clone()))
                    .ok_or_else(|| invalid("missing MD source"))
            })
            .collect::<PyResult<Vec<_>>>()?;
        let group = Group::start(id, members, window_ns, tie_ns, five, self.display.clone())
            .map_err(failed)?;
        reg.groups.insert(id, group);
        Ok(())
    }
    fn change(&self, id: u64, request: &str, subscribe: bool) -> PyResult<()> {
        let data: Value =
            serde_json::from_str(request).map_err(|_| invalid("invalid subscription request"))?;
        let mut ids = BTreeMap::new();
        let reg = self.registry.lock().unwrap();
        let group = reg.groups.get(&id);
        let sources = match group {
            Some(g) => g.ids.as_slice(),
            None => std::slice::from_ref(&id),
        };
        let mut requests = Vec::new();
        for source in sources {
            let handle = reg
                .sources
                .get(source)
                .ok_or_else(|| invalid("inactive MD source"))?;
            let routes = handle.port.routes.lock().unwrap();
            let mut rows = vec![];
            for (sym, v) in data
                .as_object()
                .ok_or_else(|| invalid("expected a symbol map"))?
            {
                let rev = v["revision"]
                    .as_u64()
                    .ok_or_else(|| invalid("invalid MD revision"))?;
                let (_, bare) = sym
                    .split_once('.')
                    .ok_or_else(|| invalid("invalid symbol"))?;
                if bare.is_empty()
                    || bare.len() > 80
                    || !sym.is_ascii()
                    || bare.contains(['.', ',', '\0'])
                    || ids.insert(bare, sym).is_some_and(|prev| prev != sym)
                    || routes
                        .keys()
                        .any(|key| key != sym && key.split_once('.').unwrap().1 == bare)
                {
                    return Err(invalid("invalid or ambiguous MD instrument ID"));
                }
                let spec = if subscribe {
                    Arc::new(Spec::parse(sym, &v["specs"][source.to_string()]).map_err(invalid)?)
                } else if let Some(r) = routes.get(sym) {
                    r.spec.clone()
                } else {
                    continue;
                };
                rows.push((sym.clone(), rev, spec));
            }
            requests.push((handle, rows));
        }
        if let Some(g) = group {
            for (sym, rev, _) in &requests[0].1 {
                if subscribe {
                    g.subscribe(sym, *rev)
                } else {
                    g.remove(sym)
                }
            }
        }
        for (i, (handle, rows)) in requests.iter().enumerate() {
            handle.change(group.map(|g| &g.inputs[i]), rows, subscribe);
        }
        if !subscribe {
            for (sym, rev, _) in &requests[0].1 {
                self.display.publish(
                    id,
                    sym,
                    *rev,
                    None,
                    json!({"state":"unsubscribed","last_error":""}),
                );
            }
        }
        Ok(())
    }
    fn status(&self, id: u64) -> PyResult<String> {
        let reg = self.registry.lock().unwrap();
        let mut v = if let Some(s) = reg.sources.get(&id) {
            let mut status = s.client.drain()["status"].take();
            status["overflow"] = json!(s.port.overflow.load(Ordering::Relaxed));
            status
        } else if let Some(g) = reg.groups.get(&id) {
            let epochs: Vec<_> = g
                .ids
                .iter()
                .map(|id| {
                    let (ready, epoch, _) = reg.sources[id].client.progress();
                    ready.then_some(epoch)
                })
                .collect();
            let healthy = epochs.iter().flatten().count();
            let mut v = g.status(&epochs);
            v["ready"] = json!(healthy > 0);
            v["degraded"] = json!(healthy < g.ids.len());
            v["phase"] = json!(if healthy > 0 { "ready" } else { "unavailable" });
            v
        } else {
            return Err(invalid("inactive MD view"));
        };
        v["display_coalesced"] = json!(self.display.coalesced.load(Ordering::Relaxed));
        Ok(v.to_string())
    }
    #[pyo3(signature=(id,symbol,window,limit,after=None))]
    fn report(
        &self,
        py: Python<'_>,
        id: u64,
        symbol: &str,
        window: u64,
        limit: usize,
        after: Option<u64>,
    ) -> PyResult<String> {
        py.detach(|| {
            let reg = self.registry.lock().unwrap();
            let g = reg
                .groups
                .get(&id)
                .ok_or_else(|| invalid("inactive MD group"))?;
            let result = g.report(symbol, window, after, limit).map_err(invalid)?;
            drop(reg);
            Ok(result.to_string())
        })
    }
    fn recv_ready(&self, py: Python<'_>) -> bool {
        py.detach(|| {
            if self.stopped.load(Ordering::Acquire) {
                return false;
            }
            self.ready.recv().is_ok() && !self.stopped.load(Ordering::Acquire)
        })
    }
    fn drain(&self, py: Python<'_>) -> String {
        py.detach(|| self.display.drain().to_string())
    }
    fn unregister(&self, py: Python<'_>, id: u64) -> PyResult<()> {
        py.detach(|| {
            let mut reg = self.registry.lock().unwrap();
            if reg.groups.values().any(|g| g.ids.contains(&id)) {
                return Err(invalid("source is in use"));
            }
            let group = reg.groups.remove(&id);
            let source = reg.sources.remove(&id);
            drop(reg);
            drop((group, source));
            Ok(())
        })
    }
    fn request_stop(&self) {
        self.stopped.store(true, Ordering::Release);
        let _ = self.display.wake.try_send(());
        self.registry.lock().unwrap().stop();
    }
    fn close(&self, py: Python<'_>) {
        self.request_stop();
        py.detach(|| {
            let reg = std::mem::take(&mut *self.registry.lock().unwrap());
            drop(reg);
        });
    }
}
