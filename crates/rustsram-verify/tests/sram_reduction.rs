// SPDX-License-Identifier: Apache-2.0
//! A critical-path netlist against the whole macro it was cut from: the same layout, the
//! same stimulus, the same corners, simulated once whole and once reduced. Both must pass,
//! and the clock-to-output delay and the recovery time of the reduced run must be within
//! [`TOLERANCE`] of the whole macro's at every corner. This is what lets the large macros
//! be judged on their critical path. Needs the PDK, magic, ngspice and iverilog:
//! `RUSTSRAM_PDK_ROOT=<pdk> cargo test -p rustsram-verify --test sram_reduction -- --ignored`.
//!
//! `RUSTSRAM_REDUCTION_SPEC` (a name in `specs/`), `RUSTSRAM_REDUCTION_THREADS` and
//! `RUSTSRAM_REDUCTION_CYCLES` change the run; `RUSTSRAM_REDUCTION_REUSE=1` takes the
//! record of a whole-macro run that is already in the work directory.

use std::collections::BTreeMap;
use std::path::PathBuf;

use rustsram_cells::{KitLibrary, LeafLibrary};
use rustsram_gen::physical::{PhysicalOptions, implement_sram};
use rustsram_gen::sram::{SramOptions, build};
use rustsram_spec::{CheckStatus, MemorySpec};
use rustsram_tech::Tech;
use rustsram_verify::circuit::{CircuitOptions, Probe, Timeline, check};
use rustsram_verify::reduce::Reduction;

/// Largest relative difference between a time measured on the critical path and on the
/// whole macro.
const TOLERANCE: f64 = 0.05;

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn setting<T: std::str::FromStr>(name: &str) -> Option<T> {
    std::env::var(name).ok().and_then(|t| t.parse().ok())
}

#[test]
#[ignore = "needs the PDK and external tools"]
fn a_critical_path_times_like_the_whole_macro() {
    let pdk_root = PathBuf::from(std::env::var("RUSTSRAM_PDK_ROOT").expect("RUSTSRAM_PDK_ROOT"));
    let tech = Tech::load(&root().join("tech/ihp-sg13g2.toml")).unwrap();
    let cells = LeafLibrary::load_stdcells(&tech, &pdk_root).unwrap();
    let name = std::env::var("RUSTSRAM_REDUCTION_SPEC").unwrap_or_else(|_| "sram_64x8_mux4".into());
    let spec = MemorySpec::from_file(&root().join(format!("specs/{name}.toml"))).unwrap();
    let kit_ports = if spec.ports == rustsram_spec::Ports::Rw1 {
        1
    } else {
        2
    };
    let kit = KitLibrary::load_for(&tech, &pdk_root, kit_ports).unwrap();
    let sram = build(&spec, &tech, SramOptions::default()).unwrap();
    let m = implement_sram(sram, &tech, &cells, &kit, &PhysicalOptions::default()).unwrap();
    let dir = root().join(".work/reduction").join(&spec.name);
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
    let observe = rustsram_gen::sram::observed_nets(&design);

    // The words of the stimulus and three bits: both runs address the same words.
    let words = rustsram_views::verilog::focus_words(&spec);
    let bits = [0, spec.width / 2, spec.width - 1];
    let path =
        rustsram_gen::sram::critical_path(&design, &tech, spec.column_mux, &words, &bits).unwrap();
    let observe_reduced: Vec<String> = observe
        .iter()
        .filter(|net| !path.ties.iter().any(|(tied, _)| tied == *net))
        .cloned()
        .collect();
    let reduction = Reduction {
        description: format!("Critical path: bits {:?}, rows {:?}.", path.bits, path.rows),
        keep_pins: path.keep_pins,
        ties: path.ties,
    };
    let options = CircuitOptions {
        cycles: setting("RUSTSRAM_REDUCTION_CYCLES").unwrap_or(12),
        period_ps: tech.simulation.sram_period_ps,
        mismatch_samples: 0,
        threads: setting("RUSTSRAM_REDUCTION_THREADS").unwrap_or(5),
        every_word: false,
        timeout_s: None,
        sample_fraction: Timeline::BEFORE_NEXT_EDGE,
        device: rusteda_compute::device::DeviceChoice::Cpu,
    };

    let run = |label: &str, observe: &[String], reduction: Option<&Reduction>| {
        let work = dir.join(label);
        let stored = work.join("record.json");
        if std::env::var("RUSTSRAM_REDUCTION_REUSE").is_ok()
            && let Ok(text) = std::fs::read_to_string(&stored)
        {
            println!("{label}: record of an earlier run, {}", stored.display());
            return serde_json::from_str::<BTreeMap<String, f64>>(&text).unwrap();
        }
        std::fs::create_dir_all(&work).unwrap();
        let record = check(
            &spec,
            &design,
            &tech,
            &pdk_root,
            &gds,
            Some(Probe {
                gds: &probe_gds,
                observe,
                reduction,
                fewer: None,
            }),
            &work,
            &work.join("sim"),
            options,
            &Default::default(),
        );
        println!(
            "{label}: {:?}; {}; control rejected: {:?}",
            record.status, record.summary, record.control_rejected
        );
        assert_eq!(record.status, CheckStatus::Passed, "{label}");
        assert_eq!(record.control_rejected, Some(true), "{label}");
        std::fs::write(
            &stored,
            serde_json::to_string_pretty(&record.values).unwrap(),
        )
        .unwrap();
        record.values
    };
    let reduced = run("critical", &observe_reduced, Some(&reduction));
    let whole = run("whole", &observe, None);

    println!(
        "devices: whole {}, critical path {}",
        whole["devices"], reduced["critical_path.devices"]
    );
    let mut worst: f64 = 0.0;
    let mut compared = 0;
    for corner in &tech.corners {
        for quantity in ["clock_to_data_ps", "recovery_ps"] {
            let key = format!("{}.{quantity}", corner.name);
            let (Some(w), Some(r)) = (whole.get(&key), reduced.get(&key)) else {
                panic!("{key} is missing from a record");
            };
            let difference = (r - w) / w;
            println!(
                "{key}: whole {w:.1}, critical path {r:.1}, {:+.2} %",
                difference * 100.0
            );
            worst = worst.max(difference.abs());
            compared += 1;
        }
    }
    assert!(compared >= 2 * tech.corners.len());
    assert!(
        worst <= TOLERANCE,
        "a time on the critical path is {:.1} % from the whole macro's (allowed {:.0} %)",
        worst * 100.0,
        TOLERANCE * 100.0
    );
}
