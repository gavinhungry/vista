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
use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::Foundation::{
  CloseHandle, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HWND, LPARAM,
  LRESULT, WPARAM,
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
  KillTimer, MB_ICONERROR, MB_ICONWARNING, MB_OK, MB_SETFOREGROUND, MB_TOPMOST, MSG, MSGFLT_ALLOW,
  MessageBoxW, PM_REMOVE, PeekMessageW, PostMessageW, PostQuitMessage, RegisterClassW,
  SPI_SETDESKWALLPAPER, SPI_SETWORKAREA, SetTimer, TranslateMessage, WINDOW_EX_STYLE, WM_APP,
  WM_DESTROY, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_HOTKEY, WM_QUIT, WM_SETTINGCHANGE, WM_TIMER,
  WNDCLASSW, WS_OVERLAPPED,
};
use windows::core::{HSTRING, w};

use config::Config;
use hotkey::{HOTKEY_ID, Hotkey};

const WM_PREPARE_BACKDROP: u32 = WM_APP + 2;
const DISPLAY_TIMER: usize = 1;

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

/// Logs a panic and reports it; there's no console to print it to.
fn report_panics() {
  static REPORTED: AtomicBool = AtomicBool::new(false);
  std::panic::set_hook(Box::new(|info| {
    log!("{info}");
    // A panic that reaches a window procedure can't unwind out of it, which
    // raises a second panic that says only that; the first is the one to show.
    if REPORTED.swap(true, Ordering::Relaxed) {
      return;
    }
    let text = format!("Vista hit an internal error and has to close.\n\n{info}");
    // From another thread, so that this one doesn't process messages, and
    // re-enter whatever panicked, while the box is up.
    let _ = std::thread::spawn(move || unsafe {
      MessageBoxW(
        None,
        &HSTRING::from(text),
        w!("Vista"),
        MB_OK | MB_ICONERROR | MB_TOPMOST | MB_SETFOREGROUND,
      );
    })
    .join();
  }));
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
        let config = APP.with_borrow(|app| app.as_ref().unwrap().config.clone());
        overlay::show(&config);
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
    WM_DISPLAYCHANGE | WM_DPICHANGED | WM_SETTINGCHANGE
      if msg != WM_SETTINGCHANGE || wparam.0 as u32 == SPI_SETWORKAREA.0 =>
    {
      // Let Windows finish moving windows and updating the work area before
      // reading new bounds. Several broadcasts can describe one change.
      unsafe {
        SetTimer(Some(hwnd), DISPLAY_TIMER, 100, None);
        DefWindowProcW(hwnd, msg, wparam, lparam)
      }
    }
    WM_TIMER if wparam.0 == DISPLAY_TIMER => {
      unsafe {
        let _ = KillTimer(Some(hwnd), DISPLAY_TIMER);
      }
      let config = APP.with_borrow(|app| app.as_ref().unwrap().config.clone());
      overlay::display_changed(&config);
      LRESULT(0)
    }
    WM_DESTROY => {
      Hotkey::unregister(hwnd);
      unsafe { PostQuitMessage(0) };
      LRESULT(0)
    }
    _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
  }
}

/// While animating, give queued messages a turn before each frame, without
/// letting a continuous stream of capture notifications postpone movement.
fn run_message_loop() {
  let mut msg = MSG::default();
  unsafe {
    loop {
      if overlay::is_animating() {
        let began = std::time::Instant::now();
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
          if msg.message == WM_QUIT {
            return;
          }
          let _ = TranslateMessage(&msg);
          DispatchMessageW(&msg);
          if began.elapsed() >= std::time::Duration::from_millis(2) {
            break;
          }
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
    let _ = CloseHandle(token);
    ok.is_ok() && elevation.TokenIsElevated != 0
  }
}

fn main() {
  let Some(_mutex) = single_instance() else {
    return;
  };

  #[cfg(feature = "log")]
  log::init();
  report_panics();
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
