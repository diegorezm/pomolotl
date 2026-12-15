//! Optional HTTP webhook for timer events (`[webhook]` in `config.toml`).
//!
//! Uses the OS's `curl` (like `updates.rs`) to avoid bundling an HTTP/TLS stack.
//! Secrets (`Authorization`) are passed via `curl --config -` on stdin so they
//! never appear in process argument lists (`ps` / `/proc`).

use std::io::Write;
use std::process::Stdio;
use std::time::{SystemTime, UNIX_EPOCH};

use chrono::Local;
use serde::Serialize;

use crate::config::Webhook;
use crate::hooks::{HookContext, HookEvent};

#[derive(Serialize)]
struct Payload<'a> {
    event: &'static str,
    phase: &'static str,
    next_phase: Option<&'static str>,
    duration_secs: u64,
    minutes: u32,
    date: String,
    sessions_today: u32,
    label: Option<&'a str>,
    meta: Option<&'a str>,
    source: &'static str,
    idempotency_key: String,
}

/// Send a single webhook event if configured and subscribed.
pub fn send(webhook: &Webhook, event: HookEvent, ctx: HookContext) {
    send_many(webhook, &[(event, ctx)]);
}

/// Send one or more webhook events sequentially on a single background thread.
pub fn send_many(webhook: &Webhook, items: &[(HookEvent, HookContext)]) {
    let url = webhook.url.trim();
    if url.is_empty() {
        return;
    }
    if !is_valid_url(url) {
        eprintln!("pomolotl: ignoring invalid webhook url (must be https:// or http://localhost)");
        return;
    }
    let queue: Vec<(HookEvent, HookContext)> = items
        .iter()
        .filter(|(event, _)| is_subscribed(&webhook.events, *event))
        .cloned()
        .collect();
    if queue.is_empty() {
        return;
    }

    let url = url.to_owned();
    let authorization = webhook.authorization.clone();
    std::thread::spawn(move || {
        for (event, ctx) in queue {
            if let Err(e) = post_event(&url, &authorization, event, &ctx) {
                eprintln!("pomolotl: webhook {} failed: {e}", event.name());
            }
        }
    });
}

pub fn is_subscribed(events: &[String], event: HookEvent) -> bool {
    events.iter().any(|e| e.trim() == event.name())
}

/// Allow `https://...`, `http://localhost...`, or `http://127.0.0.1...`.
pub fn is_valid_url(url: &str) -> bool {
    let url = url.trim();
    if url.chars().any(char::is_control) {
        return false;
    }
    if let Some(rest) = url.strip_prefix("https://") {
        return !rest.is_empty() && !rest.starts_with('/');
    }
    if let Some(rest) = url.strip_prefix("http://") {
        return matches_local_host(rest, "localhost") || matches_local_host(rest, "127.0.0.1");
    }
    false
}

fn matches_local_host(rest: &str, host: &str) -> bool {
    let Some(after) = rest.strip_prefix(host) else {
        return false;
    };
    after.is_empty() || after.starts_with(':') || after.starts_with('/')
}

fn build_payload_json(
    event: HookEvent,
    ctx: &HookContext,
    date: String,
    unix_ms: u128,
) -> Result<String, String> {
    let minutes = (ctx.duration_secs / 60).max(1) as u32;
    let payload = Payload {
        event: event.name(),
        phase: ctx.phase.slug(),
        next_phase: ctx.next_phase.map(|p| p.slug()),
        duration_secs: ctx.duration_secs,
        minutes,
        date,
        sessions_today: ctx.sessions_today,
        label: ctx.label.as_deref(),
        meta: ctx.meta.as_deref(),
        source: "pomolotl",
        idempotency_key: format!("pomolotl-{unix_ms}-{}", ctx.sessions_today),
    };
    serde_json::to_string(&payload).map_err(|e| e.to_string())
}

fn escape_curl_config(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        if c.is_control() {
            continue;
        }
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            _ => out.push(c),
        }
    }
    out
}

fn build_curl_config(url: &str, authorization: &str) -> String {
    let mut cfg = format!("url = \"{}\"\n", escape_curl_config(url));
    cfg.push_str("header = \"Content-Type: application/json\"\n");
    let auth = authorization.trim();
    if !auth.is_empty() {
        cfg.push_str(&format!(
            "header = \"Authorization: {}\"\n",
            escape_curl_config(auth)
        ));
    }
    cfg
}

fn post_event(
    url: &str,
    authorization: &str,
    event: HookEvent,
    ctx: &HookContext,
) -> Result<(), String> {
    let date = Local::now().format("%Y-%m-%d").to_string();
    let unix_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let body = build_payload_json(event, ctx, date, unix_ms)?;
    let cfg = build_curl_config(url, authorization);

    let mut child = crate::system::curl_command()
        .args([
            "--config",
            "-",
            "--request",
            "POST",
            "--max-time",
            "10",
            "--silent",
            "--show-error",
            "--fail-with-body",
            "--data-raw",
            &body,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;

    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(cfg.as_bytes()).map_err(|e| e.to_string())?;
    }
    let output = child.wait_with_output().map_err(|e| e.to_string())?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let msg = stderr.trim();
        return Err(if msg.is_empty() {
            format!("curl exited with {}", output.status)
        } else {
            msg.to_owned()
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::timer::Phase;

    #[test]
    fn validates_urls() {
        assert!(is_valid_url(
            "https://icle.example.com/api/timer/completions"
        ));
        assert!(is_valid_url("http://localhost:8787/api/timer/completions"));
        assert!(is_valid_url("http://127.0.0.1:8787/api/timer/completions"));
        assert!(!is_valid_url("http://example.com/webhook"));
        assert!(!is_valid_url("http://localhost.evil.com/webhook"));
        assert!(!is_valid_url("file:///etc/passwd"));
        assert!(!is_valid_url("https://example.com\nheader = \"X: y\""));
    }

    #[test]
    fn filters_subscribed_events() {
        let events = vec!["focus_end".into(), "break_end".into()];
        assert!(is_subscribed(&events, HookEvent::FocusEnd));
        assert!(is_subscribed(&events, HookEvent::BreakEnd));
        assert!(!is_subscribed(&events, HookEvent::FocusStart));
        assert!(!is_subscribed(&events, HookEvent::Pause));
    }

    #[test]
    fn builds_expected_json_payload() {
        let ctx = HookContext {
            phase: Phase::Focus,
            next_phase: Some(Phase::ShortBreak),
            sessions_today: 2,
            duration_secs: 1500,
            label: Some("Direito Constitucional".into()),
            meta: Some("exam=1&subject=2".into()),
        };
        let raw = build_payload_json(
            HookEvent::FocusEnd,
            &ctx,
            "2026-12-15".into(),
            1765803600000,
        )
        .unwrap();
        let v: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(v["event"], "focus_end");
        assert_eq!(v["phase"], "focus");
        assert_eq!(v["next_phase"], "short_break");
        assert_eq!(v["duration_secs"], 1500);
        assert_eq!(v["minutes"], 25);
        assert_eq!(v["date"], "2026-12-15");
        assert_eq!(v["sessions_today"], 2);
        assert_eq!(v["label"], "Direito Constitucional");
        assert_eq!(v["meta"], "exam=1&subject=2");
        assert_eq!(v["source"], "pomolotl");
        assert_eq!(v["idempotency_key"], "pomolotl-1765803600000-2");
    }

    #[test]
    fn escapes_curl_config_and_keeps_auth_out_of_cli() {
        let cfg = build_curl_config("https://example.com/hook", "Bearer sec\"ret\\tok\nen");
        assert!(cfg.contains("url = \"https://example.com/hook\""));
        assert!(cfg.contains("header = \"Content-Type: application/json\""));
        assert!(cfg.contains("header = \"Authorization: Bearer sec\\\"ret\\\\token\""));
        assert!(!cfg.contains("\nen"));
    }
}
