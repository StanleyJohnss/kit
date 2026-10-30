//! `kit site status URL...`: where each URL ends after its redirects, its status, the time it
//! took, the certificate of the host it ended on and that host's address, 8 URLs at a time.

use std::collections::HashSet;
use std::net::IpAddr;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use reqwest::Method;
use reqwest::blocking::Client;
use serde::Serialize;
use url::{Host, Url};

use super::live::{self, Certificates, EXPIRING_DAYS};
use super::{bare, site_url};
use crate::Ctx;
use crate::origin::Origin;
use crate::output::{print_json, short};
use crate::process;

#[derive(clap::Args)]
pub struct Args {
    /// The URLs, such as https://example.com or localhost:4321/x; http:// and https:// only.
    #[arg(required = true, value_name = "URL")]
    urls: Vec<String>,
    /// Reach HOST, one of the URLs' hosts, directly at IP, such as example.com:203.0.113.7 or
    /// the bare IP for the first URL's host; SNI, the certificate and Host stay the host's. IP
    /// must be loopback or one NO_PROXY covers.
    #[arg(long, value_name = "HOST:IP")]
    resolve: Option<String>,
    /// A PEM file of CA certificates trusted beside the platform's, such as a Cloudflare
    /// Origin CA.
    #[arg(long, value_name = "FILE")]
    cacert: Option<PathBuf>,
    /// A header sent to https:// URLs on --resolve's host, else on the first URL's host, as
    /// 'Name: value'; repeat it for more.
    #[arg(long, value_name = "HEADER")]
    header: Vec<String>,
    /// The method of every request, redirects included.
    #[arg(long, default_value = "GET", value_parser = ["GET", "HEAD"], ignore_case = true)]
    method: String,
    /// The final statuses that pass, comma-separated, such as 200,301 [default: any below 400].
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
}

/// A redirect: its status and the URL that gave it.
#[derive(Serialize)]
struct Hop {
    status: u16,
    url: String,
}

#[derive(Serialize)]
struct Certificate {
    /// YYYY-MM-DD.
    expires: String,
    days: u64,
}

pub fn run(ctx: &Ctx, args: Args) -> Result<()> {
    let urls: Vec<Url> = args.urls.iter().map(|url| site_url(url)).collect::<Result<_>>()?;
    // Origin mode's host is --resolve's HOST when a URL has it, else the first URL's.
    let named = args.resolve.as_deref().and_then(|resolve| resolve.split_once(':'));
    let named = named.and_then(|(host, _)| {
        urls.iter().find(|url| url.host_str().is_some_and(|name| name.eq_ignore_ascii_case(host)))
    });
    let first = named.unwrap_or(&urls[0]);
    let origin =
        Origin::parse(first, args.resolve.as_deref(), args.cacert.as_deref(), &args.header)?;
    let timeout = Duration::from_secs(args.timeout);
    let (client, certificates) = live::client(&origin, timeout, None)?;
    let method = Method::from_bytes(args.method.to_ascii_uppercase().as_bytes())?;
    let sweep = Sweep { client, origin: &origin, certificates, method, timeout };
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

/// The client and what each request needs.
struct Sweep<'a> {
    client: Client,
    origin: &'a Origin,
    certificates: std::sync::Arc<Certificates>,
    method: Method,
    timeout: Duration,
}

impl Sweep<'_> {
    fn status(&self, url: &Url) -> Status {
        let started = Instant::now();
        let followed = live::follow(&self.client, self.origin, &self.method, url);
        let seconds = (started.elapsed().as_secs_f64() * 100.0).round() / 100.0;
        let mut status = Status {
            url: bare(url).into(),
            status: None,
            hops: vec![],
            end: None,
            seconds,
            certificate: None,
            ip: None,
            error: None,
        };
        let (end, response, hops) = match followed {
            Ok(followed) => followed,
            Err(error) => {
                status.error = Some(error);
                return status;
            }
        };
        status.status = Some(response.status().as_u16());
        drop(response);
        let hops = hops.into_iter().map(|(status, url)| Hop { status, url: bare(&url).into() });
        status.hops = hops.collect();
        // The certificate verifier names an IPv6 host without its brackets.
        let host = end.host_str().unwrap_or_default().trim_start_matches('[').trim_end_matches(']');
        if end.scheme() == "https" {
            let expiry = self.certificates.expiry(host);
            status.certificate = expiry.map(|(expires, days)| Certificate { expires, days });
        }
        status.ip = match end.host() {
            Some(Host::Ipv4(ip)) => Some(ip.into()),
            Some(Host::Ipv6(ip)) => Some(ip.into()),
            Some(Host::Domain(name)) => match self.origin.ip() {
                Some(ip) if name.eq_ignore_ascii_case(self.origin.host()) => Some(ip),
                _ => live::address(name, self.timeout),
            },
            None => None,
        };
        status.end = Some(bare(&end).into());
        status
    }
}

/// `http://x.dev/ 301 -> https://x.dev/ 200 0.30s cert 2027-01-14 (76 days) 203.0.113.7`, or
/// the URL and its error, with a warning line for a certificate that expires soon on the first
/// URL that ends on its host; `warned` holds those hosts.
fn print(status: &Status, warned: &mut HashSet<String>) {
    let Some(code) = status.status else {
        let error = status.error.as_deref().unwrap_or_default();
        println!("{} {}", status.url, short(error));
        return;
    };
    let mut line = status.url.clone();
    let next = status.hops.iter().skip(1).map(|hop| &hop.url).chain(&status.end);
    for (hop, next) in status.hops.iter().zip(next) {
        line += &format!(" {} -> {next}", hop.status);
    }
    line += &format!(" {code} {:.2}s", status.seconds);
    if let Some(certificate) = &status.certificate {
        line += &format!(" cert {} ({} days)", certificate.expires, certificate.days);
    }
    if let Some(ip) = status.ip {
        line += &format!(" {ip}");
    }
    println!("{line}");
    let soon = status.certificate.as_ref().filter(|certificate| certificate.days < EXPIRING_DAYS);
    let end = status.end.as_deref().and_then(|end| Url::parse(end).ok());
    let host = end.as_ref().and_then(Url::host_str).unwrap_or_default();
    if let Some(certificate) = soon.filter(|_| warned.insert(host.to_owned())) {
        let (expires, days) = (&certificate.expires, certificate.days);
        let url = &status.url;
        println!("{url} warning: certificate for {host} expires on {expires}, in {days} days");
    }
}
