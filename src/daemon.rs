//! Headless tray daemon for Linux Wayland sessions.
//!
//! Wayland (`winit`) cannot hide an existing window (`set_visible(false)` is a
//! no-op), so closing to the tray or starting with `--hidden` replaces the
//! process in-place (`exec`) with this windowless loop: no OpenGL, ~3 MB RAM,
//! 0% CPU while paused. Clicking the tray or running `--show`/`--toggle-window`
//! `exec`s back into the GUI with the exact timer state intact.

#![cfg(target_os = "linux")]

use std::net::TcpListener;
use std::os::unix::process::CommandExt;
use std::process::Command as ProcessCommand;
use std::sync::Arc;
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::time::{Duration, Instant};

use crate::command::Command;
use crate::config::Config;
use crate::hooks::{self, HookContext, HookEvent};
use crate::i18n::{self, Language, tr};
use crate::instance::{self, Status, StatusHub};
use crate::state::{self, Session, State};
use crate::theme::Themes;
use crate::timer::{Phase, Timer, TimerEvent, format_remaining};
use crate::tray::{Tray, TrayState};
use crate::{sound, system, webhook};

const STATE_SAVE_INTERVAL: Duration = Duration::from_secs(30);

/// Replace the current process with the headless tray daemon.
/// Preserves PID (keeping any AppImage FUSE mount alive) and `$APPIMAGE`.
pub fn enter_daemon(running: bool) -> Result<(), String> {
    if running {
        exec_self(&["--daemon", "--resume-running"])
    } else {
        exec_self(&["--daemon"])
    }
}

/// Replace the current process with a standalone floating mini-timer window.
/// Used on Wayland when closing the main window while the mini timer is open.
pub fn enter_mini_only(running: bool) -> Result<(), String> {
    if running {
        exec_self(&["--mini-only", "--resume-running"])
    } else {
        exec_self(&["--mini-only"])
    }
}

/// Replace the current process with the full GUI window (never returns).
pub fn reopen_gui(flag: &str, running: bool) -> ! {
    let err = if running {
        exec_self(&[flag, "--resume-running"])
    } else {
        exec_self(&[flag])
    };
    if let Err(e) = err {
        eprintln!("pomolotl: failed to reopen window: {e}");
    }
    std::process::exit(1);
}

fn exec_self(args: &[&str]) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let err = ProcessCommand::new(exe).args(args).exec();
    Err(err.to_string())
}

/// Run the headless tray/timer loop. Returns `Err` only if the system tray
/// couldn't be created (leaving `listener` untouched so the caller can fall
/// back to opening the GUI).
pub fn run(
    mut config: Config,
    listener: &mut Option<TcpListener>,
    initial_command: Option<Command>,
    resume_running: bool,
) -> Result<(), String> {
    let (tx, rx) = channel();
    let noop_wake: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});

    let mut tray = Tray::new_with_wake(Arc::clone(&noop_wake), tx.clone())?;
    let mut themes = Themes::load();
    let mut app_state = State::load();
    let (mut timer, mut session_label, mut session_meta) = match app_state.todays_session() {
        Some(s) => (
            Timer::restore(
                s.phase,
                Duration::from_secs(s.elapsed_secs),
                s.completed_focus,
                &config.timer,
            ),
            s.label.clone(),
            s.meta.clone(),
        ),
        None => (Timer::new(&config.timer), None, None),
    };
    let now = Instant::now();
    if resume_running {
        timer.start(now);
    }

    let sessions_today = app_state.totals(state::today()).today.sessions;
    let status_hub = StatusHub::new(
        Status::from_timer(
            &timer,
            now,
            config.timer.duration(timer.phase()),
            sessions_today,
        )
        .with_context(session_label.as_deref(), session_meta.as_deref()),
    );

    if let Some(cmd) = initial_command {
        let _ = tx.send(cmd);
    }
    if let Some(listener) = listener.take() {
        instance::listen_with_wake(
            listener,
            Arc::clone(&noop_wake),
            tx.clone(),
            status_hub.clone(),
        );
    }
    Config::watch_with_wake(Arc::clone(&noop_wake), tx.clone());

    let mut ticker = sound::Ticker::default();
    let mut last_state_save = now;
    let mut applied_language: Language = config.appearance.language;
    let mut pending: Option<Command> = None;

    loop {
        let now = Instant::now();

        // Drain the waking command (FIFO) plus any others queued behind it.
        while let Some(cmd) = pending.take().or_else(|| rx.try_recv().ok()) {
            match handle_command(
                cmd,
                &mut config,
                &mut themes,
                &mut app_state,
                &mut session_label,
                &mut session_meta,
                &mut timer,
                &mut tray,
                &mut applied_language,
                &noop_wake,
                &tx,
                now,
            ) {
                Control::Continue => {}
                Control::ReopenGui(flag) => {
                    save_state(&mut app_state, &timer, &session_label, &session_meta, now);
                    let running = timer.is_running();
                    drop(ticker);
                    drop(tray);
                    reopen_gui(flag, running);
                }
                Control::OpenMiniOnly => {
                    config.mini.enabled = true;
                    let _ = config.save();
                    save_state(&mut app_state, &timer, &session_label, &session_meta, now);
                    let running = timer.is_running();
                    drop(ticker);
                    drop(tray);
                    reopen_gui("--mini-only", running);
                }
                Control::Quit => {
                    save_state(&mut app_state, &timer, &session_label, &session_meta, now);
                    drop(ticker);
                    drop(tray);
                    std::process::exit(0);
                }
            }
        }

        let now = Instant::now();
        timer.sync_settings(&config.timer);
        if let Some(event) = timer.tick(now, &config.timer) {
            let TimerEvent::Finished { finished, next } = event;
            if finished == Phase::Focus {
                let minutes = config.timer.focus_minutes.max(1);
                app_state.record_focus(state::today(), minutes);
            }
            save_state(&mut app_state, &timer, &session_label, &session_meta, now);
            last_state_save = now;

            let sessions = app_state.totals(state::today()).today.sessions;
            let end_hook = if finished == Phase::Focus {
                HookEvent::FocusEnd
            } else {
                HookEvent::BreakEnd
            };
            let mut hook_events = vec![(
                end_hook,
                HookContext {
                    phase: finished,
                    next_phase: Some(next),
                    sessions_today: sessions,
                    duration_secs: config.timer.duration(finished).as_secs(),
                    label: session_label.clone(),
                    meta: session_meta.clone(),
                },
            )];
            if timer.is_running() {
                let start_hook = if next == Phase::Focus {
                    HookEvent::FocusStart
                } else {
                    HookEvent::BreakStart
                };
                hook_events.push((
                    start_hook,
                    HookContext {
                        phase: next,
                        next_phase: None,
                        sessions_today: sessions,
                        duration_secs: config.timer.duration(next).as_secs(),
                        label: session_label.clone(),
                        meta: session_meta.clone(),
                    },
                ));
            }
            hooks::run_many(&config.hooks, &hook_events);
            webhook::send_many(&config.webhook, &hook_events);

            let s = &config.sound;
            if s.enabled {
                let (kind, file) = s.for_start(next == Phase::Focus);
                sound::play(kind, file, s.volume, next != Phase::Focus);
            }
            if config.behavior.system_notification {
                system::notify_finished(finished, next, timer.is_running(), &config.timer);
            }
            if config.behavior.focus_on_finish {
                let running = timer.is_running();
                drop(ticker);
                drop(tray);
                reopen_gui("--show", running);
            }
        }

        let s = &config.sound;
        let focusing = timer.is_running() && timer.phase() == Phase::Focus;
        ticker.set(s.enabled && s.ticking && focusing, s.ticking_volume);

        if timer.is_running() && now.duration_since(last_state_save) >= STATE_SAVE_INTERVAL {
            save_state(&mut app_state, &timer, &session_label, &session_meta, now);
            last_state_save = now;
        }

        // Refresh tray + live status hub for `--status` / `--watch`.
        let phase = timer.phase();
        let sessions = app_state.totals(state::today()).today.sessions;
        status_hub.update(
            Status::from_timer(&timer, now, config.timer.duration(phase), sessions)
                .with_context(session_label.as_deref(), session_meta.as_deref()),
        );
        tray.update(build_tray_state(&timer, &config, &themes, now));

        // Sleep until the next displayed second (running) or indefinitely (paused = 0% CPU).
        pending = if timer.is_running() {
            let sub = timer.remaining(now).subsec_nanos();
            let wait = if sub == 0 {
                Duration::from_secs(1)
            } else {
                Duration::from_nanos(u64::from(sub))
            };
            match rx.recv_timeout(wait + Duration::from_millis(1)) {
                Ok(cmd) => Some(cmd),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => break,
            }
        } else {
            match rx.recv() {
                Ok(cmd) => Some(cmd),
                Err(_) => break,
            }
        };
    }

    Ok(())
}

enum Control {
    Continue,
    ReopenGui(&'static str),
    OpenMiniOnly,
    Quit,
}

#[allow(clippy::too_many_arguments)]
fn handle_command(
    cmd: Command,
    config: &mut Config,
    themes: &mut Themes,
    app_state: &mut State,
    session_label: &mut Option<String>,
    session_meta: &mut Option<String>,
    timer: &mut Timer,
    tray: &mut Tray,
    applied_language: &mut Language,
    wake: &Arc<dyn Fn() + Send + Sync>,
    tx: &std::sync::mpsc::Sender<Command>,
    now: Instant,
) -> Control {
    match cmd {
        Command::ShowWindow | Command::ToggleWindow => return Control::ReopenGui("--show"),
        Command::OpenSettings => return Control::ReopenGui("--settings"),
        Command::ToggleMini => return Control::OpenMiniOnly,
        Command::Quit => return Control::Quit,
        Command::ToggleTimer => {
            if timer.is_running() {
                pause_timer(timer, config, app_state, session_label, session_meta, now);
            } else {
                start_timer(timer, config, app_state, session_label, session_meta, now);
            }
        }
        Command::Start => start_timer(timer, config, app_state, session_label, session_meta, now),
        Command::Pause => pause_timer(timer, config, app_state, session_label, session_meta, now),
        Command::Skip => {
            timer.skip(&config.timer);
            save_state(app_state, timer, session_label, session_meta, now);
        }
        Command::Reset => {
            timer.reset(&config.timer);
            save_state(app_state, timer, session_label, session_meta, now);
        }
        Command::SwitchTo(p) => {
            timer.switch_to(p, &config.timer);
            save_state(app_state, timer, session_label, session_meta, now);
        }
        Command::SetContext {
            label,
            meta,
            start_focus,
            show_window,
        } => {
            if label.is_some() || meta.is_some() {
                *session_label = label;
                *session_meta = meta;
            }
            if start_focus {
                if timer.phase() != Phase::Focus {
                    timer.switch_to(Phase::Focus, &config.timer);
                }
                if !timer.is_running() {
                    start_timer(timer, config, app_state, session_label, session_meta, now);
                } else {
                    save_state(app_state, timer, session_label, session_meta, now);
                }
            } else {
                save_state(app_state, timer, session_label, session_meta, now);
            }
            if show_window {
                return Control::ReopenGui("--show");
            }
        }
        Command::ClearContext => {
            *session_label = None;
            *session_meta = None;
            save_state(app_state, timer, session_label, session_meta, now);
        }
        Command::ReloadConfig => {
            if let Ok(new_cfg) = Config::read() {
                let autostart_before = config.behavior.start_with_system;
                *config = new_cfg;
                if config.behavior.start_with_system != autostart_before {
                    let _ = system::set_autostart(config.behavior.start_with_system);
                }
                if !config.behavior.tray {
                    return Control::ReopenGui("--show");
                }
                if *applied_language != config.appearance.language {
                    i18n::set(config.appearance.language);
                    *applied_language = config.appearance.language;
                    if let Ok(new_tray) = Tray::new_with_wake(Arc::clone(wake), tx.clone()) {
                        *tray = new_tray;
                    }
                }
            }
        }
        Command::ReloadFiles => *themes = Themes::load(),
        Command::UpdateAvailable(_)
        | Command::UpdateCheckFinished(_)
        | Command::UpdateInstalled(_) => {}
    }
    Control::Continue
}

fn start_timer(
    timer: &mut Timer,
    config: &Config,
    app_state: &mut State,
    session_label: &Option<String>,
    session_meta: &Option<String>,
    now: Instant,
) {
    if timer.is_running() {
        return;
    }
    let was_pristine = timer.is_pristine();
    let phase = timer.phase();
    timer.start(now);
    save_state(app_state, timer, session_label, session_meta, now);
    let event = if !was_pristine {
        HookEvent::Resume
    } else if phase == Phase::Focus {
        HookEvent::FocusStart
    } else {
        HookEvent::BreakStart
    };
    let hctx = HookContext {
        phase,
        next_phase: None,
        sessions_today: app_state.totals(state::today()).today.sessions,
        duration_secs: config.timer.duration(phase).as_secs(),
        label: session_label.clone(),
        meta: session_meta.clone(),
    };
    hooks::run(&config.hooks, event, hctx.clone());
    webhook::send(&config.webhook, event, hctx);
}

fn pause_timer(
    timer: &mut Timer,
    config: &Config,
    app_state: &mut State,
    session_label: &Option<String>,
    session_meta: &Option<String>,
    now: Instant,
) {
    if !timer.is_running() {
        return;
    }
    let phase = timer.phase();
    timer.pause(now);
    save_state(app_state, timer, session_label, session_meta, now);
    let hctx = HookContext {
        phase,
        next_phase: None,
        sessions_today: app_state.totals(state::today()).today.sessions,
        duration_secs: config.timer.duration(phase).as_secs(),
        label: session_label.clone(),
        meta: session_meta.clone(),
    };
    hooks::run(&config.hooks, HookEvent::Pause, hctx.clone());
    webhook::send(&config.webhook, HookEvent::Pause, hctx);
}

fn save_state(
    app_state: &mut State,
    timer: &Timer,
    session_label: &Option<String>,
    session_meta: &Option<String>,
    now: Instant,
) {
    app_state.session = Some(Session {
        day: state::today(),
        phase: timer.phase(),
        elapsed_secs: timer.elapsed(now).as_secs(),
        completed_focus: timer.completed_focus(),
        label: session_label.clone(),
        meta: session_meta.clone(),
    });
    app_state.save();
}

fn build_tray_state(timer: &Timer, config: &Config, themes: &Themes, now: Instant) -> TrayState {
    let phase = timer.phase();
    let label = tr().phase(phase);
    let tooltip = if timer.is_pristine() {
        format!("Pomolotl · {label}")
    } else if timer.is_running() {
        format!(
            "Pomolotl · {} {label}",
            format_remaining(timer.remaining(now))
        )
    } else {
        format!(
            "Pomolotl · {} {label} {}",
            format_remaining(timer.remaining(now)),
            tr().paused
        )
    };
    TrayState {
        tooltip,
        progress: timer.progress(now),
        running: timer.is_running(),
        window_visible: false,
        accent: config.theme(themes).accent(phase),
    }
}
