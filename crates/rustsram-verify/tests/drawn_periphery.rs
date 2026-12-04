// SPDX-License-Identifier: Apache-2.0
//! The drawn periphery cells (`rustsram_cells::periphery`) against the PDK's decks: each
//! cell alone, and each in rows with the library's own cells on both sides and a mirrored
//! row above, must be clean in the main and maximal DRC decks; each cell must match its
//! netlist in LVS.
//!
//! `RUSTSRAM_PDK_ROOT=<pdk> cargo test -p rustsram-verify --test drawn_periphery -- --ignored --nocapture`.

use std::path::{Path, PathBuf};

use rustsram_cells::gds::{self, Units};
use rustsram_cells::periphery::{self, PeripheryCell};
use rustsram_cells::{Cell, LeafLibrary, Library};
use rustsram_tech::{Orient, Tech, Trans};
use rustsram_verify::deck;

fn write(lib: &Library, path: &Path) {
    let units = Units {
        user_per_dbu: 1e-3,
        meters_per_dbu: 1e-9,
    };
    std::fs::write(path, gds::write(lib, units).unwrap()).unwrap();
}

#[test]
#[ignore = "needs the installed PDK and klayout"]
fn drawn_periphery_passes_drc_and_lvs() {
    let root = PathBuf::from(std::env::var("RUSTSRAM_PDK_ROOT").expect("RUSTSRAM_PDK_ROOT"));
    let tech =
        Tech::load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tech/ihp-sg13g2.toml"))
            .unwrap();
    let std = LeafLibrary::load_stdcells(&tech, &root).unwrap();
    let mut cells: Vec<PeripheryCell> = periphery::all(&tech, 4).unwrap();
    let p = rustsram_cells::draw::Painter::new(&tech).unwrap();
    cells.push(periphery::rs_rep(&p, &tech, 8).unwrap());
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("drawn_periphery");
    std::fs::create_dir_all(&dir).unwrap();
    let h = tech.stdcells.row_height;

    // DRC: each cell alone, and in two rows between inverters of the library (the upper
    // row mirrored, sharing the supply rail).
    let mut lib = Library::new("drawn");
    let inv = lib.import(&std.layout, "sg13g2_inv_1").unwrap();
    let inv_w = 1440;
    let mut top = Cell::new("periphery_top");
    let mut y = 0;
    for c in &cells {
        let w = c.lef.width;
        let id = lib.add(c.cell.clone());
        // Alone, left.
        top.place(id, Trans::shift(0, y));
        // In rows, right.
        let x0 = w + 6000;
        for (row, orient, dy) in [(0, Orient::N, 0), (1, Orient::FS, 2 * h)] {
            let _ = row;
            let t = |x| Trans::new(orient, x, y + dy);
            top.place(inv, t(x0));
            top.place(id, t(x0 + inv_w));
            top.place(inv, t(x0 + inv_w + w));
        }
        y += 3 * h + 4000;
    }
    lib.add(top);
    let gds_path = dir.join("periphery_top.gds");
    write(&lib, &gds_path);
    let mut failures = Vec::new();
    for name in ["main", "maximal"] {
        let r = deck::run_drc(
            &tech,
            &root,
            name,
            &gds_path,
            "periphery_top",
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
            "LVS {}: {} ({} x {} um, {} pins)",
            c.cell.name,
            if r.matched { "match" } else { "MISMATCH" },
            c.lef.width as f64 / 1000.0,
            c.lef.height as f64 / 1000.0,
            c.lef.pins.len()
        );
        if !r.matched {
            failures.push(format!("LVS {}: {}", c.cell.name, r.log.display()));
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}
