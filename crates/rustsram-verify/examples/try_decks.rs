// SPDX-License-Identifier: Apache-2.0
//! Runs the DRC decks and the LVS deck of a built-in technology description on one layout,
//! and prints what each says. A development aid for porting a description: the gates of
//! `rustsram verify` are the supported way.
//!
//! `cargo run -p rustsram-verify --example try_decks -- <technology> <pdk root> <gds> <top cell> <cdl> <out dir>`

use std::path::Path;

use rustsram_tech::Tech;
use rustsram_verify::deck;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() != 7 {
        return Err(
            "usage: try_decks <technology> <pdk root> <gds> <top cell> <cdl> <out dir>".into(),
        );
    }
    let text = Tech::builtin(&args[1]).ok_or("no such built-in technology description")?;
    let tech = Tech::parse(text, Path::new("<built-in>"))?;
    let (pdk, gds, top, cdl, out) = (
        Path::new(&args[2]),
        Path::new(&args[3]),
        &args[4],
        Path::new(&args[5]),
        Path::new(&args[6]),
    );
    for name in deck::drc_decks(&tech) {
        match deck::run_drc(
            &tech,
            pdk,
            &name,
            gds,
            top,
            &out.join(format!("drc_{name}")),
            4,
        ) {
            Ok(report) => {
                let found: Vec<String> = report
                    .violations
                    .iter()
                    .map(|(rule, n)| format!("{rule} x{n}"))
                    .collect();
                println!(
                    "drc {name}: {} rules, {} with violations [{}]; {:.1} s",
                    report.categories,
                    found.len(),
                    found.join(", "),
                    report.wall_s
                );
            }
            Err(e) => println!("drc {name}: unverified: {e}"),
        }
    }
    match deck::run_lvs(&tech, pdk, gds, top, cdl, &out.join("lvs"), 4) {
        Ok(report) => println!(
            "lvs: matched = {}; {:.1} s; {}",
            report.matched,
            report.wall_s,
            report.log.display()
        ),
        Err(e) => println!("lvs: unverified: {e}"),
    }
    Ok(())
}
