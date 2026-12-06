// SPDX-License-Identifier: Apache-2.0
//! Gate-level simulation of a macro's netlist against its behavioural model.
//!
//! The functions of the cells come from the PDK's own Verilog models; RustSRAM only adds a
//! nominal output delay per cell so that events are ordered as in the circuit. The verdict
//! is the testbench's count of differing output samples under random stimulus, and the same
//! testbench must report mismatches for a netlist with one instance changed (the control).

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use rusteda_compute::device::DeviceChoice;
use rustsram_cells::{LeafLibrary, PinDir};
use rustsram_gen::netlist::{BlockKind, Design};
use rustsram_spec::{CheckRecord, CheckStatus, MemorySpec, Product};
use rustsram_tech::Tech;
use rustsram_views::verilog;

use crate::native::{self, Backend, SIM};
use crate::tools::{self, Limits, ToolError};

const SOURCES: &[&str] = &[
    "drawn.v",
    "cells_delayed.v",
    "gates.v",
    "blocks.v",
    "model.v",
    "tb.v",
];

/// Result of one simulation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SimCount {
    /// Output samples compared.
    pub checks: u64,
    /// Samples that differed.
    pub mismatches: u64,
    /// Output bits in those samples.
    pub bits: u64,
    /// Bits of them the behavioural model does not define, which were not compared.
    pub unknown: u64,
}

/// Largest share of the output bits the model may leave undefined in a run that counts: a
/// comparison in which the model says "unknown" most of the time shows nothing.
pub const MAX_UNKNOWN_SHARE: f64 = 0.25;

/// Simulates `design` against the behavioural model of `spec` for `cycles` random cycles.
/// Files are written to `dir`, which must exist.
pub fn simulate(
    spec: &MemorySpec,
    design: &Design,
    tech: &Tech,
    cells: &LeafLibrary,
    pdk_root: &Path,
    dir: &Path,
    cycles: u32,
    seed: u32,
) -> Result<SimCount, ToolError> {
    simulate_scattered(spec, design, tech, cells, pdk_root, dir, cycles, seed, None)
}

/// Spread of the per-instance delay factors of a scattered run: every cell is between
/// this much faster and this much slower than its nominal delay.
pub const DELAY_SPREAD: f64 = 0.4;
/// Scattered runs of a check, each with its own seed.
pub const SCATTER_RUNS: u32 = 6;

/// [`simulate`] with the delay of every cell instance scaled by its own factor between
/// `1 - spread` and `1 + spread` when `scatter` gives `(seed, spread)`.
#[allow(clippy::too_many_arguments)]
pub fn simulate_scattered(
    spec: &MemorySpec,
    design: &Design,
    tech: &Tech,
    cells: &LeafLibrary,
    pdk_root: &Path,
    dir: &Path,
    cycles: u32,
    seed: u32,
    scatter: Option<(u32, f64)>,
) -> Result<SimCount, ToolError> {
    simulate_with_options(
        spec,
        design,
        tech,
        cells,
        pdk_root,
        dir,
        cycles,
        seed,
        scatter,
        Backend::Referee,
        tools::default_threads(),
        DeviceChoice::from_env_or_default(),
    )
}

#[allow(clippy::too_many_arguments)]
fn simulate_with_options(
    spec: &MemorySpec,
    design: &Design,
    tech: &Tech,
    cells: &LeafLibrary,
    pdk_root: &Path,
    dir: &Path,
    cycles: u32,
    seed: u32,
    scatter: Option<(u32, f64)>,
    backend: Backend,
    threads: u32,
    device: DeviceChoice,
) -> Result<SimCount, ToolError> {
    let io = |source| ToolError::Io {
        tool: "filesystem".into(),
        source,
    };
    let mut delay_ps = BTreeMap::new();
    for role in tech.stdcells.roles.values() {
        delay_ps.insert(role.cell.clone(), role.sim_delay_ps);
    }
    let mut pins = BTreeMap::new();
    for cell in design.cell_counts().keys() {
        let leaf = cells.get(cell).map_err(|e| ToolError::Io {
            tool: "cells".into(),
            source: std::io::Error::other(e.to_string()),
        })?;
        // The pins of a drawn cell that are not outputs are switch terminals.
        let drawn = cells.is_drawn(cell);
        let list: Vec<(String, verilog::WrapDir)> = leaf
            .lef
            .pins
            .iter()
            .filter(|p| tech.stdcells.supply_of(&p.name).is_none())
            .map(|p| {
                let dir = match p.dir {
                    PinDir::Output => verilog::WrapDir::Out,
                    PinDir::Inout if drawn => verilog::WrapDir::InOut,
                    _ => verilog::WrapDir::In,
                };
                (p.name.clone(), dir)
            })
            .collect();
        pins.insert(cell.clone(), list);
    }
    let dut = format!("{}_gates", spec.name);
    let reference = format!("{}_model", spec.name);
    fs::write(
        dir.join("cells_delayed.v"),
        verilog::delayed_cells(design, "__d", &delay_ps, &pins),
    )
    .map_err(io)?;
    fs::write(
        dir.join("gates.v"),
        verilog::structural_scaled(design, &dut, "__d", scatter),
    )
    .map_err(io)?;
    fs::write(dir.join("model.v"), model(spec, design, &reference)).map_err(io)?;
    // Hard blocks are simulated by logic models of their own.
    let mut blocks = String::new();
    for block in &design.blocks {
        match block.kind {
            BlockKind::BitcellArray {
                rows,
                columns,
                reference_columns,
                ports,
            } => {
                blocks.push_str(&verilog::array_model_ports(
                    &block.cell,
                    rows,
                    columns,
                    reference_columns,
                    ports,
                    &tech.stdcells.power,
                    &tech.stdcells.ground,
                    verilog::ARRAY_PULL_PS,
                ));
            }
        }
    }
    fs::write(dir.join("blocks.v"), blocks).map_err(io)?;
    fs::write(dir.join("drawn.v"), cells.drawn_verilog()).map_err(io)?;
    // 40 ns period: far above the nominal delays, so only the order of events matters.
    let bench = match backend {
        Backend::Native => verilog::native_testbench,
        Backend::Referee => verilog::testbench,
    };
    fs::write(
        dir.join("tb.v"),
        bench(spec, design, &dut, &reference, cycles, 40_000, seed),
    )
    .map_err(io)?;
    if backend == Backend::Native {
        let text = native::simulate_logic(tech, pdk_root, dir, SOURCES, threads, device)?;
        return parse_result(&text).ok_or_else(|| {
            native::tool_error(
                SIM,
                format!(
                    "no testbench result in {}",
                    dir.join("rustsim.log").display()
                ),
            )
        });
    }
    let mut args: Vec<String> = vec![
        "-g2005".into(),
        "-o".into(),
        "sim.vvp".into(),
        "-s".into(),
        "tb".into(),
    ];
    for name in &tech.stdcells.verilog_defines {
        args.push(format!("-D{name}"));
    }
    for file in &tech.stdcells.verilog {
        args.push(pdk_root.join(file).display().to_string());
    }
    for &file in SOURCES {
        args.push(file.into());
    }
    tools::run(
        "iverilog",
        &args,
        dir,
        &dir.join("iverilog.log"),
        Limits::SMALL,
    )?;
    let run = tools::run(
        "vvp",
        &["-n".into(), "sim.vvp".into()],
        dir,
        &dir.join("vvp.log"),
        Limits::SMALL,
    )?;
    let text = fs::read_to_string(&run.log).map_err(io)?;
    parse_result(&text).ok_or_else(|| ToolError::Failed {
        tool: "vvp".into(),
        status: 0,
        log: run.log,
    })
}

/// The behavioural model of `spec`.
pub fn model(spec: &MemorySpec, design: &Design, module: &str) -> String {
    match spec.product {
        Product::Regfile => verilog::behavioral(spec, design, module),
        Product::Sram => verilog::sram_behavioral(spec, design, module),
    }
}

/// Simulates the flip-flop RTL of `spec` against its behavioural model for `cycles` random
/// cycles: the RTL whose synthesis gives the area a macro is compared with must describe
/// the same memory.
pub fn simulate_rtl(
    spec: &MemorySpec,
    design: &Design,
    dir: &Path,
    cycles: u32,
    seed: u32,
) -> Result<SimCount, ToolError> {
    let io = |source| ToolError::Io {
        tool: "filesystem".into(),
        source,
    };
    fs::create_dir_all(dir).map_err(io)?;
    let dut = format!("{}_rtl", spec.name);
    let reference = format!("{}_model", spec.name);
    fs::write(dir.join("rtl.v"), verilog::rtl(spec, design, &dut)).map_err(io)?;
    fs::write(
        dir.join("model.v"),
        verilog::behavioral(spec, design, &reference),
    )
    .map_err(io)?;
    fs::write(
        dir.join("tb.v"),
        verilog::testbench(spec, design, &dut, &reference, cycles, 40_000, seed),
    )
    .map_err(io)?;
    let args: Vec<String> = [
        "-g2005", "-o", "sim.vvp", "-s", "tb", "rtl.v", "model.v", "tb.v",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    tools::run(
        "iverilog",
        &args,
        dir,
        &dir.join("iverilog.log"),
        Limits::SMALL,
    )?;
    let run = tools::run(
        "vvp",
        &["-n".into(), "sim.vvp".into()],
        dir,
        &dir.join("vvp.log"),
        Limits::SMALL,
    )?;
    let text = fs::read_to_string(&run.log).map_err(io)?;
    parse_result(&text).ok_or_else(|| ToolError::Failed {
        tool: "vvp".into(),
        status: 0,
        log: run.log,
    })
}

fn parse_result(text: &str) -> Option<SimCount> {
    let line = text.lines().find(|l| l.starts_with("RESULT "))?;
    let field = |key: &str| -> Option<u64> {
        line.split_whitespace()
            .find_map(|t| t.strip_prefix(key))
            .and_then(|v| v.parse().ok())
    };
    Some(SimCount {
        checks: field("checks=")?,
        mismatches: field("mismatches=")?,
        bits: field("bits=").unwrap_or(0),
        unknown: field("unknown=").unwrap_or(0),
    })
}

/// A copy of the design with one small wiring defect that a random test must notice.
///
/// * Register file: the outputs of the first and the last storage cell are crossed.
/// * SRAM: the two write drivers of the first column are crossed, so that column stores the
///   complement of what is written and reads back wrong.
pub fn defect_control(design: &Design) -> Option<Design> {
    let mut broken = design.clone();
    let (first, last, p_first, p_last) = if design.blocks.is_empty() {
        let latches: Vec<usize> = broken
            .insts
            .iter()
            .enumerate()
            .filter(|(_, i)| i.name.starts_with("u_bit_"))
            .map(|(i, _)| i)
            .collect();
        let (&first, &last) = (latches.first()?, latches.last()?);
        let q = |i: usize| design.insts[i].pins.iter().position(|(pin, _)| pin == "Q");
        (first, last, q(first)?, q(last)?)
    } else {
        // The first port of a memory with two, which writes: its drivers carry the port's
        // prefix.
        let find = |name: &str| {
            broken.insts.iter().position(|i| {
                ["u_", "u_a_", "u_w_"]
                    .iter()
                    .any(|prefix| i.name == format!("{prefix}{name}"))
            })
        };
        match (find("dt0"), find("dc0"), find("pm0")) {
            (Some(t), Some(c), _) => {
                let bitline = |i: usize, suffix: &str| {
                    design.insts[i]
                        .pins
                        .iter()
                        .position(|(_, net)| design.nets[net.0 as usize].ends_with(suffix))
                };
                (t, c, bitline(t, "_blt0")?, bitline(c, "_blc0")?)
            }
            (_, _, Some(pm)) => {
                // The drawn periphery: the first column's precharge and write multiplexer
                // with its bitlines swapped, which writes that column inverted.
                let pins = &mut broken.insts[pm].pins;
                let t = pins.iter().position(|(p, _)| p == "BLT")?;
                let c = pins.iter().position(|(p, _)| p == "BLC")?;
                let (nt, nc) = (pins[t].1, pins[c].1);
                pins[t].1 = nc;
                pins[c].1 = nt;
                return Some(broken);
            }
            _ => return None,
        }
    };
    if first == last {
        return None;
    }
    let (a, b) = (
        broken.insts[first].pins[p_first].1,
        broken.insts[last].pins[p_last].1,
    );
    broken.insts[first].pins[p_first].1 = b;
    broken.insts[last].pins[p_last].1 = a;
    Some(broken)
}

/// Runs the simulation and its control and returns the check record.
pub fn check(
    spec: &MemorySpec,
    design: &Design,
    tech: &Tech,
    cells: &LeafLibrary,
    pdk_root: &Path,
    dir: &Path,
    cycles: u32,
) -> CheckRecord {
    check_with_backend(
        spec,
        design,
        tech,
        cells,
        pdk_root,
        dir,
        cycles,
        Backend::Referee,
    )
}

/// Runs the gate testbench, delay-scatter runs and a topology mutant using the selected simulator.
#[allow(clippy::too_many_arguments)]
pub fn check_with_backend(
    spec: &MemorySpec,
    design: &Design,
    tech: &Tech,
    cells: &LeafLibrary,
    pdk_root: &Path,
    dir: &Path,
    cycles: u32,
    backend: Backend,
) -> CheckRecord {
    check_with_options(
        spec,
        design,
        tech,
        cells,
        pdk_root,
        dir,
        cycles,
        backend,
        tools::default_threads(),
        DeviceChoice::from_env_or_default(),
    )
}

/// [`check_with_backend`] with explicit worker thread budget and compute device policy for
/// native `rustsim` runs.
#[allow(clippy::too_many_arguments)]
pub fn check_with_options(
    spec: &MemorySpec,
    design: &Design,
    tech: &Tech,
    cells: &LeafLibrary,
    pdk_root: &Path,
    dir: &Path,
    cycles: u32,
    backend: Backend,
    threads: u32,
    device: DeviceChoice,
) -> CheckRecord {
    let mut record = check_impl(
        spec, design, tech, cells, pdk_root, dir, cycles, backend, threads, device,
    );
    if backend == Backend::Native {
        let dirs = [dir.join("gates"), dir.join("control")]
            .into_iter()
            .chain((1..=SCATTER_RUNS).map(|run| dir.join(format!("scatter{run}"))));
        let files: Vec<_> = dirs
            .flat_map(|d| [d.join("rustsim.json"), d.join("rustsim.log")])
            .collect();
        let paths: Vec<_> = files.iter().map(|p| p.as_path()).collect();
        record.evidence = crate::gates::evidence(dir.parent().unwrap_or(dir), &paths);
        if record.status == CheckStatus::Passed && record.control_rejected != Some(true) {
            record.status = CheckStatus::Unverified;
            record.summary = "the gate simulation did not reject its wiring mutant".into();
        }
    }
    record
}

#[allow(clippy::too_many_arguments)]
fn check_impl(
    spec: &MemorySpec,
    design: &Design,
    tech: &Tech,
    cells: &LeafLibrary,
    pdk_root: &Path,
    dir: &Path,
    cycles: u32,
    backend: Backend,
    threads: u32,
    device: DeviceChoice,
) -> CheckRecord {
    let mut record = CheckRecord::unverified("not run");
    record.scope.insert(
        "stimulus".into(),
        format!(
            "{cycles} random cycles after one write to every word{}, seed 1",
            if spec.product == Product::Sram {
                " and one read of every word"
            } else {
                ""
            }
        ),
    );
    record
        .scope
        .insert("cell_models".into(), tech.stdcells.verilog.join(" "));
    record.scope.insert(
        "timing".into(),
        "nominal per-cell delays; not a timing check".into(),
    );
    let (tool, flag) = match backend {
        Backend::Native => (SIM, "--version"),
        Backend::Referee => ("iverilog", "-V"),
    };
    let version = match tools::version(tool, &[flag]) {
        Ok(v) => v,
        Err(e) => {
            record.summary = e.to_string();
            return record;
        }
    };
    record.tool = version;
    let main_dir = dir.join("gates");
    let control_dir = dir.join("control");
    for d in [&main_dir, &control_dir] {
        if let Err(e) = fs::create_dir_all(d) {
            record.summary = format!("{}: {e}", d.display());
            return record;
        }
    }
    let simulate = |design: &Design, dir: &Path, scatter| {
        simulate_with_options(
            spec, design, tech, cells, pdk_root, dir, cycles, 1, scatter, backend, threads, device,
        )
    };
    match simulate(design, &main_dir, None) {
        Ok(count) => {
            record.values.insert("checks".into(), count.checks as f64);
            record
                .values
                .insert("mismatches".into(), count.mismatches as f64);
            record.values.insert("bits".into(), count.bits as f64);
            record
                .values
                .insert("unknown_bits".into(), count.unknown as f64);
            if count.checks == 0 {
                record.summary = "the testbench compared nothing".into();
                return record;
            }
            if count.unknown as f64 > MAX_UNKNOWN_SHARE * count.bits as f64 {
                record.summary = format!(
                    "the behavioural model left {} of {} output bits undefined: too few were compared",
                    count.unknown, count.bits
                );
                return record;
            }
            record.status = if count.mismatches == 0 {
                CheckStatus::Passed
            } else {
                CheckStatus::Failed
            };
            record.summary = format!(
                "{} of {} output samples differ from the behavioural model",
                count.mismatches, count.checks
            );
            if count.unknown > 0 {
                record.summary.push_str(&format!(
                    " ({} of {} bits undefined by the model and not compared)",
                    count.unknown, count.bits
                ));
            }
        }
        Err(e) => {
            record.summary = e.to_string();
            return record;
        }
    }
    // The same comparison with every cell faster or slower by its own factor: a netlist
    // that only works because two paths happen to take the same nominal time fails here.
    record.scope.insert(
        "delay_scatter".into(),
        format!(
            "{SCATTER_RUNS} more runs with the delay of every cell instance scaled by its own factor between {:.1} and {:.1}",
            1.0 - DELAY_SPREAD,
            1.0 + DELAY_SPREAD
        ),
    );
    for run in 1..=SCATTER_RUNS {
        let scatter_dir = dir.join(format!("scatter{run}"));
        if let Err(e) = fs::create_dir_all(&scatter_dir) {
            record.status = CheckStatus::Unverified;
            record.summary = format!("{}: {e}", scatter_dir.display());
            return record;
        }
        match simulate(design, &scatter_dir, Some((run, DELAY_SPREAD))) {
            Ok(count) => {
                record
                    .values
                    .insert(format!("scatter{run}.mismatches"), count.mismatches as f64);
                if count.mismatches > 0 && record.status == CheckStatus::Passed {
                    record.status = CheckStatus::Failed;
                    record.summary = format!(
                        "{} of {} output samples differ from the behavioural model with scattered cell delays (run {run})",
                        count.mismatches, count.checks
                    );
                }
            }
            Err(e) => {
                record.status = CheckStatus::Unverified;
                record.summary = format!("scattered run {run}: {e}");
                return record;
            }
        }
    }
    record.control_rejected = match defect_control(design) {
        None => None,
        Some(broken) => match simulate(&broken, &control_dir, None) {
            Ok(count) => {
                record
                    .values
                    .insert("control_mismatches".into(), count.mismatches as f64);
                Some(count.mismatches > 0)
            }
            Err(_) => None,
        },
    };
    record
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn result_line_is_parsed() {
        assert_eq!(
            parse_result("x\nRESULT checks=12 mismatches=3\n"),
            Some(SimCount {
                checks: 12,
                mismatches: 3,
                bits: 0,
                unknown: 0
            })
        );
        assert_eq!(
            parse_result("RESULT checks=12 mismatches=0 bits=96 unknown=5\n"),
            Some(SimCount {
                checks: 12,
                mismatches: 0,
                bits: 96,
                unknown: 5
            })
        );
        assert_eq!(parse_result("no result"), None);
    }
}
