// SPDX-License-Identifier: Apache-2.0
//! The views of a compiled macro: GDS, LEF, the netlists for LVS and simulation, and the
//! Verilog model.

pub mod lef;
pub mod spice;
pub mod verilog;

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use rustsram_cells::{LeafLibrary, gds};
use rustsram_gen::physical::Macro;
use rustsram_spec::MemorySpec;
use rustsram_tech::Tech;

/// Errors of writing the views.
#[derive(Debug, thiserror::Error)]
pub enum ViewError {
    /// A PDK file could not be read.
    #[error("cannot read {path}: {source}")]
    Io {
        /// File that failed.
        path: String,
        /// Underlying error.
        source: std::io::Error,
    },
    /// The layout could not be written.
    #[error("GDS: {0}")]
    Gds(#[from] gds::GdsError),
    /// A netlist could not be written.
    #[error("netlist: {0}")]
    Spice(#[from] spice::SpiceError),
}

/// File name of each view of a macro, by view key.
pub fn file_names(name: &str) -> BTreeMap<&'static str, String> {
    BTreeMap::from([
        ("gds", format!("{name}.gds")),
        ("lef", format!("{name}.lef")),
        ("cdl", format!("{name}.cdl")),
        ("spice", format!("{name}.spice")),
        ("verilog", format!("{name}.v")),
        ("verilog_gates", format!("{name}.gates.v")),
    ])
}

/// All views of a macro as file contents, by view key (see [`file_names`]).
///
/// The netlists are standalone: they carry the PDK subcircuits of the cells they use.
pub fn build(spec: &MemorySpec, m: &Macro, tech: &Tech, cells: &LeafLibrary, pdk_root: &Path) -> Result<BTreeMap<&'static str, Vec<u8>>, ViewError> {
    let read = |rel: &str| {
        let path = pdk_root.join(rel);
        fs::read_to_string(&path).map_err(|source| ViewError::Io { path: path.display().to_string(), source })
    };
    let (power, ground) = (tech.stdcells.power.as_str(), tech.stdcells.ground.as_str());
    let mut out = BTreeMap::new();
    out.insert("gds", gds::write(&m.layout, cells.units)?);
    out.insert("lef", lef::write(m, tech).into_bytes());
    out.insert("cdl", spice::standalone(&m.design, &read(&tech.stdcells.cdl)?, power, ground, "LVS netlist")?.into_bytes());
    out.insert("spice", spice::standalone(&m.design, &read(&tech.stdcells.spice)?, power, ground, "Simulation netlist")?.into_bytes());
    out.insert("verilog", verilog::behavioral(spec, &m.design, &m.name).into_bytes());
    let mut gates = m.design.clone();
    gates.insts.retain(|i| !i.pins.is_empty());
    out.insert("verilog_gates", verilog::structural(&gates, &format!("{}_gates", m.name), "").into_bytes());
    Ok(out)
}
