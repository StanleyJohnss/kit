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

/// Where a glob token stands in the resolved URL, which decides how its literal text is
/// encoded.
#[derive(Clone, Copy)]
enum Part {
    Host,
    Path,
    Query,
    Fragment,
}

/// Joins a relative glob to `base`. Each glob token (a run of `*`, a `{…}` group, a `\` escape,
/// a scheme or host that holds one) is swapped for a placeholder before the join, so the join
/// percent-encodes the literal text as the browser does, and put back after it with its own
/// literal text encoded for the part of the URL it stands in. Glob characters from `base` are
/// escaped. A glob that starts with `*` stays as it is, and so does one with an about:, data:,
/// chrome:, edge: or file: scheme.
fn resolve(base: &url::Url, glob: &str) -> Result<String, String> {
    if glob.starts_with('*') {
        return Ok(glob.to_owned());
    }
    let glob = glob.replace("\\\\?", "?");
    let plain = ["about:", "data:", "chrome:", "edge:", "file:"];
    if plain.iter().any(|scheme| glob.starts_with(scheme)) {
        return Ok(glob);
    }
    // A placeholder prefix that neither text holds in any case; the `x` after the number ends
    // it, so no placeholder is a substring of another.
    let texts = format!("{} {}", glob.to_lowercase(), base.as_str().to_lowercase());
    let mut mark = String::from("kitglob");
    while texts.contains(&mark) {
        mark.push('q');
    }
    let mut tokens: Vec<&str> = Vec::new();
    let mut relative = String::new();
    let mut hold = |relative: &mut String, token| {
        relative.push_str(&format!("{mark}{}x", tokens.len()));
        tokens.push(token);
    };
    let mut rest = glob.as_str();
    let first = rest.split('/').next().unwrap_or_default();
    let glob_scheme = first.ends_with(':') && first.contains(['*', '{']);
    if first.ends_with(':') {
        relative.push_str(if glob_scheme { "http:" } else { first });
        rest = &rest[first.len()..];
    }
    if let Some(after) = rest.strip_prefix("//") {
        let host = &after[..host_length(after)?];
        if host.contains(['*', '{', '}', '\\']) {
            relative.push_str("//");
            hold(&mut relative, host);
            rest = &after[host.len()..];
        }
    }
    while let Some(char) = rest.chars().next() {
        // An escaped `?` still starts the query, as Playwright splits at it.
        if let Some(after) = rest.strip_prefix("\\?") {
            relative.push('?');
            rest = after;
        } else if let Some(length) = token_length(rest)? {
            hold(&mut relative, &rest[..length]);
            rest = &rest[length..];
        } else {
            relative.push(char);
            rest = &rest[char.len_utf8()..];
        }
    }
    let url = base.join(&relative).map_err(|error| error.to_string())?;
    let text = url.as_str();
    let path = url[..url::Position::BeforePath].len();
    let query = url[..url::Position::AfterPath].len();
    let fragment = url[..url::Position::AfterQuery].len();
    let mut out = String::new();
    let mut resolved = text;
    if glob_scheme {
        out.push_str(&restore(&url, first, Part::Host)?);
        resolved = resolved.strip_prefix("http:").unwrap_or(resolved);
    }
    while let Some(char) = resolved.chars().next() {
        let offset = text.len() - resolved.len();
        let token = resolved.strip_prefix(mark.as_str()).and_then(|after| {
            let (number, after) = after.split_once('x')?;
            Some((*tokens.get(number.parse::<usize>().ok()?)?, after))
        });
        if let Some((token, after)) = token {
            let part = match offset {
                offset if offset < path => Part::Host,
                offset if offset < query => Part::Path,
                offset if offset < fragment => Part::Query,
                _ => Part::Fragment,
            };
            out.push_str(&restore(&url, token, part)?);
            resolved = after;
        } else {
            escape_into(&mut out, char);
            resolved = &resolved[char.len_utf8()..];
        }
    }
    Ok(out)
}

/// Escapes a character that `to_regex` would read as glob syntax.
fn escape_into(out: &mut String, char: char) {
    if "*{},\\".contains(char) {
        out.push('\\');
    }
    out.push(char);
}

/// The length of the glob token at the start of `text`, if one starts there.
fn token_length(text: &str) -> Result<Option<usize>, String> {
    let mut chars = text.chars();
    Ok(match chars.next() {
        Some('\\') => Some(1 + chars.next().map_or(0, char::len_utf8)),
        Some('*') => Some(text.len() - text.trim_start_matches('*').len()),
        Some('{') => Some(group_length(text)?),
        Some('}') => Some(1),
        _ => None,
    })
}

/// The length of the `{…}` group at the start of `text`, through its first unescaped `}`, or
/// all of `text` without one (`to_regex` then reports the unmatched `{`).
fn group_length(text: &str) -> Result<usize, String> {
    let mut chars = text.char_indices().skip(1);
    while let Some((index, char)) = chars.next() {
        match char {
            '\\' => _ = chars.next(),
            '{' => return Err("nested '{' is not supported".into()),
            '}' => return Ok(index + 1),
            _ => {}
        }
    }
    Ok(text.len())
}

/// The length of the host and port at the start of `text`. A glob token there that reaches
/// into the path, query or fragment is an error.
fn host_length(text: &str) -> Result<usize, String> {
    let mut index = 0;
    while let Some(char) = text[index..].chars().next() {
        if "/?#".contains(char) {
            break;
        }
        match token_length(&text[index..])? {
            Some(length) if text[index..index + length].contains(['/', '?', '#']) => {
                let token = &text[index..index + length];
                return Err(format!("{token:?} reaches from the host into the path"));
            }
            Some(length) => index += length,
            None => index += char.len_utf8(),
        }
    }
    Ok(index)
}

/// A glob token with its literal text encoded as the URL parser encodes `part`.
fn restore(url: &url::Url, token: &str, part: Part) -> Result<String, String> {
    let mut out = String::new();
    let mut literal = String::new();
    let mut in_group = false;
    let mut chars = token.chars();
    while let Some(char) = chars.next() {
        let syntax = match char {
            '\\' => {
                literal.push(chars.next().unwrap_or('\\'));
                continue;
            }
            '{' | '}' => {
                in_group = char == '{';
                true
            }
            ',' => in_group,
            '*' => true,
            _ => false,
        };
        if syntax {
            for char in encode(url, &std::mem::take(&mut literal), part)?.chars() {
                escape_into(&mut out, char);
            }
            out.push(char);
        } else {
            literal.push(char);
        }
    }
    for char in encode(url, &literal, part)?.chars() {
        escape_into(&mut out, char);
    }
    Ok(out)
}

/// Literal text of a glob token as the URL parser writes it in `part` of `url`.
fn encode(url: &url::Url, text: &str, part: Part) -> Result<String, String> {
    if text.is_empty() {
        return Ok(String::new());
    }
    let mut url = url.clone();
    match part {
        Part::Host if !text.is_ascii() => {
            Err(format!("{text:?}: a host with glob characters takes ASCII only (punycode)"))
        }
        Part::Host => Ok(text.to_lowercase()),
        Part::Path if text.contains(['?', '#']) => {
            Err(format!("{text:?}: '?' and '#' in a glob token cannot stay in the path"))
        }
        Part::Path => {
            url.set_path(&format!("/{text}"));
            Ok(url.path()[1..].to_owned())
        }
        Part::Query if text.contains('#') => {
            Err(format!("{text:?}: '#' in a glob token cannot stay in the query"))
        }
        Part::Query => {
            url.set_query(Some(text));
            Ok(url.query().unwrap_or_default().to_owned())
        }
        Part::Fragment => {
            url.set_fragment(Some(text));
            Ok(url.fragment().unwrap_or_default().to_owned())
        }
    }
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
            ("", "https://**/*.js", "https://a.dev:8080/foo.js", true),
            ("", "**/{a,b}.js", "https://a.dev/b.js", true),
            ("", "**/{a,b}.js", "https://a.dev/c.js", false),
            ("", "**/*.{png,jpg,jpeg}", "https://a.dev/c.jpeg", true),
            ("", "**/*.{png,jpg,jpeg}", "https://a.dev/c.css", false),
            ("", "foo*", "foo.js", true),
            ("", "foo*", "foo/bar.js", false),
            ("", "http://a.dev/signin-oidc*", "http://a.dev/signin-oidc/foo", false),
            ("", "http://a.dev/signin-oidc*", "http://a.dev/signin-oidcnice", true),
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
            ("http://a.dev", "http://a.dev:*/x", "http://a.dev:8080/x", true),
            ("http://a.dev", "http://*.A.dev/", "http://x.a.dev/", true),
            ("http://a.dev", "http://*.KITGLOB.dev/", "http://x.kitglob.dev/", true),
            ("http://a.dev", "?x=y", "http://a.dev/?x=y", true),
            ("http://a.dev/foo/", "bar?x=y", "http://a.dev/foo/bar?x=y", true),
            ("http://a.dev/foo/", "./bar", "http://a.dev/foo/bar", true),
            ("http://a.dev/foo/", "../bar", "http://a.dev/bar", true),
            ("http://a.dev/foo/", "./*/baz", "http://a.dev/foo/x/baz", true),
            ("http://a.dev/foo/", "./**/baz", "http://a.dev/foo/baz", true),
            ("http://a.dev/foo/", "#/settings", "http://a.dev/foo/#/settings", true),
            ("http://a.dev/", "HTTP://A.DEV/{A,B}", "http://a.dev/B", true),
            ("http://a.dev/", "/s.html\\?id=1", "http://a.dev/s.html?id=1", true),
            ("http://a.dev/", "/search?q=hello world", "http://a.dev/search?q=hello%20world", true),
            ("http://a.dev/", "/café/*?n=O'Brien", "http://a.dev/caf%C3%A9/x?n=O%27Brien", true),
            ("http://a.dev/", "/{a b,é}?q={x y,z}", "http://a.dev/%C3%A9?q=x%20y", true),
            ("http://a.dev/", "/x\\ y/\\{a", "http://a.dev/x%20y/%7Ba", true),
            ("http://a.dev/", "/{a\\},b}", "http://a.dev/a%7D", true),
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
        let bad = ["**/{a,{b,c}}", "/a}", "/{a,b", "http://[x/*", "http://{a.dev/x,b.dev/y}"];
        for glob in bad.into_iter().chain(["/{a?b,c}", "http://*.é.dev/"]) {
            assert!(super::pattern(&base, glob).is_err(), "{glob}");
        }
        let blank = url::Url::parse("about:blank").unwrap();
        assert!(super::pattern(&blank, "./*").is_err());
    }
}
