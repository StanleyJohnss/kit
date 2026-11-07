//! `--auth FILE`: a signed-in session for the browser tabs of `kit shot`, `kit probe` and
//! `kit site check`. Each tab gets the file's cookies before its first page, and its
//! localStorage items before the scripts of the first document of their origin it shows.
//! Session files hold secrets: no type here derives Debug, and every message names a file, a
//! line or an index, never a cookie's name or value.

use std::path::{Path, PathBuf};
use std::sync::Arc;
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

/// Refuses a file in a git repository that git does not ignore, which a commit would publish.
/// Only git's "not a git repository (or any of the parent directories)" lets a file through
/// unasked; any other failure, git missing included, is refused, since kit cannot ask git.
pub(crate) fn ignored(path: &Path) -> Result<(), String> {
    let path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else { return Ok(()) };
    ignored_in(dir, name.to_str())
}

/// `ignored` for the file `name` in `dir`, which need not exist yet. Inside a repository, a
/// name git cannot be asked about (None: not UTF-8) is refused too.
fn ignored_in(dir: &Path, name: Option<&str>) -> Result<(), String> {
    let dir = if dir.as_os_str().is_empty() { Path::new(".") } else { dir };
    let cannot = |why: &str| format!("kit cannot ask git whether it ignores the file: {why}");
    let toplevel = git(dir, &["rev-parse", "--show-toplevel"]).map_err(|why| cannot(&why))?;
    if !toplevel.status.success() {
        let said = String::from_utf8_lossy(&toplevel.stderr);
        // A .git that names a missing repository says "not a git repository: PATH".
        let outside = "not a git repository (or any of the parent directories)";
        return match said.contains(outside) {
            true => Ok(()),
            false => Err(cannot(said.trim())),
        };
    }
    let Some(name) = name else { return Err(cannot("its name is not UTF-8")) };
    // `./` keeps a name that starts with `:` from reading as pathspec magic.
    let asked = git(dir, &["check-ignore", "-q", "--", &format!("./{name}")]);
    match asked.map_err(|why| cannot(&why))?.status.code() {
        Some(0) => Ok(()),
        Some(1) => Err("inside a git repository that does not ignore it; keep session files \
                        where git ignores them, such as runtime/ or the job's tmp folder"
            .into()),
        _ => Err(cannot("git check-ignore failed")),
    }
}

/// git's answer in `dir`, in English, about the repository `dir` is in rather than one that
/// GIT_DIR, GIT_WORK_TREE or GIT_INDEX_FILE name.
fn git(dir: &Path, args: &[&str]) -> Result<std::process::Output, String> {
    let mut command = std::process::Command::new("git");
    command.current_dir(dir).args(args).env("LC_ALL", "C");
    for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"] {
        command.env_remove(name);
    }
    // The tests' repositories see no global or system ignore files.
    #[cfg(test)]
    command.env("GIT_CONFIG_GLOBAL", "/dev/null").env("GIT_CONFIG_NOSYSTEM", "1");
    command.output().map_err(|error| format!("git: {error}"))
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
        cookies.extend(self.stored.iter().filter(|stored| self.browsed(stored)).map(|stored| {
            Cookie {
                url: String::new(),
                domain: Some(stored.domain.clone()),
                path: stored.path.clone(),
                name: stored.name.clone(),
                value: stored.value.clone(),
                secure: stored.secure,
                http_only: stored.http_only,
                expires: stored.expires,
                same_site: stored.same_site,
            }
        }));
        Ok(cookies)
    }

    /// Whether the browser sends `stored` to one of the targets' hosts, its own or a parent
    /// domain's; a cookie of another site is never set.
    fn browsed(&self, stored: &Stored) -> bool {
        self.targets.iter().any(|target| stored.on(target.host_str().unwrap_or_default()))
    }

    /// The session, bound for the last time, as the tabs share it; a warning counts the stored
    /// cookies of other hosts, which no tab gets.
    pub fn ready(self) -> Arc<Auth> {
        let other = self.stored.iter().filter(|stored| !self.browsed(stored)).count();
        if other > 0 {
            let s = if other == 1 { "" } else { "s" };
            let file = &self.file;
            eprintln!("kit: warning: --auth {file}: left out {other} cookie{s} of other hosts");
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
        plain || self.stored.iter().filter(named).any(|stored| self.browsed(stored))
    }

    /// Each origin's script that sets its localStorage items, run in every frame before the
    /// page's scripts: it acts in a top document of that origin. The tab drops an origin's
    /// script once a top document of that origin commits, so the items go to the first one
    /// alone, and a value the page changes or clears later stays as the page left it.
    pub fn seeds(&self) -> Vec<(String, String)> {
        let seeds = self.storage.iter().filter(|(_, items)| !items.is_empty());
        seeds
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
                (origin.clone(), script)
            })
            .collect()
    }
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
        read(&Flag { auth: Some(path) })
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
