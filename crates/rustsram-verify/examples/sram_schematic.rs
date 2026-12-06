// SPDX-License-Identifier: Apache-2.0
//! Simulates the schematic of a generated SRAM with the PDK's device models, before any
//! layout exists: standard cells from the PDK's SPICE library, the bitcell array from the
//! kit's netlist, and estimated wire capacitance on bitlines and word lines. A design
//! experiment, not a gate: the gates simulate the netlist extracted from the layout.
//!
//! `cargo run -p rustsram-verify --example sram_schematic -- <pdk root> <out dir> <words>
//! <width> <mux> <period ps> <corners, comma separated> [cycles] [extra spec lines]`

use std::fs;
use std::path::{Path, PathBuf};

use rustsram_gen::sram::{self, SramOptions};
use rustsram_spec::MemorySpec;
use rustsram_tech::Tech;
use rustsram_verify::circuit::{self, Timeline};
use rustsram_verify::extract::PostLayout;
use rustsram_verify::raw::Waveforms;
use rustsram_verify::tools::{self, Limits};
use rustsram_views::spice::{self, KitView};
use rustsram_views::verilog;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let pdk_root = PathBuf::from(&args[1]);
    let out = PathBuf::from(&args[2]);
    let (words, width, mux): (u32, u32, u32) = (
        args[3].parse().unwrap(),
        args[4].parse().unwrap(),
        args[5].parse().unwrap(),
    );
    let period_ps: f64 = args[6].parse().unwrap();
    let corners: Vec<&str> = args[7].split(',').collect();
    let cycles: u32 = args.get(8).map_or(12, |c| c.parse().unwrap());
    let extra = args
        .get(9)
        .cloned()
        .unwrap_or_default()
        .replace("\\n", "\n");
    let tech =
        Tech::load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tech/ihp-sg13g2.toml"))
            .unwrap();
    let name = format!("sram_{words}x{width}_mux{mux}");
    let spec = MemorySpec::from_toml(&format!(
        "name = \"{name}\"\nproduct = \"sram\"\npdk = \"ihp-sg13g2\"\nwords = {words}\nwidth = {width}\nports = \"1rw\"\ncolumn_mux = {mux}\n{extra}"
    ))
    .unwrap();
    let mut options = SramOptions::default();
    if let Ok(v) = std::env::var("SRAM_GUARD") {
        options.precharge_guard_cells = v.parse().unwrap();
    }
    let sram = sram::build(&spec, &tech, options).unwrap();
    let kit = tech.bitcell_kit.as_ref().unwrap();
    fs::create_dir_all(&out).unwrap();
    let (power, ground) = (tech.stdcells.power.as_str(), tech.stdcells.ground.as_str());
    let array = spice::kit_array(
        kit,
        &sram.array_cell(),
        sram.rows,
        sram.array_columns(),
        power,
        ground,
        KitView::Schematic {
            bitline_f: 0.3e-15,
            wordline_f: 0.5e-15,
        },
    );
    let library = fs::read_to_string(pdk_root.join(&tech.stdcells.spice)).unwrap();
    let netlist = spice::standalone_with(
        &sram.design,
        &library,
        power,
        ground,
        &tech.stdcells.tied,
        &format!("{name}: schematic"),
        &array,
    )
    .unwrap();
    let dut = out.join(format!("{name}.spice"));
    fs::write(&dut, &netlist).unwrap();
    let devices = netlist
        .lines()
        .filter(|l| l.starts_with(['X', 'M']))
        .count();
    println!(
        "{name}: {} rows x {} columns, {} cells, netlist {}",
        sram.rows,
        sram.array_columns(),
        sram.design.insts.len(),
        dut.display()
    );

    // Stimulus: the model's vectors on a few words.
    let focus = verilog::focus_words(&spec);
    let vectors = circuit::vectors(
        &spec,
        &sram.design,
        &out.join("vectors"),
        cycles,
        1,
        Some(&focus),
    )
    .unwrap();
    // The schematic stands in for an extracted netlist: same pins, hierarchical body.
    // The supplies are global nodes of the schematic.
    let pins: Vec<(String, String)> = sram
        .design
        .ports
        .iter()
        .enumerate()
        .map(|(i, p)| (p.name.clone(), format!("p{i}")))
        .collect();
    let post = PostLayout {
        name: name.clone(),
        pins,
        lines: Vec::new(),
        devices,
        capacitors: 0,
        capacitance_f: 0.0,
        resistors: 0,
        nodes: Default::default(),
    };
    let timeline = Timeline {
        period: period_ps * 1e-12,
        slew: tech.simulation.input_slew_ps * 1e-12,
        sample_fraction: Timeline::BEFORE_NEXT_EDGE,
        lead: Timeline::POWER_UP_PERIODS * period_ps * 1e-12,
    };
    let probes: Vec<String> = [
        "n_run",
        "n_pre",
        "n_wlen_b",
        "n_wl0",
        "n_blt0",
        "n_blc0",
        "n_rstb",
        "n_finished",
        "n_q0",
        "n_hold_b",
        "n_drive_b",
    ]
    .iter()
    .map(|n| format!("v(xdut.{n})"))
    .collect();
    let all = circuit::points(&tech, 0);
    std::thread::scope(|scope| {
        for corner in &corners {
            let point = all
                .iter()
                .find(|p| p.label == *corner)
                .unwrap_or_else(|| panic!("no corner {corner}"))
                .clone();
            let (tech, pdk_root, post, sram, vectors, dut, out, probes) = (
                &tech, &pdk_root, &post, &sram, &vectors, &dut, &out, &probes,
            );
            scope.spawn(move || {
                let dir = out.join(&point.label);
                fs::create_dir_all(&dir).unwrap();
                let deck = circuit::deck(tech, pdk_root, post, &sram.design, vectors, &point, timeline, &dut.display().to_string(), &[], None).unwrap();
                // Keep a few internal nodes for inspection.
                let deck = deck.replacen(".save", &format!(".save {}", probes.join(" ")), 1);
                fs::write(dir.join("tb.spice"), deck).unwrap();
                let limits = Limits { timeout_s: 6 * 3600, memory_mib: 8 * 1024, ..Limits::DECK };
                match tools::run(&tech.simulation.tool, &["-b".into(), "tb.spice".into()], &dir, &dir.join("tb.log"), limits) {
                    Ok(run) => {
                        let waves = Waveforms::read(&dir.join("tb.raw")).unwrap();
                        match circuit::judge(&waves, post, tech, vectors, point.corner.vdd, timeline, &point.label, &[]) {
                            Ok(o) => println!(
                                "{}: {} of {} samples wrong {:?}; clock to data {:?} ns; average power {:.1} uW; {:.0} s",
                                o.label,
                                o.mismatches,
                                o.checks,
                                o.first_mismatches,
                                o.clock_to_data_s.map(|t| (t * 1e12).round() / 1e3),
                                o.average_power_w * 1e6,
                                run.wall_s
                            ),
                            Err(e) => println!("{}: {e}", point.label),
                        }
                    }
                    Err(e) => println!("{}: {e}", point.label),
                }
            });
        }
    });
}
