//! The soundtrack of `kit film`, as Sundial's and polyshop's soundtrack.mjs build it: the music
//! cut so that its drop lands on the film's drop, the scene's sound effects (`window.CUES`, named
//! in `sfx.json`), mixed, brought to -14 LUFS and limited for the social platforms. The fetches
//! and the mix run inside the browser's run, so Ctrl-C, SIGTERM and SIGHUP stop them.

use std::collections::HashMap;
use std::ffi::OsString;
use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command as Process, Output, Stdio};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::img;
use crate::output::usage;
use crate::project::{Project, cache_dir, words};
use crate::tools::ffmpeg_url;

#[derive(clap::Args)]
pub struct MusicArgs {
    /// Another audio file for film.json's music cut.
    #[arg(long, conflicts_with = "no_music")]
    music: Option<PathBuf>,
    /// Leave the music out: the sound effects only.
    #[arg(long)]
    no_music: bool,
}

/// film.json's `music`: where the drop is in the audio file (`trackDrop`) and in the film
/// (`drop`), and how the mix is finished.
#[derive(Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Cut {
    file: Option<PathBuf>,
    #[serde(default)]
    track_drop: f64,
    #[serde(default)]
    drop: f64,
    fade_out: Option<f64>,
    gain: Option<f64>,
    /// "linear": one gain for the whole film, measured first, keeps a quiet build quiet; else
    /// loudnorm rides the level in one pass.
    loudness: Option<Loudness>,
    /// The limiter's ceiling as a linear sample peak.
    limit: Option<f64>,
    /// Hz: the music is low-passed there until the film's drop.
    lead_lowpass: Option<f64>,
}

#[derive(Clone, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Loudness {
    Linear,
    Dynamic,
}

/// A sound effect of the scene: the one `sfx.json` names `sfx` peaks at film time `t`.
#[derive(Deserialize)]
struct Cue {
    sfx: String,
    t: f64,
    gain: Option<f64>,
}

/// An entry of `sfx.json`: a URL fetched once into kit's cache or a file next to sfx.json, and
/// the second of its peak.
#[derive(Deserialize)]
struct Sfx {
    url: Option<String>,
    file: Option<PathBuf>,
    #[serde(default)]
    peak: f64,
}

/// What goes into the mix.
#[derive(Clone)]
pub struct Mix {
    duration: f64,
    cut: Cut,
    music: Option<PathBuf>,
    /// The file, the second it starts at and its gain.
    effects: Vec<(PathBuf, f64, f64)>,
    dir: PathBuf,
    pub warnings: Vec<String>,
}

/// The integrated loudness, true peak and loudness range of a file, as loudnorm measures them.
#[derive(Serialize)]
pub struct Measured {
    pub lufs: f64,
    pub true_peak: f64,
    pub range: f64,
}

impl Mix {
    /// Reads film.json's music before the browser starts, so a bad cut fails at once. A music
    /// file film.json names but nobody has fetched leaves the effects alone, with a warning.
    pub fn new(
        film: &Map<String, Value>,
        dir: &Path,
        args: &MusicArgs,
        duration: f64,
    ) -> Result<Mix> {
        let cut: Cut = match film.get("music") {
            None | Some(Value::Null) => Cut::default(),
            Some(music) => serde_json::from_value(music.clone())
                .map_err(|error| usage(format!("film.json music: {error}")))?,
        };
        // The limiter finishes the effects too.
        if cut.limit.is_some_and(|limit| !(0.0625..=1.0).contains(&limit)) {
            return Err(usage("film.json music: limit must be 0.0625 to 1"));
        }
        let mut warnings = Vec::new();
        let music = match (&args.music, &cut.file) {
            _ if args.no_music => None,
            (Some(file), _) if file.is_file() => Some(file.clone()),
            (Some(file), _) => {
                return Err(usage(format!("--music {}: no such file", file.display())));
            }
            (None, None) => None,
            // Relative to the film, else to its project (the nearest kit.toml up to the git
            // root, as landings/sundial in acme-dashboard), else to its repository: the
            // renderers ran from one of them.
            (None, Some(file)) => {
                let found = Some(dir.join(file)).filter(|path| path.is_file()).or_else(|| {
                    let project = Project::find(dir).filter(|project| project.git)?;
                    [project.root.as_path(), project.repo_root()]
                        .map(|base| base.join(file))
                        .into_iter()
                        .find(|path| path.is_file())
                });
                if found.is_none() {
                    warnings.push(format!("music {} not found: effects only", file.display()));
                }
                found
            }
        };
        // The cut's values matter only when music plays.
        if music.is_some() {
            if cut.fade_out.is_some_and(|s| s < 0.0) || cut.gain.is_some_and(|g| g < 0.0) {
                return Err(usage("film.json music: fadeOut and gain cannot be negative"));
            }
            if cut.lead_lowpass.is_some_and(|hz| hz <= 0.0) {
                return Err(usage("film.json music: leadLowpass must be over 0 Hz"));
            }
            if cut.drop - cut.track_drop >= duration {
                return Err(usage("film.json music: the track would start after the film's end"));
            }
        }
        let dir = dir.to_path_buf();
        Ok(Mix { duration, cut, music, effects: Vec::new(), dir, warnings })
    }

    /// Adds the scene's `window.CUES`, fetching the effects sfx.json names into kit's cache.
    pub async fn add_cues(&mut self, ffmpeg: &Path, cues: Value) -> Result<()> {
        let cues: Vec<Cue> = match cues {
            Value::Null => Vec::new(),
            cues => serde_json::from_value(cues)
                .map_err(|error| usage(format!("window.CUES: {error}")))?,
        };
        if cues.is_empty() {
            return Ok(());
        }
        if cues.iter().any(|cue| cue.t < 0.0 || cue.gain.is_some_and(|gain| gain < 0.0)) {
            return Err(usage("window.CUES: t and gain cannot be negative"));
        }
        // Next to the film or above it, up to its repository: the projects keep one for all films.
        let top = root(&self.dir).or(self.dir.parent()).unwrap_or(&self.dir);
        let json = self
            .dir
            .ancestors()
            .take_while(|dir| dir.starts_with(top))
            .map(|dir| dir.join("sfx.json"));
        let Some(json) = json.into_iter().find(|path| path.is_file()) else {
            let message = format!(
                "window.CUES names effects, but there is no sfx.json from {} up",
                self.dir.display()
            );
            return Err(usage(message));
        };
        let text =
            fs::read_to_string(&json).with_context(|| format!("reading {}", json.display()))?;
        let library: HashMap<String, Sfx> = serde_json::from_str(&text)
            .map_err(|error| usage(format!("{}: {error}", json.display())))?;
        let base = json.parent().unwrap_or(Path::new("."));
        let mut files: HashMap<&str, PathBuf> = HashMap::new();
        let mut client = None;
        for cue in &cues {
            let Some(sfx) = library.get(&cue.sfx) else {
                return Err(usage(format!("window.CUES: {} has no {}", json.display(), cue.sfx)));
            };
            let file = match files.get(cue.sfx.as_str()) {
                Some(file) => file.clone(),
                None => fetch(ffmpeg, &cue.sfx, sfx, base, &mut client).await?,
            };
            files.insert(&cue.sfx, file.clone());
            self.effects.push((file, (cue.t - sfx.peak).max(0.0), cue.gain.unwrap_or(0.5)));
        }
        Ok(())
    }

    pub fn is_empty(&self) -> bool {
        self.music.is_none() && self.effects.is_empty()
    }

    /// Mixes the soundtrack into `out` as an M4A, AAC 192k at 48 kHz.
    pub async fn write(&self, ffmpeg: &Path, out: &Path) -> Result<()> {
        const MIX: &str = "to mix the soundtrack";
        let limit = self.cut.limit.unwrap_or(0.84);
        let finish = if self.cut.loudness == Some(Loudness::Linear) {
            // One gain moves the whole mix to -14 LUFS.
            let mut args = self.inputs();
            let graph = self.graph("loudnorm=I=-14:TP=-1.5:LRA=11:print_format=json");
            args.extend(["-filter_complex".into(), graph.into(), "-map".into(), "[a]".into()]);
            args.extend(["-f", "null", "-"].map(OsString::from));
            let gain = -14.0 - loudnorm(&run(ffmpeg, "info", args, MIX).await?)?.lufs;
            if !gain.is_finite() {
                bail!("the mix is silent: nothing to bring to -14 LUFS");
            }
            format!("volume={gain:.2}dB")
        } else {
            "loudnorm=I=-14:TP=-1.5:LRA=11,aresample=48000".into()
        };
        let tail = format!("{finish},alimiter=limit={limit}:level=false,atrim=0:{}", self.duration);
        let mut args = self.inputs();
        args.extend(["-filter_complex".into(), self.graph(&tail).into()]);
        args.extend(["-map", "[a]"].map(OsString::from));
        args.extend(
            ["-ar", "48000", "-c:a", "aac", "-b:a", "192k", "-f", "mp4"].map(OsString::from),
        );
        args.push(ffmpeg_url(out));
        run(ffmpeg, "error", args, MIX).await?;
        Ok(())
    }

    /// The inputs: silence of the film's length first, so the mix lasts as long as the film,
    /// then the music cut and the effects.
    fn inputs(&self) -> Vec<OsString> {
        let duration = self.duration.to_string();
        let mut args: Vec<OsString> =
            ["-f", "lavfi", "-t", &duration, "-i", "anullsrc=r=48000:cl=stereo"]
                .map(OsString::from)
                .into();
        if let Some(music) = &self.music {
            let (start, lead) = self.start();
            let length = (self.duration - lead).to_string();
            args.extend(
                ["-ss", &start.max(0.0).to_string(), "-t", &length, "-i"].map(OsString::from),
            );
            args.push(ffmpeg_url(music));
        }
        for (file, ..) in &self.effects {
            args.extend(["-i".into(), ffmpeg_url(file)]);
        }
        args
    }

    /// The second of the track the film starts at, and the film's silent lead-in when the
    /// track's drop comes earlier than the film's.
    fn start(&self) -> (f64, f64) {
        let start = self.cut.track_drop - self.cut.drop;
        (start, (-start).max(0.0))
    }

    /// The filter graph, `tail` applied to the mix and the result labelled `[a]`.
    fn graph(&self, tail: &str) -> String {
        let mut filters = Vec::new();
        let mut mix = String::from("[0:a]");
        let mut input = 1;
        if self.music.is_some() {
            let (_, lead) = self.start();
            let fade = self.cut.fade_out.unwrap_or(1.5);
            // The stream's clock starts at the film's second `lead`.
            let lowpass = self.cut.lead_lowpass.map_or(String::new(), |hz| {
                format!("lowpass=f={hz}:p=2:enable='lt(t,{:.3})',", self.cut.drop - lead)
            });
            filters.push(format!(
                "[1:a]aresample=48000,{lowpass}afade=t=in:st=0:d=0.04,\
                 afade=t=out:st={:.3}:d={fade},adelay={}:all=1,volume={}[m]",
                (self.duration - lead - fade).max(0.0),
                (lead * 1000.0).round(),
                self.cut.gain.unwrap_or(1.0)
            ));
            mix.push_str("[m]");
            input += 1;
        }
        for (_, at, gain) in &self.effects {
            let delay = (at * 1000.0).round();
            filters.push(format!(
                "[{input}:a]aresample=48000,adelay={delay}:all=1,volume={gain}[e{input}]"
            ));
            mix.push_str(&format!("[e{input}]"));
            input += 1;
        }
        filters.push(format!("{mix}amix=inputs={input}:normalize=0:duration=first,{tail}[a]"));
        filters.join(";")
    }
}

/// Measures a sound file the way the platforms do: integrated loudness, true peak and range.
pub async fn measure(ffmpeg: &Path, file: &Path) -> Result<Measured> {
    let mut args: Vec<OsString> = vec!["-i".into(), ffmpeg_url(file)];
    args.extend(["-af", "loudnorm=print_format=json", "-f", "null", "-"].map(OsString::from));
    loudnorm(&run(ffmpeg, "info", args, "to measure the soundtrack").await?)
}

/// Writes `video` with the soundtrack `audio` to `out`, both streams copied.
pub fn mux(ffmpeg: &Path, video: &Path, audio: &Path, out: &Path) -> Result<()> {
    let mut args: Vec<OsString> =
        vec!["-i".into(), ffmpeg_url(video), "-i".into(), ffmpeg_url(audio)];
    args.extend(
        ["-map", "0:v", "-map", "1:a", "-c", "copy", "-movflags", "+faststart", "-f", "mp4"]
            .map(OsString::from),
    );
    args.push(ffmpeg_url(out));
    let output = ffmpeg_command(ffmpeg, "error", args).output();
    checked(output, ffmpeg, "to add the soundtrack to the video")?;
    Ok(())
}

/// The numbers of loudnorm's report, the last JSON object in ffmpeg's log.
fn loudnorm(log: &str) -> Result<Measured> {
    let start = log.rfind('{').context("ffmpeg printed no loudness")?;
    let end = log[start..].find('}').context("ffmpeg printed no loudness")? + start;
    let report: HashMap<String, String> = serde_json::from_str(&log[start..=end])?;
    let number = |key: &str| -> Result<f64> {
        let value = report.get(key).with_context(|| format!("loudnorm printed no {key}"))?;
        value.parse().with_context(|| format!("loudnorm's {key}: {value}"))
    };
    Ok(Measured {
        lufs: number("input_i")?,
        true_peak: number("input_tp")?,
        range: number("input_lra")?,
    })
}

/// Runs ffmpeg to the end and gives its log; `what` ends "ffmpeg failed" in the error. A run
/// that is dropped, as on a signal, kills ffmpeg.
async fn run(ffmpeg: &Path, level: &str, args: Vec<OsString>, what: &str) -> Result<String> {
    let mut command = tokio::process::Command::from(ffmpeg_command(ffmpeg, level, args));
    let output = command.kill_on_drop(true).output().await;
    checked(output, ffmpeg, what)
}

fn ffmpeg_command(ffmpeg: &Path, level: &str, args: Vec<OsString>) -> Process {
    let mut command = Process::new(ffmpeg);
    command.args(["-hide_banner", "-nostdin", "-nostats", "-y", "-loglevel", level]);
    command.args(args).stdin(Stdio::null()).stdout(Stdio::null());
    // It stays in kit's group, so a Ctrl-C reaches it; the guard covers a kit killed alone.
    crate::process::dies_with_kit(&mut command);
    command
}

/// ffmpeg's log, or an error with its last line.
fn checked(output: std::io::Result<Output>, ffmpeg: &Path, what: &str) -> Result<String> {
    let output = output.with_context(|| format!("starting {}", ffmpeg.display()))?;
    let log = String::from_utf8_lossy(&output.stderr).into_owned();
    if !output.status.success() {
        let last = log.lines().rev().find(|line| !line.trim().is_empty()).unwrap_or_default();
        bail!("ffmpeg failed {what} ({}): {last}", output.status);
    }
    Ok(log)
}

/// The top of the film's repository.
pub fn root(dir: &Path) -> Option<&Path> {
    dir.ancestors().find(|dir| dir.join(".git").exists())
}

/// The largest effect kit downloads: Mixkit's are well under a megabyte.
const MAX_SFX: u64 = 20 << 20;

/// The effect's file: next to sfx.json, or fetched from its URL once into kit's cache. A
/// download ffmpeg cannot decode, such as a challenge page served with 200, is not cached.
async fn fetch(
    ffmpeg: &Path,
    name: &str,
    sfx: &Sfx,
    base: &Path,
    client: &mut Option<reqwest::Client>,
) -> Result<PathBuf> {
    match (&sfx.file, &sfx.url) {
        (Some(file), _) if base.join(file).is_file() => return Ok(base.join(file)),
        (Some(file), _) => {
            return Err(usage(format!("sfx.json: {name}: no such file {}", file.display())));
        }
        (None, None) => return Err(usage(format!("sfx.json: {name} has no url or file"))),
        (None, Some(_)) => {}
    }
    let url = sfx.url.as_deref().unwrap_or_default();
    let parsed =
        url::Url::parse(url).map_err(|error| usage(format!("sfx.json: {name}: {error}")))?;
    let ext = Path::new(parsed.path()).extension().and_then(|ext| ext.to_str());
    let ext = ext.filter(|ext| ext.chars().all(|c| c.is_ascii_alphanumeric())).unwrap_or("mp3");
    let mut hasher = DefaultHasher::new();
    url.hash(&mut hasher);
    let path =
        cache_dir()?.join("sfx").join(format!("{}-{:016x}.{ext}", words(name), hasher.finish()));
    if path.is_file() {
        return Ok(path);
    }
    let client = match client {
        Some(client) => client,
        None => {
            // ring, a smaller build than reqwest's default provider, aws-lc. reqwest takes the
            // proxy from the proxy variables.
            let _ = rustls::crypto::ring::default_provider().install_default();
            let built = reqwest::Client::builder().timeout(Duration::from_secs(60)).build()?;
            client.insert(built)
        }
    };
    // Mixkit, where the projects' effects come from, refuses clients without a browser's name.
    let response = client.get(parsed).header("User-Agent", "Mozilla/5.0").send().await;
    let mut response = response.with_context(|| format!("fetching {name} from {url}"))?;
    if !response.status().is_success() {
        bail!("fetching {name} from {url}: HTTP {}", response.status());
    }
    let too_big = || anyhow!("fetching {name} from {url}: over {} MB", MAX_SFX >> 20);
    if response.content_length().is_some_and(|length| length > MAX_SFX) {
        return Err(too_big());
    }
    let temp = Temp::new(path.parent().unwrap_or(Path::new(".")))?;
    let mut file = fs::OpenOptions::new().write(true).open(&temp.0)?;
    let mut written = 0;
    while let Some(chunk) =
        response.chunk().await.with_context(|| format!("fetching {name} from {url}"))?
    {
        written += chunk.len() as u64;
        if written > MAX_SFX {
            return Err(too_big());
        }
        file.write_all(&chunk).with_context(|| format!("writing {}", temp.0.display()))?;
    }
    drop(file);
    // `-map 0:a` fails on a file with no audio stream, such as an image or a silent video.
    let mut args = vec!["-i".into(), ffmpeg_url(&temp.0)];
    args.extend(["-map", "0:a", "-f", "null", "-"].map(OsString::from));
    run(ffmpeg, "error", args, &format!("to read {name} from {url}")).await?;
    temp.keep(&path)?;
    Ok(path)
}

/// A temporary file of kit's own, removed when dropped unless kept.
pub struct Temp(pub PathBuf);

impl Temp {
    pub fn new(dir: &Path) -> Result<Temp> {
        fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        Ok(Temp(img::temp_file(dir)?.0))
    }

    /// Moves the file to `out`, with the permissions of the file it replaces, and gives its size.
    pub fn keep(self, out: &Path) -> Result<u64> {
        img::rename_over(&self.0, out)
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}
