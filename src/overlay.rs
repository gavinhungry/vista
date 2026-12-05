//! Full-screen overlay: live DWM thumbnails of each window, or icon cards
//! for minimized ones, over a blurred copy of the wallpaper. Drawn with
//! DirectComposition. Three owned-window layers keep the wallpaper and shell
//! below the UI, app thumbnails above the UI, and live captures above those.

use std::cell::{Cell, RefCell};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{
  D2D1_COLOR_F, D2D1_COMPOSITE_MODE_SOURCE_OVER, D2D1_GRADIENT_STOP,
};
use windows::Win32::Graphics::Direct2D::D2D1_ROUNDED_RECT;
use windows::Win32::Graphics::Direct2D::{
  CLSID_D2D1Shadow, D2D1_ANTIALIAS_MODE_ALIASED, D2D1_BUFFER_PRECISION_8BPC_UNORM_SRGB,
  D2D1_COLOR_INTERPOLATION_MODE_STRAIGHT, D2D1_COLOR_SPACE_SRGB, D2D1_DRAW_TEXT_OPTIONS_NONE,
  D2D1_EXTEND_MODE_CLAMP, D2D1_INTERPOLATION_MODE_LINEAR, D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES,
  D2D1_PRIMITIVE_BLEND_COPY, D2D1_PRIMITIVE_BLEND_SOURCE_OVER, D2D1_PROPERTY_TYPE_FLOAT,
  D2D1_PROPERTY_TYPE_VECTOR4, D2D1_SHADOW_PROP_BLUR_STANDARD_DEVIATION, D2D1_SHADOW_PROP_COLOR,
  ID2D1Bitmap1, ID2D1DeviceContext,
};
use windows::Win32::Graphics::DirectComposition::{
  IDCompositionSurface, IDCompositionTarget, IDCompositionVisual3,
};
use windows::Win32::Graphics::DirectWrite::{
  DWRITE_HIT_TEST_METRICS, DWRITE_MEASURING_MODE_NATURAL, DWRITE_TEXT_ALIGNMENT_LEADING,
  DWRITE_TEXT_METRICS, IDWriteTextFormat, IDWriteTextLayout,
};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{
  HKEY_CURRENT_USER, RRF_RT_REG_BINARY, RRF_RT_REG_DWORD, RegGetValueW,
};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
  GetKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP,
  ReleaseCapture, SendInput, SetCapture, SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
  VIRTUAL_KEY, VK_A, VK_CONTROL, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_LEFT, VK_MENU,
  VK_RETURN, VK_RIGHT, VK_SHIFT, VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
  BeginDeferWindowPos, CHILDID_SELF, CS_DBLCLKS, CreateWindowExW, DefWindowProcW, DeferWindowPos,
  EVENT_OBJECT_CLOAKED, EVENT_OBJECT_DESTROY, EVENT_OBJECT_HIDE, EVENT_OBJECT_LOCATIONCHANGE,
  EVENT_OBJECT_NAMECHANGE, EVENT_OBJECT_PARENTCHANGE, EVENT_OBJECT_REORDER, EVENT_OBJECT_SHOW,
  EVENT_OBJECT_UNCLOAKED, EVENT_SYSTEM_FOREGROUND, EndDeferWindowPos, GA_ROOT, GA_ROOTOWNER,
  GWL_EXSTYLE, GetAncestor, GetCaretBlinkTime, GetClientRect, GetCursorPos, GetForegroundWindow,
  GetSystemMetrics, GetWindowLongPtrW, GetWindowRect, HTCLIENT, HTTRANSPARENT, HWND_NOTOPMOST,
  HWND_TOPMOST, IDC_ARROW, IDC_HAND, IDC_IBEAM, IsWindowVisible, KillTimer, LoadCursorW,
  MA_NOACTIVATE, MA_NOACTIVATEANDEAT, OBJID_WINDOW, PostMessageW, RegisterClassW,
  SET_WINDOW_POS_FLAGS, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
  SM_YVIRTUALSCREEN, SW_HIDE, SW_RESTORE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER,
  SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, SetCursor, SetForegroundWindow, SetPropW, SetTimer,
  SetWindowPos, ShowWindow, WA_INACTIVE, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS,
  WM_ACTIVATE, WM_APP, WM_CAPTURECHANGED, WM_CHAR, WM_CLOSE, WM_KEYDOWN, WM_LBUTTONDBLCLK,
  WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_NCHITTEST,
  WM_RBUTTONUP, WM_SETCURSOR, WM_TIMER, WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP,
  WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{BOOL, PCWSTR, Result, w};
use windows_numerics::{Matrix3x2, Matrix4x4, Vector2};

use crate::capture;
use crate::config::{Config, Previews};
use crate::corners;
use crate::enumerate::{self, Rect, Role, Surface, WindowInfo};
use crate::gfx::{self, Gfx};
use crate::icon;
use crate::layout;
use crate::log;
use crate::search::{self, Field, Motion};
use crate::timing;
use crate::transition::{self, Stack};
use crate::wallpaper::{self, Backdrop};

mod hosted_close;
#[cfg(test)]
mod visual_test;

/// Corner radius of minimized-window cards, at 96 DPI.
const CARD_RADIUS: i32 = 8;
/// How long the hover effect takes to fade fully in or out.
const HOVER_FADE: Duration = Duration::from_millis(150);
/// How far the hovered window grows at each end of its longer side, at 96
/// DPI.
const HOVER_LIFT: i32 = 12;

/// How long the remaining windows take to settle after one closes.
const RELAYOUT: Duration = Duration::from_millis(200);

/// From Win32_UI_Controls, which is otherwise unneeded.
const WM_MOUSELEAVE: u32 = 0x02A3;

const DURATION: Duration = Duration::from_millis(250);
/// Size of a minimized window's card when it starts animating in, relative
/// to its slot.
const CARD_START_SCALE: f32 = 0.3;

/// Search box size, padding, font size and the space above and below it, at
/// 96 DPI. The box is pill-shaped.
const SEARCH_WIDTH: i32 = 440;
const SEARCH_HEIGHT: i32 = 40;
const SEARCH_PADDING: i32 = 14;
const SEARCH_FONT: i32 = 14;
const SEARCH_MARGIN: i32 = 24;
/// The search box's text font: Windows 11's UI font.
const SEARCH_FONT_FAMILY: PCWSTR = w!("Segoe UI Variable Text");
/// Size of the search box's clear button, at 96 DPI.
const CLEAR_BUTTON: i32 = 28;
/// The search box's shadow: room for it around the box, its blur, how far
/// down it sits, and its strength, at 96 DPI.
const SEARCH_SHADOW_MARGIN: i32 = 20;
const SEARCH_SHADOW_BLUR: f32 = 6.0;
const SEARCH_SHADOW_OFFSET: i32 = 2;
const SEARCH_SHADOW_OPACITY: f32 = 0.35;
const SEARCH_PLACEHOLDER: &str = "Type to filter windows";
/// Space between the caret and the placeholder text.
const PLACEHOLDER_GAP: i32 = 3;

/// Timer that blinks the search box's caret.
const CARET_TIMER: usize = 1;
/// Posted to handle window events queued while vista was busy.
const WM_PENDING_EVENTS: u32 = WM_APP + 1;
/// Posted by the capture worker as each window's capture starts, and when
/// captures have new frames.
const WM_CAPTURES_STARTED: u32 = WM_APP + 2;
const WM_CAPTURE_FRAMES: u32 = WM_APP + 3;
const WM_DISMISS: u32 = WM_APP + 4;
/// Fires once captures have shown long enough to hide their thumbnails.
const HANDOVER_TIMER: usize = 2;
/// Longest captures wait for each other before switching over from
/// thumbnails anyway; see `capture_switch`.
const CAPTURE_WAIT: Duration = Duration::from_secs(1);
/// Fires to check windows that appeared while the overview is open, once
/// they've had a moment to size and title themselves.
const NEW_WINDOWS_TIMER: usize = 3;
const NEW_WINDOW_DELAY: Duration = Duration::from_millis(100);

#[derive(Debug, Clone, Copy)]
struct RectF {
  left: f32,
  top: f32,
  width: f32,
  height: f32,
}

impl RectF {
  fn lerp(a: RectF, b: RectF, t: f32) -> RectF {
    let l = |x: f32, y: f32| x + (y - x) * t;
    RectF {
      left: l(a.left, b.left),
      top: l(a.top, b.top),
      width: l(a.width, b.width),
      height: l(a.height, b.height),
    }
  }

  /// Scaled uniformly about its centre so that its longer side grows by
  /// `px` at each end.
  fn grown(self, px: f32) -> RectF {
    let s = 1.0 + 2.0 * px / self.width.max(self.height).max(1.0);
    let (dw, dh) = (self.width * (s - 1.0), self.height * (s - 1.0));
    RectF {
      left: self.left - dw / 2.0,
      top: self.top - dh / 2.0,
      width: self.width + dw,
      height: self.height + dh,
    }
  }

  fn intersects(&self, other: &RectF) -> bool {
    self.left < other.left + other.width
      && other.left < self.left + self.width
      && self.top < other.top + other.height
      && other.top < self.top + self.height
  }

  fn union(self, other: RectF) -> RectF {
    let left = self.left.min(other.left);
    let top = self.top.min(other.top);
    RectF {
      left,
      top,
      width: (self.left + self.width).max(other.left + other.width) - left,
      height: (self.top + self.height).max(other.top + other.height) - top,
    }
  }

  fn to_rect(self) -> RECT {
    RECT {
      left: self.left.round() as i32,
      top: self.top.round() as i32,
      right: (self.left + self.width).round() as i32,
      bottom: (self.top + self.height).round() as i32,
    }
  }
}

impl From<Rect> for RectF {
  fn from(r: Rect) -> Self {
    RectF {
      left: r.left as f32,
      top: r.top as f32,
      width: r.width() as f32,
      height: r.height() as f32,
    }
  }
}

enum Content {
  Thumbnail,
  Card(Card),
  /// Thumbnail registration failed; nothing to show.
  None,
}

/// A minimized window's card: a background, and its icon and title in a
/// separate visual so they can stay unscaled while the background grows.
struct Card {
  frame: IDCompositionVisual3,
  face: IDCompositionVisual3,
  /// Width both were drawn at, to scale them to their current size.
  drawn_width: f32,
}

struct Slot {
  window: WindowInfo,
  capture_request: capture::Request,
  /// The window's own rect in client coordinates, as given to the layout.
  layout_rect: Rect,
  /// Closed position, in overlay client coordinates.
  from: RectF,
  /// Position in the overview, and where it was before the last relayout.
  to: RectF,
  prev_to: RectF,
  content: Content,
  /// Hover effect, 0..1: grown when hovered.
  lift: Fade,
  /// Set while waiting for the window to close after a middle-click.
  watch: Option<HWINEVENTHOOK>,
  hosted_close: bool,
  /// Whether the window matches the filter query.
  visible: bool,
  /// Opacity from the filter, 0..1.
  shown: Fade,
  /// The window's corner radius in its own pixels, and the caps covering a
  /// thumbnail's square corners; see corners.rs.
  radius: f32,
  caps: RefCell<Vec<corners::Cap>>,
  /// The window captured and scaled by vista, shown over its thumbnail once
  /// it has a frame; see capture.rs.
  capture: RefCell<Option<capture::Capture>>,
}

impl Slot {
  /// A slot for `window` that rests at `to` in the overview. `visible` is
  /// whether it matches the filter; `work` is its monitor's work area.
  fn new(
    window: WindowInfo,
    layout_rect: Rect,
    from: RectF,
    to: RectF,
    content: Content,
    visible: bool,
    work: Rect,
  ) -> Slot {
    let radius = if window.minimized {
      0.0
    } else {
      corners::radius(window.hwnd, window.rect, work)
    };
    Slot {
      capture_request: capture::Request::new(window.hwnd),
      window,
      layout_rect,
      from,
      to,
      prev_to: to,
      content,
      lift: Fade::default(),
      watch: None,
      hosted_close: false,
      visible,
      shown: Fade::at(if visible { 1.0 } else { 0.0 }),
      radius,
      caps: RefCell::default(),
      capture: RefCell::default(),
    }
  }
}

struct Animation {
  landing_presented: bool,
  detail_from: f32,
  from: f32,
  to: f32,
  /// Start time in `timing::now()` seconds, set by the first tick so that
  /// time spent showing the window doesn't eat into the animation.
  start: Option<f64>,
  duration: f64,
  stats: Stats,
}

/// Per-animation diagnostics, logged when it ends.
#[derive(Default)]
struct Stats {
  ticks: u32,
  busy: Duration,
  /// Refreshes that passed between consecutive ticks without one of ours.
  skipped: u64,
  /// When the first and latest ticks were shown, in `timing::now()` seconds.
  first_shown: Option<f64>,
  last_shown: Option<f64>,
}

/// GPU resources; rebuilt together if the device is lost.
struct Scene {
  gfx: Gfx,
  _target: IDCompositionTarget,
  _ui_target: IDCompositionTarget,
  sharp: IDCompositionVisual3,
  tray_cover: IDCompositionVisual3,
  blurred: IDCompositionVisual3,
  cards: IDCompositionVisual3,
  search: IDCompositionVisual3,
  /// Root of what's drawn above the thumbnails, in the window above the
  /// overlay: captured previews and corner caps.
  _top_target: IDCompositionTarget,
  top: IDCompositionVisual3,
  /// For captured previews; `None` if capture isn't available.
  capturer: Option<capture::Capturer>,
  backdrop: Option<Backdrop>,
  /// The format for card titles and the DPI it was made for, kept between
  /// cards and shows.
  card_format: RefCell<Option<(u32, IDWriteTextFormat)>>,
}

impl Scene {
  fn card_format(&self, dpi: u32) -> Result<IDWriteTextFormat> {
    let mut cached = self.card_format.borrow_mut();
    if let Some((_, format)) = cached.as_ref().filter(|(made_for, _)| *made_for == dpi) {
      return Ok(format.clone());
    }
    let format = self.gfx.text_format(scale(dpi, 14) as f32)?;
    *cached = Some((dpi, format.clone()));
    Ok(format)
  }
}

/// The search box: its surface (larger than the pill, for its shadow), and
/// the pill's place and size in client coordinates.
struct SearchBox {
  surface: IDCompositionSurface,
  left: f32,
  top: f32,
  width: f32,
  height: f32,
  /// Room around the pill for its shadow.
  margin: f32,
  /// How far the text is scrolled left to keep the caret in view.
  scroll: Cell<f32>,
  shadow: Option<ID2D1Bitmap1>,
  /// Colour of the focus underline.
  accent: D2D1_COLOR_F,
  /// Colours for the current Windows theme, light or dark.
  colors: SearchColors,
  /// Formats for the text, the search glyph and the clear button's glyph,
  /// made once per show rather than each time the box is redrawn.
  text_format: IDWriteTextFormat,
  glyph_format: IDWriteTextFormat,
  clear_format: IDWriteTextFormat,
}

struct Overlay {
  hwnd: HWND,
  ui_hwnd: HWND,
  stack: Stack,
  /// The overlay's rect on screen, to which client coordinates are relative:
  /// the monitor, or its work area if the taskbar stays visible.
  origin: Rect,
  detail_alpha: f32,
  dirty_stack: bool,
  detail_hooks: Vec<HWINEVENTHOOK>,
  scene: Option<Scene>,
  slots: Vec<Slot>,
  /// 0 = closed (windows at their real positions), 1 = fully open.
  openness: f32,
  animation: Option<Animation>,
  animate: bool,
  /// Ignore overview input during an activation handoff or external dismissal.
  handing_off: bool,
  /// Closing behind a window that took the foreground on its own.
  yielding_focus: bool,
  /// Window to give the foreground once the overlay has closed.
  pending_focus: Option<(HWND, u32)>,
  /// Window selected with the keyboard; `None` means the search box has
  /// focus. Lifted, like the hovered window.
  highlight: Option<HWND>,
  /// Window under the mouse, lifted. Doesn't affect keyboard focus.
  hovered: Option<HWND>,
  /// Whether a WM_MOUSELEAVE has been requested.
  tracking_leave: bool,
  /// Last cursor position seen, so only real moves change the hover.
  last_cursor: POINT,
  /// Layout area and gap, kept to re-lay out after a window closes.
  area: Rect,
  gap: i32,
  /// Progress, 0..1, from each slot's `prev_to` to its `to`.
  relayout: Fade,
  /// Filter typed while open, and the first half of a surrogate pair.
  field: Field,
  high_surrogate: Option<u16>,
  search: Option<SearchBox>,
  /// Window just above the overlay, for what must be drawn over DWM
  /// thumbnails: captured previews and the thumbnails' corner caps.
  top_hwnd: HWND,
  /// Where the backdrop is drawn, in client coordinates.
  backdrop_offset: (f32, f32),
  /// Whether the blinking caret is currently shown.
  caret_on: bool,
  /// Which part of the search box the mouse is over.
  search_hover: SearchHit,
  /// Set while the mouse button is held after pressing in the search box,
  /// to select text by dragging.
  dragging: bool,
  /// How previews are drawn this time the overview is open.
  previews: Previews,
  /// Captures being started on the worker thread, and when that began and
  /// for how many windows, to log how long it took.
  capture_rx: Option<capture::Startup>,
  capture_start: Option<(Instant, usize)>,
  /// On an animated fresh open, the live thumbnails carry the movement.
  /// Start WGC only once we commit the settled grid.
  defer_captures: bool,
  /// Group readiness gate; individual captures still wait for safe stacking.
  capture_began: Option<Instant>,
  captures_live: Cell<bool>,
  /// Captures being started for windows that appeared while open.
  late_capture_rx: Vec<capture::Startup>,
  /// Watching every window while open, for ones appearing and closing; and
  /// windows that appeared, waiting to be checked. See `watch_windows`.
  window_hooks: Vec<HWINEVENTHOOK>,
  pending_windows: Vec<(HWND, Instant)>,
  /// Whether minimized windows are shown, this time the overview is open.
  include_minimized: bool,
  /// Whether the handover timer is set; see `HANDOVER_TIMER`.
  handover_pending: Cell<bool>,
}

thread_local! {
  static OVERLAY: RefCell<Option<Overlay>> = const { RefCell::new(None) };
  /// The overlay window, readable while `OVERLAY` is borrowed.
  static OVERLAY_HWND: Cell<HWND> = const { Cell::new(HWND(std::ptr::null_mut())) };
  /// Window events that arrived while vista was busy; see `win_event`.
  static PENDING_EVENTS: RefCell<Vec<(HWINEVENTHOOK, u32, HWND)>> =
    const { RefCell::new(Vec::new()) };
  /// Captures of removed windows, stopped once vista is done with the
  /// overlay's state, since stopping one can process messages.
  static DEFERRED_CAPTURES: RefCell<Vec<capture::Capture>> = const { RefCell::new(Vec::new()) };
}

fn with<R>(f: impl FnOnce(&mut Overlay) -> R) -> R {
  OVERLAY.with_borrow_mut(|o| f(o.as_mut().expect("overlay created")))
}

fn scale(dpi: u32, px: i32) -> i32 {
  px * dpi as i32 / 96
}

fn ease_out_cubic(t: f32) -> f32 {
  1.0 - (1.0 - t).powi(3)
}

/// A visual's transform: scaled by `s` with its top-left at (`left`, `top`).
fn scaled_at(s: f32, left: f32, top: f32) -> Matrix4x4 {
  Matrix4x4 {
    m11: s,
    m22: s,
    m33: 1.0,
    m44: 1.0,
    m41: left,
    m42: top,
    ..Default::default()
  }
}

pub fn create() -> Result<()> {
  unsafe {
    let instance = GetModuleHandleW(None)?;
    let class = w!("vista.overlay");
    let wc = WNDCLASSW {
      lpfnWndProc: Some(wndproc),
      // For double-click to select a word in the search box.
      style: CS_DBLCLKS,
      hInstance: instance.into(),
      lpszClassName: class,
      hCursor: LoadCursorW(None, IDC_ARROW)?,
      ..Default::default()
    };
    if RegisterClassW(&wc) == 0 {
      return Err(windows::core::Error::from_thread());
    }
    let hwnd = CreateWindowExW(
      WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
      class,
      w!("Vista overview"),
      WS_POPUP,
      0,
      0,
      0,
      0,
      None,
      None,
      Some(instance.into()),
      None,
    )?;
    // For what must be drawn over DWM thumbnails, which cover all of the
    // overlay's own content: captured previews (capture.rs) and corner caps
    // (corners.rs). Owned by the overlay so it stays just above it, and
    // transparent to the mouse.
    let top_class = w!("vista.top");
    let wc = WNDCLASSW {
      lpfnWndProc: Some(top_wndproc),
      hInstance: instance.into(),
      lpszClassName: top_class,
      ..Default::default()
    };
    if RegisterClassW(&wc) == 0 {
      return Err(windows::core::Error::from_thread());
    }
    let ui_hwnd = CreateWindowExW(
      WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
      top_class,
      w!("Vista window stack"),
      WS_POPUP,
      0,
      0,
      0,
      0,
      Some(hwnd),
      None,
      Some(instance.into()),
      None,
    )?;
    let top_hwnd = CreateWindowExW(
      WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
      top_class,
      w!("Vista previews"),
      WS_POPUP,
      0,
      0,
      0,
      0,
      Some(ui_hwnd),
      None,
      Some(instance.into()),
      None,
    )?;
    OVERLAY_HWND.set(hwnd);
    // Otherwise Explorer treats the overview as a fullscreen app: automatic
    // Do Not Disturb and fullscreen styling can change the clock/bell layout.
    for layer in [hwnd, ui_hwnd, top_hwnd] {
      SetPropW(layer, w!("NonRudeHWND"), Some(HANDLE(1 as _)))?;
    }
    OVERLAY.set(Some(Overlay {
      hwnd,
      ui_hwnd,
      stack: Stack::default(),
      origin: Rect::default(),
      detail_alpha: 0.0,
      dirty_stack: false,
      detail_hooks: Vec::new(),
      top_hwnd,
      backdrop_offset: (0.0, 0.0),
      caret_on: true,
      search_hover: SearchHit::Outside,
      dragging: false,
      previews: Previews::default(),
      capture_rx: None,
      capture_start: None,
      defer_captures: false,
      capture_began: None,
      captures_live: Cell::new(false),
      late_capture_rx: Vec::new(),
      window_hooks: Vec::new(),
      pending_windows: Vec::new(),
      include_minimized: true,
      handover_pending: Cell::new(false),
      scene: None,
      slots: Vec::new(),
      openness: 0.0,
      animation: None,
      animate: true,
      handing_off: false,
      yielding_focus: false,
      pending_focus: None,
      highlight: None,
      hovered: None,
      tracking_leave: false,
      last_cursor: POINT::default(),
      area: Rect::default(),
      gap: 0,
      relayout: Fade::at(1.0),
      field: Field::default(),
      high_surrogate: None,
      search: None,
    }));
  }
  Ok(())
}

fn build_scene(hwnd: HWND, ui_hwnd: HWND, top_hwnd: HWND) -> Result<Scene> {
  let gfx = Gfx::new()?;
  let target = gfx.target(hwnd)?;
  let root = gfx.visual()?;
  let sharp = gfx.visual()?;
  let tray_cover = gfx.visual()?;
  let blurred = gfx.visual()?;
  let cards = gfx.visual()?;
  let search = gfx.visual()?;
  let ui_target = gfx.target(ui_hwnd)?;
  let ui = gfx.visual()?;
  let top_target = gfx.target(top_hwnd)?;
  let top = gfx.visual()?;
  unsafe {
    root.AddVisual(&sharp, true, None)?;
    root.AddVisual(&tray_cover, true, &sharp)?;
    root.AddVisual(&blurred, true, &tray_cover)?;
    ui.AddVisual(&cards, true, None)?;
    ui.AddVisual(&search, true, &cards)?;
    ui_target.SetRoot(&ui)?;
    target.SetRoot(&root)?;
    top_target.SetRoot(&top)?;
  }
  let capturer = capture::Capturer::new(&gfx);
  Ok(Scene {
    gfx,
    _target: target,
    _ui_target: ui_target,
    sharp,
    tray_cover,
    blurred,
    cards,
    search,
    _top_target: top_target,
    top,
    capturer,
    backdrop: None,
    card_format: RefCell::default(),
  })
}

/// Returns a working scene, rebuilding it if the GPU device was lost.
fn ensure_scene(o: &mut Overlay) -> Result<&mut Scene> {
  if o.scene.as_ref().is_some_and(|s| !s.gfx.is_valid()) {
    log!("GPU device lost, rebuilding");
    // The old target must go before a new one is created for the window.
    o.scene = None;
  }
  if o.scene.is_none() {
    o.scene = Some(build_scene(o.hwnd, o.ui_hwnd, o.top_hwnd)?);
  }
  Ok(o.scene.as_mut().unwrap())
}

fn update_backdrop(scene: &mut Scene, monitor: Rect, dpi: u32) -> Result<()> {
  let virtual_screen = unsafe {
    let left = GetSystemMetrics(SM_XVIRTUALSCREEN);
    let top = GetSystemMetrics(SM_YVIRTUALSCREEN);
    Rect {
      left,
      top,
      right: left + GetSystemMetrics(SM_CXVIRTUALSCREEN),
      bottom: top + GetSystemMetrics(SM_CYVIRTUALSCREEN),
    }
  };
  let source = wallpaper::current(monitor, virtual_screen, dpi);
  if scene.backdrop.as_ref().is_some_and(|b| b.source == source) {
    return Ok(());
  }
  let backdrop = wallpaper::render(&scene.gfx, source)?;
  unsafe {
    scene.sharp.SetContent(&backdrop.sharp)?;
    scene.tray_cover.SetContent(&backdrop.sharp)?;
    scene.blurred.SetContent(&backdrop.blurred)?;
  }
  scene.backdrop = Some(backdrop);
  Ok(())
}

/// Renders the backdrop ahead of time so the next show doesn't wait for it.
/// Does nothing while the overlay is up; the next show checks anyway.
pub fn prepare_backdrop() {
  if is_visible() {
    return;
  }
  let monitor = enumerate::primary_monitor().rect;
  let result = with(|o| {
    let dpi = unsafe { GetDpiForWindow(o.hwnd) };
    let scene = ensure_scene(o)?;
    update_backdrop(scene, monitor, dpi)
  });
  if let Err(e) = result {
    log!("preparing backdrop failed: {e}");
  }
}

pub fn is_visible() -> bool {
  unsafe { IsWindowVisible(with(|o| o.hwnd)).as_bool() }
}

/// Open, or opening.
pub fn is_open() -> bool {
  is_visible() && with(|o| o.animation.as_ref().is_none_or(|a| a.to > 0.5))
}

/// Whether the overview is on its way out, closing or handing off to a
/// window, and so no longer takes input.
fn leaving(o: &Overlay) -> bool {
  o.handing_off || o.animation.as_ref().is_some_and(|a| a.to < 0.5)
}

pub fn is_animating() -> bool {
  with(|o| {
    o.animation.is_some()
      || !o.relayout.done()
      || o.slots.iter().any(|s| !s.lift.done() || !s.shown.done())
  })
}

fn card_icon_size(dpi: u32, card: RectF) -> i32 {
  scale(dpi, 64)
    .min(card.height as i32 / 3)
    .min(card.width as i32 / 2)
    .max(1)
}

fn draw_card_frame(dc: &ID2D1DeviceContext, dpi: u32, size: RectF) -> Result<()> {
  let (w, h) = (size.width, size.height);
  let d = |px: i32| scale(dpi, px) as f32;
  unsafe {
    dc.Clear(None);
    let fill = dc.CreateSolidColorBrush(&gfx::color(48, 48, 54, 1.0), None)?;
    let border = dc.CreateSolidColorBrush(&gfx::color(72, 72, 80, 1.0), None)?;
    let stroke = d(1).max(1.0);
    let card = D2D1_ROUNDED_RECT {
      rect: gfx::rect_f(
        stroke / 2.0,
        stroke / 2.0,
        w - stroke / 2.0,
        h - stroke / 2.0,
      ),
      radiusX: d(CARD_RADIUS),
      radiusY: d(CARD_RADIUS),
    };
    dc.FillRoundedRectangle(&card, &fill);
    dc.DrawRoundedRectangle(&card, &border, stroke, None);
  }
  Ok(())
}

/// The card's icon and title, on a transparent background.
fn draw_card_face(
  gfx: &Gfx,
  dc: &ID2D1DeviceContext,
  dpi: u32,
  window: &WindowInfo,
  size: RectF,
  text_format: &IDWriteTextFormat,
) -> Result<()> {
  let (w, h) = (size.width, size.height);
  let d = |px: i32| scale(dpi, px) as f32;
  unsafe {
    dc.Clear(None);
    let text = dc.CreateSolidColorBrush(&gfx::color(230, 230, 235, 1.0), None)?;
    let text_h = d(24);
    let gap = d(8);
    let icon_size = card_icon_size(dpi, size);
    let top = ((h - (icon_size as f32 + gap + text_h)) / 2.0).round();
    if let Some(icon) = icon::load(window.hwnd, icon_size) {
      let bitmap = gfx.bitmap_from_pixels(icon.size, icon.size, &icon.pixels)?;
      let left = ((w - icon.size as f32) / 2.0).round();
      dc.DrawBitmap(
        &bitmap,
        Some(&gfx::rect_f(
          left,
          top,
          left + icon.size as f32,
          top + icon.size as f32,
        )),
        1.0,
        D2D1_INTERPOLATION_MODE_LINEAR,
        None,
        None,
      );
    }

    let title: Vec<u16> = window.title.encode_utf16().collect();
    let text_top = top + icon_size as f32 + gap;
    dc.DrawText(
      &title,
      text_format,
      &gfx::rect_f(d(8), text_top, w - d(8), text_top + text_h),
      &text,
      D2D1_DRAW_TEXT_OPTIONS_NONE,
      DWRITE_MEASURING_MODE_NATURAL,
    );
  }
  Ok(())
}

/// Draws a card's background and its icon and title at `size`, so both are
/// sharp when shown at that size.
fn card_surfaces(
  scene: &Scene,
  dpi: u32,
  window: &WindowInfo,
  size: RectF,
) -> Result<(IDCompositionSurface, IDCompositionSurface)> {
  let gfx = &scene.gfx;
  let frame = gfx.surface(size.width as i32, size.height as i32)?;
  gfx.draw(&frame, |dc| draw_card_frame(dc, dpi, size))?;
  let face = gfx.surface(size.width as i32, size.height as i32)?;
  let text_format = scene.card_format(dpi)?;
  gfx.draw(&face, |dc| {
    draw_card_face(gfx, dc, dpi, window, size, &text_format)
  })?;
  Ok((frame, face))
}

fn make_card(scene: &Scene, dpi: u32, window: &WindowInfo, to: RectF) -> Result<Content> {
  let (frame_surface, face_surface) = card_surfaces(scene, dpi, window, to)?;
  let frame = scene.gfx.visual()?;
  let face = scene.gfx.visual()?;
  unsafe {
    frame.SetContent(&frame_surface)?;
    face.SetContent(&face_surface)?;
    // On top of the other cards: with no reference visual, insertAbove =
    // false means above all siblings (true would mean below them).
    scene.cards.AddVisual(&frame, false, None)?;
    scene.cards.AddVisual(&face, true, &frame)?;
  }
  Ok(Content::Card(Card {
    frame,
    face,
    drawn_width: to.width,
  }))
}

/// Text area of the search box, and the caret and selection positions within
/// the text, all in pixels.
struct SearchText {
  layout: IDWriteTextLayout,
  caret: f32,
  selection: (f32, f32),
  /// Top and bottom of the line of text.
  line: (f32, f32),
}

fn search_text(gfx: &Gfx, sb: &SearchBox, field: &Field) -> Result<SearchText> {
  unsafe {
    let units: Vec<u16> = if field.is_empty() {
      SEARCH_PLACEHOLDER.encode_utf16().collect()
    } else {
      field.units().to_vec()
    };
    // Wide enough that the text is never trimmed; it scrolls instead.
    let layout = gfx
      .dwrite
      .CreateTextLayout(&units, &sb.text_format, 100_000.0, sb.height)?;
    let hit = |pos: usize| -> Result<(f32, DWRITE_HIT_TEST_METRICS)> {
      let (mut x, mut y) = (0.0, 0.0);
      let mut metrics = DWRITE_HIT_TEST_METRICS::default();
      layout.HitTestTextPosition(pos as u32, false, &mut x, &mut y, &mut metrics)?;
      Ok((x, metrics))
    };
    let x_at = |pos: usize| -> Result<f32> { Ok(hit(pos)?.0) };
    let (_, first) = hit(0)?;
    let line = (first.top, first.top + first.height);
    let (caret, selection) = if field.is_empty() {
      (0.0, (0.0, 0.0))
    } else {
      let (start, end) = field.selection();
      (x_at(field.caret())?, (x_at(start)?, x_at(end)?))
    };
    Ok(SearchText {
      layout,
      caret,
      selection,
      line,
    })
  }
}

/// Which part of the search box the mouse is over.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SearchHit {
  Outside,
  Box,
  Clear,
}

/// The clear button's rect, in pill coordinates.
fn clear_button(dpi: u32, w: f32, h: f32) -> RectF {
  let size = scale(dpi, CLEAR_BUTTON) as f32;
  RectF {
    left: w - scale(dpi, 8) as f32 - size,
    top: (h - size) / 2.0,
    width: size,
    height: size,
  }
}

/// Which part of the search box is at a point in client coordinates.
fn search_hit(o: &Overlay, x: f32, y: f32) -> SearchHit {
  let Some(sb) = &o.search else {
    return SearchHit::Outside;
  };
  let (px, py) = (x - sb.left, y - sb.top);
  if px < 0.0 || py < 0.0 || px >= sb.width || py >= sb.height {
    return SearchHit::Outside;
  }
  let dpi = unsafe { GetDpiForWindow(o.hwnd) };
  let b = clear_button(dpi, sb.width, sb.height);
  let on_clear = px >= b.left && px < b.left + b.width && py >= b.top && py < b.top + b.height;
  if on_clear && !o.field.is_empty() {
    SearchHit::Clear
  } else {
    SearchHit::Box
  }
}

/// Where the search box's text starts, after the search glyph, in pill
/// coordinates.
fn search_text_left(dpi: u32) -> f32 {
  (scale(dpi, SEARCH_PADDING) + scale(dpi, SEARCH_FONT) + scale(dpi, 10)) as f32
}

/// The text position (a UTF-16 offset) nearest client x-coordinate `x` in
/// the search box, as clicking there would put the caret.
fn search_pos_at(o: &Overlay, x: f32) -> usize {
  let (Some(scene), Some(sb)) = (&o.scene, &o.search) else {
    return 0;
  };
  if o.field.is_empty() {
    return 0;
  }
  let dpi = unsafe { GetDpiForWindow(o.hwnd) };
  let local = x - sb.left - search_text_left(dpi) + sb.scroll.get();
  let Ok(st) = search_text(&scene.gfx, sb, &o.field) else {
    return o.field.caret();
  };
  let mut trailing = BOOL(0);
  let mut inside = BOOL(0);
  let mut metrics = DWRITE_HIT_TEST_METRICS::default();
  let hit = unsafe {
    st.layout.HitTestPoint(
      local,
      sb.height / 2.0,
      &mut trailing,
      &mut inside,
      &mut metrics,
    )
  };
  if hit.is_err() {
    return o.field.caret();
  }
  // A hit on a character's right half puts the caret after it.
  metrics.textPosition as usize
    + if trailing.as_bool() {
      metrics.length as usize
    } else {
      0
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_search_box(
  gfx: &Gfx,
  dc: &ID2D1DeviceContext,
  dpi: u32,
  sb: &SearchBox,
  field: &Field,
  focused: bool,
  caret_on: bool,
  hover: SearchHit,
) -> Result<()> {
  let (w, h) = (sb.width, sb.height);
  let d = |px: i32| scale(dpi, px) as f32;
  unsafe {
    dc.Clear(None);
    // The shadow surrounds the pill, so the surface is larger by a margin
    // on every side; everything else is drawn relative to the pill.
    if let Some(shadow) = &sb.shadow {
      dc.DrawBitmap(
        shadow,
        None,
        1.0,
        D2D1_INTERPOLATION_MODE_LINEAR,
        None,
        None,
      );
    }
    let mut base = Matrix3x2::default();
    dc.GetTransform(&mut base);
    dc.SetTransform(&(Matrix3x2::translation(sb.margin, sb.margin) * base));

    // A little lighter (or in light mode, whiter) when hovered.
    let c = &sb.colors;
    let fill = if hover == SearchHit::Outside {
      c.fill
    } else {
      c.fill_hover
    };
    let fill = dc.CreateSolidColorBrush(&fill, None)?;
    let text = dc.CreateSolidColorBrush(&c.text, None)?;
    let caret = dc.CreateSolidColorBrush(&c.caret, None)?;
    let dim = dc.CreateSolidColorBrush(&c.icon, None)?;
    let placeholder = dc.CreateSolidColorBrush(&c.placeholder, None)?;
    let selected = dc.CreateSolidColorBrush(&c.selection, None)?;
    // Fluent's elevation border.
    let stops = [
      D2D1_GRADIENT_STOP {
        position: 0.0,
        color: c.border_top,
      },
      D2D1_GRADIENT_STOP {
        position: 1.0,
        color: c.border_bottom,
      },
    ];
    let stops = dc.CreateGradientStopCollection(
      &stops,
      D2D1_COLOR_SPACE_SRGB,
      D2D1_COLOR_SPACE_SRGB,
      D2D1_BUFFER_PRECISION_8BPC_UNORM_SRGB,
      D2D1_EXTEND_MODE_CLAMP,
      D2D1_COLOR_INTERPOLATION_MODE_STRAIGHT,
    )?;
    let border = dc.CreateLinearGradientBrush(
      &D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
        startPoint: Vector2 { x: 0.0, y: 0.0 },
        endPoint: Vector2 { x: 0.0, y: h },
      },
      None,
      &stops,
    )?;
    let stroke = d(1).max(1.0);
    let pill = D2D1_ROUNDED_RECT {
      rect: gfx::rect_f(
        stroke / 2.0,
        stroke / 2.0,
        w - stroke / 2.0,
        h - stroke / 2.0,
      ),
      radiusX: h / 2.0,
      radiusY: h / 2.0,
    };
    dc.FillRoundedRectangle(&pill, &fill);
    dc.DrawRoundedRectangle(&pill, &border, stroke, None);

    // Focused: an accent line along the bottom, following the pill's curve
    // (the pill filled in the accent colour, clipped to its bottom edge).
    if focused {
      let accent = dc.CreateSolidColorBrush(&sb.accent, None)?;
      dc.PushAxisAlignedClip(
        &gfx::rect_f(0.0, h - d(2), w, h),
        D2D1_ANTIALIAS_MODE_ALIASED,
      );
      dc.FillRoundedRectangle(
        &D2D1_ROUNDED_RECT {
          rect: gfx::rect_f(0.0, 0.0, w, h),
          radiusX: h / 2.0,
          radiusY: h / 2.0,
        },
        &accent,
      );
      dc.PopAxisAlignedClip();
    }

    // The content sits a little high, as in WinUI's TextBox, so it looks
    // centred above the focus accent line rather than the whole pill.
    let dy = -d(1);

    // Search glyph on the left.
    let pad = d(SEARCH_PADDING);
    let glyph_size = d(SEARCH_FONT);
    dc.DrawText(
      &[0xE721],
      &sb.glyph_format,
      // Nudged down: the glyph sits high in its font's line box.
      &gfx::rect_f(pad, d(1) + dy, pad + glyph_size, h + d(1) + dy),
      &dim,
      D2D1_DRAW_TEXT_OPTIONS_NONE,
      DWRITE_MEASURING_MODE_NATURAL,
    );

    // Clear button on the right, while there's text.
    let button = clear_button(dpi, w, h);
    let right = if field.is_empty() {
      w - pad
    } else {
      if hover == SearchHit::Clear {
        let hot = dc.CreateSolidColorBrush(&c.clear_hover, None)?;
        dc.FillRoundedRectangle(
          &D2D1_ROUNDED_RECT {
            rect: gfx::rect_f(
              button.left,
              button.top,
              button.left + button.width,
              button.top + button.height,
            ),
            radiusX: button.width / 2.0,
            radiusY: button.height / 2.0,
          },
          &hot,
        );
      }
      dc.DrawText(
        &[0xE711],
        &sb.clear_format,
        &gfx::rect_f(
          button.left,
          button.top,
          button.left + button.width,
          button.top + button.height,
        ),
        &dim,
        D2D1_DRAW_TEXT_OPTIONS_NONE,
        DWRITE_MEASURING_MODE_NATURAL,
      );
      button.left - d(4)
    };

    let left = search_text_left(dpi);
    let caret_w = stroke;
    let avail = right - left - caret_w;
    let st = search_text(gfx, sb, field)?;
    let mut metrics = DWRITE_TEXT_METRICS::default();
    st.layout.GetMetrics(&mut metrics)?;
    let text_w = if field.is_empty() {
      0.0
    } else {
      metrics.widthIncludingTrailingWhitespace
    };
    // Scroll just enough to keep the caret in view, and no further than
    // the end of the text.
    let scroll = &sb.scroll;
    let mut s = scroll.get();
    s = s.min(st.caret).max(st.caret - avail);
    s = s.min((text_w - avail).max(0.0)).max(0.0);
    scroll.set(s);
    let x = left - s;

    dc.PushAxisAlignedClip(
      &gfx::rect_f(left, 0.0, right, h),
      D2D1_ANTIALIAS_MODE_ALIASED,
    );
    let (sel_start, sel_end) = st.selection;
    let (line_top, line_bottom) = (st.line.0 + dy, st.line.1 + dy);
    if focused && sel_end > sel_start {
      dc.FillRectangle(
        &gfx::rect_f(x + sel_start, line_top, x + sel_end, line_bottom),
        &selected,
      );
    }
    let (text_x, brush) = if field.is_empty() {
      (x + d(PLACEHOLDER_GAP), &placeholder)
    } else {
      (x, &text)
    };
    dc.DrawTextLayout(
      Vector2 { x: text_x, y: dy },
      &st.layout,
      brush,
      D2D1_DRAW_TEXT_OPTIONS_NONE,
    );
    if focused && caret_on {
      let caret_x = (x + st.caret).round();
      dc.FillRectangle(
        &gfx::rect_f(
          caret_x,
          line_top.round(),
          caret_x + caret_w,
          line_bottom.round(),
        ),
        &caret,
      );
    }
    dc.PopAxisAlignedClip();
    dc.SetTransform(&base);
  }
  Ok(())
}

/// Redraws the search box for the current text, focus and hover.
fn draw_search(o: &Overlay) {
  let (Some(scene), Some(search)) = (&o.scene, &o.search) else {
    return;
  };
  let dpi = unsafe { GetDpiForWindow(o.hwnd) };
  let result = scene.gfx.draw(&search.surface, |dc| {
    draw_search_box(
      &scene.gfx,
      dc,
      dpi,
      search,
      &o.field,
      o.highlight.is_none(),
      o.caret_on,
      o.search_hover,
    )
  });
  if let Err(e) = result {
    log!("drawing search box failed: {e}");
  }
}

/// Redraws the search box and shows the result, for changes that move
/// nothing else.
fn refresh_search(o: &Overlay) {
  draw_search(o);
  if let Some(scene) = &o.scene {
    unsafe {
      let _ = scene.gfx.dcomp.Commit();
    }
  }
}

/// Shows the caret and restarts its blink, as after typing or moving it.
fn reset_blink(o: &mut Overlay) {
  o.caret_on = true;
  let blink = unsafe { GetCaretBlinkTime() };
  // INFINITE (and 0) mean the user has turned blinking off.
  if blink != 0 && blink != u32::MAX {
    unsafe {
      SetTimer(Some(o.hwnd), CARET_TIMER, blink, None);
    }
  }
}

/// The caret blink timer: toggles the caret while the box has focus.
fn on_blink() {
  with(|o| {
    if o.highlight.is_some() || o.search.is_none() {
      return;
    }
    o.caret_on = !o.caret_on;
    refresh_search(o);
  });
}

/// Creates the search box's surface for a pill at `rect`, in client
/// coordinates, with room around it for its shadow.
fn setup_search(o: &mut Overlay, rect: RectF) -> Result<()> {
  let Some(scene) = &o.scene else {
    return Ok(());
  };
  let dpi = unsafe { GetDpiForWindow(o.hwnd) };
  let d = |px: i32| scale(dpi, px) as f32;
  let text_format = scene
    .gfx
    .text_format_in(SEARCH_FONT_FAMILY, d(SEARCH_FONT))?;
  unsafe { text_format.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING)? };
  let icons = w!("Segoe Fluent Icons");
  let glyph_format = scene.gfx.text_format_in(icons, d(SEARCH_FONT))?;
  let clear_format = scene.gfx.text_format_in(icons, d(10))?;
  let margin = d(SEARCH_SHADOW_MARGIN);
  let size = (
    (rect.width + 2.0 * margin) as i32,
    (rect.height + 2.0 * margin) as i32,
  );
  let surface = scene.gfx.surface(size.0, size.1)?;
  unsafe {
    scene.search.SetContent(&surface)?;
    scene.search.SetOffsetX2(rect.left - margin)?;
    scene.search.SetOffsetY2(rect.top - margin)?;
  }
  let shadow = search_shadow(&scene.gfx, dpi, size, margin, rect)
    .inspect_err(|e| log!("search box shadow failed: {e}"))
    .ok();
  // Read each time the overview opens, so theme and accent changes apply.
  let light = light_theme();
  o.search = Some(SearchBox {
    surface,
    left: rect.left,
    top: rect.top,
    width: rect.width,
    height: rect.height,
    margin,
    scroll: Cell::new(0.0),
    shadow,
    accent: accent_color(light),
    colors: SearchColors::new(light),
    text_format,
    glyph_format,
    clear_format,
  });
  draw_search(o);
  Ok(())
}

/// A soft shadow below the pill, drawn once per show: the pill's shape
/// blurred and moved down a little, with the pill itself cut out so the
/// translucent fill doesn't darken.
fn search_shadow(
  gfx: &Gfx,
  dpi: u32,
  size: (i32, i32),
  margin: f32,
  rect: RectF,
) -> Result<ID2D1Bitmap1> {
  let pill = D2D1_ROUNDED_RECT {
    rect: gfx::rect_f(margin, margin, margin + rect.width, margin + rect.height),
    radiusX: rect.height / 2.0,
    radiusY: rect.height / 2.0,
  };
  let shape = gfx.target_bitmap(size.0, size.1)?;
  let shadow = gfx.target_bitmap(size.0, size.1)?;
  gfx.draw_to(&shape, |dc| unsafe {
    dc.Clear(None);
    let black = dc.CreateSolidColorBrush(&gfx::color(0, 0, 0, 1.0), None)?;
    dc.FillRoundedRectangle(&pill, &black);
    Ok(())
  })?;
  gfx.draw_to(&shadow, |dc| unsafe {
    dc.Clear(None);
    let effect = dc.CreateEffect(&CLSID_D2D1Shadow)?;
    effect.SetInput(0, &shape, true);
    let sigma = SEARCH_SHADOW_BLUR * dpi as f32 / 96.0;
    effect.SetValue(
      D2D1_SHADOW_PROP_BLUR_STANDARD_DEVIATION.0 as u32,
      D2D1_PROPERTY_TYPE_FLOAT,
      &sigma.to_le_bytes(),
    )?;
    let colour: Vec<u8> = [0.0f32, 0.0, 0.0, SEARCH_SHADOW_OPACITY]
      .iter()
      .flat_map(|c| c.to_le_bytes())
      .collect();
    effect.SetValue(
      D2D1_SHADOW_PROP_COLOR.0 as u32,
      D2D1_PROPERTY_TYPE_VECTOR4,
      &colour,
    )?;
    let offset = Vector2 {
      x: 0.0,
      y: scale(dpi, SEARCH_SHADOW_OFFSET) as f32,
    };
    dc.DrawImage(
      &effect.GetOutput()?,
      Some(&offset),
      None,
      D2D1_INTERPOLATION_MODE_LINEAR,
      D2D1_COMPOSITE_MODE_SOURCE_OVER,
    );
    // Cut the pill out of its shadow. The brush is made first so that
    // nothing can fail while the blend mode is changed.
    let clear = dc.CreateSolidColorBrush(&gfx::color(0, 0, 0, 0.0), None)?;
    dc.SetPrimitiveBlend(D2D1_PRIMITIVE_BLEND_COPY);
    dc.FillRoundedRectangle(&pill, &clear);
    dc.SetPrimitiveBlend(D2D1_PRIMITIVE_BLEND_SOURCE_OVER);
    Ok(())
  })?;
  Ok(shadow)
}

/// The Windows accent colour, in the shade Windows 11 uses for accents in
/// the current theme (a lighter one in dark mode, a darker one in light
/// mode), or its default blue if it can't be read.
fn accent_color(light: bool) -> D2D1_COLOR_F {
  // AccentPalette holds eight RGBA shades, lightest first; dark mode uses
  // the second, light mode the fifth.
  let mut palette = [0u8; 32];
  let mut len = palette.len() as u32;
  let ok = unsafe {
    RegGetValueW(
      HKEY_CURRENT_USER,
      w!("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Accent"),
      w!("AccentPalette"),
      RRF_RT_REG_BINARY,
      None,
      Some(palette.as_mut_ptr() as _),
      Some(&mut len),
    )
  };
  let shade = if light { 4 } else { 1 };
  if ok.is_ok() && len as usize >= (shade + 1) * 4 {
    let c = &palette[shade * 4..];
    gfx::color(c[0], c[1], c[2], 1.0)
  } else if light {
    gfx::color(0x00, 0x5F, 0xB8, 1.0)
  } else {
    gfx::color(0x60, 0xCD, 0xFF, 1.0)
  }
}

/// Whether Windows is set to light mode for apps.
fn light_theme() -> bool {
  let mut value = 0u32;
  let mut len = size_of::<u32>() as u32;
  let ok = unsafe {
    RegGetValueW(
      HKEY_CURRENT_USER,
      w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
      w!("AppsUseLightTheme"),
      RRF_RT_REG_DWORD,
      None,
      Some(&mut value as *mut u32 as _),
      Some(&mut len),
    )
  };
  ok.is_ok() && value != 0
}

/// The search box's colours for a theme.
struct SearchColors {
  fill: D2D1_COLOR_F,
  fill_hover: D2D1_COLOR_F,
  text: D2D1_COLOR_F,
  caret: D2D1_COLOR_F,
  /// The search glyph and clear button.
  icon: D2D1_COLOR_F,
  placeholder: D2D1_COLOR_F,
  selection: D2D1_COLOR_F,
  /// Fluent's elevation border runs from one colour at the top to another
  /// at the bottom: lighter on top in dark mode, darker below in light.
  border_top: D2D1_COLOR_F,
  border_bottom: D2D1_COLOR_F,
  clear_hover: D2D1_COLOR_F,
}

impl SearchColors {
  fn new(light: bool) -> Self {
    let white = |a| gfx::color(255, 255, 255, a);
    let black = |a| gfx::color(0, 0, 0, a);
    if light {
      SearchColors {
        fill: white(0.7),
        fill_hover: white(0.85),
        text: black(0.9),
        caret: black(0.75),
        icon: black(0.6),
        placeholder: black(0.45),
        selection: gfx::color(0, 120, 212, 0.3),
        border_top: black(0.06),
        border_bottom: black(0.16),
        clear_hover: black(0.06),
      }
    } else {
      SearchColors {
        // Dark and translucent over the blurred backdrop, like Windows'
        // dark mode acrylic.
        fill: gfx::color(28, 28, 32, 0.6),
        fill_hover: gfx::color(44, 44, 50, 0.6),
        text: white(0.95),
        caret: white(0.75),
        icon: white(0.6),
        placeholder: white(0.35),
        selection: gfx::color(0, 120, 212, 0.7),
        border_top: white(0.16),
        border_bottom: white(0.05),
        clear_hover: white(0.08),
      }
    }
  }
}

/// Where a slot is drawn at the given openness, before any hover lift.
fn slot_rect(o: &Overlay, slot: &Slot, openness: f32) -> RectF {
  let to = RectF::lerp(slot.prev_to, slot.to, o.relayout.current());
  RectF::lerp(slot.from, to, openness)
}

/// Positions everything for the given openness and commits the frame.
fn apply(o: &Overlay, openness: f32) {
  let Some(scene) = &o.scene else { return };
  o.stack.details(o.origin, o.detail_alpha);
  let lift = scale(unsafe { GetDpiForWindow(o.hwnd) }, HOVER_LIFT) as f32;
  let live = capture_switch(o);
  let showing = captures_showing(o, openness, lift, live, false);
  // A popup can start overlapping halfway through close, long after the
  // first refresh. Keep a positioned backup under just those captures that
  // might have to give way before landing.
  let landing = (live && o.animation.as_ref().is_some_and(|a| a.to == 0.0))
    .then(|| captures_showing(o, openness, lift, live, true));
  let mut newly_ready = false;
  let mut waiting = false;
  unsafe {
    let _ = scene.blurred.SetOpacity2(openness);
    let _ = scene.tray_cover.SetOpacity2(1.0 - o.detail_alpha);
    let _ = scene.search.SetOpacity2(openness);
    for (i, (slot, &show_capture)) in o.slots.iter().zip(&showing).enumerate() {
      let r = slot_rect(o, slot, openness).grown(lift * slot.lift.current());
      let shown = slot.shown.current();
      match &slot.content {
        Content::Thumbnail => {
          // Filtered-out windows fade back in as they return to their real
          // positions, so the desktop is whole again once closed.
          let opacity = shown.max(1.0 - openness);
          // A showing capture covers the thumbnail, which (with its corner
          // caps) is hidden once captures have shown for `HANDOVER`.
          newly_ready |= place_capture(scene, slot, r, opacity, show_capture, o.animate);
          // Each capture also needs to have shown for a moment itself, for
          // windows that appear after the rest have switched over.
          let complete = slot
            .capture
            .borrow()
            .as_ref()
            .is_some_and(|c| c.handed_over());
          waiting |= show_capture && opacity > 0.0 && !complete;
          let hide_thumbnail =
            show_capture && landing.as_ref().is_none_or(|safe| safe[i]) && complete;
          if let Some(layer) = o.stack.moving(slot.window.hwnd) {
            let mut screen = Rect::from(r.to_rect());
            screen.left += o.origin.left;
            screen.right += o.origin.left;
            screen.top += o.origin.top;
            screen.bottom += o.origin.top;
            layer.place(screen, o.origin, if hide_thumbnail { 0.0 } else { opacity });
          }
          let caps = if hide_thumbnail || openness < 1.0 {
            0.0
          } else {
            openness * shown
          };
          update_caps(o, scene, slot, r, caps);
        }
        Content::Card(card) => {
          // The background grows on hover; the icon and title don't, so they
          // stay at the size they were drawn at and never blur.
          let base = slot_rect(o, slot, openness);
          for (visual, rect) in [(&card.frame, r), (&card.face, base)] {
            let s = rect.width / card.drawn_width;
            let _ = visual.SetTransform2(&scaled_at(s, rect.left, rect.top));
            let _ = visual.SetOpacity2(openness * shown);
          }
        }
        Content::None => {}
      }
    }
    let _ = scene.gfx.dcomp.Commit();
    if waiting && !o.handover_pending.replace(true) {
      let blend = if o.animate {
        capture::BLEND
      } else {
        Duration::ZERO
      };
      let ms = (blend + capture::HANDOVER).as_millis() as u32 + 10;
      SetTimer(Some(o.hwnd), HANDOVER_TIMER, ms, None);
    }
  }
  // Captures may have just drawn their first frames; if that completes the
  // set, switch over now rather than waiting for the next update, which a
  // static window never sends.
  if newly_ready && capture_switch(o) {
    apply(o, openness);
  }
}

/// Draws a slot's capture, if it has one, at `r`, the size it's shown at
/// (rounded), so it's never resampled: it's only positioned, on whole
/// pixels. Drawn even while hidden, so it's ready when shown. Shown only if
/// `show`.
fn place_capture(
  scene: &Scene,
  slot: &Slot,
  r: RectF,
  opacity: f32,
  show: bool,
  animate: bool,
) -> bool {
  let mut capture = slot.capture.borrow_mut();
  let Some(capture) = capture.as_mut() else {
    return false;
  };
  let ready = capture.ready();
  let size = (r.width.round() as i32, r.height.round() as i32);
  let scale = r.width / slot.window.rect.width().max(1) as f32;
  if let Err(e) = capture.draw(
    &scene.gfx,
    size,
    slot.radius * scale,
    corners::BORDER_ALLOWANCE * scale,
  ) {
    log!("drawing capture of {:?} failed: {e}", slot.window.title);
  }
  // Scaled only if drawing at this size failed.
  let s = if capture.drawn == size {
    1.0
  } else {
    r.width / capture.drawn.0.max(1) as f32
  };
  let m = scaled_at(s, r.left.round(), r.top.round());
  let show = show && capture.ready() && opacity > 0.0;
  unsafe {
    let _ = capture.visual.SetTransform2(&m);
    let visible = capture.set_showing(&scene.gfx, show, animate).is_ok() && show;
    if capture
      .visual
      .SetOpacity2(if visible { opacity } else { 0.0 })
      .is_err()
    {
      let _ = capture.set_showing(&scene.gfx, false, animate);
    }
  }
  !ready && capture.ready()
}

/// Whether ready captures may start blending over their thumbnails.
///
/// They all switch over together, once every window's capture has a frame
/// (or failed), or after `CAPTURE_WAIT`: captures are drawn above every
/// thumbnail, so one showing while an overlapping window above it is still
/// a thumbnail would cover that window.
fn capture_switch(o: &Overlay) -> bool {
  let Some(began) = o.capture_began else {
    return false;
  };
  if !o.captures_live.get() {
    let all_ready = o.capture_start.is_none()
      && o
        .slots
        .iter()
        .all(|s| s.capture.borrow().as_ref().is_none_or(|c| c.ready()));
    if all_ready || began.elapsed() >= CAPTURE_WAIT {
      o.captures_live.set(true);
    }
  }
  o.captures_live.get()
}

/// Which slots show their capture rather than their thumbnail. A capture
/// isn't shown where a window above it that's still a thumbnail (its
/// capture failed, e.g. an elevated window) overlaps it, as happens while
/// animating: it would be drawn over that window.
fn captures_showing(
  o: &Overlay,
  openness: f32,
  lift: f32,
  live: bool,
  through_landing: bool,
) -> Vec<bool> {
  let mut show = vec![false; o.slots.len()];
  if !live {
    return show;
  }
  // Captures are in slot order on the top HWND. Only fall back to DWM
  // where promoting a capture there would actually invert an overlap.
  // The shell is below the app stack and never blocks a capture.
  let mut above = Vec::<(RectF, Option<usize>)>::new();
  for source in o.stack.front_to_back() {
    if matches!(source.role, Role::Stationary | Role::Taskbar)
      && (o.detail_alpha > 0.0 || through_landing)
    {
      let mut r = RectF::from(source.frame);
      r.left -= o.origin.left as f32;
      r.top -= o.origin.top as f32;
      above.push((r, None));
    }
    if source.role != Role::Moving {
      continue;
    }
    let Some(i) = o
      .slots
      .iter()
      .position(|s| s.window.hwnd == source.hwnd && s.window.pid == source.pid)
    else {
      continue;
    };
    let slot = &o.slots[i];
    let mut r = slot_rect(o, slot, openness).grown(lift * slot.lift.current());
    if through_landing {
      r = r.union(slot.from);
    }
    let captured = slot.capture.borrow().as_ref().is_some_and(|c| c.ready());
    show[i] = captured
      && !above
        .iter()
        .any(|(a, index)| index.is_none_or(|upper| upper < i) && a.intersects(&r));
    // While the upper capture blends, its DWM thumbnail must still be
    // directly underneath it, not covered by a lower window's capture.
    let covers = show[i]
      && slot
        .capture
        .borrow()
        .as_ref()
        .is_some_and(|c| c.handed_over());
    above.push((r, covers.then_some(i)));
  }
  show
}

/// Covers the square corners of a slot's thumbnail, shown at `r`.
fn update_caps(o: &Overlay, scene: &Scene, slot: &Slot, r: RectF, opacity: f32) {
  let Some(backdrop) = &scene.backdrop else {
    return;
  };
  // The thumbnail scales the window, and its corner radius, by this much.
  let scale = r.width / slot.window.rect.width().max(1) as f32;
  let radius = slot.radius * scale;
  let result = corners::update(
    &scene.gfx,
    &scene.top,
    &mut slot.caps.borrow_mut(),
    r.to_rect(),
    radius,
    scale,
    &backdrop.blurred_bitmap,
    o.backdrop_offset,
    opacity,
  );
  if let Err(e) = result {
    log!("corner caps for {:?} failed: {e}", slot.window.title);
  }
}

/// Adds a window that appeared while the overview is open. It animates from
/// where it really is into a new layout, and follows the current filter.
fn add_window(o: &mut Overlay, window: WindowInfo) {
  let Some(scene) = &o.scene else { return };
  let dpi = unsafe { GetDpiForWindow(o.hwnd) };
  let mut origin = RECT::default();
  let mut client = RECT::default();
  unsafe {
    let _ = GetWindowRect(o.hwnd, &mut origin);
    let _ = GetClientRect(o.hwnd, &mut client);
  }
  let layout_rect = Rect {
    left: window.rect.left - origin.left,
    top: window.rect.top - origin.top,
    right: window.rect.right - origin.left,
    bottom: window.rect.bottom - origin.top,
  };
  let (from, content) = if window.minimized {
    // A card grows in from the bottom centre, as when the overview opens;
    // it's redrawn at its slot size once laid out.
    let w = layout_rect.width() as f32 * CARD_START_SCALE;
    let h = layout_rect.height() as f32 * CARD_START_SCALE;
    let from = RectF {
      left: client.right as f32 / 2.0 - w / 2.0,
      top: client.bottom as f32 - h,
      width: w,
      height: h,
    };
    let content = make_card(scene, dpi, &window, from).unwrap_or_else(|e| {
      log!("card for {:?} failed: {e}", window.title);
      Content::None
    });
    (from, content)
  } else {
    let content = if o.stack.push(o.ui_hwnd, Surface::moving(&window)) {
      Content::Thumbnail
    } else {
      Content::None
    };
    (RectF::from(layout_rect), content)
  };
  let visible = search::matches(&o.field.text(), &window.title, &window.process);
  let work = enumerate::primary_monitor().work;
  log!("{:?} appeared", window.title);
  let hwnd = window.hwnd;
  let captured = !window.minimized;
  // It starts where it is; `relayout` gives it a place in the grid.
  o.slots.push(Slot::new(
    window,
    layout_rect,
    from,
    from,
    content,
    visible,
    work,
  ));
  // It's the newest window, so on top, below any always-on-top ones.
  let last = o.slots.len() - 1;
  raise(o, last);
  relayout(o);
  if captured {
    start_capture(o, hwnd);
  }
}

/// Watches every window while the overview is open, to add ones that
/// appear and drop ones that close; see `on_any_window_event`.
fn watch_windows(o: &mut Overlay) {
  install_hooks(
    &mut o.window_hooks,
    &[
      // Destroyed, shown, hidden.
      (EVENT_OBJECT_DESTROY, EVENT_OBJECT_HIDE),
      (EVENT_OBJECT_NAMECHANGE, EVENT_OBJECT_NAMECHANGE),
      // Moved to another virtual desktop and back, among others.
      (EVENT_OBJECT_CLOAKED, EVENT_OBJECT_UNCLOAKED),
    ],
  );
}

fn watch_details(o: &mut Overlay) {
  install_hooks(
    &mut o.detail_hooks,
    &[
      (EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND),
      (EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_LOCATIONCHANGE),
      (EVENT_OBJECT_REORDER, EVENT_OBJECT_REORDER),
      (EVENT_OBJECT_PARENTCHANGE, EVENT_OBJECT_PARENTCHANGE),
    ],
  );
}

fn install_hooks(hooks: &mut Vec<HWINEVENTHOOK>, events: &[(u32, u32)]) {
  for &(first, last) in events {
    let hook = unsafe {
      SetWinEventHook(
        first,
        last,
        None,
        Some(win_event),
        0,
        0,
        WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
      )
    };
    if hook.is_invalid() {
      log!("watching windows failed");
    } else {
      hooks.push(hook);
    }
  }
}

fn stop_watching(hooks: &mut Vec<HWINEVENTHOOK>) {
  for hook in hooks.drain(..) {
    unsafe {
      let _ = UnhookWinEvent(hook);
    }
  }
}

/// Any window's event while the overview is open:
/// - one in the overview closed, hid or was cloaked: drop it;
/// - a new top-level window showed or was uncloaked: check it shortly (apps
///   often show a window before sizing and titling it) and add it;
/// - one in the overview was retitled: update it, for filtering.
fn on_any_window_event(o: &mut Overlay, event: u32, hwnd: HWND) {
  if o.animation.is_some() && event != EVENT_OBJECT_NAMECHANGE {
    o.dirty_stack |= event == EVENT_OBJECT_DESTROY || unsafe { GetAncestor(hwnd, GA_ROOT) } == hwnd;
  }
  let index = o.slots.iter().position(|s| s.window.hwnd == hwnd);
  match event {
    EVENT_OBJECT_DESTROY | EVENT_OBJECT_HIDE | EVENT_OBJECT_CLOAKED => {
      // Our brief hide isn't the app accepting WM_CLOSE. Keep its slot and
      // its dialog watch until it actually closes or becomes visible again.
      if event != EVENT_OBJECT_DESTROY && hosted_close::pending(hwnd) {
        return;
      }
      if event == EVENT_OBJECT_HIDE && unsafe { IsWindowVisible(hwnd).as_bool() } {
        return;
      }
      if let Some(index) = index {
        log!("{:?} closed", o.slots[index].window.title);
        remove_slot(o, index);
        relayout(o);
      }
    }
    EVENT_OBJECT_SHOW | EVENT_OBJECT_UNCLOAKED => {
      let top_level = unsafe { GetAncestor(hwnd, GA_ROOT) } == hwnd;
      if index.is_none() && top_level && !o.pending_windows.iter().any(|(h, _)| *h == hwnd) {
        o.pending_windows.push((hwnd, Instant::now()));
        unsafe {
          SetTimer(
            Some(o.hwnd),
            NEW_WINDOWS_TIMER,
            NEW_WINDOW_DELAY.as_millis() as u32,
            None,
          );
        }
      }
    }
    EVENT_OBJECT_NAMECHANGE => {
      if let Some(index) = index {
        retitle(o, index);
      }
    }
    _ => {}
  }
}

/// Updates a window's title, redrawing its card if it has one, and whether
/// it matches the filter.
fn retitle(o: &mut Overlay, index: usize) {
  let title = enumerate::title(o.slots[index].window.hwnd);
  let slot = &mut o.slots[index];
  if title == slot.window.title {
    return;
  }
  slot.window.title = title;
  if let Content::Card(card) = &mut slot.content {
    // Forces a redraw at the same size.
    card.drawn_width = 0.0;
    redraw_resized_cards(o);
  }
  update_filter(o);
}

/// Adds the windows that appeared at least `NEW_WINDOW_DELAY` ago, if
/// they belong in the overview.
fn on_new_windows() {
  let prompt = with(|o| {
    unsafe {
      let _ = KillTimer(Some(o.hwnd), NEW_WINDOWS_TIMER);
    }
    let (due, waiting): (Vec<_>, Vec<_>) = std::mem::take(&mut o.pending_windows)
      .into_iter()
      .partition(|(_, at)| at.elapsed() >= NEW_WINDOW_DELAY);
    o.pending_windows = waiting;
    if !o.pending_windows.is_empty() {
      unsafe {
        SetTimer(
          Some(o.hwnd),
          NEW_WINDOWS_TIMER,
          NEW_WINDOW_DELAY.as_millis() as u32,
          None,
        );
      }
    }
    if leaving(o) {
      return None;
    }
    for (hwnd, _) in due {
      if o.slots.iter().any(|s| {
        s.watch.is_some() && s.hosted_close && hosted_close::is_modal_for(s.window.hwnd, hwnd)
      }) {
        return Some(hwnd);
      }
      if o.slots.iter().any(|s| s.window.hwnd == hwnd) {
        continue;
      }
      if let Ok(window) = enumerate::window(hwnd, o.include_minimized) {
        add_window(o, window);
      }
    }
    None
  });
  if let Some(dialog) = prompt {
    hand_off(dialog);
  }
}

pub fn show(config: &Config) {
  let animate = config.animations.enabled();
  // Reopening while closing: reverse from wherever it is.
  if is_visible() {
    let (hwnd, was_handing_off, yielded) = with(|o| {
      o.animate = animate;
      start_animation(o, 1.0);
      o.pending_focus = None;
      (
        o.hwnd,
        std::mem::take(&mut o.handing_off),
        std::mem::take(&mut o.yielding_focus),
      )
    });
    // The clicked window has the foreground by now; take it back.
    if yielded {
      unsafe {
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, position_only());
      }
      refresh_stack();
      with(|o| apply(o, o.openness));
    }
    if was_handing_off {
      unsafe {
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(Some(hwnd));
      }
    }
    return;
  }

  let (hwnd, ui_hwnd, top_hwnd) = with(|o| (o.hwnd, o.ui_hwnd, o.top_hwnd));
  let monitor = enumerate::primary_monitor();
  let origin = if config.show_taskbar {
    monitor.work
  } else {
    monitor.rect
  };
  let inventory =
    enumerate::enumerate(config.include_minimized, monitor, animate.then_some(origin));
  let windows = inventory.windows;
  let dpi = unsafe { GetDpiForWindow(hwnd) };

  // Layout, input and source cropping share this overlay-client origin.
  let mon = monitor.rect;
  let to_client = |r: Rect| Rect {
    left: r.left - origin.left,
    top: r.top - origin.top,
    right: r.right - origin.left,
    bottom: r.bottom - origin.top,
  };
  let pad = scale(dpi, 48);
  let work = to_client(origin);
  // The search box sits at the top centre; the grid goes below it.
  let margin = scale(dpi, SEARCH_MARGIN);
  let search_w = scale(dpi, SEARCH_WIDTH).min(work.width() - 2 * pad).max(1);
  let search_h = scale(dpi, SEARCH_HEIGHT);
  let search_rect = RectF {
    left: ((work.left + work.right - search_w) / 2) as f32,
    top: (work.top + margin) as f32,
    width: search_w as f32,
    height: search_h as f32,
  };
  let area = Rect {
    left: work.left + pad,
    top: work.top + margin + search_h + margin,
    right: work.right - pad,
    bottom: work.bottom - pad,
  };
  let rects: Vec<Rect> = windows.iter().map(|w| to_client(w.rect)).collect();
  let gap = scale(dpi, 24);
  let dests = layout::layout(&rects, area, gap);

  let ok = with(|o| -> Result<()> {
    o.animate = animate;
    o.origin = origin;
    o.detail_alpha = if animate { 1.0 } else { 0.0 };
    let mut sources: Vec<_> = inventory.surfaces.into_iter().rev().collect();
    // A window wholly behind the taskbar can still have a visible grid slot.
    for w in windows.iter().rev().filter(|w| !w.minimized) {
      if !sources.iter().any(|s| s.hwnd == w.hwnd) {
        sources.push(Surface::moving(w));
      }
    }
    o.previews = config.previews;
    o.include_minimized = config.include_minimized;
    o.area = area;
    o.gap = gap;
    o.relayout = Fade::at(1.0);
    let scene = ensure_scene(o)?;
    update_backdrop(scene, mon, dpi)?;
    // The backdrop covers the whole monitor; shift it so it lines up with
    // the real wallpaper.
    let backdrop_offset = to_client(mon);
    o.backdrop_offset = (backdrop_offset.left as f32, backdrop_offset.top as f32);
    let scene = o.scene.as_ref().unwrap();
    for visual in [&scene.sharp, &scene.tray_cover, &scene.blurred] {
      unsafe {
        visual.SetOffsetX2(backdrop_offset.left as f32)?;
        visual.SetOffsetY2(backdrop_offset.top as f32)?;
      }
    }
    sync_stack(o, monitor, sources)?;
    if animate && !o.stack.has_desktop() {
      log!("desktop thumbnail unavailable; using wallpaper and moving previews");
    }
    let scene = o.scene.as_ref().unwrap();
    // Thumbnails stack in registration order, so go bottom-most first to
    // match the real Z order while windows overlap.
    let mut slots = Vec::with_capacity(windows.len());
    for (window, dest) in windows.iter().zip(&dests).rev() {
      let to = RectF::from(*dest);
      let (from, content) = if window.minimized {
        let w = to.width * CARD_START_SCALE;
        let h = to.height * CARD_START_SCALE;
        let from = RectF {
          left: (work.left + work.right) as f32 / 2.0 - w / 2.0,
          top: work.bottom as f32 - h,
          width: w,
          height: h,
        };
        let content = make_card(scene, dpi, window, to).unwrap_or_else(|e| {
          log!("card for {:?} failed: {e}", window.title);
          Content::None
        });
        (from, content)
      } else {
        let content = if o.stack.moving(window.hwnd).is_some() {
          Content::Thumbnail
        } else {
          Content::None
        };
        (RectF::from(to_client(window.rect)), content)
      };
      slots.push(Slot::new(
        window.clone(),
        to_client(window.rect),
        from,
        to,
        content,
        true,
        monitor.work,
      ));
    }
    o.slots = slots;
    o.field.clear();
    o.high_surrogate = None;
    o.highlight = None;
    o.hovered = None;
    o.search_hover = SearchHit::Outside;
    reset_blink(o);
    // Nothing is hovered until the mouse actually moves.
    unsafe {
      let _ = GetCursorPos(&mut o.last_cursor);
    }
    if let Err(e) = setup_search(o, search_rect) {
      log!("search box failed: {e}");
    }
    o.openness = if animate { 0.0 } else { 1.0 };
    apply(o, o.openness);
    if animate {
      start_animation(o, 1.0);
    }
    Ok(())
  });
  if let Err(e) = ok {
    log!("failed to prepare overlay: {e}");
    finish_close();
    return;
  }

  // No RefCell borrows may be held here: these send messages to wndproc
  // synchronously.
  let show_targets = || unsafe {
    let mut batch = BeginDeferWindowPos(3)?;
    // At the desktop-aligned endpoint, put the previews over their real
    // windows before the opaque base covers those windows.
    for target in [ui_hwnd, top_hwnd, hwnd] {
      let (after, flags) = if target == hwnd {
        (Some(HWND_TOPMOST), SWP_SHOWWINDOW)
      } else {
        (None, SWP_SHOWWINDOW | SWP_NOACTIVATE | SWP_NOZORDER)
      };
      batch = DeferWindowPos(
        batch,
        target,
        after,
        origin.left,
        origin.top,
        origin.width(),
        origin.height(),
        flags,
      )?;
    }
    EndDeferWindowPos(batch)
  };
  if let Err(e) = show_targets() {
    log!("showing overview layers failed: {e}");
    finish_close();
    return;
  }
  unsafe {
    focus(hwnd);
    let _ = SetFocus(Some(hwnd));
  }
  with(|o| {
    o.defer_captures = config.defer_captures && animate && config.previews == Previews::Capture;
    if !o.defer_captures {
      start_captures(o);
    }
    watch_windows(o);
    if animate {
      watch_details(o);
    }
  });
}

/// Starts capturing one window that appeared while the overview is open, if
/// previews are captured.
fn start_capture(o: &mut Overlay, hwnd: HWND) {
  if o.defer_captures || o.previews != Previews::Capture {
    return;
  }
  let Some(capturer) = o.scene.as_ref().and_then(|s| s.capturer.as_ref()) else {
    return;
  };
  let Some(slot) = o.slots.iter().find(|s| s.window.hwnd == hwnd) else {
    return;
  };
  o.capture_began.get_or_insert_with(Instant::now);
  let rx = capturer.start_all(
    vec![slot.capture_request],
    o.hwnd,
    WM_CAPTURES_STARTED,
    WM_CAPTURE_FRAMES,
  );
  o.late_capture_rx.push(rx);
}

/// Starts capturing every thumbnailed window on the worker thread, if
/// previews are captured.
fn start_captures(o: &mut Overlay) {
  if o.previews != Previews::Capture {
    return;
  }
  let Some(capturer) = o.scene.as_ref().and_then(|s| s.capturer.as_ref()) else {
    return;
  };
  let windows = o
    .slots
    .iter()
    .filter(|s| matches!(s.content, Content::Thumbnail))
    .map(|s| s.capture_request)
    .collect::<Vec<_>>();
  if windows.is_empty() {
    return;
  }
  o.capture_start = Some((Instant::now(), windows.len()));
  o.capture_began = Some(Instant::now());
  o.captures_live.set(false);
  o.capture_rx = Some(capturer.start_all(windows, o.hwnd, WM_CAPTURES_STARTED, WM_CAPTURE_FRAMES));
}

/// Takes the captures the worker has started so far and puts each over its
/// window's thumbnail.
fn on_captures_started() {
  let stale = with(|o| {
    let mut stale = Vec::new();
    // Windows that appeared later aren't counted towards the startup log.
    let mut late = Vec::new();
    o.late_capture_rx.retain(|rx| match rx.try_recv() {
      Ok(item) => {
        late.push((item, false));
        false
      }
      Err(std::sync::mpsc::TryRecvError::Empty) => true,
      Err(std::sync::mpsc::TryRecvError::Disconnected) => false,
    });
    let initial: Vec<_> = o
      .capture_rx
      .as_ref()
      .map(|rx| rx.try_iter().map(|item| (item, true)).collect())
      .unwrap_or_default();
    for ((request, started), counted) in initial.into_iter().chain(late) {
      let title = o
        .slots
        .iter()
        .find(|s| s.capture_request == request)
        .map(|s| s.window.title.clone());
      match started {
        Ok(started) => {
          if let Err(started) = attach_capture(o, request, started) {
            stale.push(started);
          }
        }
        // E.g. an elevated window while vista isn't; its thumbnail stays.
        Err(e) => log!("capturing {:?} failed: {e}", title.unwrap_or_default()),
      }
      if counted && let Some((_, remaining)) = &mut o.capture_start {
        *remaining -= 1;
      }
    }
    if let Some((started, 0)) = o.capture_start {
      let (count, bytes) = o
        .slots
        .iter()
        .filter_map(|s| s.capture.borrow().as_ref().map(|c| c.bytes()))
        .fold((0, 0), |(n, b), bytes| (n + 1, b + bytes));
      log!(
        "started {count} window captures in {:?}, ~{} MB",
        started.elapsed(),
        bytes / (1024 * 1024)
      );
      o.capture_start = None;
    }
    // Frames may have arrived before the capture was attached.
    apply_capture_update(o);
    stale
  });
  // Stop captures whose window has gone, now the overlay's state is free.
  drop(stale);
}

/// Puts a capture over its window's thumbnail, keeping captures stacked in
/// the windows' order. Gives it back if the window's slot has gone.
fn attach_capture(
  o: &mut Overlay,
  request: capture::Request,
  started: capture::Started,
) -> std::result::Result<(), capture::Started> {
  let Some(scene) = &o.scene else {
    return Err(started);
  };
  let Some(index) = o.slots.iter().position(|s| {
    s.capture_request == request
      && matches!(s.content, Content::Thumbnail)
      && s.capture.borrow().is_none()
  }) else {
    return Err(started);
  };
  // Slots are bottom-most first. Insert below the next capture, or above
  // all siblings when there is no reference visual.
  let above = o.slots[index + 1..]
    .iter()
    .find_map(|s| s.capture.borrow().as_ref().map(|c| c.visual.clone()));
  let visuals = || -> Result<_> {
    unsafe {
      let visual = scene.gfx.visual()?;
      let image = scene.gfx.visual()?;
      visual.AddVisual(&image, false, None)?;
      visual.SetOpacity2(0.0)?;
      match &above {
        Some(above) => scene.top.AddVisual(&visual, false, above)?,
        None => scene.top.AddVisual(&visual, false, None)?,
      }
      Ok((visual, image))
    }
  };
  let (visual, image) = match visuals() {
    Ok(pair) => pair,
    Err(e) => {
      log!("capture visual failed: {e}");
      return Err(started);
    }
  };
  *o.slots[index].capture.borrow_mut() = Some(capture::Capture::new(started, visual, image));
  Ok(())
}

// A transition tick already collects the newest frame from every pool.
// When stationary, a static window may never send another notification.
fn apply_capture_update(o: &Overlay) {
  if o.animation.is_none() {
    apply(o, o.openness);
  }
}

fn on_capture_frames() {
  capture::frames_handled();
  with(|o| apply_capture_update(o));
}

/// Captures have shown long enough over their thumbnails to hide those.
fn on_handover() {
  with(|o| {
    unsafe {
      let _ = KillTimer(Some(o.hwnd), HANDOVER_TIMER);
    }
    o.handover_pending.set(false);
    apply_capture_update(o);
  });
}

fn start_animation(o: &mut Overlay, to: f32) {
  set_hover(o, None);
  set_highlight(o, None);
  let distance = (to - o.openness).abs();
  o.animation = Some(Animation {
    landing_presented: false,
    detail_from: o.detail_alpha,
    from: o.openness,
    to,
    start: None,
    duration: DURATION.as_secs_f64() * distance.max(0.01) as f64,
    stats: Stats::default(),
  });
}

/// If Explorer occupies an entire reserved monitor edge, leave the actual
/// bar behind the transparent composition window and fade wallpaper over it.
/// Its live backdrop material cannot be reconstructed from a DWM thumbnail.
fn sync_stack(
  o: &mut Overlay,
  monitor: enumerate::Monitor,
  mut sources: Vec<Surface>,
) -> Result<()> {
  let mon = monitor.rect;
  let work = monitor.work;
  let dock = sources.iter().enumerate().find_map(|(i, s)| {
    if s.role != Role::Taskbar || o.origin != mon {
      return None;
    }
    let strip = s.frame.intersection(mon)?;
    if strip.intersection(work).is_some() {
      return None;
    }
    let area = |r: Rect| i64::from(r.width()) * i64::from(r.height());
    // If an app straddles the bar, keep both thumbnails in real Z order.
    // A preview on the upper HWND cannot pass behind the native bar.
    if area(strip) + area(work) != area(mon)
      || sources.iter().any(|other| {
        matches!(other.role, Role::Moving | Role::Stationary)
          && other.frame.intersection(strip).is_some()
      })
    {
      return None;
    }
    Some((i, strip))
  });
  let (opaque, cover) = if let Some((i, strip)) = dock {
    sources.remove(i);
    sources.retain_mut(|s| {
      if s.role == Role::Desktop {
        let Some(frame) = s.frame.intersection(work) else {
          return false;
        };
        s.frame = frame;
      }
      true
    });
    (work, strip)
  } else {
    (mon, Rect::default())
  };
  let clip = |r: Rect| {
    gfx::rect_f(
      (r.left - mon.left) as f32,
      (r.top - mon.top) as f32,
      (r.right - mon.left) as f32,
      (r.bottom - mon.top) as f32,
    )
  };
  let scene = o.scene.as_ref().unwrap();
  unsafe {
    scene.sharp.SetClip2(&clip(opaque))?;
    scene.tray_cover.SetClip2(&clip(cover))?;
  }
  o.stack.sync(o.hwnd, o.ui_hwnd, sources);
  Ok(())
}

fn refresh_stack() {
  // Enumeration calls into Win32. It may dispatch window events.
  let (area, below) = with(|o| (o.origin, o.yielding_focus.then_some(o.hwnd)));
  let monitor = enumerate::primary_monitor();
  let mut sources = enumerate::surfaces(monitor, area, below);
  sources.reverse();
  with(|o| {
    if !o.animate || o.animation.is_none() {
      return;
    }
    sources.retain_mut(|s| {
      if s.role != Role::Moving {
        return true;
      }
      if let Some(slot) = o
        .slots
        .iter_mut()
        .find(|slot| slot.window.hwnd == s.hwnd && slot.window.pid == s.pid)
      {
        if !matches!(slot.content, Content::Thumbnail) {
          return false;
        }
        slot.window.rect = s.frame;
        slot.from = RectF {
          left: (s.frame.left - o.origin.left) as f32,
          top: (s.frame.top - o.origin.top) as f32,
          width: s.frame.width() as f32,
          height: s.frame.height() as f32,
        };
      } else {
        // A newly shown window can contribute pixels before it gets a slot.
        // Its initial SHOW notification may have been consumed while yielding
        // focus. Recheck eligibility if the hotkey reverses that dismissal.
        if o.animation.as_ref().is_some_and(|a| a.to == 1.0)
          && !o.pending_windows.iter().any(|(h, _)| *h == s.hwnd)
        {
          on_any_window_event(o, EVENT_OBJECT_SHOW, s.hwnd);
        }
        s.role = Role::Stationary;
      }
      true
    });
    if let Some((target, pid)) = o.pending_focus
      && enumerate::process_id(target) == pid
    {
      // Model activation before transferring foreground. A fresh EnumWindows
      // still describes the covered window at its OLD rank. Preserve order
      // within its owned-popup group and respect the always-on-top band.
      sources.sort_by_cached_key(|s| unsafe {
        let topmost = GetWindowLongPtrW(s.hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 != 0;
        (
          s.role != Role::Desktop,
          topmost,
          s.hwnd == target || GetAncestor(s.hwnd, GA_ROOTOWNER) == target,
        )
      });
    }
    if let Err(e) = sync_stack(o, monitor, sources) {
      log!("updating wallpaper clip: {e}");
    }
  });
}

/// Starts closing: animated if enabled, otherwise immediately.
pub fn close() {
  if !is_visible() {
    return;
  }
  let (animate, fresh, refresh) = with(|o| (o.animate, o.animation.is_none(), o.yielding_focus));
  if !animate {
    finish_close();
    return;
  }
  with(|o| {
    start_animation(o, 0.0);
  });
  if fresh || refresh {
    refresh_stack();
  }
  if fresh {
    with(|o| {
      if o.animation.is_some() {
        watch_details(o);
      }
    });
  }
  with(|o| apply(o, o.openness));
}

fn position_only() -> SET_WINDOW_POS_FLAGS {
  SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_NOOWNERZORDER
}

/// Keep the incoming foreground HWND above all three layers while the rest
/// of the desktop lands. Changing the owner's topmost band includes its
/// owned windows. Never move the incoming HWND or give Vista focus here.
fn dismiss_for_focus_loss() {
  if !is_visible() {
    return;
  }
  let foreground = unsafe { GetForegroundWindow() };
  let (hwnd, ui, top, animate, ignore, closing) = with(|o| {
    (
      o.hwnd,
      o.ui_hwnd,
      o.top_hwnd,
      o.animate,
      o.yielding_focus
        || (o.handing_off
          && o.pending_focus.is_none_or(|(target, _)| {
            target == foreground || unsafe { GetAncestor(foreground, GA_ROOTOWNER) } == target
          })),
      o.animation.as_ref().is_some_and(|a| a.to == 0.0),
    )
  });
  if ignore || [hwnd, ui, top].contains(&foreground) {
    return;
  }
  if !animate {
    finish_close();
    return;
  }
  with(|o| {
    o.pending_focus = None;
    o.yielding_focus = true;
    o.handing_off = true;
  });
  let position = || unsafe {
    SetWindowPos(hwnd, Some(HWND_NOTOPMOST), 0, 0, 0, 0, position_only())?;
    if !foreground.is_invalid()
      && GetWindowLongPtrW(foreground, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 == 0
    {
      let mut after = foreground;
      for layer in [top, ui, hwnd] {
        SetWindowPos(layer, Some(after), 0, 0, 0, 0, position_only())?;
        after = layer;
      }
    }
    Ok::<(), windows::core::Error>(())
  };
  if let Err(e) = position() {
    log!("yielding overview to foreground: {e}");
    finish_close();
    return;
  }
  if closing {
    refresh_stack();
    with(|o| apply(o, o.openness));
  } else {
    close();
  }
}

/// Advances the running animation by one frame. Call once per composition
/// frame while `is_animating()`.
pub fn tick() {
  let tick_start = Instant::now();
  if with(|o| {
    (o.detail_alpha > 0.0 || o.animation.as_ref().is_some_and(|a| a.to == 0.0))
      && std::mem::take(&mut o.dirty_stack)
  }) {
    refresh_stack();
  }
  let closed = with(|o| {
    let Some(a) = &mut o.animation else {
      // Only hover effects or a relayout are moving.
      apply(o, o.openness);
      return false;
    };
    if a.landing_presented {
      return true;
    }
    // Position for the refresh this frame will be shown on.
    let timing = timing::current();
    let shown_at = timing.map_or_else(timing::now, |t| t.next_vblank);
    // Start one refresh back so the first frame already moves.
    let start = *a
      .start
      .get_or_insert(shown_at - timing.map_or(1.0 / 60.0, |t| t.period));
    let t = ((shown_at - start) / a.duration).clamp(0.0, 1.0) as f32;
    o.detail_alpha =
      transition::detail_alpha(a.detail_from, a.to > 0.5, shown_at - start, a.duration);
    let openness = a.from + (a.to - a.from) * ease_out_cubic(t);
    o.openness = openness;
    apply(o, openness);

    let a = o.animation.as_mut().unwrap();
    let st = &mut a.stats;
    st.ticks += 1;
    st.busy += tick_start.elapsed();
    if let Some(tm) = timing {
      // DWM's refresh counter advances by one each time it's read, however
      // many refreshes have passed, so count them from when ticks are shown.
      if let Some(last) = st.last_shown {
        let passed = ((shown_at - last) / tm.period).round() as u64;
        st.skipped += passed.saturating_sub(1);
      }
      st.last_shown = Some(shown_at);
      st.first_shown.get_or_insert(shown_at);
    }
    if t < 1.0 {
      return false;
    }
    let refreshes = match (st.first_shown, st.last_shown, timing) {
      (Some(first), Some(last), Some(tm)) => ((last - first) / tm.period).round() as u64 + 1,
      _ => 0,
    };
    log!(
      "animation to {} done: {} ticks over {} refreshes ({} skipped), {:?} busy per tick",
      a.to,
      st.ticks,
      refreshes,
      st.skipped,
      st.busy / st.ticks
    );
    let closed = a.to == 0.0;
    if closed {
      a.landing_presented = true;
    } else {
      o.animation = None;
      o.stack.settle();
      stop_watching(&mut o.detail_hooks);
      o.dirty_stack = false;
      if std::mem::take(&mut o.defer_captures) {
        start_captures(o);
      }
    }
    false
  });
  if closed {
    finish_close();
  }
}

pub fn shutdown() {
  if is_visible() {
    finish_close();
  } else {
    hosted_close::restore_all();
  }
}

/// Hides the overlay now and releases per-show resources.
fn finish_close() {
  hosted_close::restore_all();
  let pending = with(|o| o.pending_focus.take());
  if let Some((target, pid)) = pending
    && enumerate::process_id(target) == pid
  {
    // Still handing off, so the deactivation this causes is ignored.
    focus(target);
  }
  let (hwnd, ui_hwnd, top_hwnd, stack, slots, capture_rx, late_capture_rx) = with(|o| {
    o.animation = None;
    o.openness = 0.0;
    o.detail_alpha = 0.0;
    o.dirty_stack = false;
    o.highlight = None;
    o.hovered = None;
    o.handing_off = false;
    o.yielding_focus = false;
    o.capture_start = None;
    o.defer_captures = false;
    o.capture_began = None;
    o.captures_live.set(false);
    o.handover_pending.set(false);
    o.pending_windows.clear();
    stop_watching(&mut o.window_hooks);
    stop_watching(&mut o.detail_hooks);
    // Taken out to be dropped (stopping the captures) once the overlay's
    // state is free; dropping the receivers also stops the workers.
    (
      o.hwnd,
      o.ui_hwnd,
      o.top_hwnd,
      std::mem::take(&mut o.stack),
      std::mem::take(&mut o.slots),
      o.capture_rx.take(),
      std::mem::take(&mut o.late_capture_rx),
    )
  });
  for slot in &slots {
    if let Some(hook) = slot.watch {
      unsafe {
        let _ = UnhookWinEvent(hook);
      }
    }
  }
  unsafe {
    let _ = KillTimer(Some(hwnd), CARET_TIMER);
    let _ = KillTimer(Some(hwnd), HANDOVER_TIMER);
    let _ = KillTimer(Some(hwnd), NEW_WINDOWS_TIMER);
    // Reveal the desktop underneath the aligned previews first. Removing
    // the previews while the base is still visible exposes plain wallpaper.
    let _ = ShowWindow(hwnd, SW_HIDE);
    let _ = ShowWindow(ui_hwnd, SW_HIDE);
    let _ = ShowWindow(top_hwnd, SW_HIDE);
  }
  drop(stack);
  with(|o| {
    if let Some(scene) = &o.scene {
      unsafe {
        let _ = scene.cards.RemoveAllVisuals();
        let _ = scene.top.RemoveAllVisuals();
        let _ = scene.gfx.dcomp.Commit();
      }
    }
  });
  // Capture shutdown can dispatch messages that open a fresh scene. Do it
  // after removing this show's visuals so cleanup cannot erase the new one.
  drop(slots);
  drop(capture_rx);
  drop(late_capture_rx);
}

/// The topmost slot under a point in client coordinates, at the current
/// openness.
fn hit_test(o: &Overlay, x: f32, y: f32) -> Option<usize> {
  o.slots.iter().rposition(|slot| {
    let r = slot_rect(o, slot, o.openness);
    slot.visible && x >= r.left && x < r.left + r.width && y >= r.top && y < r.top + r.height
  })
}

fn to_client(o: &Overlay, r: Rect) -> RectF {
  let mut origin = RECT::default();
  unsafe {
    let _ = GetWindowRect(o.hwnd, &mut origin);
  }
  RectF::from(Rect {
    left: r.left - origin.left,
    top: r.top - origin.top,
    right: r.right - origin.left,
    bottom: r.bottom - origin.top,
  })
}

/// Turns a restored window's card into a live thumbnail that animates from
/// the slot to where the window reappeared.
fn replace_card(o: &mut Overlay, index: usize) {
  let hwnd = o.slots[index].window.hwnd;
  let Some(rect) = enumerate::frame_bounds(hwnd) else {
    log!(
      "no frame bounds after restoring {:?}",
      o.slots[index].window.title
    );
    return;
  };
  let from = to_client(o, rect);
  let work = enumerate::primary_monitor().work;
  let slot = &mut o.slots[index];
  slot.window.rect = rect;
  slot.window.minimized = false;
  slot.radius = corners::radius(hwnd, rect, work);
  if !o.stack.push(o.ui_hwnd, Surface::moving(&slot.window)) {
    return;
  }
  if let Content::Card(card) = std::mem::replace(&mut slot.content, Content::Thumbnail)
    && let Some(scene) = &o.scene
  {
    unsafe {
      let _ = scene.cards.RemoveVisual(&card.frame);
      let _ = scene.cards.RemoveVisual(&card.face);
    }
  }
  slot.from = from;
}

/// Moves a slot's thumbnail to the top of the stack. DWM stacks thumbnails
/// in registration order, so this re-registers it; captures stack in their
/// layer's order, so they're moved up the same way.
fn raise(o: &mut Overlay, index: usize) {
  let slot = o.slots.remove(index);
  // Always-on-top windows stay above it, as they will for real. Slots are
  // in Z order, bottom first, so those are at the end.
  let pos = if slot.window.topmost {
    o.slots.len()
  } else {
    o.slots
      .iter()
      .position(|s| s.window.topmost)
      .unwrap_or(o.slots.len())
  };
  o.slots.insert(pos, slot);
  for slot in &mut o.slots[pos..] {
    if let Content::Thumbnail = slot.content {
      o.stack.remove(slot.window.hwnd);
      if !o.stack.push(o.ui_hwnd, Surface::moving(&slot.window)) {
        slot.content = Content::None;
      }
    }
    if let (Some(scene), Some(capture)) = (&o.scene, slot.capture.borrow().as_ref()) {
      // To the top: with no reference visual, insertAbove = false means
      // above all siblings.
      unsafe {
        let _ = scene.top.RemoveVisual(&capture.visual);
        let _ = scene.top.AddVisual(&capture.visual, false, None);
      }
    }
  }
}

/// Gives `hwnd` the foreground. Usually allowed outright, since we either
/// just got the hotkey or own the foreground; if not, a synthetic Alt press
/// lifts the foreground lock.
fn focus(hwnd: HWND) {
  unsafe {
    if SetForegroundWindow(hwnd).as_bool() {
      return;
    }
    log!(
      "SetForegroundWindow({:?}) failed, retrying with Alt",
      hwnd.0
    );
    let alt = |flags| INPUT {
      r#type: INPUT_KEYBOARD,
      Anonymous: INPUT_0 {
        ki: KEYBDINPUT {
          wVk: VK_MENU,
          dwFlags: flags,
          ..Default::default()
        },
      },
    };
    SendInput(
      &[alt(KEYBD_EVENT_FLAGS(0)), alt(KEYEVENTF_KEYUP)],
      size_of::<INPUT>() as i32,
    );
    if !SetForegroundWindow(hwnd).as_bool() {
      log!("SetForegroundWindow failed again");
    }
  }
}

/// Activates the window in slot `index` and closes the overlay around it.
fn activate(index: usize) {
  let (target, minimized) = with(|o| {
    let window = &o.slots[index].window;
    log!("activating {:?}", window.title);
    o.handing_off = true;
    (window.hwnd, window.minimized)
  });
  // Restoring and focusing deactivate the overlay synchronously, so no
  // borrow may be held across them.
  if minimized {
    unsafe {
      let _ = ShowWindow(target, SW_RESTORE);
    }
  }
  with(|o| {
    let Some(index) = o.slots.iter().position(|s| s.window.hwnd == target) else {
      return;
    };
    if minimized {
      replace_card(o, index);
    }
    raise(o, index);
    apply(o, o.openness);
  });
  hand_off(target);
}

/// Gives `target` the foreground and closes the overlay around it.
fn hand_off(target: HWND) {
  hosted_close::restore_all();
  with(|o| {
    o.handing_off = true;
    o.pending_focus = Some((target, enumerate::process_id(target)));
    o.dirty_stack = true;
  });
  close();
}

/// Where a mouse message happened, in client coordinates.
fn mouse_point(lparam: LPARAM) -> (f32, f32) {
  let x = (lparam.0 & 0xFFFF) as i16 as f32;
  let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
  (x, y)
}

/// A press in the search box's text puts the caret there (Shift extends the
/// selection) and starts a drag to select. Returns whether it did.
fn on_button_down(lparam: LPARAM) -> bool {
  let (x, y) = mouse_point(lparam);
  let started = with(|o| {
    if leaving(o) || search_hit(o, x, y) != SearchHit::Box {
      return false;
    }
    let pos = search_pos_at(o, x);
    o.field.set_caret(pos, key_down(VK_SHIFT));
    set_highlight(o, None);
    reset_blink(o);
    o.dragging = true;
    refresh_search(o);
    true
  });
  if started {
    // SetCapture can send messages to wndproc, so no borrow is held.
    unsafe {
      SetCapture(with(|o| o.hwnd));
    }
  }
  started
}

/// Ends a drag-to-select; returns whether one was in progress.
fn end_drag() -> bool {
  let was = with(|o| std::mem::replace(&mut o.dragging, false));
  if was {
    unsafe {
      let _ = ReleaseCapture();
    }
  }
  was
}

/// A double-click in the search box's text selects the word under it.
fn on_double_click(lparam: LPARAM) {
  let (x, y) = mouse_point(lparam);
  with(|o| {
    if leaving(o) || search_hit(o, x, y) != SearchHit::Box {
      return;
    }
    let pos = search_pos_at(o, x);
    o.field.select_word_at(pos);
    set_highlight(o, None);
    reset_blink(o);
    refresh_search(o);
  });
}

fn on_click(lparam: LPARAM) {
  let (x, y) = mouse_point(lparam);
  let (leaving, search, hit) = with(|o| (leaving(o), search_hit(o, x, y), hit_test(o, x, y)));
  // A click while closing would otherwise land on whichever window is
  // passing under it on the way back, or restart the close.
  if leaving {
    return;
  }
  // The search box: the clear button clears it; anywhere else focuses it.
  if search != SearchHit::Outside {
    with(|o| {
      reset_blink(o);
      set_highlight(o, None);
      if search == SearchHit::Clear {
        o.field.clear();
        // The button goes with the text.
        o.search_hover = SearchHit::Box;
        update_filter(o);
      } else {
        refresh_search(o);
      }
    });
    return;
  }
  match hit {
    Some(index) => activate(index),
    None => close(),
  }
}

/// The slot under the mouse cursor.
fn slot_under_cursor(o: &Overlay) -> Option<usize> {
  let mut pt = POINT::default();
  unsafe {
    let _ = GetCursorPos(&mut pt);
    let _ = ScreenToClient(o.hwnd, &mut pt);
  }
  hit_test(o, pt.x as f32, pt.y as f32)
}

/// Tracks the slot under the cursor, which is lifted. Only while the overlay
/// is fully open and still. Hover is independent of keyboard focus.
fn hover_from_cursor(o: &mut Overlay) {
  let settled = o.animation.is_none() && o.openness >= 1.0 && !o.handing_off;
  if settled {
    let index = slot_under_cursor(o);
    set_hover(o, index);
    // Once a window is selected, the selection follows the mouse.
    if o.highlight.is_some() && index.is_some() {
      set_highlight(o, index);
    }
  }
}

/// A value easing towards a target over time; retargeting starts from
/// wherever it had got to.
#[derive(Clone, Copy, Default)]
struct Fade {
  from: f32,
  to: f32,
  start: Option<Instant>,
  duration: Duration,
}

impl Fade {
  fn progress(&self) -> f32 {
    match self.start {
      Some(start) => {
        (start.elapsed().as_secs_f32() / self.duration.as_secs_f32().max(1e-6)).min(1.0)
      }
      None => 1.0,
    }
  }

  fn current(&self) -> f32 {
    self.from + (self.to - self.from) * ease_out_cubic(self.progress())
  }

  fn done(&self) -> bool {
    self.progress() >= 1.0
  }

  fn at(value: f32) -> Fade {
    Fade {
      from: value,
      to: value,
      ..Default::default()
    }
  }

  /// Eases to `to` over `full` scaled by the distance left, or jumps there
  /// if animations are off.
  fn retarget(&mut self, to: f32, animate: bool, full: Duration) {
    let from = self.current();
    *self = if animate && from != to {
      Fade {
        from,
        to,
        start: Some(Instant::now()),
        duration: full.mul_f32((to - from).abs()),
      }
    } else {
      Fade::at(to)
    };
  }
}

/// Selects a slot with the keyboard, outlined, or with `None` gives focus
/// back to the search box.
fn set_highlight(o: &mut Overlay, index: Option<usize>) {
  let hwnd = index.map(|i| o.slots[i].window.hwnd);
  if hwnd == o.highlight {
    return;
  }
  let focus_moved = hwnd.is_none() != o.highlight.is_none();
  o.highlight = hwnd;
  if focus_moved {
    draw_search(o);
  }
  update_lifts(o, focus_moved);
}

/// Tracks the slot under the mouse, and lifts it.
fn set_hover(o: &mut Overlay, index: Option<usize>) {
  let hwnd = index.map(|i| o.slots[i].window.hwnd);
  if hwnd != o.hovered {
    o.hovered = hwnd;
    update_lifts(o, false);
  }
}

/// Lifts one slot and lowers the rest: the keyboard selection if there is
/// one (it follows the mouse while it's over a window anyway), otherwise
/// the hovered slot.
fn update_lifts(o: &mut Overlay, force_apply: bool) {
  let lifted = o.highlight.or(o.hovered);
  for slot in &mut o.slots {
    let lifted = Some(slot.window.hwnd) == lifted;
    slot
      .lift
      .retarget(if lifted { 1.0 } else { 0.0 }, o.animate, HOVER_FADE);
  }
  // Animated changes are picked up by tick(); apply instant ones now.
  if !o.animate || force_apply {
    apply(o, o.openness);
  }
}

fn highlighted_index(o: &Overlay) -> Option<usize> {
  let hwnd = o.highlight?;
  o.slots.iter().position(|s| s.window.hwnd == hwnd)
}

fn on_mouse_move() {
  let hwnd = with(|o| {
    // Windows sends WM_MOUSEMOVE for things other than moves (e.g. the
    // window appearing under the cursor); only real moves take over the
    // highlight from the keyboard.
    let mut pt = POINT::default();
    unsafe {
      let _ = GetCursorPos(&mut pt);
    }
    if pt != o.last_cursor {
      o.last_cursor = pt;
      hover_from_cursor(o);
      let mut client = pt;
      unsafe {
        let _ = ScreenToClient(o.hwnd, &mut client);
      }
      // Dragging from the search box selects text, wherever the mouse goes.
      if o.dragging {
        let pos = search_pos_at(o, client.x as f32);
        o.field.set_caret(pos, true);
        reset_blink(o);
        refresh_search(o);
      }
      let hit = search_hit(o, client.x as f32, client.y as f32);
      if hit != o.search_hover {
        o.search_hover = hit;
        refresh_search(o);
      }
    }
    (!std::mem::replace(&mut o.tracking_leave, true)).then_some(o.hwnd)
  });
  // Ask for WM_MOUSELEAVE so the lift drops when the cursor moves onto
  // the taskbar.
  if let Some(hwnd) = hwnd {
    let mut tme = TRACKMOUSEEVENT {
      cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
      dwFlags: TME_LEAVE,
      hwndTrack: hwnd,
      dwHoverTime: 0,
    };
    unsafe {
      let _ = TrackMouseEvent(&mut tme);
    }
  }
}

/// Install the dialog watch before the close request can dispatch events.
fn watch_close(o: &mut Overlay, index: usize) -> Option<(HWND, u32, bool)> {
  let slot = &mut o.slots[index];
  let hwnd = slot.window.hwnd;
  let pid = slot.window.pid;
  let hosted = !slot.window.minimized
    && slot
      .window
      .process
      .eq_ignore_ascii_case("ApplicationFrameHost")
    && enumerate::class_name(hwnd) == "ApplicationFrameWindow";
  if enumerate::process_id(hwnd) != pid || hosted_close::pending(hwnd) {
    return None;
  }
  // Already watched: it was asked before and is still here, so ask again.
  if slot.watch.is_some() {
    return Some((hwnd, pid, hosted));
  }
  unsafe {
    let hook = SetWinEventHook(
      EVENT_OBJECT_DESTROY,
      EVENT_OBJECT_HIDE,
      None,
      Some(win_event),
      pid,
      0,
      WINEVENT_OUTOFCONTEXT,
    );
    if hook.is_invalid() {
      log!("SetWinEventHook for {:?} failed", slot.window.title);
      return None;
    }
    slot.watch = Some(hook);
    log!("closing {:?}", slot.window.title);
    Some((hwnd, pid, hosted))
  }
}

fn request_close(hwnd: HWND, pid: u32, hosted: bool) {
  if enumerate::process_id(hwnd) != pid {
    return;
  }
  if hosted && hosted_close::hide(hwnd, pid) {
    with(|o| {
      if let Some(slot) = o
        .slots
        .iter_mut()
        .find(|s| s.window.hwnd == hwnd && s.window.pid == pid)
      {
        slot.hosted_close = true;
      }
    });
  }
  if let Err(e) = unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) } {
    log!("WM_CLOSE to {hwnd:?} failed: {e}");
    hosted_close::undo(hwnd);
    with(|o| {
      if let Some(slot) = o
        .slots
        .iter_mut()
        .find(|s| s.window.hwnd == hwnd && s.window.pid == pid)
        && let Some(hook) = slot.watch.take()
      {
        unsafe {
          let _ = UnhookWinEvent(hook);
        }
      }
    });
  }
}

unsafe extern "system" fn win_event(
  hook: HWINEVENTHOOK,
  event: u32,
  hwnd: HWND,
  id_object: i32,
  id_child: i32,
  _thread: u32,
  _time: u32,
) {
  if id_object != OBJID_WINDOW.0 || id_child != CHILDID_SELF as i32 {
    return;
  }
  // Events are delivered whenever this thread processes messages, which
  // some system calls do while vista is in the middle of handling something
  // else. Handling one then would re-enter the overlay's state (a panic, so
  // a crash), so queue it and handle it once vista is done.
  let busy = OVERLAY.with(|o| o.try_borrow_mut().is_err());
  if busy {
    PENDING_EVENTS.with_borrow_mut(|q| q.push((hook, event, hwnd)));
    unsafe {
      let _ = PostMessageW(
        Some(OVERLAY_HWND.get()),
        WM_PENDING_EVENTS,
        WPARAM(0),
        LPARAM(0),
      );
    }
    return;
  }
  on_window_event(hook, event, hwnd);
}

/// Handles window events that arrived while vista was busy.
fn on_pending_events() {
  for (hook, event, hwnd) in PENDING_EVENTS.take() {
    on_window_event(hook, event, hwnd);
  }
}

/// A window event, either from the watch on every window (see
/// `on_any_window_event`), or from a process with a window we asked to
/// close: if one of its own windows appeared, it's asking something (e.g.
/// "save changes?"), so close the overlay and bring that forward.
///
/// Anything else, including a question asked inside the window itself, is
/// left alone; the live preview shows it.
fn on_window_event(hook: HWINEVENTHOOK, event: u32, hwnd: HWND) {
  let prompt = with(|o| {
    if o.window_hooks.contains(&hook) || o.detail_hooks.contains(&hook) {
      on_any_window_event(o, event, hwnd);
      return None;
    }
    // Watching a window asked to close (its closing is seen by the watch on
    // every window).
    let index = o.slots.iter().position(|s| s.watch == Some(hook))?;
    let target = o.slots[index].window.hwnd;
    match event {
      EVENT_OBJECT_SHOW
        if hwnd != target
          && unsafe { GetAncestor(hwnd, GA_ROOT) } == hwnd
          && unsafe { GetAncestor(hwnd, GA_ROOTOWNER) } == target =>
      {
        log!("{:?} is asking something", o.slots[index].window.title);
        Some(hwnd)
      }
      _ => None,
    }
  });
  // Stop removed windows' captures now the overlay's state is free.
  drop(DEFERRED_CAPTURES.take());
  if let Some(dialog) = prompt {
    hand_off(dialog);
  }
}

fn remove_slot(o: &mut Overlay, index: usize) {
  let slot = o.slots.remove(index);
  unsafe {
    if let Some(hook) = slot.watch {
      let _ = UnhookWinEvent(hook);
    }
    match slot.content {
      Content::Thumbnail => {
        o.stack.remove(slot.window.hwnd);
      }
      Content::Card(card) => {
        if let Some(scene) = &o.scene {
          let _ = scene.cards.RemoveVisual(&card.frame);
          let _ = scene.cards.RemoveVisual(&card.face);
        }
      }
      Content::None => {}
    }
  }
  if o.highlight == Some(slot.window.hwnd) {
    o.highlight = None;
    draw_search(o);
  }
  if o.hovered == Some(slot.window.hwnd) {
    o.hovered = None;
  }
  if let Some(scene) = &o.scene {
    corners::remove(&scene.top, &mut slot.caps.borrow_mut());
    if let Some(capture) = slot.capture.take() {
      unsafe {
        let _ = scene.top.RemoveVisual(&capture.visual);
      }
      DEFERRED_CAPTURES.with_borrow_mut(|d| d.push(capture));
    }
  }
}

/// Redraws cards whose layout size changed. Cards are drawn at their slot
/// size and only scaled while animating, so a card that grew (e.g. after
/// filtering down to it) would otherwise end up stretched and blurry.
fn redraw_resized_cards(o: &mut Overlay) {
  let Some(scene) = &o.scene else { return };
  let dpi = unsafe { GetDpiForWindow(o.hwnd) };
  for slot in &mut o.slots {
    let Content::Card(card) = &mut slot.content else {
      continue;
    };
    let size = slot.to;
    if (size.width - card.drawn_width).abs() < 0.5 {
      continue;
    }
    let result = card_surfaces(scene, dpi, &slot.window, size).and_then(|(frame, face)| unsafe {
      card.frame.SetContent(&frame)?;
      card.face.SetContent(&face)
    });
    match result {
      Ok(()) => card.drawn_width = size.width,
      Err(e) => log!("redrawing card for {:?} failed: {e}", slot.window.title),
    }
  }
}

/// Lays the remaining matching windows out again and eases them into place.
/// Filtered-out windows stay where they are while they fade.
fn relayout(o: &mut Overlay) {
  let visible: Vec<usize> = (0..o.slots.len()).filter(|&i| o.slots[i].visible).collect();
  let rects: Vec<Rect> = visible.iter().map(|&i| o.slots[i].layout_rect).collect();
  let dests = layout::layout(&rects, o.area, o.gap);
  let progress = o.relayout.current();
  for slot in &mut o.slots {
    slot.prev_to = RectF::lerp(slot.prev_to, slot.to, progress);
    slot.to = slot.prev_to;
  }
  for (&i, dest) in visible.iter().zip(dests) {
    o.slots[i].to = RectF::from(dest);
  }
  redraw_resized_cards(o);
  o.relayout = Fade::at(0.0);
  o.relayout.retarget(1.0, o.animate, RELAYOUT);
  apply(o, o.openness);
}

/// Shows only the windows matching the query, and redraws the search box.
fn update_filter(o: &mut Overlay) {
  let query = o.field.text();
  let mut changed = false;
  for slot in &mut o.slots {
    let visible = search::matches(&query, &slot.window.title, &slot.window.process);
    if visible != slot.visible {
      slot.visible = visible;
      slot
        .shown
        .retarget(if visible { 1.0 } else { 0.0 }, o.animate, RELAYOUT);
      changed = true;
    }
  }
  draw_search(o);
  if changed {
    relayout(o);
  } else {
    apply(o, o.openness);
  }
}

/// Matching windows in layout order: rows top to bottom, each left to right.
fn layout_order(o: &Overlay) -> Vec<usize> {
  let centre = |i: usize| o.slots[i].to.top + o.slots[i].to.height / 2.0;
  let same_row = o.gap as f32 / 2.0;
  let mut order: Vec<usize> = (0..o.slots.len()).filter(|&i| o.slots[i].visible).collect();
  // Slots in a row share a centre line, give or take rounding.
  order.sort_by(|&a, &b| {
    if (centre(a) - centre(b)).abs() < same_row {
      o.slots[a].to.left.total_cmp(&o.slots[b].to.left)
    } else {
      centre(a).total_cmp(&centre(b))
    }
  });
  order
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Direction {
  Left,
  Right,
  Up,
  Down,
}

/// The nearest matching window from slot `from` in `direction`. Left and
/// Right stay within the row; Up and Down go to the nearest row, then the
/// horizontally closest window in it.
fn neighbour(o: &Overlay, from: usize, direction: Direction) -> Option<usize> {
  let centre = |i: usize| {
    let r = o.slots[i].to;
    (r.left + r.width / 2.0, r.top + r.height / 2.0)
  };
  let (fx, fy) = centre(from);
  let same_row = o.gap as f32 / 2.0;
  let candidates = (0..o.slots.len())
    .filter(|&i| i != from && o.slots[i].visible)
    .map(|i| {
      let (x, y) = centre(i);
      (i, x - fx, y - fy)
    });
  match direction {
    Direction::Left | Direction::Right => {
      let sign = if direction == Direction::Right {
        1.0
      } else {
        -1.0
      };
      candidates
        .filter(|&(_, dx, dy)| dy.abs() < same_row && dx * sign > 0.0)
        .min_by(|a, b| (a.1 * sign).total_cmp(&(b.1 * sign)))
        .map(|(i, ..)| i)
    }
    Direction::Up | Direction::Down => {
      let sign = if direction == Direction::Down {
        1.0
      } else {
        -1.0
      };
      let ahead: Vec<_> = candidates
        .filter(|&(_, _, dy)| dy * sign >= same_row)
        .collect();
      let nearest_row = ahead.iter().map(|c| c.2 * sign).reduce(f32::min)?;
      ahead
        .into_iter()
        .filter(|c| c.2 * sign - nearest_row < same_row)
        .min_by(|a, b| a.1.abs().total_cmp(&b.1.abs()))
        .map(|(i, ..)| i)
    }
  }
}

/// Moves the keyboard selection: from the search box, Down enters the top
/// row at the window nearest the centre, under the box; within the grid,
/// between windows, with Up from the top row returning to the box.
fn move_highlight(o: &mut Overlay, direction: Direction) {
  let next = match highlighted_index(o) {
    None if direction == Direction::Down => match entry_point(o) {
      Some(next) => Some(next),
      None => return,
    },
    None => return,
    Some(from) => match neighbour(o, from, direction) {
      Some(next) => Some(next),
      None if direction == Direction::Up => None,
      None => return,
    },
  };
  set_highlight(o, next);
}

/// The window Down from the search box lands on: the top-row window nearest
/// the centre, under the box. Ties go to the left one.
fn entry_point(o: &Overlay) -> Option<usize> {
  let order = layout_order(o);
  let first = *order.first()?;
  let centre_y = |i: usize| o.slots[i].to.top + o.slots[i].to.height / 2.0;
  let centre_x = |i: usize| o.slots[i].to.left + o.slots[i].to.width / 2.0;
  let middle = (o.area.left + o.area.right) as f32 / 2.0;
  // Layout order lists the top row first, left to right, and min_by keeps
  // the first of equals.
  order
    .iter()
    .copied()
    .take_while(|&i| (centre_y(i) - centre_y(first)).abs() < o.gap as f32 / 2.0)
    .min_by(|&a, &b| {
      (centre_x(a) - middle)
        .abs()
        .total_cmp(&(centre_x(b) - middle).abs())
    })
}

/// Tab and Shift+Tab: the next or previous window in layout order,
/// wrapping. Does nothing while the search box has focus.
fn cycle_highlight(o: &mut Overlay, backwards: bool) {
  let Some(current) = highlighted_index(o) else {
    return;
  };
  let order = layout_order(o);
  let Some(pos) = order.iter().position(|&i| i == current) else {
    return;
  };
  let n = order.len();
  let next = if backwards {
    order[(pos + n - 1) % n]
  } else {
    order[(pos + 1) % n]
  };
  set_highlight(o, Some(next));
}

/// A character typed while open. With the search box focused it edits the
/// text. With a window selected, `/` returns focus to the box, and any other
/// character returns focus and is typed into it.
fn on_char(unit: u16) {
  with(|o| {
    if leaving(o) {
      return;
    }
    reset_blink(o);
    // AltGr arrives as Ctrl+Alt and does type characters.
    let ctrl = key_down(VK_CONTROL) && !key_down(VK_MENU);
    if o.highlight.is_some() {
      if unit == u16::from(b'/') {
        set_highlight(o, None);
        return;
      }
      // Editing keys like Backspace only apply while the box has focus.
      if unit < 0x20 || unit == 0x7F || ctrl {
        return;
      }
      set_highlight(o, None);
    }
    match unit {
      0x08 => o.field.backspace(false),
      // Ctrl+Backspace.
      0x7F => o.field.backspace(true),
      0xD800..=0xDBFF => {
        o.high_surrogate = Some(unit);
        return;
      }
      0xDC00..=0xDFFF => {
        let Some(high) = o.high_surrogate.take() else {
          return;
        };
        o.field.insert(&[high, unit]);
      }
      // Other control characters: Enter, Esc and Tab are handled on key
      // down, and Ctrl+letter shortcuts arrive here as 0x01..0x1A.
      u if u < 0x20 || ctrl => return,
      u => o.field.insert(&[u]),
    }
    update_filter(o);
  });
}

fn key_down(key: VIRTUAL_KEY) -> bool {
  unsafe { GetKeyState(key.0 as i32) < 0 }
}

/// Keys that aren't text: editing and caret keys in the search box, and
/// navigation, Enter and Esc. Returns false for keys it doesn't handle.
fn on_key(key: VIRTUAL_KEY) -> bool {
  let ctrl = key_down(VK_CONTROL);
  let shift = key_down(VK_SHIFT);
  let action = with(|o| {
    if leaving(o) {
      return Some(KeyAction::None);
    }
    reset_blink(o);
    if key == VK_ESCAPE {
      // From a window, close outright; from the box, clear it first.
      if o.highlight.is_none() && !o.field.is_empty() {
        o.field.clear();
        update_filter(o);
        return Some(KeyAction::None);
      }
      return Some(KeyAction::Close);
    }
    if key == VK_RETURN {
      // Activates the selected window, or selects the first one.
      return Some(match highlighted_index(o) {
        Some(index) => KeyAction::Activate(index),
        None => {
          let first = layout_order(o).first().copied();
          set_highlight(o, first);
          KeyAction::None
        }
      });
    }
    if key == VK_TAB {
      cycle_highlight(o, shift);
      return Some(KeyAction::None);
    }
    let direction = match key {
      VK_LEFT => Some(Direction::Left),
      VK_RIGHT => Some(Direction::Right),
      VK_UP => Some(Direction::Up),
      VK_DOWN => Some(Direction::Down),
      _ => None,
    };
    if o.highlight.is_some() {
      if let Some(direction) = direction {
        move_highlight(o, direction);
      }
      return direction.map(|_| KeyAction::None);
    }
    // The search box has focus: Down enters the grid, and Left and Right
    // move the caret.
    if let Some(direction) = direction
      && matches!(direction, Direction::Up | Direction::Down)
    {
      move_highlight(o, direction);
      return Some(KeyAction::None);
    }
    let motion = match key {
      VK_LEFT if ctrl => Motion::WordLeft,
      VK_LEFT => Motion::Left,
      VK_RIGHT if ctrl => Motion::WordRight,
      VK_RIGHT => Motion::Right,
      VK_HOME => Motion::Home,
      VK_END => Motion::End,
      VK_DELETE => {
        o.field.delete(ctrl);
        update_filter(o);
        return Some(KeyAction::None);
      }
      VK_A if ctrl => {
        o.field.select_all();
        draw_search(o);
        apply(o, o.openness);
        return Some(KeyAction::None);
      }
      _ => return None,
    };
    o.field.move_caret(motion, shift);
    draw_search(o);
    apply(o, o.openness);
    Some(KeyAction::None)
  });
  match action {
    Some(KeyAction::Close) => close(),
    Some(KeyAction::Activate(index)) => activate(index),
    Some(KeyAction::None) => {}
    None => return false,
  }
  true
}

enum KeyAction {
  None,
  Close,
  Activate(usize),
}

fn on_middle_click(lparam: LPARAM) {
  let (x, y) = mouse_point(lparam);
  let target = with(|o| {
    if o.handing_off || o.animation.is_some() {
      return None;
    }
    let index = hit_test(o, x, y)?;
    watch_close(o, index)
  });
  if let Some((hwnd, pid, hosted)) = target {
    request_close(hwnd, pid, hosted);
  }
}

/// Arrow over the backdrop and the search box's clear button, text cursor
/// over the rest of the box, pointing hand over a window or card.
fn update_cursor() {
  let cursor = with(|o| {
    if leaving(o) {
      return IDC_ARROW;
    }
    match o.search_hover {
      SearchHit::Box => return IDC_IBEAM,
      SearchHit::Clear => return IDC_ARROW,
      SearchHit::Outside => {}
    }
    if slot_under_cursor(o).is_some() {
      IDC_HAND
    } else {
      IDC_ARROW
    }
  });
  unsafe {
    if let Ok(cursor) = LoadCursorW(None, cursor) {
      SetCursor(Some(cursor));
    }
  }
}

/// The top window: never hit by the mouse, so clicks and hovers
/// reach the overlay below (same thread, so HTTRANSPARENT passes them on).
extern "system" fn top_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
  match msg {
    WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
    WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
    _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
  }
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
  match msg {
    WM_MOUSEACTIVATE if with(|o| o.yielding_focus) => LRESULT(MA_NOACTIVATEANDEAT as isize),
    WM_KEYDOWN if on_key(VIRTUAL_KEY(wparam.0 as u16)) => LRESULT(0),
    WM_TIMER if wparam.0 == CARET_TIMER => {
      on_blink();
      LRESULT(0)
    }
    WM_TIMER if wparam.0 == hosted_close::TIMER => {
      hosted_close::recover(hwnd);
      LRESULT(0)
    }
    WM_PENDING_EVENTS => {
      on_pending_events();
      LRESULT(0)
    }
    WM_CAPTURES_STARTED => {
      on_captures_started();
      LRESULT(0)
    }
    WM_CAPTURE_FRAMES => {
      on_capture_frames();
      LRESULT(0)
    }
    WM_TIMER if wparam.0 == HANDOVER_TIMER => {
      on_handover();
      LRESULT(0)
    }
    WM_TIMER if wparam.0 == NEW_WINDOWS_TIMER => {
      on_new_windows();
      LRESULT(0)
    }
    WM_CHAR => {
      on_char(wparam.0 as u16);
      LRESULT(0)
    }
    WM_SETCURSOR if (lparam.0 & 0xFFFF) as u32 == HTCLIENT => {
      update_cursor();
      LRESULT(1)
    }
    WM_MOUSEMOVE => {
      on_mouse_move();
      LRESULT(0)
    }
    WM_MOUSELEAVE => {
      with(|o| {
        o.tracking_leave = false;
        set_hover(o, None);
        if o.search_hover != SearchHit::Outside {
          o.search_hover = SearchHit::Outside;
          refresh_search(o);
        }
      });
      LRESULT(0)
    }
    WM_LBUTTONDOWN => {
      on_button_down(lparam);
      LRESULT(0)
    }
    WM_LBUTTONDBLCLK => {
      on_double_click(lparam);
      LRESULT(0)
    }
    WM_LBUTTONUP => {
      // A press in the search box was handled on the way down.
      if !end_drag() {
        on_click(lparam);
      }
      LRESULT(0)
    }
    WM_CAPTURECHANGED => {
      with(|o| o.dragging = false);
      LRESULT(0)
    }
    WM_MBUTTONUP => {
      on_middle_click(lparam);
      LRESULT(0)
    }
    WM_RBUTTONUP => {
      if !with(|o| leaving(o)) {
        close();
      }
      LRESULT(0)
    }
    WM_ACTIVATE if (wparam.0 & 0xFFFF) as u32 == WA_INACTIVE => {
      unsafe {
        let _ = PostMessageW(Some(hwnd), WM_DISMISS, WPARAM(0), LPARAM(0));
      }
      LRESULT(0)
    }
    WM_DISMISS => {
      dismiss_for_focus_loss();
      LRESULT(0)
    }
    _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
  }
}
