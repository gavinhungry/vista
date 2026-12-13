//! The search box at the top of the overview: its geometry, hit-testing and
//! drawing, and the blinking caret. The text itself is `search::Field`.

use std::cell::Cell;

use windows::Win32::Graphics::Direct2D::Common::{
  D2D1_COLOR_F, D2D1_COMPOSITE_MODE_SOURCE_OVER, D2D1_GRADIENT_STOP,
};
use windows::Win32::Graphics::Direct2D::{
  CLSID_D2D1Shadow, D2D1_ANTIALIAS_MODE_ALIASED, D2D1_BUFFER_PRECISION_8BPC_UNORM_SRGB,
  D2D1_COLOR_INTERPOLATION_MODE_STRAIGHT, D2D1_COLOR_SPACE_SRGB, D2D1_DRAW_TEXT_OPTIONS_NONE,
  D2D1_EXTEND_MODE_CLAMP, D2D1_INTERPOLATION_MODE_LINEAR, D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES,
  D2D1_PRIMITIVE_BLEND_COPY, D2D1_PRIMITIVE_BLEND_SOURCE_OVER, D2D1_PROPERTY_TYPE_FLOAT,
  D2D1_PROPERTY_TYPE_VECTOR4, D2D1_ROUNDED_RECT, D2D1_SHADOW_PROP_BLUR_STANDARD_DEVIATION,
  D2D1_SHADOW_PROP_COLOR, ID2D1Bitmap1, ID2D1DeviceContext,
};
use windows::Win32::Graphics::DirectComposition::IDCompositionSurface;
use windows::Win32::Graphics::DirectWrite::{
  DWRITE_HIT_TEST_METRICS, DWRITE_MEASURING_MODE_NATURAL, DWRITE_TEXT_ALIGNMENT_LEADING,
  DWRITE_TEXT_METRICS, IDWriteTextFormat, IDWriteTextLayout,
};
use windows::Win32::System::Registry::{
  HKEY_CURRENT_USER, RRF_RT_REG_BINARY, RRF_RT_REG_DWORD, RegGetValueW,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{GetCaretBlinkTime, SetTimer};
use windows::core::{BOOL, PCWSTR, Result, w};
use windows_numerics::{Matrix3x2, Vector2};

use super::{CARET_TIMER, Overlay, RectF, scale, with};
use crate::gfx::{self, Gfx};
use crate::log;
use crate::search::Field;

/// Search box size, padding, font size and the space above and below it, at
/// 96 DPI. The box is pill-shaped.
pub(super) const SEARCH_WIDTH: i32 = 440;
pub(super) const SEARCH_HEIGHT: i32 = 40;
const SEARCH_PADDING: i32 = 14;
const SEARCH_FONT: i32 = 14;
pub(super) const SEARCH_MARGIN: i32 = 24;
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

/// The search box: its surface (larger than the pill, for its shadow), and
/// the pill's place and size in client coordinates.
pub(super) struct SearchBox {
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

/// Text area of the search box and the caret position in pixels.
struct SearchText {
  layout: IDWriteTextLayout,
  caret: f32,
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
    let (_, first) = hit(0)?;
    let line = (first.top, first.top + first.height);
    let caret = if field.is_empty() {
      0.0
    } else {
      hit(field.caret())?.0
    };
    Ok(SearchText {
      layout,
      caret,
      line,
    })
  }
}

// A contiguous UTF-16 range can span disjoint visual runs. DirectWrite
// reports the required capacity even when the initial buffer is too small.
fn selection_regions(
  layout: &IDWriteTextLayout,
  start: usize,
  end: usize,
) -> Result<Vec<DWRITE_HIT_TEST_METRICS>> {
  let mut regions = vec![DWRITE_HIT_TEST_METRICS::default(); 1];
  let mut count = 0;
  let hit = |regions: &mut [DWRITE_HIT_TEST_METRICS], count: &mut u32| unsafe {
    layout.HitTestTextRange(
      start as u32,
      (end - start) as u32,
      0.0,
      0.0,
      Some(regions),
      count,
    )
  };
  let result = hit(&mut regions, &mut count);
  if count as usize > regions.len() {
    regions.resize(count as usize, DWRITE_HIT_TEST_METRICS::default());
    hit(&mut regions, &mut count)?;
  } else {
    result?;
  }
  regions.truncate(count as usize);
  Ok(regions)
}

#[test]
fn mixed_direction_selection_has_a_visual_gap() -> Result<()> {
  use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT_NORMAL, DWriteCreateFactory, IDWriteFactory,
  };
  let text: Vec<u16> = "abc אבג xyz".encode_utf16().collect();
  let layout = unsafe {
    let factory: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
    let format = factory.CreateTextFormat(
      w!("Segoe UI"),
      None,
      DWRITE_FONT_WEIGHT_NORMAL,
      DWRITE_FONT_STYLE_NORMAL,
      DWRITE_FONT_STRETCH_NORMAL,
      20.0,
      w!(""),
    )?;
    factory.CreateTextLayout(&text, &format, 600.0, 40.0)?
  };
  // Select "bc " and the first Hebrew letter. The two unselected Hebrew
  // letters appear between them, not after the highlighted range.
  let mut regions = selection_regions(&layout, 1, 5)?;
  regions.sort_by(|a, b| a.left.total_cmp(&b.left));
  assert_eq!(regions.len(), 2);
  assert!(regions[0].left + regions[0].width < regions[1].left);
  assert_eq!(regions[1].textPosition, 4);
  assert_eq!(regions[1].length, 1);
  Ok(())
}

/// Which part of the search box the mouse is over.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum SearchHit {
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
pub(super) fn search_hit(o: &Overlay, x: f32, y: f32) -> SearchHit {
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
pub(super) fn search_pos_at(o: &Overlay, x: f32) -> usize {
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
  // A hit on a character's trailing half puts the caret after it.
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

    // A little lighter (or in light mode, whiter) when hovered. Focused, as
    // in WinUI's TextBox, it goes denser instead, and that wins over hover.
    let c = &sb.colors;
    let fill = if focused {
      c.fill_focus
    } else if hover == SearchHit::Outside {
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
    let (start, end) = field.selection();
    let selection = if focused && start < end {
      selection_regions(&st.layout, start, end)?
    } else {
      Vec::new()
    };

    dc.PushAxisAlignedClip(
      &gfx::rect_f(left, 0.0, right, h),
      D2D1_ANTIALIAS_MODE_ALIASED,
    );
    let (line_top, line_bottom) = (st.line.0 + dy, st.line.1 + dy);
    for region in selection {
      let left = x + region.left;
      dc.FillRectangle(
        &gfx::rect_f(left, line_top, left + region.width, line_bottom),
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
pub(super) fn draw_search(o: &Overlay) {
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
      o.input.filtering(),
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
pub(super) fn refresh_search(o: &Overlay) {
  draw_search(o);
  if let Some(scene) = &o.scene {
    unsafe {
      let _ = scene.gfx.dcomp.Commit();
    }
  }
}

/// Shows the caret and restarts its blink, as after typing or moving it.
pub(super) fn reset_blink(o: &mut Overlay) {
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
pub(super) fn on_blink() {
  with(|o| {
    if !o.input.filtering() || o.search.is_none() {
      return;
    }
    o.caret_on = !o.caret_on;
    refresh_search(o);
  });
}

/// Creates the search box's surface for a pill at `rect`, in client
/// coordinates, with room around it for its shadow.
pub(super) fn setup_search(o: &mut Overlay, rect: RectF) -> Result<()> {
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
  fill_focus: D2D1_COLOR_F,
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
        fill_focus: white(1.0),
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
        fill_focus: gfx::color(20, 20, 24, 0.8),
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
