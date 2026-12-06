// SPDX-License-Identifier: Apache-2.0
//! Post-layout circuit simulation of SRAMs at every corner and with mismatch, with its
//! control. Needs the PDK, magic, ngspice and iverilog: run with
//! `RUSTSRAM_PDK_ROOT=<pdk> cargo test -p rustsram-verify --test sram_circuit -- --ignored`.
//!
//! `RUSTSRAM_CIRCUIT_SPECS` (comma separated names in `specs/`), `RUSTSRAM_CIRCUIT_THREADS`,
//! `RUSTSRAM_CIRCUIT_CYCLES`, `RUSTSRAM_CIRCUIT_MISMATCH` and `RUSTSRAM_CIRCUIT_PERIOD_PS`
//! change the run. For design experiments, which are not the gate:
//! `RUSTSRAM_CIRCUIT_CORNERS` (comma separated) runs only those corners,
//! `RUSTSRAM_CIRCUIT_BITLINE_EFFORT` and `RUSTSRAM_CIRCUIT_WORDLINE_EFFORT` override the
//! generator's driver sizing, and `RUSTSRAM_CIRCUIT_TAG` names the work directory.

use std::path::PathBuf;

use rustsram_cells::{KitLibrary, LeafLibrary};
use rustsram_gen::physical::{PhysicalOptions, implement_sram};
use rustsram_gen::sram::{SramOptions, build};
use rustsram_spec::{CheckStatus, MemorySpec};
use rustsram_tech::Tech;
use rustsram_verify::circuit::{CircuitOptions, check};

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn setting<T: std::str::FromStr>(name: &str) -> Option<T> {
    std::env::var(name).ok().and_then(|t| t.parse().ok())
}

#[test]
#[ignore = "needs the PDK and external tools"]
fn srams_simulate_correctly_after_layout() {
    let pdk_root = PathBuf::from(std::env::var("RUSTSRAM_PDK_ROOT").expect("RUSTSRAM_PDK_ROOT"));
    let mut tech = Tech::load(&root().join("tech/ihp-sg13g2.toml")).unwrap();
    if let Ok(corners) = std::env::var("RUSTSRAM_CIRCUIT_CORNERS") {
        tech.corners
            .retain(|c| corners.split(',').any(|n| n == c.name));
        println!("experiment: corners {corners} only");
    }
    let defaults = SramOptions::default();
    let sram_options = SramOptions {
        bitline_effort: setting("RUSTSRAM_CIRCUIT_BITLINE_EFFORT")
            .unwrap_or(defaults.bitline_effort),
        wordline_effort: setting("RUSTSRAM_CIRCUIT_WORDLINE_EFFORT")
            .unwrap_or(defaults.wordline_effort),
        hold_unselected: std::env::var("RUSTSRAM_CIRCUIT_HOLD_UNSELECTED").is_ok_and(|v| v == "1")
            || defaults.hold_unselected,
        drawn: std::env::var("RUSTSRAM_DRAWN")
            .ok()
            .map(|v| v == "1")
            .or(defaults.drawn),
        ..defaults
    };
    let tag = std::env::var("RUSTSRAM_CIRCUIT_TAG").unwrap_or_default();
    let cells = LeafLibrary::load_stdcells(&tech, &pdk_root).unwrap();
    let kits = [
        KitLibrary::load(&tech, &pdk_root).unwrap(),
        KitLibrary::load_for(&tech, &pdk_root, 2).unwrap(),
    ];
    let wanted =
        std::env::var("RUSTSRAM_CIRCUIT_SPECS").unwrap_or_else(|_| "sram_64x8_mux4".into());
    for name in wanted.split(',') {
        let spec = MemorySpec::from_file(&root().join(format!("specs/{name}.toml"))).unwrap();
        let sram = build(&spec, &tech, sram_options).unwrap();
        let kit = &kits[sram.ports as usize - 1];
        let m = implement_sram(sram, &tech, &cells, kit, &PhysicalOptions::default()).unwrap();
        let dir = root().join(".work/circuit").join(format!(
            "{}{}{tag}",
            spec.name,
            if std::env::var("RUSTSRAM_CIRCUIT_CRITICAL").is_ok() {
                "_critical"
            } else {
                ""
            }
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let gds = dir.join(format!("{}.gds", spec.name));
        std::fs::write(
            &gds,
            rustsram_cells::gds::write(&m.layout, cells.units).unwrap(),
        )
        .unwrap();
        let labelled = rustsram_verify::probe::labelled(&m, &tech);
        let probe_gds = dir.join(format!("{}.probe.gds", spec.name));
        std::fs::write(
            &probe_gds,
            rustsram_cells::gds::write(&labelled.layout, cells.units).unwrap(),
        )
        .unwrap();
        let mut design = m.design.clone();
        design.insts.retain(|i| !i.pins.is_empty());
        let mut observe = rustsram_gen::sram::observed_nets(&design);
        // `RUSTSRAM_CIRCUIT_CRITICAL=1`: the critical path instead of the whole macro.
        let every_word = spec.words <= CircuitOptions::EVERY_WORD_LIMIT;
        let reduction = std::env::var("RUSTSRAM_CIRCUIT_CRITICAL").ok().map(|_| {
            let words: Vec<u32> = if every_word {
                (0..spec.words).collect()
            } else {
                rustsram_views::verilog::focus_words(&spec)
            };
            let bits = [0, spec.width / 2, spec.width - 1];
            let path =
                rustsram_gen::sram::critical_path(&design, &tech, spec.column_mux, &words, &bits)
                    .unwrap();
            observe.retain(|net| !path.ties.iter().any(|(tied, _)| tied == net));
            rustsram_verify::reduce::Reduction {
                description: format!("Critical path: bits {:?}, rows {:?}.", path.bits, path.rows),
                keep_pins: path.keep_pins,
                ties: path.ties,
            }
        });
        let options = CircuitOptions {
            cycles: setting("RUSTSRAM_CIRCUIT_CYCLES").unwrap_or(24),
            period_ps: setting("RUSTSRAM_CIRCUIT_PERIOD_PS")
                .unwrap_or(tech.simulation.sram_period_ps),
            mismatch_samples: setting("RUSTSRAM_CIRCUIT_MISMATCH")
                .unwrap_or(tech.simulation.mismatch_samples),
            threads: setting("RUSTSRAM_CIRCUIT_THREADS").unwrap_or(4),
            every_word,
            timeout_s: None,
            sample_fraction: rustsram_verify::circuit::Timeline::BEFORE_NEXT_EDGE,
            device: rusteda_compute::device::DeviceChoice::Cpu,
        };
        let record = check(
            &spec,
            &design,
            &tech,
            &pdk_root,
            &gds,
            Some(rustsram_verify::circuit::Probe {
                gds: &probe_gds,
                observe: &observe,
                reduction: reduction.as_ref(),
                fewer: None,
            }),
            &dir,
            &dir.join("sim"),
            options,
            &Default::default(),
        );
        println!(
            "{}: {:?}; {}; control rejected: {:?}",
            spec.name, record.status, record.summary, record.control_rejected
        );
        for (k, v) in &record.values {
            println!("  {k} = {v:.4}");
        }
        for (k, v) in &record.scope {
            println!("  [{k}] {v}");
        }
        assert_eq!(record.status, CheckStatus::Passed, "{}", spec.name);
        assert_eq!(record.control_rejected, Some(true), "{}", spec.name);
    }
}
