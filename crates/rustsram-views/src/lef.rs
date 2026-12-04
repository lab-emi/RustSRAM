// SPDX-License-Identifier: Apache-2.0
//! The abstract of a macro for place and route.
//!
//! Signal pins are the stubs on the bottom edge; supply pins are the vertical stripes.
//! Every routing layer the macro draws on is obstructed over the whole outline, except
//! around the pins of that layer, so a router sees the pins as the only way in.
//!
//! Along the edge that carries the pins of a layer, up to the top of the pins plus the
//! layer's clearance (the band), the abstract follows the layout instead: a pin is all of
//! its own metal in the band, and the obstruction there is the other metal as drawn (the
//! router keeps its own spacing to an obstruction, as to any metal). A router whose tracks
//! are not those of the macro needs the room beside a pin to reach it: pins 0.96 um apart
//! on Metal2 left 0.24 um of free space on each side under the blanket, and RustROAD (EZ130
//! tracks 0.42 um apart) found no legal access to some of them; with the other metal grown
//! by the clearance it still found none to a pin 0.28 um from a foreign shape. Above the
//! band, and on layers whose pins are not all on the bottom edge, the blanket stays.

use std::collections::BTreeMap;
use std::fmt::Write;

use rustsram_gen::netlist::{PortDir, PortKind};
use rustsram_gen::physical::Macro;
use rustsram_tech::{Dbu, Rect, Tech, geom};

/// Most rectangles one routing layer of the layout may flatten into for the pin band.
const BAND_RECTS: usize = 8_000_000;

/// The band along the pin edge of one routing layer.
struct Band {
    /// Upper edge of the band.
    top: Dbu,
    /// Shapes of the layer in the band that touch no pin.
    others: Vec<Rect>,
    /// For each pin of the layer (index into the macro's pins): its rectangles and the
    /// metal in the band that touches them.
    pins: BTreeMap<usize, Vec<Rect>>,
}

/// The band of a routing layer whose pins all stand on the bottom edge; `None` for any
/// other layer, or when the layout cannot be flattened within the budget (the blanket is
/// then written, which is never wrong, only harder to reach).
fn band(m: &Macro, tech: &Tech, layer: &str, clearance: Dbu, outline: Rect) -> Option<Band> {
    let on_layer: Vec<usize> = (0..m.pins.len())
        .filter(|&i| m.pins[i].layer == layer)
        .collect();
    let rects = |i: usize| m.pins[i].rects.iter();
    if on_layer.is_empty()
        || on_layer
            .iter()
            .any(|&i| rects(i).any(|r| r.y0 != outline.y0))
    {
        return None;
    }
    let top = on_layer
        .iter()
        .flat_map(|&i| rects(i))
        .map(|r| r.y1)
        .max()?
        + clearance;
    if top >= outline.y1 {
        return None;
    }
    let area = Rect::new(outline.x0, outline.y0, outline.x1, top);
    let shapes = m
        .layout
        .flat_rects(m.top, tech.drawing(layer), BAND_RECTS)
        .ok()?;
    let mut pins: BTreeMap<usize, Vec<Rect>> = on_layer
        .iter()
        .map(|&i| (i, rects(i).copied().collect()))
        .collect();
    let mut others = Vec::new();
    for s in shapes.iter().filter(|s| s.overlaps(&area)) {
        // Metal that touches a pin is the pin's own net: anything else touching it would
        // short the pin.
        match on_layer.iter().find(|&&i| rects(i).any(|r| r.touches(s))) {
            Some(&i) => pins.get_mut(&i).unwrap().extend(s.intersection(&area)),
            None => others.push(*s),
        }
    }
    // A rectangle inside another of the same pin adds nothing.
    for rects in pins.values_mut() {
        rects.sort_by_key(|r| (r.x0, r.y0, r.x1, r.y1));
        rects.dedup();
        let all = rects.clone();
        rects.retain(|r| !all.iter().any(|o| o != r && o.contains(r)));
    }
    Some(Band { top, others, pins })
}

/// The obstruction of one routing layer.
fn obstruction(
    m: &Macro,
    band: Option<&Band>,
    layer: &str,
    clearance: Dbu,
    outline: Rect,
) -> Vec<Rect> {
    let Some(band) = band else {
        let holes: Vec<Rect> = m
            .pins
            .iter()
            .filter(|p| p.layer == layer)
            .flat_map(|p| p.rects.iter().map(|r| r.grown(clearance)))
            .collect();
        return geom::subtract(outline, &holes);
    };
    let area = Rect::new(outline.x0, outline.y0, outline.x1, band.top);
    let pins: Vec<Rect> = band.pins.values().flatten().copied().collect();
    let mut out = vec![Rect::new(outline.x0, band.top, outline.x1, outline.y1)];
    for s in &band.others {
        if let Some(g) = s.intersection(&area) {
            out.extend(geom::subtract(g, &pins));
        }
    }
    out
}

fn rect(s: &mut String, tech: &Tech, r: &Rect, indent: &str) {
    writeln!(
        s,
        "{indent}RECT {} {} {} {} ;",
        tech.um(r.x0),
        tech.um(r.y0),
        tech.um(r.x1),
        tech.um(r.y1)
    )
    .unwrap();
}

/// Writes the LEF of a macro.
pub fn write(m: &Macro, tech: &Tech) -> String {
    let mut s = String::new();
    let outline = Rect::new(0, 0, m.floorplan.width, m.floorplan.height);
    writeln!(
        s,
        "# Abstract of {}. Generated by RustSRAM; do not edit.",
        m.name
    )
    .unwrap();
    writeln!(s, "VERSION 5.7 ;").unwrap();
    writeln!(s, "BUSBITCHARS \"[]\" ;").unwrap();
    writeln!(s, "DIVIDERCHAR \"/\" ;").unwrap();
    writeln!(s).unwrap();
    writeln!(s, "MACRO {}", m.name).unwrap();
    writeln!(s, "  CLASS BLOCK ;").unwrap();
    writeln!(s, "  ORIGIN 0 0 ;").unwrap();
    writeln!(s, "  FOREIGN {} 0 0 ;", m.name).unwrap();
    writeln!(
        s,
        "  SIZE {} BY {} ;",
        tech.um(outline.x1),
        tech.um(outline.y1)
    )
    .unwrap();
    writeln!(s, "  SYMMETRY X Y ;").unwrap();
    let highest = m.wires.iter().map(|w| w.layer).max().unwrap_or(0).max(
        m.pins
            .iter()
            .filter_map(|p| tech.routing_layer(&p.layer))
            .map(|(i, _)| i)
            .max()
            .unwrap_or(0),
    );
    let layers: Vec<(&str, Dbu, Option<Band>)> = tech
        .routing
        .iter()
        .take(highest + 1)
        .map(|layer| {
            let clearance = layer.wide_space.max(layer.space);
            let b = band(m, tech, &layer.name, clearance, outline);
            (layer.name.as_str(), clearance, b)
        })
        .collect();
    for (i, pin) in m.pins.iter().enumerate() {
        writeln!(s, "  PIN {}", pin.name).unwrap();
        let dir = match pin.dir {
            PortDir::Input => "INPUT",
            PortDir::Output => "OUTPUT",
            PortDir::Inout => "INOUT",
        };
        writeln!(s, "    DIRECTION {dir} ;").unwrap();
        let usage = match pin.kind {
            PortKind::Signal => "SIGNAL",
            PortKind::Clock => "CLOCK",
            PortKind::Power => "POWER",
            PortKind::Ground => "GROUND",
        };
        writeln!(s, "    USE {usage} ;").unwrap();
        if matches!(pin.kind, PortKind::Power | PortKind::Ground) {
            writeln!(s, "    SHAPE ABUTMENT ;").unwrap();
        }
        writeln!(s, "    PORT").unwrap();
        writeln!(s, "      LAYER {} ;", pin.layer).unwrap();
        let own = layers
            .iter()
            .find(|(name, _, _)| *name == pin.layer)
            .and_then(|(_, _, b)| b.as_ref())
            .and_then(|b| b.pins.get(&i));
        for r in own.unwrap_or(&pin.rects) {
            rect(&mut s, tech, r, "        ");
        }
        writeln!(s, "    END").unwrap();
        writeln!(s, "  END {}", pin.name).unwrap();
    }
    writeln!(s, "  OBS").unwrap();
    for (name, clearance, b) in &layers {
        writeln!(s, "    LAYER {name} ;").unwrap();
        for r in obstruction(m, b.as_ref(), name, *clearance, outline) {
            rect(&mut s, tech, &r, "      ");
        }
    }
    writeln!(s, "  END").unwrap();
    writeln!(s, "END {}", m.name).unwrap();
    writeln!(s).unwrap();
    writeln!(s, "END LIBRARY").unwrap();
    s
}
