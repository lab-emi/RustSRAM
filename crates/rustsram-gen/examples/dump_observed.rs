// SPDX-License-Identifier: Apache-2.0
//! Prints the nets a simulation of an SRAM watches: `dump_observed <tech.toml> <spec.toml>`.
use rustsram_gen::sram::{SramOptions, build, observed_nets, setup_races};
use rustsram_spec::MemorySpec;
use rustsram_tech::Tech;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let tech = Tech::load(std::path::Path::new(&args[1])).unwrap();
    let spec = MemorySpec::from_file(std::path::Path::new(&args[2])).unwrap();
    let sram = build(&spec, &tech, SramOptions::default()).unwrap();
    println!("observed: {}", observed_nets(&sram.design).join(" "));
    for race in setup_races(&sram.design) {
        println!(
            "race {}: {} settle nets, enables {:?}",
            race.input,
            race.settle.len(),
            race.enable.iter().take(4).collect::<Vec<_>>()
        );
    }
}
