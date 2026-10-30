//! What kit does in a WebKit tab's current target: navigate, tell the document it shows and
//! evaluate scripts. The methods match `page::Page`'s.

use std::pin::pin;
use std::time::Instant;

use anyhow::{Result, anyhow, bail};
use futures::future::{Either, select};
use serde_json::{Value, json};
use tokio::sync::oneshot;

use super::target::{MISSING, Tab};
use crate::page::{Shown, Stop};

impl Tab {
    /// Opens `url` and waits for its load event by `deadline`; running out of time is no
    /// error, since the network-idle wait after it decides. A navigation within the document
    /// has no load to wait for.
    pub async fn goto(&self, url: &str, deadline: Instant) -> Result<()> {
        let mut events = self.events();
        self.state.lock().failed = None;
        let navigate = json!({ "url": url, "pageProxyId": self.proxy()? });
        let navigated = self.pipe.call("Playwright.navigate", navigate, deadline).await?;
        let Some(loader) = navigated["loaderId"].as_str() else { return Ok(()) };
        // The new document's target and main frame: a cross-site one loads in a new target.
        let mut frame = None;
        loop {
            let event = tokio::time::timeout_at(deadline.into(), events.recv()).await;
            // A provisional target that could not be set up never runs.
            let failed = self.state.lock().failed.take();
            if let Some(error) = failed {
                bail!("{url}: {error}");
            }
            let event = match event {
                Err(_) => return Ok(()),
                Ok(None) => return Err(self.pipe.exited()),
                Ok(Some(event)) => event,
            };
            let params = &event.params;
            match event.method.as_str() {
                // A failure that names another navigation's loader is not this one's.
                "Playwright.provisionalLoadFailed"
                    if params["loaderId"].as_str().is_none_or(|failed| failed == loader) =>
                {
                    bail!("{url}: {}", params["error"].as_str().unwrap_or("failed to load"))
                }
                "Page.frameNavigated"
                    if params["frame"].get("parentId").is_none()
                        && params["frame"]["loaderId"] == loader =>
                {
                    frame = Some((event.target.clone(), params["frame"]["id"].clone()));
                }
                "Page.loadEventFired"
                    if frame.as_ref().is_some_and(|(target, id)| {
                        *target == event.target && params["frameId"] == *id
                    }) =>
                {
                    return Ok(());
                }
                _ => {}
            }
        }
    }

    /// The document the current target's main frame shows, as kit last heard of it.
    pub async fn shown(&self, _deadline: Instant) -> Option<Result<Shown, Stop>> {
        let inner = self.state.lock();
        let document = inner.documents.get(inner.current.as_ref()?)?;
        Some(Ok(Shown { url: document.url.clone(), document: document.loader.clone() }))
    }

    /// Evaluates an expression in the current document and returns its value. The error also
    /// says whether the script may have run, as Chromium's does. WebKit never answers for a
    /// promise whose document went away, so a new document or the target's end stops the wait.
    pub async fn evaluate(&self, expression: String) -> Result<Value, (Stop, bool)> {
        let (proxy, target, went) = {
            let mut inner = self.state.lock();
            let target = inner.current.clone();
            let Some(target) = target else {
                return Err((Stop::Failed(anyhow!("WebKit shows no page")), false));
            };
            let (gone, went) = oneshot::channel();
            inner.waiting.retain(|(_, gone)| !gone.is_closed());
            inner.waiting.push((target.clone(), gone));
            (self.proxy().map_err(|error| (Stop::Failed(error), false))?, target, went)
        };
        // A sender dropped as WebKit exits leaves the answer, which then fails, to decide.
        let went = async {
            if went.await.is_err() {
                std::future::pending::<()>().await;
            }
        };
        match select(pin!(self.run(proxy, &target, expression)), pin!(went)).await {
            Either::Left((value, _)) => value,
            Either::Right(_) => Err((Stop::Reloaded(None), true)),
        }
    }

    /// Runs `expression` in `target` and awaits its value in two calls, since WebKit's
    /// Runtime.evaluate cannot await. The script's own failure becomes a value, so a rejection
    /// is not also a page error.
    async fn run(
        &self,
        proxy: &str,
        target: &str,
        expression: String,
    ) -> Result<Value, (Stop, bool)> {
        let deadline = Instant::now() + self.state.timeout;
        let call = |method, params| self.pipe.call_target(proxy, target, method, params, deadline);
        let source = format!(
            "Promise.resolve().then(() => ({expression}\n)).then((value) => ({{ value }}), (error) => ({{ error: String(error) }}))"
        );
        let started = call("Runtime.evaluate", json!({ "expression": source }));
        let started = started.await.map_err(|error| (stop(error), false))?;
        if started["wasThrown"] == true {
            return Err((thrown(&started["result"]), true));
        }
        let Some(promise) = started["result"]["objectId"].as_str() else {
            return Err((Stop::Failed(anyhow!("WebKit gave no promise")), true));
        };
        let settle = json!({ "promiseObjectId": promise, "returnByValue": true });
        let settled = call("Runtime.awaitPromise", settle).await;
        let _ = call("Runtime.releaseObject", json!({ "objectId": promise })).await;
        let settled = settled.map_err(|error| (stop(error), true))?;
        if settled["wasThrown"] == true {
            return Err((thrown(&settled["result"]), true));
        }
        let outcome = &settled["result"]["value"];
        if let Some(error) = outcome.get("error") {
            let error = error.as_str().unwrap_or_default();
            return Err((Stop::Failed(anyhow!("script failed: {error}")), true));
        }
        // undefined comes back as no value.
        Ok(outcome.get("value").cloned().unwrap_or(Value::Null))
    }
}

/// A call to a target that is gone, or about a promise whose document went away before kit
/// heard of it, is a reload.
fn stop(error: anyhow::Error) -> Stop {
    let text = format!("{error:#}");
    let signs =
        [MISSING, "Missing injected script for given", "Could not find object with given id"];
    if signs.iter().any(|sign| text.contains(sign)) {
        Stop::Reloaded(None)
    } else {
        Stop::from(error)
    }
}

/// The exception a script threw outside its promise, such as a syntax error.
fn thrown(result: &Value) -> Stop {
    let text = result["description"].as_str().and_then(|text| text.lines().next());
    Stop::Failed(anyhow!("script failed: {}", text.unwrap_or("an exception")))
}
