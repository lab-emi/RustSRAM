// SPDX-License-Identifier: Apache-2.0
//! The logic of a single-port SRAM: an array of the PDK's bitcells with a periphery of
//! standard cells.
//!
//! One access runs like this. All inputs are captured in flip-flops at the rising edge of
//! `CLK`, and one more flip-flop, `go`, is set if the memory is enabled. `go` ends the
//! precharge of the bitlines at once; after a delay that covers the address decoder it
//! raises the selected word line. Every cell of the row then pulls one of its two bitlines
//! low.
//!
//! * In a read, two NOR gates on the bitlines of the selected column report which side
//!   fell, and a set-reset latch per bit keeps the answer. The same two signals say that
//!   the bit is done.
//! * In a write, tri-state drivers hold the bitlines of the selected column at the data for
//!   the bits the mask allows; the sensing gates are off, so the output keeps its value.
//!
//! The access ends itself. Two reference columns at the far end of the word lines, the
//! replica of the slowest bitline, report when they have been read; when they and, in a
//! read, every data bit are done, `go` is reset: the word line falls and the precharge
//! starts again. No delay element sets the length of an access.
//!
//! Precharge and write share one tri-state inverter per bitline; a guard delay keeps the
//! two uses apart. Writing starts with the word line. Cells are named by role;
//! the technology description binds each role to a library cell and describes the kit.

use rustsram_spec::{MemorySpec, Ports, Product, WriteMask};
use rustsram_tech::Tech;

use crate::GenError;
use crate::netlist::{Block, BlockKind, Design, NetId, PinHint, PortDir, PortKind, Zone};
use crate::regfile::{Builder, Fan};

/// An SRAM as logic plus the organisation of its array.
#[derive(Clone, Debug)]
pub struct Sram {
    /// The netlist: standard cells and the array block.
    pub design: Design,
    /// Word lines.
    pub rows: u32,
    /// Data columns.
    pub columns: u32,
    /// Reference columns after the data columns.
    pub reference_columns: u32,
    /// Columns per data bit.
    pub mux: u32,
    /// Data bits.
    pub width: u32,
}

impl Sram {
    /// Name of the array cell.
    pub fn array_cell(&self) -> String {
        format!("{}_array", self.design.name)
    }

    /// All columns of the array.
    pub fn array_columns(&self) -> u32 {
        self.columns + self.reference_columns
    }
}

/// Tunable choices of the generator.
#[derive(Clone, Copy, Debug)]
pub struct SramOptions {
    /// Delay cells between `go` and the word-line enable: they cover the address decoder.
    pub decode_delay_cells: u32,
    /// Delay cells between "done" and the reset of `go`: margin for the write.
    pub done_delay_cells: u32,
    /// Delay cells of the precharge guard: the time by which the bitline drivers are
    /// switched off before their inputs change to write data, and by which the inputs
    /// return to the precharge value before the drivers are switched on again.
    pub precharge_guard_cells: u32,
}

impl Default for SramOptions {
    fn default() -> Self {
        Self {
            decode_delay_cells: 1,
            done_delay_cells: 0,
            precharge_guard_cells: 1,
        }
    }
}

/// Sinks a leaf buffer of a distribution tree is sized for.
const LEAF_SINKS: usize = 24;
/// Load one inverter of the largest size drives on a word line, in farads.
const WORDLINE_PER_DRIVER_F: f64 = 200e-15;

/// A signal distributed to the bit slices: one fan per cluster of adjacent bits.
struct Spread {
    fans: Vec<Fan>,
    bits_per_cluster: u32,
}

impl Spread {
    fn take(&mut self, bit: u32) -> NetId {
        let i = ((bit / self.bits_per_cluster) as usize).min(self.fans.len() - 1);
        self.fans[i].take()
    }
}

impl Builder<'_> {
    /// Distributes `src` to `sinks_per_bit` sinks in each of `slices` bit slices.
    fn spread(
        &mut self,
        name: &str,
        src: NetId,
        slices: u32,
        sinks_per_bit: usize,
    ) -> Result<Spread, GenError> {
        let bits_per_cluster = (LEAF_SINKS / sinks_per_bit.max(1)).clamp(1, 16) as u32;
        let mut groups = Vec::new();
        let mut first = 0;
        while first < slices {
            let bits = bits_per_cluster.min(slices - first);
            groups.push((Zone::Column { bit: first }, bits as usize * sinks_per_bit));
            first += bits;
        }
        Ok(Spread {
            fans: self.tree(name, src, &groups, false)?,
            bits_per_cluster,
        })
    }

    /// OR of 1 to 16 inputs. Returns the output and whether it is active low.
    fn or_reduce(
        &mut self,
        zone: Zone,
        name: &str,
        inputs: &[NetId],
    ) -> Result<(NetId, bool), GenError> {
        match inputs.len() {
            0 => Err(GenError::Internal("or of no inputs".into())),
            1 => Ok((inputs[0], false)),
            2..=4 => Ok((self.nor(zone, name, inputs)?, true)),
            5..=16 => {
                let mut partial = Vec::new();
                for (i, chunk) in inputs.chunks(4).enumerate() {
                    partial.push(self.nor(zone, &format!("{name}_p{i}"), chunk)?);
                }
                Ok((self.nand(zone, name, &partial)?, false))
            }
            n => Err(GenError::Internal(format!("or of {n} inputs"))),
        }
    }

    /// "Every input is true" over any number of inputs of one polarity, as a tree of
    /// four-input gates. `zones[i]` is where input `i` comes from; the first level sits
    /// there, the rest in `top`. Returns the output and whether it is active low.
    fn all_true(
        &mut self,
        top: Zone,
        name: &str,
        inputs: &[(NetId, Zone)],
        mut active_low: bool,
    ) -> Result<(NetId, bool), GenError> {
        let mut level: Vec<(NetId, Zone)> = inputs.to_vec();
        let mut depth = 0;
        while level.len() > 1 {
            let mut next = Vec::new();
            for (i, chunk) in level.chunks(4).enumerate() {
                let nets: Vec<NetId> = chunk.iter().map(|c| c.0).collect();
                let zone = if depth == 0 { chunk[0].1 } else { top };
                let gate = format!("{name}_l{depth}_{i}");
                // Active-low inputs: all true when all are low, a NOR. Otherwise a NAND.
                let out = if active_low {
                    self.nor(zone, &gate, &nets)?
                } else {
                    self.nand(zone, &gate, &nets)?
                };
                next.push((out, zone));
            }
            active_low = !active_low;
            level = next;
            depth += 1;
        }
        Ok((level[0].0, active_low))
    }

    /// One-hot decode of `addr` in groups of up to three bits; lines are active high.
    /// `enable_b`, when given, is an active-low enable folded into group 0. `uses[g]` is the
    /// number of sinks of every line of group `g`.
    fn decode_groups(
        &mut self,
        zone: Zone,
        tag: &str,
        addr: &[NetId],
        enable_b: Option<NetId>,
        uses: &[usize],
    ) -> Result<Vec<Vec<Fan>>, GenError> {
        let mut bar = Vec::with_capacity(addr.len());
        for (i, a) in addr.iter().enumerate() {
            bar.push(self.inv(zone, &format!("{tag}_ab{i}"), *a)?);
        }
        let sizes = group_sizes(addr.len());
        // The literals feed every line of their group; the enable every line of group 0.
        let mut true_fans = Vec::new();
        let mut bar_fans = Vec::new();
        let mut first = 0;
        for size in &sizes {
            for j in 0..*size {
                let sinks = 1usize << (size - 1);
                true_fans.push(self.fan(
                    zone,
                    &format!("{tag}_at{}", first + j),
                    addr[first + j],
                    sinks,
                    false,
                )?);
                bar_fans.push(self.fan(
                    zone,
                    &format!("{tag}_af{}", first + j),
                    bar[first + j],
                    sinks,
                    false,
                )?);
            }
            first += size;
        }
        let mut enable = match enable_b {
            Some(net) => Some(self.fan(
                zone,
                &format!("{tag}_en"),
                net,
                1usize << sizes.first().copied().unwrap_or(0),
                false,
            )?),
            None => None,
        };
        let mut groups = Vec::new();
        let mut first = 0;
        for (g, size) in sizes.iter().enumerate() {
            let mut lines = Vec::new();
            for v in 0..(1usize << size) {
                // A NOR of the complements of the wanted literals is their AND.
                let mut ins: Vec<NetId> = (0..*size)
                    .map(|j| {
                        if (v >> j) & 1 == 1 {
                            bar_fans[first + j].take()
                        } else {
                            true_fans[first + j].take()
                        }
                    })
                    .collect();
                if g == 0 {
                    if let Some(fan) = enable.as_mut() {
                        ins.push(fan.take());
                    }
                }
                let name = format!("{tag}_pd{g}_{v}");
                let line = self.nor(zone, &name, &ins)?;
                lines.push(self.fan(zone, &name, line, uses[g], false)?);
            }
            groups.push(lines);
            first += size;
        }
        Ok(groups)
    }
}

/// Splits `bits` address bits into decode groups of at most three bits.
fn group_sizes(bits: usize) -> Vec<usize> {
    if bits == 0 {
        return Vec::new();
    }
    let groups = bits.div_ceil(3);
    (0..groups)
        .map(|g| bits / groups + usize::from(g < bits % groups))
        .collect()
}

/// Builds the netlist of an SRAM.
pub fn build(spec: &MemorySpec, tech: &Tech, options: SramOptions) -> Result<Sram, GenError> {
    spec.validate().map_err(|e| GenError::Spec(e.to_string()))?;
    if spec.product != Product::Sram {
        return Err(GenError::Spec(format!("{}: not an SRAM", spec.name)));
    }
    if spec.ports != Ports::Rw1 {
        return Err(GenError::Spec(format!(
            "{}: port configuration {} is not implemented for SRAM yet",
            spec.name, spec.ports
        )));
    }
    if spec.registered_read {
        return Err(GenError::Spec(format!(
            "{}: the read data of an SRAM is held by its sense latches; registered_read is not an option",
            spec.name
        )));
    }
    let kit = tech
        .bitcell_kit
        .as_ref()
        .ok_or_else(|| GenError::Tech(format!("{}: no bitcell kit is described", tech.name)))?;
    let org = spec.organisation();
    let (width, mux, rows) = (spec.width, spec.column_mux, org.rows);
    let columns = width * mux;
    let reference_columns = kit.block_columns;
    if rows % kit.block_rows != 0 {
        return Err(GenError::Spec(format!(
            "{}: {rows} rows (words / column_mux) is not a multiple of the {} rows of a bitcell block",
            spec.name, kit.block_rows
        )));
    }
    if columns % kit.block_columns != 0 {
        return Err(GenError::Spec(format!(
            "{}: {columns} columns is not a multiple of the {} columns of a bitcell block",
            spec.name, kit.block_columns
        )));
    }
    let col_bits = org.col_addr_bits as usize;
    let row_bits = org.row_addr_bits as usize;
    let masked = spec.write_mask != WriteMask::None;
    let granule = spec.write_mask.granule(width);
    let mask_groups = width / granule;
    let mut b = Builder {
        d: Design::new(&spec.name, &tech.stdcells.power, &tech.stdcells.ground),
        tech,
    };
    let corner = Zone::Corner;
    let column = |bit: u32| Zone::Column { bit };
    let slices = width + 1; // The reference columns are the slice after the last bit.

    // ---- ports -----------------------------------------------------------------------------
    let clk =
        b.d.port("CLK", PortDir::Input, PortKind::Clock, PinHint::Corner);
    let ce = spec.chip_enable.then(|| {
        b.d.port("CE", PortDir::Input, PortKind::Signal, PinHint::Corner)
    });
    let we =
        b.d.port("WE", PortDir::Input, PortKind::Signal, PinHint::Corner);
    let addr: Vec<NetId> = (0..org.addr_bits)
        .map(|i| b.d.bus_port("ADDR", i, PortDir::Input, PinHint::Corner))
        .collect();
    let din: Vec<NetId> = (0..width)
        .map(|i| b.d.bus_port("DIN", i, PortDir::Input, PinHint::Bit(i)))
        .collect();
    let mask: Vec<NetId> = if masked {
        (0..mask_groups)
            .map(|g| {
                b.d.bus_port("MASK", g, PortDir::Input, PinHint::Bit(g * granule))
            })
            .collect()
    } else {
        Vec::new()
    };
    let dout: Vec<NetId> = (0..width)
        .map(|i| b.d.bus_port("DOUT", i, PortDir::Output, PinHint::Bit(i)))
        .collect();

    // ---- clock and registers ------------------------------------------------------------------
    // Leaves: one for the control corner, one per cluster of bit slices.
    let corner_flops = org.addr_bits as usize + 2;
    let per_bit_flops = 1 + usize::from(masked && granule == 1);
    let bits_per_leaf = (LEAF_SINKS / per_bit_flops).clamp(1, 16) as u32;
    let mut groups = vec![(corner, corner_flops)];
    let mut first = 0;
    while first < width {
        let bits = bits_per_leaf.min(width - first);
        let extra = if masked && granule > 1 {
            (first..first + bits).filter(|i| i % granule == 0).count()
        } else {
            0
        };
        groups.push((column(first), bits as usize * per_bit_flops + extra));
        first += bits;
    }
    let clk_root = b.gate("buf8", "x", corner, "clk_root", &[clk])?;
    let mut clk_fans = b.tree("clk", clk_root, &groups, false)?;
    let mut clk_of = |bit: Option<u32>| -> NetId {
        match bit {
            None => clk_fans[0].take(),
            Some(bit) => clk_fans[1 + (bit / bits_per_leaf) as usize].take(),
        }
    };
    // One tie-high per clock leaf for the resets of its flip-flops.
    let mut ties: Vec<NetId> = Vec::new();
    for (i, (zone, _)) in groups.iter().enumerate() {
        let net = b.d.net(&format!("n_tie{i}"));
        b.cell("tiehi", *zone, &format!("tie{i}"), &[("y", net)])?;
        ties.push(net);
    }
    let tie_of = |bit: Option<u32>| -> NetId {
        match bit {
            None => ties[0],
            Some(bit) => ties[1 + (bit / bits_per_leaf) as usize],
        }
    };
    let mut flop = |b: &mut Builder<'_>,
                    zone: Zone,
                    name: &str,
                    d: NetId,
                    bit: Option<u32>,
                    reset: Option<NetId>|
     -> Result<NetId, GenError> {
        let q = b.d.net(&format!("n_{name}"));
        let clock = clk_of(bit);
        b.cell(
            "dff",
            zone,
            name,
            &[
                ("d", d),
                ("clk", clock),
                ("reset_n", reset.unwrap_or(tie_of(bit))),
                ("q", q),
            ],
        )?;
        Ok(q)
    };

    // ---- control --------------------------------------------------------------------------------
    // `go` is set at the clock edge and reset by the completion of the access.
    let rstb = b.d.net("n_rstb");
    let go = flop(
        &mut b,
        corner,
        "go",
        ce.unwrap_or(ties[0]),
        None,
        Some(rstb),
    )?;
    let mut delayed = go;
    for i in 0..options.decode_delay_cells.max(1) {
        delayed = b.gate("delay1", "x", corner, &format!("go_d{i}"), &[delayed])?;
    }
    // Precharge while neither is high; word lines while both are.
    let pre = b.nor(corner, "pre", &[go, delayed])?;
    let wlen_b = b.nand(corner, "wlen_b", &[go, delayed])?;
    let we_q = flop(&mut b, corner, "we_q", we, None, None)?;
    let we_qb = b.inv(corner, "we_qb", we_q)?;
    // Writing starts with the word line, not with `go`: until the delay has passed, the
    // column select lines may still show the previous address, and a write driver that
    // turned on for a moment would leave a bitline low for the word line to write from.
    let wr = b.nor(corner, "wr", &[wlen_b, we_qb])?;

    // ---- address ----------------------------------------------------------------------------------
    let mut aq = Vec::with_capacity(addr.len());
    for (i, a) in addr.iter().enumerate() {
        aq.push(flop(&mut b, corner, &format!("aq{i}"), *a, None, None)?);
    }
    let (col_addr, row_addr) = aq.split_at(col_bits);
    // Column select lines, active high, and their gated complements for the sensing gates.
    let mut csel: Vec<Spread> = Vec::new();
    let mut nrs: Vec<Spread> = Vec::new();
    let col_sizes = group_sizes(col_bits);
    if col_sizes.len() > 2 {
        return Err(GenError::Spec(format!(
            "{}: column_mux {mux} needs more than two decode groups",
            spec.name
        )));
    }
    if mux > 1 {
        // A line of the only group is a select line; with two groups a select line is the
        // AND of one line of each.
        let uses: Vec<usize> = col_sizes
            .iter()
            .map(|s| {
                if col_sizes.len() == 1 {
                    2
                } else {
                    mux as usize >> s
                }
            })
            .collect();
        let mut lines = b.decode_groups(corner, "c", col_addr, None, &uses)?;
        for k in 0..mux as usize {
            let mut picks = Vec::new();
            let mut rest = k;
            for group in lines.iter_mut() {
                let n = group.len();
                picks.push(group[rest % n].take());
                rest /= n;
            }
            let line = if picks.len() == 1 {
                picks[0]
            } else {
                b.gate("and2", "x", corner, &format!("csel{k}"), &picks)?
            };
            let read_b = b.nand(corner, &format!("nrs{k}"), &[line, we_qb])?;
            let line_root = b.gate("buf8", "x", corner, &format!("csel{k}_root"), &[line])?;
            let read_root = b.gate("buf8", "x", corner, &format!("nrs{k}_root"), &[read_b])?;
            csel.push(b.spread(&format!("csel{k}"), line_root, width, 1)?);
            nrs.push(b.spread(&format!("nrs{k}"), read_root, width, 2)?);
        }
    } else {
        // One column per bit: it is always selected; sensing is off while writing.
        let read_root = b.gate("buf8", "x", corner, "nrs0_root", &[we_q])?;
        nrs.push(b.spread("nrs0", read_root, width, 2)?);
    }

    // Row decoder: predecode with the word-line enable folded in, one NAND per row, and
    // drivers sized for the row.
    let sizes = group_sizes(row_bits);
    if sizes.len() > 4 {
        return Err(GenError::Spec(format!(
            "{}: {rows} rows need more than four decode groups",
            spec.name
        )));
    }
    let uses: Vec<usize> = sizes.iter().map(|s| rows as usize >> s).collect();
    let mut row_lines = b.decode_groups(corner, "r", row_addr, Some(wlen_b), &uses)?;
    let load = f64::from(columns + reference_columns) * kit.wordline_load_f;
    let mut word_lines = Vec::with_capacity(rows as usize);
    for r in 0..rows {
        let zone = Zone::RowPeriphery { row: r };
        let mut ins = Vec::new();
        let mut rest = r as usize;
        for group in row_lines.iter_mut() {
            let n = group.len();
            ins.push(group[rest % n].take());
            rest /= n;
        }
        let sel_b = b.nand(zone, &format!("wsel{r}"), &ins)?;
        let wl = b.d.net(&format!("n_wl{r}"));
        if load <= 30e-15 {
            b.cell("inv4", zone, &format!("wl{r}"), &[("a", sel_b), ("y", wl)])?;
        } else if load <= 80e-15 {
            b.cell("inv8", zone, &format!("wl{r}"), &[("a", sel_b), ("y", wl)])?;
        } else {
            // Three inverting stages keep the polarity and the stage effort moderate.
            let copies = (load / WORDLINE_PER_DRIVER_F).ceil().max(1.0) as usize;
            let s1 = b.inv(zone, &format!("wl{r}_a"), sel_b)?;
            let s2 = b.gate(
                if copies > 1 { "inv8" } else { "inv4" },
                "y",
                zone,
                &format!("wl{r}_b"),
                &[s1],
            )?;
            for c in 0..copies {
                b.cell(
                    "inv16",
                    zone,
                    &format!("wl{r}_c{c}"),
                    &[("a", s2), ("y", wl)],
                )?;
            }
        }
        word_lines.push(wl);
    }

    // ---- signals spread over the bit slices -----------------------------------------------------
    // One tri-state inverter per bitline precharges and writes: its input is low to
    // precharge and carries the data to write. The two uses must not meet, or every column
    // would drive the data for a moment. So the drivers precharge only while `pre` and its
    // delayed copy are both high, and their inputs are held low while either is: the
    // drivers switch off before the data arrives and on again after it has gone.
    let mut pre_late = pre;
    for i in 0..options.precharge_guard_cells.max(1) {
        pre_late = b.gate("delay1", "x", corner, &format!("pre_d{i}"), &[pre_late])?;
    }
    let hold_b = b.nor(corner, "hold_b", &[pre, pre_late])?;
    let hold_root = b.gate("inv8", "y", corner, "hold_root", &[hold_b])?;
    let mut hold_s = b.spread("hold", hold_root, width, 2)?;
    let drive_b = b.nand(corner, "drive_b", &[pre, pre_late])?;
    let pre_root = b.gate("inv8", "y", corner, "pre_root", &[drive_b])?;
    let mut pre_s = b.spread("pre", pre_root, slices, mux as usize)?;
    let wr_root = b.gate("buf8", "x", corner, "wr_root", &[wr])?;
    // With a mask, one gate per mask group takes the signal; without, every column does.
    let mut wr_s = b.spread("wr", wr_root, width, if masked { 1 } else { mux as usize })?;

    // ---- bit slices ---------------------------------------------------------------------------------
    let mut bit_lines: Vec<(NetId, NetId)> =
        Vec::with_capacity((columns + reference_columns) as usize);
    let mut done: Vec<(NetId, Zone)> = Vec::with_capacity(width as usize);
    let mut done_low = false;
    let mut group_write: Option<Fan> = None;
    for bit in 0..width {
        let zone = column(bit);
        // Write data and mask.
        let dq = flop(
            &mut b,
            zone,
            &format!("dq{bit}"),
            din[bit as usize],
            Some(bit),
            None,
        )?;
        let p1 = hold_s.take(bit);
        let p2 = hold_s.take(bit);
        let at = b.nor(zone, &format!("at{bit}"), &[p1, dq])?;
        let ac = b.d.net(&format!("n_ac{bit}"));
        b.cell(
            "nor2b",
            zone,
            &format!("ac{bit}"),
            &[("a", p2), ("b_n", dq), ("y", ac)],
        )?;
        let mut at_f = b.fan(zone, &format!("at{bit}"), at, mux as usize, false)?;
        let mut ac_f = b.fan(zone, &format!("ac{bit}"), ac, mux as usize, false)?;
        if masked && bit % granule == 0 {
            let g = bit / granule;
            let mq = flop(
                &mut b,
                zone,
                &format!("mq{g}"),
                mask[g as usize],
                Some(bit),
                None,
            )?;
            let w = wr_s.take(bit);
            let net = b.gate("and2", "x", zone, &format!("wr{g}"), &[w, mq])?;
            group_write = Some(b.fan(
                zone,
                &format!("wr{g}"),
                net,
                (granule * mux) as usize,
                false,
            )?);
        }
        // The write enable of each column of the bit.
        let mut write: Vec<NetId> = Vec::with_capacity(mux as usize);
        for _ in 0..mux {
            write.push(match group_write.as_mut() {
                Some(fan) => fan.take(),
                None => wr_s.take(bit),
            });
        }
        let mut set_true = Vec::new();
        let mut set_comp = Vec::new();
        for k in 0..mux {
            let c = bit * mux + k;
            let blt = b.d.net(&format!("n_blt{c}"));
            let blc = b.d.net(&format!("n_blc{c}"));
            bit_lines.push((blt, blc));
            let w = write[k as usize];
            let p = pre_s.take(bit);
            let te = if mux > 1 {
                let s = csel[k as usize].take(bit);
                let out = b.d.net(&format!("n_te{c}"));
                b.cell(
                    "aoi21",
                    zone,
                    &format!("te{c}"),
                    &[("a1", w), ("a2", s), ("b1", p), ("y", out)],
                )?;
                out
            } else {
                b.nor(zone, &format!("te{c}"), &[w, p])?
            };
            b.cell(
                "einv",
                zone,
                &format!("dt{c}"),
                &[("a", at_f.take()), ("enable_n", te), ("z", blt)],
            )?;
            b.cell(
                "einv",
                zone,
                &format!("dc{c}"),
                &[("a", ac_f.take()), ("enable_n", te), ("z", blc)],
            )?;
            let r1 = nrs[if mux > 1 { k as usize } else { 0 }].take(bit);
            let r2 = nrs[if mux > 1 { k as usize } else { 0 }].take(bit);
            set_true.push(b.nor(zone, &format!("st{c}"), &[blt, r1])?);
            set_comp.push(b.nor(zone, &format!("sc{c}"), &[blc, r2])?);
        }
        // The true bitline falls when the cell holds 0, the complement when it holds 1.
        let (zero, low) = b.or_reduce(zone, &format!("rz{bit}"), &set_true)?;
        let (one, _) = b.or_reduce(zone, &format!("ro{bit}"), &set_comp)?;
        let q = b.d.net(&format!("n_q{bit}"));
        let qn = b.d.net(&format!("n_qn{bit}"));
        let nand2 = |b: &mut Builder<'_>, name: String, x: NetId, y: NetId, out: NetId| {
            b.cell("nand2", zone, &name, &[("a", x), ("b", y), ("y", out)])
        };
        let nor2 = |b: &mut Builder<'_>, name: String, x: NetId, y: NetId, out: NetId| {
            b.cell("nor2", zone, &name, &[("a", x), ("b", y), ("y", out)])
        };
        if low {
            nand2(&mut b, format!("q{bit}"), one, qn, q)?;
            nand2(&mut b, format!("qn{bit}"), zero, q, qn)?;
            done.push((b.nand(zone, &format!("done{bit}"), &[zero, one])?, zone));
        } else {
            nor2(&mut b, format!("q{bit}"), zero, qn, q)?;
            nor2(&mut b, format!("qn{bit}"), one, q, qn)?;
            done.push((b.nor(zone, &format!("done{bit}"), &[zero, one])?, zone));
        }
        done_low = !low;
        b.cell(
            "buf",
            zone,
            &format!("out{bit}"),
            &[("a", q), ("x", dout[bit as usize])],
        )?;
    }

    // ---- reference columns ------------------------------------------------------------------------
    let ref_zone = column(width);
    let low = b.d.net("n_ref_lo");
    b.cell("tielo", ref_zone, "ref_lo", &[("y", low)])?;
    let p = pre_s.take(width);
    let ref_te = b.inv(ref_zone, "ref_te", p)?;
    let mut ref_done = Vec::new();
    for k in 0..reference_columns {
        let c = columns + k;
        let blt = b.d.net(&format!("n_blt{c}"));
        let blc = b.d.net(&format!("n_blc{c}"));
        bit_lines.push((blt, blc));
        b.cell(
            "einv",
            ref_zone,
            &format!("dt{c}"),
            &[("a", low), ("enable_n", ref_te), ("z", blt)],
        )?;
        b.cell(
            "einv",
            ref_zone,
            &format!("dc{c}"),
            &[("a", low), ("enable_n", ref_te), ("z", blc)],
        )?;
        ref_done.push((
            b.nand(ref_zone, &format!("rdone{k}"), &[blt, blc])?,
            ref_zone,
        ));
    }
    let (refs, refs_low) = b.all_true(ref_zone, "refdone", &ref_done, false)?;
    let refs_b = if refs_low {
        refs
    } else {
        b.inv(ref_zone, "refdone_b", refs)?
    };

    // ---- completion -----------------------------------------------------------------------------------
    // A read is done when every bit is; a write when the reference columns are.
    let (all, all_low) = b.all_true(corner, "alldone", &done, done_low)?;
    let read_pending = if all_low {
        // NOT (writing OR all done), with "all done" active low.
        let out = b.d.net("n_pending");
        b.cell(
            "nor2b",
            corner,
            "pending",
            &[("a", we_q), ("b_n", all), ("y", out)],
        )?;
        out
    } else {
        b.nor(corner, "pending", &[we_q, all])?
    };
    let mut finished = b.nor(corner, "finished", &[refs_b, read_pending])?;
    for i in 0..options.done_delay_cells {
        finished = b.gate(
            "delay1",
            "x",
            corner,
            &format!("finished_d{i}"),
            &[finished],
        )?;
    }
    b.cell("inv", corner, "rstb", &[("a", finished), ("y", rstb)])?;

    // ---- the array ------------------------------------------------------------------------------------
    let mut pins: Vec<(String, NetId)> = Vec::new();
    for (c, (blt, blc)) in bit_lines.iter().enumerate() {
        pins.push((format!("BLT_{c}"), *blt));
        pins.push((format!("BLC_{c}"), *blc));
    }
    for (r, wl) in word_lines.iter().enumerate() {
        pins.push((format!("WL_{r}"), *wl));
    }
    pins.push((tech.stdcells.power.clone(), b.d.vdd));
    pins.push((tech.stdcells.ground.clone(), b.d.vss));
    let mut sram = Sram {
        design: b.d,
        rows,
        columns,
        reference_columns,
        mux,
        width,
    };
    let cell = sram.array_cell();
    sram.design.blocks.push(Block {
        name: "u_array".into(),
        cell,
        kind: BlockKind::BitcellArray {
            rows,
            columns,
            reference_columns,
        },
        pins,
    });
    Ok(sram)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn address_bits_are_split_into_groups_of_at_most_three() {
        assert_eq!(group_sizes(0), Vec::<usize>::new());
        assert_eq!(group_sizes(1), [1]);
        assert_eq!(group_sizes(3), [3]);
        assert_eq!(group_sizes(4), [2, 2]);
        assert_eq!(group_sizes(5), [3, 2]);
        assert_eq!(group_sizes(9), [3, 3, 3]);
        assert_eq!(group_sizes(10), [3, 3, 2, 2]);
    }
}
