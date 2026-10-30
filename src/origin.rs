//! An origin server reached past its CDN: a pinned IP for the site's host, a CA file added to
//! the platform's roots, and headers sent only to that host. `kit site check --live` and
//! deploy's health check share it.
//!
//! reqwest's `resolve()` changes only its own DNS lookup, and behind `HTTPS_PROXY` the proxy
//! resolves the host itself, so a pinned host goes past reqwest's proxy: straight to the IP
//! when it is loopback or the proxy variables leave it out, else to a `Tunnel` of kit's own on
//! loopback that asks the proxy for `CONNECT IP:443` or `IP:80`. SNI, the certificate check
//! and the Host header stay the host's. Every other host goes through the proxy as before.

use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use hyper_util::client::proxy::matcher::{Intercept, Matcher};
use reqwest::blocking::ClientBuilder;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::CertificateDer;
use rustls::pki_types::pem::PemObject;
use rustls_platform_verifier::Verifier;
use url::Url;

use crate::output::usage;

/// How long the tunnel waits for the proxy to connect and answer CONNECT.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

/// The first byte of a TLS record that carries a handshake, as a ClientHello does.
const TLS_HANDSHAKE: u8 = 0x16;

pub struct Origin {
    /// The URL's host.
    host: String,
    /// The pinned IP, and the proxies to reach it through, None when kit goes straight to it.
    pin: Option<(IpAddr, Option<Arc<Proxies>>)>,
    /// The CA certificates of the CA file.
    roots: Vec<CertificateDer<'static>>,
    headers: HeaderMap,
}

/// The proxy each scheme's variables name for the pinned IP, if any.
struct Proxies {
    https: Option<Intercept>,
    http: Option<Intercept>,
}

impl Origin {
    /// The origin of `url` from `--resolve HOST:IP` (HOST must be the URL's; a bare IP pins the
    /// URL's host), `--cacert FILE` (PEM) and `--header 'Name: value'`. Each mistake exits 2.
    pub fn parse(
        url: &Url,
        resolve: Option<&str>,
        cacert: Option<&Path>,
        headers: &[String],
    ) -> Result<Origin> {
        let host = url.host_str().unwrap_or_default().to_owned();
        let pin = resolve.map(|resolve| pin(url, resolve)).transpose()?;
        let roots = cacert.map(certificates).transpose()?.unwrap_or_default();
        let mut map = HeaderMap::new();
        for header in headers {
            let parsed = header.split_once(':').and_then(|(name, value)| {
                let name = HeaderName::from_bytes(name.trim().as_bytes()).ok()?;
                Some((name, HeaderValue::from_str(value.trim()).ok()?))
            });
            let (name, value) =
                parsed.ok_or_else(|| usage(format!("--header {header}: not 'Name: value'")))?;
            map.append(name, value);
        }
        Ok(Origin { host, pin, roots, headers: map })
    }

    /// The pinned IP, if any.
    pub fn ip(&self) -> Option<IpAddr> {
        self.pin.as_ref().map(|(ip, _)| *ip)
    }

    pub fn host(&self) -> &str {
        &self.host
    }

    /// The headers to send to `url`: those of `--header` on the origin's host, else none.
    pub fn headers(&self, url: &Url) -> Option<&HeaderMap> {
        (url.host_str() == Some(self.host.as_str()) && !self.headers.is_empty())
            .then_some(&self.headers)
    }

    /// `builder` with the host pinned, and the tunnel the client needs, which must live as
    /// long as the client. Without a pinned IP the builder stays as it is.
    pub fn client(&self, builder: ClientBuilder) -> Result<(ClientBuilder, Option<Tunnel>)> {
        let Some((ip, proxies)) = &self.pin else { return Ok((builder, None)) };
        let (address, tunnel) = match proxies {
            // Port 0 takes the URL's port, else its scheme's.
            None => (SocketAddr::new(*ip, 0), None),
            Some(proxies) => {
                let tunnel = Tunnel::open(*ip, proxies.clone())?;
                // Without a port in the URL reqwest keeps this one.
                (SocketAddr::new(Ipv4Addr::LOCALHOST.into(), tunnel.port), Some(tunnel))
            }
        };
        // Setting a proxy turns reqwest's own from the variables off, so this one gives every
        // other host the proxy they name, minus NO_PROXY's hosts.
        let host = self.host.clone();
        let env = Matcher::from_env();
        let proxy = reqwest::Proxy::custom(move |url| {
            if url.host_str() == Some(host.as_str()) {
                return None;
            }
            env.intercept(&url.as_str().parse().ok()?)?;
            proxy_variable(url.scheme())
        });
        Ok((builder.proxy(proxy).resolve(&self.host, address), tunnel))
    }

    /// The platform's certificate verifier, with the CA file's certificates as roots too.
    pub fn verifier(&self, provider: Arc<CryptoProvider>) -> Result<Verifier> {
        let verifier = match self.roots.is_empty() {
            true => Verifier::new(provider),
            false => Verifier::new_with_extra_roots(self.roots.clone(), provider),
        };
        Ok(verifier?)
    }
}

/// The IP of `--resolve` and how to reach it.
fn pin(url: &Url, resolve: &str) -> Result<(IpAddr, Option<Arc<Proxies>>)> {
    let ip = |text: &str| text.trim_start_matches('[').trim_end_matches(']').parse::<IpAddr>();
    let (host, ip) = match ip(resolve) {
        Ok(ip) => (None, ip),
        Err(_) => {
            let (host, text) = resolve.split_once(':').unwrap_or((resolve, ""));
            let ip = ip(text).map_err(|_| usage(format!("--resolve {resolve}: not HOST:IP")))?;
            (Some(host), ip)
        }
    };
    let Some(domain) = url.domain() else {
        return Err(usage(format!("--resolve {resolve}: {url} has no host name to pin")));
    };
    if host.is_some_and(|host| !host.eq_ignore_ascii_case(domain)) {
        return Err(usage(format!("--resolve {resolve}: the host is not {domain}")));
    }
    let env = Matcher::from_env();
    let literal = match ip {
        IpAddr::V4(_) => ip.to_string(),
        IpAddr::V6(_) => format!("[{ip}]"),
    };
    let intercept = |scheme: &str| env.intercept(&format!("{scheme}://{literal}/").parse().ok()?);
    let (https, http) = (intercept("https"), intercept("http"));
    if ip.is_loopback() || (https.is_none() && http.is_none()) {
        return Ok((ip, None));
    }
    if let Some(port) = url.port() {
        let only = "goes through the proxy to ports 443 and 80 only";
        return Err(usage(format!("--resolve {resolve}: {ip} {only}, not {port} of {url}")));
    }
    Ok((ip, Some(Arc::new(Proxies { https, http }))))
}

/// The certificates of a PEM file; a file kit cannot read, or one without a certificate rustls
/// takes as a root, exits 2.
fn certificates(path: &Path) -> Result<Vec<CertificateDer<'static>>> {
    let shown = path.display();
    let bytes = std::fs::read(path).map_err(|error| usage(format!("--cacert {shown}: {error}")))?;
    let found: Result<Vec<_>, _> = CertificateDer::pem_slice_iter(&bytes).collect();
    let found = found.map_err(|error| usage(format!("--cacert {shown}: {error}")))?;
    if found.is_empty() {
        return Err(usage(format!("--cacert {shown}: no PEM certificate")));
    }
    let mut store = rustls::RootCertStore::empty();
    for certificate in &found {
        store
            .add(certificate.clone())
            .map_err(|error| usage(format!("--cacert {shown}: {error}")))?;
    }
    Ok(found)
}

/// The proxy variable for `scheme` as reqwest reads it: HTTPS_PROXY or HTTP_PROXY, upper case
/// first, else ALL_PROXY. The value keeps any user name and password in it.
fn proxy_variable(scheme: &str) -> Option<String> {
    let names = match scheme {
        "https" => ["HTTPS_PROXY", "https_proxy"],
        _ => ["HTTP_PROXY", "http_proxy"],
    };
    let first = |names: [&str; 2]| names.iter().find_map(|name| std::env::var(name).ok());
    let value = first(names).filter(|value| !value.is_empty());
    value.or_else(|| first(["ALL_PROXY", "all_proxy"]).filter(|value| !value.is_empty()))
}

/// A loopback listener that carries each connection to the pinned IP: to port 443 when it
/// opens with a TLS handshake, else to port 80, through the proxy of that scheme.
pub struct Tunnel {
    port: u16,
    closed: Arc<AtomicBool>,
}

impl Tunnel {
    fn open(ip: IpAddr, proxies: Arc<Proxies>) -> Result<Tunnel> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).context("opening a tunnel")?;
        let port = listener.local_addr()?.port();
        let closed = Arc::new(AtomicBool::new(false));
        let (stop, warned) = (closed.clone(), Arc::new(AtomicBool::new(false)));
        thread::spawn(move || {
            for client in listener.incoming() {
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                let Ok(client) = client else { continue };
                let (proxies, warned) = (proxies.clone(), warned.clone());
                thread::spawn(move || {
                    // reqwest gives only a closed connection, so the first failure says why.
                    if let Err(error) = carry(client, ip, &proxies)
                        && !warned.swap(true, Ordering::Relaxed)
                    {
                        eprintln!("kit: tunnel to {ip}: {error:#}");
                    }
                });
            }
        });
        Ok(Tunnel { port, closed })
    }
}

impl Drop for Tunnel {
    /// Wakes the listener so its thread ends.
    fn drop(&mut self) {
        self.closed.store(true, Ordering::Relaxed);
        let _ = TcpStream::connect((Ipv4Addr::LOCALHOST, self.port));
    }
}

/// Connects `client` to the IP on the port its first byte picks, and copies both ways until
/// both sides are done.
fn carry(mut client: TcpStream, ip: IpAddr, proxies: &Proxies) -> Result<()> {
    let mut first = [0];
    client.set_read_timeout(Some(CONNECT_TIMEOUT))?;
    if client.peek(&mut first)? == 0 {
        return Ok(());
    }
    client.set_read_timeout(None)?;
    let (port, proxy) = match first[0] {
        TLS_HANDSHAKE => (443, &proxies.https),
        _ => (80, &proxies.http),
    };
    let target = SocketAddr::new(ip, port);
    let mut upstream = match proxy {
        Some(proxy) => connect(proxy, target)?,
        None => TcpStream::connect_timeout(&target, CONNECT_TIMEOUT)
            .with_context(|| format!("connecting to {target}"))?,
    };
    let (mut back_from, mut back_to) = (upstream.try_clone()?, client.try_clone()?);
    let back = thread::spawn(move || {
        let _ = io::copy(&mut back_from, &mut back_to);
        let _ = back_to.shutdown(Shutdown::Write);
    });
    let _ = io::copy(&mut client, &mut upstream);
    let _ = upstream.shutdown(Shutdown::Write);
    let _ = back.join();
    Ok(())
}

/// A connection to `target` through an http:// proxy's CONNECT.
fn connect(proxy: &Intercept, target: SocketAddr) -> Result<TcpStream> {
    let uri = proxy.uri();
    if uri.scheme_str() != Some("http") {
        bail!("the proxy {uri} is not http://, which the tunnel needs");
    }
    let host = uri.host().unwrap_or_default().trim_start_matches('[').trim_end_matches(']');
    let address = (host, uri.port_u16().unwrap_or(80)).to_socket_addrs()?.next();
    let address = address.with_context(|| format!("the proxy {uri} does not resolve"))?;
    let mut stream = TcpStream::connect_timeout(&address, CONNECT_TIMEOUT)
        .with_context(|| format!("connecting to the proxy {uri}"))?;
    let mut request = format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n");
    if let Some(auth) = proxy.basic_auth().and_then(|auth| auth.to_str().ok()) {
        request.push_str(&format!("Proxy-Authorization: {auth}\r\n"));
    }
    request.push_str("\r\n");
    stream.write_all(request.as_bytes())?;
    // Byte by byte, so nothing past the answer's head is read.
    stream.set_read_timeout(Some(CONNECT_TIMEOUT))?;
    let (mut head, mut byte) = (Vec::new(), [0]);
    while !head.ends_with(b"\r\n\r\n") {
        if head.len() > 8192 || stream.read(&mut byte)? == 0 {
            bail!("the proxy {uri} gave no answer to CONNECT {target}");
        }
        head.push(byte[0]);
    }
    stream.set_read_timeout(None)?;
    let line = String::from_utf8_lossy(&head);
    let line = line.lines().next().unwrap_or_default();
    if !line.split_whitespace().nth(1).is_some_and(|code| code.starts_with('2')) {
        bail!("the proxy {uri} answered CONNECT {target} with {line}");
    }
    Ok(stream)
}
