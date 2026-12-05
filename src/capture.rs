//! Window previews captured with Windows.Graphics.Capture and scaled by
//! vista with a high-quality filter. Sharper than DWM thumbnails, which
//! Windows scales with a fast, soft filter, and the frames carry the
//! window's rounded corners, so no corner caps are needed. DWM thumbnails
//! stay as the fallback.
//!
//! Captures are started on a worker thread (about 9ms each, which would
//! otherwise delay the overview opening) and handed to the UI thread with a
//! posted message. New frames are announced the same way.

use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::{
  Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureAccess,
  GraphicsCaptureAccessKind, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Security::Authorization::AppCapabilityAccess::AppCapabilityAccessStatus;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{
  D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
  D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_BITMAP_PROPERTIES1,
  D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, D2D1_LAYER_OPTIONS1_NONE, D2D1_LAYER_PARAMETERS1,
  D2D1_ROUNDED_RECT,
};
use windows::Win32::Graphics::Direct3D10::ID3D10Multithread;
use windows::Win32::Graphics::DirectComposition::{IDCompositionSurface, IDCompositionVisual3};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Dxgi::{IDXGIDevice, IDXGISurface};
use windows::Win32::System::WinRT::Direct3D11::{
  CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;
use windows::core::{Interface, Result, factory};
use windows_numerics::Matrix3x2;

use crate::gfx::{self, Gfx};
use crate::log;

/// Frame buffers per capture. One is kept to redraw at a new size (e.g.
/// during the hover zoom) without waiting for the window to change, so a
/// second is needed for new frames to arrive.
const BUFFERS: i32 = 2;
/// How long captures show over their thumbnails before the thumbnails are
/// hidden. Thumbnails and vista's own content reach the screen by different
/// paths, so hiding a thumbnail in the same update as showing its capture
/// can leave a frame with neither: a flash.
pub const HANDOVER: Duration = Duration::from_millis(100);
pub const BLEND: Duration = Duration::from_millis(140);
/// The other way round: how long a capture stays over its thumbnail once
/// that is shown again to carry an animation, for the same reason. It's
/// short because the capture is only stretched meanwhile, not redrawn.
const HANDBACK: Duration = Duration::from_millis(30);

/// Set while a "new frames" message is waiting, so a busy window doesn't
/// flood the message queue with them.
static FRAMES_PENDING: AtomicBool = AtomicBool::new(false);

/// A slot incarnation, unique across shows and even if Windows reuses an HWND.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Request {
  hwnd: isize,
  serial: u64,
}

impl Request {
  pub fn new(hwnd: HWND) -> Self {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    Self {
      hwnd: hwnd.0 as isize,
      serial: NEXT.fetch_add(1, Ordering::Relaxed),
    }
  }
}

pub type Startup = Receiver<(Request, Result<Started>)>;

/// What's needed to capture windows on this GPU device: present only if
/// capture is supported and allowed without the yellow border.
pub struct Capturer {
  device: IDirect3DDevice,
}

impl Capturer {
  pub fn new(gfx: &Gfx) -> Option<Capturer> {
    let result = (|| -> Result<Option<Capturer>> {
      if !GraphicsCaptureSession::IsSupported()? {
        log!("window capture isn't supported; using thumbnails");
        return Ok(None);
      }
      // Without borderless access, capturing would draw a yellow border on
      // every real window; thumbnails are better than that. Unpackaged apps
      // get it without a prompt, unless it's turned off in Settings.
      let status =
        GraphicsCaptureAccess::RequestAccessAsync(GraphicsCaptureAccessKind::Borderless)?.join()?;
      if status != AppCapabilityAccessStatus::Allowed {
        log!("borderless capture isn't allowed ({status:?}); using thumbnails");
        return Ok(None);
      }
      unsafe {
        // Frames are delivered on the capture's own threads.
        let mt: ID3D10Multithread = gfx.d3d.cast()?;
        let _ = mt.SetMultithreadProtected(true);
        let dxgi: IDXGIDevice = gfx.d3d.cast()?;
        let device = CreateDirect3D11DeviceFromDXGIDevice(&dxgi)?.cast()?;
        Ok(Some(Capturer { device }))
      }
    })();
    result.unwrap_or_else(|e| {
      log!("window capture unavailable ({e}); using thumbnails");
      None
    })
  }

  /// Starts capturing `windows` on a worker thread. Each result is sent
  /// back with its slot's request ID, and `started_msg` is
  /// posted to `notify` after each. New frames post `frames_msg`.
  pub fn start_all(
    &self,
    windows: Vec<Request>,
    notify: HWND,
    started_msg: u32,
    frames_msg: u32,
  ) -> Startup {
    let (tx, rx) = mpsc::channel();
    let device = SendDevice(self.device.clone());
    let notify = notify.0 as isize;
    std::thread::spawn(move || {
      let device = device;
      let _ = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
      let notify = HWND(notify as _);
      for request in windows {
        let started = Started::new(&device.0, HWND(request.hwnd as _), notify, frames_msg);
        if tx.send((request, started)).is_err() {
          return;
        }
        unsafe {
          let _ = PostMessageW(Some(notify), started_msg, WPARAM(0), LPARAM(0));
        }
      }
    });
    rx
  }
}

/// Clears the pending flag; call when handling the "new frames" message.
pub fn frames_handled() {
  FRAMES_PENDING.store(false, Ordering::Release);
}

/// A capture started on the worker thread, not yet drawn anywhere.
pub struct Started {
  device: IDirect3DDevice,
  pool: Direct3D11CaptureFramePool,
  session: GraphicsCaptureSession,
  size: SizeInt32,
}

// SAFETY: these are agile WinRT objects, usable from any thread: the frame
// pool is created free-threaded, the session and item are agile, and the
// device wraps a multithread-protected D3D device. The `windows` crate
// doesn't mark the interfaces Send, so it's asserted here, to start
// captures on a worker thread.
unsafe impl Send for Started {}

/// The capture device, to move to the worker thread; see `Started`.
struct SendDevice(IDirect3DDevice);
// SAFETY: as for `Started`.
unsafe impl Send for SendDevice {}

impl Started {
  fn new(device: &IDirect3DDevice, hwnd: HWND, notify: HWND, frames_msg: u32) -> Result<Started> {
    let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
    let item: GraphicsCaptureItem = unsafe { interop.CreateForWindow(hwnd)? };
    let size = item.Size()?;
    let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
      device,
      DirectXPixelFormat::B8G8R8A8UIntNormalized,
      BUFFERS,
      size,
    )?;
    let notify = notify.0 as isize;
    pool.FrameArrived(&TypedEventHandler::new(move |_, _| {
      if !FRAMES_PENDING.swap(true, Ordering::AcqRel) {
        let posted =
          unsafe { PostMessageW(Some(HWND(notify as _)), frames_msg, WPARAM(0), LPARAM(0)) };
        // Nothing would clear the flag for a message that was never queued.
        if posted.is_err() {
          FRAMES_PENDING.store(false, Ordering::Release);
        }
      }
      Ok(())
    }))?;
    let session = pool.CreateCaptureSession(&item)?;
    session.SetIsBorderRequired(false)?;
    let _ = session.SetIsCursorCaptureEnabled(false);
    session.StartCapture()?;
    Ok(Started {
      device: device.clone(),
      pool,
      session,
      size,
    })
  }
}

impl Drop for Started {
  fn drop(&mut self) {
    let _ = self.session.Close();
    let _ = self.pool.Close();
  }
}

/// A window's capture and the visual it's drawn into.
pub struct Capture {
  started: Started,
  pub visual: IDCompositionVisual3,
  // The parent positions and filters the slot. Animate the image separately
  // so moving or dismissing the overview doesn't restart its opacity curve.
  image: IDCompositionVisual3,
  surface: Option<IDCompositionSurface>,
  /// The newest frame, kept to redraw at a new size.
  last: Option<Direct3D11CaptureFrame>,
  /// Size and corner radius the surface was last drawn at.
  pub drawn: (i32, i32),
  drawn_radius: f32,
  /// Start of the current uninterrupted period displayed over the thumbnail.
  shown_since: Option<Instant>,
  blend_duration: Duration,
  /// When it began giving way to its thumbnail for an animation.
  set_aside_since: Option<Instant>,
}

impl Capture {
  pub fn new(
    started: Started,
    visual: IDCompositionVisual3,
    image: IDCompositionVisual3,
  ) -> Capture {
    Capture {
      started,
      visual,
      image,
      surface: None,
      last: None,
      drawn: (0, 0),
      drawn_radius: 0.0,
      shown_since: None,
      blend_duration: Duration::ZERO,
      set_aside_since: None,
    }
  }

  /// Whether a frame has been drawn yet; until then, show the thumbnail.
  pub fn ready(&self) -> bool {
    self.surface.is_some()
  }

  pub fn set_showing(&mut self, gfx: &Gfx, show: bool, animate: bool) -> Result<()> {
    if !show {
      self.shown_since = None;
    } else if self.shown_since.is_none() {
      self.blend_duration = if animate { BLEND } else { Duration::ZERO };
      unsafe {
        if animate {
          let fade = gfx.dcomp.CreateAnimation()?;
          fade.AddCubic(0.0, 0.0, 1.0 / BLEND.as_secs_f32(), 0.0, 0.0)?;
          fade.End(BLEND.as_secs_f64(), 1.0)?;
          self.image.SetOpacity(&fade)?;
        } else {
          self.image.SetOpacity2(1.0)?;
        }
      }
      self.shown_since = Some(Instant::now());
    }
    Ok(())
  }

  /// Whether to go on showing while set aside for an animation that the
  /// thumbnail carries: for `HANDBACK` from the first call, if it was
  /// showing. Once hidden it stays hidden until `resume`.
  pub fn set_aside(&mut self) -> bool {
    self.shown_since.is_some()
      && self
        .set_aside_since
        .get_or_insert_with(Instant::now)
        .elapsed()
        < HANDBACK
  }

  /// Ends `set_aside`: the capture is shown and redrawn as usual again.
  pub fn resume(&mut self) {
    self.set_aside_since = None;
  }

  /// Time spent preparing frames while occluded doesn't count toward the
  /// handover. Restart it whenever a crossing gives way to a thumbnail.
  pub fn handed_over(&self) -> bool {
    self
      .shown_since
      .is_some_and(|t| t.elapsed() >= self.blend_duration + HANDOVER)
  }

  /// Draws the newest frame at `size` (the size it's shown at, so it's
  /// never stretched), clipped to rounded corners of `radius` plus
  /// `allowance`, to keep the window's border. Redraws the last frame if
  /// only the size changed. Returns whether it drew.
  pub fn draw(&mut self, gfx: &Gfx, size: (i32, i32), radius: f32, allowance: f32) -> Result<bool> {
    let mut fresh = false;
    while let Ok(frame) = self.started.pool.TryGetNextFrame() {
      self.last = Some(frame);
      fresh = true;
    }
    let Some(frame) = &self.last else {
      return Ok(false);
    };
    let resized = size != self.drawn || (radius - self.drawn_radius).abs() > 0.01;
    if (!fresh && !resized) || size.0 <= 0 || size.1 <= 0 {
      return Ok(false);
    }
    let content = frame.ContentSize()?;
    // Keep the last good surface attached until its resized replacement
    // contains a frame. DXGI access or drawing can fail during a resize.
    let replacement = if self.drawn != size || self.surface.is_none() {
      Some(gfx.surface(size.0, size.1)?)
    } else {
      None
    };
    let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
    let dxgi: IDXGISurface = unsafe { access.GetInterface()? };
    let surface = replacement.as_ref().or(self.surface.as_ref()).unwrap();
    let (w, h) = (size.0 as f32, size.1 as f32);
    gfx.draw(surface, |dc| unsafe {
      dc.Clear(None);
      let props = D2D1_BITMAP_PROPERTIES1 {
        pixelFormat: D2D1_PIXEL_FORMAT {
          format: DXGI_FORMAT_B8G8R8A8_UNORM,
          alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
        },
        dpiX: 96.0,
        dpiY: 96.0,
        ..Default::default()
      };
      let bitmap = dc.CreateBitmapFromDxgiSurface(&dxgi, Some(&props))?;
      // The frame's corners hold a faint shadow outside the window's curve,
      // so clip to it: along a circle with the same centre as the curve but
      // `allowance` larger, as the corner caps cut.
      let clip = if radius >= 0.5 {
        let big = radius + allowance;
        let shape = D2D1_ROUNDED_RECT {
          rect: gfx::rect_f(-allowance, -allowance, w + allowance, h + allowance),
          radiusX: big,
          radiusY: big,
        };
        let geometry = dc.GetFactory()?.CreateRoundedRectangleGeometry(&shape)?;
        let params = D2D1_LAYER_PARAMETERS1 {
          contentBounds: gfx::rect_f(0.0, 0.0, w, h),
          geometricMask: ManuallyDrop::new(Some(geometry.cast()?)),
          maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
          maskTransform: Matrix3x2::identity(),
          opacity: 1.0,
          opacityBrush: ManuallyDrop::new(None),
          layerOptions: D2D1_LAYER_OPTIONS1_NONE,
        };
        dc.PushLayer(&params, None);
        Some(params)
      } else {
        None
      };
      // The frame's texture can be larger than the window's content.
      let src = gfx::rect_f(0.0, 0.0, content.Width as f32, content.Height as f32);
      dc.DrawBitmap(
        &bitmap,
        Some(&gfx::rect_f(0.0, 0.0, w, h)),
        1.0,
        D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC,
        Some(&src),
        None,
      );
      if let Some(params) = clip {
        dc.PopLayer();
        drop(ManuallyDrop::into_inner(params.geometricMask));
      }
      Ok(())
    })?;
    if let Some(surface) = replacement {
      unsafe { self.image.SetContent(&surface)? };
      self.surface = Some(surface);
    }
    self.drawn = size;
    self.drawn_radius = radius;
    // A resized window's frames no longer fit the buffers; resize them.
    if content != self.started.size {
      self.started.pool.Recreate(
        &self.started.device,
        DirectXPixelFormat::B8G8R8A8UIntNormalized,
        BUFFERS,
        content,
      )?;
      self.started.size = content;
    }
    Ok(true)
  }

  /// Approximate GPU memory held: the frame buffers and the drawn copy.
  pub fn bytes(&self) -> u64 {
    let s = self.started.size;
    BUFFERS as u64 * 4 * s.Width as u64 * s.Height as u64
      + 4 * self.drawn.0 as u64 * self.drawn.1 as u64
  }
}
