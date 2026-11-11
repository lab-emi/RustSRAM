// SPDX-License-Identifier: Apache-2.0
//! Compiled register files against the same memories synthesised from RTL by RustSys.
//! Needs the PDK and a RustSys executable:
//! `RUSTSRAM_PDK_ROOT=<pdk> RUSTSRAM_RUSTSYS=<rustsys> cargo test -p rustsram-verify --test regfile_area -- --ignored --nocapture`.
//!
//! Every specification in `specs/` is reported. The claim that the macro outline is smaller
//! than the synthesised cells is asserted from `AREA_CLAIM_BITS` bits upwards: below that,
//! the registers of the write inputs outweigh what the latches save, and the table shows
//! it.

use std::path::{Path, PathBuf};

use rustsram_cells::LeafLibrary;
use rustsram_gen::physical::{PhysicalOptions, implement};
use rustsram_gen::regfile::{self, RegfileOptions};
use rustsram_spec::MemorySpec;
use rustsram_tech::Tech;
use rustsram_verify::area;

/// Smallest register file for which the area claim is made.
const AREA_CLAIM_BITS: u64 = 128;

#[test]
#[ignore = "needs the installed PDK and a RustSys executable"]
fn compiled_register_files_are_smaller_than_synthesised_rtl() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let pdk = PathBuf::from(std::env::var("RUSTSRAM_PDK_ROOT").expect("RUSTSRAM_PDK_ROOT"));
    let rustsys = PathBuf::from(std::env::var("RUSTSRAM_RUSTSYS").expect("RUSTSRAM_RUSTSYS"));
    let tech = Tech::load(&root.join("tech/ihp-sg13g2.toml")).unwrap();
    let cells = LeafLibrary::load_stdcells(&tech, &pdk).unwrap();
    let base = Path::new(env!("CARGO_TARGET_TMPDIR")).join("regfile_area");
    let mut files: Vec<PathBuf> = std::fs::read_dir(root.join("specs"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| {
            p.extension().is_some_and(|e| e == "toml")
                && p.file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with("rf_"))
        })
        .collect();
    files.sort();
    let mut rows = Vec::new();
    let mut failures = Vec::new();
    for file in &files {
        let spec = MemorySpec::from_file(file).unwrap();
        let rf = regfile::build(&spec, &tech, RegfileOptions::default()).unwrap();
        let m = implement(rf, &tech, &cells, &PhysicalOptions::default())
            .unwrap_or_else(|e| panic!("{}: {e}", spec.name));
        let (outline, cell_area) = area::macro_area(&m, &tech, &cells).unwrap();
        let synth = area::synthesize(
            &spec,
            &m.design,
            &tech,
            &pdk,
            &rustsys,
            &base.join(&spec.name),
            4,
        )
        .unwrap_or_else(|e| panic!("{}: {e}", spec.name));
        let bits = spec.organisation().bits;
        let claimed = bits >= AREA_CLAIM_BITS;
        if claimed && outline >= synth.cell_area_um2 {
            failures.push(spec.name.clone());
        }
        rows.push(format!(
            "| {} | {} | {} | {:.0} | {:.0} | {:.0} | {:.3} | {:.3} | {} |",
            spec.name,
            bits,
            spec.ports,
            outline,
            cell_area,
            synth.cell_area_um2,
            cell_area / synth.cell_area_um2,
            outline / synth.cell_area_um2,
            if claimed { "yes" } else { "no" }
        ));
    }
    println!(
        "| macro | bits | ports | outline um2 | cells um2 | RustSys cells um2 | cells / RustSys | outline / RustSys | claim |"
    );
    println!("|---|---|---|---|---|---|---|---|---|");
    for row in &rows {
        println!("{row}");
    }
    assert!(
        failures.is_empty(),
        "outline not smaller than the synthesised cells: {failures:?}"
    );
}
