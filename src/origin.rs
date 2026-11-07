//! An origin server reached past its CDN: a pinned IP for the site's host, a CA file added to
//! the platform's roots, and headers sent only to that host over https. `kit site check --live`
//! uses it. Deploy's `health_resolve` does not: from box the proxy covers every public IP, so
//! deploy asks a pinned health URL with curl on the deploy host instead; it reads
//! `health_cacert` with `certificates`.
//!
//! reqwest's `resolve()` changes only its own DNS lookup. Behind `HTTPS_PROXY` the proxy picks
//! the address by the host's name, whatever IP kit asks for, so kit pins a host only where it
//! connects to the IP directly: the IP is loopback, or no proxy variable applies to it, as when
//! `NO_PROXY` covers it. The pinned host then skips the proxy; SNI, the certificate check and
//! the Host header stay the host's, and every other host goes through the proxy as before.

use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Result;
use hyper_util::client::proxy::matcher::Matcher;
use reqwest::blocking::ClientBuilder;
use reqwest::header::{COOKIE, HeaderMap, HeaderName, HeaderValue};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::CertificateDer;
use rustls::pki_types::pem::PemObject;
use rustls_platform_verifier::Verifier;
use url::Url;

use crate::output::usage;

/// The flags of origin mode, which `kit site check --live` and `kit site status` share.
#[derive(clap::Args)]
#[group(id = "origin")]
pub struct Args {
    /// Reach the host directly at IP, the origin behind its CDN, such as
    /// example.com:203.0.113.7, example.com:[2001:db8::7] or the bare IP; SNI, the certificate
    /// and Host stay the host's. IP must be loopback or one NO_PROXY covers.
    #[arg(long, value_name = "HOST:IP")]
    pub resolve: Option<String>,
    /// A PEM file of CA certificates trusted beside the platform's, such as a Cloudflare
    /// Origin CA.
    #[arg(long, value_name = "FILE")]
    pub cacert: Option<PathBuf>,
    /// A header sent to the host only, over https, as 'Name: value'; repeat it for more.
    #[arg(long, value_name = "HEADER")]
    pub header: Vec<String>,
}

impl Args {
    /// The origin of `url` from these flags.
    pub fn origin(&self, url: &Url) -> Result<Origin> {
        Origin::parse(url, self.resolve.as_deref(), self.cacert.as_deref(), &self.header)
    }
}

pub struct Origin {
    /// The URL's host.
    host: String,
    /// The IP the host is pinned to.
    ip: Option<IpAddr>,
    /// The CA file's certificates, each one rustls takes as a trust anchor.
    roots: Vec<CertificateDer<'static>>,
    /// ring, the provider of the verifier and of the client's TLS.
    provider: Arc<CryptoProvider>,
    headers: HeaderMap,
}

impl Origin {
    /// The origin of `url` from `--resolve HOST:IP` (HOST must be the URL's; a bare IP pins the
    /// URL's host), `--cacert FILE` (PEM) and `--header 'Name: value'`. Each mistake exits 2,
    /// and so does a pin that would have to go through the proxy.
    pub fn parse(
        url: &Url,
        resolve: Option<&str>,
        cacert: Option<&Path>,
        headers: &[String],
    ) -> Result<Origin> {
        let host = url.host_str().unwrap_or_default().to_owned();
        let ip = resolve.map(|resolve| pin(url, resolve)).transpose()?;
        let roots = cacert.map(|path| certificates(path, "--cacert")).transpose()?;
        let roots = roots.unwrap_or_default();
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
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        Ok(Origin { host, ip, roots, provider, headers: map })
    }

    /// Adds `cookies`, a Cookie header's value, to what goes to the origin's host, after the
    /// cookies of a `--header 'Cookie: …'`. Nothing is added for an empty value.
    pub fn add_cookies(&mut self, cookies: &str) -> Result<()> {
        if cookies.is_empty() {
            return Ok(());
        }
        let given = self.headers.get(COOKIE).and_then(|value| value.to_str().ok());
        let joined = given.map_or(cookies.to_owned(), |given| format!("{given}; {cookies}"));
        // The error names no value: the cookies are a session's.
        let value = HeaderValue::from_str(&joined)
            .map_err(|_| usage("--auth: a cookie that cannot go in a Cookie header"))?;
        self.headers.insert(COOKIE, value);
        Ok(())
    }

    /// The pinned IP, if any.
    pub fn ip(&self) -> Option<IpAddr> {
        self.ip
    }

    pub fn host(&self) -> &str {
        &self.host
    }

    /// The headers to send to `url`: those of `--header` on an https:// URL on the origin's
    /// host, else none, so they never cross the network in the clear.
    pub fn headers(&self, url: &Url) -> Option<&HeaderMap> {
        let on_host = url.scheme() == "https" && url.host_str() == Some(self.host.as_str());
        (on_host && !self.headers.is_empty()).then_some(&self.headers)
    }

    /// `builder` with the host pinned to its IP, reached directly; without a pinned IP the
    /// builder stays as it is.
    pub fn client(&self, builder: ClientBuilder) -> Result<ClientBuilder> {
        let Some(ip) = self.ip else { return Ok(builder) };
        // Setting a proxy turns reqwest's own from the variables off, so these give every other
        // host its scheme's proxy variable, user name and password included, minus NO_PROXY.
        let proxies = Arc::new(Matcher::from_env());
        let mut builder = builder;
        for scheme in ["https", "http"] {
            let Some((_, value)) = proxy_variable(scheme) else { continue };
            let (host, proxies) = (self.host.clone(), proxies.clone());
            builder = builder.proxy(reqwest::Proxy::custom(move |url| {
                if url.scheme() != scheme || url.host_str() == Some(host.as_str()) {
                    return None;
                }
                proxies.intercept(&url.as_str().parse().ok()?)?;
                Some(value.clone())
            }));
        }
        // Port 0 takes the URL's port, else its scheme's, on IP.
        Ok(builder.resolve(&self.host, SocketAddr::new(ip, 0)))
    }

    /// The platform's certificate verifier, with the CA file's certificates as roots too, and
    /// the provider it uses, for the client's TLS as well.
    pub fn verifier(&self) -> Result<(Arc<Verifier>, Arc<CryptoProvider>)> {
        let provider = self.provider.clone();
        let verifier = match self.roots.is_empty() {
            true => Verifier::new(provider.clone())?,
            false => Verifier::new_with_extra_roots(self.roots.clone(), provider.clone())?,
        };
        Ok((Arc::new(verifier), provider))
    }
}

/// The IP of `--resolve`, which kit must reach directly over https and http.
fn pin(url: &Url, resolve: &str) -> Result<IpAddr> {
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
    if ip.is_loopback() {
        return Ok(ip);
    }
    let literal = match ip {
        IpAddr::V4(_) => ip.to_string(),
        IpAddr::V6(_) => format!("[{ip}]"),
    };
    let proxies = Matcher::from_env();
    let proxied = ["https", "http"].into_iter().find(|scheme| {
        let uri = format!("{scheme}://{literal}/").parse();
        uri.is_ok_and(|uri| proxies.intercept(&uri).is_some())
    });
    if let Some((name, _)) = proxied.and_then(proxy_variable) {
        return Err(usage(format!(
            "--resolve {resolve}: kit pins only a loopback address or one NO_PROXY already \
             covers; through the proxy ({name}) the address is picked by name"
        )));
    }
    Ok(ip)
}

/// The certificates of a PEM file, each checked as a trust anchor so a bad one exits 2 here on
/// every platform; a file kit cannot read, or one without a certificate, exits 2 too. `name`,
/// the flag or setting, leads the error.
pub(crate) fn certificates(path: &Path, name: &str) -> Result<Vec<CertificateDer<'static>>> {
    let invalid =
        |error: &dyn std::fmt::Display| usage(format!("{name} {}: {error}", path.display()));
    let bytes = std::fs::read(path).map_err(|error| invalid(&error))?;
    let roots: Result<Vec<_>, _> = CertificateDer::pem_slice_iter(&bytes).collect();
    let roots = roots.map_err(|error| invalid(&error))?;
    if roots.is_empty() {
        return Err(invalid(&"no PEM certificate"));
    }
    let mut store = rustls::RootCertStore::empty();
    for root in &roots {
        store.add(root.clone()).map_err(|error| invalid(&error))?;
    }
    Ok(roots)
}

/// The proxy variable for `scheme` as hyper-util's Matcher reads it, its name and value:
/// HTTPS_PROXY or HTTP_PROXY, upper case first, else ALL_PROXY. The value keeps any user name
/// and password in it.
fn proxy_variable(scheme: &str) -> Option<(&'static str, String)> {
    let own = match scheme {
        "https" => ["HTTPS_PROXY", "https_proxy"],
        _ => ["HTTP_PROXY", "http_proxy"],
    };
    let first = |names: [&'static str; 2]| {
        let set = names.into_iter().find_map(|name| Some((name, std::env::var(name).ok()?)));
        set.filter(|(_, value)| !value.is_empty())
    };
    first(own).or_else(|| first(["ALL_PROXY", "all_proxy"]))
}
