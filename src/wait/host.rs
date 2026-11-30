//! `kit wait --host ALIAS`: the checks of `--url`, `--port`, `--file`, `--pid` and `--gone` run
//! on a host over ssh every 2 seconds, each as POSIX sh that kit builds and quotes as `kit ssh
//! read` does, and that only reads; the program of `--until` runs there every second, its
//! words quoted as `kit ssh run ALIAS -- PROGRAM` quotes them.

use std::ffi::OsString;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

use anyhow::Result;

use super::{ATTEMPT, Args, LINE, NO_ANSWER, lock};
use crate::output::{missing, short, size, usage};
use crate::process::{self, Stop};
use crate::project::socket_dir;
use crate::shell::{quote, quote_bytes};
use crate::ssh::{self, remote_path};
use crate::tools;

/// How often kit runs the check on the host.
const POLL: Duration = Duration::from_secs(2);

/// How often kit runs the program of `--until` on the host, at most.
const EVERY: Duration = Duration::from_secs(1);

/// The longest ssh may take to connect.
const CONNECT: u64 = 10;

/// The longest `ssh -O exit` may take to end the master.
const CLOSE: Duration = Duration::from_secs(5);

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
    /// ssh's ControlPath, None without a directory for it.
    control: Option<PathBuf>,
    /// What starts the line with `--until`'s exit code: `kit:exit:` and a word of this wait's
    /// own, which no program prints by chance.
    mark: String,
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
    /// The program of `--until` and its arguments, bytes that need not be UTF-8.
    Until(Vec<OsString>),
}

/// What the checks saw: when the next may run, whether ssh ever answered, the last thing seen,
/// the error that ends the wait, the marker found with its line, the `--tail` lines, how far
/// the marker search has read (the inode, the bytes and the whole lines before them) and the
/// file's last line that was not blank; for `--until`, the runs so far, whether one started
/// the program, whether the host's `timeout` takes `timeout N PROGRAM` once a run found out,
/// and the exit code of the last that ended.
#[derive(Default)]
pub struct Seen {
    next: Option<Instant>,
    answered: bool,
    runs: u32,
    started: bool,
    timeout: Option<bool>,
    pub exit: Option<i32>,
    pub last: String,
    pub fatal: Option<anyhow::Error>,
    pub found: Option<(usize, usize)>,
    pub tail: Vec<String>,
    inode: String,
    read: u64,
    lines: u64,
    /// The `cksum` of the 64 bytes before `read`, which a file rewritten in place changes.
    sign: String,
    line: String,
}

impl Remote {
    /// The check of `args` on `host`; `--changed`, `--ref` and `--quiet` exit 2.
    pub fn new(host: String, args: Args) -> Result<Remote> {
        if !ssh::host_name(&host) {
            return Err(usage(format!("--host {host:?}: not a host")));
        }
        for (given, flag) in [
            (args.changed.is_some(), "--changed"),
            (args.git_ref.is_some(), "--ref"),
            (args.quiet.is_some(), "--quiet"),
        ] {
            if given {
                return Err(usage(format!("{flag} does not go with --host")));
            }
        }
        // Target::new checked the URL and the texts of --contains.
        let check = if let Some(pattern) = args.gone {
            Check::Gone(pattern)
        } else if args.until {
            // A newline would break the `kit:` line that names a program the host lacks.
            if args.command[0].as_bytes().contains(&b'\n') {
                return Err(usage("--until: a program name with a newline"));
            }
            Check::Until(args.command)
        } else if let Some(url) = args.url {
            Check::Url { url, status: args.status.unwrap_or(200) }
        } else if let Some(port) = args.port {
            Check::Port(port)
        } else if let Some(path) = args.file {
            let Some(path) = path.to_str().map(str::to_owned) else {
                return Err(usage(format!("--file {}: not UTF-8", path.display())));
            };
            let mut markers: Vec<_> = args.contains.into_iter().map(|text| (false, text)).collect();
            markers.extend(args.matches.into_iter().map(|pattern| (true, pattern)));
            Check::File { path, markers, nonempty: args.nonempty }
        } else {
            Check::Pid(args.pid.unwrap_or_default())
        };
        let ssh = tools::on_path("ssh").ok_or_else(|| missing("ssh is not on PATH"))?;
        // The ssh of a killed kit's checks is stopped here, once.
        ssh::sweep()?;
        // One connection serves every check: the first ssh starts a master that the next ones
        // use and that ends 10 seconds after the last, or at `close`. The socket is this wait's
        // own, so another wait for the host keeps its master.
        let socket = format!("%C-{}", std::process::id());
        let control = socket_dir().ok().map(|dir| dir.join(socket));
        let nanos = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default();
        let mark = format!("kit:exit:{:x}{:x} ", std::process::id(), nanos.as_nanos());
        let (tail, seen) = (args.tail, Mutex::default());
        Ok(Remote { ssh, host, check, tail, control, mark, seen })
    }

    /// The options of every ssh call: the control socket, when kit has a directory for it.
    fn options(&self) -> Vec<String> {
        let Some(path) = &self.control else { return Vec::new() };
        ["ControlMaster=auto", &format!("ControlPath={}", path.display()), "ControlPersist=10"]
            .iter()
            .flat_map(|option| ["-o".to_string(), option.to_string()])
            .collect()
    }

    /// Ends the master connection the checks started, if one runs, in a group of its own
    /// that kit kills after CLOSE.
    pub fn close(&self) {
        let Some(path) = &self.control else { return };
        let mut command = Command::new(&self.ssh);
        command
            .args(["-o", &format!("ControlPath={}", path.display()), "-O", "exit", "--"])
            .arg(&self.host)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let Ok(mut child) = process::own_group(&mut command).spawn() else { return };
        let start = Instant::now();
        let _ = process::finish(&mut child, start, start + CLOSE, Stop::Kill);
    }

    /// What kit waits for on the host, as a local wait names it.
    pub fn label(&self) -> String {
        let what = match &self.check {
            Check::Url { url, .. } => url.clone(),
            Check::Port(port) => format!("port {port}"),
            Check::File { path, .. } => path.clone(),
            Check::Pid(pid) => format!("pid {pid}"),
            Check::Gone(pattern) => format!("/{pattern}/"),
            Check::Until(words) => {
                let words: Vec<_> = words.iter().map(|word| word.to_string_lossy()).collect();
                short(&words.join(" "))
            }
        };
        format!("{}: {what}", self.host)
    }

    /// The journal-safe label when waiting on a foreign `--until` command on the host.
    pub fn journal_label(&self) -> Option<String> {
        let Check::Until(words) = &self.check else { return None };
        let words: Vec<String> =
            words.iter().map(|word| word.to_string_lossy().into_owned()).collect();
        Some(format!("{}: {}", self.host, crate::journal::skeleton_command(&words)))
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
    /// short gives NO_ANSWER, and an ssh a signal killed is one failed check; a host without the
    /// tool a check needs, a pattern the host's tools reject and a signal to kit end the wait
    /// with `fatal`.
    pub fn check(&self, limit: Duration) -> Result<String, String> {
        let mut seen = lock(&self.seen);
        let now = Instant::now();
        let wait = seen.next.is_some_and(|next| now < next);
        if seen.fatal.is_some() || wait || (seen.answered && limit < Duration::from_secs(1)) {
            return Err(seen.last.clone());
        }
        let until = matches!(self.check, Check::Until(_));
        seen.next = Some(now + if until { EVERY } else { POLL });
        seen.runs += u32::from(until);
        let script = self.script(&seen, limit);
        let mut options = self.options();
        options
            .extend(["-o".into(), format!("ConnectTimeout={}", limit.as_secs().clamp(1, CONNECT))]);
        // A read gets a pidfile, so the next kit stops an ssh this one left when killed; the
        // program of --until may write, so no later kit stops it.
        let pidfile = if until { ssh::Pidfile::Skip } else { ssh::Pidfile::Write };
        // A refused connection is one failed poll: the wait polls again, until its deadline.
        let refusal = ssh::OnRefusal::Ignore;
        let result = ssh::sh(&self.ssh, &self.host, &options, &script, pidfile, refusal, limit)
            .and_then(|answer| {
                answer
                    .map(|answer| match answer {
                        Ok((code, output)) => self.read(&mut seen, code, &output),
                        // An ssh a signal killed gave no exit code of the program.
                        Err(killed) if until => {
                            seen.exit = None;
                            Ok(Err(format!("{killed} on run {}", seen.runs)))
                        }
                        Err(killed) => Ok(Err(killed)),
                    })
                    .transpose()
            });
        let result = match result {
            Ok(Some(result)) => result,
            // A run the deadline cut short says less than the run before it.
            Ok(None) if until => {
                let run = seen.runs;
                let text = format!(
                    "run {run} stopped at the deadline after {:.1}s",
                    now.elapsed().as_secs_f64()
                );
                seen.last = if run > 1 { format!("{}; {text}", seen.last) } else { text };
                return Err(seen.last.clone());
            }
            Ok(None) => return Err(NO_ANSWER.into()),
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
    /// and a host without a program the check needs exits 69 after `kit: …`.
    fn script(&self, seen: &Seen, limit: Duration) -> Vec<u8> {
        let need = |programs: &str, what: &str| {
            format!(
                "for x in {programs}; do command -v \"$x\" >/dev/null 2>&1 || \
                 {{ echo \"kit: {what} needs $x on the host\"; exit 69; }}; done\n"
            )
        };
        let script = match &self.check {
            Check::Url { url, status } => {
                // A redirect status is the first answer, so curl follows none for it. -g sends
                // {} and [] as given, which curl would expand.
                let follow = if (300..400).contains(status) { "" } else { "L" };
                let time = limit.min(ATTEMPT).as_secs().max(1);
                format!(
                    "{}curl -gsS{follow} -o /dev/null --max-time {time} \
                     -w 'kit:status %{{http_code}}\\n' {} 2>&1\necho \"kit:curl $?\"",
                    need("curl", "--url"),
                    quote(url)
                )
            }
            // A connection to loopback is refused or taken at once. A bash built without
            // /dev/tcp says no such file, rather than why the connection failed, so nc tries.
            Check::Port(port) => format!(
                "b=$(command -v bash) n=$(command -v nc)\n\
                 [ -n \"$b$n\" ] || {{ echo 'kit: --port needs bash or nc on the host'; exit 69; }}\n\
                 t() {{\n\
                 if [ -n \"$b\" ]; then\n\
                 r=$(bash -c ': <\"/dev/tcp/$0/$1\"' \"$1\" {port} 2>&1) && return 0\n\
                 case $r in *refused*|*imed\\ out*|*nreachable*|*'assign requested'*|*'not supported'*) return 1 ;; esac\n\
                 fi\n\
                 if [ -n \"$n\" ]; then nc -z \"$1\" {port} >/dev/null 2>&1; return; fi\n\
                 printf '%s\\n' \"$r\"; echo 'kit: --port needs nc on the host, as its bash cannot connect'; exit 69\n\
                 }}\n\
                 for ip in 127.0.0.1 ::1; do t \"$ip\" && {{ echo \"kit:open $ip\"; exit 0; }}; done\n\
                 echo kit:closed"
            ),
            Check::File { path, markers, nonempty } => {
                let mut script = format!("p={}\n", remote_path(path));
                if markers.is_empty() {
                    let (dir, full) = if *nonempty {
                        (
                            "if [ -n \"$(ls -A -- \"$p\" 2>/dev/null | head -n 1)\" ]; \
                             then echo kit:entries; else echo kit:dir; fi",
                            "echo \"kit:full $(stat -L -c %s -- \"$p\" 2>/dev/null)\"",
                        )
                    } else {
                        ("echo kit:entries", "echo kit:full")
                    };
                    script += &format!(
                        "if [ ! -e \"$p\" ]; then echo kit:missing\n\
                         elif [ -d \"$p\" ]; then {dir}\n\
                         elif [ -s \"$p\" ]; then {full}\n\
                         else echo kit:empty; fi\n"
                    );
                } else {
                    script += &need("awk tail head wc cksum", "a marker search");
                    script += &self.search(seen, markers);
                }
                // At most 2 KiB of each line, so the lines fit in what kit reads of the output.
                if let Some(lines) = self.tail {
                    script += &need("tail cut", "--tail");
                    script += &format!(
                        "if [ -f \"$p\" ] && [ -r \"$p\" ]; then echo kit:tail; \
                         tail -c {} -- \"$p\" | tail -n {lines} | cut -c 1-2048; fi\n",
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
            // The program's own environment, without LC_ALL, and no stdin, which is the rest of
            // the script. Its stderr goes with its stdout, before the exit code, which starts a
            // line of its own after output without a newline at its end.
            Check::Until(words) => return self.until(words, seen.timeout, limit),
            // pgrep never lists itself; this shell and its parent, sshd's session, kit skips.
            Check::Gone(pattern) => format!(
                "{}echo \"kit:me $$ $PPID\"\npgrep -a -f -u \"$(id -u)\" -- {} 2>&1\n\
                 echo \"kit:pgrep $?\"",
                need("pgrep", "--gone"),
                quote(pattern)
            ),
        };
        // Bytes rather than characters, and tools' messages in English, which kit reads.
        format!("export LC_ALL=C\n{script}").into_bytes()
    }

    /// The run of `--until`'s `words`. The program must be a file the host can execute, found
    /// as `$PATH` finds it, rather than any word `command -v` knows, such as the builtins `exit`
    /// and `cd`. A timeout that takes `timeout N PROGRAM`, where the host has one, ends a run
    /// that outlives ssh, as one the deadline cut short does; the first run that gets that far
    /// finds out and says so (`kit:timeout`), and later runs use what it found (`timeout`).
    /// timeout's own messages, such as GNU's `the monitored command dumped core`, go to
    /// /dev/null, while `sh -c` sends the program's stderr with its stdout.
    fn until(&self, words: &[OsString], timeout: Option<bool>, limit: Duration) -> Vec<u8> {
        let program = words[0].as_bytes();
        let line = ssh::command_line(words);
        let missing = [b"kit: --until: ", program, b": no such program on the host"].concat();
        let wrap = format!("timeout {} sh -c 'exec \"$@\" 2>&1' sh ", limit.as_secs() + 2);
        let timed = [wrap.as_bytes(), &line, b" </dev/null 2>/dev/null"].concat();
        let plain = [&line[..], b" </dev/null 2>&1"].concat();
        let run = match timeout {
            Some(true) => timed,
            Some(false) => plain,
            None => [
                &b"t=0; timeout 5 sh -c : >/dev/null 2>&1 && t=1\necho \"kit:timeout $t\"\n\
                   if [ $t = 1 ]; then "[..],
                &timed,
                b"; else ",
                &plain,
                b"; fi",
            ]
            .concat(),
        };
        [
            &b"w="[..],
            &quote_bytes(program),
            b"\nkit_found() ( set -f; case $w in */*) [ -f \"$w\" ] && [ -x \"$w\" ]; exit ;; \
              esac\nIFS=:; p=$PATH:; for d in $p; do [ -f \"${d:-.}/$w\" ] && \
              [ -x \"${d:-.}/$w\" ] && exit; done; exit 1 )\n\
              kit_found || { printf '%s\\n' ",
            &quote_bytes(&missing),
            b"; exit 69; }\nunset -f kit_found\n",
            &run,
            b"\nprintf '\\n%s%s\\n' ",
            &quote_bytes(self.mark.as_bytes()),
            b" \"$?\"",
        ]
        .concat()
    }

    /// The marker search: from where the last check stopped, or from the start for a file that
    /// shrank, another file that took its name, or one whose 64 bytes before that place
    /// changed, as when a log is cut and written again past its old end; at most CHUNK, through
    /// SEARCH. It ends with where the next search starts, after the last whole line read or
    /// LINE bytes before the end, the inode, and the `cksum` of the 64 bytes before that place
    /// (`k`). The size comes from `stat`, or `wc -c` where stat has no `-c`.
    fn search(&self, seen: &Seen, markers: &[(bool, String)]) -> String {
        let mut env = format!("KIT_N={} KIT_B=\"$b\"", markers.len());
        for (index, (regex, marker)) in markers.iter().enumerate() {
            let kind = if *regex { 'r' } else { 't' };
            env += &format!(" KIT_M{}={}", index + 1, quote(&format!("{kind}{marker}")));
        }
        format!(
            "k() {{ [ \"$1\" -gt 0 ] || {{ echo 0; return; }}; a=$(($1 > 64 ? $1 - 63 : 1))\n\
             tail -c +\"$a\" -- \"$p\" | head -c $(($1 - a + 1)) | cksum; }}\n\
             if [ ! -e \"$p\" ]; then echo kit:missing\n\
             elif [ -d \"$p\" ]; then echo kit:directory\n\
             elif [ ! -r \"$p\" ]; then echo kit:unreadable\n\
             else\n\
             i=$(stat -L -c %i -- \"$p\" 2>/dev/null)\n\
             s=$(stat -L -c %s -- \"$p\" 2>/dev/null) || s=$(wc -c < \"$p\")\n\
             s=$((${{s:-0}})) o={read} b={lines}\n\
             if [ \"$i\" != {inode} ] || [ \"$s\" -lt \"$o\" ] || [ \"$(k \"$o\")\" != {sign} ]; then o=0 b=0; fi\n\
             n=$((s - o)); if [ \"$n\" -gt {CHUNK} ]; then n={CHUNK}; fi\n\
             echo \"kit:read $o $n $s $b\"\n\
             {{ tail -c +$((o + 1)) -- \"$p\" | head -c \"$n\"; echo kit:end; }} | {env} awk {}\n\
             echo \"kit:awk $?\"\n\
             e=$((n < {LINE} ? n : {LINE}))\n\
             u=$({{ tail -c +$((o + n - e + 1)) -- \"$p\" | head -c \"$e\"; echo x; }} | tail -n 1 | wc -c)\n\
             x=$((o + n - $u + 2))\n\
             echo \"kit:next $x\"; echo \"kit:inode $i\"; echo \"kit:sign $(k \"$x\")\"\n\
             fi\n",
            quote(SEARCH),
            read = seen.read,
            lines = seen.lines,
            inode = quote(&seen.inode),
            sign = quote(if seen.read == 0 { "0" } else { &seen.sign }),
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
        // The program of --until may exit with any code; `ran` tells it from ssh's.
        Ok(match &self.check {
            Check::Until(_) => return self.ran(seen, code, &lines, &said),
            _ if code == 255 => Err(said.clone()),
            _ if code == 69 && said.starts_with("kit: ") => {
                return Err(missing(format!("{}: {}", self.host, &said[5..])));
            }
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
                // A pgrep without -a, -f or -u names the option (`invalid`, `illegal` or
                // `unrecognized option`); any other message is about the pattern, as procps's
                // `regex error` (exit 2) and BusyBox's `bad regex` (exit 1).
                if let Some(error) = lines.iter().find(|line| line.starts_with("pgrep: ")) {
                    if error.contains("option") {
                        let message =
                            format!("{}: --gone needs pgrep -a -f -u: {error}", self.host);
                        return Err(missing(message));
                    }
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
                    let full = value("kit:full").map(str::trim);
                    match (full, value("kit:entries"), value("kit:empty").or(value("kit:dir"))) {
                        (Some(_), ..) | (_, Some(_), _) if !*nonempty => Ok("exists".into()),
                        // The size where the host's stat has `-c`.
                        (Some(bytes), ..) => Ok(match bytes.parse::<u64>() {
                            Ok(bytes) => format!("not empty: {}", size(bytes)),
                            Err(_) => "not empty".into(),
                        }),
                        (_, Some(_), _) => Ok("not empty".into()),
                        (_, _, Some(_)) if !*nonempty => Ok("exists".into()),
                        (_, _, Some(_)) => Err("empty".into()),
                        _ => Err(said.clone()),
                    }
                } else {
                    self.found(seen, markers, &lines, &said)?
                }
            }
        })
    }

    /// What a run of `--until` said: the program's exit code after `mark`, with the last line
    /// the program printed;
    /// without one, ssh's failure (255 when it cannot connect or log in), or a program the host
    /// lacks, which ends the wait (exit 3) until a run has started it.
    fn ran(
        &self,
        seen: &mut Seen,
        code: i32,
        lines: &[&str],
        said: &str,
    ) -> Result<Result<String, String>> {
        let run = seen.runs;
        let exit = lines.iter().enumerate().rev().find_map(|(at, line)| {
            Some((at, line.strip_prefix(&self.mark)?.trim().parse::<i32>().ok()?))
        });
        let Some((at, exit)) = exit else {
            seen.exit = None;
            if code == 69 && said.starts_with("kit: ") {
                if !seen.started {
                    return Err(missing(format!("{}: {}", self.host, &said[5..])));
                }
                return Ok(Err(format!("{} on run {run}", &said[5..])));
            }
            return Ok(Err(format!("ssh exit {code} on run {run}: {said}")));
        };
        seen.started = true;
        seen.exit = Some(exit);
        // The probe's line comes before what the program printed.
        let mut from = 0;
        if seen.timeout.is_none() {
            let probe = lines[..at].iter().position(|line| line.starts_with("kit:timeout "));
            if let Some(probe) = probe {
                seen.timeout = Some(lines[probe] == "kit:timeout 1");
                from = probe + 1;
            }
        }
        let last = lines[from..at].iter().map(|line| line.trim()).rfind(|line| !line.is_empty());
        let mut text = format!("exit {exit} on run {run}");
        if let Some(line) = last {
            text += &format!(", last line: {}", short(line));
        }
        Ok(if exit == 0 { Ok(text) } else { Err(text) })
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
        // `kit:read FROM COUNT SIZE LINES`, `kit:lines WHOLE UNFINISHED` and `kit:next NEXT`.
        let rest = |name: &str| value(name).map_or("", |at| &lines[at][name.len()..]);
        let numbers = |name: &str| -> Vec<u64> {
            rest(name).split(' ').map_while(|word| word.parse().ok()).collect()
        };
        let (read, counted, next) =
            (numbers("kit:read "), numbers("kit:lines "), numbers("kit:next "));
        let (&[from, count, total, before], &[whole, _], &[next]) =
            (&read[..], &counted[..], &next[..])
        else {
            // awk exits 2 for a regular expression it cannot compile.
            let awk = rest("kit:awk ");
            if !matches!(awk, "" | "0") && markers.iter().any(|(regex, _)| *regex) {
                // mawk prints the pattern and its variables after the error line.
                let error = lines.iter().find(|line| line.starts_with("awk: "));
                let error = error.map_or_else(|| said.to_owned(), |line| short(line));
                return Err(usage(format!("{}: --match: {error}", self.host)));
            }
            return Ok(Err(said.to_owned()));
        };
        // The unfinished last line is read again next time, up to its last LINE bytes.
        seen.read = next;
        seen.inode = rest("kit:inode ").to_owned();
        seen.sign = rest("kit:sign ").to_owned();
        seen.lines = before + whole;
        let last = rest("kit:last ");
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
