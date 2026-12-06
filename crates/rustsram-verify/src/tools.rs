// SPDX-License-Identifier: Apache-2.0
//! Running external tools as bounded child processes.
//!
//! Every tool runs in its own process group under a wall-clock limit and a memory limit.
//! The limits are enforced by this process: it polls the child, sums the resident memory
//! of the group, and ends the whole group when a limit is passed. Where `systemd-run` is
//! available the tool also runs in its own cgroup scope with the same memory limit, so a
//! runaway allocation between two polls ends in that scope and not in a host-wide
//! out-of-memory kill. A tool that is not installed yields [`ToolError::Missing`]; callers
//! turn that into an `unverified` check, never into a pass.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use rusteda_compute::device::DeviceChoice;

/// Limits of one tool run, plus compute scheduling context propagated to child processes.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Wall-clock limit in seconds.
    pub timeout_s: u64,
    /// Memory limit of the run in mebibytes (resident memory of its process group).
    pub memory_mib: u64,
    /// Worker thread budget assigned to a single child process (`RAYON_NUM_THREADS` /
    /// `--threads`). `None` leaves the child environment unchanged.
    pub child_threads: Option<u32>,
    /// Compute accelerator policy propagated to native RustEDA child tools (`--device` and
    /// `RUSTEDA_DEVICE`).
    pub device: DeviceChoice,
}

impl Limits {
    /// Limits for a run expected to stay small.
    pub const SMALL: Limits = Limits {
        timeout_s: 600,
        memory_mib: 4096,
        child_threads: None,
        device: DeviceChoice::Cpu,
    };
    /// Limits for a deck run on a macro.
    pub const DECK: Limits = Limits {
        timeout_s: 3600,
        memory_mib: 16 * 1024,
        child_threads: None,
        device: DeviceChoice::Cpu,
    };

    /// Returns a copy with explicit accelerator policy and per-child thread budget.
    pub const fn with_compute(mut self, device: DeviceChoice, child_threads: Option<u32>) -> Self {
        self.device = device;
        self.child_threads = child_threads;
        self
    }

    /// Divides this budget's per-child thread allocation across `sub_workers` concurrent
    /// child processes, always keeping at least `1` thread per child.
    pub fn subdivide(self, sub_workers: usize) -> Self {
        let workers = u32::try_from(sub_workers.max(1)).unwrap_or(u32::MAX);
        let child_threads = match self.child_threads {
            Some(budget) => Some((budget.max(1) / workers).max(1)),
            None => Some(child_thread_budget(0, sub_workers)),
        };
        self.with_compute(self.device, child_threads)
    }
}

/// Default worker thread budget when `--threads 0` or no explicit count is given:
/// logical CPU count of the host, at least `1`.
pub fn default_threads() -> u32 {
    std::thread::available_parallelism()
        .map(|n| n.get().min(u32::MAX as usize) as u32)
        .unwrap_or(1)
        .max(1)
}

/// Divides `total_threads` (`0` = all logical cores) evenly across `active_workers`
/// concurrent child processes, always returning at least `1`, so child Rayon thread pools
/// do not oversubscribe the host CPU.
pub fn child_thread_budget(total_threads: u32, active_workers: usize) -> u32 {
    let total = if total_threads == 0 {
        default_threads()
    } else {
        total_threads
    };
    let workers = u32::try_from(active_workers.max(1)).unwrap_or(u32::MAX);
    (total / workers).max(1)
}

fn is_native_rusteda_tool(tool: &str) -> bool {
    matches!(
        tool,
        "rustrcx" | "rustdrc" | "rustlvs" | "rustsim" | "rustspice" | "rustsys"
    )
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
    /// The run hit its memory limit.
    #[error("{tool} exceeded its memory limit of {mib} MiB")]
    Memory {
        /// Tool name.
        tool: String,
        /// The limit.
        mib: u64,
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
    /// Largest resident memory of the run's process group that was sampled, in mebibytes.
    /// `None` when no sample was taken (a run shorter than the first sampling interval, or
    /// a host without `ps`).
    pub peak_rss_mib: Option<u64>,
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

/// Resident memory of every process of group `group`, in kibibytes. `None` when the
/// process table could not be read.
fn group_rss_kib(group: u32) -> Option<u64> {
    let out = Command::new(which("ps")?)
        .args(["-axo", "pgid=,rss="])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(sum_group_rss(&String::from_utf8_lossy(&out.stdout), group))
}

/// Sums the second column of the lines of `table` whose first column is `group`.
fn sum_group_rss(table: &str, group: u32) -> u64 {
    table
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let pgid: u32 = fields.next()?.parse().ok()?;
            let rss: u64 = fields.next()?.parse().ok()?;
            (pgid == group).then_some(rss)
        })
        .sum()
}

/// Sends `signal` to every process of group `group`.
fn signal_group(signal: &str, group: u32) {
    let kill = which("kill").unwrap_or_else(|| PathBuf::from("/bin/kill"));
    let _ = Command::new(kill)
        .arg(format!("-{signal}"))
        .arg(format!("-{group}"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// Ends the process group of `child`: a request to terminate, and a kill for whatever is
/// still there ten seconds later.
fn stop(child: &mut Child) {
    let group = child.id();
    signal_group("TERM", group);
    let asked = Instant::now();
    while asked.elapsed() < Duration::from_secs(10) {
        if matches!(child.try_wait(), Ok(Some(_))) {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    signal_group("KILL", group);
    let _ = child.kill();
    let _ = child.wait();
}

/// Returns `systemd-run` when a user systemd session is active and can enforce a non-zero
/// cgroup memory scope; otherwise `None`, falling back to process-group RSS polling.
fn systemd_run_for(limits: Limits) -> Option<PathBuf> {
    if limits.memory_mib == 0 {
        return None;
    }
    let systemd = which("systemd-run")?;
    let systemctl = which("systemctl")?;
    let active = Command::new(systemctl)
        .args(["--user", "is-active", "--quiet", "default.target"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    active.then_some(systemd)
}

/// Runs `tool args…` in `cwd` with the given limits, writing its output to `log`.
pub fn run(
    tool: &str,
    args: &[String],
    cwd: &Path,
    log: &Path,
    limits: Limits,
) -> Result<Run, ToolError> {
    run_inner(tool, args, cwd, None, log, limits)
}

/// Runs a tool with stdout redirected to a separate file for structured reports.
pub(crate) fn run_with_stdout(
    tool: &str,
    args: &[String],
    cwd: &Path,
    stdout: &Path,
    log: &Path,
    limits: Limits,
) -> Result<Run, ToolError> {
    run_inner(tool, args, cwd, Some(stdout), log, limits)
}

fn run_inner(
    tool: &str,
    args: &[String],
    cwd: &Path,
    stdout: Option<&Path>,
    log: &Path,
    limits: Limits,
) -> Result<Run, ToolError> {
    let exe = which(tool).ok_or_else(|| ToolError::Missing(tool.to_string()))?;
    let io = |source| ToolError::Io {
        tool: tool.to_string(),
        source,
    };
    let file = std::fs::File::create(log).map_err(io)?;
    let mut command = match systemd_run_for(limits) {
        Some(systemd) => {
            let mut command = Command::new(systemd);
            command.args(["--user", "--scope", "-q"]);
            command
                .arg("-p")
                .arg(format!("MemoryMax={}M", limits.memory_mib));
            command
                .arg("-p")
                .arg(format!("MemorySwapMax={}M", limits.memory_mib / 8));
            command.arg(exe);
            command
        }
        None => Command::new(exe),
    };
    command.args(args).current_dir(cwd).stdin(Stdio::null());
    if let Some(threads) = limits.child_threads {
        command.env("RAYON_NUM_THREADS", threads.max(1).to_string());
    }
    if is_native_rusteda_tool(tool) {
        command.env("RUSTEDA_DEVICE", limits.device.name());
    }
    let output = match stdout {
        Some(path) => std::fs::File::create(path),
        None => file.try_clone(),
    };
    command.stdout(output.map_err(io)?).stderr(file);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        command.process_group(0);
    }
    let start = Instant::now();
    let mut child = command.spawn().map_err(io)?;
    let group = child.id();
    let mut peak_kib: Option<u64> = None;
    // The process is polled often at first, so that a short run costs little, and the
    // memory of its group is sampled every two seconds once it has run for a while.
    let mut poll = Duration::from_millis(5);
    let mut next_sample = Duration::from_millis(500);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(source) => {
                stop(&mut child);
                return Err(io(source));
            }
        }
        let elapsed = start.elapsed();
        if elapsed.as_secs() >= limits.timeout_s {
            stop(&mut child);
            return Err(ToolError::Timeout {
                tool: tool.to_string(),
                seconds: limits.timeout_s,
            });
        }
        if elapsed >= next_sample {
            next_sample = elapsed + Duration::from_secs(2).min(elapsed);
            if let Some(kib) = group_rss_kib(group) {
                peak_kib = Some(peak_kib.unwrap_or(0).max(kib));
                if kib > limits.memory_mib.saturating_mul(1024) {
                    stop(&mut child);
                    return Err(ToolError::Memory {
                        tool: tool.to_string(),
                        mib: limits.memory_mib,
                    });
                }
            }
        }
        std::thread::sleep(poll);
        poll = (poll * 2).min(Duration::from_millis(100));
    };
    let wall_s = start.elapsed().as_secs_f64();
    match status.code() {
        Some(0) => Ok(Run {
            wall_s,
            log: log.to_path_buf(),
            peak_rss_mib: peak_kib.map(|kib| kib.div_ceil(1024)),
        }),
        code => Err(ToolError::Failed {
            tool: tool.to_string(),
            status: code.unwrap_or(-1),
            log: log.to_path_buf(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("rustsram-tools-test-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn the_memory_of_a_group_is_the_sum_of_its_processes() {
        let table = "  100   2048\n  100    512\n  200   9999\nbad line\n  100\n";
        assert_eq!(sum_group_rss(table, 100), 2560);
        assert_eq!(sum_group_rss(table, 300), 0);
    }

    #[test]
    #[cfg(unix)]
    fn a_run_reports_its_output_and_a_failure_its_status() {
        let dir = scratch("status");
        let log = dir.join("ok.log");
        let args = |script: &str| vec!["-c".to_string(), script.to_string()];
        let run = run("sh", &args("echo hello"), &dir, &log, Limits::SMALL).unwrap();
        assert_eq!(std::fs::read_to_string(&run.log).unwrap(), "hello\n");
        let failed = super::run("sh", &args("exit 3"), &dir, &log, Limits::SMALL);
        assert!(matches!(failed, Err(ToolError::Failed { status: 3, .. })));
        let missing = super::run("no-such-tool-xyz", &[], &dir, &log, Limits::SMALL);
        assert!(matches!(missing, Err(ToolError::Missing(_))));
    }

    #[test]
    #[cfg(unix)]
    fn a_run_past_its_time_limit_is_ended_with_its_children() {
        let dir = scratch("timeout");
        let log = dir.join("slow.log");
        let limits = Limits {
            timeout_s: 1,
            memory_mib: 1024,
            ..Limits::SMALL
        };
        // The shell starts a second process and waits for it: both must be gone afterwards.
        let script = "sleep 600 & echo $! > child.pid; wait";
        let start = Instant::now();
        let result = run("sh", &["-c".into(), script.into()], &dir, &log, limits);
        assert!(matches!(result, Err(ToolError::Timeout { seconds: 1, .. })));
        assert!(start.elapsed() < Duration::from_secs(30));
        let pid = std::fs::read_to_string(dir.join("child.pid")).unwrap();
        let alive = Command::new("kill")
            .args(["-0", pid.trim()])
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert!(!alive.success(), "the child of the tool is still running");
    }

    #[test]
    #[cfg(unix)]
    fn a_run_past_its_memory_limit_is_ended() {
        let dir = scratch("memory");
        let log = dir.join("big.log");
        // Zero mebibytes: any resident memory at the first sample is over the limit.
        let limits = Limits {
            timeout_s: 60,
            memory_mib: 0,
            ..Limits::SMALL
        };
        let result = run("sh", &["-c".into(), "sleep 30".into()], &dir, &log, limits);
        if which("ps").is_some() {
            assert!(matches!(result, Err(ToolError::Memory { mib: 0, .. })));
        }
    }

    #[test]
    fn child_thread_budget_prevents_oversubscription() {
        assert_eq!(child_thread_budget(12, 12), 1);
        assert_eq!(child_thread_budget(12, 3), 4);
        assert_eq!(child_thread_budget(12, 24), 1);
        assert_eq!(child_thread_budget(4, 1), 4);
        assert_eq!(child_thread_budget(4, 0), 4);
        assert!(child_thread_budget(0, 1) >= 1);
    }

    #[test]
    #[cfg(unix)]
    fn child_threads_sets_rayon_num_threads_in_child_env() {
        let dir = scratch("rayon-env");
        let log = dir.join("env.log");
        let limits = Limits::SMALL.with_compute(DeviceChoice::Auto, Some(3));
        let run = run(
            "sh",
            &["-c".into(), "printf '%s' \"$RAYON_NUM_THREADS\"".into()],
            &dir,
            &log,
            limits,
        )
        .unwrap();
        assert_eq!(std::fs::read_to_string(&run.log).unwrap(), "3");
    }
}
