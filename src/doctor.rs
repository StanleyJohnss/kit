//! `kit doctor`: the programs kit finds, the project and the directories it writes to.

use std::path::PathBuf;
use std::thread;

use anyhow::Result;
use serde::Serialize;

use crate::Ctx;
use crate::output::{missing, print_json, usage};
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
}

#[derive(Serialize)]
struct Report {
    tools: Vec<Tool>,
    project: Option<ProjectInfo>,
    out: PathBuf,
    out_reason: &'static str,
    state: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    state_error: Option<String>,
    proxy: Option<String>,
    proxy_from: Option<&'static str>,
    no_proxy: Option<String>,
}

#[derive(Serialize)]
struct ProjectInfo {
    root: PathBuf,
    name: String,
    slug: Option<String>,
    config: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    config_error: Option<String>,
}

pub fn run(ctx: &Ctx) -> Result<()> {
    let chromium = tools::chromium().map(|found| (found.path, Some(found.source)));
    let webkit = tools::webkit().map(|found| (found.path, Some(found.source)));
    // WebKit's version comes from its build directory's name (None): running it starts a browser.
    let probes = [
        ("chromium", chromium, Some("--version")),
        ("webkit", webkit, None),
        ("ffmpeg", program("ffmpeg"), Some("-version")),
        ("ffprobe", program("ffprobe"), Some("-version")),
        ("tea", program("tea"), Some("--version")),
        ("git", program("git"), Some("--version")),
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
    let report = Report {
        project: ctx.project.as_ref().map(|project| ProjectInfo {
            root: project.root.clone(),
            name: project.name.clone(),
            slug: project.slug.clone(),
            config: project.config_path.clone(),
            config_error: project.config_error.clone(),
        }),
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
        return Err(usage(format!("kit.toml: {error}")));
    }
    let absent: Vec<_> =
        report.tools.iter().filter(|tool| tool.path.is_none()).map(|tool| tool.name).collect();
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
    match name {
        "ffmpeg" | "ffprobe" if tools::MAC => "brew install ffmpeg".into(),
        "ffmpeg" | "ffprobe" => "sudo box-admin apt-install ffmpeg".into(),
        "tea" if tools::MAC => {
            "brew install tea, then set up the selfhost login (~/.codex/docs/gitea.md)".into()
        }
        _ => format!("install {name}"),
    }
}

fn tool(
    name: &'static str,
    found: Result<(PathBuf, Option<String>), String>,
    version_arg: Option<&str>,
) -> Tool {
    match found {
        Ok((path, source)) => Tool {
            name,
            version: match version_arg {
                Some(arg) => tools::version(&path, arg),
                None => tools::webkit_build(&path),
            },
            path: Some(path),
            source,
            missing: None,
        },
        Err(hint) => Tool { name, path: None, version: None, source: None, missing: Some(hint) },
    }
}

fn print_text(report: &Report) {
    for tool in &report.tools {
        match (&tool.path, &tool.missing) {
            (Some(path), _) => {
                let version = tool.version.as_deref().unwrap_or("version unknown");
                let source =
                    tool.source.as_ref().map(|source| format!(" ({source})")).unwrap_or_default();
                println!("{:<9} {version} {}{source}", tool.name, path.display());
            }
            (None, hint) => println!("{:<9} missing: {}", tool.name, hint.as_deref().unwrap_or("")),
        }
    }
    match &report.project {
        Some(project) => {
            let slug = project.slug.as_deref().unwrap_or("no origin");
            let config = match (&project.config, &project.config_error) {
                (Some(path), Some(error)) => format!("{} is broken: {error}", path.display()),
                (Some(path), None) => path.display().to_string(),
                (None, _) => "no kit.toml".into(),
            };
            println!(
                "{:<9} {} {} ({slug}, {config})",
                "project",
                project.name,
                project.root.display()
            );
        }
        None => println!("{:<9} none: not in a git repository or under a kit.toml", "project"),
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
