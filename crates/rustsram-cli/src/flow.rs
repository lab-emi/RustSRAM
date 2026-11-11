// SPDX-License-Identifier: Apache-2.0
//! Compile and verify, independent of where the results are stored.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use rustsram_cells::{KitLibrary, LeafLibrary};
use rustsram_gen::physical::{Macro, PhysicalOptions, implement, implement_sram};
use rustsram_gen::regfile::{self, RegfileOptions};
use rustsram_gen::sram::{self, SramOptions};
use rustsram_spec::CheckStatus;
use rustsram_spec::manifest::{FileRecord, PdkRecord};
use rustsram_spec::{CheckRecord, Manifest, MemorySpec, Product};
use rustsram_tech::{Tech, sha256_bytes};
use rustsram_verify::{circuit, gates, logic, tools};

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
            let sram = sram::build(spec, tech, SramOptions::default())
                .map_err(|e| FlowError::Failed(e.to_string()))?;
            let kit =
                KitLibrary::load(tech, pdk_root).map_err(|e| FlowError::Failed(e.to_string()))?;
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
    /// Threads of a deck run, and simulator runs at a time.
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
) -> Result<Verified, FlowError> {
    let (threads, cycles) = (options.threads, options.cycles);
    let io = |e: std::io::Error| FlowError::Failed(e.to_string());
    fs::create_dir_all(work).map_err(io)?;
    fs::create_dir_all(evidence).map_err(io)?;
    // Evidence paths are recorded relative to the work directory, which the tools see as an
    // absolute path.
    let work = &fs::canonicalize(work).map_err(io)?;
    let m = &compiled.layout;
    let mut checks = gates::physical_gates(
        m,
        tech,
        cells,
        pdk_root,
        &views_dir.join(&compiled.names["gds"]),
        &views_dir.join(&compiled.names["cdl"]),
        work,
        &work.join("physical"),
        threads,
    );
    // The netlist the layout was checked against, simulated against the Verilog model.
    let mut gate_design = m.design.clone();
    gate_design.insts.retain(|i| !i.pins.is_empty());
    let mut model = logic::check(
        spec,
        &gate_design,
        tech,
        cells,
        pdk_root,
        &work.join("logic"),
        cycles,
    );
    model.scope.insert(
        "claim".into(),
        "the Verilog model equals the gate netlist that LVS matched to the layout; no timing"
            .into(),
    );
    // The layout itself, extracted and simulated with the PDK's device models.
    let simulation = if options.circuit {
        let circuit_options = circuit::CircuitOptions {
            cycles: options.circuit_cycles,
            period_ps: options
                .period_ps
                .unwrap_or(tech.simulation.regfile_period_ps),
            mismatch_samples: options
                .mismatch_samples
                .unwrap_or(tech.simulation.mismatch_samples),
            threads,
            every_word: options.every_word
                || spec.words <= circuit::CircuitOptions::EVERY_WORD_LIMIT,
            timeout_s: options.simulation_timeout_s,
        };
        circuit::check(
            spec,
            &gate_design,
            tech,
            pdk_root,
            &views_dir.join(&compiled.names["gds"]),
            work,
            &work.join("circuit"),
            circuit_options,
        )
    } else {
        CheckRecord::unverified("skipped on request")
    };
    checks.insert(
        "model_agreement".into(),
        model_agreement(&model, &simulation),
    );
    checks.insert("simulation".into(), simulation);
    checks.insert("logic".into(), model);
    for name in rustsram_spec::manifest::RELEASE_CHECKS {
        checks
            .entry((*name).to_string())
            .or_insert_with(|| CheckRecord::unverified("not implemented for this product yet"));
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
    for (tool, args) in [
        (tech.checks.tool.as_str(), ["-v"]),
        ("iverilog", ["-V"]),
        (tech.simulation.tool.as_str(), ["-v"]),
        (tech.extract.tool.as_str(), ["--version"]),
    ] {
        if let Ok(v) = tools::version(tool, &args) {
            tool_versions.insert(tool.to_string(), v);
        }
    }
    Ok(Verified {
        checks,
        tools: tool_versions,
        evidence: copied,
    })
}

/// Whether the delivered models describe the circuit that was simulated.
///
/// The Verilog model is the source of the vectors the circuit simulation was compared
/// with, and the reference of the gate-level comparison: it agrees when both passed.
/// Timing models are compared once they exist; until then the record has no verdict.
fn model_agreement(logic: &CheckRecord, simulation: &CheckRecord) -> CheckRecord {
    let mut record = CheckRecord::unverified("not run");
    record.scope.insert("verilog".into(), "the vectors of the circuit simulation are the outputs of the Verilog model; the gate netlist is compared with the same model".into());
    record.scope.insert(
        "liberty".into(),
        "timing, constraint and power values against direct circuit simulation".into(),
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
        _ => "Verilog model: not compared with the circuit simulation",
    };
    record.summary = format!("{verilog}; Liberty: no timing view yet");
    record
}
