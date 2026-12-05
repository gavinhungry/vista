//! Keyboard input while the overview is open: typing into the search box,
//! and moving the selection between windows in the grid.

use windows::Win32::UI::Input::KeyboardAndMouse::{
  GetKeyState, VIRTUAL_KEY, VK_A, VK_CONTROL, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME,
  VK_LEFT, VK_MENU, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_TAB, VK_UP,
};

use super::search_box::{draw_search, reset_blink};
use super::{
  Overlay, activate, apply, close, highlighted_index, leaving, set_highlight, update_filter, with,
};
use crate::search::Motion;

/// Matching windows in layout order: rows top to bottom, each left to right.
fn layout_order(o: &Overlay) -> Vec<usize> {
  let centre = |i: usize| o.slots[i].to.top + o.slots[i].to.height / 2.0;
  let same_row = o.gap as f32 / 2.0;
  let mut order: Vec<usize> = (0..o.slots.len()).filter(|&i| o.slots[i].visible).collect();
  // Slots in a row share a centre line, give or take rounding.
  order.sort_by(|&a, &b| {
    if (centre(a) - centre(b)).abs() < same_row {
      o.slots[a].to.left.total_cmp(&o.slots[b].to.left)
    } else {
      centre(a).total_cmp(&centre(b))
    }
  });
  order
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Direction {
  Left,
  Right,
  Up,
  Down,
}

/// The nearest matching window from slot `from` in `direction`. Left and
/// Right stay within the row; Up and Down go to the nearest row, then the
/// horizontally closest window in it.
fn neighbour(o: &Overlay, from: usize, direction: Direction) -> Option<usize> {
  let centre = |i: usize| {
    let r = o.slots[i].to;
    (r.left + r.width / 2.0, r.top + r.height / 2.0)
  };
  let (fx, fy) = centre(from);
  let same_row = o.gap as f32 / 2.0;
  let candidates = (0..o.slots.len())
    .filter(|&i| i != from && o.slots[i].visible)
    .map(|i| {
      let (x, y) = centre(i);
      (i, x - fx, y - fy)
    });
  match direction {
    Direction::Left | Direction::Right => {
      let sign = if direction == Direction::Right {
        1.0
      } else {
        -1.0
      };
      candidates
        .filter(|&(_, dx, dy)| dy.abs() < same_row && dx * sign > 0.0)
        .min_by(|a, b| (a.1 * sign).total_cmp(&(b.1 * sign)))
        .map(|(i, ..)| i)
    }
    Direction::Up | Direction::Down => {
      let sign = if direction == Direction::Down {
        1.0
      } else {
        -1.0
      };
      let ahead: Vec<_> = candidates
        .filter(|&(_, _, dy)| dy * sign >= same_row)
        .collect();
      let nearest_row = ahead.iter().map(|c| c.2 * sign).reduce(f32::min)?;
      ahead
        .into_iter()
        .filter(|c| c.2 * sign - nearest_row < same_row)
        .min_by(|a, b| a.1.abs().total_cmp(&b.1.abs()))
        .map(|(i, ..)| i)
    }
  }
}

/// Moves the keyboard selection: from the search box, Down enters the top
/// row at the window nearest the centre, under the box; within the grid,
/// between windows, with Up from the top row returning to the box.
fn move_highlight(o: &mut Overlay, direction: Direction) {
  let next = match highlighted_index(o) {
    None if direction == Direction::Down => match entry_point(o) {
      Some(next) => Some(next),
      None => return,
    },
    None => return,
    Some(from) => match neighbour(o, from, direction) {
      Some(next) => Some(next),
      None if direction == Direction::Up => None,
      None => return,
    },
  };
  set_highlight(o, next);
}

/// The window Down from the search box lands on: the top-row window nearest
/// the centre, under the box. Ties go to the left one.
fn entry_point(o: &Overlay) -> Option<usize> {
  let order = layout_order(o);
  let first = *order.first()?;
  let centre_y = |i: usize| o.slots[i].to.top + o.slots[i].to.height / 2.0;
  let centre_x = |i: usize| o.slots[i].to.left + o.slots[i].to.width / 2.0;
  let middle = (o.area.left + o.area.right) as f32 / 2.0;
  // Layout order lists the top row first, left to right, and min_by keeps
  // the first of equals.
  order
    .iter()
    .copied()
    .take_while(|&i| (centre_y(i) - centre_y(first)).abs() < o.gap as f32 / 2.0)
    .min_by(|&a, &b| {
      (centre_x(a) - middle)
        .abs()
        .total_cmp(&(centre_x(b) - middle).abs())
    })
}

/// Tab and Shift+Tab: the next or previous window in layout order,
/// wrapping. Does nothing while the search box has focus.
fn cycle_highlight(o: &mut Overlay, backwards: bool) {
  let Some(current) = highlighted_index(o) else {
    return;
  };
  let order = layout_order(o);
  let Some(pos) = order.iter().position(|&i| i == current) else {
    return;
  };
  let n = order.len();
  let next = if backwards {
    order[(pos + n - 1) % n]
  } else {
    order[(pos + 1) % n]
  };
  set_highlight(o, Some(next));
}

/// A character typed while open. With the search box focused it edits the
/// text. With a window selected, `/` returns focus to the box, and any other
/// character returns focus and is typed into it.
pub(super) fn on_char(unit: u16) {
  with(|o| {
    if leaving(o) {
      return;
    }
    reset_blink(o);
    // AltGr arrives as Ctrl+Alt and does type characters.
    let ctrl = key_down(VK_CONTROL) && !key_down(VK_MENU);
    if o.highlight.is_some() {
      if unit == u16::from(b'/') {
        set_highlight(o, None);
        return;
      }
      // Editing keys like Backspace only apply while the box has focus.
      if unit < 0x20 || unit == 0x7F || ctrl {
        return;
      }
      set_highlight(o, None);
    }
    match unit {
      0x08 => o.field.backspace(false),
      // Ctrl+Backspace.
      0x7F => o.field.backspace(true),
      0xD800..=0xDBFF => {
        o.high_surrogate = Some(unit);
        return;
      }
      0xDC00..=0xDFFF => {
        let Some(high) = o.high_surrogate.take() else {
          return;
        };
        o.field.insert(&[high, unit]);
      }
      // Other control characters: Enter, Esc and Tab are handled on key
      // down, and Ctrl+letter shortcuts arrive here as 0x01..0x1A.
      u if u < 0x20 || ctrl => return,
      u => o.field.insert(&[u]),
    }
    update_filter(o);
  });
}

pub(super) fn key_down(key: VIRTUAL_KEY) -> bool {
  unsafe { GetKeyState(key.0 as i32) < 0 }
}

/// Keys that aren't text: editing and caret keys in the search box, and
/// navigation, Enter and Esc. Returns false for keys it doesn't handle.
pub(super) fn on_key(key: VIRTUAL_KEY) -> bool {
  let ctrl = key_down(VK_CONTROL);
  let shift = key_down(VK_SHIFT);
  let action = with(|o| {
    if leaving(o) {
      return Some(KeyAction::None);
    }
    reset_blink(o);
    if key == VK_ESCAPE {
      // From a window, close outright; from the box, clear it first.
      if o.highlight.is_none() && !o.field.is_empty() {
        o.field.clear();
        update_filter(o);
        return Some(KeyAction::None);
      }
      return Some(KeyAction::Close);
    }
    if key == VK_RETURN {
      // Activates the selected window, or selects the first one.
      return Some(match highlighted_index(o) {
        Some(index) => KeyAction::Activate(index),
        None => {
          let first = layout_order(o).first().copied();
          set_highlight(o, first);
          KeyAction::None
        }
      });
    }
    if key == VK_TAB {
      cycle_highlight(o, shift);
      return Some(KeyAction::None);
    }
    let direction = match key {
      VK_LEFT => Some(Direction::Left),
      VK_RIGHT => Some(Direction::Right),
      VK_UP => Some(Direction::Up),
      VK_DOWN => Some(Direction::Down),
      _ => None,
    };
    if o.highlight.is_some() {
      if let Some(direction) = direction {
        move_highlight(o, direction);
      }
      return direction.map(|_| KeyAction::None);
    }
    // The search box has focus: Down enters the grid, and Left and Right
    // move the caret.
    if let Some(direction) = direction
      && matches!(direction, Direction::Up | Direction::Down)
    {
      move_highlight(o, direction);
      return Some(KeyAction::None);
    }
    let motion = match key {
      VK_LEFT if ctrl => Motion::WordLeft,
      VK_LEFT => Motion::Left,
      VK_RIGHT if ctrl => Motion::WordRight,
      VK_RIGHT => Motion::Right,
      VK_HOME => Motion::Home,
      VK_END => Motion::End,
      VK_DELETE => {
        o.field.delete(ctrl);
        update_filter(o);
        return Some(KeyAction::None);
      }
      VK_A if ctrl => {
        o.field.select_all();
        draw_search(o);
        apply(o, o.openness);
        return Some(KeyAction::None);
      }
      _ => return None,
    };
    o.field.move_caret(motion, shift);
    draw_search(o);
    apply(o, o.openness);
    Some(KeyAction::None)
  });
  match action {
    Some(KeyAction::Close) => close(),
    Some(KeyAction::Activate(index)) => activate(index),
    Some(KeyAction::None) => {}
    None => return false,
  }
  true
}

enum KeyAction {
  None,
  Close,
  Activate(usize),
}
