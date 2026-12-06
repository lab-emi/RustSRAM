// SPDX-License-Identifier: Apache-2.0
//! Drawn periphery cells that stand in the rows of the standard cells
//! (docs/drawn-periphery.md): the frame of the library's own cells (rails, ties, n-well,
//! p+ implant) with transistors drawn by [`crate::draw`] in its two bands, and pins on the
//! first metal over routing grid points, so that the placer and the router treat them like
//! library cells.
//!
//! * `rs_pm`: bitline precharge and equaliser (three PMOS on `PCHB`) and the write
//!   multiplexer (two NMOS on `WSEL` between the bitlines and `DW`/`DWB`); one per column.
//! * `rs_rm`: the read multiplexer (two PMOS on `RSELB` between the bitlines and
//!   `DL`/`DLB`); one per column. While the bitlines are precharged every read multiplexer
//!   is on, which precharges the data lines and the sense amplifier through them.
//! * `rs_sa`: the latch sense amplifier: PMOS isolation from `DL`/`DLB` to `Q`/`QB` until
//!   `SAE` rises, a cross-coupled latch whose two NMOS each have their own enable device on
//!   `SAE`; one per bit.
//! * `rs_rep<k>`: `k` replicas of a kit cell's read path (access and pull-down NMOS of the
//!   kit's size, the pull-down's gate at the supply) from `RBL` to ground, opened by `RWL`.
//!
//! Every coordinate below follows from the frame and the device rules; the PDK's decks are
//! the judge (`crates/rustsram-verify/tests/drawn_periphery.rs`).

use rustsram_tech::{Dbu, Point, Rect, Tech};

use crate::draw::{self, Device, Diff, DrawError, Gate, Mos, Painter, Row, RowSpec};
use crate::layout::Cell;
use crate::lef::{LefMacro, LefPin, PinDir, PinUse};

/// A drawn periphery cell: layout, netlist and abstract.
#[derive(Clone, Debug)]
pub struct PeripheryCell {
    /// The layout.
    pub cell: Cell,
    /// The subcircuit.
    pub netlist: String,
    /// The abstract (pins and obstructions on the first metal).
    pub lef: LefMacro,
    /// A logic model for gate-level simulation.
    pub verilog: String,
    /// The level of every signal pin while the macro is idle (precharged, nothing
    /// selected): `Some(true)` the supply, `Some(false)` ground, `None` an output left
    /// open. The characterisation simulates the cell's leakage there, as the PDK's
    /// Liberty files give the library cells'.
    pub idle: Vec<(String, Option<bool>)>,
}

impl PeripheryCell {
    /// The subcircuit for a simulator: the PDK's transistors are subcircuits, so its
    /// devices are instances (`X`); the CDL form (`M`) is for LVS.
    pub fn spice(&self) -> String {
        self.netlist
            .lines()
            .map(|l| {
                if l.starts_with('M') || l.starts_with('m') {
                    format!("X{l}\n")
                } else {
                    format!("{l}\n")
                }
            })
            .collect()
    }
}

fn bad(m: String) -> DrawError {
    DrawError::Spec(m)
}

/// One diffusion of a strip whose contact column (or, if open, width) is fixed.
#[derive(Clone, Copy, Debug)]
enum At {
    /// A contacted diffusion with its contact column centred at x.
    C(Dbu),
    /// An open diffusion of this width.
    Open(Dbu),
}

/// Draws a strip of transistors whose contacted diffusions have their contact columns at
/// given x (ends: the contact next to the gate). `gates` are `(net, length)`.
#[allow(clippy::too_many_arguments)]
fn strip(
    p: &Painter,
    cell: &mut Cell,
    name: &str,
    mos: Mos,
    w: Dbu,
    y0: Dbu,
    diffs: &[(At, &str)],
    gates: &[(&str, Dbu)],
    reach: &[(Dbu, Dbu)],
) -> Result<Row, DrawError> {
    let d = p.d;
    let n = diffs.len();
    if n != gates.len() + 1 || n < 2 {
        return Err(bad(format!(
            "{name}: diffusions and gates do not alternate"
        )));
    }
    let half = d.cont_size / 2;
    let to_gate = d.cont_on_activ_to_poly + half;
    let first = match diffs[0].0 {
        At::C(c) => c,
        At::Open(_) => return Err(bad(format!("{name}: an open end"))),
    };
    let end = p.end_contacted();
    let mut x = first + to_gate; // first gate's left edge
    let origin = x - end;
    let mut specs = vec![Diff::net(diffs[0].1).wide(end)];
    for (i, (at, net)) in diffs.iter().enumerate().skip(1) {
        x += gates[i - 1].1; // past gate i-1
        if i + 1 == n {
            match at {
                At::C(c) if x + to_gate == *c => specs.push(Diff::net(net).wide(end)),
                At::C(c) => {
                    return Err(bad(format!(
                        "{name}: the last contact falls at {} not {c}",
                        x + to_gate
                    )));
                }
                At::Open(_) => return Err(bad(format!("{name}: an open end"))),
            }
        } else {
            match at {
                At::C(c) => {
                    let width = 2 * (c - x);
                    if width < p.inner_contacted() {
                        return Err(bad(format!("{name}: diffusion {i} only {width} wide")));
                    }
                    specs.push(Diff::net(net).wide(width));
                    x += width;
                }
                At::Open(width) => {
                    specs.push(Diff::open().wide(*width));
                    x += width;
                }
            }
        }
    }
    for (i, r) in reach.iter().enumerate() {
        if let Some(s) = specs.get_mut(i) {
            *s = s.clone().reach(r.0, r.1);
        }
    }
    let bulk = match mos {
        Mos::N => "VSS",
        Mos::P => "VDD",
    };
    p.row(
        cell,
        Point::new(origin, y0),
        &RowSpec {
            name: name.to_string(),
            mos,
            w,
            l: 0,
            bulk: bulk.into(),
            diffs: specs,
            gates: gates.iter().map(|(g, l)| Gate::bare(g).long(*l)).collect(),
        },
    )
}

/// Draws the frame of a cell `width` wide: outline, rails, ties, n-well and p+ implant.
fn frame(p: &Painter, tech: &Tech, cell: &mut Cell, width: Dbu) -> Result<(), DrawError> {
    let f =
        p.d.frame
            .as_ref()
            .ok_or_else(|| DrawError::Missing("[devices.frame]".into()))?;
    let h = tech.stdcells.row_height;
    let m1 = p.m1.name.clone();
    cell.rect(tech.boundary_layer, Rect::new(0, 0, width, h));
    let vss = Rect::new(0, -f.rail_half, width, f.rail_half);
    let vdd = Rect::new(0, h - f.rail_half, width, h + f.rail_half);
    p.rect(cell, &m1, vss);
    p.rect(cell, &m1, vdd);
    let d = p.d;
    for y in [0, h] {
        let a = Rect::new(0, y - f.tie_activ_half, width, y + f.tie_activ_half);
        p.rect(cell, &d.activ, a);
        let mut x = f.tie_contacts[0];
        while x + 2 * d.cont_size <= width {
            p.rect(
                cell,
                &d.cont,
                Rect::new(x, y - d.cont_size / 2, x + d.cont_size, y + d.cont_size / 2),
            );
            x += f.tie_contacts[1];
        }
    }
    let [ox, hy] = f.substrate_implant;
    p.implant(cell, Rect::new(-ox, -hy, width + ox, hy));
    let [ox, y0, y1] = f.nwell;
    p.nwell(cell, Rect::new(-ox, y0, width + ox, y1));
    let [ox, y0, y1] = f.p_implant;
    p.implant(cell, Rect::new(-ox, y0, width + ox, y1));
    p.pin(cell, &m1, vss, "VSS");
    p.pin(cell, &m1, vdd, "VDD");
    Ok(())
}

/// A pin on the first metal: the shape and its label.
struct Pins<'a> {
    p: &'a Painter<'a>,
    list: Vec<(String, PinDir, Rect)>,
}

impl<'a> Pins<'a> {
    fn add(&mut self, cell: &mut Cell, net: &str, dir: PinDir, r: Rect) {
        let m1 = self.p.m1.name.clone();
        self.p.pin(cell, &m1, r, net);
        self.list.push((net.to_string(), dir, r));
    }
}

/// The abstract of a drawn cell: its pins, and every other piece of the first metal as an
/// obstruction.
fn abstract_of(
    p: &Painter,
    tech: &Tech,
    cell: &Cell,
    width: Dbu,
    pins: &[(String, PinDir, Rect)],
) -> LefMacro {
    let f = p.d.frame.as_ref().expect("frame");
    let h = tech.stdcells.row_height;
    let m1 = p.m1.name.clone();
    let m1_layer = tech.drawing(&m1);
    let mut lef_pins: Vec<LefPin> = Vec::new();
    for (net, dir, r) in pins {
        match lef_pins.iter_mut().find(|q| &q.name == net) {
            Some(q) => q.shapes.push((m1.clone(), *r)),
            None => lef_pins.push(LefPin {
                name: net.clone(),
                dir: *dir,
                use_: PinUse::Signal,
                shapes: vec![(m1.clone(), *r)],
            }),
        }
    }
    lef_pins.push(LefPin {
        name: "VDD".into(),
        dir: PinDir::Inout,
        use_: PinUse::Power,
        shapes: vec![(
            m1.clone(),
            Rect::new(0, h - f.rail_half, width, h + f.rail_half),
        )],
    });
    lef_pins.push(LefPin {
        name: "VSS".into(),
        dir: PinDir::Inout,
        use_: PinUse::Ground,
        shapes: vec![(m1.clone(), Rect::new(0, -f.rail_half, width, f.rail_half))],
    });
    let pin_rects: Vec<Rect> = lef_pins
        .iter()
        .flat_map(|q| q.shapes.iter().map(|s| s.1))
        .collect();
    let mut obs = Vec::new();
    for s in &cell.shapes {
        if s.layer != m1_layer {
            continue;
        }
        if let crate::layout::Geometry::Rect(r) = s.geometry {
            if !pin_rects.iter().any(|q| q.contains(&r)) {
                obs.push((m1.clone(), r));
            }
        }
    }
    LefMacro {
        name: cell.name.clone(),
        class: "CORE".into(),
        width,
        height: h,
        pins: lef_pins,
        obs,
    }
}

fn finish(
    p: &Painter,
    tech: &Tech,
    cell: Cell,
    width: Dbu,
    pins: Pins,
    ports: &[&str],
    devices: Vec<Device>,
    verilog: String,
    idle: &[(&str, Option<bool>)],
) -> PeripheryCell {
    let netlist = draw::subckt(&cell.name, ports, &devices, tech.dbu_per_um);
    let lef = abstract_of(p, tech, &cell, width, &pins.list);
    PeripheryCell {
        cell,
        netlist,
        lef,
        verilog,
        idle: idle.iter().map(|(n, l)| (n.to_string(), *l)).collect(),
    }
}

/// Polysilicon from a gate down or up to `y` (the gate's own rectangle stays as drawn).
fn extend(p: &Painter, cell: &mut Cell, g: Rect, y: Dbu) {
    p.poly(cell, Rect::new(g.x0, g.y0.min(y), g.x1, g.y1.max(y)));
}

/// `rs_pm`: precharge and equaliser of one column's bitlines, and its write multiplexer.
pub fn rs_pm(p: &Painter, tech: &Tech) -> Result<PeripheryCell, DrawError> {
    let width = 2880;
    let mut cell = Cell::new("rs_pm");
    frame(p, tech, &mut cell, width)?;
    let m1 = p.m1.name.clone();
    let (wp, wn) = (600, 760);
    let (c0, c1, c2, c3) = (450, 960, 1470, 1980);
    let l = p.d.gate_length;
    let up = tech.stdcells.row_height - 2060 - wp; // VDD straps up to the rail
    let pr = strip(
        p,
        &mut cell,
        "P",
        Mos::P,
        wp,
        2060,
        &[
            (At::C(c0), "VDD"),
            (At::C(c1), "BLT"),
            (At::C(c2), "BLC"),
            (At::C(c3), "VDD"),
        ],
        &[("PCHB", l), ("PCHB", l), ("PCHB", l)],
        &[(0, up), (0, 0), (0, 0), (0, up)],
    )?;
    let nr = strip(
        p,
        &mut cell,
        "N1",
        Mos::N,
        wn,
        480,
        &[(At::C(c0), "DW"), (At::C(c1), "BLT")],
        &[("WSEL", l)],
        &[],
    )?;
    let nr2 = strip(
        p,
        &mut cell,
        "N2",
        Mos::N,
        wn,
        480,
        &[(At::C(c2), "BLC"), (At::C(c3), "DWB")],
        &[("WSEL", l)],
        &[],
    )?;
    let mut pins = Pins {
        p,
        list: Vec::new(),
    };
    // Precharge gates: a bar above the row and a pad at (960, 2940).
    let bar = Rect::new(pr.gates[0].x0, 2790, pr.gates[2].x1, 3090);
    for g in &pr.gates {
        extend(p, &mut cell, *g, bar.y1);
    }
    p.poly(&mut cell, bar);
    let (_, pad) = p.poly_contact(&mut cell, Point::new(960, 2940), (150, 155));
    pins.add(&mut cell, "PCHB", PinDir::Input, pad);
    // Write-multiplexer gates: a bar below the row, up the right side to a pad at (2400, 1260).
    let gl = nr.gates[0];
    let gr = nr2.gates[0];
    let low = Rect::new(gl.x0, 220, 2465, 350);
    extend(p, &mut cell, gl, low.y0);
    extend(p, &mut cell, gr, low.y0);
    p.poly(&mut cell, low);
    p.poly(&mut cell, Rect::new(2335, 220, 2465, 1410));
    let (_, pad) = p.poly_contact(&mut cell, Point::new(2400, 1260), (150, 155));
    pins.add(&mut cell, "WSEL", PinDir::Input, pad);
    // Bitlines: the straps of both rows joined.
    for (i, j, net) in [(1, 1, "BLT"), (2, 0, "BLC")] {
        let a = pr.diff(i);
        let b = if net == "BLT" {
            nr.diff(j)
        } else {
            nr2.diff(j)
        };
        let r = Rect::new(a.x0, b.y0, a.x1, a.y1);
        p.rect(&mut cell, &m1, r);
        pins.add(&mut cell, net, PinDir::Inout, r);
    }
    pins.add(&mut cell, "DW", PinDir::Inout, nr.diff(0));
    pins.add(&mut cell, "DWB", PinDir::Inout, nr2.diff(1));
    let devices = [pr.devices, nr.devices, nr2.devices].concat();
    let verilog = "module rs_pm (BLT, BLC, PCHB, WSEL, DW, DWB);\n\
        inout BLT, BLC, DW, DWB;\n  input PCHB, WSEL;\n\
        // precharge to the supply while PCHB is low\n\
        bufif0 (strong1, highz0) p0 (BLT, 1'b1, PCHB);\n\
        bufif0 (strong1, highz0) p1 (BLC, 1'b1, PCHB);\n\
        `ifdef RUSTSRAM_DIRECTIONAL_SWITCHES\n\
        // The write drivers drive the bitlines through the selected switches.\n\
        bufif1 w0 (BLT, DW, WSEL);\n  bufif1 w1 (BLC, DWB, WSEL);\n\
        `else\n\
        tranif1 w0 (BLT, DW, WSEL);\n  tranif1 w1 (BLC, DWB, WSEL);\n\
        `endif\nendmodule\n"
        .to_string();
    Ok(finish(
        p,
        tech,
        cell,
        width,
        pins,
        &["BLT", "BLC", "PCHB", "WSEL", "DW", "DWB", "VDD", "VSS"],
        devices,
        verilog,
        // Idle: precharged (PCHB low), the write multiplexer off, the data lines high.
        &[
            ("BLT", Some(true)),
            ("BLC", Some(true)),
            ("PCHB", Some(false)),
            ("WSEL", Some(false)),
            ("DW", Some(true)),
            ("DWB", Some(true)),
        ],
    ))
}

/// `rs_rm`: the read multiplexer of one column.
pub fn rs_rm(p: &Painter, tech: &Tech) -> Result<PeripheryCell, DrawError> {
    let width = 2400;
    let mut cell = Cell::new("rs_rm");
    frame(p, tech, &mut cell, width)?;
    let wp = 600;
    let (c0, c1, c2, c3) = (450, 960, 1470, 1980);
    let l = p.d.gate_length;
    // Straps reach below the row for pin access at y 1680.
    let down = 2060 - 1535;
    let a = strip(
        p,
        &mut cell,
        "P1",
        Mos::P,
        wp,
        2060,
        &[(At::C(c0), "DL"), (At::C(c1), "BLT")],
        &[("RSELB", l)],
        &[(down, 0), (down, 0)],
    )?;
    let b = strip(
        p,
        &mut cell,
        "P2",
        Mos::P,
        wp,
        2060,
        &[(At::C(c2), "BLC"), (At::C(c3), "DLB")],
        &[("RSELB", l)],
        &[(down, 0), (down, 0)],
    )?;
    let mut pins = Pins {
        p,
        list: Vec::new(),
    };
    let bar = Rect::new(a.gates[0].x0, 2790, b.gates[0].x1, 3090);
    extend(p, &mut cell, a.gates[0], bar.y1);
    extend(p, &mut cell, b.gates[0], bar.y1);
    p.poly(&mut cell, bar);
    let (_, pad) = p.poly_contact(&mut cell, Point::new(1440, 2940), (150, 155));
    pins.add(&mut cell, "RSELB", PinDir::Input, pad);
    pins.add(&mut cell, "DL", PinDir::Inout, a.diff(0));
    pins.add(&mut cell, "BLT", PinDir::Inout, a.diff(1));
    pins.add(&mut cell, "BLC", PinDir::Inout, b.diff(0));
    pins.add(&mut cell, "DLB", PinDir::Inout, b.diff(1));
    let devices = [a.devices, b.devices].concat();
    let verilog = "module rs_rm (BLT, BLC, RSELB, DL, DLB);\n\
        inout BLT, BLC, DL, DLB;\n  input RSELB;\n\
        `ifdef RUSTSRAM_DIRECTIONAL_SWITCHES\n\
        // The selected bitlines drive the sense amplifier through the read switches.\n\
        bufif0 r0 (DL, BLT, RSELB);\n  bufif0 r1 (DLB, BLC, RSELB);\n\
        `else\n\
        tranif0 r0 (BLT, DL, RSELB);\n  tranif0 r1 (BLC, DLB, RSELB);\n\
        `endif\nendmodule\n"
        .to_string();
    Ok(finish(
        p,
        tech,
        cell,
        width,
        pins,
        &["BLT", "BLC", "RSELB", "DL", "DLB", "VDD", "VSS"],
        devices,
        verilog,
        // Idle: not selected (RSELB high), every line precharged.
        &[
            ("BLT", Some(true)),
            ("BLC", Some(true)),
            ("RSELB", Some(true)),
            ("DL", Some(true)),
            ("DLB", Some(true)),
        ],
    ))
}

/// `rs_sa`: the latch sense amplifier of one bit, with its outputs buffered.
///
/// The latch nodes Q and QB each drive one inverter inside the cell, a mirror image of the
/// other: the routing outside the cell loads the inverters, not the latch. Unbuffered, the
/// routed loads of Q and QB differed by up to 2.75 fF in the drawn 1024x8 (1.83 against
/// 4.58 fF), which offset the latch by 149 mV at the slow corner, more than the bitlines
/// develop on 128 rows: a read returned 0 for a cell holding 1. Outputs: `QO` = not Q (high
/// once the latch decides that DL fell: a 0), `QBO` = not QB (a 1). Before the sense
/// enable the latch follows the precharged data lines, so both outputs are low; in a
/// write the selected column's data line follows its bitline, so the outputs mean
/// something only while the enable is high.
pub fn rs_sa(p: &Painter, tech: &Tech) -> Result<PeripheryCell, DrawError> {
    let width = 7200;
    let mut cell = Cell::new("rs_sa");
    frame(p, tech, &mut cell, width)?;
    let m1 = p.m1.name.clone();
    let h = tech.stdcells.row_height;
    let l = p.d.gate_length;
    let ll = 300; // latch length
    let (wp, wn) = (600, 570);
    let (n_bot, p_bot) = (710, 2060);
    let n_top = n_bot + wn;
    // The latch sits between the two inverters: shifted right by three sites.
    let sx = 1440;
    // Contact columns: q, VDD/VSS, qb, with the data lines outside.
    let (c1, c2, c3) = (960 + sx, 2170 + sx, 3380 + sx);
    let (c0, c4) = (c1 - 510, c3 + 510);
    let up = 300; // data-line straps reach above the row for pin access at y 2520
    let pr = strip(
        p,
        &mut cell,
        "P",
        Mos::P,
        wp,
        p_bot,
        &[
            (At::C(c0), "DL"),
            (At::C(c1), "Q"),
            (At::C(c2), "VDD"),
            (At::C(c3), "QB"),
            (At::C(c4), "DLB"),
        ],
        &[("SAE", l), ("QB", ll), ("Q", ll), ("SAE", l)],
        &[(0, up), (0, 0), (0, h - p_bot - wp), (0, 0), (0, up)],
    )?;
    let nr = strip(
        p,
        &mut cell,
        "N",
        Mos::N,
        wn,
        n_bot,
        &[
            (At::C(c1), "Q"),
            (At::Open(400), ""),
            (At::C(c2), "VSS"),
            (At::Open(400), ""),
            (At::C(c3), "QB"),
        ],
        &[("QB", ll), ("SAE", l), ("SAE", l), ("Q", ll)],
        &[(0, 0), (0, 0), (n_bot, 0), (0, 0), (0, 0)],
    )?;
    // The inverters: QO = not Q at the left edge, QBO = not QB at the right, each with its
    // output on the outer contact column and its supply on the inner one.
    let (e0, e1) = (450, 960);
    let (f0, f1) = (6210, 6720);
    let pl = strip(
        p,
        &mut cell,
        "PL",
        Mos::P,
        wp,
        p_bot,
        &[(At::C(e0), "QO"), (At::C(e1), "VDD")],
        &[("Q", l)],
        &[(0, 0), (0, h - p_bot - wp)],
    )?;
    let nl = strip(
        p,
        &mut cell,
        "NL",
        Mos::N,
        wn,
        n_bot,
        &[(At::C(e0), "QO"), (At::C(e1), "VSS")],
        &[("Q", l)],
        &[(0, 0), (n_bot, 0)],
    )?;
    let prr = strip(
        p,
        &mut cell,
        "PR",
        Mos::P,
        wp,
        p_bot,
        &[(At::C(f0), "VDD"), (At::C(f1), "QBO")],
        &[("QB", l)],
        &[(0, h - p_bot - wp), (0, 0)],
    )?;
    let nrr = strip(
        p,
        &mut cell,
        "NR",
        Mos::N,
        wn,
        n_bot,
        &[(At::C(f0), "VSS"), (At::C(f1), "QBO")],
        &[("QB", l)],
        &[(n_bot, 0), (0, 0)],
    )?;
    // The open diffusions carry an empty net name; name the nodes for the netlist.
    let mut devices = pr.devices.clone();
    for mut dv in nr.devices.clone() {
        for t in [&mut dv.d, &mut dv.s] {
            if t.is_empty() || t.starts_with("N_x") {
                *t = t.replace("N_x", "t");
            }
        }
        devices.push(dv);
    }
    for r in [&pl, &nl, &prr, &nrr] {
        devices.extend(r.devices.iter().cloned());
    }
    let mut pins = Pins {
        p,
        list: Vec::new(),
    };
    // Latch gates: one polysilicon line each through both rows.
    let (ga, gb) = (pr.gates[1], pr.gates[2]);
    if (ga.x0, ga.x1) != (nr.gates[0].x0, nr.gates[0].x1)
        || (gb.x0, gb.x1) != (nr.gates[3].x0, nr.gates[3].x1)
    {
        return Err(bad("rs_sa: latch gates not aligned".into()));
    }
    p.poly(&mut cell, Rect::new(ga.x0, nr.gates[0].y0, ga.x1, ga.y1));
    p.poly(&mut cell, Rect::new(gb.x0, nr.gates[3].y0, gb.x1, gb.y1));
    // Cross-coupling: B's pad (net Q) low in the gap, A's pad (net QB) high, each with a
    // Metal1 jog to the other side's vertical.
    let lo = n_top + 140 + 80; // contact centres
    let hi = n_top + 480 + 80;
    let (pad_b, mb) = p.poly_contact(&mut cell, Point::new(gb.x0 - 50, lo), (0, 0));
    let (pad_a, ma) = p.poly_contact(&mut cell, Point::new(ga.x1 + 50, hi), (0, 0));
    p.poly(&mut cell, Rect::new(pad_b.x0, pad_b.y0, gb.x1, pad_b.y1));
    p.poly(&mut cell, Rect::new(ga.x0, pad_a.y0, pad_a.x1, pad_a.y1));
    // Verticals Q (c1) and QB (c3) from the n-row straps to the p-row straps.
    let q = Rect::new(nr.diff(0).x0, nr.diff(0).y0, nr.diff(0).x1, pr.diff(1).y1);
    let qb = Rect::new(nr.diff(4).x0, nr.diff(4).y0, nr.diff(4).x1, pr.diff(3).y1);
    p.rect(&mut cell, &m1, q);
    p.rect(&mut cell, &m1, qb);
    p.rect(&mut cell, &m1, Rect::new(q.x0, mb.y0, mb.x1, mb.y1));
    p.rect(&mut cell, &m1, Rect::new(ma.x0, ma.y0, qb.x1, ma.y1));
    // Enables: a bar above the p row (isolation), a bar below the n row (the two enables),
    // joined by a line down the right side of the latch, with the pad at (3840 + sx, 1260).
    let right = 4240 + sx;
    let top = Rect::new(pr.gates[0].x0, 3020, right, 3150);
    extend(p, &mut cell, pr.gates[0], top.y1);
    extend(p, &mut cell, pr.gates[3], top.y1);
    p.poly(&mut cell, top);
    let bottom = Rect::new(nr.gates[1].x0, 220, right, 350);
    extend(p, &mut cell, nr.gates[1], bottom.y0);
    extend(p, &mut cell, nr.gates[2], bottom.y0);
    p.poly(&mut cell, bottom);
    p.poly(&mut cell, Rect::new(right - 130, 220, right, 3150));
    let (sp, sm) = p.poly_contact(&mut cell, Point::new(3840 + sx, 1260), (150, 155));
    p.poly(&mut cell, Rect::new(sp.x1, sp.y0, right, sp.y1));
    // The inverters' gates: one line through both rows each, a pad in the gap over the
    // supply column, and a Metal1 line through the gap to the latch node. Below the pads
    // the n-row supply straps end; above them the p-row ones begin.
    let mid = n_top + 400; // between the rows, clear of both rows' straps
    let gl = pl.gates[0];
    let gr = prr.gates[0];
    p.poly(&mut cell, Rect::new(gl.x0, nl.gates[0].y0, gl.x1, gl.y1));
    p.poly(&mut cell, Rect::new(gr.x0, nrr.gates[0].y0, gr.x1, gr.y1));
    let (pad_l, ml) = p.poly_contact(&mut cell, Point::new(e1, mid), (0, 0));
    let (pad_r, mr) = p.poly_contact(&mut cell, Point::new(f0, mid), (0, 0));
    p.poly(&mut cell, Rect::new(gl.x0, pad_l.y0, pad_l.x1, pad_l.y1));
    p.poly(&mut cell, Rect::new(pad_r.x0, pad_r.y0, gr.x1, pad_r.y1));
    let wire = p.d.cont_size / 2; // half a minimum Metal1 line
    p.rect(
        &mut cell,
        &m1,
        Rect::new(ml.x0, mid - wire, q.x1, mid + wire),
    );
    p.rect(
        &mut cell,
        &m1,
        Rect::new(qb.x0, mid - wire, mr.x1, mid + wire),
    );
    // The outputs: verticals on the outer columns from the n row to the p row.
    let qo = Rect::new(nl.diff(0).x0, nl.diff(0).y0, nl.diff(0).x1, pl.diff(0).y1);
    let qbo = Rect::new(
        nrr.diff(1).x0,
        nrr.diff(1).y0,
        nrr.diff(1).x1,
        prr.diff(1).y1,
    );
    p.rect(&mut cell, &m1, qo);
    p.rect(&mut cell, &m1, qbo);
    pins.add(&mut cell, "SAE", PinDir::Input, sm);
    pins.add(&mut cell, "DL", PinDir::Inout, pr.diff(0));
    pins.add(&mut cell, "DLB", PinDir::Inout, pr.diff(4));
    pins.add(&mut cell, "QO", PinDir::Output, qo);
    pins.add(&mut cell, "QBO", PinDir::Output, qbo);
    // Both data lines low at the sense enable: a read of the word another port writes in
    // the same cycle (a collision), whose cell flipped during the read. A latch decides one
    // way whatever its inputs, and its reports must fire so that the access completes: with
    // both outputs unknown the port's completion latch went unknown and stayed so
    // (`sram2p_64x8_mux4`, gate level with scattered delays, 2026-11-14). The line that fell
    // first decides; the data is the collision's, which the behavioural model leaves
    // unknown.
    let verilog = "module rs_sa (DL, DLB, SAE, QO, QBO);\n\
        input DL, DLB, SAE;\n  output QO, QBO;\n  reg q, qb;\n  time t_dl, t_dlb;\n\
        // Until the sense enable the latch follows the precharged data lines (high); on its\n\
        // rising edge it resolves to the data line that fell, the first of two that did.\n\
        // The outputs are its inverses.\n\
        initial begin q = 1'b1; qb = 1'b1; t_dl = 0; t_dlb = 0; end\n\
        always @(negedge DL) t_dl = $time;\n\
        always @(negedge DLB) t_dlb = $time;\n\
        always @(posedge SAE) begin\n\
          if (DL === 1'b0 && DLB !== 1'b0) begin q = 1'b0; qb = 1'b1; end\n\
          else if (DLB === 1'b0 && DL !== 1'b0) begin q = 1'b1; qb = 1'b0; end\n\
          else if (DL === 1'b0 && DLB === 1'b0 && t_dl <= t_dlb) begin q = 1'b0; qb = 1'b1; end\n\
          else if (DL === 1'b0 && DLB === 1'b0) begin q = 1'b1; qb = 1'b0; end\n\
          else begin q = 1'bx; qb = 1'bx; end\n\
        end\n\
        always @(negedge SAE) begin q = 1'b1; qb = 1'b1; end\n\
        assign QO = ~q;\n  assign QBO = ~qb;\nendmodule\n"
        .to_string();
    Ok(finish(
        p,
        tech,
        cell,
        width,
        pins,
        &["DL", "DLB", "SAE", "QO", "QBO", "VDD", "VSS"],
        devices,
        verilog,
        // Idle: the enable low, the data lines precharged; the outputs low.
        &[
            ("DL", Some(true)),
            ("DLB", Some(true)),
            ("SAE", Some(false)),
            ("QO", None),
            ("QBO", None),
        ],
    ))
}

/// `rs_rep<k>`: `k` (even) replicas of the kit cell's read path.
pub fn rs_rep(p: &Painter, tech: &Tech, k: usize) -> Result<PeripheryCell, DrawError> {
    if k == 0 || k % 2 == 1 {
        return Err(bad(format!(
            "rs_rep: {k} replicas (an even number is drawn)"
        )));
    }
    let name = format!("rs_rep{k}");
    let mut cell = Cell::new(&name);
    let m1 = p.m1.name.clone();
    let l = p.d.gate_length;
    let (w, n_bot) = (300, 710);
    // RBL | RWL | x | hi | VSS | hi | x | RWL | RBL | ... ; contact columns 510 apart across a
    // gate and an open diffusion pair: RBL end, then per pair VSS and RBL.
    let open = p.d.poly_space;
    let step = p.inner_contacted() / 2 + l + open + l + p.inner_contacted() / 2;
    let first = 450;
    let mut diffs: Vec<(At, &str)> = vec![(At::C(first), "RBL")];
    let mut gates: Vec<(&str, Dbu)> = Vec::new();
    let mut x = first;
    for pair in 0..k / 2 {
        let _ = pair;
        for net in ["VSS", "RBL"] {
            gates.push(if net == "VSS" { ("RWL", l) } else { ("HI", l) });
            diffs.push((At::Open(open), ""));
            gates.push(if net == "VSS" { ("HI", l) } else { ("RWL", l) });
            x += step;
            diffs.push((At::C(x), net));
        }
    }
    // The end diffusion's contact sits closer to its gate than an inner one's centre.
    let last = x - (p.inner_contacted() / 2) + (p.d.cont_on_activ_to_poly + p.d.cont_size / 2);
    if let Some(d) = diffs.last_mut() {
        d.0 = At::C(last);
    }
    let right = last + p.d.cont_size / 2 + p.d.cont_on_activ_to_poly + 70 + 130;
    // The access gates' pad on a grid column right of the line that joins them.
    let px = (right + 150 + 479).div_euclid(480) * 480;
    let width = (px + 150 + 160 + 479).div_euclid(480) * 480;
    frame(p, tech, &mut cell, width)?;
    let nr = strip(p, &mut cell, "N", Mos::N, w, n_bot, &diffs, &gates, &[])?;
    let mut pins = Pins {
        p,
        list: Vec::new(),
    };
    let mut devices = Vec::new();
    for mut dv in nr.devices.clone() {
        for t in [&mut dv.d, &mut dv.s] {
            if t.starts_with("N_x") {
                *t = t.replace("N_x", "x");
            }
        }
        devices.push(dv);
    }
    // Access gates (RWL) to a bar below the row; pull-down gates (HI) to a bar above it,
    // with a pin of their own: a tie cell holds them high. Tied to the supply rail itself,
    // they had the macro's whole power grid as their antenna (Ant.e on Metal4 to
    // TopMetal2 in the drawn 1024x16: Metal4 21,337 times their gate area).
    let n_top = n_bot + w;
    let rwl: Vec<Rect> = nr
        .gates
        .iter()
        .zip(&gates)
        .filter(|(_, g)| g.0 == "RWL")
        .map(|(r, _)| *r)
        .collect();
    let hig: Vec<Rect> = nr
        .gates
        .iter()
        .zip(&gates)
        .filter(|(_, g)| g.0 == "HI")
        .map(|(r, _)| *r)
        .collect();
    let pole = Rect::new(right - 130, 220, right, 1410);
    let low = Rect::new(rwl[0].x0, 220, right, 350);
    for g in &rwl {
        extend(p, &mut cell, *g, low.y0);
    }
    p.poly(&mut cell, low);
    p.poly(&mut cell, pole);
    let (pp, pm) = p.poly_contact(&mut cell, Point::new(px, 1260), (150, 155));
    p.poly(
        &mut cell,
        Rect::new(right - 130, pp.y0, pp.x0.max(right), pp.y1),
    );
    pins.add(&mut cell, "RWL", PinDir::Input, pm);
    // RBL bus above the row, the pull-down gates' bar above the bus.
    let strap_top = nr
        .diffs
        .iter()
        .flatten()
        .map(|t| t.metal1.y1)
        .max()
        .unwrap_or(n_top);
    let bus_y0 = strap_top + p.m1.space;
    let rbl: Vec<Rect> = nr
        .diffs
        .iter()
        .flatten()
        .filter(|t| t.net == "RBL")
        .map(|t| t.metal1)
        .collect();
    let bus = Rect::new(
        rbl[0].x0,
        bus_y0,
        rbl[rbl.len() - 1].x1,
        bus_y0 + p.m1.width,
    );
    for s in &rbl {
        p.rect(&mut cell, &m1, Rect::new(s.x0, s.y0, s.x1, bus.y1));
    }
    p.rect(&mut cell, &m1, bus);
    // VSS straps to the ground rail.
    for t in nr.diffs.iter().flatten().filter(|t| t.net == "VSS") {
        p.rect(
            &mut cell,
            &m1,
            Rect::new(t.metal1.x0, 0, t.metal1.x1, t.metal1.y1),
        );
    }
    let hc = bus.y1 + p.m1.space + p.d.cont_size / 2;
    let pad_half = p.d.cont_size / 2 + p.d.poly_enclosure;
    let bar = Rect::new(
        hig[0].x0,
        hc - pad_half,
        hig[hig.len() - 1].x1,
        hc + pad_half,
    );
    for g in &hig {
        extend(p, &mut cell, *g, bar.y1);
    }
    p.poly(&mut cell, bar);
    // The tie pad sits over the first VSS diffusion, between two pull-down gates.
    let vx = nr
        .diffs
        .iter()
        .flatten()
        .find(|t| t.net == "VSS")
        .map(|t| t.metal1.center().x)
        .unwrap_or(first);
    let (_, hm) = p.poly_contact(&mut cell, Point::new(vx, hc), (0, 0));
    // The pin: up from the pad to a grid row clear of the supply rail, wide enough to
    // cover a grid column.
    let gx = (vx + 240).div_euclid(480) * 480;
    let hi_pin = Rect::new(hm.x0.min(gx - 80), hm.y0, hm.x1.max(gx + 80), 2940 + 80);
    p.rect(&mut cell, &m1, hi_pin);
    pins.add(&mut cell, "HI", PinDir::Input, hi_pin);
    pins.add(&mut cell, "RBL", PinDir::Inout, bus);
    let verilog = format!(
        "module {name} (RBL, RWL, HI);\n  inout RBL;\n  input RWL, HI;\n\
         // Pulls the replica bitline low while the replica word line is high, no earlier\n\
         // than a cell of the array model pulls a data bitline: the replica stands for a\n\
         // bitline that has moved far enough to be sensed.\n\
         parameter PULL = 400;\n\
         bufif1 (strong0, highz1) #(PULL) d (RBL, 1'b0, RWL);\nendmodule\n"
    );
    Ok(finish(
        p,
        tech,
        cell,
        width,
        pins,
        &["RBL", "RWL", "HI", "VDD", "VSS"],
        devices,
        verilog,
        // Idle: the replica word line low, its bitline precharged, the pull-down gates high.
        &[
            ("RBL", Some(true)),
            ("RWL", Some(false)),
            ("HI", Some(true)),
        ],
    ))
}

/// All drawn periphery cells of a technology, the replica with `k` stacks.
pub fn all(tech: &Tech, k: usize) -> Result<Vec<PeripheryCell>, DrawError> {
    let p = Painter::new(tech)?;
    Ok(vec![
        rs_pm(&p, tech)?,
        rs_rm(&p, tech)?,
        rs_sa(&p, tech)?,
        rs_rep(&p, tech, k)?,
    ])
}
