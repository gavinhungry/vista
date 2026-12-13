vista
=====

GNOME-style Activities Overview for Windows 11. Press a hotkey and every
window on your primary monitor slides into a zoomed-out grid over a blurred
copy of your wallpaper.

> Also ported to a Compiz plugin:
[Vista for Compiz](https://github.com/gavinhungry/vista-for-compiz)

Features
--------

- Live window previews that keep updating while the overview is open.
- Smooth animation from each window's real position into a natural layout.
- Blurred, dimmed wallpaper across the primary monitor, with an option to keep
  the taskbar visible.
- Minimized windows shown as icon cards, restored when clicked.
- Middle-click to close a window.
- Windows that open or close while the overview is open are added or removed.
- Type to filter windows by title or app name.

Running
-------

Run `vista.exe`. It runs in the background with no window or tray icon; stop
it from Task Manager.

Run it as administrator to restore or close elevated windows (e.g. an
elevated terminal). If you trigger the hotkey from a key remapper like
PowerToys or AutoHotkey, run that as administrator too.

Usage
-----

| Action                         | Result                           |
| ------------------------------ | -------------------------------- |
| Hotkey (default `Win+Shift+O`) | Open or close the overview       |
| Click a window                 | Switch to it                     |
| Middle-click a window          | Close it                         |
| Type                           | Filter windows by title or app   |
| Down, then arrow keys          | Navigate the previews            |
| Tab / Shift+Tab                | Next / previous window           |
| `/` outside the search box     | Back to the search box           |
| Enter                          | Switch to preview or pick first  |
| Esc                            | Clear the filter, or close       |
| Right-click or background      | Close the overview               |

Vista arranges previews in rows or columns, whichever lets them fill more
space. Tab follows that order and wraps. With nothing highlighted, Tab
starts at the first preview, Shift+Tab at the last.

Hover a preview to zoom it. Arrow keys, Tab and Enter start from the zoomed
preview. Hovering keeps the search box focused if you're typing, so Left
and Right still move the caret when there's text. Up from the top of the
grid returns to search. Typing from the grid also returns to search.

Configuration
-------------

`%APPDATA%\Vista\config.toml`, created on first run. Restart vista to apply
changes.

| Option                | Default         | Description                                            |
| --------------------- | --------------- | ------------------------------------------------------ |
| `hotkey`              | `"win+shift+o"` | Global hotkey (see below)                              |
| `include_minimized`   | `true`          | Show minimized windows                                 |
| `show_taskbar`        | `false`         | Leave the taskbar visible while the overview is open   |
| `animations`          | `"system"`      | `"system"` follows Windows' setting, or `"on"`/`"off"` |
| `previews`            | `"capture"`     | `"thumbnails"` or `"capture"` (see below)              |
| `open_close_previews` | `"thumbnails"`  | `"thumbnails"` or `"capture"` (see below)              |
| `fast_previews`       | `"thumbnails"`  | `"thumbnails"` or `"capture"` (see below)              |

Hotkeys are modifiers (`win`, `shift`, `ctrl`, `alt`) joined with `+` to a key,
e.g. `"ctrl+alt+space"`. Keys can be letters, digits, `F1`-`F24`, or names like
`space`, `tab`, `esc`, `home`, `pageup` and `left`. At least one modifier is
required, except for `F13`-`F24`, which can be used on their own (`"F13"`).

With `previews = "capture"`, vista captures each window and scales it itself,
which is sharper than Windows' own thumbnails. By default, live Windows
thumbnails carry the opening and closing animations, which is smoother: captures
start when the grid settles, and give way to the thumbnails again as it closes.
Set `open_close_previews = "capture"` to use captures throughout: sharper while
moving, but it can drop frames. The option only matters when the overview
animates open and closed: with `animations` on, by Windows' setting
(`"system"`) or with `"on"`. Other movement, such as the hover zoom, stays on
captures either way. `previews = "thumbnails"` keeps using the thumbnails:
lighter, but softer when windows are scaled down. Capture falls back to
thumbnails for any window it can't capture, or entirely if "Screenshot borders"
access for vista is turned off in Windows' privacy settings. It also shows the
thumbnail for a window that changes on most of the display's refreshes, such as
one playing high frame rate video, which a capture can't show smoothly. To tell
those apart, each capture appears a moment after its window's first frame. Set
`fast_previews = "capture"` to keep every window on its capture and skip that
wait, if windows rarely change that fast: those that do may judder, and slow the
overview's response while they do.

Development
-----------

### From Windows

```powershell
cargo build --release
cargo fmt --check
cargo clippy --all-targets
cargo test
```

Stop vista (`taskkill /IM vista.exe /F`) before rebuilding.

### From WSL

`dev.sh` runs the Windows toolchain from WSL. Output goes to
`%USERPROFILE%\.cargo-target\vista` (override with `CARGO_TARGET_DIR`).

```
./dev.sh build [cargo args]   stop any running copy, build, then print the exe path
./dev.sh start [cargo args]   stop, build, then launch
./dev.sh start --admin        ...as administrator (UAC prompt)
./dev.sh stop [--admin]       stop any running copy (--admin: an elevated one)
./dev.sh dist                 release builds without logging, to dist/vista-{x64,arm64}.exe
./dev.sh check                formatting, clippy and tests
./dev.sh cargo <args>         any other cargo command
```

### Toolchain

From PowerShell:

```powershell
winget install Rustlang.Rustup
$override = @(
  "--quiet --wait"
  "--add Microsoft.VisualStudio.Workload.VCTools"
  "--add Microsoft.VisualStudio.Component.VC.Tools.ARM64"
  "--includeRecommended"
) -join " "
winget install Microsoft.VisualStudio.BuildTools --override $override
rustup default stable-x86_64-pc-windows-msvc
rustup target add aarch64-pc-windows-msvc
```

The ARM64 component and target are only needed for `./dev.sh dist`. On an
existing Build Tools install, add the "MSVC ARM64/ARM64EC build tools" component
in the Visual Studio Installer.

License
-------
This software is released under the terms of the **MIT license**. See `LICENSE`.
