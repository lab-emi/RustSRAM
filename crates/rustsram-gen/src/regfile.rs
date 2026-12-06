// SPDX-License-Identifier: Apache-2.0
//! The logic of a register file built from standard cells.
//!
//! Storage is one level-sensitive latch per bit. Every write input (address, enable, data,
//! mask) is captured in flip-flops at the rising edge of `WCLK`; the latches of the selected
//! word are opened by a pulse derived from a *delayed* copy of the clock, so the pulse can
//! only start after the registered select, data and mask have settled, and it ends half a
//! cycle before they can change again. No latch gate is a function of an unregistered input.
//!
//! Reading is static logic: `stored bit AND word select`, taken for two words of adjacent
//! rows by one AND-OR-INVERT gate where the read ports pair up (one NAND per word
//! otherwise), then reduced by alternating NAND/NOR levels of up to four inputs. Unregistered read data
//! follows the read address; registered read data is captured at the rising edge of `RCLK`.
//!
//! Cells are named by role; the technology description binds each role to a library cell.

use rustsram_spec::{MemorySpec, WriteMask};
use rustsram_tech::Tech;

use crate::GenError;
use crate::netlist::{Design, NetId, PinHint, PortDir, PortKind, Zone};

/// A column of the floorplan, left to right.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlanColumn {
    /// Row decoders and write-pulse gates; the control corner below.
    Periphery,
    /// Storage of one bit; its registers and drivers below.
    Bit(u32),
    /// Read-tree cells of one bit group.
    Strip(u32),
}

/// A register file as logic plus the floorplan its zones refer to.
#[derive(Clone, Debug)]
pub struct Regfile {
    /// The netlist.
    pub design: Design,
    /// Physical storage rows.
    pub rows: u32,
    /// Floorplan columns, left to right.
    pub columns: Vec<PlanColumn>,
    /// Number of delay cells between the clock and the write pulse.
    pub delay_cells: u32,
    /// For each bit, whether its storage column lies to the right of the read-tree strip it
    /// feeds. Such a column is filled right to left, so that the read gates, which come last
    /// in every bit, end up next to the strip.
    pub right_of_strip: Vec<bool>,
}

/// Tunable choices of the generator.
#[derive(Clone, Copy, Debug)]
pub struct RegfileOptions {
    /// Delay cells between `WCLK` and the write pulse.
    pub delay_cells: u32,
    /// Adjacent bits that share one read-tree strip.
    pub strip_share: u32,
}

impl Default for RegfileOptions {
    fn default() -> Self {
        Self {
            delay_cells: 4,
            strip_share: 2,
        }
    }
}

/// Sinks one X1 gate drives without a buffer.
pub(crate) const DIRECT_FANOUT: usize = 6;
/// Sinks per copy of the largest buffer.
pub(crate) const MAX_FANOUT: usize = 48;

/// A signal as one or more separately driven copies; sinks are handed out in order so that
/// neighbouring sinks share a copy.
#[derive(Clone, Debug)]
pub(crate) struct Fan {
    pub(crate) copies: Vec<NetId>,
    pub(crate) per_copy: usize,
    pub(crate) used: usize,
}

impl Fan {
    pub(crate) fn single(net: NetId) -> Self {
        Self {
            copies: vec![net],
            per_copy: usize::MAX,
            used: 0,
        }
    }

    pub(crate) fn take(&mut self) -> NetId {
        let i = (self.used / self.per_copy).min(self.copies.len() - 1);
        self.used += 1;
        self.copies[i]
    }
}

pub(crate) struct Builder<'a> {
    pub(crate) d: Design,
    pub(crate) tech: &'a Tech,
    /// Put between `u_` or `n_` and the name of every instance and net made through the
    /// builder: the logic of one port of a memory with several is built with its own.
    pub(crate) prefix: String,
}

impl Builder<'_> {
    /// The net `n_<prefix><name>`.
    pub(crate) fn named(&mut self, name: &str) -> NetId {
        self.d.net(&format!("n_{}{name}", self.prefix))
    }

    /// Places a cell of `role` and connects its role pins.
    pub(crate) fn cell(
        &mut self,
        role: &str,
        zone: Zone,
        name: &str,
        conns: &[(&str, NetId)],
    ) -> Result<(), GenError> {
        if role == "tielo" && self.tech.stdcells.invert_tie_high {
            let [("y", out)] = conns else {
                return Err(GenError::Tech("tielo has one output pin y".into()));
            };
            let tag = format!("{name}_hi");
            let high = self.named(&tag);
            self.cell("tiehi", zone, &tag, &[("y", high)])?;
            return self.cell("inv", zone, name, &[("a", high), ("y", *out)]);
        }
        let binding = self
            .tech
            .role(role)
            .map_err(|e| GenError::Tech(e.to_string()))?;
        let mut pins = Vec::with_capacity(conns.len());
        for (role_pin, net) in conns {
            let pin = binding.pins.get(*role_pin).ok_or_else(|| {
                GenError::Tech(format!(
                    "role {role} has no pin {role_pin} in the description"
                ))
            })?;
            let pin = pin.clone();
            let net = if binding.inverted_inputs.iter().any(|p| p == role_pin) {
                self.inv(zone, &format!("{name}_{role_pin}_inv"), *net)?
            } else {
                *net
            };
            pins.push((pin, net));
        }
        if pins.len() != binding.pins.len() {
            return Err(GenError::Tech(format!(
                "role {role}: {} of {} pins connected",
                pins.len(),
                binding.pins.len()
            )));
        }
        // Inputs of the cell that the role does not use: each gets a tie cell of its own
        // beside the cell.
        let cell = binding.cell.clone();
        for (pin, level) in binding.tied.clone() {
            let tie_role = match level.as_str() {
                "low" => "tielo",
                "high" => "tiehi",
                other => {
                    return Err(GenError::Tech(format!(
                        "role {role}: pin {pin} tied to `{other}`, expected low or high"
                    )));
                }
            };
            let tie = self
                .tech
                .role(tie_role)
                .map_err(|e| GenError::Tech(e.to_string()))?;
            let out = tie.pins.get("y").cloned().ok_or_else(|| {
                GenError::Tech(format!("role {tie_role} has no pin y in the description"))
            })?;
            let tie_cell = tie.cell.clone();
            let tag = format!("{name}_tie_{}", pin.to_lowercase());
            let net = self.named(&tag);
            self.d.inst(
                format!("u_{}{tag}", self.prefix),
                &tie_cell,
                zone,
                vec![(out, net)],
            );
            pins.push((pin, net));
        }
        for pin in &binding.unused_outputs {
            let net = self.named(&format!("{name}_unused_{}", pin.to_lowercase()));
            pins.push((pin.clone(), net));
        }
        self.d
            .inst(format!("u_{}{name}", self.prefix), &cell, zone, pins);
        Ok(())
    }

    /// A gate of `role` with inputs on pins `a`, `b`, `c`, `d` and its output on `out_pin`.
    pub(crate) fn gate(
        &mut self,
        role: &str,
        out_pin: &str,
        zone: Zone,
        name: &str,
        inputs: &[NetId],
    ) -> Result<NetId, GenError> {
        let out = self.named(name);
        let names = ["a", "b", "c", "d"];
        let mut conns: Vec<(&str, NetId)> = inputs
            .iter()
            .enumerate()
            .map(|(i, n)| (names[i], *n))
            .collect();
        conns.push((out_pin, out));
        self.cell(role, zone, name, &conns)?;
        Ok(out)
    }

    pub(crate) fn inv(&mut self, zone: Zone, name: &str, a: NetId) -> Result<NetId, GenError> {
        self.gate("inv", "y", zone, name, &[a])
    }

    /// NAND of 1 to 4 inputs (an inverter for one input).
    pub(crate) fn nand(
        &mut self,
        zone: Zone,
        name: &str,
        inputs: &[NetId],
    ) -> Result<NetId, GenError> {
        match inputs.len() {
            1 => self.inv(zone, name, inputs[0]),
            2 => self.gate("nand2", "y", zone, name, inputs),
            3 => self.gate("nand3", "y", zone, name, inputs),
            4 => self.gate("nand4", "y", zone, name, inputs),
            n => Err(GenError::Internal(format!("nand of {n} inputs"))),
        }
    }

    /// NOR of 1 to 4 inputs (an inverter for one input).
    pub(crate) fn nor(
        &mut self,
        zone: Zone,
        name: &str,
        inputs: &[NetId],
    ) -> Result<NetId, GenError> {
        match inputs.len() {
            1 => self.inv(zone, name, inputs[0]),
            2 => self.gate("nor2", "y", zone, name, inputs),
            3 => self.gate("nor3", "y", zone, name, inputs),
            4 => self.gate("nor4", "y", zone, name, inputs),
            n => Err(GenError::Internal(format!("nor of {n} inputs"))),
        }
    }

    /// AND of up to 16 inputs. Returns the output and whether it is active low.
    pub(crate) fn and_reduce(
        &mut self,
        zone: Zone,
        name: &str,
        inputs: &[NetId],
    ) -> Result<(NetId, bool), GenError> {
        if inputs.len() <= 4 {
            return Ok((self.nand(zone, name, inputs)?, true));
        }
        if inputs.len() > 16 {
            return Err(GenError::Internal(format!(
                "and of {} inputs",
                inputs.len()
            )));
        }
        let mut partial = Vec::new();
        for (i, chunk) in inputs.chunks(4).enumerate() {
            partial.push(self.nand(zone, &format!("{name}_p{i}"), chunk)?);
        }
        Ok((self.nor(zone, name, &partial)?, false))
    }

    /// Drives `sinks` loads from `src`, inverting or not, with as many buffer copies as
    /// needed. A non-inverting fan of few sinks is the source itself.
    pub(crate) fn fan(
        &mut self,
        zone: Zone,
        name: &str,
        src: NetId,
        sinks: usize,
        invert: bool,
    ) -> Result<Fan, GenError> {
        if !invert && sinks <= DIRECT_FANOUT {
            return Ok(Fan::single(src));
        }
        let copies = sinks.div_ceil(MAX_FANOUT).max(1);
        let per_copy = sinks.div_ceil(copies).max(1);
        let role = match (invert, per_copy) {
            (true, n) if n <= DIRECT_FANOUT => "inv",
            (true, n) if n <= 24 => "inv4",
            (true, _) => "inv8",
            (false, n) if n <= 12 => "buf",
            (false, n) if n <= 24 => "buf4",
            (false, _) => "buf8",
        };
        let out_pin = if invert { "y" } else { "x" };
        let mut nets = Vec::with_capacity(copies);
        for c in 0..copies {
            nets.push(self.gate(role, out_pin, zone, &format!("{name}_f{c}"), &[src])?);
        }
        Ok(Fan {
            copies: nets,
            per_copy,
            used: 0,
        })
    }

    /// From active-low requests `lows[m]` of ports in rising priority, the active-high
    /// "port m requests and no higher port does", each as a fan over `sinks`.
    pub(crate) fn prioritise(
        &mut self,
        zone: Zone,
        name: &str,
        lows: &[NetId],
        sinks: usize,
    ) -> Result<Vec<Fan>, GenError> {
        let mut highs: Vec<NetId> = Vec::with_capacity(lows.len());
        for (m, low) in lows.iter().enumerate().rev() {
            let net = if highs.is_empty() {
                self.inv(zone, &format!("{name}_p{m}"), *low)?
            } else {
                let mut ins = vec![*low];
                ins.extend(highs.iter().copied());
                self.nor(zone, &format!("{name}_p{m}"), &ins)?
            };
            highs.push(net);
        }
        highs.reverse();
        let mut fans = Vec::with_capacity(highs.len());
        for (m, net) in highs.into_iter().enumerate() {
            fans.push(self.fan(zone, &format!("{name}_p{m}"), net, sinks, false)?);
        }
        Ok(fans)
    }

    /// A buffer tree from `src` (assumed strongly driven) to groups of sinks. Each group
    /// gets a leaf driver in its zone; twelve leaves share one intermediate buffer.
    pub(crate) fn tree(
        &mut self,
        name: &str,
        src: NetId,
        groups: &[(Zone, usize)],
        invert_leaf: bool,
    ) -> Result<Vec<Fan>, GenError> {
        let mut roots: Vec<NetId> = Vec::new();
        if groups.len() <= 12 {
            roots.push(src);
        } else {
            for (i, cluster) in groups.chunks(12).enumerate() {
                roots.push(self.gate(
                    "buf8",
                    "x",
                    cluster[0].0,
                    &format!("{name}_t{i}"),
                    &[src],
                )?);
            }
        }
        let mut out = Vec::with_capacity(groups.len());
        for (i, (zone, sinks)) in groups.iter().enumerate() {
            let root = roots[if roots.len() == 1 { 0 } else { i / 12 }];
            let fan = if invert_leaf || *sinks > DIRECT_FANOUT || groups.len() > 1 {
                // Always a leaf driver when there are several groups, so the root sees gates only.
                let copies = sinks.div_ceil(MAX_FANOUT).max(1);
                let per_copy = sinks.div_ceil(copies).max(1);
                let role = match (invert_leaf, per_copy) {
                    (true, n) if n <= 24 => "inv4",
                    (true, _) => "inv8",
                    (false, n) if n <= 24 => "buf4",
                    (false, _) => "buf8",
                };
                let out_pin = if invert_leaf { "y" } else { "x" };
                let mut nets = Vec::new();
                for c in 0..copies {
                    nets.push(self.gate(
                        role,
                        out_pin,
                        *zone,
                        &format!("{name}_l{i}_{c}"),
                        &[root],
                    )?);
                }
                Fan {
                    copies: nets,
                    per_copy,
                    used: 0,
                }
            } else {
                Fan::single(root)
            };
            out.push(fan);
        }
        Ok(out)
    }

    /// One-hot predecode of an address in groups of two bits. `enable_b`, when given, is an
    /// active-low enable folded into group 0. `uses[g][v]` is the number of sinks of line
    /// `v` of group `g`. Lines are active high.
    fn predecode(
        &mut self,
        zone: Zone,
        tag: &str,
        addr: &[NetId],
        enable_b: Option<NetId>,
        uses: &[Vec<usize>],
    ) -> Result<Vec<Vec<Fan>>, GenError> {
        let mut bar = Vec::with_capacity(addr.len());
        for (i, a) in addr.iter().enumerate() {
            bar.push(self.inv(zone, &format!("{tag}_ab{i}"), *a)?);
        }
        let mut groups = Vec::new();
        for (g, chunk) in (0..addr.len()).collect::<Vec<_>>().chunks(2).enumerate() {
            let mut lines = Vec::new();
            for v in 0..(1usize << chunk.len()) {
                // A NOR of the complements of the wanted literals is their AND.
                let mut ins: Vec<NetId> = chunk
                    .iter()
                    .enumerate()
                    .map(|(j, &bit)| {
                        if (v >> j) & 1 == 1 {
                            bar[bit]
                        } else {
                            addr[bit]
                        }
                    })
                    .collect();
                if g == 0 {
                    if let Some(en_b) = enable_b {
                        ins.push(en_b);
                    }
                }
                let name = format!("{tag}_pd{g}_{v}");
                let line = if ins.len() == 1 {
                    // A single literal: the wanted polarity is the other net.
                    let bit = chunk[0];
                    if v == 1 { addr[bit] } else { bar[bit] }
                } else {
                    self.nor(zone, &name, &ins)?
                };
                lines.push(self.fan(zone, &name, line, uses[g][v], false)?);
            }
            groups.push(lines);
        }
        Ok(groups)
    }
}

/// How often each predecode line is used by the words `0..words`.
fn line_uses(addr_bits: usize, words: u32) -> Vec<Vec<usize>> {
    let groups = addr_bits.div_ceil(2);
    let mut uses: Vec<Vec<usize>> = (0..groups)
        .map(|g| vec![0; 1 << (addr_bits - 2 * g).min(2)])
        .collect();
    for w in 0..words as usize {
        for (g, u) in uses.iter_mut().enumerate() {
            let lines = u.len();
            u[(w >> (2 * g)) & (lines - 1)] += 1;
        }
    }
    uses
}

/// Builds the netlist and floorplan columns of a register file.
pub fn build(spec: &MemorySpec, tech: &Tech, options: RegfileOptions) -> Result<Regfile, GenError> {
    spec.validate().map_err(|e| GenError::Spec(e.to_string()))?;
    let org = spec.organisation();
    let (words, width, cm, rows) = (spec.words, spec.width, spec.column_mux, org.rows);
    let (n_read, n_write) = (spec.ports.readers(), spec.ports.writers());
    let a = org.addr_bits as usize;
    let masked = spec.write_mask != WriteMask::None;
    let granule = spec.write_mask.granule(width);
    let mask_groups = width / granule;
    let share = options.strip_share.max(1);
    let mut b = Builder {
        d: Design::new(&spec.name, &tech.stdcells.power, &tech.stdcells.ground),
        tech,
        prefix: String::new(),
    };

    let corner = Zone::Corner;
    let column = |bit: u32| Zone::Column { bit };
    let periphery = |row: u32| Zone::RowPeriphery { row };

    // ---- ports -------------------------------------------------------------------------
    let wclk =
        b.d.port("WCLK", PortDir::Input, PortKind::Clock, PinHint::Corner);
    let ce = spec.chip_enable.then(|| {
        b.d.port("CE", PortDir::Input, PortKind::Signal, PinHint::Corner)
    });
    let rclk = spec.registered_read.then(|| {
        b.d.port("RCLK", PortDir::Input, PortKind::Clock, PinHint::Corner)
    });
    let mut w_en = Vec::new();
    let mut w_addr = Vec::new();
    let mut w_data = Vec::new();
    let mut w_mask = Vec::new();
    for m in 0..n_write {
        w_en.push(b.d.port(
            &format!("W{m}_EN"),
            PortDir::Input,
            PortKind::Signal,
            PinHint::Corner,
        ));
        w_addr.push(
            (0..a as u32)
                .map(|i| {
                    b.d.bus_port(&format!("W{m}_ADDR"), i, PortDir::Input, PinHint::Corner)
                })
                .collect::<Vec<_>>(),
        );
        w_data.push(
            (0..width)
                .map(|i| {
                    b.d.bus_port(&format!("W{m}_DATA"), i, PortDir::Input, PinHint::Bit(i))
                })
                .collect::<Vec<_>>(),
        );
        w_mask.push(if masked {
            (0..mask_groups)
                .map(|g| {
                    b.d.bus_port(
                        &format!("W{m}_MASK"),
                        g,
                        PortDir::Input,
                        PinHint::Bit(g * granule),
                    )
                })
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        });
    }
    let mut r_en = Vec::new();
    let mut r_addr = Vec::new();
    let mut r_data = Vec::new();
    for n in 0..n_read {
        if spec.registered_read {
            r_en.push(b.d.port(
                &format!("R{n}_EN"),
                PortDir::Input,
                PortKind::Signal,
                PinHint::Corner,
            ));
        }
        r_addr.push(
            (0..a as u32)
                .map(|i| {
                    b.d.bus_port(&format!("R{n}_ADDR"), i, PortDir::Input, PinHint::Corner)
                })
                .collect::<Vec<_>>(),
        );
        r_data.push(
            (0..width)
                .map(|i| {
                    b.d.bus_port(&format!("R{n}_DATA"), i, PortDir::Output, PinHint::Bit(i))
                })
                .collect::<Vec<_>>(),
        );
    }

    // ---- clocks ------------------------------------------------------------------------
    let wclk_root = b.gate("buf8", "x", corner, "wclk_root", &[wclk])?;
    // Flip-flops of the control corner: per write port the address and the enable.
    let corner_flops = n_write as usize * (a + 1);
    // Flip-flops below each bit: write data, and the mask of a group below its first bit.
    let column_flops =
        |bit: u32| n_write as usize * (1 + usize::from(masked && bit.is_multiple_of(granule)));
    const CLOCK_GROUP: u32 = 4;
    let mut clock_groups: Vec<(Zone, usize)> = vec![(corner, corner_flops)];
    for first in (0..width).step_by(CLOCK_GROUP as usize) {
        let sinks = (first..(first + CLOCK_GROUP).min(width))
            .map(column_flops)
            .sum();
        clock_groups.push((column(first), sinks));
    }
    let mut wclk_leaf = b.tree("wclk", wclk_root, &clock_groups, false)?;
    let (corner_clk, column_clk) = wclk_leaf
        .split_first_mut()
        .expect("the corner group exists");

    // The delayed clock that times the write pulse, inverted at the leaves.
    let mut delayed = wclk_root;
    for i in 0..options.delay_cells {
        delayed = b.gate("delay", "x", corner, &format!("wdly{i}"), &[delayed])?;
    }
    let clkd_root = b.gate("buf8", "x", corner, "clkd_root", &[delayed])?;
    const ROW_GROUP: u32 = 16;
    let pulse_gates_per_row = cm as usize
        * if masked && n_write > 1 {
            mask_groups as usize
        } else {
            1
        };
    let row_groups: Vec<(Zone, usize)> = (0..rows)
        .step_by(ROW_GROUP as usize)
        .map(|first| {
            let n = (first + ROW_GROUP).min(rows) - first;
            (periphery(first + n / 2), n as usize * pulse_gates_per_row)
        })
        .collect();
    let mut clkd_b = b.tree("clkd", clkd_root, &row_groups, true)?;

    // ---- constants for the reset pins of the flip-flops ----------------------------------
    // One tie cell per zone that holds flip-flops, shared by at most twelve of them.
    let mut tie_count = 0usize;
    let mut tie_hi = |b: &mut Builder<'_>, zone: Zone| -> Result<NetId, GenError> {
        let net = b.d.net(&format!("n_tiehi{tie_count}"));
        b.cell("tiehi", zone, &format!("tiehi{tie_count}"), &[("y", net)])?;
        tie_count += 1;
        Ok(net)
    };
    let mut corner_tie: Option<(NetId, usize)> = None;
    let mut corner_reset =
        |b: &mut Builder<'_>,
         tie_hi: &mut dyn FnMut(&mut Builder<'_>, Zone) -> Result<NetId, GenError>|
         -> Result<NetId, GenError> {
            match corner_tie {
                Some((net, used)) if used < 12 => {
                    corner_tie = Some((net, used + 1));
                    Ok(net)
                }
                _ => {
                    let net = tie_hi(b, corner)?;
                    corner_tie = Some((net, 1));
                    Ok(net)
                }
            }
        };
    let mut column_tie: Vec<Option<NetId>> = vec![None; width as usize];

    // ---- chip enable ---------------------------------------------------------------------
    let gated = |b: &mut Builder<'_>, name: &str, en: NetId| -> Result<NetId, GenError> {
        match ce {
            Some(ce) => b.gate("and2", "x", corner, name, &[en, ce]),
            None => Ok(en),
        }
    };

    // ---- write side: registers, decoders ---------------------------------------------------
    let uses = line_uses(a, words);
    // wselb[m][w]: active-low select of word w by write port m.
    let mut wselb: Vec<Vec<NetId>> = Vec::new();
    for m in 0..n_write as usize {
        let en = gated(&mut b, &format!("w{m}_en_ce"), w_en[m])?;
        let reset = corner_reset(&mut b, &mut tie_hi)?;
        let enq = b.d.net(&format!("n_w{m}_enq"));
        b.cell(
            "dff",
            corner,
            &format!("w{m}_en_q"),
            &[
                ("d", en),
                ("clk", corner_clk.take()),
                ("reset_n", reset),
                ("q", enq),
            ],
        )?;
        let enq_b = b.inv(corner, &format!("w{m}_enqb"), enq)?;
        let mut aq = Vec::with_capacity(a);
        for i in 0..a {
            let reset = corner_reset(&mut b, &mut tie_hi)?;
            let q = b.d.net(&format!("n_w{m}_aq{i}"));
            b.cell(
                "dff",
                corner,
                &format!("w{m}_a_q{i}"),
                &[
                    ("d", w_addr[m][i]),
                    ("clk", corner_clk.take()),
                    ("reset_n", reset),
                    ("q", q),
                ],
            )?;
            aq.push(q);
        }
        let mut lines = b.predecode(corner, &format!("w{m}"), &aq, Some(enq_b), &uses)?;
        let mut sel = Vec::with_capacity(words as usize);
        for w in 0..words {
            let (row, k) = (w / cm, w % cm);
            let ins: Vec<NetId> = lines
                .iter_mut()
                .enumerate()
                .map(|(g, line)| {
                    let v = (w as usize >> (2 * g)) & (line.len() - 1);
                    line[v].take()
                })
                .collect();
            let name = format!("w{m}_sel_r{row}_k{k}");
            let (net, active_low) = b.and_reduce(periphery(row), &name, &ins)?;
            sel.push(if active_low {
                net
            } else {
                b.inv(periphery(row), &format!("{name}_b"), net)?
            });
        }
        wselb.push(sel);
    }

    // ---- write data and mask registers below the bits -------------------------------------
    let words_usize = words as usize;
    // With several write ports, the latch input of a bit is selected among the ports. One
    // AND-OR-INVERT gate takes two ports, from inverted data columns and one select per
    // port that is already prioritised (the highest port that writes wins); it is smaller
    // than a multiplexer per extra port. The selects cost gates per word, or per mask
    // group of a word, so with narrow mask groups a multiplexer chain is smaller.
    let combined = masked && n_write > 1;
    let and_or_select = n_write > 1 && (!combined || granule >= 4);
    // wdq[m][bit]: registered write data as a fan over all words (inverted for the
    // AND-OR-INVERT select).
    let mut wdq: Vec<Vec<Fan>> = Vec::new();
    let mut mq: Vec<Vec<Fan>> = Vec::new();
    for m in 0..n_write as usize {
        let mut data = Vec::with_capacity(width as usize);
        for bit in 0..width {
            let zone = column(bit);
            let reset = match column_tie[bit as usize] {
                Some(net) => net,
                None => {
                    let net = tie_hi(&mut b, zone)?;
                    column_tie[bit as usize] = Some(net);
                    net
                }
            };
            let clk = column_clk[(bit / CLOCK_GROUP) as usize].take();
            let q = b.d.net(&format!("n_w{m}_dq{bit}"));
            b.cell(
                "dff",
                zone,
                &format!("w{m}_d_q{bit}"),
                &[
                    ("d", w_data[m][bit as usize]),
                    ("clk", clk),
                    ("reset_n", reset),
                    ("q", q),
                ],
            )?;
            data.push(b.fan(zone, &format!("w{m}_d{bit}"), q, words_usize, and_or_select)?);
        }
        wdq.push(data);
        let mut masks = Vec::new();
        for g in 0..if masked { mask_groups } else { 0 } {
            let bit = g * granule;
            let zone = column(bit);
            let reset =
                column_tie[bit as usize].expect("the data register of this bit made the tie");
            let clk = column_clk[(bit / CLOCK_GROUP) as usize].take();
            let q = b.d.net(&format!("n_w{m}_mq{g}"));
            b.cell(
                "dff",
                zone,
                &format!("w{m}_m_q{g}"),
                &[
                    ("d", w_mask[m][g as usize]),
                    ("clk", clk),
                    ("reset_n", reset),
                    ("q", q),
                ],
            )?;
            masks.push(b.fan(zone, &format!("w{m}_m{g}"), q, words_usize, false)?);
        }
        mq.push(masks);
    }

    // ---- read side: decoders -------------------------------------------------------------
    // rsel[n][w]: active-high select of word w by read port n, as a fan over the bits.
    let mut rsel: Vec<Vec<Fan>> = Vec::new();
    for n in 0..n_read as usize {
        let mut lines = b.predecode(corner, &format!("r{n}"), &r_addr[n], None, &uses)?;
        let mut sel = Vec::with_capacity(words_usize);
        for w in 0..words {
            let (row, k) = (w / cm, w % cm);
            let ins: Vec<NetId> = lines
                .iter_mut()
                .enumerate()
                .map(|(g, line)| {
                    let v = (w as usize >> (2 * g)) & (line.len() - 1);
                    line[v].take()
                })
                .collect();
            let name = format!("r{n}_sel_r{row}_k{k}");
            let (net, active_low) = b.and_reduce(periphery(row), &name, &ins)?;
            sel.push(b.fan(periphery(row), &name, net, width as usize, active_low)?);
        }
        rsel.push(sel);
    }

    // Whether the storage latch of this technology has a reset pin to tie off.
    let latch_has_reset = tech
        .role("latch")
        .map_err(|e| GenError::Tech(e.to_string()))?
        .pins
        .contains_key("reset_n");

    // ---- per word: write pulse, data multiplexers, latches --------------------------------
    // stored[w][bit]: the output of the latch of every bit.
    let mut stored: Vec<Vec<NetId>> = Vec::with_capacity(words_usize);
    for w in 0..words {
        let (row, k) = (w / cm, w % cm);
        let zone = periphery(row);
        let tag = format!("r{row}_k{k}");
        let clk_b = &mut clkd_b[(row / ROW_GROUP) as usize];
        // Active-high selects of the write ports that need one: every port when masks of
        // several ports are combined, and ports 1.. for the data multiplexers.
        let mut wsel: Vec<Option<Fan>> = Vec::with_capacity(n_write as usize);
        for m in 0..n_write as usize {
            // With masks of several ports, the data is steered per mask group by "this port
            // writes this group", not by the word select alone.
            let mux_sinks = if m > 0 && !combined && !and_or_select {
                width as usize
            } else {
                0
            };
            let mask_sinks = if combined { mask_groups as usize } else { 0 };
            wsel.push(if mux_sinks + mask_sinks > 0 {
                Some(b.fan(
                    zone,
                    &format!("w{m}_selh_{tag}"),
                    wselb[m][w as usize],
                    mux_sinks + mask_sinks,
                    true,
                )?)
            } else {
                None
            });
        }
        // gate[g]: the pulse of mask group g of this word, as a fan over its latches.
        let mut gate: Vec<Fan> = Vec::with_capacity(mask_groups as usize);
        // term[g][m]: active low, "port m writes mask group g of this word", for the
        // multiplexers of that group.
        let mut term: Vec<Vec<Fan>> = Vec::new();
        // pick[g][m]: active high, "port m is the highest port that writes group g of this
        // word" (one group without masks), for the AND-OR-INVERT select.
        let mut pick: Vec<Vec<Fan>> = Vec::new();
        if combined {
            for g in 0..mask_groups {
                let gzone = Zone::Bit {
                    row,
                    bit: g * granule,
                };
                let mut terms = Vec::new();
                let mut fans = Vec::new();
                for m in 0..n_write as usize {
                    let s = wsel[m].as_mut().expect("select fan exists").take();
                    let name = format!("w{m}_mt_{tag}_g{g}");
                    let t = b.nand(gzone, &name, &[s, mq[m][g as usize].take()])?;
                    terms.push(t);
                    if !and_or_select {
                        fans.push(b.fan(gzone, &name, t, granule as usize + 1, false)?);
                    }
                }
                if and_or_select {
                    pick.push(b.prioritise(
                        gzone,
                        &format!("wpk_{tag}_g{g}"),
                        &terms,
                        granule as usize,
                    )?);
                } else {
                    term.push(fans);
                }
                // All terms high: no port writes this group.
                let (none_b, active_low) =
                    b.and_reduce(gzone, &format!("wnone_{tag}_g{g}"), &terms)?;
                let none = if active_low {
                    b.inv(gzone, &format!("wnone_h_{tag}_g{g}"), none_b)?
                } else {
                    none_b
                };
                let pulse = b.nor(gzone, &format!("wp_{tag}_g{g}"), &[none, clk_b.take()])?;
                gate.push(b.fan(
                    gzone,
                    &format!("wp_{tag}_g{g}"),
                    pulse,
                    granule as usize,
                    false,
                )?);
            }
        } else {
            if and_or_select {
                let lows: Vec<NetId> = (0..n_write as usize)
                    .map(|m| wselb[m][w as usize])
                    .collect();
                pick.push(b.prioritise(zone, &format!("wpk_{tag}"), &lows, width as usize)?);
            }
            // One pulse per word: no port selects it -> all active-low selects high.
            let none = if n_write == 1 {
                wselb[0][w as usize]
            } else {
                let ins: Vec<NetId> = (0..n_write as usize)
                    .map(|m| wselb[m][w as usize])
                    .collect();
                let (x, active_low) = b.and_reduce(zone, &format!("wnone_{tag}"), &ins)?;
                if active_low {
                    b.inv(zone, &format!("wnone_h_{tag}"), x)?
                } else {
                    x
                }
            };
            let pulse = b.nor(zone, &format!("wp_{tag}"), &[none, clk_b.take()])?;
            if masked {
                let mut word = b.fan(
                    zone,
                    &format!("wp_{tag}"),
                    pulse,
                    mask_groups as usize,
                    false,
                )?;
                for g in 0..mask_groups {
                    let gzone = Zone::Bit {
                        row,
                        bit: g * granule,
                    };
                    let p = b.gate(
                        "and2",
                        "x",
                        gzone,
                        &format!("wp_{tag}_g{g}"),
                        &[word.take(), mq[0][g as usize].take()],
                    )?;
                    gate.push(b.fan(
                        gzone,
                        &format!("wp_{tag}_g{g}"),
                        p,
                        granule as usize,
                        false,
                    )?);
                }
            } else {
                gate.push(b.fan(zone, &format!("wp_{tag}"), pulse, width as usize, false)?);
            }
        }
        let mut word_q = Vec::with_capacity(width as usize);
        for bit in 0..width {
            let bzone = Zone::Bit { row, bit };
            let btag = format!("{tag}_b{bit}");
            let mut d = wdq[0][bit as usize].take();
            if and_or_select {
                // d = NOT(OR over the ports of: inverted data AND pick). Two ports per
                // AND-OR-INVERT gate, a NAND for a third; their outputs are ANDed.
                let picks = &mut pick[if combined {
                    (bit / granule) as usize
                } else {
                    0
                }];
                let mut parts = Vec::new();
                let mut first = Some((d, picks[0].take()));
                for m in 1..n_write as usize {
                    let this = (wdq[m][bit as usize].take(), picks[m].take());
                    match first.take() {
                        Some((d0, p0)) => {
                            let y = b.d.net(&format!("n_wsel{m}_{btag}"));
                            b.cell(
                                "aoi22",
                                bzone,
                                &format!("wsel{m}_{btag}"),
                                &[
                                    ("a1", d0),
                                    ("a2", p0),
                                    ("b1", this.0),
                                    ("b2", this.1),
                                    ("y", y),
                                ],
                            )?;
                            parts.push(y);
                        }
                        None => first = Some(this),
                    }
                }
                if let Some((d2, p2)) = first {
                    parts.push(b.nand(bzone, &format!("wsel_last_{btag}"), &[d2, p2])?);
                }
                d = if parts.len() == 1 {
                    parts[0]
                } else {
                    b.gate("and2", "x", bzone, &format!("wsel_{btag}"), &parts)?
                };
            } else {
                for m in 1..n_write as usize {
                    let x = b.d.net(&format!("n_wmux{m}_{btag}"));
                    let data = wdq[m][bit as usize].take();
                    if term.is_empty() {
                        let s = wsel[m].as_mut().expect("select fan exists").take();
                        b.cell(
                            "mux2",
                            bzone,
                            &format!("wmux{m}_{btag}"),
                            &[("a0", d), ("a1", data), ("s", s), ("x", x)],
                        )?;
                    } else {
                        // The term is active low: 0 selects this port's data.
                        let s = term[(bit / granule) as usize][m].take();
                        b.cell(
                            "mux2",
                            bzone,
                            &format!("wmux{m}_{btag}"),
                            &[("a0", data), ("a1", d), ("s", s), ("x", x)],
                        )?;
                    }
                    d = x;
                }
            }
            let q = b.d.net(&format!("n_q_{btag}"));
            let g = if masked { (bit / granule) as usize } else { 0 };
            let mut conns = vec![("d", d), ("gate", gate[g].take()), ("q", q)];
            if latch_has_reset {
                // The tie cell of the bit's column, which also holds its registers in reset-off.
                conns.push((
                    "reset_n",
                    column_tie[bit as usize].expect("the data register of this bit made the tie"),
                ));
            }
            b.cell("latch", bzone, &format!("bit_{btag}"), &conns)?;
            word_q.push(q);
        }
        stored.push(word_q);
    }

    // ---- read gates -------------------------------------------------------------------------
    // hit[n][bit]: active low, "a selected word stores 1 in this bit", with its row. Two
    // words in adjacent rows share one AND-OR-INVERT gate per read port; the gates of
    // even ports sit in the lower row of the pair and those of odd ports in the upper row,
    // so both rows grow by the same width. A port left over by an odd port count, and a
    // row left over by an odd row count, use one NAND per word.
    let mut hit: Vec<Vec<Vec<(NetId, u32)>>> =
        vec![vec![Vec::with_capacity(words_usize); width as usize]; n_read as usize];
    let paired_ports = (n_read - n_read % 2) as usize;
    for bit in 0..width {
        for low in (0..rows).step_by(2) {
            let pair = low + 1 < rows;
            for k in 0..cm {
                let (w0, w1) = ((low * cm + k) as usize, ((low + 1) * cm + k) as usize);
                for n in 0..n_read as usize {
                    if pair && n < paired_ports {
                        let home = if n % 2 == 0 { low } else { low + 1 };
                        let name = format!("r{n}_hit_r{low}_k{k}_b{bit}");
                        let h = b.d.net(&format!("n_{name}"));
                        let (s0, s1) = (rsel[n][w0].take(), rsel[n][w1].take());
                        b.cell(
                            "aoi22",
                            Zone::Bit { row: home, bit },
                            &name,
                            &[
                                ("a1", stored[w0][bit as usize]),
                                ("a2", s0),
                                ("b1", stored[w1][bit as usize]),
                                ("b2", s1),
                                ("y", h),
                            ],
                        )?;
                        hit[n][bit as usize].push((h, home));
                    } else {
                        for (w, row) in
                            [(w0, low), (w1, low + 1)]
                                .into_iter()
                                .take(if pair { 2 } else { 1 })
                        {
                            let name = format!("r{n}_hit_r{row}_k{k}_b{bit}");
                            let h = b.nand(
                                Zone::Bit { row, bit },
                                &name,
                                &[stored[w][bit as usize], rsel[n][w].take()],
                            )?;
                            hit[n][bit as usize].push((h, row));
                        }
                    }
                }
            }
        }
    }

    // ---- read trees and outputs ---------------------------------------------------------
    // The gated read clocks of registered outputs.
    let mut rclk_leaf: Vec<Vec<Fan>> = Vec::new();
    if let Some(rclk) = rclk {
        let rclk_root = b.gate("buf8", "x", corner, "rclk_root", &[rclk])?;
        const OUT_GROUP: u32 = 16;
        let groups: Vec<(Zone, usize)> = (0..width)
            .step_by(OUT_GROUP as usize)
            .map(|first| {
                (
                    column(first),
                    ((first + OUT_GROUP).min(width) - first) as usize,
                )
            })
            .collect();
        for n in 0..n_read as usize {
            let en = gated(&mut b, &format!("r{n}_en_ce"), r_en[n])?;
            let gclk = b.d.net(&format!("n_r{n}_gclk"));
            b.cell(
                "icg",
                corner,
                &format!("r{n}_icg"),
                &[("en", en), ("clk", rclk_root), ("gclk", gclk)],
            )?;
            let root = b.gate("buf8", "x", corner, &format!("r{n}_gclk_root"), &[gclk])?;
            rclk_leaf.push(b.tree(&format!("r{n}_gclk"), root, &groups, false)?);
        }
    }
    for n in 0..n_read as usize {
        for bit in 0..width {
            let group = bit / share;
            let mut level: Vec<(NetId, u32)> = std::mem::take(&mut hit[n][bit as usize]);
            // Hits are active low; a NAND level makes them active high, a NOR level low again.
            let mut active_low = true;
            let mut depth = 0;
            while level.len() > 1 {
                let mut next = Vec::with_capacity(level.len().div_ceil(4));
                for (i, chunk) in level.chunks(4).enumerate() {
                    let row = chunk.iter().map(|c| c.1).sum::<u32>() / chunk.len() as u32;
                    let ins: Vec<NetId> = chunk.iter().map(|c| c.0).collect();
                    let zone = Zone::Strip { row, group };
                    let name = format!("r{n}_t{depth}_b{bit}_{i}");
                    let out = if active_low {
                        b.nand(zone, &name, &ins)?
                    } else {
                        b.nor(zone, &name, &ins)?
                    };
                    next.push((out, row));
                }
                level = next;
                active_low = !active_low;
                depth += 1;
            }
            let (value, _) = level[0];
            let zone = column(bit);
            let pin = r_data[n][bit as usize];
            let high = if active_low {
                b.inv(zone, &format!("r{n}_pol_b{bit}"), value)?
            } else {
                value
            };
            let source = if spec.registered_read {
                let reset = match column_tie[bit as usize] {
                    Some(net) => net,
                    None => {
                        let net = tie_hi(&mut b, zone)?;
                        column_tie[bit as usize] = Some(net);
                        net
                    }
                };
                let clk = rclk_leaf[n][(bit / 16) as usize].take();
                let q = b.d.net(&format!("n_r{n}_q{bit}"));
                b.cell(
                    "dff",
                    zone,
                    &format!("r{n}_q{bit}"),
                    &[("d", high), ("clk", clk), ("reset_n", reset), ("q", q)],
                )?;
                q
            } else {
                high
            };
            b.cell(
                "buf4",
                zone,
                &format!("r{n}_out_b{bit}"),
                &[("a", source), ("x", pin)],
            )?;
        }
    }

    // ---- floorplan columns ------------------------------------------------------------------
    let mut columns = vec![PlanColumn::Periphery];
    let mut right_of_strip = vec![false; width as usize];
    for group in 0..width.div_ceil(share) {
        let first = group * share;
        let last = (first + share).min(width);
        let left = first + (last - first).div_ceil(2);
        for bit in first..left {
            columns.push(PlanColumn::Bit(bit));
        }
        columns.push(PlanColumn::Strip(group));
        for bit in left..last {
            columns.push(PlanColumn::Bit(bit));
            right_of_strip[bit as usize] = true;
        }
    }
    Ok(Regfile {
        design: b.d,
        rows,
        columns,
        delay_cells: options.delay_cells,
        right_of_strip,
    })
}
