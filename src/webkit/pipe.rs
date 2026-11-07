//! WebKit's inspector pipe: JSON messages, each ended by a NUL byte, that kit writes to the
//! browser's fd 3 and reads from its fd 4.

use std::collections::{HashMap, VecDeque};
use std::io::{self, BufRead, BufReader, PipeReader, PipeWriter, Read, Write};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, mpsc as std_mpsc};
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
/// How long the end of the pipe waits for WebKit's last output lines.
const LAST_LINES: Duration = Duration::from_millis(500);

/// An event from the browser, a page proxy or a page target.
#[derive(Clone)]
pub struct Event {
    pub method: String,
    pub params: Value,
    /// The page proxy the message names, if it names one.
    pub page_proxy: Option<String>,
    /// The page target that sent it, for an event that came in `Target.dispatchMessageFromTarget`.
    pub target: Option<String>,
}

/// WebKit's answer to a call: the result, or the error it gave.
type Reply = Result<Value, String>;
/// The calls that wait for an answer, by id; None once WebKit's end of the pipe has closed.
/// Dropping a call's sender tells it that WebKit exited.
type Pending = Arc<Mutex<Option<HashMap<i64, oneshot::Sender<Reply>>>>>;

/// A running WebKit and the pipe to it, shared by the tasks that drive its pages.
pub struct Pipe {
    child: Mutex<Option<Child>>,
    /// Messages for the writer thread, which a WebKit that stopped reading blocks instead of
    /// kit's runtime; None once `close` ended the pipe.
    writer: Mutex<Option<std_mpsc::Sender<Vec<u8>>>>,
    /// The last id used, shared by the calls to the browser, page proxies and page targets.
    last: AtomicI64,
    pending: Pending,
    events: tokio::sync::Mutex<mpsc::UnboundedReceiver<Event>>,
    /// The last lines of WebKit's stdout and stderr, for error messages.
    tail: Arc<Mutex<VecDeque<String>>>,
}

impl Pipe {
    /// Starts `command` in a process group of its own, with the pipe on its fds 3 and 4.
    pub fn spawn(mut command: Command) -> Result<Pipe> {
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
        let output = Arc::new(Output {
            pipe: output,
            reading: AtomicBool::new(false),
            ended: AtomicBool::new(false),
        });
        let pid = child.id() as libc::pid_t;
        thread::spawn({
            let (output, tail) = (Arc::clone(&output), Arc::clone(&tail));
            move || keep_tail(&output, &tail)
        });
        thread::spawn({
            let (pending, output) = (pending.clone(), Arc::clone(&output));
            move || {
                read(reader, &pending, &events);
                fail_waiting(&pending, &output, pid);
                drop(events);
            }
        });
        let (messages, queue) = std_mpsc::channel();
        thread::spawn({
            let pending = pending.clone();
            move || {
                if !write(writer, &queue) {
                    fail_waiting(&pending, &output, pid);
                }
            }
        });
        Ok(Pipe {
            child: Mutex::new(Some(child)),
            writer: Mutex::new(Some(messages)),
            last: AtomicI64::new(0),
            pending,
            events: tokio::sync::Mutex::new(receiver),
            tail,
        })
    }

    /// A call to the browser, answered by `deadline`.
    pub async fn call(&self, method: &str, params: Value, deadline: Instant) -> Result<Value> {
        self.send(method, params, None, deadline).await
    }

    /// A call to the page proxy `page_proxy`, answered by `deadline`.
    pub async fn call_proxy(
        &self,
        page_proxy: &str,
        method: &str,
        params: Value,
        deadline: Instant,
    ) -> Result<Value> {
        self.send(method, params, Some(page_proxy), deadline).await
    }

    /// A call to the page target `target` of `page_proxy`, wrapped in
    /// `Target.sendMessageToTarget` and answered by `deadline`; its answer comes back in
    /// `Target.dispatchMessageFromTarget`.
    pub async fn call_target(
        &self,
        page_proxy: &str,
        target: &str,
        method: &str,
        params: Value,
        deadline: Instant,
    ) -> Result<Value> {
        let started = Instant::now();
        let (id, answer) = self.register()?;
        let _waiting = Waiting(self, id);
        let message = json!({ "id": id, "method": method, "params": params }).to_string();
        let params = json!({ "targetId": target, "message": message });
        // A target that is gone fails the outer call, and the inner one never gets an answer.
        let outer = "Target.sendMessageToTarget";
        if let Err(error) = self.send(outer, params, Some(page_proxy), deadline).await {
            return Err(error.context(format!("sending {method} to {target}")));
        }
        self.answer(method, answer, started, deadline).await
    }

    /// A call to the page target `target` of `page_proxy` whose answer kit does not wait for.
    pub fn notify_target(&self, page_proxy: &str, target: &str, method: &str, params: Value) {
        let next = || self.last.fetch_add(1, Ordering::Relaxed) + 1;
        let message = json!({ "id": next(), "method": method, "params": params }).to_string();
        let params = json!({ "targetId": target, "message": message });
        let outer = json!({ "id": next(), "method": "Target.sendMessageToTarget", "params": params, "pageProxyId": page_proxy });
        // The answers find no waiting call and are dropped.
        let _ = self.write(&outer);
    }

    /// The next event; an error once WebKit has exited and every event before it was taken.
    pub async fn event(&self) -> Result<Event> {
        let event = self.events.lock().await.recv().await;
        event.ok_or_else(|| self.exited())
    }

    /// Asks WebKit to quit, waits for it 5 seconds at most and then kills its process group, so
    /// that nothing it started stays behind.
    pub async fn close(&self) {
        // Playwright does not wait for this answer either.
        let _ = self.write(&json!({ "id": -9999, "method": "Playwright.close", "params": {} }));
        // The writer thread then closes kit's end of fd 3, which WebKit also takes as the end.
        lock(&self.writer).take();
        let Some(child) = lock(&self.child).take() else { return };
        let deadline = Instant::now() + CLOSE;
        let pid = child.id() as libc::pid_t;
        while !process::exited(pid).unwrap_or(true) && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        end(child);
    }

    async fn send(
        &self,
        method: &str,
        params: Value,
        page_proxy: Option<&str>,
        deadline: Instant,
    ) -> Result<Value> {
        let started = Instant::now();
        let (id, answer) = self.register()?;
        let _waiting = Waiting(self, id);
        let mut message = json!({ "id": id, "method": method, "params": params });
        if let Some(page_proxy) = page_proxy {
            message["pageProxyId"] = page_proxy.into();
        }
        self.write(&message)?;
        self.answer(method, answer, started, deadline).await
    }

    /// A new id with the receiver its answer arrives at.
    fn register(&self) -> Result<(i64, oneshot::Receiver<Reply>)> {
        let id = self.last.fetch_add(1, Ordering::Relaxed) + 1;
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

    /// Queues one message for the writer thread.
    fn write(&self, message: &Value) -> Result<()> {
        let mut bytes = serde_json::to_vec(message)?;
        bytes.push(0);
        let sent = lock(&self.writer).as_ref().map(|writer| writer.send(bytes).is_ok());
        if sent != Some(true) {
            return Err(self.exited());
        }
        Ok(())
    }

    async fn answer(
        &self,
        method: &str,
        answer: oneshot::Receiver<Reply>,
        started: Instant,
        deadline: Instant,
    ) -> Result<Value> {
        match tokio::time::timeout_at(deadline.into(), answer).await {
            Err(_) => bail!("WebKit did not answer {method} in {}", seconds(started, deadline)),
            Ok(Ok(Ok(result))) => Ok(result),
            Ok(Ok(Err(error))) => Err(Refused(format!("WebKit: {method}: {error}")).into()),
            Ok(Err(_)) => Err(self.exited()),
        }
    }

    /// "WebKit exited" with the last lines it printed.
    pub(super) fn exited(&self) -> anyhow::Error {
        let tail = lock(&self.tail);
        if tail.is_empty() {
            return anyhow!("WebKit exited");
        }
        let lines: Vec<&str> = tail.iter().map(String::as_str).collect();
        anyhow!("WebKit exited:\n{}", lines.join("\n"))
    }
}

/// A call's place among the pending ones, given up however the call ends: answered, out of
/// time, unsent, or dropped by a caller that stopped waiting.
struct Waiting<'a>(&'a Pipe, i64);

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.0.forget(self.1);
    }
}

impl Drop for Pipe {
    /// A pipe dropped without `close`, after an error, kills WebKit's group.
    fn drop(&mut self) {
        if let Some(child) = lock(&self.child).take() {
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

/// The time from `started` to `deadline`, such as "4.0 s", for a step that ran out of it.
pub fn seconds(started: Instant, deadline: Instant) -> String {
    format!("{:.1} s", deadline.saturating_duration_since(started).as_secs_f64())
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Writes the queued messages to fd 3 until the queue ends or WebKit's end closes.
/// Gives false when a write failed, as WebKit's end closed.
fn write(mut writer: PipeWriter, queue: &std_mpsc::Receiver<Vec<u8>>) -> bool {
    while let Ok(bytes) = queue.recv() {
        if writer.write_all(&bytes).is_err() {
            return false;
        }
    }
    true
}

/// Fails the waiting calls, and any made later, once the tail holds the lines WebKit printed
/// as it exited, so the "WebKit exited" error they build quotes them.
fn fail_waiting(pending: &Pending, output: &Output, pid: libc::pid_t) {
    output.settle(pid);
    // Dropping the senders fails the waiting calls; calls made later find None.
    lock(pending).take();
}

/// WebKit's stdout and stderr, read by the thread that keeps their tail.
struct Output {
    pipe: PipeReader,
    /// Whether the tail thread waits in `read`, so every line before it is kept.
    reading: AtomicBool,
    /// Whether the output has ended.
    ended: AtomicBool,
}

impl Read for &Output {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.reading.store(true, Ordering::SeqCst);
        let read = (&self.pipe).read(buf);
        self.reading.store(false, Ordering::SeqCst);
        read
    }
}

impl Output {
    /// Waits, 500 ms at most, until the output has ended, or until WebKit's leader `pid` has
    /// exited and the tail thread waits with nothing left to read: the children WebKit started
    /// may hold the output open after it exits.
    fn settle(&self, pid: libc::pid_t) {
        let give_up = Instant::now() + LAST_LINES;
        while !self.ended.load(Ordering::SeqCst) && Instant::now() < give_up {
            if process::exited(pid).unwrap_or(true) && self.drained() {
                return;
            }
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn drained(&self) -> bool {
        let mut poll = libc::pollfd { fd: self.pipe.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: poll reads and writes only `poll`, and returns at once with a zero timeout.
        self.reading.load(Ordering::SeqCst) && unsafe { libc::poll(&mut poll, 1, 0) } == 0
    }
}

/// Reads NUL-ended messages until WebKit closes its end.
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
            Some(error) => {
                Err(error["message"].as_str().map_or_else(|| error.to_string(), str::to_owned))
            }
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
fn keep_tail(output: &Output, tail: &Mutex<VecDeque<String>>) {
    keep_lines(output, tail);
    output.ended.store(true, Ordering::SeqCst);
}

fn keep_lines(output: &Output, tail: &Mutex<VecDeque<String>>) {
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

/// A call WebKit answered with an error, as the protocol refuses one: its text may quote the
/// call's parameters.
#[derive(Debug)]
pub(crate) struct Refused(String);

impl std::fmt::Display for Refused {
    fn fmt(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for Refused {}
