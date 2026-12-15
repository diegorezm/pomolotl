//! Single instance + scriptable IPC: the first `pomolotl` listens on a localhost
//! port; later launches send commands (`--toggle`, `--start`, `--pause`, …),
//! query live state (`--status [--json]`) or subscribe to updates (`--watch [--json]`).

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::command::Command;
use crate::i18n::tr;
use crate::timer::{Phase, Timer, format_remaining};

const ADDR: &str = "127.0.0.1:47613";
const PREFIX: &str = "pomolotl:";
const ACK: &[u8] = b"pomolotl:ok";
const MAX_VERB_BYTES: usize = 2048;

/// Documented command-line flags (checked against `docs.rs` in tests).
#[cfg(test)]
pub const FLAGS: [(&str, &str); 16] = [
    ("--show", "show"),
    ("--toggle-window", "toggle-window"),
    ("--toggle", "toggle"),
    ("--start", "start"),
    ("--pause", "pause"),
    ("--skip", "skip"),
    ("--reset", "reset"),
    ("--phase <phase>", "phase:focus"),
    ("--label <text>", "uri:pomolotl://set?label=text"),
    ("--meta <text>", "uri:pomolotl://set?meta=text"),
    ("--clear-label", "uri:pomolotl://clear"),
    ("--mini", "mini"),
    ("--settings", "settings"),
    ("--status [--json]", "status"),
    ("--watch [--json]", "watch"),
    ("--quit", "quit"),
];

/// Parsed command-line intent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CliAction {
    Help,
    Version,
    /// Query status once and print to stdout (never launches the GUI).
    Status {
        json: bool,
    },
    /// Stream status updates line-by-line (never launches the GUI).
    Watch {
        json: bool,
    },
    /// Forward an action verb to the running instance (or start the GUI with it).
    Send(String),
}

pub fn parse_args<I: IntoIterator<Item = String>>(args: I) -> CliAction {
    let args: Vec<String> = args.into_iter().skip(1).collect();
    let json = args.iter().any(|a| a == "--json");

    let mut label: Option<String> = None;
    let mut meta: Option<String> = None;
    let mut clear_label = false;
    let mut start = false;

    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "-h" | "--help" => return CliAction::Help,
            "-V" | "--version" => return CliAction::Version,
            "--status" => return CliAction::Status { json },
            "--watch" => return CliAction::Watch { json },
            "--show" => return CliAction::Send("show".into()),
            "--toggle-window" => return CliAction::Send("toggle-window".into()),
            "--toggle" => return CliAction::Send("toggle".into()),
            "--start" => start = true,
            "--pause" => return CliAction::Send("pause".into()),
            "--skip" => return CliAction::Send("skip".into()),
            "--reset" => return CliAction::Send("reset".into()),
            "--mini" => return CliAction::Send("mini".into()),
            "--settings" => return CliAction::Send("settings".into()),
            "--quit" => return CliAction::Send("quit".into()),
            "--clear-label" => clear_label = true,
            "--label" => {
                if let Some(next) = args.get(i + 1) {
                    label = Some(next.clone());
                }
                i += 1;
            }
            _ if a.starts_with("--label=") => {
                label = Some(a["--label=".len()..].to_owned());
            }
            "--meta" => {
                if let Some(next) = args.get(i + 1) {
                    meta = Some(next.clone());
                }
                i += 1;
            }
            _ if a.starts_with("--meta=") => {
                meta = Some(a["--meta=".len()..].to_owned());
            }
            "--phase" => {
                if let Some(next) = args.get(i + 1)
                    && let Some(verb) = phase_verb(next)
                {
                    return CliAction::Send(verb.into());
                }
                i += 1;
            }
            _ if a.starts_with("--phase=") => {
                if let Some(verb) = phase_verb(&a["--phase=".len()..]) {
                    return CliAction::Send(verb.into());
                }
            }
            _ if crate::uri::is_pomolotl_uri(a) => {
                return CliAction::Send(format!("uri:{}", crate::uri::sanitize_line(a)));
            }
            _ => {}
        }
        i += 1;
    }

    if clear_label {
        return CliAction::Send("uri:pomolotl://clear".into());
    }
    if label.is_some() || meta.is_some() {
        let verb = if start { "start" } else { "set" };
        let uri = crate::uri::build_uri(verb, label.as_deref(), meta.as_deref());
        return CliAction::Send(format!("uri:{uri}"));
    }
    if start {
        return CliAction::Send("start".into());
    }
    CliAction::Send("show".into())
}

fn phase_verb(name: &str) -> Option<&'static str> {
    match name.trim().to_ascii_lowercase().as_str() {
        "focus" => Some("phase:focus"),
        "short" | "short_break" | "short-break" => Some("phase:short_break"),
        "long" | "long_break" | "long-break" => Some("phase:long_break"),
        _ => None,
    }
}

pub fn print_help() {
    println!(
        "pomolotl {} — Pomodoro timer\n\n\
         Usage: pomolotl [OPTION | pomolotl://ACTION]\n\n\
         Options:\n\
         \x20 --show                    Show the main window\n\
         \x20 --toggle-window           Show / hide the main window\n\
         \x20 --toggle                  Start / pause the timer\n\
         \x20 --start                   Start the timer (idempotent)\n\
         \x20 --pause                   Pause the timer (idempotent)\n\
         \x20 --skip                    Skip to the next phase\n\
         \x20 --reset                   Restart the current phase\n\
         \x20 --phase <focus|short|long>  Switch to a specific phase\n\
         \x20 --label <text>            Set the active session label\n\
         \x20 --meta <text>             Set opaque session metadata\n\
         \x20 --clear-label             Clear the active label and metadata\n\
         \x20 --mini                    Show / hide the floating timer\n\
         \x20 --settings                Open the settings window\n\
         \x20 --status [--json]         Print current timer status and exit\n\
         \x20 --watch [--json]          Stream status updates (NDJSON with --json)\n\
         \x20 --hidden                  Start hidden in the system tray\n\
         \x20 --quit                    Quit the running instance\n\
         \x20 -V, --version             Print version\n\
         \x20 -h, --help                Print this help",
        env!("CARGO_PKG_VERSION")
    );
}

/// What the running app should do for a request verb.
pub fn command_for(verb: &str) -> Option<Command> {
    if let Some(uri) = verb.strip_prefix("uri:") {
        return crate::uri::parse(uri);
    }
    Some(match verb {
        "show" => Command::ShowWindow,
        "toggle-window" => Command::ToggleWindow,
        "toggle" => Command::ToggleTimer,
        "start" => Command::Start,
        "pause" => Command::Pause,
        "skip" => Command::Skip,
        "reset" => Command::Reset,
        "phase:focus" => Command::SwitchTo(Phase::Focus),
        "phase:short_break" => Command::SwitchTo(Phase::ShortBreak),
        "phase:long_break" => Command::SwitchTo(Phase::LongBreak),
        "mini" => Command::ToggleMini,
        "settings" => Command::OpenSettings,
        "quit" => Command::Quit,
        _ => return None,
    })
}

/// Snapshot of the timer exposed over `--status` and `--watch`.
/// Includes Waybar `custom` module keys (`text`, `tooltip`, `class`, `percentage`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Status {
    pub running: bool,
    pub phase: Phase,
    pub remaining_secs: u64,
    pub total_secs: u64,
    pub formatted: String,
    pub sessions_today: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub meta: Option<String>,
    pub text: String,
    pub tooltip: String,
    pub class: &'static str,
    pub percentage: u8,
}

impl Status {
    pub fn stopped() -> Self {
        Self {
            running: false,
            phase: Phase::Focus,
            remaining_secs: 0,
            total_secs: 0,
            formatted: String::new(),
            sessions_today: 0,
            label: None,
            meta: None,
            text: String::new(),
            tooltip: "Pomolotl (stopped)".into(),
            class: "stopped",
            percentage: 0,
        }
    }

    pub fn from_timer(timer: &Timer, now: Instant, total: Duration, sessions_today: u32) -> Self {
        let phase = timer.phase();
        let remaining = timer.remaining(now);
        let remaining_secs = remaining.as_secs() + u64::from(remaining.subsec_nanos() > 0);
        let total_secs = total.as_secs();
        let formatted = format_remaining(remaining);
        let running = timer.is_running();
        let pristine = timer.is_pristine();
        let class = if running {
            phase.slug()
        } else if pristine {
            "idle"
        } else {
            "paused"
        };
        let label = tr().phase(phase);
        let tooltip = if running {
            format!("{label} · {formatted}")
        } else if pristine {
            format!("Pomolotl · {label}")
        } else {
            format!("{label} · {formatted} {}", tr().paused)
        };
        let percentage = (total_secs.saturating_sub(remaining_secs) * 100)
            .checked_div(total_secs)
            .unwrap_or(0)
            .min(100) as u8;
        Self {
            running,
            phase,
            remaining_secs,
            total_secs,
            text: formatted.clone(),
            formatted,
            sessions_today,
            label: None,
            meta: None,
            tooltip,
            class,
            percentage,
        }
    }

    /// Attach active session context (`label` and `meta`), appending `label` to `tooltip`.
    pub fn with_context(mut self, label: Option<&str>, meta: Option<&str>) -> Self {
        if let Some(l) = label.filter(|s| !s.is_empty()) {
            self.tooltip = format!("{}\n{l}", self.tooltip);
            self.label = Some(l.to_owned());
        }
        self.meta = meta.filter(|s| !s.is_empty()).map(str::to_owned);
        self
    }

    pub fn format_line(&self, json: bool) -> String {
        if json {
            serde_json::to_string(self).unwrap_or_else(|_| "{}".into())
        } else if self.class == "stopped" {
            "stopped".into()
        } else {
            let state = if self.running {
                "running"
            } else if self.class == "idle" {
                "idle"
            } else {
                "paused"
            };
            format!("{} {} {state}", self.phase.slug(), self.formatted)
        }
    }
}

/// Shared live status + connected `--watch` subscribers.
#[derive(Clone)]
pub struct StatusHub {
    inner: Arc<Mutex<StatusHubInner>>,
}

struct StatusHubInner {
    status: Status,
    watchers: Vec<(TcpStream, bool)>,
}

impl StatusHub {
    pub fn new(initial: Status) -> Self {
        Self {
            inner: Arc::new(Mutex::new(StatusHubInner {
                status: initial,
                watchers: Vec::new(),
            })),
        }
    }

    /// Update the live snapshot and push a line to any `--watch` subscribers
    /// only when something actually changed (zero work while idle).
    pub fn update(&self, status: Status) {
        let Ok(mut inner) = self.inner.lock() else {
            return;
        };
        if inner.status == status {
            return;
        }
        inner.status = status;
        if inner.watchers.is_empty() {
            return;
        }
        let plain = format!("{}\n", inner.status.format_line(false));
        let json = format!("{}\n", inner.status.format_line(true));
        inner.watchers.retain_mut(|(stream, is_json)| {
            let line = if *is_json { &json } else { &plain };
            stream.write_all(line.as_bytes()).is_ok()
        });
    }

    fn current_line(&self, json: bool) -> String {
        let Ok(inner) = self.inner.lock() else {
            return Status::stopped().format_line(json);
        };
        inner.status.format_line(json)
    }

    fn add_watcher(&self, mut stream: TcpStream, json: bool) {
        let _ = stream.set_write_timeout(Some(Duration::from_millis(200)));
        let Ok(mut inner) = self.inner.lock() else {
            return;
        };
        let line = format!("{}\n", inner.status.format_line(json));
        if stream.write_all(line.as_bytes()).is_ok() {
            inner.watchers.push((stream, json));
        }
    }
}

pub enum Instance {
    /// We are the only one running; keep this to receive requests.
    Primary(TcpListener),
    /// Another pomolotl answered and got the request.
    AlreadyRunning,
    /// Couldn't tell (port taken by something else). Run normally.
    Unknown,
}

pub fn acquire(verb: &str) -> Instance {
    if let Ok(listener) = TcpListener::bind(ADDR) {
        return Instance::Primary(listener);
    }
    if send(verb).unwrap_or(false) {
        Instance::AlreadyRunning
    } else {
        Instance::Unknown
    }
}

/// Query status once from the running instance and print it. Returns `false` if not running.
pub fn query_status(json: bool) -> bool {
    let verb = if json { "status-json" } else { "status" };
    if let Ok(stream) = connect_and_write(verb) {
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        if reader.read_line(&mut line).is_ok() && !line.is_empty() {
            print!("{line}");
            let _ = std::io::stdout().flush();
            return true;
        }
    }
    println!("{}", Status::stopped().format_line(json));
    false
}

/// Subscribe to live status updates and print each line until Pomolotl exits.
/// Returns `false` if Pomolotl wasn't running.
pub fn watch_status(json: bool) -> bool {
    let verb = if json { "watch-json" } else { "watch" };
    let Ok(stream) = connect_and_write(verb) else {
        println!("{}", Status::stopped().format_line(json));
        return false;
    };
    let _ = stream.set_read_timeout(None);
    let mut reader = BufReader::new(stream);
    let mut stdout = std::io::stdout();
    let mut line = String::new();
    let mut received_any = false;
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {
                received_any = true;
                if stdout.write_all(line.as_bytes()).is_err() || stdout.flush().is_err() {
                    return true;
                }
            }
            Err(_) => break,
        }
    }
    // Emit a final "stopped" line so status bars (Waybar) clear cleanly on quit.
    let _ = writeln!(stdout, "{}", Status::stopped().format_line(json));
    let _ = stdout.flush();
    received_any
}

fn connect_and_write(verb: &str) -> std::io::Result<TcpStream> {
    let mut stream = TcpStream::connect_timeout(
        &ADDR.parse().expect("valid addr"),
        Duration::from_millis(300),
    )?;
    stream.set_read_timeout(Some(Duration::from_millis(500)))?;
    stream.write_all(format!("{PREFIX}{verb}\n").as_bytes())?;
    Ok(stream)
}

fn send(verb: &str) -> std::io::Result<bool> {
    let mut stream = connect_and_write(verb)?;
    let mut buf = [0u8; ACK.len()];
    stream.read_exact(&mut buf)?;
    Ok(buf == ACK)
}

/// Read one `pomolotl:<verb>\n` request (at most `MAX_VERB_BYTES` bytes, 500 ms).
fn read_verb(stream: &mut TcpStream) -> Option<String> {
    stream
        .set_read_timeout(Some(Duration::from_millis(500)))
        .ok()?;
    let mut buf = Vec::with_capacity(256);
    let mut chunk = [0u8; 256];
    while !buf.contains(&b'\n') && buf.len() < MAX_VERB_BYTES {
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let take = n.min(MAX_VERB_BYTES - buf.len());
                buf.extend_from_slice(&chunk[..take]);
            }
        }
    }
    let end = buf.iter().position(|&b| b == b'\n').unwrap_or(buf.len());
    let text = std::str::from_utf8(&buf[..end]).ok()?;
    text.trim().strip_prefix(PREFIX).map(str::to_owned)
}

/// Answer requests from later launches on a background thread.
pub fn listen(listener: TcpListener, ctx: egui::Context, tx: Sender<Command>, hub: StatusHub) {
    listen_with_wake(listener, Arc::new(move || ctx.request_repaint()), tx, hub);
}

pub fn listen_with_wake(
    listener: TcpListener,
    wake: Arc<dyn Fn() + Send + Sync>,
    tx: Sender<Command>,
    hub: StatusHub,
) {
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let Some(verb) = read_verb(&mut stream) else {
                continue;
            };
            match verb.as_str() {
                "status" => {
                    let line = format!("{}\n", hub.current_line(false));
                    let _ = stream.write_all(line.as_bytes());
                }
                "status-json" => {
                    let line = format!("{}\n", hub.current_line(true));
                    let _ = stream.write_all(line.as_bytes());
                }
                "watch" => hub.add_watcher(stream, false),
                "watch-json" => hub.add_watcher(stream, true),
                other => {
                    if let Some(cmd) = command_for(other) {
                        let _ = stream.write_all(ACK);
                        let _ = tx.send(cmd);
                        wake();
                    }
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::TimerSettings;

    #[test]
    fn every_action_flag_maps_to_a_command() {
        for (_, verb) in FLAGS {
            if matches!(verb, "status" | "watch") {
                continue;
            }
            assert!(command_for(verb).is_some(), "{verb}");
        }
        assert_eq!(command_for("nope"), None);
    }

    #[test]
    fn parses_cli_flags() {
        let parse = |slice: &[&str]| parse_args(slice.iter().map(|s| (*s).to_owned()));
        assert_eq!(parse(&["pomolotl"]), CliAction::Send("show".into()));
        assert_eq!(
            parse(&["pomolotl", "--start"]),
            CliAction::Send("start".into())
        );
        assert_eq!(
            parse(&["pomolotl", "--pause"]),
            CliAction::Send("pause".into())
        );
        assert_eq!(
            parse(&["pomolotl", "--toggle-window"]),
            CliAction::Send("toggle-window".into())
        );
        assert_eq!(
            parse(&["pomolotl", "--phase", "short"]),
            CliAction::Send("phase:short_break".into())
        );
        assert_eq!(
            parse(&["pomolotl", "--phase=long"]),
            CliAction::Send("phase:long_break".into())
        );
        assert_eq!(
            parse(&["pomolotl", "--status"]),
            CliAction::Status { json: false }
        );
        assert_eq!(
            parse(&["pomolotl", "--status", "--json"]),
            CliAction::Status { json: true }
        );
        assert_eq!(
            parse(&["pomolotl", "--watch", "--json"]),
            CliAction::Watch { json: true }
        );
        assert_eq!(parse(&["pomolotl", "--help"]), CliAction::Help);
        assert_eq!(parse(&["pomolotl", "-V"]), CliAction::Version);
    }

    #[test]
    fn formats_status_plain_and_json() {
        let s = TimerSettings::default();
        let now = Instant::now();
        let mut timer = Timer::new(&s);
        let idle = Status::from_timer(&timer, now, s.duration(Phase::Focus), 2);
        assert_eq!(idle.format_line(false), "focus 25:00 idle");
        assert_eq!(idle.percentage, 0);

        timer.start(now);
        let running = Status::from_timer(
            &timer,
            now + Duration::from_secs(600),
            s.duration(Phase::Focus),
            2,
        );
        assert_eq!(running.format_line(false), "focus 15:00 running");
        assert_eq!(running.percentage, 40);
        let v: serde_json::Value = serde_json::from_str(&running.format_line(true)).unwrap();
        assert_eq!(v["text"], "15:00");
        assert_eq!(v["class"], "focus");
        assert_eq!(v["running"], true);
        assert_eq!(v["sessions_today"], 2);
        assert!(v.get("label").is_none());

        let with_ctx = running.with_context(Some("Direito"), Some("exam=1"));
        assert!(with_ctx.tooltip.contains("Direito"));
        let v_ctx: serde_json::Value = serde_json::from_str(&with_ctx.format_line(true)).unwrap();
        assert_eq!(v_ctx["label"], "Direito");
        assert_eq!(v_ctx["meta"], "exam=1");
    }

    #[test]
    fn parses_uri_and_context_flags() {
        let parse = |slice: &[&str]| parse_args(slice.iter().map(|s| (*s).to_owned()));
        assert_eq!(
            parse(&["pomolotl", "--label", "Math", "--meta", "id=1", "--start"]),
            CliAction::Send("uri:pomolotl://start?label=Math&meta=id%3D1".into())
        );
        assert_eq!(
            parse(&["pomolotl", "--clear-label"]),
            CliAction::Send("uri:pomolotl://clear".into())
        );
        assert_eq!(
            parse(&["pomolotl", "pomolotl://start?label=Study"]),
            CliAction::Send("uri:pomolotl://start?label=Study".into())
        );
    }

    #[test]
    fn read_verb_accepts_long_uri_over_64_bytes() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let long_label = "x".repeat(120);
        let long_meta = "y".repeat(250);
        let verb = format!("uri:pomolotl://start?label={long_label}&meta={long_meta}");
        assert!(verb.len() > 300);

        let sent_verb = verb.clone();
        let handle = std::thread::spawn(move || {
            let mut client = TcpStream::connect(addr).unwrap();
            client
                .write_all(format!("{PREFIX}{sent_verb}\n").as_bytes())
                .unwrap();
        });

        let (mut server, _) = listener.accept().unwrap();
        let received = read_verb(&mut server).unwrap();
        handle.join().unwrap();
        assert_eq!(received, verb);
    }
}
