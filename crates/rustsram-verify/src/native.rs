// SPDX-License-Identifier: Apache-2.0
//! Native RustEDA verification. Each verdict comes from the named tool's structured
//! report, including on the negative exit codes used for violations and mismatches.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::BufReader;
use std::path::{Path, PathBuf};

use rusteda_compute::device::DeviceChoice;
use rustsram_cells::{LeafLibrary, gds};
use rustsram_gen::physical::Macro;
use rustsram_spec::{CheckRecord, CheckStatus};
use rustsram_tech::Tech;
use serde::Deserialize;

use crate::controls::{self, Defect};
use crate::extract;
use crate::gates::{defect_of, drc_check_name, evidence};
use crate::tools::{self, Limits, ToolError};

pub const RCX: &str = "rustrcx";
pub const SPICE: &str = "rustspice";
pub const DRC: &str = "rustdrc";
pub const LVS: &str = "rustlvs";
pub const SIM: &str = "rustsim";

/// Backend selected for a verification or characterisation run.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Backend {
    /// RustEDA extraction, simulation and physical checks.
    Native,
    /// The installed PDK's external referee tools.
    #[default]
    Referee,
}

impl Backend {
    pub fn name(self) -> &'static str {
        match self {
            Self::Native => "native",
            Self::Referee => "referee",
        }
    }

    /// The count is available when every process is selected by the native backend.
    pub fn legacy_tool_calls(self) -> Option<u32> {
        (self == Self::Native).then_some(0)
    }
}

impl std::str::FromStr for Backend {
    type Err = &'static str;

    fn from_str(name: &str) -> Result<Self, Self::Err> {
        match name {
            "native" => Ok(Self::Native),
            "referee" => Ok(Self::Referee),
            _ => Err("expected native or referee"),
        }
    }
}

/// Explicit circuit and verification bounds for supported macro sizes.
#[derive(Clone, Copy, Debug)]
pub struct ResourceLimits {
    pub input_bytes: u64,
    pub report_bytes: u64,
    pub drc_shapes: usize,
    pub drc_violations: usize,
    pub drc_tiles: usize,
    pub drc_memory_bytes: usize,
    pub lvs_devices: usize,
    pub lvs_diagnostics: usize,
    pub spice_points: usize,
    pub spice_result_mib: usize,
    pub spice_cards: usize,
    pub spice_expanded_mib: usize,
    pub hierarchy_depth: usize,
}

pub const LIMITS: ResourceLimits = ResourceLimits {
    input_bytes: 256 << 20,
    report_bytes: 128 << 20,
    drc_shapes: 48_000_000,
    drc_violations: 250_000,
    drc_tiles: 131_072,
    drc_memory_bytes: 19 << 30,
    lvs_devices: 3_000_000,
    lvs_diagnostics: 50_000,
    spice_points: 1_000_000,
    spice_result_mib: 4096,
    spice_cards: 3_000_000,
    spice_expanded_mib: 512,
    hierarchy_depth: 64,
};

/// Name used by the same PDK's built-in native decks and extraction rules.
pub fn pdk(tech: &Tech) -> Result<&'static str, String> {
    match tech.name.as_str() {
        "ihp-sg13g2" => Ok("ihp-sg13g2"),
        "sky130hd" => Ok("sky130A"),
        "gf180mcu-7t5v0" => Ok("gf180mcuD"),
        name => Err(format!("{name}: no native RustEDA PDK mapping")),
    }
}

/// Routes the existing deck preparation and waveform measurements to the native tools.
pub fn technology(tech: &Tech) -> Result<Tech, String> {
    pdk(tech)?;
    let mut tech = tech.clone();
    tech.extract.tool = RCX.into();
    tech.extract.parasitics =
        "RustRCX hierarchical device geometry and ground/coupling capacitance".into();
    if let Some(model) = &tech.extract.native_pull_up_model {
        tech.extract.pull_up_model.clone_from(model);
    }
    tech.simulation.tool = SPICE.into();
    Ok(tech)
}

pub(crate) fn path(path: &Path) -> String {
    path.display().to_string()
}

pub(crate) fn tool_error(tool: &str, message: impl Into<String>) -> ToolError {
    ToolError::Io {
        tool: tool.into(),
        source: std::io::Error::other(message.into()),
    }
}

pub(crate) fn check_size(path: &Path, max: u64) -> Result<(), String> {
    let size = fs::metadata(path)
        .map_err(|e| format!("{}: {e}", path.display()))?
        .len();
    if size > max {
        return Err(format!(
            "{}: {size} bytes exceed the limit of {max}",
            path.display()
        ));
    }
    Ok(())
}

pub(crate) fn read_report<T: for<'a> Deserialize<'a>>(path: &Path) -> Result<T, String> {
    check_size(path, LIMITS.report_bytes)?;
    let file = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    serde_json::from_reader(BufReader::new(file)).map_err(|e| format!("{}: {e}", path.display()))
}

fn reported<T: for<'a> Deserialize<'a>>(
    tool: &str,
    args: &[String],
    dir: &Path,
    report: &Path,
    limits: Limits,
) -> Result<(i32, T), String> {
    let log = report.with_extension("log");
    let code = match tools::run_with_stdout(tool, args, dir, report, &log, limits) {
        Ok(_) => 0,
        Err(ToolError::Failed {
            status: code @ (1 | 2),
            ..
        }) => code,
        Err(err) => return Err(err.to_string()),
    };
    read_report(report).map(|report| (code, report))
}

#[derive(Deserialize)]
struct Diagnostic {
    message: String,
}

#[derive(Deserialize)]
struct SimReport {
    schema: String,
    ok: bool,
    passed: bool,
    events_processed: usize,
    error: Option<Diagnostic>,
}

pub(crate) fn simulate_logic(
    tech: &Tech,
    pdk_root: &Path,
    dir: &Path,
    files: &[&str],
    threads: u32,
    device: DeviceChoice,
) -> Result<String, ToolError> {
    let report = dir.join("rustsim.json");
    let log = dir.join("rustsim.log");
    let threads = if threads == 0 {
        tools::default_threads()
    } else {
        threads
    };
    let mut args = vec![
        "run".into(),
        "--top".into(),
        "tb".into(),
        "--json".into(),
        "--threads".into(),
        threads.to_string(),
        "--device".into(),
        device.name().into(),
        "--define".into(),
        "RUSTSRAM_DIRECTIONAL_SWITCHES".into(),
    ];
    for define in &tech.stdcells.verilog_defines {
        args.extend(["--define".into(), define.clone()]);
    }
    if pdk(tech).map_err(|e| tool_error(SIM, e))? == "sky130A" {
        args.extend(["--define".into(), "UNIT_DELAY=".into()]);
    }
    args.extend(
        tech.stdcells
            .verilog
            .iter()
            .map(|file| path(&pdk_root.join(file))),
    );
    args.extend(files.iter().map(|&file| file.into()));
    let limits = Limits::SMALL.with_compute(device, Some(threads));
    let run = tools::run_with_stdout(SIM, &args, dir, &report, &log, limits);
    if let Err(error) = run {
        return Err(read_report::<SimReport>(&report)
            .ok()
            .and_then(|report| report.error)
            .map_or(error, |diagnostic| {
                tool_error(
                    SIM,
                    format!("{}; see {}", diagnostic.message, report.display()),
                )
            }));
    }
    let report: SimReport = read_report(&report).map_err(|e| tool_error(SIM, e))?;
    if report.schema != "rusteda.v1"
        || !report.ok
        || !report.passed
        || report.events_processed == 0
        || report.error.is_some()
    {
        return Err(tool_error(
            SIM,
            format!("invalid simulation verdict; see {}", log.display()),
        ));
    }
    fs::read_to_string(&log).map_err(|e| tool_error(SIM, e.to_string()))
}

#[derive(Deserialize)]
struct DrcReport {
    schema: String,
    ok: bool,
    status: String,
    deck: Option<String>,
    rules_evaluated: Option<usize>,
    total_violations: Option<usize>,
    expanded_shapes: Option<usize>,
    rule_counts: BTreeMap<String, usize>,
    diagnostic: Option<Diagnostic>,
}

fn drc(
    pdk: &str,
    top: &str,
    gds: &Path,
    suite: &str,
    dir: &Path,
    threads: u32,
    device: DeviceChoice,
) -> Result<DrcReport, String> {
    let report = dir.join("drc.json");
    let threads = if threads == 0 {
        tools::default_threads()
    } else {
        threads
    }
    .clamp(1, 64);
    let limits = Limits::DECK.with_compute(device, Some(threads));
    let (code, report): (_, DrcReport) = reported(
        DRC,
        &[
            "check".into(),
            "--gds".into(),
            path(gds),
            "--pdk".into(),
            pdk.into(),
            "--top".into(),
            top.into(),
            "--suite".into(),
            suite.into(),
            "--threads".into(),
            threads.to_string(),
            "--device".into(),
            device.name().into(),
            "--max-input-bytes".into(),
            LIMITS.input_bytes.to_string(),
            "--max-shapes".into(),
            LIMITS.drc_shapes.to_string(),
            "--max-violations".into(),
            LIMITS.drc_violations.to_string(),
            "--max-tiles".into(),
            LIMITS.drc_tiles.to_string(),
            "--max-memory-bytes".into(),
            LIMITS.drc_memory_bytes.to_string(),
            "--tile-dbu".into(),
            "50000".into(),
            "--json".into(),
        ],
        dir,
        &report,
        limits,
    )?;
    if report.schema != "rusteda.v1" {
        return Err(format!("{DRC}: unknown report schema {}", report.schema));
    }
    match (
        code,
        report.ok,
        report.status.as_str(),
        report.total_violations,
    ) {
        (0, true, "clean", Some(0)) | (1, false, "violations", Some(1..))
            if report.deck.is_some()
                && report.expanded_shapes.is_some()
                && report.rules_evaluated.is_some_and(|n| n > 0) =>
        {
            Ok(report)
        }
        (_, _, "unverified", _) => Err(report.diagnostic.map_or_else(
            || format!("{DRC}: unverified"),
            |diagnostic| format!("{DRC}: {}", diagnostic.message),
        )),
        _ => Err(format!("{DRC}: inconsistent exit status and report")),
    }
}

#[derive(Deserialize)]
struct LvsReport {
    schema: String,
    verdict: String,
    ok: bool,
    devices_layout: usize,
    devices_schematic: usize,
    error: Option<Diagnostic>,
}

fn sky130_lvs_setup(dir: &Path) -> Result<PathBuf, String> {
    let setup = dir.join("lvs-setup.json");
    fs::write(
        &setup,
        serde_json::json!({
            "schema": "rustlvs.setup.v1",
            "device_aliases": {
                "sky130_fd_pr__nfet_01v8": "nfet_01v8",
                "sky130_fd_pr__special_nfet_01v8": "nfet_01v8",
                "special_nfet_01v8": "nfet_01v8",
                "sky130_fd_pr__pfet_01v8": "pfet_01v8",
                "sky130_fd_pr__pfet_01v8_hvt": "pfet_01v8",
                "pfet_01v8_hvt": "pfet_01v8",
                "sky130_fd_pr__special_pfet_01v8_hvt": "pfet_01v8",
                "special_pfet_01v8_hvt": "pfet_01v8",
                "sky130_fd_pr__nfet_01v8_lvt": "nfet_01v8_lvt",
                "sky130_fd_pr__pfet_01v8_lvt": "pfet_01v8_lvt",
                "sky130_fd_pr__nfet_03v3_nvt": "nfet_03v3_nvt",
                "sky130_fd_pr__nfet_g5v0d10v5": "nfet_g5v0d10v5",
                "sky130_fd_pr__pfet_g5v0d10v5": "pfet_g5v0d10v5",
                "sky130_fd_pr__res_generic_po": "res_generic_po",
                "sky130_fd_pr__diode_pw2nd_05v5": "diode_pw2nd_05v5",
                "sky130_fd_pr__cap_mim_m3_1": "cap_mim_m3_1",
                "sky130_fd_pr__cap_mim_m3_2": "cap_mim_m3_2"
            },
            "primitive_models": {
                "nmos": "Mosfet",
                "pmos": "Mosfet",
                "nfet_01v8": "Mosfet",
                "pfet_01v8": "Mosfet",
                "pfet_01v8_hvt": "Mosfet",
                "nfet_01v8_lvt": "Mosfet",
                "pfet_01v8_lvt": "Mosfet",
                "nfet_03v3_nvt": "Mosfet",
                "nfet_g5v0d10v5": "Mosfet",
                "pfet_g5v0d10v5": "Mosfet",
                "special_nfet_01v8": "Mosfet",
                "special_pfet_01v8_hvt": "Mosfet",
                "sky130_fd_pr__special_nfet_01v8": "Mosfet",
                "sky130_fd_pr__special_pfet_01v8_hvt": "Mosfet",
                "diode_pw2nd_05v5": "Diode",
                "sky130_fd_pr__diode_pd2nw_05v5": "Diode",
                "res_generic_po": "Resistor",
                "cap_mim_m3_1": "Capacitor",
                "cap_mim_m3_2": "Capacitor"
            },
            "ignore_classes": [
                "sky130_fd_sc_hd__fill_*",
                "sky130_fd_sc_hd__decap_*",
                "sky130_fd_sc_hd__tapvpwrvgnd_*",
                "sky130_fd_sc_hd__diode_dummy_*"
            ],
            "short_classes": ["res_generic_po"]
        })
        .to_string(),
    )
    .map_err(|e| e.to_string())?;
    Ok(setup)
}

/// Normalizes SKY130 standard-cell CDL MOSFET cards whose foundry `w`/`l` are written in
/// micrometres without a unit suffix (e.g. `w=0.65 l=0.15`) to SI metres (`0.65u`/`0.15u`)
/// and drops unextracted CDL-only placeholder attributes (`area`, `perim`, `topography`,
/// `sa`, `sb`, `sd`, `mult`) so `RustLVS` compares physical W/L against `RustRCX`.
fn sky130_lvs_schematic(schematic: &Path, dir: &Path) -> Result<PathBuf, String> {
    check_size(schematic, LIMITS.input_bytes)?;
    let source =
        fs::read_to_string(schematic).map_err(|e| format!("{}: {e}", schematic.display()))?;
    let mut out = String::with_capacity(source.len());
    let mut in_stdcell_fet = false;
    for line in source.lines() {
        let trimmed = line.trim_start();
        let is_cont = trimmed.starts_with('+');
        if !is_cont {
            in_stdcell_fet = trimmed.split_whitespace().nth(5).is_some_and(|model| {
                matches!(
                    model,
                    "nfet_01v8" | "pfet_01v8_hvt" | "special_nfet_01v8" | "special_pfet_01v8_hvt"
                )
            });
        }
        if in_stdcell_fet {
            let mut first = true;
            for token in line.split_whitespace() {
                if let Some((key, val)) = token.split_once('=') {
                    if matches!(
                        key,
                        "area" | "perim" | "topography" | "sa" | "sb" | "sd" | "mult"
                    ) {
                        continue;
                    }
                    if matches!(key, "w" | "l")
                        && !val.is_empty()
                        && val.chars().all(|c| c.is_ascii_digit() || c == '.')
                    {
                        if !first {
                            out.push(' ');
                        }
                        out.push_str(key);
                        out.push('=');
                        out.push_str(val);
                        out.push('u');
                        first = false;
                        continue;
                    }
                }
                if !first {
                    out.push(' ');
                }
                out.push_str(token);
                first = false;
            }
            out.push('\n');
        } else {
            out.push_str(line);
            out.push('\n');
        }
    }
    let path = dir.join("schematic.cdl");
    fs::write(&path, out).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(path)
}

fn lvs(
    tech: &Tech,
    top: &str,
    layout: &Path,
    schematic: &Path,
    dir: &Path,
    threads: u32,
    device: DeviceChoice,
) -> Result<LvsReport, String> {
    let report = dir.join("lvs.json");
    let limits = dir.join("limits.json");
    let threads = if threads == 0 {
        tools::default_threads()
    } else {
        threads
    }
    .clamp(1, 256);
    fs::write(
        &limits,
        serde_json::json!({
            "max_bytes": LIMITS.input_bytes,
            "max_devices": LIMITS.lvs_devices,
            "max_depth": LIMITS.hierarchy_depth,
            "max_diagnostics": LIMITS.lvs_diagnostics,
        })
        .to_string(),
    )
    .map_err(|e| e.to_string())?;
    let mut args = vec![
        "compare".into(),
        "--pdk".into(),
        pdk(tech)?.into(),
        "--top".into(),
        top.into(),
        "--layout".into(),
        path(layout),
    ];
    let schematic_path = if tech.name == "sky130hd" {
        let setup = sky130_lvs_setup(dir)?;
        args.extend(["--setup".into(), path(&setup)]);
        sky130_lvs_schematic(schematic, dir)?
    } else {
        schematic.to_path_buf()
    };
    args.extend([
        "--schematic".into(),
        path(&schematic_path),
        "--flat".into(),
        "--threads".into(),
        threads.to_string(),
        "--device".into(),
        device.name().into(),
        "--limits".into(),
        path(&limits),
        "--json".into(),
    ]);
    let run_limits = Limits::DECK.with_compute(device, Some(threads));
    let (code, report): (_, LvsReport) = reported(LVS, &args, dir, &report, run_limits)?;
    if report.schema != "rusteda.v1" {
        return Err(format!("{LVS}: unknown report schema {}", report.schema));
    }
    match (code, report.ok, report.verdict.as_str()) {
        (0, true, "pass") | (1, false, "fail") => Ok(report),
        (_, _, "unverified") => Err(report.error.map_or_else(
            || format!("{LVS}: unverified"),
            |diagnostic| format!("{LVS}: {}", diagnostic.message),
        )),
        _ => Err(format!("{LVS}: inconsistent exit status and report")),
    }
}

fn control(
    m: &Macro,
    tech: &Tech,
    cells: &LeafLibrary,
    dir: &Path,
    defect: Defect,
) -> Result<PathBuf, String> {
    let layout = controls::inject(m, tech, defect)
        .ok_or_else(|| format!("no location for {} control", defect.name()))?;
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let gds = dir.join(format!("{}.gds", defect.name()));
    fs::write(
        &gds,
        gds::write(&layout, cells.units).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    Ok(gds)
}

/// Runs native physical gates on the real artwork and on the same defect controls as the
/// referee. Limits and tool failures are retained as unverified, with the original reports.
pub fn physical_gates(
    m: &Macro,
    tech: &Tech,
    cells: &LeafLibrary,
    gds: &Path,
    cdl: &Path,
    base: &Path,
    dir: &Path,
    threads: u32,
) -> BTreeMap<String, CheckRecord> {
    physical_gates_with_device(
        m,
        tech,
        cells,
        gds,
        cdl,
        base,
        dir,
        threads,
        DeviceChoice::from_env_or_default(),
    )
}

/// [`physical_gates`] with an explicit compute accelerator policy propagated to `rustdrc`,
/// `rustrcx`, and `rustlvs`.
pub fn physical_gates_with_device(
    m: &Macro,
    tech: &Tech,
    cells: &LeafLibrary,
    gds: &Path,
    cdl: &Path,
    base: &Path,
    dir: &Path,
    threads: u32,
    device: DeviceChoice,
) -> BTreeMap<String, CheckRecord> {
    let mut out = BTreeMap::new();
    let gds = gds.canonicalize();
    let cdl = cdl.canonicalize();
    for suite in ["main", "antenna"] {
        let run = dir.join(suite);
        let control_dir = run.join("control");
        let mut record = CheckRecord::unverified("RustDRC did not return a verdict");
        record.tool = DRC.into();
        record.scope.insert("suite".into(), suite.into());
        let result = (|| {
            fs::create_dir_all(&run).map_err(|e| e.to_string())?;
            let gds = gds.as_ref().map_err(ToString::to_string)?;
            drc(pdk(tech)?, &m.name, gds, suite, &run, threads, device)
        })();
        match result {
            Ok(report) => {
                record.status = if report.ok {
                    CheckStatus::Passed
                } else {
                    CheckStatus::Failed
                };
                let violations = report.total_violations.unwrap_or_default();
                let rules = report.rules_evaluated.unwrap_or_default();
                record
                    .scope
                    .insert("deck".into(), report.deck.unwrap_or_default());
                record.values.extend([
                    ("violations".into(), violations as f64),
                    ("rules_evaluated".into(), rules as f64),
                    (
                        "expanded_shapes".into(),
                        report.expanded_shapes.unwrap_or_default() as f64,
                    ),
                ]);
                record.summary = format!("{violations} violations in {rules} rules");
                record.values.extend(
                    report
                        .rule_counts
                        .into_iter()
                        .map(|(rule, count)| (format!("rule.{rule}"), count as f64)),
                );
                // Only a passing layout can establish the gate's defect control.
                if report.ok {
                    match control(m, tech, cells, &control_dir, defect_of(suite)).and_then(|gds| {
                        drc(
                            pdk(tech)?,
                            &m.name,
                            &gds,
                            suite,
                            &control_dir,
                            threads,
                            device,
                        )
                    }) {
                        Ok(report) => {
                            record.control_rejected = Some(!report.ok);
                            record.values.insert(
                                "control_violations".into(),
                                report.total_violations.unwrap_or_default() as f64,
                            );
                        }
                        Err(error) => {
                            record.scope.insert("control".into(), error);
                        }
                    }
                }
            }
            Err(error) => record.summary = error,
        }
        record.evidence = evidence(
            base,
            &[
                &run.join("drc.json"),
                &run.join("drc.log"),
                &control_dir.join("drc.json"),
                &control_dir.join("drc.log"),
            ],
        );
        out.insert(drc_check_name(suite), record);
    }
    let run = dir.join("lvs");
    let mut record = CheckRecord::unverified("RustLVS did not return a verdict");
    record.tool = format!("{RCX}; {LVS}");
    let compare = |gds: &Path, dir: &Path| {
        let ext = extract::extract_native(tech, gds, &m.name, dir, threads, device, false)
            .map_err(|e| e.to_string())?;
        lvs(
            tech,
            &m.name,
            &ext.netlist,
            cdl.as_ref().map_err(ToString::to_string)?,
            dir,
            threads,
            device,
        )
    };
    let result = gds
        .as_ref()
        .map_err(ToString::to_string)
        .and_then(|gds| compare(gds, &run));
    let mut paths = Vec::new();
    let mut collect = |run: &Path| {
        paths.extend(
            ["extract.json", "extract.log", "lvs.json", "lvs.log"].map(|file| run.join(file)),
        );
    };
    collect(&run);
    match result {
        Ok(report) => {
            record.status = if report.ok {
                CheckStatus::Passed
            } else {
                CheckStatus::Failed
            };
            record.summary = if report.ok {
                "layout and schematic match".into()
            } else {
                "layout and schematic differ".into()
            };
            record.values.extend([
                ("devices_layout".into(), report.devices_layout as f64),
                ("devices_schematic".into(), report.devices_schematic as f64),
            ]);
            if report.ok {
                let mut verdicts = Vec::new();
                for defect in [Defect::Open, Defect::Short] {
                    let control_dir = run.join(defect.name());
                    let verdict = control(m, tech, cells, &control_dir, defect)
                        .and_then(|gds| compare(&gds, &control_dir));
                    collect(&control_dir);
                    match verdict {
                        Ok(report) => verdicts.push(!report.ok),
                        Err(error) => {
                            record.scope.insert(defect.name().into(), error);
                        }
                    }
                }
                if verdicts.len() == 2 {
                    record.control_rejected = Some(verdicts.into_iter().all(|rejected| rejected));
                }
            }
        }
        Err(error) => record.summary = error,
    }
    record.evidence = evidence(
        base,
        &paths.iter().map(PathBuf::as_path).collect::<Vec<_>>(),
    );
    out.insert("lvs".into(), record);
    out
}
