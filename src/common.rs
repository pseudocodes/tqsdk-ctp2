//! CTP configuration, native field decoding, flow directories and the process clock.
use ctp2rs::{ffi::gb18030_cstr_i8_to_str, v1alpha1::TThostFtdcProductInfoType};
use pyo3::{exceptions::PyValueError, prelude::*};
use std::{
    os::raw::c_char,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use tempfile::TempDir;

pub struct Config {
    pub fronts: Vec<String>,
    pub broker: String,
    pub user: String,
    pub password: String,
    pub app: String,
    pub code: String,
    pub user_product_info: TThostFtdcProductInfoType,
    pub library: PathBuf,
    pub flow_path: Option<PathBuf>,
    pub production: bool,
    pub timeout: Duration,
}

#[derive(FromPyObject)]
pub(crate) enum FrontAddresses {
    One(String),
    Multiple(Vec<String>),
}

impl FrontAddresses {
    pub(crate) fn normalized(self) -> PyResult<Vec<String>> {
        let input = match self {
            Self::One(address) => vec![address],
            Self::Multiple(addresses) => addresses,
        };
        if input.is_empty() {
            return Err(PyValueError::new_err(
                "at least one CTP front address is required",
            ));
        }
        let mut fronts = Vec::new();
        // Parse once for both the public constructor and direct native
        // sessions. An empty segment is an invalid front, not a separator.
        let addresses = input.iter().flat_map(|s| s.split(',')).map(str::trim);
        for (i, address) in addresses.enumerate() {
            if !valid_front(address) {
                return Err(PyValueError::new_err(format!(
                    "invalid CTP front at index {i}: expected tcp://host:port"
                )));
            }
            if !fronts.iter().any(|front| front == address) {
                fronts.push(address.to_owned());
            }
        }
        Ok(fronts)
    }
}

fn valid_front(address: &str) -> bool {
    let Some((host, port)) = address
        .strip_prefix("tcp://")
        .and_then(|s| s.rsplit_once(':'))
    else {
        return false;
    };
    let valid_host = if let Some(ip) = host.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        ip.parse::<std::net::Ipv6Addr>().is_ok()
    } else {
        !host.is_empty()
            && host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
    };
    valid_host
        && port.bytes().all(|b| b.is_ascii_digit())
        && matches!(port.parse::<u16>(), Ok(1..=u16::MAX))
}

/// ASCII product identifier. The CTP field includes its terminating NUL.
pub(crate) fn product_info(value: &str) -> Result<TThostFtdcProductInfoType, &'static str> {
    let value = value.split('\0').next().unwrap_or_default();
    if !value.is_ascii() {
        return Err("user_product_info must be ASCII");
    }
    let mut field = TThostFtdcProductInfoType::default();
    let capacity = field.len() - 1;
    for (dest, byte) in field[..capacity].iter_mut().zip(value.bytes()) {
        *dest = byte as _;
    }
    Ok(field)
}

/// Preserve the single CTP flag byte when projecting it as a JSON character.
pub(crate) fn ch(value: c_char) -> char {
    char::from(value.to_ne_bytes()[0])
}

pub(crate) fn txt(bytes: &[c_char]) -> String {
    gb18030_cstr_i8_to_str(bytes)
        .map(|s| s.trim().to_owned())
        .unwrap_or_default()
}

/// Monotonic nanoseconds shared by all feed connections and aggregation workers.
pub(crate) fn clock_ns() -> u64 {
    static ORIGIN: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    ORIGIN.get_or_init(Instant::now).elapsed().as_nanos() as u64
}

/// Keep temporary files alive through the vendor API's Release call.
pub(crate) struct FlowDir {
    pub path: PathBuf,
    _temporary: Option<TempDir>,
}

impl FlowDir {
    pub fn trader(root: Option<&Path>) -> Result<Self, String> {
        Self::open(root, "td", "tqctp2-flow-")
    }

    pub fn market(root: Option<&Path>) -> Result<Self, String> {
        Self::open(root, "md", "tqctp2-md-")
    }

    fn open(root: Option<&Path>, api: &str, prefix: &str) -> Result<Self, String> {
        let error = |e| format!("cannot create CTP {api} flow directory: {e}");
        let (path, temporary) = match root {
            Some(root) => {
                let dir = root.join(api);
                std::fs::create_dir_all(&dir).map_err(error)?;
                (dir, None)
            }
            None => {
                let dir = tempfile::Builder::new()
                    .prefix(prefix)
                    .tempdir()
                    .map_err(error)?;
                (dir.path().to_owned(), Some(dir))
            }
        };
        // The CTP APIs append filenames directly to this prefix.
        Ok(Self {
            path: path.join(""),
            _temporary: temporary,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn product_info_preserves_the_c_string_boundary() {
        assert!(product_info("中文").is_err());
        for (value, expected) in [
            ("", &b""[..]),
            ("desk", &b"desk"[..]),
            ("1234567890", &b"1234567890"[..]),
            ("12345678901", &b"1234567890"[..]),
            ("desk\0ignored", &b"desk"[..]),
        ] {
            let bytes = product_info(value).unwrap().map(|b| b as u8);
            assert_eq!(&bytes[..expected.len()], expected);
            assert!(bytes[expected.len()..].iter().all(|&b| b == 0));
        }
    }
}
