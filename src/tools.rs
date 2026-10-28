//! The external programs kit runs (Chromium, ffmpeg, ffprobe, tea, git) and the proxy.

use std::cmp::Reverse;
use std::env;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use crate::project::home;

/// A program kit found, and where its path came from.
pub struct Found {
    pub path: PathBuf,
    pub source: String,
}

/// Executables inside a Playwright build directory, by platform and build age.
const SHELL_BINARIES: &[&str] = &[
    "chrome-headless-shell-linux64/chrome-headless-shell",
    "chrome-headless-shell-mac-arm64/chrome-headless-shell",
    "chrome-headless-shell-mac-x64/chrome-headless-shell",
    "chrome-linux/headless_shell",
    "chrome-mac/headless_shell",
];
const CHROMIUM_BINARIES: &[&str] = &[
    "chrome-linux64/chrome",
    "chrome-linux/chrome",
    "chrome-mac-arm64/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing",
    "chrome-mac-x64/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing",
    "chrome-mac/Chromium.app/Contents/MacOS/Chromium",
];
const SYSTEM_APPS: &[&str] = &[
    "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
    "/Applications/Chromium.app/Contents/MacOS/Chromium",
];
const SYSTEM_NAMES: &[&str] =
    &["google-chrome", "google-chrome-stable", "chromium", "chromium-browser"];

/// Chromium from `KIT_CHROMIUM`, else the newest Playwright build (the headless shell before
/// the full browser), else the system Chrome.
pub fn chromium() -> Result<Found, String> {
    if let Some(path) = env::var_os("KIT_CHROMIUM").filter(|path| !path.is_empty()) {
        let path = PathBuf::from(path);
        if !is_executable(&path) {
            return Err(format!("KIT_CHROMIUM={} is not an executable file", path.display()));
        }
        return Ok(Found { path, source: "KIT_CHROMIUM".into() });
    }
    if let Some(found) = playwright_chromium() {
        return Ok(found);
    }
    let system = SYSTEM_APPS.iter().map(PathBuf::from).find(|path| is_executable(path));
    system
        .or_else(|| SYSTEM_NAMES.iter().find_map(|name| on_path(name)))
        .map(|path| Found { path, source: "system".into() })
        .ok_or_else(|| {
            "no Chromium: run `npx playwright install chromium` or set KIT_CHROMIUM".into()
        })
}

fn playwright_chromium() -> Option<Found> {
    let cache = match env::var_os("PLAYWRIGHT_BROWSERS_PATH").filter(|dir| !dir.is_empty()) {
        Some(dir) if dir != "0" => PathBuf::from(dir),
        _ if cfg!(target_os = "macos") => home().ok()?.join("Library/Caches/ms-playwright"),
        _ => home().ok()?.join(".cache/ms-playwright"),
    };
    let entries: Vec<_> = fs::read_dir(&cache).ok()?.flatten().collect();
    for (prefix, binaries) in
        [("chromium_headless_shell-", SHELL_BINARIES), ("chromium-", CHROMIUM_BINARIES)]
    {
        let mut builds: Vec<(u32, PathBuf)> = entries
            .iter()
            .filter_map(|entry| {
                let build = entry.file_name().to_str()?.strip_prefix(prefix)?.parse().ok()?;
                let dir = entry.path();
                dir.join("INSTALLATION_COMPLETE").exists().then_some((build, dir))
            })
            .collect();
        builds.sort_by_key(|(build, _)| Reverse(*build));
        for (build, dir) in builds {
            if let Some(path) =
                binaries.iter().map(|binary| dir.join(binary)).find(|path| is_executable(path))
            {
                return Some(Found { path, source: format!("Playwright {prefix}{build}") });
            }
        }
    }
    None
}

pub fn on_path(name: &str) -> Option<PathBuf> {
    env::split_paths(&env::var_os("PATH")?)
        .map(|dir| dir.join(name))
        .find(|path| is_executable(path))
}

fn is_executable(path: &Path) -> bool {
    path.metadata().is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

/// The version number a program prints for `arg`, such as `--version`; None after 5 seconds.
pub fn version(path: &Path, arg: &str) -> Option<String> {
    let mut command = Command::new(path);
    command.arg(arg).stdin(Stdio::null()).stderr(Stdio::null());
    let (send, receive) = mpsc::channel();
    thread::spawn(move || send.send(command.output()));
    let output = receive.recv_timeout(Duration::from_secs(5)).ok()?.ok()?;
    let text = strip_ansi(&String::from_utf8_lossy(&output.stdout));
    let line = text.lines().next()?;
    line.split_whitespace()
        .find(|word| word.starts_with(|c: char| c.is_ascii_digit()) && word.contains('.'))
        .map(str::to_owned)
}

fn strip_ansi(text: &str) -> String {
    let mut plain = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            // Skip a CSI sequence up to its final letter.
            chars.by_ref().find(|c| c.is_ascii_alphabetic());
        } else {
            plain.push(c);
        }
    }
    plain
}

/// The proxy for HTTPS traffic and the variable it came from.
pub fn proxy() -> Option<(String, &'static str)> {
    ["HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy", "HTTP_PROXY", "http_proxy"]
        .into_iter()
        .find_map(|name| {
            env::var(name).ok().filter(|value| !value.is_empty()).map(|value| (value, name))
        })
}

pub fn no_proxy() -> Option<String> {
    ["NO_PROXY", "no_proxy"]
        .into_iter()
        .find_map(|name| env::var(name).ok().filter(|value| !value.is_empty()))
}
