//! Parser and sanitizer for `pomolotl://` deep links and CLI context flags.

use crate::command::Command;

pub const MAX_LABEL_CHARS: usize = 120;
pub const MAX_META_CHARS: usize = 256;

/// Returns `true` if `s` starts with `pomolotl://` (case-insensitive).
pub fn is_pomolotl_uri(s: &str) -> bool {
    s.get(..11)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("pomolotl://"))
}

/// Strip control characters so a raw URI can be safely sent over a line-based IPC socket.
pub fn sanitize_line(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).collect()
}

/// Strip control characters, trim whitespace, and truncate to `max_chars` Unicode scalar values.
pub fn sanitize_field(s: &str, max_chars: usize) -> Option<String> {
    let cleaned: String = s
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .chars()
        .take(max_chars)
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

/// Decode UTF-8 percent-encoded query strings (`%XX` and `+` as space).
pub fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                if let Some(val) = hex_byte(bytes[i + 1], bytes[i + 2]) {
                    out.push(val);
                    i += 3;
                    continue;
                }
                out.push(b'%');
            }
            b'+' => out.push(b' '),
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_byte(hi: u8, lo: u8) -> Option<u8> {
    let h = hex_val(hi)?;
    let l = hex_val(lo)?;
    Some((h << 4) | l)
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Percent-encode a string for use as a query parameter value.
pub fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for b in input.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Build a `pomolotl://` URI from a verb and optional `label`/`meta`.
pub fn build_uri(verb: &str, label: Option<&str>, meta: Option<&str>) -> String {
    let mut uri = format!("pomolotl://{verb}");
    let mut sep = '?';
    if let Some(l) = label.and_then(|s| sanitize_field(s, MAX_LABEL_CHARS)) {
        uri.push(sep);
        uri.push_str("label=");
        uri.push_str(&percent_encode(&l));
        sep = '&';
    }
    if let Some(m) = meta.and_then(|s| sanitize_field(s, MAX_META_CHARS)) {
        uri.push(sep);
        uri.push_str("meta=");
        uri.push_str(&percent_encode(&m));
    }
    uri
}

/// Parse a `pomolotl://...` URI into a [`Command`].
pub fn parse(raw: &str) -> Option<Command> {
    if !is_pomolotl_uri(raw) {
        return None;
    }
    let rest = &raw[11..];
    let (path, query) = match rest.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (rest, None),
    };
    let verb = path.trim_matches('/').to_ascii_lowercase();
    match verb.as_str() {
        "start" => {
            let (label, meta, silent) = query.map(parse_query).unwrap_or((None, None, false));
            Some(Command::SetContext {
                label,
                meta,
                start_focus: true,
                show_window: !silent,
            })
        }
        "set" => {
            let (label, meta, _) = query.map(parse_query).unwrap_or((None, None, false));
            if label.is_none() && meta.is_none() {
                Some(Command::ClearContext)
            } else {
                Some(Command::SetContext {
                    label,
                    meta,
                    start_focus: false,
                    show_window: false,
                })
            }
        }
        "clear" => Some(Command::ClearContext),
        "toggle" => Some(Command::ToggleTimer),
        "pause" => Some(Command::Pause),
        "skip" => Some(Command::Skip),
        "reset" => Some(Command::Reset),
        "show" => Some(Command::ShowWindow),
        _ => None,
    }
}

fn parse_query(query: &str) -> (Option<String>, Option<String>, bool) {
    let mut label = None;
    let mut meta = None;
    let mut silent = false;
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        match k {
            "label" => label = sanitize_field(&percent_decode(v), MAX_LABEL_CHARS),
            "meta" => meta = sanitize_field(&percent_decode(v), MAX_META_CHARS),
            "silent" => silent = matches!(v, "1" | "true"),
            _ => {}
        }
    }
    (label, meta, silent)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_start_with_utf8_label_and_meta() {
        let uri = "pomolotl://start?label=Direito%20Constitucional%20%C2%B7%20Controle&meta=exam%3D1%26subject%3D2";
        assert_eq!(
            parse(uri),
            Some(Command::SetContext {
                label: Some("Direito Constitucional · Controle".into()),
                meta: Some("exam=1&subject=2".into()),
                start_focus: true,
                show_window: true,
            })
        );
    }

    #[test]
    fn parses_start_without_params_and_other_verbs() {
        assert_eq!(
            parse("pomolotl://start"),
            Some(Command::SetContext {
                label: None,
                meta: None,
                start_focus: true,
                show_window: true,
            })
        );
        assert_eq!(
            parse("pomolotl://start?silent=1"),
            Some(Command::SetContext {
                label: None,
                meta: None,
                start_focus: true,
                show_window: false,
            })
        );
        assert_eq!(parse("pomolotl://clear"), Some(Command::ClearContext));
        assert_eq!(parse("pomolotl://toggle"), Some(Command::ToggleTimer));
        assert_eq!(parse("pomolotl://pause"), Some(Command::Pause));
        assert_eq!(parse("pomolotl://skip"), Some(Command::Skip));
        assert_eq!(parse("pomolotl://reset"), Some(Command::Reset));
        assert_eq!(parse("pomolotl://show"), Some(Command::ShowWindow));
        assert_eq!(parse("POMOLOTL://SHOW/"), Some(Command::ShowWindow));
        assert_eq!(parse("pomolotl://unknown"), None);
    }

    #[test]
    fn strips_control_chars_and_truncates() {
        let long_label = "a".repeat(200);
        let long_meta = "b".repeat(300);
        let uri = format!("pomolotl://set?label={long_label}%0A%0D%00&meta={long_meta}%0A");
        let Some(Command::SetContext {
            label,
            meta,
            start_focus,
            show_window,
        }) = parse(&uri)
        else {
            panic!("expected SetContext");
        };
        assert!(!start_focus);
        assert!(!show_window);
        assert_eq!(label.unwrap().chars().count(), MAX_LABEL_CHARS);
        assert_eq!(meta.unwrap().chars().count(), MAX_META_CHARS);
    }

    #[test]
    fn roundtrips_build_uri_with_unicode_and_special_chars() {
        let built = build_uri("start", Some("Português · Crase"), Some("exam=1&topic=2"));
        assert_eq!(
            parse(&built),
            Some(Command::SetContext {
                label: Some("Português · Crase".into()),
                meta: Some("exam=1&topic=2".into()),
                start_focus: true,
                show_window: true,
            })
        );
    }
}
