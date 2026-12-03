use std::fmt;
use std::str::FromStr;

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{
  HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN, RegisterHotKey,
  UnregisterHotKey,
};

pub const HOTKEY_ID: i32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hotkey {
  pub win: bool,
  pub ctrl: bool,
  pub alt: bool,
  pub shift: bool,
  pub vk: u32,
}

impl Hotkey {
  fn modifiers(&self) -> HOT_KEY_MODIFIERS {
    let mut m = MOD_NOREPEAT;
    if self.win {
      m |= MOD_WIN;
    }
    if self.ctrl {
      m |= MOD_CONTROL;
    }
    if self.alt {
      m |= MOD_ALT;
    }
    if self.shift {
      m |= MOD_SHIFT;
    }
    m
  }

  pub fn register(&self, hwnd: HWND) -> windows::core::Result<()> {
    unsafe { RegisterHotKey(Some(hwnd), HOTKEY_ID, self.modifiers(), self.vk) }
  }

  pub fn unregister(hwnd: HWND) {
    unsafe {
      let _ = UnregisterHotKey(Some(hwnd), HOTKEY_ID);
    }
  }
}

const NAMED_KEYS: &[(&str, u32)] = &[
  ("space", 0x20),
  ("tab", 0x09),
  ("enter", 0x0D),
  ("esc", 0x1B),
  ("escape", 0x1B),
  ("backspace", 0x08),
  ("insert", 0x2D),
  ("delete", 0x2E),
  ("home", 0x24),
  ("end", 0x23),
  ("pageup", 0x21),
  ("pagedown", 0x22),
  ("left", 0x25),
  ("up", 0x26),
  ("right", 0x27),
  ("down", 0x28),
  ("`", 0xC0),
  ("-", 0xBD),
  ("=", 0xBB),
  ("[", 0xDB),
  ("]", 0xDD),
  ("\\", 0xDC),
  (";", 0xBA),
  ("'", 0xDE),
  (",", 0xBC),
  (".", 0xBE),
  ("/", 0xBF),
];

fn key_from_name(name: &str) -> Option<u32> {
  if let [c] = name.as_bytes()
    && c.is_ascii_alphanumeric()
  {
    return Some(c.to_ascii_uppercase() as u32);
  }
  if let Some(n) = name.strip_prefix('f').and_then(|n| n.parse::<u32>().ok())
    && (1..=24).contains(&n)
  {
    return Some(0x70 + n - 1);
  }
  NAMED_KEYS
    .iter()
    .find(|(k, _)| *k == name)
    .map(|(_, vk)| *vk)
}

fn key_name(vk: u32) -> String {
  match vk {
    0x30..=0x39 | 0x41..=0x5A => (vk as u8 as char).to_string(),
    0x70..=0x87 => format!("F{}", vk - 0x70 + 1),
    _ => NAMED_KEYS
      .iter()
      .find(|(_, v)| *v == vk)
      .map(|(k, _)| k.to_string())
      .unwrap_or_else(|| format!("0x{vk:02X}")),
  }
}

impl FromStr for Hotkey {
  type Err = String;

  fn from_str(s: &str) -> Result<Self, String> {
    let mut hk = Hotkey {
      win: false,
      ctrl: false,
      alt: false,
      shift: false,
      vk: 0,
    };
    let parts: Vec<String> = s
      .split('+')
      .map(|p| p.trim().to_ascii_lowercase())
      .collect();
    let Some((key, mods)) = parts.split_last() else {
      return Err("empty hotkey".into());
    };
    for m in mods {
      let flag = match m.as_str() {
        "win" => &mut hk.win,
        "ctrl" | "control" => &mut hk.ctrl,
        "alt" => &mut hk.alt,
        "shift" => &mut hk.shift,
        other => return Err(format!("unknown modifier {other:?}")),
      };
      if *flag {
        return Err(format!("modifier {m:?} given twice"));
      }
      *flag = true;
    }
    hk.vk = key_from_name(key).ok_or_else(|| format!("unknown key {key:?}"))?;
    // F13-F24 are rarely used, so they're safe to take over without a modifier.
    if mods.is_empty() && !(0x7C..=0x87).contains(&hk.vk) {
      return Err("hotkey needs a modifier unless the key is F13-F24".into());
    }
    Ok(hk)
  }
}

impl fmt::Display for Hotkey {
  fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
    for (on, name) in [
      (self.win, "Win"),
      (self.ctrl, "Ctrl"),
      (self.alt, "Alt"),
      (self.shift, "Shift"),
    ] {
      if on {
        write!(f, "{name}+")?;
      }
    }
    f.write_str(&key_name(self.vk))
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn bare_f13_to_f24() {
    for (s, shown) in [("F13", "F13"), ("f24", "F24")] {
      let hk: Hotkey = s.parse().unwrap();
      assert!(!hk.win && !hk.ctrl && !hk.alt && !hk.shift);
      assert_eq!(hk.to_string(), shown);
    }
  }

  #[test]
  fn other_bare_keys_rejected() {
    for s in ["F12", "F1", "a", "space"] {
      assert!(s.parse::<Hotkey>().is_err(), "{s} should be rejected");
    }
  }

  #[test]
  fn modifiers_with_f13() {
    let hk: Hotkey = "ctrl+F13".parse().unwrap();
    assert!(hk.ctrl);
    assert_eq!(hk.to_string(), "Ctrl+F13");
  }
}
