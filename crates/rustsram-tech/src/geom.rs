// SPDX-License-Identifier: Apache-2.0
//! Integer geometry in database units. No floating point reaches a layout coordinate.

use serde::{Deserialize, Serialize};

/// A coordinate or length in database units (1 nm for SG13G2).
pub type Dbu = i64;

/// A point in database units.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Point {
    /// Horizontal coordinate.
    pub x: Dbu,
    /// Vertical coordinate.
    pub y: Dbu,
}

impl Point {
    /// A point from its coordinates.
    pub const fn new(x: Dbu, y: Dbu) -> Self {
        Self { x, y }
    }
}

/// An axis-parallel rectangle with `x0 <= x1` and `y0 <= y1`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Rect {
    /// Left edge.
    pub x0: Dbu,
    /// Bottom edge.
    pub y0: Dbu,
    /// Right edge.
    pub x1: Dbu,
    /// Top edge.
    pub y1: Dbu,
}

impl Rect {
    /// A rectangle from two opposite corners in any order.
    pub fn new(xa: Dbu, ya: Dbu, xb: Dbu, yb: Dbu) -> Self {
        Self {
            x0: xa.min(xb),
            y0: ya.min(yb),
            x1: xa.max(xb),
            y1: ya.max(yb),
        }
    }

    /// A rectangle of the given half sizes around a centre.
    pub fn centered(cx: Dbu, cy: Dbu, half_w: Dbu, half_h: Dbu) -> Self {
        Self {
            x0: cx - half_w,
            y0: cy - half_h,
            x1: cx + half_w,
            y1: cy + half_h,
        }
    }

    /// Width along x.
    pub fn width(&self) -> Dbu {
        self.x1 - self.x0
    }

    /// Height along y.
    pub fn height(&self) -> Dbu {
        self.y1 - self.y0
    }

    /// Area in square database units.
    pub fn area(&self) -> i128 {
        self.width() as i128 * self.height() as i128
    }

    /// Whether the interiors intersect (touching edges do not count).
    pub fn overlaps(&self, o: &Rect) -> bool {
        self.x0 < o.x1 && o.x0 < self.x1 && self.y0 < o.y1 && o.y0 < self.y1
    }

    /// Whether the closed rectangles share at least one point.
    pub fn touches(&self, o: &Rect) -> bool {
        self.x0 <= o.x1 && o.x0 <= self.x1 && self.y0 <= o.y1 && o.y0 <= self.y1
    }

    /// Whether `o` lies completely inside this rectangle (edges may coincide).
    pub fn contains(&self, o: &Rect) -> bool {
        self.x0 <= o.x0 && self.y0 <= o.y0 && self.x1 >= o.x1 && self.y1 >= o.y1
    }

    /// Whether the point lies inside or on the edge.
    pub fn contains_point(&self, p: Point) -> bool {
        self.x0 <= p.x && p.x <= self.x1 && self.y0 <= p.y && p.y <= self.y1
    }

    /// The rectangle grown by `d` on every side (shrunk for negative `d`).
    pub fn grown(&self, d: Dbu) -> Rect {
        Rect {
            x0: self.x0 - d,
            y0: self.y0 - d,
            x1: self.x1 + d,
            y1: self.y1 + d,
        }
    }

    /// The rectangle grown by `dx` horizontally and `dy` vertically.
    pub fn grown_xy(&self, dx: Dbu, dy: Dbu) -> Rect {
        Rect {
            x0: self.x0 - dx,
            y0: self.y0 - dy,
            x1: self.x1 + dx,
            y1: self.y1 + dy,
        }
    }

    /// The smallest rectangle covering both.
    pub fn union(&self, o: &Rect) -> Rect {
        Rect {
            x0: self.x0.min(o.x0),
            y0: self.y0.min(o.y0),
            x1: self.x1.max(o.x1),
            y1: self.y1.max(o.y1),
        }
    }

    /// The common part, if the closed rectangles intersect.
    pub fn intersection(&self, o: &Rect) -> Option<Rect> {
        let r = Rect {
            x0: self.x0.max(o.x0),
            y0: self.y0.max(o.y0),
            x1: self.x1.min(o.x1),
            y1: self.y1.min(o.y1),
        };
        (r.x0 <= r.x1 && r.y0 <= r.y1).then_some(r)
    }

    /// The translated rectangle.
    pub fn shifted(&self, dx: Dbu, dy: Dbu) -> Rect {
        Rect {
            x0: self.x0 + dx,
            y0: self.y0 + dy,
            x1: self.x1 + dx,
            y1: self.y1 + dy,
        }
    }

    /// Edge-to-edge distance per axis: `(gap_x, gap_y)`, each 0 when the projections overlap.
    pub fn gaps(&self, o: &Rect) -> (Dbu, Dbu) {
        let gx = (o.x0 - self.x1).max(self.x0 - o.x1).max(0);
        let gy = (o.y0 - self.y1).max(self.y0 - o.y1).max(0);
        (gx, gy)
    }

    /// Squared Euclidean distance between the closed rectangles.
    pub fn dist2(&self, o: &Rect) -> i128 {
        let (gx, gy) = self.gaps(o);
        gx as i128 * gx as i128 + gy as i128 * gy as i128
    }

    /// Centre, rounded down.
    pub fn center(&self) -> Point {
        Point::new((self.x0 + self.x1) / 2, (self.y0 + self.y1) / 2)
    }
}

/// One of the eight axis-parallel orientations, named as in LEF/DEF.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum Orient {
    /// No rotation.
    #[default]
    N,
    /// Rotated by 180 degrees.
    S,
    /// Rotated by 90 degrees counter-clockwise.
    W,
    /// Rotated by 270 degrees counter-clockwise.
    E,
    /// Mirrored about the y axis.
    FN,
    /// Mirrored about the x axis.
    FS,
    /// Mirrored about the x axis, then rotated by 90 degrees.
    FW,
    /// Mirrored about the x axis, then rotated by 270 degrees.
    FE,
}

impl Orient {
    /// `(mirror about x axis first, counter-clockwise rotation in quarter turns)`, as GDSII
    /// stores a placement.
    pub fn gds(self) -> (bool, u8) {
        match self {
            Orient::N => (false, 0),
            Orient::W => (false, 1),
            Orient::S => (false, 2),
            Orient::E => (false, 3),
            Orient::FS => (true, 0),
            Orient::FW => (true, 1),
            Orient::FN => (true, 2),
            Orient::FE => (true, 3),
        }
    }

    /// The orientation for a GDSII mirror flag and quarter-turn count.
    pub fn from_gds(mirror: bool, quarter_turns: u8) -> Self {
        match (mirror, quarter_turns % 4) {
            (false, 0) => Orient::N,
            (false, 1) => Orient::W,
            (false, 2) => Orient::S,
            (false, _) => Orient::E,
            (true, 0) => Orient::FS,
            (true, 1) => Orient::FW,
            (true, 2) => Orient::FN,
            (true, _) => Orient::FE,
        }
    }

    /// The point after this orientation is applied about the origin.
    pub fn apply(self, p: Point) -> Point {
        let (mirror, rot) = self.gds();
        let (x, y) = if mirror { (p.x, -p.y) } else { (p.x, p.y) };
        match rot {
            0 => Point::new(x, y),
            1 => Point::new(-y, x),
            2 => Point::new(-x, -y),
            _ => Point::new(y, -x),
        }
    }
}

/// A placement: orientation about the origin, then a translation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub struct Trans {
    /// Orientation applied first.
    pub orient: Orient,
    /// Horizontal displacement applied second.
    pub dx: Dbu,
    /// Vertical displacement applied second.
    pub dy: Dbu,
}

impl Trans {
    /// A pure translation.
    pub const fn shift(dx: Dbu, dy: Dbu) -> Self {
        Self {
            orient: Orient::N,
            dx,
            dy,
        }
    }

    /// An orientation followed by a translation.
    pub const fn new(orient: Orient, dx: Dbu, dy: Dbu) -> Self {
        Self { orient, dx, dy }
    }

    /// The transformed point.
    pub fn point(&self, p: Point) -> Point {
        let q = self.orient.apply(p);
        Point::new(q.x + self.dx, q.y + self.dy)
    }

    /// The transformed rectangle.
    pub fn rect(&self, r: &Rect) -> Rect {
        let a = self.point(Point::new(r.x0, r.y0));
        let b = self.point(Point::new(r.x1, r.y1));
        Rect::new(a.x, a.y, b.x, b.y)
    }

    /// The transformation that applies `inner` first and then `self`.
    pub fn then(&self, inner: &Trans) -> Trans {
        let (m1, r1) = self.orient.gds();
        let (m2, r2) = inner.orient.gds();
        // A mirror about x conjugates a rotation into its inverse.
        let rot = if m1 { (r1 + 4 - r2) % 4 } else { (r1 + r2) % 4 };
        let d = self.point(Point::new(inner.dx, inner.dy));
        Trans {
            orient: Orient::from_gds(m1 ^ m2, rot),
            dx: d.x,
            dy: d.y,
        }
    }
}

/// The part of `outer` not covered by any of `holes`, as non-overlapping rectangles.
///
/// Horizontal slabs between the hole edges are cut at the holes; slabs with the same cuts
/// are joined. Work is `O(h^2 log h)` in the number of holes.
pub fn subtract(outer: Rect, holes: &[Rect]) -> Vec<Rect> {
    let holes: Vec<Rect> = holes
        .iter()
        .filter_map(|h| h.intersection(&outer))
        .filter(|h| h.width() > 0 && h.height() > 0)
        .collect();
    let mut ys: Vec<Dbu> = vec![outer.y0, outer.y1];
    for h in &holes {
        ys.push(h.y0);
        ys.push(h.y1);
    }
    ys.sort_unstable();
    ys.dedup();
    let mut out: Vec<Rect> = Vec::new();
    let mut open: Vec<Rect> = Vec::new(); // rectangles of the previous slab, still growing
    for pair in ys.windows(2) {
        let (y0, y1) = (pair[0], pair[1]);
        let mut cuts: Vec<(Dbu, Dbu)> = holes
            .iter()
            .filter(|h| h.y0 < y1 && h.y1 > y0)
            .map(|h| (h.x0, h.x1))
            .collect();
        cuts.sort_unstable();
        let mut spans: Vec<(Dbu, Dbu)> = Vec::new();
        let mut x = outer.x0;
        for (a, b) in cuts {
            if a > x {
                spans.push((x, a));
            }
            x = x.max(b);
        }
        if x < outer.x1 {
            spans.push((x, outer.x1));
        }
        let mut next: Vec<Rect> = Vec::with_capacity(spans.len());
        for (a, b) in spans {
            match open
                .iter()
                .position(|r| r.x0 == a && r.x1 == b && r.y1 == y0)
            {
                Some(i) => {
                    let mut r = open.swap_remove(i);
                    r.y1 = y1;
                    next.push(r);
                }
                None => next.push(Rect {
                    x0: a,
                    y0,
                    x1: b,
                    y1,
                }),
            }
        }
        out.append(&mut open);
        open = next;
    }
    out.append(&mut open);
    out.sort_unstable_by_key(|r| (r.y0, r.x0));
    out
}

/// A rectilinear polygon cut into non-overlapping rectangles by horizontal slabs.
///
/// Returns `None` when an edge is not axis-parallel. Work is `O(n^2)` in the vertex count and
/// the vertex count is capped by the caller's reader.
pub fn rectilinear_to_rects(pts: &[Point]) -> Option<Vec<Rect>> {
    let n = pts.len();
    if n < 4 {
        return Some(Vec::new());
    }
    let mut vertical: Vec<(Dbu, Dbu, Dbu)> = Vec::new();
    for i in 0..n {
        let (a, b) = (pts[i], pts[(i + 1) % n]);
        if a.x == b.x {
            if a.y != b.y {
                vertical.push((a.x, a.y.min(b.y), a.y.max(b.y)));
            }
        } else if a.y != b.y {
            return None;
        }
    }
    let mut ys: Vec<Dbu> = pts.iter().map(|p| p.y).collect();
    ys.sort_unstable();
    ys.dedup();
    let mut out: Vec<Rect> = Vec::new();
    for w in ys.windows(2) {
        let (ya, yb) = (w[0], w[1]);
        let mut xs: Vec<Dbu> = vertical
            .iter()
            .filter(|e| e.1 <= ya && e.2 >= yb)
            .map(|e| e.0)
            .collect();
        xs.sort_unstable();
        for pair in xs.as_chunks::<2>().0 {
            if pair[0] == pair[1] {
                continue;
            }
            // Merge with the slab below when the x range is the same.
            if let Some(prev) = out
                .iter_mut()
                .find(|r| r.y1 == ya && r.x0 == pair[0] && r.x1 == pair[1])
            {
                prev.y1 = yb;
            } else {
                out.push(Rect {
                    x0: pair[0],
                    y0: ya,
                    x1: pair[1],
                    y1: yb,
                });
            }
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subtract_leaves_the_uncovered_area() {
        let outer = Rect::new(0, 0, 100, 100);
        let holes = [
            Rect::new(10, 0, 20, 30),
            Rect::new(60, 0, 70, 30),
            Rect::new(40, 50, 50, 100),
        ];
        let rest = subtract(outer, &holes);
        let area: i128 = rest.iter().map(Rect::area).sum();
        assert_eq!(area, 100 * 100 - 2 * 10 * 30 - 10 * 50);
        for (i, a) in rest.iter().enumerate() {
            assert!(holes.iter().all(|h| !h.overlaps(a)));
            assert!(rest[i + 1..].iter().all(|b| !a.overlaps(b)));
        }
        // A stripe over the full height splits the area in two columns, not in slabs.
        assert_eq!(
            subtract(outer, &[Rect::new(40, -5, 60, 105)]),
            vec![Rect::new(0, 0, 40, 100), Rect::new(60, 0, 100, 100)]
        );
        assert_eq!(subtract(outer, &[]), vec![outer]);
    }

    #[test]
    fn orient_composition_matches_point_application() {
        let all = [
            Orient::N,
            Orient::S,
            Orient::W,
            Orient::E,
            Orient::FN,
            Orient::FS,
            Orient::FW,
            Orient::FE,
        ];
        let p = Point::new(7, 3);
        for a in all {
            for b in all {
                let ta = Trans::new(a, 11, -5);
                let tb = Trans::new(b, -2, 9);
                assert_eq!(
                    ta.then(&tb).point(p),
                    ta.point(tb.point(p)),
                    "{a:?} then {b:?}"
                );
            }
        }
    }

    #[test]
    fn l_shape_is_cut_into_two_rects() {
        let pts = [(0, 0), (4, 0), (4, 2), (2, 2), (2, 5), (0, 5)].map(|(x, y)| Point::new(x, y));
        let rects = rectilinear_to_rects(&pts).unwrap();
        let area: i128 = rects.iter().map(Rect::area).sum();
        assert_eq!(area, 4 * 2 + 2 * 3);
        assert_eq!(rects.len(), 2);
    }

    #[test]
    fn slanted_edge_is_rejected() {
        let pts = [(0, 0), (4, 0), (2, 3)].map(|(x, y)| Point::new(x, y));
        assert!(rectilinear_to_rects(&[pts[0], pts[1], pts[2], Point::new(0, 3)]).is_none());
    }
}
