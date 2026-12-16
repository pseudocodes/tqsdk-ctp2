use std::path::{Path, PathBuf};
use tempfile::TempDir;

/// Keep temporary files alive through the vendor API's Release call.
pub(crate) struct FlowDir {
    pub path: PathBuf,
    _temporary: Option<TempDir>,
}

impl FlowDir {
    pub fn td(root: Option<&Path>) -> Result<Self, String> {
        Self::open(root, "td", "tqctp2-flow-")
    }

    pub fn md(root: Option<&Path>) -> Result<Self, String> {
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
