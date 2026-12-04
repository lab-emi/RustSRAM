// SPDX-License-Identifier: Apache-2.0
//! Placed and routed SRAMs through the PDK's DRC and LVS decks, with controls.
//! Needs the installed PDK and KLayout:
//! `RUSTSRAM_PDK_ROOT=... cargo test -p rustsram-verify --test sram_physical -- --ignored`.
//! `RUSTSRAM_PHYSICAL_SPECS` selects specifications by name (comma separated);
//! `RUSTSRAM_PHYSICAL_SET=scoreboard` takes them from `specs/scoreboard/` (the counterparts
//! of the PDK's prebuilt macros) instead of the reference shapes in `specs/`.

use std::path::{Path, PathBuf};

use rustsram_cells::{KitLibrary, LeafLibrary};
use rustsram_gen::physical::{PhysicalOptions, implement_sram};
use rustsram_gen::sram::{self, SramOptions};
use rustsram_spec::{CheckStatus, MemorySpec};
use rustsram_tech::Tech;
use rustsram_verify::gates;

/// Every SRAM specification of the chosen set, in name order: the files of `specs/` whose
/// name starts with `sram` (one port: `sram_`; two: `sram2p_`, `sram1r1w_`), or every file
/// of `specs/<set>/`.
fn reference_set() -> Vec<MemorySpec> {
    let specs = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../specs");
    let set = std::env::var("RUSTSRAM_PHYSICAL_SET").ok();
    let dir = match &set {
        Some(name) => specs.join(name),
        None => specs,
    };
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| {
            p.extension().is_some_and(|e| e == "toml")
                && (set.is_some()
                    || p.file_name()
                        .is_some_and(|n| n.to_string_lossy().starts_with("sram")))
        })
        .collect();
    files.sort();
    files
        .iter()
        .map(|f| MemorySpec::from_file(f).unwrap_or_else(|e| panic!("{}: {e}", f.display())))
        .collect()
}

#[test]
#[ignore = "needs the installed PDK and klayout"]
fn srams_pass_the_pdk_decks_and_controls_fail() {
    let root = PathBuf::from(std::env::var("RUSTSRAM_PDK_ROOT").expect("RUSTSRAM_PDK_ROOT"));
    let tech =
        Tech::load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tech/ihp-sg13g2.toml"))
            .unwrap();
    let cells = LeafLibrary::load_stdcells(&tech, &root).unwrap();
    let kits = [
        KitLibrary::load(&tech, &root).unwrap(),
        KitLibrary::load_for(&tech, &root, 2).unwrap(),
    ];
    let base = Path::new(env!("CARGO_TARGET_TMPDIR")).join("sram_physical");
    let all = reference_set();
    let wanted = std::env::var("RUSTSRAM_PHYSICAL_SPECS").ok();
    let only_build = std::env::var("RUSTSRAM_PHYSICAL_BUILD_ONLY").is_ok();
    let mut failures = Vec::new();
    for spec in all.iter().filter(|s| {
        wanted
            .as_ref()
            .is_none_or(|w| w.split(',').any(|n| n == s.name))
    }) {
        let options = SramOptions {
            drawn: std::env::var("RUSTSRAM_DRAWN").ok().map(|v| v == "1"),
            ..SramOptions::default()
        };
        let built = sram::build(spec, &tech, options).unwrap();
        let kit = &kits[built.ports as usize - 1];
        let m = implement_sram(built, &tech, &cells, kit, &PhysicalOptions::default())
            .unwrap_or_else(|e| panic!("{}: {e}", spec.name));
        let dir = base.join(&spec.name);
        std::fs::create_dir_all(&dir).unwrap();
        let views = rustsram_views::build(spec, &m, &tech, &cells, &root).unwrap();
        let names = rustsram_views::file_names(&m.name);
        for (key, bytes) in &views {
            std::fs::write(dir.join(&names[key]), bytes).unwrap();
        }
        println!(
            "{}: {} x {} um, {} cells, {} nets in {} rounds on {} layers",
            spec.name,
            tech.um(m.floorplan.width),
            tech.um(m.floorplan.height),
            m.design.insts.len(),
            m.stats.nets,
            m.stats.iterations,
            m.stats.layers
        );
        if only_build {
            continue;
        }
        let records = gates::physical_gates(
            &m,
            &tech,
            &cells,
            &root,
            &dir.join(&names["gds"]),
            &dir.join(&names["cdl"]),
            &dir,
            &dir.join("checks"),
            4,
        );
        for (name, r) in &records {
            println!(
                "  {name}: {:?}; {}; control rejected: {:?} ({}); {:.0} s",
                r.status,
                r.summary,
                r.control_rejected,
                r.scope.get("control").map(String::as_str).unwrap_or("-"),
                r.values.get("wall_s").copied().unwrap_or(f64::NAN)
            );
            if r.status != CheckStatus::Passed || r.control_rejected != Some(true) {
                failures.push(format!("{} {name}", spec.name));
            }
        }
    }
    assert!(failures.is_empty(), "{failures:?}");
}
