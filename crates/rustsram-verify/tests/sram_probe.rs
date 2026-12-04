// SPDX-License-Identifier: Apache-2.0
//! The labelled copy of a layout extracts to the same circuit as the layout itself, and
//! its netlist carries the generator's net names. Needs the PDK and magic:
//! `RUSTSRAM_PDK_ROOT=<pdk> cargo test -p rustsram-verify --test sram_probe -- --ignored`.

use std::path::PathBuf;

use rustsram_cells::{KitLibrary, LeafLibrary, gds};
use rustsram_gen::physical::{PhysicalOptions, implement_sram};
use rustsram_gen::sram::{SramOptions, build};
use rustsram_spec::MemorySpec;
use rustsram_tech::Tech;
use rustsram_verify::extract::{PostLayout, extract};
use rustsram_verify::probe;

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

#[test]
#[ignore = "needs the PDK and magic"]
fn labels_name_the_nets_and_change_nothing_else() {
    let pdk_root = PathBuf::from(std::env::var("RUSTSRAM_PDK_ROOT").expect("RUSTSRAM_PDK_ROOT"));
    let tech = Tech::load(&root().join("tech/ihp-sg13g2.toml")).unwrap();
    let cells = LeafLibrary::load_stdcells(&tech, &pdk_root).unwrap();
    let kit = KitLibrary::load(&tech, &pdk_root).unwrap();
    let name = std::env::var("RUSTSRAM_PROBE_SPEC").unwrap_or_else(|_| "sram_64x8_mux4".into());
    let spec = MemorySpec::from_file(&root().join(format!("specs/{name}.toml"))).unwrap();
    let sram = build(&spec, &tech, SramOptions::default()).unwrap();
    let m = implement_sram(sram, &tech, &cells, &kit, &PhysicalOptions::default()).unwrap();
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join("sram_probe")
        .join(&spec.name);
    std::fs::create_dir_all(&dir).unwrap();
    let plain_gds = dir.join("plain.gds");
    std::fs::write(&plain_gds, gds::write(&m.layout, cells.units).unwrap()).unwrap();
    let probes = probe::labelled(&m, &tech);
    let probe_gds = dir.join("probe.gds");
    std::fs::write(&probe_gds, gds::write(&probes.layout, cells.units).unwrap()).unwrap();
    assert!(
        probes.nets.len() > 100,
        "{} labelled nets",
        probes.nets.len()
    );

    let ports: Vec<String> = m.design.ports.iter().map(|p| p.name.clone()).collect();
    let plain = extract(&tech, &pdk_root, &plain_gds, &spec.name, &dir.join("plain")).unwrap();
    let labelled = extract(&tech, &pdk_root, &probe_gds, &spec.name, &dir.join("probe")).unwrap();
    // Labels on text layers are not ports.
    assert_eq!(plain.ports, labelled.ports);
    let a = PostLayout::read(&plain.netlist, &spec.name, &ports).unwrap();
    let b = PostLayout::read(&labelled.netlist, &spec.name, &ports).unwrap();
    println!(
        "{}: {} devices, {} capacitors ({:.3} fF), {} resistors; labelled: {} devices, {} capacitors ({:.3} fF), {} resistors; {} nets labelled",
        spec.name,
        a.devices,
        a.capacitors,
        a.capacitance_f * 1e15,
        a.resistors,
        b.devices,
        b.capacitors,
        b.capacitance_f * 1e15,
        b.resistors,
        probes.nets.len()
    );
    assert_eq!((a.devices, a.resistors), (b.devices, b.resistors));
    assert_eq!(a.capacitors, b.capacitors);
    assert!(
        (a.capacitance_f - b.capacitance_f).abs() <= 1e-9 * a.capacitance_f,
        "{} against {}",
        a.capacitance_f,
        b.capacitance_f
    );
    // Every labelled net is a node of the labelled netlist under its own name.
    let text = std::fs::read_to_string(&labelled.netlist).unwrap();
    let nodes: std::collections::BTreeSet<&str> = text
        .lines()
        .filter(|l| l.starts_with(['X', 'C', 'R']))
        .flat_map(|l| l.split_whitespace().skip(1).take(4))
        .collect();
    let missing: Vec<&String> = probes
        .nets
        .iter()
        .filter(|n| !nodes.contains(n.as_str()))
        .collect();
    assert!(
        missing.is_empty(),
        "{} of {} labelled nets are not nodes: {:?}",
        missing.len(),
        probes.nets.len(),
        &missing[..missing.len().min(10)]
    );
}
