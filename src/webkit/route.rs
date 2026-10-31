//! Request interception in a WebKit tab, for `page::route`: once the tab has a route, every
//! target of the tab, a cross-site navigation's provisional one included, pauses each request,
//! and `Answers` mocks it, fails it or sends it on.

use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use base64::Engine as _;
use futures::future::join_all;
use serde_json::{Map, Value, json};
use tokio::sync::mpsc::UnboundedSender;

use super::pipe::Pipe;
use super::target::{MISSING, Tab};
use crate::page::Stop;
use crate::page::net::Listening;
use crate::page::route::{Paused, Preflight, Reply};

/// How long WebKit may take to take an answer.
const ANSWER: Duration = Duration::from_secs(10);

/// The calls that make a target pause its requests, after turning its cache off as Playwright
/// does while routes are on, so cached requests reach the routes too.
pub(super) fn interception() -> [(&'static str, Value); 3] {
    [
        ("Network.setInterceptionEnabled", json!({ "enabled": true })),
        ("Network.setResourceCachingDisabled", json!({ "disabled": true })),
        ("Network.addInterception", json!({ "url": ".*", "stage": "request", "isRegex": true })),
    ]
}

impl Tab {
    /// Pauses every request of the tab's targets, those to come too, and reports each to
    /// `paused` until the returned task stops. A request's id is `TARGET/REQUEST`, the one
    /// `listen` counts it by.
    pub async fn intercept(
        &self,
        paused: UnboundedSender<Paused>,
    ) -> Result<(Answers, Listening), Stop> {
        let mut events = self.events();
        let proxy = self.proxy()?.to_owned();
        // A target whose setup kit builds from now on pauses its requests from the start; those
        // built before get the calls here.
        let targets: Vec<String> = {
            let mut inner = self.state.lock();
            inner.intercepting = true;
            let prepared = inner.prepared.iter().filter(|target| inner.targets.contains(*target));
            prepared.cloned().collect()
        };
        let calls = targets.iter().flat_map(|target| {
            interception().map(|(method, params)| {
                self.pipe.call_target(&proxy, target, method, params, self.deadline)
            })
        });
        // A target that went meanwhile has no requests left to pause.
        let mut failed = join_all(calls).await.into_iter().filter_map(Result::err);
        if let Some(error) = failed.find(|error| !format!("{error:#}").contains(MISSING)) {
            return Err(error.into());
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
                if paused.send(Paused { id, request, url, preflight }).is_err() {
                    break;
                }
            }
        });
        Ok((Answers { pipe: self.pipe.clone(), proxy }, Listening(task)))
    }
}

/// Answers to the requests `Tab::intercept` paused, each in the target that paused it.
#[derive(Clone)]
pub struct Answers {
    pipe: Arc<Pipe>,
    proxy: String,
}

impl Answers {
    /// Fulfills the request, fails it as a network error does, or with no reply sends it on.
    pub async fn answer(&self, paused: &Paused, reply: Option<&Reply>) -> Result<()> {
        let (target, id) = paused.id.split_once('/').unwrap_or_default();
        let (method, params) = match reply {
            None => ("Network.interceptWithRequest", json!({ "requestId": id })),
            Some(Reply::Abort) => {
                let params = json!({ "requestId": id, "errorType": "General" });
                ("Network.interceptRequestWithError", params)
            }
            Some(Reply::Fulfill { status, headers, body }) => {
                // WebKit takes the headers as an object, so repeated ones join as one.
                let mut fields = Map::new();
                for (name, value) in headers {
                    let joined = match fields.get(name).and_then(Value::as_str) {
                        Some(before) => format!("{before}, {value}"),
                        None => value.clone(),
                    };
                    fields.insert(name.clone(), joined.into());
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
