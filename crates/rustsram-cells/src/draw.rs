// SPDX-License-Identifier: Apache-2.0
//! Drawn transistors, from the front-end rules of the technology.
//!
//! A [`RowSpec`] is a strip of active area crossed by vertical gates: diffusion, gate,
//! diffusion, …, diffusion. A diffusion is contacted (a column of contacts under a Metal1
//! strap that carries its net) or open (the inner node of a series stack). A gate may get a
//! contact pad above or below the active; [`Painter::row`] moves each pad away from the
//! active until it keeps its spacing to everything drawn before it. The row is drawn into a
//! cell and returned as terminals and netlist devices; the caller connects the terminals.
//!
//! Every distance comes from [`DeviceRules`] and the Metal1, Metal2 and Via1 rules of the
//! technology. The PDK's decks are the judge: the drawn cells are checked by them, not by
//! this module.

use rustsram_tech::{Dbu, DeviceRules, GdsLayer, Point, Rect, RoutingLayer, Tech, ViaRule};

use crate::layout::Cell;

/// Errors of drawing.
#[derive(Debug, thiserror::Error)]
pub enum DrawError {
    /// The technology lacks something drawing needs.
    #[error("the technology has no {0}")]
    Missing(String),
    /// A request cannot be drawn.
    #[error("{0}")]
    Spec(String),
}

fn spec(message: String) -> DrawError {
    DrawError::Spec(message)
}

/// Channel type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mos {
    /// N-channel, in the substrate.
    N,
    /// P-channel, in an n-well.
    P,
}

/// Side of a row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    /// Above the active.
    Above,
    /// Below the active.
    Below,
}

/// One diffusion of a row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diff {
    /// Net of a contacted diffusion; `None` for an open one (inner diffusions only).
    pub net: Option<String>,
    /// Width along the row; 0 for the smallest legal width.
    pub width: Dbu,
    /// How far the Metal1 strap reaches below the active (0: just over the contacts).
    pub below: Dbu,
    /// How far the Metal1 strap reaches above the active.
    pub above: Dbu,
}

impl Diff {
    /// A contacted diffusion on a net.
    pub fn net(net: &str) -> Self {
        Self {
            net: Some(net.to_string()),
            width: 0,
            below: 0,
            above: 0,
        }
    }

    /// An open diffusion between two gates in series.
    pub fn open() -> Self {
        Self {
            net: None,
            width: 0,
            below: 0,
            above: 0,
        }
    }

    /// The same diffusion with its strap reaching beyond the active.
    pub fn reach(mut self, below: Dbu, above: Dbu) -> Self {
        self.below = below;
        self.above = above;
        self
    }

    /// The same diffusion at least `width` wide.
    pub fn wide(mut self, width: Dbu) -> Self {
        self.width = width;
        self
    }
}

/// One gate of a row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Gate {
    /// Net.
    pub net: String,
    /// Side of its contact pad, if the row draws one.
    pub pad: Option<Side>,
    /// Channel length; 0 for the row's.
    pub l: Dbu,
}

impl Gate {
    /// A gate without a pad (the caller connects its polysilicon).
    pub fn bare(net: &str) -> Self {
        Self {
            net: net.to_string(),
            pad: None,
            l: 0,
        }
    }

    /// A gate with a contact pad on one side.
    pub fn pad(net: &str, side: Side) -> Self {
        Self {
            net: net.to_string(),
            pad: Some(side),
            l: 0,
        }
    }

    /// The same gate with its own channel length.
    pub fn long(mut self, l: Dbu) -> Self {
        self.l = l;
        self
    }
}

/// A row of transistors sharing one active strip.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RowSpec {
    /// Prefix of the device names in the netlist.
    pub name: String,
    /// Channel type.
    pub mos: Mos,
    /// Channel width (height of the active).
    pub w: Dbu,
    /// Channel length; 0 for the smallest.
    pub l: Dbu,
    /// Net of the body.
    pub bulk: String,
    /// Diffusions from left to right, one more than gates.
    pub diffs: Vec<Diff>,
    /// Gates from left to right.
    pub gates: Vec<Gate>,
}

/// A piece of Metal1 that carries a net.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Terminal {
    /// Net.
    pub net: String,
    /// The Metal1 shape.
    pub metal1: Rect,
}

/// A transistor of the netlist.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    /// Instance name (without the `M` prefix of the netlist).
    pub name: String,
    /// Model.
    pub model: String,
    /// Drain.
    pub d: String,
    /// Gate.
    pub g: String,
    /// Source.
    pub s: String,
    /// Body.
    pub b: String,
    /// Width.
    pub w: Dbu,
    /// Length.
    pub l: Dbu,
}

/// A drawn row.
#[derive(Clone, Debug)]
pub struct Row {
    /// The active strip.
    pub activ: Rect,
    /// Each gate's polysilicon over the active with its end caps (without the extension to
    /// a pad).
    pub gates: Vec<Rect>,
    /// Each gate's pad: its Metal1, and its polysilicon.
    pub pads: Vec<Option<(Terminal, Rect)>>,
    /// Each diffusion's strap (`None` for open diffusions).
    pub diffs: Vec<Option<Terminal>>,
    /// The p+ implant of a p-channel row.
    pub implant: Option<Rect>,
    /// The n-well of a p-channel row.
    pub well: Option<Rect>,
    /// Devices, one per gate.
    pub devices: Vec<Device>,
}

impl Row {
    /// Bounding box of everything the row drew.
    pub fn bbox(&self) -> Rect {
        let mut b = self.activ;
        for g in &self.gates {
            b = b.union(g);
        }
        for (t, poly) in self.pads.iter().flatten() {
            b = b.union(&t.metal1).union(poly);
        }
        for t in self.diffs.iter().flatten() {
            b = b.union(&t.metal1);
        }
        for r in self.implant.iter().chain(&self.well) {
            b = b.union(r);
        }
        b
    }

    /// The strap of diffusion `i`.
    pub fn diff(&self, i: usize) -> Rect {
        self.diffs[i].as_ref().expect("contacted diffusion").metal1
    }
}

/// A well or substrate tie.
#[derive(Clone, Debug)]
pub struct Tie {
    /// Its active.
    pub activ: Rect,
    /// The Metal1 over its contacts.
    pub metal1: Rect,
    /// The implant (substrate tie) or the well (well tie) drawn with it.
    pub around: Rect,
}

/// Mask layers by role.
#[derive(Clone, Copy, Debug)]
struct Layers {
    activ: GdsLayer,
    poly: GdsLayer,
    cont: GdsLayer,
    psd: GdsLayer,
    nwell: GdsLayer,
}

/// Draws transistors and their connections with the rules of one technology.
#[derive(Debug)]
pub struct Painter<'t> {
    tech: &'t Tech,
    /// Front-end rules.
    pub d: &'t DeviceRules,
    /// Metal1 rules.
    pub m1: &'t RoutingLayer,
    /// Metal2 rules.
    pub m2: &'t RoutingLayer,
    /// Via1 rules.
    pub v1: &'t ViaRule,
    grid: Dbu,
    l: Layers,
}

impl<'t> Painter<'t> {
    /// A painter for the technology; it must describe its devices, Metal1, Metal2 and Via1.
    pub fn new(tech: &'t Tech) -> Result<Self, DrawError> {
        let d = tech
            .devices
            .as_ref()
            .ok_or_else(|| DrawError::Missing("[devices] rules".into()))?;
        let routing = |i: usize| {
            tech.routing
                .get(i)
                .ok_or_else(|| DrawError::Missing(format!("routing layer {}", i + 1)))
        };
        let v1 = tech
            .vias
            .first()
            .ok_or_else(|| DrawError::Missing("first via".into()))?;
        let layer = |name: &str| {
            tech.layers
                .get(name)
                .map(|l| l.drawing)
                .ok_or_else(|| DrawError::Missing(format!("layer {name}")))
        };
        let l = Layers {
            activ: layer(&d.activ)?,
            poly: layer(&d.poly)?,
            cont: layer(&d.cont)?,
            psd: layer(&d.psd)?,
            nwell: layer(&d.nwell)?,
        };
        Ok(Self {
            tech,
            d,
            m1: routing(0)?,
            m2: routing(1)?,
            v1,
            grid: tech.manufacturing_grid.max(1),
            l,
        })
    }

    /// Rounds up to the manufacturing grid.
    pub fn up(&self, v: Dbu) -> Dbu {
        -((-v).div_euclid(self.grid)) * self.grid
    }

    /// Rounds down to the manufacturing grid.
    pub fn down(&self, v: Dbu) -> Dbu {
        v.div_euclid(self.grid) * self.grid
    }

    fn on_grid(&self, what: &str, v: Dbu) -> Result<(), DrawError> {
        if v.rem_euclid(self.grid) != 0 {
            return Err(spec(format!("{what} {v} is off the {} grid", self.grid)));
        }
        Ok(())
    }

    /// Draws a rectangle on the drawing purpose of a named layer.
    pub fn rect(&self, cell: &mut Cell, layer: &str, r: Rect) {
        cell.rect(self.tech.drawing(layer), r);
    }

    /// Marks a pin: the shape on the layer's pin purpose and the net's name on its text
    /// purpose, at the shape's centre.
    pub fn pin(&self, cell: &mut Cell, layer: &str, r: Rect, net: &str) {
        let spec = &self.tech.layers[layer];
        if let Some(pin) = spec.pin {
            cell.rect(pin, r);
        }
        cell.label(spec.text.unwrap_or(spec.drawing), net, r.center());
    }

    /// Smallest end diffusion with a contact.
    pub fn end_contacted(&self) -> Dbu {
        let d = self.d;
        (d.cont_on_activ_to_poly + d.cont_size + d.activ_enclosure).max(d.sd_extension)
    }

    /// Smallest inner diffusion with a contact.
    pub fn inner_contacted(&self) -> Dbu {
        2 * self.d.cont_on_activ_to_poly + self.d.cont_size
    }

    /// Distance from the edge of an active of height `w` to the end of a diffusion strap that
    /// does not reach beyond it.
    pub fn strap_inset(&self, w: Dbu) -> Dbu {
        self.contact_column(w).1 - self.d.metal1_end_enclosure
    }

    /// Height of the contacts' column in an active of height `w`: `(count, first y offset)`.
    fn contact_column(&self, w: Dbu) -> (i64, Dbu) {
        let d = self.d;
        let n = ((w - 2 * d.activ_enclosure + d.cont_space) / (d.cont_size + d.cont_space)).max(1);
        let span = n * d.cont_size + (n - 1) * d.cont_space;
        (n, self.down((w - span) / 2))
    }

    /// Draws contacts in a column from `y0`, `n` of them, starting at `x0`.
    fn contacts_y(&self, cell: &mut Cell, x0: Dbu, y0: Dbu, n: i64) -> Rect {
        let d = self.d;
        for k in 0..n {
            let y = y0 + k * (d.cont_size + d.cont_space);
            cell.rect(
                self.l.cont,
                Rect::new(x0, y, x0 + d.cont_size, y + d.cont_size),
            );
        }
        let span = n * d.cont_size + (n - 1) * d.cont_space;
        Rect::new(x0, y0, x0 + d.cont_size, y0 + span)
    }

    /// Draws a row of transistors with the lower-left corner of its active at `at`.
    pub fn row(&self, cell: &mut Cell, at: Point, row: &RowSpec) -> Result<Row, DrawError> {
        let d = self.d;
        let ng = row.gates.len();
        if ng == 0 || row.diffs.len() != ng + 1 {
            return Err(spec(format!(
                "{}: {} gates need {} diffusions, not {}",
                row.name,
                ng,
                ng + 1,
                row.diffs.len()
            )));
        }
        if row.diffs[0].net.is_none() || row.diffs[ng].net.is_none() {
            return Err(spec(format!(
                "{}: the end diffusions need contacts",
                row.name
            )));
        }
        let l = if row.l == 0 { d.gate_length } else { row.l };
        let need_w = d.activ_width.max(d.cont_size + 2 * d.activ_enclosure);
        if row.w < need_w || l < d.gate_length {
            return Err(spec(format!(
                "{}: W {} / L {} below the smallest {} / {}",
                row.name, row.w, l, need_w, d.gate_length
            )));
        }
        self.on_grid("channel width", row.w)?;
        self.on_grid("channel length", l)?;
        self.on_grid("origin x", at.x)?;
        self.on_grid("origin y", at.y)?;

        let (y0, y1) = (at.y, at.y + row.w);
        let (nc, cy) = self.contact_column(row.w);
        let m1_end = d.metal1_end_enclosure;
        let strap_w = d.cont_size.max(self.m1.width);
        let mut x = at.x;
        let mut diffs: Vec<Option<Terminal>> = Vec::with_capacity(ng + 1);
        let mut gates: Vec<Rect> = Vec::with_capacity(ng);
        for (i, df) in row.diffs.iter().enumerate() {
            self.on_grid("diffusion width", df.width)?;
            let end = i == 0 || i == ng;
            let width = match (&df.net, end) {
                (Some(_), true) => self.end_contacted(),
                (Some(_), false) => self.inner_contacted(),
                (None, _) => d.poly_space,
            }
            .max(df.width);
            if let Some(net) = &df.net {
                // Contacts next to the gate at an end, centred between two gates.
                let cx0 = if i == 0 {
                    x + width - d.cont_on_activ_to_poly - d.cont_size
                } else if i == ng {
                    x + d.cont_on_activ_to_poly
                } else {
                    x + self.down((width - d.cont_size) / 2)
                };
                let col = self.contacts_y(cell, cx0, y0 + cy, nc);
                let sx0 = cx0 + self.down((d.cont_size - strap_w) / 2);
                // Over the contacts, and as far beyond the active as asked.
                let lo = if df.below > 0 {
                    (col.y0 - m1_end).min(y0 - df.below)
                } else {
                    col.y0 - m1_end
                };
                let hi = if df.above > 0 {
                    (col.y1 + m1_end).max(y1 + df.above)
                } else {
                    col.y1 + m1_end
                };
                let strap = Rect::new(sx0, lo, sx0 + strap_w, hi);
                cell.rect(self.tech.drawing(&self.m1.name), strap);
                diffs.push(Some(Terminal {
                    net: net.clone(),
                    metal1: strap,
                }));
            } else {
                diffs.push(None);
            }
            x += width;
            if i < ng {
                let gl = if row.gates[i].l == 0 {
                    l
                } else {
                    row.gates[i].l
                };
                if gl < d.gate_length {
                    return Err(spec(format!(
                        "{}: gate {i} shorter than the smallest",
                        row.name
                    )));
                }
                self.on_grid("channel length", gl)?;
                gates.push(Rect::new(x, y0 - d.end_cap, x + gl, y1 + d.end_cap));
                x += gl;
            }
        }
        let activ = Rect::new(at.x, y0, x, y1);
        if (activ.area() as i64) < d.activ_min_area {
            return Err(spec(format!(
                "{}: active area below the smallest",
                row.name
            )));
        }
        cell.rect(self.l.activ, activ);

        // Pads: each moves away from the active until it keeps its spacing.
        let mut poly: Vec<Rect> = gates.clone();
        let mut metal: Vec<Rect> = diffs.iter().flatten().map(|t| t.metal1).collect();
        let mut pads: Vec<Option<(Terminal, Rect)>> = vec![None; ng];
        for (i, g) in row.gates.iter().enumerate() {
            let Some(side) = g.pad else { continue };
            let flip = side == Side::Below;
            let f = |r: Rect| {
                if flip {
                    Rect::new(r.x0, -r.y1, r.x1, -r.y0)
                } else {
                    r
                }
            };
            let top = if flip { -y0 } else { y1 };
            let others_poly: Vec<Rect> = poly
                .iter()
                .enumerate()
                .filter(|&(k, _)| k != i)
                .map(|(_, r)| f(*r))
                .collect();
            let others_metal: Vec<Rect> = metal.iter().map(|r| f(*r)).collect();
            let gate = f(gates[i]);
            let (pad_poly, pad_m1, ext) =
                self.place_pad(&row.name, i, gate, top, &others_poly, &others_metal)?;
            let (pad_poly, pad_m1, ext) = (f(pad_poly), f(pad_m1), f(ext));
            let cont = Rect::new(
                pad_poly.x0 + d.poly_enclosure,
                pad_poly.y0 + d.poly_enclosure,
                pad_poly.x1 - d.poly_enclosure,
                pad_poly.y1 - d.poly_enclosure,
            );
            cell.rect(self.l.poly, ext);
            cell.rect(self.l.poly, pad_poly);
            cell.rect(self.l.cont, cont);
            cell.rect(self.tech.drawing(&self.m1.name), pad_m1);
            poly[i] = gates[i].union(&ext);
            poly.push(pad_poly);
            metal.push(pad_m1);
            pads[i] = Some((
                Terminal {
                    net: g.net.clone(),
                    metal1: pad_m1,
                },
                pad_poly,
            ));
        }
        for g in &gates {
            cell.rect(self.l.poly, *g);
        }

        let (implant, well) = match row.mos {
            Mos::N => (None, None),
            Mos::P => {
                let ex = d
                    .psd_enclosure_activ
                    .max(d.psd_enclosure_gate - self.end_contacted());
                let ey = d.psd_enclosure_activ.max(d.psd_enclosure_gate);
                let implant = activ.grown_xy(ex, ey);
                let well = activ.grown(d.nwell_enclosure_pactiv);
                cell.rect(self.l.psd, implant);
                cell.rect(self.l.nwell, well);
                (Some(implant), Some(well))
            }
        };

        let model = match row.mos {
            Mos::N => &d.nmos_model,
            Mos::P => &d.pmos_model,
        };
        let node = |i: usize| match &row.diffs[i].net {
            Some(n) => n.clone(),
            None => format!("{}_x{i}", row.name),
        };
        let devices = row
            .gates
            .iter()
            .enumerate()
            .map(|(i, g)| Device {
                name: format!("{}{i}", row.name),
                model: model.clone(),
                d: node(i),
                g: g.net.clone(),
                s: node(i + 1),
                b: row.bulk.clone(),
                w: row.w,
                l: if g.l == 0 { l } else { g.l },
            })
            .collect();
        Ok(Row {
            activ,
            gates,
            pads,
            diffs,
            implant,
            well,
            devices,
        })
    }

    /// Places a gate pad above a gate whose active ends at `top`; all shapes in a frame where
    /// the pad goes up. Returns the pad's polysilicon, its Metal1 and the polysilicon that
    /// extends the gate to the pad.
    fn place_pad(
        &self,
        name: &str,
        i: usize,
        gate: Rect,
        top: Dbu,
        poly: &[Rect],
        metal: &[Rect],
    ) -> Result<(Rect, Rect, Rect), DrawError> {
        let d = self.d;
        let cx0 = gate.x0 + (gate.width() - d.cont_size).div_euclid(2 * self.grid) * self.grid;
        let pe = d.poly_enclosure;
        let me = d.metal1_end_enclosure;
        let shapes = |cy0: Dbu| {
            let cont = Rect::new(cx0, cy0, cx0 + d.cont_size, cy0 + d.cont_size);
            let pad = Rect::new(
                (cont.x0 - pe).min(gate.x0),
                cont.y0 - pe,
                (cont.x1 + pe).max(gate.x1),
                cont.y1 + pe,
            );
            let m1 = Rect::new(cont.x0 - me, cont.y0, cont.x1 + me, cont.y1);
            let ext = Rect::new(gate.x0, gate.y1.min(pad.y0), gate.x1, pad.y0.max(gate.y1));
            (pad, m1, ext)
        };
        let vgap = |dx: Dbu, s: Dbu| -> Dbu {
            if dx <= 0 {
                s
            } else {
                self.up(((s * s - dx * dx) as f64).sqrt().ceil() as Dbu)
            }
        };
        let close = |a: &Rect, b: &Rect, s: Dbu| a.dist2(b) < (s as i128) * (s as i128);
        let mut cy0 = top + d.cont_on_poly_to_activ.max(d.poly_to_activ + pe);
        for _ in 0..256 {
            let (pad, m1, ext) = shapes(cy0);
            let mut bump = 0;
            for o in poly {
                if ext.height() > 0 && close(&ext, o, d.poly_space) {
                    return Err(spec(format!(
                        "{name}: gate {i} cannot reach a pad past the polysilicon at {o:?}"
                    )));
                }
                if close(&pad, o, d.poly_space) {
                    let dx = pad.gaps(o).0;
                    bump = bump.max(o.y1 + vgap(dx, d.poly_space) - pad.y0);
                }
            }
            for o in metal {
                if close(&m1, o, self.m1.space) {
                    let dx = m1.gaps(o).0;
                    bump = bump.max(o.y1 + vgap(dx, self.m1.space) - m1.y0);
                }
            }
            if bump == 0 {
                return Ok((pad, m1, ext));
            }
            cy0 += bump.max(self.grid);
        }
        Err(spec(format!("{name}: no place for the pad of gate {i}")))
    }

    /// Draws a polysilicon pad with one contact centred at `c` and its Metal1, the Metal1
    /// grown to at least `m1_half` on each side of the centre. Returns `(poly, metal1)`.
    pub fn poly_contact(&self, cell: &mut Cell, c: Point, m1_half: (Dbu, Dbu)) -> (Rect, Rect) {
        let d = self.d;
        let h = d.cont_size / 2;
        let cont = Rect::new(
            c.x - h,
            c.y - h,
            c.x - h + d.cont_size,
            c.y - h + d.cont_size,
        );
        let pad = cont.grown(d.poly_enclosure);
        let m1 = Rect::new(
            (cont.x0 - d.metal1_end_enclosure).min(c.x - m1_half.0),
            cont.y0.min(c.y - m1_half.1),
            (cont.x1 + d.metal1_end_enclosure).max(c.x + m1_half.0),
            cont.y1.max(c.y + m1_half.1),
        );
        cell.rect(self.l.poly, pad);
        cell.rect(self.l.cont, cont);
        cell.rect(self.tech.drawing(&self.m1.name), m1);
        (pad, m1)
    }

    /// Draws polysilicon.
    pub fn poly(&self, cell: &mut Cell, r: Rect) {
        cell.rect(self.l.poly, r);
    }

    /// Draws a Via1 centred at `c` with its landings: Metal1 with its end enclosure
    /// along `m1_ends` (horizontal when true) and Metal2 with its end enclosure along
    /// `m2_ends`. Returns `(metal1, metal2)`.
    pub fn via1(&self, cell: &mut Cell, c: Point, m1_ends: bool, m2_ends: bool) -> (Rect, Rect) {
        let v = self.v1;
        let h = v.size / 2;
        let cut = Rect::new(c.x - h, c.y - h, c.x - h + v.size, c.y - h + v.size);
        let land = |enc: Dbu, endcap: Dbu, horizontal: bool, width: Dbu| {
            let (ex, ey) = if horizontal {
                (endcap, enc)
            } else {
                (enc, endcap)
            };
            let mut r = cut.grown_xy(ex, ey);
            // At least the layer's width across.
            if horizontal && r.height() < width {
                let g = self.up((width - r.height() + 1) / 2);
                r = r.grown_xy(0, g);
            } else if !horizontal && r.width() < width {
                let g = self.up((width - r.width() + 1) / 2);
                r = r.grown_xy(g, 0);
            }
            r
        };
        let m1 = land(v.enc_below, v.endcap_below, m1_ends, self.m1.width);
        let m2 = land(v.enc_above, v.endcap_above, m2_ends, self.m2.width);
        cell.rect(self.tech.drawing(&v.name), cut);
        cell.rect(self.tech.drawing(&self.m1.name), m1);
        cell.rect(self.tech.drawing(&self.m2.name), m2);
        (m1, m2)
    }

    /// Draws a horizontal tie of length `len` with its lower-left corner at `at`: a substrate
    /// tie (p+ active and implant, for n-channel bodies) for [`Mos::N`], a well tie (n+
    /// active in its own n-well) for [`Mos::P`].
    pub fn tie(
        &self,
        cell: &mut Cell,
        at: Point,
        len: Dbu,
        body_of: Mos,
    ) -> Result<Tie, DrawError> {
        let d = self.d;
        let h = d.cont_size + 2 * d.activ_enclosure;
        let activ = Rect::new(at.x, at.y, at.x + len, at.y + h);
        let n = (len - 2 * d.activ_enclosure - 2 * d.metal1_end_enclosure + d.cont_space)
            / (d.cont_size + d.cont_space);
        if n < 1 {
            return Err(spec(format!(
                "a tie of length {len} has no room for a contact"
            )));
        }
        let span = n * d.cont_size + (n - 1) * d.cont_space;
        let x0 = at.x + self.down((len - span) / 2);
        for k in 0..n {
            let x = x0 + k * (d.cont_size + d.cont_space);
            cell.rect(
                self.l.cont,
                Rect::new(
                    x,
                    at.y + d.activ_enclosure,
                    x + d.cont_size,
                    at.y + d.activ_enclosure + d.cont_size,
                ),
            );
        }
        let metal1 = Rect::new(
            x0 - d.metal1_end_enclosure,
            at.y + d.activ_enclosure,
            x0 + span + d.metal1_end_enclosure,
            at.y + d.activ_enclosure + d.cont_size,
        );
        cell.rect(self.l.activ, activ);
        cell.rect(self.tech.drawing(&self.m1.name), metal1);
        let around = match body_of {
            Mos::N => {
                let e = d
                    .psd_enclosure_tie
                    .max(self.up(((d.psd_width - h).max(0) + 1) / 2));
                let r = activ.grown(e);
                if (r.area() as i64) < d.psd_min_area {
                    return Err(spec(format!(
                        "a substrate tie of length {len} is too short"
                    )));
                }
                cell.rect(self.l.psd, r);
                r
            }
            Mos::P => {
                let r = activ.grown(d.nwell_enclosure_tie);
                cell.rect(self.l.nwell, r);
                r
            }
        };
        Ok(Tie {
            activ,
            metal1,
            around,
        })
    }

    /// Draws an n-well.
    pub fn nwell(&self, cell: &mut Cell, r: Rect) {
        cell.rect(self.l.nwell, r);
    }

    /// Draws p+ implant.
    pub fn implant(&self, cell: &mut Cell, r: Rect) {
        cell.rect(self.l.psd, r);
    }
}

/// A subcircuit of drawn devices in the netlist format of the PDK's decks (CDL/SPICE).
pub fn subckt(name: &str, ports: &[&str], devices: &[Device], dbu_per_um: i64) -> String {
    let um = |v: Dbu| {
        let s = format!("{:.4}", v as f64 / dbu_per_um as f64);
        let s = s.trim_end_matches('0').trim_end_matches('.').to_string();
        format!("{s}u")
    };
    let mut out = format!(".SUBCKT {name} {}\n", ports.join(" "));
    for dv in devices {
        out.push_str(&format!(
            "M{} {} {} {} {} {} w={} l={}\n",
            dv.name,
            dv.d,
            dv.g,
            dv.s,
            dv.b,
            dv.model,
            um(dv.w),
            um(dv.l)
        ));
    }
    out.push_str(".ENDS\n");
    out
}
