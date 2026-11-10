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
    /// Roles of the cells the register-file generator instantiates.
    pub roles: BTreeMap<String, CellRole>,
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
}

fn default_sim_delay() -> u32 {
    100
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
        let text = fs::read_to_string(path)
            .map_err(|source| TechError::Io { path: path.to_path_buf(), source })?;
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
            for (what, v) in [("width", layer.width), ("space", layer.space)] {
                if v <= 0 || v % self.manufacturing_grid != 0 {
                    return bad(format!("{} {what} {v} is not a positive grid multiple", layer.name));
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
        PdkBinding {
            root: root.to_path_buf(),
            pinned_revision: self.pdk.revision.clone(),
            installed_revision: git_head(root),
            files,
            mismatches,
        }
    }

    /// The drawing layer of a named mask layer.
    pub fn drawing(&self, name: &str) -> GdsLayer {
        self.layers.get(name).map(|l| l.drawing).unwrap_or_else(|| panic!("unknown layer {name}"))
    }

    /// The routing layer of the given index (0 = lowest).
    pub fn routing_layer(&self, name: &str) -> Option<(usize, &RoutingLayer)> {
        self.routing.iter().enumerate().find(|(_, l)| l.name == name)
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
    }

    /// Runs only where the PDK is installed: `RUSTSRAM_PDK_ROOT=... cargo test -- --ignored`.
    #[test]
    #[ignore = "needs the installed PDK"]
    fn binding_matches_installed_pdk() {
        let root = std::env::var("RUSTSRAM_PDK_ROOT").expect("RUSTSRAM_PDK_ROOT");
        let tech = Tech::load(&description()).unwrap();
        let binding = tech.bind(Path::new(&root));
        assert!(binding.matches(), "{:?}", binding.mismatches);
        assert_eq!(binding.installed_revision.as_deref(), Some(tech.pdk.revision.as_str()));
    }
}
