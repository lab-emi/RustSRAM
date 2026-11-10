// SPDX-License-Identifier: Apache-2.0
//! Prints, for every cell pin of a placed register file, how many ways the router has to
//! reach it. A development aid.

use std::collections::BTreeMap;
use std::path::Path;

use rustsram_cells::LeafLibrary;
use rustsram_gen::access::PinLayerIndex;
use rustsram_gen::place::place;
use rustsram_gen::regfile::{RegfileOptions, build};
use rustsram_spec::MemorySpec;
use rustsram_tech::Tech;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    let spec = MemorySpec::from_file(Path::new(&args[1]))?;
    let tech = Tech::load(Path::new(&args[2]))?;
    let cells = LeafLibrary::load_stdcells(&tech, Path::new(&args[3]))?;
    let mut rf = build(&spec, &tech, RegfileOptions::default())?;
    let fp = place(&mut rf, &tech, &cells)?;
    let index = PinLayerIndex::build(&rf.design, &tech, &cells, fp.width, fp.height)?;
    // (cell, pin) -> (instances, fewest accesses, most accesses, example)
    let mut report: BTreeMap<(String, String), (u32, usize, usize, String)> = BTreeMap::new();
    for (i, inst) in rf.design.insts.iter().enumerate() {
        let leaf = cells.get(&inst.cell)?;
        for (name, _) in &inst.pins {
            let pin = leaf.pin_index(name).ok_or("pin")? as u32;
            let n = index.accesses(i as u32, pin).len();
            let e = report.entry((inst.cell.clone(), name.clone())).or_insert((0, usize::MAX, 0, String::new()));
            e.0 += 1;
            if n < e.1 {
                e.1 = n;
                e.3 = format!("{} at {:?}: {:?}", inst.name, inst.loc.map(|l| (l.x, l.y, l.orient)), index.pin_metal(i as u32, pin));
            }
            e.2 = e.2.max(n);
        }
    }
    for ((cell, pin), (count, lo, hi, example)) in &report {
        println!("{cell:24} {pin:8} x{count:<5} accesses {lo}..{hi}{}", if *lo < 2 { format!("   {example}") } else { String::new() });
    }
    let counts = rf.design.cell_counts();
    for layer in &tech.routing {
        let used: Vec<&str> = counts.keys().filter(|c| cells.get(c).is_ok_and(|l| l.metal.contains_key(&layer.name))).map(String::as_str).collect();
        println!("{}: drawn in {} of the {} used cells", layer.name, used.len(), counts.len());
    }
    println!("floorplan: {} x {} dbu, {} rows ({} below the array), {} sites", fp.width, fp.height, fp.rows, fp.bottom_rows, fp.sites);
    Ok(())
}
