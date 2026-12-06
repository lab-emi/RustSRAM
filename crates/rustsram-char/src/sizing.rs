// SPDX-License-Identifier: Apache-2.0
//! Bounded sizing over the generator's discrete word-line and bitline drivers.

use rustsram_gen::sram::SramOptions;
use serde::Serialize;

use crate::model::Characterisation;

/// Upper bounds on the maximum Liberty access delay and output slew across corners.
#[derive(Clone, Copy, Debug, Serialize)]
pub struct Targets {
    access_ps: Option<f64>,
    slew_ps: Option<f64>,
}

impl Targets {
    /// Validates the requested bounds, in picoseconds.
    pub fn new(access_ps: Option<f64>, slew_ps: Option<f64>) -> Result<Self, String> {
        if access_ps.is_none() && slew_ps.is_none()
            || [access_ps, slew_ps]
                .into_iter()
                .flatten()
                .any(|v| !v.is_finite() || v <= 0.0)
        {
            return Err(
                "give at least one positive, finite access time or output slew budget".into(),
            );
        }
        Ok(Self { access_ps, slew_ps })
    }

    fn score(self, response: Timing) -> f64 {
        self.access_ps
            .map_or(0.0, |limit| response.access_ps / limit)
            .max(self.slew_ps.map_or(0.0, |limit| response.slew_ps / limit))
    }
}

/// Worst-case output timing, from actual Liberty tables at all timing corners.
#[derive(Clone, Copy, Debug, Serialize)]
pub struct Timing {
    pub access_ps: f64,
    pub slew_ps: f64,
}

impl Timing {
    pub fn measured(views: &[Characterisation]) -> Result<Self, String> {
        let mut access_s = 0.0_f64;
        let mut slew_s = 0.0_f64;
        for arc in views.iter().flat_map(|v| &v.pins).flat_map(|p| &p.arcs) {
            access_s = access_s.max(arc.cell_rise.max()).max(arc.cell_fall.max());
            slew_s = slew_s
                .max(arc.rise_transition.max())
                .max(arc.fall_transition.max());
        }
        if !(access_s.is_finite() && access_s > 0.0 && slew_s.is_finite() && slew_s > 0.0) {
            return Err("characterisation gave no usable output delay and slew".into());
        }
        Ok(Self {
            access_ps: access_s * 1e12,
            slew_ps: slew_s * 1e12,
        })
    }
}

/// A tested setting and the sensitivity of the limiting timing budget per unit effort.
#[derive(Debug, Serialize)]
pub struct Attempt {
    pub options: SramOptions,
    pub timing: Option<Timing>,
    pub sensitivity: Option<f64>,
    pub error: Option<String>,
}

/// Evidence for the selected setting.
#[derive(Debug, Serialize)]
pub struct Sized {
    pub options: SramOptions,
    pub targets: Targets,
    pub timing: Timing,
    pub attempts: Vec<Attempt>,
}

/// Probes stronger drivers in each direction and follows the best finite-difference
/// sensitivity. Each point is compiled and measured by the calling flow. Limit the
/// search to four candidates beyond the initial setting.
pub fn search<T>(
    initial: SramOptions,
    initial_timing: Timing,
    initial_result: T,
    targets: Targets,
    mut measure: impl FnMut(SramOptions, usize) -> Result<(Timing, T), String>,
) -> Result<(Sized, T), String> {
    let mut options = initial;
    let mut timing = initial_timing;
    let mut result = initial_result;
    let mut attempts = vec![Attempt {
        options,
        timing: Some(timing),
        sensitivity: None,
        error: None,
    }];
    for step in [0.65, 0.0] {
        if targets.score(timing) <= 1.0 {
            break;
        }
        let mut best: Option<(SramOptions, Timing, T, f64)> = None;
        for candidate in [
            SramOptions {
                wordline_effort: (step * options.wordline_effort).max(1.0),
                ..options
            },
            SramOptions {
                bitline_effort: (step * options.bitline_effort).max(1.0),
                ..options
            },
        ] {
            if attempts.iter().any(|a| a.options == candidate) {
                continue;
            }
            match measure(candidate, attempts.len()) {
                Ok((point, value)) => {
                    let delta = options.wordline_effort - candidate.wordline_effort
                        + options.bitline_effort
                        - candidate.bitline_effort;
                    let score = targets.score(point);
                    let gradient = (targets.score(timing) - score) / delta;
                    attempts.push(Attempt {
                        options: candidate,
                        timing: Some(point),
                        sensitivity: Some(gradient),
                        error: None,
                    });
                    if gradient > 0.0
                        && best.as_ref().is_none_or(|(_, prior, _, g)| {
                            if score <= 1.0 || targets.score(*prior) <= 1.0 {
                                score < targets.score(*prior)
                            } else {
                                gradient > *g
                            }
                        })
                    {
                        best = Some((candidate, point, value, gradient));
                    }
                }
                Err(error) => attempts.push(Attempt {
                    options: candidate,
                    timing: None,
                    sensitivity: None,
                    error: Some(error),
                }),
            }
        }
        if let Some((selected, measured, value, _)) = best {
            (options, timing, result) = (selected, measured, value);
        }
    }
    if targets.score(timing) > 1.0 {
        let failures = attempts
            .iter()
            .filter_map(|a| a.error.as_deref())
            .collect::<Vec<_>>();
        return Err(format!(
            "sizing budgets were not reached after {} measurements: best access {:.3} ps, slew {:.3} ps{}",
            attempts.len(),
            timing.access_ps,
            timing.slew_ps,
            if failures.is_empty() {
                String::new()
            } else {
                format!("; {}", failures.join("; "))
            },
        ));
    }
    Ok((
        Sized {
            options,
            targets,
            timing,
            attempts,
        },
        result,
    ))
}
