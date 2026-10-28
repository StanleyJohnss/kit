//! Exit codes and printing shared by the commands.

use std::fmt;
use std::process::ExitCode;

use serde::Serialize;

/// Errors with exit codes of their own; any other error exits with 1.
#[derive(Debug)]
pub enum Fail {
    /// Exit 2: bad arguments, or a file or setting they point to.
    Usage(String),
    /// Exit 3: a program kit needs is missing.
    Missing(String),
}

impl fmt::Display for Fail {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Fail::Usage(message) | Fail::Missing(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for Fail {}

pub fn usage(message: impl Into<String>) -> anyhow::Error {
    Fail::Usage(message.into()).into()
}

pub fn missing(message: impl Into<String>) -> anyhow::Error {
    Fail::Missing(message.into()).into()
}

/// Exit 0 on success. A check that found problems returns an error after printing its
/// results, so it exits with 1 like a failed operation.
pub fn exit(result: anyhow::Result<()>) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("kit: {error:#}");
            match error.downcast_ref::<Fail>() {
                Some(Fail::Usage(_)) => ExitCode::from(2),
                Some(Fail::Missing(_)) => ExitCode::from(3),
                None => ExitCode::from(1),
            }
        }
    }
}

pub fn print_json(value: &impl Serialize) -> anyhow::Result<()> {
    println!("{}", serde_json::to_string_pretty(value)?);
    Ok(())
}
