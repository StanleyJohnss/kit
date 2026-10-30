//! A fixed clock and a time zone for the page: `--clock`, `--timezone` and `[page] clock` and
//! `timezone`. The clock is Playwright's injected one, so `Date` keeps the moment as
//! `clock.setFixedTime` keeps it, while timers and `performance.now()` run on.

use std::path::Path;

use serde::Deserialize;

use super::Engine;
use crate::sessions;

/// Playwright 1.63's injected clock source, unmodified.
const SOURCE: &str = include_str!("../../vendor/playwright-clock/clock.js");

/// A moment the page's clock stands at, as `new Date(…)` in the page reads it: a time without
/// an offset is local to the page's time zone.
#[derive(Clone, Debug)]
pub struct Clock(String);

/// The page's time zone and where it was set, for messages.
#[derive(Clone, Debug)]
pub struct Zone {
    pub name: String,
    pub from: &'static str,
}

/// A flag's value, or `false`, which turns kit.toml's key off.
#[derive(Clone, Debug)]
pub enum Flag<T> {
    Off,
    At(T),
}

// The page flags of the browser commands: the clock, the time zone and the locale.
#[derive(clap::Args, Default)]
pub struct Time {
    /// Fix the page's Date at a moment, such as 2026-09-14 or 2026-09-14T12:00Z, as Playwright's
    /// clock.setFixedTime does; timers run on. --clock=false turns off kit.toml's [page] clock.
    #[arg(long, value_name = "ISO", value_parser = clock_flag)]
    pub clock: Option<Flag<Clock>>,
    /// The page's time zone, such as Europe/Moscow [default: [page] timezone, else the
    /// machine's]. --timezone=false turns off kit.toml's [page] timezone.
    #[arg(long, value_name = "TZ", value_parser = zone_flag)]
    pub timezone: Option<Flag<String>>,
    /// The page's locale, such as de-DE, for navigator.language, Intl and Accept-Language
    /// [default: [page] locale, else the browser's]. --locale=false turns off kit.toml's
    /// [page] locale.
    #[arg(long, value_name = "TAG", value_parser = super::locale_flag)]
    pub locale: Option<Flag<String>>,
}

fn clock_flag(text: &str) -> Result<Flag<Clock>, String> {
    if text == "false" { Ok(Flag::Off) } else { parse(text).map(Flag::At) }
}

fn zone_flag(text: &str) -> Result<Flag<String>, String> {
    if text == "false" { Ok(Flag::Off) } else { zone(text).map(Flag::At) }
}

/// `YYYY-MM-DD[THH:MM[:SS[.sss]]][Z|±HH:MM]`, a real date from 1970-01-02 on, so the moment
/// is after the epoch at any offset. A date alone is midnight in the page's time zone, where
/// JavaScript would read it as UTC.
pub fn parse(text: &str) -> Result<Clock, String> {
    let wrong = || {
        format!(
            "{text}: expected a date such as 2026-09-14, or a time such as 2026-09-14T12:00, \
             2026-09-14T12:00:30.5+03:00 or 2026-09-14T09:00Z"
        )
    };
    let pair = |part: Option<&str>, most: u32| {
        part.is_some_and(|part| {
            part.len() == 2
                && part.bytes().all(|byte| byte.is_ascii_digit())
                && part.parse::<u32>().is_ok_and(|number| number <= most)
        })
    };
    let (date, time) = text.split_once('T').map_or((text, None), |(date, time)| (date, Some(time)));
    // Playwright's clock takes a time of 0 or less for "not set".
    if !sessions::date_like(date) {
        return Err(wrong());
    }
    if sessions::date(date).is_none_or(|day| day < 86_400) {
        return Err(format!("{text}: no such date, or one before 1970-01-02"));
    }
    let Some(time) = time else { return Ok(Clock(format!("{date}T00:00"))) };
    let (clock, zone) = match time.find(['Z', '+', '-']) {
        Some(at) => time.split_at(at),
        None => (time, ""),
    };
    let (clock, fraction) =
        clock.split_once('.').map_or((clock, None), |(clock, f)| (clock, Some(f)));
    let mut parts = clock.split(':');
    let minutes = pair(parts.next(), 23) && pair(parts.next(), 59);
    let seconds =
        parts.next().is_none_or(|second| pair(Some(second), 59)) && parts.next().is_none();
    let fraction = fraction.is_none_or(|f| {
        (1..=3).contains(&f.len())
            && f.bytes().all(|byte| byte.is_ascii_digit())
            && clock.len() == 8
    });
    let zone = match zone.split_at_checked(1) {
        None => true,
        Some(("Z", rest)) => rest.is_empty(),
        Some((_, offset)) => offset
            .split_once(':')
            .is_some_and(|(hours, minutes)| pair(Some(hours), 23) && pair(Some(minutes), 59)),
    };
    if minutes && seconds && fraction && zone { Ok(Clock(text.to_owned())) } else { Err(wrong()) }
}

/// A time zone name the machine's tz database has, such as Europe/Moscow or UTC. With no
/// database at all, Chromium's own check is the only one.
pub fn zone(name: &str) -> Result<String, String> {
    let dirs: &[&str] = if cfg!(target_os = "macos") {
        &["/usr/share/zoneinfo", "/var/db/timezone/zoneinfo"]
    } else {
        &["/usr/share/zoneinfo"]
    };
    let plain = !name.is_empty()
        && name.split('/').all(|part| !part.is_empty() && part != "." && part != "..");
    let present: Vec<&Path> = dirs.iter().map(Path::new).filter(|dir| dir.is_dir()).collect();
    if plain && (present.is_empty() || present.iter().any(|dir| dir.join(name).is_file())) {
        return Ok(name.to_owned());
    }
    Err(format!("{name}: not a time zone of the tz database, such as Europe/Moscow or UTC"))
}

/// `[page] clock`, checked as `--clock` is. `[page] timezone` is checked by the commands that
/// use it, since another machine's tz database may lack it.
pub fn config<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Clock>, D::Error> {
    let text = String::deserialize(deserializer)?;
    parse(&text).map(Some).map_err(|error| serde::de::Error::custom(format!("clock: {error}")))
}

/// The script that installs Playwright's clock once per document, before the page's own
/// scripts. With `clock` it fakes every global Playwright's clock does and fixes the page's Date
/// at the moment, read by the native Date in the page's time zone; the clock then fakes
/// `performance` too, whose entries are then empty, so the native one stays for kit's own
/// scripts under `Symbol.for('kit.performance')` (site.js reads the response status there).
/// Without `clock` (`--freeze-scripts` alone) it fakes only the timers and animation frames, and
/// `Date`, `performance` and `Event.timeStamp` stay the browser's. Timers run in real time
/// either way.
pub fn script(clock: Option<&Clock>, engine: Engine) -> String {
    let engine = serde_json::Value::from(engine.name());
    let (install, set) = match clock {
        Some(clock) => {
            let moment = serde_json::Value::from(clock.0.as_str());
            (
                format!("(module.exports.inject())(globalThis, {engine})"),
                format!(
                    "clock.controller.setFixedTime(new clock.builtins.Date({moment}).getTime());"
                ),
            )
        }
        None => (
            format!(
                "(() => {{\nconst builtins = {{ Date: globalThis.Date }};\n\
                 const {{ clock: controller }} = (module.exports.install())(globalThis, \
                 {{ browserName: {engine}, toFake: {TIMERS} }});\n\
                 controller.install(builtins.Date.now());\ncontroller.resume();\n\
                 return {{ controller, builtins }};\n}})()"
            ),
            String::new(),
        ),
    };
    format!(
        "(() => {{\nconst module = {{}};\n{SOURCE}\n\
         if (!globalThis.__pwClock) {{\n\
         Object.defineProperty(globalThis, Symbol.for('kit.performance'), {{ value: globalThis.performance }});\n\
         globalThis.__pwClock = {install};\n}}\n\
         const clock = globalThis.__pwClock;\n{set}\n}})();"
    )
}

/// The globals `--freeze-scripts` alone hands to the clock.
const TIMERS: &str = "['setTimeout', 'clearTimeout', 'setInterval', 'clearInterval', \
     'requestAnimationFrame', 'cancelAnimationFrame', 'requestIdleCallback', \
     'cancelIdleCallback']";

/// `--freeze-scripts`: the moment of the page's script time, the clock's own count of
/// milliseconds since the document started, at which kit stops its clock before a capture.
pub const FROZEN_AT: u32 = 10_000;

/// What `pause()` gives.
#[derive(Deserialize)]
pub struct Paused {
    /// Whether the document has a clock to stop.
    pub clock: bool,
    /// The documents already past `FROZEN_AT`, which stopped where they were: null for the page,
    /// a frame's URL.
    late: Vec<Option<String>>,
    /// The exceptions the timers that ran threw.
    pub errors: Vec<String>,
}

impl Paused {
    /// The warning about the documents already past `FROZEN_AT`.
    pub fn late(&self) -> Option<String> {
        if self.late.is_empty() {
            return None;
        }
        let names: Vec<String> = (self.late.iter())
            .map(|url| url.as_ref().map_or("the page".to_owned(), |url| format!("the frame {url}")))
            .collect();
        Some(format!(
            "--freeze-scripts: {} ran past {}s of script time, so {} scripts stopped where they \
             were and may differ between runs",
            names.join(" and "),
            FROZEN_AT / 1000,
            if names.len() == 1 { "its" } else { "their" }
        ))
    }
}

/// An expression that stops the clock of the current document and of each same-origin frame
/// inside it: kit pauses it, then moves it on to `FROZEN_AT` as Playwright's `clock.pauseAt`
/// does, which fires each timer and animation frame due by then once, at that moment. Timers,
/// intervals and animation frames then stand still, and the frames' timestamps read
/// `FROZEN_AT`, as `performance.now()` does with `--clock`. Gives a `Paused`.
pub fn pause() -> String {
    format!(
        "(async () => {{
  const late = [];
  const errors = [];
  const pause = async (view) => {{
    const clock = view.__pwClock;
    if (!clock) return false;
    const {{ controller }} = clock;
    const run = async (time) => {{
      try {{
        await controller.pauseAt(time);
      }} catch (error) {{
        errors.push(String(error));
      }}
    }};
    await run(controller.now());
    const left = {FROZEN_AT} - controller.performanceNow();
    if (left > 0) await run(controller.now() + left);
    if (left < 0) late.push(view === window ? null : view.location.href);
    return true;
  }};
  const inside = async (view) => {{
    for (let index = 0; index < view.frames.length; index++) {{
      const frame = view.frames[index];
      // A frame of another origin refuses kit's reads.
      try {{ await pause(frame); }} catch {{}}
      await inside(frame);
    }}
  }};
  await inside(window);
  const clock = await pause(window);
  return {{ clock, late, errors }};
}})()"
    )
}

/// An expression that runs `script` now in the current document, and in each same-origin frame
/// inside it through the frame's own `eval`, and gives true. A frame of another origin, or one
/// whose content security policy refuses `eval`, keeps its clock.
pub fn now(clock: &Clock, engine: Engine) -> String {
    let script = script(Some(clock), engine);
    let source = serde_json::Value::from(script.as_str());
    format!(
        "{script}\n(() => {{\n\
         const install = (view) => {{\n\
         for (let index = 0; index < view.frames.length; index++) {{\n\
         const frame = view.frames[index];\n\
         try {{ frame.eval({source}); }} catch {{}}\n\
         install(frame);\n}}\n}};\n\
         install(window);\nreturn true;\n}})()"
    )
}
