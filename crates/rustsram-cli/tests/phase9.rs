// SPDX-License-Identifier: Apache-2.0
//! Installed-PDK closure gates. Set RUSTSRAM_{IHP,GF180,SKY130}_PDK_ROOT and put the
//! RustEDA executables on PATH. The parity gate also needs ngspice-47.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use rustsram_cells::LeafLibrary;
use rustsram_cli::flow::{self, CharacterizeOptions};
use rustsram_spec::MemorySpec;
use rustsram_tech::Tech;
use rustsram_verify::native::{Backend, LIMITS};
use serde_json::Value;

const SMALL: &str = include_str!("../../../specs/sram_64x8_mux4.toml");
const LARGE: &str = include_str!("../../../specs/sram_8192x32_mux8.toml");
const PDKS: [(&str, &str); 3] = [
    ("ihp-sg13g2", "RUSTSRAM_IHP_PDK_ROOT"),
    ("sky130hd", "RUSTSRAM_SKY130_PDK_ROOT"),
    ("gf180mcu-7t5v0", "RUSTSRAM_GF180_PDK_ROOT"),
];

fn scratch(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!("rustsram-phase9-{}-{name}", std::process::id()));
    fs::create_dir_all(&path).unwrap();
    path.canonicalize().unwrap()
}

fn root(var: &str) -> PathBuf {
    PathBuf::from(std::env::var_os(var).unwrap_or_else(|| panic!("set {var}")))
        .canonicalize()
        .unwrap()
}

struct NativeCli {
    dir: PathBuf,
    path: OsString,
    legacy_log: PathBuf,
}

impl NativeCli {
    #[cfg(unix)]
    fn new(dir: PathBuf) -> Self {
        use std::os::unix::fs::PermissionsExt as _;
        let guards = dir.join("legacy-guards");
        fs::create_dir_all(&guards).unwrap();
        let legacy_log = dir.join("legacy.log");
        for name in ["magic", "ngspice", "iverilog", "vvp", "klayout", "netgen"] {
            let guard = guards.join(name);
            fs::write(&guard, "#!/bin/sh\nprintf '%s\\n' \"${0##*/}\" >> \"$RUSTSRAM_TEST_LEGACY_LOG\"\nexit 99\n").unwrap();
            fs::set_permissions(guard, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let path = std::env::join_paths(std::iter::once(guards).chain(std::env::split_paths(
            &std::env::var_os("PATH").unwrap_or_default(),
        )))
        .unwrap();
        Self {
            dir,
            path,
            legacy_log,
        }
    }

    fn run(&self, command: &str, args: &[&str]) -> Result<Value, String> {
        let output = Command::new(env!("CARGO_BIN_EXE_rustsram"))
            .arg(command)
            .args(["-w", "workspace"])
            .args(args)
            .env("PATH", &self.path)
            .env("RUSTSRAM_TEST_LEGACY_LOG", &self.legacy_log)
            .current_dir(&self.dir)
            .output()
            .map_err(|e| e.to_string())?;
        if self.legacy_log.exists() {
            return Err(format!(
                "native flow invoked legacy tools: {}",
                fs::read_to_string(&self.legacy_log).unwrap()
            ));
        }
        fs::write(self.dir.join(format!("{command}.json")), &output.stdout)
            .map_err(|e| e.to_string())?;
        serde_json::from_slice(&output.stdout).map_err(|e| {
            format!(
                "{command}: {e}: {}",
                String::from_utf8_lossy(&output.stderr)
            )
        })
    }
}

#[cfg(unix)]
fn certify(cli: &NativeCli, spec: &str, pdk: &Path) -> Result<(), String> {
    fs::write(cli.dir.join("spec.toml"), spec).unwrap();
    let spec = MemorySpec::from_toml(spec).unwrap();
    let pdk = pdk.to_str().unwrap();
    let rev = |v: &Value| v["new_rev"].as_str().unwrap_or("").to_string();
    let initial = cli.run("init", &[])?;
    let compile = cli.run(
        "compile",
        &[
            "--base-rev",
            &rev(&initial),
            "--spec",
            "spec.toml",
            "--pdk-root",
            pdk,
        ],
    )?;
    if compile["ok"] != true {
        return Err(format!("compile {}", compile["error"]));
    }
    if compile["metrics"]["routing_failures"].as_f64() != Some(0.0) {
        return Err(format!("routing {}", compile["metrics"]));
    }
    let characterized = cli.run(
        "characterize",
        &[
            "--backend",
            "native",
            "--base-rev",
            &rev(&compile),
            "--macro",
            &spec.name,
            "--pdk-root",
            pdk,
            "--critical-path",
            "--no-period-scan",
            "--threads",
            "2",
            "--simulation-timeout-s",
            "600",
            "--scratch",
            ".",
            "--keep-scratch",
        ],
    )?;
    let base = if characterized["ok"] == true {
        &characterized
    } else {
        &compile
    };
    let revision = rev(base);
    let mut verify = vec![
        "--backend",
        "native",
        "--base-rev",
        &revision,
        "--macro",
        &spec.name,
        "--pdk-root",
        pdk,
        "--circuit-cycles",
        "6",
        "--critical-path",
        "--threads",
        "2",
        "--simulation-timeout-s",
        "600",
        "--scratch",
        ".",
        "--keep-scratch",
    ];
    if characterized["ok"] != true {
        verify.push("--skip-simulation");
    }
    let check = cli.run("verify", &verify)?;
    let statuses = &check["completeness"];
    if characterized["legacy_tool_calls"] != 0
        || check["legacy_tool_calls"] != 0
        || characterized["ok"] != true
        || check["ok"] != true
        || characterized["views"]
            .as_object()
            .is_none_or(|v| v.len() != 3)
        || characterized["files"]
            .as_array()
            .is_none_or(|v| v.len() != 3)
        || ["drc_main", "drc_antenna", "lvs", "logic", "simulation"]
            .into_iter()
            .any(|key| statuses[key] != "passed")
    {
        return Err(format!(
            "characterize {}, verify {}, evidence {}",
            characterized["error"],
            statuses,
            cli.dir.display(),
        ));
    }
    eprintln!(
        "{}: {} routing failures, {statuses}, {} legacy calls; {}",
        spec.pdk,
        compile["metrics"]["routing_failures"],
        check["legacy_tool_calls"],
        cli.dir.display()
    );
    Ok(())
}

#[test]
#[cfg(unix)]
#[ignore = "requires the three real PDK installations and native verification tools"]
fn three_pdks_are_self_sufficient() {
    let mut failures = Vec::new();
    for (name, env) in PDKS {
        let cli = NativeCli::new(scratch(name));
        let spec = SMALL.replace("ihp-sg13g2", name);
        if let Err(error) = certify(&cli, &spec, &root(env)) {
            failures.push(format!("{name}: {error}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

fn compile(spec: &MemorySpec, pdk: &Path) -> (Tech, LeafLibrary, flow::Compiled) {
    let tech = Tech::parse(Tech::builtin(&spec.pdk).unwrap(), Path::new(&spec.pdk)).unwrap();
    assert!(tech.bind(pdk).matches());
    let cells = LeafLibrary::load_stdcells(&tech, pdk).unwrap();
    let compiled = flow::compile(spec, &tech, &cells, pdk).unwrap();
    (tech, cells, compiled)
}

#[test]
#[ignore = "routes the real 262,144-bit IHP SRAM twice and runs native main DRC"]
fn banked_8192_routes_and_exports_deterministically() {
    let spec = MemorySpec::from_toml(LARGE).unwrap();
    let pdk = root(PDKS[0].1);
    let (tech, cells, first) = compile(&spec, &pdk);
    let second = flow::compile(&spec, &tech, &cells, &pdk).unwrap();
    assert_eq!(first.metrics, second.metrics);
    assert_eq!(first.metrics["bits"], 262_144.0);
    assert_eq!(first.metrics["routing_failures"], 0.0);
    assert_eq!(first.layout.stats.layers, 4);
    let dir = scratch("large-gds");
    for kind in ["gds", "lef", "verilog", "spice", "cdl"] {
        let view = &first.views[kind];
        assert!(!view.is_empty());
        assert!(view == &second.views[kind], "{kind} differs");
        fs::write(dir.join(&first.names[kind]), view).unwrap();
        eprintln!(
            "{kind}: {} bytes, SHA-256 {}",
            view.len(),
            rustsram_tech::sha256_bytes(view)
        );
    }
    let gds = dir.join(&first.names["gds"]);
    let (layout, _) = rustsram_cells::gds::read_file(&gds, 32 << 20).unwrap();
    assert!(layout.id(&spec.name).is_some());
    let drc = Command::new("rustdrc")
        .args(["check", "--gds"])
        .arg(&gds)
        .args([
            "--pdk",
            "ihp-sg13g2",
            "--top",
            &spec.name,
            "--suite",
            "main",
            "--threads",
            "2",
            "--tile-dbu",
            "50000",
            "--json",
        ])
        .args(["--max-shapes", &LIMITS.drc_shapes.to_string()])
        .args(["--max-violations", &LIMITS.drc_violations.to_string()])
        .args(["--max-tiles", &LIMITS.drc_tiles.to_string()])
        .args(["--max-memory-bytes", &LIMITS.drc_memory_bytes.to_string()])
        .output()
        .unwrap();
    let report_path = dir.join("main-drc.json");
    fs::write(&report_path, &drc.stdout).unwrap();
    fs::write(dir.join("main-drc.log"), &drc.stderr).unwrap();
    let report: Value = serde_json::from_slice(&drc.stdout).unwrap();
    assert!(
        drc.status.success() && report["ok"] == true && report["status"] == "clean",
        "{report}"
    );
    assert_eq!(report["total_violations"], 0);
    eprintln!(
        "{} routing failures, {} main DRC violations across {} rules; {}",
        first.metrics["routing_failures"],
        report["total_violations"],
        report["rules_evaluated"],
        report_path.display()
    );
}

#[test]
#[cfg(unix)]
#[ignore = "signs off the real IHP 8192×32 macro with native extraction and simulation"]
fn banked_8192_passes_native_signoff() {
    let cli = NativeCli::new(scratch("large-signoff"));
    certify(&cli, LARGE, &root(PDKS[0].1)).unwrap();
}

fn timing_points(views: &[rustsram_char::model::Characterisation]) -> BTreeMap<String, Vec<f64>> {
    let mut out: BTreeMap<String, Vec<f64>> = BTreeMap::new();
    for view in views {
        for pin in &view.pins {
            let label = |metric| format!("{metric}/{}/{}", view.corner, pin.name);
            if let Some(c) = &pin.constraint {
                out.insert(label("t_setup"), vec![c.setup_s]);
                out.insert(label("t_hold"), vec![c.hold_s]);
            }
            if !pin.arcs.is_empty() {
                for (metric, points) in [
                    (
                        "t_acc",
                        pin.arcs
                            .iter()
                            .flat_map(|a| [&a.cell_rise, &a.cell_fall])
                            .flat_map(|table| table.values_s.iter().flatten().copied())
                            .collect::<Vec<_>>(),
                    ),
                    (
                        "slew",
                        pin.arcs
                            .iter()
                            .flat_map(|a| [&a.rise_transition, &a.fall_transition])
                            .flat_map(|table| table.values_s.iter().flatten().copied())
                            .collect(),
                    ),
                ] {
                    out.insert(label(metric), points);
                }
            }
        }
    }
    out
}

#[test]
#[ignore = "needs real compact models accepted by RustSpice and ngspice-47"]
fn liberty_timing_matches_ngspice_47_on_the_same_extraction() {
    let version = Command::new("ngspice").arg("--version").output().unwrap();
    assert!(
        version.status.success() && String::from_utf8_lossy(&version.stdout).contains("ngspice-47")
    );
    let pdk = root(PDKS[0].1);
    let spec = MemorySpec::from_toml(SMALL).unwrap();
    let (tech, cells, compiled) = compile(&spec, &pdk);
    let dir = scratch("parity");
    eprintln!("same-extraction parity evidence: {}", dir.display());
    fs::write(dir.join(&compiled.names["gds"]), &compiled.views["gds"]).unwrap();
    let (native, reference) = flow::characterize_same_extraction(
        &spec,
        &compiled,
        &tech,
        &cells,
        &pdk,
        &dir,
        &dir.join("runs"),
        CharacterizeOptions {
            backend: Backend::Native,
            device: rusteda_compute::device::DeviceChoice::Cpu,
            threads: 2,
            total_threads: 2,
            period_ps: None,
            critical_path: Some(true),
            simulation_timeout_s: Some(600),
            period_scan: false,
            scan_parallel: 1,
        },
    )
    .unwrap();
    let native = timing_points(&native.views);
    let reference = timing_points(&reference.views);
    assert!(native.keys().eq(reference.keys()));
    let mut worst = BTreeMap::<&str, f64>::new();
    for (key, measured) in &native {
        let theirs = &reference[key];
        assert_eq!(measured.len(), theirs.len(), "{key}");
        for (&ours, &theirs) in measured.iter().zip(theirs) {
            assert!(ours.is_finite() && theirs.is_finite(), "{key}");
            let relative = if ours == theirs {
                0.0
            } else {
                (ours - theirs).abs() / theirs.abs()
            };
            let entry = worst.entry(key.split('/').next().unwrap()).or_default();
            *entry = entry.max(relative);
        }
    }
    for metric in ["t_acc", "t_setup", "t_hold", "slew"] {
        let relative = worst[metric];
        eprintln!("{metric}: {:.5}%", relative * 100.0);
    }
    assert!(
        worst.values().all(|&relative| relative <= 0.01),
        "{worst:?}"
    );
}
