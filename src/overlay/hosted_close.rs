//! ApplicationFrameHost can leave a shell close animation in front of Vista.
//! Briefly hide only the frame the user explicitly asked to close. Arm the
//! recovery timer before queuing the hide: even a slow/ignored WM_CLOSE must
//! not strand the app or block Vista's message loop.
use std::cell::RefCell;
use std::time::{Duration, Instant};

use super::OVERLAY_HWND;
use crate::{enumerate, log};
use windows::Win32::Foundation::{HANDLE, HWND};
use windows::Win32::UI::WindowsAndMessaging::{
  GA_ROOT, GetAncestor, GetPropW, IsIconic, IsWindowVisible, KillTimer, RemovePropW,
  SET_WINDOW_POS_FLAGS, SWP_ASYNCWINDOWPOS, SWP_HIDEWINDOW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
  SWP_NOZORDER, SWP_SHOWWINDOW, SetPropW, SetTimer, SetWindowPos,
};
use windows::core::{PCWSTR, Result, w};

pub(super) const TIMER: usize = 4;
const GRACE: Duration = Duration::from_millis(250);
const MARKER: PCWSTR = w!("Vista.PendingHostedClose");

struct Pending {
  hwnd: HWND,
  pid: u32,
  until: Instant,
}

thread_local! {
  static HIDDEN: RefCell<Vec<Pending>> = const { RefCell::new(Vec::new()) };
}

fn marked(hwnd: HWND) -> bool {
  unsafe { GetPropW(hwnd, MARKER).0 == OVERLAY_HWND.get().0 }
}

pub(super) fn pending(hwnd: HWND) -> bool {
  HIDDEN.with_borrow(|list| {
    list
      .iter()
      .any(|p| p.hwnd == hwnd && p.pid == enumerate::process_id(hwnd))
  }) && marked(hwnd)
}

fn visibility(hwnd: HWND, flag: SET_WINDOW_POS_FLAGS) -> Result<()> {
  unsafe {
    SetWindowPos(
      hwnd,
      None,
      0,
      0,
      0,
      0,
      flag | SWP_NOSIZE | SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS,
    )
  }
}

pub(super) fn hide(hwnd: HWND, pid: u32) -> bool {
  let overlay = OVERLAY_HWND.get();
  unsafe {
    if !IsWindowVisible(hwnd).as_bool()
      || IsIconic(hwnd).as_bool()
      || !GetPropW(hwnd, MARKER).is_invalid()
      || SetTimer(Some(overlay), TIMER, 50, None) == 0
    {
      return false;
    }
    if SetPropW(hwnd, MARKER, Some(HANDLE(overlay.0))).is_err() {
      return false;
    }
  }
  HIDDEN.with_borrow_mut(|list| {
    list.push(Pending {
      hwnd,
      pid,
      until: Instant::now() + GRACE,
    })
  });
  if visibility(hwnd, SWP_HIDEWINDOW).is_err() {
    restore(|p| p.hwnd == hwnd);
    return false;
  }
  true
}

pub(super) fn undo(hwnd: HWND) {
  restore(|p| p.hwnd == hwnd);
}

// Frameworks can omit GW_OWNER when showing a modal for a hidden owner.
// A process match alone is insufficient (ApplicationFrameHost is shared).
pub(super) fn is_modal_for(owner: HWND, dialog: HWND) -> bool {
  use windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
  use windows::Win32::UI::WindowsAndMessaging::{
    GUITHREADINFO, GetGUIThreadInfo, GetWindowThreadProcessId,
  };
  unsafe {
    if owner == dialog
      || IsWindowEnabled(owner).as_bool()
      || !IsWindowVisible(dialog).as_bool()
      || GetAncestor(dialog, GA_ROOT) != dialog
    {
      return false;
    }
    let tid = GetWindowThreadProcessId(owner, None);
    let mut gui = GUITHREADINFO {
      cbSize: size_of::<GUITHREADINFO>() as u32,
      ..Default::default()
    };
    tid != 0
      && GetWindowThreadProcessId(dialog, None) == tid
      && GetGUIThreadInfo(tid, &mut gui).is_ok()
      && gui.hwndActive == dialog
  }
}

fn restore(due: impl Fn(&Pending) -> bool) {
  let due: Vec<_> = HIDDEN.with_borrow_mut(|list| list.extract_if(.., |p| due(p)).collect());
  for p in due {
    if enumerate::process_id(p.hwnd) != p.pid || !marked(p.hwnd) {
      continue;
    }
    // Queue the show even if the target is busy and hasn't processed the
    // asynchronous hide yet. Neither operation changes placement or focus.
    if let Err(e) = visibility(p.hwnd, SWP_SHOWWINDOW) {
      log!("restoring hosted frame {:?}: {e}", p.hwnd);
      HIDDEN.with_borrow_mut(|list| list.push(p));
    } else {
      unsafe {
        let _ = RemovePropW(p.hwnd, MARKER);
      }
    }
  }
}

pub(super) fn restore_all() {
  restore(|_| true);
}

pub(super) fn recover(overlay: HWND) {
  restore(|p| p.until <= Instant::now());
  if HIDDEN.with_borrow(|list| list.is_empty()) {
    unsafe {
      let _ = KillTimer(Some(overlay), TIMER);
    }
  }
}
