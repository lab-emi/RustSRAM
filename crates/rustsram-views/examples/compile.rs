// SPDX-License-Identifier: Apache-2.0
//! Compiles one specification into a directory of views, without a workspace. A development
//! aid; `rustsram compile` is the supported entry point.

use std::path::Path;
use std::time::Instant;

use rustsram_cells::LeafLibrary;
use rustsram_gen::physical::{PhysicalOptions, implement};
use rustsram_gen::regfile::{RegfileOptions, build};
use rustsram_spec::MemorySpec;
use rustsram_tech::Tech;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() != 5 {
        return Err("usage: compile <spec.toml> <tech.toml> <pdk root> <out dir>".into());
    }
    let spec = MemorySpec::from_file(Path::new(&args[1]))?;
    let tech = Tech::load(Path::new(&args[2]))?;
    let pdk = Path::new(&args[3]);
    let out = Path::new(&args[4]);
    std::fs::create_dir_all(out)?;
    let cells = LeafLibrary::load_stdcells(&tech, pdk)?;
    let start = Instant::now();
    let rf = build(&spec, &tech, RegfileOptions::default())?;
    let m = implement(rf, &tech, &cells, &PhysicalOptions::default())?;
    let views = rustsram_views::build(&spec, &m, &tech, &cells, pdk)?;
    let names = rustsram_views::file_names(&m.name);
    for (key, bytes) in &views {
        std::fs::write(out.join(&names[key]), bytes)?;
    }
    // The same memory as flip-flop RTL, for area comparisons with synthesis.
    std::fs::write(
        out.join(format!("{}.rtl.v", m.name)),
        rustsram_views::verilog::rtl(&spec, &m.design, &m.name),
    )?;
    println!(
        "{}: {} x {} um, {} cells ({} fillers), {} nets routed in {} rounds, {} nodes, {} cuts, {} expansions, {:.2} s",
        m.name,
        tech.um(m.floorplan.width),
        tech.um(m.floorplan.height),
        m.design.insts.len(),
        m.floorplan.fillers,
        m.stats.nets,
        m.stats.iterations,
        m.stats.nodes,
        m.stats.vias,
        m.stats.expansions,
        start.elapsed().as_secs_f64()
    );
    Ok(())
}
