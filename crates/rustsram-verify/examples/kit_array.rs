// SPDX-License-Identifier: Apache-2.0
//! Builds a bitcell array from the PDK's bitcell kit, with stubs on its bitlines and word
//! lines, and runs the PDK's DRC decks and LVS on it. This answers the question of phase 0:
//! may the kit be reused in arrays the PDK did not ship?
//!
//! `cargo run -p rustsram-verify --example kit_array -- <pdk root> <out dir> <row blocks> <column blocks>`

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use rustsram_cells::gds;
use rustsram_cells::layout::{Cell, Library};
use rustsram_tech::Tech;
use rustsram_tech::geom::{Orient, Point, Rect, Trans};
use rustsram_verify::deck;

const KIT_GDS: &str = "libs.ref/sg13g2_sram/gds/RM_IHPSG13_1P_64x64_c2_bm_bist.gds";
const BLOCK: &str = "RM_IHPSG13_1P_BITKIT_16x2_SRAM";
const EDGE: &str = "RM_IHPSG13_1P_BITKIT_16x2_EDGE_LR";
const POWER: &str = "RM_IHPSG13_1P_BITKIT_16x2_POWER_ramblk";
/// Pitch of the two-column, sixteen-row block.
const PITCH: (i64, i64) = (5620, 18140);
const ROW: i64 = 1070;
/// Bitline centres inside a block, as (name, column in the block, x).
const BITLINES: [(&str, u32, i64); 4] = [
    ("BLT", 0, 905),
    ("BLC", 0, 1905),
    ("BLC", 1, 3715),
    ("BLT", 1, 4715),
];
/// Bottom end of the kit's Metal2 lines, relative to the block.
const M2_END: i64 = -1410;
/// Left end of the word-line Metal3 in the edge cell.
const WL_END: i64 = -1505;
/// Metal4 straps of the power block: (net, x0, x1).
const STRAPS: [(&str, i64, i64); 2] = [("VSS", 160, 2970), ("VDD", 5780, 8590)];

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let pdk_root = PathBuf::from(&args[1]);
    let out = PathBuf::from(&args[2]);
    let row_blocks: i64 = args[3].parse().unwrap();
    let col_blocks: i64 = args[4].parse().unwrap();
    assert!(
        col_blocks % 2 == 0,
        "the power block spans two column blocks"
    );
    let tech =
        Tech::load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tech/ihp-sg13g2.toml"))
            .unwrap();
    std::fs::create_dir_all(&out).unwrap();
    let (kit, units) = gds::read_file(&pdk_root.join(KIT_GDS), 256 << 20).unwrap();
    let mut lib = Library::new("kit_array");
    let block = lib.import(&kit, BLOCK).unwrap();
    let edge = lib.import(&kit, EDGE).unwrap();
    let power = lib.import(&kit, POWER).unwrap();
    let name = format!("kit_array_{}x{}", row_blocks * 16, col_blocks * 2);
    let mut top = Cell::new(name.clone());
    let width = PITCH.0 * col_blocks;
    for j in 0..row_blocks {
        let y = PITCH.1 * j;
        for i in 0..col_blocks {
            top.place(block, Trans::new(Orient::N, PITCH.0 * i, y));
        }
        top.place(edge, Trans::new(Orient::N, 0, y));
        top.place(edge, Trans::new(Orient::FN, width, y));
        for k in 0..col_blocks / 2 {
            top.place(power, Trans::new(Orient::N, 2 * PITCH.0 * k, y));
        }
    }
    let layer = |name: &str| tech.layers[name].clone();
    let (m2, m3, m4) = (layer("Metal2"), layer("Metal3"), layer("Metal4"));
    // Bitline stubs below the array, each with a pin at its lower end.
    let stub = 1200;
    for i in 0..col_blocks {
        for (kind, col, x) in BITLINES {
            let cx = PITCH.0 * i + x;
            let column = 2 * i as u32 + col;
            top.rect(
                m2.drawing,
                Rect::new(cx - 100, M2_END - stub, cx + 100, M2_END + 200),
            );
            top.rect(
                m2.pin.unwrap(),
                Rect::new(cx - 100, M2_END - stub, cx + 100, M2_END - stub + 200),
            );
            top.label(
                m2.text.unwrap(),
                format!("{kind}[{column}]"),
                Point::new(cx, M2_END - stub + 100),
            );
        }
    }
    // Word-line stubs left of the array.
    for r in 0..row_blocks * 16 {
        let cy = PITCH.1 * (r / 16) + ROW * (r % 16);
        let x0 = WL_END - 1200;
        top.rect(m3.drawing, Rect::new(x0, cy - 100, WL_END + 200, cy + 100));
        top.rect(m3.pin.unwrap(), Rect::new(x0, cy - 100, x0 + 200, cy + 100));
        top.label(
            m3.text.unwrap(),
            format!("WL[{r}]"),
            Point::new(x0 + 100, cy),
        );
    }
    // Power pins on the Metal4 straps of the first row of blocks.
    for k in 0..col_blocks / 2 {
        for (net, x0, x1) in STRAPS {
            let (x0, x1) = (2 * PITCH.0 * k + x0, 2 * PITCH.0 * k + x1);
            top.rect(m4.pin.unwrap(), Rect::new(x0, 0, x1, 1000));
            top.label(m4.text.unwrap(), net, Point::new((x0 + x1) / 2, 500));
        }
    }
    lib.add(top);
    let gds_path = out.join(format!("{name}.gds"));
    std::fs::write(&gds_path, gds::write(&lib, units).unwrap()).unwrap();

    // The netlist: one six-transistor cell per bit with the kit's three marker resistors,
    // chained along bitlines and word lines, and two dummy transistors per row end.
    let (rows, cols) = (row_blocks * 16, col_blocks * 2);
    let mut s = String::new();
    writeln!(s, "* Bitcell-kit array {rows} x {cols}; kit devices as in the PDK's memory netlists (Apache-2.0, IHP PDK Authors).").unwrap();
    writeln!(
        s,
        ".SUBCKT kit_bitcell BLC_BOT BLC_TOP BLT_BOT BLT_TOP LWL RWL VDD VSS"
    )
    .unwrap();
    writeln!(
        s,
        "MN0 NC NT VSS VSS sg13_lv_nmos m=1 w=300.0n l=130.00n ng=1"
    )
    .unwrap();
    writeln!(
        s,
        "MN1 NT NC VSS VSS sg13_lv_nmos m=1 w=300.0n l=130.00n ng=1"
    )
    .unwrap();
    writeln!(
        s,
        "MN3 NC RWL BLC_TOP VSS sg13_lv_nmos m=1 w=300.0n l=130.00n ng=1"
    )
    .unwrap();
    writeln!(
        s,
        "MN2 BLT_BOT LWL NT VSS sg13_lv_nmos m=1 w=300.0n l=130.00n ng=1"
    )
    .unwrap();
    writeln!(
        s,
        "MP1 NT NC VDD VDD sg13_lv_pmos m=1 w=150.00n l=130.00n ng=1"
    )
    .unwrap();
    writeln!(
        s,
        "MP0 NC NT VDD VDD sg13_lv_pmos m=1 w=150.00n l=130.00n ng=1"
    )
    .unwrap();
    writeln!(s, "R1 BLC_BOT BLC_TOP 0.264 res_metal2 w=2e-07 l=6e-07").unwrap();
    writeln!(s, "R0 BLT_BOT BLT_TOP 0.264 res_metal2 w=2e-07 l=6e-07").unwrap();
    writeln!(s, "R2 RWL LWL 0.264 res_metal3 w=2e-07 l=6e-07").unwrap();
    writeln!(s, ".ENDS\n").unwrap();
    writeln!(s, ".SUBCKT kit_edge LWL VDD VSS").unwrap();
    writeln!(
        s,
        "MN1 VSS LWL VSS VSS sg13_lv_nmos m=1 w=300.0n l=130.00n ng=1"
    )
    .unwrap();
    writeln!(
        s,
        "MN0 VSS FLOAT VSS VSS sg13_lv_nmos m=1 w=300.0n l=130.00n ng=1"
    )
    .unwrap();
    writeln!(s, ".ENDS\n").unwrap();
    let mut ports: Vec<String> = Vec::new();
    for c in 0..cols {
        ports.push(format!("BLT[{c}]"));
        ports.push(format!("BLC[{c}]"));
    }
    for r in 0..rows {
        ports.push(format!("WL[{r}]"));
    }
    ports.push("VDD".into());
    ports.push("VSS".into());
    writeln!(s, ".SUBCKT {name} {}", ports.join(" ")).unwrap();
    let bl = |kind: &str, c: i64, k: i64| {
        if k == 0 {
            format!("{kind}[{c}]")
        } else {
            format!("{}_{c}_{k}", kind.to_lowercase())
        }
    };
    let wl = |r: i64, k: i64| {
        if k == 0 {
            format!("WL[{r}]")
        } else {
            format!("wl_{r}_{k}")
        }
    };
    for c in 0..cols {
        for r in 0..rows {
            let (bot, topn) = if r % 2 == 1 { (r + 1, r) } else { (r, r + 1) };
            let (left, right) = if c % 2 == 1 { (c + 1, c) } else { (c, c + 1) };
            writeln!(
                s,
                "Xbit_{r}_{c} {} {} {} {} {} {} VDD VSS kit_bitcell",
                bl("BLC", c, bot),
                bl("BLC", c, topn),
                bl("BLT", c, bot),
                bl("BLT", c, topn),
                wl(r, left),
                wl(r, right)
            )
            .unwrap();
        }
    }
    for r in 0..rows {
        writeln!(s, "Xedge_l_{r} {} VDD VSS kit_edge", wl(r, 0)).unwrap();
        writeln!(s, "Xedge_r_{r} {} VDD VSS kit_edge", wl(r, cols)).unwrap();
    }
    writeln!(s, ".ENDS").unwrap();
    let cdl = out.join(format!("{name}.cdl"));
    std::fs::write(&cdl, s).unwrap();
    println!("{name}: {} x {} bits, {}", rows, cols, gds_path.display());

    for deck_name in deck::drc_decks(&tech) {
        match deck::run_drc(
            &tech,
            &pdk_root,
            &deck_name,
            &gds_path,
            &name,
            &out.join(format!("drc_{deck_name}")),
            4,
        ) {
            Ok(report) => {
                let chip: Vec<String> = report
                    .violations
                    .iter()
                    .filter(|(rule, _)| tech.checks.chip_level.contains_key(*rule))
                    .map(|(r, n)| format!("{r} x{n}"))
                    .collect();
                let own: Vec<String> = report
                    .macro_violations(&tech)
                    .map(|(r, n)| format!("{r} x{n}"))
                    .collect();
                println!(
                    "  drc {deck_name}: {} rules, {} violations [{}]; chip-level [{}]; {:.1} s",
                    report.categories,
                    own.len(),
                    own.join(", "),
                    chip.join(", "),
                    report.wall_s
                );
            }
            Err(e) => println!("  drc {deck_name}: {e}"),
        }
    }
    match deck::run_lvs(
        &tech,
        &pdk_root,
        &gds_path,
        &name,
        &cdl,
        &out.join("lvs"),
        4,
    ) {
        Ok(report) => println!(
            "  lvs: matched = {}; {:.1} s; {}",
            report.matched,
            report.wall_s,
            report.log.display()
        ),
        Err(e) => println!("  lvs: {e}"),
    }
}
