//! An origin server reached past its CDN: a pinned IP for the site's host, a CA file added to
//! the platform's roots, and headers sent only to that host over https. `kit site check --live`
//! uses it, and deploy's health check is to use it for `health_resolve` and `health_cacert`.
//!
//! reqwest's `resolve()` changes only its own DNS lookup. Behind `HTTPS_PROXY` the proxy picks
//! the address by the host's name, whatever IP kit asks for, so kit pins a host only where it
//! connects to the IP directly: the IP is loopback, or no proxy variable applies to it, as when
//! `NO_PROXY` covers it. The pinned host then skips the proxy; SNI, the certificate check and
//! the Host header stay the host's, and every other host goes through the proxy as before.

use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::sync::Arc;

use anyhow::Result;
use hyper_util::client::proxy::matcher::Matcher;
use reqwest::blocking::ClientBuilder;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use rustls::pki_types::CertificateDer;
use rustls::pki_types::pem::PemObject;
use rustls_platform_verifier::Verifier;
use url::Url;

use crate::output::usage;

pub struct Origin {
    /// The URL's host.
    host: String,
    /// The IP the host is pinned to.
    ip: Option<IpAddr>,
    /// The platform's verifier, with the CA file's certificates as roots too.
    verifier: Arc<Verifier>,
    headers: HeaderMap,
    /// The proxies the variables name, as reqwest reads them.
    proxies: Arc<Matcher>,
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
        let proxies = Arc::new(Matcher::from_env());
        let ip = resolve.map(|resolve| pin(url, resolve, &proxies)).transpose()?;
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let verifier = match cacert {
            None => Verifier::new(provider)?,
            Some(path) => {
                let invalid = |error: &dyn std::fmt::Display| {
                    usage(format!("--cacert {}: {error}", path.display()))
                };
                let bytes = std::fs::read(path).map_err(|error| invalid(&error))?;
                let roots: Result<Vec<_>, _> = CertificateDer::pem_slice_iter(&bytes).collect();
                let roots = roots.map_err(|error| invalid(&error))?;
                if roots.is_empty() {
                    return Err(invalid(&"no PEM certificate"));
                }
                // A certificate rustls cannot take as a root fails here.
                Verifier::new_with_extra_roots(roots, provider).map_err(|error| invalid(&error))?
            }
        };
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
        Ok(Origin { host, ip, verifier: Arc::new(verifier), headers: map, proxies })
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
        // host the proxy of its scheme, minus NO_PROXY's hosts, with the proxy's credentials.
        let mut builder = builder;
        for scheme in ["https", "http"] {
            let (host, proxies) = (self.host.clone(), self.proxies.clone());
            let auth = self.proxies.intercept(&format!("{scheme}://kit.invalid/").parse()?);
            let auth = auth.and_then(|proxy| proxy.basic_auth().cloned());
            let mut proxy = reqwest::Proxy::custom(move |url| {
                if url.scheme() != scheme || url.host_str() == Some(host.as_str()) {
                    return None;
                }
                let proxy = proxies.intercept(&url.as_str().parse().ok()?)?;
                Some(proxy.uri().to_string())
            });
            if let Some(auth) = auth {
                proxy = proxy.custom_http_auth(auth);
            }
            builder = builder.proxy(proxy);
        }
        // Port 0 takes the URL's port, else its scheme's, on IP.
        Ok(builder.resolve(&self.host, SocketAddr::new(ip, 0)))
    }

    /// The platform's certificate verifier, with the CA file's certificates as roots too.
    pub fn verifier(&self) -> Arc<Verifier> {
        self.verifier.clone()
    }
}

/// The IP of `--resolve`, which kit must reach directly over https and http.
fn pin(url: &Url, resolve: &str, proxies: &Matcher) -> Result<IpAddr> {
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
    let literal = match ip {
        IpAddr::V4(_) => ip.to_string(),
        IpAddr::V6(_) => format!("[{ip}]"),
    };
    let proxied = ["https", "http"].iter().any(|scheme| {
        let uri = format!("{scheme}://{literal}/").parse();
        uri.is_ok_and(|uri| proxies.intercept(&uri).is_some())
    });
    if proxied && !ip.is_loopback() {
        return Err(usage(format!(
            "--resolve {resolve}: kit reaches {ip} only directly; behind HTTPS_PROXY the proxy \
             picks the address by name. Add {ip} to NO_PROXY where a direct route exists, or \
             run without the proxy"
        )));
    }
    Ok(ip)
}
