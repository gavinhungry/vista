use std::fs;
use std::path::PathBuf;

use serde::Deserialize;
use windows::Win32::UI::WindowsAndMessaging::{SPI_GETCLIENTAREAANIMATION, SystemParametersInfoW};
use windows::core::BOOL;

use crate::hotkey::Hotkey;

const DEFAULT_CONFIG: &str = r#"# Global hotkey. Modifiers: win, shift, ctrl, alt; required unless the key is
# F13-F24. Default: "win+shift+o"
hotkey = "win+shift+o"
# Show minimized windows in the overview. Default: true
include_minimized = true
# Animations: "system" follows Windows' "Animation effects" setting,
# "on" or "off" overrides it. Default: "system"
animations = "system"
# Window previews: "capture" draws them from captures of each window, scaled
# sharply; "thumbnails" uses Windows' own live thumbnails, which are lighter on
# GPU memory but softer. Default: "capture"
previews = "capture"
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

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RawConfig {
  hotkey: String,
  include_minimized: bool,
  animations: Animations,
  previews: Previews,
}

impl Default for RawConfig {
  fn default() -> Self {
    Self {
      hotkey: "win+shift+o".into(),
      include_minimized: true,
      animations: Animations::System,
      previews: Previews::Capture,
    }
  }
}

#[derive(Debug, Clone)]
pub struct Config {
  pub hotkey: Hotkey,
  pub include_minimized: bool,
  pub animations: Animations,
  pub previews: Previews,
}

impl Default for Config {
  fn default() -> Self {
    let raw = RawConfig::default();
    Self {
      hotkey: raw.hotkey.parse().expect("default hotkey is valid"),
      include_minimized: raw.include_minimized,
      animations: raw.animations,
      previews: raw.previews,
    }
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
  let hotkey = raw
    .hotkey
    .parse()
    .map_err(|e| format!("{}: hotkey: {e}", path.display()))?;
  Ok(Config {
    hotkey,
    include_minimized: raw.include_minimized,
    animations: raw.animations,
    previews: raw.previews,
  })
}
