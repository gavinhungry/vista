#[cfg(feature = "log")]
use std::fs::{self, File, OpenOptions};
#[cfg(feature = "log")]
use std::io::Write;
#[cfg(feature = "log")]
use std::path::PathBuf;
#[cfg(feature = "log")]
use std::sync::Mutex;

#[cfg(feature = "log")]
use windows::Win32::System::SystemInformation::GetLocalTime;

#[cfg(feature = "log")]
static LOG: Mutex<Option<File>> = Mutex::new(None);

#[cfg(feature = "log")]
pub fn path() -> Option<PathBuf> {
  let base = std::env::var_os("LOCALAPPDATA")?;
  Some(PathBuf::from(base).join("Vista").join("log.txt"))
}

#[cfg(feature = "log")]
pub fn init() {
  let Some(path) = path() else { return };
  if let Some(dir) = path.parent() {
    let _ = fs::create_dir_all(dir);
  }
  if let Ok(file) = OpenOptions::new().create(true).append(true).open(&path) {
    *LOG.lock().unwrap() = Some(file);
  }
}

#[cfg(feature = "log")]
pub fn write(args: std::fmt::Arguments) {
  let t = unsafe { GetLocalTime() };
  let line = format!(
    "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03} {}\r\n",
    t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond, t.wMilliseconds, args
  );
  if let Some(file) = LOG.lock().unwrap().as_mut() {
    let _ = file.write_all(line.as_bytes());
  }
}

#[cfg(not(feature = "log"))]
pub fn discard(_: std::fmt::Arguments) {}

#[cfg(feature = "log")]
#[macro_export]
macro_rules! log {
    ($($arg:tt)*) => { $crate::log::write(format_args!($($arg)*)) };
}

// Without the log feature, the arguments are type-checked (so they still count
// as used) but never evaluated, and the call compiles away.
#[cfg(not(feature = "log"))]
#[macro_export]
macro_rules! log {
    ($($arg:tt)*) => {
        if false {
            $crate::log::discard(format_args!($($arg)*))
        }
    };
}
