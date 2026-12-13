//! Interactive displayed-pixel test driven by the adjacent RendererProbe.cs. Uses
//! its own process and overlay; doesn't claim Vista's hotkey or singleton.
use super::*;
use crate::config::Animations;
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::Graphics::Gdi::{
  BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, GetPixel,
  ReleaseDC, SRCCOPY, SelectObject,
};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
use windows::Win32::UI::HiDpi::{
  DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{IsWindowEnabled, VK_ESCAPE, VK_LWIN, VK_TAB};
use windows::Win32::UI::Shell::SHQueryUserNotificationState;
use windows::Win32::UI::WindowsAndMessaging::{
  DispatchMessageW, FindWindowW, IsWindow, MSG, PM_REMOVE, PeekMessageW, SW_SHOW, TranslateMessage,
  WM_KEYUP, WindowFromPoint,
};

fn config(previews: Previews) -> Config {
  Config {
    previews,
    animations: Animations::On,
    ..Config::default()
  }
}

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
  show(&config(mode));
  assert!(with(
    |o| o.capture_start.is_none() && o.capture_began.is_none()
  ));
  let mut samples = Vec::new();
  let mut first_motion = None;
  while is_animating() {
    pump();
    tick();
    present();
    first_motion.get_or_insert_with(|| began.elapsed());
    samples.push(pixel(x, y));
  }
  // Capture startup is serial and depends on the number of real desktop
  // windows. Wait for the fixture's actual handover rather than a fixed delay.
  let stripe_line = with(|o| {
    let slot = o.slots.iter().find(|s| s.window.hwnd == app).unwrap();
    let grid = slot_rect(o, slot, 1.0);
    let scale = grid.width / slot.from.width;
    (
      o.origin.left + (grid.left + 8.0 * scale) as i32,
      o.origin.top + (grid.top + 102.0 * scale) as i32,
      (165.0 * scale) as i32,
    )
  });
  let line = || patch(stripe_line.0, stripe_line.1, stripe_line.2, 1);
  let mut blend = Vec::new();
  let settled = Instant::now();
  loop {
    pump();
    present();
    if mode == Previews::Capture {
      blend.push(line());
    }
    if mode != Previews::Capture || with(|o| o.stack.moving(app).is_some_and(|l| !l.visible())) {
      break;
    }
    assert!(
      settled.elapsed() < Duration::from_secs(3),
      "fixture capture never took over"
    );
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
      o.origin.left + (r.left + r.width * 0.75) as i32,
      o.origin.top + (r.top + r.height * 0.75) as i32,
    )
  });
  assert_eq!(
    pixel(center.0, center.1),
    0xff,
    "red fixture preview at grid position {center:?}"
  );
  let r = enumerate::frame_bounds(app).unwrap();
  let pattern = || patch(r.left + 8, r.top + 85, 165, 38);
  if mode == Previews::Capture {
    // At a stripe edge the soft thumbnail and the sharp capture disagree.
    // Measure the intermediate displayed intensities at the strongest edge.
    let first = &blend[0];
    let last = blend.last().unwrap();
    let red = |p: u32| (p & 255) as i32;
    let i = (0..first.len())
      .max_by_key(|&i| (red(first[i]) - red(last[i])).abs())
      .unwrap();
    let levels: Vec<_> = blend.iter().map(|s| red(s[i])).collect();
    println!("displayed capture blend: {levels:?}");
    let (lo, hi) = (
      red(first[i]).min(red(last[i])),
      red(first[i]).max(red(last[i])),
    );
    assert!(
      hi - lo > 8 && levels.iter().any(|&v| v > lo + 2 && v < hi - 2),
      "missing intermediate sharpness"
    );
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
    // Simulate a late capture: give its slot back to DWM, then reattach
    // the ready capture after all the others have already handed over.
    let mut late = with(|o| {
      let slot = o.slots.iter().find(|s| s.window.hwnd == app).unwrap();
      let capture = slot.capture.take().unwrap();
      apply(o, o.openness);
      capture
    });
    present();
    present();
    with(|o| {
      late
        .set_showing(&o.scene.as_ref().unwrap().gfx, false, true)
        .unwrap();
      let slot = o.slots.iter().find(|s| s.window.hwnd == app).unwrap();
      slot.capture.replace(Some(late));
      apply(o, o.openness);
    });
    let started = Instant::now();
    loop {
      present();
      let v = red(line()[i]);
      if v > lo + 2 && v < hi - 2 {
        close();
        present();
        let next = red(line()[i]);
        assert!(
          (next - red(last[i])).abs() <= (v - red(last[i])).abs() + 2,
          "close restarted the blend: {v} -> {next}"
        );
        assert!(with(|o| o.stack.moving(app).unwrap().visible()));
        break;
      }
      assert!(
        started.elapsed() < capture::BLEND + capture::HANDOVER,
        "late capture didn't blend"
      );
    }
  } else {
    close();
  }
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
        left: o.origin.left + (r.left + r.width * 0.56) as i32,
        top: o.origin.top + (r.top + r.height * 0.6) as i32,
        right: o.origin.left + (r.left + r.width * 0.93) as i32,
        bottom: o.origin.top + (r.top + r.height * 0.92) as i32,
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

  let immediate = Config {
    open_close_previews: Previews::Capture,
    ..config(mode)
  };
  show(&immediate);
  assert_eq!(
    with(|o| o.capture_began.is_some()),
    mode == Previews::Capture
  );
  tick();
  present();
  let before = with(|o| (o.openness, o.detail_alpha));
  close();
  show(&immediate);
  assert_eq!(with(|o| (o.openness, o.detail_alpha)), before);
  let fallback = enumerate::surfaces(enumerate::primary_monitor(), with(|o| o.origin), None)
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

  show(&Config {
    animations: Animations::Off,
    ..config(mode)
  });
  assert!(with(|o| o.animation.is_none()
    && o.detail_hooks.is_empty()
    && !o.stack.has_desktop()));
  if mode == Previews::Capture {
    assert!(
      with(|o| o.capture_began.is_some()),
      "static grid should start captures immediately"
    );
  }
  close();
  assert!(!is_visible());

  let rear = HWND(number("VISTA_PROBE_REAR") as _);
  let overlap = (r.left + 200, r.top + 120);
  assert_eq!(
    pixel(overlap.0, overlap.1),
    0xff,
    "rear fixture must start behind A"
  );
  show(&config(mode));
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

  show(&config(mode));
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

  // Clicks are ignored while closing: one on a window on its way back must
  // not activate it, and one on the background must not restart the close.
  show(&config(mode));
  settle();
  close();
  tick();
  present();
  on_click(slot_center(app));
  assert!(
    with(|o| !o.handing_off && o.pending_focus.is_none()),
    "a click while closing activated a window"
  );
  on_click(LPARAM(0));
  assert_eq!(
    with(|o| o.animation.as_ref().map(|a| a.from)),
    Some(1.0),
    "a click while closing restarted the close"
  );
  settle();
  assert!(!is_visible());

  if mode == Previews::Capture {
    // Thumbnails carry the animations by default: closing sets each capture
    // aside for its thumbnail, and reopening brings the captures back once
    // the grid has settled.
    let took_over = || {
      let began = Instant::now();
      while with(|o| o.stack.moving(app).is_none_or(|l| l.visible())) {
        pump();
        present();
        assert!(
          began.elapsed() < Duration::from_secs(3),
          "the capture never took over from its thumbnail"
        );
      }
    };
    show(&config(mode));
    settle();
    took_over();
    close();
    let began = Instant::now();
    while began.elapsed() < Duration::from_millis(80) {
      pump();
      tick();
      present();
    }
    with(|o| {
      let slot = o.slots.iter().find(|s| s.window.hwnd == app).unwrap();
      assert!(o.animation.is_some() && o.stack.moving(app).unwrap().visible());
      assert!(
        !slot.capture.borrow().as_ref().unwrap().handed_over(),
        "the capture is still showing while closing"
      );
    });
    show(&config(mode));
    settle();
    took_over();
    close();
    settle();
    assert!(!is_visible());
  }
  taskbar_and_deactivation(mode, HWND(number("VISTA_PROBE_INCOMING") as _));
}

fn taskbar_and_deactivation(mode: Previews, incoming: HWND) {
  let monitor = enumerate::primary_monitor();
  let taskbar = unsafe { FindWindowW(w!("Shell_TrayWnd"), None) }.unwrap();
  let mut bar = RECT::default();
  unsafe {
    GetWindowRect(taskbar, &mut bar).unwrap();
  }
  let p = POINT {
    x: (bar.left + bar.right) / 2,
    y: (bar.top + bar.bottom) / 2,
  };
  for keep in [true, false] {
    let notification_state = unsafe { SHQueryUserNotificationState().unwrap() };
    show(&Config {
      show_taskbar: keep,
      ..config(mode)
    });
    settle();
    assert_eq!(
      unsafe { SHQueryUserNotificationState().unwrap() },
      notification_state,
      "Vista must not trigger fullscreen notification behavior"
    );
    let hwnd = with(|o| o.hwnd);
    let expected = if keep { monitor.work } else { monitor.rect };
    let mut bounds = RECT::default();
    unsafe {
      GetWindowRect(hwnd, &mut bounds).unwrap();
    }
    assert_eq!(Rect::from(bounds), expected);
    if monitor.rect != monitor.work {
      let hit = unsafe { GetAncestor(WindowFromPoint(p), GA_ROOT) };
      assert_eq!(hit, if keep { taskbar } else { hwnd }, "taskbar hit test");
      if !keep {
        // Include the right-hand tray (clock, notification glyph and padding)
        // as well as the background. A center swatch misses shell reflow.
        let w = (bar.right - bar.left).min(240);
        let h = (bar.bottom - bar.top).min(40);
        let swatch = || patch(bar.right - w, p.y - h / 2, w, h);
        let hidden = swatch();
        close();
        let mut landing = None;
        while is_animating() {
          pump();
          tick();
          present();
          if is_visible() && with(|o| o.openness == 0.0) {
            landing = Some(swatch());
          }
        }
        let real = swatch();
        let error = |samples: &[u32]| -> u32 {
          samples
            .iter()
            .zip(&real)
            .map(|(a, b)| {
              [0, 8, 16]
                .into_iter()
                .map(|s| ((a >> s) & 255u32).abs_diff((b >> s) & 255u32))
                .sum::<u32>()
            })
            .sum()
        };
        let landing_error = error(&landing.unwrap());
        let hidden_error = error(&hidden);
        println!("taskbar sample: settled and landed RGB errors {hidden_error}, {landing_error}");
        assert!(
          landing_error < hidden_error / 10,
          "clock, tray glyphs and backdrop should already match before hide"
        );
        show(&Config {
          show_taskbar: keep,
          ..config(mode)
        });
        settle();
      }
    }
    unsafe {
      let _ = ShowWindow(incoming, SW_SHOW);
      assert!(SetForegroundWindow(incoming).as_bool());
    }
    let wait = Instant::now();
    while !with(|o| o.yielding_focus) && wait.elapsed() < Duration::from_millis(400) {
      pump();
      present();
    }
    assert!(
      is_visible() && is_animating() && with(|o| o.yielding_focus),
      "focus loss should animate"
    );
    let r = enumerate::frame_bounds(incoming).unwrap();
    let sample = ((r.left + r.right) / 2, (r.top + r.bottom) / 2);
    // The real cyan window must cover Vista and receive input there.
    let mut seen = false;
    while is_animating() {
      pump();
      tick();
      present();
      if is_visible() && with(|o| o.openness > 0.1 && o.openness < 0.6) {
        assert_eq!(unsafe { GetForegroundWindow() }, incoming);
        assert_eq!(
          unsafe {
            GetAncestor(
              WindowFromPoint(POINT {
                x: sample.0,
                y: sample.1,
              }),
              GA_ROOT,
            )
          },
          incoming
        );
        assert!(with(|o| !o
          .stack
          .front_to_back()
          .any(|s| s.hwnd == incoming)));
        // DWM may still be fading in the new real window.
        seen |= pixel(sample.0, sample.1) == 0xffff00;
        if !keep && seen {
          break;
        }
      }
    }
    assert!(seen);
    if !keep {
      show(&Config {
        show_taskbar: keep,
        ..config(mode)
      });
      settle();
      assert!(is_open() && unsafe { GetForegroundWindow() } == hwnd);
      // A newly created slot follows the usual delayed eligibility check.
      let wait = Instant::now();
      while !with(|o| o.slots.iter().any(|s| s.window.hwnd == incoming))
        && wait.elapsed() < Duration::from_millis(400)
      {
        pump();
        if is_animating() {
          tick();
        }
        present();
      }
      assert!(with(
        |o| !o.yielding_focus && o.slots.iter().any(|s| s.window.hwnd == incoming)
      ));
      close();
      settle();
    } else {
      assert!(!is_visible());
      assert_eq!(unsafe { GetForegroundWindow() }, incoming);
    }
    unsafe {
      let _ = ShowWindow(incoming, SW_HIDE);
    }
  }
  show(&Config {
    animations: Animations::Off,
    ..config(mode)
  });
  unsafe {
    let _ = ShowWindow(incoming, SW_SHOW);
    let _ = SetForegroundWindow(incoming);
  }
  let start = Instant::now();
  while is_visible() && start.elapsed() < Duration::from_millis(300) {
    pump();
    present();
  }
  assert!(!is_visible() && !is_animating(), "animations off");
  if mode == Previews::Capture {
    shell_dismissals();
  }
}

fn shell_dismissals() {
  let chord = |keys: &[VIRTUAL_KEY]| {
    let key = |vk, flags| INPUT {
      r#type: INPUT_KEYBOARD,
      Anonymous: INPUT_0 {
        ki: KEYBDINPUT {
          wVk: vk,
          dwFlags: flags,
          ..Default::default()
        },
      },
    };
    let inputs: Vec<_> = keys
      .iter()
      .map(|&k| key(k, KEYBD_EVENT_FLAGS(0)))
      .chain(keys.iter().rev().map(|&k| key(k, KEYEVENTF_KEYUP)))
      .collect();
    assert_eq!(
      unsafe { SendInput(&inputs, size_of::<INPUT>() as i32) },
      inputs.len() as u32
    );
  };
  for start_menu in [false, true] {
    show(&config(Previews::Capture));
    settle();
    if start_menu {
      chord(&[VK_LWIN]);
    } else {
      chord(&[VK_MENU, VK_TAB]);
    }
    let begin = Instant::now();
    let mut animated = false;
    while is_visible() && begin.elapsed() < Duration::from_secs(2) {
      pump();
      if is_animating() {
        tick();
      }
      animated |= with(|o| o.yielding_focus && o.openness > 0.0 && o.openness < 1.0);
      present();
    }
    let foreground = unsafe { GetForegroundWindow() };
    let class = enumerate::class_name(foreground);
    println!(
      "{} dismissal: animated={animated}, foreground {class}",
      if start_menu { "Windows key" } else { "Alt+Tab" }
    );
    assert!(animated && !is_visible());
    if start_menu {
      let process = crate::icon::exe_path(foreground).unwrap();
      let name = std::path::Path::new(&process)
        .file_stem()
        .unwrap()
        .to_string_lossy();
      // On some builds Start gives its search host keyboard focus.
      assert!(
        ["StartMenuExperienceHost", "SearchHost"]
          .iter()
          .any(|host| name.eq_ignore_ascii_case(host)),
        "foreground {process:?}"
      );
      chord(&[VK_ESCAPE]);
    }
  }
}
#[test]
#[ignore = "requires RendererProbe --hosted-close"]
fn hosted_close_recovery() {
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
  show(&config(Previews::Capture));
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
  // What a second middle-click on it would ask to close.
  let again = with(|o| {
    let i = o.slots.iter().position(|s| s.window.hwnd == hwnd)?;
    watch_close(o, i)
  });
  finish_close();
  assert!(cycles > 10);
  assert!(recovered, "owner did not recover before test cleanup");
  assert_eq!(enumerate::frame_bounds(hwnd).unwrap(), frame);
  if behavior.ends_with("prompt") {
    assert!(prompt_answered && !stayed_open && unsafe { IsWindowEnabled(hwnd).as_bool() });
  } else if behavior != "exit" {
    assert!(stayed_open && selectable);
    assert_eq!(
      again,
      Some((hwnd, pid, false)),
      "a window that stayed open can't be asked to close again"
    );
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
  show(&config(Previews::Capture));
  settle();
  let r = enumerate::frame_bounds(hwnd).unwrap();
  // Sample inside the original client but away from any preview, including
  // its rounded corners, both before and throughout the grid relayout.
  let covered = |o: &Overlay, x: i32, y: i32| {
    o.slots.iter().any(|s| {
      let r = slot_rect(o, s, o.openness).grown(22.0);
      let x = (x - o.origin.left) as f32;
      let y = (y - o.origin.top) as f32;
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
    !unsafe { IsWindow(Some(hwnd)).as_bool() },
    "Calculator was hidden but did not actually close"
  );
  assert_eq!(different, 0);
}

#[test]
#[ignore = "requires an interactive desktop with a reserved taskbar area"]
fn display_change_preserves_search() {
  unsafe {
    SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2).unwrap();
    CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap();
  }
  create().unwrap();
  let mut cfg = config(Previews::Thumbnails);
  show(&cfg);
  settle();
  let query = "VistaNoMatchingWindows391";
  for unit in query.encode_utf16() {
    on_char(unit);
  }
  settle();
  with(|o| o.field.select_all());
  // Exercise a real change in usable bounds without moving the user's taskbar.
  cfg.show_taskbar = true;
  display_changed(&cfg);
  pump();
  settle();
  let mon = enumerate::primary_monitor();
  assert_ne!(mon.work, mon.rect);
  with(|o| {
    assert_eq!(o.origin, mon.work);
    assert_eq!(o.field.text(), query);
    assert_eq!(o.field.selection(), (0, query.len()));
    assert!(o.input.filtering());
    assert!(o.grid_windows.is_empty());
    for hwnd in [o.hwnd, o.top_hwnd, o.ui_hwnd] {
      let mut bounds = RECT::default();
      unsafe {
        GetWindowRect(hwnd, &mut bounds).unwrap();
      }
      assert_eq!(Rect::from(bounds), mon.work);
    }
  });
  close();
  settle();
}

#[test]
#[ignore = "requires an interactive desktop"]
fn interrupted_selection_does_not_click_through() {
  use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, WM_MOUSEWHEEL};
  unsafe {
    SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2).unwrap();
    CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap();
  }
  create().unwrap();
  show(&config(Previews::Thumbnails));
  settle();
  let (hwnd, field) = with(|o| {
    let x = o.origin.width() / 2;
    let y = scale(
      unsafe { GetDpiForWindow(o.hwnd) },
      SEARCH_MARGIN + SEARCH_HEIGHT / 2,
    );
    (o.hwnd, LPARAM((y << 16 | x) as isize))
  });
  let send = |msg, pos| unsafe {
    let buttons = if msg == WM_MOUSEWHEEL { 120 << 16 } else { 0 };
    SendMessageW(hwnd, msg, Some(WPARAM(buttons)), Some(pos));
  };
  let gap = LPARAM(0);
  send(WM_LBUTTONDOWN, field);
  send(WM_MOUSEWHEEL, gap);
  send(WM_RBUTTONUP, gap);
  assert!(with(|o| o.left_press == LeftPress::Selecting));
  unsafe { ReleaseCapture().unwrap() };
  assert!(!with(|o| o.left_press == LeftPress::Selecting));
  send(WM_LBUTTONUP, gap);
  assert!(is_open());
  send(WM_LBUTTONDOWN, gap);
  send(WM_LBUTTONUP, gap);
  settle();
  assert!(!is_visible());
}
