use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use windows::Win32::System::SystemInformation::GetLocalTime;

const MAX_LOG_BYTES: u64 = 512 * 1024;

static LOG_ENABLED: AtomicBool = AtomicBool::new(true);
static LOG_LOCK: Mutex<Option<PathBuf>> = Mutex::new(None);

pub fn init(dir: PathBuf, enabled: bool) {
    LOG_ENABLED.store(enabled, Ordering::Relaxed);
    if let Ok(mut guard) = LOG_LOCK.lock() {
        *guard = Some(dir.join("ExplorerBlankUp.log"));
    }
}

pub fn set_enabled(enabled: bool) {
    LOG_ENABLED.store(enabled, Ordering::Relaxed);
}

pub fn log_path() -> Option<PathBuf> {
    LOG_LOCK.lock().ok().and_then(|g| g.clone())
}

pub fn log_line(msg: &str) {
    if !LOG_ENABLED.load(Ordering::Relaxed) {
        return;
    }
    let Ok(guard) = LOG_LOCK.lock() else {
        return;
    };
    let Some(path) = guard.as_ref() else {
        return;
    };

    if let Ok(meta) = fs::metadata(path) {
        if meta.len() > MAX_LOG_BYTES {
            let old = path.with_extension("log.old");
            let _ = fs::remove_file(&old);
            let _ = fs::rename(path, &old);
        }
    }

    let st = unsafe { GetLocalTime() };
    let line = format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}  {}\r\n",
        st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond, st.wMilliseconds, msg
    );

    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = f.write_all(line.as_bytes());
    }
}
