//! The sidecar directory `<real data_dir>/rmp/`, read by `rmp run` and `rmp diag`. Every write is atomic
//! (temp file in the same directory, then rename).

use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub(crate) struct Sidecar {
    dir: PathBuf,
}

impl Sidecar {
    pub(crate) fn new(real_data_dir: &Path) -> Self {
        Sidecar {
            dir: real_data_dir.join("rmp"),
        }
    }

    pub(crate) fn dir(&self) -> &Path {
        &self.dir
    }

    pub(crate) fn path(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    pub(crate) fn write_json(&self, name: &str, value: &serde_json::Value) -> std::io::Result<()> {
        let mut bytes = serde_json::to_vec_pretty(value).map_err(std::io::Error::other)?;
        bytes.push(b'\n');
        write_atomic(&self.path(name), &bytes)
    }

    pub(crate) fn read_json(&self, name: &str) -> Option<serde_json::Value> {
        let bytes = std::fs::read(self.path(name)).ok()?;
        serde_json::from_slice(&bytes).ok()
    }
}

pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let dir = path
        .parent()
        .ok_or_else(|| std::io::Error::other("path has no parent"))?;
    std::fs::create_dir_all(dir)?;
    let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = dir.join(format!(".{file_name}.{}.{n}.tmp", std::process::id()));
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)
}
