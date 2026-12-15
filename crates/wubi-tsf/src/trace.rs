//! Opt-in diagnostic log. Lines are appended to
//! `%LOCALAPPDATA%\WubiIME\wubi_tsf.log` only when that directory already
//! exists, so a normal install writes nothing.

use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

static PATH: OnceLock<Option<PathBuf>> = OnceLock::new();
static START: OnceLock<Instant> = OnceLock::new();
static WRITE: Mutex<()> = Mutex::new(());

fn path() -> Option<&'static PathBuf> {
    PATH.get_or_init(|| {
        let dir = PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("WubiIME");
        dir.is_dir().then(|| dir.join("wubi_tsf.log"))
    })
    .as_ref()
}

pub fn write(args: std::fmt::Arguments<'_>) {
    let Some(path) = path() else {
        return;
    };
    let start = START.get_or_init(Instant::now);
    let _guard = WRITE.lock().unwrap_or_else(|e| e.into_inner());
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(
            file,
            "[pid {} +{:.3}s] {}",
            std::process::id(),
            start.elapsed().as_secs_f64(),
            args
        );
    }
}

macro_rules! trace {
    ($($arg:tt)*) => {
        $crate::trace::write(format_args!($($arg)*))
    };
}
pub(crate) use trace;
