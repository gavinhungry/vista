//! Composition timing from DWM, used to place animation frames on the
//! display's refresh grid rather than on whenever we happen to wake up.

use std::sync::OnceLock;

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Dwm::{DWM_TIMING_INFO, DwmGetCompositionTimingInfo};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

fn frequency() -> f64 {
  static FREQ: OnceLock<f64> = OnceLock::new();
  *FREQ.get_or_init(|| {
    let mut f = 0;
    unsafe {
      let _ = QueryPerformanceFrequency(&mut f);
    }
    f as f64
  })
}

/// Current time in seconds, on the same clock as `Timing`.
pub fn now() -> f64 {
  let mut c = 0;
  unsafe {
    let _ = QueryPerformanceCounter(&mut c);
  }
  c as f64 / frequency()
}

#[derive(Debug, Clone, Copy)]
pub struct Timing {
  /// When the next refresh starts, in seconds.
  pub next_vblank: f64,
  /// Refresh period in seconds.
  pub period: f64,
  /// Refreshes since boot.
  pub refreshes: u64,
  /// Frames DWM has composed.
  pub frames: u64,
}

pub fn current() -> Option<Timing> {
  let mut info = DWM_TIMING_INFO {
    cbSize: size_of::<DWM_TIMING_INFO>() as u32,
    ..Default::default()
  };
  unsafe { DwmGetCompositionTimingInfo(HWND::default(), &mut info).ok()? };
  let freq = frequency();
  let period = info.qpcRefreshPeriod as f64 / freq;
  if period <= 0.0 {
    return None;
  }
  let mut next = (info.qpcVBlank as f64) / freq + period;
  let now = now();
  while next < now {
    next += period;
  }
  Some(Timing {
    next_vblank: next,
    period,
    refreshes: info.cRefresh,
    frames: info.cFrame,
  })
}
