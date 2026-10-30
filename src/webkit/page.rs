//! What kit does in a WebKit tab's current target: navigate, tell the document it shows and
//! evaluate scripts. The methods match `page::Page`'s.

use std::pin::pin;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};
use futures::future::{Either, select};
use serde_json::{Value, json};
use tokio::sync::oneshot;

use super::pipe::seconds;
use super::target::{MISSING, Tab, UNSET};
use crate::page::{Shown, Stop};

impl Tab {
    /// Opens `url` and waits for its load event by `deadline`. A navigation within the
    /// document has no load to wait for.
    pub async fn goto(&self, url: &str, deadline: Instant) -> Result<()> {
        let started = Instant::now();
        let mut events = self.events();
        let navigate = json!({ "url": url, "pageProxyId": self.proxy()? });
        let navigated = self.pipe.call("Playwright.navigate", navigate, deadline).await?;
        let Some(loader) = navigated["loaderId"].as_str() else { return Ok(()) };
        // The navigation's newest provisional target, and the new document's target and main
        // frame: a cross-site one loads in a new target.
        let mut provisional: Option<String> = None;
        let mut frame = None;
        loop {
            let event = match tokio::time::timeout_at(deadline.into(), events.recv()).await {
                Err(_) => bail!("{url} did not load in {}", seconds(started, deadline)),
                Ok(None) => return Err(self.pipe.exited()),
                Ok(Some(event)) => event,
            };
            let params = &event.params;
            // A target the page shows or is about to show; one a later one replaced does not
            // matter any more.
            let target = params["targetId"].as_str();
            let ours = |provisional: &Option<String>| {
                target.is_some()
                    && (target == provisional.as_deref()
                        || target == self.state.lock().current.as_deref())
            };
            match event.method.as_str() {
                "Target.targetCreated" => {
                    let info = &params["targetInfo"];
                    if info["type"] == "page" && info["isProvisional"] == true {
                        provisional = info["targetId"].as_str().map(str::to_owned);
                    }
                }
                UNSET if ours(&provisional) => {
                    bail!("{url}: {}", params["error"].as_str().unwrap_or_default())
                }
                "Target.targetDestroyed" if ours(&provisional) => {
                    bail!("{url}: the page's web process ended")
                }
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

    /// Evaluates a script in the current document and returns its value, awaited when it is a
    /// promise, by the command's deadline. The error also says whether the script may have
    /// run, as Chromium's does. WebKit never answers for a promise whose document went away, so
    /// a new document or the target's end stops the wait.
    pub async fn evaluate(&self, expression: String) -> Result<Value, (Stop, bool)> {
        let (proxy, target, went) = {
            let mut inner = self.state.lock();
            let target = inner.current.clone();
            // The current target ending with no commit is a crash.
            let Some(target) = target.filter(|target| inner.targets.contains(target)) else {
                return Err((ended(), false));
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
        // Dropping the losing call gives up its place among the pipe's pending calls.
        match select(pin!(self.run(proxy, &target, expression)), pin!(went)).await {
            Either::Left((value, _)) => value,
            // The router told of the document's end, so it has handled the target's: the
            // current target ending with no commit is a crash, which a retry cannot mend.
            Either::Right(_) if self.ended_in(&target) == Some(true) => Err((ended(), true)),
            Either::Right(_) => Err((Stop::Reloaded(None), true)),
        }
    }

    /// Whether `target`, still the current target, was destroyed: no target was committed in
    /// its place. None while it is the current target and exists.
    fn ended_in(&self, target: &str) -> Option<bool> {
        let inner = self.state.lock();
        let (current, exists) =
            (inner.current.as_deref() == Some(target), inner.targets.contains(target));
        (!current || !exists).then_some(current && !exists)
    }

    /// A failed call's stop. A call to a target that is gone may fail before the router has
    /// handled the target's end, so this waits up to 100 ms to tell a crash from a commit.
    async fn lost(&self, target: &str, error: anyhow::Error) -> Stop {
        if !format!("{error:#}").contains(MISSING) {
            return stop(error);
        }
        let until = Instant::now() + Duration::from_millis(100);
        while self.ended_in(target).is_none() && Instant::now() < until {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        if self.ended_in(target) == Some(true) { ended() } else { stop(error) }
    }

    /// Lets WebKit drop the object a result names, without waiting for its answer.
    fn release(&self, proxy: &str, target: &str, result: &Value) {
        if let Some(object) = result["objectId"].as_str() {
            let release = json!({ "objectId": object });
            self.pipe.notify_target(proxy, target, "Runtime.releaseObject", release);
        }
    }

    /// Runs `expression` in `target` as a script, as Chromium's Runtime.evaluate takes it, so
    /// statements and a trailing `;` work. An object, a promise among them, comes back through
    /// a second call that awaits it, since WebKit's Runtime.evaluate cannot await.
    async fn run(
        &self,
        proxy: &str,
        target: &str,
        expression: String,
    ) -> Result<Value, (Stop, bool)> {
        let deadline = self.deadline;
        let call = |method, params| self.pipe.call_target(proxy, target, method, params, deadline);
        let ran = match call("Runtime.evaluate", json!({ "expression": expression })).await {
            Ok(ran) => ran,
            Err(error) => {
                // Only a target that is gone or a document with no context never ran it.
                let text = format!("{error:#}");
                let reached = !GONE.iter().any(|sign| text.contains(sign));
                return Err((self.lost(target, error).await, reached));
            }
        };
        if ran["wasThrown"] == true {
            self.release(proxy, target, &ran["result"]);
            return Err((thrown(&ran["result"]), true));
        }
        let result = &ran["result"];
        // A primitive comes with its value, undefined with none.
        let Some(object) = result["objectId"].as_str() else {
            return Ok(result.get("value").cloned().unwrap_or(Value::Null));
        };
        let this = "function () { return this; }";
        let settle = json!({ "objectId": object, "functionDeclaration": this, "awaitPromise": true, "returnByValue": true });
        let settled = call("Runtime.callFunctionOn", settle).await;
        self.release(proxy, target, result);
        let settled = match settled {
            Ok(settled) => settled,
            Err(error) => return Err((self.lost(target, error).await, true)),
        };
        if settled["wasThrown"] == true {
            self.release(proxy, target, &settled["result"]);
            return Err((thrown(&settled["result"]), true));
        }
        Ok(settled["result"].get("value").cloned().unwrap_or(Value::Null))
    }
}

fn ended() -> Stop {
    Stop::Failed(anyhow!("the page's web process ended"))
}

/// WebKit's errors for a call whose target or document is gone, so the script never ran.
const GONE: [&str; 3] = [MISSING, "Missing injected script for given", "Missing execution state"];

/// A call to a target that is gone, to a document with no context, or about an object whose
/// document went away before kit heard of it, is a reload.
fn stop(error: anyhow::Error) -> Stop {
    let text = format!("{error:#}");
    let lost = "Could not find object with given id";
    if GONE.iter().chain([&lost]).any(|sign| text.contains(sign)) {
        Stop::Reloaded(None)
    } else {
        Stop::from(error)
    }
}

/// The exception a script threw, or the reason its promise rejected with.
fn thrown(result: &Value) -> Stop {
    let text = result["description"].as_str().and_then(|text| text.lines().next());
    Stop::Failed(anyhow!("script failed: {}", text.unwrap_or("an exception")))
}
