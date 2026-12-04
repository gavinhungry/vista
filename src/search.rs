//! Matching windows against the overview's filter query, and the editable
//! text of the search box.

/// Whether a window with this title and process name matches `query`:
/// either contains it, ignoring case. An empty query matches everything.
pub fn matches(query: &str, title: &str, process: &str) -> bool {
  let query = query.trim().to_lowercase();
  query.is_empty()
    || title.to_lowercase().contains(&query)
    || process.to_lowercase().contains(&query)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Motion {
  Left,
  Right,
  WordLeft,
  WordRight,
  Home,
  End,
}

/// Single-line text with a caret and selection, in UTF-16 units (as
/// DirectWrite counts them). The selection runs from `anchor` to `caret`.
#[derive(Debug, Default, Clone)]
pub struct Field {
  text: Vec<u16>,
  caret: usize,
  anchor: usize,
}

fn is_low_surrogate(u: u16) -> bool {
  (0xDC00..=0xDFFF).contains(&u)
}

fn is_space(u: u16) -> bool {
  char::from_u32(u as u32).is_some_and(char::is_whitespace)
}

impl Field {
  pub fn text(&self) -> String {
    String::from_utf16_lossy(&self.text)
  }

  pub fn units(&self) -> &[u16] {
    &self.text
  }

  pub fn is_empty(&self) -> bool {
    self.text.is_empty()
  }

  pub fn caret(&self) -> usize {
    self.caret
  }

  /// Start and end of the selection; equal when nothing is selected.
  pub fn selection(&self) -> (usize, usize) {
    (self.caret.min(self.anchor), self.caret.max(self.anchor))
  }

  pub fn clear(&mut self) {
    *self = Field::default();
  }

  pub fn select_all(&mut self) {
    self.anchor = 0;
    self.caret = self.text.len();
  }

  /// Replaces the selection with `units`.
  pub fn insert(&mut self, units: &[u16]) {
    let (start, end) = self.selection();
    self.text.splice(start..end, units.iter().copied());
    self.caret = start + units.len();
    self.anchor = self.caret;
  }

  /// Deletes the selection, or back to the previous character or word.
  pub fn backspace(&mut self, word: bool) {
    self.delete_towards(if word { Motion::WordLeft } else { Motion::Left });
  }

  /// Deletes the selection, or up to the next character or word.
  pub fn delete(&mut self, word: bool) {
    self.delete_towards(if word {
      Motion::WordRight
    } else {
      Motion::Right
    });
  }

  fn delete_towards(&mut self, motion: Motion) {
    if self.caret == self.anchor {
      self.anchor = self.target(motion);
    }
    self.insert(&[]);
  }

  /// Puts the caret at `pos` (a UTF-16 offset, as from hit-testing),
  /// extending the selection if `extend`. Never lands inside a surrogate
  /// pair.
  pub fn set_caret(&mut self, pos: usize, extend: bool) {
    let mut pos = pos.min(self.text.len());
    if pos > 0 && pos < self.text.len() && is_low_surrogate(self.text[pos]) {
      pos -= 1;
    }
    self.caret = pos;
    if !extend {
      self.anchor = pos;
    }
  }

  /// Selects the word at `pos`, or the run of spaces if it's between words,
  /// as double-clicking does.
  pub fn select_word_at(&mut self, pos: usize) {
    let t = &self.text;
    if t.is_empty() {
      return;
    }
    // The character at `pos`, or the last one when past the end.
    let at = pos.min(t.len() - 1);
    let space = is_space(t[at]);
    let mut start = at;
    while start > 0 && is_space(t[start - 1]) == space {
      start -= 1;
    }
    let mut end = at + 1;
    while end < t.len() && is_space(t[end]) == space {
      end += 1;
    }
    self.anchor = start;
    self.caret = end;
  }

  /// Moves the caret, extending the selection if `extend`. Without it, Left
  /// and Right collapse a selection to its start or end.
  pub fn move_caret(&mut self, motion: Motion, extend: bool) {
    let (start, end) = self.selection();
    self.caret = match motion {
      Motion::Left if !extend && start != end => start,
      Motion::Right if !extend && start != end => end,
      _ => self.target(motion),
    };
    if !extend {
      self.anchor = self.caret;
    }
  }

  fn target(&self, motion: Motion) -> usize {
    let t = &self.text;
    let mut i = self.caret;
    match motion {
      Motion::Home => 0,
      Motion::End => t.len(),
      Motion::Left => {
        i = i.saturating_sub(1);
        if i > 0 && is_low_surrogate(t[i]) {
          i -= 1;
        }
        i
      }
      Motion::Right => {
        i = (i + 1).min(t.len());
        if i < t.len() && is_low_surrogate(t[i]) {
          i += 1;
        }
        i
      }
      // To the start of this word, or the previous one.
      Motion::WordLeft => {
        while i > 0 && is_space(t[i - 1]) {
          i -= 1;
        }
        while i > 0 && !is_space(t[i - 1]) {
          i -= 1;
        }
        i
      }
      // To the start of the next word, as Windows edit controls do.
      Motion::WordRight => {
        while i < t.len() && !is_space(t[i]) {
          i += 1;
        }
        while i < t.len() && is_space(t[i]) {
          i += 1;
        }
        i
      }
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn empty_query_matches_everything() {
    assert!(matches("", "Anything", "app"));
    assert!(matches("  ", "", ""));
  }

  #[test]
  fn title_ignoring_case() {
    assert!(matches("readme", "README.md - Visual Studio Code", "Code"));
    assert!(!matches("notes", "README.md - Visual Studio Code", "Code"));
  }

  #[test]
  fn process_name() {
    assert!(matches("code", "main.rs - vista", "Code"));
    assert!(matches("term", "PowerShell", "WindowsTerminal"));
  }

  #[test]
  fn surrounding_spaces_ignored() {
    assert!(matches(" code ", "main.rs", "Code"));
  }

  fn field(s: &str) -> Field {
    let mut f = Field::default();
    f.insert(&s.encode_utf16().collect::<Vec<_>>());
    f
  }

  fn typed(f: &mut Field, s: &str) {
    f.insert(&s.encode_utf16().collect::<Vec<_>>());
  }

  #[test]
  fn typing_and_backspace() {
    let mut f = field("helo");
    f.move_caret(Motion::Left, false);
    typed(&mut f, "l");
    assert_eq!(f.text(), "hello");
    f.move_caret(Motion::End, false);
    f.backspace(false);
    assert_eq!(f.text(), "hell");
    assert_eq!(f.caret(), 4);
  }

  #[test]
  fn selection_is_replaced() {
    let mut f = field("hello world");
    f.move_caret(Motion::Home, false);
    f.move_caret(Motion::WordRight, true);
    assert_eq!(f.selection(), (0, 6));
    typed(&mut f, "big ");
    assert_eq!(f.text(), "big world");
  }

  #[test]
  fn select_all_then_type() {
    let mut f = field("abc");
    f.select_all();
    typed(&mut f, "x");
    assert_eq!(f.text(), "x");
  }

  #[test]
  fn arrows_collapse_selection() {
    let mut f = field("abcd");
    f.select_all();
    f.move_caret(Motion::Left, false);
    assert_eq!((f.caret(), f.selection()), (0, (0, 0)));
    f.select_all();
    f.move_caret(Motion::Right, false);
    assert_eq!(f.caret(), 4);
  }

  #[test]
  fn word_motion_and_deletion() {
    let mut f = field("one two  three");
    f.move_caret(Motion::WordLeft, false);
    assert_eq!(f.caret(), 9);
    f.move_caret(Motion::WordLeft, false);
    assert_eq!(f.caret(), 4);
    f.move_caret(Motion::WordRight, false);
    assert_eq!(f.caret(), 9);
    f.move_caret(Motion::End, false);
    f.backspace(true);
    assert_eq!(f.text(), "one two  ");
    f.move_caret(Motion::Home, false);
    f.delete(true);
    assert_eq!(f.text(), "two  ");
  }

  #[test]
  fn surrogate_pairs_move_as_one() {
    let mut f = field("a😀b");
    f.move_caret(Motion::Left, false);
    f.move_caret(Motion::Left, false);
    assert_eq!(f.caret(), 1);
    f.delete(false);
    assert_eq!(f.text(), "ab");
  }

  #[test]
  fn shift_home_selects_to_start() {
    let mut f = field("abc");
    f.move_caret(Motion::Left, false);
    f.move_caret(Motion::Home, true);
    assert_eq!(f.selection(), (0, 2));
  }

  #[test]
  fn click_places_caret_and_shift_click_extends() {
    let mut f = field("hello world");
    f.set_caret(3, false);
    assert_eq!((f.caret(), f.selection()), (3, (3, 3)));
    f.set_caret(8, true);
    assert_eq!(f.selection(), (3, 8));
    // Dragging back past the anchor selects the other way.
    f.set_caret(1, true);
    assert_eq!(f.selection(), (1, 3));
    f.set_caret(100, false);
    assert_eq!(f.caret(), 11);
  }

  #[test]
  fn caret_never_splits_a_surrogate_pair() {
    let mut f = field("a😀b");
    f.set_caret(2, false);
    assert_eq!(f.caret(), 1);
  }

  #[test]
  fn double_click_selects_word_or_spaces() {
    let mut f = field("one two  three");
    f.select_word_at(5);
    assert_eq!(f.selection(), (4, 7));
    f.select_word_at(7);
    assert_eq!(f.selection(), (7, 9));
    f.select_word_at(14);
    assert_eq!(f.selection(), (9, 14));
    typed(&mut f, "four");
    assert_eq!(f.text(), "one two  four");
  }
}
