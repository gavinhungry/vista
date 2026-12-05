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
  Some(Timing {
    next_vblank: next_after(info.qpcVBlank as f64 / freq, now(), period),
    period,
  })
}

/// The first refresh at or after `now`, on the grid through `vblank`. DWM's
/// refresh time can be one still to come, even a couple of refreshes ahead,
/// so this steps from it in either direction.
fn next_after(vblank: f64, now: f64, period: f64) -> f64 {
  now + (vblank - now).rem_euclid(period)
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn next_refresh_from_a_past_or_future_vblank() {
    let period = 0.01;
    for vblank in [0.973, 1.003, 1.023] {
      let next = next_after(vblank, 1.0, period);
      assert!((next - 1.003).abs() < 1e-9, "from {vblank}: {next}");
    }
  }
}
