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
use rustsram_gen::netlist::BlockKind;
use rustsram_gen::physical::Macro;
use rustsram_spec::{MemorySpec, Product};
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
pub fn build(
    spec: &MemorySpec,
    m: &Macro,
    tech: &Tech,
    cells: &LeafLibrary,
    pdk_root: &Path,
) -> Result<BTreeMap<&'static str, Vec<u8>>, ViewError> {
    let read = |rel: &str| {
        let path = pdk_root.join(rel);
        fs::read_to_string(&path).map_err(|source| ViewError::Io {
            path: path.display().to_string(),
            source,
        })
    };
    let (power, ground) = (tech.stdcells.power.as_str(), tech.stdcells.ground.as_str());
    // The subcircuits and logic models of the hard blocks.
    let (mut lvs_blocks, mut sim_blocks, mut logic_blocks) =
        (String::new(), String::new(), String::new());
    for block in &m.design.blocks {
        match block.kind {
            BlockKind::BitcellArray {
                rows,
                columns,
                reference_columns,
            } => {
                let kit = tech.bitcell_kit.as_ref().ok_or_else(|| {
                    ViewError::Spice(spice::SpiceError::MissingSubckt(block.cell.clone()))
                })?;
                let all = columns + reference_columns;
                lvs_blocks.push_str(&spice::kit_array(
                    kit,
                    &block.cell,
                    rows,
                    all,
                    power,
                    ground,
                    spice::KitView::Lvs,
                ));
                sim_blocks.push_str(&spice::kit_array(
                    kit,
                    &block.cell,
                    rows,
                    all,
                    power,
                    ground,
                    spice::KitView::Schematic {
                        bitline_f: 0.0,
                        wordline_f: 0.0,
                    },
                ));
                logic_blocks.push_str(&verilog::array_model(
                    &block.cell,
                    rows,
                    columns,
                    reference_columns,
                    power,
                    ground,
                    verilog::ARRAY_PULL_PS,
                ));
            }
        }
    }
    let mut out = BTreeMap::new();
    out.insert("gds", gds::write(&m.layout, cells.units)?);
    out.insert("lef", lef::write(m, tech).into_bytes());
    out.insert(
        "cdl",
        spice::standalone_with(
            &m.design,
            &read(&tech.stdcells.cdl)?,
            power,
            ground,
            "LVS netlist",
            &lvs_blocks,
        )?
        .into_bytes(),
    );
    out.insert(
        "spice",
        spice::standalone_with(
            &m.design,
            &read(&tech.stdcells.spice)?,
            power,
            ground,
            "Simulation netlist",
            &sim_blocks,
        )?
        .into_bytes(),
    );
    let model = match spec.product {
        Product::Regfile => verilog::behavioral(spec, &m.design, &m.name),
        Product::Sram => verilog::sram_behavioral(spec, &m.design, &m.name),
    };
    out.insert("verilog", model.into_bytes());
    let mut gates = m.design.clone();
    gates.insts.retain(|i| !i.pins.is_empty());
    let mut structural = verilog::structural(&gates, &format!("{}_gates", m.name), "");
    structural.push_str(&logic_blocks);
    out.insert("verilog_gates", structural.into_bytes());
    Ok(out)
}
