//! High-resolution window icons, as premultiplied BGRA pixels.
//!
//! Looks the icon up through the shell, the same way Explorer gets large
//! icons: by the window's AppUserModelID (needed for packaged apps, whose
//! windows belong to ApplicationFrameHost), then by its executable. Falls
//! back to the window's own small HICON.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
  BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS,
  DeleteDC, DeleteObject, GetDIBits, HBITMAP, SelectObject,
};
use windows::Win32::Storage::EnhancedStorage::PKEY_AppUserModel_ID;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Com::StructuredStorage::PropVariantToStringAlloc;
use windows::Win32::System::Threading::{
  OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow};
use windows::Win32::UI::Shell::{
  IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_ICONONLY,
};
use windows::Win32::UI::WindowsAndMessaging::{
  DI_NORMAL, DrawIconEx, GCLP_HICON, GCLP_HICONSM, GetClassLongPtrW, GetWindowThreadProcessId,
  HICON, ICON_BIG, ICON_SMALL2, SMTO_ABORTIFHUNG, SMTO_BLOCK, SendMessageTimeoutW, WM_GETICON,
};
use windows::core::{HSTRING, PWSTR};

pub struct Icon {
  pub size: i32,
  /// Premultiplied BGRA, top-down rows.
  pub pixels: Vec<u8>,
}

/// Shell lookups by (source, size). `None` records a failed lookup.
type Cache = HashMap<(String, i32), Option<Rc<Icon>>>;

thread_local! {
  static CACHE: RefCell<Cache> = RefCell::new(HashMap::new());
}

/// Returns the best icon for `hwnd` at `size` pixels square.
pub fn load(hwnd: HWND, size: i32) -> Option<Rc<Icon>> {
  // Looked up in turn, so a window found by its app ID isn't asked for its
  // executable as well.
  let sources: [fn(HWND) -> Option<String>; 2] = [
    |hwnd| app_id(hwnd).map(|id| format!("shell:AppsFolder\\{id}")),
    exe_path,
  ];
  for source in sources.into_iter().filter_map(|source| source(hwnd)) {
    let key = (source, size);
    let cached = CACHE.with_borrow(|c| c.get(&key).cloned());
    let icon = match cached {
      Some(icon) => icon,
      None => {
        let icon = from_shell(&key.0, size).map(Rc::new);
        if icon.is_none() {
          crate::log!("no shell icon for {:?}", key.0);
        }
        CACHE.with_borrow_mut(|c| c.insert(key, icon.clone()));
        icon
      }
    };
    if icon.is_some() {
      return icon;
    }
  }
  from_hicon(window_icon(hwnd), size).map(Rc::new)
}

// WM_GETICON waits on the app's UI thread. Only ask when the minimized
// card actually needs the fallback.
fn window_icon(hwnd: HWND) -> HICON {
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

fn app_id(hwnd: HWND) -> Option<String> {
  unsafe {
    let store: IPropertyStore = SHGetPropertyStoreForWindow(hwnd).ok()?;
    let value = store.GetValue(&PKEY_AppUserModel_ID).ok()?;
    let s = PropVariantToStringAlloc(&value).ok()?;
    let id = s.to_string().ok();
    CoTaskMemFree(Some(s.0 as _));
    id.filter(|id| !id.is_empty())
  }
}

pub fn exe_path(hwnd: HWND) -> Option<String> {
  unsafe {
    let mut pid = 0;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    let ok = QueryFullProcessImageNameW(
      process,
      PROCESS_NAME_WIN32,
      PWSTR(buf.as_mut_ptr()),
      &mut len,
    );
    let _ = CloseHandle(process);
    ok.ok()?;
    Some(String::from_utf16_lossy(&buf[..len as usize]))
  }
}

fn from_shell(source: &str, size: i32) -> Option<Icon> {
  unsafe {
    let factory: IShellItemImageFactory =
      SHCreateItemFromParsingName(&HSTRING::from(source), None).ok()?;
    let bitmap = factory
      .GetImage(SIZE { cx: size, cy: size }, SIIGBF_ICONONLY)
      .ok()?;
    let icon = read_bitmap(bitmap, size);
    let _ = DeleteObject(bitmap.into());
    icon
  }
}

fn bitmap_info(size: i32) -> BITMAPINFO {
  BITMAPINFO {
    bmiHeader: BITMAPINFOHEADER {
      biSize: size_of::<BITMAPINFOHEADER>() as u32,
      biWidth: size,
      // Negative height: top-down rows.
      biHeight: -size,
      biPlanes: 1,
      biBitCount: 32,
      biCompression: BI_RGB.0,
      ..Default::default()
    },
    ..Default::default()
  }
}

fn read_bitmap(bitmap: HBITMAP, size: i32) -> Option<Icon> {
  let mut pixels = vec![0u8; (size * size * 4) as usize];
  let mut info = bitmap_info(size);
  unsafe {
    let dc = CreateCompatibleDC(None);
    let lines = GetDIBits(
      dc,
      bitmap,
      0,
      size as u32,
      Some(pixels.as_mut_ptr() as _),
      &mut info,
      DIB_RGB_COLORS,
    );
    let _ = DeleteDC(dc);
    if lines != size {
      return None;
    }
  }
  Some(finish(size, pixels))
}

fn from_hicon(hicon: HICON, size: i32) -> Option<Icon> {
  if hicon.is_invalid() {
    return None;
  }
  unsafe {
    let info = bitmap_info(size);
    let mut bits = std::ptr::null_mut();
    let bitmap = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
    let dc = CreateCompatibleDC(None);
    let old = SelectObject(dc, bitmap.into());
    let drawn = DrawIconEx(dc, 0, 0, hicon, size, size, 0, None, DI_NORMAL).is_ok();
    SelectObject(dc, old);
    let _ = DeleteDC(dc);
    let pixels = std::slice::from_raw_parts(bits as *const u8, (size * size * 4) as usize).to_vec();
    let _ = DeleteObject(bitmap.into());
    drawn.then(|| finish(size, pixels))
  }
}

/// Normalises to premultiplied alpha. Bitmaps with no alpha at all are
/// treated as opaque; straight-alpha ones are premultiplied.
fn finish(size: i32, mut pixels: Vec<u8>) -> Icon {
  let no_alpha = pixels.as_chunks::<4>().0.iter().all(|p| p[3] == 0);
  let straight = pixels
    .as_chunks::<4>()
    .0
    .iter()
    .any(|p| p[0] > p[3] || p[1] > p[3] || p[2] > p[3]);
  for p in pixels.as_chunks_mut::<4>().0 {
    if no_alpha {
      p[3] = 255;
    } else if straight {
      let a = p[3] as u32;
      for c in &mut p[..3] {
        *c = ((*c as u32 * a + 127) / 255) as u8;
      }
    }
  }
  Icon { size, pixels }
}
