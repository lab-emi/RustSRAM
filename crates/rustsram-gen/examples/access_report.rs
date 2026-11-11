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
            let e = report.entry((inst.cell.clone(), name.clone())).or_insert((
                0,
                usize::MAX,
                0,
                String::new(),
            ));
            e.0 += 1;
            if n < e.1 {
                e.1 = n;
                e.3 = format!(
                    "{} at {:?}: {:?}",
                    inst.name,
                    inst.loc.map(|l| (l.x, l.y, l.orient)),
                    index.pin_metal(i as u32, pin)
                );
            }
            e.2 = e.2.max(n);
        }
    }
    if let Some(pattern) = args.get(4) {
        for (i, inst) in rf
            .design
            .insts
            .iter()
            .enumerate()
            .filter(|(_, i)| i.name.contains(pattern.as_str()))
        {
            let leaf = cells.get(&inst.cell)?;
            println!(
                "{} {} at {:?}",
                inst.name,
                inst.cell,
                inst.loc.map(|l| (l.x / 480, l.y / 420, l.orient))
            );
            for (name, net) in &inst.pins {
                let pin = leaf.pin_index(name).ok_or("pin")? as u32;
                let list: Vec<String> = index
                    .accesses(i as u32, pin)
                    .iter()
                    .map(|a| {
                        format!(
                            "({},{}){}",
                            a.ix,
                            a.iy,
                            if a.patch.is_some() { "p" } else { "" }
                        )
                    })
                    .collect();
                println!(
                    "    {name:8} {:28} {}",
                    rf.design.nets[net.0 as usize],
                    list.join(" ")
                );
            }
        }
        return Ok(());
    }
    for ((cell, pin), (count, lo, hi, example)) in &report {
        println!(
            "{cell:24} {pin:8} x{count:<5} accesses {lo}..{hi}{}",
            if *lo < 2 {
                format!("   {example}")
            } else {
                String::new()
            }
        );
    }
    let counts = rf.design.cell_counts();
    for layer in &tech.routing {
        let used: Vec<&str> = counts
            .keys()
            .filter(|c| {
                cells
                    .get(c)
                    .is_ok_and(|l| l.metal.contains_key(&layer.name))
            })
            .map(String::as_str)
            .collect();
        println!(
            "{}: drawn in {} of the {} used cells",
            layer.name,
            used.len(),
            counts.len()
        );
    }
    println!(
        "floorplan: {} x {} dbu, {} rows ({} below the array), {} sites",
        fp.width, fp.height, fp.rows, fp.bottom_rows, fp.sites
    );
    println!("columns (kind, first site, sites): {:?}", fp.columns);
    let mut by_zone: BTreeMap<String, (u32, i64)> = BTreeMap::new();
    for inst in &rf.design.insts {
        let zone = if inst.pins.is_empty() {
            "filler".to_string()
        } else {
            format!("{:?}", inst.zone)
                .split([' ', '{'])
                .next()
                .unwrap_or("")
                .to_string()
        };
        let e = by_zone.entry(zone).or_insert((0, 0));
        e.0 += 1;
        e.1 += cells.get(&inst.cell)?.width / tech.stdcells.site_width;
    }
    let total = fp.sites as i64 * fp.rows as i64;
    for (zone, (count, sites)) in &by_zone {
        println!(
            "{zone:14} {count:5} cells {sites:6} sites {:5.1} %",
            100.0 * *sites as f64 / total as f64
        );
    }
    for (cell, count) in &counts {
        println!(
            "  {cell:24} x{count:<5} {:6} sites",
            *count as i64 * cells.get(cell)?.width / tech.stdcells.site_width
        );
    }
    Ok(())
}
