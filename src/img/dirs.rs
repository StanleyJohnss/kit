//! `kit img diff DIR_A DIR_B`: the images of two folders, paired by relative path and compared
//! one pair at a time.

use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};
use serde::Serialize;

use super::sheet::{self, Layout};
use super::{
    DiffArgs, DiffReport, Format, Input, Job, check_paths, check_size, compare, diff_size,
    print_diff, shown, stem, too_many_pixels,
};
use crate::Ctx;
use crate::output::{FileResult, print_files, print_json, usage};
use crate::project::default_out;

/// The widest an image is on the sheet: three of them make a sheet about 2200 px wide.
const SHEET_WIDTH: u32 = 720;

#[derive(Serialize)]
struct Report {
    a: PathBuf,
    b: PathBuf,
    pairs: Vec<DiffReport>,
    only_in_a: Vec<PathBuf>,
    only_in_b: Vec<PathBuf>,
    /// A, B and the difference of each pair that differs.
    sheet: Option<FileResult>,
    /// The sheet and pictures in the output directory that this run did not write, of pairs
    /// that are gone or no longer differ, besides the `earlier_picture` of a pair.
    earlier_pictures: Vec<PathBuf>,
}

pub fn diff(ctx: &Ctx, args: DiffArgs) -> Result<()> {
    if !args.a.is_dir() || !args.b.is_dir() {
        return Err(usage("compare two images or two folders"));
    }
    let (dir_a, dir_b) = (shown(&args.a)?, shown(&args.b)?);
    let base = match &args.out {
        Some(out) if Format::of_path(out)?.is_some() => {
            return Err(usage("with folders, --out must be a directory"));
        }
        Some(out) => shown(out)?,
        None => {
            let name = dir_a.file_name().unwrap_or("folder".as_ref()).to_string_lossy();
            default_out(ctx.project.as_ref(), "img")?.join(format!("{name}-diff"))
        }
    };
    // Pictures inside a compared folder would be compared on the next run.
    for dir in [&dir_a, &dir_b] {
        if real(&base).starts_with(real(dir)) {
            let (base, dir) = (base.display(), dir.display());
            return Err(usage(format!("{base} is inside {dir}; pass another --out")));
        }
    }
    // A folder inside the other is left out of the other's walk: its files are its own.
    let (real_a, real_b) = (real(&dir_a), real(&dir_b));
    let (files_a, files_b) = (images(&dir_a, &real_b)?, images(&dir_b, &real_a)?);
    if files_a.is_empty() && files_b.is_empty() {
        let (a, b) = (dir_a.display(), dir_b.display());
        return Err(usage(format!("{a} and {b} hold no images")));
    }

    // Every pair is opened and its picture named and checked before anything is written.
    let paired: Vec<_> = files_a.intersection(&files_b).collect();
    // Names are compared as check_paths compares them: on the Mac in any case.
    let key = |rel: &Path| {
        let name = rel.with_extension("").to_string_lossy().into_owned();
        if cfg!(target_os = "macos") { name.to_lowercase() } else { name }
    };
    let mut stems = HashMap::new();
    for rel in &paired {
        *stems.entry(key(rel)).or_insert(0) += 1;
    }
    let (mut jobs, mut others) = (Vec::new(), Vec::new());
    for rel in paired {
        let (a, b) = (Input::open(&dir_a.join(rel))?, Input::open(&dir_b.join(rel))?);
        let (width, height) = diff_size(&a, &b);
        check_size(width, height, Format::Png)?;
        // home.png and home.svg in one folder keep their extensions apart.
        let name = match stems[&key(rel)] {
            1 => stem(rel),
            _ => rel.file_name().unwrap_or_default().to_string_lossy().into_owned(),
        };
        let path = base.join(rel).with_file_name(format!("{name}-diff.png"));
        jobs.push(Job { input: a, path, format: Format::Png, rows: None, warnings: Vec::new() });
        others.push(b);
    }
    check_paths(&jobs, &others.iter().collect::<Vec<_>>(), false)?;
    let mut pairs = Vec::new();
    for (job, b) in jobs.into_iter().zip(&others) {
        let report = compare(job, b, args.threshold)?;
        if !ctx.json {
            print_diff(&report);
        }
        pairs.push(report);
    }
    let only = |files: &BTreeSet<PathBuf>, others: &BTreeSet<PathBuf>, dir: &Path| {
        files.difference(others).map(|rel| dir.join(rel)).collect::<Vec<_>>()
    };
    let (only_in_a, only_in_b) =
        (only(&files_a, &files_b, &dir_a), only(&files_b, &files_a, &dir_b));
    if !ctx.json {
        for (files, other) in [(&only_in_a, &dir_b), (&only_in_b, &dir_a)] {
            for file in files {
                println!("{}: not in {}", file.display(), other.display());
            }
        }
    }

    let changed: Vec<_> = pairs.iter().filter(|pair| pair.differing > 0).collect();
    let sheet = match changed.is_empty() {
        true => None,
        false => Some(draw_sheet(&changed, &dir_a, &base.join("sheet.png"))?),
    };
    let folders = files_a.union(&files_b).flat_map(|rel| rel.ancestors().skip(1));
    let folders: BTreeSet<_> = folders.map(Path::to_path_buf).collect();
    let earlier = earlier_pictures(&base, &folders, [&real_a, &real_b], &pairs, sheet.as_ref());
    if !ctx.json {
        for path in &earlier {
            println!("{}: from an earlier run", path.display());
        }
    }
    let (differ, unpaired) = (changed.len(), only_in_a.len() + only_in_b.len());
    let total = pairs.len();
    if ctx.json {
        let (a, b, earlier_pictures) = (dir_a, dir_b, earlier);
        print_json(&Report { a, b, pairs, only_in_a, only_in_b, sheet, earlier_pictures })?;
    } else if let Some(sheet) = sheet {
        print_files(false, &[sheet])?;
    }
    match (differ, unpaired) {
        (0, 0) => Ok(()),
        _ => Err(anyhow!("{differ} of {total} pairs differ, {unpaired} files have no pair")),
    }
}

/// The images under `dir`, by their path from it: PNG, JPEG, WebP and SVG files by extension.
/// Folders that are symlinks are left out, so a link to a folder above cannot loop, and so is
/// the folder `skip`, a resolved path.
fn images(dir: &Path, skip: &Path) -> Result<BTreeSet<PathBuf>> {
    let mut found = BTreeSet::new();
    let mut folders = vec![PathBuf::new()];
    while let Some(folder) = folders.pop() {
        let path = dir.join(&folder);
        let entries = fs::read_dir(&path).with_context(|| format!("reading {}", path.display()))?;
        for entry in entries {
            let entry = entry.with_context(|| format!("reading {}", path.display()))?;
            let rel = folder.join(entry.file_name());
            let extension = rel.extension().unwrap_or_default().to_string_lossy().to_lowercase();
            if entry.file_type()?.is_dir() {
                if real(&dir.join(&rel)) != skip {
                    folders.push(rel);
                }
            } else if matches!(extension.as_str(), "png" | "jpg" | "jpeg" | "webp" | "svg" | "svgz")
                && dir.join(&rel).is_file()
            {
                found.insert(rel);
            }
        }
    }
    Ok(found)
}

/// The sheet and the `-diff.png` pictures an earlier run left under `base` that this run neither
/// wrote nor named as a pair's `earlier_picture`. Only the `folders` under `base` that this run
/// could write to are read, never the compared folders `skip`, and one that cannot be read is
/// passed over: these pictures are a notice, and the run's own results are already written.
fn earlier_pictures(
    base: &Path,
    folders: &BTreeSet<PathBuf>,
    skip: [&Path; 2],
    pairs: &[DiffReport],
    sheet: Option<&FileResult>,
) -> Vec<PathBuf> {
    let pictures = pairs.iter().map(|pair| match &pair.picture {
        Some(picture) => Some(picture.path.as_path()),
        None => pair.earlier_picture.as_deref(),
    });
    let known: BTreeSet<_> = pictures.flatten().chain(sheet.map(|s| s.path.as_path())).collect();
    let mut found = Vec::new();
    for folder in folders {
        let path = base.join(folder);
        if skip.contains(&real(&path).as_path()) {
            continue;
        }
        let Ok(entries) = fs::read_dir(&path) else { continue };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let sheet = folder.as_os_str().is_empty() && name == "sheet.png";
            let file = path.join(&name);
            if (sheet || name.ends_with("-diff.png"))
                && file.is_file()
                && !known.contains(file.as_path())
            {
                found.push(file);
            }
        }
    }
    found.sort();
    found
}

/// A sheet of A, B and the difference of each pair that differs, a row each. A full-page
/// screenshot is tall, so the images shrink until the sheet fits kit's pixel limit.
fn draw_sheet(changed: &[&DiffReport], dir_a: &Path, path: &Path) -> Result<FileResult> {
    let (mut inputs, mut labels) = (Vec::new(), Vec::new());
    for pair in changed {
        let picture = pair.picture.as_ref().expect("a pair that differs has a picture");
        let rel = pair.a.strip_prefix(dir_a).unwrap_or(&pair.a).display().to_string();
        inputs.extend([Input::open(&pair.a)?, Input::open(&pair.b)?, Input::open(&picture.path)?]);
        labels.extend([format!("A: {rel}"), format!("B: {rel}"), "difference".to_owned()]);
    }
    let mut widest = SHEET_WIDTH;
    loop {
        let sizes: Vec<_> = inputs
            .iter()
            .map(|input| match input.width > widest {
                true => input.at_width(widest),
                false => (input.width, input.height),
            })
            .collect();
        let layout = Layout::new(&sizes, 3);
        if !too_many_pixels(layout.width, layout.height) || widest <= 16 {
            check_size(layout.width, layout.height, Format::Png)?;
            return sheet::draw(inputs, &labels, &sizes, &layout, false, path, Format::Png);
        }
        widest = widest * 3 / 4;
    }
}

/// `path` with the symlinks in the part that exists resolved, so two names of one folder
/// compare equal.
fn real(path: &Path) -> PathBuf {
    let mut rest = Vec::new();
    let mut head = path;
    loop {
        if let Ok(real) = fs::canonicalize(head) {
            return rest.iter().rev().fold(real, |real, part| real.join(part));
        }
        match (head.parent(), head.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name);
                head = parent;
            }
            _ => return path.to_path_buf(),
        }
    }
}
