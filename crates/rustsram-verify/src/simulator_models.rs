// SPDX-License-Identifier: Apache-2.0
//! Compact model cards used by the native extractor's nominal circuit netlists.

use std::fmt::Write as _;
use std::fs;
use std::path::Path;

use rustsram_tech::Tech;

use crate::native::{LIMITS, check_size};

/// Replaces the full foundry library with its active MOS families. The selected
/// foundry bin definitions and corner parameters are passed through to RustSpice.
pub(crate) fn prepare(
    tech: &Tech,
    pdk_root: &Path,
    dir: &Path,
    deck: &str,
) -> Result<String, String> {
    let cards = match tech.name.as_str() {
        "gf180mcu-7t5v0" => gf180,
        "sky130hd" => sky130,
        _ => return Ok(deck.into()),
    };
    let input = read(&dir.join(deck))?;
    let library = pdk_root.join(&tech.models.mos_lib);
    let prefix = format!(".lib {} ", library.display());
    let corner = input
        .lines()
        .find_map(|line| line.strip_prefix(&prefix))
        .ok_or_else(|| format!("{deck}: missing corner of {}", library.display()))?;
    let models = cards(&library, pdk_root, corner)?;
    let stem = Path::new(deck).with_extension("models.spice");
    let adapted = Path::new(deck).with_extension("native.spice");
    let model_path = dir.join(&stem);
    fs::write(&model_path, models).map_err(|e| format!("{}: {e}", model_path.display()))?;
    let input = input.replacen(
        &format!("{prefix}{corner}\n"),
        &format!(".include \"{}\"\n", stem.display()),
        1,
    );
    fs::write(dir.join(&adapted), input).map_err(|e| format!("{}: {e}", adapted.display()))?;
    Ok(adapted.display().to_string())
}

fn read(path: &Path) -> Result<String, String> {
    check_size(path, LIMITS.input_bytes)?;
    fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))
}

fn section<'a>(library: &'a str, name: &str) -> Result<&'a str, String> {
    let (_, body) = library
        .split_once(&format!(".lib {name}\n"))
        .ok_or_else(|| format!("missing MOS library section {name}"))?;
    let (body, _) = body
        .split_once(&format!(".endl {name}\n"))
        .ok_or_else(|| format!("unterminated MOS library section {name}"))?;
    Ok(body)
}

/// Copies complete cards, including their continuation lines.
fn copy_cards(out: &mut String, source: &str, select: impl Fn(&str) -> bool) -> usize {
    let mut copy = false;
    let mut count = 0;
    for line in source.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('*') {
            continue;
        }
        if !line.starts_with('+') {
            copy = select(line);
            count += usize::from(copy);
        }
        if copy {
            writeln!(out, "{line}").unwrap();
        }
    }
    count
}

fn gf180(library: &Path, _: &Path, corner: &str) -> Result<String, String> {
    let source = read(library)?;
    let mut out = format!("* GF180 nominal 6 V MOS models, foundry corner {corner}\n");
    copy_cards(&mut out, section(&source, corner)?, |c| {
        c.starts_with(".param ")
    });
    out.push_str(section(&source, "noise_corner")?);
    for (model, polarity, l) in [
        ("nfet_06v0", "nmos", "7e-7"),
        ("pfet_06v0", "pmos", "5.5e-7"),
    ] {
        let family = section(&source, &format!("{model}_t"))?;
        let prefix = format!(".model {model}.");
        if copy_cards(&mut out, family, |c| {
            c.starts_with(&prefix) && c.split_whitespace().nth(2) == Some(polarity)
        }) == 0
        {
            return Err(format!("{}: missing bins for {model}", library.display()));
        }
        // Equivalent to the PDK's fets_mm wrapper with sw_stat_mismatch=0.
        // It preserves the supplied junction geometry and finger count.
        writeln!(
            out,
            ".subckt {model} d g s b w=1e-5 l={l} ad=0 as=0 pd=0 ps=0 nf=1 m=1 nrd=0 nrs=0 sa=0 sb=0 sd=0\n\
             m0 d g s b {model} w=w l=l ad=ad as=as pd=pd ps=ps nf=nf m=m nrd=nrd nrs=nrs sa=sa sb=sb sd=sd\n\
             .ends {model}"
        )
        .unwrap();
    }
    Ok(out)
}

fn sky130(library: &Path, pdk_root: &Path, corner: &str) -> Result<String, String> {
    let root = library.parent().ok_or("missing SKY130 model directory")?;
    let mut out = format!(
        "* SKY130 nominal 1.8 V MOS models, foundry corner {corner}\n\
         .param mc_mm_switch=0 mc_pr_switch=0\n"
    );
    // RustRCX supplies MOS dimensions in SI. The PDK's scale=1u is for cards
    // with dimensions in micrometres, so only its LOD and model parameters apply.
    let global = root.join("all.spice");
    copy_cards(&mut out, &read(&global)?, |c| c.starts_with(".param"));
    let primitives = pdk_root.join("libs.ref/sky130_fd_pr/spice");
    let lod = root.join("parameters/lod.spice");
    let mut includes = vec![lod];
    for (model, extension) in [("nfet_01v8", "pm3"), ("pfet_01v8_hvt", "corner")] {
        includes.extend([
            primitives.join(format!("sky130_fd_pr__{model}__{corner}.{extension}.spice")),
            primitives.join(format!("sky130_fd_pr__{model}__mismatch.corner.spice")),
        ]);
    }
    for path in includes {
        let file = path
            .canonicalize()
            .map_err(|e| format!("{}: {e}", path.display()))?;
        if !file.is_file() {
            return Err(format!("{}: expected a MOS model file", path.display()));
        }
        // Inline the SKY130 BSIM4 corner/bin cards with `rbodymod = 0.0` (matching GF180's
        // BSIM4 models): SKY130 sets `rbodymod = 1.0` with placeholder 50 ohm RF substrate
        // resistors, adding 5 internal nodes per transistor (5 fs RC pole, measured <= 0.0043%
        // effect on SRAM switching delays) that inflate the KLU matrix ~10x and cause forward-
        // biased internal bulk diodes at t=0 under `.tran ... uic`.
        inline_sky130_model(&mut out, &path)?;
    }
    // RustRCX emits every 1.8 V PMOS as sky130_fd_pr__pfet_01v8, while sky130_fd_sc_hd
    // standard cells use HVT PMOS down to W = 0.36 um (only pfet_01v8_hvt bins reach 0.36 um).
    writeln!(
        out,
        ".subckt sky130_fd_pr__pfet_01v8 d g s b l=1 w=1 nf=1.0 ad=0 as=0 pd=0 ps=0 nrd=0 nrs=0 sa=0 sb=0 sd=0 mult=1\n\
         x0 d g s b sky130_fd_pr__pfet_01v8_hvt l={{l}} w={{w}} nf={{nf}} ad={{ad}} as={{as}} pd={{pd}} ps={{ps}} nrd={{nrd}} nrs={{nrs}} sa={{sa}} sb={{sb}} sd={{sd}} mult={{mult}}\n\
         .ends"
    )
    .unwrap();
    Ok(out)
}

fn inline_sky130_model(out: &mut String, path: &Path) -> Result<(), String> {
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    let text = read(path)?;
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix(".include ") {
            let target = rest.trim().trim_matches('"').trim_matches('\'');
            let sub = Path::new(target);
            let sub = if sub.is_absolute() {
                sub.to_path_buf()
            } else {
                dir.join(sub)
            };
            inline_sky130_model(out, &sub)?;
        } else if trimmed == "+ rbodymod = 1.0" {
            writeln!(out, "+ rbodymod = 0.0").unwrap();
        } else {
            writeln!(out, "{line}").unwrap();
        }
    }
    Ok(())
}
