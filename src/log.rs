use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;

use windows::Win32::System::SystemInformation::GetLocalTime;

static LOG: Mutex<Option<File>> = Mutex::new(None);

pub fn path() -> Option<PathBuf> {
  let base = std::env::var_os("LOCALAPPDATA")?;
  Some(PathBuf::from(base).join("Vista").join("log.txt"))
}

pub fn init() {
  let Some(path) = path() else { return };
  if let Some(dir) = path.parent() {
    let _ = fs::create_dir_all(dir);
  }
  if let Ok(file) = OpenOptions::new().create(true).append(true).open(&path) {
    *LOG.lock().unwrap() = Some(file);
  }
}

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

#[macro_export]
macro_rules! log {
    ($($arg:tt)*) => { $crate::log::write(format_args!($($arg)*)) };
}
