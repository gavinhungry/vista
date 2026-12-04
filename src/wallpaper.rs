//! The desktop wallpaper, rendered as the overlay backdrop: once as-is and
//! once blurred and dimmed, so the overlay can fade between them.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use windows::Win32::Foundation::{COLORREF, GENERIC_READ};
use windows::Win32::Graphics::Direct2D::Common::{
  D2D_RECT_F, D2D1_BORDER_MODE_HARD, D2D1_COLOR_F, D2D1_COMPOSITE_MODE_SOURCE_OVER,
};
use windows::Win32::Graphics::Direct2D::{
  CLSID_D2D1GaussianBlur, D2D1_GAUSSIANBLUR_OPTIMIZATION_QUALITY,
  D2D1_GAUSSIANBLUR_PROP_BORDER_MODE, D2D1_GAUSSIANBLUR_PROP_OPTIMIZATION,
  D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC,
  D2D1_INTERPOLATION_MODE_LINEAR, D2D1_PROPERTY_TYPE_ENUM, D2D1_PROPERTY_TYPE_FLOAT, ID2D1Bitmap1,
};
use windows::Win32::Graphics::DirectComposition::IDCompositionSurface;
use windows::Win32::Graphics::Imaging::{
  CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICImagingFactory,
  WICBitmapDitherTypeNone, WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree};
use windows::Win32::UI::Shell::{
  DESKTOP_WALLPAPER_POSITION, DWPOS_CENTER, DWPOS_FILL, DWPOS_FIT, DWPOS_SPAN, DWPOS_STRETCH,
  DWPOS_TILE, DesktopWallpaper, IDesktopWallpaper,
};
use windows::Win32::UI::WindowsAndMessaging::{
  SPI_GETDESKWALLPAPER, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
};
use windows::core::{HSTRING, Result};

use crate::enumerate::Rect;
use crate::gfx::{self, Gfx};
use crate::log;

const DIM: f32 = 0.4;
/// Blur standard deviation at 96 DPI.
const BLUR: f32 = 30.0;

#[derive(Debug, Clone, PartialEq)]
pub struct Source {
  path: Option<PathBuf>,
  modified: Option<SystemTime>,
  position: DESKTOP_WALLPAPER_POSITION,
  color: COLORREF,
  monitor: Rect,
  virtual_screen: Rect,
  dpi: u32,
}

pub struct Backdrop {
  pub source: Source,
  pub sharp: IDCompositionSurface,
  pub blurred: IDCompositionSurface,
  /// The blurred backdrop as a bitmap, for drawing pieces of it elsewhere.
  pub blurred_bitmap: ID2D1Bitmap1,
}

/// Describes the wallpaper currently shown on `monitor`.
pub fn current(monitor: Rect, virtual_screen: Rect, dpi: u32) -> Source {
  let mut path = None;
  let mut position = DWPOS_FILL;
  let mut color = COLORREF(0);
  unsafe {
    if let Ok(dw) =
      CoCreateInstance::<_, IDesktopWallpaper>(&DesktopWallpaper, None, CLSCTX_INPROC_SERVER)
    {
      position = dw.GetPosition().unwrap_or(DWPOS_FILL);
      color = dw.GetBackgroundColor().unwrap_or_default();
      let count = dw.GetMonitorDevicePathCount().unwrap_or(0);
      for i in 0..count {
        let Ok(id) = dw.GetMonitorDevicePathAt(i) else {
          continue;
        };
        if dw
          .GetMonitorRECT(id)
          .is_ok_and(|r| Rect::from(r) == monitor)
          && let Ok(p) = dw.GetWallpaper(id)
        {
          path = p
            .to_string()
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
          CoTaskMemFree(Some(p.0 as _));
        }
        CoTaskMemFree(Some(id.0 as _));
      }
    }
  }
  // Slideshows and Spotlight may not report a file; the transcoded copy
  // Windows keeps of the current wallpaper covers those.
  let path = path
    .filter(|p| p.is_file())
    .or_else(|| spi_wallpaper().filter(|p| p.is_file()))
    .or_else(|| {
      let appdata = std::env::var_os("APPDATA")?;
      let p = Path::new(&appdata).join(r"Microsoft\Windows\Themes\TranscodedWallpaper");
      p.is_file().then_some(p)
    });
  let modified = path
    .as_ref()
    .and_then(|p| p.metadata().ok()?.modified().ok());
  Source {
    path,
    modified,
    position,
    color,
    monitor,
    virtual_screen,
    dpi,
  }
}

fn spi_wallpaper() -> Option<PathBuf> {
  let mut buf = [0u16; 1024];
  unsafe {
    SystemParametersInfoW(
      SPI_GETDESKWALLPAPER,
      buf.len() as u32,
      Some(buf.as_mut_ptr() as _),
      SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
    )
    .ok()?;
  }
  let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
  (len > 0).then(|| PathBuf::from(String::from_utf16_lossy(&buf[..len])))
}

fn load_image(gfx: &Gfx, path: &Path) -> Result<ID2D1Bitmap1> {
  unsafe {
    let wic: IWICImagingFactory =
      CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
    let decoder = wic.CreateDecoderFromFilename(
      &HSTRING::from(path.as_os_str()),
      None,
      GENERIC_READ,
      WICDecodeMetadataCacheOnDemand,
    )?;
    let frame = decoder.GetFrame(0)?;
    let converter = wic.CreateFormatConverter()?;
    converter.Initialize(
      &frame,
      &GUID_WICPixelFormat32bppPBGRA,
      WICBitmapDitherTypeNone,
      None,
      0.0,
      WICBitmapPaletteTypeCustom,
    )?;
    gfx.dc.CreateBitmapFromWicBitmap(&converter, None)
  }
}

fn colorref_to_f(c: COLORREF) -> D2D1_COLOR_F {
  gfx::color(c.0 as u8, (c.0 >> 8) as u8, (c.0 >> 16) as u8, 1.0)
}

/// Where to draw an image of size `w`x`h` for the given position mode, in
/// monitor-relative pixels.
fn placements(source: &Source, w: f32, h: f32) -> Vec<D2D_RECT_F> {
  let mon = source.monitor;
  let (mw, mh) = (mon.width() as f32, mon.height() as f32);
  let centred = |dw: f32, dh: f32, area_w: f32, area_h: f32, ox: f32, oy: f32| {
    let left = ox + (area_w - dw) / 2.0;
    let top = oy + (area_h - dh) / 2.0;
    gfx::rect_f(left, top, left + dw, top + dh)
  };
  match source.position {
    DWPOS_CENTER => vec![centred(w, h, mw, mh, 0.0, 0.0)],
    DWPOS_STRETCH => vec![gfx::rect_f(0.0, 0.0, mw, mh)],
    DWPOS_FIT => {
      let s = (mw / w).min(mh / h);
      vec![centred(w * s, h * s, mw, mh, 0.0, 0.0)]
    }
    DWPOS_TILE => {
      let mut v = Vec::new();
      let mut y = 0.0;
      while y < mh {
        let mut x = 0.0;
        while x < mw {
          v.push(gfx::rect_f(x, y, x + w, y + h));
          x += w;
        }
        y += h;
      }
      v
    }
    DWPOS_SPAN => {
      let vs = source.virtual_screen;
      let (vw, vh) = (vs.width() as f32, vs.height() as f32);
      let s = (vw / w).max(vh / h);
      let ox = (vs.left - mon.left) as f32;
      let oy = (vs.top - mon.top) as f32;
      vec![centred(w * s, h * s, vw, vh, ox, oy)]
    }
    _ => {
      let s = (mw / w).max(mh / h);
      vec![centred(w * s, h * s, mw, mh, 0.0, 0.0)]
    }
  }
}

pub fn render(gfx: &Gfx, source: Source) -> Result<Backdrop> {
  let mon = source.monitor;
  let (mw, mh) = (mon.width(), mon.height());
  let image = match &source.path {
    Some(p) => match load_image(gfx, p) {
      Ok(b) => Some(b),
      Err(e) => {
        log!("couldn't load wallpaper {}: {e}", p.display());
        None
      }
    },
    None => None,
  };
  log!(
    "rendering backdrop from {:?} (position {})",
    source.path,
    source.position.0
  );

  // Compose the wallpaper as Windows shows it on this monitor.
  let composed = gfx.target_bitmap(mw, mh)?;
  unsafe {
    let dc = &gfx.dc;
    dc.SetTarget(&composed);
    dc.BeginDraw();
    dc.Clear(Some(&colorref_to_f(source.color)));
    if let Some(image) = &image {
      let size = image.GetSize();
      for dest in placements(&source, size.width, size.height) {
        dc.DrawBitmap(
          image,
          Some(&dest),
          1.0,
          D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC,
          None,
          None,
        );
      }
    }
    dc.EndDraw(None, None)?;
    dc.SetTarget(None);
  }

  let sharp = gfx.surface(mw, mh)?;
  gfx.draw(&sharp, |dc| unsafe {
    dc.DrawBitmap(
      &composed,
      None,
      1.0,
      D2D1_INTERPOLATION_MODE_LINEAR,
      None,
      None,
    );
    Ok(())
  })?;

  let blurred_bitmap = gfx.target_bitmap(mw, mh)?;
  unsafe {
    let dc = &gfx.dc;
    dc.SetTarget(&blurred_bitmap);
    dc.BeginDraw();
    dc.Clear(None);
    let blur = dc.CreateEffect(&CLSID_D2D1GaussianBlur)?;
    blur.SetInput(0, &composed, true);
    let sigma = BLUR * source.dpi as f32 / 96.0;
    blur.SetValue(
      D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION.0 as u32,
      D2D1_PROPERTY_TYPE_FLOAT,
      &sigma.to_le_bytes(),
    )?;
    blur.SetValue(
      D2D1_GAUSSIANBLUR_PROP_BORDER_MODE.0 as u32,
      D2D1_PROPERTY_TYPE_ENUM,
      &(D2D1_BORDER_MODE_HARD.0 as u32).to_le_bytes(),
    )?;
    blur.SetValue(
      D2D1_GAUSSIANBLUR_PROP_OPTIMIZATION.0 as u32,
      D2D1_PROPERTY_TYPE_ENUM,
      &(D2D1_GAUSSIANBLUR_OPTIMIZATION_QUALITY.0 as u32).to_le_bytes(),
    )?;
    dc.DrawImage(
      &blur.GetOutput()?,
      None,
      None,
      D2D1_INTERPOLATION_MODE_LINEAR,
      D2D1_COMPOSITE_MODE_SOURCE_OVER,
    );
    let dim = dc.CreateSolidColorBrush(&gfx::color(0, 0, 0, DIM), None)?;
    dc.FillRectangle(&gfx::rect_f(0.0, 0.0, mw as f32, mh as f32), &dim);
    dc.EndDraw(None, None)?;
    dc.SetTarget(None);
  }

  let blurred = gfx.surface(mw, mh)?;
  gfx.draw(&blurred, |dc| unsafe {
    dc.DrawBitmap(
      &blurred_bitmap,
      None,
      1.0,
      D2D1_INTERPOLATION_MODE_LINEAR,
      None,
      None,
    );
    Ok(())
  })?;

  Ok(Backdrop {
    source,
    sharp,
    blurred,
    blurred_bitmap,
  })
}
