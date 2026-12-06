// SPDX-License-Identifier: Apache-2.0
//! Artwork added around published SRAM primitives to expose the array's routing layers.

use rustsram_tech::{BitcellKit, Dbu, KitAssembly, Point, Rect, Tech, Trans};

use crate::{Cell, CellError, Geometry, Inst, Library};

fn stack(tech: &Tech, cell: &mut Cell, at: Point, from: usize, to: usize) {
    let grid = tech.manufacturing_grid;
    for level in from..=to {
        let layer = &tech.routing[level];
        let mut size = layer.width.max(layer.min_area.isqrt());
        if size * size < layer.min_area {
            size += 1;
        }
        if level > from {
            let via = tech.via_above(level - 1).expect("bound via");
            let half = via.size / 2;
            cell.rect(
                tech.drawing(&via.name),
                Rect::centered(at.x, at.y, half, half),
            );
            size = size.max(via.size + 2 * via.enc_above.max(via.endcap_above));
        }
        if level < to {
            let via = tech.via_above(level).expect("bound via");
            size = size.max(via.size + 2 * via.enc_below.max(via.endcap_below));
        }
        let half = ((size + 2 * grid - 1) / (2 * grid)) * grid;
        cell.rect(
            tech.drawing(&layer.name),
            Rect::centered(at.x, at.y, half, half),
        );
    }
}

pub(crate) fn assemble(
    tech: &Tech,
    kit: &BitcellKit,
    layout: &mut Library,
    assembly: &KitAssembly,
) -> Result<(), CellError> {
    match assembly {
        KitAssembly::Gf180 { pair, tap } => gf180(tech, kit, layout, pair, tap),
        KitAssembly::Sky130 => sky130(tech, kit, layout),
    }
}

fn sky130(tech: &Tech, kit: &BitcellKit, layout: &mut Library) -> Result<(), CellError> {
    let invalid = |message| CellError::Cell {
        cell: kit.block.clone(),
        message,
    };
    if kit.block_rows != 1 || kit.block_columns != 1 || kit.block_pitch != [26000, 10000] {
        return Err(invalid(
            "SKY130 requires a 26 by 10 µm single-cell tile".into(),
        ));
    }
    if ![
        "nwell", "diff", "tap", "nsdm", "psdm", "poly", "npc", "licon1", "li1", "mcon", "met1",
        "via", "met2", "via2", "met3",
    ]
    .iter()
    .all(|l| tech.layers.contains_key(*l))
        || tech.routing.len() < 4
        || (0..3).any(|l| tech.via_above(l).is_none())
    {
        return Err(invalid("incomplete SKY130 transistor or via stack".into()));
    }
    let [width, height] = kit.block_pitch;
    let mut tile = Cell::new(&kit.block);
    let wl = kit.wordline_offsets.first().copied().unwrap_or(0);
    const Q: Dbu = 1000;
    const QB: Dbu = 2000;
    const GROUND: Dbu = 8000;
    const POWER: Dbu = 9000;
    let metal2 = tech.drawing("met2");
    for (x0, x1, y) in [
        (4300, 22600, Q),
        (4300, 22600, QB),
        (0, width, wl),
        (500, 24000, GROUND),
        (500, 16000, POWER),
    ] {
        tile.rect(metal2, Rect::new(x0, y - 150, x1, y + 150));
    }
    tile.rect(tech.drawing("nwell"), Rect::new(7050, 1750, 13350, 5380));

    // Each drain, gate, and source lands on a distinct vertical Metal1 lane. Its
    // horizontal Metal2 bus connects only at the lane's via; the bitlines stay on
    // Metal1 across the full height of the tile.
    let y = 4400;
    let gate_y = 5600;
    let devices = [
        (5400, 420, false, [None, Some(wl), Some(Q)]),
        (8600, 420, true, [Some(Q), Some(QB), Some(POWER)]),
        (11800, 420, true, [Some(QB), Some(Q), Some(POWER)]),
        (15000, 840, false, [Some(Q), Some(QB), Some(GROUND)]),
        (18200, 840, false, [Some(QB), Some(Q), Some(GROUND)]),
        (21400, 420, false, [None, Some(wl), Some(QB)]),
    ];
    let to_bus = |tile: &mut Cell, at: Point, bus: Dbu| {
        tile.rect(
            tech.drawing("met1"),
            Rect::new(
                at.x - 130,
                at.y.min(bus) - 130,
                at.x + 130,
                at.y.max(bus) + 130,
            ),
        );
        stack(tech, tile, Point::new(at.x, bus), 1, 2);
    };
    for (x, w, pmos, buses) in devices {
        let diff = Rect::centered(x, y, 1050, w / 2);
        tile.rect(tech.drawing("diff"), diff);
        let implant = if pmos { "psdm" } else { "nsdm" };
        tile.rect(
            tech.drawing(implant),
            Rect::new(diff.x0 - 200, diff.y0 - 200, diff.x1 + 200, diff.y1 + 200),
        );
        let poly = tech.drawing("poly");
        tile.rect(poly, Rect::new(x - 75, y - w / 2 - 300, x + 75, gate_y));
        tile.rect(poly, Rect::centered(x, gate_y, 200, 200));
        tile.rect(tech.drawing("npc"), Rect::centered(x, gate_y, 360, 360));

        for (at, bus) in [
            Point::new(x - 650, y),
            Point::new(x, gate_y),
            Point::new(x + 650, y),
        ]
        .into_iter()
        .zip(buses)
        {
            sky130_contact(tech, &mut tile, at);
            if let Some(bus) = bus {
                to_bus(&mut tile, at, bus);
            } else {
                tile.rect(
                    tech.drawing("met1"),
                    Rect::new(at.x - 130, 0, at.x + 130, height),
                );
            }
        }
        if pmos {
            let at = Point::new(x + 650, 2500);
            sky130_tap(tech, &mut tile, at, "nsdm");
            to_bus(&mut tile, at, POWER);
        }
    }
    let at = Point::new(23400, y);
    sky130_tap(tech, &mut tile, at, "psdm");
    to_bus(&mut tile, at, GROUND);
    layout.add(tile);

    let mut edge = Cell::new(&kit.edge);
    edge.rect(metal2, Rect::new(kit.wordline_end, wl - 150, 150, wl + 150));
    layout.add(edge);
    let mut power = Cell::new(&kit.power);
    for supply in &kit.straps {
        let y = match supply.supply.as_str() {
            "ground" => GROUND,
            "power" => POWER,
            other => return Err(invalid(format!("unknown SKY130 tap supply {other}"))),
        };
        let x = (supply.x0 + supply.x1) / 2;
        stack(tech, &mut power, Point::new(x, y), 2, 3);
        power.rect(
            tech.drawing(&kit.strap_layer),
            Rect::new(supply.x0, kit.strap_span[0], supply.x1, kit.strap_span[1]),
        );
    }
    layout.add(power);
    Ok(())
}

fn sky130_contact(tech: &Tech, tile: &mut Cell, at: Point) {
    tile.rect(tech.drawing("licon1"), Rect::centered(at.x, at.y, 85, 85));
    stack(tech, tile, at, 0, 1);
}

fn sky130_tap(tech: &Tech, tile: &mut Cell, at: Point, implant: &str) {
    tile.rect(tech.drawing("tap"), Rect::centered(at.x, at.y, 240, 240));
    tile.rect(tech.drawing(implant), Rect::centered(at.x, at.y, 440, 440));
    sky130_contact(tech, tile, at);
}

fn gf180(
    tech: &Tech,
    kit: &BitcellKit,
    layout: &mut Library,
    pair: &str,
    tap: &str,
) -> Result<(), CellError> {
    let invalid = |message| CellError::Cell {
        cell: kit.block.clone(),
        message,
    };
    if kit.block_rows != 2 || kit.block_columns != 2 || kit.block_pitch != [9000, 9000] {
        return Err(invalid(
            "GF180 requires two 3 µm bitcell columns and one tap column".into(),
        ));
    }
    let pair = layout
        .id(pair)
        .ok_or_else(|| invalid(format!("missing bitcell master {pair}")))?;
    let tap = layout
        .id(tap)
        .ok_or_else(|| invalid(format!("missing tap master {tap}")))?;
    let bit = layout
        .cell(pair)
        .insts
        .first()
        .ok_or_else(|| invalid("empty bitcell pair".into()))?
        .cell;
    // Both centre contacts in this foundry bitcell have 40 nm of lateral
    // COMP enclosure. Widen their diffusion fingers to 70 nm inside the space
    // between the gates, keeping the channel geometry at both gates intact.
    for shape in &mut layout.cell_mut(bit).shapes {
        if shape.layer == tech.drawing("COMP")
            && let Geometry::Polygon(points) = &mut shape.geometry
        {
            for point in points {
                point.x = match point.x {
                    1350 => 1320,
                    1650 => 1680,
                    x => x,
                };
            }
        }
    }
    if tech.routing.len() < 4 || (0..3).any(|level| tech.via_above(level).is_none()) {
        return Err(invalid(
            "GF180 bitcell assembly requires Metal1 through Metal4".into(),
        ));
    }
    let mut block = Cell::new(&kit.block);
    for (cell, x, y) in [(pair, 0, -2250), (pair, 3000, -2250), (tap, 6000, 2250)] {
        block.insts.push(Inst {
            cell,
            trans: Trans::shift(x, y),
            array: None,
        });
    }
    layout.add(block);

    // The foundry pair carries the word lines on Poly2 and the substrate rails on
    // Metal1. Bring each word line out through its own Poly2 contact and via stack.
    let mut edge = Cell::new(&kit.edge);
    let edge_x = -950;
    let wordline = kit.wordline_offsets.first().copied().unwrap_or(0);
    for y in [wordline, kit.row_pitch - wordline] {
        stack(tech, &mut edge, Point::new(edge_x, y), 0, 2);
        edge.rect(tech.drawing("Contact"), Rect::centered(edge_x, y, 110, 110));
        edge.rect(
            tech.drawing("Poly2"),
            Rect::new(edge_x - 200, y - 300, 150, y + 300),
        );
        edge.rect(
            tech.drawing(&kit.wordline_layer),
            Rect::new(kit.wordline_end, y - 200, edge_x + 200, y + 200),
        );
    }
    layout.add(edge);

    // Both supplies are on Metal1. The middle of the tap column clears the dummy
    // bitline metal. A Metal3 jog reaches each of the two separate Metal4 stripes.
    let mut power = Cell::new(&kit.power);
    for supply in &kit.straps {
        let x = (supply.x0 + supply.x1) / 2;
        let ys = match supply.supply.as_str() {
            "ground" => [1260, 3240],
            "power" => [-2250, 6750],
            other => return Err(invalid(format!("unknown GF180 tap supply {other}"))),
        };
        for y in ys {
            let tap_x = 7500;
            stack(tech, &mut power, Point::new(tap_x, y), 0, 2);
            stack(tech, &mut power, Point::new(x, y), 2, 3);
            power.rect(
                tech.drawing("Metal3"),
                Rect::new(x.min(tap_x) - 190, y - 190, x.max(tap_x) + 190, y + 190),
            );
        }
        power.rect(
            tech.drawing(&kit.strap_layer),
            Rect::new(supply.x0, kit.strap_span[0], supply.x1, kit.strap_span[1]),
        );
    }
    layout.add(power);
    Ok(())
}

/// Legalizes GF180 standard-cell contact landings on Metal1. Imported landings
/// at the 340 nm narrow-line boundary get a wider shoulder where spacing allows.
pub(crate) fn gf180_contact_ends(tech: &Tech, cell: &mut Cell) {
    let contact = tech.drawing("Contact");
    let metal = tech.drawing("Metal1");
    let space = tech.routing[0].space;
    if cell.name == "gf180mcu_fd_sc_mcu7t5v0__latrnq_1" {
        // The elbow next to the reset contact landing has 230 nm spacing on
        // both sides of that landing. Move the elbow left by one grid increment
        // to make room for a wider landing without narrowing the elbow.
        let elbow = [(7315, 1790), (7315, 2195), (7545, 2020), (7545, 2535)];
        for shape in cell.shapes.iter_mut().filter(|shape| shape.layer == metal) {
            if let Geometry::Polygon(points) = &mut shape.geometry
                && elbow
                    .iter()
                    .all(|&(x, y)| points.contains(&Point::new(x, y)))
            {
                for p in points.iter_mut().filter(|p| elbow.contains(&(p.x, p.y))) {
                    p.x -= tech.manufacturing_grid;
                }
            }
        }
    }
    let cuts: Vec<_> = cell
        .shapes
        .iter()
        .filter_map(|shape| {
            if shape.layer != contact {
                return None;
            }
            match shape.geometry {
                Geometry::Rect(r) => Some(r),
                _ => None,
            }
        })
        .collect();
    let shapes: Vec<_> = cell
        .shapes
        .iter()
        .filter(|shape| shape.layer == metal)
        .collect();
    let rectangles: Vec<_> = shapes
        .iter()
        .map(|shape| shape.rects().unwrap_or_default())
        .collect();
    let mut patches: Vec<Rect> = Vec::new();
    for (index, shape) in shapes.into_iter().enumerate() {
        let rect;
        let ring = match &shape.geometry {
            Geometry::Polygon(points) => points.as_slice(),
            Geometry::Rect(r) => {
                rect = [
                    Point::new(r.x0, r.y0),
                    Point::new(r.x1, r.y0),
                    Point::new(r.x1, r.y1),
                    Point::new(r.x0, r.y1),
                ];
                &rect
            }
            Geometry::Path { .. } => continue,
        };
        let n = ring.len();
        let area: i128 = (0..n)
            .map(|i| {
                let (a, b) = (ring[i], ring[(i + 1) % n]);
                i128::from(a.x) * i128::from(b.y) - i128::from(a.y) * i128::from(b.x)
            })
            .sum();
        for i in 0..n {
            let [p, a, b, q] = [(i + n - 1) % n, i, (i + 1) % n, (i + 2) % n].map(|j| ring[j]);
            let (horizontal, ax, ay, bx, by, px, py, qx, qy) = if a.y == b.y {
                (true, a.x, a.y, b.x, b.y, p.x, p.y, q.x, q.y)
            } else {
                (false, a.y, a.x, b.y, b.x, p.y, p.x, q.y, q.x)
            };
            if ax == bx
                || ay != by
                || ax != px
                || bx != qx
                || (ax - bx).abs() > 340
                || (py - ay).abs().min((qy - by).abs()) < 240
            {
                continue;
            }
            let inward = (py - ay).signum();
            let turn = (bx - ax).signum() * inward * if horizontal { 1 } else { -1 };
            if i128::from(turn) != area.signum() || (qy - by).signum() != inward {
                continue;
            }
            let mut extension = 0;
            for cut in &cuts {
                let (lo, hi, low, high) = if horizontal {
                    (cut.x0, cut.x1, cut.y0, cut.y1)
                } else {
                    (cut.y0, cut.y1, cut.x0, cut.x1)
                };
                let gap = if inward > 0 { low - ay } else { ay - high };
                if lo >= ax.min(bx) && hi <= ax.max(bx) && (0..60).contains(&gap) {
                    extension = extension.max(60 - gap);
                }
            }
            if extension == 0 {
                continue;
            }
            if (ax - bx).abs() == 340 {
                // Continue the shoulder for the entire side of the landing,
                // avoiding a short jog or a notch at its end.
                let delta = tech.manufacturing_grid * (bx - ax).signum();
                let shoulders = [(ax, px - delta, py), (bx, qx + delta, qy)];
                let patch = shoulders
                    .into_iter()
                    .map(|(start, side, end)| {
                        if horizontal {
                            Rect::new(start, ay, side, end)
                        } else {
                            Rect::new(ay, start, end, side)
                        }
                    })
                    .find(|patch| {
                        let spacing2 = i128::from(space).pow(2);
                        rectangles.iter().enumerate().all(|(other, rects)| {
                            rects.iter().all(|r| {
                                let gap = patch.dist2(r);
                                (index == other && gap == 0) || gap >= spacing2
                            })
                        }) && patches
                            .iter()
                            .all(|p| patch.touches(p) || patch.dist2(p) >= spacing2)
                    });
                if let Some(patch) = patch {
                    patches.push(patch);
                    continue;
                }
            }
            let outside = ay - inward * extension;
            let inside = ay + inward * tech.manufacturing_grid;
            patches.push(if horizontal {
                Rect::new(ax, outside, bx, inside)
            } else {
                Rect::new(outside, ax, inside, bx)
            });
        }
    }
    for patch in patches {
        cell.rect(metal, patch);
    }
}
