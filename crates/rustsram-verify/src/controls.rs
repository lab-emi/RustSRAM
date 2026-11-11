// SPDX-License-Identifier: Apache-2.0
//! Layouts with one injected defect. Every gate must reject the defect it is paired with;
//! a gate that accepts its control proves nothing about the macro it also accepted.
//!
//! The defects are built from the macro's own routing, so each one is a mistake a
//! generator could plausibly make: a wire too close to another, a missing cut, a bridge
//! between two nets, a long wire on a gate input, a layer flooded with metal.

use rustsram_cells::{Geometry, Library};
use rustsram_gen::netlist::{PortDir, PortKind};
use rustsram_gen::physical::Macro;
use rustsram_tech::{Dir, Rect, Tech};

/// The kinds of injected defect.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Defect {
    /// A copy of a wire at half the minimum spacing from it.
    Spacing,
    /// A cut of a signal net removed: an open.
    Open,
    /// A bridge between wires of two different nets: a short.
    Short,
    /// A stray shape smaller than the minimum area of its layer.
    MinArea,
    /// A large plate on an input pin: a collecting area far above what its gates allow.
    Antenna,
    /// A routing layer covered completely.
    Density,
}

impl Defect {
    /// A name for files and reports.
    pub fn name(self) -> &'static str {
        match self {
            Defect::Spacing => "spacing",
            Defect::Open => "open",
            Defect::Short => "short",
            Defect::MinArea => "min_area",
            Defect::Antenna => "antenna",
            Defect::Density => "density",
        }
    }
}

/// The layout of `m` with one defect. `None` if the macro has no place for the defect (for
/// example no two neighbouring wires of different nets).
pub fn inject(m: &Macro, tech: &Tech, defect: Defect) -> Option<Library> {
    let mut layout = m.layout.clone();
    let supplies = [m.design.vdd, m.design.vss];
    let signal = |net| !supplies.contains(&net);
    match defect {
        Defect::Spacing => {
            // The longest signal wire above the pin layer, copied sideways.
            let w = m
                .wires
                .iter()
                .filter(|w| w.layer >= 1 && signal(w.net))
                .max_by_key(|w| w.rect.width().max(w.rect.height()))?;
            let layer = &tech.routing[w.layer];
            let shift = layer.width + layer.space / 2;
            let copy = if layer.dir == Dir::Vertical {
                w.rect.shifted(shift, 0)
            } else {
                w.rect.shifted(0, shift)
            };
            layout.cell_mut(m.top).rect(tech.drawing(&layer.name), copy);
        }
        Defect::Open => {
            let cut = m.cuts.iter().find(|c| signal(c.net))?;
            let layer = tech.drawing(&tech.vias[cut.via].name);
            let top = layout.cell_mut(m.top);
            let at = top
                .shapes
                .iter()
                .position(|s| s.layer == layer && s.geometry == Geometry::Rect(cut.rect))?;
            top.shapes.remove(at);
        }
        Defect::Short => {
            // Two wires of different signal nets on neighbouring tracks of one layer, joined
            // by a strap of the layer's wire width.
            let mut found = None;
            'search: for (index, layer) in tech.routing.iter().enumerate().skip(1) {
                let vertical = layer.dir == Dir::Vertical;
                let pitch = if vertical {
                    tech.grid.pitch_x
                } else {
                    tech.grid.pitch_y
                };
                let mut wires: Vec<_> = m
                    .wires
                    .iter()
                    .filter(|w| w.layer == index && signal(w.net))
                    .collect();
                wires.sort_by_key(|w| {
                    if vertical {
                        (w.rect.x0, w.rect.y0)
                    } else {
                        (w.rect.y0, w.rect.x0)
                    }
                });
                for (i, a) in wires.iter().enumerate() {
                    for b in &wires[i + 1..] {
                        let (gap_across, overlap) = if vertical {
                            (
                                b.rect.x0 - a.rect.x1,
                                a.rect.y1.min(b.rect.y1) - a.rect.y0.max(b.rect.y0),
                            )
                        } else {
                            (
                                b.rect.y0 - a.rect.y1,
                                a.rect.x1.min(b.rect.x1) - a.rect.x0.max(b.rect.x0),
                            )
                        };
                        if gap_across > 2 * pitch {
                            break;
                        }
                        if gap_across > 0 && overlap >= layer.width && a.net != b.net {
                            let strap = if vertical {
                                let y = a.rect.y0.max(b.rect.y0);
                                Rect::new(a.rect.x1, y, b.rect.x0, y + layer.width)
                            } else {
                                let x = a.rect.x0.max(b.rect.x0);
                                Rect::new(x, a.rect.y1, x + layer.width, b.rect.y0)
                            };
                            found = Some((tech.drawing(&layer.name), strap));
                            break 'search;
                        }
                    }
                }
            }
            let (layer, strap) = found?;
            layout.cell_mut(m.top).rect(layer, strap);
        }
        Defect::MinArea => {
            // A square of the wire width, left of the macro where it touches nothing.
            let layer = tech.routing.get(1)?;
            let at = Rect::new(
                -4 * layer.width,
                4 * layer.width,
                -3 * layer.width,
                5 * layer.width,
            );
            if (at.area() as i64) >= layer.min_area {
                return None;
            }
            layout.cell_mut(m.top).rect(tech.drawing(&layer.name), at);
        }
        Defect::Antenna => {
            // Below the macro edge: the stub of an input pin is extended, taken up to the
            // highest routing layer through a stack of cuts, and ends in a plate there. A
            // plate on a lower layer would not do: the pin's own route may reach its gates
            // only through a higher layer, and metal that is not yet connected to a gate
            // when it is etched collects no charge for it.
            let port = m
                .design
                .ports
                .iter()
                .find(|p| p.dir == PortDir::Input && p.kind == PortKind::Signal)?;
            let pin = m.pins.iter().find(|p| p.name == port.name)?;
            let stub = pin.rects.first()?;
            let (index, layer) = tech.routing_layer(&pin.layer)?;
            let um = tech.dbu_per_um;
            let centre = stub.center().x;
            let top = layout.cell_mut(m.top);
            top.rect(
                tech.drawing(&layer.name),
                Rect::new(stub.x0, -2 * um, stub.x1, stub.y0),
            );
            for i in index..tech.routing.len() - 1 {
                let via = tech.via_above(i)?;
                top.rect(
                    tech.drawing(&via.name),
                    Rect::centered(centre, -um, via.size / 2, via.size / 2),
                );
                top.rect(
                    tech.drawing(&tech.routing[i + 1].name),
                    Rect::centered(centre, -um, via.size, via.size),
                );
            }
            let highest = tech.routing.last()?;
            top.rect(
                tech.drawing(&highest.name),
                Rect::new(centre - 30 * um, -62 * um, centre + 30 * um, -um),
            );
        }
        Defect::Density => {
            let layer = &tech.routing[m
                .wires
                .iter()
                .map(|w| w.layer)
                .max()?
                .min(tech.routing.len() - 1)];
            layout.cell_mut(m.top).rect(
                tech.drawing(&layer.name),
                Rect::new(0, 0, m.floorplan.width, m.floorplan.height),
            );
        }
    }
    Some(layout)
}
