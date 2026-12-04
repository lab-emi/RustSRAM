// SPDX-License-Identifier: Apache-2.0
//! Gate-level simulation of generated register files against their behavioural models.
//! Needs the installed PDK and Icarus Verilog:
//! `RUSTSRAM_PDK_ROOT=... cargo test -p rustsram-verify --test regfile_logic -- --ignored`.
//! `RUSTSRAM_TECH` names another built-in technology description than `ihp-sg13g2` (with
//! the root of its PDK in `RUSTSRAM_PDK_ROOT`).

use std::path::{Path, PathBuf};

use rustsram_cells::LeafLibrary;
use rustsram_gen::regfile::{self, RegfileOptions};
use rustsram_spec::{CheckStatus, MemorySpec};
use rustsram_tech::Tech;
use rustsram_verify::logic;

/// The technology the test runs on.
fn pdk() -> String {
    std::env::var("RUSTSRAM_TECH").unwrap_or_else(|_| "ihp-sg13g2".into())
}

fn spec(name: &str, words: u32, width: u32, ports: &str, extra: &str) -> MemorySpec {
    let pdk = pdk();
    MemorySpec::from_toml(&format!(
        "name = \"{name}\"\nproduct = \"regfile\"\npdk = \"{pdk}\"\nwords = {words}\nwidth = {width}\nports = \"{ports}\"\n{extra}"
    ))
    .unwrap()
}

#[test]
#[ignore = "needs the installed PDK and iverilog"]
fn generated_logic_matches_the_model() {
    let root = PathBuf::from(std::env::var("RUSTSRAM_PDK_ROOT").expect("RUSTSRAM_PDK_ROOT"));
    let tech = Tech::parse(
        Tech::builtin(&pdk()).expect("a built-in technology description"),
        Path::new("<built-in>"),
    )
    .unwrap();
    let cells = LeafLibrary::load_stdcells(&tech, &root).unwrap();
    let base = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("regfile_logic")
        .join(pdk());
    let specs = [
        spec("rf_8x4_1r1w", 8, 4, "1r1w", ""),
        spec("rf_16x8_2r1w", 16, 8, "2r1w", ""),
        spec("rf_32x32_2r1w", 32, 32, "2r1w", ""),
        spec("rf_31x8_1r1w", 31, 8, "1r1w", ""),
        spec("rf_16x8_1r2w", 16, 8, "1r2w", ""),
        spec("rf_16x16_bytemask", 16, 16, "1r1w", "write_mask = \"byte\""),
        spec("rf_8x8_bitmask_2w", 8, 8, "2r2w", "write_mask = \"bit\""),
        spec(
            "rf_16x16_bytemask_3w",
            16,
            16,
            "1r3w",
            "write_mask = \"byte\"\nchip_enable = true",
        ),
        spec(
            "rf_16x8_reg_ce",
            16,
            8,
            "2r1w",
            "registered_read = true\nchip_enable = true",
        ),
        spec("rf_32x8_mux4", 32, 8, "1r1w", "column_mux = 4"),
        spec(
            "rf_64x4_mux2_reg",
            64,
            4,
            "2r2w",
            "column_mux = 2\nregistered_read = true",
        ),
        spec("rf_16x8_2r2w", 16, 8, "2r2w", ""),
        spec("rf_15x4_3r3w", 15, 4, "3r3w", ""),
        spec("rf_16x8_4r4w", 16, 8, "4r4w", "chip_enable = true"),
        spec(
            "rf_16x16_bytemask_2w",
            16,
            16,
            "2r2w",
            "write_mask = \"byte\"",
        ),
        spec("rf_12x8_bitmask_4w", 12, 8, "3r4w", "write_mask = \"bit\""),
        spec("rf_2x1", 2, 1, "1r1w", ""),
        spec("rf_256x8", 256, 8, "1r1w", ""),
    ];
    for spec in specs {
        let rf = regfile::build(&spec, &tech, RegfileOptions::default()).unwrap();
        let dir = base.join(&spec.name);
        let record = logic::check(&spec, &rf.design, &tech, &cells, &root, &dir, 3000);
        println!(
            "{}: {} instances, {:?}: {}; control rejected: {:?}",
            spec.name,
            rf.design.insts.len(),
            record.status,
            record.summary,
            record.control_rejected
        );
        assert_eq!(
            record.status,
            CheckStatus::Passed,
            "{}: {}",
            spec.name,
            record.summary
        );
        assert_eq!(
            record.control_rejected,
            Some(true),
            "{}: the control was not rejected",
            spec.name
        );
        // The RTL used for area comparisons with synthesis is the same memory.
        let rtl = logic::simulate_rtl(&spec, &rf.design, &dir.join("rtl"), 3000, 1).unwrap();
        assert!(
            rtl.checks > 0 && rtl.mismatches == 0,
            "{}: the RTL differs from the model in {} of {} samples",
            spec.name,
            rtl.mismatches,
            rtl.checks
        );
    }
}
