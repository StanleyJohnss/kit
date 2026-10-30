//! The output of a program kit runs and waits for: the file that holds all of it, and the first
//! and last lines kit prints from it.

use std::collections::VecDeque;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;

use anyhow::{Context, Result};

use crate::img;
use crate::output::{short, usage};
use crate::project::{Project, default_out, new_log};

/// The output file: `--out`, replaced if it exists and is not a symbolic link, or a new log
/// `STEM.log` in the directory of `command` in kit's output directory. `guard` is a file and
/// what it is (`script`) that `--out` must not name.
pub fn open_out(
    project: Option<&Project>,
    out: Option<&Path>,
    command: &str,
    stem: &str,
    guard: Option<(&Path, &str)>,
) -> Result<(PathBuf, File)> {
    if let Some(path) = out {
        if path.is_dir() {
            return Err(usage(format!("--out {}: a directory, not a file", path.display())));
        }
        if let Some((file, what)) = guard
            && img::same_file(path, file)
        {
            return Err(usage(format!(
                "--out {}: the output would replace the {what}",
                path.display()
            )));
        }
        if let Some(dir) = path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
            fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        // O_NOFOLLOW: through a link kit would empty the file it points to, wherever that is.
        let file = File::options()
            .write(true)
            .create(true)
            .truncate(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)
            .map_err(|error| match error.raw_os_error() {
                Some(libc::ELOOP) => usage(format!("--out {}: a symbolic link", path.display())),
                _ => anyhow::Error::new(error).context(format!("writing {}", path.display())),
            })?;
        return Ok((path.to_path_buf(), file));
    }
    new_log(&default_out(project, command)?, stem)
}

/// The number of lines in the file and the ones to print: all of them when there are at most
/// `keep`, else the first half and the last half around a line that says how many were cut.
pub fn read_capped(path: &Path, keep: u64) -> Result<(u64, Vec<String>)> {
    let mut reader =
        BufReader::new(File::open(path).with_context(|| format!("reading {}", path.display()))?);
    let half = keep / 2;
    let (mut head, mut tail) = (Vec::new(), VecDeque::new());
    let mut lines = 0;
    let mut bytes = Vec::new();
    while read_line(&mut reader, &mut bytes)? {
        let line = short(String::from_utf8_lossy(&bytes).trim_end_matches(['\n', '\r']));
        lines += 1;
        if lines <= half {
            head.push(line);
        } else {
            tail.push_back(line);
            if tail.len() as u64 > keep - half {
                tail.pop_front();
            }
        }
    }
    if lines > keep {
        head.push(format!("[{} lines cut, all of them in {}]", lines - keep, path.display()));
    }
    head.extend(tail);
    Ok((lines, head))
}

/// More bytes than 200 characters of up to 4 bytes each take: as much of a line as `short`
/// prints.
const LINE_BYTES: usize = 1024;

/// Reads the next line into `line`, keeping its first `LINE_BYTES`, so output without newlines
/// is never held whole; false at the end of the file.
fn read_line(reader: &mut impl BufRead, line: &mut Vec<u8>) -> io::Result<bool> {
    line.clear();
    let mut read = false;
    loop {
        let buffer = reader.fill_buf()?;
        if buffer.is_empty() {
            return Ok(read);
        }
        read = true;
        let newline = buffer.iter().position(|&byte| byte == b'\n');
        let end = newline.map_or(buffer.len(), |at| at + 1);
        let room = LINE_BYTES.saturating_sub(line.len());
        line.extend_from_slice(&buffer[..end.min(room)]);
        reader.consume(end);
        if newline.is_some() {
            return Ok(true);
        }
    }
}

/// Prints that a signal stopped the run and exits with 128 + the signal.
pub fn interrupted(path: &Path, signal: i32) -> ! {
    // After SIGHUP the terminal may be gone, and eprintln! would panic.
    let _ = writeln!(std::io::stderr(), "kit: interrupted: {}", path.display());
    std::process::exit(128 + signal);
}

/// "killed by signal 9" for a program that exited without a code.
pub fn signalled(status: ExitStatus) -> String {
    use std::os::unix::process::ExitStatusExt;
    match status.signal() {
        Some(signal) => format!("killed by signal {signal}"),
        None => status.to_string(),
    }
}
