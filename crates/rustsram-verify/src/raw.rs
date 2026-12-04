// SPDX-License-Identifier: Apache-2.0
//! Waveforms of a transient analysis, read from the simulator's binary raw file.

use std::fs;
use std::path::Path;

/// Largest raw file that is read (bytes).
const MAX_RAW_BYTES: u64 = 2 << 30;

/// Why a raw file could not be read.
#[derive(Debug, thiserror::Error)]
#[error("raw file: {0}")]
pub struct RawError(pub String);

/// Real-valued waveforms on a common time axis.
#[derive(Clone, Debug)]
pub struct Waveforms {
    /// Names of the variables, lower case, without the time axis.
    pub names: Vec<String>,
    /// Time points in seconds, non-decreasing.
    pub time: Vec<f64>,
    /// One vector per variable, as long as `time`.
    pub data: Vec<Vec<f64>>,
}

impl Waveforms {
    /// Reads a binary raw file with one real plot.
    pub fn read(path: &Path) -> Result<Self, RawError> {
        let size = fs::metadata(path)
            .map_err(|e| RawError(format!("{}: {e}", path.display())))?
            .len();
        if size > MAX_RAW_BYTES {
            return Err(RawError(format!(
                "{} is larger than {MAX_RAW_BYTES} bytes",
                path.display()
            )));
        }
        let bytes = fs::read(path).map_err(|e| RawError(format!("{}: {e}", path.display())))?;
        Self::parse(&bytes)
    }

    /// Parses the content of a binary raw file.
    pub fn parse(bytes: &[u8]) -> Result<Self, RawError> {
        let marker = b"Binary:\n";
        let at = bytes
            .windows(marker.len())
            .position(|w| w == marker)
            .ok_or_else(|| RawError("no binary section".into()))?;
        let header =
            std::str::from_utf8(&bytes[..at]).map_err(|_| RawError("header is not text".into()))?;
        let body = &bytes[at + marker.len()..];
        let (mut variables, mut points, mut real) = (None, None, false);
        let mut names = Vec::new();
        let mut in_variables = false;
        for line in header.lines() {
            if let Some(v) = line.strip_prefix("No. Variables:") {
                variables = v.trim().parse::<usize>().ok();
            } else if let Some(v) = line.strip_prefix("No. Points:") {
                points = v.trim().parse::<usize>().ok();
            } else if let Some(v) = line.strip_prefix("Flags:") {
                real = v.split_whitespace().any(|f| f == "real");
            } else if line.starts_with("Variables:") {
                in_variables = true;
            } else if in_variables {
                let fields: Vec<&str> = line.split_whitespace().collect();
                if fields.len() >= 3 {
                    names.push(fields[1].to_ascii_lowercase());
                }
            }
        }
        let variables = variables.ok_or_else(|| RawError("no variable count".into()))?;
        let points = points.ok_or_else(|| RawError("no point count".into()))?;
        if !real {
            return Err(RawError("not a real-valued plot".into()));
        }
        if names.len() != variables || variables < 2 || names[0] != "time" {
            return Err(RawError(format!(
                "{} variable names for {variables} variables, the first of which must be time",
                names.len()
            )));
        }
        let need = variables
            .checked_mul(points)
            .and_then(|n| n.checked_mul(8))
            .ok_or_else(|| RawError("size overflow".into()))?;
        if body.len() < need {
            return Err(RawError(format!(
                "{} data bytes, {need} expected: the run did not finish",
                body.len()
            )));
        }
        let mut time = Vec::with_capacity(points);
        let mut data = vec![Vec::with_capacity(points); variables - 1];
        for p in 0..points {
            for v in 0..variables {
                let o = (p * variables + v) * 8;
                let x = f64::from_le_bytes(body[o..o + 8].try_into().expect("eight bytes"));
                if v == 0 {
                    time.push(x);
                } else {
                    data[v - 1].push(x);
                }
            }
        }
        if time.windows(2).any(|w| w[1] < w[0]) {
            return Err(RawError("time is not monotonic".into()));
        }
        names.remove(0);
        Ok(Self { names, time, data })
    }

    /// Index of a variable such as `v(out)`.
    pub fn index(&self, name: &str) -> Option<usize> {
        let name = name.to_ascii_lowercase();
        self.names.iter().position(|n| *n == name)
    }

    /// End of the time axis.
    pub fn end(&self) -> f64 {
        self.time.last().copied().unwrap_or(0.0)
    }

    /// Index of the last point at or before `t`.
    fn before(&self, t: f64) -> usize {
        self.time.partition_point(|&x| x <= t).saturating_sub(1)
    }

    /// Value of variable `var` at time `t`, linearly interpolated.
    pub fn at(&self, var: usize, t: f64) -> f64 {
        let v = &self.data[var];
        let i = self.before(t);
        if i + 1 >= self.time.len() || t <= self.time[i] {
            return v[i];
        }
        let (t0, t1) = (self.time[i], self.time[i + 1]);
        if t1 <= t0 {
            return v[i + 1];
        }
        v[i] + (v[i + 1] - v[i]) * (t - t0) / (t1 - t0)
    }

    /// Times in `[from, to]` at which variable `var` crosses `level`, with the direction
    /// (`true`: rising).
    pub fn crossings(&self, var: usize, level: f64, from: f64, to: f64) -> Vec<(f64, bool)> {
        let v = &self.data[var];
        let mut out = Vec::new();
        let start = self.before(from);
        for i in start..self.time.len().saturating_sub(1) {
            if self.time[i] > to {
                break;
            }
            let (a, b) = (v[i] - level, v[i + 1] - level);
            if (a < 0.0) == (b < 0.0) {
                continue;
            }
            let t = self.time[i] + (self.time[i + 1] - self.time[i]) * a / (a - b);
            if t >= from && t <= to {
                out.push((t, b > a));
            }
        }
        out
    }

    /// The time after which variable `var` stays within `tolerance` of the value it has at
    /// `to`, looking at `[from, to]`: the first sample after the last one that is further
    /// away. `None` when it never leaves that band.
    pub fn settles(&self, var: usize, from: f64, to: f64, tolerance: f64) -> Option<f64> {
        let v = &self.data[var];
        let last = self.at(var, to);
        let (start, end) = (self.before(from), self.before(to));
        (start..=end)
            .rev()
            .find(|&i| self.time[i] >= from && (v[i] - last).abs() > tolerance)
            .map(|i| self.time.get(i + 1).copied().unwrap_or(to).min(to))
    }

    /// Integral of variable `var` over `[from, to]` by the trapezoidal rule.
    pub fn integral(&self, var: usize, from: f64, to: f64) -> f64 {
        if to <= from {
            return 0.0;
        }
        let mut sum = 0.0;
        let (mut t_prev, mut v_prev) = (from, self.at(var, from));
        for i in self.before(from) + 1..self.time.len() {
            let t = self.time[i];
            if t >= to {
                break;
            }
            if t <= t_prev {
                continue;
            }
            let v = self.data[var][i];
            sum += 0.5 * (v + v_prev) * (t - t_prev);
            (t_prev, v_prev) = (t, v);
        }
        sum + 0.5 * (self.at(var, to) + v_prev) * (to - t_prev)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(points: &[(f64, f64)]) -> Vec<u8> {
        let mut bytes = format!(
            "Title: t\nDate: d\nPlotname: Transient Analysis\nFlags: real\nNo. Variables: 2\nNo. Points: {}\nVariables:\n\t0\ttime\ttime\n\t1\tv(OUT)\tvoltage\nBinary:\n",
            points.len()
        )
        .into_bytes();
        for (t, v) in points {
            bytes.extend_from_slice(&t.to_le_bytes());
            bytes.extend_from_slice(&v.to_le_bytes());
        }
        bytes
    }

    #[test]
    fn values_crossings_and_integrals() {
        let w = Waveforms::parse(&raw(&[
            (0.0, 0.0),
            (1.0, 0.0),
            (2.0, 1.0),
            (4.0, 1.0),
            (5.0, 0.0),
        ]))
        .unwrap();
        let v = w.index("v(out)").unwrap();
        assert_eq!(w.at(v, 1.5), 0.5);
        assert_eq!(w.at(v, 3.0), 1.0);
        assert_eq!(w.at(v, 9.0), 0.0);
        assert_eq!(
            w.crossings(v, 0.5, 0.0, 5.0),
            vec![(1.5, true), (4.5, false)]
        );
        assert_eq!(w.crossings(v, 0.5, 2.0, 4.0), vec![]);
        assert!((w.integral(v, 0.0, 5.0) - 3.0).abs() < 1e-12);
        assert!((w.integral(v, 1.5, 2.5) - 0.875).abs() < 1e-12);
    }

    #[test]
    fn a_pulse_settles_at_the_sample_after_its_last_deviation() {
        // Idle at 1, a pulse to 0 between t = 2 and t = 4, idle again.
        let w = Waveforms::parse(&raw(&[
            (0.0, 1.0),
            (2.0, 1.0),
            (2.5, 0.0),
            (4.0, 0.0),
            (4.5, 0.95),
            (5.0, 1.0),
            (9.0, 1.0),
        ]))
        .unwrap();
        let v = w.index("v(out)").unwrap();
        // Within 0.1 of the final level from the sample at 4.5 on.
        assert_eq!(w.settles(v, 1.0, 9.0, 0.1), Some(4.5));
        // A tighter band is reached one sample later.
        assert_eq!(w.settles(v, 1.0, 9.0, 0.01), Some(5.0));
        // A window after the pulse sees nothing; so does a signal that never moves.
        assert_eq!(w.settles(v, 5.0, 9.0, 0.1), None);
        assert_eq!(w.settles(v, 0.0, 2.0, 0.1), None);
        // A window that ends inside the pulse compares with the level there.
        assert_eq!(w.settles(v, 0.0, 3.0, 0.1), Some(2.5));
    }

    #[test]
    fn a_truncated_file_is_an_error() {
        let mut bytes = raw(&[(0.0, 0.0), (1.0, 1.0)]);
        bytes.truncate(bytes.len() - 4);
        assert!(Waveforms::parse(&bytes).is_err());
        assert!(Waveforms::parse(b"no data").is_err());
    }
}
