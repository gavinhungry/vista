use std::fs;
use std::path::PathBuf;

use serde::Deserialize;
use windows::Win32::UI::WindowsAndMessaging::{SPI_GETCLIENTAREAANIMATION, SystemParametersInfoW};
use windows::core::BOOL;

use crate::hotkey::Hotkey;

const DEFAULT_CONFIG: &str = r#"# Open or close the overview. Combine a key with win, shift, ctrl, or alt.
# F13 through F24 can also be used on their own.
hotkey = "win+shift+o"

# Include minimized windows as cards.
include_minimized = true

# Leave room for the taskbar while the overview is open.
show_taskbar = false

# Follow Windows' animation setting, or override it with "on" or "off".
animations = "system"

# Use "thumbnails" for Windows' own previews, or "capture" for sharper ones.
previews = "capture"

# Use "thumbnails" for a smoother open and close, or "capture" to stay sharp.
# Ignored unless previews = "capture" and animations are on.
open_close_previews = "thumbnails"

# Use "thumbnails" to keep fast-changing windows, like high frame rate video,
# smooth, or "capture" to keep them sharp and show the rest a moment sooner.
# Ignored unless previews = "capture".
fast_previews = "thumbnails"
"#;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Animations {
  #[default]
  System,
  On,
  Off,
}

impl Animations {
  /// Whether to animate, resolving `System` from the current Windows setting.
  pub fn enabled(self) -> bool {
    match self {
      Animations::On => true,
      Animations::Off => false,
      Animations::System => {
        let mut on = BOOL(1);
        let ok = unsafe {
          SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some(&mut on as *mut _ as _),
            Default::default(),
          )
        };
        ok.is_err() || on.as_bool()
      }
    }
  }
}

/// How window previews are drawn.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Previews {
  /// Captured with Windows.Graphics.Capture and scaled by vista, falling
  /// back to DWM thumbnails per window when capture isn't available.
  #[default]
  Capture,
  /// DWM thumbnails only.
  Thumbnails,
}

#[derive(Debug, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RawConfig {
  hotkey: String,
  include_minimized: bool,
  show_taskbar: bool,
  animations: Animations,
  previews: Previews,
  open_close_previews: Previews,
  fast_previews: Previews,
}

impl Default for RawConfig {
  fn default() -> Self {
    Self {
      hotkey: "win+shift+o".into(),
      include_minimized: true,
      show_taskbar: false,
      animations: Animations::System,
      previews: Previews::Capture,
      open_close_previews: Previews::Thumbnails,
      fast_previews: Previews::Thumbnails,
    }
  }
}

#[derive(Debug, Clone)]
pub struct Config {
  pub hotkey: Hotkey,
  pub include_minimized: bool,
  pub show_taskbar: bool,
  pub animations: Animations,
  pub previews: Previews,
  /// What draws the previews while the overview opens and closes; only
  /// differs from `previews` when that is `Capture`.
  pub open_close_previews: Previews,
  /// What draws windows that change on most refreshes; only differs from
  /// `previews` when that is `Capture`.
  pub fast_previews: Previews,
}

impl TryFrom<RawConfig> for Config {
  type Error = String;

  fn try_from(raw: RawConfig) -> Result<Self, String> {
    Ok(Self {
      hotkey: raw.hotkey.parse().map_err(|e| format!("hotkey: {e}"))?,
      include_minimized: raw.include_minimized,
      show_taskbar: raw.show_taskbar,
      animations: raw.animations,
      previews: raw.previews,
      open_close_previews: raw.open_close_previews,
      fast_previews: raw.fast_previews,
    })
  }
}

impl Default for Config {
  fn default() -> Self {
    RawConfig::default()
      .try_into()
      .expect("default hotkey is valid")
  }
}

pub fn path() -> Option<PathBuf> {
  let base = std::env::var_os("APPDATA")?;
  Some(PathBuf::from(base).join("Vista").join("config.toml"))
}

/// Ensures the config file exists, writing commented defaults if it doesn't.
pub fn ensure_exists() -> Result<PathBuf, String> {
  let path = path().ok_or("APPDATA is not set")?;
  if !path.exists() {
    if let Some(dir) = path.parent() {
      fs::create_dir_all(dir).map_err(|e| format!("creating {}: {e}", dir.display()))?;
    }
    fs::write(&path, DEFAULT_CONFIG.replace('\n', "\r\n"))
      .map_err(|e| format!("writing {}: {e}", path.display()))?;
    crate::log!("wrote default config to {}", path.display());
  }
  Ok(path)
}

pub fn load() -> Result<Config, String> {
  let path = ensure_exists()?;
  let text = fs::read_to_string(&path).map_err(|e| format!("reading {}: {e}", path.display()))?;
  let raw: RawConfig = toml::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
  raw
    .try_into()
    .map_err(|e| format!("{}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn template_matches_the_defaults() {
    let template: RawConfig = toml::from_str(DEFAULT_CONFIG).unwrap();
    assert_eq!(template, RawConfig::default());
    assert_eq!(Config::default().hotkey, template.hotkey.parse().unwrap());
  }

  #[test]
  fn opening_and_closing_use_thumbnails_by_default() {
    let open_close_previews = |text| {
      toml::from_str::<RawConfig>(text)
        .unwrap()
        .open_close_previews
    };
    for text in [DEFAULT_CONFIG, ""] {
      assert_eq!(open_close_previews(text), Previews::Thumbnails);
    }
    assert_eq!(
      open_close_previews(r#"open_close_previews = "capture""#),
      Previews::Capture
    );
  }

  #[test]
  fn fast_windows_use_thumbnails_by_default() {
    let fast_previews = |text| toml::from_str::<RawConfig>(text).unwrap().fast_previews;
    for text in [DEFAULT_CONFIG, ""] {
      assert_eq!(fast_previews(text), Previews::Thumbnails);
    }
    assert_eq!(
      fast_previews(r#"fast_previews = "capture""#),
      Previews::Capture
    );
  }

  #[test]
  fn taskbar_is_opt_in_with_or_without_the_template() {
    for text in [DEFAULT_CONFIG, ""] {
      assert!(!toml::from_str::<RawConfig>(text).unwrap().show_taskbar);
    }
    assert!(
      toml::from_str::<RawConfig>("show_taskbar = true")
        .unwrap()
        .show_taskbar
    );
  }
}
