//! WebKit's inspector pipe: JSON messages, each ended by a NUL byte, that kit writes to the
//! browser's fd 3 and reads from its fd 4.

use std::cell::Cell;
use std::collections::{HashMap, VecDeque};
use std::io::{self, BufRead, BufReader, PipeReader, PipeWriter, Write};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};

use crate::process;

/// How many lines of WebKit's output an error message quotes.
const TAIL: usize = 30;
/// How long WebKit gets to quit after `Playwright.close` before kit kills its group.
const CLOSE: Duration = Duration::from_secs(5);

/// An event from the browser, a page proxy or a page target.
pub struct Event {
    pub method: String,
    pub params: Value,
    /// The page proxy the message names, if it names one.
    pub page_proxy: Option<String>,
    /// The page target that sent it, for an event that came in `Target.dispatchMessageFromTarget`.
    pub target: Option<String>,
}

/// WebKit's answer to a call: the result, or its error; None when WebKit exited first.
type Reply = Result<Value, Option<String>>;
/// The calls that wait for an answer, by id; None once WebKit's end of the pipe has closed.
type Pending = Arc<Mutex<Option<HashMap<i64, oneshot::Sender<Reply>>>>>;

/// A running WebKit and the pipe to it.
pub struct Pipe {
    child: Option<Child>,
    writer: PipeWriter,
    /// The last id used, shared by the calls to the browser, page proxies and page targets.
    last: Cell<i64>,
    pending: Pending,
    events: tokio::sync::Mutex<mpsc::UnboundedReceiver<Event>>,
    /// The last lines of WebKit's stdout and stderr, for error messages.
    tail: Arc<Mutex<VecDeque<String>>>,
    /// How long each call waits for its answer.
    timeout: Duration,
}

impl Pipe {
    /// Starts `command` in a process group of its own, with the pipe on its fds 3 and 4.
    pub fn spawn(mut command: Command, timeout: Duration) -> Result<Pipe> {
        let program = command.get_program().to_owned();
        // std's pipes are close-on-exec, and opened before the spawn they take kit's lowest
        // free descriptors, so std's own exec-error pipe in the child cannot sit on 3 or 4.
        let (child_reads, writer) = io::pipe()?;
        let (reader, child_writes) = io::pipe()?;
        let (output, output_end) = io::pipe()?;
        let ends = [OwnedFd::from(child_reads), OwnedFd::from(child_writes)];
        let raw = [ends[0].as_raw_fd(), ends[1].as_raw_fd()];
        command.stdin(Stdio::null()).stdout(output_end.try_clone()?).stderr(output_end);
        process::own_group(&mut command);
        // SAFETY: fcntl and dup2 are async-signal-safe and touch only descriptors.
        unsafe {
            command.pre_exec(move || {
                // Copy both ends above 10 first, so that placing one cannot overwrite the other;
                // the copies close on exec, while dup2's targets stay open.
                let read = libc::fcntl(raw[0], libc::F_DUPFD_CLOEXEC, 10);
                let write = libc::fcntl(raw[1], libc::F_DUPFD_CLOEXEC, 10);
                if read < 0 || write < 0 || libc::dup2(read, 3) < 0 || libc::dup2(write, 4) < 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child =
            command.spawn().with_context(|| format!("starting {}", program.to_string_lossy()))?;
        // Kit keeps only its own ends, so WebKit's exit closes the pipe and the output.
        drop(command);
        drop(ends);
        let pending: Pending = Arc::new(Mutex::new(Some(HashMap::new())));
        let (events, receiver) = mpsc::unbounded_channel();
        let tail = Arc::default();
        thread::spawn({
            let pending = pending.clone();
            move || read(reader, &pending, &events)
        });
        thread::spawn({
            let tail = Arc::clone(&tail);
            move || keep_tail(output, &tail)
        });
        Ok(Pipe {
            child: Some(child),
            writer,
            last: Cell::new(0),
            pending,
            events: tokio::sync::Mutex::new(receiver),
            tail,
            timeout,
        })
    }

    /// A call to the browser.
    pub async fn call(&self, method: &str, params: Value) -> Result<Value> {
        self.send(method, params, None).await
    }

    /// A call to the page proxy `page_proxy`.
    pub async fn call_proxy(&self, page_proxy: &str, method: &str, params: Value) -> Result<Value> {
        self.send(method, params, Some(page_proxy)).await
    }

    /// A call to the page target `target` of `page_proxy`, wrapped in
    /// `Target.sendMessageToTarget`; its answer comes back in `Target.dispatchMessageFromTarget`.
    pub async fn call_target(
        &self,
        page_proxy: &str,
        target: &str,
        method: &str,
        params: Value,
    ) -> Result<Value> {
        let (id, answer) = self.register()?;
        let message = json!({ "id": id, "method": method, "params": params }).to_string();
        let params = json!({ "targetId": target, "message": message });
        // A target that is gone fails the outer call, and the inner one never gets an answer.
        if let Err(error) = self.send("Target.sendMessageToTarget", params, Some(page_proxy)).await
        {
            self.forget(id);
            return Err(error.context(format!("sending {method} to {target}")));
        }
        self.answer(id, method, answer).await
    }

    /// The next event; an error once WebKit has exited and every event before it was taken.
    pub async fn event(&self) -> Result<Event> {
        let event = self.events.lock().await.recv().await;
        event.ok_or_else(|| self.exited())
    }

    /// Asks WebKit to quit, waits for it 5 seconds at most and then kills its process group, so
    /// that nothing it started stays behind.
    pub async fn close(mut self) {
        // Playwright does not wait for this answer either.
        let _ = self.write(&json!({ "id": -9999, "method": "Playwright.close", "params": {} }));
        let Some(child) = self.child.take() else { return };
        let deadline = Instant::now() + CLOSE;
        while !exited(&child) && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        end(child);
    }

    async fn send(&self, method: &str, params: Value, page_proxy: Option<&str>) -> Result<Value> {
        let (id, answer) = self.register()?;
        let mut message = json!({ "id": id, "method": method, "params": params });
        if let Some(page_proxy) = page_proxy {
            message["pageProxyId"] = page_proxy.into();
        }
        if let Err(error) = self.write(&message) {
            self.forget(id);
            return Err(error);
        }
        self.answer(id, method, answer).await
    }

    /// A new id with the receiver its answer arrives at.
    fn register(&self) -> Result<(i64, oneshot::Receiver<Reply>)> {
        let id = self.last.get() + 1;
        self.last.set(id);
        let (sender, receiver) = oneshot::channel();
        match lock(&self.pending).as_mut() {
            Some(calls) => calls.insert(id, sender),
            None => return Err(self.exited()),
        };
        Ok((id, receiver))
    }

    fn forget(&self, id: i64) {
        if let Some(calls) = lock(&self.pending).as_mut() {
            calls.remove(&id);
        }
    }

    /// Writes one message. The pipe holds 64 KB, which WebKit reads as they come, so a write
    /// blocks only briefly.
    fn write(&self, message: &Value) -> Result<()> {
        let mut bytes = serde_json::to_vec(message)?;
        bytes.push(0);
        (&self.writer).write_all(&bytes).map_err(|_| self.exited())
    }

    async fn answer(
        &self,
        id: i64,
        method: &str,
        answer: oneshot::Receiver<Reply>,
    ) -> Result<Value> {
        match tokio::time::timeout(self.timeout, answer).await {
            Err(_) => {
                self.forget(id);
                bail!("WebKit did not answer {method} in {} s", self.timeout.as_secs())
            }
            Ok(Ok(Ok(result))) => Ok(result),
            Ok(Ok(Err(Some(error)))) => bail!("WebKit: {method}: {error}"),
            Ok(Ok(Err(None)) | Err(_)) => Err(self.exited()),
        }
    }

    /// "WebKit exited" with the last lines it printed.
    fn exited(&self) -> anyhow::Error {
        let tail = lock(&self.tail);
        if tail.is_empty() {
            return anyhow!("WebKit exited");
        }
        let lines: Vec<&str> = tail.iter().map(String::as_str).collect();
        anyhow!("WebKit exited:\n{}", lines.join("\n"))
    }
}

impl Drop for Pipe {
    /// A pipe dropped without `close`, after an error, kills WebKit's group.
    fn drop(&mut self) {
        if let Some(child) = self.child.take() {
            end(child);
        }
    }
}

/// Kills the group `child` leads and reaps the leader. An unreaped leader keeps its pid, the
/// group's id, from being reused, so the kill reaches only WebKit's processes.
fn end(mut child: Child) {
    process::signal_group(child.id() as i32, libc::SIGKILL);
    let _ = child.wait();
}

/// Whether `child` has exited, leaving it unreaped.
fn exited(child: &Child) -> bool {
    // SAFETY: waitid writes only into `info`, which starts zeroed: without a state change
    // si_signo stays 0.
    unsafe {
        let mut info: libc::siginfo_t = std::mem::zeroed();
        let flags = libc::WEXITED | libc::WNOHANG | libc::WNOWAIT;
        libc::waitid(libc::P_PID, child.id(), &mut info, flags) == 0
            && info.si_signo == libc::SIGCHLD
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Reads NUL-ended messages until WebKit closes its end, then fails the calls still waiting.
fn read(reader: PipeReader, pending: &Pending, events: &mpsc::UnboundedSender<Event>) {
    let mut reader = BufReader::new(reader);
    let mut bytes = Vec::new();
    while matches!(reader.read_until(0, &mut bytes), Ok(read) if read > 0) {
        // A message cut off by the exit has no NUL.
        if bytes.pop() == Some(0)
            && let Ok(message) = serde_json::from_slice(&bytes)
        {
            deliver(message, None, None, pending, events);
        }
        bytes.clear();
    }
    // Dropping the senders fails the waiting calls; calls made later find None.
    lock(pending).take();
}

/// Hands an answer to its call and an event to the channel, unwrapping the messages of page
/// targets.
fn deliver(
    mut message: Value,
    target: Option<String>,
    page_proxy: Option<String>,
    pending: &Pending,
    events: &mpsc::UnboundedSender<Event>,
) {
    if !message.is_object() {
        return;
    }
    let page_proxy = page_proxy.or_else(|| message["pageProxyId"].as_str().map(str::to_owned));
    if message["method"] == "Target.dispatchMessageFromTarget" {
        let params = &message["params"];
        let inner = params["message"].as_str().and_then(|text| serde_json::from_str(text).ok());
        if let (Some(target), Some(inner)) = (params["targetId"].as_str(), inner) {
            deliver(inner, Some(target.to_owned()), page_proxy, pending, events);
        }
        return;
    }
    if let Some(id) = message["id"].as_i64() {
        let reply = match message.get("error") {
            Some(error) => Err(Some(
                error["message"].as_str().map_or_else(|| error.to_string(), str::to_owned),
            )),
            None => Ok(message["result"].take()),
        };
        if let Some(sender) = lock(pending).as_mut().and_then(|calls| calls.remove(&id)) {
            let _ = sender.send(reply);
        }
    } else if let Some(method) = message["method"].as_str().map(str::to_owned) {
        let params = message["params"].take();
        let _ = events.send(Event { method, params, page_proxy, target });
    }
}

/// Keeps the last lines of WebKit's output, without the two kinds every run prints: a line per
/// page about "is-controlled-by-automation" and libEGL's warnings about the GPU.
fn keep_tail(output: PipeReader, tail: &Mutex<VecDeque<String>>) {
    for line in BufReader::new(output).split(b'\n') {
        let Ok(line) = line else { break };
        let line = String::from_utf8_lossy(&line).trim_end().to_owned();
        if line.is_empty()
            || line.contains("is-controlled-by-automation")
            || line.starts_with("libEGL warning")
        {
            continue;
        }
        let mut tail = lock(tail);
        if tail.len() == TAIL {
            tail.pop_front();
        }
        tail.push_back(line);
    }
}
