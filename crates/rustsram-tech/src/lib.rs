// SPDX-License-Identifier: Apache-2.0
//! One description per PDK: layers, the rules the generators need, the cell library, the
//! corners and the commands of the checks. Generators read everything technology-specific
//! from a [`Tech`]; a second PDK is a second description file, not a code change.
//!
//! A description is tied to one PDK revision: it lists the files RustSRAM reads from the PDK
//! with their SHA-256. [`Tech::bind`] hashes the installed files and reports every difference.

pub mod geom;

use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub use geom::{Dbu, Orient, Point, Rect, Trans};

/// Errors of loading or binding a technology description.
#[derive(Debug, thiserror::Error)]
pub enum TechError {
    /// The description file could not be read.
    #[error("cannot read {path}: {source}")]
    Io {
        /// File that failed.
        path: PathBuf,
        /// Underlying error.
        source: std::io::Error,
    },
    /// The description is not valid TOML of the expected shape.
    #[error("invalid technology description {path}: {message}")]
    Parse {
        /// File that failed.
        path: PathBuf,
        /// Parser message.
        message: String,
    },
    /// The description is inconsistent.
    #[error("technology description: {0}")]
    Invalid(String),
}

/// A GDS layer and datatype.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct GdsLayer(pub u16, pub u16);

/// The GDS numbers of one mask layer and of its annotation purposes.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LayerSpec {
    /// Drawing purpose.
    pub drawing: GdsLayer,
    /// Pin purpose (shapes that mark a port), if the layer can carry pins.
    #[serde(default)]
    pub pin: Option<GdsLayer>,
    /// Text purpose (labels that name a net), if the layer can carry labels.
    #[serde(default)]
    pub text: Option<GdsLayer>,
}

/// Preferred direction of a routing layer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Dir {
    /// Wires run along x.
    Horizontal,
    /// Wires run along y.
    Vertical,
}

/// The rules of one routing layer that the generators use. All lengths in database units.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RoutingLayer {
    /// Layer name, a key of [`Tech::layers`].
    pub name: String,
    /// Preferred direction.
    pub dir: Dir,
    /// Use every nth track of the common grid, where a wider layer needs more pitch.
    #[serde(default = "one")]
    pub track_stride: u32,
    /// Wire width.
    pub width: Dbu,
    /// Minimum spacing between narrow shapes.
    pub space: Dbu,
    /// Spacing required when one shape is wider than `wide_width`.
    pub wide_space: Dbu,
    /// Width above which `wide_space` applies.
    pub wide_width: Dbu,
    /// Minimum area of a shape, in square database units.
    pub min_area: i64,
}

/// A cut layer between two routing layers.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ViaRule {
    /// Cut layer name.
    pub name: String,
    /// Routing layer below.
    pub below: String,
    /// Routing layer above.
    pub above: String,
    /// Edge length of the square cut.
    pub size: Dbu,
    /// Minimum cut-to-cut spacing.
    pub space: Dbu,
    /// Enclosure by the lower metal on every side.
    pub enc_below: Dbu,
    /// Enclosure by the lower metal on the two end-cap sides.
    pub endcap_below: Dbu,
    /// Enclosure by the upper metal on every side.
    pub enc_above: Dbu,
    /// Enclosure by the upper metal on the two end-cap sides.
    pub endcap_above: Dbu,
}

/// The routing grid shared by all routing layers.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct Grid {
    /// Distance between vertical tracks.
    pub pitch_x: Dbu,
    /// Distance between horizontal tracks.
    pub pitch_y: Dbu,
    /// x of vertical track 0.
    pub offset_x: Dbu,
    /// y of horizontal track 0.
    pub offset_y: Dbu,
    /// Largest offset of the cut above a cell pin along the track of the layer above it,
    /// where the description sets it. Without it the offset stays within the reach of a
    /// pad of that layer. A library whose pins lie between the tracks needs half a pitch;
    /// the description that sets it answers for the spacing along the track.
    #[serde(default)]
    pub cut_slide: Option<Dbu>,
}

/// The standard-cell library register files are built from.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StdCells {
    /// Placement site width.
    pub site_width: Dbu,
    /// Row height.
    pub row_height: Dbu,
    /// Name of the power pin of every cell.
    pub power: String,
    /// Name of the ground pin of every cell.
    pub ground: String,
    /// Metal carrying row supplies when they are above the signal pin layer.
    #[serde(default)]
    pub power_rail_layer: Option<String>,
    /// Half width of an above-pin-layer row rail at the placement boundary.
    #[serde(default)]
    pub power_rail_half_width: Dbu,
    /// Foundry mask that declares the imported cells as digital standard cells.
    #[serde(default)]
    pub digital_marker: Option<GdsLayer>,
    /// Form a constant zero with the high tie cell and an inverter.
    #[serde(default)]
    pub invert_tie_high: bool,
    /// LEF with the cell abstracts, relative to the PDK root.
    pub lef: String,
    /// GDS with the cell layouts, relative to the PDK root.
    pub gds: String,
    /// Transistor netlists of the cells for LVS, relative to the PDK root.
    pub cdl: String,
    /// Transistor netlists of the cells for simulation, relative to the PDK root.
    pub spice: String,
    /// Verilog models of the cells, relative to the PDK root.
    pub verilog: Vec<String>,
    /// Liberty file of the cells, relative to the PDK root, with `{corner}` for the
    /// `stdcell_liberty` of a corner.
    pub liberty: String,
    /// Filler cells by width in sites, widest first.
    pub fillers: Vec<(u32, String)>,
    /// Name of the well layer of the cells, and the height above a row whose well side is
    /// up to which that well is drawn where the row above it ends. Without it the end of
    /// the upper row's well would stand closer to the well ties of the lower row than the
    /// well-to-diffusion spacing allows. `None`: rows above never end over a longer row.
    #[serde(default)]
    pub well_cap: Option<(String, Dbu)>,
    /// Roles of the cells the register-file generator instantiates.
    pub roles: BTreeMap<String, CellRole>,
    /// Supply pins that every cell has beside its power and ground pin, with the supply
    /// each belongs to (`power` or `ground`): the well pins of a library whose cells do
    /// not tie their wells.
    #[serde(default)]
    pub tied: BTreeMap<String, String>,
    /// The cell that ties the wells to the rails, where the other cells do not.
    #[serde(default)]
    pub tap: Option<TapCell>,
    /// Macros to define when the Verilog models of the cells are compiled (a library whose
    /// timing blocks the simulator does not accept has a switch for its plain models).
    #[serde(default)]
    pub verilog_defines: Vec<String>,
}

/// A library cell bound to a logical role, with the pin names of that role.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CellRole {
    /// Library cell name.
    pub cell: String,
    /// Role pin name → library pin name.
    pub pins: BTreeMap<String, String>,
    /// Nominal output delay in picoseconds used to order events in gate-level simulation.
    /// Not a timing claim; timing comes from characterisation.
    #[serde(default = "default_sim_delay")]
    pub sim_delay_ps: u32,
    /// Load in farads the cell drives within the delay the description sizes drivers for
    /// (from the PDK's timing tables at the slow corner). Needed for the roles a generator
    /// chooses between by load.
    #[serde(default)]
    pub drive_f: Option<f64>,
    /// Capacitance of the cell's data input in farads, for the roles that are driven by a
    /// sized stage.
    #[serde(default)]
    pub input_f: Option<f64>,
    /// Inputs of the cell that the role does not use, with the level they are tied to
    /// (`low` or `high`): the test enable of a clock gate, for example.
    #[serde(default)]
    pub tied: BTreeMap<String, String>,
    /// Logical inputs that need an inverter before reaching this cell.
    #[serde(default)]
    pub inverted_inputs: Vec<String>,
    /// Physical output pins that the role leaves open.
    #[serde(default)]
    pub unused_outputs: Vec<String>,
}

impl Models {
    /// The lines of a simulation deck that load the device models of one corner section:
    /// the files to include first, then the corner library.
    pub fn deck_lines(&self, pdk_root: &Path, section: &str) -> String {
        let mut s = String::new();
        for file in &self.include {
            s.push_str(&format!(".include {}\n", pdk_root.join(file).display()));
        }
        s.push_str(&format!(
            ".lib {} {}\n",
            pdk_root.join(&self.mos_lib).display(),
            section
        ));
        s
    }
}

impl StdCells {
    /// The supply net of a cell pin that is not a signal: the power or the ground net for
    /// the two rails and for the pins tied to them, `None` for any other pin.
    pub fn supply_of(&self, pin: &str) -> Option<&str> {
        if pin == self.power {
            return Some(&self.power);
        }
        if pin == self.ground {
            return Some(&self.ground);
        }
        match self.tied.get(pin).map(String::as_str) {
            Some("power") => Some(&self.power),
            Some("ground") => Some(&self.ground),
            _ => None,
        }
    }
}

/// A cell that ties the wells of a row to its rails.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TapCell {
    /// Library cell name.
    pub cell: String,
    /// Width in placement sites.
    pub sites: u32,
    /// Largest distance from any point of a row to a tap cell of that row.
    pub max_distance: Dbu,
    /// Sites left free (for fillers) after every cell of a row when the taps are inserted:
    /// room for the router in a library whose pins leave it little.
    #[serde(default)]
    pub padding: u32,
}

fn default_sim_delay() -> u32 {
    100
}

fn default_sram_period() -> f64 {
    10_000.0
}

/// One process, voltage and temperature point the PDK models.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Corner {
    /// Short name used in file names and reports (`slow`, `typ`, `fast`).
    pub name: String,
    /// Supply voltage in volts.
    pub vdd: f64,
    /// Temperature in degrees Celsius.
    pub temp_c: f64,
    /// Section of the MOS corner library.
    pub mos_section: String,
    /// Suffix of the vendor Liberty files of the standard cells for this point.
    pub stdcell_liberty: String,
    /// Section of the MOS corner library with device mismatch at this point, if the PDK
    /// has one.
    #[serde(default)]
    pub mismatch_section: Option<String>,
    /// Whether a timing view (Liberty) is written for this point. The PDK's cell library
    /// named by `stdcell_liberty` then supplies the constraints and the leakage of the
    /// cells at this point.
    #[serde(default)]
    pub timing_view: bool,
}

/// Simulation models.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Models {
    /// MOS corner library, relative to the PDK root.
    pub mos_lib: String,
    /// Directory of compiled OSDI models, relative to the PDK root.
    pub osdi_dir: String,
    /// OSDI files the MOS models need.
    pub osdi: Vec<String>,
    /// OSDI modules for the native simulator when its referee has built-in models.
    #[serde(default)]
    pub native_osdi: Option<Vec<String>>,
    /// Files to include before the corner library, relative to the PDK root.
    #[serde(default)]
    pub include: Vec<String>,
}

/// Parasitic extraction of a layout for simulation.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Extract {
    /// Executable that extracts.
    pub tool: String,
    /// Start-up file of the tool for this PDK, relative to the PDK root.
    pub rcfile: String,
    /// What the extracted netlist contains, as recorded in the scope of every check
    /// that uses it.
    pub parasitics: String,
    /// Device name of the pull-up transistor of logic gates in the extracted netlist.
    pub pull_up_model: String,
    /// Pull-up model name used by RustRCX if it differs from the referee's name.
    #[serde(default)]
    pub native_pull_up_model: Option<String>,
    /// Further `ext2spice` settings of the extractor, each the words after the command
    /// (`scale off` for a technology whose extractor would write lengths in internal
    /// units with a scale option, which the netlist reader refuses).
    #[serde(default)]
    pub ext2spice: Vec<String>,
}

/// Settings of the circuit simulator for post-layout runs.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Simulation {
    /// Executable.
    pub tool: String,
    /// Relative tolerance.
    pub reltol: f64,
    /// Absolute current tolerance in amperes.
    pub abstol: f64,
    /// Absolute voltage tolerance in volts.
    pub vntol: f64,
    /// Charge tolerance in coulombs.
    pub chgtol: f64,
    /// Integration method.
    pub method: String,
    /// Suggested time step in picoseconds.
    pub step_ps: f64,
    /// Largest internal time step in picoseconds.
    pub max_step_ps: f64,
    /// Transition time of every input, rail to rail, in picoseconds.
    pub input_slew_ps: f64,
    /// Capacitance on every output in femtofarads.
    pub output_load_ff: f64,
    /// An output counts as a logic level only within this fraction of the supply from
    /// the rail.
    pub level_margin: f64,
    /// Clock period of functional runs of a register file in picoseconds.
    pub regfile_period_ps: f64,
    /// Clock period of functional runs of an SRAM in picoseconds.
    #[serde(default = "default_sram_period")]
    pub sram_period_ps: f64,
    /// Samples of device mismatch per functional check.
    pub mismatch_samples: u32,
}

/// The PDK's own checks.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Checks {
    /// Main DRC deck, relative to the PDK root.
    pub drc_main: String,
    /// Further DRC decks by name (density, antenna, maximal), relative to the PDK root.
    pub drc_decks: BTreeMap<String, String>,
    /// JSON with the DRC rule values the decks read, relative to the PDK root.
    pub drc_rules_json: String,
    /// Fallback rule values, relative to the PDK root.
    pub drc_rules_default_json: String,
    /// LVS deck, relative to the PDK root.
    pub lvs: String,
    /// Executable that runs the decks.
    pub tool: String,
    /// `key=value` switches every DRC deck is run with.
    pub drc_args: Vec<String>,
    /// `key=value` switches the LVS deck is run with.
    pub lvs_args: Vec<String>,
    /// Text the LVS deck logs when the netlists match.
    pub lvs_match: String,
    /// Text the LVS deck logs when they do not.
    pub lvs_mismatch: String,
    /// Rules that are properties of a whole chip and cannot be met or broken by a macro
    /// alone, by rule name, with the reason. A deck run that reports only these rules is
    /// accepted for a macro; the rules are listed in the check record.
    #[serde(default)]
    pub chip_level: BTreeMap<String, String>,
}

/// The PDK revision a description was written against.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PdkPin {
    /// Where the PDK is published.
    pub source: String,
    /// Version tag.
    pub version: String,
    /// Commit of the PDK repository.
    pub revision: String,
    /// SHA-256 of every PDK file RustSRAM reads, by path relative to the PDK root.
    pub files: BTreeMap<String, String>,
    /// Files that are built on the host from pinned PDK sources (compiled device models),
    /// by path relative to the PDK root. Their content depends on the compiler and the
    /// machine, so they are hashed and recorded with every binding but not compared.
    #[serde(default)]
    pub built: Vec<String>,
}

/// One PDK, as the generators and checks see it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Tech {
    /// Name of the PDK.
    pub name: String,
    /// Database units per micrometre.
    pub dbu_per_um: i64,
    /// Manufacturing grid; every coordinate is a multiple of it.
    pub manufacturing_grid: Dbu,
    /// Revision the description is bound to.
    pub pdk: PdkPin,
    /// Mask layers by name.
    pub layers: BTreeMap<String, LayerSpec>,
    /// Routing grid.
    pub grid: Grid,
    /// Routing layers from the lowest to the highest.
    pub routing: Vec<RoutingLayer>,
    /// Cut layers from the lowest to the highest.
    pub vias: Vec<ViaRule>,
    /// Layer of the placement boundary.
    pub boundary_layer: GdsLayer,
    /// Standard cells.
    pub stdcells: StdCells,
    /// Corners.
    pub corners: Vec<Corner>,
    /// Simulation models.
    pub models: Models,
    /// Parasitic extraction.
    pub extract: Extract,
    /// Simulator settings.
    pub simulation: Simulation,
    /// Checks.
    pub checks: Checks,
    /// The bitcell kit, if the PDK has one that may be reused.
    #[serde(default)]
    pub bitcell_kit: Option<BitcellKit>,
    /// The bitcell kit of two-port and dual-port memories, when the PDK has one: a cell
    /// with two read/write ports.
    #[serde(default)]
    pub bitcell_kit_2p: Option<BitcellKit>,
    /// Front-end rules for drawing transistors (`rustsram_cells::draw`), when known.
    #[serde(default)]
    pub devices: Option<DeviceRules>,
    /// Dummy gate polysilicon in the empty parts of a macro, when the PDK asks for a
    /// global density of the gate layer that a macro must meet itself.
    #[serde(default)]
    pub poly_fill: Option<PolyFill>,
}

/// Dummy shapes of the gate layer in the parts of a macro no cell covers: rows of
/// rectangles of one height, as wide as the space allows up to `max_width`, `space` apart,
/// and `keepout` away from every cell (its whole extent) and from the outline. In database
/// units.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PolyFill {
    /// Layer of the fill shapes (the filler purpose of the gate layer).
    pub layer: GdsLayer,
    /// Height of every shape.
    pub height: Dbu,
    /// Widest shape.
    pub max_width: Dbu,
    /// Narrowest shape.
    pub min_width: Dbu,
    /// Space between shapes, in both directions.
    pub space: Dbu,
    /// Distance from every cell and from the outline.
    pub keepout: Dbu,
}

/// The front-end layout rules a drawn transistor obeys, in database units (areas in square
/// database units), and the device models it stands for. N+ diffusion is the active layer
/// outside the p+ implant; a p-channel device lies in the implant and in an n-well.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceRules {
    /// Active (diffusion) layer.
    pub activ: String,
    /// Gate polysilicon layer.
    pub poly: String,
    /// Contact layer.
    pub cont: String,
    /// P+ implant layer.
    pub psd: String,
    /// N-well layer.
    pub nwell: String,
    /// Model of an n-channel device in netlists.
    pub nmos_model: String,
    /// Model of a p-channel device in netlists.
    pub pmos_model: String,
    /// Smallest active width.
    pub activ_width: Dbu,
    /// Smallest active space.
    pub activ_space: Dbu,
    /// Smallest active area.
    pub activ_min_area: i64,
    /// Smallest drain or source extension of active beyond a gate.
    pub sd_extension: Dbu,
    /// Smallest gate length (polysilicon width).
    pub gate_length: Dbu,
    /// Smallest polysilicon space.
    pub poly_space: Dbu,
    /// Smallest extension of a gate beyond active (end cap).
    pub end_cap: Dbu,
    /// Smallest space from polysilicon to active.
    pub poly_to_activ: Dbu,
    /// Smallest polysilicon area.
    pub poly_min_area: i64,
    /// Contact size (contacts are squares of exactly this size).
    pub cont_size: Dbu,
    /// Smallest contact space.
    pub cont_space: Dbu,
    /// Smallest enclosure of a contact by active.
    pub activ_enclosure: Dbu,
    /// Smallest enclosure of a contact by polysilicon.
    pub poly_enclosure: Dbu,
    /// Smallest space from a contact on polysilicon to active.
    pub cont_on_poly_to_activ: Dbu,
    /// Smallest space from a contact on active to polysilicon.
    pub cont_on_activ_to_poly: Dbu,
    /// Enclosure of a contact by the first metal on two opposite sides (zero on the others).
    pub metal1_end_enclosure: Dbu,
    /// Smallest enclosure of p+ active by the implant.
    pub psd_enclosure_activ: Dbu,
    /// Smallest enclosure of a p-channel gate by the implant.
    pub psd_enclosure_gate: Dbu,
    /// Smallest space from the implant to n+ active.
    pub psd_to_nactiv: Dbu,
    /// Smallest space from the implant to an n-channel gate.
    pub psd_to_ngate: Dbu,
    /// Smallest implant width.
    pub psd_width: Dbu,
    /// Smallest implant area.
    pub psd_min_area: i64,
    /// Smallest enclosure of a substrate tie (p+ active outside an n-well) by the implant.
    pub psd_enclosure_tie: Dbu,
    /// Smallest space from the implant to n+ active in an n-well (a well tie).
    pub psd_to_ntie: Dbu,
    /// Smallest enclosure of p+ active by an n-well.
    pub nwell_enclosure_pactiv: Dbu,
    /// Smallest enclosure of n+ active (a well tie) by an n-well.
    pub nwell_enclosure_tie: Dbu,
    /// Smallest space from an n-well to n+ active.
    pub nwell_to_nactiv: Dbu,
    /// Smallest space from an n-well to a substrate tie (p+ active).
    pub nwell_to_ptie: Dbu,
    /// Smallest n-well width.
    pub nwell_width: Dbu,
    /// The frame of a drawn cell that stands in a row of the standard cells, when known.
    #[serde(default)]
    pub frame: Option<CellFrame>,
}

/// The frame of a drawn cell in a standard-cell row, as the library's own cells draw it:
/// supply rails on the first metal along the bottom (ground) and top (supply) edges, a
/// substrate tie under the ground rail and a well tie under the supply rail (both straddle
/// the edge and abut the neighbours'), the n-well and the p+ implant of the upper half, and
/// the bands left for n- and p-channel devices. Coordinates are relative to the cell's
/// lower-left corner; an `x` overhang extends beyond both side edges.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CellFrame {
    /// Half height of each rail (rails are centred on the bottom and top edges).
    pub rail_half: Dbu,
    /// Half height of each tie's active.
    pub tie_activ_half: Dbu,
    /// x of the first tie contact and the pitch of the others.
    pub tie_contacts: [Dbu; 2],
    /// The implant around the substrate tie: x overhang and half height.
    pub substrate_implant: [Dbu; 2],
    /// The n-well: x overhang, bottom and top.
    pub nwell: [Dbu; 3],
    /// The p+ implant of the upper half: x overhang, bottom and top.
    pub p_implant: [Dbu; 3],
    /// Lowest and highest y of n-channel active.
    pub n_band: [Dbu; 2],
    /// Lowest and highest y of p-channel active.
    pub p_band: [Dbu; 2],
}

/// One bitline of a kit block.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct KitBitline {
    /// `true` or `complement`.
    pub side: String,
    /// Column inside the block.
    pub column: u32,
    /// Centre of the line, from the block origin.
    pub x: Dbu,
    /// Port of the cell the line belongs to (0 for the only port of a one-port cell).
    #[serde(default)]
    pub port: u32,
}

/// One supply strap of the kit's power block.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct KitStrap {
    /// `power` or `ground`.
    pub supply: String,
    /// Left edge, from the origin of the power block.
    pub x0: Dbu,
    /// Right edge.
    pub x1: Dbu,
}

/// A foundry bitcell kit: prebuilt blocks of bitcells that tile into an array, with the
/// geometry of their bitlines, word lines and supply straps and the devices they contain.
/// Lengths are in database units from the origin of the first block.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BitcellKit {
    /// GDS file that holds the kit cells, relative to the PDK root. It must be pinned.
    pub gds: String,
    /// Instructions for assembling library bitcells and taps into a routing block.
    #[serde(default)]
    pub assembly: Option<KitAssembly>,
    /// The block of bitcells with its well taps.
    pub block: String,
    /// The cell that ends the word lines of a block on the left; mirrored on the right.
    pub edge: String,
    /// The supply straps over `power_blocks` blocks.
    pub power: String,
    /// Blocks one power cell spans.
    pub power_blocks: u32,
    /// Rows of one block.
    pub block_rows: u32,
    /// Columns of one block.
    pub block_columns: u32,
    /// Pitch of blocks, x and y.
    pub block_pitch: [Dbu; 2],
    /// Pitch of the rows inside a block.
    pub row_pitch: Dbu,
    /// Outline of one block around its origin: `[x0, y0, x1, y1]`.
    pub block_box: [Dbu; 4],
    /// Width of the edge cell beyond the first and the last block.
    pub edge_width: Dbu,
    /// Ports of a cell: 1, or 2 for a dual-port cell.
    #[serde(default = "one")]
    pub ports: u32,
    /// Offset of the word line of each port from the centre of its row, in a row that is
    /// not mirrored; a mirrored (odd) row has the negative. Empty: one word line through
    /// the row centre.
    #[serde(default)]
    pub wordline_offsets: Vec<Dbu>,
    /// Whether the cells of odd columns are mirrored left to right.
    #[serde(default = "yes")]
    pub mirror_columns: bool,
    /// Routing layer of the bitlines.
    pub bitline_layer: String,
    /// The bitlines of a block.
    pub bitlines: Vec<KitBitline>,
    /// y at which the bitline metal of a block ends at the bottom.
    pub bitline_end: Dbu,
    /// y at which the bitline metal of a block ends at the top; needed where a second port
    /// is reached from above the array.
    #[serde(default)]
    pub bitline_top: Option<Dbu>,
    /// Routing layer of the word lines.
    pub wordline_layer: String,
    /// x at which the word-line metal ends in the left edge cell.
    pub wordline_end: Dbu,
    /// Routing layer of the supply straps.
    pub strap_layer: String,
    /// The straps of one power cell.
    pub straps: Vec<KitStrap>,
    /// y range of a strap in one block: `[y0, y1]`.
    pub strap_span: [Dbu; 2],
    /// Capacitance one cell adds to a word line, in farads (for sizing the drivers).
    pub wordline_load_f: f64,
    /// Capacitance one cell adds to a bitline, in farads (for sizing the drivers).
    pub bitline_load_f: f64,
    /// Capacitance of a bitline outside the array, in farads: its way to the periphery and
    /// the gates and drivers on it.
    pub bitline_base_f: f64,
    /// Subcircuit of one bitcell for LVS. Pins: `BLC_BOT BLC_TOP BLT_BOT BLT_TOP LWL RWL
    /// VDD VSS`; the cell of an odd row swaps bottom and top, the cell of an odd column
    /// swaps left and right.
    pub cell_netlist: String,
    /// Subcircuit of the devices at one end of a word line. Pins: `LWL VDD VSS`.
    pub edge_netlist: String,
    /// Name of the subcircuit in `cell_netlist`.
    pub cell_subckt: String,
    /// Name of the subcircuit in `edge_netlist`.
    pub edge_subckt: String,
}

/// Published primitive cells used to assemble a bitcell block.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum KitAssembly {
    /// The mirrored pair of GF180 high-voltage SRAM bitcells and its well-tap column.
    Gf180 {
        /// Two-row cell from the SRAM library.
        pair: String,
        /// Two-row tap from the same library.
        tap: String,
    },
    /// A six-transistor cell drawn from SKY130A's 1.8 V device geometry.
    Sky130,
}

fn one() -> u32 {
    1
}

fn yes() -> bool {
    true
}

/// The lines of one port of an array.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PortLines {
    /// Centre of the true and of the complement bitline of each column.
    pub bitlines: Vec<[Dbu; 2]>,
    /// Centre of the word line of each row.
    pub wordlines: Vec<Dbu>,
}

/// A supply strap of an array.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ArrayStrap {
    /// Whether the strap is ground.
    pub ground: bool,
    /// Left edge.
    pub x0: Dbu,
    /// Right edge.
    pub x1: Dbu,
}

/// Where the connections of an array of kit blocks are, from the origin of its first block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArrayGeometry {
    /// Rows.
    pub rows: u32,
    /// Columns.
    pub columns: u32,
    /// Blocks along x and along y.
    pub blocks: [u32; 2],
    /// Outline, edge cells included.
    pub outline: Rect,
    /// Centre of the true and of the complement bitline of each column, first port.
    pub bitlines: Vec<[Dbu; 2]>,
    /// y at which the bitline metal ends at the bottom.
    pub bitline_end: Dbu,
    /// Centre of the word line of each row, first port.
    pub wordlines: Vec<Dbu>,
    /// Bitlines and word lines of every port; the first entry repeats `bitlines` and
    /// `wordlines`.
    pub ports: Vec<PortLines>,
    /// x at which the word-line metal ends on the left.
    pub wordline_end: Dbu,
    /// Supply straps, left to right.
    pub straps: Vec<ArrayStrap>,
    /// y range the straps cover.
    pub strap_span: [Dbu; 2],
    /// y at which the bitline metal ends at the top, where the kit states it.
    pub bitline_top: Option<Dbu>,
    /// x at which the word-line metal ends on the right (the edge cell there is the left
    /// one mirrored).
    pub wordline_right: Dbu,
    /// Whether this is the array turned by 180 degrees around its origin: see
    /// [`ArrayGeometry::for_port`].
    pub turned: bool,
}

impl ArrayGeometry {
    /// The array as one of its ports sees it: `bitlines` and `wordlines` are those of the
    /// port, the bitlines end at the bottom and the word lines at the left.
    ///
    /// The first port takes the array as it stands. The second takes it turned by 180
    /// degrees around the origin, so that its periphery can be built below and left of the
    /// array like that of the first and turned back with it: a point `p` of the array is
    /// at `-p` in the turned frame, the first row and the first column are the last there.
    pub fn for_port(&self, port: usize) -> Result<ArrayGeometry, TechError> {
        let bad = |message: String| TechError::Invalid(format!("bitcell array: {message}"));
        if self.turned {
            return Err(bad("the geometry is turned already".into()));
        }
        let lines = self.ports.get(port).ok_or_else(|| {
            bad(format!(
                "no port {port} in cells of {} ports",
                self.ports.len()
            ))
        })?;
        let mut g = self.clone();
        match port {
            0 => {
                g.bitlines = lines.bitlines.clone();
                g.wordlines = lines.wordlines.clone();
            }
            1 => {
                let top = self.bitline_top.ok_or_else(|| {
                    bad("the kit does not say where its bitlines end at the top".into())
                })?;
                g.turned = true;
                g.outline = Rect::new(
                    -self.outline.x1,
                    -self.outline.y1,
                    -self.outline.x0,
                    -self.outline.y0,
                );
                g.bitlines = lines.bitlines.iter().map(|b| [-b[0], -b[1]]).collect();
                g.wordlines = lines.wordlines.iter().map(|y| -y).collect();
                g.bitline_end = -top;
                g.bitline_top = Some(-self.bitline_end);
                g.wordline_end = -self.wordline_right;
                g.wordline_right = -self.wordline_end;
                g.straps = self
                    .straps
                    .iter()
                    .rev()
                    .map(|s| ArrayStrap {
                        ground: s.ground,
                        x0: -s.x1,
                        x1: -s.x0,
                    })
                    .collect();
                g.strap_span = [-self.strap_span[1], -self.strap_span[0]];
            }
            other => return Err(bad(format!("port {other}: a cell has at most two"))),
        }
        g.ports = vec![PortLines {
            bitlines: g.bitlines.clone(),
            wordlines: g.wordlines.clone(),
        }];
        Ok(g)
    }
}

impl BitcellKit {
    /// The geometry of an array of `rows` by `columns` cells. Both must be multiples of the
    /// block size. Power cells cover the blocks in groups of `power_blocks`; blocks left
    /// over at the right end get their supply along the rows from their neighbours.
    pub fn geometry(&self, rows: u32, columns: u32) -> Result<ArrayGeometry, TechError> {
        let bad = |message: String| TechError::Invalid(format!("bitcell kit: {message}"));
        if rows == 0
            || columns == 0
            || !rows.is_multiple_of(self.block_rows)
            || !columns.is_multiple_of(self.block_columns)
        {
            return Err(bad(format!(
                "an array of {rows} x {columns} cells is not a whole number of {} x {} blocks",
                self.block_rows, self.block_columns
            )));
        }
        let blocks = [columns / self.block_columns, rows / self.block_rows];
        if blocks[0] < self.power_blocks {
            return Err(bad(format!(
                "an array needs at least {} blocks along its rows for one power cell",
                self.power_blocks
            )));
        }
        let [px, py] = self.block_pitch;
        let outline = Rect::new(
            -self.edge_width,
            self.block_box[1],
            px * blocks[0] as Dbu + self.edge_width,
            py * (blocks[1] as Dbu - 1) + self.block_box[3],
        );
        if self.ports == 0 || self.ports > 2 {
            return Err(bad(format!("{} ports per cell", self.ports)));
        }
        let offsets: Vec<Dbu> = if self.wordline_offsets.is_empty() {
            vec![0]
        } else {
            self.wordline_offsets.clone()
        };
        if offsets.len() != self.ports as usize {
            return Err(bad(format!(
                "{} word-line offsets for {} ports",
                offsets.len(),
                self.ports
            )));
        }
        let mut ports: Vec<PortLines> = Vec::with_capacity(self.ports as usize);
        for port in 0..self.ports {
            let mut bitlines = vec![[0; 2]; columns as usize];
            let mut seen = vec![[false; 2]; self.block_columns as usize];
            for line in self.bitlines.iter().filter(|l| l.port == port) {
                let side = match line.side.as_str() {
                    "true" => 0,
                    "complement" => 1,
                    other => {
                        return Err(bad(format!(
                            "bitline side `{other}`: expected true or complement"
                        )));
                    }
                };
                if line.column >= self.block_columns {
                    return Err(bad(format!(
                        "bitline of column {} in a block of {} columns",
                        line.column, self.block_columns
                    )));
                }
                seen[line.column as usize][side] = true;
                for b in 0..blocks[0] {
                    bitlines[(b * self.block_columns + line.column) as usize][side] =
                        px * b as Dbu + line.x;
                }
            }
            if seen.iter().any(|s| !s[0] || !s[1]) {
                return Err(bad(format!(
                    "every column of a block needs a true and a complement bitline of port {port}"
                )));
            }
            let offset = offsets[port as usize];
            let wordlines = (0..rows)
                .map(|r| {
                    let inside = r % self.block_rows;
                    // A mirrored row has its lines on the other side of its centre.
                    let sign = if inside % 2 == 1 { -1 } else { 1 };
                    py * (r / self.block_rows) as Dbu
                        + self.row_pitch * inside as Dbu
                        + sign * offset
                })
                .collect();
            ports.push(PortLines {
                bitlines,
                wordlines,
            });
        }
        if let Some(stray) = self.bitlines.iter().find(|l| l.port >= self.ports) {
            return Err(bad(format!(
                "a bitline of port {} in a kit of {} ports",
                stray.port, self.ports
            )));
        }
        let (bitlines, wordlines) = (ports[0].bitlines.clone(), ports[0].wordlines.clone());
        let mut straps = Vec::new();
        for k in 0..blocks[0] / self.power_blocks {
            let x = px * (k * self.power_blocks) as Dbu;
            for strap in &self.straps {
                let ground = match strap.supply.as_str() {
                    "ground" => true,
                    "power" => false,
                    other => {
                        return Err(bad(format!(
                            "strap supply `{other}`: expected power or ground"
                        )));
                    }
                };
                straps.push(ArrayStrap {
                    ground,
                    x0: x + strap.x0,
                    x1: x + strap.x1,
                });
            }
        }
        straps.sort_by_key(|s| s.x0);
        Ok(ArrayGeometry {
            rows,
            columns,
            blocks,
            outline,
            bitlines,
            bitline_end: self.bitline_end,
            wordlines,
            ports,
            wordline_end: self.wordline_end,
            straps,
            strap_span: [
                self.strap_span[0],
                py * (blocks[1] as Dbu - 1) + self.strap_span[1],
            ],
            bitline_top: self.bitline_top.map(|y| py * (blocks[1] as Dbu - 1) + y),
            wordline_right: px * blocks[0] as Dbu - self.wordline_end,
            turned: false,
        })
    }
}

/// How the installed PDK compares with the description.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PdkBinding {
    /// PDK root that was hashed.
    pub root: PathBuf,
    /// Revision the description names.
    pub pinned_revision: String,
    /// Commit of the checkout at `root`, when it is a git checkout.
    pub installed_revision: Option<String>,
    /// SHA-256 of each pinned file as installed; `None` when the file is missing.
    pub files: BTreeMap<String, Option<String>>,
    /// Files whose hash differs from the description or that are missing.
    pub mismatches: Vec<String>,
    /// SHA-256 of each host-built file as installed; `None` when the file is missing.
    #[serde(default)]
    pub built: BTreeMap<String, Option<String>>,
}

impl PdkBinding {
    /// Whether every pinned file is present with the pinned hash.
    pub fn matches(&self) -> bool {
        self.mismatches.is_empty()
    }
}

/// SHA-256 of a file as lower-case hex.
pub fn sha256_file(path: &Path) -> std::io::Result<String> {
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 1 << 16];
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hasher.update(&buffer[..n]);
    }
    Ok(hex(&hasher.finalize()))
}

/// SHA-256 of a byte string as lower-case hex.
pub fn sha256_bytes(data: &[u8]) -> String {
    hex(&Sha256::digest(data))
}

fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

impl Tech {
    /// Reads a description from a TOML file and checks its internal consistency.
    pub fn load(path: &Path) -> Result<Tech, TechError> {
        let text = fs::read_to_string(path).map_err(|source| TechError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        Self::parse(&text, path)
    }

    /// Parses a description; `origin` names the text in error messages.
    pub fn parse(text: &str, origin: &Path) -> Result<Tech, TechError> {
        let tech: Tech = toml::from_str(text).map_err(|e| TechError::Parse {
            path: origin.to_path_buf(),
            message: e.to_string(),
        })?;
        tech.validate()?;
        Ok(tech)
    }

    /// The text of the description shipped with RustSRAM for the named PDK.
    pub fn builtin(name: &str) -> Option<&'static str> {
        match name {
            "ihp-sg13g2" => Some(include_str!("../../../tech/ihp-sg13g2.toml")),
            "gf180mcu-7t5v0" => Some(include_str!("../../../tech/gf180mcu-7t5v0.toml")),
            "sky130hd" => Some(include_str!("../../../tech/sky130hd.toml")),
            _ => None,
        }
    }

    fn validate(&self) -> Result<(), TechError> {
        let bad = |m: String| Err(TechError::Invalid(m));
        if self.dbu_per_um <= 0 || self.manufacturing_grid <= 0 {
            return bad("dbu_per_um and manufacturing_grid must be positive".into());
        }
        for layer in &self.routing {
            if !self.layers.contains_key(&layer.name) {
                return bad(format!("routing layer {} has no layer entry", layer.name));
            }
            if layer.track_stride == 0 || layer.track_stride > 16 || layer.min_area < 0 {
                return bad(format!("{}: invalid track stride or area", layer.name));
            }
            for (what, v) in [("width", layer.width), ("space", layer.space)] {
                if v <= 0 || v % self.manufacturing_grid != 0 {
                    return bad(format!(
                        "{} {what} {v} is not a positive grid multiple",
                        layer.name
                    ));
                }
            }
        }
        for via in &self.vias {
            for name in [&via.name, &via.below, &via.above] {
                if !self.layers.contains_key(name) {
                    return bad(format!("via {} names unknown layer {name}", via.name));
                }
            }
        }
        if self.grid.pitch_x <= 0 || self.grid.pitch_y <= 0 {
            return bad("grid pitches must be positive".into());
        }
        if self.stdcells.site_width <= 0 || self.stdcells.row_height <= 0 {
            return bad("standard-cell site must be positive".into());
        }
        if self.corners.is_empty() {
            return bad("at least one corner is required".into());
        }
        Ok(())
    }

    /// Hashes the pinned PDK files under `root` and compares them with the description.
    ///
    /// Reads at most the pinned files; each is streamed, so memory stays at one 64 KiB buffer.
    pub fn bind(&self, root: &Path) -> PdkBinding {
        let mut files = BTreeMap::new();
        let mut mismatches = Vec::new();
        for (relative, pinned) in &self.pdk.files {
            let actual = sha256_file(&root.join(relative)).ok();
            if actual.as_deref() != Some(pinned.as_str()) {
                mismatches.push(relative.clone());
            }
            files.insert(relative.clone(), actual);
        }
        let built = self
            .pdk
            .built
            .iter()
            .map(|relative| (relative.clone(), sha256_file(&root.join(relative)).ok()))
            .collect();
        PdkBinding {
            root: root.to_path_buf(),
            pinned_revision: self.pdk.revision.clone(),
            installed_revision: git_head(root),
            files,
            mismatches,
            built,
        }
    }

    /// The drawing layer of a named mask layer.
    pub fn drawing(&self, name: &str) -> GdsLayer {
        self.layers
            .get(name)
            .map(|l| l.drawing)
            .unwrap_or_else(|| panic!("unknown layer {name}"))
    }

    /// The routing layer of the given index (0 = lowest).
    pub fn routing_layer(&self, name: &str) -> Option<(usize, &RoutingLayer)> {
        self.routing
            .iter()
            .enumerate()
            .find(|(_, l)| l.name == name)
    }

    /// The cut layer directly above routing layer `index`.
    pub fn via_above(&self, index: usize) -> Option<&ViaRule> {
        let below = &self.routing.get(index)?.name;
        self.vias.iter().find(|v| &v.below == below)
    }

    /// The corner of the given name.
    pub fn corner(&self, name: &str) -> Option<&Corner> {
        self.corners.iter().find(|c| c.name == name)
    }

    /// The library cell and pin map bound to a role.
    pub fn role(&self, role: &str) -> Result<&CellRole, TechError> {
        self.stdcells
            .roles
            .get(role)
            .ok_or_else(|| TechError::Invalid(format!("no standard cell bound to role {role}")))
    }

    /// Micrometres as text with the precision of the database unit.
    pub fn um(&self, v: Dbu) -> String {
        let digits = (self.dbu_per_um as f64).log10().round() as usize;
        format!("{:.*}", digits, v as f64 / self.dbu_per_um as f64)
    }
}

/// Commit of the git checkout that contains `root`, read from the files of the repository.
/// Walks at most eight parent directories; never runs a process.
fn git_head(root: &Path) -> Option<String> {
    let mut dir = root.canonicalize().ok()?;
    for _ in 0..8 {
        let git = dir.join(".git");
        if git.is_dir() {
            let head = fs::read_to_string(git.join("HEAD")).ok()?;
            let head = head.trim();
            if let Some(reference) = head.strip_prefix("ref: ") {
                if let Ok(commit) = fs::read_to_string(git.join(reference)) {
                    return Some(commit.trim().to_string());
                }
                let packed = fs::read_to_string(git.join("packed-refs")).ok()?;
                return packed
                    .lines()
                    .find(|l| l.ends_with(reference))
                    .and_then(|l| l.split_whitespace().next())
                    .map(str::to_string);
            }
            return Some(head.to_string());
        }
        if !dir.pop() {
            break;
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn description() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tech/ihp-sg13g2.toml")
    }

    #[test]
    fn the_gf180mcu_binding_loads() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tech/gf180mcu-7t5v0.toml");
        let tech = Tech::load(&path).unwrap();
        // The grid is the placement site, and the layers above the pin layer run
        // vertical, horizontal, vertical: what the router asks for.
        assert_eq!(tech.grid.pitch_x, tech.stdcells.site_width);
        assert_eq!(tech.stdcells.row_height % tech.grid.pitch_y, 0);
        let dirs: Vec<Dir> = tech.routing.iter().map(|l| l.dir).collect();
        assert_eq!(
            dirs[..4],
            [
                Dir::Horizontal,
                Dir::Vertical,
                Dir::Horizontal,
                Dir::Vertical
            ]
        );
        // Well pins belong to the supplies; the clock gate has an input to tie off; rows
        // need tap cells.
        assert_eq!(tech.stdcells.supply_of("VNW"), Some("VDD"));
        assert_eq!(tech.stdcells.supply_of("VPW"), Some("VSS"));
        assert_eq!(tech.stdcells.supply_of("VSS"), Some("VSS"));
        assert_eq!(tech.stdcells.supply_of("I"), None);
        assert_eq!(tech.role("icg").unwrap().tied["TE"], "low");
        assert_eq!(tech.stdcells.tap.as_ref().unwrap().sites, 2);
        let kit = tech.bitcell_kit.as_ref().unwrap();
        assert!(matches!(kit.assembly, Some(KitAssembly::Gf180 { .. })));
        assert_eq!(kit.geometry(16, 32).unwrap().wordlines.len(), 16);
        // The description of SG13G2 has none of these.
        let ihp = Tech::load(&description()).unwrap();
        assert!(ihp.stdcells.tied.is_empty() && ihp.stdcells.tap.is_none());
        assert_eq!(ihp.stdcells.supply_of("VDD"), Some("VDD"));
    }

    #[test]
    fn the_sky130hd_binding_loads() {
        let tech = Tech::parse(Tech::builtin("sky130hd").unwrap(), Path::new("sky130hd")).unwrap();
        assert_eq!((tech.dbu_per_um, tech.manufacturing_grid), (1000, 5));
        assert_eq!(
            (tech.stdcells.site_width, tech.stdcells.row_height),
            (460, 2720)
        );
        assert_eq!(
            tech.routing
                .iter()
                .map(|l| l.name.as_str())
                .collect::<Vec<_>>(),
            ["li1", "met1", "met2", "met3", "met4", "met5"]
        );
        let kit = tech.bitcell_kit.as_ref().unwrap();
        assert!(matches!(kit.assembly, Some(KitAssembly::Sky130)));
        assert_eq!(kit.geometry(16, 32).unwrap().bitlines.len(), 32);
    }

    #[test]
    fn sg13g2_description_loads() {
        let tech = Tech::load(&description()).unwrap();
        assert_eq!(tech.name, "ihp-sg13g2");
        assert_eq!(tech.routing.len(), 5);
        assert_eq!(tech.via_above(1).unwrap().name, "Via2");
        assert_eq!(tech.um(3780), "3.780");
        assert!(tech.role("latch").is_ok());
        assert!(tech.role("no-such-role").is_err());
    }

    #[test]
    fn binding_reports_missing_files() {
        let tech = Tech::load(&description()).unwrap();
        let binding = tech.bind(Path::new("/nonexistent-pdk-root"));
        assert!(!binding.matches());
        assert_eq!(binding.mismatches.len(), tech.pdk.files.len());
        // Host-built files are recorded, never compared.
        assert_eq!(binding.built.len(), tech.pdk.built.len());
        assert!(!tech.pdk.built.is_empty());
        assert!(binding.built.values().all(Option::is_none));
        assert!(
            tech.pdk
                .built
                .iter()
                .all(|b| !tech.pdk.files.contains_key(b))
        );
    }

    #[test]
    fn array_geometry_follows_the_kit() {
        let tech = Tech::load(&description()).unwrap();
        let kit = tech.bitcell_kit.as_ref().unwrap();
        // 32 rows, 6 columns: two row blocks, three column blocks, one power cell.
        let g = kit.geometry(32, 6).unwrap();
        assert_eq!(g.blocks, [3, 2]);
        assert_eq!(
            g.outline,
            Rect::new(-1610, -1435, 3 * 5620 + 1610, 18140 + 17485)
        );
        assert_eq!(g.bitlines[0], [905, 1905]);
        assert_eq!(g.bitlines[1], [4715, 3715]);
        assert_eq!(g.bitlines[4], [2 * 5620 + 905, 2 * 5620 + 1905]);
        assert_eq!(
            (
                g.wordlines[0],
                g.wordlines[15],
                g.wordlines[16],
                g.wordlines[31]
            ),
            (0, 16050, 18140, 34190)
        );
        assert_eq!(
            g.straps,
            vec![
                ArrayStrap {
                    ground: true,
                    x0: 160,
                    x1: 2970
                },
                ArrayStrap {
                    ground: false,
                    x0: 5780,
                    x1: 8590
                }
            ]
        );
        assert_eq!(g.strap_span, [-1410, 18140 + 17485]);
        assert!(kit.geometry(20, 6).is_err());
        assert!(kit.geometry(32, 5).is_err());
        assert!(kit.geometry(16, 2).is_err());
    }

    #[test]
    fn the_second_port_sees_the_array_turned() {
        let tech = Tech::load(&description()).unwrap();
        let kit = tech.bitcell_kit_2p.as_ref().unwrap();
        let g = kit.geometry(32, 4).unwrap();
        let a = g.for_port(0).unwrap();
        assert!(!a.turned);
        assert_eq!((&a.bitlines, &a.wordlines), (&g.bitlines, &g.wordlines));
        assert_eq!(a.ports.len(), 1);
        let b = g.for_port(1).unwrap();
        assert!(b.turned);
        // Every point is at its negative: the outline, the lines of port B, the straps.
        assert_eq!(
            b.outline,
            Rect::new(-(2 * 8840 + 1725), -(20700 + 19970), 1725, 1515)
        );
        assert_eq!(b.bitlines[0], [-490, -3275]);
        assert_eq!(b.bitlines[3], [-(8840 + 4910), -(8840 + 7695)]);
        assert_eq!(b.wordlines[0], 410);
        assert_eq!(b.wordlines[17], -(20700 + 1640));
        // The ends that were at the top and on the right are at the bottom and on the left.
        assert_eq!(b.bitline_end, -(20700 + 19940));
        assert_eq!(b.wordline_end, -(2 * 8840 + 1725));
        assert_eq!(b.strap_span, [-(20700 + 19970), 1490]);
        assert_eq!(
            b.straps.first().copied(),
            Some(ArrayStrap {
                ground: false,
                x0: -13260,
                x1: -8840
            })
        );
        assert!(b.straps.windows(2).all(|w| w[0].x0 < w[1].x0));
        assert!(
            b.for_port(0).is_err(),
            "a turned geometry is not turned again"
        );
        // The one-port kit does not state the upper end of its bitlines.
        let one = tech.bitcell_kit.as_ref().unwrap().geometry(16, 4).unwrap();
        assert!(one.for_port(0).is_ok());
        assert!(one.for_port(1).is_err());
    }

    #[test]
    fn the_two_port_kit_has_lines_for_both_ports() {
        let tech = Tech::load(&description()).unwrap();
        let kit = tech.bitcell_kit_2p.as_ref().unwrap();
        // 32 rows, 4 columns: two row blocks, two column blocks, one power cell.
        let g = kit.geometry(32, 4).unwrap();
        assert_eq!(g.blocks, [2, 2]);
        assert_eq!(
            g.outline,
            Rect::new(-1725, -1515, 2 * 8840 + 1725, 20700 + 19970)
        );
        let (a, b) = (&g.ports[0], &g.ports[1]);
        assert_eq!(g.ports.len(), 2);
        assert_eq!((&g.bitlines, &g.wordlines), (&a.bitlines, &a.wordlines));
        // Port A inside, port B outside, the same in every column: columns are not mirrored.
        assert_eq!(a.bitlines[0], [1145, 3930]);
        assert_eq!(b.bitlines[0], [490, 3275]);
        assert_eq!(a.bitlines[1], [5565, 8350]);
        assert_eq!(b.bitlines[3], [8840 + 4910, 8840 + 7695]);
        // Word lines 0.41 above (A) and below (B) the centre of an even row, the other
        // way round in an odd one; the second block starts 20.7 higher.
        assert_eq!((a.wordlines[0], b.wordlines[0]), (410, -410));
        assert_eq!((a.wordlines[1], b.wordlines[1]), (820, 1640));
        assert_eq!((a.wordlines[2], b.wordlines[2]), (2870, 2050));
        assert_eq!(
            (a.wordlines[16], b.wordlines[17]),
            (20700 + 410, 20700 + 1640)
        );
        assert_eq!(
            g.straps,
            vec![
                ArrayStrap {
                    ground: true,
                    x0: 0,
                    x1: 4420
                },
                ArrayStrap {
                    ground: false,
                    x0: 8840,
                    x1: 13260
                }
            ]
        );
        // The one-port kit has one port.
        let one = tech.bitcell_kit.as_ref().unwrap().geometry(16, 4).unwrap();
        assert_eq!(one.ports.len(), 1);
        assert_eq!(one.ports[0].wordlines, one.wordlines);
        // A kit that names a port it does not have is refused.
        let mut wrong = kit.clone();
        wrong.ports = 1;
        assert!(wrong.geometry(32, 4).is_err());
    }

    /// Runs only where the PDK is installed: `RUSTSRAM_PDK_ROOT=... cargo test -- --ignored`.
    #[test]
    #[ignore = "needs the installed PDK"]
    fn binding_matches_installed_pdk() {
        let root = std::env::var("RUSTSRAM_PDK_ROOT").expect("RUSTSRAM_PDK_ROOT");
        let tech = Tech::load(&description()).unwrap();
        let binding = tech.bind(Path::new(&root));
        assert!(binding.matches(), "{:?}", binding.mismatches);
        assert!(
            binding.built.values().all(Option::is_some),
            "{:?}",
            binding.built
        );
        // An installation without its git directory has no revision to read; the file
        // hashes are what binds it.
        if let Some(installed) = binding.installed_revision.as_deref() {
            assert_eq!(installed, tech.pdk.revision.as_str());
        }
    }
}
