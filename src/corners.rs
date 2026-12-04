//! Rounded corners for window thumbnails.
//!
//! Windows 11 rounds window corners only when compositing the real window,
//! so DWM thumbnails are square: outside each rounded corner they show a
//! sliver of the window's own content. Thumbnails are drawn above all of
//! the overlay's own content, so the corners are covered from a second,
//! click-through window above it: four small caps per thumbnail, each a
//! piece of the blurred backdrop cut to the outside of the corner's curve.

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Direct2D::Common::{
  D2D_SIZE_F, D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_END_CLOSED, D2D1_FILL_MODE_WINDING,
};
use windows::Win32::Graphics::Direct2D::{
  D2D1_ARC_SEGMENT, D2D1_ARC_SIZE_SMALL, D2D1_SWEEP_DIRECTION_CLOCKWISE, ID2D1Bitmap1,
  ID2D1DeviceContext, ID2D1Geometry, ID2D1PathGeometry,
};
use windows::Win32::Graphics::DirectComposition::{IDCompositionSurface, IDCompositionVisual3};
use windows::Win32::Graphics::Dwm::{
  DWM_WINDOW_CORNER_PREFERENCE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND,
  DWMWCP_ROUNDSMALL, DwmGetWindowAttribute,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::IsZoomed;
use windows::core::{Interface, Result};
use windows_numerics::{Matrix3x2, Vector2};

use crate::enumerate::Rect;
use crate::gfx::Gfx;

/// Windows 11's corner radii, at 96 DPI.
const RADIUS: f32 = 8.0;
const RADIUS_SMALL: f32 = 4.0;
/// How much further out than the window's curve the caps cut, in the
/// window's own pixels (so scaled with the thumbnail), to keep the window's
/// border without leaving a sliver of it outside; see `draw`.
pub const BORDER_ALLOWANCE: f32 = 0.5;

/// The corner radius Windows gives `hwnd`, in its own pixels; 0 if its
/// corners are square.
pub fn radius(hwnd: HWND, frame: Rect, work: Rect) -> f32 {
  unsafe {
    if IsZoomed(hwnd).as_bool() {
      return 0.0;
    }
    let mut pref = DWM_WINDOW_CORNER_PREFERENCE::default();
    let _ = DwmGetWindowAttribute(
      hwnd,
      DWMWA_WINDOW_CORNER_PREFERENCE,
      &mut pref as *mut _ as _,
      size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
    );
    let base = match pref {
      DWMWCP_DONOTROUND => return 0.0,
      DWMWCP_ROUNDSMALL => RADIUS_SMALL,
      _ => RADIUS,
    };
    // Snapped windows aren't rounded either. There's no API for that, so
    // treat a window touching two or more work-area edges as snapped.
    let touches = [
      frame.left <= work.left + 1,
      frame.top <= work.top + 1,
      frame.right >= work.right - 1,
      frame.bottom >= work.bottom - 1,
    ]
    .into_iter()
    .filter(|&t| t)
    .count();
    if touches >= 2 {
      return 0.0;
    }
    base * GetDpiForWindow(hwnd) as f32 / 96.0
  }
}

/// One corner's cap, and how it was last drawn: position, size, and the
/// radius and border allowance in hundredths of a pixel.
pub struct Cap {
  visual: IDCompositionVisual3,
  surface: Option<IDCompositionSurface>,
  drawn: Option<(i32, i32, i32, i32, i32)>,
}

/// Places the caps for a thumbnail drawn at `dest` (overlay client
/// coordinates) at `scale` times the window's size, with corners of
/// `radius` pixels, creating them under `root` if needed. `backdrop` is the
/// blurred backdrop, drawn at `offset`.
#[allow(clippy::too_many_arguments)]
pub fn update(
  gfx: &Gfx,
  root: &IDCompositionVisual3,
  caps: &mut Vec<Cap>,
  dest: RECT,
  radius: f32,
  scale: f32,
  backdrop: &ID2D1Bitmap1,
  offset: (f32, f32),
  opacity: f32,
) -> Result<()> {
  let n = radius.ceil() as i32;
  let (w, h) = (dest.right - dest.left, dest.bottom - dest.top);
  if opacity == 0.0 || radius < 0.5 || w < 2 * n || h < 2 * n {
    for cap in caps.iter() {
      unsafe { cap.visual.SetOpacity2(0.0)? };
    }
    return Ok(());
  }
  if caps.is_empty() {
    for _ in 0..4 {
      let visual = gfx.visual()?;
      unsafe { root.AddVisual(&visual, true, None)? };
      caps.push(Cap {
        visual,
        surface: None,
        drawn: None,
      });
    }
  }
  // The window's border is a pixel wide in the window, so it shrinks with
  // the thumbnail; so does how far outside the curve the caps cut.
  let allowance = BORDER_ALLOWANCE * scale;
  let hundredths = |v: f32| (v * 100.0).round() as i32;
  let origins = [
    (dest.left, dest.top),
    (dest.right - n, dest.top),
    (dest.right - n, dest.bottom - n),
    (dest.left, dest.bottom - n),
  ];
  for (corner, (cap, (x, y))) in caps.iter_mut().zip(origins).enumerate() {
    let key = (x, y, n, hundredths(radius), hundredths(allowance));
    if cap.drawn != Some(key) {
      if cap.drawn.is_none_or(|(_, _, size, _, _)| size != n) {
        let surface = gfx.surface(n, n)?;
        unsafe { cap.visual.SetContent(&surface)? };
        cap.surface = Some(surface);
      }
      let surface = cap.surface.as_ref().unwrap();
      gfx.draw(surface, |dc| {
        draw(dc, corner, n, radius, allowance, backdrop, offset, (x, y))
      })?;
      cap.drawn = Some(key);
    }
    unsafe {
      cap.visual.SetOffsetX2(x as f32)?;
      cap.visual.SetOffsetY2(y as f32)?;
      cap.visual.SetOpacity2(opacity)?;
    }
  }
  Ok(())
}

/// Removes a thumbnail's caps from `root`.
pub fn remove(root: &IDCompositionVisual3, caps: &mut Vec<Cap>) {
  for cap in caps.drain(..) {
    unsafe {
      let _ = root.RemoveVisual(&cap.visual);
    }
  }
}

/// Draws one cap: the backdrop under it, outside the corner's curve.
/// Corners go clockwise from the top left.
///
/// The thumbnail shows the window's thin border right on the curve, so the
/// cap cuts along a circle `allowance` larger (same centre) to leave the
/// border visible rather than shaving it off with the cap's edge.
#[allow(clippy::too_many_arguments)]
fn draw(
  dc: &ID2D1DeviceContext,
  corner: usize,
  n: i32,
  r: f32,
  allowance: f32,
  backdrop: &ID2D1Bitmap1,
  offset: (f32, f32),
  at: (i32, i32),
) -> Result<()> {
  let n = n as f32;
  let big = r + allowance;
  // Where the larger circle crosses the cap's two outer edges, measured from
  // the outer corner.
  let d = r - (big * big - r * r).sqrt();
  let pt = |x: f32, y: f32| Vector2 { x, y };
  // The outer corner, then the curve's two ends, clockwise.
  let (outer, from, to) = match corner {
    0 => (pt(0.0, 0.0), pt(0.0, d), pt(d, 0.0)),
    1 => (pt(n, 0.0), pt(n - d, 0.0), pt(n, d)),
    2 => (pt(n, n), pt(n, n - d), pt(n - d, n)),
    _ => (pt(0.0, n), pt(d, n), pt(0.0, n - d)),
  };
  unsafe {
    dc.Clear(None);
    if d <= 0.0 {
      // Too small a corner to leave anything outside the border.
      return Ok(());
    }
    let path: ID2D1PathGeometry = dc.GetFactory()?.CreatePathGeometry()?;
    let sink = path.Open()?;
    sink.SetFillMode(D2D1_FILL_MODE_WINDING);
    sink.BeginFigure(outer, D2D1_FIGURE_BEGIN_FILLED);
    sink.AddLine(from);
    sink.AddArc(&D2D1_ARC_SEGMENT {
      point: to,
      size: D2D_SIZE_F {
        width: big,
        height: big,
      },
      rotationAngle: 0.0,
      sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
      arcSize: D2D1_ARC_SIZE_SMALL,
    });
    sink.EndFigure(D2D1_FIGURE_END_CLOSED);
    sink.Close()?;
    // The backdrop's pixel (bx, by) is shown at (bx, by) + offset in the
    // overlay, and this cap's origin is at `at`.
    let brush = dc.CreateBitmapBrush(backdrop, None, None)?;
    brush.SetTransform(&Matrix3x2::translation(
      offset.0 - at.0 as f32,
      offset.1 - at.1 as f32,
    ));
    dc.FillGeometry(&path.cast::<ID2D1Geometry>()?, &brush, None);
  }
  Ok(())
}
