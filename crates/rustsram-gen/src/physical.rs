// SPDX-License-Identifier: Apache-2.0
//! From a placed netlist to a layout: pins, power stripes, routing and the drawn shapes.
//!
//! The drawing rules are derived from the technology description and checked once, before
//! anything is drawn:
//!
//! * a wire is as wide as the layer's wire width and overhangs its end nodes by the end cap
//!   of a cut, or by more where the minimum area asks for it;
//! * a net that touches a layer at a single node gets a pad that is wider than a wire, so
//!   that the minimum area fits between the neighbouring nodes of its track;
//! * cuts sit on nodes.
//!
//! With one free node between different nets along a track (the router's rule) these shapes
//! keep the spacing of the layer; the constructor verifies that arithmetic for the
//! technology at hand and refuses to draw otherwise.

use std::collections::BTreeMap;

use rustsram_cells::{Cell, CellId, KitLibrary, LeafLibrary, Library};
use rustsram_tech::{Dbu, Dir, GdsLayer, Point, Rect, Tech, Trans};

use crate::GenError;
use crate::access::{Access, PinLayerIndex, instance_trans};
use crate::netlist::{BlockKind, Design, NetId, PinHint, PortDir, PortKind};
use crate::place::{Floorplan, place, place_sram};
use crate::regfile::{PlanColumn, Regfile};
use crate::route::{NetRoute, NetTask, RouteGrid, RouteOptions, RouteStats, Router, Terminal};
use crate::sram::Sram;

/// Choices of the physical implementation.
#[derive(Clone, Copy, Debug)]
pub struct PhysicalOptions {
    /// Router limits.
    pub route: RouteOptions,
    /// Distance between pairs of power stripes, in vertical tracks.
    pub stripe_pitch: u32,
    /// Most routing layers above the pin layer that may be used when the nets do not fit
    /// in `route.layers`.
    pub max_layers: u32,
}

impl Default for PhysicalOptions {
    fn default() -> Self {
        Self {
            route: RouteOptions::default(),
            stripe_pitch: 48,
            max_layers: 4,
        }
    }
}

/// A pin of the finished macro.
#[derive(Clone, Debug)]
pub struct MacroPin {
    /// Port name.
    pub name: String,
    /// Direction.
    pub dir: PortDir,
    /// Kind.
    pub kind: PortKind,
    /// Routing layer of the shapes.
    pub layer: String,
    /// Shapes.
    pub rects: Vec<Rect>,
}

/// A drawn wire or pad.
#[derive(Clone, Copy, Debug)]
pub struct Wire {
    /// Index into the routing layers of the technology.
    pub layer: usize,
    /// Shape.
    pub rect: Rect,
    /// Net.
    pub net: NetId,
}

/// A drawn cut.
#[derive(Clone, Copy, Debug)]
pub struct Cut {
    /// Index into the cut layers of the technology.
    pub via: usize,
    /// Shape.
    pub rect: Rect,
    /// Net.
    pub net: NetId,
}

/// A placed and routed macro.
#[derive(Debug)]
pub struct Macro {
    /// Macro name.
    pub name: String,
    /// The netlist with positions, fillers included.
    pub design: Design,
    /// The floorplan.
    pub floorplan: Floorplan,
    /// The layout: the top cell and the leaf cells it places.
    pub layout: Library,
    /// The top cell.
    pub top: CellId,
    /// Pins.
    pub pins: Vec<MacroPin>,
    /// Wires and pads of the routing, pin-layer landings included.
    pub wires: Vec<Wire>,
    /// Cuts of the routing.
    pub cuts: Vec<Cut>,
    /// Router statistics.
    pub stats: RouteStats,
}

/// How shapes are drawn on one routing layer.
#[derive(Clone, Copy, Debug)]
struct Draw {
    vertical: bool,
    half_width: Dbu,
    /// Overhang of a wire beyond its end nodes.
    overhang: Dbu,
    /// Shortest wire that meets the minimum area.
    min_length: Dbu,
    /// Half sizes of the pad of a single node, across and along the track.
    pad_across: Dbu,
    pad_along: Dbu,
    pitch_along: Dbu,
}

fn round_up(v: Dbu, step: Dbu) -> Dbu {
    v.div_euclid(step) * step + if v.rem_euclid(step) == 0 { 0 } else { step }
}

impl Draw {
    fn new(tech: &Tech, index: usize) -> Result<Self, GenError> {
        let layer = &tech.routing[index];
        let grid = tech.manufacturing_grid;
        let vertical = layer.dir == Dir::Vertical;
        let (pitch_along, pitch_across) = if vertical {
            (tech.grid.pitch_y, tech.grid.pitch_x)
        } else {
            (tech.grid.pitch_x, tech.grid.pitch_y)
        };
        // The end cap of every cut that can land on the layer.
        let mut overhang = 0;
        for via in &tech.vias {
            if via.below == layer.name {
                overhang = overhang.max(via.size / 2 + via.endcap_below);
                if layer.width < via.size + 2 * via.enc_below {
                    return Err(GenError::Tech(format!(
                        "{}: a wire does not enclose a {} cut",
                        layer.name, via.name
                    )));
                }
            }
            if via.above == layer.name {
                overhang = overhang.max(via.size / 2 + via.endcap_above);
                if layer.width < via.size + 2 * via.enc_above {
                    return Err(GenError::Tech(format!(
                        "{}: a wire does not enclose a {} cut",
                        layer.name, via.name
                    )));
                }
            }
        }
        let overhang = round_up(overhang, grid);
        let min_length = round_up((layer.min_area + layer.width - 1) / layer.width, 2 * grid);
        let (pad_width, pad_length) = crate::access::pad_size(tech, index);
        let pad_length = pad_length.max(2 * overhang);
        if pad_width > (pitch_across - layer.space).min(layer.wide_width) {
            return Err(GenError::Tech(format!(
                "{}: a pad of the minimum area does not fit between its neighbours",
                layer.name
            )));
        }
        let d = Self {
            vertical,
            half_width: layer.width / 2,
            overhang,
            min_length,
            pad_across: pad_width / 2,
            pad_along: pad_length / 2,
            pitch_along,
        };
        // Two nets with one free node between them, each with its longest overhang.
        let longest = d.pad_along.max(d.extension(2));
        if 2 * pitch_along - 2 * longest < layer.space {
            return Err(GenError::Tech(format!(
                "{}: wire ends of neighbouring nets would be closer than the spacing",
                layer.name
            )));
        }
        if pitch_across - layer.width < layer.space || pitch_across - 2 * d.pad_across < layer.space
        {
            return Err(GenError::Tech(format!(
                "{}: the track pitch is below width plus spacing",
                layer.name
            )));
        }
        if layer.width % (2 * grid) != 0 {
            return Err(GenError::Tech(format!(
                "{}: the wire width cannot be centred on a track",
                layer.name
            )));
        }
        Ok(d)
    }

    /// Overhang of a wire over `nodes` nodes (two or more).
    fn extension(&self, nodes: u32) -> Dbu {
        let span = (nodes as Dbu - 1) * self.pitch_along;
        let need = (self.min_length - span + 1).div_euclid(2);
        self.overhang.max(round_up(need, 5))
    }
}

/// Builds the macro of a register file: placement, power, pins, routing and layout.
///
/// Routing starts with the number of layers in `opts.route.layers`. When the nets do not
/// fit, one more layer is added, up to `opts.max_layers`; the number used is in the
/// statistics, and the LEF blocks only the layers that carry metal.
pub fn implement(
    rf: Regfile,
    tech: &Tech,
    cells: &LeafLibrary,
    opts: &PhysicalOptions,
) -> Result<Macro, GenError> {
    escalate(tech, opts, |options| {
        let mut rf = rf.clone();
        let fp = place(&mut rf, tech, cells)?;
        build(rf.design, fp, tech, cells, None, options)
    })
}

/// Builds the macro of an SRAM: the array of kit blocks with the standard-cell periphery
/// placed around it, power, pins, routing and layout. Layers are added as in [`implement`].
pub fn implement_sram(
    sram: Sram,
    tech: &Tech,
    cells: &LeafLibrary,
    kit: &KitLibrary,
    opts: &PhysicalOptions,
) -> Result<Macro, GenError> {
    escalate(tech, opts, |options| {
        let mut sram = sram.clone();
        let fp = place_sram(&mut sram, tech, cells)?;
        build(sram.design, fp, tech, cells, Some(kit), options)
    })
}

fn escalate(
    tech: &Tech,
    opts: &PhysicalOptions,
    mut attempt: impl FnMut(&PhysicalOptions) -> Result<Macro, GenError>,
) -> Result<Macro, GenError> {
    let most = opts
        .max_layers
        .max(opts.route.layers)
        .min(tech.routing.len().saturating_sub(1) as u32);
    let mut options = *opts;
    loop {
        match attempt(&options) {
            Err(GenError::Route(_)) if options.route.layers < most => options.route.layers += 1,
            other => return other,
        }
    }
}

/// A power stripe: one vertical track of the third layer with a stack of cuts down to every
/// rail of its supply.
#[derive(Clone, Copy, Debug)]
struct Stripe {
    ix: u32,
    ground: bool,
    /// The stripe serves the rails at the bottom of rows `0..=top_row`.
    top_row: u32,
    /// Its last node.
    iy_top: u32,
}

/// The connection of one pin of the array to the routing grid: two nodes that belong to
/// the net, and the metal from them to the pin.
#[derive(Clone, Debug)]
struct Adapter {
    net: u32,
    nodes: [(u32, u32, u32); 2],
    /// Shapes as `(index of the routing layer in the technology, rectangle)`.
    shapes: Vec<(usize, Rect)>,
}

fn build(
    design: Design,
    fp: Floorplan,
    tech: &Tech,
    cells: &LeafLibrary,
    kit: Option<&KitLibrary>,
    opts: &PhysicalOptions,
) -> Result<Macro, GenError> {
    let (px, py) = (tech.grid.pitch_x, tech.grid.pitch_y);
    if tech.grid.offset_x != 0 || tech.grid.offset_y != 0 {
        return Err(GenError::Tech(
            "a routing grid with an offset is not supported".into(),
        ));
    }
    let layers = opts.route.layers as usize;
    if layers < 3 || tech.routing.len() < layers + 1 {
        return Err(GenError::Tech("three routing layers above the pin layer are needed (two for signals, one for power stripes)".into()));
    }
    let draws: Vec<Draw> = (1..=layers)
        .map(|i| Draw::new(tech, i))
        .collect::<Result<_, _>>()?;
    let vertical: Vec<bool> = draws.iter().map(|d| d.vertical).collect();
    if !vertical[0] || vertical[1] || !vertical[2] {
        return Err(GenError::Tech(
            "the layers above the pin layer must run vertical, horizontal, vertical".into(),
        ));
    }
    let grid = RouteGrid {
        nx: (fp.width / px) as u32 + 1,
        ny: (fp.height / py) as u32 + 1,
        vertical,
    };
    let mut router = Router::new(grid.clone(), opts.route)?;
    let rows_per_track = (tech.stdcells.row_height / py) as u32;
    let rail0 = (fp.origin_y / py) as u32;
    let site0 = (fp.origin_x / px) as u32;

    // ---- power stripes ------------------------------------------------------------------
    // Stripes over the rows that are as tall as the macro, and one under every supply strap
    // of an array, from the bottom rail up into the strap.
    let top_rail = rail0 + fp.rows * rows_per_track;
    let pairs = (fp.upper_sites / opts.stripe_pitch.max(4)).max(1);
    let mut stripes: Vec<Stripe> = Vec::new();
    for k in 0..pairs {
        let ix = site0 + ((2 * k + 1) * fp.upper_sites) / (2 * pairs);
        let ix = ix.clamp(1, grid.nx - 3);
        stripes.push(Stripe {
            ix,
            ground: true,
            top_row: fp.rows,
            iy_top: top_rail,
        });
        stripes.push(Stripe {
            ix: ix + 1,
            ground: false,
            top_row: fp.rows,
            iy_top: top_rail,
        });
    }
    // ---- the array: adapters, straps and the region it closes ---------------------------------
    let mut adapters: Vec<Adapter> = Vec::new();
    // First closed row of each layer and first closed column, when there is an array.
    let mut closed: Option<(Vec<u32>, Vec<u32>)> = None;
    if let Some(array) = &fp.array {
        let kit = tech
            .bitcell_kit
            .as_ref()
            .ok_or_else(|| GenError::Tech("an array without a bitcell kit".into()))?;
        let index_of = |name: &str| {
            tech.routing_layer(name).map(|(i, _)| i).ok_or_else(|| {
                GenError::Tech(format!("bitcell kit: {name} is not a routing layer"))
            })
        };
        if index_of(&kit.bitline_layer)? != 1
            || index_of(&kit.wordline_layer)? != 2
            || index_of(&kit.strap_layer)? != 3
        {
            return Err(GenError::Tech("the bitlines, word lines and straps of the kit must be on the first, second and third routing layer above the pin layer".into()));
        }
        let g = &array.geometry;
        let (ax, ay) = (array.origin.x, array.origin.y);
        let block = design
            .blocks
            .iter()
            .find(|b| matches!(b.kind, BlockKind::BitcellArray { .. }))
            .ok_or_else(|| {
                GenError::Internal("an array in the floorplan but not in the netlist".into())
            })?;
        let net_of = |pin: String| {
            block
                .pins
                .iter()
                .find(|(p, _)| *p == pin)
                .map(|(_, n)| n.0)
                .ok_or_else(|| GenError::Internal(format!("the array has no pin {pin}")))
        };
        // Bitlines leave the array downwards. Each moves to the nearest track with a short
        // bar, one horizontal track below the ends of the array's own lines.
        let (d_bl, l_bl) = (&draws[0], &tech.routing[1]);
        let end = ay + g.bitline_end;
        let ext = d_bl.extension(2);
        let iy_bl = (end - l_bl.space - 10 - ext).div_euclid(py) as u32;
        let y_bl = iy_bl as Dbu * py;
        let mut bitline_tracks: Vec<u32> = Vec::new();
        for (c, pair) in g.bitlines.iter().enumerate() {
            for (side, name) in ["BLT", "BLC"].iter().enumerate() {
                let x = ax + pair[side];
                let ix = ((x + px / 2).div_euclid(px)) as u32;
                let xt = ix as Dbu * px;
                let hw = d_bl.half_width;
                if bitline_tracks
                    .last()
                    .is_some_and(|last| ix < last + 2 && ix + 2 > *last)
                {
                    return Err(GenError::Tech(
                        "two bitlines of the kit fall on neighbouring tracks".into(),
                    ));
                }
                bitline_tracks.push(ix);
                adapters.push(Adapter {
                    net: net_of(format!("{name}_{c}"))?,
                    nodes: [(0, ix, iy_bl), (0, ix, iy_bl - 1)],
                    shapes: vec![
                        (1, Rect::new(x - hw, y_bl - hw, x + hw, end + 2 * hw)),
                        (
                            1,
                            Rect::new(x.min(xt) - hw, y_bl - hw, x.max(xt) + hw, y_bl + ext),
                        ),
                    ],
                });
            }
        }
        // Word lines leave the array to the left. Each moves to the nearest track with a
        // short bar that stays clear of the array's supply lines on the same layer.
        let (d_wl, l_wl) = (&draws[1], &tech.routing[2]);
        let hw = d_wl.half_width;
        let left = ax + g.outline.x0;
        let ix_wl = (left - l_wl.space - 10 - 2 * hw - px / 2).div_euclid(px) as u32;
        let (xa, xj) = (ix_wl as Dbu * px, ix_wl as Dbu * px + px / 2);
        let mut last_track = None;
        for (r, wl) in g.wordlines.iter().enumerate() {
            let y = ay + wl;
            let iy = ((y + py / 2).div_euclid(py)) as u32;
            let yt = iy as Dbu * py;
            if last_track.is_some_and(|last: u32| iy < last + 2) {
                return Err(GenError::Tech(
                    "two word lines of the kit fall on neighbouring tracks".into(),
                ));
            }
            last_track = Some(iy);
            adapters.push(Adapter {
                net: net_of(format!("WL_{r}"))?,
                nodes: [(1, ix_wl, iy), (1, ix_wl - 1, iy)],
                shapes: vec![
                    (2, Rect::new(xa - hw, yt - hw, xj + hw, yt + hw)),
                    (
                        2,
                        Rect::new(xj - hw, y.min(yt) - hw, xj + hw, y.max(yt) + hw),
                    ),
                    (
                        2,
                        Rect::new(xj - hw, y - hw, ax + g.wordline_end + 2 * hw, y + hw),
                    ),
                ],
            });
        }
        // One stripe under every strap, on a track that no bitline uses.
        let iy_strap = ((ay + g.strap_span[0] + 200 + py - 1).div_euclid(py)) as u32;
        let hw4 = draws[2].half_width;
        for strap in &g.straps {
            let centre = ax + (strap.x0 + strap.x1) / 2;
            let (lo, hi) = (ax + strap.x0 + hw4 + 100, ax + strap.x1 - hw4 - 100);
            let mut tracks: Vec<u32> = ((lo + px - 1).div_euclid(px) as u32
                ..=hi.div_euclid(px) as u32)
                .filter(|ix| !bitline_tracks.contains(ix))
                .collect();
            tracks.sort_by_key(|ix| (*ix as Dbu * px - centre).abs());
            let ix = *tracks.first().ok_or_else(|| {
                GenError::Tech("no free track under a supply strap of the array".into())
            })?;
            stripes.push(Stripe {
                ix,
                ground: strap.ground,
                top_row: fp.bottom_rows,
                iy_top: iy_strap,
            });
        }
        // What the array closes: everything from the word-line bars to the right and from
        // the bitline bars upwards. The second layer stays open one track longer below the
        // array, where it carries nothing of the array's.
        let layers = grid.vertical.len();
        let mut from_y = vec![iy_bl; layers];
        from_y[0] = iy_bl - 1;
        from_y[1] = iy_bl + 1;
        let mut from_x = vec![ix_wl + 1; layers];
        from_x[1] = ix_wl;
        closed = Some((from_x, from_y));
    }
    let mut supply = [
        NetRoute {
            net: design.vss.0,
            ..Default::default()
        },
        NetRoute {
            net: design.vdd.0,
            ..Default::default()
        },
    ];
    for stripe in &stripes {
        let s = &mut supply[usize::from(!stripe.ground)];
        for iy in rail0..=stripe.iy_top {
            router.claim(2, stripe.ix, iy, s.net)?;
            s.nodes.push(grid.id(2, stripe.ix, iy));
        }
        for row in 0..=stripe.top_row {
            if Floorplan::rail_is_ground(row) != stripe.ground {
                continue;
            }
            let iy = rail0 + row * rows_per_track;
            for layer in 0..2 {
                router.claim(layer, stripe.ix, iy, s.net)?;
                s.nodes.push(grid.id(layer, stripe.ix, iy));
                s.vias.push(grid.id(layer, stripe.ix, iy));
            }
            s.access.push(Access {
                ix: stripe.ix,
                iy,
                patch: None,
                dx: 0,
                dy: 0,
                cost: 0.0,
            });
        }
    }
    for s in &mut supply {
        s.nodes.sort_unstable();
        s.vias.sort_unstable();
    }
    for adapter in &adapters {
        for &(layer, ix, iy) in &adapter.nodes {
            router.claim(layer, ix, iy, adapter.net)?;
        }
    }
    if let Some((from_x, from_y)) = &closed {
        for layer in 0..grid.vertical.len() {
            for iy in from_y[layer]..grid.ny {
                for ix in from_x[layer]..grid.nx {
                    router.block(layer as u32, ix, iy);
                }
            }
        }
    }

    // ---- signal pins on the bottom edge ---------------------------------------------------
    let corner = fp
        .columns
        .iter()
        .find(|c| c.0 == PlanColumn::Periphery)
        .map(|c| (c.1, c.2))
        .unwrap_or((0, fp.sites));
    let mut wanted: Vec<(u32, usize)> = Vec::new(); // (preferred track, port)
    let mut per_zone: BTreeMap<u32, u32> = BTreeMap::new();
    for (i, port) in design.ports.iter().enumerate() {
        let (start, width) = match port.hint {
            PinHint::None => continue,
            PinHint::Corner => corner,
            PinHint::Bit(b) => *fp.bit_zones.get(b as usize).ok_or_else(|| {
                GenError::Internal(format!("port {}: no column for bit {b}", port.name))
            })?,
        };
        let k = per_zone.entry(start).or_insert(0);
        wanted.push((site0 + start + (1 + 2 * *k).min(width.saturating_sub(1)), i));
        *k += 1;
    }
    wanted.sort();
    let (lo, hi) = (1u32, grid.nx - 2);
    let mut port_track: BTreeMap<usize, u32> = BTreeMap::new();
    let mut assigned = false;
    for gap in [2u32, 1] {
        let n = wanted.len() as u32;
        if n == 0 || (n - 1) * gap > hi - lo {
            continue;
        }
        let mut at: Vec<u32> = Vec::with_capacity(wanted.len());
        for (i, &(want, _)) in wanted.iter().enumerate() {
            let floor = if i == 0 { lo } else { at[i - 1] + gap };
            at.push(want.max(floor));
        }
        for i in (0..at.len()).rev() {
            let ceil = if i + 1 == at.len() {
                hi
            } else {
                at[i + 1] - gap
            };
            at[i] = at[i].min(ceil);
        }
        for (&(_, port), &ix) in wanted.iter().zip(&at) {
            port_track.insert(port, ix);
        }
        assigned = true;
        break;
    }
    if !assigned && !wanted.is_empty() {
        return Err(GenError::Place(format!(
            "{} pins do not fit on the bottom edge of {} tracks",
            wanted.len(),
            hi - lo + 1
        )));
    }

    // ---- routing tasks ----------------------------------------------------------------------
    let index = PinLayerIndex::build(&design, tech, cells, fp.width, fp.height)?;
    let net_pins = design.net_pins();
    let mut port_of_net: BTreeMap<u32, usize> = BTreeMap::new();
    for &port in port_track.keys() {
        if port_of_net.insert(design.ports[port].net.0, port).is_some() {
            return Err(GenError::Internal(format!(
                "net {} has two ports",
                design.nets[design.ports[port].net.0 as usize]
            )));
        }
    }
    let mut tasks: Vec<NetTask> = Vec::new();
    for (net, pins) in net_pins.iter().enumerate() {
        let net = net as u32;
        if net == design.vdd.0 || net == design.vss.0 {
            if let Some(&(inst, pin)) = pins.first() {
                let i = &design.insts[inst.0 as usize];
                return Err(GenError::Internal(format!(
                    "{}/{} is tied to a supply net; use a tie cell",
                    i.name, i.pins[pin].0
                )));
            }
            continue;
        }
        let mut fixed = match port_of_net.get(&net) {
            Some(port) => {
                let ix = port_track[port];
                vec![(0, ix, 0), (0, ix, 1)]
            }
            None => Vec::new(),
        };
        for adapter in adapters.iter().filter(|a| a.net == net) {
            fixed.extend(adapter.nodes);
        }
        if pins.len() + usize::from(!fixed.is_empty()) < 2 && fixed.is_empty() {
            continue;
        }
        let mut terminals = Vec::with_capacity(pins.len());
        for &(inst, pin) in pins {
            let i = &design.insts[inst.0 as usize];
            let leaf = cells
                .get(&i.cell)
                .map_err(|e| GenError::Cells(e.to_string()))?;
            let name = &i.pins[pin].0;
            let lef_pin = leaf
                .pin_index(name)
                .ok_or_else(|| GenError::Cells(format!("{}: no pin {name}", i.cell)))?;
            terminals.push(Terminal {
                name: format!("{}/{name}", i.name),
                candidates: index.accesses(inst.0, lef_pin as u32),
            });
        }
        tasks.push(NetTask {
            net,
            name: design.nets[net as usize].clone(),
            terminals,
            fixed,
        });
    }
    let (mut routes, stats) = router.route(&tasks)?;
    routes.extend(supply);

    // ---- shapes -------------------------------------------------------------------------------
    let pin_layer = &tech.routing[0];
    let access_via = tech
        .via_above(0)
        .ok_or_else(|| GenError::Tech("no cut above the pin layer".into()))?;
    let via_index = |below: usize| -> Result<usize, GenError> {
        let name = &tech.routing[below].name;
        tech.vias
            .iter()
            .position(|v| &v.below == name)
            .ok_or_else(|| GenError::Tech(format!("no cut above {name}")))
    };
    let mut wires: Vec<Wire> = Vec::new();
    let mut cuts: Vec<Cut> = Vec::new();
    // (layer, track, position, net) of every occupied node, then runs along each track.
    let mut occupied: Vec<(u32, u32, u32, u32)> =
        Vec::with_capacity(routes.iter().map(|r| r.nodes.len()).sum());
    for r in &routes {
        for &n in &r.nodes {
            let (layer, ix, iy) = grid.split(n);
            let (track, at) = if grid.vertical[layer as usize] {
                (ix, iy)
            } else {
                (iy, ix)
            };
            occupied.push((layer, track, at, r.net));
        }
    }
    occupied.sort_unstable();
    let mut i = 0;
    while i < occupied.len() {
        let (layer, track, first, net) = occupied[i];
        let mut j = i;
        while j + 1 < occupied.len()
            && occupied[j + 1].0 == layer
            && occupied[j + 1].1 == track
            && occupied[j + 1].2 <= occupied[j].2 + 1
        {
            if occupied[j + 1].3 != net {
                return Err(GenError::Internal(format!(
                    "nets {} and {} touch on a track",
                    design.nets[net as usize],
                    design.nets[occupied[j + 1].3 as usize]
                )));
            }
            j += 1;
        }
        let last = occupied[j].2;
        let d = &draws[layer as usize];
        let (pitch_track, pitch_at) = if d.vertical { (px, py) } else { (py, px) };
        let c = track as Dbu * pitch_track;
        let (mut a0, mut a1, half) = if first == last {
            (
                first as Dbu * pitch_at - d.pad_along,
                first as Dbu * pitch_at + d.pad_along,
                d.pad_across,
            )
        } else {
            let e = d.extension(last - first + 1);
            (
                first as Dbu * pitch_at - e,
                last as Dbu * pitch_at + e,
                d.half_width,
            )
        };
        // A port stub starts on the macro edge.
        if a0 < 0 {
            a1 = (a1 - a0).max(d.min_length);
            a0 = 0;
        }
        let rect = if d.vertical {
            Rect::new(c - half, a0, c + half, a1)
        } else {
            Rect::new(a0, c - half, a1, c + half)
        };
        wires.push(Wire {
            layer: layer as usize + 1,
            rect,
            net: NetId(net),
        });
        i = j + 1;
    }
    for r in &routes {
        for &n in &r.vias {
            let (layer, ix, iy) = grid.split(n);
            let v = via_index(layer as usize + 1)?;
            let h = tech.vias[v].size / 2;
            cuts.push(Cut {
                via: v,
                rect: Rect::centered(ix as Dbu * px, iy as Dbu * py, h, h),
                net: NetId(r.net),
            });
        }
        let v = via_index(0)?;
        for a in &r.access {
            let h = access_via.size / 2;
            let (cx, cy) = (a.ix as Dbu * px + a.dx, a.iy as Dbu * py + a.dy);
            cuts.push(Cut {
                via: v,
                rect: Rect::centered(cx, cy, h, h),
                net: NetId(r.net),
            });
            if let Some(patch) = a.patch {
                wires.push(Wire {
                    layer: 0,
                    rect: patch,
                    net: NetId(r.net),
                });
            }
            if a.dx != 0 || a.dy != 0 {
                // The wire on the track does not enclose a shifted cut: add a landing there.
                wires.push(Wire {
                    layer: 1,
                    rect: Rect::centered(
                        cx,
                        cy,
                        h + access_via.enc_above,
                        h + access_via.endcap_above,
                    ),
                    net: NetId(r.net),
                });
            }
        }
    }
    for adapter in &adapters {
        for &(layer, rect) in &adapter.shapes {
            wires.push(Wire {
                layer,
                rect,
                net: NetId(adapter.net),
            });
        }
    }
    // Landings added for different pins of one net must not leave a notch between them.
    let mut patches: Vec<&Wire> = wires.iter().filter(|w| w.layer == 0).collect();
    patches.sort_by_key(|w| (w.rect.x0, w.rect.y0));
    let limit = pin_layer.space as i128 * pin_layer.space as i128;
    for (k, a) in patches.iter().enumerate() {
        for b in patches[k + 1..]
            .iter()
            .take_while(|b| b.rect.x0 - a.rect.x1 < pin_layer.space)
        {
            if !a.rect.touches(&b.rect) && a.rect.dist2(&b.rect) < limit {
                return Err(GenError::Route(format!(
                    "pin landings of {} and {} are closer than the spacing of {}",
                    design.nets[a.net.0 as usize], design.nets[b.net.0 as usize], pin_layer.name
                )));
            }
        }
    }

    // ---- pins -----------------------------------------------------------------------------------
    let mut pins: Vec<MacroPin> = Vec::new();
    let d0 = &draws[0];
    for (i, port) in design.ports.iter().enumerate() {
        match port.kind {
            PortKind::Power | PortKind::Ground => {
                let ground = port.kind == PortKind::Ground;
                let rects: Vec<Rect> = stripes
                    .iter()
                    .filter(|s| s.ground == ground)
                    .map(|s| {
                        let e = draws[2].extension(s.iy_top - rail0 + 1);
                        Rect::new(
                            s.ix as Dbu * px - draws[2].half_width,
                            rail0 as Dbu * py - e,
                            s.ix as Dbu * px + draws[2].half_width,
                            s.iy_top as Dbu * py + e,
                        )
                    })
                    .collect();
                pins.push(MacroPin {
                    name: port.name.clone(),
                    dir: port.dir,
                    kind: port.kind,
                    layer: tech.routing[3].name.clone(),
                    rects,
                });
            }
            _ => {
                let Some(&ix) = port_track.get(&i) else {
                    continue;
                };
                let x = ix as Dbu * px;
                let rect = Rect::new(x - d0.half_width, 0, x + d0.half_width, d0.min_length);
                pins.push(MacroPin {
                    name: port.name.clone(),
                    dir: port.dir,
                    kind: port.kind,
                    layer: tech.routing[1].name.clone(),
                    rects: vec![rect],
                });
            }
        }
    }

    // ---- layout -----------------------------------------------------------------------------------
    let mut layout = Library::new(design.name.clone());
    let mut top = Cell::new(design.name.clone());
    let mut imported: BTreeMap<&str, CellId> = BTreeMap::new();
    for inst in &design.insts {
        let id = match imported.get(inst.cell.as_str()) {
            Some(&id) => id,
            None => {
                let id = layout
                    .import(&cells.layout, &inst.cell)
                    .ok_or_else(|| GenError::Cells(format!("{}: no layout", inst.cell)))?;
                imported.insert(&inst.cell, id);
                id
            }
        };
        let leaf = cells
            .get(&inst.cell)
            .map_err(|e| GenError::Cells(e.to_string()))?;
        top.place(id, instance_trans(inst, leaf.height)?);
    }
    if let Some(array) = &fp.array {
        let kit = kit.ok_or_else(|| {
            GenError::Cells("the layout of the bitcell kit is needed for an array".into())
        })?;
        let block = design
            .blocks
            .iter()
            .find(|b| matches!(b.kind, BlockKind::BitcellArray { .. }))
            .ok_or_else(|| {
                GenError::Internal("an array in the floorplan but not in the netlist".into())
            })?;
        // The layout cell of the array must not carry the name of the array's subcircuit.
        // LVS compares circuits of the same name on their own, and an array of identical
        // cells has no feature by which its pins could be told apart: the comparison of
        // 544 cells did not end in 12 minutes. Under another name the array is flattened
        // into the macro on both sides, where the periphery identifies every bitline and
        // word line, and the same comparison takes seconds.
        let id = kit
            .add_array(
                tech,
                &mut layout,
                &format!("{}_tiles", block.cell),
                &array.geometry,
            )
            .map_err(|e| GenError::Cells(e.to_string()))?;
        top.place(id, Trans::shift(array.origin.x, array.origin.y));
    }
    // Where the rows left of an array end over the longer last row below it.
    if let (Some(_), Some((layer, cap))) = (&fp.array, &tech.stdcells.well_cap) {
        let last = fp.bottom_rows.saturating_sub(1);
        if fp.bottom_rows > 0
            && fp.upper_sites < fp.sites
            && Floorplan::row_orient(last) == rustsram_tech::Orient::N
        {
            let y = fp.origin_y + fp.bottom_rows as Dbu * tech.stdcells.row_height;
            let x0 = fp.origin_x + (fp.upper_sites.saturating_sub(1)) as Dbu * px;
            top.rect(
                tech.drawing(layer),
                Rect::new(x0, y, fp.origin_x + fp.sites as Dbu * px, y + cap),
            );
        }
    }
    for w in &wires {
        top.rect(tech.drawing(&tech.routing[w.layer].name), w.rect);
    }
    for c in &cuts {
        top.rect(tech.drawing(&tech.vias[c.via].name), c.rect);
    }
    let purposes = |layer: &str| -> Result<(GdsLayer, GdsLayer), GenError> {
        let spec = tech
            .layers
            .get(layer)
            .ok_or_else(|| GenError::Tech(format!("unknown layer {layer}")))?;
        match (spec.pin, spec.text) {
            (Some(pin), Some(text)) => Ok((pin, text)),
            _ => Err(GenError::Tech(format!("{layer}: no pin or text purpose"))),
        }
    };
    for pin in &pins {
        let (pin_purpose, text) = purposes(&pin.layer)?;
        for r in &pin.rects {
            top.rect(pin_purpose, *r);
            let c = r.center();
            top.label(text, pin.name.clone(), Point::new(c.x, c.y));
        }
    }
    top.rect(tech.boundary_layer, Rect::new(0, 0, fp.width, fp.height));
    let top = layout.add(top);

    Ok(Macro {
        name: design.name.clone(),
        design,
        floorplan: fp,
        layout,
        top,
        pins,
        wires,
        cuts,
        stats,
    })
}
