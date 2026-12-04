// SPDX-License-Identifier: Apache-2.0
//! Prints the pins of the gates of an SRAM whose instance name starts with one of the
//! given prefixes: `dump_gates <tech.toml> <spec.toml> <prefix>...`.
use rustsram_gen::sram::{SramOptions, build};
use rustsram_spec::MemorySpec;
use rustsram_tech::Tech;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let tech = Tech::load(std::path::Path::new(&args[1])).unwrap();
    let spec = MemorySpec::from_file(std::path::Path::new(&args[2])).unwrap();
    let sram = build(&spec, &tech, SramOptions::default()).unwrap();
    let d = &sram.design;
    for prefix in &args[3..] {
        let mut shown = 0;
        for inst in d
            .insts
            .iter()
            .filter(|i| i.name.starts_with(prefix.as_str()))
        {
            if shown < 3 {
                let pins: Vec<String> = inst
                    .pins
                    .iter()
                    .map(|(p, n)| format!("{p}={}", d.nets[n.0 as usize]))
                    .collect();
                println!("{} {} {}", inst.name, inst.cell, pins.join(" "));
            }
            shown += 1;
        }
        println!("  ({shown} instances with prefix {prefix})");
    }
}
