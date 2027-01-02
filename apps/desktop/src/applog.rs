//! Tiny append-only log at `<config dir>/gptype.log`. The release build has
//! no console window, so stderr would go nowhere. Callers must never pass
//! secrets (errors are already redacted by `gptype_core::redact`).
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

static PATH: OnceLock<PathBuf> = OnceLock::new();
const MAX_BYTES: u64 = 512 * 1024;

pub fn init(dir: &Path) {
    let path = dir.join("gptype.log");
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > MAX_BYTES) {
        let _ = std::fs::rename(&path, dir.join("gptype.log.old"));
    }
    let _ = PATH.set(path);
}

pub fn path() -> Option<&'static Path> {
    PATH.get().map(|p| p.as_path())
}

pub fn log(msg: &str) {
    let Some(path) = PATH.get() else { return };
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let _ = writeln!(f, "[{secs}] {}", msg.replace('\n', " "));
    }
}
