//! `kit film look`, `probe` and `web`: a finished MP4 through ffmpeg and ffprobe. More than half
//! of the agents' ~1,800 ffmpeg calls extracted frames to look at.

use std::env;
use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{ChildStdout, Command as Process, ExitStatus, Output, Stdio};
use std::sync::Mutex;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use image::GenericImageView;
use serde::Serialize;
use serde_json::Value;

use super::{BT709, TO_BT709, frames, moments};
use crate::Ctx;
use crate::img::{self, Format, SheetArgs};
use crate::output::{FileResult, missing, print_files, print_json, size, usage};
use crate::project::default_out;
use crate::tools::ffmpeg_url as url;
use crate::{doctor, process, slot, tools};

#[derive(clap::Args)]
pub struct LookArgs {
    /// A video file, or an http:// or https:// URL that ffmpeg reads with range requests.
    video: PathBuf,
    /// For a URL: seconds ffmpeg waits for the server's data before it fails.
    #[arg(long, value_name = "SECONDS", default_value_t = 60.0)]
    timeout: f64,
    /// Times in seconds, comma-separated.
    #[arg(
        long,
        value_delimiter = ',',
        required_unless_present = "every",
        conflicts_with = "every"
    )]
    at: Vec<f64>,
    /// A frame every this many seconds, from 0 to the end of the video.
    #[arg(long, value_name = "SECONDS")]
    every: Option<f64>,
    /// Cut this box, in the video's pixels, out of every frame.
    #[arg(long, value_name = "X,Y,W,H", value_parser = img::four::<u32>)]
    crop: Option<[u32; 4]>,
    /// Scale the frames, after the crop, by this factor, such as 4 or 0.5.
    #[arg(long)]
    zoom: Option<f64>,
    /// Also lay the frames out on one sheet, each under its time.
    #[arg(long)]
    sheet: bool,
    /// The directory for the frames [default: kit's output directory, film/NAME, NAME being
    /// the video's file name, or a URL's last path segment, without its extension].
    #[arg(long)]
    out: Option<PathBuf>,
}

#[derive(clap::Args)]
pub struct ProbeArgs {
    video: PathBuf,
    /// Files and directories the video is made from, comma-separated: probe exits 1 when a
    /// file among them changed after the video.
    #[arg(long, value_delimiter = ',')]
    sources: Vec<PathBuf>,
    /// Seconds to wait for a video slot for the decoding pass.
    #[arg(long, default_value_t = VIDEO_WAIT.as_secs())]
    #[arg(value_parser = clap::value_parser!(u64).range(1..))]
    timeout: u64,
}

#[derive(clap::Args)]
pub struct VerifyArgs {
    /// A finished video file to check for single-frame glitches, or the first of two renders to
    /// compare frame by frame.
    video: PathBuf,
    /// A second video file to compare against VIDEO frame by frame with ffmpeg's psnr filter.
    other: Option<PathBuf>,
    /// Seconds to wait for a video slot for the decoding pass.
    #[arg(long, default_value_t = VIDEO_WAIT.as_secs())]
    #[arg(value_parser = clap::value_parser!(u64).range(1..))]
    timeout: u64,
}

#[derive(clap::Args)]
#[command(group(clap::ArgGroup::new("shape").required(true).args(["profile", "size"])))]
pub struct WebArgs {
    /// An MP4, or the PNG or JPEG frames of one: a folder, played in name order with numbers
    /// counted, or a printf pattern such as frames/%04d.png or %06d.jpg from any start number.
    #[arg(value_name = "MP4|FRAMES")]
    input: PathBuf,
    /// 16x9 (1920x1080, crf 26), 9x16 (1080x1920, crf 24) or clip (720x1280, crf 26).
    #[arg(long)]
    profile: Option<Profile>,
    /// Any size instead of a profile, such as 1280x720, with even sides up to 4096 and crf 26.
    #[arg(long, value_name = "WxH", value_parser = web_size)]
    size: Option<(u32, u32)>,
    /// x264 quality from 0 to 51, lower is better [default: the profile's, 26 with --size].
    #[arg(long, value_parser = clap::value_parser!(u8).range(0..=51))]
    crf: Option<u8>,
    /// Keep the best quality that fits in this many KB, from the crf up or down; exit 1 with
    /// the smallest size reached when nothing fits (Telegram takes a profile video to 2048).
    #[arg(long, value_name = "KB", value_parser = clap::value_parser!(u64).range(1..=4_194_304))]
    max_kb: Option<u64>,
    /// Frames per second of the frames [default: 30]. Frames only.
    #[arg(long, value_parser = frame_rate)]
    fps: Option<f64>,
    /// Flatten transparent PNG frames onto this colour, since an MP4 carries no alpha: #rrggbb,
    /// white or black. Frames only; JPEG frames have no alpha.
    #[arg(long, value_name = "COLOR", value_parser = img::color)]
    bg: Option<image::Rgba<u8>>,
    /// The frames are a loop: exit 1 when the last frame repeats the first or the step from it
    /// to the first is over twice the median step. Frames only.
    #[arg(long = "loop")]
    looped: bool,
    /// Also save a JPEG poster next to the MP4: the frame at this many seconds.
    #[arg(long, value_name = "SECONDS")]
    poster: Option<f64>,
    /// The poster's path, a .jpg or .jpeg [default: the MP4's with the extension .jpg].
    #[arg(long, value_name = "F", requires = "poster")]
    poster_out: Option<PathBuf>,
    /// The MP4 [default: kit's output directory, film/NAME-PROFILE.mp4 or NAME-WxH.mp4].
    #[arg(long)]
    out: Option<PathBuf>,
    /// Seconds to wait for a video slot.
    #[arg(long, default_value_t = VIDEO_WAIT.as_secs())]
    #[arg(value_parser = clap::value_parser!(u64).range(1..))]
    timeout: u64,
}

fn frame_rate(value: &str) -> Result<f64, String> {
    let fps: f64 = value.parse().map_err(|_| "expected a number, such as 30".to_string())?;
    match fps.is_finite() && (1.0..=240.0).contains(&fps) {
        true => Ok(fps),
        false => Err("from 1 to 240".into()),
    }
}

#[derive(Clone, Copy, clap::ValueEnum)]
pub enum Profile {
    #[value(name = "16x9")]
    Wide,
    #[value(name = "9x16")]
    Tall,
    Clip,
}

impl Profile {
    /// The name, the size and the crf, within the 24 to 28 of the Sundial and polyshop sites.
    fn spec(self) -> (&'static str, u32, u32, u8) {
        match self {
            Profile::Wide => ("16x9", 1920, 1080, 26),
            Profile::Tall => ("9x16", 1080, 1920, 24),
            Profile::Clip => ("clip", 720, 1280, 26),
        }
    }
}

/// `--size WxH`: libx264's yuv420p needs even sides, and 4096 bounds a site's video.
fn web_size(value: &str) -> Result<(u32, u32), String> {
    // Plain digits only: u32's parser also takes "+1280" and "01280".
    let digits = |side: &str| {
        !side.is_empty()
            && side.bytes().all(|b| b.is_ascii_digit())
            && (side == "0" || !side.starts_with('0'))
    };
    let Some((w, h)) = value.split_once('x').filter(|(w, h)| digits(w) && digits(h)) else {
        return Err("expected WxH, such as 1280x720".into());
    };
    let side = |side: &str| side.parse().ok().filter(|&side: &u32| (2..=4096).contains(&side));
    match (side(w), side(h)) {
        (Some(w), Some(h)) if w % 2 == 0 && h % 2 == 0 => Ok((w, h)),
        _ => Err("each side must be even and from 2 to 4096".into()),
    }
}

/// What ffprobe tells about a video. The size is the picture's as ffmpeg decodes it, turned by
/// the stream's rotation, and the duration is the video stream's, which ends before the audio
/// when the sound runs longer.
#[derive(Serialize)]
pub(crate) struct Media {
    path: PathBuf,
    pub(crate) width: u32,
    pub(crate) height: u32,
    fps: f64,
    pub(crate) duration: f64,
    /// When the last frame starts: a time between it and `duration` shows that frame.
    #[serde(skip)]
    last: f64,
    /// Number of video packets from ffprobe (0 in quick/URL mode).
    #[serde(skip)]
    pub(crate) frames: usize,
    codec: String,
    pix_fmt: String,
    /// "tv" for the limited range players expect, "pc" for the full range.
    color_range: Option<String>,
    bytes: u64,
    audio: Option<String>,
    /// The stream's matrix, primaries and transfer tags, `None` where it has none.
    #[serde(skip)]
    color: [Option<String>; 3],
}

impl Media {
    /// The `-ss` for the frame shown at `t`. ffmpeg's exact seek gives the first frame that
    /// starts at or after the time, so none for a time inside the last frame's span; such a
    /// time seeks to that frame, a millisecond early, as ffprobe rounds its start up.
    fn seek(&self, t: f64) -> String {
        t.min(self.last - 0.001).max(0.0).to_string()
    }
}

#[derive(Serialize)]
struct Report {
    #[serde(flatten)]
    media: Media,
    /// Integrated loudness in LUFS, loudness range in LU and true peak in dBTP.
    loudness: Option<[f64; 3]>,
    black: Vec<(f64, f64)>,
    frozen: Vec<(f64, f64)>,
    sources: Option<Sources>,
    warnings: Vec<String>,
}

#[derive(Serialize)]
struct Sources {
    files: usize,
    /// The files that changed after the video.
    newer: usize,
    newest: Option<PathBuf>,
}

pub fn look(ctx: &Ctx, args: LookArgs) -> Result<()> {
    let ffmpeg = program("ffmpeg")?;
    if !(0.001..=86_400.0).contains(&args.timeout) {
        return Err(usage("--timeout takes 0.001 to 86400 seconds"));
    }
    // ffmpeg's -rw_timeout is in microseconds.
    let remote =
        remote(&args.video).map(|url| Remote { url, timeout: (args.timeout * 1e6).round() as u64 });
    let remote = remote.as_ref();
    let media = media(&args.video, remote, false)?;
    let (times, stamps) = moments(&args.at, args.every, media.duration)?;
    if let Some(t) = times.iter().find(|&&t| t >= media.duration) {
        return Err(usage(format!("{t}s is past the end of the {:.2}s video", media.duration)));
    }
    if let Some([x, y, w, h]) = args.crop {
        let inside = u64::from(x) + u64::from(w) <= u64::from(media.width)
            && u64::from(y) + u64::from(h) <= u64::from(media.height);
        if w == 0 || h == 0 || !inside {
            let (width, height) = (media.width, media.height);
            return Err(usage(format!(
                "--crop {x},{y},{w},{h} is not inside the {width}x{height} video"
            )));
        }
    }
    let (width, height) = args.crop.map_or((media.width, media.height), |[_, _, w, h]| (w, h));
    let zoomed = |side: u32| (f64::from(side) * args.zoom.unwrap_or(1.0)).round().max(1.0) as u32;
    if args.zoom.is_some_and(|zoom| !(zoom > 0.0 && zoom.is_finite()))
        || zoomed(width).max(zoomed(height)) > 16_384
    {
        return Err(usage("--zoom must be over 0 and give frames up to 16384 pixels a side"));
    }
    let dir = match args.out {
        Some(dir) => dir,
        None => default_out(ctx.project.as_ref(), "film")?
            .join(stem(&args.video, remote.map(|remote| &remote.url))),
    };
    let mut files = Vec::new();
    let mut labels = Vec::new();
    for (t, stamp) in times.iter().zip(&stamps) {
        let mut command = Process::new(&ffmpeg);
        command.args(["-hide_banner", "-nostdin", "-loglevel", "error", "-ss", &media.seek(*t)]);
        input(&mut command, &args.video, remote)?;
        command.args(["-frames:v", "1", "-f", "image2pipe", "-c:v", "png", "-"]);
        let output = run(&mut command, None)?;
        let png = output.stdout;
        if png.is_empty() {
            // A URL's length may be the container's, which runs past the picture when the
            // sound is longer; a file's comes from its last packet.
            let log = String::from_utf8_lossy(&output.stderr);
            return match last_line(&log) {
                "" => bail!("no frame at {stamp} s (past the end of the picture)"),
                line => Err(crate::output::foreign_line(
                    format!(
                        "no frame at {stamp} s (past the end of the picture, or ffmpeg: {line})"
                    ),
                    format!(
                        "no frame at {stamp} s (past the end of the picture, or ffmpeg: {})",
                        crate::journal::skeleton_stderr(line)
                    ),
                )),
            };
        }
        let mut frame = image::load_from_memory_with_format(&png, image::ImageFormat::Png)
            .context("reading a frame")?;
        if let Some([x, y, w, h]) = args.crop {
            frame = frame.crop_imm(x, y, w, h);
        }
        if args.zoom.is_some() {
            let (to_width, to_height) = (zoomed(width), zoomed(height));
            let filter = img::filter_for(frame.dimensions(), to_width, None);
            frame = img::resize(&frame, to_width, to_height, filter);
        }
        files.push(img::save(&frame, &dir.join(format!("look-{stamp}.png")), Format::Png)?);
        labels.push(format!("{stamp}s"));
    }
    if args.sheet {
        let paths = files.iter().map(|file| file.path.clone()).collect();
        let width = files[0].width.min(480);
        let sheet = SheetArgs::new(paths, labels, width, dir.join("look-sheet.png"));
        files.push(img::draw_sheet(ctx, sheet)?);
    }
    print_files(ctx.json, &files)
}

pub fn probe(ctx: &Ctx, args: ProbeArgs) -> Result<()> {
    let ffmpeg = program("ffmpeg")?;
    let media = media(&args.video, None, false)?;
    let sources =
        (!args.sources.is_empty()).then(|| sources(&args.video, &args.sources)).transpose()?;
    let (threads, video) = slot::video(Duration::from_secs(args.timeout))?;
    let mut command = Process::new(&ffmpeg);
    command.args(["-hide_banner", "-nostdin", "-nostats", "-loglevel", "info"]);
    limit_threads(&mut command, threads).arg("-i").arg(url(&args.video));
    // A black frame is one with 98% of its pixels under 10% brightness; a freeze lasts a second.
    // One white frame after the last ends a black or frozen span that runs to the end, at the
    // end of the last frame: at the end of the stream blackdetect ends a span at its start.
    command.args(["-vf", "tpad=stop=1:color=white,blackdetect=d=0.1:pix_th=0.1,freezedetect=d=1"]);
    if media.audio.is_some() {
        command.args(["-af", "ebur128=peak=true:framelog=quiet"]);
    }
    let log = run(command.args(["-f", "null", "-"]), None)?.stderr;
    drop(video);
    let log = String::from_utf8_lossy(&log);
    let black = spans(&log, "black_start:", "black_end:", media.duration);
    let frozen = spans(&log, "freeze_start:", "freeze_end:", media.duration);
    let mut warnings = Vec::new();
    // ffmpeg 7 and later keep the full range of JPEG frames, as kit film render did before #41.
    if media.pix_fmt.starts_with("yuvj") || media.color_range.as_deref() == Some("pc") {
        warnings.push(
            "full range (yuvj or color_range=pc): players that ignore the flag show crushed \
             blacks and clipped whites; re-encode it with kit film web"
                .to_owned(),
        );
    }
    let report = Report { loudness: loudness(&log), black, frozen, sources, media, warnings };
    if ctx.json {
        print_json(&report)?;
    } else {
        print_report(&report);
    }
    if let Some(sources) = &report.sources
        && sources.newer > 0
    {
        bail!("the video is older than {} of its {} source files", sources.newer, sources.files);
    }
    Ok(())
}

fn print_report(report: &Report) {
    let Media { path, width, height, fps, duration, codec, pix_fmt, bytes, audio, .. } =
        &report.media;
    let path = path.display();
    let fps = (fps * 1000.0).round() / 1000.0;
    println!("{path} {width}x{height} {fps} fps {duration:.2}s {codec} {pix_fmt} {}", size(*bytes));
    println!("audio: {}", audio.as_deref().unwrap_or("none"));
    if let Some([integrated, range, peak]) = report.loudness {
        println!("loudness: {integrated} LUFS, range {range} LU, true peak {peak} dBTP");
    }
    let spans = |spans: &[(f64, f64)]| match spans {
        [] => "none".to_owned(),
        spans => {
            let spans = spans.iter().map(|(start, end)| format!("{start:.2}-{end:.2}s"));
            spans.collect::<Vec<_>>().join(", ")
        }
    };
    println!("black: {}", spans(&report.black));
    println!("frozen: {}", spans(&report.frozen));
    for warning in &report.warnings {
        println!("warning: {warning}");
    }
    match &report.sources {
        Some(Sources { files, newer: 0, .. }) => {
            println!("fresh: newer than its {files} source files")
        }
        Some(Sources { files, newer, newest }) => {
            let newest = newest.as_deref().unwrap_or(Path::new("?")).display();
            println!("stale: {newer} of {files} source files changed after it, the last {newest}");
        }
        None => {}
    }
}

/// The lowest crf `--max-kb` tries: below it the file grows with no gain a viewer sees.
const FLOOR_CRF: u8 = 16;

/// Where `web`'s picture comes from.
enum Source {
    Video(Media),
    Frames { paths: Vec<PathBuf>, size: (u32, u32), fps: f64 },
}

pub fn web(ctx: &Ctx, args: WebArgs) -> Result<()> {
    // The note of skipped frames, until the result's warnings carry it: a failure before then
    // says it in its own message.
    let mut skipped = None;
    let result = encode_web(ctx, args, &mut skipped);
    match (result, skipped) {
        (Err(error), Some(note)) => Err(with_skipped_note(error, &note)),
        (result, _) => result,
    }
}

/// Appends the skipped-frames note to `error`, preserving exit code, `Bug` marks (via
/// `output::reworded`), and `Failed`'s skeletonized journal message.
fn with_skipped_note(error: anyhow::Error, note: &str) -> anyhow::Error {
    if let Some(failed) = error.downcast_ref::<Failed>() {
        return crate::output::foreign_line(
            format!("{error:#} ({note})"),
            format!("{} ({note})", failed.journal_message()),
        );
    }
    crate::output::reworded(&error, format!("{error:#} ({note})"))
}

/// Whether `(tw, th)` (even sides) keeps `(sw, sh)`'s aspect ratio: exact, or within rounding one
/// target side to the nearest even pixel (at most 1 px off the exact value for the other side, and
/// at most 2% relative aspect change so tiny sizes still reject real distortions).
fn aspect_matches((sw, sh): (u32, u32), (tw, th): (u32, u32)) -> bool {
    let lhs = u64::from(sw) * u64::from(th);
    let rhs = u64::from(sh) * u64::from(tw);
    let diff = lhs.abs_diff(rhs);
    if diff == 0 {
        return true;
    }
    // |th - tw * sh / sw| <= 1 <=> diff <= sw; |tw - th * sw / sh| <= 1 <=> diff <= sh.
    diff <= u64::from(sw.max(sh)) && diff.saturating_mul(50) <= lhs.min(rhs)
}

fn encode_web(ctx: &Ctx, args: WebArgs, skipped_note: &mut Option<String>) -> Result<()> {
    let ffmpeg = program("ffmpeg")?;
    let is_frames = frames::is_frames(&args.input);
    let given =
        [("--fps", args.fps.is_some()), ("--bg", args.bg.is_some()), ("--loop", args.looped)];
    if let Some((flag, _)) = given.into_iter().find(|&(_, given)| given && !is_frames) {
        return Err(usage(format!("{flag} is for a folder or pattern of frames, not an MP4")));
    }
    // An MP4 carries no alpha: the colour is opaque.
    let bg = args.bg.map(|bg| image::Rgba([bg[0], bg[1], bg[2], 255]));
    let mut warnings = Vec::new();
    let (name_of, source) = if is_frames {
        let frames::Sequence { paths, label, kind, skipped } = frames::resolve(&args.input)?;
        skipped_note.clone_from(&skipped);
        warnings.extend(skipped);
        if args.bg.is_some() && kind == frames::Kind::Jpeg {
            warnings.push(
                "--bg does nothing here: it flattens transparent PNG frames, and JPEG has no alpha"
                    .into(),
            );
        }
        if args.looped && paths.len() < 2 {
            return Err(usage("--loop needs at least two frames"));
        }
        let size = frames::dimensions(&paths[0])?;
        let fps = args.fps.unwrap_or(30.0);
        (label, Source::Frames { paths, size, fps })
    } else {
        (stem(&args.input, None), Source::Video(media(&args.input, None, false)?))
    };
    let (source_width, source_height, duration) = match &source {
        Source::Video(media) => (media.width, media.height, media.duration),
        Source::Frames { paths, size, fps } => (size.0, size.1, paths.len() as f64 / fps),
    };
    let (name, width, height, crf) = match (args.size, args.profile) {
        (Some((width, height)), _) => (format!("{width}x{height}"), width, height, 26),
        (None, profile) => {
            let (name, width, height, crf) =
                profile.expect("clap requires --profile or --size").spec();
            (name.to_string(), width, height, crf)
        }
    };
    if !aspect_matches((source_width, source_height), (width, height)) {
        let (w, h) = (source_width, source_height);
        let shape = if args.size.is_some() { "--size" } else { "--profile" };
        let what = if is_frames { "frames" } else { "video" };
        return Err(usage(format!("{w}x{h} {what}: {shape} {name} takes {width}:{height}")));
    }
    if let Some(t) = args.poster
        && !(t >= 0.0 && t < duration)
    {
        return Err(usage(format!("--poster {t}: the video lasts {duration:.2}s")));
    }
    if let Some(poster) = &args.poster_out
        && !matches!(Format::of_path(poster).ok().flatten(), Some(Format::Jpeg(_)))
    {
        return Err(usage(format!("--poster-out {}: the poster is a .jpg", poster.display())));
    }
    let out = match args.out {
        Some(out) if out.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("mp4")) => out,
        Some(out) => {
            return Err(usage(format!("--out {}: kit film web writes .mp4", out.display())));
        }
        None => default_out(ctx.project.as_ref(), "film")?.join(format!("{name_of}-{name}.mp4")),
    };
    let poster = args.poster.map(|_| args.poster_out.unwrap_or_else(|| out.with_extension("jpg")));
    check_outputs(&args.input, &out, poster.as_deref())?;
    // The poster is a JPEG and stays full range; the video is converted to the limited range,
    // which ffmpeg 9 does not do by itself for a full-range source, and to the BT.709 matrix
    // players assume for HD. An untagged video is taken as BT.709 already, so it only gets the
    // tags. A BT.2020 or HDR video keeps its own matrix and tags: relabelling them BT.709
    // without tone mapping would wash its colours out. PNG frames are RGB and JPEG frames
    // full-range BT.601, which ffmpeg reads from their pixel format, so frames only need the
    // conversion.
    let scale = format!("scale={width}:{height}:flags=lanczos");
    let poster_scale = format!("{scale},setsar=1");
    let color = match &source {
        Source::Video(media) => media.color.clone(),
        Source::Frames { .. } => [None, None, None],
    };
    let [matrix, primaries, transfer] = color.each_ref().map(Option::as_deref);
    let wide =
        [matrix, primaries].iter().any(|tag| tag.is_some_and(|tag| tag.starts_with("bt2020")))
            || matches!(transfer, Some("smpte2084" | "arib-std-b67"));
    let video_scale = match matrix {
        _ if wide => format!("{scale},setsar=1"),
        None if is_frames => format!("{scale}:{TO_BT709},setsar=1"),
        None => format!("{scale}:in_color_matrix=bt709:{TO_BT709},setsar=1"),
        Some(_) => format!("{scale}:{TO_BT709},setsar=1"),
    };
    let flags: &[&str] = if wide { &[] } else { &BT709 };
    let start = args.crf.unwrap_or(crf);
    // The poster and the MP4 are staged before the encode, so a path that cannot be written
    // fails first, and committed after both are written, so the poster reads the input even
    // when the MP4 replaces it.
    // A signal from here to the end stops kit at its next check, and the staged files go with the
    // error; `run_fed` exits in the middle of an ffmpeg run and removes them itself.
    let _signals = process::Signals::catch();
    let staged_poster = poster.as_deref().map(stage).transpose()?;
    // Held through the poster too, a frame next to the encode.
    let (threads, _video) = slot::video(Duration::from_secs(args.timeout))?;
    // Every frame is decoded here, in the slot, once the arguments passed their cheap checks.
    let (list, frames::Scan { transparent, seam }) = match &source {
        Source::Frames { paths, size, fps } => {
            (Some(frames::list(paths, *fps)?), frames::scan(paths, *size, bg, args.looped)?)
        }
        Source::Video(_) => (None, frames::Scan { transparent: false, seam: None }),
    };
    let encode = |crf: u8| -> Result<(img::Staged, u64)> {
        if process::interrupted() != 0 {
            bail!("interrupted");
        }
        let staged = stage(&out)?;
        write_staged(&ffmpeg, &staged, &out, list.clone(), |command| {
            limit_threads(command, threads);
            match &source {
                Source::Video(_) => {
                    command.arg("-i").arg(url(&args.input));
                    command.args(["-vf", &video_scale]);
                }
                Source::Frames { size, fps, .. } => {
                    command.args(["-f", "concat", "-safe", "0", "-protocol_whitelist"]);
                    command.args(["file,pipe,fd", "-i", "pipe:0"]);
                    let flat = bg.filter(|_| transparent);
                    let (flag, graph) = frames::graph(flat, *size, Some(*fps), &video_scale);
                    command.args([flag, &graph]);
                }
            }
            command.args(flags);
            let crf = crf.to_string();
            command.args(["-c:v", "libx264", "-preset", "slow", "-crf", &crf, "-pix_fmt"]);
            command.args(["yuv420p", "-threads", &threads.to_string()]);
            command.args(["-movflags", "+faststart"]);
            match &source {
                Source::Video(_) => command.args(["-c:a", "aac", "-b:a", "128k"]),
                Source::Frames { paths, .. } => {
                    command.arg("-an").args(["-frames:v", &paths.len().to_string()])
                }
            };
            command.args(["-f", "mp4"]);
        })?;
        let bytes = fs::metadata(staged.temp())?.len();
        Ok((staged, bytes))
    };
    let mut problems = Vec::new();
    let staged_out = match args.max_kb {
        None => encode(start)?.0,
        Some(kb) => {
            let limit = kb * 1024;
            let (staged, bytes, crf) = fit(limit, start, encode)?;
            warnings.push(format!("crf {crf}, {} of --max-kb {kb}", size(bytes)));
            if bytes > limit {
                problems.push(format!(
                    "nothing fits --max-kb {kb}: the smallest is {} at crf {crf}",
                    size(bytes)
                ));
            }
            staged
        }
    };
    if wide {
        warnings
            .push("a BT.2020 or HDR video keeps its colour tags: kit does not tone-map it".into());
    }
    if source_width < width {
        warnings.push(format!("upscaled from {source_width}x{source_height}"));
    }
    if let Some(seam) = &seam {
        match seam.verdict() {
            Ok(text) => warnings.push(text),
            Err(problem) => problems.push(problem),
        }
    }
    if let (Some(t), Some(staged), Some(path)) = (args.poster, &staged_poster, &poster) {
        write_staged(&ffmpeg, staged, path, None, |command| {
            limit_threads(command, threads);
            match &source {
                Source::Video(media) => {
                    command.args(["-ss", &media.seek(t), "-i"]).arg(url(&args.input));
                    command.args(["-vf", &poster_scale]);
                }
                Source::Frames { paths, size, fps } => {
                    // A time on a frame boundary picks that frame: 0.7 * 30 is 20.999...
                    let index = ((t * fps + 1e-6) as usize).min(paths.len() - 1);
                    // A `%d` in the folder's path is no sequence pattern.
                    command.args(["-pattern_type", "none", "-i"]).arg(url(&paths[index]));
                    let flat = bg.filter(|_| transparent);
                    let (flag, graph) = frames::graph(flat, *size, None, &poster_scale);
                    command.args([flag, &graph]);
                }
            }
            command.args(["-frames:v", "1", "-q:v", "3", "-f", "mjpeg"]);
        })?;
    }
    if process::interrupted() != 0 {
        bail!("interrupted");
    }
    let bytes = staged_out.commit()?;
    let mut files = vec![FileResult { path: out, width, height, bytes, warnings, timings: None }];
    if let (Some(staged), Some(path)) = (staged_poster, poster) {
        let bytes = staged.commit()?;
        files.push(FileResult { path, width, height, bytes, warnings: Vec::new(), timings: None });
    }
    skipped_note.take();
    print_files(ctx.json, &files)?;
    if !problems.is_empty() {
        bail!("{}", problems.join("; "));
    }
    Ok(())
}

/// The lowest crf whose file fits in `limit` bytes, found by halving the range from `start`,
/// as the size falls with the crf: down from a start that fits, up from one that does not.
/// Gives the file, its size and its crf; when nothing fits, the smallest file made.
fn fit(
    limit: u64,
    start: u8,
    mut encode: impl FnMut(u8) -> Result<(img::Staged, u64)>,
) -> Result<(img::Staged, u64, u8)> {
    let (staged, bytes) = encode(start)?;
    let (mut best, mut smallest) = (None, None);
    let (mut low, mut high) = if bytes <= limit {
        best = Some((staged, bytes, start));
        (i16::from(start.min(FLOOR_CRF)), i16::from(start) - 1)
    } else {
        smallest = Some((staged, bytes, start));
        (i16::from(start) + 1, 51)
    };
    while low <= high {
        let crf = ((low + high) / 2) as u8;
        let (staged, bytes) = encode(crf)?;
        if bytes <= limit {
            best = Some((staged, bytes, crf));
            high = i16::from(crf) - 1;
        } else {
            if smallest.as_ref().is_none_or(|(_, least, _)| bytes < *least) {
                smallest = Some((staged, bytes, crf));
            }
            low = i16::from(crf) + 1;
        }
    }
    Ok(best.or(smallest).expect("the first encode is kept"))
}

/// Refuses, before a slow encode, an output path that is a directory, which a rename cannot
/// replace, and a poster that would land on the input or the MP4. The MP4 may replace the
/// input, as it is renamed over it once the poster is written. A file is the same through a
/// symlink or a hard link; one not written yet is compared by where a write would land.
fn check_outputs(input: &Path, out: &Path, poster: Option<&Path>) -> Result<()> {
    let outputs = [Some(("the MP4", out)), poster.map(|poster| ("the poster", poster))];
    for (what, path) in outputs.into_iter().flatten() {
        if img::link_target(path)?.is_dir() {
            return Err(usage(format!("{}: {what} path is a directory", path.display())));
        }
    }
    let Some(poster) = poster else { return Ok(()) };
    let place = |path: &Path| -> Option<PathBuf> {
        let target = img::link_target(path).ok()?;
        Some(fs::canonicalize(img::parent(&target)).ok()?.join(target.file_name()?))
    };
    let same = |a: &Path, b: &Path| {
        img::same_file(a, b) || place(a).is_some_and(|place_a| place(b) == Some(place_a))
    };
    for (what, path) in [("the input", input), ("the MP4", out)] {
        if same(poster, path) {
            return Err(usage(format!("{}: the poster would overwrite {what}", poster.display())));
        }
    }
    Ok(())
}

/// How long web and probe wait for a video slot by default, and render at least: the command
/// ahead may encode for minutes.
pub(crate) const VIDEO_WAIT: Duration = Duration::from_secs(600);

/// Caps an ffmpeg in a video slot at the slot's `threads`: the filters', and the decoder's of
/// the input that follows. An encoder takes its own `-threads` after the input.
pub(crate) fn limit_threads(command: &mut Process, threads: usize) -> &mut Process {
    let threads = threads.to_string();
    command.args(["-filter_threads", &threads, "-threads", &threads])
}

pub(crate) fn program(name: &str) -> Result<PathBuf> {
    tools::on_path(name)
        .ok_or_else(|| missing(format!("no {name}: {}", doctor::install_hint(name))))
}

/// Runs ffmpeg or ffprobe in its own process group. A Ctrl-C or a kill of kit's group does not
/// reach that group, so kit catches those signals, kills the group, removes `temp` and exits.
/// A failure gives the last line the program logged.
pub(crate) fn run(command: &mut Process, temp: Option<&Path>) -> Result<Output> {
    run_fed(command, temp, None)
}

/// `run` with `input` written to the program's stdin on a thread of its own.
fn run_fed(command: &mut Process, temp: Option<&Path>, input: Option<Vec<u8>>) -> Result<Output> {
    let (status, stdout, stderr) = run_with(command, temp, input, |pipe| Ok(read_all(pipe)))?;
    Ok(Output { status, stdout, stderr })
}

/// `run` with stdout handed to `read` on a thread of its own as it comes, so a long output need
/// not be held as bytes; the call returns what `read` gives, and its error comes first.
pub(crate) fn run_read<T: Send + 'static>(
    command: &mut Process,
    read: impl FnOnce(ChildStdout) -> io::Result<T> + Send + 'static,
) -> Result<T> {
    Ok(run_with(command, None, None, read)?.1)
}

/// Runs the program as `run_fed` describes; returns its status, what `read` made of stdout,
/// and stderr.
fn run_with<T: Send + 'static>(
    command: &mut Process,
    temp: Option<&Path>,
    input: Option<Vec<u8>>,
    read: impl FnOnce(ChildStdout) -> io::Result<T> + Send + 'static,
) -> Result<(ExitStatus, T, Vec<u8>)> {
    let signals = process::Signals::catch();
    let name = command.get_program().to_string_lossy().into_owned();
    let stdin = if input.is_some() { Stdio::piped() } else { Stdio::null() };
    command.stdin(stdin).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child =
        process::own_group(command).spawn().with_context(|| format!("starting {name}"))?;
    if let (Some(mut pipe), Some(input)) = (child.stdin.take(), input) {
        // A program that fails before it reads everything closes the pipe; its log tells why.
        thread::spawn(move || drop(pipe.write_all(&input)));
    }
    let stdout = child.stdout.take().map(|pipe| thread::spawn(move || read(pipe)));
    let stderr = drain(child.stderr.take());
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        let signal = process::interrupted();
        if signal != 0 {
            // The group dies before its leader is reaped: until then the leader's pid, which is
            // the group id, cannot pass to an unrelated process.
            process::signal_group(i32::try_from(child.id())?, libc::SIGKILL);
            let _ = child.wait();
            interrupted(temp, signal);
        }
        thread::sleep(Duration::from_millis(10));
    };
    drop(signals);
    // A signal caught after the program's last check would be lost once the actions are back.
    let signal = process::interrupted();
    if signal != 0 {
        interrupted(temp, signal);
    }
    // The reader comes first: one that failed closed the pipe, and the program's own failure
    // (a broken pipe) follows from it. stdout is always piped.
    let stdout = match stdout.map(JoinHandle::join) {
        Some(Ok(Ok(stdout))) => stdout,
        Some(Ok(Err(error))) => bail!("reading {name}'s output: {error}"),
        _ => bail!("reading {name}'s output failed"),
    };
    let stderr = stderr.join().unwrap_or_default();
    if !status.success() {
        let log = String::from_utf8_lossy(&stderr);
        let prefix = format!("{name} failed ({status})");
        let message = format!("{prefix}: {}", last_line(&log));
        return Err(Failed { status, prefix, message, log: log.into_owned() }.into());
    }
    Ok((status, stdout, stderr))
}

/// A program `run` started that ended with an error or a signal.
#[derive(Debug)]
pub(crate) struct Failed {
    pub status: std::process::ExitStatus,
    prefix: String,
    message: String,
    /// What the program logged on stderr.
    log: String,
}

impl std::fmt::Display for Failed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Failed {}

impl Failed {
    /// Journal-safe error message: keeps kit's `name failed (status)` prefix verbatim and
    /// reduces the program's stderr log to a closed-vocabulary skeleton plus lengths.
    pub(crate) fn journal_message(&self) -> String {
        if self.log.trim().is_empty() {
            self.prefix.clone()
        } else {
            format!("{}: {}", self.prefix, crate::journal::skeleton_stderr(&self.log))
        }
    }
    /// Whether the program exited with an error of its own, as on a file it cannot read, rather
    /// than being stopped by a signal (SIGTERM, SIGINT, SIGHUP and the rest). A signal kit
    /// itself caught never gets here: `run` exits first. ffmpeg catches SIGTERM and SIGINT and
    /// exits with 255, at `-loglevel error` without a line or with "received signal" or
    /// "Immediate exit requested" last; a 255 after another error, such as AVERROR(EPERM)'s low
    /// byte, is ffmpeg's error.
    pub fn bad_input(&self) -> bool {
        let last = last_line(&self.log);
        let signs = ["received signal", "Immediate exit requested"];
        let caught = self.status.code() == Some(255)
            && (last.is_empty() || signs.iter().any(|sign| last.contains(sign)));
        self.status.signal().is_none() && !caught
    }
}

/// The last line of a log that holds more than blanks, trimmed, or "".
fn last_line(log: &str) -> &str {
    log.lines().rev().map(str::trim).find(|line| !line.is_empty()).unwrap_or_default()
}

/// A URL `look` reads, and ffmpeg's `-rw_timeout` for it in microseconds.
struct Remote {
    url: ::url::Url,
    timeout: u64,
}

/// `path` as an http(s) URL when it starts with `http://` or `https://`, in any case, and
/// parses; `http:clip.mp4` stays a file. The parsed URL is normalised: its scheme and host
/// lowercased, spaces and other characters a URL cannot hold percent-encoded.
pub(super) fn remote(path: &Path) -> Option<::url::Url> {
    let text = path.to_str()?;
    let scheme = text.split_once("://")?.0.to_ascii_lowercase();
    if !matches!(scheme.as_str(), "http" | "https") || !crate::wait::http_url(text) {
        return None;
    }
    ::url::Url::parse(text).ok()
}

/// Adds the input to an ffmpeg or ffprobe command: a file as `file:PATH`, or, after
/// `-rw_timeout`, a normalised URL, so a `-ss` before it fetches only the byte ranges it needs.
fn input(command: &mut Process, path: &Path, remote: Option<&Remote>) -> Result<()> {
    let Some(Remote { url: address, timeout }) = remote else {
        command.arg("-i").arg(url(path));
        return Ok(());
    };
    command.args(["-rw_timeout", &timeout.to_string(), "-i", address.as_str()]);
    // ffmpeg reads its proxy from `http_proxy` alone, for https too, and only an http:// one,
    // and skips the hosts of `no_proxy` alone. The variables kit fills keep a login out of `ps`.
    let set = |name: &str| env::var_os(name).is_some_and(|value| !value.is_empty());
    if !set("no_proxy")
        && let Some(hosts) = tools::no_proxy()
    {
        command.env("no_proxy", hosts);
    }
    if set("http_proxy") {
        return Ok(());
    }
    let Some((value, name)) = tools::proxy() else {
        return Ok(());
    };
    match tools::proxy_url(&value) {
        Some(proxy) if proxy.scheme == "http" => {
            let rest = value.split_once("://").map_or(value.as_str(), |(_, rest)| rest);
            command.env("http_proxy", format!("http://{rest}"));
            Ok(())
        }
        proxy => {
            let proxy = proxy.map_or("no URL".into(), |p| format!("{}://{}", p.scheme, p.host));
            Err(missing(format!(
                "ffmpeg takes only an http:// proxy, and {name} holds {proxy}: set http_proxy"
            )))
        }
    }
}

/// An ffprobe failure on `path`: the input's fault (exit 2) when ffprobe exited with an error,
/// for a URL only on data that is no media or the server's 404 or 410; a network failure, the
/// proxy's answer, a failed start or a signal exits with 1.
fn probe_error(path: &Path, remote: bool, error: anyhow::Error) -> anyhow::Error {
    let bad = error
        .downcast_ref::<Failed>()
        .is_some_and(|failed| failed.bad_input() && (!remote || url_fault(&failed.log)));
    let message = format!("{}: {error:#}", path.display());
    if bad { usage(message) } else { anyhow!(message) }
}

/// Whether ffprobe's warning-level log of a URL blames the URL: "Invalid data found" as its
/// last line, or a 404 or 410 the server sent, logged by its `http` or `https` context. The
/// proxy's answer to CONNECT, such as a 407 or a 403, comes from the `httpproxy` context; a
/// plain-http proxy answers in the `http` context, but with 407, 403 or 5xx.
fn url_fault(log: &str) -> bool {
    let gone = log.lines().any(|line| {
        let server = line.starts_with("[http @") || line.starts_with("[https @");
        server && ["HTTP error 404", "HTTP error 410"].iter().any(|code| line.contains(code))
    });
    gone || last_line(log).contains("Invalid data found")
}

/// The temporary files `stage` made, which an interrupt removes: `exit` runs no `Drop`, and
/// `--max-kb` keeps several encodes at once. A file already committed or dropped is gone and
/// its removal fails without harm.
static STAGED: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// Removes every file registered in `STAGED`. Called on signal exit from `video::interrupted`
/// and `browser::interrupted`, where `std::process::exit` skips `Drop`.
pub(crate) fn remove_staged() {
    for staged in STAGED.lock().map(|mut staged| std::mem::take(&mut *staged)).unwrap_or_default() {
        let _ = fs::remove_file(staged);
    }
}

/// Removes `temp` and every staged file, and exits with 128 plus the signal kit caught.
fn interrupted(temp: Option<&Path>, signal: libc::c_int) -> ! {
    if let Some(temp) = temp {
        let _ = fs::remove_file(temp);
    }
    remove_staged();
    // After SIGHUP the terminal may be gone, and eprintln! would panic.
    let _ = writeln!(std::io::stderr(), "kit: interrupted");
    crate::journal::finish(128 + signal);
    std::process::exit(128 + signal);
}

/// Registers a temporary path in `STAGED` for the duration of a `video::run` call so that a
/// signal calling `interrupted` (which exits without running `Drop`) still removes it; removes
/// the entry from `STAGED` on `Drop` so normal runs never accumulate paths.
pub(crate) struct InterruptGuard(PathBuf);

impl InterruptGuard {
    pub(crate) fn new(path: &Path) -> InterruptGuard {
        let path = path.to_path_buf();
        if let Ok(mut all) = STAGED.lock() {
            all.push(path.clone());
        }
        InterruptGuard(path)
    }
}

impl Drop for InterruptGuard {
    fn drop(&mut self) {
        if let Ok(mut all) = STAGED.lock()
            && let Some(pos) = all.iter().rposition(|p| p == &self.0)
        {
            all.remove(pos);
        }
    }
}

/// Reads a child's pipe to its end on a thread of its own, so a full pipe cannot stall it.
fn drain(pipe: Option<impl Read + Send + 'static>) -> JoinHandle<Vec<u8>> {
    thread::spawn(move || pipe.map(read_all).unwrap_or_default())
}

fn read_all(mut pipe: impl Read) -> Vec<u8> {
    let mut bytes = Vec::new();
    let _ = pipe.read_to_end(&mut bytes);
    bytes
}

/// Runs ffmpeg with its output in a new temporary file, staged as `img::write_file` stages
/// one but given the old file's permissions only after ffmpeg wrote it, then renames that over
/// `out`, so a failed encode, or one that wrote nothing, leaves the old file, and the new one
/// keeps its symlink and permissions. `input` goes to ffmpeg's stdin. Returns the size written.
pub(crate) fn write_with(
    ffmpeg: &Path,
    out: &Path,
    input: Option<Vec<u8>>,
    args: impl FnOnce(&mut Process),
) -> Result<u64> {
    let staged = stage(out)?;
    write_staged(ffmpeg, &staged, out, input, args)?;
    staged.commit()
}

/// The new file of kit's own `write_with` writes, so ffmpeg's -y cannot follow a symlink
/// planted at the name.
fn stage(out: &Path) -> Result<img::Staged> {
    let staged = img::stage(out, |_| Ok(()))?;
    if let Ok(mut all) = STAGED.lock() {
        all.push(staged.temp().to_path_buf());
    }
    Ok(staged)
}

/// The ffmpeg half of `write_with`, into a file staged for `out` and left to commit.
fn write_staged(
    ffmpeg: &Path,
    staged: &img::Staged,
    out: &Path,
    input: Option<Vec<u8>>,
    args: impl FnOnce(&mut Process),
) -> Result<()> {
    let mut command = Process::new(ffmpeg);
    command.args(["-hide_banner", "-nostdin", "-loglevel", "error", "-y"]);
    args(&mut command);
    run_fed(command.arg(url(staged.temp())), Some(staged.temp()), input)?;
    if fs::metadata(staged.temp())?.len() == 0 {
        bail!("ffmpeg wrote nothing for {}", out.display());
    }
    staged.keep_mode()
}

/// A local file's size and length from one ffprobe run, with no pass over its packets. A length
/// ffprobe does not find, as in a one-frame video, is 0 rather than an error.
pub(crate) fn quick_media(path: &Path) -> Result<Media> {
    media(path, None, true)
}

/// The first video stream, the length and the first audio stream, from ffprobe. A file that is
/// not a video exits with 2. `remote` is given for a URL, which only `look` takes. `quick` skips
/// the pass over the packets, as a URL always does.
fn media(path: &Path, remote: Option<&Remote>, quick: bool) -> Result<Media> {
    let ffprobe = program("ffprobe")?;
    let timeout = remote.map(|remote| remote.timeout);
    if timeout.is_none() && self::remote(path).is_some() {
        let message = "the command reads a local file; kit film look takes a URL";
        return Err(usage(format!("{}: {message}", path.display())));
    }
    if timeout.is_none() && !path.is_file() {
        return Err(usage(format!("{}: no such video", path.display())));
    }
    // A URL's warnings name the context of an HTTP error, which tells the server from the proxy.
    let level = if timeout.is_some() { "warning" } else { "error" };
    let probe = |args: &[&str]| {
        let mut command = Process::new(&ffprobe);
        command.args(["-v", level]).args(args);
        input(&mut command, path, remote)?;
        run(&mut command, None).map_err(|error| probe_error(path, remote.is_some(), error))
    };
    let output = probe(&[
        "-of",
        "json",
        "-show_entries",
        "format=duration,start_time:stream=codec_type,codec_name,width,height,pix_fmt,\
         color_range,color_space,color_primaries,color_transfer,avg_frame_rate,duration,\
         sample_rate,channels:stream_side_data=rotation:stream_tags=rotate",
    ])?;
    let json: Value = serde_json::from_slice(&output.stdout).context("reading ffprobe's report")?;
    let streams = json["streams"].as_array().map(Vec::as_slice).unwrap_or_default();
    let stream = |kind: &str| streams.iter().find(|stream| stream["codec_type"] == kind);
    let text = |value: &Value| value.as_str().unwrap_or("?").to_owned();
    let side = |value: &Value| value.as_u64().and_then(|side| u32::try_from(side).ok());
    let number = |value: &Value| value.as_str().and_then(|text| text.parse::<f64>().ok());
    let Some(video) = stream("video") else {
        return Err(usage(format!("{}: no video stream", path.display())));
    };
    let (Some(width), Some(height)) = (side(&video["width"]), side(&video["height"])) else {
        return Err(usage(format!("{}: the video stream has no size", path.display())));
    };
    // ffmpeg turns the frames it decodes by the stream's rotation: a phone's portrait video is
    // stored landscape with a rotation of 90 or -90.
    let rotation = video["side_data_list"]
        .as_array()
        .and_then(|list| list.iter().find_map(|data| data["rotation"].as_f64()))
        .or_else(|| number(&video["tags"]["rotate"]))
        .unwrap_or(0.0);
    let (width, height) = if (rotation / 90.0).round().rem_euclid(2.0) == 1.0 {
        (height, width)
    } else {
        (width, height)
    };
    let rate = text(&video["avg_frame_rate"]);
    let fps = rate
        .split_once('/')
        .and_then(|(frames, seconds)| {
            Some(frames.parse::<f64>().ok()? / seconds.parse::<f64>().ok()?)
        })
        .filter(|fps| fps.is_finite())
        .unwrap_or(0.0);
    let (last, duration, frames) = if timeout.is_some() || quick {
        // Reading every packet of a URL would fetch the whole video, so its length is the
        // stream's, or the container's, and its last frame starts one frame before that.
        let duration = number(&video["duration"])
            .or_else(|| number(&json["format"]["duration"]))
            .unwrap_or(0.0);
        (if fps > 0.0 { duration - 1.0 / fps } else { duration }, duration, 0)
    } else {
        // The video's own end and its last frame come from its packets, as the sound can run
        // longer than the picture and the container's duration is the longer of the two.
        let packets = probe(&[
            "-select_streams",
            "v:0",
            "-of",
            "csv=p=0",
            "-show_entries",
            "packet=pts_time,duration_time",
        ])?;
        let start = number(&json["format"]["start_time"]).unwrap_or(0.0);
        let mut count = 0usize;
        let mut last: Option<(f64, f64)> = None;
        for line in String::from_utf8_lossy(&packets.stdout).lines() {
            if line.trim().is_empty() {
                continue;
            }
            count += 1;
            let mut fields = line.split(',');
            let Some(pts) = fields.next().and_then(|s| s.trim().parse::<f64>().ok()) else {
                continue;
            };
            let span =
                fields.next().and_then(|span| span.trim().parse::<f64>().ok()).unwrap_or(0.0);
            let pair = (pts - start, span);
            if last.is_none_or(|cur| pair.0.total_cmp(&cur.0).is_gt()) {
                last = Some(pair);
            }
        }
        match last {
            Some((last, span)) => (last, last + span, count),
            None => {
                let duration = number(&json["format"]["duration"]).unwrap_or(0.0);
                (duration, duration, count)
            }
        }
    };
    if !quick && (!duration.is_finite() || duration <= 0.0) {
        return Err(usage(format!("{}: the video stream has no length", path.display())));
    }
    // Only `probe` prints the size, and it reads a file.
    let bytes = if timeout.is_some() { 0 } else { fs::metadata(path)?.len() };
    let audio = stream("audio").map(|audio| {
        let (codec, rate) = (text(&audio["codec_name"]), text(&audio["sample_rate"]));
        format!("{codec} {rate} Hz {} ch", audio["channels"])
    });
    Ok(Media {
        path: path.to_path_buf(),
        width,
        height,
        fps,
        duration,
        last,
        frames,
        codec: text(&video["codec_name"]),
        pix_fmt: text(&video["pix_fmt"]),
        color_range: video["color_range"].as_str().map(str::to_owned),
        bytes,
        audio,
        color: ["color_space", "color_primaries", "color_transfer"].map(|key| {
            video[key].as_str().filter(|tag| !tag.is_empty() && *tag != "unknown").map(Into::into)
        }),
    })
}

/// The spans a detect filter logged as `START value` and `END value`; one still open at the end
/// of the log lasts to `end`.
fn spans(log: &str, start: &str, stop: &str, end: f64) -> Vec<(f64, f64)> {
    let value = |line: &str, key: &str| {
        let rest = line[line.find(key)? + key.len()..].trim_start();
        rest.split_whitespace().next()?.parse::<f64>().ok()
    };
    let mut spans = Vec::new();
    let mut open = None;
    for line in log.lines() {
        if let Some(t) = value(line, start) {
            open = Some(t);
        }
        if let (Some(t), Some(from)) = (value(line, stop), open) {
            spans.push((from, t));
            open = None;
        }
    }
    spans.extend(open.map(|from| (from, end)));
    spans
}

/// Integrated loudness, loudness range and true peak from ebur128's summary.
fn loudness(log: &str) -> Option<[f64; 3]> {
    let summary = &log[log.rfind("Summary:")?..];
    let value = |key: &str| {
        let line = summary.lines().find_map(|line| line.trim().strip_prefix(key))?;
        line.split_whitespace().next()?.parse().ok()
    };
    Some([value("I:")?, value("LRA:")?, value("Peak:")?])
}

/// Counts the files under `sources`, hidden ones and `video` aside, and those changed after
/// `video`.
fn sources(video: &Path, sources: &[PathBuf]) -> Result<Sources> {
    let made = fs::metadata(video)?.modified()?;
    let mut found = Sources { files: 0, newer: 0, newest: None };
    let mut newest = None;
    let mut pending = sources.to_vec();
    while let Some(path) = pending.pop() {
        let meta = fs::metadata(&path)
            .map_err(|error| usage(format!("--sources {}: {error}", path.display())))?;
        if meta.is_dir() {
            for entry in
                fs::read_dir(&path).with_context(|| format!("reading {}", path.display()))?
            {
                let entry = entry?;
                let hidden = entry.file_name().to_string_lossy().starts_with('.');
                // A symlinked directory is not followed, so a link loop cannot run forever, and
                // a dangling symlink is no file.
                let link = entry.file_type()?.is_symlink();
                if !hidden && !(link && (entry.path().is_dir() || !entry.path().exists())) {
                    pending.push(entry.path());
                }
            }
            continue;
        }
        // A video rendered into a source directory is not its own source.
        if img::same_file(&path, video) {
            continue;
        }
        let changed = meta.modified()?;
        found.files += 1;
        found.newer += usize::from(changed > made);
        if newest.is_none_or(|time| changed > time) {
            newest = Some(changed);
            found.newest = Some(path);
        }
    }
    if found.files == 0 {
        return Err(usage("--sources names no files, so nothing shows the video is fresh"));
    }
    Ok(found)
}

/// The file name, or a URL's last path segment, without its extension, naming the default
/// outputs. A name of dots alone, such as `..` from `...`, would leave `film/`, so it is
/// `video`, as is an empty one.
fn stem(path: &Path, url: Option<&::url::Url>) -> String {
    let name = match url {
        Some(url) => {
            url.path_segments().and_then(|mut segments| segments.next_back().map(PathBuf::from))
        }
        None => Some(path.to_path_buf()),
    };
    let stem = name.as_deref().and_then(Path::file_stem).map(|stem| stem.to_string_lossy());
    match stem {
        Some(stem) if !stem.chars().all(|c| c == '.') => stem.into(),
        _ => "video".into(),
    }
}

/// PSNR thresholds (dB) for glitch detection and two-render verification:
/// - In a single video, frame `n + 1` is a glitch when `psnr(n, n + 1) < 45 dB` while
///   `psnr(n, n + 2) >= 50 dB` (a one-frame unpainted tile or alternating-tab flicker).
/// - Across two renders of the same film, clean takes stay above ~55 dB; frames under 45 dB differ.
pub(crate) const GLITCH_DIFF_DB: f64 = 45.0;
pub(crate) const GLITCH_MATCH_DB: f64 = 50.0;
pub(crate) const COMPARE_DIFF_DB: f64 = 45.0;

/// How many offending frames text output prints in full before summarizing the tail.
const VERIFY_LINES: usize = 20;
const SUMMARY_FRAMES: usize = 5;

#[derive(Debug, Clone, Serialize, PartialEq)]
pub(crate) struct Glitch {
    /// 0-based frame index of the glitched frame (`n + 1` where `n` matched `n + 2`).
    pub frame: usize,
    /// Timestamp in seconds (`frame / fps`), rounded to milliseconds.
    pub t: f64,
    /// `psnr_avg` between frame `frame - 1` and `frame` (dB).
    pub psnr: f64,
    /// `psnr_avg` between frame `frame - 1` and `frame + 1` (dB), or `None` when identical (`inf`).
    pub skip_psnr: Option<f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct SingleCheck {
    pub frames: usize,
    pub fps: f64,
    pub glitches: Vec<Glitch>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub(crate) struct FrameDiff {
    /// 0-based frame index that differed between the two videos.
    pub frame: usize,
    /// Timestamp in seconds (`frame / fps`), rounded to milliseconds.
    pub t: f64,
    /// `psnr_avg` between the two frames (dB).
    pub psnr: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PairCheck {
    pub frames: usize,
    pub other_frames: usize,
    pub compared: usize,
    pub fps: f64,
    /// Minimum finite `psnr_avg` across all compared frames (`None` when all frames are identical).
    pub min_psnr: Option<f64>,
    pub diffs: Vec<FrameDiff>,
}

impl SingleCheck {
    pub(crate) fn ok(&self) -> bool {
        self.glitches.is_empty()
    }

    /// One-line summary for `render` warnings and error messages when glitches were found.
    pub(crate) fn problem(&self) -> Option<String> {
        let count = self.glitches.len();
        if count == 0 {
            return None;
        }
        let shown: Vec<String> = self
            .glitches
            .iter()
            .take(SUMMARY_FRAMES)
            .map(|g| format!("#{} ({:.2}s, {:.1} dB)", g.frame, g.t, g.psnr))
            .collect();
        let more = count.saturating_sub(SUMMARY_FRAMES);
        let tail = if more > 0 { format!(" (+{more} more)") } else { String::new() };
        let noun = if count == 1 { "glitch frame" } else { "glitch frames" };
        Some(format!("{count} {noun}: {}{tail}", shown.join(", ")))
    }
}

impl PairCheck {
    pub(crate) fn ok(&self) -> bool {
        self.diffs.is_empty()
            && self.frames == self.other_frames
            && self.compared == self.frames.min(self.other_frames)
    }

    /// Concise verdict for `render --verify`: `Ok(note)` when clean, `Err(problem)` when differing.
    pub(crate) fn verdict(&self) -> Result<String, String> {
        if self.ok() {
            let floor = match self.min_psnr {
                Some(min) => format!("min PSNR {min:.1} dB"),
                None => "identical".to_owned(),
            };
            return Ok(format!("verified ({} frames, {floor})", self.compared));
        }
        let mut parts = Vec::new();
        if self.frames != self.other_frames {
            parts.push(format!("frame count differs ({} vs {})", self.frames, self.other_frames));
        }
        let expected = self.frames.min(self.other_frames);
        if self.compared != expected {
            parts.push(format!("compared {} of {expected} frames", self.compared));
        }
        if !self.diffs.is_empty() {
            let count = self.diffs.len();
            let shown: Vec<String> = self
                .diffs
                .iter()
                .take(SUMMARY_FRAMES)
                .map(|d| format!("#{} ({:.2}s, {:.1} dB)", d.frame, d.t, d.psnr))
                .collect();
            let more = count.saturating_sub(SUMMARY_FRAMES);
            let tail = if more > 0 { format!(" (+{more} more)") } else { String::new() };
            let verb = if count == 1 { "frame differs" } else { "frames differ" };
            parts.push(format!(
                "{count} of {} {verb} below {COMPARE_DIFF_DB:.0} dB: {}{tail}",
                self.compared,
                shown.join(", ")
            ));
        }
        Err(parts.join("; "))
    }
}

#[derive(Serialize)]
struct SingleReport<'a> {
    mode: &'static str,
    path: &'a Path,
    frames: usize,
    fps: f64,
    ok: bool,
    glitches: &'a [Glitch],
}

#[derive(Serialize)]
struct CompareReport<'a> {
    mode: &'static str,
    path: &'a Path,
    other: &'a Path,
    frames: usize,
    other_frames: usize,
    compared: usize,
    fps: f64,
    min_psnr: Option<f64>,
    ok: bool,
    diffs: &'a [FrameDiff],
}

/// Read-only verification of a finished video (`kit film verify VIDEO [OTHER]`).
/// With one file, flags single-frame glitches (`psnr(n, n+1) < 45 dB` while `psnr(n, n+2) >= 50 dB`).
/// With two files, compares them frame by frame and flags frames under 45 dB or differing lengths.
pub fn verify(ctx: &Ctx, args: VerifyArgs) -> Result<()> {
    let ffmpeg = program("ffmpeg")?;
    let first = media(&args.video, None, false)?;
    let Some(other_path) = args.other else {
        let (threads, slot) = slot::video(Duration::from_secs(args.timeout))?;
        let check = verify_single(&ffmpeg, &args.video, first.frames, first.fps, threads)?;
        drop(slot);
        if ctx.json {
            print_json(&SingleReport {
                mode: "single",
                path: &args.video,
                frames: check.frames,
                fps: check.fps,
                ok: check.ok(),
                glitches: &check.glitches,
            })?;
        } else {
            print_single_verify(&args.video, &check);
        }
        if let Some(problem) = check.problem() {
            bail!("{}: {problem}", args.video.display());
        }
        return Ok(());
    };
    let second = media(&other_path, None, false)?;
    if (first.width, first.height) != (second.width, second.height) {
        return Err(usage(format!(
            "{} is {}x{}, {} is {}x{}: both videos must have the same size",
            args.video.display(),
            first.width,
            first.height,
            other_path.display(),
            second.width,
            second.height
        )));
    }
    let (threads, slot) = slot::video(Duration::from_secs(args.timeout))?;
    let check = verify_pair(
        &ffmpeg,
        &args.video,
        &other_path,
        first.frames,
        second.frames,
        first.fps,
        threads,
    )?;
    drop(slot);
    if ctx.json {
        print_json(&CompareReport {
            mode: "compare",
            path: &args.video,
            other: &other_path,
            frames: check.frames,
            other_frames: check.other_frames,
            compared: check.compared,
            fps: check.fps,
            min_psnr: check.min_psnr,
            ok: check.ok(),
            diffs: &check.diffs,
        })?;
    } else {
        print_pair_verify(&args.video, &other_path, &check);
    }
    if let Err(problem) = check.verdict() {
        bail!("{problem}");
    }
    Ok(())
}

fn print_single_verify(path: &Path, check: &SingleCheck) {
    let shown = path.display();
    if check.ok() {
        let note = if check.frames < 3 { " (fewer than 3 frames)" } else { "" };
        println!("{shown} {} frames ok{note}", check.frames);
        return;
    }
    let noun = if check.glitches.len() == 1 { "glitch" } else { "glitches" };
    println!("{shown} {} frames, {} {noun}", check.frames, check.glitches.len());
    for g in check.glitches.iter().take(VERIFY_LINES) {
        let skip = match g.skip_psnr {
            Some(v) => format!("{v:.1} dB"),
            None => "inf".to_owned(),
        };
        println!(
            "frame {} ({:.2}s): psnr(n-1,n) {:.1} dB, psnr(n-1,n+1) {skip}",
            g.frame, g.t, g.psnr
        );
    }
    if check.glitches.len() > VERIFY_LINES {
        println!("... and {} more (use --json for all)", check.glitches.len() - VERIFY_LINES);
    }
}

fn print_pair_verify(a: &Path, b: &Path, check: &PairCheck) {
    let floor = match check.min_psnr {
        Some(min) => format!("min PSNR {min:.1} dB"),
        None => "identical".to_owned(),
    };
    if check.ok() {
        println!("{} vs {}: {} frames ok ({floor})", a.display(), b.display(), check.compared);
        return;
    }
    println!(
        "{} vs {}: {} compared, {} differ ({floor})",
        a.display(),
        b.display(),
        check.compared,
        check.diffs.len()
    );
    if check.frames != check.other_frames {
        println!("frame count differs: {} vs {}", check.frames, check.other_frames);
    }
    for d in check.diffs.iter().take(VERIFY_LINES) {
        println!("frame {} ({:.2}s): {:.1} dB", d.frame, d.t, d.psnr);
    }
    if check.diffs.len() > VERIFY_LINES {
        println!("... and {} more (use --json for all)", check.diffs.len() - VERIFY_LINES);
    }
}

/// Runs ffmpeg's `psnr` filter comparing frame `n` vs `n+1` and `n` vs `n+2` of `video`.
/// Videos shorter than 3 frames have no `n+2` pair and return cleanly with 0 glitches.
pub(crate) fn verify_single(
    ffmpeg: &Path,
    video: &Path,
    known_frames: usize,
    fps: f64,
    threads: usize,
) -> Result<SingleCheck> {
    if known_frames > 0 && known_frames < 3 {
        return Ok(SingleCheck { frames: known_frames, fps, glitches: Vec::new() });
    }
    let next = psnr_shift(ffmpeg, video, 1, threads)?;
    let frames = if known_frames > 0 { known_frames } else { next.len().saturating_add(1) };
    if next.len() < 2 {
        return Ok(SingleCheck { frames, fps, glitches: Vec::new() });
    }
    let skip = psnr_shift(ffmpeg, video, 2, threads)?;
    let glitches = detect_glitches(&next, &skip, fps);
    Ok(SingleCheck { frames, fps, glitches })
}

/// Runs ffmpeg's `psnr` filter comparing `a` and `b` frame by frame.
pub(crate) fn verify_pair(
    ffmpeg: &Path,
    a: &Path,
    b: &Path,
    frames: usize,
    other_frames: usize,
    fps: f64,
    threads: usize,
) -> Result<PairCheck> {
    let mut command = Process::new(ffmpeg);
    command.args(["-hide_banner", "-nostdin", "-loglevel", "error"]);
    limit_threads(&mut command, threads);
    command.arg("-i").arg(url(a));
    command.args(["-threads", &threads.to_string()]);
    command.arg("-i").arg(url(b));
    command.args([
        "-filter_complex",
        // Normalize both streams to a shared timebase (1/1) before assigning sequential frame
        // numbers as PTS so framesync pairs frame k with frame k even when the two containers
        // carry different stream timescales (e.g. 1/15360 vs 1/90000).
        "[0:v]settb=1/1,setpts=N[a];[1:v]settb=1/1,setpts=N[b];[a][b]psnr=eof_action=endall:stats_file=-",
        "-f",
        "null",
        "-",
    ]);
    let output = run(&mut command, None)?;
    let text = String::from_utf8_lossy(&output.stdout);
    let pairs = parse_psnr_stats(&text)?;
    let compared = pairs.len();
    let (min_psnr, diffs) = detect_diffs(&pairs, fps);
    let frames = if frames > 0 { frames } else { compared };
    let other_frames = if other_frames > 0 { other_frames } else { compared };
    Ok(PairCheck { frames, other_frames, compared, fps, min_psnr, diffs })
}

/// Runs ffmpeg's `psnr` filter comparing frame `n` with frame `n + shift` of `video`.
fn psnr_shift(
    ffmpeg: &Path,
    video: &Path,
    shift: usize,
    threads: usize,
) -> Result<Vec<(usize, f64)>> {
    let graph = format!(
        "[0:v]settb=1/1,setpts=N,split=2[a][b];\
         [b]trim=start_frame={shift},setpts=PTS-STARTPTS[b1];\
         [a]setpts=PTS-STARTPTS[a1];\
         [a1][b1]psnr=eof_action=endall:stats_file=-"
    );
    let mut command = Process::new(ffmpeg);
    command.args(["-hide_banner", "-nostdin", "-loglevel", "error"]);
    limit_threads(&mut command, threads);
    command.arg("-i").arg(url(video));
    command.args(["-filter_complex", &graph, "-f", "null", "-"]);
    let output = run(&mut command, None)?;
    let text = String::from_utf8_lossy(&output.stdout);
    parse_psnr_stats(&text)
}

/// Parses ffmpeg `psnr` `stats_file` lines (`n:<1-based> ... psnr_avg:<dB|inf>`).
fn parse_psnr_stats(text: &str) -> Result<Vec<(usize, f64)>> {
    let mut rows = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let mut frame_n = None;
        let mut psnr_avg = None;
        for token in line.split_whitespace() {
            if let Some(val) = token.strip_prefix("n:") {
                frame_n = val.parse::<usize>().ok().filter(|&n| n >= 1);
            } else if let Some(val) = token.strip_prefix("psnr_avg:") {
                let parsed = if val.eq_ignore_ascii_case("inf") {
                    Some(f64::INFINITY)
                } else {
                    val.parse::<f64>().ok().filter(|v| v.is_finite() && *v >= 0.0)
                };
                psnr_avg = parsed;
            }
        }
        match (frame_n, psnr_avg) {
            (Some(n), Some(psnr)) => rows.push((n, psnr)),
            _ => bail!("unexpected line from ffmpeg psnr filter"),
        }
    }
    Ok(rows)
}

/// Timestamp in seconds for 0-based `frame` at `fps`, rounded to milliseconds.
fn frame_time(frame: usize, fps: f64) -> f64 {
    if fps > 0.0 && fps.is_finite() {
        ((frame as f64 / fps) * 1000.0).round() / 1000.0
    } else {
        0.0
    }
}

/// Flags every frame `n + 1` (0-based, which equals 1-based `n` from ffmpeg) where
/// `psnr(n, n + 1) < GLITCH_DIFF_DB` while `psnr(n, n + 2) >= GLITCH_MATCH_DB`.
fn detect_glitches(next: &[(usize, f64)], skip: &[(usize, f64)], fps: f64) -> Vec<Glitch> {
    let next_map: std::collections::HashMap<usize, f64> = next.iter().copied().collect();
    let mut glitches = Vec::new();
    for &(n, skip_psnr) in skip {
        let Some(&next_psnr) = next_map.get(&n) else { continue };
        if next_psnr < GLITCH_DIFF_DB && skip_psnr >= GLITCH_MATCH_DB {
            // 1-based pair `n` compares 0-based frame `n - 1` against `n` (`next`) and `n + 1`
            // (`skip`), so the offending frame is 0-based index `n`.
            glitches.push(Glitch {
                frame: n,
                t: frame_time(n, fps),
                psnr: next_psnr,
                skip_psnr: skip_psnr.is_finite().then_some(skip_psnr),
            });
        }
    }
    glitches
}

/// Finds the minimum finite PSNR and every frame (0-based `n - 1`) under `COMPARE_DIFF_DB`.
fn detect_diffs(pairs: &[(usize, f64)], fps: f64) -> (Option<f64>, Vec<FrameDiff>) {
    let mut min_psnr: Option<f64> = None;
    let mut diffs = Vec::new();
    for &(n, psnr) in pairs {
        if psnr.is_finite() {
            min_psnr = Some(min_psnr.map_or(psnr, |cur| cur.min(psnr)));
        }
        if psnr < COMPARE_DIFF_DB {
            let frame = n.saturating_sub(1);
            diffs.push(FrameDiff { frame, t: frame_time(frame, fps), psnr });
        }
    }
    (min_psnr, diffs)
}

#[cfg(test)]
mod tests {
    use std::os::unix::process::ExitStatusExt;
    use std::process::ExitStatus;

    use super::*;

    /// ffmpeg exits with 255 after SIGTERM, which is no bad file (#93).
    #[test]
    fn bad_input_leaves_out_signals() {
        let failed = |status, log: &str| Failed {
            status: ExitStatus::from_raw(status),
            prefix: "ffmpeg failed".into(),
            message: String::new(),
            log: log.into(),
        };
        assert!(failed(1 << 8, "Invalid data").bad_input());
        assert!(failed(183 << 8, "Invalid data").bad_input());
        assert!(failed(255 << 8, "Operation not permitted").bad_input());
        assert!(!failed(255 << 8, "").bad_input());
        assert!(!failed(255 << 8, "Exiting normally, received signal 15.\n").bad_input());
        assert!(!failed(libc::SIGTERM, "").bad_input());
    }

    #[test]
    fn with_skipped_note_preserves_bug_usage_and_failed_journal() {
        let bug_err = with_skipped_note(crate::output::bug("invariant broken"), "1 JPEG skipped");
        assert!(bug_err.is::<crate::output::Bug>());
        assert_eq!(format!("{bug_err:#}"), "invariant broken (1 JPEG skipped)");

        let usage_err = with_skipped_note(usage("bad frame"), "1 JPEG skipped");
        assert!(crate::output::is_usage(&usage_err));
        assert_eq!(format!("{usage_err:#}"), "bad frame (1 JPEG skipped)");

        let failed: anyhow::Error = Failed {
            status: ExitStatus::from_raw(1 << 8),
            prefix: "ffmpeg failed (exit status: 1)".into(),
            message: "ffmpeg failed (exit status: 1): SECRET_PATH error".into(),
            log: "SECRET_PATH error\n".into(),
        }
        .into();
        let wrapped = with_skipped_note(failed, "1 JPEG skipped");
        assert!(wrapped.is::<crate::output::Foreign>());
        assert!(format!("{wrapped:#}").contains("SECRET_PATH error (1 JPEG skipped)"));
    }

    #[test]
    fn aspect_matches_accepts_even_rounding_and_rejects_distortion() {
        // Exact matches.
        assert!(aspect_matches((1920, 1080), (1280, 720)));
        assert!(aspect_matches((1920, 1080), (960, 540)));
        assert!(aspect_matches((804, 1748), (402, 874)));

        // Issue #413: 2268x1474 exact half is 1134x737 (odd); nearest even heights 738 and 736 pass.
        assert!(aspect_matches((2268, 1474), (1134, 738)));
        assert!(aspect_matches((2268, 1474), (1134, 736)));
        // Portrait equivalent: 1474x2268 exact half is 737x1134 -> 738x1134 and 736x1134 pass.
        assert!(aspect_matches((1474, 2268), (738, 1134)));
        assert!(aspect_matches((1474, 2268), (736, 1134)));
        // Other nearest-even downscale: 2268x1474 at width 1000 -> exact height 649.91 -> 650 passes.
        assert!(aspect_matches((2268, 1474), (1000, 650)));
        // Odd source frames rounded by 1 px to even profile.
        assert!(aspect_matches((1920, 1081), (1920, 1080)));

        // Reject off-by-more-than-rounding even when close in percent.
        assert!(!aspect_matches((2268, 1474), (1134, 740)));
        assert!(!aspect_matches((2268, 1474), (1134, 734)));
        assert!(!aspect_matches((2268, 1474), (1000, 648)));
        assert!(!aspect_matches((1920, 1080), (1280, 722)));
        assert!(!aspect_matches((1920, 1080), (1280, 718)));
        assert!(!aspect_matches((1920, 1080), (1282, 720)));
        assert!(!aspect_matches((1000, 1000), (500, 502)));

        // Reject real aspect distortions (16:9 -> 4:3, 16:9 -> 16:10, tiny 16:9 -> 1:1 / 2:1).
        assert!(!aspect_matches((1920, 1080), (1440, 1080)));
        assert!(!aspect_matches((1920, 1080), (1920, 1200)));
        assert!(!aspect_matches((2268, 1474), (1920, 1080)));
        assert!(!aspect_matches((1920, 1080), (2, 2)));
        assert!(!aspect_matches((1920, 1080), (4, 2)));
        assert!(!aspect_matches((1920, 1080), (16, 10)));
    }

    #[test]
    fn psnr_parsing_and_detection_unit() {
        let stats = "\
n:1 mse_avg:0.00 mse_y:0.00 psnr_avg:inf psnr_y:inf\n\
n:2 mse_avg:0.01 mse_y:0.01 psnr_avg:68.12 psnr_y:68.12\n\
n:3 mse_avg:850.00 mse_y:850.00 psnr_avg:18.84 psnr_y:18.84\n\
";
        let rows = parse_psnr_stats(stats).unwrap();
        assert_eq!(rows.len(), 3);
        assert!(rows[0].1.is_infinite());
        assert!((rows[1].1 - 68.12).abs() < 1e-9);
        assert!((rows[2].1 - 18.84).abs() < 1e-9);

        assert!(parse_psnr_stats("").unwrap().is_empty());
        assert!(parse_psnr_stats("n:1 psnr_avg:nan").is_err());
        assert!(parse_psnr_stats("garbage line").is_err());

        // Single-frame glitch at 0-based frame 2:
        // frames = [A, A, GLITCH, A, A]
        // next: n=1 (0,1)=inf, n=2 (1,2)=20.0, n=3 (2,3)=20.0, n=4 (3,4)=inf
        // skip: n=1 (0,2)=20.0, n=2 (1,3)=inf, n=3 (2,4)=20.0
        let next = vec![(1, f64::INFINITY), (2, 20.0), (3, 20.0), (4, f64::INFINITY)];
        let skip = vec![(1, 20.0), (2, f64::INFINITY), (3, 20.0)];
        let glitches = detect_glitches(&next, &skip, 30.0);
        assert_eq!(glitches.len(), 1);
        assert_eq!(glitches[0].frame, 2);
        assert_eq!(glitches[0].t, 0.067);
        assert_eq!(glitches[0].psnr, 20.0);
        assert_eq!(glitches[0].skip_psnr, None);

        // Hard scene cut [A, A, B, B]: n=2 has next=15.0, skip=15.0 -> NOT a glitch.
        let cut_next = vec![(1, f64::INFINITY), (2, 15.0), (3, f64::INFINITY)];
        let cut_skip = vec![(1, 15.0), (2, 15.0)];
        assert!(detect_glitches(&cut_next, &cut_skip, 30.0).is_empty());

        // Alternating frames [A, B, A, B, A]: flags frames 1, 2, 3.
        let alt_next = vec![(1, 30.0), (2, 30.0), (3, 30.0), (4, 30.0)];
        let alt_skip = vec![(1, 60.0), (2, 60.0), (3, 60.0)];
        let alt = detect_glitches(&alt_next, &alt_skip, 30.0);
        assert_eq!(alt.iter().map(|g| g.frame).collect::<Vec<_>>(), vec![1, 2, 3]);

        // Two-file diff detection: 1-based n=3 is 0-based frame 2.
        let (min_psnr, diffs) = detect_diffs(&rows, 30.0);
        assert_eq!(min_psnr, Some(18.84));
        assert_eq!(diffs.len(), 1);
        assert_eq!(diffs[0].frame, 2);
        assert_eq!(diffs[0].psnr, 18.84);

        // Identical files -> min_psnr is None, diffs empty.
        let (min_id, diffs_id) = detect_diffs(&[(1, f64::INFINITY), (2, f64::INFINITY)], 30.0);
        assert_eq!(min_id, None);
        assert!(diffs_id.is_empty());

        // Truncated comparison (`compared < min(frames, other_frames)`) must not pass silently.
        let truncated = PairCheck {
            frames: 15,
            other_frames: 15,
            compared: 3,
            fps: 30.0,
            min_psnr: None,
            diffs: Vec::new(),
        };
        assert!(!truncated.ok());
        assert_eq!(truncated.verdict().unwrap_err(), "compared 3 of 15 frames");
    }

    #[test]
    fn interrupt_guard_registers_and_unregisters_staged_path() {
        let path = PathBuf::from("/tmp/kit-interrupt-guard-test.tmp");
        {
            let _guard = InterruptGuard::new(&path);
            assert!(STAGED.lock().unwrap().iter().any(|p| p == &path));
        }
        assert!(!STAGED.lock().unwrap().iter().any(|p| p == &path));
    }

    #[test]
    fn ffmpeg_psnr_and_odd_half_height_web_integration() {
        let (Some(ffmpeg), Some(ffprobe)) = (tools::on_path("ffmpeg"), tools::on_path("ffprobe"))
        else {
            eprintln!("skipped: no ffmpeg or ffprobe on PATH");
            return;
        };

        let dir = std::env::temp_dir().join(format!("kit-film-video-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let make = |name: &str, filter: &str, frames: u32, size: &str| -> PathBuf {
            let path = dir.join(name);
            let mut cmd = Process::new(&ffmpeg);
            cmd.args(["-hide_banner", "-nostdin", "-loglevel", "error", "-y"]);
            cmd.args(["-f", "lavfi", "-i", &format!("color=c=0x224466:s={size}:r=30:d=1")]);
            if !filter.is_empty() {
                cmd.args(["-vf", filter]);
            }
            cmd.args([
                "-frames:v",
                &frames.to_string(),
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
                "-f",
                "mp4",
            ])
            .arg(url(&path));
            run(&mut cmd, None).unwrap();
            path
        };

        // 1. Clean 10-frame video -> 0 glitches.
        let clean = make("clean.mp4", "", 10, "160x120");
        let check = verify_single(&ffmpeg, &clean, 10, 30.0, 1).unwrap();
        assert!(check.ok(), "{check:?}");

        // 2. Single-frame glitch on 0-based frame 4 -> flagged at frame 4.
        let glitch = make(
            "glitch.mp4",
            "drawbox=x=20:y=20:w=80:h=60:color=red:t=fill:enable='eq(n,4)'",
            10,
            "160x120",
        );
        let check = verify_single(&ffmpeg, &glitch, 10, 30.0, 1).unwrap();
        assert_eq!(check.glitches.len(), 1, "{check:?}");
        assert_eq!(check.glitches[0].frame, 4);
        assert!(check.glitches[0].psnr < GLITCH_DIFF_DB);

        // 3. Short 2-frame video -> handled cleanly with 0 glitches.
        let short = make("short.mp4", "", 2, "160x120");
        let check = verify_single(&ffmpeg, &short, 2, 30.0, 1).unwrap();
        assert!(check.ok(), "{check:?}");
        assert_eq!(check.frames, 2);

        // 4. Two-file comparison: clean vs clean (ok), clean vs glitch (flags frame 4).
        let same = verify_pair(&ffmpeg, &clean, &clean, 10, 10, 30.0, 1).unwrap();
        assert!(same.ok(), "{same:?}");
        assert_eq!(same.min_psnr, None);

        let diff = verify_pair(&ffmpeg, &clean, &glitch, 10, 10, 30.0, 1).unwrap();
        assert!(!diff.ok());
        assert_eq!(diff.diffs.len(), 1, "{diff:?}");
        assert_eq!(diff.diffs[0].frame, 4);

        // 4b. Two-file comparison with different stream timescales (1/15360 vs 1/90000) on an
        //     animated stream must align all 15 frames rather than truncating or misaligning.
        let make_timescale = |name: &str, timescale: u32| -> PathBuf {
            let path = dir.join(name);
            let mut cmd = Process::new(&ffmpeg);
            cmd.args(["-hide_banner", "-nostdin", "-loglevel", "error", "-y"]);
            cmd.args(["-f", "lavfi", "-i", "testsrc2=s=160x120:r=30:d=1"]);
            cmd.args([
                "-frames:v",
                "15",
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
                "-video_track_timescale",
                &timescale.to_string(),
                "-f",
                "mp4",
            ])
            .arg(url(&path));
            run(&mut cmd, None).unwrap();
            path
        };
        let ts_15360 = make_timescale("ts-15360.mp4", 15_360);
        let ts_90000 = make_timescale("ts-90000.mp4", 90_000);
        let ts_check = verify_pair(&ffmpeg, &ts_15360, &ts_90000, 15, 15, 30.0, 1).unwrap();
        assert!(ts_check.ok(), "{ts_check:?}");
        assert_eq!(ts_check.compared, 15, "{ts_check:?}");
        assert!(ts_check.diffs.is_empty(), "{ts_check:?}");

        // 5. #413 real ffmpeg encode: source 228x146 (exact half 114x73 is odd) -> --size 114x74
        //    with setsar=1 produces 114x74 and SAR 1:1.
        let odd_half = make("odd-half.mp4", "", 6, "228x146");
        let scaled = dir.join("odd-half-114x74.mp4");
        let ctx = Ctx { json: false, project: None, start: dir.clone() };
        web(
            &ctx,
            WebArgs {
                input: odd_half,
                profile: None,
                size: Some((114, 74)),
                crf: Some(26),
                max_kb: None,
                fps: None,
                bg: None,
                looped: false,
                poster: None,
                poster_out: None,
                out: Some(scaled.clone()),
                timeout: 60,
            },
        )
        .unwrap();
        let probe_out = Process::new(&ffprobe)
            .args([
                "-v",
                "error",
                "-select_streams",
                "v:0",
                "-show_entries",
                "stream=width,height,sample_aspect_ratio",
                "-of",
                "csv=p=0",
            ])
            .arg(url(&scaled))
            .output()
            .unwrap();
        assert!(probe_out.status.success());
        let line = String::from_utf8_lossy(&probe_out.stdout);
        assert_eq!(line.trim(), "114,74,1:1");

        let _ = fs::remove_dir_all(&dir);
    }
}
