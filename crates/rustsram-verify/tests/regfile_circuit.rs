// SPDX-License-Identifier: Apache-2.0
//! Post-layout circuit simulation of register files at every corner and with mismatch,
//! with its control. Needs the PDK, magic, ngspice and iverilog: run with
//! `RUSTSRAM_PDK_ROOT=<pdk> cargo test -p rustsram-verify --test regfile_circuit -- --ignored`.

use std::path::{Path, PathBuf};

use rustsram_cells::LeafLibrary;
use rustsram_gen::physical::{PhysicalOptions, implement};
use rustsram_gen::regfile::{RegfileOptions, build};
use rustsram_spec::{CheckStatus, MemorySpec};
use rustsram_tech::Tech;
use rustsram_verify::circuit::{CircuitOptions, check};

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

#[test]
#[ignore = "needs the PDK and external tools"]
fn register_files_simulate_correctly_after_layout() {
    let pdk_root = PathBuf::from(std::env::var("RUSTSRAM_PDK_ROOT").expect("RUSTSRAM_PDK_ROOT"));
    let tech = Tech::load(&root().join("tech/ihp-sg13g2.toml")).unwrap();
    let cells = LeafLibrary::load_stdcells(&tech, &pdk_root).unwrap();
    let wanted = std::env::var("RUSTSRAM_CIRCUIT_SPECS").unwrap_or_else(|_| "rf_8x4_1r1w".into());
    let threads: u32 = std::env::var("RUSTSRAM_CIRCUIT_THREADS")
        .ok()
        .and_then(|t| t.parse().ok())
        .unwrap_or(4);
    let cycles: u32 = std::env::var("RUSTSRAM_CIRCUIT_CYCLES")
        .ok()
        .and_then(|t| t.parse().ok())
        .unwrap_or(24);
    for name in wanted.split(',') {
        let spec = MemorySpec::from_file(&root().join(format!("specs/{name}.toml"))).unwrap();
        let rf = build(&spec, &tech, RegfileOptions::default()).unwrap();
        let m = implement(rf, &tech, &cells, &PhysicalOptions::default()).unwrap();
        let dir = root().join(".work/circuit").join(name);
        std::fs::create_dir_all(&dir).unwrap();
        let gds = dir.join(format!("{name}.gds"));
        std::fs::write(
            &gds,
            rustsram_cells::gds::write(&m.layout, cells.units).unwrap(),
        )
        .unwrap();
        let mut design = m.design.clone();
        design.insts.retain(|i| !i.pins.is_empty());
        let options = CircuitOptions {
            cycles,
            period_ps: tech.simulation.regfile_period_ps,
            mismatch_samples: std::env::var("RUSTSRAM_CIRCUIT_MISMATCH")
                .ok()
                .and_then(|t| t.parse().ok())
                .unwrap_or(tech.simulation.mismatch_samples),
            threads,
            every_word: spec.words <= CircuitOptions::EVERY_WORD_LIMIT,
            timeout_s: None,
        };
        let record = check(
            &spec,
            &design,
            &tech,
            &pdk_root,
            &gds,
            &dir,
            &dir.join("sim"),
            options,
        );
        println!(
            "{name}: {:?}; {}; control rejected: {:?}",
            record.status, record.summary, record.control_rejected
        );
        for (k, v) in &record.values {
            println!("  {k} = {v:.4}");
        }
        assert_eq!(record.status, CheckStatus::Passed, "{name}");
        assert_eq!(record.control_rejected, Some(true), "{name}");
    }
}

/// The focused stimulus of large memories reads back every word it addresses.
#[test]
#[ignore = "needs iverilog"]
fn focused_vectors_read_back_their_words() {
    let tech = Tech::load(&root().join("tech/ihp-sg13g2.toml")).unwrap();
    let base = Path::new(env!("CARGO_TARGET_TMPDIR")).join("focused_vectors");
    for name in [
        "rf_32x32_2r1w",
        "rf_32x8_mux4",
        "rf_16x8_reg_ce",
        "rf_8x8_bitmask_2r2w",
    ] {
        let spec = MemorySpec::from_file(&root().join(format!("specs/{name}.toml"))).unwrap();
        let rf = build(&spec, &tech, RegfileOptions::default()).unwrap();
        let focus = rustsram_views::verilog::focus_words(&spec);
        let vectors = rustsram_verify::circuit::vectors(
            &spec,
            &rf.design,
            &base.join(name),
            24,
            1,
            Some(&focus),
        )
        .unwrap();
        let read = rustsram_verify::circuit::words_checked(&spec, &vectors);
        let compared: usize = vectors
            .cycles
            .iter()
            .map(|(_, outs)| outs.iter().filter(|o| o.is_some()).count())
            .sum();
        println!(
            "{name}: {} cycles, words {focus:?}, read back {read:?}, {compared} compared output bits",
            vectors.cycles.len()
        );
        assert_eq!(vectors.cycles.len(), focus.len() + 24);
        assert_eq!(
            read.iter().copied().collect::<Vec<u32>>(),
            focus,
            "{name}: not every addressed word is read back"
        );
        assert!(
            compared >= 12 * spec.width as usize,
            "{name}: only {compared} compared output bits"
        );
    }
}
