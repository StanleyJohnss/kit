//! `kit site status URL...`: where each URL ends after its redirects, its status, the time it
//! took, the certificate of the host it ended on and that host's address, 8 URLs at a time.

use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use reqwest::Method;
use serde::Serialize;
use url::{Host, Url};

use super::live::{self, EXPIRING_DAYS, Hops, Trust};
use super::{bare, site_url};
use crate::Ctx;
use crate::origin::{self, Origin};
use crate::output::{print_json, short};
use crate::process;

#[derive(clap::Args)]
#[command(mut_arg("resolve", |arg| arg.help(
    "Reach HOST, one of the URLs' hosts, directly at IP, such as example.com:203.0.113.7, or \
     the first URL's host with a bare IP; SNI, the certificate and Host stay the host's. IP \
     must be loopback or one NO_PROXY covers"
)))]
#[command(mut_arg("header", |arg| arg.help(
    "A header sent to https:// URLs on --resolve's host, else on the first URL's host, as \
     'Name: value'; repeat it for more"
)))]
pub struct Args {
    /// The URLs, such as https://example.com or localhost:4321/x; http:// and https:// only.
    #[arg(required = true, value_name = "URL")]
    urls: Vec<String>,
    #[command(flatten)]
    origin: origin::Args,
    /// The method of every request, redirects included.
    #[arg(long, default_value = "GET", value_parser = ["GET", "HEAD"], ignore_case = true)]
    method: String,
    /// The final statuses that pass, after the redirects, comma-separated, such as 200,410
    /// [default: any below 400].
    #[arg(long, value_name = "STATUS", value_delimiter = ',')]
    #[arg(value_parser = clap::value_parser!(u16).range(100..=599))]
    expect: Vec<u16>,
    /// Seconds for each request and each address lookup.
    #[arg(long, default_value_t = 10, value_parser = clap::value_parser!(u64).range(1..))]
    timeout: u64,
}

/// What one URL gave.
#[derive(Serialize)]
struct Status {
    url: String,
    /// The final status; none when the URL did not load.
    status: Option<u16>,
    /// The redirects followed, also those before a URL that did not load.
    hops: Vec<Hop>,
    /// The URL that answered without a redirect.
    #[serde(rename = "final")]
    end: Option<String>,
    seconds: f64,
    /// The final host's certificate, over https.
    certificate: Option<Certificate>,
    /// The final host's address: the pinned one, else the local resolver's first.
    ip: Option<IpAddr>,
    error: Option<String>,
    /// The URL asked last: the final one, or the one that did not load.
    #[serde(skip)]
    reached: String,
    /// The certificate of each https host and port the URL and its redirects reached, in order.
    certificates: Vec<HostCertificate>,
}

/// A certificate and the host it was checked for, with the port when it is not 443.
#[derive(Serialize)]
struct HostCertificate {
    host: String,
    #[serde(flatten)]
    certificate: Certificate,
}

/// A redirect: its status and the URL that gave it.
#[derive(Serialize)]
struct Hop {
    status: u16,
    url: String,
}

#[derive(Clone, Serialize)]
struct Certificate {
    /// YYYY-MM-DD.
    expires: String,
    days: u64,
}

pub fn run(ctx: &Ctx, args: Args) -> Result<()> {
    let urls: Vec<Url> = args.urls.iter().map(|url| site_url(url)).collect::<Result<_>>()?;
    // Origin mode's host is --resolve's HOST when a URL has it, else the first URL's.
    let named = args.origin.resolve.as_deref().and_then(|resolve| resolve.split_once(':'));
    let named = named.and_then(|(host, _)| {
        urls.iter().find(|url| url.host_str().is_some_and(|name| name.eq_ignore_ascii_case(host)))
    });
    let origin = args.origin.origin(named.unwrap_or(&urls[0]))?;
    let (trust, timeout) = (origin.verifier()?, Duration::from_secs(args.timeout));
    // Each URL gets a client of its own, so a certificate is known to belong to the request
    // that checked it; one built here fails before any request.
    live::client(&origin, &trust, timeout, None, true)?;
    let method = Method::from_bytes(args.method.to_ascii_uppercase().as_bytes())?;
    let addresses = Addresses::default();
    let sweep = Sweep { origin: &origin, trust, method, timeout, addresses };
    let statuses = live::parallel(&urls, |url| sweep.status(url));
    if process::interrupted() != 0 {
        bail!("interrupted");
    }
    let passes = |status: &Status| match status.status {
        Some(code) if args.expect.is_empty() => code < 400,
        Some(code) => args.expect.contains(&code),
        None => false,
    };
    if ctx.json {
        print_json(&statuses)?;
    } else {
        let mut warned = HashSet::new();
        statuses.iter().for_each(|status| print(status, &mut warned));
    }
    let failing = statuses.iter().filter(|status| !passes(status)).count();
    if failing > 0 {
        let expected = if args.expect.is_empty() { "400 or above" } else { "outside --expect" };
        bail!("{failing} of {} URLs did not load or answered {expected}", statuses.len());
    }
    Ok(())
}

/// Each host name's address once a lookup finished in time, none when it does not resolve.
type Addresses = Mutex<HashMap<String, Arc<Mutex<Option<Option<IpAddr>>>>>>;

/// What each request needs.
struct Sweep<'a> {
    origin: &'a Origin,
    trust: Trust,
    method: Method,
    timeout: Duration,
    addresses: Addresses,
}

impl Sweep<'_> {
    fn status(&self, url: &Url) -> Status {
        let mut status = Status {
            url: bare(url).into(),
            status: None,
            hops: vec![],
            end: None,
            seconds: 0.0,
            certificate: None,
            ip: None,
            error: None,
            reached: bare(url).into(),
            certificates: vec![],
        };
        let started = Instant::now();
        let seconds = || (started.elapsed().as_secs_f64() * 100.0).round() / 100.0;
        let built = live::client(self.origin, &self.trust, self.timeout, None, true);
        let (client, certificates) = match built {
            Ok(built) => built,
            Err(error) => {
                status.error = Some(format!("did not load: {error:#}"));
                status.seconds = seconds();
                return status;
            }
        };
        // One request at a time, each on a connection of its own: the certificate checked
        // during a request for its host is that host's and port's.
        let mut seen: Vec<HostCertificate> = Vec::new();
        let mut asked = |url: &Url| {
            let name = url.host_str().unwrap_or_default();
            let name = name.trim_start_matches('[').trim_end_matches(']');
            let Some((expires, days)) = certificates.take_last(name) else { return };
            let host = host_port(url);
            if url.scheme() == "https" && !seen.iter().any(|had| had.host == host) {
                seen.push(HostCertificate { host, certificate: Certificate { expires, days } });
            }
        };
        let followed = live::follow(&client, self.origin, &self.method, url, &mut asked);
        status.seconds = seconds();
        let hops = |hops: Hops| {
            let hops = hops.into_iter().map(|(status, url)| Hop { status, url: bare(&url).into() });
            hops.collect()
        };
        let (end, code, followed) = match followed {
            Ok((end, response, followed)) => (end, response.status().as_u16(), followed),
            Err(stopped) => {
                status.hops = hops(stopped.hops);
                status.reached = bare(&stopped.at).into();
                status.error = Some(stopped.error);
                status.certificates = seen;
                return status;
            }
        };
        status.status = Some(code);
        status.hops = hops(followed);
        let found = seen.iter().find(|had| had.host == host_port(&end));
        let found = found.filter(|_| end.scheme() == "https");
        status.certificate = found.map(|had| had.certificate.clone());
        status.certificates = seen;
        status.ip = match end.host() {
            Some(Host::Ipv4(ip)) => Some(ip.into()),
            Some(Host::Ipv6(ip)) => Some(ip.into()),
            Some(Host::Domain(name)) => match self.origin.ip() {
                Some(ip) if name.eq_ignore_ascii_case(self.origin.host()) => Some(ip),
                _ => self.address(name),
            },
            None => None,
        };
        status.reached = bare(&end).into();
        status.end = Some(status.reached.clone());
        status
    }

    /// The first address the local resolver gives `name`, asked once per sweep: another URL
    /// that ends on it waits for the lookup, and after one that timed out it asks again.
    fn address(&self, name: &str) -> Option<IpAddr> {
        let slot = {
            let mut addresses = self.addresses.lock().unwrap_or_else(|poison| poison.into_inner());
            addresses.entry(name.to_ascii_lowercase()).or_default().clone()
        };
        let mut slot = slot.lock().unwrap_or_else(|poison| poison.into_inner());
        if let Some(found) = *slot {
            return found;
        }
        let found = live::address(name, self.timeout).ok()?;
        *slot = Some(found);
        found
    }
}

/// The URL's host, with the port when it is not the scheme's.
fn host_port(url: &Url) -> String {
    let host = url.host_str().unwrap_or_default();
    match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_owned(),
    }
}

/// `http://x.dev/ 301 -> https://x.dev/ 200 0.30s cert 2027-01-14 (76 days) 203.0.113.7`, or
/// the redirects and the error, with a warning line for each certificate on the way that
/// expires soon, after the first URL that reached its host; `warned` holds those hosts.
fn print(status: &Status, warned: &mut HashSet<String>) {
    let mut line = status.url.clone();
    let next = status.hops.iter().skip(1).map(|hop| &hop.url).chain([&status.reached]);
    for (hop, next) in status.hops.iter().zip(next) {
        line += &format!(" {} -> {next}", hop.status);
    }
    match status.status {
        Some(code) => {
            line += &format!(" {code} {:.2}s", status.seconds);
            if let Some(certificate) = &status.certificate {
                line += &format!(" cert {} ({} days)", certificate.expires, certificate.days);
            }
            if let Some(ip) = status.ip {
                line += &format!(" {ip}");
            }
        }
        None => line += &format!(" {}", short(status.error.as_deref().unwrap_or_default())),
    }
    println!("{line}");
    let soon = status.certificates.iter().filter(|had| had.certificate.days < EXPIRING_DAYS);
    for HostCertificate { host, certificate: Certificate { expires, days } } in soon {
        if warned.insert(host.clone()) {
            let url = &status.url;
            println!("{url} warning: certificate for {host} expires on {expires}, in {days} days");
        }
    }
}
