//! The machine's settings, for what differs per machine rather than per project:
//! `$XDG_CONFIG_HOME/kit/config.toml`, else `~/.config/kit/config.toml`. The file is optional
//! and read once, on first use, so a broken one stops only the commands that need it.

use std::env;
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Once, OnceLock};

use anyhow::Result;
use serde::Deserialize;

use crate::output::usage_project;
use crate::project::home;

/// The file's tables; every key is optional, and a misspelled one is an error.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    #[serde(default)]
    pub gitea: Gitea,
    #[serde(default)]
    pub reports: Reports,
    #[serde(default)]
    pub init: Init,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Gitea {
    /// The tea login every `tea` call names with `--login`; unset, tea uses its default login.
    pub login: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reports {
    /// The Gitea repository, `OWNER/REPO`, where kit's own bugs are filed; unset, kit names no
    /// tracker for them.
    pub repo: Option<String>,
}

/// The optional steps of `kit init` after its push; each runs only when its key is set.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Init {
    /// A file of project names, one per line, such as a launcher's list, that gets NAME;
    /// absolute or starting with `~/`, and not ending with `/`.
    pub launchers: Option<String>,
    /// The ssh alias of a dev server that gets a clone of the project in its `~/dev/NAME`.
    pub remote: Option<String>,
    /// A shell command that makes Claude Code trust the new folder, run by `sh -c` on `remote`
    /// when it is set, else here, with the project in its environment: `KIT_INIT_NAME`, its
    /// name, and `KIT_INIT_DIR`, its folder on the machine the command runs on. It prints a
    /// line for each change and exits non-zero on a problem.
    pub trust: Option<String>,
}

/// The file as kit found it.
pub struct Machine {
    /// Where the file is looked for; None when neither XDG_CONFIG_HOME nor HOME is set.
    pub path: Option<PathBuf>,
    pub found: bool,
    /// The settings, the defaults when the file is missing or broken.
    pub settings: Settings,
    /// Why the file could not be used: `kit doctor` reports it, the commands that need the
    /// settings stop on it, and the others warn.
    pub error: Option<String>,
}

/// The machine's settings, read on first use.
pub fn machine() -> &'static Machine {
    static MACHINE: OnceLock<Machine> = OnceLock::new();
    MACHINE.get_or_init(read)
}

/// The path of the file: the XDG spec says to ignore a relative XDG_CONFIG_HOME.
fn path() -> Option<PathBuf> {
    match env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).filter(|dir| dir.is_absolute()) {
        Some(dir) => Some(dir.join("kit/config.toml")),
        None => home().ok().map(|home| home.join(".config/kit/config.toml")),
    }
}

fn read() -> Machine {
    let path = path();
    let mut machine = Machine { path, found: false, settings: Settings::default(), error: None };
    let Some(path) = &machine.path else { return machine };
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return machine,
        Err(error) => {
            machine.found = path.exists();
            machine.error = Some(error.to_string());
            return machine;
        }
    };
    machine.found = true;
    match parse(&text) {
        Ok(settings) => machine.settings = settings,
        Err(error) => machine.error = Some(error),
    }
    machine
}

/// The file's text parsed and checked, or a one-line reason.
fn parse(text: &str) -> Result<Settings, String> {
    let settings: Settings = crate::project::parse_toml(text)?;
    if settings.gitea.login.as_deref().is_some_and(|login| login.trim().is_empty()) {
        return Err("[gitea] login: empty".into());
    }
    if let Some(repo) = &settings.reports.repo
        && crate::gitea::slug(repo, None).is_err()
    {
        return Err(format!("[reports] repo {repo:?}: expected OWNER/REPO"));
    }
    let init = &settings.init;
    if let Some(list) = &init.launchers
        && (!(list.starts_with('/') || list.starts_with("~/")) || list.ends_with('/'))
    {
        return Err(format!("[init] launchers {list:?}: expected a file, /PATH or ~/PATH"));
    }
    if let Some(remote) = &init.remote
        && !crate::ssh::host_name(remote)
    {
        return Err(format!("[init] remote {remote:?}: expected an ssh alias"));
    }
    if init.trust.as_deref().is_some_and(|trust| trust.trim().is_empty()) {
        return Err("[init] trust: empty".into());
    }
    Ok(settings)
}

impl Machine {
    /// The path as messages show it.
    pub fn shown(&self) -> String {
        match &self.path {
            Some(path) => path.display().to_string(),
            None => "kit/config.toml (neither XDG_CONFIG_HOME nor HOME is set)".into(),
        }
    }
}

/// The settings, for a command that needs them: exits 2 naming the file when it is broken.
pub fn settings() -> Result<&'static Settings> {
    let machine = machine();
    match &machine.error {
        Some(error) => Err(usage_project(format!("{}: {error}", machine.shown()))),
        None => Ok(&machine.settings),
    }
}

/// The tea login of `[gitea] login`, or None for tea's default; exits 2 on a broken file.
pub fn login() -> Result<Option<&'static str>> {
    Ok(settings()?.gitea.login.as_deref())
}

/// The repository of `[reports] repo`, or None: unset, or the file is broken, which warns once.
/// The warning goes straight to stderr, so the journal of a failed call does not keep it.
pub fn reports_repo() -> Option<&'static str> {
    let machine = machine();
    if let Some(error) = &machine.error {
        static WARNED: Once = Once::new();
        WARNED.call_once(|| {
            let shown = machine.shown();
            let _ = writeln!(std::io::stderr(), "kit: warning: {shown}: {error}; not read here");
        });
    }
    machine.settings.reports.repo.as_deref()
}
