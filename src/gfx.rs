//! GPU device setup and small Direct2D / DirectComposition helpers.

use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::Graphics::Direct2D::Common::{
  D2D_RECT_F, D2D_SIZE_U, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
  D2D1_BITMAP_OPTIONS, D2D1_BITMAP_OPTIONS_TARGET, D2D1_BITMAP_PROPERTIES1,
  D2D1_DEVICE_CONTEXT_OPTIONS_NONE, D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1CreateFactory,
  ID2D1Bitmap1, ID2D1DeviceContext, ID2D1Factory1,
};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::{
  D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device,
};
use windows::Win32::Graphics::DirectComposition::{
  DCompositionCreateDevice2, IDCompositionDesktopDevice, IDCompositionSurface, IDCompositionTarget,
  IDCompositionVisual3,
};
use windows::Win32::Graphics::DirectWrite::{
  DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
  DWRITE_FONT_WEIGHT_NORMAL, DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_CENTER,
  DWRITE_TRIMMING, DWRITE_TRIMMING_GRANULARITY_CHARACTER, DWRITE_WORD_WRAPPING_NO_WRAP,
  DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat,
};
use windows::Win32::Graphics::Dxgi::Common::{
  DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM,
};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::core::{Interface, PCWSTR, Result, w};
use windows_numerics::Matrix3x2;

pub struct Gfx {
  pub d3d: ID3D11Device,
  /// Device context for offscreen work (not tied to a surface).
  pub dc: ID2D1DeviceContext,
  pub dcomp: IDCompositionDesktopDevice,
  pub dwrite: IDWriteFactory,
}

impl Gfx {
  pub fn new() -> Result<Self> {
    unsafe {
      let mut d3d = None;
      D3D11CreateDevice(
        None,
        D3D_DRIVER_TYPE_HARDWARE,
        Default::default(),
        D3D11_CREATE_DEVICE_BGRA_SUPPORT,
        None,
        D3D11_SDK_VERSION,
        Some(&mut d3d),
        None,
        None,
      )?;
      let d3d: ID3D11Device = d3d.unwrap();
      let dxgi: IDXGIDevice = d3d.cast()?;
      let factory: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
      let d2d = factory.CreateDevice(&dxgi)?;
      let dc = d2d.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
      dc.SetDpi(96.0, 96.0);
      let dcomp: IDCompositionDesktopDevice = DCompositionCreateDevice2(&d2d)?;
      let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
      Ok(Self {
        d3d,
        dc,
        dcomp,
        dwrite,
      })
    }
  }

  /// False once the GPU device has been lost (driver update, TDR, etc.).
  pub fn is_valid(&self) -> bool {
    unsafe { self.d3d.GetDeviceRemovedReason().is_ok() }
  }

  pub fn target(&self, hwnd: HWND) -> Result<IDCompositionTarget> {
    unsafe { self.dcomp.CreateTargetForHwnd(hwnd, true) }
  }

  pub fn visual(&self) -> Result<IDCompositionVisual3> {
    unsafe { self.dcomp.CreateVisual()?.cast() }
  }

  pub fn surface(&self, width: i32, height: i32) -> Result<IDCompositionSurface> {
    unsafe {
      self.dcomp.CreateSurface(
        width.max(1) as u32,
        height.max(1) as u32,
        DXGI_FORMAT_B8G8R8A8_UNORM,
        DXGI_ALPHA_MODE_PREMULTIPLIED,
      )
    }
  }

  /// Draws into the whole of `surface` with a device context whose units are
  /// pixels and whose origin is the surface's top-left.
  pub fn draw(
    &self,
    surface: &IDCompositionSurface,
    f: impl FnOnce(&ID2D1DeviceContext) -> Result<()>,
  ) -> Result<()> {
    unsafe {
      let mut offset = POINT::default();
      let dc: ID2D1DeviceContext = surface.BeginDraw(None, &mut offset)?;
      dc.SetDpi(96.0, 96.0);
      dc.SetTransform(&Matrix3x2::translation(offset.x as f32, offset.y as f32));
      let result = f(&dc);
      surface.EndDraw()?;
      result
    }
  }

  /// Draws into `target` with the offscreen context, `self.dc`. The draw is
  /// ended and the target released even if `f` fails, which would otherwise
  /// leave the context mid-draw and every later use of it failing.
  pub fn draw_to(
    &self,
    target: &ID2D1Bitmap1,
    f: impl FnOnce(&ID2D1DeviceContext) -> Result<()>,
  ) -> Result<()> {
    unsafe {
      self.dc.SetTarget(target);
      self.dc.BeginDraw();
      let result = f(&self.dc);
      let ended = self.dc.EndDraw(None, None);
      self.dc.SetTarget(None);
      result.and(ended)
    }
  }

  /// A bitmap that can be drawn into with `self.dc` and used as an effect
  /// input.
  pub fn target_bitmap(&self, width: i32, height: i32) -> Result<ID2D1Bitmap1> {
    self.bitmap(width, height, None, D2D1_BITMAP_OPTIONS_TARGET)
  }

  /// A bitmap from premultiplied BGRA pixels.
  pub fn bitmap_from_pixels(&self, width: i32, height: i32, pixels: &[u8]) -> Result<ID2D1Bitmap1> {
    self.bitmap(width, height, Some(pixels), D2D1_BITMAP_OPTIONS::default())
  }

  fn bitmap(
    &self,
    width: i32,
    height: i32,
    pixels: Option<&[u8]>,
    options: D2D1_BITMAP_OPTIONS,
  ) -> Result<ID2D1Bitmap1> {
    let props = D2D1_BITMAP_PROPERTIES1 {
      pixelFormat: D2D1_PIXEL_FORMAT {
        format: DXGI_FORMAT_B8G8R8A8_UNORM,
        alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
      },
      dpiX: 96.0,
      dpiY: 96.0,
      bitmapOptions: options,
      ..Default::default()
    };
    unsafe {
      self.dc.CreateBitmap(
        D2D_SIZE_U {
          width: width.max(1) as u32,
          height: height.max(1) as u32,
        },
        pixels.map(|p| p.as_ptr() as _),
        width as u32 * 4,
        &props,
      )
    }
  }

  /// Centred, single-line text that ends in an ellipsis when too long.
  pub fn text_format(&self, size: f32) -> Result<IDWriteTextFormat> {
    self.text_format_in(w!("Segoe UI"), size)
  }

  /// As `text_format`, in the given font family.
  pub fn text_format_in(&self, family: PCWSTR, size: f32) -> Result<IDWriteTextFormat> {
    unsafe {
      let format = self.dwrite.CreateTextFormat(
        family,
        None,
        DWRITE_FONT_WEIGHT_NORMAL,
        DWRITE_FONT_STYLE_NORMAL,
        DWRITE_FONT_STRETCH_NORMAL,
        size,
        w!(""),
      )?;
      format.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
      format.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
      format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
      let sign = self.dwrite.CreateEllipsisTrimmingSign(&format)?;
      let trimming = DWRITE_TRIMMING {
        granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
        ..Default::default()
      };
      format.SetTrimming(&trimming, &sign)?;
      Ok(format)
    }
  }
}

pub fn color(r: u8, g: u8, b: u8, a: f32) -> D2D1_COLOR_F {
  D2D1_COLOR_F {
    r: r as f32 / 255.0,
    g: g as f32 / 255.0,
    b: b as f32 / 255.0,
    a,
  }
}

pub fn rect_f(left: f32, top: f32, right: f32, bottom: f32) -> D2D_RECT_F {
  D2D_RECT_F {
    left,
    top,
    right,
    bottom,
  }
}
