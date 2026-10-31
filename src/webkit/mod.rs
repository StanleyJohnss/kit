//! WebKit, a Playwright build driven over its inspector pipe. Unlike the shared Chromium, every
//! call starts a WebKit of its own and ends it before it returns: no keeper and no pidfile.

mod frame;
mod page;
pub mod pipe;
mod route;
mod target;

use std::process::Command;
use std::time::Duration;

use anyhow::Result;

use crate::browser::{self, Signals};
use crate::page::Engine;
use crate::process;
use crate::tools::{self, Found};

use self::pipe::Pipe;
pub use self::route::Answers;
pub use self::target::{Browser, Tab};

/// Starts the WebKit `found` names with the proxy from the environment, runs `work` with it and
/// closes it. Ctrl-C, SIGTERM and SIGHUP close it too, and kit then exits with 128 + the signal.
/// `browser::call_timeout(timeout)` bounds each call kit makes on its own, such as a page
/// target's setup, as for Chromium; `work` bounds its own waits.
pub fn run<T>(
    found: &Found,
    timeout: Duration,
    work: impl AsyncFnOnce(&Browser) -> T,
) -> Result<T> {
    let mut command = Command::new(&found.path);
    command.args(["--inspector-pipe", "--headless", "--no-startup-window"]).args(proxy_flags()?);
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    runtime.block_on(async {
        let mut signals = Signals::catch();
        // A signal `process::catch_signals` caught before this point never reaches `signals`.
        if process::interrupted() != 0 {
            browser::interrupted(128 + process::interrupted());
        }
        let browser = Browser::launch(Pipe::spawn(command)?, browser::call_timeout(timeout));
        let work = async {
            browser.enable().await?;
            anyhow::Ok(work(&browser).await)
        };
        let outcome = signals.race(work).await;
        browser.close().await;
        outcome.unwrap_or_else(|code| browser::interrupted(code))
    })
}

/// The proxy from the environment as WebKit's flags. GIO on Linux, unlike Chromium, does not
/// skip loopback by itself, so localhost, 127.0.0.1 and ::1 always bypass the proxy.
fn proxy_flags() -> Result<Vec<String>> {
    let Some((value, variable)) = tools::proxy() else { return Ok(Vec::new()) };
    let proxy = format!("--proxy={}", browser::proxy_server(&value, variable, Engine::Webkit)?);
    let no_proxy = tools::no_proxy().unwrap_or_default();
    let mut hosts: Vec<&str> =
        no_proxy.split(',').map(str::trim).filter(|host| !host.is_empty()).collect();
    for loopback in ["localhost", "127.0.0.1", "::1"] {
        if !hosts.contains(&loopback) {
            hosts.push(loopback);
        }
    }
    if tools::MAC {
        return Ok(vec![proxy, format!("--proxy-bypass-list={}", hosts.join(","))]);
    }
    let ignore = hosts.into_iter().map(|host| format!("--ignore-host={host}"));
    Ok([proxy].into_iter().chain(ignore).collect())
}
