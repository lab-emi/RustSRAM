// SPDX-License-Identifier: Apache-2.0
//! Leaf cells of a memory: imported from the PDK or drawn by generators.
//!
//! * [`layout`]: the hierarchical layout database.
//! * [`gds`]: GDSII reader and writer.
//! * [`lef`]: reader for cell abstracts.
//! * [`LeafLibrary`]: the cells of one PDK library with layout, abstract and the drawn
//!   metal the router has to respect.

pub mod gds;
pub mod layout;
pub mod lef;

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use rustsram_tech::{Dbu, Rect, Tech};

pub use layout::{Cell, CellId, Geometry, Inst, Label, Library, Shape};
pub use lef::{LefMacro, LefPin, PinDir, PinUse};

/// Errors of loading leaf cells.
#[derive(Debug, thiserror::Error)]
pub enum CellError {
    /// A PDK file could not be read.
    #[error("cannot read {path}: {source}")]
    Io {
        /// File that failed.
        path: String,
        /// Underlying error.
        source: std::io::Error,
    },
    /// The GDS could not be parsed.
    #[error("{path}: {source}")]
    Gds {
        /// File that failed.
        path: String,
        /// Underlying error.
        source: gds::GdsError,
    },
    /// The LEF could not be parsed.
    #[error("{path}: {source}")]
    Lef {
        /// File that failed.
        path: String,
        /// Underlying error.
        source: lef::LefError,
    },
    /// A cell is missing or inconsistent between its views.
    #[error("cell {cell}: {message}")]
    Cell {
        /// Cell name.
        cell: String,
        /// What is wrong.
        message: String,
    },
}

/// One leaf cell as placement and routing see it.
#[derive(Clone, Debug)]
pub struct LeafCell {
    /// Cell name.
    pub name: String,
    /// Width of the placement outline.
    pub width: Dbu,
    /// Height of the placement outline.
    pub height: Dbu,
    /// Abstract: pins and obstructions.
    pub lef: LefMacro,
    /// Drawn metal by routing-layer name, flattened to rectangles in cell coordinates.
    /// Each rectangle carries the index of the pin it belongs to (it overlaps a pin shape
    /// of the abstract on the same layer, directly or through other rectangles), or `None`
    /// for metal of an internal net.
    pub metal: BTreeMap<String, Vec<(Rect, Option<usize>)>>,
}

impl LeafCell {
    /// Index of the named pin.
    pub fn pin_index(&self, name: &str) -> Option<usize> {
        self.lef.pins.iter().position(|p| p.name == name)
    }
}

/// The cells of one PDK cell library.
#[derive(Debug)]
pub struct LeafLibrary {
    /// Layouts of all cells.
    pub layout: Library,
    /// Units of the layout stream.
    pub units: gds::Units,
    cells: BTreeMap<String, LeafCell>,
}

/// GDS streams above this size are refused; the SG13G2 cell library is 5 MiB.
const GDS_BUDGET: u64 = 256 * 1024 * 1024;
/// LEF texts above this size are refused.
const LEF_BUDGET: u64 = 64 * 1024 * 1024;
/// Rectangles of drawn metal per cell and layer.
const METAL_RECTS_PER_CELL: usize = 20_000;

impl LeafLibrary {
    /// Loads the standard-cell library of a PDK installed at `pdk_root`.
    ///
    /// Peak memory is a small multiple of the GDS and LEF sizes (both capped).
    pub fn load_stdcells(tech: &Tech, pdk_root: &Path) -> Result<Self, CellError> {
        let gds_path = pdk_root.join(&tech.stdcells.gds);
        let lef_path = pdk_root.join(&tech.stdcells.lef);
        let (layout, units) = gds::read_file(&gds_path, GDS_BUDGET)
            .map_err(|source| CellError::Gds { path: gds_path.display().to_string(), source })?;
        let size = fs::metadata(&lef_path)
            .map_err(|source| CellError::Io { path: lef_path.display().to_string(), source })?
            .len();
        if size > LEF_BUDGET {
            return Err(CellError::Cell {
                cell: String::new(),
                message: format!("LEF of {size} bytes exceeds the budget of {LEF_BUDGET}"),
            });
        }
        let text = fs::read_to_string(&lef_path)
            .map_err(|source| CellError::Io { path: lef_path.display().to_string(), source })?;
        let macros = lef::parse(&text, tech.dbu_per_um, 4096)
            .map_err(|source| CellError::Lef { path: lef_path.display().to_string(), source })?;
        let expected = 1e-6 / tech.dbu_per_um as f64;
        if (units.meters_per_dbu - expected).abs() > expected * 1e-9 {
            return Err(CellError::Cell {
                cell: String::new(),
                message: format!(
                    "GDS database unit {} m differs from the technology's {expected} m",
                    units.meters_per_dbu
                ),
            });
        }
        let mut cells = BTreeMap::new();
        for (name, lef) in macros {
            let Some(id) = layout.id(&name) else {
                continue; // an abstract without layout cannot be placed; `get` reports it
            };
            let mut metal = BTreeMap::new();
            for layer in &tech.routing {
                let rects = layout
                    .flat_rects(id, tech.drawing(&layer.name), METAL_RECTS_PER_CELL)
                    .map_err(|message| CellError::Cell { cell: name.clone(), message })?;
                if rects.is_empty() {
                    continue;
                }
                metal.insert(layer.name.clone(), assign_pins(&rects, &lef, &layer.name));
            }
            cells.insert(name.clone(), LeafCell { name, width: lef.width, height: lef.height, lef, metal });
        }
        Ok(Self { layout, units, cells })
    }

    /// The named cell.
    pub fn get(&self, name: &str) -> Result<&LeafCell, CellError> {
        self.cells.get(name).ok_or_else(|| CellError::Cell {
            cell: name.to_string(),
            message: "not in the cell library (needs both a LEF abstract and a GDS layout)".into(),
        })
    }

    /// Names of all cells.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.cells.keys().map(String::as_str)
    }
}

/// Labels each drawn rectangle with the pin whose abstract shapes it is connected to on the
/// same layer. Connected means overlapping or abutting with a shared edge segment, followed
/// transitively; `O(n^2)` in the rectangles of one cell and layer (capped by the caller).
fn assign_pins(rects: &[Rect], lef: &LefMacro, layer: &str) -> Vec<(Rect, Option<usize>)> {
    let n = rects.len();
    let mut owner: Vec<Option<usize>> = vec![None; n];
    let connected = |a: &Rect, b: &Rect| {
        a.touches(b) && {
            let i = a.intersection(b).expect("touching rectangles intersect");
            i.width() > 0 || i.height() > 0
        }
    };
    for (pi, pin) in lef.pins.iter().enumerate() {
        let mut stack: Vec<usize> = Vec::new();
        for (ri, r) in rects.iter().enumerate() {
            if owner[ri].is_none() && pin.shapes.iter().any(|(l, s)| l == layer && s.overlaps(r)) {
                owner[ri] = Some(pi);
                stack.push(ri);
            }
        }
        while let Some(i) = stack.pop() {
            for j in 0..n {
                if owner[j].is_none() && connected(&rects[i], &rects[j]) {
                    owner[j] = Some(pi);
                    stack.push(j);
                }
            }
        }
    }
    rects.iter().copied().zip(owner).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs only where the PDK is installed: `RUSTSRAM_PDK_ROOT=... cargo test -- --ignored`.
    #[test]
    #[ignore = "needs the installed PDK"]
    fn sg13g2_stdcells_load_with_pin_metal() {
        let root = std::env::var("RUSTSRAM_PDK_ROOT").expect("RUSTSRAM_PDK_ROOT");
        let tech = Tech::load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tech/ihp-sg13g2.toml")).unwrap();
        let lib = LeafLibrary::load_stdcells(&tech, Path::new(&root)).unwrap();
        let inv = lib.get("sg13g2_inv_1").unwrap();
        assert_eq!((inv.width, inv.height), (1440, 3780));
        let m1 = &inv.metal["Metal1"];
        let y = inv.pin_index("Y").unwrap();
        assert!(m1.iter().any(|(r, p)| *p == Some(y) && *r == Rect::new(855, 610, 1085, 3175)));
        // Every role of the description resolves to a cell with those pins.
        for (role, binding) in &tech.stdcells.roles {
            let cell = lib.get(&binding.cell).unwrap_or_else(|e| panic!("{role}: {e}"));
            for pin in binding.pins.values() {
                assert!(cell.pin_index(pin).is_some(), "{role}: {} has no pin {pin}", cell.name);
            }
        }
        // The whole library survives a write and a read.
        let bytes = gds::write(&lib.layout, lib.units).unwrap();
        let (back, _) = gds::read(&bytes).unwrap();
        assert_eq!(back.len(), lib.layout.len());
        for (_, cell) in lib.layout.iter() {
            let other = back.get(&cell.name).unwrap();
            assert_eq!(cell.shapes, other.shapes, "{}", cell.name);
            assert_eq!(cell.labels, other.labels, "{}", cell.name);
        }
    }
}
