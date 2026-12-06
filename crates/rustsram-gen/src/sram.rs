// SPDX-License-Identifier: Apache-2.0
//! The logic of a single-port SRAM: an array of the PDK's bitcells with a periphery of
//! standard cells.
//!
//! One access runs like this. Every input but the chip enable passes a latch that is open
//! while the clock is low and no access runs: the address is decoded before the clock
//! edge. The rising edge of `CLK` sets one flip-flop, `go`, if the memory is enabled, and
//! closes the latches. `go` ends the precharge of the bitlines and raises the word line of
//! the addressed row. Every cell of the row then pulls one of its two bitlines low.
//!
//! * In a read, the sensing gates of each bit report which bitline of the selected column
//!   fell (one AND-OR-invert gate per pair of columns and side, combined per bit), and a
//!   set-reset latch per bit keeps the answer. The same two signals say that the bit is
//!   done.
//! * In a write, tri-state drivers hold the bitlines of the selected column at the data for
//!   the bits the mask allows; the sensing gates are off, so the output keeps its value.
//!
//! The access ends itself. Two reference columns at the far end of the word lines, the
//! replica of the slowest bitline, report when they have been read; when they and, in a
//! read, every data bit are done, the access is complete (`n_rstb` falls). That signal
//! takes the word line off and starts the precharge at once, and it resets `go`, which in
//! turn releases it; the latches open again when the clock is low. No delay element sets
//! the length of an access. The next access may start when the completion signals of
//! this one have cleared.
//!
//! Precharge and write share one tri-state inverter per bitline. Only a write lets its
//! data through to the drivers, and a guard delay keeps the two uses apart around a
//! write; a read ends in a precharge without one. Writing and sensing are confined to the
//! access. Cells are named by role; the technology description binds each role to a
//! library cell and describes the kit.

use rustsram_spec::{MemorySpec, Ports, Product, WriteMask};
use rustsram_tech::Tech;

use crate::GenError;
use crate::netlist::{Block, BlockKind, Design, NetId, PinHint, PortDir, PortKind, Zone};
use crate::regfile::{Builder, DIRECT_FANOUT, Fan};

/// An SRAM as logic plus the organisation of its array.
#[derive(Clone, Debug)]
pub struct Sram {
    /// Broadcast row decoder nets with a dedicated vertical routing track.
    pub(crate) row_spines: Vec<NetId>,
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
    /// Ports of the memory (and of its cells): 1 or 2.
    pub ports: u32,
    /// Per port: the prefix of its pins and the prefix of its nets and instances after
    /// `n_` and `u_` (both empty for the only port).
    pub port_names: Vec<(String, String)>,
}

impl Sram {
    /// The part of the design that belongs to one port: its pins, its logic, and the
    /// array with the lines of that port alone, named as those of a one-port array
    /// (`BLT_c`, `BLC_c`, `WL_r`). The nets keep their identity, so that what is placed
    /// and routed for the part belongs to the whole.
    pub fn port_design(&self, index: usize) -> Result<Design, GenError> {
        let (pins, names) = self
            .port_names
            .get(index)
            .ok_or_else(|| GenError::Internal(format!("{}: no port {index}", self.design.name)))?;
        if self.port_names.len() == 1 {
            return Ok(self.design.clone());
        }
        let of_cell = ["A_", "B_"][index.min(1)];
        let mut d = self.design.clone();
        let own = format!("u_{names}");
        d.insts.retain(|i| i.name.starts_with(&own));
        d.ports.retain(|p| {
            matches!(p.kind, PortKind::Power | PortKind::Ground) || p.name.starts_with(pins)
        });
        let supplies = [d.vdd, d.vss];
        for block in &mut d.blocks {
            let mut kept = Vec::new();
            for (pin, net) in block.pins.drain(..) {
                if let Some(line) = pin.strip_prefix(of_cell) {
                    kept.push((line.to_string(), net));
                } else if supplies.contains(&net) {
                    kept.push((pin, net));
                }
            }
            block.pins = kept;
        }
        Ok(d)
    }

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
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct SramOptions {
    /// Delay cells added to the completion of a write, beyond those that follow from the
    /// precharge guard: more time for a cell to take its data.
    pub done_delay_cells: u32,
    /// Delay cells of the precharge guard: the time by which the bitline drivers are
    /// switched off before their inputs change to write data, and by which the inputs
    /// return to the precharge value before the drivers are switched on again.
    pub precharge_guard_cells: u32,
    /// How many times the load its role is rated for a bitline driver may carry. The
    /// bitlines are recharged between two accesses: a weaker driver saves area and
    /// lengthens the shortest cycle.
    pub bitline_effort: f64,
    /// How many times the load its role is rated for a word-line driver may carry. Rows
    /// are a third as high as a row of standard cells, so the drivers of three word lines
    /// stand side by side and their width is the width of the row periphery; a word line
    /// that rises in twice the rated time adds little to an access that waits for a
    /// bitline.
    pub wordline_effort: f64,
    /// Whether a one-port macro holds the bitlines of the columns an access does not select
    /// at the precharge level (their drivers stay on), as a two-port macro must. A held
    /// column draws its cell's read current while the word line is on instead of having
    /// its bitline recharged and its driver enable switched twice.
    pub hold_unselected: bool,
    /// Whether the columns use the drawn periphery (docs/drawn-periphery.md): PMOS
    /// precharge, NMOS write and PMOS read multiplexers, a latch sense amplifier per bit,
    /// timed by replica stacks on a reference column. It is for one-port read-write macros
    /// with a column multiplexer. `None` (the default since 2026-11-13): wherever a macro
    /// allows it, the standard-cell periphery elsewhere; `Some(true)`: required (an error
    /// for other macros); `Some(false)`: the standard-cell periphery.
    pub drawn: Option<bool>,
    /// Whether the input latches of a port with a chip enable open only while it is high
    /// (`open = !CLK & pre & CE`): an idle port's latch-enable tree then stays still. On the
    /// two-port 512x8 the trees of both ports cost 1.24 pJ in every cycle of a cone of two,
    /// idle or not (`energy_split.py`, 2026-11-18). `None`: on for two-port macros (whose
    /// scoreboard cycles keep one port idle), off for one port, whose measured design it
    /// would change.
    pub gate_latches: Option<bool>,
    /// Whether the drawn periphery of a two-port macro holds the columns an access does not
    /// select at the precharge level (`pchb<k> = AND(pchb, csel<k>)`). A held column draws
    /// its cell's read current while the word line is on: on the two-port 512x8 that was
    /// 4.9 of 10.8 pJ of a read and 8.0 of 14.1 pJ of a write (`energy_split.py` on the
    /// whole macro, 2026-11-18). Off (the default): they float as in a one-port macro; the
    /// drawn word line ends with the sense enable or the write, and a bitline it leaves a
    /// little below the supply does not pull back a cell the other port writes. The
    /// circuit check's random cycles put the second port on the first port's row half the
    /// time to show it.
    pub hold_drawn: bool,
}

impl SramOptions {
    /// Whether a port of `ports` ports in `role` with a column multiplexer of `mux` gets the
    /// drawn periphery; an error when it is required and the port cannot have it.
    fn drawn_for(
        &self,
        name: &str,
        tech: &Tech,
        ports: u32,
        role: Role,
        mux: u32,
    ) -> Result<bool, GenError> {
        // A port that reads and writes, of a cell with one port or two (`2rw`); with two,
        // its unselected columns stay precharged (`hold_unselected`).
        let allowed = ports <= 2
            && role == Role::ReadWrite
            && mux >= 2
            && tech
                .devices
                .as_ref()
                .is_some_and(|devices| devices.frame.is_some());
        match self.drawn {
            None => Ok(allowed),
            Some(false) => Ok(false),
            Some(true) if allowed => Ok(true),
            Some(true) => Err(GenError::Spec(format!(
                "{name}: drawn periphery requires a supported device frame and read-write ports with a column multiplexer"
            ))),
        }
    }
}

impl Default for SramOptions {
    fn default() -> Self {
        Self {
            done_delay_cells: 0,
            precharge_guard_cells: 1,
            bitline_effort: 3.0,
            wordline_effort: 2.2,
            hold_unselected: false,
            drawn: None,
            gate_latches: None,
            hold_drawn: false,
        }
    }
}

/// Replica stacks on each bitline of the reference column of the drawn periphery, by rows:
/// the slow corner leaves the reference bitline at the detector's threshold when a data
/// bitline has moved about 1/(k+1) of that, which keeps the differential at the sense
/// enable near 150 mV (bench/drawn/readpath.py), twice the sense amplifier's 6-sigma
/// offset or more.
fn replica_stacks(rows: u32) -> u32 {
    match rows {
        0..=128 => 8,
        129..=256 => 6,
        _ => 4,
    }
}

/// Sinks a leaf buffer of a distribution tree is sized for.
const LEAF_SINKS: usize = 24;
/// Columns of an array above which signals that cross it are sent by strong buffers and
/// the completion tree is reduced in groups (the arrays of 66 columns were measured
/// without and stay as they are).
const WIDE_COLUMNS: u32 = 64;
/// Columns one group of the completion tree of a wide array spans.
const GROUP_COLUMNS: u32 = 32;
/// Inverter roles a word line may be driven by, weakest first.
const WORDLINE_DRIVERS: [&str; 3] = ["inv4", "inv8", "inv16"];
/// Inverter roles between a row's decoder gate and its word-line drivers, weakest first.
const WORDLINE_PREDRIVERS: [&str; 4] = ["inv", "inv2", "inv4", "inv8"];
/// Tri-state inverter roles a bitline may be driven by, weakest first.
const BITLINE_DRIVERS: [&str; 3] = ["einv", "einv4", "einv8"];
/// How far beyond its rating the decoder gate of a row may be loaded before two inverters
/// are put between it and the word-line drivers: the two inverters cost more time than
/// this much overload.
const DECODER_OVERLOAD: f64 = 1.5;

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
        self.spread_with(name, src, slices, sinks_per_bit, false)
    }

    /// [`Builder::spread`] with leaves that invert when `invert` is set: one gate less
    /// on the way than a buffer.
    fn spread_with(
        &mut self,
        name: &str,
        src: NetId,
        slices: u32,
        sinks_per_bit: usize,
        invert: bool,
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
            fans: self.tree(name, src, &groups, invert)?,
            bits_per_cluster,
        })
    }

    /// The load in farads the cell of `role` is rated for.
    fn drive_f(&self, role: &str) -> Result<f64, GenError> {
        self.tech
            .role(role)
            .map_err(|e| GenError::Tech(e.to_string()))?
            .drive_f
            .filter(|f| *f > 0.0)
            .ok_or_else(|| GenError::Tech(format!("role {role}: no drive_f in the description")))
    }

    /// The input capacitance in farads of the cell of `role`.
    fn input_f(&self, role: &str) -> Result<f64, GenError> {
        self.tech
            .role(role)
            .map_err(|e| GenError::Tech(e.to_string()))?
            .input_f
            .filter(|f| *f > 0.0)
            .ok_or_else(|| GenError::Tech(format!("role {role}: no input_f in the description")))
    }

    /// The weakest of `roles` (ordered weakest first) rated for `load_f`, as one copy; or
    /// as many copies of the strongest as the load needs.
    fn driver<'r>(&self, roles: &[&'r str], load_f: f64) -> Result<(&'r str, usize), GenError> {
        for role in roles {
            if self.drive_f(role)? >= load_f {
                return Ok((role, 1));
            }
        }
        let strongest = roles
            .last()
            .ok_or_else(|| GenError::Internal("no driver roles".into()))?;
        let copies = (load_f / self.drive_f(strongest)?).ceil().max(1.0) as usize;
        Ok((strongest, copies))
    }

    /// `src AND run` for groups of sinks: one gate per twelve sinks in the zone of its
    /// group, so that `run` takes the signal away as fast as `src` brings it. Both reach
    /// the gates through a buffer when there are more than four of them.
    fn gated_leaves(
        &mut self,
        top: Zone,
        name: &str,
        src: NetId,
        run: NetId,
        groups: &[(Zone, usize)],
    ) -> Result<Vec<Fan>, GenError> {
        const SINKS_PER_GATE: usize = 12;
        let gates: usize = groups
            .iter()
            .map(|(_, sinks)| sinks.div_ceil(SINKS_PER_GATE).max(1))
            .sum();
        let (src, run) = if gates > 4 {
            (
                self.gate("buf8", "x", top, &format!("{name}_root"), &[src])?,
                self.gate("buf8", "x", top, &format!("{name}_run"), &[run])?,
            )
        } else {
            (src, run)
        };
        let mut out = Vec::with_capacity(groups.len());
        for (i, (zone, sinks)) in groups.iter().enumerate() {
            let copies = sinks.div_ceil(SINKS_PER_GATE).max(1);
            let mut nets = Vec::with_capacity(copies);
            for c in 0..copies {
                nets.push(self.gate(
                    "and2s",
                    "x",
                    *zone,
                    &format!("{name}_l{i}_{c}"),
                    &[src, run],
                )?);
            }
            out.push(Fan {
                copies: nets,
                per_copy: sinks.div_ceil(copies).max(1),
                used: 0,
            });
        }
        Ok(out)
    }

    /// "Every input is true" over any number of inputs of one polarity, as a tree of
    /// gates of up to four inputs. `zones[i]` is where input `i` comes from; the first level sits
    /// there, the rest in `top`. Returns the output and whether it is active low.
    ///
    /// `group`: with more inputs than this, the inputs come from far apart (the bit slices
    /// of a wide array). They are then reduced in groups of that many neighbours, each
    /// where its first input is, and the result of a group goes to `top` through a strong
    /// buffer; the gates in `top` combine the groups. With the whole tree in `top`, gates
    /// of the weakest drive had to reach it over the width of the macro: on an array of
    /// 130 columns the tree took 1.5 ns at the slow corner, on one of 34 columns 0.2 ns.
    fn all_true(
        &mut self,
        top: Zone,
        name: &str,
        inputs: &[(NetId, Zone)],
        mut active_low: bool,
        group: usize,
    ) -> Result<(NetId, bool), GenError> {
        if inputs.len() > group.max(1) {
            let mut groups: Vec<(NetId, Zone)> = Vec::new();
            let mut polarity: Option<bool> = None;
            for (g, chunk) in inputs.chunks(group.max(1)).enumerate() {
                let zone = chunk[0].1;
                let (net, low) =
                    self.all_true(zone, &format!("{name}_g{g}"), chunk, active_low, usize::MAX)?;
                // Every group reports in the polarity of the first.
                let net = match polarity {
                    Some(first) if first != low => {
                        self.inv(zone, &format!("{name}_g{g}_n"), net)?
                    }
                    _ => net,
                };
                polarity.get_or_insert(low);
                let far = self.gate("buf8", "x", zone, &format!("{name}_g{g}_far"), &[net])?;
                groups.push((far, top));
            }
            return self.all_true(
                top,
                name,
                &groups,
                polarity.unwrap_or(active_low),
                usize::MAX,
            );
        }
        let mut level: Vec<(NetId, Zone)> = inputs.to_vec();
        let mut depth = 0;
        while level.len() > 1 {
            let mut next = Vec::new();
            // A NOR of four has four transistors in series to the supply and is the
            // slowest gate of the library at the slow corner: NOR levels take two inputs.
            let fan_in = if active_low { 2 } else { 4 };
            for (i, chunk) in level.chunks(fan_in).enumerate() {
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

/// The internal nets of an SRAM whose return to idle marks the end of an access: the
/// access flag, the first and the last word line, and the bitlines of the first data
/// column, of the last one and of the reference columns; of a memory with two ports, those
/// of each port. Empty for a design without an array.
pub fn observed_nets(design: &Design) -> Vec<String> {
    let Some(block) = design
        .blocks
        .iter()
        .find(|b| matches!(b.kind, BlockKind::BitcellArray { .. }))
    else {
        return Vec::new();
    };
    let BlockKind::BitcellArray {
        rows,
        columns,
        reference_columns,
        ..
    } = block.kind;
    // The ports by the prefix of their names, in the order they were built: every port
    // has a gate `u_<prefix>rstb`. The first uses the lines `A_` of a two-port array, the
    // second the lines `B_`.
    let prefixes: Vec<&str> = design
        .insts
        .iter()
        .filter_map(|i| i.name.strip_prefix("u_")?.strip_suffix("rstb"))
        .filter(|p| p.is_empty() || p.ends_with('_'))
        .collect();
    let mut nets: Vec<String> = Vec::new();
    for (index, prefix) in prefixes.iter().enumerate() {
        let of_cell = if prefixes.len() == 1 {
            ""
        } else {
            ["A_", "B_"][index.min(1)]
        };
        let mut pins: Vec<String> = Vec::new();
        for c in [0, columns.saturating_sub(1)]
            .into_iter()
            .chain(columns..columns + reference_columns)
        {
            pins.push(format!("{of_cell}BLT_{c}"));
            pins.push(format!("{of_cell}BLC_{c}"));
        }
        pins.push(format!("{of_cell}WL_0"));
        pins.push(format!("{of_cell}WL_{}", rows.saturating_sub(1)));
        // The access flag, its reset, and the completion signals that make the reset: the
        // next access needs all of them back. (The start pulse `n_go` is not among them:
        // it is the unconnected output of the flip-flop, a net without a wire, which no
        // label can name in the layout.)
        // Of the completion signals, those that the access alone moves: a signal behind
        // the write enable also moves when the next input arrives.
        let name = format!("n_{prefix}run");
        if design.nets.contains(&name) && !nets.contains(&name) {
            nets.push(name);
        }
        // The drawn periphery: every net of bit 0's sense amplifier (data lines, the leaf
        // of the sense enable, the latch), the replica word line and the precharge.
        if let Some(sa) = design
            .insts
            .iter()
            .find(|i| i.name == format!("u_{prefix}sa0"))
        {
            for (_, net) in &sa.pins {
                let name = &design.nets[net.0 as usize];
                if !nets.contains(name) {
                    nets.push(name.clone());
                }
            }
            for local in ["rwl", "pchb", "sae", "refdone", "wlgo"] {
                let name = format!("n_{prefix}{local}");
                if design.nets.contains(&name) && !nets.contains(&name) {
                    nets.push(name);
                }
            }
            // The last bit's amplifier and report, and the reports of the groups of the
            // completion tree: where a read's completion spends its time on a wide array.
            let sa_prefix = format!("u_{prefix}sa");
            let last = design
                .insts
                .iter()
                .filter_map(|i| i.name.strip_prefix(&sa_prefix)?.parse::<u32>().ok())
                .max()
                .unwrap_or(0);
            if let Some(sa) = design
                .insts
                .iter()
                .find(|i| i.name == format!("{sa_prefix}{last}"))
            {
                for (_, net) in &sa.pins {
                    let name = &design.nets[net.0 as usize];
                    if !nets.contains(name) {
                        nets.push(name.clone());
                    }
                }
            }
            let own = format!("n_{prefix}");
            for name in &design.nets {
                let Some(local) = name.strip_prefix(&own) else {
                    continue;
                };
                let report = local == format!("done{last}")
                    || (local.starts_with("alldone_g") && local.ends_with("_far"));
                if report && !nets.contains(name) {
                    nets.push(name.clone());
                }
            }
        }
        let gates = ["rstb", "early", "wdone", "pending"];
        let own = format!("n_{prefix}");
        for gate in gates {
            let instance = format!("u_{prefix}{gate}");
            let Some(inst) = design.insts.iter().find(|i| i.name == instance) else {
                continue;
            };
            for (_, net) in &inst.pins {
                let name = &design.nets[net.0 as usize];
                let local = name.strip_prefix(&own).unwrap_or(name);
                // Synthesized input inverters for roles with `inverted_inputs` (such as
                // `n_rstb_a_n_inv` = !n_pending or `n_pending_b_n_inv` = !n_we_qb) follow
                // `WE` when the next cycle's inputs arrive, just like the excluded nets they
                // invert.
                let synth_inv = local.ends_with("_inv")
                    && gates.iter().any(|g| local.starts_with(&format!("{g}_")));
                let between = (gates.contains(&local) && local != "rstb") || synth_inv;
                if !between && !local.starts_with("we_q") && !nets.contains(name) {
                    nets.push(name.clone());
                }
            }
        }
        for pin in pins {
            if let Some((_, net)) = block.pins.iter().find(|(p, _)| *p == pin) {
                let name = design.nets[net.0 as usize].clone();
                if !nets.contains(&name) {
                    nets.push(name);
                }
            }
        }
    }
    nets
}

/// A race that the set-up time of an input decides. The nets of `settle` follow the input
/// while its latch is open; the clock edge then starts an access, and the first edge of a
/// net of `enable` uses them. A settle net that is still moving when the enable arrives
/// turns on the word line of another row, senses another column or writes other data.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Race {
    /// The input pin or bus: `ADDR`, `WE`, `DIN` or `MASK`.
    pub input: String,
    /// Nets that have to be settled.
    pub settle: Vec<String>,
    /// Nets whose edge uses them, with the direction of that edge (`true`: rising).
    pub enable: Vec<(String, bool)>,
}

/// The races of an SRAM between its latched inputs and the access the clock starts, read
/// from the gates where the two meet:
///
/// * the NAND of a row: decoded address lines against the word-line enable;
/// * the enable gate of the bitline drivers of a column: its select line against the
///   write signal;
/// * the last gate of the sensing of a bit: the gates that look at the selected bitline
///   against the read enable;
/// * the gates that make the write and the read signal: the write enable against the end
///   of the precharge phase;
/// * the gates that pass the write data to the drivers: the data against the end of
///   their hold;
/// * the gate of a mask group: the mask against the write signal.
///
/// One race per input, with every net once. Empty for a design that is not an SRAM of
/// this generator.
pub fn setup_races(design: &Design) -> Vec<Race> {
    setup_races_for(design, "")
}

/// [`setup_races`] of one port of a memory with two: `port` is the prefix of its pins
/// (`A_`, `B_`, `W_`, `R_`; empty for the only port). Its gates and nets carry the prefix
/// in lower case; the inputs of the races are named with the prefix of the pins.
pub fn setup_races_for(design: &Design, port: &str) -> Vec<Race> {
    use std::collections::{BTreeMap, BTreeSet};
    type Sides = (BTreeSet<String>, BTreeSet<(String, bool)>);
    let names = port.to_lowercase();
    let unit = format!("u_{names}");
    let net_prefix = format!("n_{names}");
    // A prefix of a rule (`n_wlen`) as the nets of this port are named.
    let ours = |p: &str| -> String { format!("{net_prefix}{}", p.strip_prefix("n_").unwrap_or(p)) };
    let mut races: BTreeMap<&'static str, Sides> = BTreeMap::new();
    // The sensing gates take the read enable active high where the generator made `rd`,
    // active low where it made `rd_b`.
    let sense_rising = design.insts.iter().any(|i| i.name == format!("{unit}rd"));
    let run = ours("n_run");
    for inst in &design.insts {
        let Some(name) = inst.name.strip_prefix(&unit) else {
            continue;
        };
        let own = format!("{net_prefix}{name}");
        let inputs: Vec<&str> = inst
            .pins
            .iter()
            .map(|(_, net)| design.nets[net.0 as usize].as_str())
            .filter(|net| *net != own)
            .collect();
        let numbered = |prefix: &str| {
            name.strip_prefix(prefix)
                .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
        };
        let starts =
            |net: &str, prefixes: &[&str]| prefixes.iter().any(|p| net.starts_with(&ours(p)));
        // (input, prefixes of the enable nets, direction of their edge, prefixes of the
        // settle nets; none: every other input)
        let rule: Option<(&'static str, &[&str], bool, Option<&[&str]>)> =
            if inputs.iter().any(|n| starts(n, &["n_rbank_en"]))
                && name.starts_with("rbank")
                && name.ends_with("_b")
            {
                Some(("ADDR", &["n_rbank_en"], true, None))
            } else if numbered("wsel") {
                if inputs.iter().any(|n| starts(n, &["n_wlen"]) || *n == run) {
                    Some(("ADDR", &["n_wlen", "n_run"], true, None))
                } else {
                    // The enable is folded into the first decode group.
                    Some(("ADDR", &["n_r_pd0_"], true, None))
                }
            } else if numbered("r_pd0_") && inputs.iter().any(|n| starts(n, &["n_r_en", "n_pre"])) {
                Some(("ADDR", &["n_r_en", "n_pre"], false, None))
            } else if numbered("te") {
                Some(("ADDR", &["n_wr"], true, Some(&["n_csel", "n_c_pd"])))
            } else if numbered("rz") || numbered("ro") {
                Some(("ADDR", &["n_sense"], sense_rising, None))
            } else if name == "wr" || name == "rd" || name == "rd_b" {
                Some(("WE", &["n_pre"], false, Some(&["n_we_q"])))
            } else if numbered("at") || numbered("ac") {
                Some(("DIN", &["n_hold"], false, Some(&["n_dq"])))
            } else if numbered("wr") {
                Some(("MASK", &["n_wr"], true, Some(&["n_mq"])))
            } else if numbered("cwsel") {
                // Drawn periphery: the write multiplexers of a column, its select line against
                // the write signal.
                Some(("ADDR", &["n_wr"], true, Some(&["n_csel", "n_c_pd"])))
            } else if numbered("pchb") {
                // Drawn periphery with two ports: a column's precharge ends when an access
                // starts and selects it, so its select line races the end of the precharge.
                Some(("ADDR", &["n_pchb"], true, Some(&["n_csel", "n_c_pd"])))
            } else if numbered("pm") {
                // Drawn periphery: the write data lines of a bit against the write select of a
                // column (reference columns take tied nets and are left out).
                Some(("DIN", &["n_cwsel"], true, Some(&["n_dw"])))
            } else {
                None
            };
        let Some((input, enable, rising, settle)) = rule else {
            continue;
        };
        let (enables, settles): (Vec<&str>, Vec<&str>) =
            inputs.iter().partition(|net| starts(net, enable));
        let settles: Vec<&str> = match settle {
            Some(prefixes) => settles
                .into_iter()
                .filter(|n| starts(n, prefixes))
                .collect(),
            None => settles,
        };
        if enables.is_empty() || settles.is_empty() {
            continue;
        }
        let sides = races.entry(input).or_default();
        sides.0.extend(settles.into_iter().map(str::to_string));
        sides
            .1
            .extend(enables.into_iter().map(|n| (n.to_string(), rising)));
    }
    // Drawn periphery, the two races that meet in no gate of their own:
    // * the read multiplexers of a column (`rs_rm`, `RSELB`) follow its select line and must
    //   be settled when the word lines turn on, as the decoded rows are, so that the data
    //   lines follow the selected bitline from the start;
    // * a bit's mask reaches its write data lines (`xt`/`xc`), so it races the write select
    //   as the data does.
    let rselb: BTreeSet<String> = design
        .insts
        .iter()
        .filter(|i| {
            i.name
                .strip_prefix(&format!("{unit}rm"))
                .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
        })
        .flat_map(|i| {
            i.pins
                .iter()
                .map(|(_, net)| design.nets[net.0 as usize].clone())
        })
        .filter(|net| net.starts_with(&ours("n_rselb")))
        .collect();
    if !rselb.is_empty() {
        let row_enables: Vec<(String, bool)> = races
            .get("ADDR")
            .map(|sides| {
                sides
                    .1
                    .iter()
                    .filter(|(n, rising)| *rising && n.starts_with(&ours("n_wlen")))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        if !row_enables.is_empty() {
            let sides = races.entry("ADDR").or_default();
            sides.0.extend(rselb);
            sides.1.extend(row_enables);
        }
    }
    // Gated latches (`open_ce`): the chip enable opens the latches of the address, the data,
    // the mask and the write enable, so it races whatever they race.
    if design
        .insts
        .iter()
        .any(|i| i.name == format!("{unit}open_ce"))
    {
        let mut ce: Sides = Default::default();
        for input in ["ADDR", "DIN", "MASK", "WE"] {
            if let Some((settle, enable)) = races.get(input) {
                ce.0.extend(settle.iter().cloned());
                ce.1.extend(enable.iter().cloned());
            }
        }
        if !ce.0.is_empty() {
            races.insert("CE", ce);
        }
    }
    let drawn_masked = design.insts.iter().any(|i| {
        i.name
            .strip_prefix(&format!("{unit}mq"))
            .is_some_and(|r| !r.is_empty())
    }) && design
        .insts
        .iter()
        .any(|i| i.name.starts_with(&format!("{unit}cwsel")));
    if drawn_masked {
        if let Some(din) = races.get("DIN").cloned() {
            races.insert("MASK", din);
        }
    }
    races
        .into_iter()
        .map(|(input, (settle, enable))| Race {
            input: format!("{port}{input}"),
            settle: settle.into_iter().collect(),
            enable: enable.into_iter().collect(),
        })
        .collect()
}

/// What a simulation of a few words and bits of an SRAM needs of the macro.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CriticalPath {
    /// Output pins of the bits that are simulated.
    pub keep_pins: Vec<String>,
    /// Nets tied for the run: the word lines of rows that hold none of the words (low),
    /// and the "done" signal of every bit that is not simulated (at its done level), or
    /// the two reports it is made of where two bits share a gate.
    pub ties: Vec<(String, bool)>,
    /// Rows that stay.
    pub rows: Vec<u32>,
    /// Bits that stay.
    pub bits: Vec<u32>,
}

/// The critical path of an SRAM for a stimulus that addresses only `words` and looks only
/// at `bits`: everything else can be removed from an extracted netlist without changing
/// what those bits do (see `rustsram_verify::reduce`). Completion of a read waits for
/// every bit, so the bits that are removed are reported done. In a memory with two ports
/// the path holds those bits of every port that reads, and the rows of every port.
pub fn critical_path(
    design: &Design,
    tech: &Tech,
    column_mux: u32,
    words: &[u32],
    bits: &[u32],
) -> Result<CriticalPath, GenError> {
    let block = design
        .blocks
        .iter()
        .find(|b| matches!(b.kind, BlockKind::BitcellArray { .. }))
        .ok_or_else(|| GenError::Internal(format!("{}: no bitcell array", design.name)))?;
    let BlockKind::BitcellArray { rows, .. } = block.kind;
    let mut kept_rows: Vec<u32> = words.iter().map(|w| w / column_mux.max(1)).collect();
    kept_rows.sort_unstable();
    kept_rows.dedup();
    if kept_rows.last().is_some_and(|r| *r >= rows) {
        return Err(GenError::Spec(format!(
            "{}: a word beyond the {rows} rows of the array",
            design.name
        )));
    }
    let mut kept_bits: Vec<u32> = bits.to_vec();
    kept_bits.sort_unstable();
    kept_bits.dedup();
    let mut ties = Vec::new();
    // The word lines of every port of the cell: `WL_r` for a cell with one port, `A_WL_r`
    // and `B_WL_r` for one with two.
    let cell_ports: Vec<&str> = if block.pins.iter().any(|(p, _)| p == "A_WL_0") {
        vec!["A_", "B_"]
    } else {
        vec![""]
    };
    for r in (0..rows).filter(|r| !kept_rows.contains(r)) {
        for cell_port in &cell_ports {
            let pin = format!("{cell_port}WL_{r}");
            let (_, net) = block
                .pins
                .iter()
                .find(|(p, _)| *p == pin)
                .ok_or_else(|| GenError::Internal(format!("the array has no pin {pin}")))?;
            ties.push((design.nets[net.0 as usize].clone(), false));
        }
    }
    // The done gate of a bit is a NAND of two active-low signals (done is high) or a NOR
    // of two active-high ones (done is low).
    let nand = &tech
        .role("nand2")
        .map_err(|e| GenError::Tech(e.to_string()))?
        .cell;
    // Every port that reads: its bits outside the path report "done".
    let mut readers: Vec<String> = design
        .ports
        .iter()
        .filter_map(|p| p.bus.as_ref()?.0.strip_suffix("DOUT").map(str::to_string))
        .collect();
    readers.sort();
    readers.dedup();
    let mut keep_pins = Vec::new();
    let mut width = 0;
    for port in &design.ports {
        let Some((bus, bit)) = &port.bus else {
            continue;
        };
        let Some(reader) = bus.strip_suffix("DOUT") else {
            continue;
        };
        width = width.max(bit + 1);
        if kept_bits.contains(bit) {
            keep_pins.push(port.name.clone());
            continue;
        }
        let names = reader.to_lowercase();
        let name = format!("{names}done{bit}");
        let instance = format!("u_{name}");
        match design.insts.iter().find(|i| i.name == instance) {
            Some(gate) => ties.push((format!("n_{name}"), gate.cell == *nand)),
            None => {
                // The bit shares its completion gate with its neighbour: its two
                // active-low reports are tied instead, one low ("fell"), one high.
                for (report, level) in [("rz", false), ("ro", true)] {
                    let net = format!("n_{names}{report}{bit}");
                    if design.find_net(&net).is_none() {
                        return Err(GenError::Internal(format!(
                            "no completion gate {name} and no report {net}"
                        )));
                    }
                    ties.push((net, level));
                }
            }
        }
    }
    if keep_pins.len() != kept_bits.len() * readers.len() || kept_bits.iter().any(|b| *b >= width) {
        return Err(GenError::Spec(format!(
            "{}: a bit beyond the {width} bits of a word",
            design.name
        )));
    }
    Ok(CriticalPath {
        keep_pins,
        ties,
        rows: kept_rows,
        bits: kept_bits,
    })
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

/// What one port of a memory does, and how its pins, nets and instances are named.
#[derive(Clone, Copy, Debug)]
struct PortPlan {
    /// Prefix of its pins: empty for the only port, `A_` and `B_` for two that read and
    /// write, `W_` and `R_` for one that writes and one that reads.
    pins: &'static str,
    /// Prefix of its nets and instances after `n_` and `u_`.
    names: &'static str,
    /// What the port does.
    role: Role,
}

/// What a port of an SRAM does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Role {
    /// Reads and writes; `WE` chooses at the clock edge.
    ReadWrite,
    /// Only writes: `WE` starts an access, there is no chip enable and no data output.
    Write,
    /// Only reads: no write enable and no data input.
    Read,
}

/// `x`, or an internal error that names what the generator expected to have built.
fn need<T>(x: Option<T>, what: &str) -> Result<T, GenError> {
    x.ok_or_else(|| GenError::Internal(format!("{what} was not built")))
}

/// The lines of the array that the logic of one port drives and reads.
struct PortLines {
    /// True and complement bitline per column, the reference columns last.
    bit_lines: Vec<(NetId, NetId)>,
    /// Word line per row.
    word_lines: Vec<NetId>,
    /// Row decoder nets that span the array height.
    row_spines: Vec<NetId>,
}

/// One local decoder and one enable per 32 consecutive word lines. Only buffered
/// predecode and enable signals cross banks. Local buffers keep the broadcast loads
/// independent of the number and drive of word-line drivers in each bank.
fn banked_row_inputs(
    b: &mut Builder<'_>,
    row_addr: &[NetId],
    rows: u32,
    run: NetId,
    wl_go: NetId,
) -> Result<(Vec<Vec<NetId>>, Vec<NetId>), GenError> {
    const LOCAL_BITS: usize = 5;
    const BANK_ROWS: u32 = 1 << LOCAL_BITS;
    let (low, high) = row_addr.split_at(LOCAL_BITS);
    let zone = Zone::Corner;
    let mut spines = Vec::new();
    let mut broadcast = |b: &mut Builder<'_>, tag: &str, address: &[NetId]| {
        let uses = vec![1; group_sizes(address.len()).len()];
        b.decode_groups(zone, tag, address, None, &uses)?
            .into_iter()
            .enumerate()
            .map(|(g, lines)| {
                lines
                    .into_iter()
                    .enumerate()
                    .map(|(i, mut line)| {
                        let net = b.gate(
                            "buf8",
                            "x",
                            zone,
                            &format!("{tag}_bus{g}_{i}"),
                            &[line.take()],
                        )?;
                        spines.push(net);
                        Ok(net)
                    })
                    .collect::<Result<Vec<_>, GenError>>()
            })
            .collect::<Result<Vec<_>, _>>()
    };
    let low = broadcast(b, "rlo", low)?;
    let high = broadcast(b, "rhi", high)?;
    let on = b.gate("and2s", "x", zone, "rbank_on", &[run, wl_go])?;
    let on = b.gate("buf8", "x", zone, "rbank_en", &[on])?;
    spines.push(on);

    let mut inputs = Vec::with_capacity(rows as usize);
    for bank in 0..rows / BANK_ROWS {
        let start = bank * BANK_ROWS;
        let zone = Zone::RowPeriphery {
            row: start + BANK_ROWS / 2,
        };
        let mut select = vec![on];
        let mut address = bank as usize;
        for group in &high {
            select.push(group[address % group.len()]);
            address /= group.len();
        }
        let inactive = b.nand(zone, &format!("rbank{bank}_b"), &select)?;
        let mut enabled = b.fan(
            zone,
            &format!("wlen_bank{bank}"),
            inactive,
            BANK_ROWS as usize,
            true,
        )?;
        let mut local = Vec::new();
        let mut next = 0;
        for (g, group) in low.iter().enumerate() {
            let mut lines = Vec::new();
            for (i, &signal) in group.iter().enumerate() {
                let row = start + 2 * next;
                next += 1;
                lines.push(b.gate(
                    "buf",
                    "x",
                    Zone::RowPeriphery { row },
                    &format!("rbank{bank}_lo{g}_{i}"),
                    &[signal],
                )?);
            }
            local.push(lines);
        }
        for mut r in 0..BANK_ROWS as usize {
            let mut select = vec![enabled.take()];
            for group in &local {
                select.push(group[r % group.len()]);
                r /= group.len();
            }
            inputs.push(select);
        }
    }
    Ok((inputs, spines))
}

/// Adds the pins and the logic of one port to the design in `b`: everything between its
/// pins and its bitlines and word lines.
fn build_port<'a>(
    mut b: Builder<'a>,
    spec: &MemorySpec,
    kit: &rustsram_tech::BitcellKit,
    options: SramOptions,
    plan: PortPlan,
) -> Result<(Builder<'a>, PortLines), GenError> {
    b.prefix = plan.names.to_string();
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
    let corner = Zone::Corner;
    let column = |bit: u32| Zone::Column { bit };
    // A cell with two ports must not see a discharged bitline of one port while the other
    // port writes it: the bitline would pull the cell back. So with such cells the drivers
    // of the columns an access does not select stay on and hold their bitlines at the
    // precharge level; only the selected column of a read floats. (Found by the gate-level
    // model: a write through each port to two words of one row lost a bit.) A cell with
    // one port has nothing to protect, and its unselected bitlines are left alone.
    // The same holds for the bits a write's mask leaves out, with or without a column
    // select.
    let (reads, writes) = (plan.role != Role::Write, plan.role != Role::Read);
    let masked = masked && writes;
    let hold_unselected = (kit.ports > 1 || options.hold_unselected) && (mux > 1 || masked);
    let drawn = options.drawn_for(&spec.name, b.tech, kit.ports, plan.role, mux)?;

    // ---- ports -----------------------------------------------------------------------------
    let clk = b.d.port(
        &format!("{}CLK", plan.pins),
        PortDir::Input,
        PortKind::Clock,
        PinHint::Corner,
    );
    let ce = (spec.chip_enable && plan.role != Role::Write).then(|| {
        b.d.port(
            &format!("{}CE", plan.pins),
            PortDir::Input,
            PortKind::Signal,
            PinHint::Corner,
        )
    });
    let we = writes.then(|| {
        b.d.port(
            &format!("{}WE", plan.pins),
            PortDir::Input,
            PortKind::Signal,
            PinHint::Corner,
        )
    });
    let addr: Vec<NetId> = (0..org.addr_bits)
        .map(|i| {
            b.d.bus_port(
                &format!("{}ADDR", plan.pins),
                i,
                PortDir::Input,
                PinHint::Corner,
            )
        })
        .collect();
    let din: Vec<NetId> = (0..if writes { width } else { 0 })
        .map(|i| {
            b.d.bus_port(
                &format!("{}DIN", plan.pins),
                i,
                PortDir::Input,
                PinHint::Bit(i),
            )
        })
        .collect();
    let mask: Vec<NetId> = if masked {
        (0..mask_groups)
            .map(|g| {
                b.d.bus_port(
                    &format!("{}MASK", plan.pins),
                    g,
                    PortDir::Input,
                    PinHint::Bit(g * granule),
                )
            })
            .collect()
    } else {
        Vec::new()
    };
    let dout: Vec<NetId> = (0..if reads { width } else { 0 })
        .map(|i| {
            b.d.bus_port(
                &format!("{}DOUT", plan.pins),
                i,
                PortDir::Output,
                PinHint::Bit(i),
            )
        })
        .collect();

    // ---- the access flag and the input latches ------------------------------------------------
    // One flip-flop, `go`, is set by the rising edge of the clock when the memory is
    // enabled. Every other input is held in a latch that is open while the clock is low
    // and no access runs, and closed from the rising edge until the access is over. So the
    // address is decoded before the edge, and the access starts with `go` alone.
    // Everything a latch feeds is switched off by the end of the access before the latch
    // opens again. The price is a hold time on the inputs: the way of the clock to the
    // latches.
    let corner_latches = org.addr_bits as usize + usize::from(reads && writes);
    let per_bit_latches = 1 + usize::from(masked && granule == 1);
    let bits_per_leaf = (LEAF_SINKS / per_bit_latches).clamp(1, 16) as u32;
    // Leaves of the latch enable: one for the control corner, one per cluster of bits of
    // a port that writes (a port that only reads has no latch in its bit slices).
    let mut groups: Vec<(Zone, usize)> = vec![(corner, corner_latches)];
    let mut first = if writes { 0 } else { width };
    while first < width {
        let bits = bits_per_leaf.min(width - first);
        let extra = if masked && granule > 1 {
            (first..first + bits).filter(|i| i % granule == 0).count()
        } else {
            0
        };
        groups.push((column(first), bits as usize * per_bit_latches + extra));
        first += bits;
    }
    // Open: the clock is low and no access runs (`n_pre` is made below); with gated latches
    // also only while the chip enable is high, so that an idle port's tree stays still. The
    // chip enable then reaches the decoders and write lines through the latches it opens:
    // its set-up is that of the inputs behind them (`setup_races_for`, gate `open_ce`).
    let pre = b.named("pre");
    let open = b.named("open");
    match ce.filter(|_| options.gate_latches.unwrap_or(kit.ports > 1)) {
        Some(ce) => {
            let free = b.named("open_u");
            b.cell(
                "nor2b",
                corner,
                "open_u",
                &[("a", clk), ("b_n", pre), ("y", free)],
            )?;
            b.cell(
                "and2",
                corner,
                "open_ce",
                &[("a", free), ("b", ce), ("x", open)],
            )?;
        }
        None => {
            b.cell(
                "nor2b",
                corner,
                "open",
                &[("a", clk), ("b_n", pre), ("y", open)],
            )?;
        }
    }
    let open_root = b.gate("buf8", "x", corner, "open_root", &[open])?;
    let mut open_fans = b.tree("open", open_root, &groups, false)?;
    // One tie-high per leaf for the resets of its latches.
    let mut ties: Vec<NetId> = Vec::new();
    for (i, (zone, _)) in groups.iter().enumerate() {
        let net = b.named(&format!("tie{i}"));
        b.cell("tiehi", *zone, &format!("tie{i}"), &[("y", net)])?;
        ties.push(net);
    }
    // `bit`: the bit a latch belongs to, or `None` for the control corner.
    let mut latch = |b: &mut Builder<'_>,
                     zone: Zone,
                     name: &str,
                     d: NetId,
                     bit: Option<u32>|
     -> Result<NetId, GenError> {
        let q = b.named(name);
        let leaf = bit.map_or(0, |bit| 1 + (bit / bits_per_leaf) as usize);
        let gate = open_fans[leaf].take();
        b.cell(
            "latch",
            zone,
            name,
            &[("d", d), ("gate", gate), ("reset_n", ties[leaf]), ("q", q)],
        )?;
        Ok(q)
    };

    // ---- control --------------------------------------------------------------------------------
    // `run` is the access: while it is high the word line of the addressed row is on,
    // while it is low the bitlines are precharged. It is one half of a latch of two NAND
    // gates whose other half is `n_pre`. The flip-flop only starts it: its inverted output
    // falls at the clock edge and sets `run`; `n_pre` falls with that and resets the
    // flip-flop, long before the access ends. The completion of the access (`n_rstb`,
    // made below) raises `n_pre`, which ends the access at once and clears `run` one gate
    // later; with `run` low, `n_rstb` is high again: the reset ends itself, two gates
    // after it began. A flip-flop that had to be reset at the end of the access took
    // three times as long, and the next clock edge had to wait for it.
    let rstb = b.named("rstb");
    // The start pulse as the flip-flop gives it: kept for observation, it drives nothing.
    let go = b.named("go");
    let go_b = b.named("go_b");
    let run = b.named("run");
    let start = match (plan.role, we) {
        // A port that only writes starts an access when its write enable says so.
        (Role::Write, Some(we)) => we,
        _ => ce.unwrap_or(ties[0]),
    };
    let mut go_pins = vec![("d", start), ("clk", clk), ("reset_n", pre), ("q", go)];
    let complementary = b
        .tech
        .role("dffn")
        .is_ok_and(|r| r.pins.contains_key("q_n"));
    if complementary {
        go_pins.push(("q_n", go_b));
    }
    b.cell(
        if complementary { "dffn" } else { "dff" },
        corner,
        "go",
        &go_pins,
    )?;
    if !complementary {
        b.cell("inv", corner, "go_b", &[("a", go), ("y", go_b)])?;
    }
    b.cell(
        "nand2s",
        corner,
        "run",
        &[("a", go_b), ("b", pre), ("y", run)],
    )?;
    b.cell(
        "nand2s",
        corner,
        "pre",
        &[("a", run), ("b", rstb), ("y", pre)],
    )?;
    // The kind of access, true and inverted: latched from `WE` in a port that does both;
    // a port that does one has no such signal, and every gate that would take it is the
    // smaller gate without it.
    let kind = match (plan.role, we) {
        (Role::ReadWrite, Some(we)) => {
            let we_q = latch(&mut b, corner, "we_q", we, None)?;
            Some((we_q, b.inv(corner, "we_qb", we_q)?))
        }
        _ => None,
    };
    // Writing, like sensing, is confined to the time the word line is on.
    let wr = match kind {
        Some((_, we_qb)) => Some(b.nor(corner, "wr", &[pre, we_qb])?),
        None if writes => Some(b.inv(corner, "wr", pre)?),
        None => None,
    };

    // ---- address ----------------------------------------------------------------------------------
    let mut aq = Vec::with_capacity(addr.len());
    for (i, a) in addr.iter().enumerate() {
        aq.push(latch(&mut b, corner, &format!("aq{i}"), *a, None)?);
    }
    let (col_addr, row_addr) = aq.split_at(col_bits);
    // Column select lines, active high: three sinks per column (the write enable and the
    // two sensing gates). The sensing gates of a bit also take a read enable, in the
    // polarity their last gate needs.
    let mut csel: Vec<Spread> = Vec::new();
    // The complements of the select lines, for the drivers of a kit with two ports.
    let mut csel_b: Vec<Spread> = Vec::new();
    // The decoded select lines themselves, for the drawn periphery.
    let mut csel_roots: Vec<NetId> = Vec::new();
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
                    1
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
            let line_root = b.gate("buf8", "x", corner, &format!("csel{k}_root"), &[line])?;
            if drawn {
                csel_roots.push(line_root);
                continue;
            }
            // Sinks per bit: the two sensing gates of a port that reads take the line
            // itself; the gates of the drivers take it too, or its complement where the
            // unselected columns are held (three gates with data, one without).
            let sense_sinks = if reads { 2 } else { 0 };
            if hold_unselected {
                if reads {
                    csel.push(b.spread(&format!("csel{k}"), line_root, width, sense_sinks)?);
                }
                csel_b.push(b.spread_with(
                    &format!("cselb{k}"),
                    line_root,
                    width,
                    if writes { 3 } else { 1 },
                    true,
                )?);
            } else {
                csel.push(b.spread(&format!("csel{k}"), line_root, width, sense_sinks + 1)?);
            }
        }
    }
    // Sensing is off while writing, and on only while the word line is: the address
    // latches open again after an access, and a pair of columns whose select lines are
    // both low looks like a bitline that fell, on both sides at once. Up to four columns
    // per bit end in a NAND that takes the enable active high; one column, and more than
    // four, end in a NOR.
    let sense_high = mux == 2 || mux == 4;
    let mut sense_en = if reads && !drawn {
        let sense_enable = match (kind, sense_high) {
            (Some((we_q, _)), true) => b.nor(corner, "rd", &[pre, we_q])?,
            (Some((we_q, _)), false) => b.gate("or2", "x", corner, "rd_b", &[pre, we_q])?,
            (None, true) => b.inv(corner, "rd", pre)?,
            (None, false) => b.gate("buf", "x", corner, "rd_b", &[pre])?,
        };
        let sense_root = b.gate("buf8", "x", corner, "sense_root", &[sense_enable])?;
        Some(b.spread("sense", sense_root, width, 2)?)
    } else {
        None
    };

    // Row decoder: predecode, one NAND per row, and drivers sized for the row. The address
    // is decoded before the clock edge; `go` enables the word line at the NAND of the row,
    // the last gate before the driver. With four decode groups that NAND is full, and the
    // enable goes into the first group instead.
    let sizes = group_sizes(row_bits);
    if sizes.len() > 4 {
        return Err(GenError::Spec(format!(
            "{}: {rows} rows need more than four decode groups",
            spec.name
        )));
    }
    let banked = drawn && kit.ports == 1 && rows >= 1024;
    let enable_at_row = sizes.len() < 4 || banked;
    // The enable of the rows: `go` and `n_rstb`, made next to every cluster of rows, so
    // that the word line goes off as soon as the access is complete.
    let rows_per_leaf = LEAF_SINKS as u32;
    // With the drawn periphery a read also ends the word line when the sense enable rises:
    // the sense amplifiers isolate their data lines then, and every bitline stops falling
    // there instead of at the end of the access (the bitline recharge was 3.2 of 10.5 pJ
    // of a 256x8 read with full swing).
    let wl_go = (drawn && enable_at_row).then(|| b.named("wlgo"));
    let (row_inputs, row_spines) = if banked {
        banked_row_inputs(&mut b, row_addr, rows, run, wl_go.unwrap_or(rstb))?
    } else {
        let uses: Vec<usize> = sizes.iter().map(|s| rows as usize >> s).collect();
        let mut row_lines = b.decode_groups(
            corner,
            "r",
            row_addr,
            (!enable_at_row).then_some(pre),
            &uses,
        )?;
        let mut row_enable: Vec<Fan> = if !enable_at_row {
            Vec::new()
        } else {
            let clusters: Vec<(Zone, usize)> = (0..rows.div_ceil(rows_per_leaf))
                .map(|c| {
                    let first = c * rows_per_leaf;
                    (
                        Zone::RowPeriphery { row: first },
                        rows_per_leaf.min(rows - first) as usize,
                    )
                })
                .collect();
            b.gated_leaves(corner, "wlen", run, wl_go.unwrap_or(rstb), &clusters)?
        };
        let inputs = (0..rows)
            .map(|r| {
                let mut ins = Vec::new();
                let mut rest = r as usize;
                for group in &mut row_lines {
                    let n = group.len();
                    ins.push(group[rest % n].take());
                    rest /= n;
                }
                if enable_at_row {
                    ins.push(row_enable[(r / rows_per_leaf) as usize].take());
                }
                ins
            })
            .collect();
        (inputs, Vec::new())
    };
    // The drivers of a word line: the weakest inverter rated for the line, or copies of
    // the strongest. The decoder gate of the row drives them itself when it can; otherwise
    // through two more inverters, which keep the polarity.
    let load = f64::from(columns + reference_columns) * kit.wordline_load_f;
    let (wl_role, wl_copies) =
        b.driver(&WORDLINE_DRIVERS, load / options.wordline_effort.max(1.0))?;
    let wl_input = wl_copies as f64 * b.input_f(wl_role)?;
    let decoder_inputs = row_inputs[0].len();
    let decoder = ["nand2", "nand2", "nand2", "nand3", "nand4"][decoder_inputs.clamp(1, 4)];
    let predriver = if wl_input <= DECODER_OVERLOAD * b.drive_f(decoder)? {
        None
    } else {
        Some(b.driver(&WORDLINE_PREDRIVERS, wl_input)?.0)
    };
    let mut word_lines = Vec::with_capacity(rows as usize);
    for (r, ins) in (0..rows).zip(&row_inputs) {
        let zone = Zone::RowPeriphery { row: r };
        let sel_b = b.nand(zone, &format!("wsel{r}"), ins)?;
        let wl = b.named(&format!("wl{r}"));
        let last_in = match predriver {
            None => sel_b,
            Some(role) => {
                let s1 = b.inv(zone, &format!("wl{r}_a"), sel_b)?;
                b.gate(role, "y", zone, &format!("wl{r}_b"), &[s1])?
            }
        };
        if wl_copies == 1 && predriver.is_none() {
            b.cell(
                wl_role,
                zone,
                &format!("wl{r}"),
                &[("a", last_in), ("y", wl)],
            )?;
        } else {
            for c in 0..wl_copies {
                b.cell(
                    wl_role,
                    zone,
                    &format!("wl{r}_c{c}"),
                    &[("a", last_in), ("y", wl)],
                )?;
            }
        }
        word_lines.push(wl);
    }
    let (bit_lines, done, done_low, refs_done, write_timer) = if drawn {
        drawn_columns(
            &mut b,
            DrawnPlan {
                options,
                kit,
                rows,
                width,
                mux,
                masked,
                granule,
                pre,
                run,
                rstb,
                kind,
                wr,
                wl_role,
                wl_go,
                hold_unselected: hold_unselected && options.hold_drawn,
            },
            &csel_roots,
            &din,
            &mask,
            &dout,
            &mut latch,
        )?
    } else {
        // The drivers of a bitline: precharge and write.
        let bitline_f = f64::from(rows) * kit.bitline_load_f + kit.bitline_base_f;
        // One driver per bitline: beyond the strongest, the strongest carries the rest.
        let (bl_role, _) = b.driver(
            &BITLINE_DRIVERS,
            bitline_f / options.bitline_effort.max(1.0),
        )?;
        // The inputs of the drivers of one bit, counted in inputs of the weakest driver: the
        // gate that makes the write data drives up to `DIRECT_FANOUT` of them itself and the
        // rest through buffers.
        let driver_sinks =
            (f64::from(mux) * b.input_f(bl_role)? / b.input_f(BITLINE_DRIVERS[0])?).ceil() as usize;
        let data_buffered = driver_sinks > DIRECT_FANOUT && !hold_unselected;

        // ---- signals spread over the bit slices -----------------------------------------------------
        // One tri-state inverter per bitline precharges and writes: its input is low to
        // precharge and carries the data to write. The two uses must not meet, or every column
        // would drive the data for a moment. So the drivers precharge only while `pre` and its
        // delayed copy are both high, and their inputs are held low while either is: the
        // drivers switch off before the data arrives and on again after it has gone.
        // The guard covers the way of the hold signal to the driver inputs; where that way has
        // a buffer more, the guard has a delay cell more.
        let guard_cells = options.precharge_guard_cells.max(1) + u32::from(data_buffered);
        // A port that only reads has no data and nothing to guard.
        let mut pre_late = pre;
        if writes {
            for i in 0..guard_cells {
                pre_late = b.gate("delay1", "x", corner, &format!("pre_d{i}"), &[pre_late])?;
            }
        }
        // Only a write lets its data through to the drivers: in a read their inputs stay at
        // the precharge value, so the precharge after a read needs no guard and starts with
        // the end of the access.
        let mut hold_s = if writes {
            let hold_b = match kind {
                Some((_, we_qb)) => b.nor(corner, "hold_b", &[pre, pre_late, we_qb])?,
                None => b.nor(corner, "hold_b", &[pre, pre_late])?,
            };
            let hold_root = b.gate("inv8", "y", corner, "hold_root", &[hold_b])?;
            Some(b.spread(
                "hold",
                hold_root,
                width,
                match (hold_unselected, masked) {
                    (true, false) => 2 * mux as usize,
                    _ => 2,
                },
            )?)
        } else {
            None
        };
        let drive_b = match (kind, writes) {
            (Some((_, we_qb)), _) => {
                let out = b.named("drive_b");
                b.cell(
                    "oai21",
                    corner,
                    "drive_b",
                    &[("a1", pre_late), ("a2", we_qb), ("b1", pre), ("y", out)],
                )?;
                out
            }
            (None, true) => b.nand(corner, "drive_b", &[pre_late, pre])?,
            (None, false) => b.inv(corner, "drive_b", pre)?,
        };
        // The gate that decides is weak: a buffer with a small input takes the signal from
        // it, and the leaves invert.
        let pre_root = b.gate("buf8", "x", corner, "pre_root", &[drive_b])?;
        let mut pre_s = b.spread_with("pre", pre_root, width, mux as usize, true)?;
        // With a mask, one gate per mask group takes the signal; without, every column does.
        let mut wr_s = match wr {
            Some(wr) => {
                let wr_root = b.gate("buf8", "x", corner, "wr_root", &[wr])?;
                Some(b.spread(
                    "wr",
                    wr_root,
                    width,
                    if masked && !hold_unselected {
                        1
                    } else {
                        mux as usize
                    },
                )?)
            }
            None => None,
        };

        // ---- bit slices ---------------------------------------------------------------------------------
        let mut bit_lines: Vec<(NetId, NetId)> =
            Vec::with_capacity((columns + reference_columns) as usize);
        let mut done: Vec<(NetId, Zone)> = Vec::with_capacity(width as usize);
        let mut done_low = false;
        let mut done_pair: Option<(NetId, NetId)> = None;
        let mut group_write: Option<Fan> = None;
        let mut group_hold: Option<Fan> = None;
        for bit in 0..width {
            let zone = column(bit);
            // Write data and mask.
            let dq = match din.get(bit as usize) {
                Some(d) => Some(latch(&mut b, zone, &format!("dq{bit}"), *d, Some(bit))?),
                None => None,
            };
            // A port that only reads drives its bitlines with the precharge value alone.
            let idle = if writes {
                None
            } else {
                let net = b.named(&format!("lo{bit}"));
                b.cell("tielo", zone, &format!("lo{bit}"), &[("y", net)])?;
                Some(net)
            };
            // The inputs of the drivers: one pair of gates per bit, or, where the unselected
            // columns are held, one pair per column that also takes the column's select line.
            let mut shared = if let (Some(dq), false) = (dq, hold_unselected) {
                let hold_s = need(hold_s.as_mut(), "the hold signal")?;
                let p1 = hold_s.take(bit);
                let p2 = hold_s.take(bit);
                let at = b.nor(zone, &format!("at{bit}"), &[p1, dq])?;
                let ac = b.named(&format!("ac{bit}"));
                b.cell(
                    "nor2b",
                    zone,
                    &format!("ac{bit}"),
                    &[("a", p2), ("b_n", dq), ("y", ac)],
                )?;
                Some((
                    b.fan(zone, &format!("at{bit}"), at, driver_sinks, false)?,
                    b.fan(zone, &format!("ac{bit}"), ac, driver_sinks, false)?,
                ))
            } else {
                None
            };
            // The data and its complement for the gates of every column.
            let mut per_column = if let (Some(dq), true) = (dq, hold_unselected) {
                let inverted = b.inv(zone, &format!("dqb{bit}"), dq)?;
                Some((
                    b.fan(zone, &format!("dqf{bit}"), dq, mux as usize, false)?,
                    b.fan(zone, &format!("dqb{bit}"), inverted, mux as usize, false)?,
                ))
            } else {
                None
            };
            // A fan hands out its copies by sinks taken; each column takes its share.
            let share = driver_sinks.div_ceil(mux as usize).max(1);
            if masked && bit % granule == 0 {
                let g = bit / granule;
                let mq = latch(&mut b, zone, &format!("mq{g}"), mask[g as usize], Some(bit))?;
                if hold_unselected {
                    // A bit the mask leaves out is held like an unselected column: its
                    // drivers stay on with the precharge value, so that the other port may
                    // write it meanwhile.
                    let h = need(hold_s.as_mut(), "the hold signal")?.take(bit);
                    let net = b.named(&format!("hm{g}"));
                    b.cell(
                        "nand2b2",
                        zone,
                        &format!("hm{g}"),
                        &[("a_n", h), ("b", mq), ("y", net)],
                    )?;
                    group_hold = Some(b.fan(
                        zone,
                        &format!("hm{g}"),
                        net,
                        (2 * granule * mux) as usize,
                        false,
                    )?);
                } else {
                    let w = need(wr_s.as_mut(), "the write signal")?.take(bit);
                    let net = b.gate("and2", "x", zone, &format!("wr{g}"), &[w, mq])?;
                    group_write = Some(b.fan(
                        zone,
                        &format!("wr{g}"),
                        net,
                        (granule * mux) as usize,
                        false,
                    )?);
                }
            }
            // The write enable of each column of the bit.
            let mut write: Vec<NetId> = Vec::with_capacity(mux as usize);
            if let Some(wr_s) = wr_s.as_mut() {
                for _ in 0..mux {
                    write.push(match group_write.as_mut() {
                        Some(fan) => fan.take(),
                        None => wr_s.take(bit),
                    });
                }
            }
            // Per column: both bitlines and, with several columns, a select line for each.
            let mut sensed: Vec<[NetId; 4]> = Vec::with_capacity(mux as usize);
            for k in 0..mux {
                let c = bit * mux + k;
                let blt = b.named(&format!("blt{c}"));
                let blc = b.named(&format!("blc{c}"));
                bit_lines.push((blt, blc));
                let w = write.get(k as usize).copied();
                let p = pre_s.take(bit);
                let (te, a_true, a_comp) = match (shared.as_mut(), per_column.as_mut(), idle) {
                    (None, Some((dq_f, dq_b)), _) => {
                        // Held unless selected: the drivers are off only in the selected
                        // column of a read, and carry the data only in the selected column
                        // of a write (and there only in the bits its mask selects).
                        let (h1, h2) = match group_hold.as_mut() {
                            Some(fan) => (fan.take(), fan.take()),
                            None => {
                                let hold_s = need(hold_s.as_mut(), "the hold signal")?;
                                (hold_s.take(bit), hold_s.take(bit))
                            }
                        };
                        let mut te_in = vec![need(w, "the write signal")?, p];
                        let mut at_in = vec![h1, dq_f.take()];
                        let mut ac_in = vec![h2, dq_b.take()];
                        if let Some(line) = csel_b.get_mut(k as usize) {
                            te_in.push(line.take(bit));
                            at_in.push(line.take(bit));
                            ac_in.push(line.take(bit));
                        }
                        (
                            b.nor(zone, &format!("te{c}"), &te_in)?,
                            b.nor(zone, &format!("at{c}"), &at_in)?,
                            b.nor(zone, &format!("ac{c}"), &ac_in)?,
                        )
                    }
                    (None, None, Some(low)) => {
                        // A port that only reads: its drivers precharge, and where the
                        // unselected columns are held they stay on in those columns.
                        let te = match csel_b.get_mut(k as usize) {
                            Some(line) if hold_unselected => {
                                let s = line.take(bit);
                                b.nor(zone, &format!("te{c}"), &[p, s])?
                            }
                            _ => b.inv(zone, &format!("te{c}"), p)?,
                        };
                        (te, low, low)
                    }
                    (Some((at_f, ac_f)), _, _) => {
                        let w = need(w, "the write signal")?;
                        let te = if mux > 1 {
                            let s = csel[k as usize].take(bit);
                            let out = b.named(&format!("te{c}"));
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
                        let pair = (at_f.take(), ac_f.take());
                        for _ in 1..share {
                            at_f.take();
                            ac_f.take();
                        }
                        (te, pair.0, pair.1)
                    }
                    (None, None, None) => {
                        return Err(GenError::Internal(format!(
                            "bit {bit}: neither data nor a precharge value for its drivers"
                        )));
                    }
                };
                b.cell(
                    bl_role,
                    zone,
                    &format!("dt{c}"),
                    &[("a", a_true), ("enable_n", te), ("z", blt)],
                )?;
                b.cell(
                    bl_role,
                    zone,
                    &format!("dc{c}"),
                    &[("a", a_comp), ("enable_n", te), ("z", blc)],
                )?;
                if reads {
                    sensed.push(if mux > 1 {
                        [
                            blt,
                            blc,
                            csel[k as usize].take(bit),
                            csel[k as usize].take(bit),
                        ]
                    } else {
                        [blt, blc, blt, blc]
                    });
                }
            }
            // The rest of the slice senses and holds the read data: nothing in a port that
            // only writes.
            let Some(sense_en) = sense_en.as_mut() else {
                continue;
            };
            // The true bitline falls when the cell holds 0, the complement when it holds 1.
            // `zero` and `one` say which of the two fell on the selected column; `low` says
            // that they are active low.
            let (en_t, en_c) = (sense_en.take(bit), sense_en.take(bit));
            let (zero, one, low) = if mux == 1 {
                let [blt, blc, ..] = sensed[0];
                let c = bit;
                (
                    b.nor(zone, &format!("st{c}"), &[blt, en_t])?,
                    b.nor(zone, &format!("sc{c}"), &[blc, en_c])?,
                    false,
                )
            } else {
                // One AND-OR-invert gate per pair of columns: its output is low while the
                // selected bitline of the pair is high, and high for a pair without the
                // selected column. When every pair reports high, the selected bitline is low.
                let mut high_t = Vec::with_capacity(sensed.len() / 2);
                let mut high_c = Vec::with_capacity(sensed.len() / 2);
                for (j, pair) in sensed.chunks(2).enumerate() {
                    let c = bit * mux + 2 * j as u32;
                    for (side, name, list) in [(0, "st", &mut high_t), (1, "sc", &mut high_c)] {
                        let out = b.named(&format!("{name}{c}"));
                        b.cell(
                            "aoi22",
                            zone,
                            &format!("{name}{c}"),
                            &[
                                ("a1", pair[0][side]),
                                ("a2", pair[0][2 + side]),
                                ("b1", pair[1][side]),
                                ("b2", pair[1][2 + side]),
                                ("y", out),
                            ],
                        )?;
                        list.push(out);
                    }
                }
                let fell = |b: &mut Builder<'_>, name: &str, pairs: &[NetId], enable: NetId| {
                    if sense_high {
                        let mut ins = pairs.to_vec();
                        ins.push(enable);
                        b.nand(zone, &format!("{name}{bit}"), &ins)
                    } else {
                        let mut ins = Vec::with_capacity(pairs.len() / 4 + 1);
                        for (i, chunk) in pairs.chunks(4).enumerate() {
                            ins.push(b.nand(zone, &format!("{name}{bit}_p{i}"), chunk)?);
                        }
                        ins.push(enable);
                        b.nor(zone, &format!("{name}{bit}"), &ins)
                    }
                };
                (
                    fell(&mut b, "rz", &high_t, en_t)?,
                    fell(&mut b, "ro", &high_c, en_c)?,
                    sense_high,
                )
            };
            let q = b.named(&format!("q{bit}"));
            let qn = b.named(&format!("qn{bit}"));
            let nand2 = |b: &mut Builder<'_>, name: String, x: NetId, y: NetId, out: NetId| {
                b.cell("nand2", zone, &name, &[("a", x), ("b", y), ("y", out)])
            };
            let nor2 = |b: &mut Builder<'_>, name: String, x: NetId, y: NetId, out: NetId| {
                b.cell("nor2", zone, &name, &[("a", x), ("b", y), ("y", out)])
            };
            if low {
                nand2(&mut b, format!("q{bit}"), one, qn, q)?;
                nand2(&mut b, format!("qn{bit}"), zero, q, qn)?;
                // "Done" of two bits in one gate: with active-low reports, an AND-OR-invert
                // gate is high when one report of each bit is low. One level less on the way
                // to the end of the access than a gate per bit.
                match done_pair.take() {
                    None if bit + 1 < width => done_pair = Some((zero, one)),
                    None => done.push((b.nand(zone, &format!("done{bit}"), &[zero, one])?, zone)),
                    Some((zero0, one0)) => {
                        let out = b.named(&format!("donep{}", bit / 2));
                        b.cell(
                            "aoi22",
                            zone,
                            &format!("donep{}", bit / 2),
                            &[
                                ("a1", zero0),
                                ("a2", one0),
                                ("b1", zero),
                                ("b2", one),
                                ("y", out),
                            ],
                        )?;
                        done.push((out, zone));
                    }
                }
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
        let low = b.named("ref_lo");
        b.cell("tielo", ref_zone, "ref_lo", &[("y", low)])?;
        // Their drivers never carry data, so they need no guard: they follow `n_pre` itself,
        // and after a write the references are back before the data bitlines are.
        let ref_pre = b.gate("buf", "x", corner, "ref_pre", &[pre])?;
        let ref_te = b.inv(ref_zone, "ref_te", ref_pre)?;
        let mut ref_done = Vec::new();
        for k in 0..reference_columns {
            let c = columns + k;
            let blt = b.named(&format!("blt{c}"));
            let blc = b.named(&format!("blc{c}"));
            bit_lines.push((blt, blc));
            b.cell(
                bl_role,
                ref_zone,
                &format!("dt{c}"),
                &[("a", low), ("enable_n", ref_te), ("z", blt)],
            )?;
            b.cell(
                bl_role,
                ref_zone,
                &format!("dc{c}"),
                &[("a", low), ("enable_n", ref_te), ("z", blc)],
            )?;
            ref_done.push((blt, blc));
        }
        // Two reference columns report through one AND-OR-invert gate straight from their
        // bitlines (high when one bitline of each has fallen): the completion, and after the
        // access its clearing, do not wait for a gate per column and a tree.
        let refs_done = if let [(t0, c0), (t1, c1)] = ref_done[..] {
            let done = b.named("refdone");
            b.cell(
                "aoi22",
                ref_zone,
                "refdone",
                &[("a1", t0), ("a2", c0), ("b1", t1), ("b2", c1), ("y", done)],
            )?;
            done
        } else {
            let mut each = Vec::with_capacity(ref_done.len());
            for (k, (blt, blc)) in ref_done.iter().enumerate() {
                each.push((
                    b.nand(ref_zone, &format!("rdone{k}"), &[*blt, *blc])?,
                    ref_zone,
                ));
            }
            let (refs, refs_low) = b.all_true(ref_zone, "refdone", &each, false, usize::MAX)?;
            if refs_low {
                b.inv(ref_zone, "refdone_n", refs)?
            } else {
                refs
            }
        };
        // The reference columns stand at the far end of the array. In a wide memory their
        // report crosses the macro to the control corner: a strong buffer sends it (measured
        // without one on 130 columns: 1.2 ns from the reference bitlines to the report).
        let refs_done = if columns > WIDE_COLUMNS {
            b.gate("buf8", "x", ref_zone, "refdone_far", &[refs_done])?
        } else {
            refs_done
        };
        let write_timer = hold_s.as_mut().map(|h| h.take(width - 1));
        (bit_lines, done, done_low, refs_done, write_timer)
    };

    // ---- completion -----------------------------------------------------------------------------------
    // A read is done when every bit is; a write when the reference columns are.
    let read_pending = if reads {
        // The reports of a wide array are reduced in groups of neighbours.
        let group = if columns > WIDE_COLUMNS {
            let columns_per_report = columns / (done.len() as u32).max(1);
            (GROUP_COLUMNS / columns_per_report.max(1)).max(1) as usize
        } else {
            usize::MAX
        };
        let (all, all_low) = b.all_true(corner, "alldone", &done, done_low, group)?;
        Some(match (kind, all_low) {
            (Some((we_q, _)), true) => {
                // NOT (writing OR all done), with "all done" active low.
                let out = b.named("pending");
                b.cell(
                    "nor2b",
                    corner,
                    "pending",
                    &[("a", we_q), ("b_n", all), ("y", out)],
                )?;
                out
            }
            (Some((we_q, _)), false) => b.nor(corner, "pending", &[we_q, all])?,
            // A port that only reads: pending until all are done.
            (None, true) => all,
            (None, false) => b.inv(corner, "pending", all)?,
        })
    } else {
        None
    };
    // The reference columns start to fall with the word line; the data of a write reaches
    // its bitlines later, when the hold on the driver inputs is released. So a write is
    // complete when the references are done and the hold has been off, at the bit that
    // gets it last, for two delay cells (`done_delay_cells` adds to that): the time a
    // driver takes to move a bitline and a cell to follow it. The references tell that the
    // word line has been on that long; on a tall array they are the later of the two.
    let write_done = match write_timer {
        Some(timer) => {
            let mut held = timer;
            for i in 0..2 + options.done_delay_cells {
                held = b.gate("delay1", "x", corner, &format!("wdone_d{i}"), &[held])?;
            }
            Some(match kind {
                Some((we_q, _)) => b.nand(corner, "wdone", &[we_q, held])?,
                None => b.inv(corner, "wdone", held)?,
            })
        }
        None => None,
    };
    // Complete: in an access, the references done, a write done, and no read pending. The
    // first three are early in a read and are combined first; the last gate takes the
    // read, which is what a cycle waits for, and drives `n_pre` and the word-line enables
    // of every row.
    let early = match write_done {
        Some(write_done) => b.gate("and3", "x", corner, "early", &[refs_done, write_done, run])?,
        None => b.gate("and2s", "x", corner, "early", &[refs_done, run])?,
    };
    match read_pending {
        Some(pending) => b.cell(
            "nand2b2",
            corner,
            "rstb",
            &[("a_n", pending), ("b", early), ("y", rstb)],
        )?,
        // A port that only writes waits for no read.
        None => b.cell("inv2", corner, "rstb", &[("a", early), ("y", rstb)])?,
    };

    b.prefix.clear();
    Ok((
        b,
        PortLines {
            bit_lines,
            word_lines,
            row_spines,
        },
    ))
}

/// What the drawn periphery takes from the rest of a port's logic.
struct DrawnPlan<'k> {
    options: SramOptions,
    kit: &'k rustsram_tech::BitcellKit,
    rows: u32,
    width: u32,
    mux: u32,
    masked: bool,
    granule: u32,
    /// High while no access runs.
    pre: NetId,
    /// High while an access runs.
    run: NetId,
    /// Low while the access is being completed.
    rstb: NetId,
    /// The latched write enable and its complement.
    kind: Option<(NetId, NetId)>,
    /// High during a write access.
    wr: Option<NetId>,
    /// The role of a word-line driver, which the replica word line copies.
    wl_role: &'static str,
    /// The second input of the row enables, to be driven here: `rstb` and not the sense
    /// enable. `None` where the enable goes into the predecoder (four decode groups).
    wl_go: Option<NetId>,
    /// Keep the columns an access does not select precharged (cells with two ports).
    hold_unselected: bool,
}

/// The columns of a port with the drawn periphery (docs/drawn-periphery.md).
///
/// Per column, `rs_pm` precharges and equalises the bitlines while `PCHB` is low and
/// connects them to the bit's write lines while `WSEL` is high, and `rs_rm` connects them to
/// the bit's data lines while `RSELB` is low. The read multiplexers follow the decoded
/// column select, which the latches settle before the clock edge: the selected column's
/// data lines are precharged through its bitlines, and no multiplexer switches when the
/// word line rises. Per bit, the sense amplifier `rs_sa` resolves the data lines when the
/// sense enable rises; its outputs, gated by the enable, set the same set-reset latch as
/// the gate-sensed slices. Write data drives `DW`/`DWB` low through strong inverters (both
/// high where the mask leaves the bit out).
///
/// The sense enable comes from the first reference column: `k` drawn replicas of the
/// cell's read path pull each of its bitlines while the replica word line is on, the
/// selected row's own reference cell pulls one of them, and a NAND reports the first to
/// fall. Returns the bitlines (data columns, then reference columns), the done reports,
/// whether they are active low, the reference report and the signal a write's completion
/// is timed from (high until the write may end).
#[allow(clippy::type_complexity)]
fn drawn_columns<F>(
    b: &mut Builder<'_>,
    plan: DrawnPlan<'_>,
    csel: &[NetId],
    din: &[NetId],
    mask: &[NetId],
    dout: &[NetId],
    latch: &mut F,
) -> Result<
    (
        Vec<(NetId, NetId)>,
        Vec<(NetId, Zone)>,
        bool,
        NetId,
        Option<NetId>,
    ),
    GenError,
>
where
    F: FnMut(&mut Builder<'_>, Zone, &str, NetId, Option<u32>) -> Result<NetId, GenError>,
{
    let DrawnPlan {
        options,
        kit,
        rows,
        width,
        mux,
        masked,
        granule,
        pre,
        run,
        rstb,
        kind,
        wr,
        wl_role,
        wl_go,
        hold_unselected,
    } = plan;
    let corner = Zone::Corner;
    let column = |bit: u32| Zone::Column { bit };
    let ref_zone = column(width);
    let (we_q, we_qb) =
        kind.ok_or_else(|| GenError::Internal("drawn periphery without a write enable".into()))?;
    let wr = wr.ok_or_else(|| GenError::Internal("drawn periphery without writes".into()))?;
    if csel.len() != mux as usize {
        return Err(GenError::Internal(format!(
            "{} column selects for mux {mux}",
            csel.len()
        )));
    }
    let columns = width * mux;
    let reference_columns = kit.block_columns;

    // Precharge while no access runs; after a write one delay cell later, when the write
    // multiplexers are off.
    let pre_d = b.gate("delay1", "x", corner, "pre_d0", &[pre])?;
    let pchb = b.named("pchb");
    b.cell(
        "oai21",
        corner,
        "pchb",
        &[("a1", pre_d), ("a2", we_qb), ("b1", pre), ("y", pchb)],
    )?;
    let pchb_root = b.gate("buf8", "x", corner, "pchb_root", &[pchb])?;
    // Which precharge a column takes: `Shared` one tree for all, the reference zone its
    // last slice; `PerSelect` (a cell with two ports) a tree per select line, low unless
    // an access runs and selects the column (`pchb AND csel`), and the reference columns a
    // tree of their own. A cell with two ports must not see a floating bitline of one port
    // while the other port writes it (the comment on `hold_unselected` in `build_port`):
    // here the unselected columns of each bit stay on their precharge, and only the
    // selected one floats (read) or takes the write lines (write; a bit the mask leaves
    // out holds both write lines high). The selected tree alone switches in an access.
    enum Precharge {
        Shared(Spread),
        PerSelect(Vec<Spread>, Vec<Fan>),
    }
    let mut precharge = if hold_unselected {
        let mut trees = Vec::with_capacity(mux as usize);
        for (k, line) in csel.iter().enumerate() {
            let pk = b.gate("and2", "x", corner, &format!("pchb{k}"), &[pchb, *line])?;
            let pk_root = b.gate("buf8", "x", corner, &format!("pchb{k}_root"), &[pk])?;
            trees.push(b.spread(&format!("pchb{k}"), pk_root, width, 1)?);
        }
        let refs = b.tree(
            "pchbr",
            pchb_root,
            &[(ref_zone, reference_columns as usize)],
            false,
        )?;
        Precharge::PerSelect(trees, refs)
    } else {
        // One more slice: the reference zone.
        Precharge::Shared(b.spread("pchb", pchb_root, width + 1, mux as usize)?)
    };
    let mut pchb_of = |bit: u32, k: u32| -> NetId {
        match &mut precharge {
            Precharge::Shared(s) => s.take(bit),
            Precharge::PerSelect(_, refs) if bit == width => refs[0].take(),
            Precharge::PerSelect(trees, _) => trees[k as usize].take(bit),
        }
    };
    let mut rselb_s = Vec::with_capacity(mux as usize);
    let mut wsel_s = Vec::with_capacity(mux as usize);
    for (k, line) in csel.iter().enumerate() {
        rselb_s.push(b.spread_with(&format!("rselb{k}"), *line, width, 1, true)?);
        let ws = b.gate("and2", "x", corner, &format!("cwsel{k}"), &[wr, *line])?;
        let ws_root = b.gate("buf8", "x", corner, &format!("cwsel{k}_root"), &[ws])?;
        wsel_s.push(b.spread(&format!("cwsel{k}"), ws_root, width, 1)?);
    }

    // ---- reference column: replica word line, replica stacks, detector ----
    let k = replica_stacks(rows);
    let rep_role = format!("rep{k}");
    // The replica word line takes a word line's way (enable, decoder gate, driver), one
    // delay cell later: the replicas never start before the cells. It ends with the word
    // lines (`wlgo`): its bitlines are below the detector's threshold by then and stay
    // there until the precharge, and with less swing they come back sooner.
    // Only its start waits for the delay cell: `on` (an access runs and the word lines are
    // to be on) and its delayed copy meet in a NAND of drive two, so that the replica ends
    // three gates after `wlgo` or `run` falls (through the delay it ended 0.8 ns after
    // `wlgo` on 64x64 at the slow corner, its bitlines all the way down). A NAND3 of drive
    // one with the delay on `run` drove the word-line driver's input too slowly: the
    // replica started 0.7 ns later.
    let on = b.gate("and2", "x", corner, "rwl_on", &[run, wl_go.unwrap_or(rstb)])?;
    let on_d = b.gate("delay1", "x", corner, "rwl_d", &[on])?;
    let r1 = b.named("rwl_sel");
    b.cell(
        "nand2s",
        corner,
        "rwl_sel",
        &[("a", on), ("b", on_d), ("y", r1)],
    )?;
    let rwl = b.named("rwl");
    b.cell(wl_role, ref_zone, "rwl", &[("a", r1), ("y", rwl)])?;
    let lo = b.named("ref_lo");
    b.cell("tielo", ref_zone, "ref_lo", &[("y", lo)])?;
    let hi = b.named("ref_hi");
    b.cell("tiehi", ref_zone, "ref_hi", &[("y", hi)])?;
    let mut refs: Vec<(NetId, NetId)> = Vec::new();
    for j in 0..reference_columns {
        let c = columns + j;
        let blt = b.named(&format!("blt{c}"));
        let blc = b.named(&format!("blc{c}"));
        // The reference bitlines carry what a data bitline carries: precharge, write and
        // read multiplexers (both off).
        b.cell(
            "pm",
            ref_zone,
            &format!("pm{c}"),
            &[
                ("blt", blt),
                ("blc", blc),
                ("pchb", pchb_of(width, 0)),
                ("wsel", lo),
                ("dw", hi),
                ("dwb", hi),
            ],
        )?;
        let dl = b.named(&format!("rdl{j}"));
        let dlb = b.named(&format!("rdlb{j}"));
        b.cell(
            "rm",
            ref_zone,
            &format!("rm{c}"),
            &[
                ("blt", blt),
                ("blc", blc),
                ("rselb", hi),
                ("dl", dl),
                ("dlb", dlb),
            ],
        )?;
        refs.push((blt, blc));
    }
    let (rt, rc) = refs[0];
    // The replicas' pull-down gates are held high by the reference zone's tie cell.
    b.cell(
        &rep_role,
        ref_zone,
        "rept",
        &[("rbl", rt), ("rwl", rwl), ("hi", hi)],
    )?;
    b.cell(
        &rep_role,
        ref_zone,
        "repc",
        &[("rbl", rc), ("rwl", rwl), ("hi", hi)],
    )?;
    let refdone = b.nand(ref_zone, "refdone", &[rt, rc])?;
    let refs_done = if columns > WIDE_COLUMNS {
        b.gate("buf8", "x", ref_zone, "refdone_far", &[refdone])?
    } else {
        refdone
    };
    // The sense enable: in a read, when the reference reports.
    let rd = b.nor(corner, "rd", &[pre, we_q])?;
    let sae = b.gate("and2", "x", corner, "sae", &[refs_done, rd])?;
    // The row enables: `rstb` and not the sense enable. Its way to the word line (enable,
    // decoder gate, driver) is about as long as the sense enable's to the amplifiers; a
    // bitline that stops a little before its amplifier fires keeps its difference.
    if let Some(go) = wl_go {
        b.cell(
            "nor2b",
            corner,
            "wlgo",
            &[("a", sae), ("b_n", rstb), ("y", go)],
        )?;
    }
    let sae_root = b.gate("buf8", "x", corner, "sae_root", &[sae])?;
    // Three sinks per bit: the amplifier and the two gates that pass its decision on.
    let mut sae_s = b.spread("sae", sae_root, width, 3)?;

    // ---- write data drivers ----
    let bitline_f = f64::from(rows) * kit.bitline_load_f + kit.bitline_base_f;
    let (dw_role, dw_copies) = b.driver(
        &WORDLINE_DRIVERS,
        bitline_f / options.bitline_effort.max(1.0),
    )?;

    // ---- bit slices ----
    let mut bit_lines: Vec<(NetId, NetId)> =
        Vec::with_capacity((columns + reference_columns) as usize);
    let mut done: Vec<(NetId, Zone)> = Vec::with_capacity(width as usize);
    let mut mq: Option<NetId> = None;
    for bit in 0..width {
        let zone = column(bit);
        let d = *din
            .get(bit as usize)
            .ok_or_else(|| GenError::Internal(format!("bit {bit}: no data input")))?;
        let dq = latch(b, zone, &format!("dq{bit}"), d, Some(bit))?;
        if masked && bit % granule == 0 {
            let g = bit / granule;
            mq = Some(latch(
                b,
                zone,
                &format!("mq{g}"),
                mask[g as usize],
                Some(bit),
            )?);
        }
        // x low leaves its write line high; DW low writes 0, DWB low writes 1.
        let (xt, xc) = match (masked, mq) {
            (true, Some(m)) => {
                let dqb = b.inv(zone, &format!("dqb{bit}"), dq)?;
                (
                    b.gate("and2", "x", zone, &format!("xt{bit}"), &[m, dqb])?,
                    b.gate("and2", "x", zone, &format!("xc{bit}"), &[m, dq])?,
                )
            }
            _ => (b.inv(zone, &format!("xt{bit}"), dq)?, dq),
        };
        let dw = b.named(&format!("dw{bit}"));
        let dwb = b.named(&format!("dwb{bit}"));
        for (x, line, tag) in [(xt, dw, "dw"), (xc, dwb, "dwb")] {
            for c in 0..dw_copies {
                b.cell(
                    dw_role,
                    zone,
                    &format!("{tag}{bit}_c{c}"),
                    &[("a", x), ("y", line)],
                )?;
            }
        }
        let dl = b.named(&format!("dl{bit}"));
        let dlb = b.named(&format!("dlb{bit}"));
        for k in 0..mux {
            let c = bit * mux + k;
            let blt = b.named(&format!("blt{c}"));
            let blc = b.named(&format!("blc{c}"));
            bit_lines.push((blt, blc));
            b.cell(
                "pm",
                zone,
                &format!("pm{c}"),
                &[
                    ("blt", blt),
                    ("blc", blc),
                    ("pchb", pchb_of(bit, k)),
                    ("wsel", wsel_s[k as usize].take(bit)),
                    ("dw", dw),
                    ("dwb", dwb),
                ],
            )?;
            b.cell(
                "rm",
                zone,
                &format!("rm{c}"),
                &[
                    ("blt", blt),
                    ("blc", blc),
                    ("rselb", rselb_s[k as usize].take(bit)),
                    ("dl", dl),
                    ("dlb", dlb),
                ],
            )?;
        }
        // The amplifier's buffered outputs: `sz` high once it decides the cell holds 0
        // (the true data line fell), `so` for a 1.
        let sz = b.named(&format!("sz{bit}"));
        let so = b.named(&format!("so{bit}"));
        b.cell(
            "sa",
            zone,
            &format!("sa{bit}"),
            &[
                ("dl", dl),
                ("dlb", dlb),
                ("sae", sae_s.take(bit)),
                ("zero", sz),
                ("one", so),
            ],
        )?;
        // The reports, active low, wait for the sense enable: in a write the selected
        // column's data line follows its bitline, and the output must stay as it is.
        let zero_b = b.nand(zone, &format!("rz{bit}"), &[sz, sae_s.take(bit)])?;
        let one_b = b.nand(zone, &format!("ro{bit}"), &[so, sae_s.take(bit)])?;
        // A set-reset latch of two NANDs holds the output: a 0 sets `qn`, a 1 sets `q`.
        let q = b.named(&format!("q{bit}"));
        let qn = b.named(&format!("qn{bit}"));
        b.cell(
            "nand2",
            zone,
            &format!("q{bit}"),
            &[("a", one_b), ("b", qn), ("y", q)],
        )?;
        b.cell(
            "nand2",
            zone,
            &format!("qn{bit}"),
            &[("a", zero_b), ("b", q), ("y", qn)],
        )?;
        // One report per leaf of the sense enable, from its last bit (the farthest along the
        // leaf's wire): the bits of a leaf decide together, and the enable stays on for the
        // whole completion after the report (rstb, pre, rd, its tree: about 1 ns at the slow
        // corner), much longer than the bits of a leaf differ. A report from every bit made
        // a tree of three levels per 16 bits that took 1.15 ns on 64 bits.
        let cluster = sae_s.bits_per_cluster;
        if bit % cluster == cluster - 1 || bit == width - 1 {
            // High once either report fired.
            done.push((b.nand(zone, &format!("done{bit}"), &[zero_b, one_b])?, zone));
        }
        b.cell(
            "buf",
            zone,
            &format!("out{bit}"),
            &[("a", q), ("x", dout[bit as usize])],
        )?;
    }
    bit_lines.extend(refs);
    // The completion of a write is timed from a signal that is high while the write is not
    // yet done (as the hold signal of the gate-sensed slices): the reference report,
    // inverted.
    let not_yet = b.inv(corner, "refdone_b", refs_done)?;
    Ok((bit_lines, done, false, refs_done, Some(not_yet)))
}

/// Builds the netlist of an SRAM.
pub fn build(spec: &MemorySpec, tech: &Tech, options: SramOptions) -> Result<Sram, GenError> {
    spec.validate().map_err(|e| GenError::Spec(e.to_string()))?;
    if spec.product != Product::Sram {
        return Err(GenError::Spec(format!("{}: not an SRAM", spec.name)));
    }
    // One port logic per port of the cell. A memory with one write and one read port uses
    // the cell with two ports, the first for writing and the second for reading.
    let plans: &[PortPlan] = match spec.ports {
        Ports::Rw1 => &[PortPlan {
            pins: "",
            names: "",
            role: Role::ReadWrite,
        }],
        Ports::Rw2 => &[
            PortPlan {
                pins: "A_",
                names: "a_",
                role: Role::ReadWrite,
            },
            PortPlan {
                pins: "B_",
                names: "b_",
                role: Role::ReadWrite,
            },
        ],
        Ports::ReadWrite { read: 1, write: 1 } => &[
            PortPlan {
                pins: "W_",
                names: "w_",
                role: Role::Write,
            },
            PortPlan {
                pins: "R_",
                names: "r_",
                role: Role::Read,
            },
        ],
        other => {
            return Err(GenError::Spec(format!(
                "{}: port configuration {other} is not implemented for SRAM yet",
                spec.name
            )));
        }
    };
    if spec.registered_read {
        return Err(GenError::Spec(format!(
            "{}: the read data of an SRAM is held by its sense latches; registered_read is not an option",
            spec.name
        )));
    }
    let kit = if plans.len() == 1 {
        tech.bitcell_kit.as_ref()
    } else {
        tech.bitcell_kit_2p.as_ref()
    }
    .ok_or_else(|| {
        GenError::Tech(format!(
            "{}: no bitcell kit with {} port(s) per cell is described",
            tech.name,
            plans.len()
        ))
    })?;
    if kit.ports as usize != plans.len() {
        return Err(GenError::Tech(format!(
            "{}: the bitcell kit has {} port(s) per cell, the memory {}",
            tech.name,
            kit.ports,
            plans.len()
        )));
    }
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
    let mut b = Builder {
        d: Design::new(&spec.name, &tech.stdcells.power, &tech.stdcells.ground),
        tech,
        prefix: String::new(),
    };
    // ---- the ports and the array --------------------------------------------------------------------
    let mut bitline_pins: Vec<(String, NetId)> = Vec::new();
    let mut wordline_pins: Vec<(String, NetId)> = Vec::new();
    let mut row_spines = Vec::new();
    for (index, plan) in plans.iter().enumerate() {
        let (next, lines) = build_port(b, spec, kit, options, *plan)?;
        b = next;
        row_spines.extend(lines.row_spines);
        // The pins of the array are named by the ports of the cell, whatever the memory
        // calls the port that uses them.
        let of_cell = if plans.len() == 1 {
            ""
        } else {
            ["A_", "B_"][index]
        };
        for (c, (blt, blc)) in lines.bit_lines.iter().enumerate() {
            bitline_pins.push((format!("{of_cell}BLT_{c}"), *blt));
            bitline_pins.push((format!("{of_cell}BLC_{c}"), *blc));
        }
        for (r, wl) in lines.word_lines.iter().enumerate() {
            wordline_pins.push((format!("{of_cell}WL_{r}"), *wl));
        }
    }
    let mut pins = bitline_pins;
    pins.extend(wordline_pins);
    pins.push((tech.stdcells.power.clone(), b.d.vdd));
    pins.push((tech.stdcells.ground.clone(), b.d.vss));
    let mut sram = Sram {
        row_spines,
        design: b.d,
        rows,
        columns,
        reference_columns,
        mux,
        width,
        ports: plans.len() as u32,
        port_names: plans
            .iter()
            .map(|p| (p.pins.to_string(), p.names.to_string()))
            .collect(),
    };
    let cell = sram.array_cell();
    sram.design.blocks.push(Block {
        name: "u_array".into(),
        cell,
        kind: BlockKind::BitcellArray {
            rows,
            columns,
            reference_columns,
            ports: plans.len() as u32,
        },
        pins,
    });
    Ok(sram)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sram(spec: &str) -> Design {
        sram_with(spec, SramOptions::default())
    }

    fn sram_with(spec: &str, options: SramOptions) -> Design {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let tech = Tech::load(&root.join("tech/ihp-sg13g2.toml")).unwrap();
        let spec = MemorySpec::from_file(&root.join("specs").join(spec)).unwrap();
        build(&spec, &tech, options).unwrap().design
    }

    fn standard_cells() -> SramOptions {
        SramOptions {
            drawn: Some(false),
            ..SramOptions::default()
        }
    }

    #[test]
    fn the_critical_path_of_a_memory_with_two_ports_covers_both() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let tech = Tech::load(&root.join("tech/ihp-sg13g2.toml")).unwrap();
        let spec = MemorySpec::from_file(&root.join("specs/sram2p_64x8_mux4.toml")).unwrap();
        let d = build(&spec, &tech, SramOptions::default()).unwrap().design;
        let path = critical_path(&d, &tech, 4, &[0, 63], &[0, 7]).unwrap();
        // The outputs of both ports, the word lines of the other 14 rows of both ports,
        // and the completion of bits 1 to 6 of both ports (three gates of two bits each,
        // per port, or their reports).
        assert_eq!(
            path.keep_pins,
            ["A_DOUT[0]", "A_DOUT[7]", "B_DOUT[0]", "B_DOUT[7]"]
        );
        assert_eq!(path.rows, [0, 15]);
        let word_lines = path.ties.iter().filter(|(n, _)| n.contains("_wl")).count();
        assert_eq!(word_lines, 28);
        for port in ["n_a_", "n_b_"] {
            assert!(
                path.ties
                    .iter()
                    .any(|(n, _)| n.starts_with(port) && !n.contains("_wl"))
            );
        }
        // Every race of a port is named with its prefix.
        let races = setup_races_for(&d, "B_");
        assert!(!races.is_empty() && races.iter().all(|r| r.input.starts_with("B_")));
        assert!(
            races
                .iter()
                .all(|r| r.settle.iter().all(|n| n.starts_with("n_b_")))
        );
        let a: Vec<String> = setup_races_for(&d, "A_")
            .into_iter()
            .map(|r| r.input)
            .collect();
        assert!(a.contains(&"A_ADDR".to_string()), "{a:?}");
    }

    #[test]
    fn the_critical_path_of_a_one_read_one_write_memory_covers_both_ports() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let tech = Tech::load(&root.join("tech/ihp-sg13g2.toml")).unwrap();
        let spec = MemorySpec::from_file(&root.join("specs/sram1r1w_64x8_mux4.toml")).unwrap();
        let d = build(&spec, &tech, SramOptions::default()).unwrap().design;
        let path = critical_path(&d, &tech, 4, &[0, 63], &[0, 7]).unwrap();
        assert_eq!(path.keep_pins, ["R_DOUT[0]", "R_DOUT[7]"]);
        assert_eq!(path.rows, [0, 15]);
        // Both write-port (`n_w_wl*`) and read-port (`n_r_wl*`) unused word lines are tied low.
        let w_wl = path
            .ties
            .iter()
            .filter(|(n, _)| n.starts_with("n_w_wl"))
            .count();
        let r_wl = path
            .ties
            .iter()
            .filter(|(n, _)| n.starts_with("n_r_wl"))
            .count();
        assert_eq!(w_wl, 14);
        assert_eq!(r_wl, 14);
        assert!(
            path.ties
                .iter()
                .any(|(n, _)| n.starts_with("n_r_") && !n.starts_with("n_r_wl"))
        );
    }

    #[test]
    fn the_races_of_the_inputs_are_read_from_the_gates() {
        let races = setup_races(&sram_with("sram_64x16_mux4_byte_ce.toml", standard_cells()));
        let of = |input: &str| races.iter().find(|r| r.input == input).unwrap();
        assert_eq!(races.len(), 4, "{races:?}");
        // Address: decoded row lines against the word-line enable, select lines against the
        // write signal, the bitline gates against the read enable.
        let addr = of("ADDR");
        for net in ["n_r_pd0_0", "n_r_pd1_3", "n_csel0_l0_0", "n_st0", "n_sc30"] {
            assert!(
                addr.settle.iter().any(|n| n == net),
                "{net}: {:?}",
                addr.settle
            );
        }
        assert!(
            addr.enable
                .iter()
                .any(|(n, up)| n.starts_with("n_wlen") && *up)
        );
        assert!(
            addr.enable
                .iter()
                .any(|(n, up)| n.starts_with("n_wr") && *up)
        );
        assert!(
            addr.enable
                .iter()
                .any(|(n, up)| n.starts_with("n_sense") && *up)
        );
        assert!(
            !addr
                .settle
                .iter()
                .any(|n| n.starts_with("n_wlen") || n.starts_with("n_blt"))
        );
        // Write enable against the end of precharge; data against the end of the hold;
        // the mask of a byte against the write signal.
        assert_eq!(of("WE").settle, ["n_we_q", "n_we_qb"]);
        assert_eq!(of("WE").enable, [("n_pre".to_string(), false)]);
        assert_eq!(of("DIN").settle.len(), 16);
        assert!(
            of("DIN")
                .enable
                .iter()
                .all(|(n, up)| n.starts_with("n_hold") && !*up)
        );
        assert_eq!(of("MASK").settle, ["n_mq0", "n_mq1"]);
        assert!(
            of("MASK")
                .enable
                .iter()
                .all(|(n, up)| n.starts_with("n_wr") && *up)
        );

        // One word per row and no mask: no select lines, no mask; the read enable is
        // active low at the sensing gates of more than four columns.
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let tech = Tech::load(&root.join("tech/ihp-sg13g2.toml")).unwrap();
        let spec = MemorySpec::from_toml(
            "name = \"s\"\nproduct = \"sram\"\npdk = \"ihp-sg13g2\"\nwords = 32\nwidth = 4\nports = \"1rw\"\ncolumn_mux = 1\n",
        )
        .unwrap();
        let plain = setup_races(&build(&spec, &tech, SramOptions::default()).unwrap().design);
        assert!(plain.iter().all(|r| r.input != "MASK"));
        let addr = plain.iter().find(|r| r.input == "ADDR").unwrap();
        assert!(
            addr.settle.iter().all(|n| n.starts_with("n_r_pd")),
            "{:?}",
            addr.settle
        );
        let wide = setup_races(&sram_with("scoreboard/rs_1p_256x8.toml", standard_cells()));
        let addr = wide.iter().find(|r| r.input == "ADDR").unwrap();
        assert!(
            addr.enable
                .iter()
                .any(|(n, up)| n.starts_with("n_sense") && !*up)
        );
        assert!(wide.iter().any(|r| r.input == "MASK"));
        // A design that is not an SRAM has none.
        assert!(setup_races(&Design::new("x", "VDD", "VSS")).is_empty());
    }

    #[test]
    fn a_two_port_macro_opens_its_latches_only_when_enabled() {
        // Two ports with a chip enable: each port's latches open through `open_ce`, and the
        // chip enable races what the latches pass on.
        let d = sram_with("scoreboard2p/rs_2p_256x16.toml", SramOptions::default());
        for (unit, port) in [("u_a_", "A_"), ("u_b_", "B_")] {
            let gate = d
                .insts
                .iter()
                .find(|i| i.name == format!("{unit}open_ce"))
                .unwrap_or_else(|| panic!("{unit}open_ce"));
            let nets: Vec<&str> = gate
                .pins
                .iter()
                .map(|(_, n)| d.nets[n.0 as usize].as_str())
                .collect();
            assert!(nets.contains(&format!("{port}CE").as_str()), "{nets:?}");
            let races = setup_races_for(&d, port);
            let of = |input: &str| {
                races
                    .iter()
                    .find(|r| r.input == format!("{port}{input}"))
                    .unwrap_or_else(|| panic!("{port}{input}: {races:?}"))
            };
            let (ce, addr) = (of("CE"), of("ADDR"));
            assert!(addr.settle.iter().all(|n| ce.settle.contains(n)));
            assert!(addr.enable.iter().all(|e| ce.enable.contains(e)));
        }
        // One port: unchanged by default, gated on request.
        let one = sram_with("sram_64x16_mux4_byte_ce.toml", SramOptions::default());
        assert!(!one.insts.iter().any(|i| i.name.ends_with("open_ce")));
        let gated = sram_with(
            "sram_64x16_mux4_byte_ce.toml",
            SramOptions {
                gate_latches: Some(true),
                ..SramOptions::default()
            },
        );
        assert!(gated.insts.iter().any(|i| i.name == "u_open_ce"));
        assert!(setup_races(&gated).iter().any(|r| r.input == "CE"));
    }

    #[test]
    fn the_races_of_the_drawn_periphery_are_read_from_its_cells() {
        // The default for a one-port macro with a column multiplexer.
        let races = setup_races(&sram("sram_64x16_mux4_byte_ce.toml"));
        let of = |input: &str| races.iter().find(|r| r.input == input).unwrap();
        assert_eq!(races.len(), 4, "{races:?}");
        // Address: decoded rows and the read multiplexers' selects against the word-line
        // enable, the select lines against the write signal.
        let addr = of("ADDR");
        for net in ["n_r_pd0_0", "n_csel0_root"] {
            assert!(
                addr.settle.iter().any(|n| n == net),
                "{net}: {:?}",
                addr.settle
            );
        }
        assert!(
            addr.settle.iter().any(|n| n.starts_with("n_rselb")),
            "{:?}",
            addr.settle
        );
        assert!(
            addr.enable
                .iter()
                .any(|(n, up)| n.starts_with("n_wlen") && *up)
        );
        assert!(addr.enable.iter().any(|(n, up)| n == "n_wr" && *up));
        assert!(
            !addr
                .settle
                .iter()
                .any(|n| n.starts_with("n_wlen") || n.starts_with("n_blt"))
        );
        assert_eq!(of("WE").settle, ["n_we_q", "n_we_qb"]);
        // Data and mask: the write data lines of every bit against the write selects.
        let din = of("DIN");
        assert_eq!(din.settle.len(), 32, "{:?}", din.settle);
        assert!(din.settle.iter().all(|n| n.starts_with("n_dw")));
        assert!(
            din.enable
                .iter()
                .all(|(n, up)| n.starts_with("n_cwsel") && *up)
        );
        assert_eq!(
            of("MASK"),
            &Race {
                input: "MASK".into(),
                ..din.clone()
            }
        );
    }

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
