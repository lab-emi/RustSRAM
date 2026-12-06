// SPDX-License-Identifier: Apache-2.0
//! Where the router may reach a cell pin from the first routing layer above the cells.
//!
//! Every access is a cut on a node of the routing grid. The cut needs a landing on the pin
//! layer that encloses it by the rule of the cut layer. Where the drawn metal of the pin
//! already contains such a landing nothing is added; elsewhere a landing rectangle is
//! added, and it is accepted only if it merges with the pin over at least the minimum width
//! and keeps the minimum spacing to every other shape of the layer, the rest of its own pin
//! included (a narrow notch is a violation like any other gap).

use std::cell::RefCell;
use std::collections::HashMap;

use rustsram_cells::LeafLibrary;
use rustsram_tech::{Dbu, Orient, Point, Rect, Tech, Trans, geom};

use crate::GenError;
use crate::netlist::{Design, Instance};

/// One way to reach a pin.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Access {
    /// Vertical track of the cut.
    pub ix: u32,
    /// Horizontal track of the cut.
    pub iy: u32,
    /// The pin already has metal on the track layer.
    pub direct: bool,
    /// Landing to draw on the pin layer, if the pin metal does not contain one.
    pub patch: Option<Rect>,
    /// Offset of the cut from the node, where only a shifted cut lands on the pin. The
    /// layer above gets a landing over the shifted cut.
    pub dx: Dbu,
    /// Offset along the track of the layer above.
    pub dy: Dbu,
    /// Cost added to a route that ends here.
    pub cost: f32,
}

/// Width and length of the pad that gives a single node of routing layer `index` its
/// minimum area. The pad is as long as two nets with one free node between them allow,
/// and so as narrow as possible: that leaves the most room beside it for the landing of a
/// shifted cut on the next track.
pub(crate) fn pad_size(tech: &Tech, index: usize) -> (Dbu, Dbu) {
    let layer = &tech.routing[index];
    let step = 2 * tech.manufacturing_grid.max(1);
    let pitch_along = if layer.dir == rustsram_tech::Dir::Vertical {
        tech.grid.pitch_y
    } else {
        tech.grid.pitch_x
    };
    let longest = ((2 * pitch_along - layer.space) / step * step).max(step);
    let up = |v: Dbu| (v + step - 1) / step * step;
    let width = up((layer.min_area + longest - 1) / longest).max(layer.width);
    let length = up((layer.min_area + width - 1) / width);
    (width, length)
}

/// The placement of an instance as a transformation of its cell.
pub fn instance_trans(inst: &Instance, height: Dbu) -> Result<Trans, GenError> {
    let loc = inst
        .loc
        .ok_or_else(|| GenError::Internal(format!("{} is not placed", inst.name)))?;
    match loc.orient {
        Orient::N => Ok(Trans::new(Orient::N, loc.x, loc.y)),
        Orient::FS => Ok(Trans::new(Orient::FS, loc.x, loc.y + height)),
        other => Err(GenError::Internal(format!(
            "{}: orientation {other:?} is not a row orientation",
            inst.name
        ))),
    }
}

#[derive(Clone, Copy, Debug)]
struct Metal {
    rect: Rect,
    inst: u32,
    /// Index of the owning pin in the cell abstract, or `u32::MAX` for internal metal.
    pin: u32,
}

/// All drawn metal of the pin layer of a placed design, in a uniform bucket grid.
#[derive(Debug)]
pub struct PinLayerIndex {
    bucket: Dbu,
    nbx: i64,
    nby: i64,
    buckets: Vec<Vec<u32>>,
    metal: Vec<Metal>,
    /// For every instance, the range of its rectangles in `metal`.
    ranges: Vec<(u32, u32)>,
    pitch_x: Dbu,
    pitch_y: Dbu,
    off_x: Dbu,
    off_y: Dbu,
    half_cut: Dbu,
    enclosure: Dbu,
    endcap: Dbu,
    space: Dbu,
    width: Dbu,
    /// Largest offsets of a cut from its track, towards rising and falling x, that leave
    /// the spacing of the layer above to a pad on the next track and to a landing shifted
    /// the other way there.
    max_shift: (Dbu, Dbu),
    /// Largest offset of a cut along its track for which the landing above stays within
    /// the reach of a pad, so that the spacing to the next net on the track is kept.
    max_slide: Dbu,
    /// Permit a landing to extend the pin at an off-track cut.
    slide_landings: bool,
    /// Rail pitch, phase and clearance of the access cut's landing.
    rails: Option<(Dbu, Dbu, Dbu)>,
    /// Enlarge the search window when one track spans multiple placement sites.
    coarse_x: bool,
    /// Manufacturing grid.
    step: Dbu,
    /// The allowed offsets of a cut from its node, nearest first.
    shifts: Vec<(Dbu, Dbu)>,
    /// Pin metal relative to a node, and the nearest offset at which it contains a landing.
    shift_cache: RefCell<HashMap<Vec<Rect>, Option<(Dbu, Dbu)>>>,
}

/// Rectangles of the pin layer above which the index refuses to build (64 bytes each with
/// their bucket entries).
const MAX_RECTS: usize = 16_000_000;

impl PinLayerIndex {
    /// Collects the pin-layer metal of every placed instance.
    pub fn build(
        design: &Design,
        tech: &Tech,
        cells: &LeafLibrary,
        width: Dbu,
        height: Dbu,
    ) -> Result<Self, GenError> {
        let layer = tech
            .routing
            .first()
            .ok_or_else(|| GenError::Tech("no routing layer".into()))?;
        let via = tech
            .via_above(0)
            .ok_or_else(|| GenError::Tech("no cut above the pin layer".into()))?;
        let bucket = 4 * tech.grid.pitch_x.max(tech.grid.pitch_y);
        let nbx = width / bucket + 1;
        let nby = height / bucket + 1;
        let mut index = Self {
            bucket,
            nbx,
            nby,
            buckets: vec![Vec::new(); (nbx * nby) as usize],
            metal: Vec::new(),
            ranges: Vec::with_capacity(design.insts.len()),
            pitch_x: tech.grid.pitch_x,
            pitch_y: tech.grid.pitch_y,
            off_x: tech.grid.offset_x,
            off_y: tech.grid.offset_y,
            half_cut: via.size / 2,
            enclosure: via.enc_below,
            endcap: via.endcap_below,
            space: layer.space,
            width: layer.width,
            max_shift: (0, 0),
            max_slide: 0,
            slide_landings: tech.grid.cut_slide.is_some(),
            rails: None,
            coarse_x: tech.grid.pitch_x > tech.stdcells.site_width
                || tech.stdcells.power_rail_layer.is_some(),
            step: tech.manufacturing_grid.max(1),
            shifts: Vec::new(),
            shift_cache: RefCell::new(HashMap::new()),
        };
        // The landing over a shifted cut reaches (half cut + enclosure + shift) from its
        // track. Against a pad on the next track it has the room the pad leaves; two
        // landings shifted towards each other share the room between two bare landings.
        // The share is not even: the pins of the supported libraries that need a shift
        // need it towards rising x.
        if let Some(above) = tech.routing.get(1) {
            let (pad_width, pad_length) = pad_size(tech, 1);
            let grid = index.step;
            let landing = via.size / 2 + via.enc_above;
            let room = tech.grid.pitch_x - above.space;
            let beside_pad = room - pad_width / 2 - landing;
            let shared = room - 2 * landing;
            let down = (shared * 3 / 7 / grid * grid).clamp(0, beside_pad.max(0));
            let up = ((shared - down) / grid * grid).clamp(0, beside_pad.max(0));
            index.max_shift = (up, down);
            // Along the track the landing stays within the reach of a pad.
            let reach = pad_length / 2 - via.size / 2 - via.endcap_above;
            index.max_slide = match tech.grid.cut_slide {
                Some(slide) => slide / grid * grid,
                None => (reach / grid).max(0) * grid,
            };
            if index.coarse_x {
                let overlap = above.width / 2 + landing - grid;
                index.max_shift.0 = index.max_shift.0.min(overlap);
                index.max_shift.1 = index.max_shift.1.min(overlap);
            }
            if tech.stdcells.power_rail_layer.as_deref() == Some(&above.name) {
                let height = tech.stdcells.row_height;
                let phase = design
                    .insts
                    .iter()
                    .find_map(|i| i.loc)
                    .map_or(0, |loc| loc.y.rem_euclid(height));
                let clearance = tech.stdcells.power_rail_half_width
                    + above.space
                    + via.size / 2
                    + via.endcap_above;
                index.rails = Some((height, phase, clearance));
            }
        }
        index.shifts = index.shift_list();
        if via.size % 2 != 0 {
            return Err(GenError::Tech(format!(
                "{}: odd cut size cannot be centred on a track",
                via.name
            )));
        }
        for (i, inst) in design.insts.iter().enumerate() {
            let leaf = cells
                .get(&inst.cell)
                .map_err(|e| GenError::Cells(e.to_string()))?;
            let trans = instance_trans(inst, leaf.height)?;
            let start = index.metal.len() as u32;
            if let Some(rects) = leaf.metal.get(&layer.name) {
                for (r, pin) in rects {
                    if index.metal.len() >= MAX_RECTS {
                        return Err(GenError::Internal(format!(
                            "more than {MAX_RECTS} rectangles on {}",
                            layer.name
                        )));
                    }
                    let rect = trans.rect(r);
                    let id = index.metal.len() as u32;
                    index.metal.push(Metal {
                        rect,
                        inst: i as u32,
                        pin: pin.map_or(u32::MAX, |p| p as u32),
                    });
                    let (bx0, by0, bx1, by1) = index.span(&rect);
                    for by in by0..=by1 {
                        for bx in bx0..=bx1 {
                            index.buckets[(by * nbx + bx) as usize].push(id);
                        }
                    }
                }
            }
            index.ranges.push((start, index.metal.len() as u32));
        }
        Ok(index)
    }

    fn clears_rail(&self, y: Dbu) -> bool {
        self.rails.is_none_or(|(pitch, phase, clearance)| {
            let delta = (y - phase).rem_euclid(pitch);
            delta.min(pitch - delta) >= clearance
        })
    }

    fn span(&self, r: &Rect) -> (i64, i64, i64, i64) {
        let clamp = |v: Dbu, n: i64| (v.div_euclid(self.bucket)).clamp(0, n - 1);
        (
            clamp(r.x0, self.nbx),
            clamp(r.y0, self.nby),
            clamp(r.x1, self.nbx),
            clamp(r.y1, self.nby),
        )
    }

    /// Whether the union of `rects` covers `target`.
    fn covered(target: Rect, rects: &[Rect]) -> bool {
        let mut todo = vec![target];
        for r in rects {
            let mut next = Vec::with_capacity(todo.len());
            for t in todo {
                if !t.overlaps(r) {
                    next.push(t);
                    continue;
                }
                // Up to four parts of `t` stick out of `r`.
                if t.x0 < r.x0 {
                    next.push(Rect { x1: r.x0, ..t });
                }
                if t.x1 > r.x1 {
                    next.push(Rect { x0: r.x1, ..t });
                }
                let (x0, x1) = (t.x0.max(r.x0), t.x1.min(r.x1));
                if t.y0 < r.y0 {
                    next.push(Rect {
                        x0,
                        x1,
                        y0: t.y0,
                        y1: r.y0,
                    });
                }
                if t.y1 > r.y1 {
                    next.push(Rect {
                        x0,
                        x1,
                        y0: r.y1,
                        y1: t.y1,
                    });
                }
            }
            todo = next;
            if todo.is_empty() {
                return true;
            }
        }
        todo.is_empty()
    }

    /// Whether a landing may be drawn on pin `pin` of instance `inst`. Only the part of the
    /// landing outside the pin's own metal is new: that part must keep the spacing to all
    /// other metal, and to the pin's own metal unless it shares an edge with it (a gap would
    /// be a notch, a corner contact a pinch). The landing must merge with the pin over at
    /// least the minimum width.
    fn patch_fits(&self, patch: &Rect, own: &[Rect], inst: u32, pin: u32) -> bool {
        let joined = own.iter().any(|r| {
            patch.intersection(r).is_some_and(|i| {
                i.width().max(i.height()) >= self.width && i.width().min(i.height()) > 0
            })
        });
        if !joined {
            return false;
        }
        let limit = self.space as i128 * self.space as i128;
        for part in geom::subtract(*patch, own) {
            let reach = part.grown(self.space);
            let (bx0, by0, bx1, by1) = self.span(&reach);
            for by in by0..=by1 {
                for bx in bx0..=bx1 {
                    for &id in &self.buckets[(by * self.nbx + bx) as usize] {
                        let m = &self.metal[id as usize];
                        let d = part.dist2(&m.rect);
                        if d >= limit {
                            continue;
                        }
                        if m.inst == inst && m.pin == pin && d == 0 {
                            let i = part
                                .intersection(&m.rect)
                                .expect("touching rectangles intersect");
                            if i.width() > 0 || i.height() > 0 {
                                continue;
                            }
                        }
                        return false;
                    }
                }
            }
        }
        true
    }

    /// The accesses of pin `pin` (index into the cell abstract) of instance `inst`.
    pub fn accesses(&self, inst: u32, pin: u32) -> Vec<Access> {
        let (start, end) = self.ranges[inst as usize];
        let own: Vec<Rect> = self.metal[start as usize..end as usize]
            .iter()
            .filter(|m| m.pin == pin)
            .map(|m| m.rect)
            .collect();
        let Some(bbox) = own.iter().copied().reduce(|a, b| a.union(&b)) else {
            return Vec::new();
        };
        let long = self.half_cut + self.endcap;
        let short = self.half_cut + self.enclosure;
        let reach = if self.coarse_x {
            let x = long + self.max_shift.0.max(self.max_shift.1);
            let y = long + self.max_slide;
            Rect::new(bbox.x0 - x, bbox.y0 - y, bbox.x1 + x, bbox.y1 + y)
        } else {
            bbox.grown(long)
        };
        let ix0 = (reach.x0 - self.off_x).div_euclid(self.pitch_x).max(0);
        let ix1 = (reach.x1 - self.off_x).div_euclid(self.pitch_x);
        let iy0 = (reach.y0 - self.off_y).div_euclid(self.pitch_y).max(0);
        let iy1 = (reach.y1 - self.off_y).div_euclid(self.pitch_y);
        let mut out = Vec::new();
        for iy in iy0..=iy1 {
            for ix in ix0..=ix1 {
                let (cx, cy) = (
                    self.off_x + ix * self.pitch_x,
                    self.off_y + iy * self.pitch_y,
                );
                if !self.clears_rail(cy) {
                    continue;
                }
                let landings = [
                    Rect::centered(cx, cy, long, short),
                    Rect::centered(cx, cy, short, long),
                ];
                if landings.iter().any(|l| Self::covered(*l, &own)) {
                    out.push(Access {
                        ix: ix as u32,
                        iy: iy as u32,
                        direct: false,
                        patch: None,
                        dx: 0,
                        dy: 0,
                        cost: 0.0,
                    });
                } else if let Some(patch) = landings
                    .iter()
                    .find(|l| self.patch_fits(l, &own, inst, pin))
                {
                    out.push(Access {
                        ix: ix as u32,
                        iy: iy as u32,
                        direct: false,
                        patch: Some(*patch),
                        dx: 0,
                        dy: 0,
                        cost: 0.5,
                    });
                } else {
                    // A cut shifted off the track, by as little as possible, that the pin
                    // metal contains.
                    // The answer depends only on the pin metal as seen from the node, which
                    // repeats for every instance of the cell in the same orientation.
                    let key: Vec<Rect> = own
                        .iter()
                        .map(|r| Rect::new(r.x0 - cx, r.y0 - cy, r.x1 - cx, r.y1 - cy))
                        .collect();
                    let cached = self.shift_cache.borrow().get(&key).copied();
                    let shift = match cached {
                        Some(shift) => shift,
                        None => {
                            let shift = self.shifts.iter().copied().find(|&(dx, dy)| {
                                self.clears_rail(cy + dy)
                                    && [
                                        Rect::centered(dx, dy, long, short),
                                        Rect::centered(dx, dy, short, long),
                                    ]
                                    .iter()
                                    .any(|l| Self::covered(*l, &key))
                            });
                            self.shift_cache.borrow_mut().insert(key, shift);
                            shift
                        }
                    };
                    if let Some((dx, dy)) = shift.filter(|&(_, dy)| self.clears_rail(cy + dy)) {
                        out.push(Access {
                            ix: ix as u32,
                            iy: iy as u32,
                            direct: false,
                            patch: None,
                            dx,
                            dy,
                            cost: 0.25,
                        });
                    } else if self.rails.is_some()
                        && let Some((dx, dy, patch)) = self.shifts.iter().find_map(|&(dx, dy)| {
                            let (x, y) = (cx + dx, cy + dy);
                            if !self.clears_rail(y) {
                                return None;
                            }
                            [
                                Rect::centered(x, y, long, short),
                                Rect::centered(x, y, short, long),
                            ]
                            .into_iter()
                            .find(|r| r.overlaps(&bbox) && self.patch_fits(r, &own, inst, pin))
                            .map(|r| (dx, dy, r))
                        })
                    {
                        // Extend the pin at an off-grid cut where a centred
                        // landing does not fit.
                        out.push(Access {
                            ix: ix as u32,
                            iy: iy as u32,
                            direct: false,
                            patch: Some(patch),
                            dx,
                            dy,
                            cost: 0.75,
                        });
                    }
                }
            }
        }
        out
    }

    /// Where a pin that no node reaches can be reached between two neighbouring tracks of
    /// the layer above: the left node `(ix, iy)` (the right one is `(ix + 1, iy)`) and the
    /// centre of a cut half-way between the two tracks on the row of the nodes, enclosed by
    /// the pin's own metal. The caller takes both nodes for the net and joins them with a
    /// bar of the layer above over the cut.
    pub fn bridges(&self, inst: u32, pin: u32) -> Vec<(u32, u32, rustsram_tech::Point)> {
        let (start, end) = self.ranges[inst as usize];
        let own: Vec<Rect> = self.metal[start as usize..end as usize]
            .iter()
            .filter(|m| m.pin == pin)
            .map(|m| m.rect)
            .collect();
        let Some(bbox) = own.iter().copied().reduce(|a, b| a.union(&b)) else {
            return Vec::new();
        };
        let centred = self.bridge_points(&own, bbox, self.coarse_x);
        if self.coarse_x || !self.slide_landings || !centred.is_empty() {
            centred
        } else {
            self.bridge_points(&own, bbox, true)
        }
    }

    fn bridge_points(&self, own: &[Rect], bbox: Rect, flexible: bool) -> Vec<(u32, u32, Point)> {
        let long = self.half_cut + self.endcap;
        let short = self.half_cut + self.enclosure;
        let half = self.pitch_x / 2;
        let offset = if flexible { 0 } else { half };
        let ix0 = (bbox.x0 - self.off_x - offset)
            .div_euclid(self.pitch_x)
            .max(0);
        let ix1 = (bbox.x1 - self.off_x - offset).div_euclid(self.pitch_x);
        let slide = if flexible { self.pitch_y / 2 } else { 0 };
        let iy0 = (bbox.y0 - self.off_y - slide)
            .div_euclid(self.pitch_y)
            .max(0);
        let iy1 = (bbox.y1 - self.off_y + slide).div_euclid(self.pitch_y);
        let mut out = Vec::new();
        for iy in iy0..=iy1 {
            for ix in ix0..=ix1 {
                let (cx, cy) = (
                    self.off_x + ix * self.pitch_x + half,
                    self.off_y + iy * self.pitch_y,
                );
                if !self.clears_rail(cy) {
                    continue;
                }
                if flexible {
                    // The pin can sit anywhere between the two tracks. Keep a cut
                    // inside the original pin and within half a row of the bridge.
                    let at = own
                        .iter()
                        .flat_map(|r| {
                            [(long, short), (short, long)].into_iter().filter_map(
                                move |(hx, hy)| {
                                    let x0 = (r.x0 + hx).max(cx - half);
                                    let x1 = (r.x1 - hx).min(cx + half);
                                    let y0 = (r.y0 + hy).max(cy - slide);
                                    let y1 = (r.y1 - hy).min(cy + slide);
                                    if x0 > x1 || y0 > y1 {
                                        return None;
                                    }
                                    let x = cx.clamp(x0, x1);
                                    let y = cy.clamp(y0, y1);
                                    self.clears_rail(y).then_some((x, y))
                                },
                            )
                        })
                        .min_by_key(|&(x, y)| ((y - cy).abs(), (x - cx).abs(), x, y));
                    if let Some((x, y)) = at {
                        out.push((ix as u32, iy as u32, Point::new(x, y)));
                    }
                } else {
                    let landings = [
                        Rect::centered(cx, cy, long, short),
                        Rect::centered(cx, cy, short, long),
                    ];
                    if landings.iter().any(|l| Self::covered(*l, own)) {
                        out.push((ix as u32, iy as u32, Point::new(cx, cy)));
                    }
                }
            }
        }
        out
    }

    /// Offsets of a cut from its node that the layer above allows, nearest first, without
    /// the centred position.
    fn shift_list(&self) -> Vec<(Dbu, Dbu)> {
        let (up, down, ny) = (
            self.max_shift.0 / self.step,
            self.max_shift.1 / self.step,
            self.max_slide / self.step,
        );
        let mut all: Vec<(Dbu, Dbu)> =
            Vec::with_capacity(((up + down + 1) * (2 * ny + 1)) as usize);
        for i in -down..=up {
            for j in -ny..=ny {
                if (i, j) != (0, 0) {
                    all.push((i * self.step, j * self.step));
                }
            }
        }
        all.sort_by_key(|&(dx, dy)| (dx.abs() + dy.abs(), dx, dy));
        all
    }

    /// Pin-layer rectangles of the given pin of an instance.
    pub fn pin_metal(&self, inst: u32, pin: u32) -> Vec<Rect> {
        let (start, end) = self.ranges[inst as usize];
        self.metal[start as usize..end as usize]
            .iter()
            .filter(|m| m.pin == pin)
            .map(|m| m.rect)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coverage_needs_the_whole_target() {
        let t = Rect::new(0, 0, 290, 210);
        assert!(PinLayerIndex::covered(t, &[Rect::new(-10, -10, 300, 220)]));
        assert!(PinLayerIndex::covered(
            t,
            &[Rect::new(0, 0, 150, 210), Rect::new(150, 0, 290, 210)]
        ));
        assert!(!PinLayerIndex::covered(
            t,
            &[Rect::new(0, 0, 150, 210), Rect::new(160, 0, 290, 210)]
        ));
        assert!(!PinLayerIndex::covered(t, &[]));
    }
}
