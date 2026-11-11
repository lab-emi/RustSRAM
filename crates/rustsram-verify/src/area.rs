// SPDX-License-Identifier: Apache-2.0
//! The area of a compiled register file against the same memory synthesised from RTL.
//!
//! The RTL is the flip-flop description a design uses when it has no memory macro
//! ([`rustsram_views::verilog::rtl`]). RustSys synthesises it for minimum area with the
//! PDK's standard cells; RustSys is run as a separate program and its report is read.
//!
//! Two numbers of the macro are compared with the synthesised cell area. The cell area of
//! the macro compares like with like. The outline of the macro is the stricter number: it
//! holds the placed cells with their routing, power stripes, pins and fill, while the
//! synthesised netlist has none of that yet.

use std::fs;
use std::path::{Path, PathBuf};

use rustsram_cells::LeafLibrary;
use rustsram_gen::netlist::Design;
use rustsram_gen::physical::Macro;
use rustsram_spec::MemorySpec;
use rustsram_tech::Tech;
use rustsram_views::verilog;

use crate::tools::{self, Limits, ToolError};

/// The synthesis result of one memory.
#[derive(Clone, Debug, serde::Serialize)]
pub struct Synthesis {
    /// Version line of the synthesis tool.
    pub tool: String,
    /// Liberty file the cells were taken from.
    pub liberty: String,
    /// Total cell area in square micrometres.
    pub cell_area_um2: f64,
    /// Cells.
    pub cells: u64,
    /// Sequential cells.
    pub sequential_cells: u64,
    /// Wall-clock seconds.
    pub wall_s: f64,
}

fn io(source: std::io::Error) -> ToolError {
    ToolError::Io {
        tool: "filesystem".into(),
        source,
    }
}

/// The Liberty file of the standard cells at the typical corner (the first corner when
/// none is named `typ`).
pub fn typical_liberty(tech: &Tech, pdk_root: &Path) -> Option<PathBuf> {
    let corner = tech
        .corners
        .iter()
        .find(|c| c.name == "typ")
        .or(tech.corners.first())?;
    Some(
        pdk_root.join(
            tech.stdcells
                .liberty
                .replace("{corner}", &corner.stdcell_liberty),
        ),
    )
}

/// Synthesises the RTL of `spec` with the RustSys executable `rustsys` for minimum area.
/// Files go to `dir`.
pub fn synthesize(
    spec: &MemorySpec,
    design: &Design,
    tech: &Tech,
    pdk_root: &Path,
    rustsys: &Path,
    dir: &Path,
    threads: u32,
) -> Result<Synthesis, ToolError> {
    let tool = rustsys.display().to_string();
    let other = |message: String| ToolError::Io {
        tool: tool.clone(),
        source: std::io::Error::other(message),
    };
    if !rustsys.is_file() {
        return Err(ToolError::Missing(tool.clone()));
    }
    fs::create_dir_all(dir).map_err(io)?;
    let dir = &dir.canonicalize().map_err(io)?;
    let liberty = typical_liberty(tech, pdk_root)
        .ok_or_else(|| other("the technology lists no corner".into()))?;
    fs::write(dir.join("rtl.v"), verilog::rtl(spec, design, &spec.name)).map_err(io)?;
    let runs = dir.join("runs");
    if runs.exists() {
        fs::remove_dir_all(&runs).map_err(io)?;
    }
    let args: Vec<String> = vec![
        "--runs-root".into(),
        "runs".into(),
        "--threads".into(),
        threads.max(1).to_string(),
        "-q".into(),
        "synth".into(),
        "--lib".into(),
        liberty.display().to_string(),
        "--goal".into(),
        "area".into(),
        "--top".into(),
        spec.name.clone(),
        "--record".into(),
        "rtl.v".into(),
    ];
    let run = tools::run(&tool, &args, dir, &dir.join("rustsys.log"), Limits::DECK)?;
    let mut reports: Vec<PathBuf> = fs::read_dir(&runs)
        .map_err(io)?
        .filter_map(|e| e.ok())
        .map(|e| e.path().join("report.json"))
        .filter(|p| p.is_file())
        .collect();
    reports.sort();
    let report = reports
        .pop()
        .ok_or_else(|| other("no synthesis report was written".into()))?;
    let value: serde_json::Value = serde_json::from_str(&fs::read_to_string(&report).map_err(io)?)
        .map_err(|e| other(format!("{}: {e}", report.display())))?;
    let number = |key: &str| {
        value
            .get(key)
            .and_then(serde_json::Value::as_f64)
            .ok_or_else(|| other(format!("{}: no {key}", report.display())))
    };
    if value.get("top").and_then(serde_json::Value::as_str) != Some(spec.name.as_str()) {
        return Err(other(format!(
            "{}: not a report of {}",
            report.display(),
            spec.name
        )));
    }
    let sequential = number("sequential_cells")?;
    let combinational = number("combinational_cells")?;
    let version = tools::version(&tool, &["--version"]).unwrap_or_default();
    Ok(Synthesis {
        tool: version,
        liberty: liberty.display().to_string(),
        cell_area_um2: number("area")?,
        cells: (sequential + combinational) as u64,
        sequential_cells: sequential as u64,
        wall_s: run.wall_s,
    })
}

/// Areas of a compiled macro in square micrometres: `(outline, cells without fill)`.
pub fn macro_area(m: &Macro, tech: &Tech, cells: &LeafLibrary) -> Result<(f64, f64), String> {
    let um2 = (tech.dbu_per_um as f64) * (tech.dbu_per_um as f64);
    let outline = m.floorplan.width as f64 * m.floorplan.height as f64 / um2;
    let mut cell_area = 0.0;
    for inst in m.design.insts.iter().filter(|i| !i.pins.is_empty()) {
        let leaf = cells.get(&inst.cell).map_err(|e| e.to_string())?;
        cell_area += leaf.width as f64 * leaf.height as f64 / um2;
    }
    Ok((outline, cell_area))
}
