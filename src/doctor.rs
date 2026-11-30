//! `kit doctor`: the programs kit finds, the project and the directories it writes to.

use std::path::PathBuf;
use std::thread;

use anyhow::Result;
use serde::Serialize;

use crate::Ctx;
use crate::output::{missing, print_json, usage_project};
use crate::project::{out_base, state_dir};
use crate::tools;

#[derive(Serialize)]
struct Tool {
    name: &'static str,
    path: Option<PathBuf>,
    version: Option<String>,
    source: Option<String>,
    /// What to do when the program is missing.
    missing: Option<String>,
    /// A missing optional program does not make the command exit 3.
    optional: bool,
}

#[derive(Serialize)]
struct Report {
    kit: Build,
    tools: Vec<Tool>,
    project: Option<ProjectInfo>,
    machine: MachineInfo,
    out: PathBuf,
    out_reason: &'static str,
    state: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    state_error: Option<String>,
    proxy: Option<String>,
    proxy_from: Option<&'static str>,
    no_proxy: Option<String>,
}

/// The running kit: its version, the commit it was built from and its path.
#[derive(Serialize)]
struct Build {
    /// The version alone, as Cargo.toml has it; `commit` and `dirty` carry the rest.
    version: &'static str,
    /// The full SHA, or None for a build outside git.
    commit: Option<&'static str>,
    /// The sources differed from the commit.
    dirty: bool,
    path: Option<PathBuf>,
}

#[derive(Serialize)]
struct ProjectInfo {
    root: PathBuf,
    /// The git toplevel, when the project is a sub-project below it.
    #[serde(skip_serializing_if = "Option::is_none")]
    sub_project_of: Option<PathBuf>,
    name: String,
    slug: Option<String>,
    config: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    config_error: Option<String>,
}

/// The machine settings' file: where kit looks for it, whether it is there, and why it could not
/// be read.
#[derive(Serialize)]
struct MachineInfo {
    path: Option<PathBuf>,
    found: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

pub fn run(ctx: &Ctx) -> Result<()> {
    let chromium = tools::chromium().map(|found| (found.path, Some(found.source)));
    let webkit = tools::webkit().map(|found| (found.path, Some(found.source)));
    let probes = [
        ("chromium", chromium, Version::Arg("--version")),
        ("webkit", webkit, Version::WebkitBuild),
        ("ffmpeg", program("ffmpeg"), Version::Arg("-version")),
        ("ffprobe", program("ffprobe"), Version::Arg("-version")),
        ("tea", program("tea"), Version::Arg("--version")),
        ("git", program("git"), Version::Arg("--version")),
        ("psql", program("psql"), Version::Arg("--version")),
        ("docker", program("docker"), Version::Arg("--version")),
    ];
    // Each version probe may take up to its 5-second limit, so they run side by side.
    let tools = thread::scope(|scope| {
        let probes: Vec<_> = probes
            .into_iter()
            .map(|(name, found, arg)| scope.spawn(move || tool(name, found, arg)))
            .collect();
        probes.into_iter().map(|probe| probe.join().expect("a version probe panicked")).collect()
    });
    let (out, out_kind) = out_base(ctx.project.as_ref());
    let out_reason = out_kind.reason();
    let state = state_dir().map_err(|error| error.to_string());
    let proxy = tools::proxy();
    let machine = crate::machine::machine();
    let report = Report {
        kit: Build {
            version: env!("CARGO_PKG_VERSION"),
            commit: Some(crate::COMMIT).filter(|sha| !sha.is_empty()),
            dirty: crate::DIRTY,
            path: std::env::current_exe().ok(),
        },
        project: ctx.project.as_ref().map(|project| ProjectInfo {
            root: project.root.clone(),
            sub_project_of: project
                .worktree
                .clone()
                .filter(|_| !project.dir.as_os_str().is_empty()),
            name: project.name.clone(),
            slug: project.slug.clone(),
            config: project.config_path.clone(),
            config_error: project.config_error.clone(),
        }),
        machine: MachineInfo {
            path: machine.path.clone(),
            found: machine.found,
            error: machine.error.clone(),
        },
        out,
        out_reason,
        state_error: state.as_ref().err().cloned(),
        state: state.ok(),
        proxy_from: proxy.as_ref().map(|(_, name)| *name),
        proxy: proxy.map(|(url, _)| redact(&url)),
        no_proxy: tools::no_proxy(),
        tools,
    };
    if ctx.json {
        print_json(&report)?;
    } else {
        print_text(&report);
    }
    if let Some(error) = report.project.as_ref().and_then(|project| project.config_error.as_ref()) {
        return Err(usage_project(format!("kit.toml: {error}")));
    }
    if let Some(error) = &machine.error {
        return Err(usage_project(format!("{}: {error}", machine.shown())));
    }
    let absent: Vec<_> = report
        .tools
        .iter()
        .filter(|tool| tool.path.is_none() && !tool.optional)
        .map(|tool| tool.name)
        .collect();
    if absent.is_empty() { Ok(()) } else { Err(missing(format!("missing: {}", absent.join(", ")))) }
}

/// The proxy URL without the user name and password it may carry.
fn redact(url: &str) -> String {
    match tools::proxy_url(url) {
        Some(proxy) => {
            let login = if proxy.login { "***@" } else { "" };
            format!("{}://{login}{}", proxy.scheme, proxy.host)
        }
        None => "a URL kit cannot parse".to_owned(),
    }
}

fn program(name: &'static str) -> Result<(PathBuf, Option<String>), String> {
    tools::on_path(name).map(|path| (path, None)).ok_or_else(|| install_hint(name))
}

pub fn install_hint(name: &str) -> String {
    install_hint_for(name, tools::MAC)
}

fn install_hint_for(name: &str, mac: bool) -> String {
    match name {
        "ffmpeg" | "ffprobe" if mac => "brew install ffmpeg".into(),
        "ffmpeg" | "ffprobe" => "sudo apt install ffmpeg".into(),
        "tea" if mac => "brew install tea, then add a Gitea login (tea login add)".into(),
        "tea" => "install tea, then add a Gitea login (tea login add)".into(),
        "psql" if mac => "brew install libpq && brew link --force libpq".into(),
        "psql" => "sudo apt install postgresql-client".into(),
        _ => format!("install {name}"),
    }
}

/// Where a program's version comes from.
#[derive(Clone, Copy)]
enum Version {
    /// The first line the program prints for this argument.
    Arg(&'static str),
    /// The build number in WebKit's directory name: running `pw_run.sh` starts a browser.
    WebkitBuild,
}

fn tool(
    name: &'static str,
    found: Result<(PathBuf, Option<String>), String>,
    version: Version,
) -> Tool {
    // No command needs WebKit, psql or docker unless asked for it, so their absence is no
    // reason to exit 3; a KIT_WEBKIT that is set asks for WebKit.
    let optional = matches!(version, Version::WebkitBuild) && tools::webkit_asked().is_none()
        || matches!(name, "psql" | "docker");
    match found {
        Ok((path, source)) => Tool {
            name,
            version: match version {
                Version::Arg(arg) => tools::version(&path, arg),
                Version::WebkitBuild => tools::webkit_build(&path),
            },
            path: Some(path),
            source,
            missing: None,
            optional,
        },
        Err(hint) => {
            Tool { name, path: None, version: None, source: None, missing: Some(hint), optional }
        }
    }
}

fn format_tool_line(tool: &Tool) -> String {
    match (&tool.path, &tool.missing) {
        (Some(path), _) => {
            let version = tool.version.as_deref().unwrap_or("version unknown");
            let source =
                tool.source.as_ref().map(|source| format!(" ({source})")).unwrap_or_default();
            format!("{:<9} {version} {}{source}", tool.name, path.display())
        }
        (None, hint) => {
            let optional = if tool.optional { " (optional)" } else { "" };
            let hint = hint.as_deref().unwrap_or("");
            format!("{:<9} missing{optional}: {hint}", tool.name)
        }
    }
}

fn print_text(report: &Report) {
    let path = report.kit.path.as_ref().map(|path| format!(" {}", path.display()));
    println!("{:<9} {}{}", "kit", crate::VERSION, path.unwrap_or_default());
    for tool in &report.tools {
        println!("{}", format_tool_line(tool));
    }
    match &report.project {
        Some(project) => {
            let slug = project.slug.as_deref().unwrap_or("no origin");
            let config = match (&project.config, &project.config_error) {
                (Some(path), Some(error)) => format!("{} is broken: {error}", path.display()),
                (Some(path), None) => path.display().to_string(),
                (None, _) => "no kit.toml".into(),
            };
            let sub = match &project.sub_project_of {
                Some(top) => format!("sub-project of {}, ", top.display()),
                None => String::new(),
            };
            println!(
                "{:<9} {} {} ({sub}{slug}, {config})",
                "project",
                project.name,
                project.root.display()
            );
        }
        None => println!("{:<9} none: not in a git repository or under a kit.toml", "project"),
    }
    let machine = &report.machine;
    let shown = crate::machine::machine().shown();
    match (&machine.error, machine.found) {
        (Some(error), _) => println!("{:<9} {shown} is broken: {error}", "machine"),
        (None, true) => println!("{:<9} {shown}", "machine"),
        (None, false) => println!("{:<9} no {shown}: defaults", "machine"),
    }
    println!("{:<9} {} ({})", "out", report.out.display(), report.out_reason);
    match (&report.state, &report.state_error) {
        (Some(state), _) => println!("{:<9} {}", "state", state.display()),
        (None, error) => println!("{:<9} unknown: {}", "state", error.as_deref().unwrap_or("")),
    }
    match (&report.proxy, report.proxy_from) {
        (Some(url), Some(from)) => {
            let bypass = report.no_proxy.as_deref().unwrap_or("none");
            println!("{:<9} {url} ({from}), no_proxy: {bypass}", "proxy");
        }
        _ => println!("{:<9} none", "proxy"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linux_install_hints() {
        assert_eq!(install_hint_for("ffmpeg", false), "sudo apt install ffmpeg");
        assert_eq!(install_hint_for("ffprobe", false), "sudo apt install ffmpeg");
        assert_eq!(install_hint_for("psql", false), "sudo apt install postgresql-client");
        assert_eq!(
            install_hint_for("tea", false),
            "install tea, then add a Gitea login (tea login add)"
        );
        assert_eq!(install_hint_for("git", false), "install git");
        assert_eq!(install_hint_for("docker", false), "install docker");

        // Verify the rendered missing tool lines for Linux required and optional programs.
        let ffmpeg =
            tool("ffmpeg", Err(install_hint_for("ffmpeg", false)), Version::Arg("-version"));
        assert!(!ffmpeg.optional);
        assert_eq!(format_tool_line(&ffmpeg), "ffmpeg    missing: sudo apt install ffmpeg");

        let psql = tool("psql", Err(install_hint_for("psql", false)), Version::Arg("--version"));
        assert!(psql.optional);
        assert_eq!(
            format_tool_line(&psql),
            "psql      missing (optional): sudo apt install postgresql-client"
        );
    }

    #[test]
    fn macos_install_hints() {
        assert_eq!(install_hint_for("ffmpeg", true), "brew install ffmpeg");
        assert_eq!(install_hint_for("ffprobe", true), "brew install ffmpeg");
        assert_eq!(install_hint_for("psql", true), "brew install libpq && brew link --force libpq");
        assert_eq!(
            install_hint_for("tea", true),
            "brew install tea, then add a Gitea login (tea login add)"
        );
        assert_eq!(install_hint_for("git", true), "install git");
    }
}
