// SPDX-License-Identifier: Apache-2.0
//! The transistor generator against the PDK's decks: inverters of several widths and finger
//! counts and two-input NANDs must be clean in the main and maximal DRC decks and match
//! their netlists in LVS.
//!
//! `RUSTSRAM_PDK_ROOT=<pdk> cargo test -p rustsram-verify --test drawn_devices -- --ignored --nocapture`.

use std::path::{Path, PathBuf};

use rustsram_cells::draw::Painter;
use rustsram_cells::drawn::{self, DrawnCell};
use rustsram_cells::gds::{self, Units};
use rustsram_cells::{Cell, Library};
use rustsram_tech::{Tech, Trans};
use rustsram_verify::deck;

fn variants(p: &Painter) -> Vec<DrawnCell> {
    let mut out = Vec::new();
    for (wn, wp, nf) in [
        (300, 300, 1),
        (300, 600, 1),
        (500, 1000, 2),
        (1000, 2000, 3),
        (2000, 4000, 4),
        (4000, 4000, 8),
        (650, 1335, 5),
    ] {
        out.push(drawn::inverter(p, &format!("inv_{wn}_{wp}_{nf}"), wn, wp, nf).unwrap());
    }
    for (wn, wp) in [(300, 300), (600, 450), (1500, 1000)] {
        out.push(drawn::nand2(p, &format!("nand2_{wn}_{wp}"), wn, wp).unwrap());
    }
    out
}

fn write(lib: &Library, path: &Path) {
    let units = Units {
        user_per_dbu: 1e-3,
        meters_per_dbu: 1e-9,
    };
    std::fs::write(path, gds::write(lib, units).unwrap()).unwrap();
}

#[test]
#[ignore = "needs the installed PDK and klayout"]
fn drawn_gates_pass_drc_and_lvs() {
    let root = PathBuf::from(std::env::var("RUSTSRAM_PDK_ROOT").expect("RUSTSRAM_PDK_ROOT"));
    let tech =
        Tech::load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tech/ihp-sg13g2.toml"))
            .unwrap();
    let p = Painter::new(&tech).unwrap();
    let cells = variants(&p);
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("drawn_devices");
    std::fs::create_dir_all(&dir).unwrap();

    // DRC: every variant placed in one top cell, 6 um apart.
    let mut lib = Library::new("drawn");
    let mut top = Cell::new("drawn_top");
    let mut x = 0;
    for c in &cells {
        let id = lib.add(c.cell.clone());
        top.place(id, Trans::shift(x, 0));
        let w = c
            .cell
            .shapes
            .iter()
            .filter_map(|s| match s.geometry {
                rustsram_cells::Geometry::Rect(r) => Some(r.x1),
                _ => None,
            })
            .max()
            .unwrap();
        x += w + 6000;
    }
    lib.add(top);
    let gds_path = dir.join("drawn_top.gds");
    write(&lib, &gds_path);
    let mut failures = Vec::new();
    for name in ["main", "maximal"] {
        let r = deck::run_drc(
            &tech,
            &root,
            name,
            &gds_path,
            "drawn_top",
            &dir.join(name),
            4,
        )
        .unwrap();
        let bad: Vec<_> = r.macro_violations(&tech).collect();
        println!(
            "DRC {name}: {} categories, violations {:?}",
            r.categories, bad
        );
        if !bad.is_empty() {
            failures.push(format!("DRC {name}: {bad:?} ({})", r.report.display()));
        }
    }

    // Controls: the same gates drawn with a gate end cap and a Metal1 space 20 nm short
    // must fail those rules, so the decks see the drawn layers.
    let mut short = tech.clone();
    short.devices.as_mut().unwrap().end_cap -= 20;
    short.routing[0].space -= 20;
    let ps = Painter::new(&short).unwrap();
    let mut control = Library::new("drawn");
    let mut ctop = Cell::new("control_top");
    let a = control.add(
        drawn::inverter(&ps, "inv_short", 500, 1000, 3)
            .unwrap()
            .cell,
    );
    let b = control.add(drawn::nand2(&ps, "nand2_short", 600, 450).unwrap().cell);
    ctop.place(a, Trans::shift(0, 0));
    ctop.place(b, Trans::shift(20_000, 0));
    control.add(ctop);
    let cgds = dir.join("control_top.gds");
    write(&control, &cgds);
    // Gat.c is in the maximal deck only.
    for (name, rule) in [("main", "M1.b"), ("maximal", "Gat.c")] {
        let r = deck::run_drc(
            &tech,
            &root,
            name,
            &cgds,
            "control_top",
            &dir.join(format!("control_{name}")),
            4,
        )
        .unwrap();
        println!("DRC control {name}: {:?}", r.violations);
        if !r.violations.contains_key(rule) {
            failures.push(format!(
                "control: {rule} not reported ({})",
                r.report.display()
            ));
        }
    }

    // LVS: each cell alone against its netlist.
    for c in &cells {
        let mut one = Library::new("drawn");
        one.add(c.cell.clone());
        let d = dir.join(&c.cell.name);
        std::fs::create_dir_all(&d).unwrap();
        let g = d.join("cell.gds");
        let n = d.join("cell.cdl");
        write(&one, &g);
        std::fs::write(&n, &c.netlist).unwrap();
        let r = deck::run_lvs(&tech, &root, &g, &c.cell.name, &n, &d.join("lvs"), 2).unwrap();
        println!(
            "LVS {}: {}",
            c.cell.name,
            if r.matched { "match" } else { "MISMATCH" }
        );
        if !r.matched {
            failures.push(format!("LVS {}: {}", c.cell.name, r.log.display()));
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}
