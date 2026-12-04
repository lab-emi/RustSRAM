// SPDX-License-Identifier: Apache-2.0
//! The random cycles of a testbench for two ports put the second port on another word of
//! the first port's row half the time, with every word in the stimulus and with a pool of
//! words: a cell with two ports must not be pulled back by the bitlines of the port that
//! does not write it, and the circuit check from a pool of eight words had met that case
//! once in 40 cycles. Needs only the technology description.

use std::path::Path;

use rustsram_gen::sram::{SramOptions, build};
use rustsram_spec::MemorySpec;
use rustsram_tech::Tech;
use rustsram_views::verilog::{focus_words, testbench, vector_testbench};

#[test]
fn the_second_port_is_sent_to_the_first_ports_row() {
    let tech =
        Tech::load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tech/ihp-sg13g2.toml"))
            .unwrap();
    for (ports, second) in [("2rw", "B_"), ("1r1w", "R_")] {
        let spec = MemorySpec::from_toml(&format!(
            "name='s'\nproduct='sram'\npdk='ihp-sg13g2'\nwords=64\nwidth=8\nports='{ports}'\ncolumn_mux=4"
        ))
        .unwrap();
        let first = if ports == "2rw" { "A_" } else { "W_" };
        let design = build(&spec, &tech, SramOptions::default()).unwrap().design;
        let same_row =
            format!("(({first}ADDR & ~3) | (({first}ADDR + 1 + ({{$random(seed)}} % 3)) & 3))");
        let pool = focus_words(&spec);
        for text in [
            testbench(&spec, &design, "dut", "model", 100, 40_000, 1),
            vector_testbench(&spec, &design, "model", 40, 1, Some(&pool)),
        ] {
            let line = text
                .lines()
                .find(|l| l.trim_start().starts_with(&format!("{second}ADDR =")))
                .unwrap_or_else(|| panic!("{ports}: no {second}ADDR assignment"));
            assert!(line.contains(&same_row), "{ports}: {line}");
        }
    }
    // Without a column multiplexer a row holds one word: nothing to bias.
    let spec = MemorySpec::from_toml(
        "name='s'\nproduct='sram'\npdk='ihp-sg13g2'\nwords=16\nwidth=8\nports='2rw'\ncolumn_mux=1",
    )
    .unwrap();
    let design = build(&spec, &tech, SramOptions::default()).unwrap().design;
    let text = testbench(&spec, &design, "dut", "model", 100, 40_000, 1);
    assert!(!text.contains("A_ADDR & ~"), "mux 1 needs no bias");
}
