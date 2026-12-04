use std::collections::BTreeMap;
use std::path::Path;

use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
  DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
  GetMonitorInfoW, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint,
};
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::WindowsAndMessaging::{
  EnumWindows, GCLP_HICON, GCLP_HICONSM, GW_OWNER, GWL_EXSTYLE, GetClassLongPtrW, GetClassNameW,
  GetShellWindow, GetWindow, GetWindowLongPtrW, GetWindowPlacement, GetWindowTextW,
  GetWindowThreadProcessId, HICON, ICON_BIG, ICON_SMALL2, IsIconic, IsWindowVisible,
  SMTO_ABORTIFHUNG, SMTO_BLOCK, SendMessageTimeoutW, WINDOWPLACEMENT, WM_GETICON, WS_EX_TOOLWINDOW,
  WS_EX_TOPMOST,
};
use windows::core::BOOL;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Rect {
  pub left: i32,
  pub top: i32,
  pub right: i32,
  pub bottom: i32,
}

impl Rect {
  pub fn width(&self) -> i32 {
    self.right - self.left
  }

  pub fn height(&self) -> i32 {
    self.bottom - self.top
  }

  fn intersects(&self, other: &Rect) -> bool {
    self.left < other.right
      && other.left < self.right
      && self.top < other.bottom
      && other.top < self.bottom
  }
}

impl From<RECT> for Rect {
  fn from(r: RECT) -> Self {
    Self {
      left: r.left,
      top: r.top,
      right: r.right,
      bottom: r.bottom,
    }
  }
}

#[derive(Debug, Clone)]
pub struct WindowInfo {
  pub hwnd: HWND,
  pub title: String,
  /// Executable name without `.exe`, or empty if it can't be read.
  pub process: String,
  /// Screen rect of the visible frame. For minimized windows, the restored
  /// position.
  pub rect: Rect,
  pub icon: HICON,
  pub minimized: bool,
  /// Always on top.
  pub topmost: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct Monitor {
  pub rect: Rect,
  pub work: Rect,
}

pub fn primary_monitor() -> Monitor {
  unsafe {
    let hmon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
    let mut mi = MONITORINFO {
      cbSize: size_of::<MONITORINFO>() as u32,
      ..Default::default()
    };
    let _ = GetMonitorInfoW(hmon, &mut mi);
    Monitor {
      rect: mi.rcMonitor.into(),
      work: mi.rcWork.into(),
    }
  }
}

struct Ctx {
  include_minimized: bool,
  monitor: Monitor,
  shell: HWND,
  pid: u32,
  windows: Vec<WindowInfo>,
  skipped: BTreeMap<&'static str, u32>,
}

fn class_name(hwnd: HWND) -> String {
  let mut buf = [0u16; 256];
  let n = unsafe { GetClassNameW(hwnd, &mut buf) };
  String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

pub fn title(hwnd: HWND) -> String {
  let mut buf = [0u16; 512];
  let n = unsafe { GetWindowTextW(hwnd, &mut buf) };
  String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

fn process_name(hwnd: HWND) -> String {
  crate::icon::exe_path(hwnd)
    .and_then(|path| {
      Path::new(&path)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
    })
    .unwrap_or_default()
}

fn is_cloaked(hwnd: HWND) -> bool {
  let mut cloaked = 0u32;
  unsafe {
    DwmGetWindowAttribute(
      hwnd,
      DWMWA_CLOAKED,
      &mut cloaked as *mut _ as _,
      size_of::<u32>() as u32,
    )
    .is_ok()
      && cloaked != 0
  }
}

pub fn frame_bounds(hwnd: HWND) -> Option<Rect> {
  let mut r = RECT::default();
  unsafe {
    DwmGetWindowAttribute(
      hwnd,
      DWMWA_EXTENDED_FRAME_BOUNDS,
      &mut r as *mut _ as _,
      size_of::<RECT>() as u32,
    )
    .ok()?;
  }
  Some(r.into())
}

/// Restored rect of a minimized window, converted from workspace to screen
/// coordinates. Assumes the window restores onto the primary monitor.
fn restored_rect(hwnd: HWND, monitor: &Monitor) -> Option<Rect> {
  let mut wp = WINDOWPLACEMENT {
    length: size_of::<WINDOWPLACEMENT>() as u32,
    ..Default::default()
  };
  unsafe { GetWindowPlacement(hwnd, &mut wp).ok()? };
  let dx = monitor.work.left - monitor.rect.left;
  let dy = monitor.work.top - monitor.rect.top;
  let r: Rect = wp.rcNormalPosition.into();
  Some(Rect {
    left: r.left + dx,
    top: r.top + dy,
    right: r.right + dx,
    bottom: r.bottom + dy,
  })
}

fn icon(hwnd: HWND) -> HICON {
  unsafe {
    for kind in [ICON_BIG, ICON_SMALL2] {
      let mut result = 0usize;
      let ok = SendMessageTimeoutW(
        hwnd,
        WM_GETICON,
        WPARAM(kind as usize),
        LPARAM(0),
        SMTO_ABORTIFHUNG | SMTO_BLOCK,
        50,
        Some(&mut result),
      );
      if ok.0 != 0 && result != 0 {
        return HICON(result as _);
      }
    }
    for index in [GCLP_HICON, GCLP_HICONSM] {
      let h = GetClassLongPtrW(hwnd, index);
      if h != 0 {
        return HICON(h as _);
      }
    }
  }
  HICON::default()
}

/// Returns why the window should be excluded, or the window info.
fn inspect(hwnd: HWND, ctx: &Ctx) -> Result<WindowInfo, &'static str> {
  unsafe {
    if !IsWindowVisible(hwnd).as_bool() {
      return Err("hidden");
    }
    let minimized = IsIconic(hwnd).as_bool();
    if minimized && !ctx.include_minimized {
      return Err("minimized");
    }
    if GetWindow(hwnd, GW_OWNER).is_ok_and(|o| !o.is_invalid()) {
      return Err("owned");
    }
    let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
    if ex & WS_EX_TOOLWINDOW.0 != 0 {
      return Err("tool window");
    }
    if is_cloaked(hwnd) {
      return Err("cloaked");
    }
    if hwnd == ctx.shell {
      return Err("shell");
    }
    if matches!(
      class_name(hwnd).as_str(),
      "Shell_TrayWnd" | "Shell_SecondaryTrayWnd" | "Progman" | "WorkerW"
    ) {
      return Err("shell");
    }
    let mut pid = 0;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if pid == ctx.pid {
      return Err("vista");
    }
    let rect = if minimized {
      restored_rect(hwnd, &ctx.monitor)
    } else {
      frame_bounds(hwnd)
    };
    let Some(rect) = rect else {
      return Err("no rect");
    };
    if rect.width() <= 0 || rect.height() <= 0 {
      return Err("empty rect");
    }
    if !rect.intersects(&ctx.monitor.rect) {
      return Err("off primary monitor");
    }
    Ok(WindowInfo {
      hwnd,
      title: title(hwnd),
      process: process_name(hwnd),
      rect,
      icon: icon(hwnd),
      minimized,
      topmost: ex & WS_EX_TOPMOST.0 != 0,
    })
  }
}

extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
  let ctx = unsafe { &mut *(lparam.0 as *mut Ctx) };
  match inspect(hwnd, ctx) {
    Ok(info) => ctx.windows.push(info),
    Err(reason) => *ctx.skipped.entry(reason).or_default() += 1,
  }
  true.into()
}

fn context(include_minimized: bool) -> Ctx {
  Ctx {
    include_minimized,
    monitor: primary_monitor(),
    shell: unsafe { GetShellWindow() },
    pid: unsafe { GetCurrentProcessId() },
    windows: Vec::new(),
    skipped: BTreeMap::new(),
  }
}

/// One window, if it would be shown in the overview (e.g. one that appeared
/// while it's open); otherwise why not.
pub fn window(hwnd: HWND, include_minimized: bool) -> Result<WindowInfo, &'static str> {
  inspect(hwnd, &context(include_minimized))
}

/// Top-level windows to show in the overview, in Z order (topmost first).
pub fn enumerate(include_minimized: bool) -> Vec<WindowInfo> {
  let mut ctx = context(include_minimized);
  unsafe {
    let _ = EnumWindows(Some(enum_proc), LPARAM(&mut ctx as *mut Ctx as isize));
  }
  crate::log!(
    "enumerated {} windows on primary monitor {:?}; skipped {:?}",
    ctx.windows.len(),
    ctx.monitor.rect,
    ctx.skipped
  );
  for w in &ctx.windows {
    crate::log!(
      "  {:08X} {:?} ({}) {}x{} at ({}, {}){}{}{}",
      w.hwnd.0 as usize,
      w.title,
      w.process,
      w.rect.width(),
      w.rect.height(),
      w.rect.left,
      w.rect.top,
      if w.minimized { " [minimized]" } else { "" },
      if w.topmost { " [topmost]" } else { "" },
      if w.icon.is_invalid() {
        " [no icon]"
      } else {
        ""
      },
    );
  }
  ctx.windows
}
