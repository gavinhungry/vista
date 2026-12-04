//! DWM thumbnail ownership and back-to-front registration order. The Explorer
//! thumbnail has its own destination below the cards/search composition tree.
use std::cell::Cell;

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Dwm::{
  DWM_THUMBNAIL_PROPERTIES, DWM_TNP_OPACITY, DWM_TNP_RECTDESTINATION, DWM_TNP_RECTSOURCE,
  DWM_TNP_VISIBLE, DwmQueryThumbnailSourceSize, DwmRegisterThumbnail, DwmUnregisterThumbnail,
  DwmUpdateThumbnailProperties,
};
use windows::core::Result;

use crate::enumerate::{Rect, Role, Surface, process_id};
use crate::log;

struct Thumbnail(isize);

impl Drop for Thumbnail {
  fn drop(&mut self) {
    unsafe {
      let _ = DwmUnregisterThumbnail(self.0);
    }
  }
}

pub struct Layer {
  pub source: Surface,
  thumb: Thumbnail,
  size: (i32, i32),
  last: Cell<Option<(Rect, Rect, u8)>>,
  failed: Cell<bool>,
}

impl Layer {
  #[cfg(test)]
  pub fn visible(&self) -> bool {
    self.last.get().is_some_and(|(_, _, alpha)| alpha != 0)
  }

  fn update_source(&mut self, source: Surface) {
    if (self.source.bounds.width(), self.source.bounds.height())
      != (source.bounds.width(), source.bounds.height())
      && let Ok(size) = unsafe { DwmQueryThumbnailSourceSize(self.thumb.0) }
    {
      self.size = (size.cx, size.cy);
    }
    self.source = source;
  }

  fn new(target: HWND, source: Surface) -> Result<Self> {
    unsafe {
      let thumb = Thumbnail(DwmRegisterThumbnail(target, source.hwnd)?);
      let size = DwmQueryThumbnailSourceSize(thumb.0)?;
      Ok(Self {
        source,
        thumb,
        size: (size.cx, size.cy),
        last: Cell::default(),
        failed: Cell::default(),
      })
    }
  }

  pub fn place(&self, screen: Rect, work: Rect, opacity: f32) {
    let (src, dst, alpha) = self
      .source
      .placement(screen, work, self.size)
      .map(|(s, d)| (s, d, (opacity * 255.0).round() as u8))
      .unwrap_or_default();
    self.set_placement(src, dst, alpha);
  }

  fn set_placement(&self, src: Rect, dst: Rect, alpha: u8) {
    if self.last.get() == Some((src, dst, alpha)) {
      return;
    }
    let rect = |r: Rect| RECT {
      left: r.left,
      top: r.top,
      right: r.right,
      bottom: r.bottom,
    };
    let mut props = DWM_THUMBNAIL_PROPERTIES {
      dwFlags: DWM_TNP_VISIBLE,
      fVisible: (alpha != 0).into(),
      ..Default::default()
    };
    if alpha != 0 {
      props.dwFlags |= DWM_TNP_RECTSOURCE | DWM_TNP_RECTDESTINATION | DWM_TNP_OPACITY;
      props.rcSource = rect(src);
      props.rcDestination = rect(dst);
      props.opacity = alpha;
    }
    match unsafe { DwmUpdateThumbnailProperties(self.thumb.0, &props) } {
      Ok(()) => self.last.set(Some((src, dst, alpha))),
      Err(e) if !self.failed.replace(true) => log!(
        "updating {:?} thumbnail {:?}: {e}",
        self.source.role,
        self.source.hwnd
      ),
      Err(_) => {}
    }
  }
}

#[derive(Default)]
pub struct Stack {
  layers: Vec<Layer>,
}

impl Stack {
  pub fn front_to_back(&self) -> impl Iterator<Item = &Surface> {
    self.layers.iter().rev().map(|layer| &layer.source)
  }

  pub fn has_desktop(&self) -> bool {
    self
      .layers
      .first()
      .is_some_and(|layer| layer.source.role == Role::Desktop)
  }

  pub fn moving(&self, hwnd: HWND) -> Option<&Layer> {
    self
      .layers
      .iter()
      .find(|l| l.source.hwnd == hwnd && l.source.role == Role::Moving)
  }

  pub fn remove(&mut self, hwnd: HWND) {
    self.layers.retain(|l| l.source.hwnd != hwnd);
  }

  pub fn settle(&mut self) {
    self.layers.retain(|l| l.source.role == Role::Moving);
  }

  pub fn details(&self, work: Rect, opacity: f32) {
    for layer in &self.layers {
      if layer.source.role != Role::Moving {
        layer.place(layer.source.frame, work, opacity);
      }
    }
  }

  pub fn push(&mut self, target: HWND, s: Surface) -> bool {
    if s.pid == 0 || process_id(s.hwnd) != s.pid {
      return false;
    }
    match Layer::new(target, s) {
      Ok(layer) => {
        self.layers.push(layer);
        true
      }
      Err(e) => {
        log!("registering {:?} thumbnail {:?}: {e}", s.role, s.hwnd);
        false
      }
    }
  }

  /// Remove vanished entries, reuse the still-ordered prefix, then rebuild
  /// only the suffix whose relative registration order must change.
  pub fn sync(&mut self, base: HWND, windows: HWND, mut sources: Vec<Surface>) {
    let same = |a: &Surface, b: &Surface| a.hwnd == b.hwnd && a.pid == b.pid && a.role == b.role;
    // Shell is on an independent lower HWND; its registration order doesn't
    // constrain app registrations. Keep it while repairing the app stack.
    let shell = sources
      .iter()
      .position(|s| s.role == Role::Desktop)
      .map(|i| sources.remove(i));
    let mut existing = std::mem::take(&mut self.layers);
    if let Some(shell) = shell {
      if let Some(i) = existing.iter().position(|l| same(&l.source, &shell)) {
        let mut layer = existing.remove(i);
        layer.update_source(shell);
        self.layers.push(layer);
      } else if !self.push(base, shell) {
        sources.retain(|s| s.role == Role::Moving);
      }
    } else {
      sources.retain(|s| s.role == Role::Moving);
    }
    existing.retain(|layer| sources.iter().any(|s| same(&layer.source, s)));
    let prefix = existing
      .iter()
      .zip(&sources)
      .take_while(|(l, s)| same(&l.source, s))
      .count();
    let suffix = existing.split_off(prefix);
    for (mut layer, &source) in existing.into_iter().zip(&sources) {
      layer.update_source(source);
      self.layers.push(layer);
    }
    for &source in &sources[prefix..] {
      if self.push(windows, source) {
        // A reorder creates a hidden registration even for a previously
        // visible window. Prime it before releasing the old handle.
        if let Some((src, dst, alpha)) = suffix
          .iter()
          .find(|l| same(&l.source, &source))
          .and_then(|l| l.last.get())
        {
          self.layers.last().unwrap().set_placement(src, dst, alpha);
        }
      }
    }
  }
}

/// Independent from eased movement: fade immediately on entry, and only
/// during the final 150 ms of the landing. Reverse from the displayed alpha.
pub fn detail_alpha(from: f32, opening: bool, elapsed: f64, duration: f64) -> f32 {
  if opening {
    let fade = (0.070 * f64::from(from)).min(duration);
    if fade <= 0.0 {
      return 0.0;
    }
    from * (1.0 - (elapsed / fade).clamp(0.0, 1.0) as f32)
  } else {
    let fade = (0.150 * f64::from(1.0 - from)).min(duration);
    if fade <= 0.0 {
      return 1.0;
    }
    let t = ((elapsed - (duration - fade)) / fade).clamp(0.0, 1.0) as f32;
    from + (1.0 - from) * t
  }
}

#[cfg(test)]
mod tests {
  use super::detail_alpha;

  #[test]
  fn passive_fade_has_independent_endpoints() {
    assert_eq!(detail_alpha(1.0, true, 0.0, 0.250), 1.0);
    assert_eq!(detail_alpha(1.0, true, 0.070, 0.250), 0.0);
    assert_eq!(detail_alpha(0.0, false, 0.090, 0.250), 0.0);
    let landing = detail_alpha(0.0, false, 0.160, 0.250);
    assert!((landing - 0.4).abs() < 0.001);
    assert_eq!(detail_alpha(landing, true, 0.0, 0.010), landing);
    assert_eq!(detail_alpha(landing, true, 0.010, 0.010), 0.0);
    assert_eq!(detail_alpha(landing, false, 0.0, 0.010), landing);
    assert_eq!(detail_alpha(landing, false, 0.010, 0.010), 1.0);
  }
}
