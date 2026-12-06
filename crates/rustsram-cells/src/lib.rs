// SPDX-License-Identifier: Apache-2.0
//! Leaf cells of a memory: imported from the PDK or drawn by generators.
//!
//! * [`layout`]: the hierarchical layout database.
//! * [`gds`]: GDSII reader and writer.
//! * [`lef`]: reader for cell abstracts.
//! * [`LeafLibrary`]: the cells of one PDK library with layout, abstract and the drawn
//!   metal the router has to respect.

pub mod draw;
pub mod drawn;
pub mod gds;
mod kit;
pub mod layout;
pub mod lef;
pub mod periphery;

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use rustsram_tech::{ArrayGeometry, Dbu, Orient, Point, Rect, Tech, Trans};

pub use layout::{Array, Cell, CellId, Geometry, Inst, Label, Library, Shape};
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
    /// The drawn periphery cells added to the library's own ([`periphery`]).
    drawn: Vec<periphery::PeripheryCell>,
}

/// Replica cells drawn with the periphery: `rs_rep<k>` for each of these `k`.
pub const REPLICA_SIZES: [usize; 4] = [4, 6, 8, 12];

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
        let (mut layout, units) =
            gds::read_file(&gds_path, GDS_BUDGET).map_err(|source| CellError::Gds {
                path: gds_path.display().to_string(),
                source,
            })?;
        let size = fs::metadata(&lef_path)
            .map_err(|source| CellError::Io {
                path: lef_path.display().to_string(),
                source,
            })?
            .len();
        if size > LEF_BUDGET {
            return Err(CellError::Cell {
                cell: String::new(),
                message: format!("LEF of {size} bytes exceeds the budget of {LEF_BUDGET}"),
            });
        }
        let text = fs::read_to_string(&lef_path).map_err(|source| CellError::Io {
            path: lef_path.display().to_string(),
            source,
        })?;
        let macros = lef::parse(&text, tech.dbu_per_um, 4096).map_err(|source| CellError::Lef {
            path: lef_path.display().to_string(),
            source,
        })?;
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
            if tech.name == "gf180mcu-7t5v0" {
                kit::gf180_contact_ends(tech, layout.cell_mut(id));
            }
            let mut metal = BTreeMap::new();
            for layer in &tech.routing {
                let rects = layout
                    .flat_rects(id, tech.drawing(&layer.name), METAL_RECTS_PER_CELL)
                    .map_err(|message| CellError::Cell {
                        cell: name.clone(),
                        message,
                    })?;
                if rects.is_empty() {
                    continue;
                }
                metal.insert(layer.name.clone(), assign_pins(&rects, &lef, &layer.name));
            }
            if let Some(marker) = tech.stdcells.digital_marker {
                layout
                    .cell_mut(id)
                    .rect(marker, Rect::new(0, 0, lef.width, lef.height));
            }
            cells.insert(
                name.clone(),
                LeafCell {
                    name,
                    width: lef.width,
                    height: lef.height,
                    lef,
                    metal,
                },
            );
        }
        let mut lib = Self {
            layout,
            units,
            cells,
            drawn: Vec::new(),
        };
        // The drawn periphery stands in the same rows, when the technology describes its
        // frame.
        if tech.devices.as_ref().is_some_and(|d| d.frame.is_some()) {
            let p = draw::Painter::new(tech).map_err(|e| CellError::Cell {
                cell: String::new(),
                message: e.to_string(),
            })?;
            let mut made = vec![
                periphery::rs_pm(&p, tech),
                periphery::rs_rm(&p, tech),
                periphery::rs_sa(&p, tech),
            ];
            for k in REPLICA_SIZES {
                made.push(periphery::rs_rep(&p, tech, k));
            }
            for c in made {
                let c = c.map_err(|e| CellError::Cell {
                    cell: String::new(),
                    message: e.to_string(),
                })?;
                lib.add_drawn(tech, c)?;
            }
        }
        Ok(lib)
    }

    /// Adds a drawn cell: its layout, its abstract and the drawn metal by pin.
    pub fn add_drawn(&mut self, tech: &Tech, c: periphery::PeripheryCell) -> Result<(), CellError> {
        let name = c.cell.name.clone();
        if self.cells.contains_key(&name) {
            return Err(CellError::Cell {
                cell: name,
                message: "a drawn cell has the name of a library cell".into(),
            });
        }
        let id = self.layout.add(c.cell.clone());
        let mut metal = BTreeMap::new();
        for layer in &tech.routing {
            let rects = self
                .layout
                .flat_rects(id, tech.drawing(&layer.name), METAL_RECTS_PER_CELL)
                .map_err(|message| CellError::Cell {
                    cell: name.clone(),
                    message,
                })?;
            if rects.is_empty() {
                continue;
            }
            metal.insert(layer.name.clone(), assign_pins(&rects, &c.lef, &layer.name));
        }
        self.cells.insert(
            name.clone(),
            LeafCell {
                name,
                width: c.lef.width,
                height: c.lef.height,
                lef: c.lef.clone(),
                metal,
            },
        );
        self.drawn.push(c);
        Ok(())
    }

    /// The subcircuits of the drawn cells in CDL form, to append to the library's CDL.
    pub fn drawn_netlists(&self) -> String {
        self.drawn.iter().map(|c| c.netlist.as_str()).collect()
    }

    /// The subcircuits of the drawn cells for a simulator (transistors as instances), to
    /// append to the library's SPICE netlist.
    pub fn drawn_spice(&self) -> String {
        self.drawn.iter().map(|c| c.spice()).collect()
    }

    /// The drawn cells.
    pub fn drawn_cells(&self) -> &[periphery::PeripheryCell] {
        &self.drawn
    }

    /// The logic models of the drawn cells, for gate-level simulation.
    pub fn drawn_verilog(&self) -> String {
        let mut s = String::from("`timescale 1ps/1ps\n");
        for c in &self.drawn {
            s.push_str(&c.verilog);
        }
        s
    }

    /// Whether a cell is one of the drawn ones.
    pub fn is_drawn(&self, name: &str) -> bool {
        self.drawn.iter().any(|c| c.cell.name == name)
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

/// The cells of a PDK's bitcell kit.
#[derive(Debug)]
pub struct KitLibrary {
    /// Layouts of the kit cells and everything else in the kit's stream.
    pub layout: Library,
    /// Ports per cell of the kit: 1 or 2.
    pub ports: u32,
}

/// The kit of a technology whose cells have `ports` ports.
fn kit_of(tech: &Tech, ports: u32) -> Result<&rustsram_tech::BitcellKit, CellError> {
    match ports {
        1 => tech.bitcell_kit.as_ref(),
        2 => tech.bitcell_kit_2p.as_ref(),
        _ => None,
    }
    .ok_or_else(|| CellError::Cell {
        cell: String::new(),
        message: format!(
            "{} describes no bitcell kit with {ports} port(s) per cell",
            tech.name
        ),
    })
}

impl KitLibrary {
    /// Loads the one-port kit a technology describes from the PDK installed at `pdk_root`.
    pub fn load(tech: &Tech, pdk_root: &Path) -> Result<Self, CellError> {
        Self::load_for(tech, pdk_root, 1)
    }

    /// Loads the kit whose cells have `ports` ports.
    pub fn load_for(tech: &Tech, pdk_root: &Path, ports: u32) -> Result<Self, CellError> {
        let kit = kit_of(tech, ports)?;
        let path = pdk_root.join(&kit.gds);
        let expected = 1e-6 / tech.dbu_per_um as f64;
        let (mut layout, units) =
            if matches!(kit.assembly, Some(rustsram_tech::KitAssembly::Sky130)) {
                (
                    Library::new(&kit.block),
                    gds::Units {
                        user_per_dbu: 1.0 / tech.dbu_per_um as f64,
                        meters_per_dbu: expected,
                    },
                )
            } else {
                gds::read_file(&path, GDS_BUDGET).map_err(|source| CellError::Gds {
                    path: path.display().to_string(),
                    source,
                })?
            };
        if (units.meters_per_dbu - expected).abs() > expected * 1e-9 {
            return Err(CellError::Cell {
                cell: String::new(),
                message: format!(
                    "GDS database unit {} m differs from the technology's {expected} m",
                    units.meters_per_dbu
                ),
            });
        }
        if let Some(assembly) = &kit.assembly {
            crate::kit::assemble(tech, kit, &mut layout, assembly)?;
        }
        for name in [&kit.block, &kit.edge, &kit.power] {
            if layout.id(name).is_none() {
                return Err(CellError::Cell {
                    cell: name.clone(),
                    message: format!("not in {}", path.display()),
                });
            }
        }
        Ok(Self { layout, ports })
    }

    /// Adds the array cell `name` of the given geometry to `target`, with the kit cells it
    /// places, and returns it. The origin of the array is the origin of its first block.
    ///
    /// Blocks tile at the kit's pitch; an edge cell ends every row of blocks on the left
    /// and, mirrored, on the right; power cells cover the blocks in groups from the left.
    pub fn add_array(
        &self,
        tech: &Tech,
        target: &mut Library,
        name: &str,
        geometry: &ArrayGeometry,
    ) -> Result<CellId, CellError> {
        let kit = kit_of(tech, self.ports)?;
        if geometry.turned {
            return Err(CellError::Cell {
                cell: name.to_string(),
                message: "an array is drawn from the geometry as it stands, not from a turned one"
                    .into(),
            });
        }
        if target.id(name).is_some() {
            return Err(CellError::Cell {
                cell: name.to_string(),
                message: "already in the layout".into(),
            });
        }
        let mut import = |cell: &str| {
            target
                .import(&self.layout, cell)
                .ok_or_else(|| CellError::Cell {
                    cell: cell.to_string(),
                    message: "not in the kit".into(),
                })
        };
        let (block, edge, power) = (import(&kit.block)?, import(&kit.edge)?, import(&kit.power)?);
        let [nx, ny] = geometry.blocks;
        let [px, py] = kit.block_pitch;
        let rows = |cols: u32, col_step: Dbu| {
            Some(Array {
                cols,
                rows: ny,
                col_step: Point::new(col_step, 0),
                row_step: Point::new(0, py),
            })
        };
        let mut cell = Cell::new(name);
        cell.insts.push(Inst {
            cell: block,
            trans: Trans::shift(0, 0),
            array: rows(nx, px),
        });
        cell.insts.push(Inst {
            cell: edge,
            trans: Trans::shift(0, 0),
            array: rows(1, px),
        });
        cell.insts.push(Inst {
            cell: edge,
            trans: Trans::new(Orient::FN, px * nx as Dbu, 0),
            array: rows(1, px),
        });
        let groups = nx / kit.power_blocks;
        cell.insts.push(Inst {
            cell: power,
            trans: Trans::shift(0, 0),
            array: rows(groups, px * kit.power_blocks as Dbu),
        });
        Ok(target.add(cell))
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
        let tech =
            Tech::load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tech/ihp-sg13g2.toml"))
                .unwrap();
        let lib = LeafLibrary::load_stdcells(&tech, Path::new(&root)).unwrap();
        let inv = lib.get("sg13g2_inv_1").unwrap();
        assert_eq!((inv.width, inv.height), (1440, 3780));
        let m1 = &inv.metal["Metal1"];
        let y = inv.pin_index("Y").unwrap();
        assert!(
            m1.iter()
                .any(|(r, p)| *p == Some(y) && *r == Rect::new(855, 610, 1085, 3175))
        );
        // Every role of the description resolves to a cell with those pins.
        for (role, binding) in &tech.stdcells.roles {
            let cell = lib
                .get(&binding.cell)
                .unwrap_or_else(|e| panic!("{role}: {e}"));
            for pin in binding.pins.values() {
                assert!(
                    cell.pin_index(pin).is_some(),
                    "{role}: {} has no pin {pin}",
                    cell.name
                );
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
