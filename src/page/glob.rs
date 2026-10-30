//! URL globs as Playwright reads them (`page.route`, `waitForURL`): a pattern relative to the
//! page's target is joined to it, then the glob becomes a regular expression that both
//! JavaScript's `RegExp` and the `regex` crate accept. A port of Playwright 1.64's
//! `resolveGlobBase` and `globToRegexPattern` (packages/isomorphic/urlMatch.ts).

/// The regular expression that matches whole URLs for `glob`, resolved against `base`. A
/// nested or unmatched brace is an error.
pub fn pattern(base: &url::Url, glob: &str) -> Result<String, String> {
    to_regex(&resolve(base, glob))
}

/// Characters a glob takes literally that a regular expression would not.
const ESCAPED: &str = "$^+.*()|\\?{}[]";

/// `\` escapes the next character, `*` matches within a path segment, `**` across `/`, `**/`
/// any number of whole segments, `{a,b}` either word; `?` and the rest are literal.
fn to_regex(glob: &str) -> Result<String, String> {
    let invalid = |why: &str| format!("invalid glob {glob:?}: {why}");
    let chars: Vec<char> = glob.chars().collect();
    let mut tokens = String::from("^");
    let mut in_group = false;
    let mut index = 0;
    while index < chars.len() {
        let char = chars[index];
        if char == '\\' && index + 1 < chars.len() {
            index += 1;
            push_literal(&mut tokens, chars[index]);
        } else if char == '*' {
            let before = index.checked_sub(1).map(|before| chars[before]);
            let mut stars = 1;
            while chars.get(index + 1) == Some(&'*') {
                stars += 1;
                index += 1;
            }
            if stars == 1 {
                tokens.push_str("([^/]*)");
            } else if chars.get(index + 1) == Some(&'/') {
                tokens.push_str(if before == Some('/') { "((.+/)|)" } else { "(.*/)" });
                index += 1;
            } else {
                tokens.push_str("(.*)");
            }
        } else if char == '{' {
            if in_group {
                return Err(invalid("nested '{' is not supported"));
            }
            in_group = true;
            tokens.push('(');
        } else if char == '}' {
            if !in_group {
                return Err(invalid("unmatched '}'"));
            }
            in_group = false;
            tokens.push(')');
        } else if char == ',' {
            tokens.push_str(if in_group { "|" } else { "\\," });
        } else {
            push_literal(&mut tokens, char);
        }
        index += 1;
    }
    if in_group {
        return Err(invalid("unmatched '{'"));
    }
    tokens.push('$');
    Ok(tokens)
}

fn push_literal(tokens: &mut String, char: char) {
    if ESCAPED.contains(char) {
        tokens.push('\\');
    }
    tokens.push(char);
}

/// Joins a relative glob to `base` with its glob tokens kept: each path segment that holds
/// `*`, `?`, `{`, `}` or `\` is swapped for a placeholder before the join and put back after
/// it, in lower case inside the origin. A glob that starts with `*` stays as it is, and so does
/// one with an about:, data:, chrome:, edge: or file: scheme.
fn resolve(base: &url::Url, glob: &str) -> String {
    if glob.starts_with('*') {
        return glob.to_owned();
    }
    let glob = glob.replace("\\\\?", "?");
    let plain = ["about:", "data:", "chrome:", "edge:", "file:"];
    if plain.iter().any(|scheme| glob.starts_with(scheme)) {
        return glob;
    }
    let mut tokens: Vec<(String, String)> = Vec::new();
    let mut map = |original: &str, placeholder: String| {
        if original.is_empty() {
            return String::new();
        }
        match tokens.iter_mut().find(|(known, _)| *known == placeholder) {
            Some(token) => token.1 = original.to_owned(),
            None => tokens.push((placeholder.clone(), original.to_owned())),
        }
        placeholder
    };
    let segments = glob.split('/').enumerate().map(|(index, segment)| {
        if matches!(segment, "." | ".." | "") {
            segment.to_owned()
        } else if index == 0 && segment.ends_with(':') {
            match segment.contains(['*', '{']) {
                true => map(segment, "http:".into()),
                false => segment.to_owned(),
            }
        } else if !segment.contains(['*', '?', '{', '}', '\\']) {
            segment.to_owned()
        } else if let Some(question) = segment.find('?') {
            let prefix = map(&segment[..question], format!("$_{index}_$"));
            prefix + &map(&segment[question..], format!("?$_{index}_$"))
        } else {
            map(segment, format!("$_{index}_$"))
        }
    });
    let relative = segments.collect::<Vec<_>>().join("/");
    let (mut resolved, origin) = match base.join(&relative) {
        Ok(url) => (url.to_string(), Some(url.origin().ascii_serialization())),
        Err(_) => (relative, None),
    };
    for (placeholder, original) in tokens {
        let lower = origin.as_ref().is_some_and(|origin| origin.contains(&placeholder));
        let original = if lower { original.to_lowercase() } else { original };
        resolved = resolved.replacen(&placeholder, &original, 1);
    }
    resolved
}

#[cfg(test)]
mod tests {
    /// Cases after Playwright's tests/page/interception.spec.ts: the base ("" for the glob
    /// alone, as its `globToRegex` cases), the glob, a URL and whether it matches.
    #[test]
    fn matches_as_playwright() {
        let cases = [
            ("", "**/*.js", "https://a.dev:8080/foo.js", true),
            ("", "**/*.css", "https://a.dev:8080/foo.js", false),
            ("", "*.js", "https://a.dev:8080/foo.js", false),
            ("", "https://**/*.js", "https://a.dev:8080/foo.js", true),
            ("", "**/{a,b}.js", "https://a.dev/b.js", true),
            ("", "**/{a,b}.js", "https://a.dev/c.js", false),
            ("", "**/*.{png,jpg,jpeg}", "https://a.dev/c.jpeg", true),
            ("", "**/*.{png,jpg,jpeg}", "https://a.dev/c.css", false),
            ("", "foo*", "foo.js", true),
            ("", "foo*", "foo/bar.js", false),
            ("", "http://a.dev/signin-oidc*", "http://a.dev/signin-oidc/foo", false),
            ("", "http://a.dev/signin-oidc*", "http://a.dev/signin-oidcnice", true),
            ("", "**/s.html?**id=[a-z]**", "http://a.dev/b/s.html?id=[a-z]-e3&b", true),
            ("", "**/s.html?id=*", "http://a.dev/s.html!id=1", false),
            ("", "/**/a", "/a", true),
            ("", "/**/a", "/b/c/a", true),
            ("", "**/a,b", "/a,b", true),
            ("", "\\?\\{\\}\\[\\]$^+.()|\\\\\\*", "?{}[]$^+.()|\\*", true),
            ("http://a.dev", "http://a.dev", "http://a.dev/", true),
            ("http://a.dev", "h*://a.dev", "http://a.dev/", true),
            ("http://a.dev", "http://*.a.dev?x=y", "http://api.a.dev/?x=y", true),
            ("http://a.dev", "http://a.?ev", "http://a.dev/", false),
            ("http://a.dev", "http://b.dev/?imple/path.js", "http://b.dev/Simple/path.js", false),
            ("http://a.dev", "?x=y", "http://a.dev/?x=y", true),
            ("http://a.dev/foo/", "bar?x=y", "http://a.dev/foo/bar?x=y", true),
            ("http://a.dev/foo/", "./bar", "http://a.dev/foo/bar", true),
            ("http://a.dev/foo/", "../bar", "http://a.dev/bar", true),
            ("http://a.dev/foo/", "./*/baz", "http://a.dev/foo/x/baz", true),
            ("http://a.dev/foo/", "#/settings", "http://a.dev/foo/#/settings", true),
            ("http://a.dev/", "HTTP://A.DEV/{A,B}", "http://a.dev/B", true),
            ("http://a.dev/", "**/{x,y}", "http://a.dev/y", true),
        ];
        for (base, glob, url, expected) in cases {
            let pattern = match base {
                "" => super::to_regex(glob),
                base => super::pattern(&url::Url::parse(base).unwrap(), glob),
            };
            let pattern = pattern.unwrap();
            let matched = regex::Regex::new(&pattern).unwrap().is_match(url);
            assert_eq!(matched, expected, "{glob} on {url} ({pattern})");
        }
        for glob in ["**/{a,{b,c}}", "**/a}", "**/{a,b"] {
            assert!(super::to_regex(glob).is_err(), "{glob}");
        }
    }
}
