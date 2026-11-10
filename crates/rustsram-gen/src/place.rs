// SPDX-License-Identifier: Apache-2.0
//! Structured placement of a register file: every instance goes to the row and column its
//! zone names, cells of one zone are packed left to right, and every gap is closed with
//! filler cells so that wells and rails are continuous.
//!
//! Rows alternate between `N` and `FS` so that neighbours share a supply rail. The macro
//! outline adds a margin of whole routing tracks around the rows; the bottom margin holds
//! the pins.

use std::collections::BTreeMap;

use rustsram_cells::LeafLibrary;
use rustsram_tech::{Dbu, Orient, Tech};

use crate::GenError;
use crate::netlist::{Design, Loc, Zone};
use crate::regfile::{PlanColumn, Regfile};

/// The floorplan of a placed macro. Lengths in database units; sites and rows count from
/// the lower-left corner of the row area.
#[derive(Clone, Debug)]
pub struct Floorplan {
    /// Outline width.
    pub width: Dbu,
    /// Outline height.
    pub height: Dbu,
    /// x of site 0.
    pub origin_x: Dbu,
    /// y of the bottom of row 0.
    pub origin_y: Dbu,
    /// Sites per row.
    pub sites: u32,
    /// Rows, bottom periphery included.
    pub rows: u32,
    /// Rows of the bottom periphery.
    pub bottom_rows: u32,
    /// First site and width in sites of each plan column.
    pub columns: Vec<(PlanColumn, u32, u32)>,
    /// First site and width in sites of the bottom zone of each bit.
    pub bit_zones: Vec<(u32, u32)>,
    /// Number of filler instances added.
    pub fillers: usize,
}

impl Floorplan {
    /// Orientation of a row.
    pub fn row_orient(row: u32) -> Orient {
        if row % 2 == 0 { Orient::N } else { Orient::FS }
    }

    /// Whether the rail at the bottom of `row` (0..=rows) is the ground rail.
    pub fn rail_is_ground(row: u32) -> bool {
        row % 2 == 0
    }
}

/// Tracks of margin around the row area: `(left/right in vertical tracks, bottom, top)`.
const MARGIN_X_TRACKS: Dbu = 1;
const MARGIN_BOTTOM_TRACKS: Dbu = 3;
const MARGIN_TOP_TRACKS: Dbu = 1;
/// Most rows the registers and drivers below the array may take.
const MAX_BOTTOM_ROWS: u32 = 64;
/// Largest vertical displacement of a read-tree cell from its preferred row.
const STRIP_DISPLACEMENT: u32 = 3;

struct Widths<'a> {
    cells: &'a LeafLibrary,
    site: Dbu,
    cache: BTreeMap<String, u32>,
}

impl Widths<'_> {
    fn of(&mut self, cell: &str) -> Result<u32, GenError> {
        if let Some(&w) = self.cache.get(cell) {
            return Ok(w);
        }
        let leaf = self.cells.get(cell).map_err(|e| GenError::Cells(e.to_string()))?;
        if leaf.width % self.site != 0 {
            return Err(GenError::Cells(format!("{cell}: width {} is not a multiple of the site", leaf.width)));
        }
        let w = (leaf.width / self.site) as u32;
        self.cache.insert(cell.to_string(), w);
        Ok(w)
    }
}

/// Assigns each strip cell a row near its preferred one such that no row holds more than
/// `capacity` sites. Returns the rows, or `None` when a cell would move too far.
fn pack_strip(cells: &[(u32, u32)], rows: u32, capacity: u32) -> Option<Vec<u32>> {
    let mut used = vec![0u32; rows as usize];
    let mut out = Vec::with_capacity(cells.len());
    for &(preferred, width) in cells {
        let mut placed = None;
        for d in 0..=STRIP_DISPLACEMENT {
            for candidate in [preferred.checked_add(d), preferred.checked_sub(d)].into_iter().flatten() {
                if candidate < rows && used[candidate as usize] + width <= capacity {
                    placed = Some(candidate);
                    break;
                }
            }
            if placed.is_some() {
                break;
            }
        }
        let row = placed?;
        used[row as usize] += width;
        out.push(row);
    }
    Some(out)
}

/// Places the cells below the array: `cells` are `(first site of the cell's own column,
/// width)` in column order. Each cell goes to the row where it lands closest to its column
/// (rows fill left to right); returns `(row, site)` per cell, or `None` if a cell would end
/// beyond `width`.
fn pack_bottom(cells: &[(u32, u32)], width: u32, rows: u32) -> Option<Vec<(u32, u32)>> {
    let mut frontier = vec![0u32; rows as usize];
    let mut out = Vec::with_capacity(cells.len());
    for &(start, w) in cells {
        let mut best: Option<(u32, u32, u32)> = None; // (displacement, row, site)
        for (row, &f) in frontier.iter().enumerate() {
            let at = f.max(start);
            if at + w <= width && best.is_none_or(|b| at - start < b.0) {
                best = Some((at - start, row as u32, at));
            }
        }
        // A cell that fits nowhere to the right of its column may still fit to the left.
        if best.is_none() {
            for (row, &f) in frontier.iter().enumerate() {
                if f + w <= width && best.is_none_or(|b| start - f < b.0) {
                    best = Some((start.saturating_sub(f), row as u32, f));
                }
            }
        }
        let (_, row, at) = best?;
        frontier[row as usize] = at + w;
        out.push((row, at));
    }
    Some(out)
}

/// Packs cells of the given widths into shelves of `width` sites, in order. Returns the
/// shelf of each cell, or `None` if more than `shelves` are needed.
fn pack_shelves(widths: &[u32], width: u32, shelves: u32) -> Option<Vec<u32>> {
    let mut out = Vec::with_capacity(widths.len());
    let (mut shelf, mut used) = (0u32, 0u32);
    for &w in widths {
        if w > width {
            return None;
        }
        if used + w > width {
            shelf += 1;
            used = 0;
        }
        if shelf >= shelves {
            return None;
        }
        used += w;
        out.push(shelf);
    }
    Some(out)
}

/// Places every instance of a register file and adds the fillers.
pub fn place(rf: &mut Regfile, tech: &Tech, cells: &LeafLibrary) -> Result<Floorplan, GenError> {
    let site = tech.stdcells.site_width;
    let row_h = tech.stdcells.row_height;
    if site != tech.grid.pitch_x || row_h % tech.grid.pitch_y != 0 {
        return Err(GenError::Tech("the routing grid must match the placement site and divide the row height".into()));
    }
    let mut widths = Widths { cells, site, cache: BTreeMap::new() };
    let design = &mut rf.design;
    let rows = rf.rows;

    // ---- gather the cells of each zone, in netlist order ----------------------------------
    let mut periphery: BTreeMap<u32, Vec<usize>> = BTreeMap::new();
    let mut bits: BTreeMap<(u32, u32), Vec<usize>> = BTreeMap::new();
    let mut strips: BTreeMap<u32, Vec<usize>> = BTreeMap::new();
    let mut corner: Vec<usize> = Vec::new();
    let mut column: BTreeMap<u32, Vec<usize>> = BTreeMap::new();
    for (i, inst) in design.insts.iter().enumerate() {
        match inst.zone {
            Zone::Corner => corner.push(i),
            Zone::Column { bit } => column.entry(bit).or_default().push(i),
            Zone::RowPeriphery { row } => periphery.entry(row).or_default().push(i),
            Zone::Bit { row, bit } => bits.entry((bit, row)).or_default().push(i),
            Zone::Strip { group, .. } => strips.entry(group).or_default().push(i),
        }
    }
    let mut sum = |list: &[usize], design: &Design| -> Result<u32, GenError> {
        let mut total = 0;
        for &i in list {
            total += widths.of(&design.insts[i].cell)?;
        }
        Ok(total)
    };

    // ---- column widths of the array ---------------------------------------------------------
    let mut periphery_w = 0;
    for list in periphery.values() {
        periphery_w = periphery_w.max(sum(list, design)?);
    }
    let mut bit_w: BTreeMap<u32, u32> = BTreeMap::new();
    for ((bit, _), list) in &bits {
        let w = sum(list, design)?;
        let e = bit_w.entry(*bit).or_insert(0);
        *e = (*e).max(w);
    }
    // Strip rows: the narrowest strip in which every tree cell stays near its inputs.
    let mut strip_w: BTreeMap<u32, u32> = BTreeMap::new();
    let mut strip_row: BTreeMap<usize, u32> = BTreeMap::new();
    for (group, list) in &strips {
        let mut order: Vec<usize> = list.clone();
        let preferred = |i: usize| match design.insts[i].zone {
            Zone::Strip { row, .. } => row,
            _ => 0,
        };
        order.sort_by_key(|&i| (preferred(i), i));
        let mut items = Vec::with_capacity(order.len());
        let mut widest = 0;
        for &i in &order {
            let w = sum(&[i], design)?;
            widest = widest.max(w);
            items.push((preferred(i), w));
        }
        let total: u32 = items.iter().map(|c| c.1).sum();
        let mut capacity = widest.max(total.div_ceil(rows));
        let assignment = loop {
            if let Some(a) = pack_strip(&items, rows, capacity) {
                break a;
            }
            capacity += 1;
            if capacity > total.max(widest) {
                return Err(GenError::Place(format!("read-tree strip {group} cannot be packed")));
            }
        };
        strip_w.insert(*group, capacity);
        for (&i, row) in order.iter().zip(assignment) {
            strip_row.insert(i, row);
        }
    }

    // ---- positions of the array columns, relative to the first of them ---------------------
    if rf.columns.first() != Some(&PlanColumn::Periphery) || rf.columns.iter().skip(1).any(|c| *c == PlanColumn::Periphery) {
        return Err(GenError::Internal("the floorplan must start with its one periphery column".into()));
    }
    let mut rel: Vec<(PlanColumn, u32, u32)> = Vec::with_capacity(rf.columns.len());
    let mut array_w = 0u32;
    for col in rf.columns.iter().skip(1) {
        let w = match col {
            PlanColumn::Bit(bit) => bit_w.get(bit).copied().unwrap_or(0),
            PlanColumn::Strip(group) => strip_w.get(group).copied().unwrap_or(0),
            PlanColumn::Periphery => 0,
        };
        rel.push((*col, array_w, w));
        array_w += w;
    }
    // The bottom zone of a bit starts under its storage column and spans a strip directly to
    // its right as well.
    let mut bit_zone: BTreeMap<u32, (u32, u32)> = BTreeMap::new();
    for (i, &(col, x, w)) in rel.iter().enumerate() {
        if let PlanColumn::Bit(bit) = col {
            let extra = match rel.get(i + 1) {
                Some(&(PlanColumn::Strip(_), _, sw)) => sw,
                _ => 0,
            };
            bit_zone.insert(bit, (x, w + extra));
        }
    }

    // ---- bottom periphery: how many rows, and how wide the corner must be -------------------
    let mut bottom_cells: Vec<(usize, u32, u32)> = Vec::new(); // (instance, zone start, width)
    for (bit, list) in &column {
        let start = bit_zone.get(bit).map(|z| z.0).ok_or_else(|| GenError::Internal(format!("no storage column for bit {bit}")))?;
        for &i in list {
            bottom_cells.push((i, start, sum(&[i], design)?));
        }
    }
    let bottom_items: Vec<(u32, u32)> = bottom_cells.iter().map(|c| (c.1, c.2)).collect();
    let mut corner_widths = Vec::with_capacity(corner.len());
    for &i in &corner {
        corner_widths.push(sum(&[i], design)?);
    }
    let corner_total: u32 = corner_widths.iter().sum();
    let mut best: Option<(u64, u32, u32)> = None; // (area in site-rows, bottom rows, periphery width)
    for bottom in 1..=MAX_BOTTOM_ROWS {
        if pack_bottom(&bottom_items, array_w, bottom).is_none() {
            continue;
        }
        let mut w = periphery_w.max(corner_total.div_ceil(bottom)).max(*corner_widths.iter().max().unwrap_or(&0));
        while pack_shelves(&corner_widths, w, bottom).is_none() {
            w += 1;
        }
        let area = (w + array_w) as u64 * (rows + bottom) as u64;
        if best.is_none_or(|b| area < b.0) {
            best = Some((area, bottom, w));
        }
        if corner_total.div_ceil(bottom) <= periphery_w {
            break; // more rows cannot narrow the corner any further
        }
    }
    let Some((_, bottom_rows, periphery_w)) = best else {
        return Err(GenError::Place(format!("the registers and drivers below the array do not fit in {MAX_BOTTOM_ROWS} rows")));
    };

    // ---- x of every plan column -------------------------------------------------------------
    let mut columns = vec![(PlanColumn::Periphery, 0, periphery_w)];
    let mut bit_x: BTreeMap<u32, u32> = BTreeMap::new();
    let mut strip_x: BTreeMap<u32, u32> = BTreeMap::new();
    for &(col, x, w) in &rel {
        match col {
            PlanColumn::Bit(bit) => {
                bit_x.insert(bit, periphery_w + x);
            }
            PlanColumn::Strip(group) => {
                strip_x.insert(group, periphery_w + x);
            }
            PlanColumn::Periphery => {}
        }
        columns.push((col, periphery_w + x, w));
    }
    let sites = periphery_w + array_w;
    let total_rows = bottom_rows + rows;

    // ---- positions --------------------------------------------------------------------------
    let origin_x = MARGIN_X_TRACKS * tech.grid.pitch_x;
    let origin_y = MARGIN_BOTTOM_TRACKS * tech.grid.pitch_y;
    // occupied[row] = list of (first site, width) of placed cells.
    let mut occupied: Vec<Vec<(u32, u32)>> = vec![Vec::new(); total_rows as usize];
    let mut put = |design: &mut Design, i: usize, row: u32, site_x: u32, w: u32| {
        design.insts[i].loc = Some(Loc {
            x: origin_x + site_x as Dbu * site,
            y: origin_y + row as Dbu * row_h,
            orient: Floorplan::row_orient(row),
        });
        occupied[row as usize].push((site_x, w));
    };
    // The bottom periphery fills from the top row down, so registers sit next to the array.
    let shelf_row = |shelf: u32| bottom_rows - 1 - shelf;
    let shelves = pack_shelves(&corner_widths, periphery_w, bottom_rows).expect("checked above");
    let mut cursor: BTreeMap<u32, u32> = BTreeMap::new();
    for ((&i, &w), shelf) in corner.iter().zip(&corner_widths).zip(shelves) {
        let c = cursor.entry(shelf).or_insert(0);
        put(design, i, shelf_row(shelf), *c, w);
        *c += w;
    }
    let packed = pack_bottom(&bottom_items, array_w, bottom_rows).expect("checked above");
    for (&(i, _, w), (shelf, x)) in bottom_cells.iter().zip(packed) {
        put(design, i, shelf_row(shelf), periphery_w + x, w);
    }
    let bit_zones: Vec<(u32, u32)> = bit_zone.values().map(|&(x, w)| (periphery_w + x, w)).collect();
    for (row, list) in &periphery {
        // Pack against the array: the gates that drive the row sit next to it.
        let total = sum(list, design)?;
        let mut c = periphery_w - total;
        for &i in list {
            let w = sum(&[i], design)?;
            put(design, i, bottom_rows + row, c, w);
            c += w;
        }
    }
    for ((bit, row), list) in &bits {
        let mut c = bit_x[bit];
        for &i in list {
            let w = sum(&[i], design)?;
            put(design, i, bottom_rows + row, c, w);
            c += w;
        }
    }
    let mut strip_cursor: BTreeMap<(u32, u32), u32> = BTreeMap::new();
    for (group, list) in &strips {
        for &i in list {
            let row = strip_row[&i];
            let w = sum(&[i], design)?;
            let c = strip_cursor.entry((*group, row)).or_insert(0);
            put(design, i, bottom_rows + row, strip_x[group] + *c, w);
            *c += w;
        }
    }

    // ---- fillers ----------------------------------------------------------------------------
    let mut fillers = 0usize;
    for row in 0..total_rows {
        let mut cells_in_row = std::mem::take(&mut occupied[row as usize]);
        cells_in_row.sort_unstable();
        let mut gaps = Vec::new();
        let mut at = 0u32;
        for (start, w) in cells_in_row {
            if start < at {
                return Err(GenError::Internal(format!("cells overlap in row {row} at site {start}")));
            }
            if start > at {
                gaps.push((at, start - at));
            }
            at = start + w;
        }
        if at > sites {
            return Err(GenError::Internal(format!("row {row} is {at} sites wide, the floorplan {sites}")));
        }
        if at < sites {
            gaps.push((at, sites - at));
        }
        for (mut start, mut left) in gaps {
            while left > 0 {
                let Some((w, cell)) = tech.stdcells.fillers.iter().find(|(w, _)| *w <= left) else {
                    return Err(GenError::Tech("no filler cell of one site".into()));
                };
                let id = design.insts.len();
                design.inst(format!("fill_{row}_{start}"), cell, Zone::Corner, Vec::new());
                design.insts[id].loc = Some(Loc {
                    x: origin_x + start as Dbu * site,
                    y: origin_y + row as Dbu * row_h,
                    orient: Floorplan::row_orient(row),
                });
                fillers += 1;
                start += w;
                left -= w;
            }
        }
    }

    Ok(Floorplan {
        width: 2 * origin_x + sites as Dbu * site,
        height: origin_y + total_rows as Dbu * row_h + MARGIN_TOP_TRACKS * tech.grid.pitch_y,
        origin_x,
        origin_y,
        sites,
        rows: total_rows,
        bottom_rows,
        columns,
        bit_zones,
        fillers,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shelves_keep_order_and_respect_width() {
        assert_eq!(pack_shelves(&[3, 3, 3, 2], 6, 2), Some(vec![0, 0, 1, 1]));
        assert_eq!(pack_shelves(&[3, 3, 3, 2, 2], 6, 2), None);
        assert_eq!(pack_shelves(&[7], 6, 4), None);
    }

    #[test]
    fn bottom_cells_stay_near_their_columns() {
        // Two columns of 10 sites, each with a cell of 12 and one of 4. One row of 20 sites
        // is too short. With two rows the second wide cell cannot start under its own column
        // (it would end at site 22), so it moves left, behind the narrow cell of column 0.
        let cells = [(0, 12), (0, 4), (10, 12), (10, 4)];
        assert!(pack_bottom(&cells, 20, 1).is_none());
        let at = pack_bottom(&cells, 20, 2).unwrap();
        assert_eq!(at, vec![(0, 0), (1, 0), (1, 4), (0, 12)]);
    }

    #[test]
    fn strip_cells_move_to_the_nearest_free_row() {
        // Three cells of 6 sites all prefer row 1; one fits per row.
        let rows = pack_strip(&[(1, 6), (1, 6), (1, 6)], 4, 6).unwrap();
        assert_eq!(rows, vec![1, 2, 0]);
        assert!(pack_strip(&[(0, 6); 9], 2, 6).is_none());
    }
}
