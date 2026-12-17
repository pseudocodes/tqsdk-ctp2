//! Python extension entry point and the account-bound native session.
mod common;
mod market;
mod trader;

pub use common::Config;
use common::{product_info, FrontAddresses};
use crossbeam_channel::{Receiver, Sender};
use pyo3::exceptions::{PyRuntimeError, PyValueError};
use pyo3::prelude::*;
use serde_json::{json, Value};
use std::{
    path::PathBuf,
    sync::Mutex,
    thread::{self, JoinHandle},
    time::Duration,
};

#[pyfunction]
fn normalize_fronts(front: FrontAddresses) -> PyResult<Vec<String>> {
    front.normalized()
}

#[pyclass]
struct NativeSession {
    events: Receiver<Value>,
    market: Option<market::Client>,
    stop: Sender<()>,
    commands: Sender<Value>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

#[pymethods]
impl NativeSession {
    #[new]
    #[pyo3(signature = (front, broker, user, password, app, code, library, production, timeout, *, user_product_info="", md_front=None, md_library=None, flow_path=None))]
    #[allow(clippy::too_many_arguments)]
    fn new(
        front: FrontAddresses,
        broker: String,
        user: String,
        password: String,
        app: String,
        code: String,
        library: String,
        production: bool,
        timeout: f64,
        user_product_info: &str,
        md_front: Option<FrontAddresses>,
        md_library: Option<String>,
        flow_path: Option<PathBuf>,
    ) -> PyResult<Self> {
        for (value, cap) in [
            (&user, 12),
            (&broker, 10),
            (&password, 40),
            (&app, 32),
            (&code, 16),
        ] {
            if value.is_empty() || !value.is_ascii() || value.contains('\0') || value.len() > cap {
                return Err(PyValueError::new_err(
                    "invalid CTP credential field length or encoding",
                ));
            }
        }
        let fronts = front.normalized()?;
        if !(1.0..=55.0).contains(&timeout) {
            return Err(PyValueError::new_err("invalid CTP initialization timeout"));
        }
        if let Some(path) = &flow_path {
            if !path
                .to_str()
                .is_some_and(|s| !s.is_empty() && !s.contains('\0'))
            {
                return Err(PyValueError::new_err("invalid CTP flow_path"));
            }
        }
        let cfg = Config {
            fronts,
            broker,
            user,
            password,
            app,
            code,
            user_product_info: product_info(user_product_info).map_err(PyValueError::new_err)?,
            library: PathBuf::from(library),
            flow_path,
            production,
            timeout: Duration::from_secs_f64(timeout),
        };
        let (market, link) = match (md_front, md_library) {
            (None, None) => (None, None),
            (Some(front), Some(path)) => {
                let (client, link) = market::link(&cfg, front.normalized()?, PathBuf::from(path));
                (Some(client), Some(link))
            }
            _ => {
                return Err(PyValueError::new_err(
                    "md_front and md_library must be supplied together",
                ))
            }
        };
        let (tx, events) = crossbeam_channel::unbounded();
        let (commands, command_rx) = crossbeam_channel::bounded(1024);
        let (stop, quit) = crossbeam_channel::bounded(1);
        let worker = thread::Builder::new()
            .name("tq-ctp2".into())
            .spawn(move || {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    trader::run(cfg, &quit, &tx, &command_rx, link)
                }));
                match result {
                    Ok(Ok(())) => (),
                    Ok(Err(reason)) => {
                        let _ = tx.send(json!({"kind":"error","reason":reason}));
                    }
                    Err(_) => {
                        let _ = tx.send(json!({"kind":"error","reason":"native worker panicked"}));
                    }
                }
            })
            .map_err(|_| PyRuntimeError::new_err("cannot start CTP worker"))?;
        Ok(NativeSession {
            events,
            market,
            commands,
            stop,
            worker: Mutex::new(Some(worker)),
        })
    }
    fn submit(&self, command: &str) -> PyResult<()> {
        let v: Value = serde_json::from_str(command)
            .map_err(|_| PyValueError::new_err("invalid command JSON"))?;
        if !matches!(v["aid"].as_str(), Some("insert_order" | "cancel_order"))
            || v["order_id"].as_str().unwrap_or("").is_empty()
        {
            return Err(PyValueError::new_err("invalid native order command"));
        }
        self.commands.try_send(v).map_err(|_| {
            PyRuntimeError::new_err("native command queue unavailable; command not sent")
        })
    }
    fn feed_market(&self, quotes: &str) -> PyResult<()> {
        let delta: Value = serde_json::from_str(quotes)
            .map_err(|_| PyValueError::new_err("invalid market frame"))?;
        if !delta.is_object() {
            return Err(PyValueError::new_err("expected a quote map"));
        }
        self.commands
            .try_send(json!({"aid":"market","quotes":delta}))
            .map_err(|_| PyRuntimeError::new_err("native market queue unavailable"))
    }
    fn query_margin_rates(&self, token: u64, exchange: &str, instrument: &str) -> PyResult<()> {
        if !trader::valid_contract(exchange, instrument) {
            return Err(PyValueError::new_err(
                "expected an exchange-qualified futures contract",
            ));
        }
        self.commands.try_send(json!({"aid":"qry_margin_rate","token":token,"exchange":exchange,"instrument":instrument}))
            .map_err(|_|PyRuntimeError::new_err("native query queue unavailable"))
    }
    fn query_rows(
        &self,
        token: u64,
        kind: &str,
        exchange: &str,
        instrument: &str,
        product: &str,
    ) -> PyResult<()> {
        let kind = trader::RowKind::parse(kind)
            .ok_or_else(|| PyValueError::new_err("unknown CTP query"))?;
        if !kind.valid_filter(exchange, instrument) {
            return Err(PyValueError::new_err("invalid CTP contract filter"));
        }
        self.commands.try_send(json!({"aid":"qry_rows","query":kind.name(),"token":token,"exchange":exchange,"instrument":instrument,"product":product}))
            .map_err(|_|PyRuntimeError::new_err("native query queue unavailable"))
    }
    fn query_statement(&self, date: u32) -> PyResult<()> {
        if !(10000101..=99991231).contains(&date) {
            return Err(PyValueError::new_err("expected YYYYMMDD"));
        }
        self.commands
            .try_send(json!({"aid":"qry_settlement_info","date":date}))
            .map_err(|_| PyRuntimeError::new_err("native query queue unavailable"))
    }
    fn request_refresh(&self) -> PyResult<()> {
        self.commands
            .try_send(json!({"aid":"refresh"}))
            .map_err(|_| PyRuntimeError::new_err("native command queue unavailable"))
    }
    fn change_md(&self, rows: Vec<(String, u64)>, subscribe: bool) -> PyResult<()> {
        self.market
            .as_ref()
            .ok_or_else(|| PyRuntimeError::new_err("MD disabled"))?
            .change(rows, subscribe)
            .map_err(PyRuntimeError::new_err)
    }

    /// Non-consuming read of readiness, epoch and TD revaluation count.
    fn md_progress(&self) -> Option<(bool, u64, u64)> {
        self.market.as_ref().map(market::Client::progress)
    }

    fn drain_md(&self, py: Python<'_>) -> Option<String> {
        py.detach(|| {
            self.market
                .as_ref()
                .map(|market| market.drain().to_string())
        })
    }

    /// One Python reader. Blocking wait releases the GIL. None means the worker exited.
    fn recv(&self, py: Python<'_>) -> Option<String> {
        py.detach(|| {
            let Some(market) = &self.market else {
                return self.events.recv().ok().map(|v| v.to_string());
            };
            crossbeam_channel::select! {
                recv(self.events)->v=>v.ok().map(|v|market.resolve(v).to_string()),
                recv(market.display_ready)->_=>Some(r#"{"kind":"md_dirty"}"#.to_owned()),
            }
        })
    }
    fn request_stop(&self) {
        let _ = self.stop.try_send(());
    }
    fn close(&self, py: Python<'_>) {
        self.request_stop();
        py.detach(|| {
            if let Some(worker) = self.worker.lock().unwrap().take() {
                let _ = worker.join();
            }
        });
    }
}
impl Drop for NativeSession {
    fn drop(&mut self) {
        let _ = self.stop.try_send(());
    }
}
#[pymodule]
fn _native(module: &Bound<'_, PyModule>) -> PyResult<()> {
    // Keep the original import path for callers of _native.default_library().
    let libraries = module.py().import("tqsdk_ctp2.libraries")?;
    module.add("default_library", libraries.getattr("default_library")?)?;
    module.add_function(wrap_pyfunction!(normalize_fronts, module)?)?;
    module.add_class::<market::NativeMdHub>()?;
    module.add_class::<NativeSession>()
}
