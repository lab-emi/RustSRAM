// SPDX-License-Identifier: Apache-2.0
//! Places and routes a register file on the layers the options start with, without adding
//! layers, and prints the outline or the first error. A development aid for porting a
//! technology description.
//!
//! `cargo run -p rustsram-gen --example try_route -- <spec.toml> <tech.toml> <pdk root>`

use std::path::Path;

use rustsram_cells::LeafLibrary;
use rustsram_gen::physical::{PhysicalOptions, implement};
use rustsram_gen::regfile::{RegfileOptions, build};
use rustsram_spec::MemorySpec;
use rustsram_tech::Tech;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    let spec = MemorySpec::from_file(Path::new(&args[1]))?;
    let tech = Tech::load(Path::new(&args[2]))?;
    let cells = LeafLibrary::load_stdcells(&tech, Path::new(&args[3]))?;
    let rf = build(&spec, &tech, RegfileOptions::default())?;
    let options = PhysicalOptions {
        max_layers: 3,
        ..PhysicalOptions::default()
    };
    match implement(rf, &tech, &cells, &options) {
        Ok(m) => println!(
            "{}: {} x {} um, {} cells, {} nets in {} rounds on {} layers",
            m.name,
            tech.um(m.floorplan.width),
            tech.um(m.floorplan.height),
            m.design.insts.len(),
            m.stats.nets,
            m.stats.iterations,
            m.stats.layers
        ),
        Err(e) => println!("{}: {e}", spec.name),
    }
    Ok(())
}
