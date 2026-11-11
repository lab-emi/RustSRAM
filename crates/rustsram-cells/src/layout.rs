// SPDX-License-Identifier: Apache-2.0
//! A hierarchical layout: cells with shapes, labels and placements of other cells.
//!
//! Cells are stored in one arena and referenced by [`CellId`]; a placement never owns its
//! target. Coordinates are integer database units.

use std::collections::BTreeMap;

use rustsram_tech::{Dbu, GdsLayer, Point, Rect, Trans};

/// Index of a cell in a [`Library`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CellId(pub u32);

/// Geometry of one shape.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Geometry {
    /// An axis-parallel rectangle.
    Rect(Rect),
    /// A closed polygon; the last point connects to the first.
    Polygon(Vec<Point>),
    /// A centre-line path of the given width and GDS path type.
    Path {
        /// Centre line.
        points: Vec<Point>,
        /// Width.
        width: Dbu,
        /// GDS path type (0 flush, 1 round, 2 extended by half the width).
        pathtype: u8,
    },
}

/// A shape on a layer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shape {
    /// Layer and datatype.
    pub layer: GdsLayer,
    /// Geometry.
    pub geometry: Geometry,
}

/// A text label.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Label {
    /// Layer and text type.
    pub layer: GdsLayer,
    /// Text.
    pub text: String,
    /// Anchor.
    pub at: Point,
}

/// A regular array of placements: `cols × rows` copies displaced by multiples of two vectors.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Array {
    /// Number of columns.
    pub cols: u32,
    /// Number of rows.
    pub rows: u32,
    /// Displacement from one column to the next.
    pub col_step: Point,
    /// Displacement from one row to the next.
    pub row_step: Point,
}

/// A placement of a cell.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Inst {
    /// Placed cell.
    pub cell: CellId,
    /// Orientation and position of the first copy.
    pub trans: Trans,
    /// Repetition, if the placement is an array.
    pub array: Option<Array>,
}

/// A layout cell.
#[derive(Clone, Debug, Default)]
pub struct Cell {
    /// Name, unique in the library.
    pub name: String,
    /// Shapes.
    pub shapes: Vec<Shape>,
    /// Labels.
    pub labels: Vec<Label>,
    /// Placements of other cells.
    pub insts: Vec<Inst>,
}

impl Cell {
    /// An empty cell.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            ..Default::default()
        }
    }

    /// Adds a rectangle.
    pub fn rect(&mut self, layer: GdsLayer, r: Rect) {
        self.shapes.push(Shape {
            layer,
            geometry: Geometry::Rect(r),
        });
    }

    /// Adds a label.
    pub fn label(&mut self, layer: GdsLayer, text: impl Into<String>, at: Point) {
        self.labels.push(Label {
            layer,
            text: text.into(),
            at,
        });
    }

    /// Adds a single placement.
    pub fn place(&mut self, cell: CellId, trans: Trans) {
        self.insts.push(Inst {
            cell,
            trans,
            array: None,
        });
    }
}

/// A set of cells that reference each other.
#[derive(Clone, Debug, Default)]
pub struct Library {
    /// Library name written to GDS.
    pub name: String,
    cells: Vec<Cell>,
    by_name: BTreeMap<String, CellId>,
}

impl Library {
    /// An empty library.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            cells: Vec::new(),
            by_name: BTreeMap::new(),
        }
    }

    /// Adds a cell; a cell of the same name is replaced and keeps its id.
    pub fn add(&mut self, cell: Cell) -> CellId {
        if let Some(&id) = self.by_name.get(&cell.name) {
            self.cells[id.0 as usize] = cell;
            return id;
        }
        let id = CellId(self.cells.len() as u32);
        self.by_name.insert(cell.name.clone(), id);
        self.cells.push(cell);
        id
    }

    /// The id of the named cell.
    pub fn id(&self, name: &str) -> Option<CellId> {
        self.by_name.get(name).copied()
    }

    /// The cell with the given id.
    pub fn cell(&self, id: CellId) -> &Cell {
        &self.cells[id.0 as usize]
    }

    /// The cell with the given id, mutably.
    pub fn cell_mut(&mut self, id: CellId) -> &mut Cell {
        &mut self.cells[id.0 as usize]
    }

    /// The named cell.
    pub fn get(&self, name: &str) -> Option<&Cell> {
        self.id(name).map(|id| self.cell(id))
    }

    /// Number of cells.
    pub fn len(&self) -> usize {
        self.cells.len()
    }

    /// Whether the library has no cells.
    pub fn is_empty(&self) -> bool {
        self.cells.is_empty()
    }

    /// All cells with their ids, in insertion order.
    pub fn iter(&self) -> impl Iterator<Item = (CellId, &Cell)> {
        self.cells
            .iter()
            .enumerate()
            .map(|(i, c)| (CellId(i as u32), c))
    }

    /// Cell ids ordered so that every cell comes after the cells it places.
    ///
    /// Returns `None` if the hierarchy has a cycle. Iterative, `O(cells + placements)`.
    pub fn children_first(&self) -> Option<Vec<CellId>> {
        let n = self.cells.len();
        let mut state = vec![0u8; n]; // 0 new, 1 open, 2 done
        let mut order = Vec::with_capacity(n);
        for root in 0..n {
            if state[root] != 0 {
                continue;
            }
            let mut stack: Vec<(usize, usize)> = vec![(root, 0)];
            state[root] = 1;
            while let Some(&mut (cell, ref mut next)) = stack.last_mut() {
                if let Some(inst) = self.cells[cell].insts.get(*next) {
                    *next += 1;
                    let child = inst.cell.0 as usize;
                    match state[child] {
                        0 => {
                            state[child] = 1;
                            stack.push((child, 0));
                        }
                        1 => return None,
                        _ => {}
                    }
                } else {
                    state[cell] = 2;
                    order.push(CellId(cell as u32));
                    stack.pop();
                }
            }
        }
        Some(order)
    }

    /// Copies the named cell and everything below it from `source`, keeping names.
    /// Cells that already exist here under the same name are reused, not overwritten.
    pub fn import(&mut self, source: &Library, name: &str) -> Option<CellId> {
        let root = source.id(name)?;
        let order = source.children_first()?;
        let mut needed = vec![false; source.len()];
        needed[root.0 as usize] = true;
        for id in order.iter().rev() {
            if needed[id.0 as usize] {
                for inst in &source.cell(*id).insts {
                    needed[inst.cell.0 as usize] = true;
                }
            }
        }
        let mut map: BTreeMap<CellId, CellId> = BTreeMap::new();
        for id in order {
            if !needed[id.0 as usize] {
                continue;
            }
            let src = source.cell(id);
            if let Some(existing) = self.id(&src.name) {
                map.insert(id, existing);
                continue;
            }
            let mut copy = src.clone();
            for inst in &mut copy.insts {
                inst.cell = map[&inst.cell];
            }
            map.insert(id, self.add(copy));
        }
        map.get(&root).copied()
    }

    /// Bounding box of everything in a cell, placements included. `None` for an empty cell.
    /// `depth_budget` bounds the recursion.
    pub fn bbox(&self, id: CellId, depth_budget: u32) -> Option<Rect> {
        if depth_budget == 0 {
            return None;
        }
        let cell = self.cell(id);
        let mut acc: Option<Rect> = None;
        let mut add = |r: Rect| acc = Some(acc.map_or(r, |a| a.union(&r)));
        for shape in &cell.shapes {
            if let Some(r) = shape.bbox() {
                add(r);
            }
        }
        for inst in &cell.insts {
            let Some(child) = self.bbox(inst.cell, depth_budget - 1) else {
                continue;
            };
            let first = inst.trans.rect(&child);
            add(first);
            if let Some(a) = inst.array {
                let dx = a.col_step.x * (a.cols as Dbu - 1) + a.row_step.x * (a.rows as Dbu - 1);
                let dy = a.col_step.y * (a.cols as Dbu - 1) + a.row_step.y * (a.rows as Dbu - 1);
                add(first.shifted(dx, dy));
                add(first.shifted(
                    a.col_step.x * (a.cols as Dbu - 1),
                    a.col_step.y * (a.cols as Dbu - 1),
                ));
                add(first.shifted(
                    a.row_step.x * (a.rows as Dbu - 1),
                    a.row_step.y * (a.rows as Dbu - 1),
                ));
            }
        }
        acc
    }

    /// The rectangles of one layer of a cell, in the cell's own coordinates, with everything
    /// below flattened. Polygons are cut into rectangles; paths become their outline boxes
    /// per segment. Fails with the cell name when a shape is not rectilinear or when more
    /// than `max_rects` rectangles would be produced.
    pub fn flat_rects(
        &self,
        id: CellId,
        layer: GdsLayer,
        max_rects: usize,
    ) -> Result<Vec<Rect>, String> {
        let mut out = Vec::new();
        self.flat_rects_into(id, layer, &Trans::default(), max_rects, 32, &mut out)?;
        Ok(out)
    }

    fn flat_rects_into(
        &self,
        id: CellId,
        layer: GdsLayer,
        trans: &Trans,
        max_rects: usize,
        depth: u32,
        out: &mut Vec<Rect>,
    ) -> Result<(), String> {
        let cell = self.cell(id);
        if depth == 0 {
            return Err(format!(
                "hierarchy below {} is deeper than 32 levels",
                cell.name
            ));
        }
        for shape in cell.shapes.iter().filter(|s| s.layer == layer) {
            let rects = shape
                .rects()
                .ok_or_else(|| format!("non-rectilinear shape in cell {}", cell.name))?;
            for r in rects {
                out.push(trans.rect(&r));
            }
            if out.len() > max_rects {
                return Err(format!(
                    "more than {max_rects} rectangles below {}",
                    cell.name
                ));
            }
        }
        for inst in &cell.insts {
            let (cols, rows, cs, rs) = match inst.array {
                Some(a) => (a.cols, a.rows, a.col_step, a.row_step),
                None => (1, 1, Point::new(0, 0), Point::new(0, 0)),
            };
            for c in 0..cols as Dbu {
                for r in 0..rows as Dbu {
                    let mut t = inst.trans;
                    t.dx += cs.x * c + rs.x * r;
                    t.dy += cs.y * c + rs.y * r;
                    self.flat_rects_into(
                        inst.cell,
                        layer,
                        &trans.then(&t),
                        max_rects,
                        depth - 1,
                        out,
                    )?;
                }
            }
        }
        Ok(())
    }
}

impl Shape {
    /// Bounding box.
    pub fn bbox(&self) -> Option<Rect> {
        match &self.geometry {
            Geometry::Rect(r) => Some(*r),
            Geometry::Polygon(pts) => bbox_of(pts),
            Geometry::Path { points, width, .. } => bbox_of(points).map(|b| b.grown(width / 2)),
        }
    }

    /// The shape as non-overlapping rectangles; `None` if it is not rectilinear.
    pub fn rects(&self) -> Option<Vec<Rect>> {
        match &self.geometry {
            Geometry::Rect(r) => Some(vec![*r]),
            Geometry::Polygon(pts) => rustsram_tech::geom::rectilinear_to_rects(pts),
            Geometry::Path {
                points,
                width,
                pathtype,
            } => {
                let half = width / 2;
                let ext = if *pathtype == 2 { half } else { 0 };
                let mut out = Vec::new();
                for w in points.windows(2) {
                    let (a, b) = (w[0], w[1]);
                    if a.x == b.x {
                        out.push(Rect::new(
                            a.x - half,
                            a.y.min(b.y) - ext,
                            a.x + half,
                            a.y.max(b.y) + ext,
                        ));
                    } else if a.y == b.y {
                        out.push(Rect::new(
                            a.x.min(b.x) - ext,
                            a.y - half,
                            a.x.max(b.x) + ext,
                            a.y + half,
                        ));
                    } else {
                        return None;
                    }
                }
                Some(out)
            }
        }
    }
}

fn bbox_of(pts: &[Point]) -> Option<Rect> {
    let first = pts.first()?;
    let mut r = Rect {
        x0: first.x,
        y0: first.y,
        x1: first.x,
        y1: first.y,
    };
    for p in pts {
        r.x0 = r.x0.min(p.x);
        r.y0 = r.y0.min(p.y);
        r.x1 = r.x1.max(p.x);
        r.y1 = r.y1.max(p.y);
    }
    Some(r)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustsram_tech::Orient;

    #[test]
    fn children_first_orders_and_detects_cycles() {
        let mut lib = Library::new("t");
        let leaf = lib.add(Cell::new("leaf"));
        let mut mid = Cell::new("mid");
        mid.place(leaf, Trans::default());
        let mid = lib.add(mid);
        let mut top = Cell::new("top");
        top.place(mid, Trans::default());
        let top = lib.add(top);
        assert_eq!(lib.children_first().unwrap(), vec![leaf, mid, top]);
        lib.cell_mut(leaf).place(top, Trans::default());
        assert!(lib.children_first().is_none());
    }

    #[test]
    fn flat_rects_follow_placements() {
        let mut lib = Library::new("t");
        let mut leaf = Cell::new("leaf");
        leaf.rect(GdsLayer(8, 0), Rect::new(0, 0, 10, 20));
        let leaf = lib.add(leaf);
        let mut top = Cell::new("top");
        top.place(leaf, Trans::new(Orient::FS, 100, 50));
        top.insts.push(Inst {
            cell: leaf,
            trans: Trans::shift(0, 0),
            array: Some(Array {
                cols: 2,
                rows: 1,
                col_step: Point::new(30, 0),
                row_step: Point::new(0, 0),
            }),
        });
        let top = lib.add(top);
        let mut rects = lib.flat_rects(top, GdsLayer(8, 0), 100).unwrap();
        rects.sort();
        assert_eq!(
            rects,
            vec![
                Rect::new(0, 0, 10, 20),
                Rect::new(30, 0, 40, 20),
                Rect::new(100, 30, 110, 50)
            ]
        );
        assert_eq!(lib.bbox(top, 8).unwrap(), Rect::new(0, 0, 110, 50));
        assert!(lib.flat_rects(top, GdsLayer(8, 0), 2).is_err());
    }
}
