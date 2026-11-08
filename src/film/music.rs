//! `kit film music`: a track's tempo, its drop and the drums' beat offset, the `bpm`,
//! `trackDrop` and `offset` of a film.json `music` entry. polyshop agents measured them with
//! ~2,700 lines of scratch Python; this is the method of its `pool_measure.py`, which finds the
//! drop and the tempo itself instead of starting from a scout's guess.
//!
//! The track is decoded to mono at 22,050 Hz. Two curves come from it: the power of the whole
//! mix and of the low band (under 150 Hz) in 20 ms windows, and an onset curve (the rise of a
//! log spectrum in 24 bands, 2.9 ms steps) whose peaks are the hits.

use std::f64::consts::PI;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::process::{ChildStdout, Command as Process};

use anyhow::{Result, anyhow};
use serde::Serialize;

use super::video::{Failed, program, run_read};
use crate::output::{Fail, print_json, usage};
use crate::{Ctx, tools};

#[derive(clap::Args)]
pub struct Args {
    /// Audio files: M4A, MP3, WAV or anything else ffmpeg reads.
    #[arg(required = true)]
    audio: Vec<PathBuf>,
    /// Measure the drop candidate nearest this second instead of the strongest one; with none
    /// within 1 s, the low band's rise nearest it.
    #[arg(long, value_name = "SECONDS")]
    near: Option<f64>,
}

const SR: usize = 22_050;
/// Level curves: a 20 ms power mean every 32 samples (1.45 ms).
const HOP: usize = 32;
const FPS: f64 = SR as f64 / HOP as f64;
/// Onset curve: a 23 ms window every 64 samples (2.9 ms).
const N_FFT: usize = 512;
const FHOP: usize = 64;
const EFPS: f64 = SR as f64 / FHOP as f64;
const BANDS: usize = 24;
/// The onset curve compares each spectrum with the one this many steps before.
const FLUX_LAG: usize = 3;
/// The slam counts as a beat of the grid within this many seconds of one.
const SNAP: f64 = 0.045;
/// Tempos are searched in one octave: the trap, phonk and drill of the pool run 96 to 175.
const SLOWEST: f64 = 88.0;
const FASTEST: f64 = 176.0;
/// How many other drop candidates a line names.
const OTHERS: usize = 3;
/// The lowest onset peak that counts as a hit for the tempo: drums after a drop peak in the
/// tens, the flicker of a steady tone near 0.1.
const HIT: f32 = 1.0;
/// A hit lies at most this many dB under the mix's median over the beats: drums land on the
/// music's level, while the onset peaks of a pad beating between two tones lie in its nulls,
/// 16 dB and more under it.
const DIP: f64 = 10.0;

/// One file's measurement.
#[derive(Serialize)]
struct Report {
    path: PathBuf,
    duration: f64,
    /// Beats per minute after the drop; None when under 5 s follow it or under 8 of the beats
    /// in them, half of fewer than 16, have a hit (`Track::hit_beats`).
    bpm: Option<f64>,
    /// Seconds in the file where the drop hits, a beat of the grid unless `offset` is over 0.
    drop: f64,
    /// Seconds from the drop to the drums' next beat when the slam is off their grid.
    offset: f64,
    /// Power of the 2 s after the drop over the 2 s before, low band and whole mix, in dB.
    low_db: Option<f64>,
    mix_db: Option<f64>,
    /// The next strongest drops, for `--near`.
    others: Vec<Candidate>,
}

#[derive(Serialize)]
struct Candidate {
    drop: f64,
    low_db: Option<f64>,
    mix_db: Option<f64>,
}

pub fn measure(ctx: &Ctx, args: Args) -> Result<()> {
    if let Some(path) = args.audio.iter().find(|path| !path.is_file()) {
        return Err(usage(format!("{}: no such file", path.display())));
    }
    if args.near.is_some_and(|t| !(t >= 0.0 && t.is_finite())) {
        return Err(usage("--near must be a second in the track"));
    }
    let ffmpeg = program("ffmpeg")?;
    // Every file is measured: one that fails is reported and the run goes on to the next.
    let several = args.audio.len() > 1;
    let mut entries = Vec::new();
    let mut failures = Vec::new();
    for path in &args.audio {
        let report = decode(&ffmpeg, path).and_then(|samples| {
            let track = Track::new(samples);
            track.report(path, args.near)
        });
        match report {
            Ok(report) => {
                if !ctx.json {
                    println!("{}", line(&report));
                }
                entries.push(Entry::Measured(report));
            }
            Err(error) => {
                if several && !ctx.json {
                    eprintln!("kit: {error:#}");
                }
                entries.push(Entry::Failed { path: path.clone(), error: format!("{error:#}") });
                failures.push(error);
            }
        }
    }
    if ctx.json {
        print_json(&entries)?;
    }
    // The worst exit code: 2 when a file the arguments name cannot be measured, else 1.
    let bad_file =
        |error: &anyhow::Error| matches!(error.downcast_ref::<Fail>(), Some(Fail::Usage(_)));
    let usage_failed = failures.iter().any(bad_file);
    match failures.len() {
        0 => Ok(()),
        1 if !several => Err(failures.remove(0)),
        failed => {
            let message = format!("{failed} of {} files failed", args.audio.len());
            Err(if usage_failed { usage(message) } else { anyhow!(message) })
        }
    }
}

/// A file's line in `--json`: its measurement, or why it has none.
#[derive(Serialize)]
#[serde(untagged)]
enum Entry {
    Measured(Report),
    Failed { path: PathBuf, error: String },
}

fn line(report: &Report) -> String {
    let bpm = report.bpm.map_or("no tempo".into(), |bpm| format!("bpm {bpm}"));
    let mut line = format!(
        "{} {bpm}, drop {:.2} s ({}), offset {:.2} s",
        report.path.display(),
        report.drop,
        jumps(report.low_db, report.mix_db),
        report.offset
    );
    if !report.others.is_empty() {
        let others: Vec<String> = report
            .others
            .iter()
            .map(|other| format!("{:.2} s ({})", other.drop, jumps(other.low_db, other.mix_db)))
            .collect();
        line.push_str("; also ");
        line.push_str(&others.join(", "));
    }
    line
}

fn jumps(low: Option<f64>, mix: Option<f64>) -> String {
    match (low, mix) {
        (Some(low), Some(mix)) => format!("low {low:+.1} dB, mix {mix:+.1} dB"),
        _ => "at the start".into(),
    }
}

/// The file as mono samples at `SR`. A file ffmpeg exits with an error on, or one under 8 s, is
/// a bad argument; ffmpeg failing to start or stopped by a signal is not.
fn decode(ffmpeg: &Path, path: &Path) -> Result<Vec<f32>> {
    let mut command = Process::new(ffmpeg);
    command
        .args(["-hide_banner", "-nostdin", "-loglevel", "error", "-i"])
        .arg(tools::ffmpeg_url(path));
    command.args(["-vn", "-ac", "1", "-ar", &SR.to_string(), "-f", "f32le", "-"]);
    // The samples are made as ffmpeg writes them: a long track is never held twice, as bytes too.
    // A 64 KB block at a time; the bytes of a sample split between blocks wait for the next.
    let read = |mut pipe: ChildStdout| {
        let (mut samples, mut block, mut kept) = (Vec::new(), vec![0; 1 << 16], 0);
        loop {
            let end = match pipe.read(&mut block[kept..]) {
                Ok(0) => return Ok(samples),
                Ok(n) => kept + n,
                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            };
            let (whole, rest) = block[..end].as_chunks::<4>();
            samples.extend(whole.iter().map(|&bytes| f32::from_le_bytes(bytes)));
            kept = rest.len();
            block.copy_within(end - kept..end, 0);
        }
    };
    let samples = match run_read(&mut command, read) {
        Ok(samples) => samples,
        Err(error) => {
            let exited = error.downcast_ref::<Failed>().is_some_and(Failed::bad_input);
            let error = format!("{}: {error:#}", path.display());
            return Err(if exited { usage(error) } else { anyhow!(error) });
        }
    };
    if samples.len() < 8 * SR {
        return Err(usage(format!("{}: under 8 s of audio", path.display())));
    }
    Ok(samples)
}

struct Track {
    duration: f64,
    /// Power in dB every `HOP` samples: the low band and the whole mix.
    low: Vec<f64>,
    mix: Vec<f64>,
    /// The mix's 95th percentile level, for telling a loud passage from a quiet one.
    loud: f64,
    /// The onset curve's maximum over ±2 steps, and its peaks (seconds, heights).
    onsets_max: Vec<f32>,
    peaks: Vec<(f64, f32)>,
}

impl Track {
    /// The samples become the low band once the mix's curves are taken: no curve keeps a
    /// full-length copy of the track.
    fn new(mut samples: Vec<f32>) -> Track {
        let duration = samples.len() as f64 / SR as f64;
        let mix: Vec<f64> = power(&samples).into_iter().map(db).collect();
        let loud = percentile(&mix, 95.0);
        let onsets = flux(&samples);
        low_pass(&mut samples, 150.0);
        let low: Vec<f64> = power(&samples).into_iter().map(db).collect();
        drop(samples);
        let onsets_max = (0..onsets.len())
            .map(|i| {
                let window = &onsets[i.saturating_sub(2)..(i + 3).min(onsets.len())];
                window.iter().copied().fold(0.0, f32::max)
            })
            .collect();
        let peaks = peaks(&onsets);
        Track { duration, low, mix, loud, onsets_max, peaks }
    }

    fn report(&self, path: &Path, near: Option<f64>) -> Result<Report> {
        if let Some(t) = near.filter(|&t| t >= self.duration) {
            let path = path.display();
            return Err(usage(format!(
                "{path}: --near {t}: the track ends at {:.2} s",
                self.duration
            )));
        }
        // Digital silence is -120 dB here and 16-bit dither about -100: no drop to measure.
        if self.loud < -90.0 {
            return Err(usage(format!("{}: silent", path.display())));
        }
        let candidates = self.scan();
        let nearest = |t: f64| {
            let distance = |i: usize| (candidates[i] - t).abs();
            (0..candidates.len()).min_by(|&a, &b| distance(a).total_cmp(&distance(b)))
        };
        // --near takes the candidate nearest T; with none within 1 s, the rise nearest T.
        let (chosen, approx) = match near {
            None => (Some(0), candidates[0]),
            Some(t) => match nearest(t).filter(|&i| (candidates[i] - t).abs() <= 1.0) {
                Some(i) => (Some(i), candidates[i]),
                None => (None, t),
            },
        };
        let slam = self.hit(approx);
        let (bpm, drop, offset) = match self.grid(slam) {
            Some(grid) => (Some(grid.bpm), grid.drop, grid.offset),
            None => (None, slam, 0.0),
        };
        let (low_db, mix_db) = self.jumps(drop);
        let others = (0..candidates.len())
            .filter(|&i| Some(i) != chosen)
            .take(OTHERS)
            .map(|i| {
                let drop = self.hit(candidates[i]);
                let (low_db, mix_db) = self.jumps(drop);
                Candidate { drop: round(drop, 3), low_db, mix_db }
            })
            .collect();
        Ok(Report {
            path: path.to_path_buf(),
            duration: round(self.duration, 3),
            bpm,
            drop: round(drop, 3),
            offset: round(offset, 3),
            low_db,
            mix_db,
            others,
        })
    }

    /// Where the track jumps up, strongest first: 3 s after against 3 s before in 0.1 s steps,
    /// the low band's rise (at most 40 dB) plus twice the mix's, where the 3 s after are loud.
    /// The first is the strongest; the others score 12 or more and lie 4 s apart.
    fn scan(&self) -> Vec<f64> {
        let sums = |levels: &[f64]| {
            let mut sums = vec![0.0];
            let mut total = 0.0;
            for level in levels {
                total += 10f64.powf(level / 10.0);
                sums.push(total);
            }
            sums
        };
        let (low, mix) = (sums(&self.low), sums(&self.mix));
        let w = (3.0 * FPS) as usize;
        let mean =
            |sums: &[f64], from: usize, to: usize| db((sums[to] - sums[from]) / (to - from) as f64);
        let mut scored = Vec::new();
        // From 1 s in, against what there is before: a film may start on a drop at 1.5 s.
        let mut t: f64 = 1.0;
        while t < self.duration - 3.0 {
            let i = (t * FPS) as usize;
            if i + w >= low.len() {
                break;
            }
            let before = i.saturating_sub(w);
            let after = mean(&mix, i, i + w);
            let low_jump = mean(&low, i, i + w) - mean(&low, before, i);
            let mix_jump = after - mean(&mix, before, i);
            // The 3 s after must be loud. A mix 50 dB under that before is the file starting.
            let score = if after - self.loud > -9.0 && mean(&mix, before, i) - self.loud > -50.0 {
                low_jump.min(40.0) + 2.0 * mix_jump
            } else {
                -99.0
            };
            scored.push((t, score));
            t += 0.1;
        }
        scored.sort_by(|a, b| b.1.total_cmp(&a.1));
        let mut picked: Vec<f64> = Vec::new();
        for (t, score) in scored {
            if !picked.is_empty() && score < 12.0 {
                break;
            }
            if picked.iter().all(|p| (p - t).abs() > 4.0) {
                picked.push(t);
            }
        }
        if picked.is_empty() {
            picked.push(0.0);
        }
        picked
    }

    /// The slam near `approx`: the rise within 1 s of it, else `approx` itself, moved onto
    /// the strongest onset within 80 ms.
    fn hit(&self, approx: f64) -> f64 {
        self.rise(approx).unwrap_or_else(|| self.onset(approx))
    }

    /// The rise of the low band nearest `approx` within 1 s: where it first comes within 6 dB
    /// of its level in the 2 s after (else halfway from its level in the 2 s before), moved
    /// onto the strongest onset within 80 ms.
    fn rise(&self, approx: f64) -> Option<f64> {
        let at = |t: f64| ((t * FPS).max(0.0) as usize).min(self.low.len());
        let pre = median(&self.low[at(approx - 2.0)..at(approx - 0.3)]);
        let post = median(&self.low[at(approx + 0.3)..at(approx + 2.0)]);
        let (i0, lo, hi) = (at(approx), at(approx - 1.0), at(approx + 1.0));
        let rise = |level: f64| {
            (lo.max(1)..hi)
                .filter(|&i| self.low[i] >= level && self.low[i - 1] < level)
                .min_by_key(|&i| i.abs_diff(i0))
        };
        let arrival = rise(post - 6.0).or_else(|| rise((pre + post) / 2.0))?;
        Some(self.onset(arrival as f64 / FPS))
    }

    /// The strongest onset within 80 ms of `t`, else `t`.
    fn onset(&self, t: f64) -> f64 {
        self.strongest(t - 0.08, t + 0.08).map_or(t, |peak| peak.0)
    }

    /// The highest onset peak between `from` and `to`: seconds, height.
    fn strongest(&self, from: f64, to: f64) -> Option<(f64, f32)> {
        self.peaks_in(from, to).iter().max_by(|a, b| a.1.total_cmp(&b.1)).copied()
    }

    fn peaks_in(&self, from: f64, to: f64) -> &[(f64, f32)] {
        let start = self.peaks.partition_point(|peak| peak.0 <= from);
        let end = self.peaks.partition_point(|peak| peak.0 < to);
        &self.peaks[start..end.max(start)]
    }

    /// The beat grid after the slam and the drop on it.
    fn grid(&self, slam: f64) -> Option<Grid> {
        let span_long = (self.duration - slam - 1.0).min(40.0);
        if span_long < 4.0 {
            return None;
        }
        let span = span_long.min(16.0);
        let searched = self.fit(slam, span_long)?;
        let (phase, _) = self.phases(slam, searched, span, 0.001);
        let mut first = slam + phase;
        let mut beat = 60.0 / searched;
        // A line counts when within 0.3 BPM of the searched tempo, 0.3 × 40 / span when the
        // search spans under 40 s and is coarser: over 5 s it was 0.3 BPM off a 120 track. Both
        // lines below take this tolerance, so they are judged alike.
        let tolerance = 0.3 * (40.0 / span_long).max(1.0);
        let close = |line: &Line| (60.0 / line.beat - searched).abs() <= tolerance;
        if let Some(line) = self.line(first, beat, span_long, 0.03, true).filter(close) {
            (first, beat) = (line.first, line.beat);
        }
        // A tempo needs hits on several beats, 8 or half the beats of a short span: a steady
        // tone with one onset has one.
        let beats = (span_long / beat) as usize + 1;
        if self.hit_beats(first, beat, beats) < beats.div_ceil(2).min(8) {
            return None;
        }
        // The same line over up to 120 s: a steady track gives its tempo to about 0.01 BPM. It
        // must count as the line above does, or the tempo differs from the grid of the drop and
        // the offset.
        let span_x = (self.duration - first - 1.0).min(120.0);
        let tempo = self.line(first, beat, span_x, 0.03, true).filter(close);
        let tempo = tempo.map_or(beat, |line| line.beat);
        let mut bpm = round(60.0 / tempo, 2);
        if (bpm - bpm.round()).abs() <= 0.03 {
            bpm = bpm.round();
        }
        let near = first + ((slam - first) / beat).round() * beat;
        if (slam - near).abs() <= SNAP {
            return Some(Grid { bpm, drop: near, offset: 0.0 });
        }
        // Off the grid: the beats are counted from the slam, lined up on the hits near
        // slam + n beats, and the offset is the drums' next beat.
        let drop = self
            .line(slam, beat, span_long, 0.02, false)
            .map(|line| line.first)
            .filter(|first| (first - slam).abs() <= 0.02)
            .unwrap_or(slam);
        Some(Grid { bpm, drop, offset: (near - drop).rem_euclid(beat) })
    }

    /// The tempo whose grid, at its best phase, collects the most onset strength over `span`
    /// seconds from `t0`: 0.05 BPM steps over the octave, then 0.01 BPM steps. None when no
    /// grid collects any: the span has no hits.
    fn fit(&self, t0: f64, span: f64) -> Option<f64> {
        let tempos: Vec<(f64, f32)> = (0..)
            .map(|i| SLOWEST + 0.05 * f64::from(i))
            .take_while(|&bpm| bpm <= FASTEST)
            .map(|bpm| (bpm, self.phases(t0, bpm, span, 0.003).1))
            .collect();
        let top = |range: std::ops::RangeInclusive<f64>| {
            tempos
                .iter()
                .filter(|tempo| range.contains(&tempo.0))
                .max_by(|a, b| a.1.total_cmp(&b.1))
                .copied()
        };
        let (mut coarse, score) = top(SLOWEST..=FASTEST).filter(|tempo| tempo.1 > 0.0)?;
        // Trap's kicks on dotted beats make a grid at 2/3 of the tempo nearly as strong as the
        // real one. Of two tempos 3:2 apart the faster wins when it scores 75 % of the other:
        // on the pool the real tempo scored 85 to 98 %, the 3:2 tempo of a slow track at most 56.
        if let Some(faster) = top(coarse * 1.485..=coarse * 1.515).filter(|t| t.1 >= 0.75 * score) {
            coarse = faster.0;
        }
        (-8..=8)
            .map(|i| coarse + 0.01 * f64::from(i))
            .map(|bpm| (bpm, self.phases(t0, bpm, span, 0.001).1))
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .map(|best| best.0)
    }

    /// How many of `beats` beats from `first` have a hit: an onset peak within 30 ms, at least
    /// `HIT` high and a tenth of the 75th percentile of the onset peaks over the beats, which a
    /// slam far above the drums does not move, where the mix is at most `DIP` under its median
    /// over the beats.
    fn hit_beats(&self, first: f64, beat: f64, beats: usize) -> usize {
        let last = first + (beats - 1) as f64 * beat;
        let heights: Vec<f64> =
            self.peaks_in(first - 0.03, last + 0.03).iter().map(|peak| f64::from(peak.1)).collect();
        let floor = (0.1 * percentile(&heights, 75.0)).max(f64::from(HIT));
        let at = |t: f64| ((t * FPS).max(0.0) as usize).min(self.mix.len() - 1);
        let level = median(&self.mix[at(first)..=at(last)]) - DIP;
        (0..beats)
            .map(|n| first + n as f64 * beat)
            .filter_map(|g| self.strongest(g - 0.03, g + 0.03))
            .filter(|peak| f64::from(peak.1) >= floor && self.mix[at(peak.0)] >= level)
            .count()
    }

    /// The best phase (seconds from `t0`, within half a beat) of a `bpm` grid and its mean
    /// onset strength over `span` seconds.
    fn phases(&self, t0: f64, bpm: f64, span: f64, step: f64) -> (f64, f32) {
        let beat = 60.0 / bpm;
        let beats = (span / beat) as usize + 1;
        let last = self.onsets_max.len() - 1;
        let mut best: (f64, f32) = (0.0, f32::MIN);
        let mut phase = -beat / 2.0;
        while phase < beat / 2.0 {
            let total: f32 = (0..beats)
                .map(|n| {
                    let t = t0 + phase + n as f64 * beat;
                    self.onsets_max[((t * EFPS).round().max(0.0) as usize).min(last)]
                })
                .sum();
            let score = total / beats as f32;
            // Ties go to the phase nearest the slam.
            if score > best.1 || (score == best.1 && phase.abs() < best.0.abs()) {
                best = (phase, score);
            }
            phase += step;
        }
        best
    }

    /// A least-squares line through the strongest onset peak within `tol` of each beat of
    /// `first + n × beat` over `span` seconds, weighted by the peaks' heights, dropping weak
    /// peaks and outliers. `free` fits the tempo too; otherwise only the first beat moves.
    /// None when under 8 beats have a peak on the first pass or under 40 % of them are used; a
    /// later pass that finds fewer than 8 keeps the fit before it.
    fn line(&self, first: f64, beat: f64, span: f64, tol: f64, free: bool) -> Option<Line> {
        let (mut a, mut b, mut tol) = (first, beat, tol);
        let mut fitted: Option<(f64, f64)> = None;
        for pass in 0..3 {
            let count = (span / b) as usize + 1;
            let mut hits: Vec<(f64, f64, f64)> = (0..count)
                .filter_map(|n| {
                    let g = a + n as f64 * b;
                    let peak = self.strongest(g - tol, g + tol)?;
                    Some((n as f64, peak.0, f64::from(peak.1)))
                })
                .collect();
            if hits.len() < 8 {
                break;
            }
            let heights: Vec<f64> = hits.iter().map(|hit| hit.2).collect();
            let floor = 0.5 * median(&heights);
            let limit = fitted.map_or(f64::INFINITY, |(resid, _)| (2.5 * resid).max(0.012));
            hits.retain(|&(n, t, h)| h >= floor && (pass == 0 || (t - (a + n * b)).abs() <= limit));
            if hits.len() < 8 {
                break;
            }
            if free {
                let w: f64 = hits.iter().map(|hit| hit.2).sum();
                let mean_n = hits.iter().map(|hit| hit.2 * hit.0).sum::<f64>() / w;
                let mean_t = hits.iter().map(|hit| hit.2 * hit.1).sum::<f64>() / w;
                let cov: f64 =
                    hits.iter().map(|hit| hit.2 * (hit.0 - mean_n) * (hit.1 - mean_t)).sum();
                let var: f64 = hits.iter().map(|hit| hit.2 * (hit.0 - mean_n).powi(2)).sum();
                if var > 0.0 {
                    b = cov / var;
                    a = mean_t - b * mean_n;
                }
            } else {
                let w: f64 = hits.iter().map(|hit| hit.2.sqrt()).sum();
                a = hits.iter().map(|hit| hit.2.sqrt() * (hit.1 - hit.0 * b)).sum::<f64>() / w;
            }
            let residuals: Vec<f64> =
                hits.iter().map(|hit| (hit.1 - (a + hit.0 * b)).abs()).collect();
            fitted = Some((median(&residuals), hits.len() as f64 / count as f64));
            tol = 0.02;
        }
        fitted.filter(|&(_, used)| used >= 0.4).map(|_| Line { first: a, beat: b })
    }

    /// Power of the 2 s after `drop` over the 2 s before, low band and mix, in dB.
    fn jumps(&self, drop: f64) -> (Option<f64>, Option<f64>) {
        if drop < 0.25 {
            return (None, None);
        }
        let mean = |levels: &[f64], from: f64, to: f64| {
            let j = ((to * FPS) as usize).min(levels.len());
            let i = ((from.max(0.0) * FPS) as usize).min(j);
            let power: f64 = levels[i..j].iter().map(|level| 10f64.powf(level / 10.0)).sum();
            db(power / (j - i).max(1) as f64)
        };
        let jump = |levels: &[f64]| {
            round(mean(levels, drop + 0.02, drop + 2.0) - mean(levels, drop - 2.0, drop - 0.03), 1)
        };
        (Some(jump(&self.low)), Some(jump(&self.mix)))
    }
}

struct Grid {
    bpm: f64,
    drop: f64,
    offset: f64,
}

struct Line {
    first: f64,
    beat: f64,
}

/// A 4th-order Butterworth low-pass run forwards and backwards, so it shifts nothing in time,
/// in place: the filter computes in f64 and stores each pass in the samples.
fn low_pass(samples: &mut [f32], cutoff: f64) {
    let w0 = 2.0 * PI * cutoff / SR as f64;
    for q in [0.541_196_100_146_197, 1.306_562_964_876_376_7] {
        let alpha = w0.sin() / (2.0 * q);
        let cos = w0.cos();
        let a0 = 1.0 + alpha;
        let b = [(1.0 - cos) / 2.0 / a0, (1.0 - cos) / a0, (1.0 - cos) / 2.0 / a0];
        let a = [-2.0 * cos / a0, (1.0 - alpha) / a0];
        let pass = |out: &mut dyn Iterator<Item = &mut f32>| {
            let (mut x1, mut x2, mut y1, mut y2) = (0.0, 0.0, 0.0, 0.0);
            for x in out {
                let x0 = f64::from(*x);
                let y = b[0] * x0 + b[1] * x1 + b[2] * x2 - a[0] * y1 - a[1] * y2;
                (x2, x1, y2, y1) = (x1, x0, y1, y);
                *x = y as f32;
            }
        };
        pass(&mut samples.iter_mut());
        pass(&mut samples.iter_mut().rev());
    }
}

/// Mean power over 20 ms around every `HOP`th sample.
fn power(samples: &[f32]) -> Vec<f64> {
    let half = SR / 100;
    let energy = |from: usize, to: usize| -> f64 {
        samples[from..to].iter().map(|&x| f64::from(x) * f64::from(x)).sum()
    };
    let sounding = |from: usize, to: usize| samples[from..to].iter().filter(|&&x| x != 0.0).count();
    // A running sum over the window: each hop adds the samples entering it and subtracts those
    // leaving it. A window of zeros is 0 exactly, whatever the sum kept from loud samples before.
    let (mut sum, mut live, mut i, mut j) = (0.0, 0, 0, 0);
    (0..samples.len() / HOP)
        .map(|k| {
            let center = k * HOP;
            let (from, to) = (center.saturating_sub(half), (center + half + 1).min(samples.len()));
            sum += energy(j, to) - energy(i, from);
            live = live + sounding(j, to) - sounding(i, from);
            if live == 0 {
                sum = 0.0;
            }
            (i, j) = (from, to);
            sum.max(0.0) / (to - from) as f64
        })
        .collect()
}

/// The onset curve: the half-wave rectified rise of a log-compressed spectrum in 24 bands,
/// log-spaced from 40 Hz, one value per `FHOP` samples.
fn flux(samples: &[f32]) -> Vec<f32> {
    let fft = Fft::new(N_FFT);
    let window: Vec<f32> = (0..N_FFT)
        .map(|i| (0.5 - 0.5 * (2.0 * PI * i as f64 / N_FFT as f64).cos()) as f32)
        .collect();
    // Band edges: the first bin at or above each of 25 log-spaced frequencies.
    let bin_hz = SR as f64 / N_FFT as f64;
    let mut edges: Vec<usize> = (0..=BANDS)
        .map(|k| {
            let hz = 40.0 * (SR as f64 / 2.0 / 40.0).powf(k as f64 / BANDS as f64);
            ((hz / bin_hz) - 1e-9).ceil() as usize
        })
        .collect();
    edges.dedup();
    let frames = 1 + samples.len() / FHOP;
    let padded = |i: isize| -> f32 {
        // The frames are centred on their step, the ends reflected as librosa pads them.
        let n = samples.len() as isize;
        let i = if i < 0 {
            -i
        } else if i >= n {
            2 * (n - 1) - i
        } else {
            i
        };
        samples[i.clamp(0, n - 1) as usize]
    };
    let mut bands = vec![0f32; frames * BANDS];
    let mut re = vec![0f32; N_FFT];
    let mut im = vec![0f32; N_FFT];
    for frame in 0..frames {
        let start = (frame * FHOP) as isize - (N_FFT / 2) as isize;
        for (i, w) in window.iter().enumerate() {
            re[i] = padded(start + i as isize) * w;
            im[i] = 0.0;
        }
        fft.run(&mut re, &mut im);
        for (band, edge) in edges.windows(2).enumerate() {
            bands[frame * BANDS + band] =
                (edge[0]..edge[1]).map(|k| re[k] * re[k] + im[k] * im[k]).sum();
        }
    }
    let totals: Vec<f64> =
        bands.chunks(BANDS).map(|frame| frame.iter().map(|&x| f64::from(x)).sum()).collect();
    let scale = 2000.0 / (percentile(&totals, 95.0) + 1e-12) as f32;
    for x in &mut bands {
        *x = (scale * *x).ln_1p();
    }
    let rise = |frame: usize| -> f32 {
        let (now, then) = (frame * BANDS, (frame - FLUX_LAG) * BANDS);
        (0..BANDS).map(|b| (bands[now + b] - bands[then + b]).max(0.0)).sum()
    };
    (0..frames).map(|frame| if frame < FLUX_LAG { 0.0 } else { rise(frame) }).collect()
}

/// The local maxima of the onset curve, placed between steps by a parabola: seconds, height.
fn peaks(curve: &[f32]) -> Vec<(f64, f32)> {
    (1..curve.len().saturating_sub(1))
        .filter(|&i| curve[i] > curve[i - 1] && curve[i] >= curve[i + 1])
        .map(|i| {
            let (y0, y1, y2) =
                (f64::from(curve[i - 1]), f64::from(curve[i]), f64::from(curve[i + 1]));
            let shift = 0.5 * (y0 - y2) / (y0 - 2.0 * y1 + y2 - 1e-12);
            ((i as f64 + shift) / EFPS, curve[i])
        })
        .collect()
}

/// A radix-2 complex FFT of one size.
struct Fft {
    n: usize,
    cos: Vec<f32>,
    sin: Vec<f32>,
}

impl Fft {
    fn new(n: usize) -> Fft {
        let angle = |k: usize| -2.0 * PI * k as f64 / n as f64;
        let cos = (0..n / 2).map(|k| angle(k).cos() as f32).collect();
        let sin = (0..n / 2).map(|k| angle(k).sin() as f32).collect();
        Fft { n, cos, sin }
    }

    fn run(&self, re: &mut [f32], im: &mut [f32]) {
        let n = self.n;
        let bits = n.trailing_zeros();
        for i in 0..n {
            let j = i.reverse_bits() >> (usize::BITS - bits);
            if j > i {
                re.swap(i, j);
                im.swap(i, j);
            }
        }
        let mut size = 2;
        while size <= n {
            let (half, stride) = (size / 2, n / size);
            for start in (0..n).step_by(size) {
                for k in 0..half {
                    let (c, s) = (self.cos[k * stride], self.sin[k * stride]);
                    let (i, j) = (start + k, start + k + half);
                    let tr = re[j] * c - im[j] * s;
                    let ti = re[j] * s + im[j] * c;
                    re[j] = re[i] - tr;
                    im[j] = im[i] - ti;
                    re[i] += tr;
                    im[i] += ti;
                }
            }
            size *= 2;
        }
    }
}

fn db(power: f64) -> f64 {
    10.0 * (power + 1e-12).log10()
}

fn round(value: f64, digits: i32) -> f64 {
    let scale = 10f64.powi(digits);
    // Adding 0 turns -0 into 0, which would print as -0.0.
    (value * scale).round() / scale + 0.0
}

pub(crate) fn median(values: &[f64]) -> f64 {
    percentile(values, 50.0)
}

/// The `p`th percentile with linear interpolation, as numpy computes it.
fn percentile(values: &[f64], p: f64) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    let rank = p / 100.0 * (sorted.len() - 1) as f64;
    let (i, frac) = (rank.floor() as usize, rank.fract());
    let next = sorted[(i + 1).min(sorted.len() - 1)];
    sorted[i] + frac * (next - sorted[i])
}
