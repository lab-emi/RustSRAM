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
use rustsram_tech::{Dbu, Dir, GdsLayer, Orient, Point, Rect, Tech, Trans};

use crate::GenError;
use crate::access::{Access, PinLayerIndex, instance_trans};
use crate::netlist::{BlockKind, Design, NetId, PinHint, PortDir, PortKind, Zone};
use crate::place::{ArrayPlace, Floorplan, Frame, PortShape, place, place_port, place_sram};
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
    /// Rows added below the array of an SRAM beyond what its cells need. Raised, up to
    /// `max_spread`, when the nets do not fit on `max_layers` layers either.
    pub spread: u32,
    /// Most rows `spread` may reach.
    pub max_spread: u32,
    /// Whether ways to reach a pin are removed before routing when their landing would
    /// conflict with that of another pin. Set when a routing ends with such a conflict.
    pub drop_landings: bool,
}

impl Default for PhysicalOptions {
    fn default() -> Self {
        Self {
            route: RouteOptions::default(),
            stripe_pitch: 48,
            max_layers: 4,
            spread: 0,
            max_spread: 3,
            drop_landings: false,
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
    /// Other shapes of the top cell that are neither cells nor routing.
    pub extra: Vec<(GdsLayer, Rect)>,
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
    /// Number of neighbouring nodes that must remain clear at a wire end.
    guard: u32,
}

fn round_up(v: Dbu, step: Dbu) -> Dbu {
    v.div_euclid(step) * step + if v.rem_euclid(step) == 0 { 0 } else { step }
}

impl Draw {
    fn new(tech: &Tech, index: usize, layers: usize) -> Result<Self, GenError> {
        let layer = &tech.routing[index];
        let grid = tech.manufacturing_grid;
        let vertical = layer.dir == Dir::Vertical;
        let (pitch_along, pitch_across) = if vertical {
            (tech.grid.pitch_y, tech.grid.pitch_x)
        } else {
            (tech.grid.pitch_x, tech.grid.pitch_y)
        };
        let pitch_across = pitch_across * Dbu::from(layer.track_stride);
        // The end cap of every cut that can land on the layer.
        let mut overhang = 0;
        for via in &tech.vias {
            if index < layers && via.below == layer.name {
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
        let (pad_width, _) = crate::access::pad_size(tech, index);
        let across_limit =
            (pitch_across - layer.space).min(layer.wide_width) / (2 * grid) * (2 * grid);
        let pad_width = pad_width.min(across_limit);
        if pad_width < layer.width {
            return Err(GenError::Tech(format!(
                "{}: the track pitch is below width plus spacing",
                layer.name
            )));
        }
        let pad_length =
            round_up((layer.min_area + pad_width - 1) / pad_width, 2 * grid).max(2 * overhang);
        let mut d = Self {
            vertical,
            half_width: layer.width / 2,
            overhang,
            min_length,
            pad_across: pad_width / 2,
            pad_along: pad_length / 2,
            pitch_along,
            guard: 1,
        };
        // A narrow pad can fit on a denser track if the router keeps enough
        // longitudinal clearance for its extra length.
        let longest = d.pad_along.max(d.extension(2));
        d.guard = ((2 * longest + layer.space + pitch_along - 1) / pitch_along - 1).max(1) as u32;
        if d.guard > 2 {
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
        build(rf.design, fp, tech, cells, None, &[], options)
    })
}

/// Builds the macro of an SRAM: the array of kit blocks with the standard-cell periphery
/// placed around it, power, pins, routing and layout. Layers are added as in [`implement`].
pub fn implement_sram(
    mut sram: Sram,
    tech: &Tech,
    cells: &LeafLibrary,
    kit: &KitLibrary,
    opts: &PhysicalOptions,
) -> Result<Macro, GenError> {
    if kit.ports != sram.ports {
        return Err(GenError::Cells(format!(
            "{}: the memory has cells of {} port(s), the kit that was loaded of {}",
            sram.design.name, sram.ports, kit.ports
        )));
    }
    // A memory with two ports has never routed on three layers (the gates that hold the
    // unselected columns crowd the rows below the array): it starts on four, which is
    // where every one of them ended, and saves the attempt that fails.
    let mut start = *opts;
    if sram.ports == 2 || !sram.row_spines.is_empty() {
        start.route.layers = start.route.layers.max(4);
    }
    if !sram.row_spines.is_empty() {
        start.spread = start.spread.max(4);
        start.max_spread = start.max_spread.max(start.spread + 2);
    }
    if tech.stdcells.power_rail_layer.is_some() && tech.routing.len() > 4 {
        // Periphery pins and power rails both use the first signal layer.
        // Provide more tracks between the pin groups and route across the rails.
        start.route.layers = start.route.layers.max(4);
        start.spread = start.spread.max(12);
        start.max_spread = start.max_spread.max(start.spread + 6);
        if sram.ports == 1 && sram.row_spines.is_empty() {
            // A shared decoder signal can leave the occupied cell rows in one
            // place and run alongside the array on a dedicated vertical track.
            for (id, pins) in sram.design.net_pins().iter().enumerate() {
                let mut rows = pins.iter().filter_map(|(inst, _)| {
                    match sram.design.insts[inst.0 as usize].zone {
                        Zone::RowPeriphery { row } => Some(row),
                        _ => None,
                    }
                });
                if let Some(first) = rows.next()
                    && rows.any(|row| row != first)
                {
                    sram.row_spines.push(NetId(id as u32));
                }
            }
        }
    }
    escalate(tech, &start, |options| {
        if sram.ports == 2 {
            return implement_two(&sram, tech, cells, kit, options);
        }
        let mut sram = sram.clone();
        let fp = place_sram(&mut sram, tech, cells, options.spread)?;
        build(
            sram.design,
            fp,
            tech,
            cells,
            Some(kit),
            &sram.row_spines,
            options,
        )
    })
}

/// The macro of an SRAM with two ports. The logic of each port is placed and routed as
/// that of a one-port memory, below and left of the array as the port sees it; the second
/// port's is then turned by 180 degrees with its view of the array, so that it stands
/// above and right of the same array. The two never share a track: each ends below the
/// top of the array in its own frame, where the other begins.
fn implement_two(
    sram: &Sram,
    tech: &Tech,
    cells: &LeafLibrary,
    kit: &KitLibrary,
    options: &PhysicalOptions,
) -> Result<Macro, GenError> {
    let (px, py) = (tech.grid.pitch_x, tech.grid.pitch_y);
    let described = tech.bitcell_kit_2p.as_ref().ok_or_else(|| {
        GenError::Tech(format!(
            "{}: no two-port bitcell kit is described",
            tech.name
        ))
    })?;
    let whole = described
        .geometry(sram.rows, sram.array_columns())
        .map_err(|e| GenError::Tech(e.to_string()))?;
    let shape = PortShape {
        row_spines: 0,
        width: sram.width,
        mux: sram.mux,
        columns: sram.columns,
        reference_columns: sram.reference_columns,
    };
    let view = |port: usize| {
        whole
            .for_port(port)
            .map_err(|e| GenError::Tech(e.to_string()))
    };
    let origin = |fp: &Floorplan| {
        fp.array
            .as_ref()
            .map(|a| a.origin)
            .ok_or_else(|| GenError::Internal("a port without an array".into()))
    };
    let mut first = sram.port_design(0)?;
    let fp = place_port(
        &mut first,
        shape,
        described,
        view(0)?,
        Frame::Shared { align_x: None },
        options.spread,
        tech,
        cells,
    )?;
    let a = build(first, fp, tech, cells, None, &[], options)?;
    let oa = origin(&a.floorplan)?;
    let mut second = sram.port_design(1)?;
    let fp = place_port(
        &mut second,
        shape,
        described,
        view(1)?,
        Frame::Shared {
            align_x: Some((-oa.x).rem_euclid(px)),
        },
        options.spread,
        tech,
        cells,
    )?;
    let b = build(second, fp, tech, cells, None, &[], options)?;
    let ob = origin(&b.floorplan)?;

    // A point `u` of the second frame is at `oa + ob - u` in the first. Both move right and
    // up by whole tracks if the second reaches beyond the origin of the first.
    let (sx, sy) = (oa.x + ob.x, oa.y + ob.y);
    let dx = round_up((b.floorplan.width - sx).max(0), px);
    let dy = round_up((b.floorplan.height - sy).max(0), py);
    let keep = Trans::shift(dx, dy);
    let turn = Trans::new(Orient::S, sx + dx, sy + dy);
    let width = (a.floorplan.width + dx).max(sx + dx);
    let height = (a.floorplan.height + dy).max(sy + dy);

    // ---- the whole design, with the positions and the fillers of both parts ---------------
    let mut design = sram.design.clone();
    let by_name: BTreeMap<String, usize> = design
        .insts
        .iter()
        .enumerate()
        .map(|(i, inst)| (inst.name.clone(), i))
        .collect();
    let mut fillers = 0;
    for (part, trans, tag) in [(&a, &keep, "a"), (&b, &turn, "b")] {
        for inst in &part.design.insts {
            let leaf = cells
                .get(&inst.cell)
                .map_err(|e| GenError::Cells(e.to_string()))?;
            let loc = inst
                .loc
                .ok_or_else(|| GenError::Internal(format!("{} is not placed", inst.name)))?;
            let at = trans.rect(&Rect::new(
                loc.x,
                loc.y,
                loc.x + leaf.width,
                loc.y + leaf.height,
            ));
            let orient = match (trans.orient, loc.orient) {
                (Orient::N, o) => o,
                (_, Orient::N) => Orient::S,
                (_, Orient::FS) => Orient::FN,
                (_, o) => {
                    return Err(GenError::Internal(format!(
                        "{}: orientation {o:?} is not a row orientation",
                        inst.name
                    )));
                }
            };
            let loc = Some(crate::netlist::Loc {
                x: at.x0,
                y: at.y0,
                orient,
            });
            match by_name.get(&inst.name) {
                Some(&i) => design.insts[i].loc = loc,
                None if inst.pins.is_empty() => {
                    let mut filler = inst.clone();
                    filler.name = format!("{tag}_{}", inst.name);
                    filler.loc = loc;
                    design.insts.push(filler);
                    fillers += 1;
                }
                None => {
                    return Err(GenError::Internal(format!(
                        "{}: in a port but not in the memory",
                        inst.name
                    )));
                }
            }
        }
    }
    if let Some(unplaced) = design.insts.iter().find(|i| i.loc.is_none()) {
        return Err(GenError::Internal(format!(
            "{} belongs to no port",
            unplaced.name
        )));
    }

    // ---- routing, pins and other shapes ----------------------------------------------------
    let mut wires = Vec::with_capacity(a.wires.len() + b.wires.len());
    let mut cuts = Vec::with_capacity(a.cuts.len() + b.cuts.len());
    let mut extra = Vec::new();
    for (part, trans) in [(&a, &keep), (&b, &turn)] {
        wires.extend(part.wires.iter().map(|w| Wire {
            rect: trans.rect(&w.rect),
            ..*w
        }));
        cuts.extend(part.cuts.iter().map(|c| Cut {
            rect: trans.rect(&c.rect),
            ..*c
        }));
        extra.extend(part.extra.iter().map(|(l, r)| (*l, trans.rect(r))));
    }
    let mut pins: Vec<MacroPin> = Vec::new();
    for port in &design.ports {
        let mut pin: Option<MacroPin> = None;
        for (part, trans) in [(&a, &keep), (&b, &turn)] {
            for found in part.pins.iter().filter(|p| p.name == port.name) {
                let rects = found.rects.iter().map(|r| trans.rect(r));
                match pin.as_mut() {
                    Some(pin) if pin.layer == found.layer => pin.rects.extend(rects),
                    Some(_) => {
                        return Err(GenError::Internal(format!(
                            "pin {} is on two layers",
                            port.name
                        )));
                    }
                    None => {
                        pin = Some(MacroPin {
                            rects: rects.collect(),
                            ..found.clone()
                        });
                    }
                }
            }
        }
        if let Some(pin) = pin {
            pins.push(pin);
        }
    }
    let floorplan = Floorplan {
        width,
        height,
        origin_x: a.floorplan.origin_x + dx,
        origin_y: a.floorplan.origin_y + dy,
        fillers,
        array: Some(ArrayPlace {
            origin: Point::new(oa.x + dx, oa.y + dy),
            geometry: whole,
            ports: 2,
            draw: true,
        }),
        ..a.floorplan.clone()
    };
    let stats = RouteStats {
        nets: a.stats.nets + b.stats.nets,
        iterations: a.stats.iterations.max(b.stats.iterations),
        expansions: a.stats.expansions + b.stats.expansions,
        nodes: a.stats.nodes + b.stats.nodes,
        vias: a.stats.vias + b.stats.vias,
        layers: a.stats.layers.max(b.stats.layers),
    };
    let parts = [(&a.design, keep), (&b.design, turn)];
    let (layout, top) = draw(
        &design,
        &parts,
        &floorplan,
        tech,
        cells,
        Some(kit),
        &wires,
        &cuts,
        &pins,
        &extra,
    )?;
    Ok(Macro {
        name: design.name.clone(),
        design,
        floorplan,
        layout,
        top,
        pins,
        wires,
        cuts,
        stats,
        extra,
    })
}

/// The dummy gate shapes of [`rustsram_tech::PolyFill`] inside `outline` and away from
/// `blocked`: bands of the fill's height from the bottom, `space` apart; in each band the
/// intervals no grown obstacle covers, filled from the left with shapes of up to the
/// widest width. Every edge is on the manufacturing grid.
pub fn poly_fill(
    fill: &rustsram_tech::PolyFill,
    outline: Rect,
    blocked: &[Rect],
    grid: Dbu,
) -> Vec<Rect> {
    let inner = outline.grown(-fill.keepout);
    let mut out = Vec::new();
    if inner.width() < fill.min_width || inner.height() < fill.height {
        return out;
    }
    let grown: Vec<Rect> = blocked.iter().map(|b| b.grown(fill.keepout)).collect();
    let down = |v: Dbu| v.div_euclid(grid) * grid;
    let mut y = round_up(inner.y0, grid);
    while y + fill.height <= inner.y1 {
        let (y0, y1) = (y, y + fill.height);
        let mut taken: Vec<(Dbu, Dbu)> = grown
            .iter()
            .filter(|g| g.y0 < y1 && y0 < g.y1)
            .map(|g| (g.x0, g.x1))
            .collect();
        taken.sort_unstable();
        let mut free: Vec<(Dbu, Dbu)> = Vec::new();
        let mut x = inner.x0;
        for (a, b) in taken {
            if a > x {
                free.push((x, a.min(inner.x1)));
            }
            x = x.max(b);
            if x >= inner.x1 {
                break;
            }
        }
        if x < inner.x1 {
            free.push((x, inner.x1));
        }
        for (a, b) in free {
            let mut x0 = round_up(a, grid);
            while b - x0 >= fill.min_width {
                let w = down((b - x0).min(fill.max_width));
                if w < fill.min_width {
                    break;
                }
                out.push(Rect::new(x0, y0, x0 + w, y1));
                x0 = round_up(x0 + w + fill.space, grid);
            }
        }
        y = round_up(y1 + fill.space, grid);
    }
    out
}

/// How the error of two landings that came too close begins.
const LANDING_CONFLICT: &str = "pin landings";

fn escalate(
    tech: &Tech,
    opts: &PhysicalOptions,
    mut attempt: impl FnMut(&PhysicalOptions) -> Result<Macro, GenError>,
) -> Result<Macro, GenError> {
    let available = (1..tech.routing.len())
        .rev()
        .find(|&layers| (1..=layers).all(|i| Draw::new(tech, i, layers).is_ok()))
        .unwrap_or(0) as u32;
    let most = opts.max_layers.max(opts.route.layers).min(available);
    let mut options = *opts;
    let mut routing: Option<GenError> = None;
    loop {
        match attempt(&options) {
            // Two landings on the pin layer came too close: more layers do not help, one
            // of the two pins has to be reached another way.
            Err(GenError::Route(m))
                if m.starts_with(LANDING_CONFLICT) && !options.drop_landings =>
            {
                options.drop_landings = true;
            }
            Err(e @ GenError::Route(_)) if options.route.layers < most => {
                routing = Some(e);
                options.route.layers += 1;
            }
            // Every layer is in use: spread the cells below an array over one row more.
            Err(e @ GenError::Route(_)) if options.spread < options.max_spread => {
                routing = Some(e);
                options.spread += 1;
            }
            // The technology does not allow what the last step tried (a layer whose rules
            // the drawing cannot meet): the routing error before it is the one to report.
            Err(GenError::Tech(tech_error)) => {
                return Err(routing.take().unwrap_or(GenError::Tech(tech_error)));
            }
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
    /// Cuts between the pin layer and the layer above it.
    cuts: Vec<Rect>,
}

/// Protect the first routing layer where it is already used by the cell masters.
/// A pad of the corresponding net can land directly on a pin of that layer.
fn imported_tracks(
    design: &Design,
    tech: &Tech,
    cells: &LeafLibrary,
    draw: &Draw,
    grid: &RouteGrid,
    router: &mut Router,
) -> Result<BTreeMap<(u32, usize), Vec<Access>>, GenError> {
    let layer = &tech.routing[1];
    let (px, py) = (tech.grid.pitch_x, tech.grid.pitch_y);
    let across = draw.pad_across.max(draw.half_width) + layer.space;
    let along = draw.pad_along.max(draw.extension(2)) + layer.space;
    let mut owners: BTreeMap<(u32, u32), Option<u32>> = BTreeMap::new();
    let mut direct = BTreeMap::<_, Vec<Access>>::new();
    for (id, inst) in design.insts.iter().enumerate() {
        let leaf = cells
            .get(&inst.cell)
            .map_err(|e| GenError::Cells(e.to_string()))?;
        let Some(metal) = leaf.metal.get(&layer.name) else {
            continue;
        };
        let trans = instance_trans(inst, leaf.height)?;
        let nets: BTreeMap<_, _> = inst
            .pins
            .iter()
            .filter_map(|(name, net)| leaf.pin_index(name).map(|pin| (pin, net.0)))
            .collect();
        for &(rect, pin) in metal {
            let rect = trans.rect(&rect);
            let net = pin.and_then(|pin| nets.get(&pin).copied());
            let first_x = ((rect.x0 - across + px - 1).div_euclid(px)).max(0) as u32;
            let last_x =
                ((rect.x1 + across).div_euclid(px)).clamp(0, i64::from(grid.nx - 1)) as u32;
            let first_y = ((rect.y0 - along + py - 1).div_euclid(py)).max(0) as u32;
            let last_y = ((rect.y1 + along).div_euclid(py)).clamp(0, i64::from(grid.ny - 1)) as u32;
            for iy in first_y..=last_y {
                for ix in first_x..=last_x {
                    owners
                        .entry((ix, iy))
                        .and_modify(|previous| {
                            if *previous != net {
                                *previous = None;
                            }
                        })
                        .or_insert(net);
                    let landing = Rect::centered(
                        Dbu::from(ix) * px,
                        Dbu::from(iy) * py,
                        draw.half_width.min(draw.pad_across),
                        draw.extension(2).min(draw.pad_along),
                    );
                    // A route may land on the edge of a pin between tracks. Require
                    // a full wire-width overlap even when the node is outside the pin.
                    if let (Some(pin), Some(_)) = (pin, net)
                        && landing.intersection(&rect).is_some_and(|overlap| {
                            overlap.area() > 0
                                && overlap.width().max(overlap.height()) >= layer.width
                        })
                    {
                        direct.entry((id as u32, pin)).or_default().push(Access {
                            ix,
                            iy,
                            direct: true,
                            patch: None,
                            dx: 0,
                            dy: 0,
                            cost: 0.0,
                        });
                    }
                }
            }
        }
    }
    for ((ix, iy), net) in owners {
        if let Some(net) = net {
            if router.open_to(0, ix, iy, net) {
                router.claim(0, ix, iy, net)?;
            }
        } else {
            router.close_node(0, ix, iy);
        }
    }
    Ok(direct)
}

fn build(
    design: Design,
    fp: Floorplan,
    tech: &Tech,
    cells: &LeafLibrary,
    kit: Option<&KitLibrary>,
    row_spines: &[NetId],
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
        .map(|i| Draw::new(tech, i, layers))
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
        guard: draws.iter().map(|d| d.guard).collect(),
    };
    let mut router = Router::new(grid.clone(), opts.route)?;
    if tech.routing[1].track_stride != 1 {
        return Err(GenError::Tech(
            "array and pin access require all tracks of the first routing layer".into(),
        ));
    }
    let wordline_stride = tech.routing[2].track_stride;
    let wordline_pitch = py * Dbu::from(wordline_stride);
    if tech.stdcells.row_height % wordline_pitch != 0 {
        return Err(GenError::Tech(
            "the standard-cell row height must be a multiple of the horizontal track pitch".into(),
        ));
    }
    for (index, layer) in tech.routing[1..=layers].iter().enumerate() {
        let stride = layer.track_stride;
        if stride == 1 {
            continue;
        }
        let vertical = layer.dir == Dir::Vertical;
        let (tracks, length) = if vertical {
            (grid.nx, grid.ny)
        } else {
            (grid.ny, grid.nx)
        };
        for track in (0..tracks).filter(|i| !i.is_multiple_of(stride)) {
            for along in 0..length {
                let (ix, iy) = if vertical {
                    (track, along)
                } else {
                    (along, track)
                };
                router.close_node(index as u32, ix, iy);
            }
        }
    }
    let rows_per_track = (tech.stdcells.row_height / py) as u32;
    let rail0 = (fp.origin_y / py) as u32;
    let site = tech.stdcells.site_width;
    let track = |site_index| ((fp.origin_x + Dbu::from(site_index) * site) / px) as u32;
    let span_tracks = |n: u32| (Dbu::from(n) * site / px) as u32;

    // ---- power stripes ------------------------------------------------------------------
    // Stripes over the rows that are as tall as the macro, and one under every supply strap
    // of an array, from the bottom rail up into the strap.
    let top_rail = rail0 + fp.rows * rows_per_track;
    let pairs = (span_tracks(fp.upper_sites) / opts.stripe_pitch.max(4)).max(1);
    let stride = tech.routing[3].track_stride;
    if grid.nx.saturating_sub(2) / 2 < stride {
        return Err(GenError::Place(
            "routing grid cannot fit a pair of power stripes".into(),
        ));
    }
    let mut stripes: Vec<Stripe> = Vec::new();
    for k in 0..pairs {
        let ix = track(((2 * k + 1) * fp.upper_sites) / (2 * pairs));
        let ix = ix.clamp(stride, grid.nx - 2 - stride) / stride * stride;
        stripes.push(Stripe {
            ix,
            ground: true,
            top_row: fp.rows,
            iy_top: top_rail,
        });
        stripes.push(Stripe {
            ix: ix + stride,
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
        let kit = match array.ports {
            2 => tech.bitcell_kit_2p.as_ref(),
            _ => tech.bitcell_kit.as_ref(),
        }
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
                    cuts: Vec::new(),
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
        // From the lowest line up. Lines closer than two tracks come in pairs (cells with
        // two ports have the lines of one port of two rows side by side): the lower of a
        // pair moves down to its track and the upper up, so that their bars part and
        // keep the distance the lines have in the kit.
        let mut order: Vec<usize> = (0..g.wordlines.len()).collect();
        order.sort_by_key(|r| g.wordlines[*r]);
        let ys: Vec<Dbu> = order.iter().map(|r| ay + g.wordlines[*r]).collect();
        let mut last_track: Option<u32> = None;
        for (k, &r) in order.iter().enumerate() {
            let y = ys[k];
            let below = k > 0 && y - ys[k - 1] < 2 * wordline_pitch;
            let above = k + 1 < ys.len() && ys[k + 1] - y < 2 * wordline_pitch;
            let track = match (below, above) {
                (false, false) => (y + wordline_pitch / 2).div_euclid(wordline_pitch) as u32,
                (false, true) => y.div_euclid(wordline_pitch) as u32,
                (true, false) => {
                    let up = (y + wordline_pitch - 1).div_euclid(wordline_pitch) as u32;
                    up.max(last_track.map_or(0, |last| last + 2))
                }
                (true, true) => {
                    return Err(GenError::Tech(
                        "three word lines of the kit within two tracks".into(),
                    ));
                }
            };
            let yt = Dbu::from(track) * wordline_pitch;
            let iy = track * wordline_stride;
            if last_track.is_some_and(|last: u32| track < last + 2) {
                return Err(GenError::Tech(
                    "two word lines of the kit fall on neighbouring tracks".into(),
                ));
            }
            last_track = Some(track);
            adapters.push(Adapter {
                net: net_of(format!("WL_{r}"))?,
                nodes: [(1, ix_wl, iy), (1, ix_wl - 1, iy)],
                cuts: Vec::new(),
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
                .filter(|ix| ix.is_multiple_of(stride) && !bitline_tracks.contains(ix))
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
            if tech.stdcells.power_rail_layer.as_deref() != Some(&tech.routing[1].name) {
                s.access.push(Access {
                    ix: stripe.ix,
                    iy,
                    direct: false,
                    patch: None,
                    dx: 0,
                    dy: 0,
                    cost: 0.0,
                });
            }
        }
    }
    for s in &mut supply {
        s.nodes.sort_unstable();
        s.vias.sort_unstable();
    }
    if tech.stdcells.power_rail_layer.as_deref() == Some(&tech.routing[1].name) {
        // The imported rail spans the row. Signals cross it above this layer.
        let clearance =
            tech.stdcells.power_rail_half_width + tech.routing[1].space + draws[0].extension(1);
        let reach = ((clearance - 1) / py) as u32;
        for row in 0..=fp.rows {
            let iy = rail0 + row * rows_per_track;
            let sites = if row <= fp.bottom_rows {
                fp.sites
            } else {
                fp.upper_sites
            };
            for ix in track(0)..=track(sites) {
                for iy in iy.saturating_sub(reach)..=(iy + reach).min(grid.ny - 1) {
                    router.close_node(0, ix, iy);
                }
            }
        }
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
    let direct = if tech.stdcells.power_rail_layer.as_deref() == Some(&tech.routing[1].name) {
        imported_tracks(&design, tech, cells, &draws[0], &grid, &mut router)?
    } else {
        BTreeMap::new()
    };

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
        let pin_step = 2 * stride;
        wanted.push((
            track(start) + (1 + pin_step * *k).min(span_tracks(width).saturating_sub(1)),
            i,
        ));
        *k += 1;
    }
    wanted.sort();
    let (lo, hi) = (1u32, grid.nx - 2);
    let mut port_track: BTreeMap<usize, u32> = BTreeMap::new();
    let mut assigned = false;
    for gap in [2 * stride, 2, 1] {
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
    // Pins between two tracks, reached before routing.
    let mut bridges: Vec<Adapter> = Vec::new();
    let mut demand: BTreeMap<(u32, u32), u32> = BTreeMap::new();
    let mut demand_known = false;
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
            let mut candidates = index.accesses(inst.0, lef_pin as u32);
            if let Some(on_track) = direct.get(&(inst.0, lef_pin)) {
                candidates.extend_from_slice(on_track);
            }
            if tech.stdcells.power_rail_layer.is_some() {
                candidates.retain(|a| router.open_to(0, a.ix, a.iy, net));
            }
            if candidates.is_empty() && !demand_known {
                // How many pins have a way at each node of the first layer: what a bridge
                // there would cost the others.
                demand_known = true;
                for (id, placed) in design.insts.iter().enumerate() {
                    let Ok(abstract_) = cells.get(&placed.cell) else {
                        continue;
                    };
                    for (pin_name, _) in &placed.pins {
                        let Some(k) = abstract_.pin_index(pin_name) else {
                            continue;
                        };
                        let mut nodes: Vec<(u32, u32)> = index
                            .accesses(id as u32, k as u32)
                            .iter()
                            .map(|a| (a.ix, a.iy))
                            .collect();
                        nodes.sort_unstable();
                        nodes.dedup();
                        for node in nodes {
                            *demand.entry(node).or_insert(0) += 1;
                        }
                    }
                }
            }
            if candidates.is_empty() {
                // A pin between two tracks: the net takes the node of each at one height,
                // a bar of the layer above joins the two over the pin, and the pin is
                // reached from the left node with a cut half a pitch to its right, under
                // the bar. Of the places whose two nodes are free, the one that other
                // pins want least is taken, before any routing (the two nodes and their
                // neighbours along the tracks are lost to every other net); the router
                // then sees a pin with one way to it. (The two nodes are not given to the
                // router as connected already: a net may have several such pins, and it
                // would take them for one piece.)
                let hw = draws[0].half_width;
                let wanted = |ix: u32, iy: u32| -> u32 {
                    let mut n = 0;
                    for x in [ix, ix + 1] {
                        for y in [iy.wrapping_sub(1), iy, iy + 1] {
                            n += demand.get(&(x, y)).copied().unwrap_or(0);
                        }
                    }
                    n
                };
                let place = index
                    .bridges(inst.0, lef_pin as u32)
                    .into_iter()
                    .filter(|&(ix, iy, _)| {
                        ix + 1 < grid.nx
                            && router.open_to(0, ix, iy, net)
                            && router.open_to(0, ix + 1, iy, net)
                    })
                    .min_by_key(|&(ix, iy, _)| wanted(ix, iy));
                if let Some((ix, iy, at)) = place {
                    let nodes = [(0, ix, iy), (0, ix + 1, iy)];
                    for (layer, x, y) in nodes {
                        router.claim(layer, x, y, net)?;
                    }
                    let mut shapes = vec![(
                        1,
                        Rect::new(
                            ix as Dbu * px - hw,
                            at.y - hw,
                            (ix + 1) as Dbu * px + hw,
                            at.y + hw,
                        ),
                    )];
                    let cy = iy as Dbu * py;
                    if at.y != cy {
                        for x in [ix as Dbu * px, (ix + 1) as Dbu * px] {
                            shapes.push((
                                1,
                                Rect::new(x - hw, at.y.min(cy) - hw, x + hw, at.y.max(cy) + hw),
                            ));
                        }
                    }
                    bridges.push(Adapter {
                        net,
                        nodes,
                        shapes,
                        cuts: Vec::new(),
                    });
                    candidates.push(Access {
                        ix,
                        iy,
                        direct: false,
                        patch: None,
                        dx: at.x - ix as Dbu * px,
                        dy: at.y - cy,
                        cost: 0.25,
                    });
                }
            }
            terminals.push(Terminal {
                name: format!("{}/{name}", i.name),
                candidates,
            });
        }
        tasks.push(NetTask {
            net,
            name: design.nets[net as usize].clone(),
            terminals,
            fixed,
        });
    }
    let access_via = tech
        .via_above(0)
        .ok_or_else(|| GenError::Tech("no cut above the pin layer".into()))?;
    if opts.drop_landings {
        drop_conflicting_landings(&mut tasks, tech.routing[0].space);
    }
    // Where the description lets a cut slide farther along its track than a pad reaches,
    // two landings of the layer above may slide towards each other: of such a pair one
    // way is removed before routing.
    let slid = |a: &Access| -> Option<Rect> {
        (a.dy != 0 && a.dx == 0).then(|| {
            let h = access_via.size / 2;
            Rect::centered(
                a.ix as Dbu * px,
                a.iy as Dbu * py + a.dy,
                h + access_via.enc_above,
                h + access_via.endcap_above,
            )
        })
    };
    if tech.grid.cut_slide.is_some() {
        drop_conflicting(&mut tasks, tech.routing[1].space, slid);
    }
    // The third signal layer is vertical. Claim the continuous spine alongside the upper
    // rows before routing so local connections and word lines can cross it horizontally
    // without blocking vertical routing tracks over the bottom-row corner cells.
    let upper_iy = rail0 + fp.bottom_rows * rows_per_track;
    for (offset, net) in row_spines.iter().enumerate() {
        let task = tasks
            .iter_mut()
            .find(|t| t.net == net.0)
            .ok_or_else(|| GenError::Internal(format!("row spine {net:?} has no routing task")))?;
        let ys = task
            .terminals
            .iter()
            .flat_map(|t| t.candidates.iter().map(|a| a.iy));
        if let (Some(lo), Some(hi)) = (ys.clone().min(), ys.max()) {
            let lo = lo.max(upper_iy);
            if lo <= hi {
                let ix = (track(fp.upper_sites) / stride + 1 + offset as u32) * stride;
                task.fixed.extend((lo..=hi).map(|iy| (2, ix, iy)));
            }
        }
    }
    let (mut routes, stats) = router.route(&tasks)?;
    routes.extend(supply);

    // ---- shapes -------------------------------------------------------------------------------
    let pin_layer = &tech.routing[0];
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
            a1 = a1.max(d.min_length);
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
            if a.direct {
                continue;
            }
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
    for adapter in adapters.iter().chain(&bridges) {
        for &(layer, rect) in &adapter.shapes {
            wires.push(Wire {
                layer,
                rect,
                net: NetId(adapter.net),
            });
        }
        for &rect in &adapter.cuts {
            cuts.push(Cut {
                via: via_index(0)?,
                rect,
                net: NetId(adapter.net),
            });
        }
    }
    // Landings over cuts that slid along their track must keep the spacing of their layer
    // to each other (to everything else they keep it by the rule of one free node).
    if tech.grid.cut_slide.is_some() {
        let mut over: Vec<(Rect, u32)> = Vec::new();
        for r in &routes {
            for a in &r.access {
                if let Some(rect) = slid(a) {
                    over.push((rect, r.net));
                }
            }
        }
        over.sort_by_key(|l| (l.0.x0, l.0.y0));
        let space = tech.routing[1].space;
        let limit = space as i128 * space as i128;
        for (k, a) in over.iter().enumerate() {
            for b in over[k + 1..].iter().take_while(|b| b.0.x0 - a.0.x1 < space) {
                if a.1 != b.1 && a.0.dist2(&b.0) < limit {
                    return Err(GenError::Route(format!(
                        "the landings over the cuts of {} and {} are closer than the spacing of {}",
                        design.nets[a.1 as usize], design.nets[b.1 as usize], tech.routing[1].name
                    )));
                }
            }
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
                    "{LANDING_CONFLICT} of {} and {} are closer than the spacing of {}",
                    design.nets[a.net.0 as usize], design.nets[b.net.0 as usize], pin_layer.name
                )));
            }
        }
    }

    if tech.name == "sky130hd" {
        insert_sky130_antenna_jumpers(tech, &mut wires, &mut cuts, [design.vdd, design.vss]);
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
    // Where the rows left of an array end over the longer last row below it.
    let mut extra: Vec<(GdsLayer, Rect)> = Vec::new();
    if let (Some(_), Some((layer, cap))) = (&fp.array, &tech.stdcells.well_cap) {
        let last = fp.bottom_rows.saturating_sub(1);
        if fp.bottom_rows > 0
            && fp.upper_sites < fp.sites
            && Floorplan::row_orient(last) == rustsram_tech::Orient::N
        {
            let y = fp.origin_y + fp.bottom_rows as Dbu * tech.stdcells.row_height;
            let x0 = fp.origin_x + (fp.upper_sites.saturating_sub(1)) as Dbu * site;
            extra.push((
                tech.drawing(layer),
                Rect::new(x0, y, fp.origin_x + fp.sites as Dbu * site, y + cap),
            ));
        }
    }
    let (layout, top) = draw(
        &design,
        &[(&design, Trans::shift(0, 0))],
        &fp,
        tech,
        cells,
        kit,
        &wires,
        &cuts,
        &pins,
        &extra,
    )?;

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
        extra,
    })
}

/// Removes ways to reach a pin whose landing on the pin layer would come closer than the
/// layer's spacing to the landing of another pin without touching it. The router chooses
/// one way per pin and does not look at the landings of other pins; of two that cannot
/// both be drawn, the pin with more ways left gives its one up (the later pin on a tie),
/// and a pin never gives up its last way: the check after routing still reports that
/// case.
fn drop_conflicting_landings(tasks: &mut [NetTask], space: Dbu) {
    drop_conflicting(tasks, space, |access| access.patch);
}

/// [`drop_conflicting_landings`] for any shape that a way to a pin adds: `shape` gives it,
/// or `None` for a way that adds none.
fn drop_conflicting(tasks: &mut [NetTask], space: Dbu, shape: impl Fn(&Access) -> Option<Rect>) {
    // (landing, task, terminal, candidate)
    let mut landings: Vec<(Rect, usize, usize, usize)> = Vec::new();
    for (t, task) in tasks.iter().enumerate() {
        for (k, terminal) in task.terminals.iter().enumerate() {
            for (c, access) in terminal.candidates.iter().enumerate() {
                if let Some(patch) = shape(access) {
                    landings.push((patch, t, k, c));
                }
            }
        }
    }
    landings.sort_by_key(|l| (l.0.x0, l.0.y0));
    let limit = space as i128 * space as i128;
    let mut left: Vec<Vec<usize>> = tasks
        .iter()
        .map(|task| task.terminals.iter().map(|t| t.candidates.len()).collect())
        .collect();
    let mut dropped: Vec<(usize, usize, usize)> = Vec::new();
    for (i, a) in landings.iter().enumerate() {
        if dropped.contains(&(a.1, a.2, a.3)) {
            continue;
        }
        for b in landings[i + 1..]
            .iter()
            .take_while(|b| b.0.x0 - a.0.x1 < space)
        {
            if (a.1, a.2) == (b.1, b.2)
                || dropped.contains(&(b.1, b.2, b.3))
                || a.0.touches(&b.0)
                || a.0.dist2(&b.0) >= limit
            {
                continue;
            }
            let (na, nb) = (left[a.1][a.2], left[b.1][b.2]);
            let loser = if na > nb && na > 1 {
                a
            } else if nb > 1 {
                b
            } else if na > 1 {
                a
            } else {
                continue;
            };
            left[loser.1][loser.2] -= 1;
            dropped.push((loser.1, loser.2, loser.3));
            if std::ptr::eq(loser, a) {
                break;
            }
        }
    }
    // Highest candidate index first, so that the indices of the others stay valid.
    dropped.sort_unstable_by(|x, y| y.cmp(x));
    for (t, k, c) in dropped {
        tasks[t].terminals[k].candidates.remove(c);
    }
}

/// Breaks long SKY130A `met3` and `met4` signal runs with upper-layer metal jumpers
/// (`met4` over `met3`, `met5` over `met4`) so partial sidewall antenna ratios stay
/// below the foundry limit without altering connectivity or device counts.
fn insert_sky130_antenna_jumpers(
    tech: &Tech,
    wires: &mut Vec<Wire>,
    cuts: &mut Vec<Cut>,
    supplies: [NetId; 2],
) {
    if tech.routing.len() < 6 || tech.vias.len() < 5 {
        return;
    }
    let grid = tech.manufacturing_grid.max(1);
    let snap = |v: Dbu| v.div_euclid(grid) * grid;

    // ---- Pass 1: break vertical met3 signal wires (> 45 um) with met4 jumpers -------------
    let l3 = &tech.routing[3];
    let l4 = &tech.routing[4];
    let v3 = &tech.vias[3];
    let m3_max_seg: Dbu = 45_000;
    let m3_gap: Dbu = 600;
    let v3_off: Dbu = round_up(m3_gap / 2 + v3.size / 2 + v3.enc_below, grid);
    let m4_j_hw: Dbu = l4.width / 2;
    let m4_j_hh: Dbu = round_up(v3_off + v3.size / 2 + v3.enc_above, grid);
    let m4_clear: Dbu = l4.wide_space;

    let mut m3_work: Vec<Wire> = Vec::new();
    let mut kept_wires: Vec<Wire> = Vec::with_capacity(wires.len());
    for w in wires.drain(..) {
        if w.layer == 3
            && !supplies.contains(&w.net)
            && w.rect.width() == l3.width
            && w.rect.height() > m3_max_seg
        {
            m3_work.push(w);
        } else {
            kept_wires.push(w);
        }
    }
    let mut new_m4_jumpers: Vec<Wire> = Vec::new();
    let mut new_v3_cuts: Vec<Cut> = Vec::new();
    for wire in m3_work {
        let cx = (wire.rect.x0 + wire.rect.x1) / 2;
        let existing_vias: Vec<Dbu> = cuts
            .iter()
            .filter(|c| (c.via == 2 || c.via == 3) && c.rect.overlaps(&wire.rect))
            .map(|c| (c.rect.y0 + c.rect.y1) / 2)
            .collect();
        let mut segments = vec![(wire.rect.y0, wire.rect.y1)];
        let mut final_segs = Vec::new();
        while let Some((y0, y1)) = segments.pop() {
            if y1 - y0 <= m3_max_seg {
                final_segs.push((y0, y1));
                continue;
            }
            let mid = snap((y0 + y1) / 2);
            let min_y = y0 + v3_off + v3.size / 2 + 400;
            let max_y = y1 - v3_off - v3.size / 2 - 400;
            let mut chosen = None;
            let max_delta = ((y1 - y0) / 3).min(25_000);
            let mut delta: Dbu = 0;
            while delta <= max_delta && chosen.is_none() {
                let signs: &[Dbu] = if delta == 0 { &[0] } else { &[1, -1] };
                for &sign in signs {
                    let yc = snap(mid + sign * delta);
                    if yc < min_y || yc > max_y {
                        continue;
                    }
                    if existing_vias
                        .iter()
                        .any(|&vy| (vy - yc).abs() < v3_off + 500)
                    {
                        continue;
                    }
                    let m4_rect = Rect::centered(cx, yc, m4_j_hw, m4_j_hh);
                    let m4_guard = m4_rect.grown(m4_clear);
                    if kept_wires
                        .iter()
                        .chain(&new_m4_jumpers)
                        .any(|other| other.layer == 4 && other.rect.overlaps(&m4_guard))
                    {
                        continue;
                    }
                    let c_lo = Rect::centered(cx, yc - v3_off, v3.size / 2, v3.size / 2);
                    let c_hi = Rect::centered(cx, yc + v3_off, v3.size / 2, v3.size / 2);
                    let via_clash = |r: Rect| {
                        let g = r.grown(v3.space);
                        cuts.iter()
                            .chain(&new_v3_cuts)
                            .any(|c| c.via == 3 && c.rect.overlaps(&g))
                    };
                    if via_clash(c_lo) || via_clash(c_hi) {
                        continue;
                    }
                    chosen = Some((yc, m4_rect, c_lo, c_hi));
                    break;
                }
                delta += 100;
            }
            if let Some((yc, m4_rect, c_lo, c_hi)) = chosen {
                new_m4_jumpers.push(Wire {
                    layer: 4,
                    rect: m4_rect,
                    net: wire.net,
                });
                new_v3_cuts.push(Cut {
                    via: 3,
                    rect: c_lo,
                    net: wire.net,
                });
                new_v3_cuts.push(Cut {
                    via: 3,
                    rect: c_hi,
                    net: wire.net,
                });
                segments.push((y0, yc - m3_gap / 2));
                segments.push((yc + m3_gap / 2, y1));
            } else {
                final_segs.push((y0, y1));
            }
        }
        for (y0, y1) in final_segs {
            kept_wires.push(Wire {
                layer: 3,
                rect: Rect::new(wire.rect.x0, y0, wire.rect.x1, y1),
                net: wire.net,
            });
        }
    }
    kept_wires.extend(new_m4_jumpers);
    cuts.extend(new_v3_cuts);
    *wires = kept_wires;

    // ---- Pass 2: isolate via3 drops on long horizontal met4 wires (> 22 um) with met5 ----
    let l5 = &tech.routing[5];
    let v4 = &tech.vias[4];
    let m4_max_stub: Dbu = 15_000;
    let m4_gap: Dbu = 600;
    let m4_pad_h: Dbu = round_up(v4.size / 2 + v4.enc_below, grid);
    let v4_off: Dbu = m4_gap / 2 + m4_pad_h;
    let m5_hh: Dbu = l5.width / 2;
    let m5_hw: Dbu = round_up(
        (v4_off + v4.size / 2 + v4.enc_above).max((l5.min_area / l5.width + 1) / 2),
        grid,
    );
    let m4_jump_half_x: Dbu = v4_off + m4_pad_h;
    let m4_x_clear: Dbu = l4.wide_space;
    let m4_y_clear: Dbu = l4.space;
    let m5_enc: Dbu = v4.size / 2 + v4.enc_above;

    let mut m4_long_indices: Vec<usize> = wires
        .iter()
        .enumerate()
        .filter(|(_, w)| {
            w.layer == 4
                && !supplies.contains(&w.net)
                && w.rect.height() == l4.width
                && w.rect.width() > 22_000
        })
        .map(|(i, _)| i)
        .collect();
    // Longest wires first so they get first pick of met5 slots.
    m4_long_indices.sort_by(|&a, &b| wires[b].rect.width().cmp(&wires[a].rect.width()));

    let mut replaced: BTreeMap<usize, Vec<Wire>> = BTreeMap::new();
    let mut added_m4_pads: Vec<Wire> = Vec::new();
    let mut added_m5: Vec<Wire> = Vec::new();
    let mut added_v4: Vec<Cut> = Vec::new();
    let pad_flush_dy = m4_pad_h - l4.width / 2;
    let m5_y_slack = (m5_hh - (v4.size / 2 + v4.enc_above)).max(0);
    let m5_y_shifts: [Dbu; 3] = if m5_y_slack >= grid {
        let s = snap(m5_y_slack);
        [0, s, -s]
    } else {
        [0, 0, 0]
    };

    struct M4Work {
        idx: usize,
        v3_xs: Vec<Dbu>,
        groups: Vec<(Dbu, Dbu)>,
        cut_gaps: Vec<(Dbu, Dbu)>,
        bridged_left: Vec<bool>,
        bridged_right: Vec<bool>,
    }

    let mut works: Vec<M4Work> = Vec::new();
    for idx in m4_long_indices {
        let wire = wires[idx];
        let mut v3_xs: Vec<Dbu> = cuts
            .iter()
            .filter(|c| c.via == 3 && c.rect.overlaps(&wire.rect))
            .map(|c| (c.rect.x0 + c.rect.x1) / 2)
            .collect();
        v3_xs.sort_unstable();
        v3_xs.dedup();
        if v3_xs.is_empty() {
            continue;
        }
        // Group nearby via3 drops (within m4_max_stub) into islands.
        let mut groups: Vec<(Dbu, Dbu)> = Vec::new();
        for vx in v3_xs.iter().copied() {
            if let Some(last) = groups.last_mut()
                && vx - last.0 <= m4_max_stub
            {
                last.1 = vx;
            } else {
                groups.push((vx, vx));
            }
        }
        let n = groups.len();
        works.push(M4Work {
            idx,
            v3_xs,
            groups,
            cut_gaps: Vec::new(),
            bridged_left: vec![false; n],
            bridged_right: vec![false; n],
        });
    }

    // Helper: check if proposed met4 pads + met5 bar are DRC-clear against all other wires/pads/m5.
    let fits = |idx: usize,
                pads: &[Rect],
                m5_rect: Rect,
                wires: &[Wire],
                added_m4_pads: &[Wire],
                added_m5: &[Wire]| {
        let m4_clash =
            pads.iter().any(|pad| {
                let pad_guard = Rect::new(
                    pad.x0 - m4_x_clear,
                    pad.y0 - m4_y_clear,
                    pad.x1 + m4_x_clear,
                    pad.y1 + m4_y_clear,
                );
                wires.iter().enumerate().any(|(j, other)| {
                    j != idx && other.layer == 4 && other.rect.overlaps(&pad_guard)
                }) || added_m4_pads.iter().any(|p| p.rect.overlaps(&pad_guard))
            });
        let m5_guard = m5_rect.grown(l5.space);
        let m5_clash = added_m5.iter().any(|m| m.rect.overlaps(&m5_guard));
        !m4_clash && !m5_clash
    };

    // Pass 1: place 3-via met5 bridges over all interior tight via3 groups BEFORE 2-via jumpers
    // so every interior gate island receives at most ONE via4 cut (keeping via4.cut <= 6) and
    // nearby 2-via jumpers cannot steal the met5 space above/below an interior island.
    for work in &mut works {
        let idx = work.idx;
        let wire = wires[idx];
        let cy = (wire.rect.y0 + wire.rect.y1) / 2;
        for g in 0..work.groups.len() {
            let (glo, ghi) = work.groups[g];
            let left_bound = if g == 0 {
                wire.rect.x0
            } else {
                work.groups[g - 1].1
            };
            let right_bound = if g + 1 == work.groups.len() {
                wire.rect.x1
            } else {
                work.groups[g + 1].0
            };
            let need_left = glo - left_bound > m4_max_stub;
            let need_right = right_bound - ghi > m4_max_stub;
            if !need_left || !need_right || ghi - glo > 8_000 {
                continue;
            }
            'search: for offset in (0..=8_000).step_by(400) {
                for &mirror in &[false, true] {
                    let (gap_l0, gap_l1, x_l, x_b, gap_r0, gap_r1, x_r) = if !mirror {
                        let gl1 = snap(glo - 300 - offset);
                        let gl0 = gl1 - m4_gap;
                        let xl = gl0 - m4_pad_h;
                        let xb = snap(ghi + 410 + m4_pad_h + offset);
                        let gr0 = xb + m4_pad_h;
                        let gr1 = gr0 + m4_gap;
                        let xr = gr1 + m4_pad_h;
                        (gl0, gl1, xl, xb, gr0, gr1, xr)
                    } else {
                        let gr0 = snap(ghi + 300 + offset);
                        let gr1 = gr0 + m4_gap;
                        let xr = gr1 + m4_pad_h;
                        let xb = snap(glo - 410 - m4_pad_h - offset);
                        let gl1 = xb - m4_pad_h;
                        let gl0 = gl1 - m4_gap;
                        let xl = gl0 - m4_pad_h;
                        (gl0, gl1, xl, xb, gr0, gr1, xr)
                    };
                    if x_l - m4_pad_h < left_bound + 400 || x_r + m4_pad_h > right_bound - 400 {
                        continue;
                    }
                    if x_b - x_l < v4.size + v4.space || x_r - x_b < v4.size + v4.space {
                        continue;
                    }
                    if work.v3_xs.iter().any(|&vx| {
                        (vx >= gap_l0 - 200 && vx <= gap_l1 + 200)
                            || (vx >= gap_r0 - 200 && vx <= gap_r1 + 200)
                    }) {
                        continue;
                    }
                    if work
                        .cut_gaps
                        .iter()
                        .any(|&(g0, g1)| !(x_r + m4_pad_h < g0 - 400 || x_l - m4_pad_h > g1 + 400))
                    {
                        continue;
                    }
                    for dy in [0, pad_flush_dy, -pad_flush_dy] {
                        let py = cy + dy;
                        let pad_l = Rect::centered(x_l, py, m4_pad_h, m4_pad_h);
                        let pad_b = Rect::centered(x_b, py, m4_pad_h, m4_pad_h);
                        let pad_r = Rect::centered(x_r, py, m4_pad_h, m4_pad_h);
                        for m5_dy in m5_y_shifts {
                            let m5_rect = Rect::new(
                                snap(x_l - m5_enc),
                                py + m5_dy - m5_hh,
                                round_up(x_r + m5_enc, grid),
                                py + m5_dy + m5_hh,
                            );
                            if fits(
                                idx,
                                &[pad_l, pad_b, pad_r],
                                m5_rect,
                                wires,
                                &added_m4_pads,
                                &added_m5,
                            ) {
                                work.cut_gaps.push((gap_l0, gap_l1));
                                work.cut_gaps.push((gap_r0, gap_r1));
                                for pad in [pad_l, pad_b, pad_r] {
                                    added_m4_pads.push(Wire {
                                        layer: 4,
                                        rect: pad,
                                        net: wire.net,
                                    });
                                }
                                added_m5.push(Wire {
                                    layer: 5,
                                    rect: m5_rect,
                                    net: wire.net,
                                });
                                for vx in [x_l, x_b, x_r] {
                                    added_v4.push(Cut {
                                        via: 4,
                                        rect: Rect::centered(vx, py, v4.size / 2, v4.size / 2),
                                        net: wire.net,
                                    });
                                }
                                work.bridged_left[g] = true;
                                work.bridged_right[g] = true;
                                break 'search;
                            }
                        }
                    }
                }
            }
        }
    }

    let mut removed_v3: Vec<usize> = Vec::new();
    // Pass 1.5: when a vertical met3 jog bridges two long horizontal met4 wires on the same net,
    // both wires would each place a via4 jumper on opposite sides of the jog, giving the shared
    // met3 gate island 2 via4 cuts (violating via4.cut <= 6). Instead, disconnect one met4 track
    // from the met3 jog (removing its via3) and bridge both met4 tracks across a single 3-via
    // met5 jumper so the gate island sees only 1 via4 cut.
    let work_by_wire: BTreeMap<usize, usize> = works
        .iter()
        .enumerate()
        .map(|(wi, w)| (w.idx, wi))
        .collect();
    let mut handled_jogs: std::collections::BTreeSet<(usize, usize)> =
        std::collections::BTreeSet::new();
    let m3_candidates: Vec<(NetId, Rect)> = wires
        .iter()
        .filter(|w| w.layer == 3 && !supplies.contains(&w.net))
        .map(|w| (w.net, w.rect))
        .collect();
    for (m3_net, m3_rect) in m3_candidates {
        let mut hits: Vec<(usize, usize, Dbu)> = Vec::new(); // (cut_idx, work_idx, vx)
        for (ci, c) in cuts.iter().enumerate() {
            if c.via != 3 || c.net != m3_net || !c.rect.overlaps(&m3_rect) {
                continue;
            }
            if let Some(&wi) = work_by_wire
                .iter()
                .find(|&(&widx, _)| wires[widx].net == m3_net && c.rect.overlaps(&wires[widx].rect))
                .map(|(_, wi)| wi)
            {
                hits.push((ci, wi, (c.rect.x0 + c.rect.x1) / 2));
            }
        }
        if hits.len() != 2 || hits[0].1 == hits[1].1 {
            continue;
        }
        let pair_key = (hits[0].1.min(hits[1].1), hits[0].1.max(hits[1].1));
        if !handled_jogs.insert(pair_key) {
            continue;
        }
        let has_long_span = |wi: usize, vx: Dbu, wires: &[Wire], works: &[M4Work]| -> Option<i8> {
            let w = &works[wi];
            let rect = wires[w.idx].rect;
            let gi = w.groups.iter().position(|&(lo, hi)| vx >= lo && vx <= hi)?;
            let left_bound = if gi == 0 { rect.x0 } else { w.groups[gi - 1].1 };
            let right_bound = if gi + 1 == w.groups.len() {
                rect.x1
            } else {
                w.groups[gi + 1].0
            };
            let need_l = !w.bridged_left[gi] && w.groups[gi].0 - left_bound > m4_max_stub;
            let need_r = !w.bridged_right[gi] && right_bound - w.groups[gi].1 > m4_max_stub;
            match (need_l, need_r) {
                (true, false) => Some(-1),
                (false, true) => Some(1),
                _ => None,
            }
        };
        let Some(dir0) = has_long_span(hits[0].1, hits[0].2, wires, &works) else {
            continue;
        };
        let Some(dir1) = has_long_span(hits[1].1, hits[1].2, wires, &works) else {
            continue;
        };
        // Try keeping either wire as the gate-island carrier (A) and disconnecting the other (B).
        'jog: for &((_ca, wa, vxa, dira), (cb, wb, vxb, _dirb)) in &[
            (
                (hits[0].0, hits[0].1, hits[0].2, dir0),
                (hits[1].0, hits[1].1, hits[1].2, dir1),
            ),
            (
                (hits[1].0, hits[1].1, hits[1].2, dir1),
                (hits[0].0, hits[0].1, hits[0].2, dir0),
            ),
        ] {
            let idx_a = works[wa].idx;
            let idx_b = works[wb].idx;
            let wire_a = wires[idx_a];
            let wire_b = wires[idx_b];
            let cy_a = (wire_a.rect.y0 + wire_a.rect.y1) / 2;
            let cy_b = (wire_b.rect.y0 + wire_b.rect.y1) / 2;
            if (cy_a - cy_b).abs() < v4.size + v4.space - 2 * pad_flush_dy {
                continue;
            }
            let gi_a = match works[wa]
                .groups
                .iter()
                .position(|&(lo, hi)| vxa >= lo && vxa <= hi)
            {
                Some(g) => g,
                None => continue,
            };
            let (lo_x, hi_x) = if dira < 0 {
                let left_bound = if gi_a == 0 {
                    wire_a.rect.x0
                } else {
                    works[wa].groups[gi_a - 1].1
                };
                (
                    (left_bound + m4_jump_half_x + 400).max(vxa - m4_max_stub),
                    vxa - m4_jump_half_x - 400,
                )
            } else {
                let right_bound = if gi_a + 1 == works[wa].groups.len() {
                    wire_a.rect.x1
                } else {
                    works[wa].groups[gi_a + 1].0
                };
                (
                    vxa + m4_jump_half_x + 400,
                    (right_bound - m4_jump_half_x - 400).min(vxa + m4_max_stub),
                )
            };
            if lo_x > hi_x {
                continue;
            }
            let prefer_near = dira > 0;
            let mut x = if prefer_near { snap(lo_x) } else { snap(hi_x) };
            while (prefer_near && x <= hi_x) || (!prefer_near && x >= lo_x) {
                let ok_v3 = works[wa]
                    .v3_xs
                    .iter()
                    .all(|&vx| (vx - x).abs() >= m4_jump_half_x + 400);
                let ok_prev = works[wa].cut_gaps.iter().all(|&(g0, g1)| {
                    x + m4_jump_half_x < g0 - 400 || x - m4_jump_half_x > g1 + 400
                });
                if ok_v3 && ok_prev {
                    let x_al = x - v4_off;
                    let x_ar = x + v4_off;
                    for &x_bp in &[x_ar, x_al] {
                        let new_b_x0 = wire_b.rect.x0.min(x_bp - m4_pad_h);
                        let new_b_x1 = wire_b.rect.x1.max(x_bp + m4_pad_h);
                        // Check any extension of wire B for met4 collisions.
                        let mut ext_ok = true;
                        for &(ex0, ex1) in &[(new_b_x0, wire_b.rect.x0), (wire_b.rect.x1, new_b_x1)]
                        {
                            if ex1 > ex0 {
                                let ext = Rect::new(ex0, wire_b.rect.y0, ex1, wire_b.rect.y1);
                                let guard = Rect::new(
                                    ext.x0 - m4_x_clear,
                                    ext.y0 - m4_y_clear,
                                    ext.x1 + m4_x_clear,
                                    ext.y1 + m4_y_clear,
                                );
                                if wires.iter().enumerate().any(|(j, other)| {
                                    j != idx_b && other.layer == 4 && other.rect.overlaps(&guard)
                                }) || added_m4_pads.iter().any(|p| p.rect.overlaps(&guard))
                                {
                                    ext_ok = false;
                                    break;
                                }
                            }
                        }
                        if !ext_ok {
                            continue;
                        }
                        for dy_a in [0, pad_flush_dy, -pad_flush_dy] {
                            let py_a = cy_a + dy_a;
                            for dy_b in [0, pad_flush_dy, -pad_flush_dy] {
                                let py_b = cy_b + dy_b;
                                if (py_a - py_b).abs()
                                    < (v4.size + v4.space).max(2 * m4_pad_h + l4.wide_space)
                                {
                                    continue;
                                }
                                let pad_al = Rect::centered(x_al, py_a, m4_pad_h, m4_pad_h);
                                let pad_ar = Rect::centered(x_ar, py_a, m4_pad_h, m4_pad_h);
                                let pad_b = Rect::centered(x_bp, py_b, m4_pad_h, m4_pad_h);
                                let m5_rect = Rect::new(
                                    snap(x_al - m5_enc),
                                    py_a.min(py_b) - m5_hh,
                                    round_up(x_ar + m5_enc, grid),
                                    py_a.max(py_b) + m5_hh,
                                );
                                if fits(
                                    idx_a,
                                    &[pad_al, pad_ar],
                                    m5_rect,
                                    wires,
                                    &added_m4_pads,
                                    &added_m5,
                                ) && fits(
                                    idx_b,
                                    &[pad_b],
                                    m5_rect,
                                    wires,
                                    &added_m4_pads,
                                    &added_m5,
                                ) {
                                    // Also ensure pad_b doesn't clash with wire_a/pad_a and vice versa
                                    // (already checked by fits against wires, and py_a/py_b separation checks pads).
                                    removed_v3.push(cb);
                                    wires[idx_b].rect.x0 = new_b_x0;
                                    wires[idx_b].rect.x1 = new_b_x1;
                                    works[wa].cut_gaps.push((x - m4_gap / 2, x + m4_gap / 2));
                                    if dira < 0 {
                                        works[wa].bridged_left[gi_a] = true;
                                    } else {
                                        works[wa].bridged_right[gi_a] = true;
                                    }
                                    // Remove disconnected via3 from B's work item and rebuild its groups.
                                    let old_bridged: BTreeMap<(Dbu, Dbu), (bool, bool)> = works[wb]
                                        .groups
                                        .iter()
                                        .enumerate()
                                        .map(|(i, &g)| {
                                            (
                                                g,
                                                (
                                                    works[wb].bridged_left[i],
                                                    works[wb].bridged_right[i],
                                                ),
                                            )
                                        })
                                        .collect();
                                    works[wb].v3_xs.retain(|&vx| vx != vxb);
                                    let mut new_groups: Vec<(Dbu, Dbu)> = Vec::new();
                                    for vx in works[wb].v3_xs.iter().copied() {
                                        if let Some(last) = new_groups.last_mut()
                                            && vx - last.0 <= m4_max_stub
                                        {
                                            last.1 = vx;
                                        } else {
                                            new_groups.push((vx, vx));
                                        }
                                    }
                                    works[wb].bridged_left = new_groups
                                        .iter()
                                        .map(|g| old_bridged.get(g).is_some_and(|b| b.0))
                                        .collect();
                                    works[wb].bridged_right = new_groups
                                        .iter()
                                        .map(|g| old_bridged.get(g).is_some_and(|b| b.1))
                                        .collect();
                                    works[wb].groups = new_groups;
                                    for pad in [pad_al, pad_ar, pad_b] {
                                        added_m4_pads.push(Wire {
                                            layer: 4,
                                            rect: pad,
                                            net: wire_a.net,
                                        });
                                    }
                                    added_m5.push(Wire {
                                        layer: 5,
                                        rect: m5_rect,
                                        net: wire_a.net,
                                    });
                                    for (vx, vy) in [(x_al, py_a), (x_ar, py_a), (x_bp, py_b)] {
                                        added_v4.push(Cut {
                                            via: 4,
                                            rect: Rect::centered(vx, vy, v4.size / 2, v4.size / 2),
                                            net: wire_a.net,
                                        });
                                    }
                                    break 'jog;
                                }
                            }
                        }
                    }
                }
                if prefer_near {
                    x += 200;
                } else {
                    x -= 200;
                }
            }
        }
    }

    // Pass 2: handle remaining unbridged long spans with standard 2-via met5 jumpers.
    for work in &mut works {
        let idx = work.idx;
        let wire = wires[idx];
        let cy = (wire.rect.y0 + wire.rect.y1) / 2;
        let mut desired_ranges: Vec<(Dbu, Dbu, bool)> = Vec::new();
        if !work.groups.is_empty() {
            let first_v = work.groups[0].0;
            if !work.bridged_left[0] && first_v - wire.rect.x0 > m4_max_stub {
                desired_ranges.push((
                    wire.rect.x0 + m4_jump_half_x + 400,
                    first_v - m4_jump_half_x - 400,
                    false,
                ));
            }
            for g in 0..work.groups.len().saturating_sub(1) {
                let a = work.groups[g].1;
                let b = work.groups[g + 1].0;
                if b - a <= m4_max_stub {
                    continue;
                }
                let min_x = a + m4_jump_half_x + 400;
                let max_x = b - m4_jump_half_x - 400;
                if min_x > max_x {
                    continue;
                }
                let left_done = work.bridged_right[g];
                let right_done = work.bridged_left[g + 1];
                match (left_done, right_done) {
                    (true, true) => {}
                    (true, false) => desired_ranges.push((min_x, max_x, false)),
                    (false, true) => desired_ranges.push((min_x, max_x, true)),
                    (false, false) if b - a <= 2 * m4_max_stub => {
                        desired_ranges.push((min_x, max_x, true));
                    }
                    (false, false) => {
                        let mid = (a + b) / 2;
                        desired_ranges.push((min_x, max_x.min(mid), true));
                        desired_ranges.push((min_x.max(mid), max_x, false));
                    }
                }
            }
            let last_idx = work.groups.len() - 1;
            let last_v = work.groups[last_idx].1;
            if !work.bridged_right[last_idx] && wire.rect.x1 - last_v > m4_max_stub {
                desired_ranges.push((
                    last_v + m4_jump_half_x + 400,
                    wire.rect.x1 - m4_jump_half_x - 400,
                    true,
                ));
            }
        }
        for (lo, hi, prefer_lo) in desired_ranges {
            if lo > hi {
                continue;
            }
            let step: Dbu = 200;
            let mut x = if prefer_lo { snap(lo) } else { snap(hi) };
            let mut placed = false;
            while !placed && ((prefer_lo && x <= hi) || (!prefer_lo && x >= lo)) {
                let ok_via3 = work
                    .v3_xs
                    .iter()
                    .all(|&vx| (vx - x).abs() >= m4_jump_half_x + 400);
                let ok_prev = work.cut_gaps.iter().all(|&(g0, g1)| {
                    x + m4_jump_half_x < g0 - 400 || x - m4_jump_half_x > g1 + 400
                });
                if ok_via3 && ok_prev {
                    'dy_try: for dy in [0, pad_flush_dy, -pad_flush_dy] {
                        let py = cy + dy;
                        let pad_l = Rect::centered(x - v4_off, py, m4_pad_h, m4_pad_h);
                        let pad_r = Rect::centered(x + v4_off, py, m4_pad_h, m4_pad_h);
                        for m5_dy in m5_y_shifts {
                            let m5_rect = Rect::centered(x, py + m5_dy, m5_hw, m5_hh);
                            if fits(
                                idx,
                                &[pad_l, pad_r],
                                m5_rect,
                                wires,
                                &added_m4_pads,
                                &added_m5,
                            ) {
                                work.cut_gaps.push((x - m4_gap / 2, x + m4_gap / 2));
                                added_m4_pads.push(Wire {
                                    layer: 4,
                                    rect: pad_l,
                                    net: wire.net,
                                });
                                added_m4_pads.push(Wire {
                                    layer: 4,
                                    rect: pad_r,
                                    net: wire.net,
                                });
                                added_m5.push(Wire {
                                    layer: 5,
                                    rect: m5_rect,
                                    net: wire.net,
                                });
                                added_v4.push(Cut {
                                    via: 4,
                                    rect: Rect::centered(x - v4_off, py, v4.size / 2, v4.size / 2),
                                    net: wire.net,
                                });
                                added_v4.push(Cut {
                                    via: 4,
                                    rect: Rect::centered(x + v4_off, py, v4.size / 2, v4.size / 2),
                                    net: wire.net,
                                });
                                placed = true;
                                break 'dy_try;
                            }
                        }
                    }
                }
                if prefer_lo {
                    x += step;
                } else {
                    x -= step;
                }
            }
        }
        if !work.cut_gaps.is_empty() {
            work.cut_gaps.sort_unstable();
            let mut pieces = Vec::with_capacity(work.cut_gaps.len() + 1);
            let mut cur_x = wire.rect.x0;
            for &(g0, g1) in &work.cut_gaps {
                if g0 > cur_x {
                    pieces.push(Wire {
                        layer: 4,
                        rect: Rect::new(cur_x, wire.rect.y0, g0, wire.rect.y1),
                        net: wire.net,
                    });
                }
                cur_x = g1;
            }
            if wire.rect.x1 > cur_x {
                pieces.push(Wire {
                    layer: 4,
                    rect: Rect::new(cur_x, wire.rect.y0, wire.rect.x1, wire.rect.y1),
                    net: wire.net,
                });
            }
            replaced.insert(idx, pieces);
        }
    }
    if !removed_v3.is_empty() {
        let removed: std::collections::BTreeSet<usize> = removed_v3.into_iter().collect();
        let mut idx = 0usize;
        cuts.retain(|_| {
            let keep = !removed.contains(&idx);
            idx += 1;
            keep
        });
    }
    if !replaced.is_empty() {
        let mut rebuilt = Vec::with_capacity(wires.len() + added_m4_pads.len() + added_m5.len());
        for (i, w) in wires.drain(..).enumerate() {
            if let Some(pieces) = replaced.remove(&i) {
                rebuilt.extend(pieces);
            } else {
                rebuilt.push(w);
            }
        }
        rebuilt.extend(added_m4_pads);
        rebuilt.extend(added_m5);
        *wires = rebuilt;
        cuts.extend(added_v4);
    }
}

/// Draws the top cell of a macro: the cells of every part of `design` under the
/// transformation of the part, the array if the floorplan says it is drawn here, the
/// routing, the pins and the outline.
#[allow(clippy::too_many_arguments)]
fn draw(
    design: &Design,
    parts: &[(&Design, Trans)],
    fp: &Floorplan,
    tech: &Tech,
    cells: &LeafLibrary,
    kit: Option<&KitLibrary>,
    wires: &[Wire],
    cuts: &[Cut],
    pins: &[MacroPin],
    extra: &[(GdsLayer, Rect)],
) -> Result<(Library, CellId), GenError> {
    let mut layout = Library::new(design.name.clone());
    let mut top = Cell::new(design.name.clone());
    let mut imported: BTreeMap<&str, CellId> = BTreeMap::new();
    for (part, trans) in parts {
        for inst in &part.insts {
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
            top.place(id, trans.then(&instance_trans(inst, leaf.height)?));
        }
    }
    if let Some(array) = fp.array.as_ref().filter(|a| a.draw) {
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
    if let Some(fill) = &tech.poly_fill {
        // Every placement is single here; its whole extent (all layers) blocks the fill, and
        // so do the other shapes of the top cell that are not routing (wells).
        let mut blocked: Vec<Rect> = Vec::with_capacity(top.insts.len() + extra.len());
        for inst in &top.insts {
            if inst.array.is_some() {
                return Err(GenError::Internal(
                    "an arrayed placement in the top cell".into(),
                ));
            }
            if let Some(b) = layout.bbox(inst.cell, 16) {
                blocked.push(inst.trans.rect(&b));
            }
        }
        blocked.extend(extra.iter().map(|(_, r)| *r));
        let outline = Rect::new(0, 0, fp.width, fp.height);
        for r in poly_fill(fill, outline, &blocked, tech.manufacturing_grid) {
            top.rect(fill.layer, r);
        }
    }
    for (layer, rect) in extra {
        top.rect(*layer, *rect);
    }
    for w in wires {
        top.rect(tech.drawing(&tech.routing[w.layer].name), w.rect);
    }
    for c in cuts {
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
    for pin in pins {
        let (pin_purpose, text) = purposes(&pin.layer)?;
        for r in &pin.rects {
            top.rect(pin_purpose, *r);
            let c = r.center();
            top.label(text, pin.name.clone(), Point::new(c.x, c.y));
        }
    }
    top.rect(tech.boundary_layer, Rect::new(0, 0, fp.width, fp.height));
    let top = layout.add(top);
    Ok((layout, top))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn poly_fill_keeps_away_from_cells_and_the_outline() {
        let fill = rustsram_tech::PolyFill {
            layer: rustsram_tech::GdsLayer(5, 22),
            height: 1400,
            max_width: 5000,
            min_width: 700,
            space: 1000,
            keepout: 1200,
        };
        let outline = Rect::new(0, 0, 20_000, 10_000);
        let cell = Rect::new(8_000, 0, 12_000, 10_000);
        let shapes = poly_fill(&fill, outline, &[cell], 5);
        assert!(!shapes.is_empty());
        for (i, r) in shapes.iter().enumerate() {
            assert!(outline.grown(-fill.keepout).contains(r), "{r:?}");
            assert!(!r.overlaps(&cell.grown(fill.keepout)), "{r:?}");
            assert!(r.width() >= fill.min_width && r.width() <= fill.max_width);
            assert_eq!(r.height(), fill.height);
            for o in &shapes[i + 1..] {
                assert!(!r.grown(fill.space - 1).overlaps(o), "{r:?} {o:?}");
            }
            for v in [r.x0, r.y0, r.x1, r.y1] {
                assert_eq!(v % 5, 0);
            }
        }
        // Left of the cell, 1.2 to 6.8 um: one shape of 5 um, the rest is narrower than 0.7.
        assert!(shapes.iter().any(|r| r.x0 == 1200 && r.x1 == 6200));
        assert!(!shapes.iter().any(|r| r.x0 > 6200 && r.x1 <= 6800));
        // Nothing at all in an outline the keepout fills.
        assert!(poly_fill(&fill, Rect::new(0, 0, 3000, 3000), &[], 5).is_empty());
    }
}
