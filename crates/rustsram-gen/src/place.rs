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
use rustsram_tech::{ArrayGeometry, Dbu, Orient, Point, Tech};

use crate::GenError;
use crate::netlist::{Design, Loc, Zone};
use crate::regfile::{PlanColumn, Regfile};
use crate::sram::Sram;

/// Where the bitcell array of an SRAM sits in the macro.
#[derive(Clone, Debug)]
pub struct ArrayPlace {
    /// Position of the origin of the array (of its first block).
    pub origin: Point,
    /// The connections of the array, from its origin.
    pub geometry: ArrayGeometry,
}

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
    /// Sites of the rows above the bottom periphery. A register file fills them all; in an
    /// SRAM they hold the row periphery and the array stands to their right.
    pub upper_sites: u32,
    /// The bitcell array of an SRAM.
    pub array: Option<ArrayPlace>,
}

impl Floorplan {
    /// Orientation of a row.
    pub fn row_orient(row: u32) -> Orient {
        if row.is_multiple_of(2) {
            Orient::N
        } else {
            Orient::FS
        }
    }

    /// Whether the rail at the bottom of `row` (0..=rows) is the ground rail.
    pub fn rail_is_ground(row: u32) -> bool {
        row.is_multiple_of(2)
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
        let leaf = self
            .cells
            .get(cell)
            .map_err(|e| GenError::Cells(e.to_string()))?;
        if leaf.width % self.site != 0 {
            return Err(GenError::Cells(format!(
                "{cell}: width {} is not a multiple of the site",
                leaf.width
            )));
        }
        let w = (leaf.width / self.site) as u32;
        self.cache.insert(cell.to_string(), w);
        Ok(w)
    }
}

/// Assigns each cell a row near its preferred one such that no row holds more than
/// `capacity` sites. Returns the rows, or `None` when a cell would move too far.
fn pack_rows(cells: &[(u32, u32)], rows: u32, capacity: u32) -> Option<Vec<u32>> {
    let mut used = vec![0u32; rows as usize];
    let mut out = Vec::with_capacity(cells.len());
    for &(preferred, width) in cells {
        let mut placed = None;
        for d in 0..=STRIP_DISPLACEMENT {
            for candidate in [preferred.checked_add(d), preferred.checked_sub(d)]
                .into_iter()
                .flatten()
            {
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
/// width)` in column order. Rows fill evenly from the left, each cell going to the row
/// with the most room, so the rows end up dense; then every cell moves right towards its
/// own column as far as the cells after it allow. Returns `(row, site)` per cell, or
/// `None` if a cell would end beyond `width`.
fn pack_bottom(cells: &[(u32, u32)], width: u32, rows: u32) -> Option<Vec<(u32, u32)>> {
    let mut frontier = vec![0u32; rows as usize];
    let mut by_row: Vec<Vec<usize>> = vec![Vec::new(); rows as usize];
    let mut out = Vec::with_capacity(cells.len());
    for (i, &(_, w)) in cells.iter().enumerate() {
        let (row, &at) = frontier
            .iter()
            .enumerate()
            .min_by_key(|(row, f)| (**f, *row))?;
        if at + w > width {
            return None;
        }
        frontier[row] = at + w;
        by_row[row].push(i);
        out.push((row as u32, at));
    }
    for list in &by_row {
        let mut limit = width;
        for &i in list.iter().rev() {
            let (start, w) = cells[i];
            let at = out[i].1.max(start).min(limit - w);
            out[i].1 = at;
            limit = at;
        }
    }
    Some(out)
}

/// Places every instance of a register file and adds the fillers.
pub fn place(rf: &mut Regfile, tech: &Tech, cells: &LeafLibrary) -> Result<Floorplan, GenError> {
    let site = tech.stdcells.site_width;
    let row_h = tech.stdcells.row_height;
    if site != tech.grid.pitch_x || row_h % tech.grid.pitch_y != 0 {
        return Err(GenError::Tech(
            "the routing grid must match the placement site and divide the row height".into(),
        ));
    }
    let mut widths = Widths {
        cells,
        site,
        cache: BTreeMap::new(),
    };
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
    // The periphery is as wide as its average row plus what it takes to keep every cell
    // within a few rows of the one it serves.
    let mut periphery_items: Vec<(usize, u32, u32)> = Vec::new(); // (instance, preferred row, width)
    for (row, list) in &periphery {
        for &i in list {
            periphery_items.push((i, *row, sum(&[i], design)?));
        }
    }
    let periphery_total: u32 = periphery_items.iter().map(|c| c.2).sum();
    let mut periphery_w = periphery_items
        .iter()
        .map(|c| c.2)
        .max()
        .unwrap_or(0)
        .max(periphery_total.div_ceil(rows.max(1)));
    let wanted: Vec<(u32, u32)> = periphery_items.iter().map(|c| (c.1, c.2)).collect();
    let periphery_rows = loop {
        if let Some(a) = pack_rows(&wanted, rows, periphery_w) {
            break a;
        }
        periphery_w += 1;
        if periphery_w > periphery_total {
            return Err(GenError::Place("the row periphery cannot be packed".into()));
        }
    };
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
            if let Some(a) = pack_rows(&items, rows, capacity) {
                break a;
            }
            capacity += 1;
            if capacity > total.max(widest) {
                return Err(GenError::Place(format!(
                    "read-tree strip {group} cannot be packed"
                )));
            }
        };
        strip_w.insert(*group, capacity);
        for (&i, row) in order.iter().zip(assignment) {
            strip_row.insert(i, row);
        }
    }

    // ---- positions of the array columns, relative to the first of them ---------------------
    if rf.columns.first() != Some(&PlanColumn::Periphery)
        || rf
            .columns
            .iter()
            .skip(1)
            .any(|c| *c == PlanColumn::Periphery)
    {
        return Err(GenError::Internal(
            "the floorplan must start with its one periphery column".into(),
        ));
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

    // ---- the rows below the array -------------------------------------------------------------
    // Control logic and the registers and drivers of the bits share these rows over the full
    // width. Control cells want to sit at the left, the cells of a bit under its column.
    let sites = periphery_w + array_w;
    let mut bottom_cells: Vec<(usize, u32, u32)> = Vec::new(); // (instance, wanted first site, width)
    for &i in &corner {
        bottom_cells.push((i, 0, sum(&[i], design)?));
    }
    for (bit, list) in &column {
        let start = bit_zone
            .get(bit)
            .map(|z| z.0)
            .ok_or_else(|| GenError::Internal(format!("no storage column for bit {bit}")))?;
        for &i in list {
            bottom_cells.push((i, periphery_w + start, sum(&[i], design)?));
        }
    }
    let bottom_items: Vec<(u32, u32)> = bottom_cells.iter().map(|c| (c.1, c.2)).collect();
    let Some(bottom_rows) =
        (1..=MAX_BOTTOM_ROWS).find(|r| pack_bottom(&bottom_items, sites, *r).is_some())
    else {
        return Err(GenError::Place(format!(
            "the logic below the array does not fit in {MAX_BOTTOM_ROWS} rows"
        )));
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
    // The rows below the array fill from the top down, so registers sit next to the array.
    let packed = pack_bottom(&bottom_items, sites, bottom_rows).expect("checked above");
    for (&(i, _, w), (shelf, x)) in bottom_cells.iter().zip(packed) {
        put(design, i, bottom_rows - 1 - shelf, x, w);
    }
    let bit_zones: Vec<(u32, u32)> = bit_zone
        .values()
        .map(|&(x, w)| (periphery_w + x, w))
        .collect();
    // Pack the periphery against the array: the gates that drive a row sit next to it.
    let mut used = vec![0u32; rows as usize];
    for (&(_, _, w), &row) in periphery_items.iter().zip(&periphery_rows) {
        used[row as usize] += w;
    }
    let mut cursor: Vec<u32> = used.iter().map(|u| periphery_w - u).collect();
    for (&(i, _, w), &row) in periphery_items.iter().zip(&periphery_rows) {
        put(design, i, bottom_rows + row, cursor[row as usize], w);
        cursor[row as usize] += w;
    }
    for ((bit, row), list) in &bits {
        // Read gates come last in a bit; they belong next to the strip that collects them.
        let mirrored = rf
            .right_of_strip
            .get(*bit as usize)
            .copied()
            .unwrap_or(false);
        let mut order: Vec<usize> = list.clone();
        if mirrored {
            order.reverse();
        }
        let mut c = bit_x[bit];
        for i in order {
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

    let fillers = fill_rows(design, tech, &mut occupied, |_| sites, origin_x, origin_y)?;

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
        upper_sites: sites,
        array: None,
    })
}

/// Closes every gap of every row with filler cells. `occupied[row]` lists the placed cells
/// as `(first site, width)`; `row_sites(row)` is the width of the row in sites. Returns the
/// number of fillers added.
fn fill_rows(
    design: &mut Design,
    tech: &Tech,
    occupied: &mut [Vec<(u32, u32)>],
    row_sites: impl Fn(u32) -> u32,
    origin_x: Dbu,
    origin_y: Dbu,
) -> Result<usize, GenError> {
    let site = tech.stdcells.site_width;
    let row_h = tech.stdcells.row_height;
    let mut fillers = 0usize;
    for row in 0..occupied.len() as u32 {
        let sites = row_sites(row);
        let mut cells_in_row = std::mem::take(&mut occupied[row as usize]);
        cells_in_row.sort_unstable();
        let mut gaps = Vec::new();
        let mut at = 0u32;
        for (start, w) in cells_in_row {
            if start < at {
                return Err(GenError::Internal(format!(
                    "cells overlap in row {row} at site {start}"
                )));
            }
            if start > at {
                gaps.push((at, start - at));
            }
            at = start + w;
        }
        if at > sites {
            return Err(GenError::Internal(format!(
                "row {row} is {at} sites wide, the floorplan {sites}"
            )));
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
                design.inst(
                    format!("fill_{row}_{start}"),
                    cell,
                    Zone::Corner,
                    Vec::new(),
                );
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
    Ok(fillers)
}

/// Sites between the row periphery and the outline of the array: room for the wells to
/// keep their distance and for the word lines to move onto the routing grid.
const ARRAY_GAP_SITES: u32 = 5;
/// Horizontal tracks between the column periphery and the outline of the array: room for
/// the bitlines to move onto the routing grid.
const ARRAY_GAP_TRACKS: Dbu = 6;
/// Sites right of the array outline.
const ARRAY_RIGHT_SITES: u32 = 2;

/// Places every instance of an SRAM and adds the fillers.
///
/// The array stands in the upper right. The column periphery fills rows below it over the
/// whole width, each bit under its columns, with the control logic at the left; the row
/// periphery fills rows left of the array, each word-line driver near its row.
pub fn place_sram(
    sram: &mut Sram,
    tech: &Tech,
    cells: &LeafLibrary,
) -> Result<Floorplan, GenError> {
    let site = tech.stdcells.site_width;
    let row_h = tech.stdcells.row_height;
    if site != tech.grid.pitch_x || row_h % tech.grid.pitch_y != 0 {
        return Err(GenError::Tech(
            "the routing grid must match the placement site and divide the row height".into(),
        ));
    }
    let kit = tech
        .bitcell_kit
        .as_ref()
        .ok_or_else(|| GenError::Tech(format!("{}: no bitcell kit is described", tech.name)))?;
    let geometry = kit
        .geometry(sram.rows, sram.array_columns())
        .map_err(|e| GenError::Tech(e.to_string()))?;
    let outline = geometry.outline;
    let mut widths = Widths {
        cells,
        site,
        cache: BTreeMap::new(),
    };
    let design = &mut sram.design;

    // ---- the cells of each zone, in netlist order ---------------------------------------------
    let mut corner: Vec<usize> = Vec::new();
    let mut column: BTreeMap<u32, Vec<usize>> = BTreeMap::new();
    let mut periphery: BTreeMap<u32, Vec<usize>> = BTreeMap::new();
    for (i, inst) in design.insts.iter().enumerate() {
        match inst.zone {
            Zone::Corner => corner.push(i),
            Zone::Column { bit } => column.entry(bit).or_default().push(i),
            Zone::RowPeriphery { row } => periphery.entry(row).or_default().push(i),
            Zone::Bit { .. } | Zone::Strip { .. } => {
                return Err(GenError::Internal(format!(
                    "{}: a storage zone in an SRAM",
                    inst.name
                )));
            }
        }
    }

    // ---- the rows left of the array -------------------------------------------------------------
    let gap_y = ARRAY_GAP_TRACKS * tech.grid.pitch_y;
    let upper_rows = ((gap_y + outline.height() + row_h - 1) / row_h) as u32;
    let mut periphery_items: Vec<(usize, u32, u32)> = Vec::new(); // (instance, preferred row, width)
    for (row, list) in &periphery {
        let y = gap_y - outline.y0
            + *geometry.wordlines.get(*row as usize).ok_or_else(|| {
                GenError::Internal(format!(
                    "row periphery of row {row}, which the array does not have"
                ))
            })?;
        let preferred = ((y / row_h) as u32).min(upper_rows - 1);
        for &i in list {
            periphery_items.push((i, preferred, widths.of(&design.insts[i].cell)?));
        }
    }
    let periphery_total: u32 = periphery_items.iter().map(|c| c.2).sum();
    let mut periphery_w = periphery_items
        .iter()
        .map(|c| c.2)
        .max()
        .unwrap_or(0)
        .max(periphery_total.div_ceil(upper_rows))
        .max(4);
    let wanted: Vec<(u32, u32)> = periphery_items.iter().map(|c| (c.1, c.2)).collect();
    let periphery_rows = loop {
        if let Some(a) = pack_rows(&wanted, upper_rows, periphery_w) {
            break a;
        }
        periphery_w += 1;
        if periphery_w > periphery_total {
            return Err(GenError::Place("the row periphery cannot be packed".into()));
        }
    };

    // ---- x of the array and of the bit zones ----------------------------------------------------
    let origin_x = MARGIN_X_TRACKS * tech.grid.pitch_x;
    let origin_y = MARGIN_BOTTOM_TRACKS * tech.grid.pitch_y;
    let array_x = origin_x + (periphery_w + ARRAY_GAP_SITES) as Dbu * site - outline.x0;
    let array_sites = ((outline.width() + site - 1) / site) as u32 + ARRAY_RIGHT_SITES;
    let sites = periphery_w + ARRAY_GAP_SITES + array_sites;
    let half_column = kit.block_pitch[0] / (2 * kit.block_columns as Dbu);
    let zone_of = |first: u32, count: u32| -> (u32, u32) {
        let lines = geometry.bitlines[first as usize..(first + count) as usize]
            .iter()
            .flatten();
        let x0 = lines.clone().min().copied().unwrap_or(0) - half_column / 2;
        let x1 = lines.max().copied().unwrap_or(0) + half_column / 2;
        let start = ((array_x + x0 - origin_x) / site).max(0) as u32;
        (start.min(sites - 1), (((x1 - x0) / site) as u32).max(1))
    };
    let mut bit_zones: Vec<(u32, u32)> = (0..sram.width)
        .map(|bit| zone_of(bit * sram.mux, sram.mux))
        .collect();
    bit_zones.push(zone_of(sram.columns, sram.reference_columns));

    // ---- the rows below the array -----------------------------------------------------------------
    let mut bottom_cells: Vec<(usize, u32, u32)> = Vec::new(); // (instance, wanted first site, width)
    for &i in &corner {
        bottom_cells.push((i, 0, widths.of(&design.insts[i].cell)?));
    }
    for (bit, list) in &column {
        let start = bit_zones
            .get(*bit as usize)
            .map(|z| z.0)
            .ok_or_else(|| GenError::Internal(format!("no columns for bit {bit}")))?;
        for &i in list {
            bottom_cells.push((i, start, widths.of(&design.insts[i].cell)?));
        }
    }
    let bottom_items: Vec<(u32, u32)> = bottom_cells.iter().map(|c| (c.1, c.2)).collect();
    let Some(bottom_rows) =
        (1..=MAX_BOTTOM_ROWS).find(|r| pack_bottom(&bottom_items, sites, *r).is_some())
    else {
        return Err(GenError::Place(format!(
            "the logic below the array does not fit in {MAX_BOTTOM_ROWS} rows"
        )));
    };
    let total_rows = bottom_rows + upper_rows;

    // ---- positions -----------------------------------------------------------------------------------
    let mut occupied: Vec<Vec<(u32, u32)>> = vec![Vec::new(); total_rows as usize];
    let mut put = |design: &mut Design, i: usize, row: u32, site_x: u32, w: u32| {
        design.insts[i].loc = Some(Loc {
            x: origin_x + site_x as Dbu * site,
            y: origin_y + row as Dbu * row_h,
            orient: Floorplan::row_orient(row),
        });
        occupied[row as usize].push((site_x, w));
    };
    let packed = pack_bottom(&bottom_items, sites, bottom_rows).expect("checked above");
    for (&(i, _, w), (shelf, x)) in bottom_cells.iter().zip(packed) {
        put(design, i, bottom_rows - 1 - shelf, x, w);
    }
    // The row periphery is packed against the array: drivers next to their word lines.
    let mut used = vec![0u32; upper_rows as usize];
    for (&(_, _, w), &row) in periphery_items.iter().zip(&periphery_rows) {
        used[row as usize] += w;
    }
    let mut cursor: Vec<u32> = used.iter().map(|u| periphery_w - u).collect();
    for (&(i, _, w), &row) in periphery_items.iter().zip(&periphery_rows) {
        put(design, i, bottom_rows + row, cursor[row as usize], w);
        cursor[row as usize] += w;
    }
    let fillers = fill_rows(
        design,
        tech,
        &mut occupied,
        |row| {
            if row < bottom_rows {
                sites
            } else {
                periphery_w
            }
        },
        origin_x,
        origin_y,
    )?;

    let upper_y = origin_y + bottom_rows as Dbu * row_h;
    Ok(Floorplan {
        width: 2 * origin_x + sites as Dbu * site,
        height: origin_y + total_rows as Dbu * row_h + MARGIN_TOP_TRACKS * tech.grid.pitch_y,
        origin_x,
        origin_y,
        sites,
        rows: total_rows,
        bottom_rows,
        columns: vec![(PlanColumn::Periphery, 0, periphery_w)],
        bit_zones,
        fillers,
        upper_sites: periphery_w,
        array: Some(ArrayPlace {
            origin: Point::new(array_x, upper_y + gap_y - outline.y0),
            geometry,
        }),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bottom_cells_stay_near_their_columns() {
        // Two columns of 10 sites, each with a cell of 12 and one of 4. One row of 20 sites
        // is too short. With two rows the second wide cell follows the narrow cell of
        // column 0 and then moves right as far as the row allows: it cannot start under its
        // own column, where it would end at site 22.
        let cells = [(0, 12), (0, 4), (10, 12), (10, 4)];
        assert!(pack_bottom(&cells, 20, 1).is_none());
        let at = pack_bottom(&cells, 20, 2).unwrap();
        assert_eq!(at, vec![(0, 0), (1, 0), (1, 8), (0, 12)]);
        // Room to spare: every cell sits under its own column.
        let at = pack_bottom(&[(0, 4), (10, 4), (20, 4)], 30, 1).unwrap();
        assert_eq!(at, vec![(0, 0), (0, 10), (0, 20)]);
    }

    #[test]
    fn strip_cells_move_to_the_nearest_free_row() {
        // Three cells of 6 sites all prefer row 1; one fits per row.
        let rows = pack_rows(&[(1, 6), (1, 6), (1, 6)], 4, 6).unwrap();
        assert_eq!(rows, vec![1, 2, 0]);
        assert!(pack_rows(&[(0, 6); 9], 2, 6).is_none());
    }
}
