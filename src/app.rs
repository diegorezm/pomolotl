//! Glue between config, timer and views. Owns all mutable state.

use std::net::TcpListener;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use std::sync::{Arc, Mutex};

use egui::{Modifiers, Pos2, Vec2, ViewportBuilder, ViewportCommand, ViewportId, pos2, vec2};

use crate::character::{CharacterImage, Characters};
use crate::command::Command;
use crate::config::{Config, Keys, Layout, LoadError, Mini};
use crate::hooks::{self, HookContext, HookEvent};
use crate::i18n::{self, Language, fill, tr};
use crate::instance::{self, Status, StatusHub};
use crate::state::{self, Session, State};
use crate::theme::{Theme, Themes};
use crate::timer::{Phase, Timer, TimerEvent, format_remaining};
use crate::tray::{Tray, TrayState};
use crate::ui::{cozy_view, mini_view, settings_view, timer_view};
use crate::updates::{self, UpdateResult};
use crate::{sound, system, webhook};

/// How often a running session is written to `state.toml` (crash safety).
const STATE_SAVE_INTERVAL: Duration = Duration::from_secs(30);
const TRIM_MEMORY_DELAY: Duration = Duration::from_secs(2);
/// Save the floating timer's position/size once it has been still this long.
const MINI_SAVE_DELAY: Duration = Duration::from_secs(1);

fn settings_viewport() -> ViewportId {
    ViewportId::from_hash_of("pomolotl_settings")
}

fn mini_viewport() -> ViewportId {
    ViewportId::from_hash_of("pomolotl_mini")
}

/// Shared state for the deferred settings viewport so scrolling, hovering and
/// typing inside Settings renders on its own Wayland frame callback without
/// waiting on (or repainting) the main window.
struct SettingsBridge {
    config: Config,
    themes: Themes,
    characters: Characters,
    totals: state::Totals,
    state: settings_view::State,
    theme: Theme,
    back_key: egui::Key,
    actions: Vec<settings_view::Action>,
    close_requested: bool,
    dirty: bool,
}

pub struct PomolotlApp {
    config: Config,
    /// Last state written to disk, to avoid pointless writes.
    saved: Config,
    themes: Themes,
    characters: Characters,
    character_image: CharacterImage,
    timer: Timer,
    /// The settings window is open.
    settings_open: bool,
    settings: settings_view::State,
    settings_bridge: Option<Arc<Mutex<SettingsBridge>>>,
    /// Standalone floating mini-timer root window (`--mini-only` on Wayland).
    mini_only: bool,
    /// Floating timer: its character image, where it was created (kept for
    /// as long as it's open, so egui doesn't fight the user's moves) and when
    /// it was last moved/resized (saved after `MINI_SAVE_DELAY`).
    mini_image: CharacterImage,
    mini_spawn: Option<(Pos2, Vec2)>,
    mini_moved_at: Option<Instant>,
    icon: Arc<egui::IconData>,
    /// Passes left before re-coloring the windows' title bars (new windows
    /// only exist on the pass after they're first shown).
    style_windows_in: u8,
    ring: timer_view::RingAnim,
    /// Cache of what was pushed to egui / the window, so we only resend on change.
    applied_theme: Option<(Theme, f32)>,
    applied_on_top: Option<bool>,
    title: String,
    /// Commands from the tray and from later launches (see `command.rs`).
    commands: (Sender<Command>, Receiver<Command>),
    /// Live status snapshot + `--watch` subscribers for CLI / bars.
    status_hub: StatusHub,
    tray: Option<Tray>,
    window_visible: bool,
    /// Session progress + statistics (`state.toml`).
    app_state: State,
    /// Active session label and opaque metadata (set via `pomolotl://` or CLI).
    session_label: Option<String>,
    session_meta: Option<String>,
    last_state_save: Instant,
    applied_language: Option<Language>,
    update_checker_started: bool,
    /// When to give memory back to the OS: shortly after startup and after hiding
    /// (see `system::trim_memory`).
    trim_memory_at: Option<Instant>,
    /// Clock tick during focus (`sound.ticking`).
    ticker: sound::Ticker,
}

impl PomolotlApp {
    /// `listener` is the single-instance socket, if we own it.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        config: Config,
        listener: Option<TcpListener>,
        start_hidden: bool,
        mini_only: bool,
        resume_running: bool,
        config_error: Option<String>,
        initial_command: Option<Command>,
        icon: Arc<egui::IconData>,
    ) -> Self {
        install_fonts(&cc.egui_ctx);
        egui_extras::install_image_loaders(&cc.egui_ctx);
        let commands = channel();
        if let Some(cmd) = initial_command {
            let _ = commands.0.send(cmd);
        }
        // Pick up where the last run left off (same day only).
        let app_state = State::load();
        let (mut timer, session_label, session_meta) = match app_state.todays_session() {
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
        if let Some(listener) = listener {
            instance::listen(
                listener,
                cc.egui_ctx.clone(),
                commands.0.clone(),
                status_hub.clone(),
            );
        }
        Config::watch(cc.egui_ctx.clone(), commands.0.clone());
        Self {
            app_state,
            session_label,
            session_meta,
            last_state_save: now,
            applied_language: None,
            update_checker_started: false,
            trim_memory_at: Some(now + TRIM_MEMORY_DELAY),
            ticker: sound::Ticker::default(),
            commands,
            status_hub,
            tray: None,
            window_visible: !start_hidden,
            themes: Themes::load(),
            characters: Characters::load(),
            character_image: CharacterImage::default(),
            timer,
            settings: settings_view::State {
                config_error,
                ..Default::default()
            },
            saved: config.clone(),
            config,
            settings_open: false,
            settings_bridge: None,
            mini_only,
            mini_image: CharacterImage::default(),
            mini_spawn: None,
            mini_moved_at: None,
            icon,
            style_windows_in: 0,
            ring: timer_view::RingAnim::default(),
            applied_theme: None,
            applied_on_top: None,
            title: String::new(),
        }
    }

    fn save(&mut self) {
        // Never overwrite a file the user is still fixing by hand.
        if self.settings.config_error.is_some() {
            return;
        }
        if self.config != self.saved {
            if let Err(e) = self.config.save() {
                eprintln!("pomolotl: could not save config: {e}");
            }
            self.saved = self.config.clone();
        }
    }

    /// Persist the current session so a restart/reboot doesn't lose it.
    fn save_state(&mut self, now: Instant) {
        self.app_state.session = Some(Session {
            day: state::today(),
            phase: self.timer.phase(),
            elapsed_secs: self.timer.elapsed(now).as_secs(),
            completed_focus: self.timer.completed_focus(),
            label: self.session_label.clone(),
            meta: self.session_meta.clone(),
        });
        self.app_state.save();
        self.last_state_save = now;
    }

    /// Run a timer mutation and animate the ring from where it was.
    fn with_ring_anim(
        &mut self,
        ctx: &egui::Context,
        now: Instant,
        f: impl FnOnce(&mut Timer, &Config),
    ) {
        let before = self.timer.progress(now);
        f(&mut self.timer, &self.config);
        let time = ctx.input(|i| i.time);
        self.ring.restart(before, time);
    }

    fn sessions_today(&self) -> u32 {
        self.app_state.totals(state::today()).today.sessions
    }

    fn hook_context(&self, phase: Phase, next_phase: Option<Phase>) -> HookContext {
        HookContext {
            phase,
            next_phase,
            sessions_today: self.sessions_today(),
            duration_secs: self.config.timer.duration(phase).as_secs(),
            label: self.session_label.clone(),
            meta: self.session_meta.clone(),
        }
    }

    fn start_timer(&mut self, now: Instant) {
        if self.timer.is_running() {
            return;
        }
        let was_pristine = self.timer.is_pristine();
        let phase = self.timer.phase();
        self.timer.start(now);
        self.save_state(now);
        let event = if !was_pristine {
            HookEvent::Resume
        } else if phase == Phase::Focus {
            HookEvent::FocusStart
        } else {
            HookEvent::BreakStart
        };
        let hctx = self.hook_context(phase, None);
        hooks::run(&self.config.hooks, event, hctx.clone());
        webhook::send(&self.config.webhook, event, hctx);
    }

    fn pause_timer(&mut self, now: Instant) {
        if !self.timer.is_running() {
            return;
        }
        let phase = self.timer.phase();
        self.timer.pause(now);
        self.save_state(now);
        let hctx = self.hook_context(phase, None);
        hooks::run(&self.config.hooks, HookEvent::Pause, hctx.clone());
        webhook::send(&self.config.webhook, HookEvent::Pause, hctx);
    }

    fn apply_timer_action(
        &mut self,
        ctx: &egui::Context,
        action: timer_view::Action,
        now: Instant,
    ) {
        use timer_view::Action;
        match action {
            Action::Toggle => {
                if self.timer.is_running() {
                    self.pause_timer(now);
                } else {
                    self.start_timer(now);
                }
                return;
            }
            Action::Reset => self.with_ring_anim(ctx, now, |t, c| t.reset(&c.timer)),
            Action::Skip => self.with_ring_anim(ctx, now, |t, c| t.skip(&c.timer)),
            Action::SwitchTo(p) => self.with_ring_anim(ctx, now, |t, c| t.switch_to(p, &c.timer)),
            Action::ClearContext => {
                self.session_label = None;
                self.session_meta = None;
            }
            Action::OpenSettings => return self.open_settings(ctx),
            Action::ToggleMini => return self.toggle_mini(),
        }
        self.save_state(now);
    }

    fn on_timer_event(&mut self, ctx: &egui::Context, event: TimerEvent, now: Instant) {
        let TimerEvent::Finished { finished, next } = event;
        if finished == Phase::Focus {
            let minutes = self.config.timer.focus_minutes.max(1);
            self.app_state.record_focus(state::today(), minutes);
        }
        self.save_state(now);
        let end_hook = if finished == Phase::Focus {
            HookEvent::FocusEnd
        } else {
            HookEvent::BreakEnd
        };
        let mut hook_events = vec![(end_hook, self.hook_context(finished, Some(next)))];
        if self.timer.is_running() {
            let start_hook = if next == Phase::Focus {
                HookEvent::FocusStart
            } else {
                HookEvent::BreakStart
            };
            hook_events.push((start_hook, self.hook_context(next, None)));
        }
        hooks::run_many(&self.config.hooks, &hook_events);
        webhook::send_many(&self.config.webhook, &hook_events);
        let s = &self.config.sound;
        if s.enabled {
            // Rising melody into a break, falling back into focus.
            let (kind, file) = s.for_start(next == Phase::Focus);
            sound::play(kind, file, s.volume, next != Phase::Focus);
        }
        if self.config.behavior.system_notification {
            let started = self.timer.is_running();
            system::notify_finished(finished, next, started, &self.config.timer);
        }
        let time = ctx.input(|i| i.time);
        self.ring.restart(0.0, time);
        if self.config.behavior.notify_on_finish {
            ctx.send_viewport_cmd(ViewportCommand::RequestUserAttention(
                egui::UserAttentionType::Informational,
            ));
        }
        if self.config.behavior.focus_on_finish {
            self.set_window_visible(ctx, true);
        }
    }

    /// Read the themes and characters folders again.
    fn reload_files(&mut self) {
        self.themes = Themes::load();
        self.characters = Characters::load();
        self.character_image.invalidate();
        self.mini_image.invalidate();
        self.settings.thumbnails.clear();
        if let Some(bridge) = &self.settings_bridge
            && let Ok(mut b) = bridge.lock()
        {
            b.themes = self.themes.clone();
            b.characters = self.characters.clone();
            b.state.thumbnails.clear();
        }
    }

    fn handle_shortcuts(&mut self, ctx: &egui::Context, now: Instant) {
        let k = &self.config.keys;
        let d = Keys::default();
        let pressed = |name: &str, default: &str| {
            ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Keys::key(name, default)))
        };
        use timer_view::Action;
        let bindings = [
            (&k.toggle, &d.toggle, Action::Toggle),
            (&k.reset, &d.reset, Action::Reset),
            (&k.skip, &d.skip, Action::Skip),
            (&k.settings, &d.settings, Action::OpenSettings),
            (&k.mini, &d.mini, Action::ToggleMini),
            (&k.focus, &d.focus, Action::SwitchTo(Phase::Focus)),
            (
                &k.short_break,
                &d.short_break,
                Action::SwitchTo(Phase::ShortBreak),
            ),
            (
                &k.long_break,
                &d.long_break,
                Action::SwitchTo(Phase::LongBreak),
            ),
        ];
        let action = bindings
            .into_iter()
            .find(|(name, default, _)| pressed(name, default))
            .map(|(_, _, action)| action);
        if let Some(a) = action {
            self.apply_timer_action(ctx, a, now);
        }
    }

    fn apply_settings_action(&mut self, ctx: &egui::Context, action: settings_view::Action) {
        use settings_view::Action;
        match action {
            Action::MiniToCorner => {
                self.config.mini.x = None;
                self.config.mini.y = None;
                if let Some((_, size)) = self.mini_spawn {
                    let corner = mini_corner(ctx, size);
                    self.mini_spawn = Some((corner, size));
                    ctx.send_viewport_cmd_to(
                        mini_viewport(),
                        ViewportCommand::OuterPosition(corner),
                    );
                }
                self.save();
            }
            Action::OpenConfigFile | Action::OpenConfigFolder => {
                let path = Config::path().and_then(|p| match action {
                    Action::OpenConfigFile => Some(p),
                    _ => p.parent().map(|d| d.to_path_buf()),
                });
                if let Some(path) = path
                    && let Err(e) = system::open_path(&path)
                {
                    self.settings.notice = Some(fill(tr().open_failed, &[("e", &e.to_string())]));
                }
            }
            Action::OpenUpdatePage => {
                if let Err(e) = system::open_path(std::path::Path::new(updates::RELEASES_URL)) {
                    self.settings.notice = Some(fill(tr().open_failed, &[("e", &e.to_string())]));
                }
            }
            Action::InstallUpdate => {
                if self.settings.update_status != settings_view::UpdateStatus::Downloading
                    && let Some(info) = self.settings.update.clone()
                {
                    self.settings.update_status = settings_view::UpdateStatus::Downloading;
                    updates::spawn_install(ctx.clone(), self.commands.0.clone(), info);
                }
            }
            Action::CheckUpdatesNow => {
                if !matches!(
                    self.settings.update_status,
                    settings_view::UpdateStatus::Checking
                        | settings_view::UpdateStatus::Downloading
                ) {
                    self.settings.update_status = settings_view::UpdateStatus::Checking;
                    updates::check_now(ctx.clone(), self.commands.0.clone());
                }
            }
            Action::PlaySound { focus } => {
                let s = &self.config.sound;
                let (kind, file) = s.for_start(focus);
                sound::play(kind, file, s.volume, !focus);
            }
            Action::OverwriteConfig => {
                self.settings.config_error = None;
                self.saved = Config::default();
                self.save();
            }
            Action::ResetDefaults => self.config = Config::default(),
            Action::ReloadThemes => {
                self.reload_files();
                self.settings.notice = Some(fill(
                    tr().reloaded,
                    &[
                        ("themes", &self.themes.iter().count().to_string()),
                        ("characters", &self.characters.iter().count().to_string()),
                    ],
                ));
            }
            Action::ExportCustom => {
                let name = self.settings.export_name.trim().to_owned();
                self.settings.notice =
                    Some(match Themes::export(&name, &self.config.custom_theme) {
                        Ok(path) => {
                            self.themes = Themes::load();
                            self.config.appearance.theme = name;
                            fill(tr().theme_saved, &[("path", &path.display().to_string())])
                        }
                        Err(e) => fill(tr().save_failed, &[("e", &e.to_string())]),
                    });
            }
        }
    }

    fn open_settings(&mut self, ctx: &egui::Context) {
        #[cfg(target_os = "linux")]
        if self.mini_only {
            self.reopen_main_from_mini("--settings", Instant::now());
        }
        if self.settings_open {
            ctx.send_viewport_cmd_to(settings_viewport(), ViewportCommand::Focus);
        } else {
            let theme = self.config.theme(&self.themes);
            let back_key = Keys::key(&self.config.keys.back, &Keys::default().back);
            let bridge = SettingsBridge {
                config: self.config.clone(),
                themes: self.themes.clone(),
                characters: self.characters.clone(),
                totals: self.app_state.totals(state::today()),
                state: std::mem::take(&mut self.settings),
                theme,
                back_key,
                actions: Vec::new(),
                close_requested: false,
                dirty: false,
            };
            self.settings_bridge = Some(Arc::new(Mutex::new(bridge)));
            self.settings_open = true;
            self.style_windows_in = 2;
        }
        ctx.request_repaint();
    }

    fn close_settings(&mut self, ctx: &egui::Context) {
        if let Some(bridge) = self.settings_bridge.take()
            && let Ok(mut b) = bridge.lock()
        {
            self.settings = std::mem::take(&mut b.state);
        }
        self.settings.notice = None;
        self.settings_open = false;
        ctx.send_viewport_cmd_to(settings_viewport(), ViewportCommand::Close);
        self.apply_autostart();
        self.save();
    }

    /// Pull edits/actions from the deferred settings viewport and push any
    /// app-side changes (reload, update check, totals) back to it.
    fn sync_settings_bridge(&mut self, ctx: &egui::Context) {
        let Some(bridge) = self.settings_bridge.clone() else {
            return;
        };
        let (config_changed, actions, close_requested) = {
            let Ok(mut b) = bridge.lock() else {
                return;
            };
            let config_changed = if b.dirty {
                b.dirty = false;
                Some(b.config.clone())
            } else {
                None
            };
            let actions = std::mem::take(&mut b.actions);
            let close = b.close_requested;
            b.close_requested = false;
            self.settings.export_name = b.state.export_name.clone();
            (config_changed, actions, close)
        };
        if let Some(cfg) = config_changed {
            self.config = cfg;
        }
        for action in actions {
            self.apply_settings_action(ctx, action);
        }
        if close_requested {
            self.close_settings(ctx);
            return;
        }
        if let Ok(mut b) = bridge.lock() {
            let theme = self.config.theme(&self.themes);
            let back_key = Keys::key(&self.config.keys.back, &Keys::default().back);
            let totals = self.app_state.totals(state::today());
            let mut changed = false;
            if b.config != self.config {
                b.config = self.config.clone();
                changed = true;
            }
            if b.theme != theme {
                b.theme = theme;
                changed = true;
            }
            if b.back_key != back_key {
                b.back_key = back_key;
                changed = true;
            }
            if b.totals != totals {
                b.totals = totals;
                changed = true;
            }
            if b.state.notice != self.settings.notice {
                b.state.notice = self.settings.notice.clone();
                changed = true;
            }
            if b.state.system_error != self.settings.system_error {
                b.state.system_error = self.settings.system_error.clone();
                changed = true;
            }
            if b.state.config_error != self.settings.config_error {
                b.state.config_error = self.settings.config_error.clone();
                changed = true;
            }
            if b.state.update != self.settings.update {
                b.state.update = self.settings.update.clone();
                changed = true;
            }
            if b.state.update_status != self.settings.update_status {
                b.state.update_status = self.settings.update_status.clone();
                changed = true;
            }
            if changed {
                b.themes = self.themes.clone();
                b.characters = self.characters.clone();
                ctx.request_repaint_of(settings_viewport());
            }
        }
    }

    #[cfg(target_os = "linux")]
    fn reopen_main_from_mini(&mut self, flag: &str, now: Instant) -> ! {
        self.apply_autostart();
        self.save();
        self.save_state(now);
        let running = self.timer.is_running();
        self.tray = None;
        crate::daemon::reopen_gui(flag, running)
    }

    fn close_mini_only(&mut self, ctx: &egui::Context, now: Instant) {
        self.remember_window_size(ctx);
        self.config.mini.enabled = false;
        self.save();
        if self.tray.is_some() && self.config.behavior.close_to_tray {
            self.hide_to_tray(ctx, now);
        } else {
            self.quit();
        }
    }

    fn toggle_mini(&mut self) {
        self.config.mini.enabled = !self.config.mini.enabled;
        self.save();
    }

    /// Touch the OS autostart entry only when the setting actually changed.
    fn apply_autostart(&mut self) {
        let wanted = self.config.behavior.start_with_system;
        if wanted == self.saved.behavior.start_with_system {
            return;
        }
        if let Err(e) = system::set_autostart(wanted) {
            self.config.behavior.start_with_system = !wanted;
            self.settings.system_error = Some(fill(tr().autostart_failed, &[("e", &e)]));
        }
    }

    fn hide_to_tray(&mut self, ctx: &egui::Context, now: Instant) {
        self.apply_autostart();
        self.save();
        self.save_state(now);
        #[cfg(target_os = "linux")]
        if system::is_wayland() {
            let running = self.timer.is_running();
            self.tray = None;
            let res = if !self.mini_only && self.config.mini.enabled {
                crate::daemon::enter_mini_only(running)
            } else {
                crate::daemon::enter_daemon(running)
            };
            if let Err(e) = res {
                eprintln!("pomolotl: failed to switch window mode: {e}");
                self.quit();
            }
            return;
        }
        self.set_window_visible(ctx, false);
    }

    fn set_window_visible(&mut self, ctx: &egui::Context, visible: bool) {
        self.window_visible = visible;
        self.trim_memory_at = (!visible).then(|| Instant::now() + TRIM_MEMORY_DELAY);
        ctx.send_viewport_cmd(ViewportCommand::Visible(visible));
        if visible {
            ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(ViewportCommand::Focus);
        }
    }

    fn handle_commands(&mut self, ctx: &egui::Context, now: Instant) {
        while let Ok(cmd) = self.commands.1.try_recv() {
            match cmd {
                Command::ShowWindow => {
                    #[cfg(target_os = "linux")]
                    if self.mini_only {
                        self.reopen_main_from_mini("--show", now);
                    }
                    self.set_window_visible(ctx, true);
                }
                Command::ToggleWindow => {
                    #[cfg(target_os = "linux")]
                    if self.mini_only {
                        self.reopen_main_from_mini("--show", now);
                    }
                    if self.window_visible && self.tray.is_some() {
                        self.remember_window_size(ctx);
                        self.hide_to_tray(ctx, now);
                    } else {
                        self.set_window_visible(ctx, true);
                    }
                }
                Command::ToggleTimer => {
                    self.apply_timer_action(ctx, timer_view::Action::Toggle, now)
                }
                Command::Start => self.start_timer(now),
                Command::Pause => self.pause_timer(now),
                Command::Skip => self.apply_timer_action(ctx, timer_view::Action::Skip, now),
                Command::Reset => self.apply_timer_action(ctx, timer_view::Action::Reset, now),
                Command::SwitchTo(p) => {
                    self.apply_timer_action(ctx, timer_view::Action::SwitchTo(p), now)
                }
                Command::SetContext {
                    label,
                    meta,
                    start_focus,
                    show_window,
                } => {
                    if label.is_some() || meta.is_some() {
                        self.session_label = label;
                        self.session_meta = meta;
                    }
                    if start_focus {
                        if self.timer.phase() != Phase::Focus {
                            self.with_ring_anim(ctx, now, |t, c| {
                                t.switch_to(Phase::Focus, &c.timer);
                            });
                        }
                        if !self.timer.is_running() {
                            self.start_timer(now);
                        } else {
                            self.save_state(now);
                        }
                    } else {
                        self.save_state(now);
                    }
                    if show_window {
                        if self.mini_only {
                            ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
                            ctx.send_viewport_cmd(ViewportCommand::Focus);
                        } else {
                            self.set_window_visible(ctx, true);
                        }
                    }
                }
                Command::ClearContext => {
                    self.session_label = None;
                    self.session_meta = None;
                    self.save_state(now);
                }
                Command::ToggleMini => {
                    if self.mini_only {
                        self.close_mini_only(ctx, now);
                    } else {
                        self.toggle_mini();
                    }
                }
                Command::OpenSettings => self.open_settings(ctx),
                Command::Quit => self.quit(),
                Command::ReloadConfig => self.reload_config(),
                Command::ReloadFiles => self.reload_files(),
                Command::UpdateAvailable(info) => {
                    if self.config.behavior.check_updates {
                        self.settings.update = Some(info);
                    }
                }
                Command::UpdateCheckFinished(result) => match result {
                    Ok(Some(info)) => {
                        self.settings.update = Some(info);
                        self.settings.update_status = settings_view::UpdateStatus::Idle;
                    }
                    Ok(None) => {
                        self.settings.update = None;
                        self.settings.update_status = settings_view::UpdateStatus::UpToDate;
                    }
                    Err(e) => {
                        self.settings.update_status = settings_view::UpdateStatus::Failed(e);
                    }
                },
                Command::UpdateInstalled(result) => match result {
                    UpdateResult::ReadyToRestart(path) => {
                        self.apply_autostart();
                        self.save();
                        self.save_state(now);
                        self.tray = None;
                        if let Err(e) = updates::finish_restart(&path) {
                            self.settings.update_status = settings_view::UpdateStatus::Failed(e);
                        }
                    }
                    UpdateResult::Failed(e) => {
                        self.settings.update_status = settings_view::UpdateStatus::Failed(e);
                    }
                },
            }
        }
    }

    /// Apply hand edits to `config.toml`.
    fn reload_config(&mut self) {
        match Config::read() {
            Ok(config) => {
                self.settings.config_error = None;
                if config != self.saved {
                    let autostart_before = self.saved.behavior.start_with_system;
                    self.config = config.clone();
                    self.saved = config;
                    if self.config.behavior.start_with_system != autostart_before
                        && let Err(e) =
                            system::set_autostart(self.config.behavior.start_with_system)
                    {
                        self.settings.system_error =
                            Some(fill(tr().autostart_failed, &[("e", &e)]));
                    }
                }
            }
            // Deleted: write what we have back, so there's always a file to edit.
            Err(LoadError::Missing) => {
                self.saved = Config::default();
                self.save();
            }
            Err(LoadError::Invalid(e)) => self.settings.config_error = Some(e),
        }
    }

    /// Store the current window size in the config (if enabled).
    fn remember_window_size(&mut self, ctx: &egui::Context) {
        if !self.config.window.remember_size || !self.window_visible {
            return;
        }
        // Viewport rects are in ui points (affected by zoom); the config stores
        // OS logical points, which is what `with_inner_size` expects.
        let zoom = ctx.zoom_factor();
        if let Some(rect) = ctx.input(|i| i.viewport().inner_rect) {
            let w = (rect.width() * zoom).round();
            let h = (rect.height() * zoom).round();
            if self.mini_only {
                self.config.mini.width = w;
                self.config.mini.height = h;
            } else {
                self.config.window.width = w;
                self.config.window.height = h;
            }
        }
    }

    fn quit(&mut self) -> ! {
        self.apply_autostart();
        self.save();
        self.save_state(Instant::now());
        // Drop the tray first so Windows doesn't leave a ghost icon behind.
        self.tray = None;
        std::process::exit(0);
    }

    /// Create / remove the tray icon to match the config, and refresh it.
    fn sync_tray(&mut self, ctx: &egui::Context, now: Instant) {
        if !self.config.behavior.tray {
            self.tray = None;
            return;
        }
        if self.tray.is_none() {
            match Tray::new(ctx, self.commands.0.clone()) {
                Ok(tray) => {
                    self.tray = Some(tray);
                    self.settings.system_error = None;
                }
                Err(e) => {
                    eprintln!("pomolotl: tray unavailable: {e}");
                    self.settings.system_error = Some(fill(tr().tray_unavailable, &[("e", &e)]));
                    self.config.behavior.tray = false;
                    // Never stay hidden without a way back.
                    if !self.window_visible {
                        self.set_window_visible(ctx, true);
                    }
                    return;
                }
            }
        }

        let phase = self.timer.phase();
        let label = tr().phase(phase);
        let tooltip = if self.timer.is_pristine() {
            format!("Pomolotl · {label}")
        } else if self.timer.is_running() {
            format!(
                "Pomolotl · {} {label}",
                format_remaining(self.timer.remaining(now))
            )
        } else {
            format!(
                "Pomolotl · {} {label} {}",
                format_remaining(self.timer.remaining(now)),
                tr().paused
            )
        };
        let state = TrayState {
            tooltip,
            progress: self.timer.progress(now),
            running: self.timer.is_running(),
            window_visible: self.window_visible && !self.mini_only,
            accent: self.config.theme(&self.themes).accent(phase),
        };
        if let Some(tray) = &mut self.tray {
            tray.update(state);
        }
    }

    /// Push theme / window settings to egui only when they change.
    fn sync_environment(&mut self, ctx: &egui::Context) {
        let language = self.config.appearance.language;
        if self.applied_language != Some(language) {
            i18n::set(language);
            // Rebuild the tray so its menu picks up the new labels.
            if self.applied_language.is_some() {
                self.tray = None;
            }
            self.applied_language = Some(language);
        }

        let theme = self.config.theme(&self.themes);
        let scale = self.config.appearance.ui_scale.clamp(0.5, 3.0);
        if self.applied_theme != Some((theme, scale)) {
            theme.apply(ctx);
            ctx.set_zoom_factor(scale);
            // The OS draws the title bar in its own colors; match ours instead,
            // or a light theme gets a dark bar (and vice versa).
            ctx.send_viewport_cmd(ViewportCommand::SetTheme(if theme.is_dark() {
                egui::SystemTheme::Dark
            } else {
                egui::SystemTheme::Light
            }));
            self.style_windows_in = 1;
            self.applied_theme = Some((theme, scale));
        }

        let on_top = self.mini_only || self.config.behavior.always_on_top;
        if self.applied_on_top != Some(on_top) {
            let level = if on_top {
                egui::WindowLevel::AlwaysOnTop
            } else {
                egui::WindowLevel::Normal
            };
            ctx.send_viewport_cmd(ViewportCommand::WindowLevel(level));
            self.applied_on_top = Some(on_top);
        }
    }

    fn sync_status(&self, now: Instant) {
        let total = self.config.timer.duration(self.timer.phase());
        let status = Status::from_timer(&self.timer, now, total, self.sessions_today())
            .with_context(self.session_label.as_deref(), self.session_meta.as_deref());
        self.status_hub.update(status);
    }

    fn update_title(&mut self, ctx: &egui::Context, now: Instant) {
        if self.mini_only {
            return;
        }
        let title = if self.config.behavior.time_in_title && !self.timer.is_pristine() {
            format!(
                "{} · {}",
                format_remaining(self.timer.remaining(now)),
                tr().phase(self.timer.phase())
            )
        } else {
            "Pomolotl".to_owned()
        };
        if title != self.title {
            ctx.send_viewport_cmd(ViewportCommand::Title(title.clone()));
            self.title = title;
        }
    }

    /// The app is idle (zero CPU) unless the timer runs or an animation plays.
    /// Startup leaves ~100 MB of GPU driver init pages that are never touched
    /// again; trim them once the first frames are out (and again after hiding).
    fn trim_memory_when_due(&mut self, ctx: &egui::Context, now: Instant) {
        let Some(at) = self.trim_memory_at else {
            return;
        };
        if now >= at {
            self.trim_memory_at = None;
            system::trim_memory();
        } else {
            ctx.request_repaint_after(at - now);
        }
    }

    fn schedule_repaint(&self, ctx: &egui::Context, now: Instant) {
        if !self.timer.is_running() {
            return;
        }
        let visible =
            self.window_visible && !ctx.input(|i| i.viewport().minimized.unwrap_or(false));
        if visible && self.config.appearance.smooth_animation {
            ctx.request_repaint_after(Duration::from_millis(33));
        } else {
            // Wake exactly when the displayed second changes.
            let sub = self.timer.remaining(now).subsec_nanos();
            let wait = if sub == 0 {
                Duration::from_secs(1)
            } else {
                Duration::from_nanos(u64::from(sub))
            };
            ctx.request_repaint_after(wait + Duration::from_millis(1));
        }
    }
}

impl PomolotlApp {
    /// Small clickable notes at the bottom-left of the main screen.
    fn badges(&mut self, ctx: &egui::Context, theme: &Theme) {
        let t = tr();
        let mut notes = Vec::new();
        if self.settings.config_error.is_some() {
            notes.push((t.config_error_badge.to_owned(), theme.focus, false));
        }
        if let Some(info) = &self.settings.update {
            let downloading =
                self.settings.update_status == settings_view::UpdateStatus::Downloading;
            let template = if downloading {
                t.updating_badge
            } else if info.can_install() {
                t.update_badge_install
            } else {
                t.update_badge
            };
            notes.push((
                fill(template, &[("version", &info.version)]),
                theme.short_break,
                true,
            ));
        }
        if notes.is_empty() {
            return;
        }
        let clicked = egui::Area::new(egui::Id::unique("badges"))
            .anchor(egui::Align2::LEFT_BOTTOM, egui::vec2(8.0, -6.0))
            .show(ctx, |ui| {
                let mut clicked = None;
                for (text, color, is_update) in notes {
                    let label = egui::Label::new(egui::RichText::new(text).size(11.0).color(color))
                        .sense(egui::Sense::click());
                    if ui
                        .add(label)
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .clicked()
                    {
                        clicked = Some(is_update);
                    }
                }
                clicked
            })
            .inner;
        match clicked {
            Some(true) => {
                let can_install = self
                    .settings
                    .update
                    .as_ref()
                    .is_some_and(updates::UpdateInfo::can_install);
                let action = if can_install {
                    settings_view::Action::InstallUpdate
                } else {
                    settings_view::Action::OpenUpdatePage
                };
                self.apply_settings_action(ctx, action);
            }
            Some(false) => {
                self.settings.section = settings_view::Section::ConfigFile;
                self.open_settings(ctx);
            }
            None => {}
        }
    }

    /// The settings window (deferred viewport: renders on its own Wayland
    /// frame callback without waiting on or repainting the main window).
    fn settings_window(&mut self, ctx: &egui::Context) {
        let Some(bridge) = self.settings_bridge.clone() else {
            return;
        };
        let builder = ViewportBuilder::default()
            .with_title(format!("Pomolotl · {}", tr().settings))
            .with_app_id("pomolotl-settings")
            .with_icon(self.icon.clone())
            .with_inner_size([900.0, 680.0])
            .with_min_inner_size([680.0, 460.0]);
        ctx.show_viewport_deferred(settings_viewport(), builder, move |ui, _| {
            let Ok(mut b) = bridge.lock() else {
                return;
            };
            let mut close = ui.input(|i| i.viewport().close_requested());
            // Esc clears the search first, then closes the window.
            if ui.input_mut(|i| i.consume_key(Modifiers::NONE, b.back_key)) {
                if b.state.query.is_empty() {
                    close = true;
                } else {
                    b.state.query.clear();
                }
            }
            let before = b.config.clone();
            let SettingsBridge {
                config,
                themes,
                characters,
                totals,
                state,
                theme,
                ..
            } = &mut *b;
            let action = settings_view::show(ui, config, themes, characters, totals, state, theme);
            let config_changed = b.config != before;
            if config_changed {
                b.dirty = true;
            }
            if let Some(a) = action {
                b.actions.push(a);
            }
            if close {
                b.close_requested = true;
            }
            if config_changed || action.is_some() || close {
                ui.ctx().request_repaint_of(ViewportId::ROOT);
            }
        });
    }

    /// The floating timer: borderless, always on top, moved/resized by the user.
    fn mini_window(&mut self, ctx: &egui::Context, theme: &Theme, now: Instant) {
        if !self.config.mini.enabled {
            self.mini_spawn = None;
            return;
        }
        let m = &self.config.mini;
        let (spawn_pos, spawn_size) = match self.mini_spawn {
            Some(spawn) => spawn,
            None => {
                let size = vec2(m.width, m.height).max(Mini::MIN_SIZE.into());
                let pos = match (m.x, m.y) {
                    (Some(x), Some(y)) => pos2(x, y),
                    _ => mini_corner(ctx, size),
                };
                self.style_windows_in = 2;
                self.mini_spawn = Some((pos, size));
                (pos, size)
            }
        };
        let builder = ViewportBuilder::default()
            .with_title("Pomolotl · Mini")
            .with_app_id("pomolotl-mini")
            .with_icon(self.icon.clone())
            .with_decorations(false)
            .with_resizable(true)
            .with_taskbar(false)
            .with_window_level(egui::WindowLevel::AlwaysOnTop)
            .with_position(spawn_pos)
            .with_inner_size(spawn_size)
            .with_min_inner_size(Mini::MIN_SIZE);

        let mut closed = false;
        let mut geometry = None;
        let action = ctx.show_viewport_immediate(mini_viewport(), builder, |ui, _| {
            let zoom = ui.ctx().zoom_factor();
            closed = ui.input(|i| i.viewport().close_requested());
            // Viewport rects are in ui points; the config stores OS points.
            geometry = ui.input(|i| {
                let v = i.viewport();
                Some((
                    v.outer_rect?.min.to_vec2() * zoom,
                    v.inner_rect?.size() * zoom,
                ))
            });
            egui::CentralPanel::default()
                .frame(egui::Frame::new().fill(theme.background))
                .show(ui, |ui| {
                    mini_view::show(
                        ui,
                        mini_view::Inputs {
                            timer: &self.timer,
                            config: &self.config,
                            theme,
                            character: self.characters.get(&self.config.appearance.character),
                            image: &mut self.mini_image,
                            label: self.session_label.as_deref(),
                            now,
                        },
                    )
                })
                .inner
        });

        if let Some((pos, size)) = geometry {
            let m = &mut self.config.mini;
            let moved = m.x.is_none_or(|x| (x - pos.x).abs() >= 1.0)
                || m.y.is_none_or(|y| (y - pos.y).abs() >= 1.0)
                || (m.width - size.x).abs() >= 1.0
                || (m.height - size.y).abs() >= 1.0;
            if moved {
                (m.x, m.y) = (Some(pos.x.round()), Some(pos.y.round()));
                (m.width, m.height) = (size.x.round(), size.y.round());
                self.mini_moved_at = Some(now);
            }
        }
        if let Some(at) = self.mini_moved_at {
            if now.duration_since(at) >= MINI_SAVE_DELAY {
                self.mini_moved_at = None;
                self.save();
            } else {
                ctx.request_repaint_after(MINI_SAVE_DELAY);
            }
        }

        match action {
            Some(mini_view::Action::Toggle) => {
                self.apply_timer_action(ctx, timer_view::Action::Toggle, now)
            }
            Some(mini_view::Action::Skip) => {
                self.apply_timer_action(ctx, timer_view::Action::Skip, now)
            }
            Some(mini_view::Action::OpenMain) => self.set_window_visible(ctx, true),
            Some(mini_view::Action::Close) => closed = true,
            None => {}
        }
        if closed {
            self.toggle_mini();
        }
    }
}

/// Default spot for the floating timer: top-right of the main window's screen.
fn mini_corner(ctx: &egui::Context, size: Vec2) -> Pos2 {
    let zoom = ctx.zoom_factor();
    let monitor = ctx
        .input_for(ViewportId::ROOT, |i| i.viewport().monitor_size)
        .map_or(vec2(1280.0, 800.0), |m| m * zoom);
    pos2((monitor.x - size.x - 24.0).max(0.0), 24.0)
}

impl eframe::App for PomolotlApp {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let now = Instant::now();
        self.sync_settings_bridge(ctx);
        self.handle_commands(ctx, now);
        self.timer.sync_settings(&self.config.timer);
        if let Some(event) = self.timer.tick(now, &self.config.timer) {
            self.on_timer_event(ctx, event, now);
        }
        let s = &self.config.sound;
        let focusing = self.timer.is_running() && self.timer.phase() == Phase::Focus;
        self.ticker
            .set(s.enabled && s.ticking && focusing, s.ticking_volume);
        if self.timer.is_running()
            && now.duration_since(self.last_state_save) >= STATE_SAVE_INTERVAL
        {
            self.save_state(now);
        }
        if self.config.behavior.check_updates && !self.update_checker_started {
            updates::spawn_checker(ctx.clone(), self.commands.0.clone());
            self.update_checker_started = true;
        }
        self.sync_tray(ctx, now);
        self.sync_status(now);
        self.update_title(ctx, now);
        self.trim_memory_when_due(ctx, now);
        self.schedule_repaint(ctx, now);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let now = Instant::now();
        self.sync_environment(&ctx);
        self.handle_shortcuts(&ctx, now);

        let theme = self.config.theme(&self.themes);
        if self.mini_only {
            if ctx.input(|i| i.viewport().close_requested()) {
                ctx.send_viewport_cmd(ViewportCommand::CancelClose);
                self.close_mini_only(&ctx, now);
                return;
            }
            let action = egui::CentralPanel::default()
                .frame(egui::Frame::new().fill(theme.background))
                .show(ui, |ui| {
                    mini_view::show(
                        ui,
                        mini_view::Inputs {
                            timer: &self.timer,
                            config: &self.config,
                            theme: &theme,
                            character: self.characters.get(&self.config.appearance.character),
                            image: &mut self.mini_image,
                            label: self.session_label.as_deref(),
                            now,
                        },
                    )
                })
                .inner;
            match action {
                Some(mini_view::Action::Toggle) => {
                    self.apply_timer_action(&ctx, timer_view::Action::Toggle, now)
                }
                Some(mini_view::Action::Skip) => {
                    self.apply_timer_action(&ctx, timer_view::Action::Skip, now)
                }
                Some(mini_view::Action::OpenMain) => {
                    #[cfg(target_os = "linux")]
                    self.reopen_main_from_mini("--show", now);
                    #[cfg(not(target_os = "linux"))]
                    self.set_window_visible(&ctx, true);
                }
                Some(mini_view::Action::Close) => self.close_mini_only(&ctx, now),
                None => {}
            }
            return;
        }

        if ctx.input(|i| i.viewport().close_requested()) {
            self.remember_window_size(&ctx);
            if self.tray.is_some() && self.config.behavior.close_to_tray {
                ctx.send_viewport_cmd(ViewportCommand::CancelClose);
                self.hide_to_tray(&ctx, now);
            } else {
                self.quit();
            }
        }

        let cozy = self.config.appearance.layout == Layout::Cozy;
        // The cozy view applies its own padding.
        let frame = egui::Frame::new()
            .fill(theme.background)
            .inner_margin(if cozy { 0 } else { 16 });
        egui::CentralPanel::default().frame(frame).show(ui, |ui| {
            let action = match self.config.appearance.layout {
                Layout::Cozy => cozy_view::show(
                    ui,
                    cozy_view::Inputs {
                        timer: &self.timer,
                        config: &self.config,
                        theme: &theme,
                        anim: &self.ring,
                        character: self.characters.get(&self.config.appearance.character),
                        image: &mut self.character_image,
                        label: self.session_label.as_deref(),
                        now,
                    },
                ),
                Layout::Classic => timer_view::show(
                    ui,
                    &self.timer,
                    &self.config,
                    &theme,
                    &self.ring,
                    self.session_label.as_deref(),
                    now,
                ),
            };
            if let Some(a) = action {
                self.apply_timer_action(&ctx, a, now);
            }
        });
        self.badges(&ctx, &theme);

        // Other windows, drawn in this same pass (they keep the app drawing
        // even while the main window is hidden in the tray).
        if self.settings_open {
            self.settings_window(&ctx);
        }
        self.mini_window(&ctx, &theme, now);
        if self.style_windows_in > 0 {
            self.style_windows_in -= 1;
            if self.style_windows_in == 0 {
                system::style_windows(theme.background, theme.text);
            } else {
                ctx.request_repaint();
            }
        }

        // Keep the ring easing animation going.
        let (_, animating) = self
            .ring
            .value(self.timer.progress(now), ctx.input(|i| i.time));
        if animating {
            ctx.request_repaint();
        }
    }

    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        self.config
            .theme(&self.themes)
            .background
            .to_normalized_gamma_f32()
    }
}

/// Adds the chunky display font (Lilita One, OFL) as the `display` family,
/// falling back to the default fonts for missing glyphs.
fn install_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    fonts.font_data.insert(
        "lilita".to_owned(),
        std::sync::Arc::new(egui::FontData::from_static(include_bytes!(
            "../assets/fonts/LilitaOne-Regular.ttf"
        ))),
    );
    let mut family = vec!["lilita".to_owned()];
    family.extend(
        fonts.families[&egui::FontFamily::Proportional]
            .iter()
            .cloned(),
    );
    fonts.families.insert(
        egui::FontFamily::Name(cozy_view::DISPLAY_FONT.into()),
        family,
    );
    ctx.set_fonts(fonts);
}
