// SPDX-License-Identifier: Apache-2.0
//! `rustsram`: the memory compiler of RustEDA.
//!
//! Every workspace command works on a workspace directory (`-w` / `--workspace`), holds no
//! state outside it, never prompts, and prints one `rusteda.v1` JSON envelope by default
//! (or a concise human-readable summary with `--format text`). A command that changes the
//! workspace names the revision it starts from (`--base-rev`) and fails with
//! `REVISION_CONFLICT` if that is no longer HEAD.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Parser, Subcommand, ValueEnum};
use rusteda_compute::device::{DeviceChoice, WorkloadProfile, select_device};
use rusteda_workspace::{
    Envelope, Error, ErrorCode, ErrorInfo, Invocation, JsonMap, JsonStyle, Result, Rev, Revision,
    Txn, Workspace, exit, hash,
};
use rustsram_cells::LeafLibrary;
use rustsram_char::model::Characterisation;
use rustsram_char::sizing::{self, Targets, Timing};
use rustsram_cli::flow::{self, Compiled};
use rustsram_cli::spec_schema::{
    self, BUILTIN_PDKS, PORTS_GRAMMAR, default_macro_name, render_schema_text,
    render_starter_spec_toml,
};
use rustsram_gen::sram::SramOptions;
use rustsram_spec::{CheckRecord, CheckStatus, Manifest, MemorySpec, Ports, Product, WriteMask};
use rustsram_tech::Tech;
use rustsram_verify::native::Backend;
use rustsram_verify::tools;

const TOOL: &str = "rustsram";
const SRAM_OPTIONS_FILE: &str = "sram-options.json";

const ROOT_AFTER_HELP: &str = "\
Getting Started:
  # 1. Inspect the spec.toml schema and port grammar (1rw | 2rw | <N>r<M>w)
  rustsram schema

  # 2. Generate a starter SRAM specification
  rustsram init-spec --pdk ihp-sg13g2 --words 64 --bits 8 --ports 1rw --column-mux 4 --out spec.toml

  # 3. Initialize a workspace and compile the macro (-w works before or after the subcommand)
  rustsram init -w ws
  rustsram -w ws compile --base-rev rev0 --spec spec.toml --pdk-root \"$RUSTSRAM_PDK_ROOT\"

  # 4. Characterize Liberty views and run verification gates with native RustEDA tools
  rustsram -w ws characterize --base-rev rev1 --macro sram_64x8_1rw_mux4 --backend native --device auto --threads 0
  rustsram -w ws verify --base-rev rev2 --macro sram_64x8_1rw_mux4 --backend native --device auto --threads 0

  # 5. Inspect workspace status in text mode or export a verified release bundle
  rustsram -w ws status --format text
  rustsram -w ws release --macro sram_64x8_1rw_mux4 --out release_bundle";

const COMPILE_AFTER_HELP: &str = "\
Examples:
  rustsram -w ws compile --base-rev rev0 --spec spec.toml --pdk-root \"$RUSTSRAM_PDK_ROOT\"
  rustsram compile -w ws --base-rev rev0 --spec spec.toml --tech custom.toml --format text";

const VERIFY_AFTER_HELP: &str = "\
Examples:
  rustsram -w ws verify --base-rev rev1 --macro sram_64x8_mux4 --backend native --device auto --threads 0
  rustsram verify -w ws --base-rev rev1 --macro sram_64x8_mux4 --skip-simulation --format text";

const CHARACTERIZE_AFTER_HELP: &str = "\
Examples:
  rustsram -w ws characterize --base-rev rev1 --macro sram_64x8_mux4 --backend native --device auto --threads 0
  rustsram characterize -w ws --base-rev rev1 --macro sram_64x8_mux4 --no-period-scan --threads 4";

const INIT_SPEC_AFTER_HELP: &str = "\
Examples:
  # Write a 64x8 single-port SRAM spec to a file
  rustsram init-spec --pdk ihp-sg13g2 --words 64 --bits 8 --ports 1rw --column-mux 4 --out spec.toml

  # Print a 2r1w register file spec to stdout
  rustsram init-spec --pdk sky130hd --product regfile --words 32 --bits 32 --ports 2r1w --chip-enable";

/// Compute accelerator target for native RustEDA child tools.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
enum DeviceArg {
    Cpu,
    Gpu,
    Auto,
    Metal,
    Cuda,
}

impl From<DeviceArg> for DeviceChoice {
    fn from(value: DeviceArg) -> Self {
        match value {
            DeviceArg::Cpu => Self::Cpu,
            DeviceArg::Gpu => Self::Gpu,
            DeviceArg::Auto => Self::Auto,
            DeviceArg::Metal => Self::Metal,
            DeviceArg::Cuda => Self::Cuda,
        }
    }
}

/// Output format for stdout.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
enum OutputFormat {
    Text,
    Json,
}

/// Product kind for `init-spec`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
enum ProductArg {
    Sram,
    Regfile,
}

impl From<ProductArg> for Product {
    fn from(value: ProductArg) -> Self {
        match value {
            ProductArg::Sram => Self::Sram,
            ProductArg::Regfile => Self::Regfile,
        }
    }
}

/// Write mask granularity for `init-spec`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
enum WriteMaskArg {
    None,
    Bit,
    Byte,
}

impl From<WriteMaskArg> for WriteMask {
    fn from(value: WriteMaskArg) -> Self {
        match value {
            WriteMaskArg::None => Self::None,
            WriteMaskArg::Bit => Self::Bit,
            WriteMaskArg::Byte => Self::Byte,
        }
    }
}

#[derive(Parser, Debug)]
#[command(
    name = "rustsram",
    version,
    about = "The memory compiler of RustEDA (SRAM and register-file layout, characterization, and verification)",
    after_help = ROOT_AFTER_HELP,
    disable_help_subcommand = true
)]
struct Cli {
    /// Workspace directory (accepted before or after any workspace subcommand).
    #[arg(short = 'w', long, global = true, value_name = "DIR")]
    workspace: Option<PathBuf>,

    /// Compute accelerator policy propagated to native RustEDA tools (`auto` default; env: RUSTEDA_DEVICE).
    #[arg(
        long,
        global = true,
        env = "RUSTEDA_DEVICE",
        value_enum,
        default_value_t = DeviceArg::Auto
    )]
    device: DeviceArg,

    /// Worker thread budget (`0` = all logical CPUs, default: 0).
    #[arg(long, global = true, value_name = "N")]
    threads: Option<u32>,

    /// Output format on stdout (default: json for workspace commands, text for schema/init-spec).
    #[arg(long, global = true, value_enum)]
    format: Option<OutputFormat>,

    /// Suppress informational messages on stderr.
    #[arg(short = 'q', long, global = true)]
    quiet: bool,

    /// Print compute scheduling and thread-budget diagnostics to stderr.
    #[arg(short = 'v', long, global = true)]
    verbose: bool,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Create an empty workspace.
    Init {},

    /// Compile a specification into the views of a macro.
    #[command(after_help = COMPILE_AFTER_HELP)]
    Compile {
        /// Revision the command starts from; must be HEAD.
        #[arg(long)]
        base_rev: String,
        /// Specification file (TOML). Run `rustsram schema` to view the schema.
        #[arg(long)]
        spec: PathBuf,
        /// Technology description; default: the one shipped for the PDK the specification names.
        #[arg(long)]
        tech: Option<PathBuf>,
        /// Root of the installed PDK; default: $RUSTSRAM_PDK_ROOT.
        #[arg(long)]
        pdk_root: Option<PathBuf>,
    },

    /// Run every acceptance gate on a compiled macro, each with a defect control.
    #[command(after_help = VERIFY_AFTER_HELP)]
    Verify {
        /// Revision the command starts from; must be HEAD.
        #[arg(long)]
        base_rev: String,
        /// Macro name.
        #[arg(long = "macro")]
        name: String,
        /// Root of the installed PDK; default: $RUSTSRAM_PDK_ROOT.
        #[arg(long)]
        pdk_root: Option<PathBuf>,
        /// Verification backend: native (RustEDA) or referee (PDK tools).
        #[arg(long, default_value = "referee")]
        backend: Backend,
        /// Random cycles of the gate-level comparison with the Verilog model.
        #[arg(long, default_value_t = 3000)]
        cycles: u32,
        /// Random cycles of the post-layout circuit simulation, after the writes that fill
        /// the words it addresses.
        #[arg(long, default_value_t = 24)]
        circuit_cycles: u32,
        /// Address every word in the circuit simulation. Without this, a memory of more
        /// than 16 words is simulated on a subset of its words, which the check states.
        #[arg(long)]
        every_word: bool,
        /// Wall-clock limit of one circuit simulation run in seconds; default: derived
        /// from the number of devices and cycles.
        #[arg(long)]
        simulation_timeout_s: Option<u64>,
        /// Clock period of the circuit simulation in picoseconds; default: the
        /// technology's value.
        #[arg(long)]
        period_ps: Option<f64>,
        /// Mismatch samples per corner; default: the technology's value.
        #[arg(long)]
        mismatch_samples: Option<u32>,
        /// Leave out the circuit simulation; its checks stay unverified.
        #[arg(long)]
        skip_simulation: bool,
        /// Simulate the whole macro, whatever its size. Without this, an SRAM (`1rw`,
        /// `2rw`, or `1r1w`) above about 12,000 transistors is simulated on its critical
        /// path: the rows of the addressed words and up to four bit slices, which the
        /// check states.
        #[arg(long, conflicts_with = "critical_path")]
        whole_macro: bool,
        /// Simulate the critical path of an SRAM even if the macro is small.
        #[arg(long)]
        critical_path: bool,
        /// Directory for the work files of the run (extracted netlists, waveforms: up to
        /// gigabytes); default: the system's temporary directory. A subdirectory is created
        /// in it and removed when the command ends.
        #[arg(long)]
        scratch: Option<PathBuf>,
        /// Keep the work files after the command ends.
        #[arg(long)]
        keep_scratch: bool,
    },

    /// Characterise a compiled macro into Liberty views, one per corner with a timing view.
    #[command(after_help = CHARACTERIZE_AFTER_HELP)]
    Characterize {
        /// Revision the command starts from; must be HEAD.
        #[arg(long)]
        base_rev: String,
        /// Macro name.
        #[arg(long = "macro")]
        name: String,
        /// Root of the installed PDK; default: $RUSTSRAM_PDK_ROOT.
        #[arg(long)]
        pdk_root: Option<PathBuf>,
        /// Extraction and simulation backend: native (RustEDA) or referee (PDK tools).
        #[arg(long, default_value = "referee")]
        backend: Backend,
        /// Recompile and measure stronger periphery drivers against a timing budget.
        #[arg(long)]
        size_periphery: bool,
        /// Maximum access time over the generated Liberty tables, in picoseconds.
        #[arg(long, requires = "size_periphery")]
        access_time_ps: Option<f64>,
        /// Maximum output slew over the generated Liberty tables, in picoseconds.
        #[arg(long, requires = "size_periphery")]
        output_slew_ps: Option<f64>,
        /// Clock period of the runs in picoseconds; default: the technology's value.
        #[arg(long)]
        period_ps: Option<f64>,
        /// Wall-clock limit of one simulation run in seconds; default: derived from the
        /// number of devices.
        #[arg(long)]
        simulation_timeout_s: Option<u64>,
        /// Simulate the whole macro, whatever its size (see `verify`).
        #[arg(long, conflicts_with = "critical_path")]
        whole_macro: bool,
        /// Simulate the critical path even if the macro is small.
        #[arg(long)]
        critical_path: bool,
        /// Derive the minimum clock period from the recovery of one run instead of
        /// simulating at shorter periods (seven runs less per corner, a longer period).
        #[arg(long)]
        no_period_scan: bool,
        /// Periods of the scan simulated at a time per corner (child thread pools are
        /// automatically budgeted so concurrent processes do not oversubscribe CPU cores).
        #[arg(long, default_value_t = 4)]
        scan_parallel: usize,
        /// Directory for the work files of the run; default: the system's temporary
        /// directory. A subdirectory is created in it and removed when the command ends.
        #[arg(long)]
        scratch: Option<PathBuf>,
        /// Keep the work files after the command ends.
        #[arg(long)]
        keep_scratch: bool,
    },

    /// Show the macros of a revision and the state of their checks.
    Status {
        /// Revision to read.
        #[arg(long, default_value = "HEAD")]
        rev: String,
    },

    /// Write the release bundle of a macro; refused unless every gate passed.
    Release {
        /// Revision to read.
        #[arg(long, default_value = "HEAD")]
        rev: String,
        /// Macro name.
        #[arg(long = "macro")]
        name: String,
        /// Directory to create; must not exist.
        #[arg(long)]
        out: PathBuf,
    },

    /// Print the documented `spec.toml` schema, port grammar, and valid examples.
    Schema {},

    /// Generate a validated starter `spec.toml` to `--out` or stdout.
    #[command(name = "init-spec", after_help = INIT_SPEC_AFTER_HELP)]
    InitSpec {
        /// Target PDK (built-in: ihp-sg13g2, sky130hd, gf180mcu-7t5v0; or custom via --tech).
        #[arg(long, default_value = "ihp-sg13g2")]
        pdk: String,
        /// Memory architecture: sram or regfile (inferred from --ports when omitted).
        #[arg(long, value_enum)]
        product: Option<ProductArg>,
        /// Logical word depth (>= 2; power of two for SRAM).
        #[arg(long, default_value_t = 64)]
        words: u32,
        /// Bits per word (1..=256).
        #[arg(long = "bits", alias = "width", default_value_t = 8)]
        bits: u32,
        /// Port configuration matching `1rw | 2rw | <N>r<M>w` (e.g. 1rw, 1r1w, 2rw, 2r1w).
        #[arg(long, default_value = "1rw")]
        ports: String,
        /// Macro name (`[A-Za-z][A-Za-z0-9_]{0,63}`); derived automatically when omitted.
        #[arg(long)]
        name: Option<String>,
        /// Column mux factor (1, 2, 4, 8, or 16; must divide --words).
        #[arg(long = "column-mux", alias = "mux", default_value_t = 1)]
        column_mux: u32,
        /// Write mask granularity: none, bit, or byte (byte requires --bits % 8 == 0).
        #[arg(long, value_enum, default_value_t = WriteMaskArg::None)]
        write_mask: WriteMaskArg,
        /// Include an active-high chip enable pin (CE / R_CE).
        #[arg(long)]
        chip_enable: bool,
        /// Register read data at the read clock (register files).
        #[arg(long)]
        registered_read: bool,
        /// Output file path; prints `spec.toml` directly to stdout when omitted.
        #[arg(short = 'o', long, value_name = "FILE")]
        out: Option<PathBuf>,
    },
}

/// What a command hands back: the envelope, optional direct text payload, and process exit code.
struct Outcome {
    envelope: Envelope,
    raw_text: Option<String>,
    code: i32,
}

impl Outcome {
    fn envelope(envelope: Envelope, code: i32) -> Self {
        Self {
            envelope,
            raw_text: None,
            code,
        }
    }
}

/// Lightweight prescan of raw CLI arguments for clean error envelopes on parse failures.
#[derive(Debug, Default)]
struct Prescan {
    workspace: Option<String>,
    format: Option<OutputFormat>,
    command: Option<String>,
}

fn prescan_args<I: IntoIterator<Item = OsString>>(args: I) -> Prescan {
    let mut out = Prescan::default();
    let mut iter = args.into_iter().skip(1);
    while let Some(arg) = iter.next() {
        let s = arg.to_string_lossy();
        if s == "-w" || s == "--workspace" {
            if let Some(val) = iter.next() {
                out.workspace = Some(val.to_string_lossy().into_owned());
            }
        } else if let Some(val) = s.strip_prefix("--workspace=") {
            out.workspace = Some(val.to_string());
        } else if s == "--format" {
            if let Some(val) = iter.next() {
                out.format = match val.to_string_lossy().as_ref() {
                    "text" => Some(OutputFormat::Text),
                    "json" => Some(OutputFormat::Json),
                    _ => out.format,
                };
            }
        } else if let Some(val) = s.strip_prefix("--format=") {
            out.format = match val {
                "text" => Some(OutputFormat::Text),
                "json" => Some(OutputFormat::Json),
                _ => out.format,
            };
        } else if !s.starts_with('-') && out.command.is_none() {
            if matches!(
                s.as_ref(),
                "init"
                    | "compile"
                    | "verify"
                    | "characterize"
                    | "status"
                    | "release"
                    | "schema"
                    | "init-spec"
            ) {
                out.command = Some(s.into_owned());
            }
        }
    }
    out
}

fn default_format_for_command(command: &Command) -> OutputFormat {
    match command {
        Command::Schema {} | Command::InitSpec { .. } => OutputFormat::Text,
        Command::Init {}
        | Command::Compile { .. }
        | Command::Verify { .. }
        | Command::Characterize { .. }
        | Command::Status { .. }
        | Command::Release { .. } => OutputFormat::Json,
    }
}

fn require_workspace(workspace: Option<PathBuf>) -> Result<PathBuf> {
    workspace.ok_or_else(|| {
        Error::usage(
            "missing required workspace option: pass -w <DIR> or --workspace <DIR> (before or after the subcommand)",
        )
    })
}

fn invocation(command: &str) -> Invocation {
    let mut argv: Vec<String> = std::env::args().collect();
    if let Some(first) = argv.first_mut() {
        *first = TOOL.to_string();
    }
    Invocation::new(TOOL, env!("CARGO_PKG_VERSION"), command, argv)
}

fn views_table(name: &str) -> String {
    format!("views-{name}")
}

fn checks_table(name: &str) -> String {
    format!("checks-{name}")
}

fn liberty_table(name: &str) -> String {
    format!("liberty-{name}")
}

fn manifest_table(name: &str) -> String {
    format!("manifest-{name}")
}

fn manifest_file(name: &str) -> String {
    format!("{name}.manifest.json")
}

fn pdk_root(arg: Option<PathBuf>) -> Result<PathBuf> {
    match arg.or_else(|| std::env::var_os("RUSTSRAM_PDK_ROOT").map(PathBuf::from)) {
        Some(p) if p.is_dir() => Ok(p),
        Some(p) => Err(Error::input_rejected(format!(
            "the PDK root {} is not a directory",
            p.display()
        ))),
        None => Err(Error::usage(
            "no PDK root: give --pdk-root or set RUSTSRAM_PDK_ROOT",
        )),
    }
}

fn write(path: &Path, bytes: &[u8]) -> Result<()> {
    fs::write(path, bytes).map_err(|e| Error::io(path, e))
}

fn numbers(values: &BTreeMap<String, f64>) -> JsonMap {
    values
        .iter()
        .filter_map(|(k, v)| {
            serde_json::Number::from_f64(*v).map(|n| (k.clone(), serde_json::Value::Number(n)))
        })
        .collect()
}

/// The state of the release checks of a manifest, by check name.
fn check_states(manifest: &Manifest) -> BTreeMap<String, String> {
    let state = |c: &CheckRecord| match (c.status, c.control_rejected) {
        (CheckStatus::Passed, Some(true)) => "passed".to_string(),
        (CheckStatus::Passed, Some(false)) => "passed, but its control was accepted".to_string(),
        (CheckStatus::Passed, None) => "passed, without a control".to_string(),
        (CheckStatus::Failed, _) => "failed".to_string(),
        (CheckStatus::Unverified, _) => "unverified".to_string(),
    };
    manifest
        .checks
        .iter()
        .map(|(name, c)| (name.clone(), state(c)))
        .collect()
}

fn log_compute_plan(
    subcommand: &str,
    backend: Backend,
    device: DeviceChoice,
    threads: u32,
    extra: &str,
    verbose: bool,
    quiet: bool,
) {
    if !verbose || quiet {
        return;
    }
    let effective_threads = if threads == 0 {
        tools::default_threads()
    } else {
        threads
    };
    let profile = WorkloadProfile::spice_batch_dc(4, 256, 512, effective_threads as usize, true);
    match select_device(device, &profile) {
        Ok(decision) => eprintln!(
            "[{TOOL} {subcommand}] backend={} device={} (resolved={}: {}) threads={effective_threads}{extra}",
            backend.name(),
            device.name(),
            decision.selected.name(),
            decision.reason,
        ),
        Err(err) => eprintln!(
            "[{TOOL} {subcommand}] backend={} device={} (scheduler note: {err}) threads={effective_threads}{extra}",
            backend.name(),
            device.name(),
        ),
    }
}

fn init(workspace: PathBuf) -> Result<Outcome> {
    let done = Workspace::init(&workspace, &invocation("rustsram init"))?;
    let mut envelope = Envelope::new("rustsram init");
    envelope.workspace = Some(workspace.display().to_string());
    envelope.new_rev = Some(done.workspace.head()?);
    envelope.diagnostics = done.warnings;
    Ok(Outcome::envelope(envelope, exit::OK))
}

fn schema_cmd() -> Result<Outcome> {
    let schema = spec_schema::spec_schema();
    let mut envelope = Envelope::new("rustsram schema");
    envelope.set("spec_schema", &schema)?;
    Ok(Outcome {
        envelope,
        raw_text: Some(render_schema_text()),
        code: exit::OK,
    })
}

#[allow(clippy::too_many_arguments)]
fn init_spec_cmd(
    pdk: String,
    product: Option<ProductArg>,
    words: u32,
    bits: u32,
    ports_str: String,
    name: Option<String>,
    column_mux: u32,
    write_mask: WriteMaskArg,
    chip_enable: bool,
    registered_read: bool,
    out: Option<PathBuf>,
    quiet: bool,
) -> Result<Outcome> {
    let ports: Ports = ports_str.parse().map_err(|e: String| {
        Error::input_rejected(format!(
            "{e} (valid grammar: {PORTS_GRAMMAR}; run `rustsram schema` for details)"
        ))
    })?;
    let product: Product = match product {
        Some(p) => p.into(),
        None => match ports {
            Ports::Rw1 | Ports::Rw2 | Ports::ReadWrite { read: 1, write: 1 } => Product::Sram,
            Ports::ReadWrite { .. } => Product::Regfile,
        },
    };
    let name = name.unwrap_or_else(|| default_macro_name(product, words, bits, ports, column_mux));
    let spec = MemorySpec {
        name,
        product,
        pdk,
        words,
        width: bits,
        ports,
        column_mux,
        write_mask: write_mask.into(),
        registered_read,
        chip_enable,
    };
    spec.validate().map_err(|e| {
        Error::input_rejected(format!("{e} (run `rustsram schema` to see allowed values)"))
    })?;
    let toml = render_starter_spec_toml(&spec);
    if let Some(ref path) = out {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(|e| Error::io(parent, e))?;
        }
        write(path, toml.as_bytes())?;
    }
    let org = spec.organisation();
    let mut envelope = Envelope::new("rustsram init-spec");
    envelope.set("spec", &spec)?;
    envelope.set("organisation", &org)?;
    envelope.set("builtin_pdk", &BUILTIN_PDKS.contains(&spec.pdk.as_str()))?;
    if let Some(ref path) = out {
        envelope.set("path", &path.display().to_string())?;
    }
    envelope.set("toml", &toml)?;
    let raw_text = match &out {
        None => Some(toml),
        Some(path) if quiet => Some(String::new()),
        Some(path) => Some(format!(
            "Wrote {} ({}, pdk={}, {}x{} {}, {} rows x {} cols, {} bits)\n",
            path.display(),
            spec.name,
            spec.pdk,
            spec.words,
            spec.width,
            spec.ports,
            org.rows,
            org.columns,
            org.bits,
        )),
    };
    Ok(Outcome {
        envelope,
        raw_text,
        code: exit::OK,
    })
}

/// Loads the technology description and the cell library a specification needs.
fn load_tech(spec: &MemorySpec, tech_file: Option<&Path>) -> Result<(Tech, String)> {
    let (text, origin) = match tech_file {
        Some(path) => (
            fs::read_to_string(path).map_err(|e| Error::io(path, e))?,
            path.to_path_buf(),
        ),
        None => match Tech::builtin(&spec.pdk) {
            Some(text) => (
                text.to_string(),
                PathBuf::from(format!("<built-in {}>", spec.pdk)),
            ),
            None => {
                return Err(Error::input_rejected(format!(
                    "no technology description is shipped for PDK {}; give --tech (built-in PDKs: {})",
                    spec.pdk,
                    BUILTIN_PDKS.join(", ")
                )));
            }
        },
    };
    let tech = Tech::parse(&text, &origin).map_err(|e| Error::input_rejected(e.to_string()))?;
    Ok((tech, text))
}

fn write_compiled_views(
    dir: &Path,
    spec: &MemorySpec,
    tech_text: &[u8],
    compiled: &Compiled,
    options: Option<SramOptions>,
) -> Result<()> {
    fs::create_dir(dir).map_err(|e| Error::io(dir, e))?;
    for (key, bytes) in &compiled.views {
        write(&dir.join(&compiled.names[key]), bytes)?;
    }
    write(&dir.join("spec.toml"), spec.to_toml().as_bytes())?;
    write(&dir.join("tech.toml"), tech_text)?;
    if let Some(options) = options {
        let json =
            serde_json::to_vec_pretty(&options).map_err(|e| Error::internal(e.to_string()))?;
        write(&dir.join(SRAM_OPTIONS_FILE), &json)?;
    }
    Ok(())
}

fn compile_in(
    txn: &mut Txn,
    spec_path: &Path,
    tech_file: Option<&Path>,
    pdk_root: &Path,
) -> Result<(MemorySpec, Compiled)> {
    let spec =
        MemorySpec::from_file(spec_path).map_err(|e| Error::input_rejected(e.to_string()))?;
    let (tech, tech_text) = load_tech(&spec, tech_file)?;
    let cells = LeafLibrary::load_stdcells(&tech, pdk_root)
        .map_err(|e| Error::input_rejected(e.to_string()))?;
    let compiled = flow::compile(&spec, &tech, &cells, pdk_root).map_err(|e| match e {
        flow::FlowError::Unsupported(m) => Error::input_rejected(m),
        flow::FlowError::Failed(m) => Error::internal(m),
    })?;
    let table = views_table(&spec.name);
    let dir = txn.staging_path(&table)?;
    write_compiled_views(&dir, &spec, tech_text.as_bytes(), &compiled, None)?;
    txn.add_dir(&table, &table, Default::default())?;
    txn.add_source(
        &table,
        spec_path.display().to_string(),
        hash::hash_file(spec_path).map_err(|e| Error::io(spec_path, e))?,
    )?;
    for (key, value) in numbers(&compiled.metrics) {
        txn.set_summary(&table, &key, value)?;
    }
    let manifest = flow::fresh_manifest(&spec, &tech, pdk_root, &compiled);
    let upstream = txn.upstream(&[&table])?;
    txn.add_bytes(
        &manifest_table(&spec.name),
        &manifest_file(&spec.name),
        manifest.to_json().as_bytes(),
        upstream,
    )?;
    Ok((spec, compiled))
}

fn compile(
    workspace: PathBuf,
    base_rev: String,
    spec: PathBuf,
    tech: Option<PathBuf>,
    pdk: Option<PathBuf>,
) -> Result<Outcome> {
    let ws = Workspace::open(&workspace)?;
    let inv = invocation("rustsram compile");
    let base = ws.resolve_base(&base_rev)?;
    let pdk = pdk_root(pdk)?;
    let mut txn = ws.begin(base, &inv)?;
    let (spec, compiled) = match compile_in(&mut txn, &spec, tech.as_deref(), &pdk) {
        Ok(v) => v,
        Err(e) => {
            let _ = txn.reject(&e);
            return Err(e);
        }
    };
    txn.set_message(format!("compile {}", spec.name));
    let done = txn.commit(numbers(&compiled.metrics))?;
    let mut envelope = Envelope::new("rustsram compile");
    envelope.workspace = Some(workspace.display().to_string());
    envelope.base_rev = Some(done.base);
    envelope.new_rev = Some(done.rev);
    envelope.set_metrics(rusteda_workspace::RawJson::new(&compiled.metrics)?)?;
    envelope.set("macro", &spec.name)?;
    envelope.set("views", &compiled.names)?;
    envelope.set_completeness(rusteda_workspace::RawJson::new(&BTreeMap::from([(
        "checks",
        "unverified: run rustsram verify",
    )]))?)?;
    envelope.diagnostics = done.warnings;
    envelope.push_next_action(&[
        TOOL,
        "verify",
        "-w",
        &workspace.display().to_string(),
        "--base-rev",
        &done.rev.to_string(),
        "--macro",
        &spec.name,
    ]);
    Ok(Outcome::envelope(envelope, exit::OK))
}

/// Reads the manifest of a macro from a revision.
fn read_manifest(revision: &Revision, name: &str) -> Result<Manifest> {
    let bytes = revision
        .read_table(&manifest_table(name))
        .map_err(|e| match e {
            Error::MissingTable { .. } => Error::input_rejected(format!(
                "{} has no macro named {name}; compile it first",
                revision.rev()
            )),
            other => other,
        })?;
    let text =
        String::from_utf8(bytes).map_err(|_| Error::internal("the manifest is not UTF-8"))?;
    Manifest::from_json(&text).map_err(Error::internal)
}

/// A macro of a revision as it was compiled: what it was compiled from, and the routed
/// macro, which the workspace does not store. It is compiled again and must give the bytes
/// of the stored views.
struct Stored {
    spec: MemorySpec,
    tech: Tech,
    cells: LeafLibrary,
    compiled: Compiled,
    views_dir: PathBuf,
    sram_options: SramOptions,
}

fn stored_macro(base: &Revision, name: &str, pdk_root: &Path) -> Result<Stored> {
    let views = views_table(name);
    let views_dir = base.table_path(&views)?;
    let read = |file: &str| -> Result<String> {
        String::from_utf8(base.read_table_file(&views, file)?)
            .map_err(|_| Error::internal(format!("{file} is not UTF-8")))
    };
    let spec =
        MemorySpec::from_toml(&read("spec.toml")?).map_err(|e| Error::internal(e.to_string()))?;
    let tech = Tech::parse(&read("tech.toml")?, Path::new("tech.toml"))
        .map_err(|e| Error::internal(e.to_string()))?;
    let cells = LeafLibrary::load_stdcells(&tech, pdk_root)
        .map_err(|e| Error::input_rejected(e.to_string()))?;
    let sram_options = if views_dir.join(SRAM_OPTIONS_FILE).is_file() {
        serde_json::from_str(&read(SRAM_OPTIONS_FILE)?)
            .map_err(|e| Error::internal(e.to_string()))?
    } else {
        SramOptions::default()
    };
    let compiled = flow::compile_with(&spec, &tech, &cells, pdk_root, sram_options)
        .map_err(|e| Error::internal(e.to_string()))?;
    for (key, bytes) in &compiled.views {
        let stored = base.read_table_file(&views, &compiled.names[key])?;
        if &stored != bytes {
            return Err(Error::input_rejected(format!(
                "{} of {} does not reproduce the stored view: the PDK or the generator changed; compile again",
                compiled.names[key],
                base.rev()
            )));
        }
    }
    Ok(Stored {
        spec,
        tech,
        cells,
        compiled,
        views_dir,
        sram_options,
    })
}

/// The timing views of a macro in a revision; empty when it has not been characterised.
fn read_liberty(revision: &Revision, name: &str) -> Result<Vec<Characterisation>> {
    match revision.read_table_file(&liberty_table(name), flow::CHARACTERISATION_FILE) {
        Ok(bytes) => {
            let text = String::from_utf8(bytes)
                .map_err(|_| Error::internal("the characterisation is not UTF-8"))?;
            flow::stored_views(&text).map_err(Error::internal)
        }
        Err(Error::MissingTable { .. }) => Ok(Vec::new()),
        Err(other) => Err(other),
    }
}

fn characterize_in(
    txn: &mut Txn,
    name: &str,
    pdk_root: &Path,
    options: flow::CharacterizeOptions,
    sizing_targets: Option<Targets>,
    scratch: &Path,
) -> Result<(Manifest, Vec<Characterisation>)> {
    let views = views_table(name);
    let base = txn.base().clone();
    let mut manifest = read_manifest(&base, name)?;
    let Stored {
        spec,
        tech,
        cells,
        compiled,
        views_dir,
        sram_options,
    } = stored_macro(&base, name, pdk_root)?;
    if sizing_targets.is_some()
        && (spec.product != Product::Sram || options.backend != Backend::Native)
    {
        return Err(Error::input_rejected(
            "periphery sizing requires an SRAM and --backend native",
        ));
    }
    let baseline = flow::characterize(
        &spec, &compiled, &tech, &cells, pdk_root, &views_dir, scratch, options,
    )
    .map_err(|e| match e {
        flow::FlowError::Unsupported(m) => Error::input_rejected(m),
        flow::FlowError::Failed(m) => Error::internal(m),
    })?;
    let done = if let Some(targets) = sizing_targets {
        let initial_timing = Timing::measured(&baseline.views).map_err(Error::internal)?;
        let (sized, (candidate, mut result)) = sizing::search(
            sram_options,
            initial_timing,
            (None, baseline),
            targets,
            |candidate, index| {
                let dir = scratch.join(format!("size-{index}"));
                fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
                let compiled = flow::compile_with(&spec, &tech, &cells, pdk_root, candidate)
                    .map_err(|e| e.to_string())?;
                fs::write(dir.join(&compiled.names["gds"]), &compiled.views["gds"])
                    .map_err(|e| e.to_string())?;
                let measured = flow::characterize(
                    &spec,
                    &compiled,
                    &tech,
                    &cells,
                    pdk_root,
                    &dir,
                    &dir.join("characterize"),
                    options,
                )
                .map_err(|e| e.to_string())?;
                Ok((
                    Timing::measured(&measured.views)?,
                    (Some(compiled), measured),
                ))
            },
        )
        .map_err(Error::input_rejected)?;
        if let Some(compiled) = candidate {
            let dir = txn.staging_path(&views)?;
            let tech_text = base.read_table_file(&views, "tech.toml")?;
            write_compiled_views(&dir, &spec, &tech_text, &compiled, Some(sized.options))?;
            txn.add_dir(&views, &views, Default::default())?;
            for (key, value) in numbers(&compiled.metrics) {
                txn.set_summary(&views, &key, value)?;
            }
            manifest = flow::fresh_manifest(&spec, &tech, pdk_root, &compiled);
        }
        let sizing =
            serde_json::to_vec_pretty(&sized).map_err(|e| Error::internal(e.to_string()))?;
        result.files.insert("sizing.json".into(), sizing);
        result
    } else {
        baseline
    };
    let table = liberty_table(name);
    let dir = txn.staging_path(&table)?;
    fs::create_dir(&dir).map_err(|e| Error::io(&dir, e))?;
    for (file, bytes) in &done.files {
        write(&dir.join(file), bytes)?;
    }
    let upstream = txn.upstream(&[&views])?;
    txn.add_dir(&table, &table, upstream)?;
    manifest.views.retain(|key, _| !key.starts_with("liberty_"));
    for view in &done.views {
        let file = format!("{}.lib", view.library_name());
        let bytes = &done.files[&file];
        manifest.views.insert(
            format!("liberty_{}", view.corner),
            rustsram_spec::FileRecord {
                path: file,
                sha256: rustsram_tech::sha256_bytes(bytes),
                bytes: bytes.len() as u64,
            },
        );
    }
    for check in manifest.checks.values_mut() {
        *check = CheckRecord::unverified("not run since the timing views were written");
    }
    let upstream = txn.upstream(&[&views, &table])?;
    txn.add_bytes(
        &manifest_table(name),
        &manifest_file(name),
        manifest.to_json().as_bytes(),
        upstream,
    )?;
    Ok((manifest, done.views))
}

#[allow(clippy::too_many_arguments)]
fn characterize(
    workspace: PathBuf,
    base_rev: String,
    name: String,
    pdk: Option<PathBuf>,
    options: flow::CharacterizeOptions,
    sizing_targets: Option<Targets>,
    scratch_root: Option<PathBuf>,
    keep_scratch: bool,
) -> Result<Outcome> {
    let ws = Workspace::open(&workspace)?;
    let inv = invocation("rustsram characterize");
    let base = ws.resolve_base(&base_rev)?;
    let pdk = pdk_root(pdk)?;
    let mut txn = ws.begin(base, &inv)?;
    let scratch = scratch_root
        .unwrap_or_else(std::env::temp_dir)
        .join(format!(
            "rustsram-characterize-{}-{}",
            std::process::id(),
            name
        ));
    let result = characterize_in(&mut txn, &name, &pdk, options, sizing_targets, &scratch);
    if !keep_scratch {
        let _ = fs::remove_dir_all(&scratch);
    }
    let (manifest, views) = match result {
        Ok(v) => v,
        Err(e) => {
            let _ = txn.reject(&e);
            return Err(e);
        }
    };
    txn.set_message(format!("characterize {name}"));
    let done = txn.commit(JsonMap::new())?;
    let mut envelope = Envelope::new("rustsram characterize");
    envelope.workspace = Some(workspace.display().to_string());
    envelope.base_rev = Some(done.base);
    envelope.new_rev = Some(done.rev);
    envelope.set("macro", &name)?;
    let mut summary = BTreeMap::new();
    for view in &views {
        let mut entry: BTreeMap<String, f64> = BTreeMap::new();
        for (clock, t) in &view.min_period_s {
            entry.insert(format!("min_period_ns.{clock}"), t * 1e9);
        }
        for pin in &view.pins {
            if let Some(arc) = pin.arcs.first() {
                entry.insert(
                    format!("clock_to_{}_ns_max", pin.name),
                    arc.cell_rise.max().max(arc.cell_fall.max()) * 1e9,
                );
                entry.insert(
                    format!("output_slew_ns.{}", pin.name),
                    arc.rise_transition.max().max(arc.fall_transition.max()) * 1e9,
                );
            }
            if let Some(c) = &pin.constraint {
                entry.insert(format!("setup_ns.{}", pin.name), c.setup_s * 1e9);
                entry.insert(format!("hold_ns.{}", pin.name), c.hold_s * 1e9);
            }
        }
        for e in &view.energy {
            entry.insert(format!("energy_pj.{}", e.kind), e.joules * 1e12);
        }
        if let Some(w) = view.leakage_w {
            entry.insert("leakage_uw".into(), w * 1e6);
        }
        summary.insert(view.corner.clone(), entry);
    }
    envelope.set("views", &summary)?;
    let files: Vec<&String> = manifest
        .views
        .iter()
        .filter(|(key, _)| key.starts_with("liberty_"))
        .map(|(_, f)| &f.path)
        .collect();
    envelope.set("files", &files)?;
    envelope.set_completeness(rusteda_workspace::RawJson::new(&BTreeMap::from([(
        "checks",
        "unverified: run rustsram verify",
    )]))?)?;
    envelope.diagnostics = done.warnings;
    envelope.push_next_action(&[
        TOOL,
        "verify",
        "-w",
        &workspace.display().to_string(),
        "--base-rev",
        &done.rev.to_string(),
        "--macro",
        &name,
    ]);
    Ok(Outcome::envelope(envelope, exit::OK))
}

fn verify_in(
    txn: &mut Txn,
    name: &str,
    pdk_root: &Path,
    options: flow::VerifyOptions,
    scratch: &Path,
) -> Result<Manifest> {
    let views = views_table(name);
    let base = txn.base().clone();
    let mut manifest = read_manifest(&base, name)?;
    let liberty = read_liberty(&base, name)?;
    let Stored {
        spec,
        tech,
        cells,
        compiled,
        views_dir,
        ..
    } = stored_macro(&base, name, pdk_root)?;
    let table = checks_table(name);
    let evidence = txn.staging_path(&table)?;
    let verified = flow::verify(
        &spec, &compiled, &tech, &cells, pdk_root, &views_dir, scratch, &evidence, options,
        &liberty,
    )
    .map_err(|e| Error::internal(e.to_string()))?;
    write(
        &evidence.join("checks.json"),
        serde_json::to_string_pretty(&verified.checks)
            .map_err(|e| Error::internal(e.to_string()))?
            .as_bytes(),
    )?;
    let upstream = txn.upstream(&[&views])?;
    txn.add_dir(&table, &table, upstream)?;
    manifest.pdk = flow::pdk_record(&tech, pdk_root);
    manifest.checks = verified.checks;
    manifest.tools = verified.tools;
    for (check, record) in &manifest.checks {
        txn.set_status(
            &table,
            check,
            serde_json::Value::String(format!("{:?}", record.status).to_lowercase()),
        )?;
    }
    let upstream = txn.upstream(&[&views, &table])?;
    txn.add_bytes(
        &manifest_table(name),
        &manifest_file(name),
        manifest.to_json().as_bytes(),
        upstream,
    )?;
    Ok(manifest)
}

fn verify(
    workspace: PathBuf,
    base_rev: String,
    name: String,
    pdk: Option<PathBuf>,
    options: flow::VerifyOptions,
    scratch_root: Option<PathBuf>,
    keep_scratch: bool,
) -> Result<Outcome> {
    let ws = Workspace::open(&workspace)?;
    let inv = invocation("rustsram verify");
    let base = ws.resolve_base(&base_rev)?;
    let pdk = pdk_root(pdk)?;
    let mut txn = ws.begin(base, &inv)?;
    let scratch = scratch_root
        .unwrap_or_else(std::env::temp_dir)
        .join(format!("rustsram-verify-{}-{}", std::process::id(), name));
    let result = verify_in(&mut txn, &name, &pdk, options, &scratch);
    if !keep_scratch {
        let _ = fs::remove_dir_all(&scratch);
    }
    let manifest = match result {
        Ok(m) => m,
        Err(e) => {
            let _ = txn.reject(&e);
            return Err(e);
        }
    };
    let blockers = manifest.release_blockers();
    let failed = manifest
        .checks
        .values()
        .any(|c| c.status == CheckStatus::Failed || c.control_rejected == Some(false));
    let code = if failed {
        exit::NEGATIVE_VERDICT
    } else if blockers.is_empty() {
        exit::OK
    } else {
        exit::INCONCLUSIVE
    };
    txn.set_exit(code)?;
    txn.set_message(format!("verify {name}"));
    let done = txn.commit(JsonMap::new())?;
    let mut envelope = Envelope::new("rustsram verify");
    envelope.workspace = Some(workspace.display().to_string());
    envelope.base_rev = Some(done.base);
    envelope.new_rev = Some(done.rev);
    envelope.set("macro", &name)?;
    envelope.set("release_blockers", &blockers)?;
    envelope.set_completeness(rusteda_workspace::RawJson::new(&check_states(&manifest))?)?;
    envelope.set_scope(rusteda_workspace::RawJson::new(&BTreeMap::from([
        (
            "pdk",
            format!(
                "{} {} ({})",
                manifest.pdk.name, manifest.pdk.version, manifest.pdk.pinned_revision
            ),
        ),
        (
            "pdk_matches_description",
            manifest.pdk.matches_description.to_string(),
        ),
        (
            "layout",
            "the macro alone, not placed in a chip".to_string(),
        ),
    ]))?)?;
    envelope.diagnostics = done.warnings;
    Ok(Outcome::envelope(envelope, code))
}

/// Macro names of a revision: one per `manifest-<name>` table.
fn macros(revision: &Revision) -> Vec<String> {
    revision
        .meta()
        .tables
        .keys()
        .filter_map(|t| t.strip_prefix("manifest-"))
        .map(str::to_string)
        .collect()
}

fn status(workspace: PathBuf, rev: String) -> Result<Outcome> {
    let ws = Workspace::open(&workspace)?;
    let rev: Rev = ws.resolve_query(&rev)?;
    let revision = ws.revision(rev)?;
    let mut list = BTreeMap::new();
    for name in macros(&revision) {
        let manifest = read_manifest(&revision, &name)?;
        let mut entry = serde_json::Map::new();
        entry.insert(
            "metrics".into(),
            serde_json::Value::Object(numbers(&manifest.metrics).into_iter().collect()),
        );
        entry.insert(
            "checks".into(),
            serde_json::to_value(check_states(&manifest))
                .map_err(|e| Error::internal(e.to_string()))?,
        );
        entry.insert(
            "release_blockers".into(),
            serde_json::to_value(manifest.release_blockers())
                .map_err(|e| Error::internal(e.to_string()))?,
        );
        list.insert(name, serde_json::Value::Object(entry));
    }
    let mut envelope = Envelope::new("rustsram status");
    envelope.workspace = Some(workspace.display().to_string());
    envelope.rev = Some(rev);
    envelope.set("macros", &list)?;
    Ok(Outcome::envelope(envelope, exit::OK))
}

fn release(workspace: PathBuf, rev: String, name: String, out: PathBuf) -> Result<Outcome> {
    let ws = Workspace::open(&workspace)?;
    let rev: Rev = ws.resolve_query(&rev)?;
    let revision = ws.revision(rev)?;
    let manifest = read_manifest(&revision, &name)?;
    let blockers = manifest.release_blockers();
    let mut envelope = Envelope::new("rustsram release");
    envelope.workspace = Some(workspace.display().to_string());
    envelope.rev = Some(rev);
    envelope.set("macro", &name)?;
    envelope.set("release_blockers", &blockers)?;
    envelope.set_completeness(rusteda_workspace::RawJson::new(&check_states(&manifest))?)?;
    if !blockers.is_empty() {
        return Ok(Outcome::envelope(envelope, exit::NEGATIVE_VERDICT));
    }
    if out.exists() {
        return Err(Error::input_rejected(format!(
            "{} exists; a release is written to a new directory",
            out.display()
        )));
    }
    fs::create_dir_all(&out).map_err(|e| Error::io(&out, e))?;
    let mut written = Vec::new();
    for (table, into) in [
        (views_table(&name), None),
        (liberty_table(&name), None),
        (checks_table(&name), Some("evidence")),
    ] {
        let files = match revision.table_files(&table) {
            Ok(files) => files,
            Err(Error::MissingTable { .. }) => continue,
            Err(other) => return Err(other),
        };
        for (file, _) in files {
            let to = match into {
                Some(sub) => out.join(sub).join(&file),
                None => out.join(&file),
            };
            if let Some(parent) = to.parent() {
                fs::create_dir_all(parent).map_err(|e| Error::io(parent, e))?;
            }
            write(&to, &revision.read_table_file(&table, &file)?)?;
            written.push(to.strip_prefix(&out).unwrap_or(&to).display().to_string());
        }
    }
    write(
        &out.join(manifest_file(&name)),
        manifest.to_json().as_bytes(),
    )?;
    written.push(manifest_file(&name));
    envelope.set("bundle", &out.display().to_string())?;
    envelope.set("files", &written)?;
    envelope.set("disclaimer", &manifest.disclaimer)?;
    Ok(Outcome::envelope(envelope, exit::OK))
}

fn render_envelope_text(envelope: &Envelope) -> String {
    let raw = envelope.to_json(JsonStyle::Compact);
    let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return envelope.to_json(JsonStyle::Pretty);
    };
    let ok = val
        .get("ok")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let command = val
        .get("command")
        .and_then(serde_json::Value::as_str)
        .unwrap_or(TOOL);
    let mut out = String::new();
    if let Some(err) = val.get("error").filter(|v| !v.is_null()) {
        let code = err
            .get("code")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("ERROR");
        let msg = err
            .get("message")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("command failed");
        let _ = writeln!(out, "{command}: error [{code}]: {msg}");
        if let Some(ws) = val.get("workspace").and_then(serde_json::Value::as_str) {
            let _ = writeln!(out, "  workspace: {ws}");
        }
        return out;
    }
    let status = if ok { "ok" } else { "failed" };
    let _ = writeln!(out, "{command}: {status}");
    if let Some(ws) = val.get("workspace").and_then(serde_json::Value::as_str) {
        let _ = writeln!(out, "  workspace: {ws}");
    }
    match (
        val.get("base_rev").and_then(serde_json::Value::as_str),
        val.get("new_rev").and_then(serde_json::Value::as_str),
        val.get("rev").and_then(serde_json::Value::as_str),
    ) {
        (Some(base), Some(new), _) => {
            let _ = writeln!(out, "  revision:  {base} -> {new}");
        }
        (None, Some(new), _) => {
            let _ = writeln!(out, "  revision:  {new}");
        }
        (_, _, Some(rev)) => {
            let _ = writeln!(out, "  revision:  {rev}");
        }
        _ => {}
    }
    if let Some(name) = val.get("macro").and_then(serde_json::Value::as_str) {
        let _ = writeln!(out, "  macro:     {name}");
    }
    if let Some(backend) = val.get("backend").and_then(serde_json::Value::as_str) {
        let device = val
            .get("device")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("cpu");
        let _ = writeln!(out, "  compute:   backend={backend} device={device}");
    }
    if let Some(metrics) = val.get("metrics").and_then(serde_json::Value::as_object)
        && !metrics.is_empty()
    {
        let _ = writeln!(out, "  metrics:");
        for (k, v) in metrics {
            let _ = writeln!(out, "    {k}: {v}");
        }
    }
    if let Some(comp) = val
        .get("completeness")
        .and_then(serde_json::Value::as_object)
        && !comp.is_empty()
    {
        let _ = writeln!(out, "  checks:");
        for (k, v) in comp {
            let text = v
                .as_str()
                .map(str::to_string)
                .unwrap_or_else(|| v.to_string());
            let _ = writeln!(out, "    {k}: {text}");
        }
    }
    if let Some(macros_obj) = val.get("macros").and_then(serde_json::Value::as_object) {
        if macros_obj.is_empty() {
            let _ = writeln!(out, "  macros:    (none)");
        } else {
            let _ = writeln!(out, "  macros:");
            for (mname, entry) in macros_obj {
                let blockers = entry
                    .get("release_blockers")
                    .and_then(serde_json::Value::as_array)
                    .map(Vec::len)
                    .unwrap_or(0);
                let area = entry
                    .get("metrics")
                    .and_then(|m| m.get("area_um2"))
                    .and_then(serde_json::Value::as_f64);
                match area {
                    Some(a) => {
                        let _ = writeln!(out, "    {mname}: area={a:.1} um^2, blockers={blockers}");
                    }
                    None => {
                        let _ = writeln!(out, "    {mname}: blockers={blockers}");
                    }
                }
                if let Some(checks) = entry.get("checks").and_then(serde_json::Value::as_object) {
                    for (ck, st) in checks {
                        let st_str = st.as_str().unwrap_or("?");
                        let _ = writeln!(out, "      {ck}: {st_str}");
                    }
                }
            }
        }
    }
    if let Some(blockers) = val
        .get("release_blockers")
        .and_then(serde_json::Value::as_array)
        && !blockers.is_empty()
    {
        let _ = writeln!(out, "  release blockers:");
        for b in blockers {
            if let Some(s) = b.as_str() {
                let _ = writeln!(out, "    - {s}");
            }
        }
    }
    if let Some(bundle) = val.get("bundle").and_then(serde_json::Value::as_str) {
        let _ = writeln!(out, "  bundle:    {bundle}");
    }
    if let Some(files) = val.get("files").and_then(serde_json::Value::as_array)
        && !files.is_empty()
    {
        let _ = writeln!(out, "  files:     {} written", files.len());
    }
    if let Some(next) = val
        .get("next_actions")
        .and_then(serde_json::Value::as_array)
        && !next.is_empty()
    {
        let _ = writeln!(out, "  next:");
        for n in next {
            if let Some(s) = n.as_str() {
                let _ = writeln!(out, "    {s}");
            }
        }
    }
    out
}

fn run(cli: Cli) -> (String, Result<Outcome>) {
    let device: DeviceChoice = cli.device.into();
    let global_threads = cli.threads;
    let verbose = cli.verbose;
    let quiet = cli.quiet;
    let workspace = cli.workspace;

    match cli.command {
        Command::Init {} => (
            "rustsram init".into(),
            require_workspace(workspace).and_then(init),
        ),
        Command::Compile {
            base_rev,
            spec,
            tech,
            pdk_root,
        } => (
            "rustsram compile".into(),
            require_workspace(workspace).and_then(|ws| compile(ws, base_rev, spec, tech, pdk_root)),
        ),
        Command::Verify {
            base_rev,
            name,
            pdk_root,
            backend,
            cycles,
            circuit_cycles,
            every_word,
            simulation_timeout_s,
            period_ps,
            mismatch_samples,
            skip_simulation,
            whole_macro,
            critical_path,
            scratch,
            keep_scratch,
        } => {
            let threads = global_threads.unwrap_or(4);
            log_compute_plan("verify", backend, device, threads, "", verbose, quiet);
            let options = flow::VerifyOptions {
                backend,
                device,
                critical_path: match (whole_macro, critical_path) {
                    (true, _) => Some(false),
                    (_, true) => Some(true),
                    _ => None,
                },
                threads,
                cycles,
                circuit: !skip_simulation,
                circuit_cycles,
                period_ps,
                mismatch_samples,
                every_word,
                simulation_timeout_s,
            };
            (
                "rustsram verify".into(),
                require_workspace(workspace).and_then(|ws| {
                    verify(ws, base_rev, name, pdk_root, options, scratch, keep_scratch)
                }),
            )
        }
        Command::Characterize {
            base_rev,
            name,
            pdk_root,
            backend,
            size_periphery,
            access_time_ps,
            output_slew_ps,
            period_ps,
            simulation_timeout_s,
            whole_macro,
            critical_path,
            no_period_scan,
            scan_parallel,
            scratch,
            keep_scratch,
        } => {
            let (corner_threads, total_threads) = match global_threads {
                None => (3, 0),
                Some(0) => (0, 0),
                Some(n) => (n, n),
            };
            let scan_parallel = scan_parallel.max(1);
            log_compute_plan(
                "characterize",
                backend,
                device,
                total_threads,
                &format!(" corner_workers={corner_threads} scan_parallel={scan_parallel}"),
                verbose,
                quiet,
            );
            let options = flow::CharacterizeOptions {
                backend,
                device,
                threads: corner_threads,
                total_threads,
                period_ps,
                simulation_timeout_s,
                period_scan: !no_period_scan,
                scan_parallel,
                critical_path: match (whole_macro, critical_path) {
                    (true, _) => Some(false),
                    (_, true) => Some(true),
                    _ => None,
                },
            };
            (
                "rustsram characterize".into(),
                require_workspace(workspace).and_then(|ws| {
                    size_periphery
                        .then(|| Targets::new(access_time_ps, output_slew_ps))
                        .transpose()
                        .map_err(Error::usage)
                        .and_then(|targets| {
                            characterize(
                                ws,
                                base_rev,
                                name,
                                pdk_root,
                                options,
                                targets,
                                scratch,
                                keep_scratch,
                            )
                        })
                }),
            )
        }
        Command::Status { rev } => (
            "rustsram status".into(),
            require_workspace(workspace).and_then(|ws| status(ws, rev)),
        ),
        Command::Release { rev, name, out } => (
            "rustsram release".into(),
            require_workspace(workspace).and_then(|ws| release(ws, rev, name, out)),
        ),
        Command::Schema {} => ("rustsram schema".into(), schema_cmd()),
        Command::InitSpec {
            pdk,
            product,
            words,
            bits,
            ports,
            name,
            column_mux,
            write_mask,
            chip_enable,
            registered_read,
            out,
        } => (
            "rustsram init-spec".into(),
            init_spec_cmd(
                pdk,
                product,
                words,
                bits,
                ports,
                name,
                column_mux,
                write_mask,
                chip_enable,
                registered_read,
                out,
                quiet,
            ),
        ),
    }
}

fn main() -> ExitCode {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(e)
            if e.kind() == clap::error::ErrorKind::DisplayHelp
                || e.kind() == clap::error::ErrorKind::DisplayVersion =>
        {
            print!("{e}");
            return ExitCode::SUCCESS;
        }
        Err(e) => {
            let scanned = prescan_args(std::env::args_os());
            let cmd = scanned
                .command
                .as_deref()
                .map(|c| format!("{TOOL} {c}"))
                .unwrap_or_else(|| TOOL.to_string());
            let mut envelope = Envelope::failure(
                cmd,
                ErrorInfo::new(ErrorCode::Usage, e.to_string().trim_end().to_string()),
            );
            envelope.workspace = scanned.workspace;
            let format = scanned.format.unwrap_or(match scanned.command.as_deref() {
                Some("schema" | "init-spec") => OutputFormat::Text,
                _ => OutputFormat::Json,
            });
            match format {
                OutputFormat::Json => println!("{}", envelope.to_json(JsonStyle::Pretty)),
                OutputFormat::Text => eprint!("{}", render_envelope_text(&envelope)),
            }
            return ExitCode::from(exit::REJECTED as u8);
        }
    };

    let format = cli
        .format
        .unwrap_or_else(|| default_format_for_command(&cli.command));
    let workspace_str = cli.workspace.as_ref().map(|p| p.display().to_string());
    let device: DeviceChoice = cli.device.into();
    let backend = match &cli.command {
        Command::Verify { backend, .. } | Command::Characterize { backend, .. } => Some(*backend),
        _ => None,
    };

    let (command, result) = run(cli);
    let (mut envelope, raw_text, code) = match result {
        Ok(outcome) => (outcome.envelope, outcome.raw_text, outcome.code),
        Err(error) => {
            let code = error.exit_code();
            let mut env = Envelope::failure(command, &error);
            if env.workspace.is_none() {
                env.workspace = workspace_str;
            }
            (env, None, code)
        }
    };
    if let Some(backend) = backend {
        let _ = envelope.set("backend", &backend);
        let _ = envelope.set("device", &device.name());
        if let Some(calls) = backend.legacy_tool_calls() {
            let _ = envelope.set("legacy_tool_calls", &calls);
        }
    }

    match format {
        OutputFormat::Json => println!("{}", envelope.to_json(JsonStyle::Pretty)),
        OutputFormat::Text => {
            if envelope.error.is_some() {
                eprint!("{}", render_envelope_text(&envelope));
            } else if let Some(text) = raw_text {
                print!("{text}");
            } else {
                print!("{}", render_envelope_text(&envelope));
            }
        }
    }
    ExitCode::from(code.clamp(0, 255) as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn global_workspace_works_before_and_after_subcommand() {
        let before = Cli::try_parse_from([
            "rustsram",
            "-w",
            "ws_dir",
            "--device",
            "auto",
            "--threads",
            "6",
            "compile",
            "--base-rev",
            "r0",
            "--spec",
            "spec.toml",
        ])
        .unwrap();
        assert_eq!(before.workspace, Some(PathBuf::from("ws_dir")));
        assert_eq!(before.device, DeviceArg::Auto);
        assert_eq!(before.threads, Some(6));

        let after = Cli::try_parse_from([
            "rustsram",
            "compile",
            "-w",
            "ws_dir",
            "--base-rev",
            "r0",
            "--spec",
            "spec.toml",
            "--device",
            "metal",
            "--format",
            "text",
        ])
        .unwrap();
        assert_eq!(after.workspace, Some(PathBuf::from("ws_dir")));
        assert_eq!(after.device, DeviceArg::Metal);
        assert_eq!(after.format, Some(OutputFormat::Text));
    }

    #[test]
    fn prescan_recovers_workspace_and_subcommand_on_parse_errors() {
        let scanned = prescan_args(
            ["rustsram", "-w", "my_ws", "compile", "--spec", "s.toml"]
                .into_iter()
                .map(OsString::from),
        );
        assert_eq!(scanned.workspace.as_deref(), Some("my_ws"));
        assert_eq!(scanned.command.as_deref(), Some("compile"));

        let scanned_eq = prescan_args(
            [
                "rustsram",
                "verify",
                "--workspace=ws2",
                "--format=text",
                "--bogus",
            ]
            .into_iter()
            .map(OsString::from),
        );
        assert_eq!(scanned_eq.workspace.as_deref(), Some("ws2"));
        assert_eq!(scanned_eq.command.as_deref(), Some("verify"));
        assert_eq!(scanned_eq.format, Some(OutputFormat::Text));
    }
}
