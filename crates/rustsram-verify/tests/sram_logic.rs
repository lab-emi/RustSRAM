// SPDX-License-Identifier: Apache-2.0
//! Gate-level simulation of generated SRAMs against their behavioural models, with a logic
//! model of the bitcell array. Needs the installed PDK and Icarus Verilog:
//! `RUSTSRAM_PDK_ROOT=... cargo test -p rustsram-verify --test sram_logic -- --ignored`.

use std::path::{Path, PathBuf};

use rustsram_cells::LeafLibrary;
use rustsram_gen::sram::{self, SramOptions};
use rustsram_spec::{CheckStatus, MemorySpec};
use rustsram_tech::Tech;
use rustsram_verify::logic;

fn spec(name: &str, words: u32, width: u32, mux: u32, extra: &str) -> MemorySpec {
    // One read/write port unless `extra` says otherwise.
    let ports = if extra.contains("ports =") {
        ""
    } else {
        "ports = \"1rw\"\n"
    };
    MemorySpec::from_toml(&format!(
        "name = \"{name}\"\nproduct = \"sram\"\npdk = \"ihp-sg13g2\"\nwords = {words}\nwidth = {width}\n{ports}column_mux = {mux}\n{extra}"
    ))
    .unwrap()
}

#[test]
#[ignore = "needs the installed PDK and iverilog"]
fn generated_logic_matches_the_model() {
    let root = PathBuf::from(std::env::var("RUSTSRAM_PDK_ROOT").expect("RUSTSRAM_PDK_ROOT"));
    let tech =
        Tech::load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tech/ihp-sg13g2.toml"))
            .unwrap();
    let cells = LeafLibrary::load_stdcells(&tech, &root).unwrap();
    let base = Path::new(env!("CARGO_TARGET_TMPDIR")).join("sram_logic");
    let specs = [
        spec("sram_64x8_mux4", 64, 8, 4, ""),
        spec("sram_16x8_mux1", 16, 8, 1, ""),
        spec("sram_32x4_mux2_bit", 32, 4, 2, "write_mask = \"bit\""),
        spec(
            "sram_64x16_mux4_byte_ce",
            64,
            16,
            4,
            "write_mask = \"byte\"\nchip_enable = true",
        ),
        spec("sram_128x8_mux8", 128, 8, 8, "chip_enable = true"),
        spec("sram_256x4_mux16_bit", 256, 4, 16, "write_mask = \"bit\""),
        spec("sram_256x8_mux4", 256, 8, 4, ""),
        spec("sram_512x2_mux4", 512, 2, 4, ""),
        // Arrays wider than 64 columns: the completion tree in groups, with a mask, and
        // with many columns per bit (one report per group).
        spec("sram_64x32_mux4_byte", 64, 32, 4, "write_mask = \"byte\""),
        spec("sram_256x8_mux16", 256, 8, 16, ""),
        // Two read/write ports on the two-port kit: the same port logic twice.
        spec("sram2p_64x8_mux4", 64, 8, 4, "ports = \"2rw\""),
        spec(
            "sram2p_128x4_mux8_bit_ce",
            128,
            4,
            8,
            "ports = \"2rw\"\nwrite_mask = \"bit\"\nchip_enable = true",
        ),
        // One write and one read port on the same kit: port logic that only writes or
        // only reads. Without a column select, with a mask and a chip enable, and with
        // many columns per bit.
        spec("sram1r1w_64x8_mux4", 64, 8, 4, "ports = \"1r1w\""),
        spec(
            "sram1r1w_16x8_mux1_byte_ce",
            16,
            8,
            1,
            "ports = \"1r1w\"\nwrite_mask = \"byte\"\nchip_enable = true",
        ),
        spec(
            "sram1r1w_128x4_mux8_bit",
            128,
            4,
            8,
            "ports = \"1r1w\"\nwrite_mask = \"bit\"",
        ),
        // A mask without a column select on two read/write ports: the bits a write leaves
        // out are held as well.
        spec(
            "sram2p_16x8_mux1_bit",
            16,
            8,
            1,
            "ports = \"2rw\"\nwrite_mask = \"bit\"",
        ),
    ];
    let only = std::env::var("RUSTSRAM_LOGIC_ONLY").ok();
    for spec in specs {
        if only
            .as_ref()
            .is_some_and(|o| !spec.name.contains(o.as_str()))
        {
            continue;
        }
        let sram = sram::build(&spec, &tech, SramOptions::default()).unwrap();
        let dir = base.join(&spec.name);
        let record = logic::check(&spec, &sram.design, &tech, &cells, &root, &dir, 3000);
        println!(
            "{}: {} rows x {} columns, {} instances, {:?}: {}; control rejected: {:?}",
            spec.name,
            sram.rows,
            sram.array_columns(),
            sram.design.insts.len(),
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
    }
}

/// The one-port macros with the drawn periphery (docs/drawn-periphery.md) against the same
/// model, with the same control.
#[test]
#[ignore = "needs the installed PDK and iverilog"]
fn drawn_logic_matches_the_model() {
    let root = PathBuf::from(std::env::var("RUSTSRAM_PDK_ROOT").expect("RUSTSRAM_PDK_ROOT"));
    let tech =
        Tech::load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tech/ihp-sg13g2.toml"))
            .unwrap();
    let cells = LeafLibrary::load_stdcells(&tech, &root).unwrap();
    let base = Path::new(env!("CARGO_TARGET_TMPDIR")).join("sram_logic_drawn");
    let specs = [
        spec("sram_64x8_mux4", 64, 8, 4, ""),
        spec("sram_32x4_mux2_bit", 32, 4, 2, "write_mask = \"bit\""),
        spec(
            "sram_64x16_mux4_byte_ce",
            64,
            16,
            4,
            "write_mask = \"byte\"\nchip_enable = true",
        ),
        spec("sram_128x8_mux8", 128, 8, 8, "chip_enable = true"),
        spec("sram_256x4_mux16_bit", 256, 4, 16, "write_mask = \"bit\""),
        spec("sram_256x8_mux4", 256, 8, 4, ""),
        spec("sram_512x2_mux4", 512, 2, 4, ""),
        spec("sram_64x32_mux4_byte", 64, 32, 4, "write_mask = \"byte\""),
        spec("sram_256x8_mux16", 256, 8, 16, ""),
    ];
    let only = std::env::var("RUSTSRAM_LOGIC_ONLY").ok();
    let options = SramOptions {
        drawn: Some(true),
        ..SramOptions::default()
    };
    for spec in specs {
        if only
            .as_ref()
            .is_some_and(|o| !spec.name.contains(o.as_str()))
        {
            continue;
        }
        let sram = sram::build(&spec, &tech, options).unwrap();
        let dir = base.join(&spec.name);
        let record = logic::check(&spec, &sram.design, &tech, &cells, &root, &dir, 3000);
        println!(
            "{} (drawn): {} rows x {} columns, {} instances, {:?}: {}; control rejected: {:?}",
            spec.name,
            sram.rows,
            sram.array_columns(),
            sram.design.insts.len(),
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
    }
}
