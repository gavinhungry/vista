//! Interactive displayed-pixel test driven by the adjacent RendererProbe.cs. Uses
//! its own process and overlay; doesn't claim Vista's hotkey or singleton.
use super::*;
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::Graphics::Gdi::{
  BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, SRCCOPY, SelectObject,
};
use windows::Win32::Graphics::Gdi::{GetDC, GetPixel, ReleaseDC};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
use windows::Win32::UI::HiDpi::{
  DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::{
  DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage,
};

fn pixel(x: i32, y: i32) -> u32 {
  unsafe {
    let dc = GetDC(None);
    let color = GetPixel(dc, x, y);
    ReleaseDC(None, dc);
    color.0
  }
}

fn pump() {
  unsafe {
    let mut msg = MSG::default();
    while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
      let _ = TranslateMessage(&msg);
      DispatchMessageW(&msg);
    }
  }
}

// Copy the displayed patch once; GetPixel on a screen DC per pixel would
// span multiple presentations. Only numerical comparisons leave the process.
fn patch(x: i32, y: i32, w: i32, h: i32) -> Vec<u32> {
  unsafe {
    let screen = GetDC(None);
    let mem = CreateCompatibleDC(Some(screen));
    let bitmap = CreateCompatibleBitmap(screen, w, h);
    let old = SelectObject(mem, bitmap.into());
    BitBlt(mem, 0, 0, w, h, Some(screen), x, y, SRCCOPY).unwrap();
    let values = (0..h)
      .flat_map(|row| (0..w).map(move |col| GetPixel(mem, col, row).0))
      .collect();
    SelectObject(mem, old);
    let _ = DeleteObject(bitmap.into());
    let _ = DeleteDC(mem);
    ReleaseDC(None, screen);
    values
  }
}

fn present() {
  unsafe { DwmFlush().unwrap() };
}

fn settle() {
  while is_animating() {
    pump();
    tick();
    present();
  }
}

fn slot_center(hwnd: HWND) -> LPARAM {
  with(|o| {
    let slot = o.slots.iter().find(|s| s.window.hwnd == hwnd).unwrap();
    let r = slot_rect(o, slot, o.openness);
    let x = (r.left + r.width / 2.0) as i32;
    let y = (r.top + r.height / 2.0) as i32;
    LPARAM((y << 16 | x) as isize)
  })
}

#[test]
#[ignore = "requires the interactive RendererProbe --overview fixture"]
fn overview() {
  let number = |key| std::env::var(key).unwrap().parse::<isize>().unwrap();
  let app = HWND(number("VISTA_PROBE_APP") as _);
  let card = HWND(number("VISTA_PROBE_CARD") as _);
  let (x, y) = (
    number("VISTA_PROBE_X") as i32,
    number("VISTA_PROBE_Y") as i32,
  );
  let mode = if std::env::var("VISTA_PROBE_MODE").unwrap() == "capture" {
    Previews::Capture
  } else {
    Previews::Thumbnails
  };
  unsafe {
    SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2).unwrap();
    CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap();
  }
  create().unwrap();
  prepare_backdrop();
  let green = 0xff00;
  assert_eq!(
    pixel(x, y),
    green,
    "fixture tool must cover the reference pixel"
  );
  let began = Instant::now();
  show(true, true, mode);
  let mut samples = Vec::new();
  let mut first_motion = None;
  while is_animating() {
    pump();
    tick();
    present();
    first_motion.get_or_insert_with(|| began.elapsed());
    samples.push(pixel(x, y));
  }
  // Let queued captures arrive at a static grid, including the handover timer.
  let settled = Instant::now();
  while settled.elapsed() < Duration::from_millis(400) {
    pump();
    present();
  }
  let open = pixel(x, y);
  let center = with(|o| {
    assert!(
      o.slots
        .iter()
        .any(|s| s.window.hwnd == card && matches!(s.content, Content::Card(_)))
    );
    let slot = o
      .slots
      .iter()
      .find(|s| s.window.hwnd == app)
      .expect("fixture app slot");
    let r = slot_rect(o, slot, 1.0);
    if mode == Previews::Capture {
      assert!(
        slot.capture.borrow().as_ref().is_some_and(|c| c.ready()),
        "fixture capture did not acquire a frame"
      );
    }
    (
      o.work.left + (r.left + r.width * 0.75) as i32,
      o.work.top + (r.top + r.height * 0.75) as i32,
    )
  });
  assert_eq!(
    pixel(center.0, center.1),
    0xff,
    "red fixture preview at grid position"
  );
  let r = enumerate::frame_bounds(app).unwrap();
  let pattern = || patch(r.left + 8, r.top + 85, 165, 38);
  if mode == Previews::Capture {
    // Prove the settled image comes from WGC: remove the capture visual
    // for two refreshes without touching its DWM registration.
    let (visual, device) = with(|o| {
      let slot = o.slots.iter().find(|s| s.window.hwnd == app).unwrap();
      assert!(!o.stack.moving(app).unwrap().visible());
      (
        slot.capture.borrow().as_ref().unwrap().visual.clone(),
        o.scene.as_ref().unwrap().gfx.dcomp.clone(),
      )
    });
    unsafe {
      visual.SetOpacity2(0.0).unwrap();
      device.Commit().unwrap();
    }
    present();
    present();
    assert_ne!(
      pixel(center.0, center.1),
      0xff,
      "a second app image remains behind the capture"
    );
    unsafe {
      visual.SetOpacity2(1.0).unwrap();
      device.Commit().unwrap();
    }
    present();
  }
  close();
  let mut landing = Vec::new();
  let mut landed = Vec::new();
  let mut probe_fallback = false;
  let mut red_checks = 0;
  let sample_rect = || {
    with(|o| {
      let slot = o.slots.iter().find(|s| s.window.hwnd == app).unwrap();
      let r = slot_rect(o, slot, o.openness);
      // Lower-right solid red patch; stays clear of the stationary tool.
      Rect {
        left: o.work.left + (r.left + r.width * 0.56) as i32,
        top: o.work.top + (r.top + r.height * 0.6) as i32,
        right: o.work.left + (r.left + r.width * 0.93) as i32,
        bottom: o.work.top + (r.top + r.height * 0.92) as i32,
      }
    })
  };
  let mut previous = sample_rect();
  while is_animating() {
    pump();
    tick();
    present();
    if is_visible() {
      let current = sample_rect();
      let left = previous.left.max(current.left);
      let right = previous.right.min(current.right);
      let top = previous.top.max(current.top);
      let bottom = previous.bottom.min(current.bottom);
      if right > left && bottom > top {
        let (px, py) = ((left + right) / 2, (top + bottom) / 2);
        assert_eq!(
          pixel(px, py),
          0xff,
          "moving preview disappeared during close at ({px},{py})"
        );
        red_checks += 1;
      }
      previous = current;
      probe_fallback |= with(|o| o.stack.moving(app).is_some_and(|l| l.visible()));
      landing.push(pixel(x, y));
      if with(|o| o.openness == 0.0) {
        landed = pattern();
      }
    }
  }
  println!(
    "{mode:?}: hotkey path to first tick + flush {first_motion:?}; tool samples {samples:x?}, grid {open:x}, landing {landing:x?}"
  );
  assert_ne!(open, green);
  assert!(probe_fallback && red_checks > 1);
  // Distinguish the fading lime fixture from changes in the underlying
  // wallpaper as its dim/blur opacity changes. GetPixel returns 0xBBGGRR.
  let partly_green = |&c: &u32| {
    let g = (c >> 8) & 255;
    g < 250 && g > (c & 255).max((c >> 16) & 255) + 70
  };
  assert!(samples.iter().any(partly_green), "missing opening fade");
  assert!(landing.iter().any(partly_green), "missing closing fade");
  assert_eq!(landing.last(), Some(&green), "tool must land before hide");
  assert_eq!(pixel(x, y), green, "tool after hide");
  let real = pattern();
  assert!(
    real.contains(&0) && real.contains(&0xff),
    "expected black stripes on red"
  );
  assert_eq!(landed.len(), real.len());
  assert_eq!(
    landed.iter().zip(real).filter(|(a, b)| **a != *b).count(),
    0,
    "landed pattern moved or was resampled"
  );

  show(true, true, mode);
  tick();
  present();
  let before = with(|o| (o.openness, o.detail_alpha));
  close();
  show(true, true, mode);
  assert_eq!(with(|o| (o.openness, o.detail_alpha)), before);
  let fallback = enumerate::surfaces(enumerate::primary_monitor())
    .into_iter()
    .rev()
    .filter(|s| s.role != Role::Desktop)
    .collect();
  with(|o| {
    o.stack.sync(o.hwnd, o.ui_hwnd, fallback);
    assert!(!o.stack.has_desktop());
    assert!(o.stack.moving(app).is_some());
    apply(o, o.openness);
  });
  finish_close();

  show(true, false, mode);
  assert!(with(|o| o.animation.is_none()
    && o.detail_hooks.is_empty()
    && !o.stack.has_desktop()));
  close();
  assert!(!is_visible());

  let rear = HWND(number("VISTA_PROBE_REAR") as _);
  let overlap = (r.left + 200, r.top + 120);
  assert_eq!(
    pixel(overlap.0, overlap.1),
    0xff,
    "rear fixture must start behind A"
  );
  show(true, true, mode);
  settle();
  on_click(slot_center(rear));
  let mut last_color = None;
  while is_animating() {
    pump();
    tick();
    present();
    if is_visible() && with(|o| o.openness < 0.01) {
      last_color = Some(pixel(overlap.0, overlap.1));
    }
  }
  assert_eq!(
    last_color,
    Some(0xff00ff),
    "selected rear window must land in front"
  );
  assert_eq!(
    pixel(overlap.0, overlap.1),
    0xff00ff,
    "selected window must still be in front after hide"
  );

  show(true, true, mode);
  settle();
  // Left of the grid padding, inside the rear window's desktop client.
  let sample = (r.left + 8, r.top + 138);
  let background = pixel(sample.0, sample.1);
  on_middle_click(slot_center(rear));
  let mut changed = Vec::new();
  let start = Instant::now();
  while start.elapsed() < Duration::from_millis(650) {
    pump();
    if is_animating() {
      tick();
    }
    present();
    let color = pixel(sample.0, sample.1);
    if color != background {
      changed.push(color);
    }
  }
  assert!(is_visible() && with(|o| !o.slots.iter().any(|s| s.window.hwnd == rear)));
  assert!(
    changed.is_empty(),
    "desktop position exposed after middle click: {changed:x?}"
  );
  finish_close();
}
#[test]
#[ignore = "requires RendererProbe --hosted-close"]
fn hosted_close_recovery() {
  use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, GetForegroundWindow};
  let hwnd = HWND(
    std::env::var("VISTA_PROBE_OWNER")
      .unwrap()
      .parse::<isize>()
      .unwrap() as _,
  );
  let behavior = std::env::var("VISTA_PROBE_BEHAVIOR").unwrap();
  unsafe {
    SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2).unwrap();
    CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap();
  }
  assert_eq!(enumerate::title(hwnd), "Vista close fixture");
  let frame = enumerate::frame_bounds(hwnd).unwrap();
  create().unwrap();
  prepare_backdrop();
  show(true, true, Previews::Capture);
  settle();
  let (hwnd, pid, native_host) = with(|o| {
    let i = o.slots.iter().position(|s| s.window.hwnd == hwnd).unwrap();
    watch_close(o, i).unwrap()
  });
  assert!(!native_host);
  request_close(hwnd, pid, true); // Exercise the hosted branch on a controllable owner.
  assert!(hosted_close::pending(hwnd));
  if behavior == "exit" {
    shutdown();
  }
  let start = Instant::now();
  let mut prompt_answered = false;
  let mut cycles = 0;
  while start.elapsed() < Duration::from_millis(1200) {
    pump();
    if is_animating() {
      tick();
    }
    present();
    cycles += 1;
    if behavior.ends_with("prompt")
      && !prompt_answered
      && let Ok(dialog) = unsafe { FindWindowW(None, w!("Vista save fixture")) }
      && unsafe { GetForegroundWindow() } == dialog
      && !is_visible()
    {
      // Send Enter to the active dialog's default button, just like a user.
      use windows::Win32::UI::WindowsAndMessaging::{WM_KEYDOWN, WM_KEYUP};
      unsafe {
        PostMessageW(Some(dialog), WM_KEYDOWN, WPARAM(13), LPARAM(0)).unwrap();
        PostMessageW(Some(dialog), WM_KEYUP, WPARAM(13), LPARAM(0)).unwrap();
      }
      prompt_answered = true;
    }
  }
  let stayed_open = is_visible();
  let selectable = with(|o| {
    let Some(i) = o.slots.iter().position(|s| s.window.hwnd == hwnd) else {
      return false;
    };
    let r = slot_rect(o, &o.slots[i], o.openness);
    hit_test(o, r.left + r.width / 2.0, r.top + r.height / 2.0) == Some(i)
  });
  let recovered = !hosted_close::pending(hwnd) && unsafe { IsWindowVisible(hwnd).as_bool() };
  finish_close();
  assert!(cycles > 10);
  assert!(recovered, "owner did not recover before test cleanup");
  assert_eq!(enumerate::frame_bounds(hwnd).unwrap(), frame);
  if behavior.ends_with("prompt") {
    assert!(
      prompt_answered
        && !stayed_open
        && unsafe { windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled(hwnd).as_bool() }
    );
  } else if behavior != "exit" {
    assert!(stayed_open && selectable);
  } else {
    assert!(!stayed_open);
  }
  println!("recovered {behavior}: {cycles} UI refreshes, original bounds {frame:?}");
}

#[test]
#[ignore = "requires interactive desktop and a disposable Calculator HWND"]
fn calculator_close() {
  let hwnd = HWND(
    std::env::var("VISTA_PROBE_CALCULATOR")
      .unwrap()
      .parse::<isize>()
      .unwrap() as _,
  );
  unsafe {
    SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2).unwrap();
    CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap();
  }
  let window = enumerate::window(hwnd, false).unwrap();
  assert_eq!(window.title, "Calculator");
  // Put this disposable instance partly under the grid's left padding so
  // its real client remains observable with any number of other app slots.
  let work = enumerate::primary_monitor().work;
  unsafe {
    use windows::Win32::UI::WindowsAndMessaging::{SWP_NOSIZE, SetWindowPos};
    SetWindowPos(
      hwnd,
      None,
      work.left,
      work.top + 150,
      0,
      0,
      SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOSIZE,
    )
    .unwrap();
  }
  create().unwrap();
  prepare_backdrop();
  show(true, true, Previews::Capture);
  settle();
  let r = enumerate::frame_bounds(hwnd).unwrap();
  // Sample inside the original client but away from any preview, including
  // its rounded corners, both before and throughout the grid relayout.
  let covered = |o: &Overlay, x: i32, y: i32| {
    o.slots.iter().any(|s| {
      let r = slot_rect(o, s, o.openness).grown(22.0);
      let x = (x - o.work.left) as f32;
      let y = (y - o.work.top) as f32;
      x >= r.left && x <= r.left + r.width && y >= r.top && y <= r.top + r.height
    })
  };
  let mut points = vec![];
  for x in [r.left + 4, r.left + 8, r.left + 12] {
    for j in 1..6 {
      let y = r.top + r.height() * j / 6;
      if !with(|o| covered(o, x, y)) {
        points.push((x, y, pixel(x, y)));
      }
    }
  }
  assert!(!points.is_empty(), "no unobscured test pixels");
  println!("cal rect {r:?}, sampled {} points", points.len());
  on_middle_click(slot_center(hwnd));
  assert!(
    hosted_close::pending(hwnd),
    "hosted workaround was not exercised"
  );
  let mut changes = Vec::new();
  let start = Instant::now();
  while start.elapsed() < Duration::from_millis(750) {
    pump();
    if is_animating() {
      tick();
    }
    present();
    for &(x, y, bg) in &points {
      if !with(|o| covered(o, x, y)) {
        let p = pixel(x, y);
        changes.push((p, bg));
      }
    }
  }
  let different = changes
    .iter()
    .filter(|(a, b)| {
      [0, 8, 16]
        .into_iter()
        .any(|s| ((a >> s) & 255u32).abs_diff((b >> s) & 255u32) > 12)
    })
    .count();
  println!(
    "Calculator: {different}/{} background samples changed",
    changes.len()
  );
  assert!(is_visible() && with(|o| !o.slots.iter().any(|s| s.window.hwnd == hwnd)));
  finish_close();
  assert!(
    !unsafe { windows::Win32::UI::WindowsAndMessaging::IsWindow(Some(hwnd)).as_bool() },
    "Calculator was hidden but did not actually close"
  );
  assert_eq!(different, 0);
}
