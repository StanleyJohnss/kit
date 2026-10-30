//! `[[site.expect]]` in kit.toml: what one path of the live site must answer, its status and
//! headers, checked by `kit site check --live` without following redirects.

use reqwest::Method;
use reqwest::header::{HeaderMap, HeaderName};
use serde::Deserialize;
use url::Url;

use crate::page;

/// One rule, checked when kit.toml is read, so a mistake exits 2 before any request.
#[derive(Debug, Deserialize)]
#[serde(try_from = "Rule")]
pub struct Expect {
    /// A path on the site, a query allowed, such as `/login` or `/search?q=x`.
    pub path: String,
    pub method: Method,
    pub status: Option<u16>,
    /// Each header must be present and hold every token of its value, in any order and case;
    /// an empty value asks only that it be present.
    headers: Vec<(HeaderName, String)>,
    /// Each header must be missing.
    absent: Vec<HeaderName>,
}

/// A rule as kit.toml writes it.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Rule {
    path: String,
    method: Option<String>,
    status: Option<u16>,
    #[serde(default)]
    headers: toml::Table,
    #[serde(default)]
    absent: Vec<String>,
}

/// The methods a rule may use.
const METHODS: [Method; 4] = [Method::GET, Method::HEAD, Method::POST, Method::OPTIONS];

impl TryFrom<Rule> for Expect {
    type Error = String;

    fn try_from(rule: Rule) -> Result<Expect, String> {
        let Rule { path, method, status, headers, absent } = rule;
        let at = format!("[[site.expect]] {}", path.escape_debug());
        // URL parsing drops tabs and newlines, and reads `//host` and `/\host` as a host.
        let stand_in = Url::parse("https://kit.invalid/").expect("a URL");
        let on_site = page::on_site(&stand_in, &path).is_some();
        if !on_site
            || !path.starts_with('/')
            || path.contains('#')
            || path.contains(char::is_control)
        {
            return Err(format!("{at}: path is not a path such as /login or /search?q=x"));
        }
        let method = match method {
            None => Method::GET,
            Some(method) => METHODS
                .into_iter()
                .find(|known| known.as_str().eq_ignore_ascii_case(&method))
                .ok_or_else(|| {
                    format!("{at}: method {method:?} is not GET, HEAD, POST or OPTIONS")
                })?,
        };
        if status.is_some_and(|status| !(100..=599).contains(&status)) {
            return Err(format!("{at}: status is not 100 to 599"));
        }
        let name = |name: &str| {
            HeaderName::from_bytes(name.as_bytes())
                .map_err(|_| format!("{at}: {name:?} is not a header name"))
        };
        let mut expected = Vec::new();
        for (key, value) in headers {
            let toml::Value::String(value) = value else {
                return Err(format!("{at}: the value of header {key:?} is not a string"));
            };
            expected.push((name(&key)?, value));
        }
        let absent = absent.iter().map(|header| name(header)).collect::<Result<Vec<_>, _>>()?;
        if let Some(both) = absent.iter().find(|name| expected.iter().any(|(had, _)| had == *name))
        {
            return Err(format!("{at}: {both} is in both headers and absent"));
        }
        if status.is_none() && expected.is_empty() && absent.is_empty() {
            return Err(format!("{at}: checks nothing: give status, headers or absent"));
        }
        Ok(Expect { path, method, status, headers: expected, absent })
    }
}

impl Expect {
    /// What is wrong with a response of `status` and `headers` under this rule: `status 200,
    /// expected 401`, `header cache-control "public", expected "no-store"`, `header
    /// x-powered-by present`.
    pub fn problems(&self, status: u16, headers: &HeaderMap) -> Vec<String> {
        let mut problems = Vec::new();
        if let Some(expected) = self.status.filter(|&expected| expected != status) {
            problems.push(format!("status {status}, expected {expected}"));
        }
        for (name, expected) in &self.headers {
            let values: Vec<String> = headers
                .get_all(name)
                .iter()
                .map(|value| String::from_utf8_lossy(value.as_bytes()).into_owned())
                .collect();
            if values.is_empty() {
                problems.push(format!("header {name} missing, expected {expected:?}"));
                continue;
            }
            // A header sent more than once, such as two Content-Security-Policy lines, counts
            // as one, its values joined as HTTP joins them.
            let value = values.join(", ");
            let has = tokens(&value);
            if !tokens(expected).iter().all(|token| has.contains(token)) {
                problems.push(format!("header {name} {value:?}, expected {expected:?}"));
            }
        }
        for name in self.absent.iter().filter(|name| headers.contains_key(*name)) {
            problems.push(format!("header {name} present"));
        }
        problems
    }
}

/// A header value's tokens: its parts between commas and semicolons, trimmed and lowercased,
/// so `max-age=31536000; includeSubDomains` holds `max-age=31536000` and `no-store, private`
/// holds `private, no-store`.
fn tokens(value: &str) -> Vec<String> {
    let parts = value.split([',', ';']).map(str::trim).filter(|part| !part.is_empty());
    parts.map(str::to_ascii_lowercase).collect()
}
