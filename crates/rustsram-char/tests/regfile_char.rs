// SPDX-License-Identifier: Apache-2.0
//! A register file characterised from its extracted netlist: every view is Liberty that
//! reads back, with a delay for every read port, constraints for every write input and a
//! minimum period found by simulation. Needs the PDK, magic, ngspice and iverilog:
//! `RUSTSRAM_PDK_ROOT=<pdk> cargo test -p rustsram-char --test regfile_char -- --ignored --nocapture`.
//!
//! `RUSTSRAM_CHAR_SPEC` (a register file in `specs/`, default `rf_8x4_1r1w`),
//! `RUSTSRAM_CHAR_CORNERS` (comma separated, default `slow,typ,fast`) and
//! `RUSTSRAM_CHAR_NO_SCAN` change the run.

use std::path::PathBuf;

use rustsram_cells::LeafLibrary;
use rustsram_char::liberty::{CellLibrary, parse};
use rustsram_char::regfile::{Inputs, characterise, default_period_s};
use rustsram_gen::physical::{PhysicalOptions, implement};
use rustsram_gen::regfile::{RegfileOptions, build};
use rustsram_spec::MemorySpec;
use rustsram_tech::Tech;
use rustsram_verify::circuit::{Probe, prepare};
use rustsram_verify::tools::Limits;

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

#[test]
#[ignore = "needs the PDK and external tools"]
fn a_register_file_is_characterised() {
    let pdk_root = PathBuf::from(std::env::var("RUSTSRAM_PDK_ROOT").expect("RUSTSRAM_PDK_ROOT"));
    let tech = Tech::load(&root().join("tech/ihp-sg13g2.toml")).unwrap();
    let cells = LeafLibrary::load_stdcells(&tech, &pdk_root).unwrap();
    let name = std::env::var("RUSTSRAM_CHAR_SPEC").unwrap_or_else(|_| "rf_8x4_1r1w".into());
    let spec = MemorySpec::from_file(&root().join(format!("specs/{name}.toml"))).unwrap();
    let rf = build(&spec, &tech, RegfileOptions::default()).unwrap();
    let m = implement(rf, &tech, &cells, &PhysicalOptions::default()).unwrap();
    let dir = root().join(".work/char").join(&spec.name);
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
    let cell_counts = m.design.cell_counts();
    let mut design = m.design.clone();
    design.insts.retain(|i| !i.pins.is_empty());
    let ports: Vec<String> = design.ports.iter().map(|p| p.name.clone()).collect();
    let prepared = prepare(
        &spec.name,
        &ports,
        &tech,
        &pdk_root,
        &gds,
        Some(Probe {
            gds: &probe_gds,
            observe: &[],
            reduction: None,
            fewer: None,
        }),
        &dir.join("netlists"),
    )
    .unwrap();
    let um2 = (tech.dbu_per_um * tech.dbu_per_um) as f64;
    let inputs = Inputs {
        spec: &spec,
        design: &design,
        cell_counts: &cell_counts,
        tech: &tech,
        pdk_root: &pdk_root,
        prepared: &prepared,
        area_um2: m.floorplan.width as f64 * m.floorplan.height as f64 / um2,
        period_s: default_period_s(&tech),
        period_scan: std::env::var("RUSTSRAM_CHAR_NO_SCAN").is_err(),
        scan_parallel: 2,
        dir: &dir.join("runs"),
        limits: Limits {
            timeout_s: 6 * 3600,
            ..Limits::DECK
        },
    };
    let wanted = std::env::var("RUSTSRAM_CHAR_CORNERS").unwrap_or_else(|_| "slow,typ,fast".into());
    let corners: Vec<_> = wanted
        .split(',')
        .map(|c| tech.corner(c).unwrap().clone())
        .collect();
    let results: Vec<_> = std::thread::scope(|scope| {
        let handles: Vec<_> = corners
            .iter()
            .map(|corner| {
                let inputs = &inputs;
                scope.spawn(move || characterise(inputs, corner))
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });
    for (corner, result) in corners.iter().zip(results) {
        let (view, measured) = result.unwrap_or_else(|e| panic!("{}: {e}", corner.name));
        let text = view.to_liberty();
        let path = dir.join(format!("{}.lib", view.library_name()));
        std::fs::write(&path, &text).unwrap();
        // The view is Liberty that reads back.
        let lib = CellLibrary::new(parse(&text).unwrap()).unwrap();
        assert!(lib.library().group("cell", &spec.name).is_some());
        println!("{}: {}", view.corner, path.display());
        for (port, arc) in &measured.clocked {
            println!(
                "  R{port} after the clock: rise {:.0} ps fall {:.0} ps, transitions {:.0}/{:.0} ps",
                arc.rise_s * 1e12,
                arc.fall_s * 1e12,
                arc.rise_transition_s * 1e12,
                arc.fall_transition_s * 1e12
            );
        }
        for (port, arc) in &measured.from_address {
            println!(
                "  R{port} after its address: rise {:.0} ps fall {:.0} ps",
                arc.rise_s * 1e12,
                arc.fall_s * 1e12
            );
        }
        println!(
            "  clock to write flip-flops {:?} ps, to read flip-flops {:?} ps, to clock gates {:?} ps; address to read register {:?} ps",
            measured
                .clock_to_write_flop_s
                .map(|(a, b)| ((a * 1e12).round(), (b * 1e12).round())),
            measured
                .clock_to_read_flop_s
                .map(|(a, b)| ((a * 1e12).round(), (b * 1e12).round())),
            measured
                .clock_to_gate_s
                .map(|(a, b)| ((a * 1e12).round(), (b * 1e12).round())),
            measured.address_to_register_s.map(|t| (t * 1e12).round()),
        );
        println!(
            "  period scan: {}; minimum period {:?} ps",
            measured
                .period_scan
                .iter()
                .map(|(p, pass)| format!(
                    "{:.0} ps {}",
                    p * 1e12,
                    if *pass { "pass" } else { "fail" }
                ))
                .collect::<Vec<_>>()
                .join(", "),
            view.min_period_s
                .values()
                .next()
                .map(|t| (t * 1e12).round()),
        );
        for pin in &view.pins {
            if let Some(c) = &pin.constraint {
                println!(
                    "  {}: set-up {:.0} ps, hold {:.0} ps to {}, {:.2} fF",
                    pin.name,
                    c.setup_s * 1e12,
                    c.hold_s * 1e12,
                    c.related,
                    pin.capacitance_f.unwrap_or(f64::NAN) * 1e15
                );
            }
        }
        println!(
            "  energy {:?} pJ (all kinds measured: {:?}), leakage {:.4} uW, {:.0} s of simulation",
            view.energy
                .iter()
                .map(|e| (e.kind.as_str(), (e.joules * 1e15).round() / 1000.0))
                .collect::<Vec<_>>(),
            measured
                .energy_j
                .iter()
                .map(|(k, e)| (k.as_str(), (e * 1e15).round() / 1000.0))
                .collect::<Vec<_>>(),
            view.leakage_w.unwrap_or(f64::NAN) * 1e6,
            measured.wall_s,
        );
        for (what, why) in &view.not_characterised {
            println!("  not characterised: {what}: {why}");
        }
        // Every read port has an arc from the clock, an unregistered one also from its
        // address; every write input has a constraint.
        for pin in &view.pins {
            if pin.direction == "output" {
                assert!(
                    pin.arcs.iter().any(|a| a.timing_type == "rising_edge"),
                    "{}",
                    pin.name
                );
                assert_eq!(
                    pin.arcs.iter().any(|a| a.timing_type == "combinational"),
                    !spec.registered_read,
                    "{}",
                    pin.name
                );
                assert!(
                    pin.arcs
                        .iter()
                        .all(|a| a.cell_rise.is_complete() && a.cell_fall.is_complete())
                );
            } else if pin.name.starts_with('W') && !pin.clock {
                assert!(pin.constraint.is_some(), "{}", pin.name);
            }
        }
        if inputs.period_scan {
            assert!(
                view.min_period_s
                    .values()
                    .all(|t| *t > 0.0 && *t <= inputs.period_s * 1.1 + 1e-12)
            );
            assert!(!view.min_period_s.is_empty());
        }
        let leakage = view.leakage_w.unwrap();
        assert!(leakage > 0.0 && leakage < 1e-3, "{leakage} W");
        assert!(
            view.energy
                .iter()
                .any(|e| e.kind == "write" && e.joules > 0.0)
        );
    }
}
