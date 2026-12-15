//! User-configured shell hooks for timer events (`[hooks]` in `config.toml`).
//!
//! Empty hooks spawn nothing. Non-empty hooks run on a short-lived background
//! thread with `POMOLOTL_*` environment variables describing the event.

use std::process::{Command, Stdio};

use crate::config::Hooks;
use crate::timer::Phase;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HookEvent {
    FocusStart,
    FocusEnd,
    BreakStart,
    BreakEnd,
    Pause,
    Resume,
}

impl HookEvent {
    pub fn name(self) -> &'static str {
        match self {
            HookEvent::FocusStart => "focus_start",
            HookEvent::FocusEnd => "focus_end",
            HookEvent::BreakStart => "break_start",
            HookEvent::BreakEnd => "break_end",
            HookEvent::Pause => "pause",
            HookEvent::Resume => "resume",
        }
    }

    pub fn command(self, hooks: &Hooks) -> &str {
        match self {
            HookEvent::FocusStart => &hooks.on_focus_start,
            HookEvent::FocusEnd => &hooks.on_focus_end,
            HookEvent::BreakStart => &hooks.on_break_start,
            HookEvent::BreakEnd => &hooks.on_break_end,
            HookEvent::Pause => &hooks.on_pause,
            HookEvent::Resume => &hooks.on_resume,
        }
    }
}

#[derive(Clone, Debug)]
pub struct HookContext {
    pub phase: Phase,
    pub next_phase: Option<Phase>,
    pub sessions_today: u32,
    pub duration_secs: u64,
    pub label: Option<String>,
    pub meta: Option<String>,
}

/// Run a single hook if configured. Does nothing when the hook string is empty.
pub fn run(hooks: &Hooks, event: HookEvent, ctx: HookContext) {
    run_many(hooks, &[(event, ctx)]);
}

/// Run one or more hooks sequentially on a single background thread (e.g.
/// `on_focus_end` followed by `on_break_start` when auto-start is enabled).
pub fn run_many(hooks: &Hooks, items: &[(HookEvent, HookContext)]) {
    let queue: Vec<(HookEvent, String, HookContext)> = items
        .iter()
        .filter_map(|(event, ctx)| {
            let cmd = event.command(hooks).trim();
            (!cmd.is_empty()).then(|| (*event, cmd.to_owned(), ctx.clone()))
        })
        .collect();
    if queue.is_empty() {
        return;
    }
    std::thread::spawn(move || {
        for (event, cmd, ctx) in queue {
            if let Err(e) = exec_hook(event, &cmd, &ctx) {
                eprintln!("pomolotl: hook {} failed: {e}", event.name());
            }
        }
    });
}

fn exec_hook(event: HookEvent, script: &str, ctx: &HookContext) -> Result<(), String> {
    let mut cmd = shell_command(script);
    cmd.env("POMOLOTL_EVENT", event.name())
        .env("POMOLOTL_PHASE", ctx.phase.slug())
        .env(
            "POMOLOTL_NEXT_PHASE",
            ctx.next_phase.map_or("", Phase::slug),
        )
        .env("POMOLOTL_SESSIONS", ctx.sessions_today.to_string())
        .env("POMOLOTL_DURATION", ctx.duration_secs.to_string())
        .env("POMOLOTL_LABEL", ctx.label.as_deref().unwrap_or(""))
        .env("POMOLOTL_META", ctx.meta.as_deref().unwrap_or(""))
        .stdin(Stdio::null());
    let status = cmd.status().map_err(|e| e.to_string())?;
    if !status.success() {
        return Err(format!("exit status {status}"));
    }
    Ok(())
}

fn shell_command(script: &str) -> Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let mut cmd = Command::new("cmd");
        cmd.args(["/C", script]);
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        cmd
    }
    #[cfg(not(windows))]
    {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", script]);
        cmd
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_every_event_to_its_config_field() {
        let hooks = Hooks {
            on_focus_start: "a".into(),
            on_focus_end: "b".into(),
            on_break_start: "c".into(),
            on_break_end: "d".into(),
            on_pause: "e".into(),
            on_resume: "f".into(),
        };
        assert_eq!(HookEvent::FocusStart.command(&hooks), "a");
        assert_eq!(HookEvent::FocusEnd.command(&hooks), "b");
        assert_eq!(HookEvent::BreakStart.command(&hooks), "c");
        assert_eq!(HookEvent::BreakEnd.command(&hooks), "d");
        assert_eq!(HookEvent::Pause.command(&hooks), "e");
        assert_eq!(HookEvent::Resume.command(&hooks), "f");
    }
}
