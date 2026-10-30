//! URL globs as Playwright reads them (`page.route`, `waitForURL`): a pattern relative to the
//! page's target is joined to it, then the glob becomes a regular expression that both
//! JavaScript's `RegExp` and the `regex` crate accept. A port of Playwright 1.64's
//! `resolveGlobBase` and `globToRegexPattern` (packages/isomorphic/urlMatch.ts), except that a
//! glob the target cannot resolve is an error, and only the glob's own text carries glob syntax.

/// The regular expression that matches whole URLs for `glob`, resolved against `base`. A
/// nested or unmatched brace, or a glob that `base` cannot resolve, is an error.
pub fn pattern(base: &url::Url, glob: &str) -> Result<String, String> {
    to_regex(&resolve(base, glob)?)
}

/// Characters a glob takes literally that a regular expression would not.
const ESCAPED: &str = "$^+.*()|\\?{}[]";

/// `\` escapes the next character, `*` matches within a path segment, `**` across `/`, `**/`
/// any number of whole segments, `{a,b}` either word; `?` and the rest are literal.
fn to_regex(glob: &str) -> Result<String, String> {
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
                return Err("nested '{' is not supported".into());
            }
            in_group = true;
            tokens.push('(');
        } else if char == '}' {
            if !in_group {
                return Err("unmatched '}'".into());
            }
            in_group = false;
            tokens.push(')');
        } else if char == ',' {
            tokens.push(if in_group { '|' } else { ',' });
        } else {
            push_literal(&mut tokens, char);
        }
        index += 1;
    }
    if in_group {
        return Err("unmatched '{'".into());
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

/// Joins a relative glob to `base`. Each glob token (a run of `*`, a `{…}` group, a `\` escape,
/// a scheme or host that holds one) is swapped for a placeholder before the join and put back
/// after it, in lower case inside the origin, so the join percent-encodes the literal text as
/// the browser does. Glob characters from `base` are escaped. A glob that starts with `*`
/// stays as it is, and so does one with an about:, data:, chrome:, edge: or file: scheme.
fn resolve(base: &url::Url, glob: &str) -> Result<String, String> {
    if glob.starts_with('*') {
        return Ok(glob.to_owned());
    }
    let glob = glob.replace("\\\\?", "?");
    let plain = ["about:", "data:", "chrome:", "edge:", "file:"];
    if plain.iter().any(|scheme| glob.starts_with(scheme)) {
        return Ok(glob);
    }
    // A placeholder prefix that neither text holds; the `x` after the number ends it.
    let mut mark = String::from("kitglob");
    while glob.contains(&mark) || base.as_str().contains(&mark) {
        mark.push('q');
    }
    let globby = |text: &str| text.contains(['*', '{', '}', '\\']);
    let mut tokens: Vec<&str> = Vec::new();
    let mut relative = String::new();
    let mut rest = glob.as_str();
    let first = rest.split('/').next().unwrap_or_default();
    let glob_scheme = first.ends_with(':') && first.contains(['*', '{']);
    if first.ends_with(':') {
        relative.push_str(if glob_scheme { "http:" } else { first });
        rest = &rest[first.len()..];
    }
    if let Some(after) = rest.strip_prefix("//") {
        let host = &after[..after.find(['/', '?', '#']).unwrap_or(after.len())];
        if globby(host) {
            relative.push_str(&format!("//{mark}{}x", tokens.len()));
            tokens.push(host);
            rest = &after[host.len()..];
        }
    }
    while let Some(char) = rest.chars().next() {
        let length = match char {
            '\\' => 1 + rest[1..].chars().next().map_or(0, char::len_utf8),
            '*' => rest.len() - rest.trim_start_matches('*').len(),
            '{' => rest.find('}').map_or(rest.len(), |close| close + 1),
            '}' => 1,
            _ => {
                relative.push(char);
                rest = &rest[char.len_utf8()..];
                continue;
            }
        };
        relative.push_str(&format!("{mark}{}x", tokens.len()));
        tokens.push(&rest[..length]);
        rest = &rest[length..];
    }
    let url = base.join(&relative).map_err(|error| error.to_string())?;
    let origin = url.origin().ascii_serialization();
    let mut resolved = url.as_str();
    let mut out = String::new();
    if glob_scheme {
        out.push_str(&first.to_lowercase());
        resolved = resolved.strip_prefix("http:").unwrap_or(resolved);
    }
    while let Some(char) = resolved.chars().next() {
        let token = resolved.strip_prefix(mark.as_str()).and_then(|after| {
            let (number, after) = after.split_once('x')?;
            let token = tokens.get(number.parse::<usize>().ok()?)?;
            Some((&resolved[..resolved.len() - after.len()], token, after))
        });
        if let Some((placeholder, token, after)) = token {
            if origin.contains(placeholder) {
                out.push_str(&token.to_lowercase());
            } else {
                out.push_str(token);
            }
            resolved = after;
        } else {
            if "*{},\\".contains(char) {
                out.push('\\');
            }
            out.push(char);
            resolved = &resolved[char.len_utf8()..];
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    /// Playwright's glob rules (after its tests/page/interception.spec.ts) and kit's own: the
    /// base ("" for the glob alone), the glob, a URL and whether it matches.
    #[test]
    fn matches_as_playwright() {
        let cases = [
            ("", "**/*.js", "https://a.dev:8080/foo.js", true),
            ("", "*.js", "https://a.dev:8080/foo.js", false),
            ("", "**/{a,b}.js", "https://a.dev/b.js", true),
            ("", "**/{a,b}.js", "https://a.dev/c.js", false),
            ("", "**/s.html?id=*", "http://a.dev/s.html!id=1", false),
            ("", "/**/a", "/a", true),
            ("", "/**/a", "/b/c/a", true),
            ("", "**/a,b", "/a,b", true),
            ("", "\\?\\{\\}\\[\\]$^+.()|\\\\\\*", "?{}[]$^+.()|\\*", true),
            ("http://a.dev", "h*://a.dev", "http://a.dev/", true),
            ("http://a.dev", "http://*.a.dev?x=y", "http://api.a.dev/?x=y", true),
            ("http://a.dev", "http://a.dev:*/x", "http://a.dev:8080/x", true),
            ("http://a.dev", "?x=y", "http://a.dev/?x=y", true),
            ("http://a.dev/foo/", "./bar", "http://a.dev/foo/bar", true),
            ("http://a.dev/foo/", "../*", "http://a.dev/bar", true),
            ("http://a.dev/foo/", "./**/baz", "http://a.dev/foo/baz", true),
            ("http://a.dev/foo/", "#/settings", "http://a.dev/foo/#/settings", true),
            ("http://a.dev/", "HTTP://A.DEV/{A,B}", "http://a.dev/B", true),
            ("http://a.dev/", "/search?q=hello world", "http://a.dev/search?q=hello%20world", true),
            ("http://a.dev/", "/café/*?n=O'Brien", "http://a.dev/caf%C3%A9/x?n=O%27Brien", true),
            ("http://a.dev/?f={a,b}", "#/x", "http://a.dev/?f={a,b}#/x", true),
            ("http://a.dev/?f={\\", "#/*", "http://a.dev/?f={\\#/x", true),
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
        let base = url::Url::parse("http://a.dev/").unwrap();
        for glob in ["**/{a,{b,c}}", "/a}", "/{a,b", "http://[x/*"] {
            assert!(super::pattern(&base, glob).is_err(), "{glob}");
        }
    }
}
