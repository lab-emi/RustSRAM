// SPDX-License-Identifier: Apache-2.0
//! Builds an array from the PDK's two-port bitcell kit as the technology description
//! describes it, with stubs on its bitlines and word lines, and runs the PDK's DRC decks
//! and LVS on it, each LVS control included. This is the question of phase 0 again, for
//! phase 1C: may the two-port kit be reused in arrays the PDK did not ship?
//!
//! `cargo run -p rustsram-verify --example kit_array_2p -- <pdk root> <out dir> <row blocks> <column blocks>`
//!
//! Controls (each must be rejected by LVS): the two word lines of one cell swapped in the
//! netlist; the two ports of one cell swapped on its true bitline; one edge cell left out.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use rustsram_cells::gds;
use rustsram_cells::layout::{Cell, Library};
use rustsram_tech::Tech;
use rustsram_tech::geom::{Orient, Point, Rect, Trans};
use rustsram_verify::deck;

/// Which defect a netlist carries.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Control {
    None,
    WordLinesSwapped,
    PortsSwapped,
    EdgeMissing,
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let pdk_root = PathBuf::from(&args[1]);
    let out = PathBuf::from(&args[2]);
    let row_blocks: u32 = args[3].parse().unwrap();
    let col_blocks: u32 = args[4].parse().unwrap();
    let tech =
        Tech::load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tech/ihp-sg13g2.toml"))
            .unwrap();
    let kit = tech
        .bitcell_kit_2p
        .as_ref()
        .expect("the description has a two-port kit");
    let (rows, cols) = (row_blocks * kit.block_rows, col_blocks * kit.block_columns);
    let g = kit.geometry(rows, cols).unwrap();
    std::fs::create_dir_all(&out).unwrap();
    let (source, units) = gds::read_file(&pdk_root.join(&kit.gds), 256 << 20).unwrap();
    let mut lib = Library::new("kit_array_2p");
    let block = lib.import(&source, &kit.block).unwrap();
    let edge = lib.import(&source, &kit.edge).unwrap();
    let power = lib.import(&source, &kit.power).unwrap();
    let name = format!("kit_array_2p_{rows}x{cols}");
    let mut top = Cell::new(name.clone());
    let [px, py] = kit.block_pitch;
    let width = px * i64::from(col_blocks);
    for j in 0..i64::from(row_blocks) {
        let y = py * j;
        for i in 0..i64::from(col_blocks) {
            top.place(block, Trans::new(Orient::N, px * i, y));
        }
        top.place(edge, Trans::new(Orient::N, 0, y));
        top.place(edge, Trans::new(Orient::FN, width, y));
        for k in 0..i64::from(col_blocks / kit.power_blocks) {
            top.place(
                power,
                Trans::new(Orient::N, px * i64::from(kit.power_blocks) * k, y),
            );
        }
    }
    let layer = |name: &str| tech.layers[name].clone();
    let (bl_layer, wl_layer, strap_layer) = (
        layer(&kit.bitline_layer),
        layer(&kit.wordline_layer),
        layer(&kit.strap_layer),
    );
    let port_name = ["A", "B"];
    // Bitline stubs below the array, each with a pin at its lower end. The stubs of the
    // two ports end at different heights, so that their pins do not sit side by side.
    for (p, lines) in g.ports.iter().enumerate() {
        let stub = 1200 + 600 * p as i64;
        for (c, pair) in lines.bitlines.iter().enumerate() {
            for (side, cx) in ["BLT", "BLC"].iter().zip(pair) {
                top.rect(
                    bl_layer.drawing,
                    Rect::new(
                        cx - 100,
                        g.bitline_end - stub,
                        cx + 100,
                        g.bitline_end + 200,
                    ),
                );
                top.rect(
                    bl_layer.pin.unwrap(),
                    Rect::new(
                        cx - 100,
                        g.bitline_end - stub,
                        cx + 100,
                        g.bitline_end - stub + 200,
                    ),
                );
                top.label(
                    bl_layer.text.unwrap(),
                    format!("{}_{side}[{c}]", port_name[p]),
                    Point::new(*cx, g.bitline_end - stub + 100),
                );
            }
        }
    }
    // Word-line stubs left of the array.
    for (p, lines) in g.ports.iter().enumerate() {
        for (r, cy) in lines.wordlines.iter().enumerate() {
            let x0 = g.wordline_end - 1200;
            top.rect(
                wl_layer.drawing,
                Rect::new(x0, cy - 100, g.wordline_end + 200, cy + 100),
            );
            top.rect(
                wl_layer.pin.unwrap(),
                Rect::new(x0, cy - 100, x0 + 200, cy + 100),
            );
            top.label(
                wl_layer.text.unwrap(),
                format!("{}_WL[{r}]", port_name[p]),
                Point::new(x0 + 100, *cy),
            );
        }
    }
    // Supply pins on the straps of the first row of blocks.
    for strap in &g.straps {
        let net = if strap.ground {
            &tech.stdcells.ground
        } else {
            &tech.stdcells.power
        };
        top.rect(
            strap_layer.pin.unwrap(),
            Rect::new(strap.x0, 0, strap.x1, 1000),
        );
        top.label(
            strap_layer.text.unwrap(),
            net.clone(),
            Point::new((strap.x0 + strap.x1) / 2, 500),
        );
    }
    lib.add(top);
    let gds_path = out.join(format!("{name}.gds"));
    std::fs::write(&gds_path, gds::write(&lib, units).unwrap()).unwrap();
    println!("{name}: {rows} x {cols} bits, {}", gds_path.display());

    // The netlist: one cell of the kit per bit, its marker resistors chained along the
    // bitlines and the word lines, and the kit's edge devices at both ends of every row.
    let (power_net, ground_net) = (&tech.stdcells.power, &tech.stdcells.ground);
    let netlist = |control: Control| -> String {
        let mut s = String::new();
        writeln!(s, "* Two-port bitcell-kit array {rows} x {cols}; kit devices as in the PDK's memory netlists (Apache-2.0, IHP PDK Authors).").unwrap();
        s.push_str(kit.cell_netlist.trim_start());
        s.push('\n');
        s.push_str(kit.edge_netlist.trim_start());
        s.push('\n');
        let mut ports: Vec<String> = Vec::new();
        for p in port_name {
            for c in 0..cols {
                ports.push(format!("{p}_BLT[{c}]"));
                ports.push(format!("{p}_BLC[{c}]"));
            }
        }
        for p in port_name {
            for r in 0..rows {
                ports.push(format!("{p}_WL[{r}]"));
            }
        }
        ports.push(power_net.clone());
        ports.push(ground_net.clone());
        writeln!(s, ".SUBCKT {name} {}", ports.join(" ")).unwrap();
        let bl = |p: &str, kind: &str, c: u32, k: u32| {
            if k == 0 {
                format!("{p}_{kind}[{c}]")
            } else {
                format!("{}_{}_{c}_{k}", p.to_lowercase(), kind.to_lowercase())
            }
        };
        let wl = |p: &str, r: u32, k: u32| {
            if k == 0 {
                format!("{p}_WL[{r}]")
            } else {
                format!("{}_wl_{r}_{k}", p.to_lowercase())
            }
        };
        for c in 0..cols {
            for r in 0..rows {
                // An odd row is mirrored top to bottom; columns are mirrored only if the
                // kit says so.
                let (bottom, upper) = if r % 2 == 1 { (r + 1, r) } else { (r, r + 1) };
                let (left, right) = if kit.mirror_columns && c % 2 == 1 {
                    (c + 1, c)
                } else {
                    (c, c + 1)
                };
                let defect = control != Control::None && r == 1 && c == 1;
                let (wa, wb) = if defect && control == Control::WordLinesSwapped {
                    ("B", "A")
                } else {
                    ("A", "B")
                };
                let (ta, tb) = if defect && control == Control::PortsSwapped {
                    ("B", "A")
                } else {
                    ("A", "B")
                };
                // Pins: A_BLC_BOT A_BLC_TOP A_BLT_BOT A_BLT_TOP A_LWL A_RWL, the same for
                // B, then the supplies.
                writeln!(
                    s,
                    "Xbit_{r}_{c} {} {} {} {} {} {} {} {} {} {} {} {} {power_net} {ground_net} {}",
                    bl("A", "BLC", c, bottom),
                    bl("A", "BLC", c, upper),
                    bl(ta, "BLT", c, bottom),
                    bl(ta, "BLT", c, upper),
                    wl(wa, r, left),
                    wl(wa, r, right),
                    bl("B", "BLC", c, bottom),
                    bl("B", "BLC", c, upper),
                    bl(tb, "BLT", c, bottom),
                    bl(tb, "BLT", c, upper),
                    wl(wb, r, left),
                    wl(wb, r, right),
                    kit.cell_subckt
                )
                .unwrap();
            }
        }
        for r in 0..rows {
            if !(control == Control::EdgeMissing && r == 1) {
                writeln!(
                    s,
                    "Xedge_l_{r} {} {} {power_net} {ground_net} {}",
                    wl("A", r, 0),
                    wl("B", r, 0),
                    kit.edge_subckt
                )
                .unwrap();
            }
            writeln!(
                s,
                "Xedge_r_{r} {} {} {power_net} {ground_net} {}",
                wl("A", r, cols),
                wl("B", r, cols),
                kit.edge_subckt
            )
            .unwrap();
        }
        writeln!(s, ".ENDS").unwrap();
        s
    };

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
    for (label, control) in [
        ("lvs", Control::None),
        ("control_word_lines_swapped", Control::WordLinesSwapped),
        ("control_ports_swapped", Control::PortsSwapped),
        ("control_edge_missing", Control::EdgeMissing),
    ] {
        let cdl = out.join(format!("{name}.{label}.cdl"));
        std::fs::write(&cdl, netlist(control)).unwrap();
        match deck::run_lvs(
            &tech,
            &pdk_root,
            &gds_path,
            &name,
            &cdl,
            &out.join(label),
            4,
        ) {
            Ok(report) => println!(
                "  {label}: matched = {}; {:.1} s; {}",
                report.matched,
                report.wall_s,
                report.log.display()
            ),
            Err(e) => println!("  {label}: {e}"),
        }
    }
}
