mod book;
mod gateway;
mod state;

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

pub struct Config {
    pub front: String,
    pub broker: String,
    pub user: String,
    pub password: String,
    pub app: String,
    pub code: String,
    pub library: PathBuf,
    pub production: bool,
    pub timeout: Duration,
}

#[pyclass]
struct NativeSession {
    events: Receiver<Value>,
    stop: Sender<()>,
    commands: Sender<Value>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

#[pymethods]
impl NativeSession {
    #[new]
    #[allow(clippy::too_many_arguments)]
    fn new(
        front: String,
        broker: String,
        user: String,
        password: String,
        app: String,
        code: String,
        library: String,
        production: bool,
        timeout: f64,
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
        if !front.starts_with("tcp://") || front.contains('\0') || !(1.0..=55.0).contains(&timeout)
        {
            return Err(PyValueError::new_err(
                "invalid CTP front or initialization timeout",
            ));
        }
        let cfg = Config {
            front,
            broker,
            user,
            password,
            app,
            code,
            library: PathBuf::from(library),
            production,
            timeout: Duration::from_secs_f64(timeout),
        };
        let (tx, events) = crossbeam_channel::unbounded();
        let (commands, command_rx) = crossbeam_channel::bounded(1024);
        let (stop, quit) = crossbeam_channel::bounded(1);
        let worker = thread::Builder::new()
            .name("tq-ctp2".into())
            .spawn(move || {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    gateway::run(cfg, &quit, &tx, &command_rx)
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
    fn request_refresh(&self) -> PyResult<()> {
        self.commands
            .try_send(json!({"aid":"refresh"}))
            .map_err(|_| PyRuntimeError::new_err("native command queue unavailable"))
    }
    /// One Python reader. Blocking wait releases the GIL. None means the worker exited.
    fn recv(&self, py: Python<'_>) -> Option<String> {
        py.allow_threads(|| self.events.recv().ok().map(|v| v.to_string()))
    }
    fn close(&self, py: Python<'_>) {
        let _ = self.stop.try_send(());
        py.allow_threads(|| {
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
    let libraries = module.py().import_bound("tqsdk_ctp2.libraries")?;
    module.add("default_library", libraries.getattr("default_library")?)?;
    module.add_class::<NativeSession>()
}
