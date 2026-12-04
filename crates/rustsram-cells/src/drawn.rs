// SPDX-License-Identifier: Apache-2.0
//! Static gates drawn with the transistor generator ([`crate::draw`]): an inverter of any
//! width and finger count, and a two-input NAND. They prove the generator against the PDK's
//! decks, and each comes with its netlist.
//!
//! Both are two rows: a substrate tie under the ground rail, the n-channel row, the gate
//! pads between the rows, the p-channel row in an n-well, a well tie under the supply rail.
//! The rows have the same gate positions, so each gate is one vertical polysilicon line.

use rustsram_tech::{Dbu, Point, Rect};

use crate::draw::{self, Diff, DrawError, Gate, Mos, Painter, Row, RowSpec};
use crate::layout::Cell;

/// A drawn cell and its netlist.
#[derive(Clone, Debug)]
pub struct DrawnCell {
    /// The layout.
    pub cell: Cell,
    /// The subcircuit, in the netlist format of the PDK's decks.
    pub netlist: String,
}

/// Ground and supply nets of the drawn gates.
const VSS: &str = "VSS";
const VDD: &str = "VDD";

/// How the two rows of a gate are joined.
struct Plan {
    name: String,
    n: RowSpec,
    p: RowSpec,
    /// Gate pads: gate index and the x of the contact's centre relative to the gate's left
    /// edge.
    pads: Vec<(usize, Dbu)>,
    /// Join all gates with a polysilicon bar at the pads' height.
    bar: bool,
    /// Pairs of diffusions (n row, p row) joined by Metal1 straight up.
    m1_joins: Vec<(usize, usize)>,
    /// Pairs of diffusions (n row, p row) joined through Metal2.
    m2_joins: Vec<(usize, usize)>,
    /// Ports in netlist order.
    ports: Vec<String>,
    /// Output nets; each gets a pin on its first n-row strap.
    outputs: Vec<String>,
}

fn compose(p: &Painter, plan: &Plan) -> Result<DrawnCell, DrawError> {
    let d = p.d;
    let m1 = p.m1.name.as_str();
    let s1 = p.m1.space;
    let mut cell = Cell::new(&plan.name);
    // A Metal1 pad of at least the layer's smallest area, around a gate contact.
    let pad_hw = p.up(((p.m1.min_area as f64).sqrt() / 2.0).ceil() as Dbu);
    let pad_hh = pad_hw + p.up(1);
    let half_cont = d.cont_size / 2;

    // Bottom: substrate tie; the n-channel row as low as its implant allows.
    let tie_h = d.cont_size + 2 * d.activ_enclosure;
    let tie_e = d
        .psd_enclosure_tie
        .max(p.up(((d.psd_width - tie_h).max(0) + 1) / 2));
    let n0 = (tie_h + tie_e + d.psd_to_ngate)
        .max(tie_h + tie_e + d.psd_to_nactiv)
        .max(tie_h + d.activ_space)
        .max(tie_h + d.poly_to_activ + d.end_cap);
    let ax = 2000;
    let n = p.row(&mut cell, Point::new(ax, n0), &plan.n)?;
    let n1 = n.activ.y1;

    // Pads between the rows, above every n-row strap.
    let strap_top = n
        .diffs
        .iter()
        .flatten()
        .map(|t| t.metal1.y1)
        .max()
        .unwrap_or(n1);
    let cy = p.up((strap_top + s1 + pad_hh).max(n1 + half_cont + d.cont_on_poly_to_activ));
    let ey = d.psd_enclosure_activ.max(d.psd_enclosure_gate);
    let p0 = p.up((cy + pad_hh + s1 - p.strap_inset(plan.p.w))
        .max(cy + half_cont + d.cont_on_poly_to_activ)
        .max(n1 + d.nwell_to_nactiv + d.nwell_enclosure_pactiv)
        .max(n1 + d.psd_to_ngate + ey));
    let pr = p.row(&mut cell, Point::new(ax, p0), &plan.p)?;
    let p1 = pr.activ.y1;

    for (gn, gp) in n.gates.iter().zip(&pr.gates) {
        if (gn.x0, gn.x1) != (gp.x0, gp.x1) {
            return Err(DrawError::Spec(format!(
                "{}: the rows' gates are not aligned",
                plan.name
            )));
        }
        p.poly(&mut cell, Rect::new(gn.x0, gn.y0, gn.x1, gp.y1));
    }
    let mut pads = Vec::new();
    for &(gi, dx) in &plan.pads {
        let g = n.gates[gi];
        let (poly, metal) = p.poly_contact(&mut cell, Point::new(g.x0 + dx, cy), (pad_hw, pad_hh));
        if poly.x1 < g.x0 || poly.x0 > g.x1 {
            return Err(DrawError::Spec(format!(
                "{}: pad {gi} misses its gate",
                plan.name
            )));
        }
        pads.push((plan.n.gates[gi].net.clone(), metal));
    }
    if plan.bar {
        let x0 = pads
            .iter()
            .map(|(_, r)| r.x0)
            .min()
            .unwrap_or(n.gates[0].x0);
        let x1 = n.gates.last().map(|g| g.x1).unwrap_or(x0);
        let h = d.gate_length / 2;
        p.poly(&mut cell, Rect::new(x0, cy - h, x1, cy - h + d.gate_length));
    }

    // Top: the well tie.
    let t0 = p1
        + (ey + d.psd_to_ntie)
            .max(d.activ_space)
            .max(d.end_cap + d.poly_to_activ);
    let mut extent = n.bbox().union(&pr.bbox());
    for (_, r) in &pads {
        extent = extent.union(r);
    }
    let (x0, x1) = (p.down(extent.x0), p.up(extent.x1));
    let vss = p.tie(&mut cell, Point::new(x0, 0), x1 - x0, Mos::N)?;
    let vdd = p.tie(&mut cell, Point::new(x0, t0), x1 - x0, Mos::P)?;
    let well = pr.well.expect("p row has a well").union(&vdd.around);
    p.nwell(&mut cell, well);
    let vss_rail = Rect::new(x0, vss.activ.y0, x1, vss.activ.y1);
    let vdd_rail = Rect::new(x0, vdd.activ.y0, x1, vdd.activ.y1);
    p.rect(&mut cell, m1, vss_rail);
    p.rect(&mut cell, m1, vdd_rail);

    // Straps: rail nets to their rails; the others as far as the rails allow.
    let mut reach = |row: &Row, rail_net: &str, toward: Rect| -> Vec<Rect> {
        let mut out = Vec::new();
        for t in row.diffs.iter().flatten() {
            let s = t.metal1;
            let r = match (t.net == rail_net, toward.y1 <= s.y0) {
                (true, true) => Rect::new(s.x0, toward.center().y, s.x1, s.y1),
                (true, false) => Rect::new(s.x0, s.y0, s.x1, toward.center().y),
                (false, true) => Rect::new(s.x0, toward.y1 + s1, s.x1, s.y1),
                (false, false) => Rect::new(s.x0, s.y0, s.x1, toward.y0 - s1),
            };
            p.rect(&mut cell, m1, r);
            out.push(r);
        }
        out
    };
    let index = |row: &Row, i: usize| row.diffs[..i].iter().flatten().count();
    let n_straps = reach(&n, VSS, vss_rail);
    let p_straps = reach(&pr, VDD, vdd_rail);
    for &(i, j) in &plan.m1_joins {
        let (a, b) = (n.diff(i), pr.diff(j));
        p.rect(&mut cell, m1, Rect::new(a.x0, a.y0, a.x1.max(b.x1), b.y1));
    }
    if plan.m1_joins.len() > 1 {
        // One bus between the rows, at the pads' height, joins the joined straps.
        let x0 = plan
            .m1_joins
            .iter()
            .map(|&(i, _)| n.diff(i).x0)
            .min()
            .unwrap();
        let x1 = plan
            .m1_joins
            .iter()
            .map(|&(i, _)| n.diff(i).x1)
            .max()
            .unwrap();
        let h = p.m1.width / 2;
        p.rect(
            &mut cell,
            m1,
            Rect::new(x0, cy - h, x1, cy - h + p.m1.width),
        );
    }
    for &(i, j) in &plan.m2_joins {
        let (a, b) = (n_straps[index(&n, i)], p_straps[index(&pr, j)]);
        // Each via's landing stays within its strap.
        let half = p.v1.size / 2 + p.v1.endcap_below;
        let inside = |s: Rect, y: Dbu| y.clamp(s.y0 + half, s.y1 - half);
        let ca = Point::new(a.center().x, inside(a, n.activ.center().y));
        let cb = Point::new(b.center().x, inside(b, pr.activ.center().y));
        let (va, la) = p.via1(&mut cell, ca, false, true);
        let (vb, lb) = p.via1(&mut cell, cb, false, false);
        // The landings widen the whole strap: a strap joined only through Metal2 needs
        // the area.
        p.rect(&mut cell, m1, Rect::new(va.x0, a.y0, va.x1, a.y1));
        p.rect(&mut cell, m1, Rect::new(vb.x0, b.y0, vb.x1, b.y1));
        let m2 = p.m2.name.as_str();
        p.rect(&mut cell, m2, Rect::new(lb.x0, la.y0, lb.x1, lb.y1));
        p.rect(
            &mut cell,
            m2,
            Rect::new(la.x0.min(lb.x0), la.y0, la.x1.max(lb.x1), la.y1),
        );
    }

    // Pins.
    p.pin(&mut cell, m1, vss_rail, VSS);
    p.pin(&mut cell, m1, vdd_rail, VDD);
    for (net, r) in &pads {
        p.pin(&mut cell, m1, *r, net);
    }
    for out in &plan.outputs {
        let t = n
            .diffs
            .iter()
            .flatten()
            .find(|t| &t.net == out)
            .ok_or_else(|| DrawError::Spec(format!("{}: no strap for {out}", plan.name)))?;
        p.pin(&mut cell, m1, t.metal1, out);
    }

    let devices: Vec<draw::Device> = n.devices.iter().chain(&pr.devices).cloned().collect();
    let ports: Vec<&str> = plan.ports.iter().map(String::as_str).collect();
    let netlist = draw::subckt(&plan.name, &ports, &devices, 1000);
    Ok(DrawnCell { cell, netlist })
}

/// The x of a gate pad's centre, relative to the gate's left edge, that keeps the pad's
/// Metal1 clear of a strap on the diffusion right of the gate.
fn pad_left_of(p: &Painter, l: Dbu) -> Dbu {
    let pad_hw = p.up(((p.m1.min_area as f64).sqrt() / 2.0).ceil() as Dbu);
    p.down(l + p.d.cont_on_activ_to_poly - p.m1.space - pad_hw)
}

/// An inverter with `nf` fingers of width `wn` (n-channel) and `wp` (p-channel).
pub fn inverter(
    p: &Painter,
    name: &str,
    wn: Dbu,
    wp: Dbu,
    nf: usize,
) -> Result<DrawnCell, DrawError> {
    let row = |mos: Mos, w: Dbu, rail: &str, prefix: &str| RowSpec {
        name: prefix.to_string(),
        mos,
        w,
        l: 0,
        bulk: rail.to_string(),
        diffs: (0..=nf)
            .map(|i| Diff::net(if i % 2 == 0 { rail } else { "Y" }))
            .collect(),
        gates: (0..nf).map(|_| Gate::bare("A")).collect(),
    };
    let joins: Vec<(usize, usize)> = (0..=nf).filter(|i| i % 2 == 1).map(|i| (i, i)).collect();
    let plan = Plan {
        name: name.to_string(),
        n: row(Mos::N, wn, VSS, "N"),
        p: row(Mos::P, wp, VDD, "P"),
        pads: vec![(0, pad_left_of(p, p.d.gate_length))],
        bar: nf > 1,
        m1_joins: joins,
        m2_joins: Vec::new(),
        ports: ["A", "Y", VDD, VSS].map(String::from).to_vec(),
        outputs: vec!["Y".into()],
    };
    compose(p, &plan)
}

/// A two-input NAND: series n-channel devices of width `wn`, parallel p-channel of `wp`.
pub fn nand2(p: &Painter, name: &str, wn: Dbu, wp: Dbu) -> Result<DrawnCell, DrawError> {
    let d = p.d;
    let pitch_open = p.inner_contacted();
    let plan = Plan {
        name: name.to_string(),
        n: RowSpec {
            name: "N".into(),
            mos: Mos::N,
            w: wn,
            l: 0,
            bulk: VSS.into(),
            diffs: vec![
                Diff::net(VSS),
                Diff::open().wide(pitch_open),
                Diff::net("Y"),
            ],
            gates: vec![Gate::bare("A"), Gate::bare("B")],
        },
        p: RowSpec {
            name: "P".into(),
            mos: Mos::P,
            w: wp,
            l: 0,
            bulk: VDD.into(),
            diffs: vec![Diff::net(VDD), Diff::net("Y"), Diff::net(VDD)],
            gates: vec![Gate::bare("A"), Gate::bare("B")],
        },
        // A left of its gate; B between the gates, touching B and clear of A.
        pads: vec![
            (0, pad_left_of(p, d.gate_length)),
            (
                1,
                d.poly_space + d.poly_enclosure + d.cont_size / 2 - pitch_open,
            ),
        ],
        bar: false,
        m1_joins: Vec::new(),
        m2_joins: vec![(2, 1)],
        ports: ["A", "B", "Y", VDD, VSS].map(String::from).to_vec(),
        outputs: vec!["Y".into()],
    };
    compose(p, &plan)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustsram_tech::Tech;

    fn tech() -> Tech {
        Tech::load(
            &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tech/ihp-sg13g2.toml"),
        )
        .unwrap()
    }

    #[test]
    fn gates_draw_and_list_their_devices() {
        let t = tech();
        let p = Painter::new(&t).unwrap();
        let inv = inverter(&p, "inv", 500, 1000, 3).unwrap();
        assert_eq!(
            inv.netlist.lines().filter(|l| l.starts_with('M')).count(),
            6
        );
        assert!(
            inv.netlist
                .contains("MN0 VSS A Y VSS sg13_lv_nmos w=0.5u l=0.13u")
        );
        let nand = nand2(&p, "nand", 600, 600).unwrap();
        assert!(nand.netlist.contains("MN0 VSS A N_x1 VSS"));
        assert!(nand.netlist.contains("MN1 N_x1 B Y VSS"));
        // Every coordinate on the manufacturing grid.
        for c in [&inv.cell, &nand.cell] {
            for s in &c.shapes {
                if let crate::layout::Geometry::Rect(r) = s.geometry {
                    for v in [r.x0, r.y0, r.x1, r.y1] {
                        assert_eq!(v % t.manufacturing_grid, 0, "{} {:?}", c.name, r);
                    }
                }
            }
        }
    }

    #[test]
    fn pads_move_clear_of_neighbours() {
        let t = tech();
        let p = Painter::new(&t).unwrap();
        let mut cell = Cell::new("t");
        // Three gates in series, pads alternating: each pad must clear the next gate's end cap.
        let row = RowSpec {
            name: "N".into(),
            mos: Mos::N,
            w: 400,
            l: 0,
            bulk: "VSS".into(),
            diffs: vec![Diff::net("a"), Diff::open(), Diff::open(), Diff::net("b")],
            gates: vec![
                Gate::pad("g0", draw::Side::Above),
                Gate::pad("g1", draw::Side::Below),
                Gate::pad("g2", draw::Side::Above),
            ],
        };
        let r: Row = p.row(&mut cell, Point::new(0, 0), &row).unwrap();
        let d = p.d;
        for (i, pad) in r.pads.iter().enumerate() {
            let (_, poly) = pad.as_ref().unwrap();
            for (k, g) in r.gates.iter().enumerate() {
                if k != i {
                    assert!(
                        poly.dist2(g) >= (d.poly_space as i128).pow(2),
                        "pad {i} gate {k}"
                    );
                }
            }
        }
    }
}
