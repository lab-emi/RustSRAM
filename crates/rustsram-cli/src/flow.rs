// SPDX-License-Identifier: Apache-2.0
//! Compile and verify, independent of where the results are stored.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use rusteda_compute::device::DeviceChoice;
use rustsram_cells::{KitLibrary, LeafLibrary};
use rustsram_char::model::Characterisation;
use rustsram_gen::physical::{Macro, PhysicalOptions, implement, implement_sram};
use rustsram_gen::regfile::{self, RegfileOptions};
use rustsram_gen::sram::{self, SramOptions};
use rustsram_spec::CheckStatus;
use rustsram_spec::manifest::{FileRecord, PdkRecord};
use rustsram_spec::{CheckRecord, Manifest, MemorySpec, Product};
use rustsram_tech::{Tech, sha256_bytes};
use rustsram_verify::native::Backend;
use rustsram_verify::reduce::Reduction;
use rustsram_verify::{circuit, gates, logic, native, tools};

/// A compiled macro with its views.
#[derive(Debug)]
pub struct Compiled {
    /// The placed and routed macro.
    pub layout: Macro,
    /// File contents by view key.
    pub views: BTreeMap<&'static str, Vec<u8>>,
    /// File name by view key.
    pub names: BTreeMap<&'static str, String>,
    /// Measured properties of the layout.
    pub metrics: BTreeMap<String, f64>,
}

/// Why a flow step failed.
#[derive(Debug, thiserror::Error)]
pub enum FlowError {
    /// The request is outside what this version builds.
    #[error("{0}")]
    Unsupported(String),
    /// A generator or view writer failed.
    #[error("{0}")]
    Failed(String),
}

/// The PDK binding of a technology description as a manifest record.
pub fn pdk_record(tech: &Tech, pdk_root: &Path) -> PdkRecord {
    let binding = tech.bind(pdk_root);
    PdkRecord {
        name: tech.name.clone(),
        source: tech.pdk.source.clone(),
        version: tech.pdk.version.clone(),
        pinned_revision: tech.pdk.revision.clone(),
        installed_revision: binding.installed_revision.clone(),
        matches_description: binding.matches(),
        files: binding.files,
        built: binding.built,
    }
}

/// Compiles a specification. The result is a function of the specification, the
/// technology description and the PDK files only.
pub fn compile(
    spec: &MemorySpec,
    tech: &Tech,
    cells: &LeafLibrary,
    pdk_root: &Path,
) -> Result<Compiled, FlowError> {
    compile_with(spec, tech, cells, pdk_root, SramOptions::default())
}

/// [`compile`] with other choices of the SRAM generator than its defaults: for experiments
/// that compare a choice before it becomes the default.
pub fn compile_with(
    spec: &MemorySpec,
    tech: &Tech,
    cells: &LeafLibrary,
    pdk_root: &Path,
    sram_options: SramOptions,
) -> Result<Compiled, FlowError> {
    if spec.pdk != tech.name {
        return Err(FlowError::Unsupported(format!(
            "the specification names PDK {}, the technology description is {}",
            spec.pdk, tech.name
        )));
    }
    let layout = match spec.product {
        Product::Regfile => {
            let rf = regfile::build(spec, tech, RegfileOptions::default())
                .map_err(|e| FlowError::Failed(e.to_string()))?;
            implement(rf, tech, cells, &PhysicalOptions::default())
                .map_err(|e| FlowError::Failed(e.to_string()))?
        }
        Product::Sram => {
            let sram = sram::build(spec, tech, sram_options)
                .map_err(|e| FlowError::Failed(e.to_string()))?;
            // The kit of cells with as many ports as the memory has.
            let kit = KitLibrary::load_for(tech, pdk_root, sram.ports)
                .map_err(|e| FlowError::Failed(e.to_string()))?;
            implement_sram(sram, tech, cells, &kit, &PhysicalOptions::default())
                .map_err(|e| FlowError::Failed(e.to_string()))?
        }
    };
    let views = rustsram_views::build(spec, &layout, tech, cells, pdk_root)
        .map_err(|e| FlowError::Failed(e.to_string()))?;
    let names = rustsram_views::file_names(&layout.name);
    let um2 = (tech.dbu_per_um * tech.dbu_per_um) as f64;
    let area = layout.floorplan.width as f64 * layout.floorplan.height as f64 / um2;
    let bits = spec.words as f64 * spec.width as f64;
    let mut metrics = BTreeMap::new();
    metrics.insert(
        "width_um".to_string(),
        layout.floorplan.width as f64 / tech.dbu_per_um as f64,
    );
    metrics.insert(
        "height_um".to_string(),
        layout.floorplan.height as f64 / tech.dbu_per_um as f64,
    );
    metrics.insert("area_um2".to_string(), area);
    metrics.insert("bits".to_string(), bits);
    metrics.insert("area_per_bit_um2".to_string(), area / bits);
    metrics.insert(
        "cells".to_string(),
        (layout.design.insts.len() - layout.floorplan.fillers) as f64,
    );
    metrics.insert("filler_cells".to_string(), layout.floorplan.fillers as f64);
    metrics.insert("routed_nets".to_string(), layout.stats.nets as f64);
    metrics.insert("routing_rounds".to_string(), layout.stats.iterations as f64);
    metrics.insert("routing_layers".to_string(), layout.stats.layers as f64);
    metrics.insert("routing_cuts".to_string(), layout.cuts.len() as f64);
    metrics.insert("routing_failures".to_string(), 0.0);
    metrics.insert("gds_bytes".to_string(), views["gds"].len() as f64);
    let wire_um: f64 = layout
        .wires
        .iter()
        .filter(|w| w.layer >= 1)
        .map(|w| w.rect.width().max(w.rect.height()) as f64)
        .sum::<f64>()
        / tech.dbu_per_um as f64;
    metrics.insert("wire_length_um".to_string(), wire_um);
    Ok(Compiled {
        layout,
        views,
        names,
        metrics,
    })
}

/// A manifest for freshly compiled views: every check unverified.
pub fn fresh_manifest(
    spec: &MemorySpec,
    tech: &Tech,
    pdk_root: &Path,
    compiled: &Compiled,
) -> Manifest {
    let mut manifest = Manifest::new(spec.clone(), pdk_record(tech, pdk_root));
    manifest.generator_version = env!("CARGO_PKG_VERSION").to_string();
    for (key, bytes) in &compiled.views {
        manifest.views.insert(
            (*key).to_string(),
            FileRecord {
                path: compiled.names[key].clone(),
                sha256: sha256_bytes(bytes),
                bytes: bytes.len() as u64,
            },
        );
    }
    manifest.metrics = compiled.metrics.clone();
    manifest
}

/// The files `verify` leaves behind.
#[derive(Debug)]
pub struct Verified {
    /// Check records by manifest key.
    pub checks: BTreeMap<String, CheckRecord>,
    /// Version line of each tool that ran.
    pub tools: BTreeMap<String, String>,
    /// Evidence files, relative to the evidence directory.
    pub evidence: Vec<PathBuf>,
}

/// What `verify` runs.
#[derive(Clone, Copy, Debug)]
pub struct VerifyOptions {
    /// Implementation of the physical and electrical checks.
    pub backend: Backend,
    /// Compute accelerator policy propagated to native RustEDA tools.
    pub device: DeviceChoice,
    /// Threads of a deck run, and simulator runs at a time (`0` = all logical cores).
    pub threads: u32,
    /// Random cycles of the gate-level comparison with the Verilog model.
    pub cycles: u32,
    /// Whether to run the post-layout circuit simulation.
    pub circuit: bool,
    /// Random cycles of the circuit simulation.
    pub circuit_cycles: u32,
    /// Clock period of the circuit simulation in picoseconds; the technology's default when
    /// `None`.
    pub period_ps: Option<f64>,
    /// Mismatch samples per corner; the technology's default when `None`.
    pub mismatch_samples: Option<u32>,
    /// Address every word in the circuit simulation, however many there are. Otherwise
    /// memories above [`circuit::CircuitOptions::EVERY_WORD_LIMIT`] words are simulated on
    /// a stated subset of their words.
    pub every_word: bool,
    /// Wall-clock limit of one simulator run in seconds; derived from the size of the run
    /// when `None`.
    pub simulation_timeout_s: Option<u64>,
    /// Simulate the critical path of an SRAM (the rows of the addressed words and three
    /// bit slices) instead of the whole macro. `None`: for macros above
    /// [`CRITICAL_PATH_ABOVE`] transistors.
    pub critical_path: Option<bool>,
}

/// An SRAM with more transistors than this is simulated on its critical path unless the
/// caller asks for the whole macro: a whole-macro run costs about ten milliseconds per
/// transistor and clock cycle, and a check is sixteen runs of about forty cycles.
pub const CRITICAL_PATH_ABOVE: usize = 12_000;

/// Transistors of a macro, estimated from its netlist: six per one-port bitcell (eight per
/// two-port bitcell) and ten per cell.
fn transistor_estimate(design: &rustsram_gen::netlist::Design) -> usize {
    let cells: usize = design
        .blocks
        .iter()
        .map(|b| match b.kind {
            rustsram_gen::netlist::BlockKind::BitcellArray {
                rows,
                columns,
                reference_columns,
                ports,
            } => (4 + 2 * ports as usize) * rows as usize * (columns + reference_columns) as usize,
        })
        .sum();
    cells + 10 * design.insts.len()
}

/// Runs the gates of a compiled macro. `views_dir` holds the views as written by `compile`;
/// work files go to `work`, evidence files to `evidence` (both are created).
pub fn verify(
    spec: &MemorySpec,
    compiled: &Compiled,
    tech: &Tech,
    cells: &LeafLibrary,
    pdk_root: &Path,
    views_dir: &Path,
    work: &Path,
    evidence: &Path,
    options: VerifyOptions,
    liberty: &[Characterisation],
) -> Result<Verified, FlowError> {
    let threads = if options.threads == 0 {
        tools::default_threads()
    } else {
        options.threads
    };
    let cycles = options.cycles;
    let io = |e: std::io::Error| FlowError::Failed(e.to_string());
    fs::create_dir_all(work).map_err(io)?;
    fs::create_dir_all(evidence).map_err(io)?;
    // Evidence paths are recorded relative to the work directory, which the tools see as an
    // absolute path.
    let work = &fs::canonicalize(work).map_err(io)?;
    let m = &compiled.layout;
    let setup;
    let tech = if options.backend == Backend::Native {
        setup = native::technology(tech).map_err(FlowError::Unsupported)?;
        &setup
    } else {
        tech
    };
    let gds = views_dir.join(&compiled.names["gds"]);
    let cdl = views_dir.join(&compiled.names["cdl"]);
    let physical = work.join("physical");
    let mut checks = if options.backend == Backend::Native {
        native::physical_gates_with_device(
            m,
            tech,
            cells,
            &gds,
            &cdl,
            work,
            &physical,
            threads,
            options.device,
        )
    } else {
        gates::physical_gates(
            m, tech, cells, pdk_root, &gds, &cdl, work, &physical, threads,
        )
    };
    // The netlist the layout was checked against, simulated against the Verilog model.
    let mut gate_design = m.design.clone();
    gate_design.insts.retain(|i| !i.pins.is_empty());
    let mut model = logic::check_with_options(
        spec,
        &gate_design,
        tech,
        cells,
        pdk_root,
        &work.join("logic"),
        cycles,
        options.backend,
        threads,
        options.device,
    );
    model.scope.insert(
        "claim".into(),
        "the Verilog model equals the gate netlist that LVS matched to the layout; no timing"
            .into(),
    );
    // The layout itself, extracted and simulated with the PDK's device models: at the
    // period its timing view states for each corner, when it has one and the caller names
    // no period.
    let periods = if options.period_ps.is_none() {
        view_periods(tech, liberty)
    } else {
        BTreeMap::new()
    };
    let stated = circuit::Stated {
        periods_ps: periods.clone(),
        windows: view_windows(tech, liberty),
    };
    let simulation = if options.circuit {
        let circuit_options = circuit::CircuitOptions {
            cycles: options.circuit_cycles,
            period_ps: options.period_ps.unwrap_or(match spec.product {
                Product::Regfile => tech.simulation.regfile_period_ps,
                Product::Sram => tech.simulation.sram_period_ps,
            }),
            mismatch_samples: options.mismatch_samples.unwrap_or_else(|| {
                if options.backend == Backend::Native {
                    0
                } else {
                    tech.simulation.mismatch_samples
                }
            }),
            threads,
            every_word: options.every_word
                || spec.words <= circuit::CircuitOptions::EVERY_WORD_LIMIT,
            timeout_s: options.simulation_timeout_s,
            sample_fraction: match spec.product {
                Product::Regfile => circuit::Timeline::BEFORE_INPUTS,
                Product::Sram => circuit::Timeline::BEFORE_NEXT_EDGE,
            },
            device: options.device,
        };
        // An SRAM is simulated from a copy of its layout that names every routed net, so
        // that the end of an access can be timed inside the macro; a large one on its
        // critical path: the words the stimulus addresses.
        let sram_probe = if spec.product == Product::Sram {
            let words: Vec<u32> = if circuit_options.every_word {
                (0..spec.words).collect()
            } else {
                rustsram_views::verilog::focus_words(spec)
            };
            Some(sram_probe(
                spec,
                &gate_design,
                m,
                tech,
                cells,
                &words,
                options.critical_path,
                &work.join("circuit"),
            )?)
        } else {
            None
        };
        let probe = sram_probe.as_ref().map(SramProbe::probe);
        circuit::check(
            spec,
            &gate_design,
            tech,
            pdk_root,
            &gds,
            probe,
            work,
            &work.join("circuit"),
            circuit_options,
            &stated,
        )
    } else {
        CheckRecord::unverified("skipped on request")
    };
    checks.insert(
        "model_agreement".into(),
        model_agreement(&model, &simulation, tech, liberty, &periods),
    );
    checks.insert("simulation".into(), simulation);
    checks.insert("logic".into(), model);
    for name in rustsram_spec::manifest::RELEASE_CHECKS {
        checks
            .entry((*name).to_string())
            .or_insert_with(|| CheckRecord::unverified("not implemented for this product yet"));
    }
    if options.backend == Backend::Native {
        for record in checks.values_mut() {
            record
                .scope
                .insert("backend".into(), options.backend.name().into());
            record
                .scope
                .insert("device".into(), options.device.name().into());
            record.values.insert("legacy_tool_calls".into(), 0.0);
        }
    }
    // Evidence: every file a record names, copied next to the records.
    let mut copied = Vec::new();
    for record in checks.values() {
        for file in &record.evidence {
            let from = work.join(&file.path);
            let to = evidence.join(&file.path);
            if let Some(parent) = to.parent() {
                fs::create_dir_all(parent).map_err(io)?;
            }
            fs::copy(&from, &to).map_err(io)?;
            copied.push(PathBuf::from(&file.path));
        }
    }
    let mut tool_versions = BTreeMap::new();
    let tools: Vec<(&str, &str)> = if options.backend == Backend::Native {
        let mut native = vec![
            (native::RCX, "--version"),
            (native::DRC, "--version"),
            (native::LVS, "--version"),
            (native::SIM, "--version"),
        ];
        if options.circuit {
            native.push((native::SPICE, "--version"));
        }
        native
    } else {
        vec![
            (&tech.checks.tool, "-v"),
            ("iverilog", "-V"),
            (&tech.simulation.tool, "-v"),
            (&tech.extract.tool, "--version"),
        ]
    };
    for (tool, flag) in tools {
        if let Ok(v) = tools::version(tool, &[flag]) {
            tool_versions.insert(tool.to_string(), v);
        }
    }
    Ok(Verified {
        checks,
        tools: tool_versions,
        evidence: copied,
    })
}

/// The labelled layout of an SRAM, what to watch in it, and its critical path when it is
/// simulated on one.
struct SramProbe {
    gds: PathBuf,
    observe: Vec<String>,
    reduction: Option<Reduction>,
    /// The critical path of the first and the last bit only: with it, the energy of the
    /// critical path is extended to the whole word (characterisation).
    fewer: Option<Reduction>,
}

impl SramProbe {
    fn probe(&self) -> circuit::Probe<'_> {
        circuit::Probe {
            gds: &self.gds,
            observe: &self.observe,
            reduction: self.reduction.as_ref(),
            fewer: None,
        }
    }

    /// [`SramProbe::probe`] with the second critical path prepared as well.
    fn probe_with_fewer(&self) -> circuit::Probe<'_> {
        circuit::Probe {
            fewer: self.fewer.as_ref(),
            ..self.probe()
        }
    }
}

/// Writes the labelled layout of an SRAM into `dir` and describes its critical path for a
/// stimulus that addresses `words`: used when `critical` says so, or for a macro above
/// [`CRITICAL_PATH_ABOVE`] transistors.
#[allow(clippy::too_many_arguments)]
fn sram_probe(
    spec: &MemorySpec,
    gate_design: &rustsram_gen::netlist::Design,
    m: &Macro,
    tech: &Tech,
    cells: &LeafLibrary,
    words: &[u32],
    critical: Option<bool>,
    dir: &Path,
) -> Result<SramProbe, FlowError> {
    let io = |e: std::io::Error| FlowError::Failed(e.to_string());
    let mut observe = sram::observed_nets(gate_design);
    let reduce = critical.unwrap_or(transistor_estimate(gate_design) > CRITICAL_PATH_ABOVE);
    // For the energy: every bit and the addressed rows (the periphery of a bit is what an
    // access drives; a netlist of a few bits cannot be extended to the word, see
    // `rustsram_char::sram::characterise`).
    let fewer = if reduce {
        let every: Vec<u32> = (0..spec.width).collect();
        let path = sram::critical_path(gate_design, tech, spec.column_mux, words, &every)
            .map_err(|e| FlowError::Failed(e.to_string()))?;
        Some(Reduction {
            description: "Every bit and the rows of the addressed words, for the energy.".into(),
            keep_pins: path.keep_pins,
            ties: path.ties,
        })
    } else {
        None
    };
    let reduction = if reduce {
        // Four bits spread over the word: the slices nearest to and farthest from the
        // control and the word-line drivers, and two between them.
        let bits = [0, spec.width / 3, 2 * spec.width / 3, spec.width - 1];
        let path = sram::critical_path(gate_design, tech, spec.column_mux, words, &bits)
            .map_err(|e| FlowError::Failed(e.to_string()))?;
        // Only what is left can be watched.
        observe.retain(|net| !path.ties.iter().any(|(tied, _)| tied == net));
        let list = |v: &[u32]| v.iter().map(u32::to_string).collect::<Vec<_>>().join(", ");
        Some(Reduction {
            description: format!(
                "Critical path: bits {} of {} and rows {} of {} (the rows of the addressed words); the word lines of the other rows are tied low and the other bits report their read as done.",
                list(&path.bits),
                spec.width,
                list(&path.rows),
                spec.words / spec.column_mux,
            ),
            keep_pins: path.keep_pins,
            ties: path.ties,
        })
    } else {
        None
    };
    let labelled = rustsram_verify::probe::labelled(m, tech);
    let bytes = rustsram_cells::gds::write(&labelled.layout, cells.units)
        .map_err(|e| FlowError::Failed(e.to_string()))?;
    fs::create_dir_all(dir).map_err(io)?;
    let gds = dir.join(format!("{}.probe.gds", m.name));
    fs::write(&gds, bytes).map_err(io)?;
    Ok(SramProbe {
        gds,
        observe,
        reduction,
        fewer,
    })
}

/// The timing view of a corner of the technology, if `views` has one.
fn view_of<'a>(
    views: &'a [Characterisation],
    corner: &rustsram_tech::Corner,
) -> Option<&'a Characterisation> {
    let label = rustsram_char::sram::corner_label(corner);
    views.iter().find(|v| v.corner == label)
}

/// Clock period of the circuit simulation by corner, in picoseconds: the minimum period
/// the corner's timing view states. A corner without a view of its own runs at the longest
/// minimum period of all views. Empty without views.
fn view_periods(tech: &Tech, views: &[Characterisation]) -> BTreeMap<String, f64> {
    let period = |v: &Characterisation| {
        v.min_period_s
            .values()
            .copied()
            .fold(None, |m: Option<f64>, t| Some(m.map_or(t, |m| m.max(t))))
    };
    let longest = views
        .iter()
        .filter_map(period)
        .fold(None, |m: Option<f64>, t| Some(m.map_or(t, |m| m.max(t))));
    let mut out = BTreeMap::new();
    for corner in &tech.corners {
        let own = view_of(views, corner).and_then(period);
        if let Some(t) = own.or(longest) {
            // Whole picoseconds, rounded up: the period is written into decks and records.
            out.insert(corner.name.clone(), (t * 1e12).ceil());
        }
    }
    out
}

/// Set-up and hold time of every input bit by corner, from the views: the windows the
/// circuit simulation confines the inputs to in its constraint runs.
fn view_windows(tech: &Tech, views: &[Characterisation]) -> BTreeMap<String, circuit::Windows> {
    let mut out = BTreeMap::new();
    for corner in &tech.corners {
        let Some(view) = view_of(views, corner) else {
            continue;
        };
        let mut windows = circuit::Windows::new();
        for pin in &view.pins {
            let Some(c) = &pin.constraint else {
                continue;
            };
            match pin.width {
                Some(width) => {
                    for bit in 0..width {
                        windows.insert(format!("{}[{bit}]", pin.name), (c.setup_s, c.hold_s));
                    }
                }
                None => {
                    windows.insert(pin.name.clone(), (c.setup_s, c.hold_s));
                }
            }
        }
        if !windows.is_empty() {
            out.insert(corner.name.clone(), windows);
        }
    }
    out
}

/// Largest relative difference between a clock-to-output delay of a timing view and the
/// one the circuit simulation measured at the same clock transition and load.
pub const DELAY_TOLERANCE: f64 = 0.08;

/// Compares the clock-to-output delays of the views, scaled by `scale`, with the ones the
/// circuit simulation measured. Returns the comparisons as record values and the corners
/// that differ by more than [`DELAY_TOLERANCE`]; `None` when a corner with a view has no
/// measured delay.
fn compare_delays(
    simulation: &CheckRecord,
    tech: &Tech,
    views: &[Characterisation],
    scale: f64,
) -> Option<(BTreeMap<String, f64>, Vec<String>)> {
    let span = rustsram_char::sram::SLEW_THRESHOLDS.1 - rustsram_char::sram::SLEW_THRESHOLDS.0;
    let transition = tech.simulation.input_slew_ps * 1e-12 * span;
    let load = tech.simulation.output_load_ff * 1e-15;
    let mut values = BTreeMap::new();
    let mut differing = Vec::new();
    for corner in &tech.corners {
        let Some(view) = view_of(views, corner) else {
            continue;
        };
        // After the clock edge, and (the unregistered read of a register file) after a
        // change of an input: the latest arc of each kind against what the run measured.
        for (timing_type, quantity) in [
            ("rising_edge", "clock_to_data_ps"),
            ("combinational", "input_to_data_ps"),
        ] {
            let Some(stated) = view
                .pins
                .iter()
                .flat_map(|p| &p.arcs)
                .filter(|a| a.timing_type == timing_type)
                .map(|a| {
                    a.cell_rise
                        .at(transition, load)
                        .max(a.cell_fall.at(transition, load))
                })
                .fold(None, |m: Option<f64>, t| Some(m.map_or(t, |m| m.max(t))))
            else {
                continue;
            };
            let stated = stated * scale;
            let measured = simulation
                .values
                .get(&format!("{}.{quantity}", corner.name))?
                * 1e-12;
            let deviation = (measured - stated) / stated;
            values.insert(format!("liberty.{}.{quantity}", corner.name), stated * 1e12);
            values.insert(
                format!("simulation.{}.{quantity}", corner.name),
                measured * 1e12,
            );
            values.insert(
                format!(
                    "deviation.{}{}",
                    corner.name,
                    if timing_type == "rising_edge" {
                        ""
                    } else {
                        ".from_input"
                    }
                ),
                deviation,
            );
            if deviation.abs() > DELAY_TOLERANCE {
                differing.push(format!(
                    "{} {}: view {:.0} ps, simulation {:.0} ps",
                    corner.name,
                    if timing_type == "rising_edge" {
                        "after the clock"
                    } else {
                        "after an input"
                    },
                    stated * 1e12,
                    measured * 1e12
                ));
            }
        }
    }
    if values.is_empty() {
        return None;
    }
    Some((values, differing))
}

/// Whether the delivered models describe the circuit that was simulated.
///
/// The Verilog model is the source of the vectors the circuit simulation was compared
/// with, and the reference of the gate-level comparison: it agrees when both passed.
/// The timing views agree when the circuit simulation, an independent set of runs under
/// another stimulus, passed at the period each view states and measured the
/// clock-to-output delay the view states. The control is the same comparison with the
/// delays of the views shortened by a fifth, which must be found to differ.
fn model_agreement(
    logic: &CheckRecord,
    simulation: &CheckRecord,
    tech: &Tech,
    views: &[Characterisation],
    periods: &BTreeMap<String, f64>,
) -> CheckRecord {
    let mut record = CheckRecord::unverified("not run");
    record.scope.insert("verilog".into(), "the vectors of the circuit simulation are the outputs of the Verilog model; the gate netlist is compared with the same model".into());
    record.scope.insert(
        "liberty".into(),
        format!(
            "the circuit simulation runs at the minimum period each view states and must pass there, once more with every input confined to the set-up and hold window the view states; the clock-to-output delay it measures (clock transition {} ps rail to rail, load {} fF) must be within {:.0} % of the view's table at that point. Capacitances, pulse widths, energy and leakage of the views are not compared here.",
            tech.simulation.input_slew_ps,
            tech.simulation.output_load_ff,
            DELAY_TOLERANCE * 100.0
        ),
    );
    if let Some(samples) = simulation.values.get("checks") {
        record
            .values
            .insert("verilog.circuit_samples".into(), *samples);
    }
    if let Some(samples) = logic.values.get("checks") {
        record
            .values
            .insert("verilog.gate_samples".into(), *samples);
    }
    let verilog = match (logic.status, simulation.status) {
        (CheckStatus::Failed, _) | (_, CheckStatus::Failed) => {
            record.status = CheckStatus::Failed;
            record.summary =
                "the Verilog model differs from the gate netlist or from the circuit simulation"
                    .into();
            return record;
        }
        (CheckStatus::Passed, CheckStatus::Passed) => {
            "Verilog model: agrees with the gate netlist and the circuit simulation"
        }
        _ => {
            record.summary =
                "Verilog model: not compared with the circuit simulation; Liberty: not compared"
                    .into();
            return record;
        }
    };
    if views.is_empty() {
        record.summary = format!("{verilog}; Liberty: no timing view yet (run characterize)");
        return record;
    }
    if periods.is_empty() {
        record.summary = format!(
            "{verilog}; Liberty: the circuit simulation ran at a period the caller named, not at the periods of the views"
        );
        return record;
    }
    let Some((values, differing)) = compare_delays(simulation, tech, views, 1.0) else {
        record.summary =
            format!("{verilog}; Liberty: the circuit simulation measured no clock-to-output delay");
        return record;
    };
    record.values.extend(values);
    for (corner, period) in periods {
        record.values.insert(format!("period_ps.{corner}"), *period);
    }
    record.control_rejected =
        compare_delays(simulation, tech, views, 0.8).map(|(_, differing)| !differing.is_empty());
    if differing.is_empty() {
        record.status = CheckStatus::Passed;
        record.summary = format!(
            "{verilog}; Liberty: the circuit simulation passes at the stated minimum periods and measures the stated clock-to-output delays within {:.0} %",
            DELAY_TOLERANCE * 100.0
        );
    } else {
        record.status = CheckStatus::Failed;
        record.summary = format!(
            "{verilog}; Liberty: clock-to-output delays differ ({})",
            differing.join("; ")
        );
    }
    record
}

/// What `characterize` runs.
#[derive(Clone, Copy, Debug)]
pub struct CharacterizeOptions {
    /// Implementation of extraction and simulation.
    pub backend: Backend,
    /// Compute accelerator policy propagated to native RustEDA tools.
    pub device: DeviceChoice,
    /// Corners simulated at a time (`0` = all logical cores).
    pub threads: u32,
    /// Total host thread budget shared across concurrent corner and scan workers
    /// (`0` = all logical cores).
    pub total_threads: u32,
    /// Clock period of the runs in picoseconds; the technology's default when `None`.
    pub period_ps: Option<f64>,
    /// As [`VerifyOptions::critical_path`].
    pub critical_path: Option<bool>,
    /// Wall-clock limit of one simulator run in seconds; derived from the size of the run
    /// when `None`.
    pub simulation_timeout_s: Option<u64>,
    /// Find the minimum clock period by simulating at shorter periods (seven more runs per
    /// corner) instead of deriving it from the recovery of one run.
    pub period_scan: bool,
    /// Periods of the scan simulated at a time per corner.
    pub scan_parallel: usize,
}

/// The timing views of a macro.
#[derive(Debug)]
pub struct Characterised {
    /// One per corner with a timing view.
    pub views: Vec<Characterisation>,
    /// Files by name: one Liberty file per view, and `characterisation.json` with the
    /// data of all views and what each run measured.
    pub files: BTreeMap<String, Vec<u8>>,
}

/// Name of the stored data of all views of a macro.
pub const CHARACTERISATION_FILE: &str = "characterisation.json";

/// Characterises a compiled macro at every corner of the technology that has a timing
/// view. Work files go to `work`.
pub fn characterize(
    spec: &MemorySpec,
    compiled: &Compiled,
    tech: &Tech,
    cells: &LeafLibrary,
    pdk_root: &Path,
    views_dir: &Path,
    work: &Path,
    options: CharacterizeOptions,
) -> Result<Characterised, FlowError> {
    characterize_impl(
        spec, compiled, tech, cells, pdk_root, views_dir, work, options, false,
    )
    .map(|(native, _)| native)
}

/// Runs both simulators on the same extracted and reduced SRAM netlist. Each transient
/// uses the same stimulus, options expressible in both tools, and DUT SPICE files.
pub fn characterize_same_extraction(
    spec: &MemorySpec,
    compiled: &Compiled,
    tech: &Tech,
    cells: &LeafLibrary,
    pdk_root: &Path,
    views_dir: &Path,
    work: &Path,
    mut options: CharacterizeOptions,
) -> Result<(Characterised, Characterised), FlowError> {
    if spec.product != Product::Sram {
        return Err(FlowError::Unsupported(
            "timing parity is an SRAM gate".into(),
        ));
    }
    options.backend = Backend::Native;
    options.critical_path = Some(true);
    let (native, reference) = characterize_impl(
        spec, compiled, tech, cells, pdk_root, views_dir, work, options, true,
    )?;
    Ok((native, reference.expect("a reference run was requested")))
}

fn characterize_impl(
    spec: &MemorySpec,
    compiled: &Compiled,
    tech: &Tech,
    cells: &LeafLibrary,
    pdk_root: &Path,
    views_dir: &Path,
    work: &Path,
    options: CharacterizeOptions,
    reference: bool,
) -> Result<(Characterised, Option<Characterised>), FlowError> {
    let setup;
    let tech = if options.backend == Backend::Native {
        setup = native::technology(tech).map_err(FlowError::Unsupported)?;
        &setup
    } else {
        tech
    };
    if spec.product != Product::Sram {
        return characterize_regfile(
            spec, compiled, tech, cells, pdk_root, views_dir, work, options,
        )
        .map(|result| (result, None));
    }
    let io = |e: std::io::Error| FlowError::Failed(e.to_string());
    let failed = |e: String| FlowError::Failed(e);
    fs::create_dir_all(work).map_err(io)?;
    let work = &fs::canonicalize(work).map_err(io)?;
    let m = &compiled.layout;
    let cell_counts = m.design.cell_counts();
    let mut gate_design = m.design.clone();
    gate_design.insts.retain(|i| !i.pins.is_empty());
    // The first and the last word: different rows and different columns.
    let words = (0, spec.words - 1);
    let probe = sram_probe(
        spec,
        &gate_design,
        m,
        tech,
        cells,
        &[words.0, words.1],
        options.critical_path,
        work,
    )?;
    let extract_threads = if options.total_threads == 0 {
        tools::default_threads()
    } else {
        options.total_threads
    };
    let ports: Vec<String> = gate_design.ports.iter().map(|p| p.name.clone()).collect();
    let prepared = circuit::prepare_with(
        &spec.name,
        &ports,
        tech,
        pdk_root,
        &views_dir.join(&compiled.names["gds"]),
        Some(probe.probe_with_fewer()),
        &work.join("netlists"),
        extract_threads,
        options.device,
    )
    .map_err(failed)?;
    let simulated = prepared
        .netlists
        .values()
        .map(|(p, _)| p.devices)
        .max()
        .unwrap_or(0);
    let corner_workers = if options.threads == 0 {
        tools::default_threads()
    } else {
        options.threads
    };
    let corner_count = tech.corners.iter().filter(|c| c.timing_view).count().max(1);
    let active_corners = corner_count.min(corner_workers.max(1) as usize).max(1);
    let per_corner_threads = tools::child_thread_budget(options.total_threads, active_corners);
    let limits = tools::Limits {
        timeout_s: options.simulation_timeout_s.unwrap_or_else(|| {
            tools::Limits::DECK.timeout_s.max(
                (simulated as f64 * 10.0 * circuit::CircuitOptions::SECONDS_PER_DEVICE_CYCLE)
                    as u64,
            )
        }),
        ..tools::Limits::DECK
    }
    .with_compute(options.device, Some(per_corner_threads));
    // The races of every port: each run of the characterisation takes those of its own.
    let mut races = Vec::new();
    for sel in rustsram_char::sram::PortSel::of(&gate_design) {
        for prefix in sel.prefixes() {
            races.extend(sram::setup_races_for(&gate_design, &prefix));
        }
    }
    let inputs = rustsram_char::sram::Inputs {
        spec,
        design: &gate_design,
        cell_counts: &cell_counts,
        periphery: cells.drawn_cells(),
        tech,
        pdk_root,
        prepared: &prepared,
        compared: probe.reduction.as_ref().map(|r| r.keep_pins.as_slice()),
        fewer_compared: probe.fewer.as_ref().map(|r| r.keep_pins.as_slice()),
        observe: &probe.observe,
        races: &races,
        words,
        area_um2: compiled.metrics["area_um2"],
        period_s: options.period_ps.map_or_else(
            || rustsram_char::sram::default_period_s(spec, tech),
            |p| p * 1e-12,
        ),
        period_scan: options.period_scan,
        scan_parallel: options.scan_parallel,
        dir: &work.join("runs"),
        limits,
    };
    let path = probe.reduction.as_ref().map(|r| r.description.as_str());
    let result = characterize_sram_corners(&inputs, corner_workers, options.backend, path)?;
    let reference = if reference {
        let mut tech = tech.clone();
        tech.simulation.tool = "ngspice".into();
        if let Some(native_osdi) = &tech.models.native_osdi {
            tech.models.osdi.retain(|model| native_osdi.contains(model));
        }
        let inputs = rustsram_char::sram::Inputs {
            tech: &tech,
            dir: &work.join("ngspice-reference"),
            ..inputs
        };
        Some(characterize_sram_corners(
            &inputs,
            corner_workers,
            Backend::Referee,
            path,
        )?)
    } else {
        None
    };
    Ok((result, reference))
}

fn characterize_sram_corners(
    inputs: &rustsram_char::sram::Inputs<'_>,
    threads: u32,
    backend: Backend,
    critical_path: Option<&str>,
) -> Result<Characterised, FlowError> {
    let tech = inputs.tech;
    let corners: Vec<_> = tech.corners.iter().filter(|c| c.timing_view).collect();
    if corners.is_empty() {
        return Err(FlowError::Unsupported(format!(
            "{}: no corner has a timing view",
            tech.name
        )));
    }
    let mut results = Vec::with_capacity(corners.len());
    for batch in corners.chunks(threads.max(1) as usize) {
        let batch_results: Vec<_> = std::thread::scope(|scope| {
            let handles: Vec<_> = batch
                .iter()
                .map(|corner| {
                    scope.spawn(move || rustsram_char::sram::characterise(inputs, corner))
                })
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().unwrap_or_else(|_| Err("a run panicked".into())))
                .collect()
        });
        results.extend(batch_results);
    }
    let mut views = Vec::new();
    let mut measured = BTreeMap::new();
    let mut files = BTreeMap::new();
    for (corner, result) in corners.iter().zip(results) {
        let (view, run) = result.map_err(|e| FlowError::Failed(format!("{}: {e}", corner.name)))?;
        files.insert(
            format!("{}.lib", view.library_name()),
            view.to_liberty().into_bytes(),
        );
        measured.insert(view.corner.clone(), run);
        views.push(view);
    }
    files.insert(
        CHARACTERISATION_FILE.to_string(),
        stored_characterisation(&views, &measured, critical_path, backend)?,
    );
    Ok(Characterised { views, files })
}

/// The stored data of all views of a macro: the views, what each run measured, and the
/// critical path the runs were made on, if any.
fn stored_characterisation<M: serde::Serialize>(
    views: &[Characterisation],
    measured: &BTreeMap<String, M>,
    critical_path: Option<&str>,
    backend: Backend,
) -> Result<Vec<u8>, FlowError> {
    #[derive(serde::Serialize)]
    struct Stored<'a, M> {
        backend: Backend,
        #[serde(skip_serializing_if = "Option::is_none")]
        legacy_tool_calls: Option<u32>,
        views: &'a [Characterisation],
        measured: &'a BTreeMap<String, M>,
        critical_path: Option<&'a str>,
    }
    let mut json = serde_json::to_string_pretty(&Stored {
        backend,
        legacy_tool_calls: backend.legacy_tool_calls(),
        views,
        measured,
        critical_path,
    })
    .map_err(|e| FlowError::Failed(e.to_string()))?;
    json.push('\n');
    Ok(json.into_bytes())
}

/// [`characterize`] for a register file: the whole macro, from its labelled layout.
#[allow(clippy::too_many_arguments)]
fn characterize_regfile(
    spec: &MemorySpec,
    compiled: &Compiled,
    tech: &Tech,
    cells: &LeafLibrary,
    pdk_root: &Path,
    views_dir: &Path,
    work: &Path,
    options: CharacterizeOptions,
) -> Result<Characterised, FlowError> {
    let io = |e: std::io::Error| FlowError::Failed(e.to_string());
    let failed = |e: String| FlowError::Failed(e);
    fs::create_dir_all(work).map_err(io)?;
    let work = &fs::canonicalize(work).map_err(io)?;
    let m = &compiled.layout;
    let cell_counts = m.design.cell_counts();
    let mut gate_design = m.design.clone();
    gate_design.insts.retain(|i| !i.pins.is_empty());
    // The clock is timed at the cells that capture the inputs: they need names.
    let labelled = rustsram_verify::probe::labelled(m, tech);
    let probe_gds = work.join(format!("{}.probe.gds", m.name));
    fs::write(
        &probe_gds,
        rustsram_cells::gds::write(&labelled.layout, cells.units)
            .map_err(|e| FlowError::Failed(e.to_string()))?,
    )
    .map_err(io)?;
    let extract_threads = if options.total_threads == 0 {
        tools::default_threads()
    } else {
        options.total_threads
    };
    let ports: Vec<String> = gate_design.ports.iter().map(|p| p.name.clone()).collect();
    let prepared = circuit::prepare_with(
        &spec.name,
        &ports,
        tech,
        pdk_root,
        &views_dir.join(&compiled.names["gds"]),
        Some(circuit::Probe {
            gds: &probe_gds,
            observe: &[],
            reduction: None,
            fewer: None,
        }),
        &work.join("netlists"),
        extract_threads,
        options.device,
    )
    .map_err(failed)?;
    let cycles = 2 * rustsram_char::regfile::words(spec).len() + 4;
    let corners: Vec<&rustsram_tech::Corner> =
        tech.corners.iter().filter(|c| c.timing_view).collect();
    if corners.is_empty() {
        return Err(FlowError::Unsupported(format!(
            "{}: no corner has a timing view",
            tech.name
        )));
    }
    let corner_workers = if options.threads == 0 {
        tools::default_threads()
    } else {
        options.threads
    };
    let active_corners = corners.len().min(corner_workers.max(1) as usize).max(1);
    let per_corner_threads = tools::child_thread_budget(options.total_threads, active_corners);
    let limits = tools::Limits {
        timeout_s: options.simulation_timeout_s.unwrap_or_else(|| {
            tools::Limits::DECK.timeout_s.max(
                (prepared.whole.devices as f64
                    * cycles as f64
                    * circuit::CircuitOptions::SECONDS_PER_DEVICE_CYCLE) as u64,
            )
        }),
        ..tools::Limits::DECK
    }
    .with_compute(options.device, Some(per_corner_threads));
    let inputs = rustsram_char::regfile::Inputs {
        spec,
        design: &gate_design,
        cell_counts: &cell_counts,
        tech,
        pdk_root,
        prepared: &prepared,
        area_um2: compiled.metrics["area_um2"],
        period_s: options.period_ps.map_or_else(
            || rustsram_char::regfile::default_period_s(tech),
            |p| p * 1e-12,
        ),
        period_scan: options.period_scan,
        scan_parallel: options.scan_parallel,
        dir: &work.join("runs"),
        limits,
    };
    let mut results = Vec::with_capacity(corners.len());
    for batch in corners.chunks(corner_workers.max(1) as usize) {
        let batch_results: Vec<_> = std::thread::scope(|scope| {
            let handles: Vec<_> = batch
                .iter()
                .map(|corner| {
                    let inputs = &inputs;
                    scope.spawn(move || rustsram_char::regfile::characterise(inputs, corner))
                })
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().unwrap_or_else(|_| Err("a run panicked".into())))
                .collect()
        });
        results.extend(batch_results);
    }
    let mut views = Vec::new();
    let mut measured = BTreeMap::new();
    let mut files = BTreeMap::new();
    for (corner, result) in corners.iter().zip(results) {
        let (view, run) = result.map_err(|e| failed(format!("{}: {e}", corner.name)))?;
        files.insert(
            format!("{}.lib", view.library_name()),
            view.to_liberty().into_bytes(),
        );
        measured.insert(view.corner.clone(), run);
        views.push(view);
    }
    files.insert(
        CHARACTERISATION_FILE.to_string(),
        stored_characterisation(&views, &measured, None, options.backend)?,
    );
    Ok(Characterised { views, files })
}

/// The views stored by [`characterize`] in [`CHARACTERISATION_FILE`].
pub fn stored_views(json: &str) -> Result<Vec<Characterisation>, String> {
    #[derive(serde::Deserialize)]
    struct Stored {
        views: Vec<Characterisation>,
    }
    serde_json::from_str::<Stored>(json)
        .map(|s| s.views)
        .map_err(|e| e.to_string())
}
