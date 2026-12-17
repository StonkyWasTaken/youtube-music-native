//! A small log file (`app.log` in the data folder) so problems on another
//! computer can be looked at afterwards. It starts empty on every launch.

use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

static FILE: OnceLock<Mutex<std::fs::File>> = OnceLock::new();

pub fn init(path: &Path) {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(file) = std::fs::File::create(path) {
        let _ = FILE.set(Mutex::new(file));
    }
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        write(&format!("PANIC: {info}"));
        default(info);
    }));
    let build = option_env!("YTM_BUILD").filter(|b| !b.is_empty()).map(|b| format!(" build {b}")).unwrap_or_default();
    write(&format!("YouTube Music Native {}{build} on {} {}", env!("CARGO_PKG_VERSION"), std::env::consts::OS, std::env::consts::ARCH));
}

pub fn write(message: &str) {
    let Some(file) = FILE.get() else { return };
    let time = chrono::Local::now().format("%H:%M:%S%.3f");
    let thread = std::thread::current();
    let name = thread.name().unwrap_or("?");
    if let Ok(mut file) = file.lock() {
        let _ = writeln!(file, "{time} [{name}] {message}");
        let _ = file.flush();
    }
}

#[macro_export]
macro_rules! log {
    ($($arg:tt)*) => { $crate::log::write(&format!($($arg)*)) };
}

/// Notes in the log when the window stops responding for a while, which
/// points at work or a lock wait on the UI thread.
pub fn watch_ui() -> slint::Timer {
    static BEAT: AtomicU64 = AtomicU64::new(0);
    let start = Instant::now();
    let timer = slint::Timer::default();
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(250), move || {
        BEAT.store(start.elapsed().as_millis() as u64, Ordering::Relaxed);
    });
    std::thread::Builder::new()
        .name("watchdog".into())
        .spawn(move || {
            let mut reported = false;
            loop {
                std::thread::sleep(Duration::from_secs(1));
                let now = start.elapsed().as_millis() as u64;
                let beat = BEAT.load(Ordering::Relaxed);
                let stalled = beat > 0 && now.saturating_sub(beat) > 3000;
                if stalled && !reported {
                    write(&format!("UI thread not responding for {} ms. Locks:\n{}", now - beat, crate::sync::report()));
                    reported = true;
                } else if !stalled && reported {
                    write("UI thread responding again");
                    reported = false;
                }
            }
        })
        .expect("spawn watchdog");
    timer
}
