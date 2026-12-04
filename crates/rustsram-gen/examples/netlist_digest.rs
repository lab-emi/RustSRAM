// SPDX-License-Identifier: Apache-2.0
//! Prints the netlist of an SRAM in a canonical text form: one line per port, instance
//! (with its zone and pins) and array pin. For comparing two versions of the generator:
//! `netlist_digest <tech.toml> <spec.toml>... | shasum`.
use rustsram_gen::sram::{SramOptions, build};
use rustsram_spec::MemorySpec;
use rustsram_tech::Tech;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let tech = Tech::load(std::path::Path::new(&args[1])).unwrap();
    for path in &args[2..] {
        let spec = MemorySpec::from_file(std::path::Path::new(path)).unwrap();
        let sram = build(&spec, &tech, SramOptions::default()).unwrap();
        let d = &sram.design;
        println!(
            "design {} rows {} columns {} refs {}",
            d.name, sram.rows, sram.columns, sram.reference_columns
        );
        for p in &d.ports {
            println!(
                "port {} {:?} {:?} {} {:?}",
                p.name, p.dir, p.kind, d.nets[p.net.0 as usize], p.hint
            );
        }
        for i in &d.insts {
            let pins: Vec<String> = i
                .pins
                .iter()
                .map(|(p, n)| format!("{p}={}", d.nets[n.0 as usize]))
                .collect();
            println!("inst {} {} {:?} {}", i.name, i.cell, i.zone, pins.join(" "));
        }
        for b in &d.blocks {
            println!("block {} {} {:?}", b.name, b.cell, b.kind);
            for (pin, net) in &b.pins {
                println!("  {pin}={}", d.nets[net.0 as usize]);
            }
        }
    }
}
