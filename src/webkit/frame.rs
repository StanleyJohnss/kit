//! Steps scoped to a frame in a WebKit tab: the frame's document is found through its frame
//! elements, as in Chromium, and its main world's execution context, which the tab's router
//! keeps for every frame. WebKit runs a page's cross-origin frames in the page's own target.

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use anyhow::anyhow;
use serde_json::{Value, json};

use super::target::{Frame, Tab, frame_key};
use crate::page::cdp::{FRAME, GROUPS, HOLDER_BOX, LOADS, NEAR, through};
use crate::page::{DEEP, Stop};

impl Tab {
    /// Sends the tab's scripts and input to the document of the frame that `frames` names, a
    /// frame element's selector per level from the top document down, once each frame's own
    /// document is there; until `deadline`, and then fails naming what was missing.
    pub async fn enter(&self, frames: &[String], deadline: Instant) -> Result<(), Stop> {
        self.leave();
        let mut scrolled = false;
        loop {
            let group = format!("kit-frame-{}", GROUPS.fetch_add(1, Ordering::Relaxed));
            let found = self.locate(frames, &group, &mut scrolled).await;
            if let Ok(Ok(frame)) = found {
                self.state.lock().frame = Some(frame);
                return Ok(());
            }
            let target = self.state.lock().current.clone();
            self.release_group(target.as_deref(), &group);
            match found? {
                Err(why) if Instant::now() >= deadline => return Err(Stop::Failed(anyhow!(why))),
                _ => tokio::time::sleep(Duration::from_millis(100)).await,
            }
        }
    }

    /// Sends the tab's scripts and input to its top document again, and lets the frame
    /// elements go.
    pub fn leave(&self) {
        let frame = self.state.lock().frame.take();
        if let Some(frame) = frame {
            self.release_group(Some(&frame.target), &frame.group);
        }
    }

    fn release_group(&self, target: Option<&str>, group: &str) {
        if let (Ok(proxy), Some(target)) = (self.proxy(), target) {
            let release = json!({ "objectGroup": group });
            self.pipe.notify_target(proxy, target, "Runtime.releaseObjectGroup", release);
        }
    }

    /// The frame `frames` names, its frame elements held in `group`, or why it is not there yet.
    /// A frame that shows the blank document while it asks for another, as a lazy one far from
    /// the viewport does, is scrolled into view once, which `scrolled` notes.
    async fn locate(
        &self,
        frames: &[String],
        group: &str,
        scrolled: &mut bool,
    ) -> Result<Result<Frame, String>, Stop> {
        let target = self.state.lock().current.clone();
        let target = target.ok_or_else(|| Stop::Failed(anyhow!("WebKit shows no page")))?;
        let (mut found, mut holders, mut chain) = (None, Vec::new(), target.clone());
        for css in frames {
            let quoted = serde_json::to_string(css).unwrap_or_default();
            let script = format!("(() => {{\n  const css = {quoted};\n{DEEP}\n{FRAME}\n}})()");
            let mut params = json!({ "expression": script, "objectGroup": group });
            if let Some(context) = &found {
                params["contextId"] = json!(context);
            }
            let reply = self.call_target("Runtime.evaluate", params).await?;
            if reply["wasThrown"] == true {
                let text = reply["result"]["description"].as_str().unwrap_or("an exception");
                return Err(Stop::Failed(anyhow!("frame {css}: {text}")));
            }
            let Some(holder) = reply["result"]["objectId"].as_str().map(str::to_owned) else {
                let why = match reply["result"]["value"].as_str() {
                    Some("not a frame") => format!("{css} is not an iframe"),
                    _ => format!("no frame with {css} showed up"),
                };
                return Ok(Err(why));
            };
            let node = self.call_target("DOM.describeNode", json!({ "objectId": holder })).await?;
            let frame = node["contentFrameId"].as_str().unwrap_or_default().to_owned();
            let context = self.state.lock().contexts.get(&frame_key(&target, &frame)).copied();
            let (false, Some(context)) = (frame.is_empty(), context) else {
                return Ok(Err(format!("the frame {css} did not load")));
            };
            // What the frame shows: its own document, past loading, or the blank one while its
            // element asks for another. A context the new document replaced is a frame still
            // loading.
            let state = json!({ "expression": "[location.href, document.readyState]", "contextId": context, "returnByValue": true });
            let seen = self.call_target("Runtime.evaluate", state).await.ok();
            let seen = seen.and_then(|seen| {
                serde_json::from_value::<(String, String)>(seen["result"]["value"].clone()).ok()
            });
            let loading = match seen {
                Some((href, _))
                    if href == "about:blank"
                        && self.call(&holder, LOADS, Vec::new()).await?
                            == Some(Value::Bool(true)) =>
                {
                    if !*scrolled {
                        self.call(&holder, NEAR, Vec::new()).await?;
                        *scrolled = true;
                    }
                    true
                }
                Some((_, state)) => state == "loading",
                None => true,
            };
            if loading {
                return Ok(Err(format!("the frame {css} did not load")));
            }
            chain = format!("{chain} {frame}");
            found = Some(context);
            holders.push(holder);
        }
        let Some(context) = found else { return Ok(Err("no frame given".into())) };
        Ok(Ok(Frame { target, key: chain, context, holders, group: group.into() }))
    }

    /// Calls `function` on a frame element with `arguments` and gives its value.
    async fn call(
        &self,
        holder: &str,
        function: &str,
        arguments: Vec<Value>,
    ) -> Result<Option<Value>, Stop> {
        let arguments: Vec<Value> =
            arguments.into_iter().map(|value| json!({ "value": value })).collect();
        let params = json!({ "objectId": holder, "functionDeclaration": function, "arguments": arguments, "returnByValue": true });
        let reply = self.call_target("Runtime.callFunctionOn", params).await?;
        Ok(reply["result"].get("value").cloned())
    }

    /// `at`, a point of the visual viewport of the document the tab's scripts run in, as a
    /// point of the tab's visual viewport in its CSS pixels, which WebKit's input takes.
    pub async fn place(&self, at: [f64; 2]) -> Result<[f64; 2], Stop> {
        Ok(self.placed(at).await?.0)
    }

    /// `place`, and in a frame the tab's visual viewport: its width, height and scale.
    pub async fn placed(&self, at: [f64; 2]) -> Result<([f64; 2], Option<[f64; 3]>), Stop> {
        let holders = self.state.lock().frame.as_ref().map(|frame| frame.holders.clone());
        let Some(holders) = holders else { return Ok((at, None)) };
        let held = async |holder: &String, [x, y]: [f64; 2]| {
            self.call(holder, HOLDER_BOX, vec![x.into(), y.into()]).await
        };
        through(&holders, at, held).await
    }
}
