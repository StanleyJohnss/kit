//! The external programs kit runs (Chromium, WebKit, ffmpeg, ffprobe, tea, git) and the proxy.

use std::cmp::Reverse;
use std::env;
use std::ffi::OsString;
use std::fs;
use std::io::Read;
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

pub const MAC: bool = cfg!(target_os = "macos");

/// Executables inside a Playwright build directory, newest layout first.
const SHELL_BINARIES: &[&str] = if MAC {
    &[
        "chrome-headless-shell-mac-arm64/chrome-headless-shell",
        "chrome-headless-shell-mac-x64/chrome-headless-shell",
        "chrome-mac/headless_shell",
    ]
} else {
    &["chrome-headless-shell-linux64/chrome-headless-shell", "chrome-linux/headless_shell"]
};
const CHROMIUM_BINARIES: &[&str] = if MAC {
    &[
        "chrome-mac-arm64/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing",
        "chrome-mac-x64/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing",
        "chrome-mac/Chromium.app/Contents/MacOS/Chromium",
    ]
} else {
    &["chrome-linux64/chrome", "chrome-linux/chrome"]
};
const SYSTEM_APPS: &[&str] = if MAC {
    &[
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        "/Applications/Chromium.app/Contents/MacOS/Chromium",
    ]
} else {
    &[]
};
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
    let app = SYSTEM_APPS.iter().map(PathBuf::from).find(|path| is_executable(path));
    app.or_else(|| SYSTEM_NAMES.iter().find_map(|name| on_path(name)))
        .map(|path| Found { path, source: "system".into() })
        .ok_or_else(|| {
            "no Chromium: run `npx playwright install chromium` or set KIT_CHROMIUM".into()
        })
}

/// `KIT_WEBKIT` when it is set and not empty: the user asks for that WebKit.
pub fn webkit_asked() -> Option<std::ffi::OsString> {
    env::var_os("KIT_WEBKIT").filter(|path| !path.is_empty())
}

/// WebKit from `KIT_WEBKIT`, else the newest Playwright build. The path is the build's
/// `pw_run.sh`, which sets up the libraries and starts the browser.
pub fn webkit() -> Result<Found, String> {
    if let Some(path) = webkit_asked() {
        let path = PathBuf::from(path);
        if !is_executable(&path) {
            return Err(format!("KIT_WEBKIT={} is not an executable file", path.display()));
        }
        return Ok(Found { path, source: "KIT_WEBKIT".into() });
    }
    playwright_build("webkit-", &["pw_run.sh"])
        .ok_or_else(|| "no WebKit: run `npx playwright install webkit` or set KIT_WEBKIT".into())
}

/// The build number of a WebKit `pw_run.sh` from its directory's name, `webkit-<build>`, after
/// symlinks are resolved. Running the script would start a browser.
pub fn webkit_build(path: &Path) -> Option<String> {
    let path = path.canonicalize().ok()?;
    let dir = path.parent()?.file_name()?.to_str()?;
    let build: u32 = dir.strip_prefix("webkit-")?.parse().ok()?;
    Some(build.to_string())
}

/// The Playwright browser cache: `PLAYWRIGHT_BROWSERS_PATH`, else the platform's default.
fn playwright_cache() -> Option<PathBuf> {
    match env::var_os("PLAYWRIGHT_BROWSERS_PATH").filter(|dir| !dir.is_empty()) {
        Some(dir) if dir != "0" => Some(PathBuf::from(dir)),
        _ if MAC => Some(home().ok()?.join("Library/Caches/ms-playwright")),
        _ => Some(home().ok()?.join(".cache/ms-playwright")),
    }
}

fn playwright_chromium() -> Option<Found> {
    [("chromium_headless_shell-", SHELL_BINARIES), ("chromium-", CHROMIUM_BINARIES)]
        .into_iter()
        .find_map(|(prefix, binaries)| playwright_build(prefix, binaries))
}

/// The first executable of `binaries` in the newest complete `<prefix><build>` directory of the
/// Playwright cache that has one.
fn playwright_build(prefix: &str, binaries: &[&str]) -> Option<Found> {
    let mut builds: Vec<(u32, PathBuf)> = fs::read_dir(playwright_cache()?)
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let build = entry.file_name().to_str()?.strip_prefix(prefix)?.parse().ok()?;
            let dir = entry.path();
            dir.join("INSTALLATION_COMPLETE").exists().then_some((build, dir))
        })
        .collect();
    builds.sort_by_key(|(build, _)| Reverse(*build));
    builds.into_iter().find_map(|(build, dir)| {
        let path =
            binaries.iter().map(|binary| dir.join(binary)).find(|path| is_executable(path))?;
        Some(Found { path, source: format!("Playwright {prefix}{build}") })
    })
}

/// `path` as an ffmpeg URL, so that a name starting with `-` or holding a colon stays a file.
pub fn ffmpeg_url(path: &Path) -> OsString {
    let mut url = OsString::from("file:");
    url.push(path);
    url
}

pub fn on_path(name: &str) -> Option<PathBuf> {
    env::split_paths(&env::var_os("PATH")?)
        .map(|dir| dir.join(name))
        .find(|path| is_executable(path))
}

pub fn is_executable(path: &Path) -> bool {
    path.metadata().is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

/// The first line of `text` that holds more than blanks, trimmed: the line `kit doctor` and the
/// version checks read a version from.
pub fn first_line(text: &str) -> &str {
    text.lines().map(str::trim).find(|line| !line.is_empty()).unwrap_or("")
}

/// The version word in `first_line(text)`, without trailing punctuation (`29.9.2` in `Docker
/// version 29.9.2, build 1234`): the word after a `version` token when there is one, such as
/// `2.39.5` in `git version 2.39.5 (Apple Git-154)`, `development` in tea's `Version:
/// development golang: 1.26.5` or `N-118000-g1234` in a git-master ffmpeg's; else the first
/// word before any `Copyright` that starts with a digit, such as `18beta1` in `psql
/// (PostgreSQL) 18beta1`, skipping one whose digits run into a `-`, a range such as
/// `2000-2026`. `kit doctor` prints it and the version checks read it, so both find the same
/// word.
fn version_word(text: &str) -> Option<&str> {
    let words: Vec<&str> = first_line(text).split_whitespace().collect();
    let token = |word: &str| word.trim_end_matches([':', ',']).eq_ignore_ascii_case("version");
    if let Some(word) =
        words.windows(2).find(|pair| token(pair[0])).and_then(|pair| trimmed(pair[1]))
    {
        return Some(word);
    }
    words
        .into_iter()
        .take_while(|word| !word.eq_ignore_ascii_case("copyright"))
        .find(|word| {
            let rest = word.trim_start_matches(|c: char| c.is_ascii_digit());
            rest.len() < word.len() && !rest.starts_with('-')
        })
        .and_then(trimmed)
}

/// `word` without trailing punctuation, None when nothing is left.
fn trimmed(word: &str) -> Option<&str> {
    Some(word.trim_end_matches(|c: char| !c.is_alphanumeric())).filter(|word| !word.is_empty())
}

/// The major and minor version in `text`'s version word, the minor 0 when it has none: `git
/// version 2.39.5 (Apple Git-154)` gives (2, 39), `psql (PostgreSQL) 18beta1` (18, 0).
pub fn major_minor(text: &str) -> Option<(u32, u32)> {
    let mut parts = version_word(text)?
        .split('.')
        .map(|part| part.chars().take_while(char::is_ascii_digit).collect::<String>())
        .map_while(|digits| digits.parse::<u32>().ok());
    let major = parts.next()?;
    Some((major, parts.next().unwrap_or(0)))
}

/// The version word in the first line, not blank, a program prints for `arg` (`--version`). A
/// program still running after 5 seconds is killed, with anything it started, and gives None.
pub fn version(path: &Path, arg: &str) -> Option<String> {
    let mut command = Command::new(path);
    command.arg(arg).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    let mut child = crate::process::own_group(&mut command).spawn().ok()?;
    let mut stdout = child.stdout.take()?;
    let (send, receive) = mpsc::channel();
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stdout.read_to_end(&mut bytes);
        let _ = send.send(bytes);
    });
    let bytes = receive.recv_timeout(Duration::from_secs(5));
    // End the whole group before reaping the leader: until then its pid, which is the group id,
    // cannot be reused by an unrelated process.
    // SAFETY: kill takes plain integers and touches no memory of ours.
    unsafe { libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL) };
    let _ = child.wait();
    let text = strip_ansi(&String::from_utf8_lossy(&bytes.ok()?));
    version_word(&text).map(str::to_owned)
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

/// The proxy for HTTPS traffic and the variable it came from, looked up in curl's order.
pub fn proxy() -> Option<(String, &'static str)> {
    ["https_proxy", "HTTPS_PROXY", "all_proxy", "ALL_PROXY"].into_iter().find_map(|name| {
        env::var(name).ok().filter(|value| !value.is_empty()).map(|value| (value, name))
    })
}

/// A proxy URL without the user name and password: Chromium cannot log in with them, and they
/// would show in `ps` and in kit's output.
pub struct ProxyUrl {
    pub scheme: String,
    /// The host and the port, if the URL gives one.
    pub host: String,
    /// Whether the URL carried a user name or a password.
    pub login: bool,
}

/// Parses a proxy variable; a value without a scheme is an HTTP proxy, as in curl.
pub fn proxy_url(value: &str) -> Option<ProxyUrl> {
    let (scheme, rest) = value.split_once("://").unwrap_or(("http", value));
    let parse = |rest: &str| {
        let url = url::Url::parse(&format!("{scheme}://{rest}")).ok()?;
        let host = url.host_str().filter(|host| !host.is_empty())?;
        Some(ProxyUrl {
            scheme: url.scheme().to_owned(),
            host: url.port().map_or_else(|| host.to_owned(), |port| format!("{host}:{port}")),
            login: !url.username().is_empty() || url.password().is_some(),
        })
    };
    // A URL parser reads the login from the authority only, so an `@` in a path or a query
    // stays there. A raw password may hold a `/` or other characters a URL refuses; then the
    // login ends at the last `@`, since a host has none.
    parse(rest).or_else(|| {
        let (_, host) = rest.rsplit_once('@')?;
        parse(host).map(|proxy| ProxyUrl { login: true, ..proxy })
    })
}

pub fn no_proxy() -> Option<String> {
    ["no_proxy", "NO_PROXY"]
        .into_iter()
        .find_map(|name| env::var(name).ok().filter(|value| !value.is_empty()))
}
