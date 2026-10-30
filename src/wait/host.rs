//! `kit wait --host ALIAS`: the checks of `--url`, `--port`, `--file`, `--pid` and `--gone` run
//! on a host over ssh every 2 seconds, each as POSIX sh that kit builds and quotes as `kit ssh
//! read` does, and that only reads.

use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::Result;

use super::{ATTEMPT, Args, LINE, NO_ANSWER, http_url, lock};
use crate::capture::signalled;
use crate::output::{missing, short, size, usage};
use crate::shell::quote;
use crate::ssh::{self, remote_path};
use crate::tools;

/// How often kit runs the check on the host.
const POLL: Duration = Duration::from_secs(2);

/// The longest ssh may take to connect.
const CONNECT: u64 = 10;

/// The most of a file one check reads for markers.
const CHUNK: u64 = 64 << 20;

/// The marker search on the host. A record of the input is a line; the input ends with
/// `kit:end` right after the last byte read, so the last record holds the unfinished line
/// before it. It prints the first marker found, `kit:hit MARKER LINE` and the line, or else
/// `kit:lines LINES UNFINISHED` and the last line that is not blank.
const SEARCH: &str = r#"function hit(s, at,   i) {
  sub(/\r$/, "", s)
  for (i = 1; i <= n; i++)
    if (k[i] == "t" ? index(s, m[i]) > 0 : s ~ m[i]) { print "kit:hit " i " " at; print substr(s, 1, 4096); return 1 }
  if (s ~ /[^ \t\f\v]/) last = s
  return 0
}
BEGIN { n = ENVIRON["KIT_N"] + 0; b = ENVIRON["KIT_B"] + 0
  for (i = 1; i <= n; i++) { k[i] = substr(ENVIRON["KIT_M" i], 1, 1); m[i] = substr(ENVIRON["KIT_M" i], 2); if (k[i] == "r" && "" ~ m[i]) {} } }
NR > 1 && hit(prev, b + NR - 1) { done = 1; exit }
{ prev = $0 }
END { if (done) exit
  e = length(prev) - 7
  if (e > 0 && hit(substr(prev, 1, e), b + NR)) exit
  print "kit:lines " (NR - 1) " " e; print "kit:last " substr(last, 1, 4096) }"#;

/// `--host`: where kit runs the check, and what the checks saw.
pub struct Remote {
    ssh: PathBuf,
    pub host: String,
    check: Check,
    tail: Option<u64>,
    pub seen: Mutex<Seen>,
}

enum Check {
    Url {
        url: String,
        status: u16,
    },
    Port(u16),
    /// The path as the host's shell reads it, the markers, a text or an extended regular
    /// expression, and `--nonempty`.
    File {
        path: String,
        markers: Vec<(bool, String)>,
        nonempty: bool,
    },
    Pid(i32),
    Gone(String),
}

/// What the checks saw: when the next may run, whether ssh ever answered, the last thing seen,
/// the error that ends the wait, the marker found with its line, the `--tail` lines, how far
/// the marker search has read (the inode, the bytes and the whole lines before them) and the
/// file's last line that was not blank.
#[derive(Default)]
pub struct Seen {
    next: Option<Instant>,
    answered: bool,
    pub last: String,
    pub fatal: Option<anyhow::Error>,
    pub found: Option<(usize, usize)>,
    pub tail: Vec<String>,
    inode: String,
    read: u64,
    lines: u64,
    line: String,
}

impl Remote {
    /// The check of `args` on `host`; `--until`, `--changed`, `--ref` and `--quiet` exit 2.
    pub fn new(host: String, args: Args) -> Result<Remote> {
        if !ssh::host_name(&host) {
            return Err(usage(format!("--host {host:?}: not a host")));
        }
        for (given, flag) in [
            (args.until, "--until"),
            (args.changed.is_some(), "--changed"),
            (args.git_ref.is_some(), "--ref"),
            (args.quiet.is_some(), "--quiet"),
        ] {
            if given {
                return Err(usage(format!("{flag} does not go with --host")));
            }
        }
        let check = if let Some(pattern) = args.gone {
            Check::Gone(pattern)
        } else if let Some(url) = args.url {
            if !http_url(&url) {
                return Err(usage(format!("--url {url}: not an http:// or https:// URL")));
            }
            Check::Url { url, status: args.status.unwrap_or(200) }
        } else if let Some(port) = args.port {
            Check::Port(port)
        } else if let Some(path) = args.file {
            let Some(path) = path.to_str().map(str::to_owned) else {
                return Err(usage(format!("--file {}: not UTF-8", path.display())));
            };
            let mut markers = Vec::new();
            for text in args.contains {
                if text.contains(['\n', '\r']) {
                    return Err(usage(format!("--contains {text:?}: a marker is one line")));
                }
                markers.push((false, text));
            }
            markers.extend(args.matches.into_iter().map(|pattern| (true, pattern)));
            Check::File { path, markers, nonempty: args.nonempty }
        } else {
            Check::Pid(args.pid.unwrap_or_default())
        };
        let ssh = tools::on_path("ssh").ok_or_else(|| missing("ssh is not on PATH"))?;
        Ok(Remote { ssh, host, check, tail: args.tail, seen: Mutex::default() })
    }

    /// What kit waits for on the host, as a local wait names it.
    pub fn label(&self) -> String {
        let what = match &self.check {
            Check::Url { url, .. } => url.clone(),
            Check::Port(port) => format!("port {port}"),
            Check::File { path, .. } => path.clone(),
            Check::Pid(pid) => format!("pid {pid}"),
            Check::Gone(pattern) => format!("/{pattern}/"),
        };
        format!("{}: {what}", self.host)
    }

    /// A marker as `--json` gives it, the text as given or `/REGEX/`, with its kind.
    pub fn marker(&self, index: usize) -> Option<(String, &'static str)> {
        let Check::File { markers, .. } = &self.check else { return None };
        Some(match markers.get(index)? {
            (false, text) => (text.clone(), "text"),
            (true, pattern) => (format!("/{pattern}/"), "regex"),
        })
    }

    /// A marker as kit's line names it: the text quoted, or `/REGEX/`.
    fn name(&self, index: usize) -> String {
        match self.marker(index) {
            Some((text, "text")) => format!("{text:?}"),
            marker => marker.unwrap_or_default().0,
        }
    }

    /// Runs the check on the host once POLL at most, at once again after a marker search that
    /// left bytes unread, the ssh call bounded by `limit`, the time left; between calls, and
    /// with less than a second left, it gives what the last call saw. A call that the limit cut
    /// short gives NO_ANSWER; a host without the tool a check needs, a pattern the host's tools
    /// reject and a signal end the wait with `fatal`.
    pub fn check(&self, limit: Duration) -> Result<String, String> {
        let mut seen = lock(&self.seen);
        let now = Instant::now();
        let wait = seen.next.is_some_and(|next| now < next);
        if seen.fatal.is_some() || wait || (seen.answered && limit < Duration::from_secs(1)) {
            return Err(seen.last.clone());
        }
        seen.next = Some(now + POLL);
        let script = self.script(&seen, limit);
        let connect = limit.as_secs().clamp(1, CONNECT);
        let (status, output) = match ssh::sh(&self.ssh, &self.host, &script, connect, limit) {
            Ok(called) => called,
            Err(error) => {
                seen.last = format!("{error:#}");
                seen.fatal = Some(error);
                return Err(seen.last.clone());
            }
        };
        let Some(status) = status else { return Err(NO_ANSWER.into()) };
        let result = match status.code() {
            Some(code) => self.read(&mut seen, code, &output),
            None => Ok(Err(format!("ssh {}", signalled(status)))),
        };
        let result = match result {
            Ok(result) => result,
            Err(error) => {
                seen.last = format!("{error:#}");
                seen.fatal = Some(error);
                return Err(seen.last.clone());
            }
        };
        seen.answered = true;
        match &result {
            Ok(text) | Err(text) => seen.last = text.clone(),
        }
        result
    }

    /// The commands of one check. Every value from the arguments is one quoted word, so the
    /// host's shell reads it back as it was given; each command prints `kit:` lines kit reads,
    /// and a host without the program a check needs exits 69 after `kit: …`.
    fn script(&self, seen: &Seen, limit: Duration) -> String {
        let need = |program: &str, flag: &str| {
            format!(
                "command -v {program} >/dev/null 2>&1 || \
                 {{ echo 'kit: {flag} needs {program} on the host'; exit 69; }}\n"
            )
        };
        match &self.check {
            Check::Url { url, status } => {
                // A redirect status is the first answer, so curl follows none for it.
                let follow = if (300..400).contains(status) { "" } else { "L" };
                let time = limit.min(ATTEMPT).as_secs().max(1);
                format!(
                    "{}curl -sS{follow} -o /dev/null --max-time {time} \
                     -w 'kit:status %{{http_code}}\\n' {} 2>&1\necho \"kit:curl $?\"",
                    need("curl", "--url"),
                    quote(url)
                )
            }
            // A connection to loopback is refused or taken at once.
            Check::Port(port) => format!(
                "if command -v bash >/dev/null 2>&1; then t() {{ bash -c ': <\"/dev/tcp/$0/$1\"' \"$1\" {port}; }}\n\
                 elif command -v nc >/dev/null 2>&1; then t() {{ nc -z \"$1\" {port}; }}\n\
                 else echo 'kit: --port needs bash or nc on the host'; exit 69; fi\n\
                 for ip in 127.0.0.1 ::1; do\n\
                 t \"$ip\" >/dev/null 2>&1 && {{ echo \"kit:open $ip\"; exit 0; }}\n\
                 done\necho kit:closed"
            ),
            Check::File { path, markers, nonempty } => {
                let mut script = format!("p={}\n", remote_path(path));
                if markers.is_empty() {
                    let dir = if *nonempty {
                        "if [ -n \"$(ls -A -- \"$p\" 2>/dev/null | head -n 1)\" ]; \
                         then echo kit:entries; else echo kit:dir; fi"
                    } else {
                        "echo kit:entries"
                    };
                    script += &format!(
                        "if [ ! -e \"$p\" ]; then echo kit:missing\n\
                         elif [ -d \"$p\" ]; then {dir}\n\
                         else echo \"kit:file $(stat -L -c %s -- \"$p\")\"; fi\n"
                    );
                } else {
                    script += &self.search(seen, markers);
                }
                if let Some(lines) = self.tail {
                    script += &format!(
                        "if [ -f \"$p\" ] && [ -r \"$p\" ]; then echo kit:tail; \
                         tail -c {} -- \"$p\" | tail -n {lines}; fi\n",
                        LINE as u64 * lines
                    );
                }
                script
            }
            // /proc shows a zombie, which counts as exited, and a process of another user, for
            // which kill -0 fails.
            Check::Pid(pid) => format!(
                "s=$(sed 's/.*) //' /proc/{pid}/stat 2>/dev/null | cut -c 1)\n\
                 if [ \"$s\" = Z ]; then echo kit:exited\n\
                 elif [ -n \"$s\" ] || kill -0 {pid} 2>/dev/null; then echo kit:running\n\
                 else echo kit:exited; fi"
            ),
            // pgrep never lists itself; this shell and its parent, sshd's session, kit skips.
            Check::Gone(pattern) => format!(
                "{}echo \"kit:me $$ $PPID\"\npgrep -a -f -u \"$(id -u)\" -- {} 2>&1\n\
                 echo \"kit:pgrep $?\"",
                need("pgrep", "--gone"),
                quote(pattern)
            ),
        }
    }

    /// The marker search: from where the last check stopped, or from the start for a file that
    /// shrank or another file that took its name, at most CHUNK, through SEARCH.
    fn search(&self, seen: &Seen, markers: &[(bool, String)]) -> String {
        let mut env = format!("KIT_N={} KIT_B=\"$b\"", markers.len());
        for (index, (regex, marker)) in markers.iter().enumerate() {
            let kind = if *regex { 'r' } else { 't' };
            env += &format!(" KIT_M{}={}", index + 1, quote(&format!("{kind}{marker}")));
        }
        format!(
            "export LC_ALL=C\n\
             if [ ! -e \"$p\" ]; then echo kit:missing\n\
             elif [ -d \"$p\" ]; then echo kit:directory\n\
             elif [ ! -r \"$p\" ]; then echo kit:unreadable\n\
             else\n\
             set -- $(stat -L -c '%s %i' -- \"$p\") 0 0\n\
             s=$1 o={read} b={lines}\n\
             if [ \"$2\" != {inode} ] || [ \"$s\" -lt \"$o\" ]; then o=0 b=0; fi\n\
             n=$((s - o)); if [ \"$n\" -gt {CHUNK} ]; then n={CHUNK}; fi\n\
             echo \"kit:read $2 $o $n $s $b\"\n\
             {{ tail -c +$((o + 1)) -- \"$p\" | head -c \"$n\"; echo kit:end; }} | {env} awk {}\n\
             echo \"kit:awk $?\"\n\
             fi\n",
            quote(SEARCH),
            read = seen.read,
            lines = seen.lines,
            inode = quote(&seen.inode),
        )
    }

    /// What a check's output says, after ssh exited with `code`: Ok(Ok) when ready, Ok(Err)
    /// with what kit saw when not, Err for an error that ends the wait.
    fn read(&self, seen: &mut Seen, code: i32, output: &str) -> Result<Result<String, String>> {
        let lines: Vec<&str> = output.lines().collect();
        let value = |name: &str| lines.iter().find_map(|line| line.strip_prefix(name));
        // The last line that is not one of kit's own, such as ssh's or a tool's error.
        let said = lines
            .iter()
            .map(|line| line.trim())
            .rfind(|line| {
                !line.is_empty() && !(line.starts_with("kit:") && !line.starts_with("kit: "))
            })
            .map_or_else(|| format!("exit {code}"), short);
        match code {
            255 => return Ok(Err(said.clone())),
            69 if said.starts_with("kit: ") => {
                return Err(missing(format!("{}: {}", self.host, &said[5..])));
            }
            _ => {}
        }
        Ok(match &self.check {
            Check::Url { status, .. } => match value("kit:status ").map(str::parse::<u16>) {
                Some(Ok(answer @ 100..)) => {
                    let name = reqwest::StatusCode::from_u16(answer)
                        .map_or_else(|_| answer.to_string(), |name| name.to_string());
                    let answered = format!("answered {name}");
                    if answer == *status { Ok(answered) } else { Err(answered) }
                }
                // curl's 28 is its --max-time.
                _ if value("kit:curl ") == Some("28") => Err(NO_ANSWER.into()),
                _ => Err(said.clone()),
            },
            Check::Port(_) => match value("kit:open ") {
                Some(ip) => Ok(format!("accepts connections on {ip}")),
                None if value("kit:closed").is_some() => {
                    Err("no connection on 127.0.0.1 or ::1".into())
                }
                None => Err(said.clone()),
            },
            Check::Pid(_) => match (value("kit:exited"), value("kit:running")) {
                (Some(_), _) => Ok("exited".into()),
                (_, Some(_)) => Err("still running".into()),
                _ => Err(said.clone()),
            },
            Check::Gone(pattern) => {
                let me: Vec<&str> =
                    value("kit:me ").map(|me| me.split(' ').collect()).unwrap_or_default();
                let Some(exit) = value("kit:pgrep ") else { return Ok(Err(said.clone())) };
                // pgrep exits 2 or 3 for a pattern it rejects, BusyBox's 1 after `bad regex`.
                if let Some(error) = lines.iter().find(|line| line.starts_with("pgrep: ")) {
                    return Err(usage(format!("{}: --gone {pattern}: {error}", self.host)));
                }
                if !matches!(exit, "0" | "1") {
                    return Ok(Err(format!("pgrep exited with {exit}")));
                }
                let found =
                    lines.iter().take_while(|line| !line.starts_with("kit:pgrep ")).find(|line| {
                        let pid = line.split(' ').next().unwrap_or_default();
                        pid.parse::<u32>().is_ok() && !me.contains(&pid)
                    });
                match found.and_then(|line| line.split_once(' ')) {
                    Some((pid, command)) => {
                        Err(format!("pid {pid} still runs: {}", short(command)))
                    }
                    None => Ok(format!("no process matches /{pattern}/")),
                }
            }
            Check::File { markers, nonempty, .. } => {
                seen.tail = match lines.iter().position(|line| *line == "kit:tail") {
                    Some(at) => lines[at + 1..]
                        .iter()
                        .map(|line| short(line.strip_suffix('\r').unwrap_or(line)))
                        .collect(),
                    None => Vec::new(),
                };
                if value("kit:missing").is_some() {
                    Err("missing".into())
                } else if markers.is_empty() {
                    match (value("kit:file "), value("kit:entries"), value("kit:dir")) {
                        (Some(bytes), ..) => match bytes.parse::<u64>() {
                            Ok(0) if *nonempty => Err("empty".into()),
                            Ok(bytes) if *nonempty => Ok(format!("not empty: {}", size(bytes))),
                            Ok(_) => Ok("exists".into()),
                            Err(_) => Err(said.clone()),
                        },
                        (_, Some(_), _) if *nonempty => Ok("not empty".into()),
                        (_, Some(_), _) => Ok("exists".into()),
                        (_, _, Some(_)) => Err("empty".into()),
                        _ => Err(said.clone()),
                    }
                } else {
                    self.found(seen, markers, &lines, &said)?
                }
            }
        })
    }

    /// What the marker search printed: the marker found, or how far it read; `said` is the
    /// last line that is not one of kit's.
    fn found(
        &self,
        seen: &mut Seen,
        markers: &[(bool, String)],
        lines: &[&str],
        said: &str,
    ) -> Result<Result<String, String>> {
        let value = |name: &str| lines.iter().position(|line| line.starts_with(name));
        if value("kit:directory").is_some() {
            return Ok(Err("a directory".into()));
        }
        if value("kit:unreadable").is_some() {
            return Ok(Err("Permission denied".into()));
        }
        if let Some(at) = value("kit:hit ") {
            let mut words = lines[at]["kit:hit ".len()..].split(' ').map(str::parse::<usize>);
            if let (Some(Ok(marker @ 1..)), Some(Ok(line))) = (words.next(), words.next()) {
                let text = short(lines.get(at + 1).copied().unwrap_or_default().trim());
                let (_, kind) = self.marker(marker - 1).unwrap_or_default();
                let how = if kind == "text" { "contains" } else { "matches" };
                let name = self.name(marker - 1);
                seen.found = Some((marker - 1, line));
                return Ok(Ok(format!("{how} {name} on line {line}: {text}")));
            }
        }
        // `kit:read INODE FROM COUNT SIZE LINES` and `kit:lines WHOLE UNFINISHED`.
        let words = |name: &str| -> Vec<&str> {
            value(name).map_or_else(Vec::new, |at| lines[at][name.len()..].split(' ').collect())
        };
        let numbers = |words: &[&str]| -> Vec<u64> {
            words.iter().map_while(|word| word.parse().ok()).collect()
        };
        let read = words("kit:read ");
        let (Some((inode, read)), counted) = (read.split_first(), numbers(&words("kit:lines ")))
        else {
            return Ok(Err(said.to_owned()));
        };
        let (&[from, count, total, before], &[whole, open]) = (&numbers(read)[..], &counted[..])
        else {
            // awk exits 2 for a regular expression it cannot compile.
            let awk = words("kit:awk ");
            if awk.first().is_some_and(|code| *code != "0") && markers.iter().any(|(re, _)| *re) {
                // mawk prints the pattern and its variables after the error line.
                let error = lines.iter().find(|line| line.starts_with("awk: "));
                let error = error.map_or_else(|| said.to_owned(), |line| short(line));
                return Err(usage(format!("{}: --match: {error}", self.host)));
            }
            return Ok(Err(said.to_owned()));
        };
        // The unfinished last line is read again next time, up to its last LINE bytes.
        seen.inode = inode.to_string();
        seen.read = from + count - open.min(count).min(LINE as u64);
        seen.lines = before + whole;
        let last = words("kit:last ").join(" ");
        if !last.trim().is_empty() {
            seen.line = short(last.trim());
        }
        let more = from + count < total;
        if more {
            seen.next = None;
        }
        let names: Vec<String> = (0..markers.len()).map(|index| self.name(index)).collect();
        let mut text = format!("no {} in {}", names.join(" or "), size(from + count));
        if more {
            text += " so far";
        }
        if !seen.line.is_empty() {
            text += &format!(", last line: {}", seen.line);
        }
        Ok(Err(text))
    }
}
