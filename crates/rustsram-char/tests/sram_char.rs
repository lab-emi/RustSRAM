// SPDX-License-Identifier: Apache-2.0
//! Characterisation of a placed and routed SRAM into Liberty views. Needs the PDK, magic
//! and ngspice:
//! `RUSTSRAM_PDK_ROOT=<pdk> cargo test -p rustsram-char --test sram_char -- --ignored`.
//!
//! `RUSTSRAM_CHAR_SPEC` (a file name in `specs/` without `.toml`, default
//! `sram_64x8_mux4`), `RUSTSRAM_CHAR_PERIOD_PS` and `RUSTSRAM_CHAR_CRITICAL=1` (critical
//! path instead of the whole macro) change the run.

use std::path::PathBuf;

use rustsram_cells::{KitLibrary, LeafLibrary};
use rustsram_char::liberty::{CellLibrary, parse};
use rustsram_char::sram::{Inputs, characterise};
use rustsram_gen::physical::{PhysicalOptions, implement_sram};
use rustsram_gen::sram::{SramOptions, build, critical_path, observed_nets};
use rustsram_spec::MemorySpec;
use rustsram_tech::Tech;
use rustsram_verify::circuit::{Probe, prepare};
use rustsram_verify::reduce::Reduction;
use rustsram_verify::tools::Limits;

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

#[test]
#[ignore = "needs the PDK and external tools"]
fn an_sram_is_characterised_at_three_corners() {
    let pdk_root = PathBuf::from(std::env::var("RUSTSRAM_PDK_ROOT").expect("RUSTSRAM_PDK_ROOT"));
    let tech = Tech::load(&root().join("tech/ihp-sg13g2.toml")).unwrap();
    let cells = LeafLibrary::load_stdcells(&tech, &pdk_root).unwrap();
    let name = std::env::var("RUSTSRAM_CHAR_SPEC").unwrap_or_else(|_| "sram_64x8_mux4".into());
    let spec = MemorySpec::from_file(&root().join(format!("specs/{name}.toml"))).unwrap();
    let kit_ports = if spec.ports == rustsram_spec::Ports::Rw1 {
        1
    } else {
        2
    };
    let kit = KitLibrary::load_for(&tech, &pdk_root, kit_ports).unwrap();
    let critical = std::env::var("RUSTSRAM_CHAR_CRITICAL").is_ok();
    let sram = build(&spec, &tech, SramOptions::default()).unwrap();
    let m = implement_sram(sram, &tech, &cells, &kit, &PhysicalOptions::default()).unwrap();
    let dir = root().join(".work/char").join(format!(
        "{}{}",
        spec.name,
        if critical { "_critical" } else { "" }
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
    let cell_counts = m.design.cell_counts();
    let mut design = m.design.clone();
    design.insts.retain(|i| !i.pins.is_empty());
    // The first and the last word: different rows, different columns.
    let words = (0, spec.words - 1);
    let mut observe = observed_nets(&design);
    // A second netlist with every bit and the addressed rows, for the energy.
    let fewer = critical.then(|| {
        let every: Vec<u32> = (0..spec.width).collect();
        let path =
            critical_path(&design, &tech, spec.column_mux, &[words.0, words.1], &every).unwrap();
        Reduction {
            description: format!("Critical path: bits {:?}, rows {:?}.", path.bits, path.rows),
            keep_pins: path.keep_pins,
            ties: path.ties,
        }
    });
    let reduction = critical.then(|| {
        let bits = [0, spec.width / 3, 2 * spec.width / 3, spec.width - 1];
        let path =
            critical_path(&design, &tech, spec.column_mux, &[words.0, words.1], &bits).unwrap();
        observe.retain(|net| !path.ties.iter().any(|(tied, _)| tied == net));
        Reduction {
            description: format!("Critical path: bits {:?}, rows {:?}.", path.bits, path.rows),
            keep_pins: path.keep_pins,
            ties: path.ties,
        }
    });
    let ports: Vec<String> = design.ports.iter().map(|p| p.name.clone()).collect();
    let prepared = prepare(
        &spec.name,
        &ports,
        &tech,
        &pdk_root,
        &gds,
        Some(Probe {
            gds: &probe_gds,
            observe: &observe,
            reduction: reduction.as_ref(),
            fewer: fewer.as_ref(),
        }),
        &dir.join("netlists"),
    )
    .unwrap();
    let um2 = (tech.dbu_per_um * tech.dbu_per_um) as f64;
    let period_ps: f64 = std::env::var("RUSTSRAM_CHAR_PERIOD_PS")
        .ok()
        .and_then(|t| t.parse().ok())
        .unwrap_or(rustsram_char::sram::default_period_s(&spec, &tech) * 1e12);
    let races = rustsram_gen::sram::setup_races(&design);
    let inputs = Inputs {
        spec: &spec,
        design: &design,
        cell_counts: &cell_counts,
        periphery: cells.drawn_cells(),
        tech: &tech,
        pdk_root: &pdk_root,
        prepared: &prepared,
        compared: reduction.as_ref().map(|r| r.keep_pins.as_slice()),
        fewer_compared: fewer.as_ref().map(|r| r.keep_pins.as_slice()),
        observe: &observe,
        races: &races,
        words,
        area_um2: m.floorplan.width as f64 * m.floorplan.height as f64 / um2,
        period_s: period_ps * 1e-12,
        period_scan: std::env::var("RUSTSRAM_CHAR_NO_SCAN").is_err(),
        scan_parallel: 2,
        dir: &dir.join("runs"),
        limits: Limits {
            timeout_s: 6 * 3600,
            ..Limits::DECK
        },
    };
    // The three corners the PDK has cell libraries for, at a time.
    let corners: Vec<_> = ["slow", "typ", "fast"]
        .iter()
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
        let cell = lib.library().group("cell", &spec.name).unwrap();
        let clock = cell.group("pin", "CLK").unwrap();
        println!(
            "{}: clock to output rise {:.0} ps fall {:.0} ps, transitions {:.0}/{:.0} ps, recovery {:.0} ps, min period {:.0} ps, clock high {:?} low {:?} ns",
            view.corner,
            measured.rise_s * 1e12,
            measured.fall_s * 1e12,
            measured.rise_transition_s * 1e12,
            measured.fall_transition_s * 1e12,
            measured.recovery_s * 1e12,
            view.min_period_s.get("CLK").copied().unwrap_or(f64::NAN) * 1e12,
            clock.number("min_pulse_width_high"),
            clock.number("min_pulse_width_low"),
        );
        println!(
            "  clock to flip-flops {:?} ps, to latch closing {:?} ps, to latch opening {:?} ps, to access {:?} ps",
            measured
                .clock_to_flop_s
                .map(|(a, b)| ((a * 1e12).round(), (b * 1e12).round())),
            measured
                .clock_to_close_s
                .map(|(a, b)| ((a * 1e12).round(), (b * 1e12).round())),
            measured.clock_to_open_s.map(|t| (t * 1e12).round()),
            measured.clock_to_busy_s.map(|t| (t * 1e12).round()),
        );
        println!(
            "  period scan: {}",
            measured
                .period_scan
                .iter()
                .map(|(p, pass)| format!(
                    "{:.0} ps {}",
                    p * 1e12,
                    if *pass { "pass" } else { "fail" }
                ))
                .collect::<Vec<_>>()
                .join(", ")
        );
        for (input, race) in &measured.races {
            println!(
                "  race of {input}: settled {:.0} ps after a change, enable {:.0} ps after the clock: set-up at least {:.0} ps",
                race.settle_s * 1e12,
                race.enable_s * 1e12,
                race.setup_s() * 1e12
            );
        }
        for pin in &view.pins {
            if let Some(c) = &pin.constraint {
                println!(
                    "  {}: set-up {:.0} ps, hold {:.0} ps, {:.2} fF",
                    pin.name,
                    c.setup_s * 1e12,
                    c.hold_s * 1e12,
                    pin.capacitance_f.unwrap_or(f64::NAN) * 1e15
                );
            }
        }
        println!(
            "  energy {:?} pJ, leakage {:.3} uW, {:.0} s of simulation; {}",
            view.energy
                .iter()
                .map(|e| (e.kind.as_str(), (e.joules * 1e14).round() / 100.0))
                .collect::<Vec<_>>(),
            view.leakage_w.unwrap_or(f64::NAN) * 1e6,
            measured.wall_s,
            path.display()
        );
        for (what, why) in &view.not_characterised {
            println!("  not characterised: {what}: {why}");
        }
        assert!(view.min_period_s.contains_key("CLK"));
        assert!(view.pins.iter().filter(|p| p.constraint.is_some()).count() >= 3);
        assert!(clock.number("min_period").is_some());
    }
}

#[test]
#[ignore = "needs the PDK and ngspice"]
fn the_drawn_cells_leak_little_when_idle() {
    let pdk_root = PathBuf::from(std::env::var("RUSTSRAM_PDK_ROOT").expect("RUSTSRAM_PDK_ROOT"));
    let tech = Tech::load(&root().join("tech/ihp-sg13g2.toml")).unwrap();
    let cells = LeafLibrary::load_stdcells(&tech, &pdk_root).unwrap();
    assert!(!cells.drawn_cells().is_empty());
    let dir = root().join(".work/char/drawn_leakage");
    for corner in &tech.corners {
        for cell in cells.drawn_cells() {
            let w =
                rustsram_char::sram::drawn_leakage(&tech, &pdk_root, corner, cell, &dir).unwrap();
            println!("{} {}: {:.3} pW", corner.name, cell.cell.name, w * 1e12);
            // Below a hundred standard cells' worth (sg13g2_inv_1 leaks tens of pW).
            assert!(
                (0.0..1e-8).contains(&w),
                "{} {}: {w} W",
                corner.name,
                cell.cell.name
            );
        }
    }
}
