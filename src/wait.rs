//! `kit wait`: waits until a URL answers, a port accepts connections, a file appears or a
//! process exits, so agents need no `sleep` or `until curl` loop. Each check repeats every
//! 200 ms until `--timeout`.

use std::fs;
use std::io::ErrorKind;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream};
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use clap::ArgGroup;
use serde::Serialize;

use crate::Ctx;
use crate::output::{deadline, print_json, size, usage};
use crate::process;

pub const POLL: Duration = Duration::from_millis(200);

/// The longest a single HTTP request or connection attempt may take.
const ATTEMPT: Duration = Duration::from_secs(5);

/// What a request that timed out saw.
const NO_ANSWER: &str = "no answer in time";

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
    /// Wait until the --file holds this text.
    #[arg(long, value_name = "TEXT")]
    contains: Option<String>,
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
    File { path: PathBuf, contains: Option<String> },
    Pid(i32),
}

#[derive(Serialize)]
struct Outcome {
    target: String,
    ready: bool,
    seconds: f64,
    /// What made the target ready, or the last thing kit saw before it gave up.
    last: String,
}

pub fn run(ctx: &Ctx, args: Args) -> Result<()> {
    let timeout = Duration::from_secs(args.timeout);
    let target = Target::new(args)?;
    let start = Instant::now();
    let (ready, last) = match target.until(deadline(timeout)?) {
        Ok(ready) => (true, ready),
        Err(last) => (false, last),
    };
    let outcome =
        Outcome { target: target.label(), ready, seconds: start.elapsed().as_secs_f64(), last };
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
        if args.contains.is_some() && args.file.is_none() {
            return Err(usage("--contains goes with --file"));
        }
        if let Some(url) = args.url {
            return Target::url(url, Some(args.status.unwrap_or(200)));
        }
        if let Some(port) = args.port {
            return Ok(Target::Port(port));
        }
        if let Some(path) = args.file {
            return Ok(Target::File { path, contains: args.contains });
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
                    thread::sleep(POLL.min(deadline.saturating_duration_since(Instant::now())));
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
            Target::File { path, contains } => {
                let seen = |error: std::io::Error| match error.kind() {
                    ErrorKind::NotFound => "missing".to_owned(),
                    _ => error.to_string(),
                };
                // Only a wait for text reads the file; a directory exists as well.
                let Some(text) = contains else {
                    return fs::metadata(path).map(|_| "exists".into()).map_err(seen);
                };
                let bytes = fs::read(path).map_err(seen)?;
                if find(&bytes, text.as_bytes()) {
                    Ok(format!("contains {text:?}"))
                } else {
                    Err(format!("no {text:?} in {}", size(bytes.len() as u64)))
                }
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

fn find(haystack: &[u8], needle: &[u8]) -> bool {
    needle.is_empty() || haystack.windows(needle.len()).any(|window| window == needle)
}
