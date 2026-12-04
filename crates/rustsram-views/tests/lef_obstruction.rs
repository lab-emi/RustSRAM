// SPDX-License-Identifier: Apache-2.0
//! The LEF abstract along the pin edge: a pin is its own metal there, the obstruction is
//! the other metal as drawn, and the blanket covers the rest. Needs the
//! installed PDK:
//! `RUSTSRAM_PDK_ROOT=... cargo test -p rustsram-views --test lef_obstruction -- --ignored`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use rustsram_cells::LeafLibrary;
use rustsram_gen::physical::{PhysicalOptions, implement};
use rustsram_gen::regfile::{self, RegfileOptions};
use rustsram_spec::MemorySpec;
use rustsram_tech::{Rect, Tech, geom};

fn rect(words: &[&str], tech: &Tech) -> Rect {
    let v: Vec<i64> = words[1..5]
        .iter()
        .map(|w| (w.parse::<f64>().unwrap() * tech.dbu_per_um as f64).round() as i64)
        .collect();
    Rect::new(v[0], v[1], v[2], v[3])
}

/// The port rectangles of every pin on `layer`, and the OBS rectangles of `layer`.
fn read(lef: &str, layer: &str, tech: &Tech) -> (BTreeMap<String, Vec<Rect>>, Vec<Rect>) {
    let mut pins: BTreeMap<String, Vec<Rect>> = BTreeMap::new();
    let mut obs = Vec::new();
    let (mut pin, mut current, mut in_obs) = (None::<String>, None::<String>, false);
    for line in lef.lines() {
        let words: Vec<&str> = line.split_whitespace().collect();
        match words.as_slice() {
            ["PIN", name] => pin = Some(name.to_string()),
            ["END", name] if pin.as_deref() == Some(*name) => pin = None,
            ["OBS"] => in_obs = true,
            ["LAYER", name, ..] => current = Some(name.to_string()),
            ["RECT", ..] if current.as_deref() == Some(layer) => {
                if in_obs {
                    obs.push(rect(&words, tech));
                } else if let Some(p) = &pin {
                    pins.entry(p.clone()).or_default().push(rect(&words, tech));
                }
            }
            _ => {}
        }
    }
    (pins, obs)
}

fn covered(r: &Rect, cover: &[Rect]) -> bool {
    geom::subtract(*r, cover).is_empty()
}

#[test]
#[ignore = "needs the installed PDK"]
fn the_pin_band_follows_the_layout() {
    let root = PathBuf::from(std::env::var("RUSTSRAM_PDK_ROOT").expect("RUSTSRAM_PDK_ROOT"));
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let tech = Tech::load(&dir.join("tech/ihp-sg13g2.toml")).unwrap();
    let cells = LeafLibrary::load_stdcells(&tech, &root).unwrap();
    let spec = MemorySpec::from_file(&dir.join("specs/rf_8x4_1r1w.toml")).unwrap();
    let rf = regfile::build(&spec, &tech, RegfileOptions::default()).unwrap();
    let m = implement(rf, &tech, &cells, &PhysicalOptions::default()).unwrap();
    let lef = rustsram_views::lef::write(&m, &tech);
    let outline = Rect::new(0, 0, m.floorplan.width, m.floorplan.height);
    let signal: Vec<_> = m
        .pins
        .iter()
        .filter(|p| p.rects.iter().all(|r| r.y0 == 0))
        .collect();
    assert!(!signal.is_empty(), "no pin on the bottom edge");
    let layer = signal[0].layer.clone();
    let (_, routing) = tech.routing_layer(&layer).unwrap();
    let clearance = routing.wide_space.max(routing.space);
    let (ports, obs) = read(&lef, &layer, &tech);
    let drawn: Vec<(&str, Rect)> = m
        .pins
        .iter()
        .filter(|p| p.layer == layer)
        .flat_map(|p| p.rects.iter().map(move |r| (p.name.as_str(), *r)))
        .collect();
    let top = drawn.iter().map(|(_, r)| r.y1).max().unwrap() + clearance;
    let band = Rect::new(outline.x0, outline.y0, outline.x1, top);
    let shapes = m
        .layout
        .flat_rects(m.top, tech.drawing(&layer), 1_000_000)
        .unwrap();
    let all_ports: Vec<Rect> = ports.values().flatten().copied().collect();
    // Every port is the pin's drawn rectangle or metal of the layout that touches it.
    for (name, rects) in &ports {
        let own: Vec<Rect> = drawn
            .iter()
            .filter(|(n, _)| n == name)
            .map(|(_, r)| *r)
            .collect();
        for r in rects {
            let real = own.contains(r)
                || shapes
                    .iter()
                    .any(|s| s.contains(r) && own.iter().any(|o| o.touches(s)));
            assert!(real, "port of {name} at {r:?} is not the pin's metal");
        }
    }
    // Nothing obstructs a port.
    for p in &all_ports {
        assert!(
            obs.iter().all(|o| !o.overlaps(p)),
            "obstruction over the port at {p:?}"
        );
    }
    // Above the band, the whole outline.
    assert!(covered(
        &Rect::new(outline.x0, top, outline.x1, outline.y1),
        &obs
    ));
    // In the band, every shape that touches no pin.
    let mut checked = 0;
    for s in shapes.iter().filter(|s| s.overlaps(&band)) {
        if drawn.iter().any(|(_, r)| r.touches(s)) {
            continue;
        }
        if let Some(g) = s.intersection(&band) {
            for need in geom::subtract(g, &all_ports) {
                assert!(covered(&need, &obs), "metal near {need:?} not obstructed");
                checked += 1;
            }
        }
    }
    // The room beside each pin that the blanket used to close.
    let free = drawn
        .iter()
        .filter(|(_, p)| {
            let probe = Rect::new(p.x1 + clearance, p.y0, p.x1 + clearance + 1, p.y0 + 1);
            obs.iter().all(|o| !o.overlaps(&probe))
        })
        .count();
    println!(
        "{} pins on {layer}, {checked} obstruction pieces checked, {free} pins with room beside them",
        drawn.len()
    );
    assert!(free > 0, "every pin is still closed in");
}
