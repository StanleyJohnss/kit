//! The REFs of `kit docs`: a section by a link's target, an anchor or its heading, lines by
//! number as `rg -n` prints them, or a whole file.

use std::sync::LazyLock;

use anyhow::Result;
use percent_encoding::percent_decode_str;
use regex::Regex;

use super::{Doc, Docs, Loc, Lookup, Place, closest};
use crate::markdown::{self, Heading};
use crate::output::usage;

/// What a REF names in a file of the library.
#[derive(Clone, Copy, PartialEq)]
pub enum Target {
    /// The section under a heading: the file's and the heading's index.
    Section(usize, usize),
    /// Lines from FROM to TO, counted from 1.
    Lines(usize, usize, usize),
    /// A whole file.
    File(usize),
}

/// The files a call has read, each once.
#[derive(Default)]
pub struct Library {
    pub docs: Vec<Doc>,
    locs: Vec<Loc>,
    /// Whether every doc of the project is read, for a REF without a path.
    whole: bool,
}

impl Library {
    /// The index of the file at `loc`, read the first time.
    pub fn load(&mut self, docs: &Docs, loc: &Loc) -> Result<usize> {
        if let Some(index) = self.locs.iter().position(|known| known == loc) {
            return Ok(index);
        }
        let [doc] = <[Doc; 1]>::try_from(docs.read(std::slice::from_ref(loc))?)
            .unwrap_or_else(|_| unreachable!("one file read"));
        self.docs.push(doc);
        self.locs.push(loc.clone());
        Ok(self.docs.len() - 1)
    }

    /// The indexes of the project's docs, the unread ones read in one go.
    pub fn everything(&mut self, docs: &Docs) -> Result<Vec<usize>> {
        let listed: Vec<Loc> = docs.listed()?.into_iter().map(Loc::Rel).collect();
        if !self.whole {
            let new: Vec<Loc> =
                listed.iter().filter(|loc| !self.locs.contains(loc)).cloned().collect();
            self.docs.extend(docs.read(&new)?);
            self.locs.extend(new);
            self.whole = true;
        }
        Ok(listed
            .iter()
            .filter_map(|loc| self.locs.iter().position(|known| known == loc))
            .collect())
    }
}

/// `PATH:LINE` or `PATH:FROM-TO`, also with `rg -n`'s `:text` after it.
static LINES: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(.+?):(\d+)(?:-(\d+))?(?::.*)?$").expect("valid regex"));

/// A Markdown link, an image's included: its target is the part in parentheses.
static LINK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^!?\[.*\]\((.*)\)$").expect("valid regex"));

/// A Gitea URL of a file: its path in the repository follows the branch, tag or commit.
static GITEA: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^https?://.*?/src/(?:branch|tag|commit)/[^/]+/(.+)$").expect("valid regex")
});

/// What `raw` names, reading the files it needs into `library`.
pub fn resolve(docs: &Docs, library: &mut Library, raw: &str) -> Result<Target> {
    let text = target(raw.trim());
    let text = text.strip_prefix("./").unwrap_or(&text);
    if let Some(found) = LINES.captures(text)
        && let Lookup::Found(Place::File(loc)) = docs.lookup(&found[1])?
    {
        let doc = library.load(docs, &loc)?;
        let number = |at: usize| found.get(at).map(|n| n.as_str().parse::<usize>().unwrap_or(0));
        return lines(&library.docs[doc], doc, number(2).unwrap_or(0), number(3), raw);
    }
    if let Some((title, level)) = heading_ref(text) {
        return by_heading(docs, library, title, Some(level), raw);
    }
    if let Some((path, anchor)) = text.split_once('#') {
        let anchor = percent_decode_str(anchor).decode_utf8_lossy().into_owned();
        if path.is_empty() {
            return by_anchor(docs, library, None, &anchor, raw);
        }
        if looks_like_path(path) || matches!(docs.lookup(path)?, Lookup::Found(_)) {
            return match anchor.is_empty() {
                true => file(docs, library, path, raw),
                false => by_anchor(docs, library, Some(path), &anchor, raw),
            };
        }
    } else if looks_like_path(text) || !matches!(docs.lookup(text)?, Lookup::Missing(_)) {
        return file(docs, library, text, raw);
    }
    by_heading(docs, library, text, None, raw)
}

/// Resolves a `--section` selector (heading line, `#anchor`, heading title, anchor slug, or
/// section number) within `files`, or across all project docs when `files` is None. Without
/// `files`, a selector holding `PATH#anchor` resolves as a full REF.
pub fn resolve_section(
    docs: &Docs,
    library: &mut Library,
    files: Option<&[usize]>,
    raw: &str,
) -> Result<Target> {
    let text = raw.trim();
    if text.is_empty() {
        return Err(usage("--section: no section text"));
    }
    if files.is_none() && !text.starts_with('#') && text.contains('#') {
        return resolve(docs, library, raw);
    }
    let scope = match files {
        Some(files) => files.to_vec(),
        None => library.everything(docs)?,
    };
    if let Some((title, level)) = heading_ref(text) {
        if title.is_empty() {
            return Err(usage(format!("{raw}: no heading text")));
        }
        let found = matches(library, &scope, titled(title, Some(level)));
        return pick(library, &scope, found, raw, title, |heading| heading.title.clone());
    }
    if let Some(anchor) = text.strip_prefix('#') {
        let anchor = percent_decode_str(anchor).decode_utf8_lossy();
        if anchor.is_empty() {
            return Err(usage(format!("{raw}: no anchor text")));
        }
        let found = anchor_tests(&anchor)
            .into_iter()
            .map(|test| matches(library, &scope, test))
            .find(|found| !found.is_empty())
            .unwrap_or_default();
        return pick(library, &scope, found, raw, &anchor, |heading| heading.slug.clone());
    }
    let mut found = matches(library, &scope, titled(text, None));
    if found.is_empty() {
        let decoded = percent_decode_str(text).decode_utf8_lossy();
        found = anchor_tests(&decoded)
            .into_iter()
            .map(|test| matches(library, &scope, test))
            .find(|found| !found.is_empty())
            .unwrap_or_default();
    }
    pick(library, &scope, found, raw, text, |heading| heading.title.clone())
}

/// The path and anchor of a link pasted whole, `<target>`, `target "title"` or a Gitea URL;
/// anything else as it is.
fn target(text: &str) -> String {
    let inner = LINK.captures(text).map_or(text, |found| found.get(1).map_or("", |m| m.as_str()));
    let inner = inner.trim();
    let inner = match inner.strip_prefix('<').and_then(|rest| rest.split_once('>')) {
        Some((inside, _)) => inside,
        None if inner.len() < text.len() => inner.split_whitespace().next().unwrap_or(""),
        None => inner,
    };
    match GITEA.captures(inner) {
        Some(found) => found[1].to_owned(),
        None => inner.to_owned(),
    }
}

fn looks_like_path(text: &str) -> bool {
    text.contains('/') || text.ends_with(".md") || text.ends_with(".markdown")
}

/// A whole file, which a REF without an anchor names.
fn file(docs: &Docs, library: &mut Library, path: &str, raw: &str) -> Result<Target> {
    match docs.lookup(path)? {
        Lookup::Found(Place::File(loc)) => Ok(Target::File(library.load(docs, &loc)?)),
        Lookup::Found(Place::Folder(_)) => {
            Err(usage(format!("{raw}: a folder; kit docs toc maps its files")))
        }
        Lookup::Several(found) => Err(usage(format!("{raw}: several files: {}", found.join(", ")))),
        Lookup::Missing(near) => Err(usage(format!("{raw}: no such file{}", super::among(&near)))),
    }
}

/// The lines FROM to TO of a file; without TO, the innermost section that holds FROM, or the
/// text before the first heading.
fn lines(doc: &Doc, index: usize, from: usize, to: Option<usize>, raw: &str) -> Result<Target> {
    let count = doc.lines();
    if from == 0 || from > count || to.is_some_and(|to| to < from) {
        return Err(usage(format!("{raw}: {} has lines 1-{count}", doc.path)));
    }
    if let Some(to) = to {
        return Ok(Target::Lines(index, from, to.min(count)));
    }
    match chain(doc, from).last() {
        Some(&heading) => Ok(Target::Section(index, heading)),
        None => match doc.headings.first() {
            Some(first) => Ok(Target::Lines(index, 1, first.line - 1)),
            None => Ok(Target::File(index)),
        },
    }
}

/// The indexes of the headings whose sections hold `line`, outermost first.
pub fn chain(doc: &Doc, line: usize) -> Vec<usize> {
    let mut stack: Vec<usize> = Vec::new();
    for (index, heading) in doc.headings.iter().enumerate().take_while(|(_, h)| h.line <= line) {
        while stack.last().is_some_and(|&top| doc.headings[top].level >= heading.level) {
            stack.pop();
        }
        stack.push(index);
    }
    stack
}

/// The section under `anchor`, in the file `path` names or in any doc.
fn by_anchor(
    docs: &Docs,
    library: &mut Library,
    path: Option<&str>,
    anchor: &str,
    raw: &str,
) -> Result<Target> {
    let files = match path.map(|path| docs.lookup(path)).transpose()? {
        None => library.everything(docs)?,
        Some(Lookup::Found(Place::File(loc))) => vec![library.load(docs, &loc)?],
        Some(Lookup::Found(Place::Folder(_))) => {
            return Err(usage(format!("{raw}: a folder, not a file")));
        }
        Some(Lookup::Several(found)) => {
            let locs: Vec<Loc> = found.into_iter().map(Loc::Rel).collect();
            locs.iter().map(|loc| library.load(docs, loc)).collect::<Result<_>>()?
        }
        Some(Lookup::Missing(near)) => {
            let near = super::among(&near);
            return Err(usage(format!("{raw}: no such file{near}")));
        }
    };
    let mut found = anchor_tests(anchor).into_iter().map(|test| matches(library, &files, test));
    let found = found.find(|found| !found.is_empty()).unwrap_or_default();
    pick(library, &files, found, raw, anchor, |heading| heading.slug.clone())
}

/// Whether a heading is the one an anchor names, by one of `anchor_tests`.
type AnchorTest<'a> = Box<dyn Fn(&Heading) -> bool + 'a>;

/// The tests of a heading `anchor` names, in the order kit tries them: the anchor as written,
/// then in any case, then without Gitea's `user-content-` prefix in either, where a heading
/// without an anchor has none to match; a section number last, `#7` or `#2.1`: the heading
/// whose title starts with it (`## 7. Bonus`, `### 2.1 Colors`), then for digits alone the
/// one whose anchor starts with them and a dash (`#22`, `22-typography`).
fn anchor_tests(anchor: &str) -> [AnchorTest<'_>; 6] {
    let bare = anchor.strip_prefix("user-content-");
    let number = anchor.starts_with(|c: char| c.is_ascii_digit())
        && anchor.bytes().all(|byte| byte.is_ascii_digit() || byte == b'.');
    let digits = number && !anchor.contains('.');
    [
        Box::new(move |h| !h.slug.is_empty() && h.slug == anchor),
        Box::new(move |h| !h.slug.is_empty() && same(&h.slug, anchor)),
        Box::new(move |h| !h.slug.is_empty() && bare.is_some_and(|bare| h.slug == bare)),
        Box::new(move |h| !h.slug.is_empty() && bare.is_some_and(|bare| same(&h.slug, bare))),
        Box::new(move |h| number && numbered(&h.title, anchor.trim_end_matches('.'))),
        Box::new(move |h| {
            digits && h.slug.strip_prefix(anchor).is_some_and(|rest| rest.starts_with('-'))
        }),
    ]
}

/// The heading of `doc` that `anchor` names, in the order `show` looks (`anchor_tests`): as
/// written, then in any case, then without Gitea's `user-content-` in either, then by section
/// number; headings without an anchor match only by number.
pub fn anchored<'a>(doc: &'a Doc, anchor: &str) -> Option<&'a Heading> {
    anchor_at(&doc.headings, anchor).map(|at| &doc.headings[at])
}

/// The index of the heading `anchor` names among `headings`, looked up as `anchored` does.
pub(crate) fn anchor_at(headings: &[Heading], anchor: &str) -> Option<usize> {
    anchor_tests(anchor).iter().find_map(|test| headings.iter().position(test))
}

/// Whether a heading's title starts with the section number `number`, then a dot or a
/// parenthesis or nothing, then a space or its end: `7. Bonus` and `7 Bonus` for 7, never
/// `7.1 Colors` or `17. Wheel`.
fn numbered(title: &str, number: &str) -> bool {
    let Some(rest) = title.strip_prefix(number) else { return false };
    let rest = rest.strip_prefix(['.', ')']).unwrap_or(rest);
    rest.is_empty() || rest.starts_with(char::is_whitespace)
}

/// Whether two anchors are the same in any case.
fn same(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

/// The section under a heading titled `title`, in any case and with or without its marks, at
/// `level` when the REF gives one.
fn by_heading(
    docs: &Docs,
    library: &mut Library,
    title: &str,
    level: Option<usize>,
    raw: &str,
) -> Result<Target> {
    if title.is_empty() {
        return Err(usage(format!("{raw}: no heading text")));
    }
    let files = library.everything(docs)?;
    let found = matches(library, &files, titled(title, level));
    pick(library, &files, found, raw, title, |heading| heading.title.clone())
}

/// The title and level of a REF written as a heading line, `## Title` or `# Title`; None for
/// anything else, `#anchor` among them.
pub(crate) fn heading_ref(text: &str) -> Option<(&str, usize)> {
    let hashes = text.bytes().take_while(|&byte| byte == b'#').count();
    let marked = hashes >= 2 || (hashes == 1 && text[1..].starts_with([' ', '\t']));
    marked.then(|| (text[hashes..].trim(), hashes))
}

/// Whether a heading is titled `title`, in any case and with or without its marks, at `level`
/// when one is given.
pub(crate) fn titled(title: &str, level: Option<usize>) -> impl Fn(&Heading) -> bool {
    let (lower, anchor) = (title.to_lowercase(), markdown::anchor(title));
    move |heading| {
        level.is_none_or(|level| heading.level == level)
            && (heading.title.to_lowercase() == lower
                || (!anchor.is_empty() && heading.anchor == anchor))
    }
}

/// The (file, heading) pairs of `files` whose headings `wanted` takes.
fn matches(
    library: &Library,
    files: &[usize],
    wanted: impl Fn(&Heading) -> bool,
) -> Vec<(usize, usize)> {
    let mut found = Vec::new();
    for &file in files {
        let headings = library.docs[file].headings.iter().enumerate();
        found.extend(headings.filter(|(_, heading)| wanted(heading)).map(|(at, _)| (file, at)));
    }
    found
}

/// The one section found, or an error that lists the sections found, or the closest ones by
/// `key` when none.
fn pick(
    library: &Library,
    files: &[usize],
    found: Vec<(usize, usize)>,
    raw: &str,
    query: &str,
    key: impl Fn(&Heading) -> String,
) -> Result<Target> {
    let reference = |(file, at): (usize, usize)| {
        let doc = &library.docs[file];
        doc.reference(&doc.headings[at])
    };
    match found[..] {
        [(file, at)] => Ok(Target::Section(file, at)),
        [] => {
            let all: Vec<(String, String)> = files
                .iter()
                .flat_map(|&file| (0..library.docs[file].headings.len()).map(move |at| (file, at)))
                .map(|(file, at)| (key(&library.docs[file].headings[at]), reference((file, at))))
                .collect();
            let keys: Vec<&str> = all.iter().map(|(key, _)| key.as_str()).collect();
            let near: Vec<&str> = closest(query, keys.iter().copied(), 3)
                .into_iter()
                .filter_map(|key| all.iter().find(|(own, _)| own == key).map(|(_, r)| r.as_str()))
                .collect();
            Err(usage(format!("{raw}: no such section{}", super::among(&near))))
        }
        _ => {
            let several: Vec<String> = found.into_iter().map(reference).collect();
            Err(usage(format!("{raw}: several sections: {}", several.join(", "))))
        }
    }
}
