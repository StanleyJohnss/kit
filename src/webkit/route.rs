//! Request interception in a WebKit tab, for `page::route`: once the tab has a route, every
//! target of the tab, a cross-site navigation's provisional one included, pauses each request,
//! and `Answers` mocks it, fails it or sends it on.

use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use base64::Engine as _;
use futures::future::join_all;
use serde_json::{Map, Value, json};
use tokio::sync::mpsc::UnboundedSender;

use super::pipe::Pipe;
use super::target::{MISSING, Tab};
use crate::page::Stop;
use crate::page::auth::HttpAuth;
use crate::page::net::Listening;
use crate::page::route::{Paused, Preflight, Reply};

/// How long WebKit may take to take an answer.
const ANSWER: Duration = Duration::from_secs(10);

/// The calls that make a target pause its requests or, without `on`, stop: interception, the
/// cache, which Playwright turns off while routes are on so cached requests reach the routes
/// too, and the pattern that matches every request. WebKit refuses to turn interception on
/// twice or to add the same pattern again.
pub(super) fn interception(on: bool) -> [(&'static str, Value); 3] {
    let pattern = if on { "Network.addInterception" } else { "Network.removeInterception" };
    [
        ("Network.setInterceptionEnabled", json!({ "enabled": on })),
        ("Network.setResourceCachingDisabled", json!({ "disabled": on })),
        (pattern, json!({ "url": ".*", "stage": "request", "isRegex": true })),
    ]
}

impl Tab {
    /// Starts the tab-level `Network.requestIntercepted` task for `--http-auth`.
    ///
    /// We inject origin-scoped `Authorization: Basic ...` via `Network.interceptWithRequest`
    /// rather than `Emulation.setAuthCredentials`: in Playwright's WebKit build,
    /// `shouldSendAutomationCredentialsForProtectionSpace` compares `WebProtectionSpace::port()`
    /// (80/443) against `WTF::URL(origin).port().value_or(0)` (0 for default ports), rejecting
    /// default-port `http://` and `https://` origins when `origin` is set, while omitting `origin`
    /// skips host and server-type checks. Request-stage interception enforces exact origin and
    /// http-to-https upgrade scoping across all ports and `HTTPS_PROXY`, never leaks to foreign
    /// hosts or `407` proxies, and composes cleanly with `route` steps.
    pub(super) fn start_http_auth(&self, proxy: &str, http_auth: Arc<HttpAuth>) -> Listening {
        let mut events = self.events();
        let pipe = self.pipe.clone();
        let proxy = proxy.to_owned();
        let route_tx = self.state.route_tx.clone();
        let task = tokio::spawn(async move {
            let mut tasks = tokio::task::JoinSet::new();
            while let Some(event) = events.recv().await {
                while tasks.try_join_next().is_some() {}
                let (Some(target), "Network.requestIntercepted") =
                    (&event.target, event.method.as_str())
                else {
                    continue;
                };
                let request = &event.params["request"];
                let raw_id = event.params["requestId"].as_str().unwrap_or_default().to_owned();
                let id = format!("{target}/{raw_id}");
                let url = request["url"].as_str().unwrap_or_default().to_owned();
                let method = request["method"].as_str().unwrap_or_default();
                let preflight = Preflight::asked(method, &request["headers"]);
                let mut headers = request_headers(&request["headers"]);
                let tx = route_tx.lock().unwrap().clone();
                if let Some(tx) = tx {
                    let req = Some(id.clone());
                    match tx.send(Paused { id, request: req, url: url.clone(), preflight, headers })
                    {
                        Ok(()) => continue,
                        Err(unsent) => {
                            *route_tx.lock().unwrap() = None;
                            headers = unsent.0.headers;
                        }
                    }
                }
                let preflight = Preflight::asked(method, &request["headers"]);
                let params = continue_params(
                    &raw_id,
                    &headers,
                    &url,
                    preflight.as_ref(),
                    Some(http_auth.as_ref()),
                );
                let pipe = pipe.clone();
                let proxy = proxy.clone();
                let target = target.clone();
                tasks.spawn(async move {
                    let deadline = Instant::now() + ANSWER;
                    let _ = pipe
                        .call_target(
                            &proxy,
                            &target,
                            "Network.interceptWithRequest",
                            params,
                            deadline,
                        )
                        .await;
                });
            }
        });
        Listening(task)
    }

    /// Pauses every request of the tab's targets, those to come too, and reports each to
    /// `paused` until the returned task stops. A request's id is `TARGET/REQUEST`, the one
    /// `listen` counts it by. On a failure no target pauses requests any more.
    pub async fn intercept(
        &self,
        paused: UnboundedSender<Paused>,
    ) -> Result<(Answers, Listening), Stop> {
        if let Some(why) = self.bound.broken() {
            return Err(Stop::Failed(anyhow!(why)));
        }
        let proxy = self.proxy()?.to_owned();
        let http_auth = self.state.http_auth.clone();
        // When `--http-auth` already enabled interception on every target, attach `paused` to
        // its listener instead of calling `Network.setInterceptionEnabled` twice (which WebKit
        // refuses).
        if self.state.lock().auth_task.is_some() {
            *self.state.route_tx.lock().unwrap() = Some(paused);
            let answers = Answers { pipe: self.pipe.clone(), proxy, http_auth };
            return Ok((answers, Listening(tokio::spawn(std::future::pending()))));
        }
        let mut events = self.events();
        // The targets whose setup kit built before get the calls here, until none is left;
        // then every target set up later pauses its requests from the start.
        let (mut done, mut took): (Vec<String>, Vec<(String, usize)>) = (Vec::new(), Vec::new());
        loop {
            let targets: Vec<String> = {
                let mut inner = self.state.lock();
                let left = inner.prepared.iter().filter(|target| !done.contains(target));
                let left: Vec<String> = left.cloned().collect();
                if left.is_empty() {
                    inner.intercepting = true;
                    break;
                }
                left
            };
            let calls: Vec<(String, usize)> = targets
                .iter()
                .flat_map(|target| (0..3).map(move |index| (target.clone(), index)))
                .collect();
            done.extend(targets);
            let (started, deadline) = (Instant::now(), self.deadline());
            let (taken, refused, timed) = self.turn(&proxy, &calls, true, deadline).await;
            took.extend(taken);
            // A call that ran out tells a slow page from a hung one, as `bounded` does, even
            // when another target refused; the error tells both.
            let ran_out = match timed {
                Some(_) => Some(self.bound.ran_out(started, self.ping()).await),
                None => None,
            };
            let error = match (refused, ran_out) {
                (None, None) => continue,
                (Some(refused), None) => refused,
                (None, Some(why)) => anyhow!(why),
                (Some(refused), Some(why)) => anyhow!("{refused:#}; {why}"),
            };
            // Undoing the calls WebKit took sends on the requests interception paused
            // meanwhile; when that fails too, requests may wait with nothing to answer them,
            // so the page ends.
            let (_, refused, timed) =
                self.turn(&proxy, &took, false, Instant::now() + ANSWER).await;
            let undo = refused.or(timed);
            return Err(match undo {
                None => error.into(),
                Some(undo) => Stop::Failed(anyhow!(
                    "{error:#}; turning interception back off failed too: {undo:#}"
                )),
            });
        }
        let task = tokio::spawn(async move {
            while let Some(event) = events.recv().await {
                let (Some(target), "Network.requestIntercepted") =
                    (&event.target, event.method.as_str())
                else {
                    continue;
                };
                let request = &event.params["request"];
                let id = event.params["requestId"].as_str().unwrap_or_default();
                let id = format!("{target}/{id}");
                let url = request["url"].as_str().unwrap_or_default().to_owned();
                let method = request["method"].as_str().unwrap_or_default();
                let preflight = Preflight::asked(method, &request["headers"]);
                let request = Some(id.clone());
                if paused.send(Paused { id, request, url, preflight, headers: Vec::new() }).is_err()
                {
                    break;
                }
            }
        });
        let answers = Answers { pipe: self.pipe.clone(), proxy, http_auth };
        Ok((answers, Listening(task)))
    }

    /// Sends each target the call of `interception(on)` at its index, and returns the calls
    /// WebKit took, the first refusal WebKit sent and the first call that ran out, leaving out
    /// the failure of a target that went meanwhile, which has no requests left.
    async fn turn(
        &self,
        proxy: &str,
        calls: &[(String, usize)],
        on: bool,
        deadline: Instant,
    ) -> (Vec<(String, usize)>, Option<anyhow::Error>, Option<anyhow::Error>) {
        let sent = calls.iter().map(|(target, index)| {
            let (method, params) = interception(on)[*index].clone();
            self.pipe.call_target(proxy, target, method, params, deadline)
        });
        let (mut took, mut refused, mut timed) = (Vec::new(), None, None);
        for (call, result) in calls.iter().zip(join_all(sent).await) {
            match result {
                Ok(_) => took.push(call.clone()),
                Err(error) if format!("{error:#}").contains(MISSING) => {}
                Err(error) if super::target::timed_out(&error) => {
                    timed.get_or_insert(error);
                }
                Err(error) => {
                    refused.get_or_insert(error);
                }
            }
        }
        (took, refused, timed)
    }
}

/// Answers to the requests `Tab::intercept` paused, each in the target that paused it.
#[derive(Clone)]
pub struct Answers {
    pipe: Arc<Pipe>,
    proxy: String,
    http_auth: Option<Arc<HttpAuth>>,
}

impl Answers {
    /// Fulfills the request, fails it as a network error does, or with no reply sends it on
    /// (adding `--http-auth`'s Basic `Authorization` header when the URL's origin is allowed).
    pub async fn answer(&self, paused: &Paused, reply: Option<&Reply>) -> Result<()> {
        let (target, id) = paused.id.split_once('/').unwrap_or_default();
        let (method, params) = match reply {
            None => (
                "Network.interceptWithRequest",
                continue_params(
                    id,
                    &paused.headers,
                    &paused.url,
                    paused.preflight.as_ref(),
                    self.http_auth.as_deref(),
                ),
            ),
            Some(Reply::Abort) => {
                let params = json!({ "requestId": id, "errorType": "General" });
                ("Network.interceptRequestWithError", params)
            }
            Some(Reply::Fulfill { status, headers, body }) => {
                // WebKit takes the headers as an object, so names go to lower case, as
                // Playwright sends them, and a repeated one joins as one value: Set-Cookie's
                // with a line break, as Playwright joins them, the others with a comma.
                let mut fields = Map::new();
                for (name, value) in headers {
                    let name = name.to_ascii_lowercase();
                    let glue = if name == "set-cookie" { "\n" } else { ", " };
                    let joined = match fields.get(&name).and_then(Value::as_str) {
                        Some(before) => format!("{before}{glue}{value}"),
                        None => value.clone(),
                    };
                    fields.insert(name, joined.into());
                }
                let content_type = headers
                    .iter()
                    .rev()
                    .find(|(name, _)| name.eq_ignore_ascii_case("content-type"));
                let mime = content_type.and_then(|(_, value)| value.split(';').next());
                let reason = reqwest::StatusCode::from_u16(*status).ok();
                let params = json!({
                    "requestId": id,
                    "status": status,
                    "statusText": reason.and_then(|code| code.canonical_reason()).unwrap_or(""),
                    "mimeType": mime.map_or("text/plain", str::trim),
                    "headers": fields,
                    "base64Encoded": true,
                    "content": base64::engine::general_purpose::STANDARD.encode(body),
                });
                ("Network.interceptRequestWithResponse", params)
            }
        };
        let deadline = Instant::now() + ANSWER;
        self.pipe.call_target(&self.proxy, target, method, params, deadline).await?;
        Ok(())
    }
}

/// Extracts string request headers from WebKit's `request.headers` JSON object.
fn request_headers(headers: &Value) -> Vec<(String, String)> {
    let Some(map) = headers.as_object() else {
        return Vec::new();
    };
    map.iter()
        .filter_map(|(name, value)| Some((name.clone(), value.as_str()?.to_owned())))
        .collect()
}

/// Parameters for `Network.interceptWithRequest`, adding `Authorization: Basic ...` when `url`
/// is an allowed target origin, the request is not a CORS preflight, and no `Authorization`
/// header is already present.
fn continue_params(
    id: &str,
    headers: &[(String, String)],
    url: &str,
    preflight: Option<&Preflight>,
    http_auth: Option<&HttpAuth>,
) -> Value {
    let Some(http_auth) = http_auth else {
        return json!({ "requestId": id });
    };
    if preflight.is_some()
        || !http_auth.allows(url)
        || headers.iter().any(|(name, _)| name.eq_ignore_ascii_case("authorization"))
    {
        return json!({ "requestId": id });
    }
    let mut map = Map::new();
    for (name, value) in headers {
        map.insert(name.clone(), Value::String(value.clone()));
    }
    map.insert("Authorization".to_owned(), Value::String(http_auth.header().to_owned()));
    json!({ "requestId": id, "headers": map })
}
