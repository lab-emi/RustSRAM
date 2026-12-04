// SPDX-License-Identifier: Apache-2.0
//! The PDK's cell libraries are read whole, and the cells a memory uses have the timing
//! groups a characterisation needs. Needs the PDK:
//! `RUSTSRAM_PDK_ROOT=<pdk> cargo test -p rustsram-char --test pdk_liberty -- --ignored`.

use std::path::PathBuf;

use rustsram_char::liberty::CellLibrary;

#[test]
#[ignore = "needs the installed PDK"]
fn the_cell_libraries_give_constraints_delays_and_leakage() {
    let root = PathBuf::from(std::env::var("RUSTSRAM_PDK_ROOT").expect("RUSTSRAM_PDK_ROOT"));
    for corner in ["slow_1p08V_125C", "typ_1p20V_25C", "fast_1p32V_m40C"] {
        let path = root.join(format!(
            "libs.ref/sg13g2_stdcell/lib/sg13g2_stdcell_{corner}.lib"
        ));
        let lib = CellLibrary::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let cells = lib.library().groups_of("cell").count();
        assert!(cells > 70, "{cells} cells");
        let (slew, load) = (50e-12, 5e-15);
        let setup = lib
            .constraint_s(
                "sg13g2_dfrbpq_1",
                "D",
                "CLK",
                "setup_rising",
                "rise_constraint",
                slew,
                slew,
            )
            .unwrap();
        let hold = lib
            .constraint_s(
                "sg13g2_dfrbpq_1",
                "D",
                "CLK",
                "hold_rising",
                "fall_constraint",
                slew,
                slew,
            )
            .unwrap();
        let latch_setup = lib
            .constraint_s(
                "sg13g2_dlhrq_1",
                "D",
                "GATE",
                "setup_falling",
                "rise_constraint",
                slew,
                slew,
            )
            .unwrap();
        let latch_hold = lib
            .constraint_s(
                "sg13g2_dlhrq_1",
                "D",
                "GATE",
                "hold_falling",
                "fall_constraint",
                slew,
                slew,
            )
            .unwrap();
        let clk_q = lib
            .delay_s("sg13g2_dfrbpq_1", "Q", "CLK", "cell_rise", slew, load)
            .unwrap();
        let leak = lib.cell_leakage_w("sg13g2_inv_1").unwrap();
        let cap = lib.pin_capacitance_f("sg13g2_inv_1", "A").unwrap();
        println!(
            "{corner}: {cells} cells; dff setup {:.0} ps hold {:.0} ps clk-q {:.0} ps; latch setup {:.0} ps hold {:.0} ps; inv_1 leaks {:.1} pW, input {:.2} fF",
            setup * 1e12,
            hold * 1e12,
            clk_q * 1e12,
            latch_setup * 1e12,
            latch_hold * 1e12,
            leak * 1e12,
            cap * 1e15
        );
        assert!(setup.abs() < 1e-9 && hold.abs() < 1e-9 && latch_setup.abs() < 1e-9);
        assert!(clk_q > 20e-12 && clk_q < 2e-9, "{clk_q}");
        assert!(leak > 0.0 && leak < 1e-6, "{leak}");
        assert!(cap > 1e-15 && cap < 10e-15, "{cap}");
    }
}

/// The leakage of an idle bitcell is a leakage: nanoamperes at most, more when hot, and
/// not the microamperes of a cell sitting between its two states.
#[test]
#[ignore = "needs the installed PDK and the simulator"]
fn an_idle_bitcell_leaks_and_does_not_conduct() {
    let root = PathBuf::from(std::env::var("RUSTSRAM_PDK_ROOT").expect("RUSTSRAM_PDK_ROOT"));
    let tech = rustsram_tech::Tech::load(
        &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tech/ihp-sg13g2.toml"),
    )
    .expect("the technology description");
    let dir = std::env::temp_dir().join(format!("rustsram-bitcell-leak-{}", std::process::id()));
    // The cell of the one-port kit and the cell of the two-port kit.
    for ports in [1u32, 2] {
        let mut by_corner = std::collections::BTreeMap::new();
        for corner in tech.corners.iter().filter(|c| c.timing_view) {
            let at = dir.join(format!("{}_{ports}p", corner.name));
            let watts = rustsram_char::sram::bitcell_leakage(&tech, &root, corner, ports, &at)
                .unwrap_or_else(|e| panic!("{} ({ports} port): {e}", corner.name));
            let amperes = watts / corner.vdd;
            println!(
                "{} port(s), {}: {:.3} pA, {:.3} pW",
                ports,
                corner.name,
                amperes * 1e12,
                watts * 1e12
            );
            assert!(
                amperes > 0.0 && amperes < 50e-9,
                "{}: {amperes} A is not the leakage of one cell",
                corner.name
            );
            by_corner.insert(corner.temp_c as i64, amperes);
        }
        let coldest = by_corner.values().next().unwrap();
        let hottest = by_corner.values().next_back().unwrap();
        assert!(by_corner.len() > 1 && hottest > coldest, "{by_corner:?}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}
