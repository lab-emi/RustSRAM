// SPDX-License-Identifier: Apache-2.0
//! CLI contract tests for `rustsram`: global options, workspace propagation on errors,
//! `schema` / `init-spec` subcommands, text/json output modes, and native child-tool
//! `--device` / `--threads` / `RAYON_NUM_THREADS` propagation.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use rusteda_compute::device::DeviceChoice;
use rustsram_spec::{MemorySpec, Ports, Product};
use rustsram_verify::tools::{self, Limits};
use serde_json::Value;

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

fn scratch_dir(label: &str) -> PathBuf {
    let n = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "rustsram-cli-contract-{}-{n}-{label}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn rustsram() -> Command {
    Command::new(env!("CARGO_BIN_EXE_rustsram"))
}

#[test]
fn global_workspace_before_and_after_subcommand_and_no_null_workspace_on_errors() {
    let dir = scratch_dir("workspace");
    let ws1 = dir.join("ws_before");
    let ws2 = dir.join("ws_after");

    // 1. `-w` BEFORE subcommand
    let out = rustsram()
        .args(["-w", ws1.to_str().unwrap(), "init"])
        .output()
        .expect("run init with -w before subcommand");
    assert!(out.status.success(), "{:?}", out);
    let v: Value = serde_json::from_slice(&out.stdout).expect("valid json");
    assert_eq!(v["ok"], true);
    assert_eq!(v["workspace"].as_str(), Some(ws1.to_str().unwrap()));
    assert_eq!(v["new_rev"], "rev0");

    // 2. `-w` AFTER subcommand
    let out = rustsram()
        .args(["init", "-w", ws2.to_str().unwrap()])
        .output()
        .expect("run init with -w after subcommand");
    assert!(out.status.success());
    let v: Value = serde_json::from_slice(&out.stdout).expect("valid json");
    assert_eq!(v["ok"], true);
    assert_eq!(v["workspace"].as_str(), Some(ws2.to_str().unwrap()));

    // 3. `compile` runtime failure (missing PDK root / bad spec) must NOT emit `"workspace": null`
    let bad_spec = dir.join("bad.toml");
    fs::write(&bad_spec, "not valid toml = [").unwrap();
    let out = rustsram()
        .args([
            "-w",
            ws1.to_str().unwrap(),
            "compile",
            "--base-rev",
            "rev0",
            "--spec",
            bad_spec.to_str().unwrap(),
            "--pdk-root",
            dir.to_str().unwrap(),
        ])
        .output()
        .expect("run failing compile");
    assert!(!out.status.success());
    let v: Value = serde_json::from_slice(&out.stdout).expect("valid error json");
    assert_eq!(v["ok"], false);
    assert_eq!(
        v["workspace"].as_str(),
        Some(ws1.to_str().unwrap()),
        "workspace must never be null when -w was given: {v}"
    );
    assert_eq!(v["command"], "rustsram compile");

    // 4. `compile` clap usage error (missing --base-rev) must ALSO preserve `"workspace"`
    let out = rustsram()
        .args([
            "-w",
            ws1.to_str().unwrap(),
            "compile",
            "--spec",
            bad_spec.to_str().unwrap(),
        ])
        .output()
        .expect("run usage-error compile");
    assert!(!out.status.success());
    let v: Value = serde_json::from_slice(&out.stdout).expect("valid usage error json");
    assert_eq!(v["ok"], false);
    assert_eq!(
        v["workspace"].as_str(),
        Some(ws1.to_str().unwrap()),
        "clap parse error must preserve workspace: {v}"
    );
    assert_eq!(v["command"], "rustsram compile");

    // 5. `status` in `--format text` mode (global `-w` before subcommand)
    let out = rustsram()
        .args(["-w", ws1.to_str().unwrap(), "status", "--format", "text"])
        .output()
        .expect("run status --format text");
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("rustsram status: ok"), "{text}");
    assert!(text.contains("revision:  rev0"), "{text}");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn schema_subcommand_documents_grammar_pdks_and_valid_examples() {
    // Default text mode
    let out = rustsram().arg("schema").output().expect("run schema");
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("1rw | 2rw | <N>r<M>w"), "{text}");
    assert!(text.contains("ihp-sg13g2"), "{text}");
    assert!(text.contains("sky130hd"), "{text}");
    assert!(text.contains("gf180mcu-7t5v0"), "{text}");
    assert!(text.contains("column_mux"), "{text}");
    assert!(text.contains("write_mask"), "{text}");

    // JSON mode
    let out = rustsram()
        .args(["schema", "--format", "json"])
        .output()
        .expect("run schema --format json");
    assert!(out.status.success());
    let v: Value = serde_json::from_slice(&out.stdout).expect("valid schema json");
    assert_eq!(v["ok"], true);
    assert_eq!(v["command"], "rustsram schema");
    let examples = v["spec_schema"]["examples"]
        .as_array()
        .expect("examples array");
    assert!(!examples.is_empty());
    for ex in examples {
        let toml = ex["toml"].as_str().expect("example toml");
        MemorySpec::from_toml(toml).expect("schema example must parse and validate");
    }
}

#[test]
fn init_spec_writes_validated_specs_to_stdout_and_file() {
    let dir = scratch_dir("init-spec");

    // 1. Starter SRAM to stdout
    let out = rustsram()
        .args([
            "init-spec",
            "--pdk",
            "ihp-sg13g2",
            "--words",
            "128",
            "--bits",
            "16",
            "--ports",
            "1r1w",
            "--column-mux",
            "4",
            "--write-mask",
            "byte",
            "--chip-enable",
            "--name",
            "my_sram_128x16",
        ])
        .output()
        .expect("run init-spec stdout");
    assert!(out.status.success(), "{:?}", out);
    let toml = String::from_utf8(out.stdout).expect("utf-8");
    let parsed = MemorySpec::from_toml(&toml).expect("starter spec must parse");
    assert_eq!(parsed.name, "my_sram_128x16");
    assert_eq!(parsed.product, Product::Sram);
    assert_eq!(parsed.pdk, "ihp-sg13g2");
    assert_eq!(parsed.words, 128);
    assert_eq!(parsed.width, 16);
    assert_eq!(parsed.ports, Ports::ReadWrite { read: 1, write: 1 });
    assert_eq!(parsed.column_mux, 4);
    assert!(parsed.chip_enable);

    // 2. Starter regfile to --out with --format json (inferred product=regfile from ports=2r1w)
    let out_file = dir.join("nested").join("rf.toml");
    let out = rustsram()
        .args([
            "init-spec",
            "--pdk",
            "sky130hd",
            "--words",
            "32",
            "--bits",
            "32",
            "--ports",
            "2r1w",
            "--out",
            out_file.to_str().unwrap(),
            "--format",
            "json",
        ])
        .output()
        .expect("run init-spec --out --format json");
    assert!(out.status.success(), "{:?}", out);
    let v: Value = serde_json::from_slice(&out.stdout).expect("json envelope");
    assert_eq!(v["ok"], true);
    assert_eq!(v["spec"]["product"], "regfile");
    let from_file = MemorySpec::from_file(&out_file).expect("written spec parses");
    assert_eq!(from_file.product, Product::Regfile);
    assert_eq!(from_file.ports, Ports::ReadWrite { read: 2, write: 1 });

    // 3. Invalid spec (non-power-of-two SRAM words) fails cleanly
    let out = rustsram()
        .args([
            "init-spec",
            "--product",
            "sram",
            "--words",
            "48",
            "--bits",
            "8",
            "--ports",
            "1rw",
            "--format",
            "json",
        ])
        .output()
        .expect("run invalid init-spec");
    assert!(!out.status.success());
    let v: Value = serde_json::from_slice(&out.stdout).expect("error json");
    assert_eq!(v["ok"], false);
    assert_eq!(v["error"]["code"], "INPUT_REJECTED");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn help_version_and_global_compute_flags_are_accepted() {
    let version = rustsram().arg("-V").output().expect("run -V");
    assert!(version.status.success());
    assert!(
        String::from_utf8_lossy(&version.stdout).contains("rustsram"),
        "{:?}",
        version
    );

    let help = rustsram().arg("--help").output().expect("run --help");
    assert!(help.status.success());
    let text = String::from_utf8_lossy(&help.stdout);
    assert!(text.contains("--device"), "{text}");
    assert!(text.contains("--threads"), "{text}");
    assert!(text.contains("--format"), "{text}");
    assert!(text.contains("Getting Started:"), "{text}");
    assert!(text.contains("init-spec"), "{text}");
    assert!(text.contains("schema"), "{text}");

    // RUSTEDA_DEVICE env + --verbose + --quiet + --format text
    let dir = scratch_dir("env-device");
    let ws = dir.join("ws");
    let out = rustsram()
        .env("RUSTEDA_DEVICE", "auto")
        .args([
            "--threads",
            "0",
            "--verbose",
            "-w",
            ws.to_str().unwrap(),
            "init",
            "--format",
            "text",
        ])
        .output()
        .expect("run init with env RUSTEDA_DEVICE");
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("rustsram init: ok"));

    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn compute_limits_prevent_characterize_oversubscription_and_set_child_env() {
    // 12-core host, 3 corners x 4 scan_parallel = 12 concurrent rustspice processes ->
    // 4 threads/corner during main run, 1 thread/process during period scan (12x1=12, not 144).
    let per_corner = tools::child_thread_budget(12, 3);
    assert_eq!(per_corner, 4);
    let corner_limits = Limits::DECK.with_compute(DeviceChoice::Auto, Some(per_corner));
    let scan_limits = corner_limits.subdivide(4);
    assert_eq!(scan_limits.child_threads, Some(1));
    assert_eq!(scan_limits.device, DeviceChoice::Auto);

    // 24-core host, 3 corners x 4 scan_parallel -> 8 per corner, 2 per scan child (12x2=24).
    let corner_24 =
        Limits::DECK.with_compute(DeviceChoice::Metal, Some(tools::child_thread_budget(24, 3)));
    assert_eq!(corner_24.child_threads, Some(8));
    assert_eq!(corner_24.subdivide(4).child_threads, Some(2));

    // Verify real child process inherits RAYON_NUM_THREADS from Limits::subdivide.
    let dir = scratch_dir("child-env");
    let log = dir.join("env.log");
    tools::run(
        "sh",
        &[
            "-c".into(),
            "printf 'RAYON=%s\\n' \"$RAYON_NUM_THREADS\"".into(),
        ],
        &dir,
        &log,
        scan_limits,
    )
    .expect("run sh child");
    assert_eq!(fs::read_to_string(&log).unwrap().trim(), "RAYON=1");
    let _ = fs::remove_dir_all(&dir);
}
