// SPDX-License-Identifier: Apache-2.0
//! Compiles specifications into directories of views (and a labelled copy of the layout,
//! `<name>.probe.gds`), without a workspace, and reports the size of each macro and the
//! time it took. A development aid for place and route;
//! `rustsram compile` is the supported entry point.
//!
//! `cargo run --release -p rustsram-cli --example build -- <pdk root> <out dir> <spec.toml>...`
//!
//! The drawn periphery (docs/drawn-periphery.md) is the default wherever a macro allows it;
//! `RUSTSRAM_DRAWN=1` requires it, `RUSTSRAM_DRAWN=0` builds the standard-cell periphery. `RUSTSRAM_HOLD_UNSELECTED=1` builds one-port SRAMs whose unselected columns
//! are held at the precharge level (`SramOptions::hold_unselected`).

use std::path::Path;
use std::time::Instant;

use rustsram_cells::LeafLibrary;
use rustsram_cli::flow;
use rustsram_spec::MemorySpec;
use rustsram_tech::Tech;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 4 {
        return Err("usage: build <pdk root> <out dir> <spec.toml>...".into());
    }
    let pdk = Path::new(&args[1]);
    let out = Path::new(&args[2]);
    let mut libraries: Option<(Tech, LeafLibrary)> = None;
    let mut failed: Vec<String> = Vec::new();
    for path in &args[3..] {
        let spec = MemorySpec::from_file(Path::new(path))?;
        if libraries.as_ref().is_none_or(|(t, _)| t.name != spec.pdk) {
            let text = Tech::builtin(&spec.pdk)
                .ok_or_else(|| format!("no technology description for {}", spec.pdk))?;
            let tech = Tech::parse(text, Path::new("<built-in>"))?;
            let cells = LeafLibrary::load_stdcells(&tech, pdk)?;
            libraries = Some((tech, cells));
        }
        let (tech, cells) = libraries.as_ref().expect("loaded above");
        let start = Instant::now();
        let mut options = rustsram_gen::sram::SramOptions::default();
        if std::env::var("RUSTSRAM_HOLD_UNSELECTED").is_ok_and(|v| v == "1") {
            options.hold_unselected = true;
        }
        // `1`: the drawn periphery required, `0`: the standard-cell one; unset: the default
        // (drawn wherever a macro allows it).
        if let Ok(v) = std::env::var("RUSTSRAM_DRAWN") {
            options.drawn = Some(v == "1");
        }
        match flow::compile_with(&spec, tech, cells, pdk, options) {
            Ok(compiled) => {
                let dir = out.join(&spec.name);
                std::fs::create_dir_all(&dir)?;
                for (key, bytes) in &compiled.views {
                    std::fs::write(dir.join(&compiled.names[key]), bytes)?;
                }
                // The same layout with a text label on every routed net: an extraction of
                // it names the word lines and bitlines as the generator does.
                let labelled = rustsram_verify::probe::labelled(&compiled.layout, tech);
                std::fs::write(
                    dir.join(format!("{}.probe.gds", spec.name)),
                    rustsram_cells::gds::write(&labelled.layout, cells.units)?,
                )?;
                // For an SRAM: what to tie when only two or four evenly spread outputs are
                // simulated (the read of a compiled macro waits for every bit).
                if spec.product == rustsram_spec::Product::Sram {
                    let words: Vec<u32> = (0..spec.words).collect();
                    let mut sets = serde_json::Map::new();
                    for kept in [2u32, 4] {
                        let mut bits: Vec<u32> = (0..kept)
                            .map(|i| {
                                (f64::from(i) * f64::from(spec.width - 1) / f64::from(kept - 1))
                                    .round() as u32
                            })
                            .collect();
                        bits.dedup();
                        let path = rustsram_gen::sram::critical_path(
                            &compiled.layout.design,
                            tech,
                            spec.column_mux,
                            &words,
                            &bits,
                        )?;
                        sets.insert(
                            kept.to_string(),
                            serde_json::json!({ "bits": path.bits, "ties": path.ties }),
                        );
                    }
                    std::fs::write(
                        dir.join(format!("{}.ties.json", spec.name)),
                        serde_json::to_string_pretty(&sets)?,
                    )?;
                }
                let m = &compiled.metrics;
                println!(
                    "{}: {:.2} x {:.2} um = {:.0} um2 ({:.3} um2/bit), {} cells, {} nets in {} rounds on {} layers, {:.1} s",
                    spec.name,
                    m["width_um"],
                    m["height_um"],
                    m["area_um2"],
                    m["area_per_bit_um2"],
                    m["cells"],
                    m["routed_nets"],
                    m["routing_rounds"],
                    m["routing_layers"],
                    start.elapsed().as_secs_f64()
                );
            }
            Err(e) => {
                println!(
                    "{}: FAILED after {:.1} s: {e}",
                    spec.name,
                    start.elapsed().as_secs_f64()
                );
                failed.push(spec.name.clone());
            }
        }
    }
    // A failed macro fails the run: a caller that went on (bench/scoreboard/campaign.py)
    // extracted a layout that was never written (rs_1p_4096x8d8, 2026-11-19).
    if failed.is_empty() {
        Ok(())
    } else {
        Err(format!("{} failed: {}", failed.len(), failed.join(", ")).into())
    }
}
