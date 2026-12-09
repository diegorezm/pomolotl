//! Update checker and opt-in self-updater against GitHub releases.
//!
//! Checking is read-only (asks `api.github.com` for the latest tag once a day).
//! Downloading/installing only ever runs when the user explicitly clicks update.
//! Uses the OS's `curl` to avoid pulling an HTTP/TLS stack into the binary.

use std::path::{Path, PathBuf};
use std::process::{Command as ProcessCommand, Stdio};
use std::sync::mpsc::Sender;
use std::time::Duration;

use crate::command::Command;

pub const RELEASES_URL: &str = "https://github.com/diegorezm/pomolotl/releases/latest";
const API_URL: &str = "https://api.github.com/repos/diegorezm/pomolotl/releases/latest";
const ALLOWED_DOWNLOAD_PREFIX: &str = "https://github.com/diegorezm/pomolotl/releases/download/";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateInfo {
    pub version: String,
    /// Direct download URL for a self-updatable asset (AppImage on Linux, installer on Windows).
    pub download_url: Option<String>,
}

impl UpdateInfo {
    /// True when this build can download and apply the update in-app.
    pub fn can_install(&self) -> bool {
        can_self_update() && self.download_url.is_some()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateResult {
    /// Update is staged and ready to relaunch (`AppImage` path on Linux, installer on Windows).
    ReadyToRestart(PathBuf),
    Failed(String),
}

/// Whether the current installation supports in-app updates:
/// - Linux: running from an x86_64 AppImage (`$APPIMAGE` is set)
/// - Windows: runs the new Inno Setup installer
/// - Other (`.deb`, `.tar.gz`, `cargo install`): opens the releases page instead
pub fn can_self_update() -> bool {
    asset_name().is_some()
}

fn asset_name() -> Option<&'static str> {
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        appimage_path().map(|_| "pomolotl-linux-x86_64.AppImage")
    }
    #[cfg(windows)]
    {
        Some("pomolotl-setup.exe")
    }
    #[cfg(not(any(all(target_os = "linux", target_arch = "x86_64"), windows)))]
    {
        None
    }
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn appimage_path() -> Option<PathBuf> {
    std::env::var_os("APPIMAGE")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// Check shortly after startup and then once a day, on a background thread.
pub fn spawn_checker(ctx: egui::Context, tx: Sender<Command>) {
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(5));
        loop {
            match latest_release() {
                Ok(info) if is_newer(&info.version, env!("CARGO_PKG_VERSION")) => {
                    if tx.send(Command::UpdateAvailable(info)).is_err() {
                        return;
                    }
                    ctx.request_repaint();
                }
                Ok(_) => {}
                Err(e) => eprintln!("pomolotl: update check failed: {e}"),
            }
            std::thread::sleep(Duration::from_secs(24 * 60 * 60));
        }
    });
}

/// One-shot manual check triggered from Settings.
pub fn check_now(ctx: egui::Context, tx: Sender<Command>) {
    std::thread::spawn(move || {
        let result = latest_release().map(|info| {
            if is_newer(&info.version, env!("CARGO_PKG_VERSION")) {
                Some(info)
            } else {
                None
            }
        });
        let _ = tx.send(Command::UpdateCheckFinished(result));
        ctx.request_repaint();
    });
}

/// Download and stage the update on a background thread.
pub fn spawn_install(ctx: egui::Context, tx: Sender<Command>, info: UpdateInfo) {
    std::thread::spawn(move || {
        let result = match install(&info) {
            Ok(path) => UpdateResult::ReadyToRestart(path),
            Err(e) => UpdateResult::Failed(e),
        };
        let _ = tx.send(Command::UpdateInstalled(result));
        ctx.request_repaint();
    });
}

/// Replace the running process with the updated AppImage (Linux) or launch the
/// downloaded installer and exit (Windows). Call only after saving config/state
/// and dropping the tray icon.
pub fn finish_restart(path: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let err = ProcessCommand::new(path).exec();
        Err(err.to_string())
    }
    #[cfg(windows)]
    {
        ProcessCommand::new(path)
            .spawn()
            .map_err(|e| e.to_string())?;
        std::process::exit(0);
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = path;
        Err("self-update is not supported on this platform".into())
    }
}

fn curl_command() -> ProcessCommand {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // Absolute path: never pick up a `curl.exe` from the working directory.
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
        let mut cmd = ProcessCommand::new(Path::new(&root).join(r"System32\curl.exe"));
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW: no console flash
        cmd
    }
    #[cfg(not(windows))]
    {
        ProcessCommand::new("curl")
    }
}

/// Asks the OS's own `curl` (built into Windows 10+ and most Linux distros)
/// instead of bundling an HTTP + TLS stack: keeps ~2 MB out of the binary.
fn latest_release() -> Result<UpdateInfo, String> {
    let out = curl_command()
        .args([
            "--silent",
            "--show-error",
            "--fail",
            "--location",
            "--max-time",
            "10",
        ])
        .args([
            "--user-agent",
            concat!("pomolotl/", env!("CARGO_PKG_VERSION")),
        ])
        .args(["--header", "Accept: application/vnd.github+json", API_URL])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_owned());
    }
    let body: serde_json::Value = serde_json::from_slice(&out.stdout).map_err(|e| e.to_string())?;
    parse_release(&body, asset_name())
}

fn parse_release(
    body: &serde_json::Value,
    wanted_asset: Option<&str>,
) -> Result<UpdateInfo, String> {
    let tag = body["tag_name"].as_str().ok_or("no tag_name")?;
    let version = tag.trim_start_matches('v').to_owned();
    let download_url = wanted_asset.and_then(|wanted| {
        body["assets"].as_array()?.iter().find_map(|asset| {
            if asset["name"].as_str()? == wanted {
                let url = asset["browser_download_url"].as_str()?;
                url.starts_with(ALLOWED_DOWNLOAD_PREFIX)
                    .then(|| url.to_owned())
            } else {
                None
            }
        })
    });
    Ok(UpdateInfo {
        version,
        download_url,
    })
}

#[cfg(any(all(target_os = "linux", target_arch = "x86_64"), windows))]
fn download_file(url: &str, dest: &Path) -> Result<(), String> {
    if !url.starts_with(ALLOWED_DOWNLOAD_PREFIX) {
        return Err("unexpected download URL".into());
    }
    let out = curl_command()
        .args([
            "--silent",
            "--show-error",
            "--fail",
            "--location",
            "--max-time",
            "180",
            "--user-agent",
            concat!("pomolotl/", env!("CARGO_PKG_VERSION")),
            "--output",
        ])
        .arg(dest)
        .arg(url)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        let _ = std::fs::remove_file(dest);
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_owned());
    }
    Ok(())
}

#[cfg(any(all(target_os = "linux", target_arch = "x86_64"), windows))]
fn verify_magic(path: &Path, expected: &[u8]) -> Result<(), String> {
    use std::io::Read;
    let mut f = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut buf = vec![0u8; expected.len()];
    f.read_exact(&mut buf)
        .map_err(|_| "downloaded file is truncated".to_owned())?;
    if buf != expected {
        return Err("downloaded file is not a valid executable".into());
    }
    Ok(())
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn install(info: &UpdateInfo) -> Result<PathBuf, String> {
    use std::os::unix::fs::PermissionsExt;

    let url = info
        .download_url
        .as_deref()
        .ok_or("no AppImage asset in release")?;
    let target = appimage_path().ok_or("not running from an AppImage")?;
    let parent = target.parent().ok_or("invalid AppImage path")?;
    let tmp = parent.join(format!(".pomolotl-update-{}.tmp", std::process::id()));

    download_file(url, &tmp)?;
    if let Err(e) = verify_magic(&tmp, b"\x7fELF") {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    let mode = std::fs::metadata(&target)
        .map(|m| m.permissions().mode() | 0o111)
        .unwrap_or(0o755);
    if let Err(e) = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode)) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.to_string());
    }
    if let Err(e) = std::fs::rename(&tmp, &target) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.to_string());
    }
    Ok(target)
}

#[cfg(windows)]
fn install(info: &UpdateInfo) -> Result<PathBuf, String> {
    let url = info
        .download_url
        .as_deref()
        .ok_or("no Windows installer asset in release")?;
    let dest = std::env::temp_dir().join(format!("pomolotl-setup-{}.exe", info.version));
    download_file(url, &dest)?;
    if let Err(e) = verify_magic(&dest, b"MZ") {
        let _ = std::fs::remove_file(&dest);
        return Err(e);
    }
    Ok(dest)
}

#[cfg(not(any(all(target_os = "linux", target_arch = "x86_64"), windows)))]
fn install(_info: &UpdateInfo) -> Result<PathBuf, String> {
    Err("self-update is not supported on this platform".into())
}

fn parse(v: &str) -> Option<(u64, u64, u64)> {
    let mut parts = v.trim_start_matches('v').split(['.', '-', '+']);
    Some((
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
        parts.next().unwrap_or("0").parse().ok()?,
    ))
}

/// Is `latest` strictly newer than `current`? Unparseable versions are never newer.
pub fn is_newer(latest: &str, current: &str) -> bool {
    matches!((parse(latest), parse(current)), (Some(l), Some(c)) if l > c)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Hits the real GitHub API: `cargo test -- --ignored latest_release`.
    #[test]
    #[ignore]
    fn latest_release_is_reachable() {
        let info = latest_release().unwrap();
        assert!(parse(&info.version).is_some(), "{info:?}");
    }

    #[test]
    fn compares_versions() {
        assert!(is_newer("1.0.1", "1.0.0"));
        assert!(is_newer("v1.2.0", "1.1.9"));
        assert!(is_newer("2.0.0", "1.9.9"));
        assert!(!is_newer("1.0.0", "1.0.0"));
        assert!(!is_newer("0.9.0", "1.0.0"));
        assert!(!is_newer("banana", "1.0.0"));
    }

    #[test]
    fn parses_matching_release_asset() {
        let json = serde_json::json!({
            "tag_name": "v1.2.0",
            "assets": [
                {
                    "name": "pomolotl-linux-x86_64.AppImage",
                    "browser_download_url": "https://github.com/diegorezm/pomolotl/releases/download/v1.2.0/pomolotl-linux-x86_64.AppImage"
                },
                {
                    "name": "pomolotl-setup.exe",
                    "browser_download_url": "https://evil.example/pomolotl-setup.exe"
                }
            ]
        });
        let linux = parse_release(&json, Some("pomolotl-linux-x86_64.AppImage")).unwrap();
        assert_eq!(linux.version, "1.2.0");
        assert!(linux.download_url.is_some());

        // Rejects untrusted download origins.
        let bad = parse_release(&json, Some("pomolotl-setup.exe")).unwrap();
        assert_eq!(bad.download_url, None);
    }
}
