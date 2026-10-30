//! `kit wait`: waits until a URL answers, a port accepts connections, a file appears or a
//! process exits, so agents need no `sleep` or `until curl` loop. Each check repeats every
//! 200 ms until `--timeout`. A wait for markers in a file reads only what the file gained
//! since the last check.

use std::fs::{self, File};
use std::io::{self, ErrorKind, Read, Seek, SeekFrom};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream};
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use clap::ArgGroup;
use memchr::memmem;
use regex::bytes::Regex;
use serde::Serialize;

use crate::Ctx;
use crate::output::{deadline, print_json, short, size, usage};
use crate::process;

pub const POLL: Duration = Duration::from_millis(200);

/// The longest a single HTTP request or connection attempt may take.
const ATTEMPT: Duration = Duration::from_secs(5);

/// What a request that timed out saw.
const NO_ANSWER: &str = "no answer in time";

/// The most of a file a wait for markers reads at once.
const CHUNK: u64 = 1 << 20;

/// The most of an unfinished line a wait for markers keeps for the next check.
const LINE: usize = 64 << 10;

/// The bytes at the start of a file and before the end of what a wait for markers read that show
/// the file still holds what it read.
const SIGN: usize = 64;

#[derive(clap::Args)]
#[command(group(ArgGroup::new("target").required(true).args(["url", "port", "file", "pid"])))]
pub struct Args {
    /// Wait until a URL answers with --status, following redirects unless it is a 3xx.
    #[arg(long)]
    url: Option<String>,
    /// The HTTP status --url must answer with [default: 200].
    #[arg(long, value_parser = clap::value_parser!(u16).range(100..=599))]
    status: Option<u16>,
    /// Wait until 127.0.0.1 or ::1 accepts TCP connections on a port.
    #[arg(long, value_parser = clap::value_parser!(u16).range(1..))]
    port: Option<u16>,
    /// Wait until a file exists.
    #[arg(long)]
    file: Option<PathBuf>,
    /// Wait until a line of the --file holds this text; repeat it to wait for the first of
    /// several.
    #[arg(long, value_name = "TEXT")]
    contains: Vec<String>,
    /// Wait until a line of the --file matches this regular expression; may repeat.
    #[arg(long = "match", value_name = "REGEX")]
    matches: Vec<String>,
    /// Wait until a process exits.
    #[arg(long, value_parser = clap::value_parser!(i32).range(1..))]
    pid: Option<i32>,
    /// Seconds to wait before giving up.
    #[arg(long, default_value_t = 30, value_parser = clap::value_parser!(u64).range(1..))]
    timeout: u64,
}

/// What kit waits for; a `Url` whose `status` is None takes any 2xx status.
pub enum Target {
    Url { url: String, status: Option<u16>, client: reqwest::blocking::Client },
    Port(u16),
    File { path: PathBuf, markers: Vec<Marker>, scan: Mutex<Scan> },
    Pid(i32),
}

/// A text or a regular expression a line of the file must hold.
pub enum Marker {
    Text(String),
    Regex(Regex),
}

/// How far the checks have read a file: its inode, the bytes read, the first and the last of
/// them, whether the last check stopped before the end, the line they ended in the middle of
/// and whether its start was cut off, the count of whole lines, the last line that was not
/// blank and the marker found.
#[derive(Default)]
pub struct Scan {
    inode: u64,
    read: u64,
    head: Vec<u8>,
    tail: Vec<u8>,
    more: bool,
    cut: bool,
    partial: Vec<u8>,
    lines: usize,
    last: String,
    found: Option<Hit>,
}

/// A marker found: its index in the markers, its line number and the line as output.
struct Hit {
    marker: usize,
    line: usize,
    text: String,
}

#[derive(Serialize)]
struct Outcome {
    target: String,
    ready: bool,
    seconds: f64,
    /// What made the target ready, or the last thing kit saw before it gave up.
    last: String,
    /// The marker found as the text line names it, `"text"` or `/regex/`, and its line number.
    marker: Option<String>,
    line: Option<usize>,
}

pub fn run(ctx: &Ctx, args: Args) -> Result<()> {
    let timeout = Duration::from_secs(args.timeout);
    let target = Target::new(args)?;
    let start = Instant::now();
    let (ready, last) = match target.until(deadline(timeout)?) {
        Ok(ready) => (true, ready),
        Err(last) => (false, last),
    };
    let (marker, line) = target.found().unzip();
    let outcome = Outcome {
        target: target.label(),
        ready,
        seconds: start.elapsed().as_secs_f64(),
        last,
        marker,
        line,
    };
    if ctx.json {
        print_json(&outcome)?;
    } else if ready {
        println!("{} {} after {:.1}s", outcome.target, outcome.last, outcome.seconds);
    }
    if !ready {
        bail!("{}: gave up after {}s: {}", outcome.target, timeout.as_secs(), outcome.last);
    }
    Ok(())
}

impl Target {
    fn new(args: Args) -> Result<Target> {
        if args.status.is_some() && args.url.is_none() {
            return Err(usage("--status goes with --url"));
        }
        if args.file.is_none() && !(args.contains.is_empty() && args.matches.is_empty()) {
            return Err(usage("--contains and --match go with --file"));
        }
        if let Some(url) = args.url {
            return Target::url(url, Some(args.status.unwrap_or(200)));
        }
        if let Some(port) = args.port {
            return Ok(Target::Port(port));
        }
        if let Some(path) = args.file {
            let mut markers = Vec::new();
            for text in args.contains {
                if text.contains(['\n', '\r']) {
                    return Err(usage(format!("--contains {text:?}: a marker is one line")));
                }
                markers.push(Marker::Text(text));
            }
            for pattern in args.matches {
                // regex draws a diagram above the error; its last line says what is wrong.
                let regex = Regex::new(&pattern).map_err(|error| {
                    let error = error.to_string();
                    let what = error.lines().rfind(|line| !line.trim().is_empty());
                    usage(format!("--match {pattern}: {}", what.unwrap_or_default().trim()))
                })?;
                markers.push(Marker::Regex(regex));
            }
            return Ok(Target::File { path, markers, scan: Mutex::default() });
        }
        // Clap requires one of the four.
        Ok(Target::Pid(args.pid.unwrap_or_default()))
    }

    /// A check that `url` answers with `status`, or with any 2xx status for None. A redirect
    /// status is the first answer, so kit follows no redirects for it.
    pub fn url(url: String, status: Option<u16>) -> Result<Target> {
        if !http_url(&url) {
            return Err(usage(format!("--url {url}: not an http:// or https:// URL")));
        }
        // ring, a smaller build than reqwest's default provider, aws-lc.
        let _ = rustls::crypto::ring::default_provider().install_default();
        // reqwest takes the proxy from HTTPS_PROXY, HTTP_PROXY and ALL_PROXY, and leaves out
        // the hosts in NO_PROXY.
        let mut client = reqwest::blocking::Client::builder().connect_timeout(ATTEMPT);
        if status.is_some_and(|status| (300..400).contains(&status)) {
            client = client.redirect(reqwest::redirect::Policy::none());
        }
        let client = client.build()?;
        Ok(Target::Url { url, status, client })
    }

    fn label(&self) -> String {
        match self {
            Target::Url { url, .. } => url.clone(),
            Target::Port(port) => format!("port {port}"),
            Target::File { path, .. } => path.display().to_string(),
            Target::Pid(pid) => format!("pid {pid}"),
        }
    }

    /// The marker a wait for markers found, named as in its text line, with its line number.
    fn found(&self) -> Option<(String, usize)> {
        let Target::File { markers, scan, .. } = self else { return None };
        let scan = scan.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let hit = scan.found.as_ref()?;
        Some((markers[hit.marker].name(), hit.line))
    }

    /// Whether the last check of a file stopped for time before reading all of it.
    fn more(&self) -> bool {
        let Target::File { scan, .. } = self else { return false };
        scan.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).more
    }

    /// Checks every `POLL` until the target is ready or `deadline` passes. Returns what made it
    /// ready, or the last thing kit saw.
    pub fn until(&self, deadline: Instant) -> Result<String, String> {
        let mut before = None;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.check(left.min(ATTEMPT)) {
                Ok(ready) => return Ok(ready),
                Err(seen) if Instant::now() >= deadline => {
                    // The deadline cuts the last request short, so its timeout hides what the
                    // attempt before it saw.
                    return Err(match before {
                        Some(before) if seen == NO_ANSWER => before,
                        _ => seen,
                    });
                }
                Err(seen) => {
                    before = Some(seen);
                    // A file read only in part is read on at once.
                    if !self.more() {
                        thread::sleep(POLL.min(deadline.saturating_duration_since(Instant::now())));
                    }
                }
            }
        }
    }

    /// What became ready, or what kit saw instead; `limit` bounds a request.
    pub fn check(&self, limit: Duration) -> Result<String, String> {
        let attempt = limit.max(Duration::from_millis(100));
        match self {
            Target::Url { url, status, client } => {
                let response = client.get(url).timeout(attempt).send().map_err(|error| {
                    if error.is_timeout() { NO_ANSWER.into() } else { root(&error) }
                })?;
                let answered = format!("answered {}", response.status());
                let ready = match status {
                    Some(status) => response.status() == *status,
                    None => response.status().is_success(),
                };
                if ready { Ok(answered) } else { Err(answered) }
            }
            Target::Port(port) => {
                let mut refused = Vec::new();
                for ip in [Ipv4Addr::LOCALHOST.into(), Ipv6Addr::LOCALHOST.into()] {
                    match TcpStream::connect_timeout(&SocketAddr::new(ip, *port), attempt) {
                        Ok(_) => return Ok(format!("accepts connections on {ip}")),
                        Err(error) => refused.push(format!("{} on {ip}", error.kind())),
                    }
                }
                Err(refused.join(", "))
            }
            Target::File { path, markers, scan } => {
                let seen = |error: std::io::Error| match error.kind() {
                    ErrorKind::NotFound => "missing".to_owned(),
                    _ => error.to_string(),
                };
                // Only a wait for markers reads the file; a directory exists as well.
                if markers.is_empty() {
                    return fs::metadata(path).map(|_| "exists".into()).map_err(seen);
                }
                let mut scan = scan.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                let until = Instant::now() + attempt.min(ATTEMPT);
                scan.read_on(path, markers, until).map_err(seen)?
            }
            Target::Pid(pid) => {
                if process::alive(*pid) {
                    Err("still running".into())
                } else {
                    Ok("exited".into())
                }
            }
        }
    }
}

/// An http:// or https:// URL.
pub fn http_url(url: &str) -> bool {
    let scheme = url::Url::parse(url).map(|parsed| parsed.scheme().to_owned());
    matches!(scheme.as_deref(), Ok("http" | "https"))
}

/// The innermost cause of a request error, such as "Connection refused (os error 111)".
fn root(error: &reqwest::Error) -> String {
    let mut cause: &dyn std::error::Error = error;
    while let Some(source) = cause.source() {
        cause = source;
    }
    cause.to_string()
}

impl Marker {
    /// Whether `line` holds the marker; a match of a regular expression starts at `start` or
    /// later, and `^` matches only at 0.
    fn hits(&self, line: &[u8], start: usize) -> bool {
        match self {
            Marker::Text(text) => memmem::find(line, text.as_bytes()).is_some(),
            Marker::Regex(regex) => regex.is_match_at(line, start),
        }
    }

    fn name(&self) -> String {
        match self {
            Marker::Text(text) => format!("{text:?}"),
            Marker::Regex(regex) => format!("/{regex}/"),
        }
    }
}

impl Scan {
    /// Reads what `path` gained since the last call, or all of it when it shrank, another file
    /// took its name or the bytes before where the last check stopped changed, and looks for the
    /// markers line by line, a line ending at \n, \r\n or \r, the unfinished last line included.
    /// It reads no further chunk once `until` passes; the next call goes on from there. Ok holds
    /// the first marker found or what kit saw instead; Err is an I/O error.
    fn read_on(
        &mut self,
        path: &Path,
        markers: &[Marker],
        until: Instant,
    ) -> io::Result<Result<String, String>> {
        self.more = false;
        let mut file = File::open(path)?;
        let meta = file.metadata()?;
        let holds = |bytes: &[u8], at: u64| {
            let mut seen = vec![0; bytes.len()];
            file.read_exact_at(&mut seen, at).is_ok() && seen == bytes
        };
        // A log cut and written again past its old end between two checks keeps its inode and
        // grows, but holds other bytes where the last check stopped.
        let tail = meta.len() >= self.read && holds(&self.tail, self.read - self.tail.len() as u64);
        if meta.ino() != self.inode || !tail {
            *self = Scan { inode: meta.ino(), ..Scan::default() };
        } else if !holds(&self.head, 0) {
            // Other first bytes with the same tail are a header rewritten in place: its lines
            // are searched again, not the whole file.
            if let Some(found) = self.rehead(&file, markers)? {
                return Ok(Ok(found));
            }
        }
        file.seek(SeekFrom::Start(self.read))?;
        if let Some(found) = self.feed(&mut file, markers, until)? {
            return Ok(Ok(found));
        }
        self.more = self.read < meta.len();
        let names: Vec<String> = markers.iter().map(Marker::name).collect();
        let mut seen = format!("no {} in {}", names.join(" or "), size(self.read));
        if self.more {
            seen += " so far";
        }
        if !self.last.is_empty() {
            seen += &format!(", last line: {}", self.last);
        }
        Ok(Err(seen))
    }

    /// Searches the whole lines in the first LINE bytes the checks read again and takes the
    /// file's first bytes as the head.
    fn rehead(&mut self, file: &File, markers: &[Marker]) -> io::Result<Option<String>> {
        let mut start = vec![0; self.read.min(LINE as u64) as usize];
        file.read_exact_at(&mut start, 0)?;
        self.head = start[..SIGN.min(start.len())].to_vec();
        if (start.len() as u64) < self.read {
            let end = start.iter().rposition(|&byte| byte == b'\n' || byte == b'\r');
            start.truncate(end.map_or(0, |end| end + 1));
        }
        let mut again = Scan { partial: start, ..Scan::default() };
        Ok(again.scan(markers).map(|hit| self.hit(markers, hit)))
    }

    /// Reads `reader` to its end, a chunk at a time, while `until` has not passed, and returns
    /// the first marker found in what it gained.
    fn feed(
        &mut self,
        reader: &mut impl Read,
        markers: &[Marker],
        until: Instant,
    ) -> io::Result<Option<String>> {
        loop {
            // A read that fails partway leaves `partial` as it was, and the next check reads
            // again from the same place.
            let before = self.partial.len();
            let gained = match (&mut *reader).take(CHUNK).read_to_end(&mut self.partial) {
                Ok(gained) => gained,
                Err(error) => {
                    self.partial.truncate(before);
                    return Err(error);
                }
            };
            self.read += gained as u64;
            let new = &self.partial[before..];
            // The head holds the first bytes of the file, and so all it read until it is full.
            let more = SIGN.saturating_sub(self.head.len()).min(new.len());
            self.head.extend_from_slice(&new[..more]);
            let keep = SIGN.saturating_sub(new.len()).min(self.tail.len());
            self.tail.drain(..self.tail.len() - keep);
            self.tail.extend_from_slice(&new[new.len().saturating_sub(SIGN)..]);
            if let Some(hit) = self.scan(markers) {
                return Ok(Some(self.hit(markers, hit)));
            }
            if gained < CHUNK as usize || Instant::now() >= until {
                return Ok(None);
            }
        }
    }

    /// Keeps the marker found and names it with its line.
    fn hit(&mut self, markers: &[Marker], hit: Hit) -> String {
        let marker = &markers[hit.marker];
        let how = if matches!(marker, Marker::Text(_)) { "contains" } else { "matches" };
        let found = format!("{how} {} on line {}: {}", marker.name(), hit.line, hit.text);
        self.found = Some(hit);
        found
    }

    /// Looks for the markers in the lines of `partial`, keeps the unfinished last line there, up
    /// to its last LINE bytes so that a line without breaks is not searched again whole on every
    /// check, and returns the first marker found with its line. A line cut that way keeps one
    /// byte more, before the place a regular expression may start, so `^` cannot match there.
    fn scan(&mut self, markers: &[Marker]) -> Option<Hit> {
        let buffer = std::mem::take(&mut self.partial);
        let mut rest = &buffer[..];
        let mut last = None;
        let mut cut = self.cut;
        loop {
            let end = rest.iter().position(|&byte| byte == b'\n' || byte == b'\r');
            let line = &rest[..end.unwrap_or(rest.len())];
            // The unfinished last line counts once it holds a byte, so nothing matches the
            // empty space after the final line break.
            if end.is_none() && line.is_empty() {
                break;
            }
            let start = usize::from(cut);
            if let Some(marker) = markers.iter().position(|marker| marker.hits(line, start)) {
                return Some(Hit { marker, line: self.lines + 1, text: text(line, cut) });
            }
            if line.iter().any(|byte| !byte.is_ascii_whitespace()) {
                last = Some((line, cut));
            }
            let Some(end) = end else { break };
            // \r\n ends one line, so a \r at the end keeps its line until the next byte shows.
            let mut next = end + 1;
            if rest[end] == b'\r' {
                match rest.get(next) {
                    Some(b'\n') => next += 1,
                    None => break,
                    Some(_) => {}
                }
            }
            self.lines += 1;
            cut = false;
            rest = &rest[next..];
        }
        if let Some((line, cut)) = last {
            self.last = text(line, cut);
        }
        if rest.len() > LINE + 1 {
            rest = &rest[rest.len() - LINE - 1..];
            cut = true;
        }
        self.cut = cut;
        self.partial = rest.to_vec();
        None
    }
}

/// A line of the file as one line of output. A line whose start was cut off starts with `…`,
/// without the byte kept before it or the rest of a character the cut split.
fn text(line: &[u8], cut: bool) -> String {
    if !cut {
        return short(String::from_utf8_lossy(line).trim());
    }
    let line = line.get(1..).unwrap_or_default();
    let start = line.iter().position(|&byte| byte & 0xC0 != 0x80).unwrap_or(line.len());
    short(&format!("…{}", String::from_utf8_lossy(&line[start..]).trim()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A reader that gives its bytes and then fails, as a read error partway through a file.
    struct Failing(&'static [u8]);

    impl Read for Failing {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if self.0.is_empty() {
                return Err(io::Error::other("read failed"));
            }
            let n = self.0.len().min(buf.len());
            buf[..n].copy_from_slice(&self.0[..n]);
            self.0 = &self.0[n..];
            Ok(n)
        }
    }

    /// A read that fails partway keeps none of its bytes, so the next check, which reads again
    /// from the same place, does not see them twice.
    #[test]
    fn failed_read_keeps_nothing() {
        let markers = [Marker::Regex(Regex::new("^ready$").unwrap())];
        let until = Instant::now() + ATTEMPT;
        let mut scan = Scan::default();
        assert!(scan.feed(&mut Failing(b"rea"), &markers, until).is_err());
        let found = scan.feed(&mut &b"ready\n"[..], &markers, until).unwrap();
        assert_eq!(found.as_deref(), Some("matches /^ready$/ on line 1: ready"));
    }
}
