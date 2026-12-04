#![windows_subsystem = "windows"]

mod capture;
mod config;
mod corners;
mod enumerate;
mod gfx;
mod hotkey;
mod icon;
mod layout;
mod log;
mod overlay;
mod search;
mod timing;
mod transition;
mod wallpaper;

use std::cell::RefCell;

use windows::Win32::Foundation::{
  ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HWND, LPARAM, LRESULT, WPARAM,
};
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{CreateMutexW, GetCurrentProcess, OpenProcessToken};
use windows::Win32::UI::HiDpi::{
  DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::{
  ChangeWindowMessageFilterEx, CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW,
  MB_ICONERROR, MB_ICONWARNING, MB_OK, MSG, MSGFLT_ALLOW, MessageBoxW, PM_REMOVE, PeekMessageW,
  PostMessageW, PostQuitMessage, RegisterClassW, SPI_SETDESKWALLPAPER, TranslateMessage,
  WINDOW_EX_STYLE, WM_APP, WM_DESTROY, WM_DISPLAYCHANGE, WM_HOTKEY, WM_QUIT, WM_SETTINGCHANGE,
  WNDCLASSW, WS_OVERLAPPED,
};
use windows::core::{HSTRING, w};

use config::Config;
use hotkey::{HOTKEY_ID, Hotkey};

const WM_PREPARE_BACKDROP: u32 = WM_APP + 2;

struct App {
  config: Config,
}

thread_local! {
  static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

fn error_box(text: &str, warning: bool) {
  let icon = if warning {
    MB_ICONWARNING
  } else {
    MB_ICONERROR
  };
  unsafe {
    MessageBoxW(None, &HSTRING::from(text), w!("Vista"), MB_OK | icon);
  }
}

fn register_hotkey(hwnd: HWND, hk: &Hotkey) {
  match hk.register(hwnd) {
    Ok(()) => log!("registered hotkey {hk}"),
    Err(e) => {
      log!("failed to register hotkey {hk}: {e}");
      error_box(
        &format!(
          "Couldn't register the hotkey {hk}. It's probably in use by another program.\n\n\
           Change it in the config file, then restart vista."
        ),
        true,
      );
    }
  }
}

fn load_config() -> Config {
  match config::load() {
    Ok(c) => {
      log!("loaded config: {c:?}");
      c
    }
    Err(e) => {
      log!("config error: {e}");
      error_box(
        &format!("Couldn't load the config, using defaults.\n\n{e}"),
        true,
      );
      Config::default()
    }
  }
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
  match msg {
    WM_HOTKEY if wparam.0 as i32 == HOTKEY_ID => {
      log!("hotkey pressed");
      if overlay::is_open() {
        overlay::close();
      } else {
        let (include_minimized, animations, previews) = APP.with_borrow(|app| {
          let c = &app.as_ref().unwrap().config;
          (c.include_minimized, c.animations, c.previews)
        });
        overlay::show(include_minimized, animations.enabled(), previews);
      }
      LRESULT(0)
    }
    WM_PREPARE_BACKDROP => {
      overlay::prepare_backdrop();
      LRESULT(0)
    }
    WM_SETTINGCHANGE if wparam.0 as u32 == SPI_SETDESKWALLPAPER.0 => {
      log!("wallpaper changed");
      overlay::prepare_backdrop();
      LRESULT(0)
    }
    WM_DISPLAYCHANGE => {
      log!("display changed");
      overlay::prepare_backdrop();
      unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }
    WM_DESTROY => {
      Hotkey::unregister(hwnd);
      unsafe { PostQuitMessage(0) };
      LRESULT(0)
    }
    _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
  }
}

/// A normal message loop, except while the overlay animates: then it drains
/// pending messages, advances one frame, and waits for the next composition.
fn run_message_loop() {
  let mut msg = MSG::default();
  unsafe {
    loop {
      if overlay::is_animating() {
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
          if msg.message == WM_QUIT {
            return;
          }
          let _ = TranslateMessage(&msg);
          DispatchMessageW(&msg);
        }
        overlay::tick();
        let _ = DwmFlush();
      } else {
        if !GetMessageW(&mut msg, None, 0, 0).as_bool() {
          return;
        }
        let _ = TranslateMessage(&msg);
        DispatchMessageW(&msg);
      }
    }
  }
}

/// Claims the single-instance mutex. Returns `None` if another copy is
/// running, including one running elevated, whose mutex we can't open.
fn single_instance() -> Option<windows::core::Result<HANDLE>> {
  let m = unsafe { CreateMutexW(None, false, w!("Local\\vista-singleton")) };
  match &m {
    Ok(_) if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS => None,
    Err(e) if e.code() == ERROR_ACCESS_DENIED.to_hresult() => None,
    _ => Some(m),
  }
}

fn is_elevated() -> bool {
  unsafe {
    let mut token = HANDLE::default();
    if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
      return false;
    }
    let mut elevation = TOKEN_ELEVATION::default();
    let mut len = 0;
    let ok = GetTokenInformation(
      token,
      TokenElevation,
      Some(&mut elevation as *mut _ as _),
      size_of::<TOKEN_ELEVATION>() as u32,
      &mut len,
    );
    let _ = windows::Win32::Foundation::CloseHandle(token);
    ok.is_ok() && elevation.TokenIsElevated != 0
  }
}

fn main() {
  let Some(_mutex) = single_instance() else {
    return;
  };

  #[cfg(feature = "log")]
  log::init();
  log!(
    "vista {} starting ({})",
    env!("CARGO_PKG_VERSION"),
    if is_elevated() {
      "elevated"
    } else {
      "not elevated: admin windows can't be restored, and the hotkey won't work over them"
    }
  );

  // Physical pixels everywhere, so DWM frame bounds and monitor rects agree.
  if let Err(e) =
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) }
  {
    log!("SetProcessDpiAwarenessContext failed: {e}");
  }

  let config = load_config();

  // The shell icon APIs need COM.
  if let Err(e) = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok() } {
    log!("CoInitializeEx failed: {e}");
  }

  unsafe {
    let instance = GetModuleHandleW(None).expect("GetModuleHandleW");
    let class = w!("vista.main");
    let wc = WNDCLASSW {
      lpfnWndProc: Some(wndproc),
      hInstance: instance.into(),
      lpszClassName: class,
      ..Default::default()
    };
    if RegisterClassW(&wc) == 0 {
      log!("RegisterClassW failed");
      return;
    }
    // A hidden top-level window rather than a message-only one, so it
    // receives WM_SETTINGCHANGE broadcasts.
    let hwnd = match CreateWindowExW(
      WINDOW_EX_STYLE::default(),
      class,
      w!("Vista"),
      WS_OVERLAPPED,
      0,
      0,
      0,
      0,
      None,
      None,
      Some(instance.into()),
      None,
    ) {
      Ok(h) => h,
      Err(e) => {
        log!("CreateWindowExW failed: {e}");
        return;
      }
    };

    // When elevated, UIPI drops messages from normal processes, including
    // the wallpaper-change broadcast; let that one through.
    if let Err(e) = ChangeWindowMessageFilterEx(hwnd, WM_SETTINGCHANGE, MSGFLT_ALLOW, None) {
      log!("ChangeWindowMessageFilterEx failed: {e}");
    }

    register_hotkey(hwnd, &config.hotkey);
    if let Err(e) = overlay::create() {
      log!("failed to create overlay: {e}");
      error_box(
        &format!("Couldn't create the overlay window.\n\n{e}"),
        false,
      );
      return;
    }
    APP.set(Some(App { config }));
    // Render the backdrop once the message loop is running, so startup
    // isn't held up by it.
    let _ = PostMessageW(Some(hwnd), WM_PREPARE_BACKDROP, WPARAM(0), LPARAM(0));

    run_message_loop();
    overlay::shutdown();
  }
  log!("vista exiting");
}
