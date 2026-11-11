// SPDX-License-Identifier: Apache-2.0
//! Running external tools as bounded child processes.
//!
//! Every tool runs under a wall-clock limit and, where `systemd-run` is available, in its
//! own cgroup scope with a memory limit, so a runaway run ends in that scope and not in a
//! host-wide out-of-memory kill. A tool that is not installed yields [`ToolError::Missing`];
//! callers turn that into an `unverified` check, never into a pass.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;

/// Limits of one tool run.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Wall-clock limit in seconds.
    pub timeout_s: u64,
    /// Memory limit of the scope in mebibytes.
    pub memory_mib: u64,
}

impl Limits {
    /// Limits for a run expected to stay small.
    pub const SMALL: Limits = Limits {
        timeout_s: 600,
        memory_mib: 4096,
    };
    /// Limits for a deck run on a macro.
    pub const DECK: Limits = Limits {
        timeout_s: 3600,
        memory_mib: 16 * 1024,
    };
}

/// Why a tool run gave no usable result.
#[derive(Debug, thiserror::Error)]
pub enum ToolError {
    /// The executable is not on `PATH`.
    #[error("{0} is not installed")]
    Missing(String),
    /// The process could not be started or its output not written.
    #[error("{tool}: {source}")]
    Io {
        /// Tool name.
        tool: String,
        /// Underlying error.
        source: std::io::Error,
    },
    /// The run hit its wall-clock limit.
    #[error("{tool} exceeded its limit of {seconds} s")]
    Timeout {
        /// Tool name.
        tool: String,
        /// The limit.
        seconds: u64,
    },
    /// The tool exited with a failure status.
    #[error("{tool} exited with status {status}; see {log}")]
    Failed {
        /// Tool name.
        tool: String,
        /// Exit status (negative: terminated by a signal).
        status: i32,
        /// Log file with the combined output.
        log: PathBuf,
    },
}

/// The record of a finished run.
#[derive(Clone, Debug)]
pub struct Run {
    /// Wall-clock seconds.
    pub wall_s: f64,
    /// File with the combined standard output and error.
    pub log: PathBuf,
}

/// The absolute path of an executable on `PATH`.
pub fn which(tool: &str) -> Option<PathBuf> {
    let paths = std::env::var_os("PATH")?;
    std::env::split_paths(&paths)
        .map(|dir| dir.join(tool))
        .find(|p| p.is_file())
}

/// The first line a tool prints for `args` (its version line), or an error if it is missing.
pub fn version(tool: &str, args: &[&str]) -> Result<String, ToolError> {
    let exe = which(tool).ok_or_else(|| ToolError::Missing(tool.to_string()))?;
    let out = Command::new(exe)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|source| ToolError::Io {
            tool: tool.to_string(),
            source,
        })?;
    let text = String::from_utf8_lossy(if out.stdout.is_empty() {
        &out.stderr
    } else {
        &out.stdout
    })
    .into_owned();
    Ok(text
        .lines()
        .map(str::trim)
        .find(|l| {
            !l.is_empty() && !l.starts_with("Could not find platform") && !l.starts_with("***")
        })
        .unwrap_or("")
        .to_string())
}

/// Runs `tool args…` in `cwd` with the given limits, writing its output to `log`.
pub fn run(
    tool: &str,
    args: &[String],
    cwd: &Path,
    log: &Path,
    limits: Limits,
) -> Result<Run, ToolError> {
    let exe = which(tool).ok_or_else(|| ToolError::Missing(tool.to_string()))?;
    let io = |source| ToolError::Io {
        tool: tool.to_string(),
        source,
    };
    let file = std::fs::File::create(log).map_err(io)?;
    let mut command;
    let timeout = which("timeout").ok_or_else(|| ToolError::Missing("timeout".into()))?;
    if let Some(systemd) = which("systemd-run") {
        command = Command::new(systemd);
        command.args(["--user", "--scope", "-q"]);
        command
            .arg("-p")
            .arg(format!("MemoryMax={}M", limits.memory_mib));
        command
            .arg("-p")
            .arg(format!("MemorySwapMax={}M", limits.memory_mib / 8));
        command.arg(timeout);
    } else {
        command = Command::new(timeout);
    }
    command
        .arg("--signal=TERM")
        .arg("--kill-after=10")
        .arg(limits.timeout_s.to_string());
    command.arg(exe).args(args);
    command.current_dir(cwd).stdin(Stdio::null());
    command.stdout(file.try_clone().map_err(io)?).stderr(file);
    let start = Instant::now();
    let status = command.status().map_err(io)?;
    let wall_s = start.elapsed().as_secs_f64();
    match status.code() {
        Some(0) => Ok(Run {
            wall_s,
            log: log.to_path_buf(),
        }),
        Some(124) | Some(137) => Err(ToolError::Timeout {
            tool: tool.to_string(),
            seconds: limits.timeout_s,
        }),
        code => Err(ToolError::Failed {
            tool: tool.to_string(),
            status: code.unwrap_or(-1),
            log: log.to_path_buf(),
        }),
    }
}
