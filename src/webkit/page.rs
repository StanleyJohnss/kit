//! What kit does in a WebKit tab's current target. The methods match `page::Page`'s.

use std::time::Instant;

use anyhow::{Result, bail};
use serde_json::json;

use super::target::Tab;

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
}
