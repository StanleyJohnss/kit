//! What kit does in a WebKit tab's current target. The methods match `page::Page`'s.

use std::collections::HashSet;
use std::time::Instant;

use anyhow::{Result, bail};
use serde_json::json;

use super::pipe::seconds;
use super::target::{Tab, UNSET};

impl Tab {
    /// Opens `url` and waits for its load event by `deadline`. A navigation within the
    /// document has no load to wait for.
    pub async fn goto(&self, url: &str, deadline: Instant) -> Result<()> {
        let started = Instant::now();
        let mut events = self.events();
        let navigate = json!({ "url": url, "pageProxyId": self.proxy()? });
        let navigated = self.pipe.call("Playwright.navigate", navigate, deadline).await?;
        let Some(loader) = navigated["loaderId"].as_str() else { return Ok(()) };
        // The targets WebKit made for this navigation, and the new document's target and main
        // frame: a cross-site one loads in a new target.
        let mut created = HashSet::new();
        let mut frame = None;
        loop {
            let event = match tokio::time::timeout_at(deadline.into(), events.recv()).await {
                Err(_) => bail!("{url} did not load in {}", seconds(started, deadline)),
                Ok(None) => return Err(self.pipe.exited()),
                Ok(Some(event)) => event,
            };
            let params = &event.params;
            match event.method.as_str() {
                "Target.targetCreated" => {
                    created.extend(params["targetInfo"]["targetId"].as_str().map(str::to_owned));
                }
                UNSET if event.target.as_ref().is_some_and(|target| created.contains(target)) => {
                    bail!("{url}: {}", params["error"].as_str().unwrap_or_default())
                }
                "Target.targetDestroyed" if self.current().is_none() => {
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
}
