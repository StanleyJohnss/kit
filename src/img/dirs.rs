//! `kit img diff DIR_A DIR_B`: the images of two folders, paired by relative path and compared
//! one pair at a time.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};
use serde::Serialize;

use super::sheet::{self, Layout};
use super::{
    DiffArgs, DiffReport, Format, Input, Job, check_dir, check_paths, check_size, compare,
    diff_size, identity, print_diff, shown, stem, too_many_pixels,
};
use crate::Ctx;
use crate::dev::fnv1a;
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
    /// A, B and the difference of each pair that differs; none when no pair differs or the
    /// sheet would not fit the pixel limit.
    sheet: Option<FileResult>,
    /// The sheet and pictures in the output directory that this run did not write, of pairs
    /// that are gone or no longer differ, besides the `earlier_picture` of a pair.
    earlier_pictures: Vec<PathBuf>,
}

pub fn diff(ctx: &Ctx, args: DiffArgs) -> Result<()> {
    for path in [&args.a, &args.b] {
        if !path.exists() {
            return Err(usage(format!("{}: no such file or folder", path.display())));
        }
    }
    if !args.a.is_dir() || !args.b.is_dir() {
        return Err(usage("compare two images or two folders"));
    }
    let (dir_a, dir_b) = (shown(&args.a)?, shown(&args.b)?);
    let (real_a, real_b) = (real(&dir_a), real(&dir_b));
    let base = match &args.out {
        Some(out) if Format::of_path(out)?.is_some() => {
            return Err(usage("with folders, --out must be a directory"));
        }
        Some(out) => shown(out)?,
        None => {
            // Named after both folders and where they are, so another comparison writes
            // elsewhere.
            let name = |dir: &Path| {
                dir.file_name().unwrap_or("folder".as_ref()).to_string_lossy().into_owned()
            };
            let both = [real_a.as_os_str().as_bytes(), real_b.as_os_str().as_bytes()].join(&0);
            let hash = fnv1a(&both) as u32;
            let dir = format!("{}-{}-{hash:08x}-diff", name(&dir_a), name(&dir_b));
            default_out(ctx.project.as_ref(), "img")?.join(dir)
        }
    };
    check_dir(&base)?;
    // Pictures inside a compared folder would be compared on the next run.
    for dir in [&dir_a, &dir_b] {
        if real(&base).starts_with(real(dir)) {
            let (base, dir) = (base.display(), dir.display());
            return Err(usage(format!("{base} is inside {dir}; pass another --out")));
        }
    }
    // A folder inside the other is left out of the other's walk: its files are its own.
    let (files_a, files_b) = (images(&dir_a, &real_b)?, images(&dir_b, &real_a)?);
    if files_a.is_empty() && files_b.is_empty() {
        let (a, b) = (dir_a.display(), dir_b.display());
        return Err(usage(format!("{a} and {b} hold no images")));
    }

    // Pairs by relative path. A volume that ignores case or Unicode normalization, as the Mac's
    // do, also opens a file of A by its name in B: there Home.png and home.png are a pair. A
    // name that leads through a linked folder of B is no pair, as the walk skips those folders.
    let mut paired: Vec<_> = files_a.intersection(&files_b).map(|rel| (rel, rel)).collect();
    let mut rest_b: Vec<_> = files_b.difference(&files_a).collect();
    for rel in files_a.difference(&files_b) {
        let mut folders = rel.ancestors().skip(1).filter(|folder| !folder.as_os_str().is_empty());
        if folders.any(|folder| dir_b.join(folder).is_symlink()) {
            continue;
        }
        let Some(file) = identity(&dir_b.join(rel)) else { continue };
        if let Some(at) = rest_b.iter().position(|other| identity(&dir_b.join(other)) == Some(file))
        {
            paired.push((rel, rest_b.swap_remove(at)));
        }
    }
    paired.sort();

    // Every pair is opened and its picture named and checked before anything is written.
    // Names are compared as check_paths compares them: on the Mac in any case.
    let key = |name: PathBuf| {
        let name = name.to_string_lossy().into_owned();
        if cfg!(target_os = "macos") { name.to_lowercase() } else { name }
    };
    // A picture is named after its image without the extension, unless another image has that
    // name without its extension, as home.png beside home.svg, or with it, as home.png beside
    // home.png.svg: then it keeps the extension, and no two pictures get one name.
    let mut stems = HashMap::new();
    for (rel, _) in &paired {
        *stems.entry(key(rel.with_extension(""))).or_insert(0) += 1;
    }
    let names: HashSet<_> = paired.iter().map(|(rel, _)| key(rel.to_path_buf())).collect();
    let (mut jobs, mut others) = (Vec::new(), Vec::new());
    for &(rel_a, rel_b) in &paired {
        let (a, b) = (Input::open(&dir_a.join(rel_a))?, Input::open(&dir_b.join(rel_b))?);
        let (width, height) = diff_size(&a, &b);
        check_size(width, height, Format::Png)?;
        let own = key(rel_a.with_extension(""));
        let name = match stems[&own] == 1 && !names.contains(&own) {
            true => stem(rel_a),
            false => rel_a.file_name().unwrap_or_default().to_string_lossy().into_owned(),
        };
        let path = base.join(rel_a).with_file_name(format!("{name}-diff.png"));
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
    let only = |files: &BTreeSet<PathBuf>, paired: BTreeSet<&PathBuf>, dir: &Path| {
        let rest = files.iter().filter(|rel| !paired.contains(rel));
        rest.map(|rel| dir.join(rel)).collect::<Vec<_>>()
    };
    let only_in_a = only(&files_a, paired.iter().map(|pair| pair.0).collect(), &dir_a);
    let only_in_b = only(&files_b, paired.iter().map(|pair| pair.1).collect(), &dir_b);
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
        false => draw_sheet(&changed, &dir_a, &base.join("sheet.png"))?,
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
/// Files are told apart by identity, as two folder names that differ in case can be one folder.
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
    let pictures = pictures.flatten().chain(sheet.map(|s| s.path.as_path()));
    let mut seen: HashSet<_> = pictures.filter_map(identity).collect();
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
                && identity(&file).is_some_and(|id| seen.insert(id))
            {
                found.push(file);
            }
        }
    }
    found.sort();
    found
}

/// A sheet of A, B and the difference of each pair that differs, a row each. A full-page
/// screenshot is tall, so the images shrink until the sheet fits kit's pixel limit. A sheet that
/// still does not fit is left out with a warning, as the pictures of the pairs are written.
fn draw_sheet(changed: &[&DiffReport], dir_a: &Path, path: &Path) -> Result<Option<FileResult>> {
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
            if let Err(error) = check_size(layout.width, layout.height, Format::Png) {
                eprintln!("kit: {} is not written: {error}", path.display());
                return Ok(None);
            }
            return sheet::draw(inputs, &labels, &sizes, None, &layout, false, path, Format::Png)
                .map(Some);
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
