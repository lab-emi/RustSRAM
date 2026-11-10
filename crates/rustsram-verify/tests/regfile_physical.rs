// SPDX-License-Identifier: Apache-2.0
//! Placed and routed register files through the PDK's DRC and LVS decks, with controls.
//! Needs the installed PDK and KLayout:
//! `RUSTSRAM_PDK_ROOT=... cargo test -p rustsram-verify --test regfile_physical -- --ignored`.
//! `RUSTSRAM_PHYSICAL_SPECS` selects specifications by name (comma separated).

use std::path::{Path, PathBuf};

use rustsram_cells::LeafLibrary;
use rustsram_gen::physical::{PhysicalOptions, implement};
use rustsram_gen::regfile::{self, RegfileOptions};
use rustsram_spec::{CheckStatus, MemorySpec};
use rustsram_tech::Tech;
use rustsram_verify::gates;

fn spec(name: &str, words: u32, width: u32, ports: &str, extra: &str) -> MemorySpec {
    MemorySpec::from_toml(&format!(
        "name = \"{name}\"\nproduct = \"regfile\"\npdk = \"ihp-sg13g2\"\nwords = {words}\nwidth = {width}\nports = \"{ports}\"\n{extra}"
    ))
    .unwrap()
}

#[test]
#[ignore = "needs the installed PDK and klayout"]
fn register_files_pass_the_pdk_decks_and_controls_fail() {
    let root = PathBuf::from(std::env::var("RUSTSRAM_PDK_ROOT").expect("RUSTSRAM_PDK_ROOT"));
    let tech = Tech::load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tech/ihp-sg13g2.toml")).unwrap();
    let cells = LeafLibrary::load_stdcells(&tech, &root).unwrap();
    let base = Path::new(env!("CARGO_TARGET_TMPDIR")).join("regfile_physical");
    let all = [
        spec("rf_8x4_1r1w", 8, 4, "1r1w", ""),
        spec("rf_16x8_2r1w", 16, 8, "2r1w", ""),
        spec("rf_16x8_1r2w", 16, 8, "1r2w", ""),
        spec("rf_16x16_bytemask", 16, 16, "1r1w", "write_mask = \"byte\""),
        spec("rf_8x8_bitmask_2w", 8, 8, "2r2w", "write_mask = \"bit\""),
        spec("rf_16x8_reg_ce", 16, 8, "2r1w", "registered_read = true\nchip_enable = true"),
        spec("rf_32x8_mux4", 32, 8, "1r1w", "column_mux = 4"),
        spec("rf_32x32_2r1w", 32, 32, "2r1w", ""),
    ];
    let wanted = std::env::var("RUSTSRAM_PHYSICAL_SPECS").ok();
    let mut failures = Vec::new();
    for spec in all.iter().filter(|s| wanted.as_ref().is_none_or(|w| w.split(',').any(|n| n == s.name))) {
        let rf = regfile::build(spec, &tech, RegfileOptions::default()).unwrap();
        let m = implement(rf, &tech, &cells, &PhysicalOptions::default()).unwrap_or_else(|e| panic!("{}: {e}", spec.name));
        let dir = base.join(&spec.name);
        std::fs::create_dir_all(&dir).unwrap();
        let views = rustsram_views::build(spec, &m, &tech, &cells, &root).unwrap();
        let names = rustsram_views::file_names(&m.name);
        for (key, bytes) in &views {
            std::fs::write(dir.join(&names[key]), bytes).unwrap();
        }
        println!(
            "{}: {} x {} um, {} cells, {} nets in {} rounds",
            spec.name,
            tech.um(m.floorplan.width),
            tech.um(m.floorplan.height),
            m.design.insts.len(),
            m.stats.nets,
            m.stats.iterations
        );
        let records = gates::physical_gates(&m, &tech, &cells, &root, &dir.join(&names["gds"]), &dir.join(&names["cdl"]), &dir, &dir.join("checks"), 4);
        for (name, r) in &records {
            println!("  {name}: {:?}; {}; control rejected: {:?} ({})", r.status, r.summary, r.control_rejected, r.scope.get("control").map(String::as_str).unwrap_or("-"));
            if r.status != CheckStatus::Passed || r.control_rejected != Some(true) {
                failures.push(format!("{} {name}", spec.name));
            }
        }
    }
    assert!(failures.is_empty(), "{failures:?}");
}
