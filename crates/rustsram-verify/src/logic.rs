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

use rustsram_cells::{LeafLibrary, PinDir};
use rustsram_gen::netlist::{BlockKind, Design};
use rustsram_spec::{CheckRecord, CheckStatus, MemorySpec, Product};
use rustsram_tech::Tech;
use rustsram_views::verilog;

use crate::tools::{self, Limits, ToolError};

/// Result of one simulation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SimCount {
    /// Output samples compared.
    pub checks: u64,
    /// Samples that differed.
    pub mismatches: u64,
}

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
        let list: Vec<(String, bool)> = leaf
            .lef
            .pins
            .iter()
            .filter(|p| p.name != tech.stdcells.power && p.name != tech.stdcells.ground)
            .map(|p| (p.name.clone(), p.dir == PinDir::Output))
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
        verilog::structural(design, &dut, "__d"),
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
            } => {
                blocks.push_str(&verilog::array_model(
                    &block.cell,
                    rows,
                    columns,
                    reference_columns,
                    &tech.stdcells.power,
                    &tech.stdcells.ground,
                    verilog::ARRAY_PULL_PS,
                ));
            }
        }
    }
    fs::write(dir.join("blocks.v"), blocks).map_err(io)?;
    // 40 ns period: far above the nominal delays, so only the order of events matters.
    fs::write(
        dir.join("tb.v"),
        verilog::testbench(spec, design, &dut, &reference, cycles, 40_000, seed),
    )
    .map_err(io)?;
    let mut args: Vec<String> = vec![
        "-g2005".into(),
        "-o".into(),
        "sim.vvp".into(),
        "-s".into(),
        "tb".into(),
    ];
    for file in &tech.stdcells.verilog {
        args.push(pdk_root.join(file).display().to_string());
    }
    for file in ["cells_delayed.v", "gates.v", "blocks.v", "model.v", "tb.v"] {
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
    })
}

/// A copy of the design with one small wiring defect that a random test must notice.
///
/// * Register file: the outputs of the first and the last storage cell are crossed.
/// * SRAM: the two write drivers of the first column are crossed, so that column stores the
///   complement of what is written and reads back wrong.
pub fn defect_control(design: &Design) -> Option<Design> {
    let mut broken = design.clone();
    let (first, last, pin) = if design.blocks.is_empty() {
        let latches: Vec<usize> = broken
            .insts
            .iter()
            .enumerate()
            .filter(|(_, i)| i.name.starts_with("u_bit_"))
            .map(|(i, _)| i)
            .collect();
        (*latches.first()?, *latches.last()?, "Q")
    } else {
        let find = |name: &str| broken.insts.iter().position(|i| i.name == name);
        (find("u_dt0")?, find("u_dc0")?, "Z")
    };
    if first == last {
        return None;
    }
    let p_first = broken.insts[first]
        .pins
        .iter()
        .position(|(p, _)| p == pin)?;
    let p_last = broken.insts[last].pins.iter().position(|(p, _)| p == pin)?;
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
    let mut record = CheckRecord::unverified("not run");
    record.scope.insert(
        "stimulus".into(),
        format!("{cycles} random cycles after one write to every word, seed 1"),
    );
    record
        .scope
        .insert("cell_models".into(), tech.stdcells.verilog.join(" "));
    record.scope.insert(
        "timing".into(),
        "nominal per-cell delays; not a timing check".into(),
    );
    let version = match tools::version("iverilog", &["-V"]) {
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
    match simulate(spec, design, tech, cells, pdk_root, &main_dir, cycles, 1) {
        Ok(count) => {
            record.values.insert("checks".into(), count.checks as f64);
            record
                .values
                .insert("mismatches".into(), count.mismatches as f64);
            if count.checks == 0 {
                record.summary = "the testbench compared nothing".into();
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
        }
        Err(e) => {
            record.summary = e.to_string();
            return record;
        }
    }
    record.control_rejected = match defect_control(design) {
        None => None,
        Some(broken) => match simulate(
            spec,
            &broken,
            tech,
            cells,
            pdk_root,
            &control_dir,
            cycles,
            1,
        ) {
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
                mismatches: 3
            })
        );
        assert_eq!(parse_result("no result"), None);
    }
}
