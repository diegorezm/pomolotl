# Changelog

All notable changes to Pomolotl. Format based on [Keep a Changelog](https://keepachangelog.com/),
versions follow [Semantic Versioning](https://semver.org/).

## [1.2.1] - 2026-12-15

### Fixed
- **`pomolotl://start` brings Pomolotl to front:** invoking `pomolotl://start` while minimized,
  hidden in the tray, running in the Wayland headless daemon, or starting with `start_hidden = true`
  now opens and focuses the window (or focuses the floating mini timer when already in mini-only
  mode). Pass `silent=1` to keep background behavior for scripts.

## [1.2.0] - 2026-12-15

### Added
- **Built-in `Icle` theme** (`themes/icle.toml`) using the warm Pergaminho palette.
- **Session context (`label` & `meta`):**
  - New CLI flags `--label <text>`, `--meta <text>`, and `--clear-label` (combinable with `--start`).
  - Persisted in `state.toml` across restarts and Wayland GUI/daemon transitions.
  - Displayed subtly in the main views (with a clear `×` button) and floating mini timer, included
    in `--status`/`--watch` JSON & tooltips (Waybar), and exported to shell hooks as
    `POMOLOTL_LABEL` and `POMOLOTL_META`.
- **`pomolotl://` URL scheme:**
  - Supports `start`, `set`, `clear`, `toggle`, `pause`, `skip`, `reset`, and `show` with optional
    `label` and `meta` query parameters.
  - Registered in Linux desktop entry (`Exec=pomolotl %u`, `MimeType=x-scheme-handler/pomolotl;`)
    and Windows per-user installer (`HKCU\Software\Classes\pomolotl`).
- **Generic `[webhook]` integration** (`url`, `authorization`, `events = ["focus_end"]` in
  `config.toml` and Settings): sends JSON event payloads on a background thread via the OS's
  `curl` (passing `Authorization` over stdin `--config -` so tokens never appear in process lists).

## [1.1.2] - 2026-12-09

### Fixed
- **Wayland settings lag:** switched the settings window to a deferred viewport so scrolling,
  hovering and typing use its own Wayland frame callback instead of waiting on (or repainting) the
  main window.
- **Wayland floating mini timer:** closing the main window while the mini timer is open now keeps
  the mini timer running standalone (`--mini-only`, `app_id = "pomolotl-mini"`) instead of closing
  both windows.
- Windows CI clippy warning (`is_wayland` dead code).

### Changed
- Streamlined release workflow to build Windows (`setup.exe` + portable `.zip`) and Linux x86_64
  (`AppImage` + `.zsync` + `.tar.gz`) without slow smoke/ARM/signing jobs.

## [1.1.1] - 2026-12-09

### Fixed
- **Wayland close-to-tray & `--hidden`:** `winit` cannot hide an open window on Wayland
  (`set_visible(false)` is a no-op), which prevented closing Pomolotl when `close_to_tray = true`.
  On Wayland, hiding to the tray or starting hidden now switches in-place (`exec`) to a lightweight
  headless tray daemon (no OpenGL, 0% CPU while paused) and switches back cleanly when reopened.

### Changed
- Distinct Wayland `app_id`s per window (`pomolotl`, `pomolotl-mini`, `pomolotl-settings`) and
  `"Pomolotl · Mini"` title so compositors like Niri, Hyprland and Sway can apply separate window
  rules to each window.

## [1.1.0] - 2026-12-09

### Added
- **Linux x86_64 AppImage** with embedded `zsync` update metadata (`pomolotl-linux-x86_64.AppImage`
  + `.zsync`) for one-click delta updates in Gear Lever / AppImageUpdate.
- **Built-in opt-in auto-updater**: clicking an update notice downloads and applies the new AppImage
  in place on Linux (or runs the new installer on Windows), plus a **Check now** button in Settings.
- **Scriptable CLI status & streaming**:
  - `pomolotl --status [--json]` prints the live timer state (Waybar-ready with `--json`) without
    launching the GUI.
  - `pomolotl --watch [--json]` streams state changes line-by-line (NDJSON with `--json`), using
    0% CPU while paused.
- **Idempotent CLI commands**: `--start`, `--pause` (no-op when not running), `--toggle-window`,
  `--phase <focus|short|long>`, `--help`, and `--version`.
- **Event hooks** (`[hooks]` in `config.toml`): run shell commands on `on_focus_start`,
  `on_focus_end`, `on_break_start`, `on_break_end`, `on_pause`, and `on_resume` with `POMOLOTL_*`
  environment variables.

### Fixed
- Linux AppImage: "Start when I log in" (`start_with_system`) now registers `$APPIMAGE` instead of
  the temporary FUSE mount path, and quotes paths containing spaces.
- Linux desktop entry category changed to `Utility;Clock;` (removes duplicate main-category hint).

### Changed
- Release workflow builds Windows and Linux packages (macOS builds removed) with improved build
  caching.

## [1.0.0] - 2026-11-08

### Added
- A different sound for "focus starts" and "break starts" (`focus_kind`), and an optional soft
  ticking clock while focusing (`ticking`).
- Statistics: a bar chart of your focus time over the last 7 days.
- New or edited themes and characters in your folders show up by themselves (no Reload click).
- Linux ARM64 builds (`.deb` and `.tar.gz`), for Raspberry Pi and ARM laptops.
- Website configuration guide (https://diegorezm.github.io/pomolotl/docs.html): every setting with its
  default, key names, command line, how to make themes and characters. Generated from the code.
- **Floating timer**: a small borderless window that stays on top with the time left, the phase,
  the progress and the character. Drag to move, drag the corner to resize, double-click to open
  Pomolotl; remembers its place and size (`[mini]`, key `M`, tray menu, `pomolotl --mini`).
- **Settings in their own window**, bigger and easier to read: search (`/`) across every option, a
  sidebar with icons, each option on its own row with an explanation, switches and dropdowns, and
  "Restore defaults" (with a confirmation). Also in the tray menu and `pomolotl --settings`.
- **English UI** (now the main language) with Portuguese available; follows the OS by default
  (`appearance.language`).
- **Sounds** when a phase ends: chime, bell, soft (synthesized, no audio files) or your own
  `.wav`/`.mp3`/`.ogg`, with volume and a test button (`[sound]`).
- **Resume after restart**: the current session is saved to `state.toml` and restored (paused) the
  next time Pomolotl opens on the same day.
- **Statistics**: focus sessions and focus time for today, the last 7 days and all time.
- **Update notice**: checks GitHub releases once a day and shows a link when a new version exists.
  Never downloads anything; turn it off with `behavior.check_updates = false`.
- Tomato and capybara characters, with a visual character picker.
- `config.toml` is the single source of truth: created on first launch, applied live when edited,
  and never overwritten while it has an error. Shortcuts (`[keys]`) and window size (`[window]`)
  are configurable.
- Installers: Windows (Inno Setup + portable zip), Linux (`.deb`, `.tar.gz`) and macOS (`.dmg`).
- App icon (the axolotl's face) for the executable, window, installer and notifications.
- Command line: `pomolotl --toggle`, `--skip`, `--reset`, `--show`, `--quit` control the running app
  (bind them to a global shortcut).
- Release pipeline smoke tests: every package is installed on fresh Windows, Ubuntu 22.04/24.04 and
  macOS (arm64 + Intel) machines and runs a real pomodoro before anything is published.
- Windows installer option to turn off the update check; code signing (SignPath) and macOS
  notarization are wired in the release workflow, ready to switch on.

### Changed
- The cozy layout fills the whole window (no card border).
- Much lower memory use: ~12 MB open and ~7 MB in the tray (was ~110 MB), by handing the GPU
  driver's unused startup memory back to Windows.
- The update check uses the system's `curl` instead of a bundled HTTPS stack (smaller executable).

### Fixed
- Windows without a working OpenGL driver (virtual machines, remote desktop, Windows on ARM, CI
  runners): Pomolotl closed right away; it now falls back to Direct3D 12.
- macOS: the first notification no longer opens a "Choose Application" dialog.
- Windows 11: the title bar takes the theme's colors instead of the system's (a light theme
  had a dark title bar when Windows was in dark mode or used accent-colored title bars).

## [0.1.0] - 2026-11-07

First public release: cozy layout with the axolotl, classic ring layout, 8 themes + custom themes as
TOML files, system tray, notifications, single instance, start with the system.

[1.1.2]: https://github.com/diegorezm/pomolotl/releases/tag/v1.1.2
[1.1.1]: https://github.com/diegorezm/pomolotl/releases/tag/v1.1.1
[1.1.0]: https://github.com/diegorezm/pomolotl/releases/tag/v1.1.0
[1.0.0]: https://github.com/diegorezm/pomolotl/releases/tag/v1.0.0
[0.1.0]: https://github.com/diegorezm/pomolotl/releases/tag/v0.1.0
