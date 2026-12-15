//! Commands that arrive from outside the egui loop (tray menu, tray clicks,
//! a second `pomolotl` launch, the config file watcher). Producers send them
//! through an `mpsc` channel and call `ctx.request_repaint()` so `App::logic`
//! wakes up and applies them.

use crate::timer::Phase;
use crate::updates::{UpdateInfo, UpdateResult};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    ShowWindow,
    ToggleWindow,
    ToggleTimer,
    Start,
    Pause,
    Skip,
    Reset,
    SwitchTo(Phase),
    /// Set active session context (`label` and `meta`), optionally switching to focus, starting, and showing the window.
    SetContext {
        label: Option<String>,
        meta: Option<String>,
        start_focus: bool,
        show_window: bool,
    },
    /// Clear active session context (`label` and `meta`).
    ClearContext,
    /// Show / hide the floating timer.
    ToggleMini,
    OpenSettings,
    Quit,
    /// `config.toml` changed on disk.
    ReloadConfig,
    /// Something in the user's themes/ or characters/ folder changed.
    ReloadFiles,
    /// A newer release exists.
    UpdateAvailable(UpdateInfo),
    /// Manual "Check for updates" finished.
    UpdateCheckFinished(Result<Option<UpdateInfo>, String>),
    /// In-app update download/install finished.
    UpdateInstalled(UpdateResult),
}
