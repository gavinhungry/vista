use std::collections::BTreeMap;
use std::path::Path;

use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Dwm::{
  DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
  GetMonitorInfoW, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint,
};
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::WindowsAndMessaging::{
  EnumChildWindows, EnumWindows, GW_OWNER, GWL_EXSTYLE, GetClassNameW, GetShellWindow, GetWindow,
  GetWindowLongPtrW, GetWindowPlacement, GetWindowRect, GetWindowTextW, GetWindowThreadProcessId,
  IsIconic, IsWindowVisible, WINDOWPLACEMENT, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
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

  /// Moved by (`dx`, `dy`), e.g. between screen and client coordinates.
  pub fn offset(self, dx: i32, dy: i32) -> Rect {
    Rect {
      left: self.left + dx,
      top: self.top + dy,
      right: self.right + dx,
      bottom: self.bottom + dy,
    }
  }

  pub fn intersection(self, other: Rect) -> Option<Rect> {
    let rect = Rect {
      left: self.left.max(other.left),
      top: self.top.max(other.top),
      right: self.right.min(other.right),
      bottom: self.bottom.min(other.bottom),
    };
    (rect.left < rect.right && rect.top < rect.bottom).then_some(rect)
  }

  /// Map corresponding edges between two coordinate systems, rounding shared
  /// edges identically. `from` must have positive dimensions.
  fn mapped(self, from: Rect, to: Rect) -> Rect {
    let edge = |p, start, length, origin, span| {
      (f64::from(origin) + f64::from(p - start) * f64::from(span) / f64::from(length)).round()
        as i32
    };
    let x = |p| edge(p, from.left, from.width(), to.left, to.width());
    let y = |p| edge(p, from.top, from.height(), to.top, to.height());
    Rect {
      left: x(self.left),
      top: y(self.top),
      right: x(self.right),
      bottom: y(self.bottom),
    }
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
  pub pid: u32,
  pub title: String,
  /// Executable name without `.exe`, or empty if it can't be read.
  pub process: String,
  /// Screen rect of the visible frame. For minimized windows, the restored
  /// position.
  pub rect: Rect,
  pub minimized: bool,
  /// Always on top.
  pub topmost: bool,
}

impl WindowInfo {
  /// Identifies the window in the log without its title, which can reveal
  /// what's open.
  pub fn label(&self) -> String {
    format!("{:08X} ({})", self.hwnd.0 as usize, self.process)
  }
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
  shell_pid: u32,
  surface_area: Option<Rect>,
  below: Option<HWND>,
  metadata: bool,
  inventory: Inventory,
  skipped: BTreeMap<&'static str, u32>,
}

/// Both lists are front-to-back. Only `windows` participates in layout and input.
#[derive(Default)]
pub struct Inventory {
  pub windows: Vec<WindowInfo>,
  pub surfaces: Vec<Surface>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
  Moving,
  Stationary,
  Taskbar,
  Desktop,
}

#[derive(Clone, Copy)]
pub struct Surface {
  pub hwnd: HWND,
  pub pid: u32,
  pub role: Role,
  /// Visible frame and full source bounds, both in physical screen pixels.
  pub frame: Rect,
  pub bounds: Rect,
}

impl Surface {
  pub fn moving(window: &WindowInfo) -> Self {
    Self {
      hwnd: window.hwnd,
      pid: window.pid,
      role: Role::Moving,
      frame: window.rect,
      bounds: window_bounds(window.hwnd).unwrap_or(window.rect),
    }
  }
  /// `destination` is the projection of the full frame in screen pixels.
  /// Return source-texture pixels and overlay-client pixels, respectively.
  pub fn placement(&self, destination: Rect, work: Rect, size: (i32, i32)) -> Option<(Rect, Rect)> {
    // For app windows the query size can exclude invisible resize margins,
    // yet an explicit DWM rcSource is relative to GetWindowRect (including
    // those margins). Do not scale that frame crop a second time. Explorer's
    // host instead maps its entire screen bounds to the queried texture.
    let size = if self.role != Role::Desktop && size == (self.frame.width(), self.frame.height()) {
      (self.bounds.width(), self.bounds.height())
    } else {
      size
    };
    let texture = Rect {
      right: size.0,
      bottom: size.1,
      ..Rect::default()
    };
    let client = Rect {
      right: work.width(),
      bottom: work.height(),
      ..Rect::default()
    };
    let frame = self.frame.intersection(self.bounds)?;
    let available = frame.mapped(self.frame, destination);
    let visible = available.intersection(work)?;
    let source = frame.mapped(self.bounds, texture);
    let crop = visible.mapped(available, source).intersection(texture)?;
    Some((crop, visible.mapped(work, client)))
  }
}

pub fn class_name(hwnd: HWND) -> String {
  let mut buf = [0u16; 256];
  let n = unsafe { GetClassNameW(hwnd, &mut buf) };
  String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

pub fn title(hwnd: HWND) -> String {
  // Keep ordinary titles on the stack. A full buffer may have cut through
  // a surrogate pair, and the caption can grow between reads.
  let mut short = [0u16; 512];
  let mut long = Vec::new();
  let mut buf = short.as_mut_slice();
  loop {
    let n = unsafe { GetWindowTextW(hwnd, buf) }.max(0) as usize;
    if n + 1 < buf.len() {
      return String::from_utf16_lossy(&buf[..n]);
    }
    let capacity = buf.len() * 2;
    long.resize(capacity, 0);
    buf = &mut long;
  }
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
  Some(Rect::from(wp.rcNormalPosition).offset(dx, dy))
}

pub fn process_id(hwnd: HWND) -> u32 {
  let mut pid = 0;
  unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
  pid
}

fn window_bounds(hwnd: HWND) -> Option<Rect> {
  let mut bounds = RECT::default();
  unsafe { GetWindowRect(hwnd, &mut bounds).ok()? };
  Some(bounds.into())
}

fn contains_desktop_view(host: HWND) -> bool {
  extern "system" fn visit(hwnd: HWND, param: LPARAM) -> BOOL {
    if class_name(hwnd) == "SHELLDLL_DefView" && unsafe { IsWindowVisible(hwnd).as_bool() } {
      unsafe { *(param.0 as *mut bool) = true };
      return false.into();
    }
    true.into()
  }
  let mut found = false;
  unsafe {
    let _ = EnumChildWindows(
      Some(host),
      Some(visit),
      LPARAM(&mut found as *mut bool as isize),
    );
  }
  found
}

struct Entry {
  selection: Result<WindowInfo, &'static str>,
  hwnd: HWND,
  pid: u32,
  frame: Rect,
  role: Role,
}

impl Entry {
  fn surface(&self, work: Rect, bounds_of: impl FnOnce(HWND) -> Option<Rect>) -> Option<Surface> {
    if self.selection.as_ref().is_ok_and(|w| w.minimized) {
      return None;
    }
    let visible = self.frame.intersection(work)?;
    let bounds = if self.role == Role::Desktop {
      self.frame
    } else {
      bounds_of(self.hwnd)?
    };
    visible.intersection(bounds)?;
    Some(Surface {
      hwnd: self.hwnd,
      pid: self.pid,
      role: self.role,
      frame: self.frame,
      bounds,
    })
  }
}

fn inspect(hwnd: HWND, ctx: &Ctx) -> Result<Entry, &'static str> {
  unsafe {
    if !IsWindowVisible(hwnd).as_bool() {
      return Err("hidden");
    }
    let minimized = IsIconic(hwnd).as_bool();
    if minimized && !ctx.include_minimized {
      return Err("minimized");
    }
    if is_cloaked(hwnd) {
      return Err("cloaked");
    }
    let pid = process_id(hwnd);
    if pid == 0 {
      return Err("no process");
    }
    if pid == ctx.pid {
      return Err("vista");
    }
    let class = class_name(hwnd);
    let taskbar = matches!(class.as_str(), "Shell_TrayWnd" | "Shell_SecondaryTrayWnd");
    let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
    let desktop_host = hwnd == ctx.shell || matches!(class.as_str(), "Progman" | "WorkerW");
    let (role, exclusion) = if taskbar {
      if ctx.surface_area != Some(ctx.monitor.rect) || pid != ctx.shell_pid {
        return Err("taskbar");
      }
      (Role::Taskbar, Some("taskbar"))
    } else if desktop_host {
      if ctx.surface_area.is_none()
        || minimized
        || pid != ctx.shell_pid
        || !contains_desktop_view(hwnd)
      {
        return Err("shell");
      }
      (Role::Desktop, Some("shell"))
    } else if GetWindow(hwnd, GW_OWNER).is_ok_and(|o| !o.is_invalid()) {
      (Role::Stationary, Some("owned"))
    } else if ex & WS_EX_TOOLWINDOW.0 != 0 {
      (Role::Stationary, Some("tool window"))
    } else {
      (Role::Moving, None)
    };
    if let Some(reason) = exclusion
      && (ctx.surface_area.is_none() || minimized)
    {
      return Err(reason);
    }
    let rect = if desktop_host {
      window_bounds(hwnd)
    } else if minimized {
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
    let selection = match exclusion {
      Some(reason) => Err(reason),
      None => Ok(WindowInfo {
        hwnd,
        pid,
        title: if ctx.metadata {
          title(hwnd)
        } else {
          String::new()
        },
        process: if ctx.metadata {
          process_name(hwnd)
        } else {
          String::new()
        },
        rect,
        minimized,
        topmost: ex & WS_EX_TOPMOST.0 != 0,
      }),
    };
    Ok(Entry {
      hwnd,
      pid,
      frame: rect,
      role,
      selection,
    })
  }
}

impl Inventory {
  fn record(
    &mut self,
    entry: Entry,
    work: Option<Rect>,
    bounds_of: impl FnOnce(HWND) -> Option<Rect>,
  ) -> Result<(), &'static str> {
    if let Some(surface) = work.and_then(|work| entry.surface(work, bounds_of))
      && (surface.role != Role::Desktop || !self.surfaces.iter().any(|s| s.role == Role::Desktop))
    {
      self.surfaces.push(surface);
    }
    self.windows.push(entry.selection?);
    Ok(())
  }
}

extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
  let ctx = unsafe { &mut *(lparam.0 as *mut Ctx) };
  if let Some(boundary) = ctx.below {
    if hwnd == boundary {
      ctx.below = None;
    }
    return true.into();
  }
  let work = ctx.surface_area;
  if let Err(reason) =
    inspect(hwnd, ctx).and_then(|entry| ctx.inventory.record(entry, work, window_bounds))
  {
    *ctx.skipped.entry(reason).or_default() += 1;
  }
  true.into()
}

fn context(include_minimized: bool, monitor: Monitor, surface_area: Option<Rect>) -> Ctx {
  let shell = unsafe { GetShellWindow() };
  Ctx {
    include_minimized,
    monitor,
    shell,
    shell_pid: if surface_area.is_some() {
      process_id(shell)
    } else {
      0
    },
    surface_area,
    below: None,
    metadata: true,
    pid: unsafe { GetCurrentProcessId() },
    inventory: Inventory::default(),
    skipped: BTreeMap::new(),
  }
}

/// One window, if it would be shown in the overview (e.g. one that appeared
/// while it's open); otherwise why not.
pub fn window(hwnd: HWND, include_minimized: bool) -> Result<WindowInfo, &'static str> {
  inspect(hwnd, &context(include_minimized, primary_monitor(), None))?.selection
}

/// Top-level windows to show in the overview, in Z order (topmost first).
pub fn enumerate(
  include_minimized: bool,
  monitor: Monitor,
  surface_area: Option<Rect>,
) -> Inventory {
  let mut ctx = context(include_minimized, monitor, surface_area);
  unsafe {
    let _ = EnumWindows(Some(enum_proc), LPARAM(&mut ctx as *mut Ctx as isize));
  }
  crate::log!(
    "enumerated {} windows on primary monitor {:?}; skipped {:?}",
    ctx.inventory.windows.len(),
    ctx.monitor.rect,
    ctx.skipped
  );
  for surface in &ctx.inventory.surfaces {
    crate::log!(
      "  surface {:08X} pid {} {:?}: {:?}",
      surface.hwnd.0 as usize,
      surface.pid,
      surface.role,
      surface.placement(
        surface.frame,
        surface_area.unwrap_or(monitor.work),
        (surface.bounds.width(), surface.bounds.height())
      )
    );
  }
  for w in &ctx.inventory.windows {
    crate::log!(
      "  {} {}x{} at ({}, {}){}{}",
      w.label(),
      w.rect.width(),
      w.rect.height(),
      w.rect.left,
      w.rect.top,
      if w.minimized { " [minimized]" } else { "" },
      if w.topmost { " [topmost]" } else { "" },
    );
  }
  ctx.inventory
}

/// Rendering-only refresh: never synchronously request titles or icons here.
pub fn surfaces(monitor: Monitor, area: Rect, below: Option<HWND>) -> Vec<Surface> {
  let mut ctx = context(false, monitor, Some(area));
  ctx.below = below;
  ctx.metadata = false;
  unsafe {
    let _ = EnumWindows(Some(enum_proc), LPARAM(&mut ctx as *mut Ctx as isize));
  }
  ctx.inventory.surfaces
}

#[cfg(test)]
mod tests {
  use super::*;
  use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, HWND_MESSAGE};
  use windows::core::{HSTRING, w};

  #[test]
  fn long_title_keeps_surrogate_pair_and_searchable_suffix() {
    let caption = format!("{}🌅 searchable suffix", "a".repeat(510));
    let actual = unsafe {
      let hwnd = CreateWindowExW(
        Default::default(),
        w!("STATIC"),
        &HSTRING::from(&caption),
        Default::default(),
        0,
        0,
        0,
        0,
        Some(HWND_MESSAGE),
        None,
        None,
        None,
      )
      .unwrap();
      let text = title(hwnd);
      DestroyWindow(hwnd).unwrap();
      text
    };
    assert!(crate::search::matches("searchable suffix", &actual, ""));
    assert_eq!(actual, caption);
  }

  fn rect(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
    Rect {
      left,
      top,
      right,
      bottom,
    }
  }

  fn entry(id: usize, role: Role, frame: Rect, minimized: bool) -> Entry {
    let hwnd = HWND(id as _);
    let selection = match role {
      Role::Desktop => Err("shell"),
      Role::Stationary => Err("owned"),
      Role::Taskbar => Err("taskbar"),
      Role::Moving => Ok(WindowInfo {
        hwnd,
        pid: 1,
        rect: frame,
        title: String::new(),
        process: String::new(),
        minimized,
        topmost: false,
      }),
    };
    Entry {
      hwnd,
      pid: 1,
      frame,
      role,
      selection,
    }
  }

  #[test]
  fn offset_moves_without_resizing() {
    let r = rect(-80, 20, 120, 76);
    assert_eq!(r.offset(30, -45), rect(-50, -25, 150, 31));
    assert_eq!(r.offset(30, -45).offset(-30, 45), r);
    assert_eq!(
      (r.offset(7, 9).width(), r.offset(7, 9).height()),
      (r.width(), r.height())
    );
  }

  #[test]
  fn selection_and_surface_order_are_independent() {
    let work = rect(0, 0, 900, 600);
    for popup_rank in 0..3 {
      let mut inventory = Inventory::default();
      let mut stack = vec![(2, Role::Moving), (1, Role::Moving)];
      stack.insert(popup_rank, (3, Role::Stationary));
      stack.push((4, Role::Desktop));
      for &(id, role) in &stack {
        let result = inventory.record(entry(id, role, work, false), Some(work), |_| Some(work));
        assert_eq!(result.is_ok(), role == Role::Moving);
      }
      // A duplicate shell host must not add another desktop layer.
      let _ = inventory.record(
        entry(5, Role::Desktop, work, false),
        Some(work),
        |_| unreachable!(),
      );
      inventory
        .record(
          entry(6, Role::Moving, work, true),
          Some(work),
          |_| unreachable!(),
        )
        .unwrap();
      let surfaces: Vec<_> = inventory
        .surfaces
        .iter()
        .map(|s| (s.hwnd.0 as usize, s.role))
        .collect();
      let slots: Vec<_> = inventory
        .windows
        .iter()
        .map(|w| w.hwnd.0 as usize)
        .collect();
      assert_eq!(surfaces, stack);
      assert_eq!(slots, [2, 1, 6]);
    }
  }

  #[test]
  fn missing_source_does_not_remove_a_slot() {
    let work = rect(30, 0, 900, 600);
    let mut inventory = Inventory::default();
    inventory
      .record(entry(1, Role::Moving, work, false), Some(work), |_| None)
      .unwrap();
    // Intersects the primary monitor, but is entirely behind its left taskbar.
    inventory
      .record(
        entry(2, Role::Moving, rect(0, 0, 30, 100), false),
        Some(work),
        |_| unreachable!(),
      )
      .unwrap();
    inventory
      .record(entry(3, Role::Moving, work, false), None, |_| {
        panic!("surface lookup with animations off")
      })
      .unwrap();
    assert_eq!(inventory.windows.len(), 3);
    assert!(inventory.surfaces.is_empty());
  }

  #[test]
  fn moving_crop_tracks_a_scaled_partially_offscreen_destination() {
    let frame = rect(-80, -24, 120, 76);
    let work = rect(5, 20, 100, 80);
    let surface = entry(1, Role::Moving, frame, false)
      .surface(work, |_| Some(rect(-88, -32, 128, 84)))
      .unwrap();
    assert_eq!(
      surface.placement(rect(-20, 10, 80, 60), work, (216, 116)),
      Some((rect(58, 28, 208, 108), rect(0, 0, 75, 40)))
    );
    assert_eq!(
      surface.placement(rect(-20, 0, 5, 10), work, (216, 116)),
      None
    );
    assert_eq!(surface.placement(frame, work, (0, 0)), None);
  }

  #[test]
  fn desktop_crop_uses_host_origin_source_size_and_work_area() {
    let host = rect(-1600, -300, 1600, 900);
    let work = rect(-1560, -260, 0, 600);
    let shell = entry(1, Role::Desktop, host, false)
      .surface(work, |_| unreachable!())
      .unwrap();
    assert_eq!(
      shell.placement(host, work, (6400, 2400)),
      Some((rect(80, 80, 3200, 1800), rect(0, 0, 1560, 860)))
    );
  }
}
