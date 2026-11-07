//! `--auth FILE`: a signed-in session for the browser tabs of `kit shot`, `kit probe` and
//! `kit site check`. Each tab gets the file's cookies before its first page, and its
//! localStorage items before the scripts of the first page it opens on their origin. Session
//! files hold secrets: no type here derives Debug, and every message names a file, line, key
//! or a cookie name `named` lets through, never a value.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Result, anyhow};
use serde_json::{Map, Value};

use super::{
    Cookie, Engine, HTTP_ONLY_PREFIXES, SECURE_PREFIXES, cookie_problem, host_cookie, prefixed,
};
use crate::output::usage;

/// `--auth FILE`, also taken as `--cookies` and `--storage-state`.
#[derive(clap::Args, Clone, Default)]
pub struct Flag {
    /// Open the pages signed in: a session file of cookies, a JSON object of names and values,
    /// Playwright's storage state or a Netscape cookie file (curl -c), kept where git ignores it
    #[arg(long, value_name = "FILE", alias = "cookies", alias = "storage-state")]
    pub auth: Option<PathBuf>,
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
        host.eq_ignore_ascii_case(domain)
            || host.len() > domain.len()
                && host[host.len() - domain.len()..].eq_ignore_ascii_case(domain)
                && host.as_bytes()[host.len() - domain.len() - 1] == b'.'
    }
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
    ignored(path).map_err(|what| fail(&what))?;
    let text = std::fs::read_to_string(path).map_err(|error| fail(&error.to_string()))?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let mut auth = Auth {
        file: file.clone(),
        stored: Vec::new(),
        plain: Vec::new(),
        targets: Vec::new(),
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
                // serde_json sorts the keys, so a position would not match the file's.
                let at = named(&name).unwrap_or("a key kit does not print").to_owned();
                let Value::String(value) = value else {
                    return Err(fail(&format!("{at}: the value must be a string")));
                };
                if let Some(problem) = cookie_problem(&name, &value) {
                    return Err(fail(&format!("{at}: {problem}")));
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

/// Refuses a file in a git repository that git does not ignore, which a commit would publish.
/// Outside a repository, or where git cannot run, the file is taken.
fn ignored(path: &Path) -> Result<(), String> {
    let path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else { return Ok(()) };
    ignored_in(dir, name.to_str())
}

/// `ignored` for the file `name` in `dir`, which need not exist yet. Inside a repository, a
/// name git cannot be asked about (None: not UTF-8) is refused too.
fn ignored_in(dir: &Path, name: Option<&str>) -> Result<(), String> {
    let dir = if dir.as_os_str().is_empty() { Path::new(".") } else { dir };
    if crate::gitea::git(dir, &["rev-parse", "--show-toplevel"]).is_err() {
        return Ok(());
    }
    // `./` keeps a name that starts with `:` from reading as pathspec magic.
    let asked = name.map(|name| format!("./{name}"));
    if asked
        .is_some_and(|name| crate::gitea::git(dir, &["check-ignore", "-q", "--", &name]).is_ok())
    {
        return Ok(());
    }
    Err("inside a git repository that does not ignore it; keep session files where git \
         ignores them, such as runtime/ or the job's tmp folder"
        .into())
}

/// `name` when a message may quote it: a cookie name with no `=`, `;`, whitespace or control
/// characters, which could hold a value or a whole `name=value` pair.
pub(crate) fn named(name: &str) -> Option<&str> {
    let bad = |char: char| char == '=' || char == ';' || char.is_whitespace() || char.is_control();
    (!name.is_empty() && !name.contains(bad)).then_some(name)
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
        let at = named(&name).map_or(at.clone(), |name| format!("{at} ({name})"));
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
        storage.push((url.origin().ascii_serialization(), items));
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
        let at = named(name).map_or(at.clone(), |name| format!("{at} ({name})"));
        keep(stored, &at)?;
    }
    Ok(())
}

/// Where a `save-auth` step writes `path`: the file in its folder, the folder's links resolved.
/// The rename that writes it replaces a link at `path` rather than follow it, so that place is
/// the one checked. A missing folder, or a repository that does not ignore the file, is refused.
pub fn save_target(path: &Path) -> Result<PathBuf, String> {
    let name = path.file_name().and_then(|name| name.to_str()).ok_or("not a file name")?;
    let dir = path.parent().filter(|dir| !dir.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let dir = std::fs::canonicalize(dir).map_err(|error| format!("{}: {error}", dir.display()))?;
    ignored_in(&dir, Some(name))?;
    Ok(dir.join(name))
}

/// The localStorage items of the top document's origin, as the page read them.
pub struct Local {
    pub origin: String,
    pub items: Vec<(String, String)>,
}

/// The cookies a browser lists for a tab's context: Chromium's `Storage.getCookies`, expiry in
/// seconds, or WebKit's `Playwright.getAllCookies`, in milliseconds; -1 or `session` for a
/// session cookie. Chromium's partitioned cookies, which belong to a page embedded in another
/// site, are left out. Messages name a cookie's place, never its value.
pub fn listed(cookies: &Value, engine: Engine) -> Result<Vec<Cookie>> {
    let Some(cookies) = cookies.as_array() else {
        return Err(anyhow!("{} listed no cookies", engine.name()));
    };
    let mut kept = Vec::new();
    for (index, cookie) in cookies.iter().enumerate() {
        if cookie.get("partitionKey").is_some_and(|key| !key.is_null()) {
            continue;
        }
        let text = |key: &str| cookie.get(key).and_then(Value::as_str).map(str::to_owned);
        let flag = |key: &str| cookie.get(key).and_then(Value::as_bool).unwrap_or(false);
        let (Some(name), Some(value), Some(domain)) = (text("name"), text("value"), text("domain"))
        else {
            return Err(anyhow!(
                "{} listed cookie {index} without a name, value or domain",
                engine.name()
            ));
        };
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
        kept.push(Cookie {
            url: String::new(),
            domain: Some(domain),
            path: text("path").unwrap_or_else(|| "/".into()),
            name,
            value,
            secure: flag("secure"),
            http_only: flag("httpOnly"),
            expires: expires.filter(|_| !flag("session")).map(|expires| expires / scale),
            same_site,
        });
    }
    Ok(kept)
}

/// Writes `cookies` and `local` as Playwright's storage state to `path`, mode 0600: a file in
/// the same folder renamed over it, so a failed run leaves neither a half-written file nor a
/// readable one. Returns what it saved, without a value: `4 cookies for a.test, localStorage of
/// https://a.test`. A tab with nothing to save fails, since `--auth` would refuse the file.
pub fn save(path: &Path, cookies: &[Cookie], local: Option<&Local>) -> Result<String> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let local = local.filter(|local| !local.items.is_empty());
    if cookies.is_empty() && local.is_none() {
        return Err(anyhow!(
            "the tab has no cookies or localStorage to save: wait for the signed-in page first"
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
    let dir = path.parent().unwrap_or(Path::new("."));
    let name = path.file_name().map(|name| name.to_string_lossy()).unwrap_or_default();
    let next = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let temp = dir.join(format!(".{name}.{}-{next}.kit-tmp", std::process::id()));
    let written = (|| {
        let mut file =
            std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&temp)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        std::fs::rename(&temp, path)
    })();
    if let Err(error) = written {
        let _ = std::fs::remove_file(&temp);
        return Err(anyhow!("{}: {error}", path.display()));
    }
    let mut hosts: Vec<&str> = Vec::new();
    for cookie in cookies {
        let host = cookie.domain.as_deref().unwrap_or_default().trim_start_matches('.');
        if !hosts.contains(&host) {
            hosts.push(host);
        }
    }
    let mut saved = match cookies.len() {
        0 => "no cookies".to_owned(),
        1 => format!("1 cookie for {}", hosts.join(", ")),
        count if hosts.len() > 3 => {
            format!(
                "{count} cookies for {} and {} more hosts",
                hosts[..3].join(", "),
                hosts.len() - 3
            )
        }
        count => format!("{count} cookies for {}", hosts.join(", ")),
    };
    match local {
        Some(local) => saved.push_str(&format!(", localStorage of {}", local.origin)),
        None => saved.push_str(", no localStorage"),
    }
    Ok(saved)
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

    /// The cookies a fresh tab of `engine` gets before its first page: the stored ones as
    /// Playwright sets them, the plain ones HttpOnly and host-only on each target's host.
    pub fn cookies(&self, engine: Engine) -> Result<Vec<Cookie>> {
        let from = format!("--auth {}", self.file);
        let mut cookies = Vec::new();
        for url in &self.targets {
            for (name, value) in &self.plain {
                cookies.push(host_cookie(&from, engine, url, (name, value), true)?);
            }
        }
        cookies.extend(self.stored.iter().map(|stored| Cookie {
            url: String::new(),
            domain: Some(stored.domain.clone()),
            path: stored.path.clone(),
            name: stored.name.clone(),
            value: stored.value.clone(),
            secure: stored.secure,
            http_only: stored.http_only,
            expires: stored.expires,
            same_site: stored.same_site,
        }));
        Ok(cookies)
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
        plain || self.stored.iter().any(|stored| stored.name == name && stored.on(host))
    }

    /// The script that sets `origin`'s localStorage items in a document of that origin; None
    /// without any. The page runs it only in the first document of the origin in a tab, so a
    /// value the page changes or clears stays as the page left it.
    pub fn storage(&self, origin: &str) -> Option<String> {
        let (_, items) = self.storage.iter().find(|(stored, _)| stored == origin)?;
        if items.is_empty() {
            return None;
        }
        let items: Vec<Value> = items
            .iter()
            .map(|(name, value)| Value::from(vec![name.as_str(), value.as_str()]))
            .collect();
        Some(format!(
            "if (location.origin === {}) try {{ \
             for (const [name, value] of {}) localStorage.setItem(name, value); }} catch {{}}",
            Value::from(origin),
            Value::Array(items)
        ))
    }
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
        read(&Flag { auth: Some(path) })
    }

    #[test]
    fn a_failing_session_file_prints_no_value() {
        let dir = folder("values");
        let cookie = |fields: &str| {
            format!(r#"{{"cookies": [{{"name": "sid", "value": "{SECRET}", {fields}}}]}}"#)
        };
        let files = [
            format!(r#"{{"sid": "{SECRET}" "#),
            format!(r#"{{"sid": "{SECRET}", "n": 1}}"#),
            format!(r#"{{"sid": "{SECRET};"}}"#),
            format!(r#"{{"sid": "{SECRET} "}}"#),
            cookie(r#""domain": 1"#),
            cookie(&format!(r#""domain": "a.test", "sameSite": "{SECRET}""#)),
            cookie(r#""domain": "a.test", "path": "x""#),
            cookie(r#""domain": "a.test", "sameSite": "None""#),
            format!(r#"{{"origins": [{{"origin": "{SECRET}", "localStorage": []}}]}}"#),
            format!(
                r#"{{"origins": [{{"origin": "https://a.test", "localStorage": [{{"name": 2, "value": "{SECRET}"}}]}}]}}"#
            ),
            format!("a.test\tFALSE\t/\tFALSE\t0\tsid\n{SECRET}\n"),
            format!("a.test\tMAYBE\t/\tFALSE\t0\tsid\t{SECRET}\n"),
            format!("a.test\tFALSE\t/\tFALSE\t0\tsid\t{SECRET}\u{1}\n"),
            format!("[\"{SECRET}\"]"),
            // A name that may hold a value is never quoted.
            format!(r#"{{"sid={SECRET}": "v"}}"#),
            format!(r#"{{"a {SECRET}": 1}}"#),
            format!(r#"{{"cookies": [{{"name": "sid={SECRET}", "value": "v", "domain": "a"}}]}}"#),
            format!(
                r#"{{"cookies": [{{"name": "a {SECRET}", "value": "v", "domain": "a", "sameSite": "None"}}]}}"#
            ),
            format!("a.test\tFALSE\t/\tFALSE\t0\tsid={SECRET}\tv\n"),
            format!(
                r#"{{"cookies": [{{"name": "__Host-sid", "value": "{SECRET}", "domain": ".a.test", "secure": true}}]}}"#
            ),
        ];
        for text in files {
            let error = read_text(&dir, &text).err().expect(&text);
            let shown = format!("{error:#} {error:?}");
            assert!(!shown.contains(SECRET), "{shown}");
            assert!(error.downcast_ref::<crate::output::Fail>().is_some(), "{shown}");
        }
        let mut auth = read_text(&dir, &format!(r#"{{"sid": "{SECRET}"}}"#)).unwrap().unwrap();
        let error = auth.bind(["file:///tmp/a.html"], &[Engine::Chromium]).err().unwrap();
        assert!(!format!("{error:#}").contains(SECRET));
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
        let error = save_target(&dir.join("session.json")).err().unwrap();
        assert!(error.contains("runtime/"), "{error}");
        std::fs::write(dir.join(".gitignore"), "session.json\n").unwrap();
        assert!(save_target(&dir.join("session.json")).is_ok());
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
        let line = save(&path, &[cookie], Some(&local)).unwrap();
        assert_eq!(line, "1 cookie for a.test, localStorage of https://a.test");
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        let saved = read(&Flag { auth: Some(path) }).unwrap().unwrap();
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
        assert!(read(&Flag { auth: Some(magic) }).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
