//! `--auth FILE`: a signed-in session for the browser tabs of `kit shot`, `kit probe` and
//! `kit site check`. Each tab gets the file's cookies before its first page, and its
//! localStorage items before the scripts of the first document of their origin it shows.
//! Session files hold secrets: no type here derives Debug, and every message names a file, a
//! line or an index, never a cookie's name or value.

use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Result, anyhow};
use base64::Engine as _;
use serde_json::{Map, Value};

use super::{
    Cookie, Engine, HTTP_ONLY_PREFIXES, SECURE_PREFIXES, cookie_problem, host_cookie, loopback,
    prefixed,
};
use crate::output::usage;

/// `--auth FILE` (also taken as `--cookies` and `--storage-state`) and `--http-auth FILE`.
#[derive(clap::Args, Clone, Default)]
pub struct Flag {
    /// Open the pages signed in: a session file of cookies, a JSON object of names and values,
    /// Playwright's storage state or a Netscape cookie file (curl -c), kept where git ignores it
    #[arg(long, value_name = "FILE", alias = "cookies", alias = "storage-state")]
    pub auth: Option<PathBuf>,
    /// HTTP basic authentication credentials for the target origin(s): a mode-0600 file holding
    /// a single `user:password` line, kept where git ignores it
    #[arg(long, value_name = "FILE")]
    pub http_auth: Option<PathBuf>,
}

/// HTTP basic authentication credentials read from `--http-auth FILE`, bound to the run's targets.
/// Neither this type nor its errors ever print the username, password, or encoded header value.
pub struct HttpAuth {
    /// The file as given, for messages.
    file: String,
    username: String,
    password: String,
    /// Pre-encoded `Basic <base64(user:password)>` header value.
    header: String,
    /// Normalized origins of the run's browsed targets (path `/`, no query/fragment/userinfo).
    targets: Vec<url::Url>,
}

/// Reads `--http-auth FILE`, or None without it. Refuses files git does not ignore inside a
/// repository, non-regular files, permissions wider than 0600/0400, and malformed content
/// (all exit 2, or 3 when git is missing), never quoting credentials in errors.
pub fn read_http_auth(flag: &Flag) -> Result<Option<HttpAuth>> {
    let Some(path) = &flag.http_auth else { return Ok(None) };
    if path
        .to_str()
        .and_then(|text| text.split_once(':'))
        .is_some_and(|(before, _)| !before.contains('/'))
        && !path.exists()
    {
        return Err(usage(
            "--http-auth takes a mode-0600 file path holding user:password, not inline credentials",
        ));
    }
    let file = path.display().to_string();
    let fail = |what: &str| usage(format!("--http-auth {file}: {what}"));
    ignored(path).map_err(|why| why.fail(format!("--http-auth {file}: {why}")))?;
    let mut opened = std::fs::File::open(path).map_err(|error| fail(&error.to_string()))?;
    let meta = opened.metadata().map_err(|error| fail(&error.to_string()))?;
    if !meta.is_file() {
        return Err(fail("not a regular file"));
    }
    let mode = meta.permissions().mode() & 0o7777;
    if !matches!(mode, 0o600 | 0o400) {
        return Err(fail(&format!("mode {mode:04o} is too open; set it to 0600 (chmod 600)")));
    }
    let mut text = String::new();
    opened.read_to_string(&mut text).map_err(|error| fail(&error.to_string()))?;
    let (username, password) = parse_http_auth(&text).map_err(fail)?;
    let encoded =
        base64::engine::general_purpose::STANDARD.encode(format!("{username}:{password}"));
    Ok(Some(HttpAuth {
        file,
        username,
        password,
        header: format!("Basic {encoded}"),
        targets: Vec::new(),
    }))
}

/// Parses a single `user:password` line (splitting at the first `:`, stripping one trailing
/// `\r\n` or `\n`). Errors are static strings and never echo any part of the file.
fn parse_http_auth(text: &str) -> Result<(String, String), &'static str> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let line = text.strip_suffix("\r\n").or_else(|| text.strip_suffix('\n')).unwrap_or(text);
    if line.contains(['\r', '\n']) {
        return Err("expected a single user:password line");
    }
    if line.contains('\0') {
        return Err("credentials must not contain NUL bytes");
    }
    let Some((username, password)) = line.split_once(':') else {
        return Err("expected user:password");
    };
    if username.is_empty() {
        return Err("username must not be empty");
    }
    if username.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err("username must not contain control characters");
    }
    if password.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err("password must not contain control characters");
    }
    Ok((username.to_owned(), password.to_owned()))
}

impl HttpAuth {
    /// Binds the credentials to the origins of `targets`. Any target that is not http or https
    /// exits 2.
    pub fn bind<'a>(&mut self, targets: impl IntoIterator<Item = &'a str>) -> Result<()> {
        self.targets.clear();
        for target in targets {
            let url = url::Url::parse(target).ok();
            let url = url.filter(|url| matches!(url.scheme(), "http" | "https"));
            let Some(mut url) = url else {
                let file = &self.file;
                return Err(usage(format!(
                    "--http-auth {file}: {target}: HTTP authentication needs an http or https page"
                )));
            };
            url.set_path("/");
            url.set_query(None);
            url.set_fragment(None);
            let _ = url.set_username("");
            let _ = url.set_password(None);
            if !self.targets.contains(&url) {
                self.targets.push(url);
            }
        }
        Ok(())
    }

    pub fn ready(self) -> Arc<HttpAuth> {
        Arc::new(self)
    }

    /// Whether credentials may be sent to `url`: exact target origin, or the same host and port
    /// upgraded from http to https. Never foreign hosts, different ports, or https-to-http.
    pub fn allows_url(&self, url: &url::Url) -> bool {
        if !matches!(url.scheme(), "http" | "https") {
            return false;
        }
        self.targets.iter().any(|target| {
            url.origin() == target.origin()
                || upgraded_https(target).is_some_and(|upgraded| url.origin() == upgraded.origin())
        })
    }

    pub fn allows(&self, url: &str) -> bool {
        url::Url::parse(url).is_ok_and(|url| self.allows_url(&url))
    }

    /// Origin patterns (`scheme://host[:port]/*`) for Chromium `Fetch.enable` when no routes are
    /// active, including http-to-https upgrades of http targets.
    pub(crate) fn patterns(&self) -> Vec<String> {
        let mut patterns = Vec::new();
        for target in &self.targets {
            let pattern = format!("{}/*", target.origin().ascii_serialization());
            if !patterns.contains(&pattern) {
                patterns.push(pattern);
            }
            if let Some(upgraded) = upgraded_https(target) {
                let pattern = format!("{}/*", upgraded.origin().ascii_serialization());
                if !patterns.contains(&pattern) {
                    patterns.push(pattern);
                }
            }
        }
        patterns
    }

    pub(crate) fn username(&self) -> &str {
        &self.username
    }

    pub(crate) fn password(&self) -> &str {
        &self.password
    }

    pub(crate) fn header(&self) -> &str {
        &self.header
    }
}

/// The `https` upgrade of an `http` target origin, using `Url::set_scheme` so `allows_url` and
/// `patterns` agree on default and explicit ports (including `http://host:443/` -> `https://host/`).
fn upgraded_https(target: &url::Url) -> Option<url::Url> {
    if target.scheme() != "http" {
        return None;
    }
    let mut upgraded = target.clone();
    upgraded.set_scheme("https").ok()?;
    Some(upgraded)
}

/// Cookie metadata for reporting: name and security flags only, structurally omitting the value.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct CookieInfo {
    pub name: String,
    pub domain: String,
    pub host_only: bool,
    pub path: String,
    pub secure: bool,
    pub http_only: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub same_site: Option<&'static str>,
    pub session: bool,
}

impl CookieInfo {
    /// One-line summary of the cookie's name and security flags (never its value).
    pub fn line(&self) -> String {
        let mut flags = Vec::new();
        if self.secure {
            flags.push("Secure".to_owned());
        }
        if self.http_only {
            flags.push("HttpOnly".to_owned());
        }
        if let Some(same_site) = self.same_site {
            flags.push(format!("SameSite={same_site}"));
        }
        flags.push(format!("path={}", self.path));
        flags.push(format!("domain={}", self.domain));
        if self.host_only {
            flags.push("host-only".to_owned());
        }
        format!("{} ({})", self.name, flags.join(", "))
    }
}

/// Extracts cookie names and security flags for `hosts` from a browser's cookie list, never
/// reading or storing any cookie value. Sorted deterministically by `(name, domain, path)`.
pub fn cookie_flags(cookies: &Value, engine: Engine, hosts: &[String]) -> Result<Vec<CookieInfo>> {
    let Some(cookies) = cookies.as_array() else {
        return Err(anyhow!("{} listed no cookies", engine.name()));
    };
    if hosts.is_empty() {
        return Ok(Vec::new());
    }
    let sessions = || hosts.iter().map(String::as_str);
    let mut kept: Vec<(CookieInfo, bool)> = Vec::new();
    for (index, cookie) in cookies.iter().enumerate() {
        let text = |key: &str| cookie.get(key).and_then(Value::as_str).map(str::to_owned);
        let flag = |key: &str| cookie.get(key).and_then(Value::as_bool).unwrap_or(false);
        let (Some(name), Some(domain)) = (text("name"), text("domain")) else {
            return Err(anyhow!(
                "{} listed cookie {index} without a name or domain",
                engine.name()
            ));
        };
        let key = cookie.get("partitionKey").filter(|key| !key.is_null());
        let own = key.is_none_or(|key| {
            let site = key.as_str().or_else(|| key["topLevelSite"].as_str());
            let site = site.and_then(|site| url::Url::parse(site).ok());
            key["hasCrossSiteAncestor"].as_bool() != Some(true)
                && site.is_some_and(|site| {
                    site.host_str().is_some_and(|site| sessions().any(|own| own_site(own, site)))
                })
        });
        let sent = Auth::sends_to(sessions(), &domain);
        if !own || flag("partitionKeyOpaque") || !sent {
            continue;
        }
        let secure = flag("secure");
        let same_site = match cookie.get("sameSite").and_then(Value::as_str) {
            Some("Strict") => Some("Strict"),
            Some("None") if secure => Some("None"),
            Some("Lax") => Some("Lax"),
            _ => None,
        };
        let expires =
            cookie.get("expires").and_then(Value::as_f64).filter(|expires| *expires > 0.0);
        let info = CookieInfo {
            host_only: !domain.starts_with('.'),
            name,
            domain,
            path: text("path").unwrap_or_else(|| "/".into()),
            secure,
            http_only: flag("httpOnly"),
            same_site,
            session: flag("session") || expires.is_none(),
        };
        let same = |(other, _): &(CookieInfo, bool)| {
            (&other.name, &other.domain, &other.path) == (&info.name, &info.domain, &info.path)
        };
        match kept.iter().position(same) {
            Some(at) if kept[at].1 && key.is_none() => kept[at] = (info, false),
            Some(_) => {}
            None => kept.push((info, key.is_some())),
        }
    }
    let mut infos: Vec<CookieInfo> = kept.into_iter().map(|(info, _)| info).collect();
    infos.sort_by(|a, b| (&a.name, &a.domain, &a.path).cmp(&(&b.name, &b.domain, &b.path)));
    Ok(infos)
}

/// A cookie that names its own domain: Playwright's or Netscape's.
struct Stored {
    name: String,
    value: String,
    domain: String,
    path: String,
    expires: Option<f64>,
    http_only: bool,
    secure: bool,
    same_site: Option<&'static str>,
}

impl Stored {
    /// Whether the browser sends the cookie to `host`: a domain with a leading dot covers its
    /// subdomains, one without it is host-only, as both engines set it.
    fn on(&self, host: &str) -> bool {
        let Some(domain) = self.domain.strip_prefix('.') else {
            return host.eq_ignore_ascii_case(&self.domain);
        };
        domain_match(&host.to_ascii_lowercase(), &domain.to_ascii_lowercase())
    }
}

/// Whether `host` is `domain` or a host under it, both in lower case: the browser's domain
/// match. `strip_suffix` works on whole characters, so a non-ASCII name splits none.
fn domain_match(host: &str, domain: &str) -> bool {
    host.strip_suffix(domain).is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
}

/// localStorage items, name and value, by origin.
type Storage = Vec<(String, Vec<(String, String)>)>;

/// A session file's cookies and localStorage items, bound to the run's targets.
pub struct Auth {
    /// The file as given, for messages.
    file: String,
    /// Playwright's and Netscape's cookies.
    stored: Vec<Stored>,
    /// The cookies of a `{name: value}` file, set host-only on each target's host.
    plain: Vec<(String, String)>,
    /// The origins of the run's browsed targets, as URLs with the path `/`.
    targets: Vec<url::Url>,
    /// The hosts the run's steps open besides the targets'.
    opened: Vec<String>,
    /// The origins of the pages the run's steps open, ports included.
    opened_origins: Vec<String>,
    /// localStorage items, each origin's.
    storage: Storage,
}

/// The session of `--auth`, or None without it; the formats are told apart by content. A file
/// git does not ignore inside a repository, or a malformed one, exits 2; expired cookies are
/// dropped with a warning that counts them.
pub fn read(flag: &Flag) -> Result<Option<Auth>> {
    let Some(path) = &flag.auth else { return Ok(None) };
    let file = path.display().to_string();
    let fail = |what: &str| usage(format!("--auth {file}: {what}"));
    ignored(path).map_err(|why| why.fail(format!("--auth {file}: {why}")))?;
    let text = std::fs::read_to_string(path).map_err(|error| fail(&error.to_string()))?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let mut auth = Auth {
        file: file.clone(),
        stored: Vec::new(),
        plain: Vec::new(),
        targets: Vec::new(),
        opened: Vec::new(),
        opened_origins: Vec::new(),
        storage: Vec::new(),
    };
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs_f64();
    let mut expired = 0;
    let mut keep = |cookie: Stored, at: &str| -> Result<(), String> {
        check(&cookie, at)?;
        match cookie.expires {
            Some(expires) if expires <= now => expired += 1,
            _ => auth.stored.push(cookie),
        }
        Ok(())
    };
    let trimmed = text.trim_start();
    if trimmed.starts_with('{') || trimmed.starts_with('[') {
        // serde_json's syntax errors name a place, never the text there.
        let value: Value = serde_json::from_str(text).map_err(|error| {
            fail(&format!("line {} column {}: not valid JSON", error.line(), error.column()))
        })?;
        let Value::Object(object) = value else {
            return Err(fail(
                "expected a JSON object, of cookie names and values or Playwright's storage state",
            ));
        };
        let playwright =
            ["cookies", "origins"].iter().any(|key| object.get(*key).is_some_and(Value::is_array));
        if playwright {
            auth.storage = storage_state(&object, &mut keep).map_err(|what| fail(&what))?;
        } else {
            for (name, value) in object {
                // A key may hold a value, and serde_json sorts the keys, so no position either.
                let Value::String(value) = value else {
                    return Err(fail("one of its keys: the value must be a string"));
                };
                if let Some(problem) = cookie_problem(&name, &value) {
                    return Err(fail(&format!("one of its keys: {problem}")));
                }
                auth.plain.push((name, value));
            }
        }
    } else {
        netscape(text, &mut keep).map_err(|what| fail(&what))?;
    }
    let items = auth.storage.iter().map(|(_, items)| items.len()).sum::<usize>();
    if auth.stored.len() + auth.plain.len() + items + expired == 0 {
        return Err(fail("holds no cookies or localStorage items"));
    }
    if expired > 0 {
        let s = if expired == 1 { "" } else { "s" };
        eprintln!("kit: warning: --auth {file}: dropped {expired} expired cookie{s}");
    }
    Ok(Some(auth))
}

/// Why `ignored` refused a file: git does not ignore it or cannot be asked (exit 2), or git is
/// missing (exit 3). Its text says which.
pub(crate) struct Unasked {
    missing: bool,
    why: String,
}

impl std::fmt::Display for Unasked {
    fn fmt(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
        formatter.write_str(&self.why)
    }
}

impl Unasked {
    fn cannot(why: impl std::fmt::Display) -> Unasked {
        let why = format!("kit cannot ask git whether it ignores the file: {why}");
        Unasked { missing: false, why }
    }

    /// `message`, which should hold the refusal's text, as an error that exits 2, or 3 when
    /// git is missing.
    pub(crate) fn fail(&self, message: String) -> anyhow::Error {
        match self.missing {
            true => crate::output::missing(message),
            false => usage(message),
        }
    }
}

/// Refuses a file in a git repository that git does not ignore, which a commit would publish.
/// Only git's "not a git repository (or any of the parent directories)" lets a file through
/// unasked; any other failure is refused, since kit cannot ask git.
pub(crate) fn ignored(path: &Path) -> Result<(), Unasked> {
    let path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else { return Ok(()) };
    ignored_in(dir, name.to_str())
}

/// `ignored` for the file `name` in `dir`, which need not exist yet. Inside a repository, a
/// name git cannot be asked about (None: not UTF-8) is refused too.
fn ignored_in(dir: &Path, name: Option<&str>) -> Result<(), Unasked> {
    let dir = if dir.as_os_str().is_empty() { Path::new(".") } else { dir };
    let toplevel = git(dir, &["rev-parse", "--show-toplevel"])?;
    if !toplevel.status.success() {
        let said = String::from_utf8_lossy(&toplevel.stderr);
        // A .git that names a missing repository says "not a git repository: PATH".
        let outside = "not a git repository (or any of the parent directories)";
        return match said.contains(outside) {
            true => Ok(()),
            false => Err(Unasked::cannot(said.trim())),
        };
    }
    let Some(name) = name else { return Err(Unasked::cannot("its name is not UTF-8")) };
    // `./` keeps a name that starts with `:` from reading as pathspec magic.
    match git(dir, &["check-ignore", "-q", "--", &format!("./{name}")])?.status.code() {
        Some(0) => Ok(()),
        Some(1) => Err(Unasked {
            missing: false,
            why: "inside a git repository that does not ignore it; keep session files where \
                  git ignores them, such as runtime/ or the job's tmp folder"
                .into(),
        }),
        _ => Err(Unasked::cannot("git check-ignore failed")),
    }
}

/// git's answer in `dir` about the repository `dir` is in, as `project::git_here` asks.
fn git(dir: &Path, args: &[&str]) -> Result<std::process::Output, Unasked> {
    let output = crate::project::git_here(dir).args(args).output();
    output.map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound => {
            Unasked { missing: true, why: "git is not installed".into() }
        }
        _ => Unasked::cannot(format!("git: {error}")),
    })
}

/// Refuses what the browser would refuse or never send: names and values as `cookie_problem`
/// says, Chromium's name prefixes (`__Secure-` and `__Http-` need Secure, `__Http-` and
/// `__Host-Http-` HttpOnly, `__Host-` Secure, the path `/` and no subdomains), SameSite=None
/// without Secure, a path that does not start with `/`. `at` names the cookie's place.
fn check(cookie: &Stored, at: &str) -> Result<(), String> {
    let name = &cookie.name;
    if let Some(problem) = cookie_problem(name, &cookie.value) {
        return Err(format!("{at}: {problem}"));
    }
    let host = prefixed(name, &["__Host-"]);
    if !cookie.secure && prefixed(name, &SECURE_PREFIXES) {
        return Err(format!("{at}: the name's prefix needs secure"));
    }
    if !cookie.http_only && prefixed(name, &HTTP_ONLY_PREFIXES) {
        return Err(format!("{at}: the name's prefix needs httpOnly"));
    }
    if host && (cookie.path != "/" || cookie.domain.starts_with('.')) {
        return Err(format!("{at}: __Host- needs the path / and a domain without a leading dot"));
    }
    if !cookie.secure && cookie.same_site == Some("None") {
        return Err(format!("{at}: SameSite None needs secure"));
    }
    if !cookie.path.starts_with('/') {
        return Err(format!("{at}: the path must start with /"));
    }
    if cookie.domain.trim_start_matches('.').is_empty() {
        return Err(format!("{at}: no domain"));
    }
    Ok(())
}

/// Playwright's storage state: `cookies` with name, value, domain, path, expires (-1 for a
/// session cookie), httpOnly, secure and sameSite, and `origins` with their `localStorage`.
fn storage_state(
    object: &Map<String, Value>,
    keep: &mut impl FnMut(Stored, &str) -> Result<(), String>,
) -> Result<Storage, String> {
    for (index, cookie) in list(object, "cookies")?.iter().enumerate() {
        let at = format!("cookies[{index}]");
        let Value::Object(cookie) = cookie else { return Err(format!("{at}: expected an object")) };
        let name = text(cookie, "name", &at)?.ok_or(format!("{at}.name: missing"))?;
        let value = text(cookie, "value", &at)?.ok_or(format!("{at}.value: missing"))?;
        let flag = |key| match cookie.get(key) {
            None | Some(Value::Null) => Ok(false),
            Some(Value::Bool(flag)) => Ok(*flag),
            Some(_) => Err(format!("{at}.{key}: expected true or false")),
        };
        let expires = match cookie.get("expires") {
            None | Some(Value::Null) => None,
            Some(Value::Number(number)) => number.as_f64().filter(|expires| *expires > 0.0),
            Some(_) => return Err(format!("{at}.expires: expected a number")),
        };
        let same_site = match text(cookie, "sameSite", &at)?.as_deref() {
            None => None,
            Some("Strict") => Some("Strict"),
            Some("Lax") => Some("Lax"),
            Some("None") => Some("None"),
            Some(_) => return Err(format!("{at}.sameSite: expected Strict, Lax or None")),
        };
        let stored = Stored {
            domain: text(cookie, "domain", &at)?.ok_or(format!("{at}.domain: missing"))?,
            path: text(cookie, "path", &at)?.unwrap_or_else(|| "/".into()),
            http_only: flag("httpOnly")?,
            secure: flag("secure")?,
            name,
            value,
            expires,
            same_site,
        };
        keep(stored, &at)?;
    }
    let mut storage = Vec::new();
    for (index, origin) in list(object, "origins")?.iter().enumerate() {
        let at = format!("origins[{index}]");
        let Value::Object(origin) = origin else { return Err(format!("{at}: expected an object")) };
        let url = text(origin, "origin", &at)?.ok_or(format!("{at}.origin: missing"))?;
        let url = url::Url::parse(&url).ok().filter(|url| matches!(url.scheme(), "http" | "https"));
        let url = url.ok_or(format!("{at}.origin: expected an http or https origin"))?;
        let mut items = Vec::new();
        for (index, item) in list(origin, "localStorage")?.iter().enumerate() {
            let at = format!("{at}.localStorage[{index}]");
            let Value::Object(item) = item else { return Err(format!("{at}: expected an object")) };
            let name = text(item, "name", &at)?.ok_or(format!("{at}.name: missing"))?;
            let value = text(item, "value", &at)?.ok_or(format!("{at}.value: missing"))?;
            items.push((name, value));
        }
        // Entries of one origin merge, a later item winning.
        let origin = url.origin().ascii_serialization();
        let index = match storage.iter().position(|(stored, _)| *stored == origin) {
            Some(index) => index,
            None => {
                storage.push((origin, Vec::new()));
                storage.len() - 1
            }
        };
        for (name, value) in items {
            let merged = &mut storage[index].1;
            merged.retain(|(stored, _)| *stored != name);
            merged.push((name, value));
        }
    }
    Ok(storage)
}

/// The array at `key`, empty when it is missing.
fn list<'a>(object: &'a Map<String, Value>, key: &str) -> Result<&'a [Value], String> {
    match object.get(key) {
        None | Some(Value::Null) => Ok(&[]),
        Some(Value::Array(items)) => Ok(items),
        Some(_) => Err(format!("{key}: expected an array")),
    }
}

/// The string at `key`, None when it is missing.
fn text(object: &Map<String, Value>, key: &str, at: &str) -> Result<Option<String>, String> {
    match object.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(_) => Err(format!("{at}.{key}: expected a string")),
    }
}

/// A Netscape cookie file as `curl -c` writes it: domain, subdomains, path, secure, expiry in
/// seconds (0, or empty as Python's MozillaCookieJar writes it, for a session cookie; a
/// fraction is dropped), name and value, tab-separated, `#HttpOnly_` before an HttpOnly
/// cookie's domain, `#` before a comment.
fn netscape(
    text: &str,
    keep: &mut impl FnMut(Stored, &str) -> Result<(), String>,
) -> Result<(), String> {
    for (index, line) in text.lines().enumerate() {
        let at = format!("line {}", index + 1);
        let line = line.strip_suffix('\r').unwrap_or(line);
        let (line, http_only) = match line.strip_prefix("#HttpOnly_") {
            Some(line) => (line, true),
            None => (line, false),
        };
        if line.trim().is_empty() || !http_only && line.starts_with('#') {
            continue;
        }
        let fields: Vec<&str> = line.splitn(7, '\t').collect();
        let [domain, subdomains, path, secure, expires, name, value] = fields[..] else {
            return Err(format!(
                "{at}: expected 7 tab-separated fields, as curl -c writes, or a JSON object"
            ));
        };
        let flag = |field: &str, key: &str| match field {
            "TRUE" => Ok(true),
            "FALSE" => Ok(false),
            _ => Err(format!("{at}: {key}: expected TRUE or FALSE")),
        };
        let expires = match expires.trim() {
            "" => 0.0,
            expires => expires
                .parse::<f64>()
                .ok()
                .filter(|expires| expires.is_finite())
                .ok_or(format!("{at}: expiry: expected seconds"))?,
        };
        let domain = match flag(subdomains, "subdomains")? && !domain.starts_with('.') {
            true => format!(".{domain}"),
            false => domain.to_owned(),
        };
        let stored = Stored {
            name: name.to_owned(),
            value: value.to_owned(),
            domain,
            path: path.to_owned(),
            expires: (expires >= 1.0).then_some(expires.floor()),
            http_only,
            secure: flag(secure, "secure")?,
            same_site: None,
        };
        keep(stored, &at)?;
    }
    Ok(())
}

/// Where a `save-auth = "FILE"` step writes `path`, which joins the steps file's folder and
/// FILE as written (`given`): the file in its folder, the folder's links resolved. The rename
/// that writes it replaces a link at `path` rather than follow it, so that place is the one
/// checked. A FILE that names no file (empty, `.`, `..`, a trailing `/` or an existing folder),
/// a missing folder, or a repository that does not ignore the file or kit's temporary file
/// next to it, is refused.
pub(crate) fn save_target(path: &Path, given: &str) -> Result<PathBuf, Unasked> {
    let refused = |why: String| Unasked { missing: false, why };
    let last = given.rsplit('/').next().unwrap_or_default();
    let name = path.file_name().filter(|_| !matches!(last, "" | "." | ".."));
    let name = name.ok_or_else(|| refused("expected the path of a file".into()))?;
    let dir = path.parent().filter(|dir| !dir.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let dir = std::fs::canonicalize(dir)
        .map_err(|error| refused(format!("{}: {error}", dir.display())))?;
    let target = dir.join(name);
    if std::fs::symlink_metadata(&target).is_ok_and(|meta| meta.is_dir()) {
        return Err(refused("a folder: expected the path of a file".into()));
    }
    ignored_in(&dir, name.to_str())?;
    temp_ignored(&dir, &format!(".kit-{}-0.tmp", std::process::id()))?;
    Ok(target)
}

/// Refuses a folder where git would not ignore kit's temporary file `name`, which holds the
/// session until it is renamed and stays if kit is killed before.
fn temp_ignored(dir: &Path, name: &str) -> Result<(), Unasked> {
    ignored_in(dir, Some(name)).map_err(|unasked| match unasked.missing {
        true => unasked,
        false => Unasked {
            missing: false,
            why: format!(
                "git does not ignore kit's temporary file {name} next to it; keep session \
                 files in a folder git ignores, such as runtime/ or the job's tmp folder"
            ),
        },
    })
}

/// The localStorage items of the top document's origin, as the page read them.
pub struct Local {
    pub origin: String,
    pub items: Vec<(String, String)>,
}

/// The cookies a browser lists for a tab's context that `--auth` would send the run's session
/// hosts `hosts`, as `Auth::sends` says: Chromium's `Network.getAllCookies`, expiry in
/// seconds, or WebKit's `Playwright.getAllCookies`, in milliseconds; -1 or `session` for a
/// session cookie. Other sites' cookies, as a third-party frame's, are left out and
/// counted, and so are opaque partitioned ones and those partitioned under another site; a
/// cookie partitioned under a session site is saved as a plain one, unless the same cookie
/// is there unpartitioned too. Messages name a cookie's place, never its name or value.
pub fn listed(cookies: &Value, engine: Engine, hosts: &[String]) -> Result<(Vec<Cookie>, usize)> {
    let Some(cookies) = cookies.as_array() else {
        return Err(anyhow!("{} listed no cookies", engine.name()));
    };
    let sessions = || hosts.iter().map(String::as_str);
    // Each kept cookie and whether it was partitioned.
    let mut kept: Vec<(Cookie, bool)> = Vec::new();
    let mut left = 0;
    for (index, cookie) in cookies.iter().enumerate() {
        let text = |key: &str| cookie.get(key).and_then(Value::as_str).map(str::to_owned);
        let flag = |key: &str| cookie.get(key).and_then(Value::as_bool).unwrap_or(false);
        let (Some(name), Some(value), Some(domain)) = (text("name"), text("value"), text("domain"))
        else {
            return Err(anyhow!(
                "{} listed cookie {index} without a name, value or domain",
                engine.name()
            ));
        };
        // A partition key is a string in older Chromium, an object of the top-level site and
        // whether a cross-site frame sits above the cookie's in newer ones.
        let key = cookie.get("partitionKey").filter(|key| !key.is_null());
        let own = key.is_none_or(|key| {
            let site = key.as_str().or_else(|| key["topLevelSite"].as_str());
            let site = site.and_then(|site| url::Url::parse(site).ok());
            key["hasCrossSiteAncestor"].as_bool() != Some(true)
                && site.is_some_and(|site| {
                    site.host_str().is_some_and(|site| sessions().any(|own| own_site(own, site)))
                })
        });
        let sent = Auth::sends_to(sessions(), &domain);
        if !own || flag("partitionKeyOpaque") || !sent {
            left += 1;
            continue;
        }
        let scale = match engine {
            Engine::Chromium => 1.0,
            Engine::Webkit => 1000.0,
        };
        let expires =
            cookie.get("expires").and_then(Value::as_f64).filter(|expires| *expires > 0.0);
        // WebKit may list a plain cookie as SameSite None, which `--auth` takes only as Secure.
        let same_site = match cookie.get("sameSite").and_then(Value::as_str) {
            Some("Strict") => Some("Strict"),
            Some("None") if flag("secure") => Some("None"),
            Some("Lax") => Some("Lax"),
            _ => None,
        };
        let cookie = Cookie {
            url: String::new(),
            domain: Some(domain),
            path: text("path").unwrap_or_else(|| "/".into()),
            name,
            value,
            secure: flag("secure"),
            http_only: flag("httpOnly"),
            expires: expires.filter(|_| !flag("session")).map(|expires| expires / scale),
            same_site,
        };
        let same = |(other, _): &(Cookie, bool)| {
            (&other.name, &other.domain, &other.path)
                == (&cookie.name, &cookie.domain, &cookie.path)
        };
        match kept.iter().position(same) {
            // The unpartitioned cookie wins over a partitioned one of the same name and place.
            Some(at) if kept[at].1 && key.is_none() => {
                kept[at] = (cookie, false);
                left += 1;
            }
            Some(_) => left += 1,
            None => kept.push((cookie, key.is_some())),
        }
    }
    Ok((kept.into_iter().map(|(cookie, _)| cookie).collect(), left))
}

/// A session a `save-auth` step gathered, kept in memory until its view ends well: the file's
/// bytes and the line that says what it holds, without a name or value.
pub struct Saved {
    bytes: Vec<u8>,
    pub line: String,
}

/// `cookies` and `local` as Playwright's storage state, and the line `4 cookies for a.test,
/// localStorage of https://a.test, 2 cookies of other sites or frames left out`. A tab with
/// nothing to save fails, since `--auth` would refuse the file.
pub fn gather(cookies: &[Cookie], left: usize, local: Option<&Local>) -> Result<Saved> {
    let local = local.filter(|local| !local.items.is_empty());
    if cookies.is_empty() && local.is_none() {
        return Err(anyhow!(
            "the page has no cookies or localStorage to save: wait for the signed-in page first"
        ));
    }
    let listed: Vec<Value> = (cookies.iter())
        .map(|cookie| {
            serde_json::json!({
                "name": cookie.name,
                "value": cookie.value,
                "domain": cookie.domain.clone().unwrap_or_default(),
                "path": cookie.path,
                "expires": cookie.expires.unwrap_or(-1.0),
                "httpOnly": cookie.http_only,
                "secure": cookie.secure,
                "sameSite": cookie.same_site.unwrap_or("Lax"),
            })
        })
        .collect();
    let origins: Vec<Value> = (local.iter())
        .map(|local| {
            let items = local.items.iter();
            let items: Vec<Value> = items
                .map(|(name, value)| serde_json::json!({ "name": name, "value": value }))
                .collect();
            serde_json::json!({ "origin": local.origin, "localStorage": items })
        })
        .collect();
    let state = serde_json::json!({ "cookies": listed, "origins": origins });
    let mut bytes = serde_json::to_vec_pretty(&state)?;
    bytes.push(b'\n');
    let mut hosts: Vec<&str> = Vec::new();
    for cookie in cookies {
        let host = cookie.domain.as_deref().unwrap_or_default().trim_start_matches('.');
        if !hosts.contains(&host) {
            hosts.push(host);
        }
    }
    let mut line = match cookies.len() {
        0 => "no cookies".to_owned(),
        1 => format!("1 cookie for {}", hosts.join(", ")),
        count => format!("{count} cookies for {}", hosts.join(", ")),
    };
    match local {
        Some(local) => line.push_str(&format!(", localStorage of {}", local.origin)),
        None => line.push_str(", no localStorage"),
    }
    match left {
        0 => {}
        1 => line.push_str(", 1 cookie of another site or frame left out"),
        left => line.push_str(&format!(", {left} cookies of other sites or frames left out")),
    }
    Ok(Saved { bytes, line })
}

/// Writes `saved` to `path`: a new file in the same folder, mode 0600 from its creation and
/// refused unless git ignores its name too, renamed over `path`, so a failed run leaves
/// neither a half-written file nor a readable one.
pub fn write(path: &Path, saved: &Saved) -> Result<()> {
    use std::io::Write;
    let dir = path.parent().unwrap_or(Path::new("."));
    let (temp, mut file) = crate::img::temp_file_mode(dir, 0o600)?;
    // Dropped before the rename, it deletes the file it created and only that one.
    let staged = crate::img::Staged::at(path, temp);
    let written = (|| -> Result<()> {
        let name = staged.temp().file_name().and_then(|name| name.to_str());
        temp_ignored(dir, name.unwrap_or_default()).map_err(|why| anyhow!("{why}"))?;
        file.write_all(&saved.bytes)?;
        file.sync_all()?;
        Ok(())
    })();
    written.map_err(|error| anyhow!("{}: {error:#}", path.display()))?;
    staged.commit()?;
    Ok(())
}

/// Whether `host` is one of the `sessions` hosts or in the site family of one. The family of
/// a session host holds the hosts that are its parent (the host without its first label) or
/// under that parent and have its registrable domain by the Public Suffix List kit carries.
/// A session host that is an IP address, `localhost`, a public suffix or a name with an empty
/// label has no family. Trailing dots are set aside to find the family, and a host joins it
/// only with the same trailing dots as the session host, since the browser keeps
/// `app.example.com.` apart from `app.example.com`.
fn family<'a>(sessions: impl IntoIterator<Item = &'a str>, host: &str) -> bool {
    let host = host.trim_start_matches('.').to_ascii_lowercase();
    sessions.into_iter().any(|session| {
        let session = session.to_ascii_lowercase();
        host == session || kin(&session, &host)
    })
}

/// A lower-case host's name without trailing dots, its registrable domain by the Public Suffix
/// List kit carries, and its trailing dots; None when it is not a `named` domain or has no
/// registrable domain (a public suffix, an IP address, `localhost` or an empty label).
struct Site<'a> {
    name: &'a str,
    registrable: &'a str,
    dots: &'a str,
}

fn host_site(host: &str) -> Option<Site<'_>> {
    let name = host.trim_end_matches('.');
    let registrable = named(name).then(|| psl::domain_str(name)).flatten()?;
    Some(Site { name, registrable, dots: &host[name.len()..] })
}

/// Whether `host`, another lower-case host than `session`, is in its site family, as `family`
/// says.
fn kin(session: &str, host: &str) -> bool {
    let (Some(session), Some(host)) = (host_site(session), host_site(host)) else {
        return false;
    };
    let Some((_, parent)) = session.name.split_once('.') else { return false };
    session.dots == host.dots
        && session.registrable == host.registrable
        && domain_match(host.name, parent)
}

/// Whether a cookie with the domain `domain` is a Domain cookie of a parent domain of one of
/// the `sessions` hosts, as an SSO sets on `example.com` for `a.b.example.com`. Its domain
/// has a leading dot, the session host is that domain or under it, so the browser sends the
/// cookie there, and both have one registrable domain by the Public Suffix List kit carries,
/// which a public suffix lacks. Trailing dots must be the same on both, as in `family`.
fn parent_domain<'a>(sessions: impl IntoIterator<Item = &'a str>, domain: &str) -> bool {
    let Some(domain) = domain.strip_prefix('.') else { return false };
    let domain = domain.to_ascii_lowercase();
    let Some(domain) = host_site(&domain) else { return false };
    sessions.into_iter().any(|session| {
        let session = session.to_ascii_lowercase();
        host_site(&session).is_some_and(|session| {
            session.dots == domain.dots
                && session.registrable == domain.registrable
                && domain_match(session.name, domain.name)
        })
    })
}

/// Whether `name`, a host without trailing dots, is a domain name other than `localhost` with
/// no empty label.
fn named(name: &str) -> bool {
    name != "localhost"
        && !name.split('.').any(str::is_empty)
        && matches!(url::Host::parse(name), Ok(url::Host::Domain(_)))
}

/// Whether `site`, a partition key's top-level site, is `session`'s: the session host's
/// registrable domain by the Public Suffix List kit carries, with the host's trailing dots, as
/// Chromium computes a site, so a name the list does not know falls under its last two labels
/// (`app.corp.internal` under `corp.internal`). A host the list gives no registrable domain,
/// as an IP address, `localhost` or a public suffix, is its own site.
fn own_site(session: &str, site: &str) -> bool {
    let (session, site) = (session.to_ascii_lowercase(), site.to_ascii_lowercase());
    let registrable = host_site(&session).map(|s| format!("{}{}", s.registrable, s.dots));
    site == session || registrable.as_deref() == Some(site.as_str())
}

impl Auth {
    /// Binds the `{name: value}` cookies to the origins of `targets`, the run's pages or the
    /// servers that serve them. A target that is not an http or https page exits 2, and so
    /// does a Secure-prefixed name on an origin one of `engines` would refuse it on.
    pub fn bind<'a>(
        &mut self,
        targets: impl IntoIterator<Item = &'a str>,
        engines: &[Engine],
    ) -> Result<()> {
        self.targets.clear();
        for target in targets {
            let url = url::Url::parse(target).ok();
            let url = url.filter(|url| matches!(url.scheme(), "http" | "https"));
            let Some(mut url) = url else {
                let file = &self.file;
                return Err(usage(format!(
                    "--auth {file}: {target}: a session needs an http or https page"
                )));
            };
            url.set_path("/");
            url.set_query(None);
            url.set_fragment(None);
            let _ = url.set_username("");
            let _ = url.set_password(None);
            if !self.targets.contains(&url) {
                self.targets.push(url);
            }
        }
        for &engine in engines {
            self.cookies(engine)?;
        }
        Ok(())
    }

    /// Adds the hosts of `urls`, the pages a steps file opens, to the session hosts, which
    /// the stored cookies and localStorage go to; the `{name: value}` cookies stay on the
    /// targets'.
    pub fn opens<'a>(&mut self, urls: impl IntoIterator<Item = &'a str>) {
        let urls = urls.into_iter().filter_map(|url| url::Url::parse(url).ok());
        let pages = urls.filter(|url| matches!(url.scheme(), "http" | "https"));
        for url in pages {
            let origin = url.origin().ascii_serialization();
            if !self.opened_origins.contains(&origin) {
                self.opened_origins.push(origin);
            }
            let Some(host) = url.host_str().map(str::to_owned) else { continue };
            if !self.opened.contains(&host) {
                self.opened.push(host);
            }
        }
    }

    /// The session hosts: the run's browsed hosts (targets, servers, the pages a steps file
    /// opens).
    fn hosts(&self) -> impl Iterator<Item = &str> + Clone {
        let host: fn(&url::Url) -> Option<&str> = url::Url::host_str;
        let as_str: fn(&String) -> &str = String::as_str;
        self.targets.iter().filter_map(host).chain(self.opened.iter().map(as_str))
    }

    /// Whether `host` is one of the session hosts or in the site family of one, as `family`
    /// says. localStorage follows it, stored cookies follow `sends`, and `kit site check`'s link
    /// leniency follows `session_host`.
    fn bound(&self, host: &str) -> bool {
        family(self.hosts(), host)
    }

    /// Whether `--auth` sends a stored cookie of `domain` to tabs of `sessions`: its domain is in
    /// `family`, or it is a Domain cookie of a parent domain of one of `sessions`, as
    /// `parent_domain` says.
    fn sends_to<'a>(sessions: impl IntoIterator<Item = &'a str> + Clone, domain: &str) -> bool {
        family(sessions.clone(), domain) || parent_domain(sessions, domain)
    }

    /// Whether a stored cookie of `domain` goes to the tabs (`sends_to`).
    fn sends(&self, domain: &str) -> bool {
        Self::sends_to(self.hosts(), domain)
    }

    /// Whether `host` is a session host for `kit site check`'s link leniency: a browsed host or
    /// in its site family (`bound`), or a host a parent-domain cookie of the session reaches.
    pub fn session_host(&self, host: &str) -> bool {
        self.bound(host)
            || self.stored.iter().any(|stored| self.sends(&stored.domain) && stored.on(host))
    }

    /// The cookies a fresh tab of `engine` gets before its first page: the stored ones the
    /// browser sends one of the targets, as Playwright sets them, and the plain ones HttpOnly
    /// and host-only on each target's host.
    pub fn cookies(&self, engine: Engine) -> Result<Vec<Cookie>> {
        let from = format!("--auth {}: one of its keys", self.file);
        let mut cookies = Vec::new();
        for url in &self.targets {
            for (name, value) in &self.plain {
                cookies.push(host_cookie(&from, engine, url, (name, value), true)?);
            }
        }
        cookies.extend(self.stored.iter().filter(|stored| self.sends(&stored.domain)).map(
            |stored| Cookie {
                url: String::new(),
                domain: Some(stored.domain.clone()),
                path: stored.path.clone(),
                name: stored.name.clone(),
                value: stored.value.clone(),
                secure: stored.secure,
                http_only: stored.http_only,
                expires: stored.expires,
                same_site: stored.same_site,
            },
        ));
        Ok(cookies)
    }

    /// The origin whose first top document gets the file's localStorage of `origin`, None for
    /// none: `origin` itself when its host is `bound`. A loopback origin that no target or step
    /// opens goes to the one loopback target of the same scheme and host at another port, since
    /// `--serve` and dev servers take a free port each run, when the file has no other origin
    /// there; with several such targets or origins it goes nowhere.
    fn seeded(&self, origin: &str) -> Option<String> {
        let url = url::Url::parse(origin).ok()?;
        let host = url.host_str().filter(|host| self.bound(host))?;
        let same =
            |other: &url::Url| other.scheme() == url.scheme() && other.host_str() == Some(host);
        let ports: Vec<String> = (self.targets.iter().filter(|target| same(target)))
            .map(|target| target.origin().ascii_serialization())
            .collect();
        let opened = ports.iter().chain(&self.opened_origins).any(|opened| opened == origin);
        if !url.host().is_some_and(|host| loopback(&host)) || ports.is_empty() || opened {
            return Some(origin.to_owned());
        }
        let stored = self
            .storage
            .iter()
            .filter(|(stored, _)| url::Url::parse(stored).is_ok_and(|stored| same(&stored)));
        (ports.len() == 1 && stored.count() == 1).then(|| ports[0].clone())
    }

    /// The session, bound for the last time, as the tabs share it; a warning counts the stored
    /// cookies and localStorage origins of other sites, which no tab gets.
    pub fn ready(self) -> Arc<Auth> {
        let cookies = self.stored.iter().filter(|stored| !self.sends(&stored.domain)).count();
        let left = self.storage.iter().filter(|(origin, _)| self.seeded(origin).is_none());
        let (ported, origins): (Vec<_>, Vec<_>) = left.partition(|(origin, _)| {
            url::Url::parse(origin)
                .is_ok_and(|url| url.host_str().is_some_and(|host| self.bound(host)))
        });
        let plural = |count: usize, what: &str| match count {
            0 => None,
            1 => Some(format!("1 {what}")),
            _ => Some(format!("{count} {what}s")),
        };
        let parts = [plural(cookies, "cookie"), plural(origins.len(), "localStorage origin")];
        let parts: Vec<String> = parts.into_iter().flatten().collect();
        if !parts.is_empty() {
            let (file, parts) = (&self.file, parts.join(" and "));
            eprintln!("kit: warning: --auth {file}: left out {parts} of other sites");
        }
        if let Some(ported) = plural(ported.len(), "loopback localStorage origin") {
            eprintln!(
                "kit: warning: --auth {}: left out {ported} at a port the run does not open, \
                 since more than one port could take it",
                self.file
            );
        }
        Arc::new(self)
    }

    /// `error` about the session's cookies, after the file's name.
    pub fn context(&self, error: anyhow::Error) -> anyhow::Error {
        anyhow!("--auth {}: {error:#}", self.file)
    }

    /// The error of a browser whose protocol refused the cookies, without what it said, which
    /// may quote them.
    pub fn refused(&self, engine: Engine) -> anyhow::Error {
        anyhow!("--auth {}: {} refused the session's cookies", self.file, engine.name())
    }

    /// Whether the session gives the page at `url` a cookie called `name`, which then wins over
    /// `[page] cookies`.
    pub fn covers(&self, name: &str, url: &url::Url) -> bool {
        let host = url.host_str().unwrap_or_default();
        let plain = self.plain.iter().any(|(plain, _)| plain == name)
            && self.targets.iter().any(|target| target.host_str() == Some(host));
        let named = |stored: &&Stored| stored.name == name && stored.on(host);
        plain || self.stored.iter().filter(named).any(|stored| self.sends(&stored.domain))
    }

    /// Each origin's script that sets its localStorage items, run in every frame before the
    /// page's scripts: it acts in a top document of that origin. The tab drops an origin's
    /// script once a top document of that origin commits, so the items go to the first one
    /// alone, and a value the page changes or clears later stays as the page left it.
    pub fn seeds(&self) -> Vec<(String, String)> {
        let seeds = self.storage.iter().filter(|(_, items)| !items.is_empty());
        seeds
            .filter_map(|(origin, items)| Some((self.seeded(origin)?, items)))
            .map(|(origin, items)| {
                let items = items
                    .iter()
                    .map(|(name, value)| Value::from(vec![name.as_str(), value.as_str()]));
                let script = format!(
                    "if (window === window.top && location.origin === {}) try {{ \
                     for (const [name, value] of {}) localStorage.setItem(name, value); }} \
                     catch {{}}",
                    Value::from(origin.as_str()),
                    Value::Array(items.collect())
                );
                (origin, script)
            })
            .collect()
    }
}

/// Warns that the localStorage seed of `origin` stays in a tab, so its next top document gets
/// the file's items again.
pub fn undropped(origin: &str) {
    eprintln!(
        "kit: warning: could not drop the localStorage seed of {origin}; its next page starts \
         from the file again"
    );
}

/// The origin of a top document at `url`, as `seeds` names it; None for one without an http
/// or https origin.
pub fn origin(url: &str) -> Option<String> {
    let url = url::Url::parse(url).ok().filter(|url| matches!(url.scheme(), "http" | "https"))?;
    Some(url.origin().ascii_serialization())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: &str = "s3cr3t-session-value";

    /// An empty folder of the test's own in the system's temporary directory.
    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("kit-auth-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn read_text(dir: &Path, text: &str) -> Result<Option<Auth>> {
        let path = dir.join("session");
        std::fs::write(&path, text).unwrap();
        read(&Flag { auth: Some(path), http_auth: None })
    }

    #[test]
    fn a_failing_session_file_prints_no_value() {
        let dir = folder("values");
        let cookie = |fields: &str| {
            format!(r#"{{"cookies": [{{"name": "nm7q", "value": "{SECRET}", {fields}}}]}}"#)
        };
        let files = [
            format!(r#"{{"nm7q": "{SECRET}" "#),
            format!(r#"{{"nm7q": "{SECRET}", "n": 1}}"#),
            format!(r#"{{"nm7q": "{SECRET};"}}"#),
            format!(r#"{{"nm7q": "{SECRET} "}}"#),
            cookie(r#""domain": 1"#),
            cookie(&format!(r#""domain": "a.test", "sameSite": "{SECRET}""#)),
            cookie(r#""domain": "a.test", "path": "x""#),
            cookie(r#""domain": "a.test", "sameSite": "None""#),
            format!(r#"{{"origins": [{{"origin": "{SECRET}", "localStorage": []}}]}}"#),
            format!(
                r#"{{"origins": [{{"origin": "https://a.test", "localStorage": [{{"name": 2, "value": "{SECRET}"}}]}}]}}"#
            ),
            format!("a.test\tFALSE\t/\tFALSE\t0\tnm7q\n{SECRET}\n"),
            format!("a.test\tMAYBE\t/\tFALSE\t0\tnm7q\t{SECRET}\n"),
            format!("a.test\tFALSE\t/\tFALSE\t0\tnm7q\t{SECRET}\u{1}\n"),
            format!("[\"{SECRET}\"]"),
            // A name that may hold a value is never quoted.
            format!(r#"{{"nm7q={SECRET}": "v"}}"#),
            format!(r#"{{"a {SECRET}": 1}}"#),
            format!(r#"{{"cookies": [{{"name": "nm7q={SECRET}", "value": "v", "domain": "a"}}]}}"#),
            format!(
                r#"{{"cookies": [{{"name": "a {SECRET}", "value": "v", "domain": "a", "sameSite": "None"}}]}}"#
            ),
            format!("a.test\tFALSE\t/\tFALSE\t0\tnm7q={SECRET}\tv\n"),
            format!(
                r#"{{"cookies": [{{"name": "__Host-nm7q", "value": "{SECRET}", "domain": ".a.test", "secure": true}}]}}"#
            ),
        ];
        for text in files {
            let error = read_text(&dir, &text).err().expect(&text);
            let shown = format!("{error:#} {error:?}");
            assert!(!shown.contains(SECRET) && !shown.contains("nm7q"), "{shown}");
            assert!(error.downcast_ref::<crate::output::Fail>().is_some(), "{shown}");
        }
        let mut auth = read_text(&dir, &format!(r#"{{"nm7q": "{SECRET}"}}"#)).unwrap().unwrap();
        let error = auth.bind(["file:///tmp/a.html"], &[Engine::Chromium]).err().unwrap();
        assert!(!format!("{error:#}").contains(SECRET));
        let mut prefixed = read_text(&dir, r#"{"__Host-nm7q": "v"}"#).unwrap().unwrap();
        let error = prefixed.bind(["http://a.test/"], &[Engine::Webkit]).unwrap_err();
        assert!(!format!("{error:#}").contains("nm7q"), "{error:#}");
        assert!(!format!("{:#}", auth.refused(Engine::Webkit)).contains(SECRET));
        let mut auth = read_text(&dir, &format!(r#"{{"__Secure-a {SECRET}": "v"}}"#)).unwrap();
        let error = auth.as_mut().unwrap().bind(["http://a.test/"], &[Engine::Chromium]).err();
        assert!(!format!("{:#}", error.unwrap()).contains(SECRET));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn save_auth_refuses_a_file_git_does_not_ignore() {
        let dir = folder("save-git");
        crate::gitea::git(&dir, &["init", "-q"]).unwrap();
        let error =
            save_target(&dir.join("session.json"), "session.json").err().unwrap().to_string();
        assert!(error.contains("runtime/"), "{error}");
        std::fs::write(dir.join(".gitignore"), "session.json\n").unwrap();
        // kit's temporary file beside it holds the session too.
        assert!(save_target(&dir.join("session.json"), "session.json").is_err());
        std::fs::write(dir.join(".gitignore"), "session.json\n.kit-*.tmp\n").unwrap();
        assert!(save_target(&dir.join("session.json"), "session.json").is_ok());
        assert!(save_target(&dir.join("."), ".").is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_saved_session_is_0600_and_its_line_holds_no_value() {
        use std::os::unix::fs::PermissionsExt;
        let dir = folder("save");
        let path = dir.join("session.json");
        std::fs::write(&path, "old").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let cookie = Cookie {
            url: String::new(),
            domain: Some(".a.test".into()),
            path: "/".into(),
            name: "sid".into(),
            value: SECRET.into(),
            secure: true,
            http_only: true,
            expires: None,
            same_site: None,
        };
        let items = vec![("token".to_owned(), SECRET.to_owned())];
        let local = Local { origin: "https://a.test".into(), items };
        let saved = gather(&[cookie], 0, Some(&local)).unwrap();
        assert_eq!(saved.line, "1 cookie for a.test, localStorage of https://a.test");
        write(&path, &saved).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        let saved = read(&Flag { auth: Some(path), http_auth: None }).unwrap().unwrap();
        assert_eq!(saved.stored.len() + saved.storage.len(), 2);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_session_file_git_does_not_ignore_exits_2() {
        let dir = folder("git");
        crate::gitea::git(&dir, &["init", "-q"]).unwrap();
        let error = read_text(&dir, r#"{"sid": "v"}"#).err().unwrap();
        assert!(error.downcast_ref::<crate::output::Fail>().is_some());
        assert!(format!("{error:#}").contains("runtime/"), "{error:#}");
        std::fs::write(dir.join(".gitignore"), "session\n").unwrap();
        assert!(read_text(&dir, r#"{"sid": "v"}"#).unwrap().is_some());
        // A leading `:` would make git read the name as a pathspec, `session` here.
        let magic = dir.join(":session");
        std::fs::write(&magic, r#"{"sid": "v"}"#).unwrap();
        assert!(read(&Flag { auth: Some(magic), http_auth: None }).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_site_family_stops_at_the_public_suffix() {
        assert!(family(["app.example.com"], "api.example.com"));
        assert!(!family(["myapp.vercel.app"], "other.vercel.app"));
        assert!(!family(["myapp.vercel.app."], "other.vercel.app."));
        assert!(!family(["www.amazonaws.com"], "bucket.s3.amazonaws.com"));
        assert!(!own_site("myapp.vercel.app..", "vercel.app.."));
        assert!(own_site("app.corp.internal", "corp.internal"));
    }

    #[test]
    fn a_parent_domain_sso_cookie_is_saved_and_loaded_and_no_other_site() {
        let domains = [".example.com", "example.com", "c.example.com", ".example.org", ".com"];
        let cookie =
            |domain: &str| serde_json::json!({"name": "sid", "value": SECRET, "domain": domain});
        let cookies = Value::from(domains.map(cookie).to_vec());
        let hosts = ["a.b.example.com".to_owned()];
        let (saved, left) = listed(&cookies, Engine::Chromium, &hosts).unwrap();
        let saved: Vec<_> = saved.iter().filter_map(|cookie| cookie.domain.clone()).collect();
        assert_eq!((saved, left), (vec![".example.com".to_owned()], 4));

        let dir = folder("parent");
        let state = serde_json::json!({ "cookies": cookies });
        let mut auth = read_text(&dir, &state.to_string()).unwrap().unwrap();
        auth.bind(["https://a.b.example.com/"], &[Engine::Chromium]).unwrap();
        let loaded = auth.cookies(Engine::Chromium).unwrap();
        let loaded: Vec<_> = loaded.iter().filter_map(|cookie| cookie.domain.clone()).collect();
        assert_eq!(loaded, [".example.com"]);
        // site check leniency follows the kept parent-domain cookie too.
        assert!(auth.session_host("example.com"));
        assert!(auth.session_host("c.example.com"));
        assert!(!auth.session_host("example.org"));

        let family_only = serde_json::json!({ "cookies": [cookie("a.b.example.com")] });
        let mut narrow = read_text(&dir, &family_only.to_string()).unwrap().unwrap();
        narrow.bind(["https://a.b.example.com/"], &[Engine::Chromium]).unwrap();
        assert!(narrow.session_host("x.b.example.com"));
        assert!(!narrow.session_host("example.com"));
        assert!(!narrow.session_host("c.example.com"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn local_storage_only_session_has_no_cookies_and_keeps_seed() {
        let dir = folder("local-only");
        let path = dir.join("session.json");
        let local = Local {
            origin: "https://a.test".into(),
            items: vec![("challenge".into(), SECRET.into())],
        };
        let saved = gather(&[], 0, Some(&local)).unwrap();
        assert_eq!(saved.line, "no cookies, localStorage of https://a.test");
        write(&path, &saved).unwrap();

        let mut auth = read(&Flag { auth: Some(path), http_auth: None }).unwrap().unwrap();
        auth.bind(["https://a.test/"], &[Engine::Chromium, Engine::Webkit]).unwrap();
        assert!(auth.cookies(Engine::Chromium).unwrap().is_empty());
        assert!(auth.cookies(Engine::Webkit).unwrap().is_empty());
        let seeds = auth.seeds();
        assert_eq!(seeds.len(), 1);
        assert_eq!(seeds[0].0, "https://a.test");
        assert!(seeds[0].1.contains("localStorage.setItem"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn write_http_auth_file(dir: &Path, name: &str, text: &str, mode: u32) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, text).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        path
    }

    #[test]
    fn http_auth_reads_valid_0600_and_0400_files_preserving_colons_and_spaces() {
        let dir = folder("http-valid");
        let path = write_http_auth_file(&dir, "creds", "alice:p@ss:with:colons\r\n", 0o600);
        let auth = read_http_auth(&Flag { auth: None, http_auth: Some(path) }).unwrap().unwrap();
        assert_eq!(auth.username(), "alice");
        assert_eq!(auth.password(), "p@ss:with:colons");
        assert_eq!(
            auth.header(),
            format!(
                "Basic {}",
                base64::engine::general_purpose::STANDARD.encode("alice:p@ss:with:colons")
            )
        );

        let spaced = write_http_auth_file(&dir, "spaced", "bob: padded pass \n", 0o400);
        let auth = read_http_auth(&Flag { auth: None, http_auth: Some(spaced) }).unwrap().unwrap();
        assert_eq!(auth.username(), "bob");
        assert_eq!(auth.password(), " padded pass ");

        let empty_pass = write_http_auth_file(&dir, "token", "api-token:", 0o600);
        let auth =
            read_http_auth(&Flag { auth: None, http_auth: Some(empty_pass) }).unwrap().unwrap();
        assert_eq!(auth.username(), "api-token");
        assert_eq!(auth.password(), "");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn http_auth_rejects_bad_modes_formats_and_git_tracked_files_without_leaking_secrets() {
        let dir = folder("http-bad");
        for mode in [0o644, 0o640, 0o604, 0o700, 0o755] {
            let path = write_http_auth_file(
                &dir,
                &format!("m-{mode:o}"),
                &format!("alice:{SECRET}\n"),
                mode,
            );
            let error = read_http_auth(&Flag { auth: None, http_auth: Some(path) }).err().unwrap();
            let shown = format!("{error:#} {error:?}");
            assert!(error.downcast_ref::<crate::output::Fail>().is_some(), "{shown}");
            assert!(shown.contains("chmod 600"), "{shown}");
            assert!(!shown.contains(SECRET) && !shown.contains("alice"), "{shown}");
        }

        let bad_contents = [
            SECRET.to_string(),
            format!(":{SECRET}\n"),
            format!("alice:{SECRET}\nextra:line\n"),
            format!("alice:{SECRET}\n\n"),
            format!("alice:{SECRET}\0x"),
            format!("al\x07ice:{SECRET}"),
            format!("alice:{SECRET}\x1b"),
        ];
        for (i, text) in bad_contents.iter().enumerate() {
            let path = write_http_auth_file(&dir, &format!("bad-{i}"), text, 0o600);
            let error = read_http_auth(&Flag { auth: None, http_auth: Some(path) }).err().unwrap();
            let shown = format!("{error:#} {error:?}");
            assert!(error.downcast_ref::<crate::output::Fail>().is_some(), "{shown}");
            assert!(!shown.contains(SECRET) && !shown.contains("alice"), "{shown}");
        }

        // Inline credentials mistakenly passed instead of a file path must exit 2 without echoing,
        // even when the password contains `/` or `:`.
        for inline in [format!("alice:{SECRET}"), format!("alice:{SECRET}/slash:part")] {
            let error =
                read_http_auth(&Flag { auth: None, http_auth: Some(PathBuf::from(inline)) })
                    .err()
                    .unwrap();
            let shown = format!("{error:#} {error:?}");
            assert!(error.downcast_ref::<crate::output::Fail>().is_some(), "{shown}");
            assert!(!shown.contains(SECRET) && !shown.contains("alice"), "{shown}");
        }

        // A directory is refused.
        let error =
            read_http_auth(&Flag { auth: None, http_auth: Some(dir.clone()) }).err().unwrap();
        assert!(error.downcast_ref::<crate::output::Fail>().is_some());

        // Inside a git repository, an unignored credentials file exits 2.
        let repo = folder("http-git");
        crate::gitea::git(&repo, &["init", "-q"]).unwrap();
        let tracked = write_http_auth_file(&repo, "creds", &format!("alice:{SECRET}\n"), 0o600);
        let error =
            read_http_auth(&Flag { auth: None, http_auth: Some(tracked.clone()) }).err().unwrap();
        assert!(error.downcast_ref::<crate::output::Fail>().is_some());
        assert!(!format!("{error:#}").contains(SECRET));
        std::fs::write(repo.join(".gitignore"), "creds\n").unwrap();
        assert!(read_http_auth(&Flag { auth: None, http_auth: Some(tracked) }).unwrap().is_some());

        std::fs::remove_dir_all(&dir).unwrap();
        std::fs::remove_dir_all(&repo).unwrap();
    }

    #[test]
    fn http_auth_scopes_origins_and_blocks_downgrade_and_foreign_hosts() {
        let dir = folder("http-scope");
        let path = write_http_auth_file(&dir, "creds", &format!("alice:{SECRET}\n"), 0o600);
        let mut auth =
            read_http_auth(&Flag { auth: None, http_auth: Some(path) }).unwrap().unwrap();
        assert!(auth.bind(["file:///tmp/page.html"]).is_err());

        auth.bind(["http://acme.example/app", "https://secure.acme.example:8443/"]).unwrap();
        assert!(auth.allows("http://acme.example/other"));
        assert!(auth.allows("https://acme.example/upgraded"));
        assert!(auth.allows("https://secure.acme.example:8443/api"));
        assert!(!auth.allows("http://secure.acme.example:8443/downgrade"));
        assert!(!auth.allows("http://acme.example:8080/other-port"));
        assert!(!auth.allows("https://other.acme.example/"));
        assert!(!auth.allows("https://foreign.example/"));
        assert_eq!(
            auth.patterns(),
            vec![
                "http://acme.example/*",
                "https://acme.example/*",
                "https://secure.acme.example:8443/*",
            ]
        );
        // Explicit `:443` on http agrees between `allows_url` and `patterns`.
        auth.bind(["http://port443.acme.example:443/"]).unwrap();
        assert!(auth.allows("http://port443.acme.example:443/app"));
        assert!(auth.allows("https://port443.acme.example/app"));
        assert!(!auth.allows("http://port443.acme.example/app"));
        assert_eq!(
            auth.patterns(),
            vec!["http://port443.acme.example:443/*", "https://port443.acme.example/*"]
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn cookie_flags_reports_metadata_only_and_never_values() {
        let cookies = serde_json::json!([
            {
                "name": "sid",
                "value": SECRET,
                "domain": "app.acme.example",
                "path": "/",
                "secure": true,
                "httpOnly": true,
                "sameSite": "Strict",
                "session": true
            },
            {
                "name": "prefs",
                "value": SECRET,
                "domain": ".acme.example",
                "path": "/settings",
                "secure": false,
                "httpOnly": false,
                "sameSite": "None",
                "expires": 1_900_000_000.0
            },
            {
                "name": "other",
                "value": SECRET,
                "domain": "foreign.example",
                "path": "/",
                "secure": true,
                "httpOnly": true
            }
        ]);
        let hosts = vec!["app.acme.example".to_owned()];
        let listed = cookie_flags(&cookies, Engine::Webkit, &hosts).unwrap();
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].name, "prefs");
        assert!(!listed[0].host_only);
        assert!(!listed[0].session);
        assert_eq!(listed[0].same_site, None);
        assert_eq!(listed[0].line(), "prefs (path=/settings, domain=.acme.example)");

        assert_eq!(listed[1].name, "sid");
        assert!(listed[1].host_only);
        assert!(listed[1].secure);
        assert!(listed[1].http_only);
        assert!(listed[1].session);
        assert_eq!(listed[1].same_site, Some("Strict"));
        assert_eq!(
            listed[1].line(),
            "sid (Secure, HttpOnly, SameSite=Strict, path=/, domain=app.acme.example, host-only)"
        );

        let serialized = serde_json::to_string(&listed).unwrap();
        let debugged = format!("{listed:?}");
        assert!(!serialized.contains(SECRET) && !serialized.contains("value"), "{serialized}");
        assert!(!debugged.contains(SECRET), "{debugged}");
    }
}
