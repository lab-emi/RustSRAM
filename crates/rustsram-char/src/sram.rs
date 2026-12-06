// SPDX-License-Identifier: Apache-2.0
//! Characterisation of a single-port SRAM at one corner.
//!
//! One simulation of the extracted netlist under a fixed stimulus of ten cycles gives:
//!
//! * the delay from the clock to every output that toggles, rising and falling, and the
//!   transition times of the outputs;
//! * the time the macro needs to be ready for the next access (*recovery*);
//! * the energy drawn in a read, a write and an idle cycle;
//! * the delays of the clock inside the macro: to the flip-flops, to the closing and to the
//!   opening of the data latches, and to the start of the access.
//!
//! The view is assembled from these and from the PDK's own cell library:
//!
//! * constraints of an input are those of the cell that captures it, shifted by the
//!   measured delay of the clock to that cell;
//! * the tables over clock transition and output load are the measured point, shifted by
//!   what the library says the clock buffer and the output cell do at other points;
//! * leakage is the sum of the library's cell values and the simulated leakage of the
//!   bitcells.
//!
//! What is derived is checked where it is cheap: one more simulation at another clock
//! transition and load is compared with the table (the *spot check*). The acceptance gate
//! then simulates the macro at the period and with the constraints the view states.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::path::Path;

use rustsram_gen::netlist::{BlockKind, Design, PortDir, PortKind};
use rustsram_gen::sram::Race;
use rustsram_spec::MemorySpec;
use rustsram_tech::{Corner, Tech};
use rustsram_verify::circuit::{self, Point, Prepared, Timeline, Vectors};
use rustsram_verify::extract::PostLayout;
use rustsram_verify::raw::Waveforms;
use rustsram_verify::reduce;
use rustsram_verify::simulator;
use rustsram_verify::tools::{self, Limits};
use rustsram_views::verilog;

use crate::liberty::CellLibrary;
use crate::model::{Arc, Characterisation, Constraint, DelayTable, Energy, Pin, SCHEMA};

/// Lower and upper threshold of a transition time, as in the PDK's cell library.
pub const SLEW_THRESHOLDS: (f64, f64) = (0.2, 0.8);
/// Factor on a measured time that becomes a requirement of the view (minimum period and
/// pulse widths): the measurement is one stimulus at one corner.
pub const GUARD: f64 = 1.1;

/// The set-up and hold time at a pin whose input a cell of the library captures, from the
/// cell's own set-up and hold, the delay of the clock to it (`early`, `late`) and the
/// transition of the clock there (`clock_transition`, 20 to 80 %).
///
/// The library measures set-up with hold relaxed and hold with set-up relaxed, at the 50 %
/// points. A run with both at once and the clock of the macro's own tree (the window run of
/// `rustsram verify`) failed with the times as the library gives them: on `rf_8x4_1r1w` at
/// the typical corner the write flip-flops took the value after the window when the input
/// changed 16 ps after their clock had passed half the supply (hold stated 127 ps, then
/// 180 ps; it passes at 230 ps). The clock leaf rises slowly (about 50 ps from 20 to 80 %)
/// and the cell takes the data later than the library's hold says. So the hold is the
/// clock's arrival plus its transition plus the cell's hold (a negative one counted as
/// zero), and both times carry [`GUARD`] towards the safe side.
pub fn captured_window(
    setup: f64,
    hold: f64,
    early: f64,
    late: f64,
    clock_transition: f64,
) -> (f64, f64) {
    (
        setup * GUARD - early / GUARD,
        (hold.max(0.0) + late + clock_transition) * GUARD,
    )
}
/// How much later than the latest of the outputs a critical path keeps the latest output
/// of the whole macro may be, as a fraction. On `sram_64x8_mux4` (first, middle and last
/// bit kept, five corners) it was 4.0 to 4.3 % later, while the kept outputs themselves
/// were within 0.5 % of the whole macro (`tests/sram_reduction.rs`).
pub const KEPT_OUTPUT_SPREAD: f64 = 0.05;
/// Clock transition times of the tables, in seconds (rail to rail ramp times are these
/// divided by the distance of the thresholds).
pub(crate) const TRANSITIONS_S: [f64; 3] = [20e-12, 100e-12, 400e-12];
/// Output loads of the tables in farads.
pub(crate) const LOADS_F: [f64; 4] = [1e-15, 5e-15, 20e-15, 60e-15];

/// What kind of cycle a clock edge starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cycle {
    /// The memory is not enabled (or, without a chip enable, reads).
    Idle,
    /// A write.
    Write,
    /// A read.
    Read,
}

/// The ports a characterisation run uses, by the prefixes of their pins.
///
/// A memory with one read/write port has one run (both prefixes empty). One with two
/// read/write ports has a run per port, the other port's clock held low so that it does
/// nothing. One with a write port and a read port has one run that writes through the
/// first and reads through the second, both clocked by the same waveform.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PortSel {
    /// Prefix of the pins of the port that writes.
    pub writer: String,
    /// Prefix of the pins of the port that reads.
    pub reader: String,
    /// Clock pins held low during the run.
    pub held: Vec<String>,
}

impl PortSel {
    /// The runs a design needs, from its clock pins.
    pub fn of(design: &Design) -> Vec<PortSel> {
        let clock = |name: &str| {
            design
                .ports
                .iter()
                .any(|p| p.name == name && p.kind == PortKind::Clock)
        };
        let sel = |writer: &str, reader: &str, held: &[&str]| PortSel {
            writer: writer.into(),
            reader: reader.into(),
            held: held.iter().map(|h| h.to_string()).collect(),
        };
        if clock("A_CLK") && clock("B_CLK") {
            vec![sel("A_", "A_", &["B_CLK"]), sel("B_", "B_", &["A_CLK"])]
        } else if clock("W_CLK") && clock("R_CLK") {
            vec![sel("W_", "R_", &[])]
        } else {
            vec![sel("", "", &[])]
        }
    }

    /// The clock of the port that reads: the outputs are timed from it.
    pub fn clock(&self) -> String {
        format!("{}CLK", self.reader)
    }

    /// The clock of the port that writes.
    pub fn write_clock(&self) -> String {
        format!("{}CLK", self.writer)
    }

    /// The clock an input pin of the run is captured with: that of its own port.
    pub fn clock_of(&self, pin: &str) -> String {
        if self.writer != self.reader && pin.starts_with(&self.writer) {
            self.write_clock()
        } else {
            self.clock()
        }
    }

    /// Whether a pin belongs to a port of the run.
    pub fn owns(&self, pin: &str) -> bool {
        pin.starts_with(&self.writer) || pin.starts_with(&self.reader)
    }

    /// The prefixes of the run's ports, each once.
    pub fn prefixes(&self) -> Vec<String> {
        let mut out = vec![self.writer.clone()];
        if self.reader != self.writer {
            out.push(self.reader.clone());
        }
        out
    }
}

/// The stimulus of a characterisation run and what the model expects of it.
#[derive(Clone, Debug)]
pub struct Stimulus {
    /// Inputs and expected outputs per cycle.
    pub vectors: Vectors,
    /// Kind of each cycle.
    pub kinds: Vec<Cycle>,
    /// The clock the outputs are timed from.
    pub clock: String,
}

/// The fixed stimulus: idle; write word `a` and word `b` with complementary patterns; read
/// `a`, `b`, `a` (every output falls and rises); write the other pattern to `a`; read it;
/// two idle cycles. Without a chip enable the idle cycles are reads of `a`. Writes go
/// through the writing port of `sel`, reads through its reading port; every other input
/// stays low. A reading port of its own without a chip enable reads in every cycle: in a
/// write it reads the other word of the two, since a read of the word being written
/// collides (the behavioural model: the read data and the word are then unknown). On
/// `sram1r1w_64x8_mux4` it read the word being written, and the circuit gave the new data at
/// the slow corner where the stimulus expected the old (2026-11-13).
pub fn stimulus(spec: &MemorySpec, design: &Design, a: u32, b: u32, sel: &PortSel) -> Stimulus {
    let signal = |dir: PortDir| -> Vec<String> {
        design
            .ports
            .iter()
            .filter(|p| p.dir == dir && p.kind == PortKind::Signal)
            .map(|p| p.name.clone())
            .collect()
    };
    let (inputs, outputs) = (signal(PortDir::Input), signal(PortDir::Output));
    let width = spec.width as usize;
    let pattern: Vec<bool> = (0..width).map(|i| i % 2 == 0).collect();
    let inverse: Vec<bool> = pattern.iter().map(|b| !b).collect();
    // (kind, word, data)
    // An idle cycle needs a way to keep the reading port from reading.
    let reader_has_ce = design
        .ports
        .iter()
        .any(|p| p.name == format!("{}CE", sel.reader));
    let idle = if spec.chip_enable && reader_has_ce {
        Cycle::Idle
    } else {
        Cycle::Read
    };
    let same = sel.writer == sel.reader;
    let reads_always = !same && !reader_has_ce;
    let plan: [(Cycle, u32, &Vec<bool>); 10] = [
        (idle, a, &pattern),
        (Cycle::Write, a, &pattern),
        (Cycle::Write, b, &inverse),
        (Cycle::Read, a, &pattern),
        (Cycle::Read, b, &pattern),
        (Cycle::Read, a, &pattern),
        (Cycle::Write, a, &inverse),
        (Cycle::Read, a, &pattern),
        (idle, a, &pattern),
        (idle, a, &pattern),
    ];
    let mut memory: BTreeMap<u32, Vec<bool>> = BTreeMap::new();
    let mut held: Option<Vec<bool>> = None;
    let mut cycles = Vec::with_capacity(plan.len());
    let mut kinds = Vec::with_capacity(plan.len());
    for (kind, word, data) in plan {
        let read_word = match (reads_always, kind) {
            (true, Cycle::Write) if word == a => b,
            (true, Cycle::Write) => a,
            _ => word,
        };
        let ins: Vec<bool> = inputs
            .iter()
            .map(|full| {
                // The pin without the prefix of its port, and what the port does here.
                let (name, writes, reads) = if let Some(n) = full.strip_prefix(&sel.writer) {
                    (n, true, same)
                } else if let Some(n) = full.strip_prefix(&sel.reader) {
                    (n, false, true)
                } else {
                    // A port that is not part of the run stays low.
                    return false;
                };
                let bit = |prefix: &str| -> Option<usize> {
                    name.strip_prefix(prefix)?
                        .strip_suffix(']')?
                        .parse::<usize>()
                        .ok()
                };
                if name == "CE" {
                    match (writes, reads) {
                        (true, true) => kind != Cycle::Idle,
                        (false, _) => kind == Cycle::Read,
                        (true, false) => kind == Cycle::Write,
                    }
                } else if name == "WE" {
                    kind == Cycle::Write
                } else if let Some(i) = bit("ADDR[") {
                    ((if writes { word } else { read_word }) >> i) & 1 == 1
                } else if let Some(i) = bit("DIN[") {
                    data[i]
                } else {
                    // A mask bit: every write of the stimulus writes the whole word, and
                    // the mask is off in the other cycles, so that it changes.
                    kind == Cycle::Write
                }
            })
            .collect();
        match kind {
            Cycle::Write => {
                memory.insert(word, data.clone());
                if reads_always {
                    held = memory.get(&read_word).cloned();
                }
            }
            Cycle::Read => held = memory.get(&word).cloned(),
            Cycle::Idle => {}
        }
        let outs: Vec<Option<bool>> = outputs
            .iter()
            .map(|full| {
                let i: usize = full
                    .strip_prefix(&sel.reader)?
                    .strip_prefix("DOUT[")
                    .and_then(|r| r.strip_suffix(']'))
                    .and_then(|r| r.parse().ok())?;
                held.as_ref().map(|h| h[i])
            })
            .collect();
        cycles.push((ins, outs));
        kinds.push(kind);
    }
    Stimulus {
        vectors: Vectors {
            inputs,
            outputs,
            cycles,
            held_clocks: sel.held.clone(),
        },
        kinds,
        clock: sel.clock(),
    }
}

/// What one run measured, in seconds and joules.
#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct Measured {
    /// Latest clock-to-output delay of a rising output.
    pub rise_s: f64,
    /// Latest clock-to-output delay of a falling output.
    pub fall_s: f64,
    /// Longest transition of a rising output.
    pub rise_transition_s: f64,
    /// Longest transition of a falling output.
    pub fall_transition_s: f64,
    /// Outputs whose delay was measured.
    pub outputs: usize,
    /// Latest return of an observed net to idle after a clock edge.
    pub recovery_s: f64,
    /// Mean energy of a cycle by kind (`read`, `write`, `idle`).
    pub energy_j: BTreeMap<String, f64>,
    /// Earliest and latest arrival of the clock at a flip-flop.
    pub clock_to_flop_s: Option<(f64, f64)>,
    /// Earliest and latest closing of a data latch after the rising clock edge.
    pub clock_to_close_s: Option<(f64, f64)>,
    /// Latest opening of a data latch after the falling clock edge of an idle phase.
    pub clock_to_open_s: Option<f64>,
    /// Latest start of an access (end of the precharge phase) after the rising clock edge.
    pub clock_to_busy_s: Option<f64>,
    /// Longest transition of the clock at a flip-flop or latch.
    pub internal_transition_s: f64,
    /// Per input with a race (see `rustsram_gen::sram::setup_races`): the latest settling
    /// of a net after a change of the input, and the earliest edge of an enable after
    /// the rising clock edge.
    pub races: BTreeMap<String, RaceTimes>,
    /// The clock periods at which the stimulus was simulated again, in seconds, and
    /// whether it was answered correctly; empty without a period scan.
    pub period_scan: Vec<(f64, bool)>,
    /// Wall-clock seconds of the simulator.
    pub wall_s: f64,
}

/// The shortest period of a scan that passes with every longer one passing, and the
/// longest that fails.
pub fn shortest_passing(scan: &[(f64, bool)]) -> (Option<f64>, Option<f64>) {
    let mut points: Vec<(f64, bool)> = scan.to_vec();
    points.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut shortest = None;
    for (period, pass) in points.iter().rev() {
        if !*pass {
            break;
        }
        shortest = Some(*period);
    }
    let failing = points
        .iter()
        .filter(|(_, pass)| !*pass)
        .map(|(p, _)| *p)
        .next_back();
    (shortest, failing)
}

/// The two times of a race, in seconds.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize)]
pub struct RaceTimes {
    /// Latest change of a settle net after a change of the input.
    pub settle_s: f64,
    /// Earliest edge of an enable net after the rising clock edge of an access.
    pub enable_s: f64,
}

impl RaceTimes {
    /// The set-up time the race asks for: the input has to change this long before the
    /// clock edge for its nets to be settled when the enable arrives, with [`GUARD`] on
    /// both times.
    pub fn setup_s(&self) -> f64 {
        self.settle_s * GUARD - self.enable_s / GUARD
    }
}

/// The nets of the netlist that carry the clock to the capturing cells, by role.
#[derive(Clone, Debug, Default)]
pub struct ClockNets {
    /// Clock nets of the flip-flops.
    pub flops: Vec<String>,
    /// Gate nets of the latches.
    pub latches: Vec<String>,
    /// The nets that are high in the precharge phase, one per port of the run.
    pub precharge: Vec<String>,
}

/// Finds the clock nets of the ports `prefixes` (prefixes of their pins) of a design by
/// the cells its technology binds to the roles.
pub fn clock_nets(design: &Design, tech: &Tech, prefixes: &[String]) -> ClockNets {
    let mut out = ClockNets::default();
    let role_net = |role: &str, pin: &str, list: &mut Vec<String>| {
        let Ok(binding) = tech.role(role) else {
            return;
        };
        let Some(pin) = binding.pins.get(pin) else {
            return;
        };
        let own = |name: &str| {
            prefixes
                .iter()
                .any(|p| name.starts_with(&format!("u_{}", p.to_lowercase())))
        };
        for inst in design
            .insts
            .iter()
            .filter(|i| i.cell == binding.cell && own(&i.name))
        {
            if let Some((_, net)) = inst.pins.iter().find(|(p, _)| p == pin) {
                let name = &design.nets[net.0 as usize];
                if !list.contains(name) {
                    list.push(name.clone());
                }
            }
        }
    };
    let flop = if tech.stdcells.roles.contains_key("dffn") {
        "dffn"
    } else {
        "dff"
    };
    role_net(flop, "clk", &mut out.flops);
    role_net("latch", "gate", &mut out.latches);
    for p in prefixes {
        let name = format!("n_{}pre", p.to_lowercase());
        if design.find_net(&name).is_some() && !out.precharge.contains(&name) {
            out.precharge.push(name);
        }
    }
    out
}

/// The first time in `[from, to]` at which variable `var` crosses `level` in the given
/// direction.
pub(crate) fn first_crossing(
    w: &Waveforms,
    var: usize,
    level: f64,
    from: f64,
    to: f64,
    rising: bool,
) -> Option<f64> {
    w.crossings(var, level, from, to)
        .into_iter()
        .find(|(_, up)| *up == rising)
        .map(|(t, _)| t)
}

/// The last crossing of `level` in the given direction.
pub(crate) fn last_crossing(
    w: &Waveforms,
    var: usize,
    level: f64,
    from: f64,
    to: f64,
    rising: bool,
) -> Option<f64> {
    w.crossings(var, level, from, to)
        .into_iter()
        .filter(|(_, up)| *up == rising)
        .map(|(t, _)| t)
        .next_back()
}

/// Transition time of the last edge of the given direction in `[from, to]`, between the
/// two thresholds.
pub(crate) fn transition(
    w: &Waveforms,
    var: usize,
    vdd: f64,
    from: f64,
    to: f64,
    rising: bool,
) -> Option<f64> {
    let (lo, hi) = (SLEW_THRESHOLDS.0 * vdd, SLEW_THRESHOLDS.1 * vdd);
    let (t_lo, t_hi) = (
        last_crossing(w, var, lo, from, to, rising)?,
        last_crossing(w, var, hi, from, to, rising)?,
    );
    let t = if rising { t_hi - t_lo } else { t_lo - t_hi };
    (t > 0.0).then_some(t)
}

/// One characterisation run and its measurements.
#[allow(clippy::too_many_arguments)]
pub fn run(
    tech: &Tech,
    pdk_root: &Path,
    post: &PostLayout,
    dut: &Path,
    design: &Design,
    stimulus: &Stimulus,
    corner: &Corner,
    timeline: Timeline,
    observe: &[String],
    clocks: &ClockNets,
    races: &[Race],
    compared: Option<&[String]>,
    dir: &Path,
    limits: Limits,
) -> Result<Measured, String> {
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let point = Point {
        label: corner.name.clone(),
        corner: corner.clone(),
        section: corner.mos_section.clone(),
        seed: None,
    };
    let mut vectors = stimulus.vectors.clone();
    if let Some(kept) = compared {
        circuit::mask_outputs(&mut vectors, kept);
    }
    // Everything that is watched: the nets of the recovery and the clock nets that the
    // netlist still has.
    let present = |net: &String| post.internal(net).is_some();
    let mut saved: Vec<String> = observe.iter().filter(|n| present(n)).cloned().collect();
    let clock_list: Vec<String> = clocks
        .flops
        .iter()
        .chain(&clocks.latches)
        .chain(&clocks.precharge)
        .filter(|n| present(n))
        .cloned()
        .collect();
    let race_nets = races
        .iter()
        .flat_map(|r| r.settle.iter().chain(r.enable.iter().map(|(net, _)| net)));
    let mut have: std::collections::BTreeSet<String> = saved.iter().cloned().collect();
    for net in clock_list.iter().chain(race_nets.filter(|n| present(n))) {
        if have.insert(net.clone()) {
            saved.push(net.clone());
        }
    }
    let text = circuit::deck(
        tech,
        pdk_root,
        post,
        design,
        &vectors,
        &point,
        timeline,
        &dut.display().to_string(),
        &saved,
        None,
    )?;
    fs::write(dir.join("tb.spice"), text).map_err(|e| e.to_string())?;
    let log = dir.join("tb.log");
    let (w, ran) = simulator::transient(tech, pdk_root, dir, "tb.spice", "tb.raw", &log, limits)
        .map_err(|e| e.to_string())?;
    let vdd = corner.vdd;
    let watched: Vec<String> = observe.iter().filter(|n| present(n)).cloned().collect();
    let outcome = circuit::judge(
        &w,
        post,
        tech,
        &vectors,
        vdd,
        timeline,
        &corner.name,
        &watched,
    )?;
    if outcome.mismatches > 0 || outcome.checks == 0 {
        return Err(format!(
            "the characterisation stimulus is not answered correctly at {}: {} of {} samples wrong ({})",
            corner.name,
            outcome.mismatches,
            outcome.checks,
            outcome.first_mismatches.join(", ")
        ));
    }
    let n = vectors.cycles.len();
    let end = timeline.end(n);
    let window = |k: usize| {
        (
            timeline.edge(k),
            if k + 1 < n { timeline.edge(k + 1) } else { end },
        )
    };
    let mut m = Measured {
        wall_s: ran.wall_s,
        recovery_s: outcome.recovery_s.unwrap_or(0.0),
        ..Measured::default()
    };
    // ---- outputs ---------------------------------------------------------------------------
    for (j, port) in vectors.outputs.iter().enumerate() {
        let Some(node) = post.node(port) else {
            continue;
        };
        let Some(var) = w.index(&format!("v({node})")) else {
            continue;
        };
        let mut seen = false;
        for k in 1..n {
            let (Some(before), Some(now)) = (vectors.cycles[k - 1].1[j], vectors.cycles[k].1[j])
            else {
                continue;
            };
            if before == now {
                continue;
            }
            let (from, to) = window(k);
            let Some(t) = last_crossing(&w, var, vdd / 2.0, from, to, now) else {
                return Err(format!("{port} does not switch in cycle {k}"));
            };
            let slew = transition(&w, var, vdd, from, to, now)
                .ok_or_else(|| format!("{port}: no transition time in cycle {k}"))?;
            if now {
                m.rise_s = m.rise_s.max(t - from);
                m.rise_transition_s = m.rise_transition_s.max(slew);
            } else {
                m.fall_s = m.fall_s.max(t - from);
                m.fall_transition_s = m.fall_transition_s.max(slew);
            }
            seen = true;
        }
        m.outputs += usize::from(seen);
    }
    if m.outputs == 0 || m.rise_s <= 0.0 || m.fall_s <= 0.0 {
        return Err("no output showed both a rising and a falling edge".into());
    }
    // ---- energy ----------------------------------------------------------------------------
    // The window of a cycle starts before its inputs change and ends before those of the
    // next cycle do.
    let supply = w
        .index("i(vvdd)")
        .ok_or("i(vvdd) is not in the waveforms")?;
    let lead = 0.45 * timeline.period;
    let mut sums: BTreeMap<&str, (f64, u32)> = BTreeMap::new();
    for (k, kind) in stimulus.kinds.iter().enumerate().skip(1) {
        let (from, to) = (
            timeline.edge(k) - lead,
            timeline.edge(k) - lead + timeline.period,
        );
        if to > w.end() {
            continue;
        }
        let energy = -vdd * w.integral(supply, from, to);
        let name = match kind {
            Cycle::Read => "read",
            Cycle::Write => "write",
            Cycle::Idle => "idle",
        };
        let slot = sums.entry(name).or_insert((0.0, 0));
        slot.0 += energy;
        slot.1 += 1;
    }
    for (name, (sum, count)) in sums {
        m.energy_j.insert(name.to_string(), sum / f64::from(count));
    }
    // ---- the clock inside the macro ---------------------------------------------------------
    let clock_port = design
        .ports
        .iter()
        .find(|p| p.kind == PortKind::Clock && p.name == stimulus.clock)
        .ok_or_else(|| format!("the design has no clock {}", stimulus.clock))?;
    let clock_node = post
        .node(&clock_port.name)
        .ok_or("the clock is not a pin of the netlist")?;
    let clock = w
        .index(&format!("v({clock_node})"))
        .ok_or("the clock is not in the waveforms")?;
    let internal = |net: &String| w.index(&circuit::probe_voltage(post, tech, net)?);
    let half = vdd / 2.0;
    let spread = |slot: &mut Option<(f64, f64)>, t: f64| {
        *slot = Some(match *slot {
            None => (t, t),
            Some((lo, hi)) => (lo.min(t), hi.max(t)),
        });
    };
    for k in 1..n {
        let (from, to) = window(k);
        let Some(edge) = first_crossing(&w, clock, half, from - timeline.slew, to, true) else {
            continue;
        };
        for net in clocks.flops.iter().filter(|n| present(n)) {
            let Some(var) = internal(net) else { continue };
            if let Some(t) = first_crossing(&w, var, half, edge, to, true) {
                spread(&mut m.clock_to_flop_s, t - edge);
                if let Some(s) = transition(&w, var, vdd, edge, t + timeline.period / 4.0, true) {
                    m.internal_transition_s = m.internal_transition_s.max(s);
                }
            }
        }
        // A latch is open before the edge only when the precharge phase had begun and the
        // clock was low: then its gate falls at the edge.
        for net in clocks.latches.iter().filter(|n| present(n)) {
            let Some(var) = internal(net) else { continue };
            if w.at(var, edge - timeline.slew) > 0.9 * vdd {
                if let Some(t) = first_crossing(&w, var, half, edge, to, false) {
                    spread(&mut m.clock_to_close_s, t - edge);
                    if let Some(s) =
                        transition(&w, var, vdd, edge, t + timeline.period / 4.0, false)
                    {
                        m.internal_transition_s = m.internal_transition_s.max(s);
                    }
                }
            }
        }
        if stimulus.kinds[k] != Cycle::Idle {
            for var in clocks.precharge.iter().filter_map(internal) {
                if let Some(t) = first_crossing(&w, var, half, edge, to, false) {
                    m.clock_to_busy_s =
                        Some(m.clock_to_busy_s.map_or(t - edge, |o| o.max(t - edge)));
                }
            }
        } else {
            // An idle cycle: the latches open at the falling clock edge.
            let Some(falling) = first_crossing(&w, clock, half, edge, to, false) else {
                continue;
            };
            for net in clocks.latches.iter().filter(|n| present(n)) {
                let Some(var) = internal(net) else { continue };
                if let Some(t) = first_crossing(&w, var, half, falling, to, true) {
                    m.clock_to_open_s = Some(
                        m.clock_to_open_s
                            .map_or(t - falling, |o| o.max(t - falling)),
                    );
                }
            }
        }
    }
    // A flip-flop clocked by the clock pin itself sees the clock as the pin does.
    if m.clock_to_flop_s.is_none() && clocks.flops.contains(&clock_port.name) {
        m.clock_to_flop_s = Some((0.0, 0.0));
    }
    // ---- races -----------------------------------------------------------------------------
    // The inputs of cycle k + 1 arrive at `change(k)`, while the latches are open: what a
    // settle net does from then to the next edge is the way of the input to it. That only
    // holds if the access of cycle k is over by then.
    let quiet_by = verilog::CHANGE_FRACTION * timeline.period - timeline.slew;
    for race in races {
        let bus =
            |name: &String| name == &race.input || name.starts_with(&format!("{}[", race.input));
        let columns: Vec<usize> = (0..vectors.inputs.len())
            .filter(|i| bus(&vectors.inputs[*i]))
            .collect();
        let mut settle: Option<f64> = None;
        for k in 0..n.saturating_sub(1) {
            let changed = columns
                .iter()
                .any(|i| vectors.cycles[k].0[*i] != vectors.cycles[k + 1].0[*i]);
            if !changed {
                continue;
            }
            let (from, to) = (timeline.change(k) - timeline.slew, timeline.edge(k + 1));
            for net in race.settle.iter().filter(|n| present(n)) {
                let Some(var) = internal(net) else { continue };
                if let Some((t, _)) = w.crossings(var, half, from, to).into_iter().next_back() {
                    let after = t - timeline.change(k);
                    settle = Some(settle.map_or(after, |old: f64| old.max(after)));
                }
            }
        }
        let mut enable: Option<f64> = None;
        for k in (1..n).filter(|k| stimulus.kinds[*k] != Cycle::Idle) {
            let (from, to) = window(k);
            let Some(edge) = first_crossing(&w, clock, half, from - timeline.slew, to, true) else {
                continue;
            };
            for (net, rising) in race.enable.iter().filter(|(n, _)| present(n)) {
                let Some(var) = internal(net) else { continue };
                if let Some(t) = first_crossing(&w, var, half, edge, to, *rising) {
                    enable = Some(enable.map_or(t - edge, |old: f64| old.min(t - edge)));
                }
            }
        }
        if let (Some(settle_s), Some(enable_s)) = (settle, enable) {
            if m.recovery_s > quiet_by {
                return Err(format!(
                    "at {} an access takes {:.0} ps to end and the inputs of the next cycle change {:.0} ps after the clock edge: the set-up races cannot be timed at a period of {:.0} ps; characterise at a longer one",
                    corner.name,
                    m.recovery_s * 1e12,
                    quiet_by * 1e12,
                    timeline.period * 1e12
                ));
            }
            m.races
                .insert(race.input.clone(), RaceTimes { settle_s, enable_s });
        }
    }
    Ok(m)
}

/// Capacitance of every input pin of the whole macro in farads: the extracted capacitance
/// of its node plus the gates on it.
pub fn pin_capacitance(
    whole: &PostLayout,
    design: &Design,
    loads: &reduce::Loads,
) -> BTreeMap<String, f64> {
    let mut node_of: BTreeMap<&str, &str> = BTreeMap::new();
    for port in design.ports.iter().filter(|p| {
        p.dir == PortDir::Input && p.kind != PortKind::Power && p.kind != PortKind::Ground
    }) {
        if let Some(node) = whole.node(&port.name) {
            node_of.insert(node, port.name.as_str());
        }
    }
    let mut out: BTreeMap<String, f64> = node_of.values().map(|p| (p.to_string(), 0.0)).collect();
    for line in &whole.lines {
        let tokens: Vec<&str> = line.split_whitespace().collect();
        let Some(first) = tokens.first().and_then(|t| t.chars().next()) else {
            continue;
        };
        if first.eq_ignore_ascii_case(&'C') && tokens.len() == 4 {
            let Some(value) = rustsram_verify::extract::spice_number(tokens[3]) else {
                continue;
            };
            for node in [tokens[1], tokens[2]] {
                if let Some(port) = node_of.get(node) {
                    *out.get_mut(*port).expect("every port has an entry") += value;
                }
            }
        } else if (first.eq_ignore_ascii_case(&'X') || first.eq_ignore_ascii_case(&'M'))
            && tokens.len() >= 6
        {
            if let Some(port) = node_of.get(tokens[2]) {
                let class = reduce::DeviceClass {
                    model: tokens[5].to_string(),
                    w: tokens[6..]
                        .iter()
                        .find_map(|t| t.strip_prefix("w="))
                        .unwrap_or("")
                        .to_string(),
                    l: tokens[6..]
                        .iter()
                        .find_map(|t| t.strip_prefix("l="))
                        .unwrap_or("")
                        .to_string(),
                };
                if let Some(load) = loads.sizes.get(&class) {
                    *out.get_mut(*port).expect("every port has an entry") += load.gate_on;
                }
            }
        }
    }
    out
}

/// Static power of one bitcell of the kit in watts at a corner, with its word line low and
/// its bitlines at the supply: the mean of the two states. Files go to `dir`.
pub fn bitcell_leakage(
    tech: &Tech,
    pdk_root: &Path,
    corner: &Corner,
    ports: u32,
    dir: &Path,
) -> Result<f64, String> {
    bitcell_leakage_with(tech, pdk_root, corner, ports, dir, Limits::DECK)
}

/// [`bitcell_leakage`] with explicit simulator limits and compute scheduling policy.
pub fn bitcell_leakage_with(
    tech: &Tech,
    pdk_root: &Path,
    corner: &Corner,
    ports: u32,
    dir: &Path,
    limits: Limits,
) -> Result<f64, String> {
    let kit = match ports {
        2 => tech.bitcell_kit_2p.as_ref(),
        _ => tech.bitcell_kit.as_ref(),
    }
    .ok_or_else(|| format!("the technology has no bitcell kit of {ports} port(s)"))?;
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let vdd = corner.vdd;
    let mut s = String::new();
    writeln!(
        s,
        "* leakage of one bitcell of the kit, corner {}",
        corner.name
    )
    .unwrap();
    s.push_str(&tech.models.deck_lines(pdk_root, &corner.mos_section));
    if simulator::is_native(tech) {
        writeln!(s, ".temp {}", corner.temp_c).unwrap();
    } else {
        writeln!(
            s,
            ".option temp={} tnom=27 gmin=1e-15 abstol=1e-15",
            corner.temp_c
        )
        .unwrap();
    }
    // The cell of the kit as the simulator reads it: transistors as device subcircuits,
    // marker resistors as plain resistors.
    for line in kit.cell_netlist.trim().lines() {
        let tokens: Vec<&str> = line.split_whitespace().collect();
        match tokens.first().and_then(|t| t.chars().next()) {
            Some('M' | 'm') => writeln!(s, "X{line}").unwrap(),
            Some('R' | 'r') if tokens.len() >= 4 => {
                writeln!(s, "{} {} {} {}", tokens[0], tokens[1], tokens[2], tokens[3]).unwrap()
            }
            _ => writeln!(s, "{line}").unwrap(),
        }
    }
    // Pins of a cell with one port: BLC_BOT BLC_TOP BLT_BOT BLT_TOP LWL RWL VDD VSS; with
    // two, those of A, then of B, then the supplies. The lower ends of the bitlines go to
    // a source of their own, the upper ends are left open, the word lines are low. One
    // source per supply path, so that the current into the cells is the sum of three
    // source currents.
    writeln!(s, "vdd vdd 0 {vdd}\nvblt blt 0 {vdd}\nvblc blc 0 {vdd}").unwrap();
    let pins: Vec<String> = kit
        .cell_netlist
        .lines()
        .find_map(|l| {
            let t: Vec<&str> = l.split_whitespace().collect();
            (t.first().is_some_and(|f| f.eq_ignore_ascii_case(".subckt")) && t.len() > 2)
                .then(|| t[2..].iter().map(|p| p.to_ascii_uppercase()).collect())
        })
        .ok_or("the bitcell netlist has no .SUBCKT line")?;
    let connect = |cell: &str| -> Result<String, String> {
        let mut nodes = Vec::with_capacity(pins.len());
        for (k, pin) in pins.iter().enumerate() {
            nodes.push(
                if pin == "BLT" || (pin.contains("BLT") && pin.ends_with("BOT")) {
                    "blt".to_string()
                } else if pin == "BLC" || (pin.contains("BLC") && pin.ends_with("BOT")) {
                    "blc".to_string()
                } else if pin.contains("BL") {
                    format!("{cell}_far_{k}")
                } else if pin.contains("WL") {
                    "0".to_string()
                } else if *pin == tech.stdcells.power.to_ascii_uppercase() {
                    "vdd".to_string()
                } else if *pin == tech.stdcells.ground.to_ascii_uppercase() {
                    "0".to_string()
                } else {
                    return Err(format!(
                        "bitcell pin {pin}: neither a bitline, a word line nor a supply"
                    ));
                },
            );
        }
        Ok(nodes.join(" "))
    };
    // Two cells, one in each state. An operating point without a hint lands on the
    // unstable point of the pair in between, where both inverters conduct: microamperes
    // that are not leakage. The hint selects the state; that the cells are in it is
    // checked below.
    let (first, second) = storage_nodes(&kit.cell_netlist)?;
    for (cell, high, low) in [("xa", &first, &second), ("xb", &second, &first)] {
        writeln!(s, "{cell} {} {}", connect(cell)?, kit.cell_subckt).unwrap();
        writeln!(s, ".nodeset v({cell}.{high})={vdd} v({cell}.{low})=0").unwrap();
    }
    if simulator::is_native(tech) {
        let mut op_deck = s.clone();
        writeln!(op_deck, ".op\n.end").unwrap();
        let deck = "bitcell.spice";
        let log = dir.join("bitcell.log");
        fs::write(dir.join(deck), &op_deck).map_err(|e| e.to_string())?;
        let op = simulator::operating_point(tech, pdk_root, dir, deck, &log, limits)
            .map_err(|e| e.to_string())?;
        let op_value = |name: &str| op.value(name).map_err(|e| e.to_string());
        let op_held = [("xa", &first, &second), ("xb", &second, &first)]
            .into_iter()
            .try_fold(true, |ok, (cell, high, low)| -> Result<bool, String> {
                Ok(ok
                    && (op_value(&format!("v({cell}.{high})"))? - vdd).abs()
                        <= STORED_LEVEL_TOLERANCE * vdd
                    && op_value(&format!("v({cell}.{low})"))?.abs() <= STORED_LEVEL_TOLERANCE * vdd)
            })?;
        let current = if op_held {
            -(op_value("i(vdd)")? + op_value("i(vblt)")? + op_value("i(vblc)")?) / 2.0
        } else {
            // Symmetric bitcells can settle to the metastable midpoint in unguided DC .op;
            // hold the rails with .ic at t=0 and settle in a 20 ns transient to DC steady state.
            let mut tran_deck = s.replace(".nodeset ", ".ic ");
            writeln!(
                tran_deck,
                ".save v(xa.{first}) v(xa.{second}) v(xb.{first}) v(xb.{second}) i(vdd) i(vblt) i(vblc)\n\
                 .tran 100p 20n\n\
                 .end"
            )
            .unwrap();
            let tdeck = "bitcell_tran.spice";
            let tlog = dir.join("bitcell_tran.log");
            fs::write(dir.join(tdeck), &tran_deck).map_err(|e| e.to_string())?;
            let (waves, _) = simulator::transient(
                tech,
                pdk_root,
                dir,
                tdeck,
                "bitcell_tran.raw",
                &tlog,
                limits,
            )
            .map_err(|e| e.to_string())?;
            let final_val = |name: &str| -> Result<f64, String> {
                let idx = waves
                    .index(name)
                    .ok_or_else(|| format!("missing {name} in {}", tlog.display()))?;
                waves.data[idx]
                    .last()
                    .copied()
                    .ok_or_else(|| format!("empty {name} in {}", tlog.display()))
            };
            for (cell, high, low) in [("xa", &first, &second), ("xb", &second, &first)] {
                if (final_val(&format!("v({cell}.{high})"))? - vdd).abs()
                    > STORED_LEVEL_TOLERANCE * vdd
                    || final_val(&format!("v({cell}.{low})"))?.abs() > STORED_LEVEL_TOLERANCE * vdd
                {
                    return Err(format!(
                        "{cell} did not hold its stored state; see {}",
                        tlog.display()
                    ));
                }
            }
            -(final_val("i(vdd)")? + final_val("i(vblt)")? + final_val("i(vblc)")?) / 2.0
        };
        if !(current.is_finite() && current > 0.0) {
            return Err(format!(
                "bitcell leakage current {current} A at {}",
                corner.name
            ));
        }
        return Ok(current * vdd);
    }
    writeln!(s, ".control").unwrap();
    for osdi in simulator::stage_osdi(tech, pdk_root, dir).map_err(|e| e.to_string())? {
        writeln!(s, "pre_osdi {osdi}").unwrap();
    }
    writeln!(s, "op\nlet leak = -(i(vdd) + i(vblt) + i(vblc)) / 2").unwrap();
    writeln!(
        s,
        "let high_a = v(xa.{first})\nlet low_a = v(xa.{second})\nlet high_b = v(xb.{second})\nlet low_b = v(xb.{first})"
    )
    .unwrap();
    writeln!(
        s,
        "print leak\nprint high_a\nprint low_a\nprint high_b\nprint low_b\nquit\n.endc\n.end"
    )
    .unwrap();
    fs::write(dir.join("bitcell.spice"), s).map_err(|e| e.to_string())?;
    let log = dir.join("bitcell.log");
    // The deck is tiny, but the simulator may wait for a free host first (the dispatcher of
    // `.work/remote`), and that wait counts: the limit is a deck's, not a small tool's (a
    // characterisation of `sram2p_64x8_mux4` failed at 600 s with every host busy,
    // 2026-11-19).
    tools::run(
        &tech.simulation.tool,
        &["-n".into(), "-b".into(), "bitcell.spice".into()],
        dir,
        &log,
        limits,
    )
    .map_err(|e| e.to_string())?;
    let text = fs::read_to_string(&log).map_err(|e| e.to_string())?;
    let printed = |name: &str| {
        text.lines()
            .find_map(|l| {
                let mut parts = l.split_whitespace();
                match (parts.next(), parts.next(), parts.next()) {
                    (Some(n), Some("="), Some(v)) if n == name => v.parse::<f64>().ok(),
                    _ => None,
                }
            })
            .ok_or_else(|| format!("no value of {name} in {}", log.display()))
    };
    // Both cells hold their state: the storage nodes are at the rails.
    for (name, rail) in [
        ("high_a", vdd),
        ("low_a", 0.0),
        ("high_b", vdd),
        ("low_b", 0.0),
    ] {
        let v = printed(name)?;
        if (v - rail).abs() > STORED_LEVEL_TOLERANCE * vdd {
            return Err(format!(
                "a storage node of the bitcell is at {v:.3} V instead of {rail:.2} V at {}: the cell does not hold a state, and its supply current is not leakage",
                corner.name
            ));
        }
    }
    let current = printed("leak")?;
    if !(current.is_finite() && current > 0.0) {
        return Err(format!(
            "bitcell leakage current {current} A at {}",
            corner.name
        ));
    }
    Ok(current * vdd)
}

/// The absolute current tolerance of the leakage decks, in amperes.
const ABSTOL_A: f64 = 1e-15;

/// Static power in watts of one drawn periphery cell (`rustsram_cells::periphery`) at
/// `corner`: an operating point with its signal pins at the levels of an idle macro
/// (`PeripheryCell::idle`). Pins held high take their current from a source of their own,
/// so that what the cell draws from the lines that hold it is counted with its supply.
pub fn drawn_leakage(
    tech: &Tech,
    pdk_root: &Path,
    corner: &Corner,
    cell: &rustsram_cells::periphery::PeripheryCell,
    dir: &Path,
) -> Result<f64, String> {
    drawn_leakage_with(tech, pdk_root, corner, cell, dir, Limits::DECK)
}

/// [`drawn_leakage`] with explicit simulator limits and compute scheduling policy.
pub fn drawn_leakage_with(
    tech: &Tech,
    pdk_root: &Path,
    corner: &Corner,
    cell: &rustsram_cells::periphery::PeripheryCell,
    dir: &Path,
    limits: Limits,
) -> Result<f64, String> {
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let name = &cell.cell.name;
    let vdd = corner.vdd;
    let ports: Vec<String> = cell
        .netlist
        .lines()
        .find_map(|l| {
            let t: Vec<&str> = l.split_whitespace().collect();
            (t.first().is_some_and(|f| f.eq_ignore_ascii_case(".subckt")) && t.len() > 2)
                .then(|| t[2..].iter().map(|p| p.to_string()).collect())
        })
        .ok_or_else(|| format!("{name}: no .SUBCKT line"))?;
    let mut s = String::new();
    writeln!(
        s,
        "* leakage of the drawn cell {name}, idle, corner {}",
        corner.name
    )
    .unwrap();
    s.push_str(&tech.models.deck_lines(pdk_root, &corner.mos_section));
    if simulator::is_native(tech) {
        writeln!(s, ".temp {}", corner.temp_c).unwrap();
    } else {
        writeln!(
            s,
            ".option temp={} tnom=27 gmin=1e-15 abstol={ABSTOL_A:e}",
            corner.temp_c
        )
        .unwrap();
    }
    s.push_str(&cell.spice());
    writeln!(s, "vdd vdd 0 {vdd}").unwrap();
    let mut nodes = Vec::with_capacity(ports.len());
    let mut sources = vec!["vdd".to_string()];
    for port in &ports {
        let node = if port.eq_ignore_ascii_case(&tech.stdcells.power) {
            "vdd".to_string()
        } else if port.eq_ignore_ascii_case(&tech.stdcells.ground) {
            "0".to_string()
        } else {
            match cell.idle.iter().find(|(p, _)| p == port) {
                Some((_, Some(true))) => {
                    let n = format!("p_{}", port.to_ascii_lowercase());
                    writeln!(s, "v{n} {n} 0 {vdd}").unwrap();
                    sources.push(format!("v{n}"));
                    n
                }
                Some((_, Some(false))) => "0".to_string(),
                Some((_, None)) => format!("open_{}", port.to_ascii_lowercase()),
                None => return Err(format!("{name}: no idle level for pin {port}")),
            }
        };
        nodes.push(node);
    }
    writeln!(s, "x1 {} {name}", nodes.join(" ")).unwrap();
    let deck = format!("{name}.spice");
    let log = dir.join(format!("{name}.log"));
    let current = if simulator::is_native(tech) {
        writeln!(s, ".op\n.end").unwrap();
        fs::write(dir.join(&deck), s).map_err(|e| e.to_string())?;
        let op = simulator::operating_point(tech, pdk_root, dir, &deck, &log, limits)
            .map_err(|e| e.to_string())?;
        let mut current = 0.0;
        for source in &sources {
            current -= op
                .value(&format!("i({source})"))
                .map_err(|e| e.to_string())?;
        }
        current
    } else {
        writeln!(s, ".control").unwrap();
        for osdi in simulator::stage_osdi(tech, pdk_root, dir).map_err(|e| e.to_string())? {
            writeln!(s, "pre_osdi {osdi}").unwrap();
        }
        let sum: Vec<String> = sources.iter().map(|v| format!("i({v})")).collect();
        writeln!(
            s,
            "op\nlet leak = -({})\nprint leak\nquit\n.endc\n.end",
            sum.join(" + ")
        )
        .unwrap();
        fs::write(dir.join(&deck), s).map_err(|e| e.to_string())?;
        tools::run(
            &tech.simulation.tool,
            &["-n".into(), "-b".into(), deck],
            dir,
            &log,
            limits,
        )
        .map_err(|e| e.to_string())?;
        let text = fs::read_to_string(&log).map_err(|e| e.to_string())?;
        text.lines()
            .find_map(|l| {
                let mut parts = l.split_whitespace();
                match (parts.next(), parts.next(), parts.next()) {
                    (Some("leak"), Some("="), Some(v)) => v.parse::<f64>().ok(),
                    _ => None,
                }
            })
            .ok_or_else(|| format!("no value of leak in {}", log.display()))?
    };
    // A cell that conducts more than a microampere at rest is not leaking: a pin level is
    // wrong, or the cell is. Below the simulator's absolute tolerance (1e-15 A) the
    // current is zero: a cell whose every terminal sits at the supply when idle (`rs_rm`)
    // has nothing across any of its transistors.
    if !(current.is_finite() && current > -ABSTOL_A && current < 1e-6) {
        return Err(format!(
            "{name}: idle current {current} A at {} is not a leakage",
            corner.name
        ));
    }
    Ok(current.max(0.0) * vdd)
}

/// How far from its rail a storage node of an idle bitcell may be, as a fraction of the
/// supply voltage.
const STORED_LEVEL_TOLERANCE: f64 = 0.05;

/// The two storage nodes of a bitcell: the nodes of its netlist that are not pins, in
/// lower case as the simulator names them.
fn storage_nodes(cell_netlist: &str) -> Result<(String, String), String> {
    let mut pins: Vec<String> = Vec::new();
    let mut internal: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for line in cell_netlist.trim().lines() {
        let tokens: Vec<&str> = line.split_whitespace().collect();
        let Some(first) = tokens.first() else {
            continue;
        };
        let nodes: &[&str] = match first.chars().next().map(|c| c.to_ascii_uppercase()) {
            Some('.') if first.eq_ignore_ascii_case(".subckt") => {
                pins = tokens[2..].iter().map(|t| t.to_ascii_lowercase()).collect();
                continue;
            }
            // Transistors: drain, gate, source, body. Two-terminal elements: two nodes.
            Some('M' | 'X') if tokens.len() > 5 => &tokens[1..5],
            Some('R' | 'C') if tokens.len() > 3 => &tokens[1..3],
            _ => continue,
        };
        internal.extend(nodes.iter().map(|n| n.to_ascii_lowercase()));
    }
    internal.retain(|n| !pins.contains(n) && n != "0");
    let mut nodes = internal.into_iter();
    match (nodes.next(), nodes.next(), nodes.next()) {
        (Some(a), Some(b), None) => Ok((a, b)),
        _ => Err("the bitcell netlist does not have exactly two internal nodes: its storage nodes cannot be told".into()),
    }
}

/// Everything a characterisation of one corner needs.
#[derive(Debug)]
pub struct Inputs<'a> {
    /// The specification.
    pub spec: &'a MemorySpec,
    /// The netlist of the macro without fillers.
    pub design: &'a Design,
    /// Number of instances per library cell, fillers included (for leakage).
    pub cell_counts: &'a BTreeMap<String, usize>,
    /// The drawn cells of the library (`LeafLibrary::drawn_cells`): their leakage is
    /// simulated, the PDK's Liberty files do not have them.
    pub periphery: &'a [rustsram_cells::periphery::PeripheryCell],
    /// The technology.
    pub tech: &'a Tech,
    /// The installed PDK.
    pub pdk_root: &'a Path,
    /// The extracted netlists.
    pub prepared: &'a Prepared,
    /// Outputs that the netlists still drive, when they are critical-path netlists.
    pub compared: Option<&'a [String]>,
    /// Outputs that the second netlist (`Prepared::fewer`) drives. When that is every
    /// output, the energy of a critical-path characterisation is measured on it.
    pub fewer_compared: Option<&'a [String]>,
    /// Internal nets whose return to idle ends an access.
    pub observe: &'a [String],
    /// The races between the latched inputs and the access (`sram::setup_races`).
    pub races: &'a [Race],
    /// Two words in different rows that the netlists keep.
    pub words: (u32, u32),
    /// Outline area in square micrometres.
    pub area_um2: f64,
    /// Clock period of the runs in seconds.
    pub period_s: f64,
    /// Find the minimum period by simulating the stimulus at shorter periods (two rounds
    /// of [`SCAN_POINTS`]); otherwise it is derived from the recovery of the one run.
    pub period_scan: bool,
    /// Scan runs of a corner at a time.
    pub scan_parallel: usize,
    /// Work directory.
    pub dir: &'a Path,
    /// Limits of one simulator run.
    pub limits: Limits,
}

/// Clock period of a characterisation run when none is given, in seconds: the period the
/// technology gives for a small array, longer in proportion to the rows. A bitline of
/// many rows takes that much longer to fall and to recharge, and the run has to leave an
/// access time to end before the next inputs arrive.
pub fn default_period_s(spec: &MemorySpec, tech: &Tech) -> f64 {
    let rows = f64::from(spec.organisation().rows);
    tech.simulation.sram_period_ps * 1e-12 * (1.0 + rows / ROWS_PER_PERIOD)
}

/// Rows that lengthen the characterisation period by one base period.
const ROWS_PER_PERIOD: f64 = 128.0;

/// Name of a corner in file names: `slow_1p08V_125C`.
pub fn corner_label(corner: &Corner) -> String {
    let volts = format!("{:.2}", corner.vdd).replace('.', "p");
    let temp = if corner.temp_c < 0.0 {
        format!("m{}", -corner.temp_c)
    } else {
        format!("{}", corner.temp_c)
    };
    format!("{}_{volts}V_{temp}C", corner.name)
}

/// The larger of the two constraint tables of a timing type, at the given transitions.
pub(crate) fn constraint(
    lib: &CellLibrary,
    cell: &str,
    pin: &str,
    related: &str,
    timing_type: &str,
    related_s: f64,
    own_s: f64,
) -> Result<f64, String> {
    let at = |table: &str| {
        lib.constraint_s(cell, pin, related, timing_type, table, related_s, own_s)
            .map_err(|e| e.to_string())
    };
    Ok(at("rise_constraint")?.max(at("fall_constraint")?))
}

/// Periods of one round of the scan.
pub const SCAN_POINTS: usize = 4;
/// Periods are tried on this grid, in seconds.
const SCAN_GRID_S: f64 = 10e-12;

/// Whether the stimulus is answered correctly at `period_s`.
fn passes_at(
    inputs: &Inputs<'_>,
    corner: &Corner,
    stimulus: &Stimulus,
    period_s: f64,
    dir: &Path,
) -> Result<bool, String> {
    let (tech, design) = (inputs.tech, inputs.design);
    let (post, dut) = inputs
        .prepared
        .netlists
        .get(&corner.name)
        .ok_or_else(|| format!("no netlist for corner {}", corner.name))?;
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let timeline = Timeline {
        period: period_s,
        slew: tech.simulation.input_slew_ps * 1e-12,
        sample_fraction: Timeline::BEFORE_NEXT_EDGE,
        lead: 0.0,
    };
    let point = Point {
        label: corner.name.clone(),
        corner: corner.clone(),
        section: corner.mos_section.clone(),
        seed: None,
    };
    let mut vectors = stimulus.vectors.clone();
    if let Some(kept) = inputs.compared {
        circuit::mask_outputs(&mut vectors, kept);
    }
    let text = circuit::deck(
        tech,
        inputs.pdk_root,
        post,
        design,
        &vectors,
        &point,
        timeline,
        &dut.display().to_string(),
        &[],
        None,
    )?;
    fs::write(dir.join("tb.spice"), text).map_err(|e| e.to_string())?;
    let log = dir.join("tb.log");
    let scan_limits = inputs
        .limits
        .subdivide(inputs.scan_parallel.clamp(1, SCAN_POINTS));
    let (w, _) = simulator::transient(
        tech,
        inputs.pdk_root,
        dir,
        "tb.spice",
        "tb.raw",
        &log,
        scan_limits,
    )
    .map_err(|e| e.to_string())?;
    let outcome = circuit::judge(
        &w,
        post,
        tech,
        &vectors,
        corner.vdd,
        timeline,
        &corner.name,
        &[],
    )?;
    Ok(outcome.checks > 0 && outcome.mismatches == 0)
}

/// Simulates a stimulus at periods between `lower` (which need not pass) and `upper`
/// (which passed), in two rounds: [`SCAN_POINTS`] periods spread over the range, then as
/// many between the longest that fails and the shortest that passes. `passes` runs one
/// period in the directory it is given; `parallel` of them run at a time.
pub fn scan(
    lower: f64,
    upper: f64,
    parallel: usize,
    dir: &Path,
    passes: &(dyn Fn(f64, &Path) -> Result<bool, String> + Sync),
) -> Result<Vec<(f64, bool)>, String> {
    let grid = |t: f64| (t / SCAN_GRID_S).round() * SCAN_GRID_S;
    let mut scan: Vec<(f64, bool)> = vec![(grid(upper), true)];
    let (mut low, mut high) = (lower, upper);
    for round in 0..2 {
        let mut periods: Vec<f64> = (0..SCAN_POINTS)
            .map(|i| grid(low + (high - low) * i as f64 / SCAN_POINTS as f64))
            .filter(|p| *p > 0.0 && !scan.iter().any(|(q, _)| (q - p).abs() < SCAN_GRID_S / 2.0))
            .collect();
        periods.dedup_by(|a, b| (*a - *b).abs() < SCAN_GRID_S / 2.0);
        if periods.is_empty() {
            break;
        }
        let mut results: Vec<Result<bool, String>> = Vec::with_capacity(periods.len());
        for batch in periods.chunks(parallel.max(1)) {
            let batch_results: Vec<Result<bool, String>> = std::thread::scope(|scope| {
                let handles: Vec<_> = batch
                    .iter()
                    .map(|period| {
                        let run_dir = dir.join(format!("scan_{:.0}ps", period * 1e12));
                        scope.spawn(move || passes(*period, &run_dir))
                    })
                    .collect();
                handles
                    .into_iter()
                    .map(|h| {
                        h.join()
                            .unwrap_or_else(|_| Err("a scan run panicked".into()))
                    })
                    .collect()
            });
            results.extend(batch_results);
        }
        for (period, result) in periods.iter().zip(results) {
            scan.push((*period, result?));
        }
        let (shortest, failing) = shortest_passing(&scan);
        let (Some(shortest), Some(failing)) = (shortest, failing) else {
            // Everything passes: nothing to refine below the lower end.
            break;
        };
        if failing >= shortest || round == 1 {
            break;
        }
        (low, high) = (failing, shortest);
    }
    scan.sort_by(|a, b| a.0.total_cmp(&b.0));
    Ok(scan)
}

/// Characterises the macro at `corner` and returns the view's data and the measurement.
pub fn characterise(
    inputs: &Inputs<'_>,
    corner: &Corner,
) -> Result<(Characterisation, Measured), String> {
    let sels = PortSel::of(inputs.design);
    let mut runs = Vec::with_capacity(sels.len());
    for sel in &sels {
        runs.push(characterise_port(inputs, corner, sel, sels.len() > 1)?);
    }
    let mut runs = runs.into_iter();
    let (mut view, mut measured) = runs.next().ok_or("no port to characterise")?;
    let order: Vec<String> = rustsram_views::verilog::interface(inputs.design)
        .into_iter()
        .map(|(name, _, _)| name)
        .collect();
    // A memory with two read/write ports: one view, each pin from the run of its port.
    for ((other, theirs), sel) in runs.zip(sels.iter().skip(1)) {
        merge_pins(&mut view.pins, other.pins, sel, &order);
        measured.merge(theirs);
        view.min_period_s.extend(other.min_period_s);
        view.min_pulse_high_s.extend(other.min_pulse_high_s);
        view.min_pulse_low_s.extend(other.min_pulse_low_s);
        view.energy.extend(other.energy);
        for (key, text) in other.method {
            if view.method.get(&key) != Some(&text) {
                view.method.insert(
                    format!("{key} (port {})", sel.reader.trim_end_matches('_')),
                    text,
                );
            }
        }
        view.not_characterised.extend(other.not_characterised);
    }
    Ok((view, measured))
}

/// Puts the pins of a further port's run (`theirs`, the run of the ports of `sel`) into
/// `pins`, the view of the first run, which left them out: a pin `sel` owns comes from
/// its own run, and the pins keep the interface's order (`order`).
fn merge_pins(pins: &mut Vec<Pin>, theirs: Vec<Pin>, sel: &PortSel, order: &[String]) {
    pins.retain(|p| !sel.owns(&p.name));
    pins.extend(theirs.into_iter().filter(|p| sel.owns(&p.name)));
    let at = |name: &str| order.iter().position(|o| o == name).unwrap_or(usize::MAX);
    pins.sort_by_key(|p| at(&p.name));
}

impl Measured {
    /// Adds what the run of another port measured: the latest delays, transitions and
    /// returns of both runs, the outputs of both. Energy, the period scan and the clock
    /// times of a port's own run stay those of the first port.
    fn merge(&mut self, other: Measured) {
        self.rise_s = self.rise_s.max(other.rise_s);
        self.fall_s = self.fall_s.max(other.fall_s);
        self.rise_transition_s = self.rise_transition_s.max(other.rise_transition_s);
        self.fall_transition_s = self.fall_transition_s.max(other.fall_transition_s);
        self.outputs += other.outputs;
        self.recovery_s = self.recovery_s.max(other.recovery_s);
        self.internal_transition_s = self.internal_transition_s.max(other.internal_transition_s);
        self.races.extend(other.races);
        self.wall_s += other.wall_s;
    }
}

/// One run of [`characterise`]: the ports of `sel`. `several`: the memory needs more than
/// one run, and the work files of each go to a directory of its own; the pins of the other
/// ports are left out of the view, for the run of their own port.
fn characterise_port(
    inputs: &Inputs<'_>,
    corner: &Corner,
    sel: &PortSel,
    several: bool,
) -> Result<(Characterisation, Measured), String> {
    let (tech, design, spec) = (inputs.tech, inputs.design, inputs.spec);
    let sim = &tech.simulation;
    let (post, dut) = inputs
        .prepared
        .netlists
        .get(&corner.name)
        .ok_or_else(|| format!("no netlist for corner {}", corner.name))?;
    let stimulus = stimulus(spec, design, inputs.words.0, inputs.words.1, sel);
    let clocks = clock_nets(design, tech, &sel.prefixes());
    // The races of the inputs of this run's ports.
    let races: Vec<Race> = inputs
        .races
        .iter()
        .filter(|r| sel.owns(&r.input))
        .cloned()
        .collect();
    // The clocks of the run's ports, each once.
    let mut clocks_of_run = vec![sel.clock()];
    if sel.write_clock() != sel.clock() {
        clocks_of_run.push(sel.write_clock());
    }
    let timeline = Timeline {
        period: inputs.period_s,
        slew: sim.input_slew_ps * 1e-12,
        sample_fraction: Timeline::BEFORE_NEXT_EDGE,
        lead: 0.0,
    };
    let dir = if several {
        inputs
            .dir
            .join(&corner.name)
            .join(format!("port_{}", sel.reader.trim_end_matches('_')))
    } else {
        inputs.dir.join(&corner.name)
    };
    let mut measured = run(
        tech,
        inputs.pdk_root,
        post,
        dut,
        design,
        &stimulus,
        corner,
        timeline,
        inputs.observe,
        &clocks,
        &races,
        inputs.compared,
        &dir.join("main"),
        inputs.limits,
    )?;
    if inputs.period_scan {
        // Not below the clock-to-output delay: the next edge samples the output.
        let lower = measured.rise_s.max(measured.fall_s);
        measured.period_scan = scan(
            lower,
            inputs.period_s,
            inputs.scan_parallel,
            &dir,
            &|period, run_dir| passes_at(inputs, corner, &stimulus, period, run_dir),
        )?;
    }
    // ---- the PDK's cells at this corner ---------------------------------------------------------
    let lib_path = inputs.pdk_root.join(
        tech.stdcells
            .liberty
            .replace("{corner}", &corner.stdcell_liberty),
    );
    let lib = CellLibrary::read(&lib_path).map_err(|e| e.to_string())?;
    let role = |name: &str| tech.role(name).map_err(|e| e.to_string());
    let pin_of = |name: &str, pin: &str| -> Result<String, String> {
        role(name)?
            .pins
            .get(pin)
            .cloned()
            .ok_or_else(|| format!("role {name} has no pin {pin}"))
    };
    // Transition times between the thresholds: the inputs of the run are ramps.
    let span = SLEW_THRESHOLDS.1 - SLEW_THRESHOLDS.0;
    let input_transition = timeline.slew * span;
    let internal_transition = if measured.internal_transition_s > 0.0 {
        measured.internal_transition_s
    } else {
        input_transition
    };
    let mut method = BTreeMap::new();
    let mut not_characterised = BTreeMap::new();
    // ---- constraints ------------------------------------------------------------------------------
    let (flop, latch) = (role("dffn")?, role("latch")?);
    let flop_times = |(early, late): (f64, f64)| -> Result<(f64, f64), String> {
        let (d, clk) = (pin_of("dffn", "d")?, pin_of("dffn", "clk")?);
        let setup = constraint(
            &lib,
            &flop.cell,
            &d,
            &clk,
            "setup_rising",
            internal_transition,
            input_transition,
        )?;
        let hold = constraint(
            &lib,
            &flop.cell,
            &d,
            &clk,
            "hold_rising",
            internal_transition,
            input_transition,
        )?;
        Ok(captured_window(
            setup,
            hold,
            early,
            late,
            internal_transition,
        ))
    };
    let latch_times = |(early, late): (f64, f64)| -> Result<(f64, f64), String> {
        let (d, gate) = (pin_of("latch", "d")?, pin_of("latch", "gate")?);
        let setup = constraint(
            &lib,
            &latch.cell,
            &d,
            &gate,
            "setup_falling",
            internal_transition,
            input_transition,
        )?;
        let hold = constraint(
            &lib,
            &latch.cell,
            &d,
            &gate,
            "hold_falling",
            internal_transition,
            input_transition,
        )?;
        Ok(captured_window(
            setup,
            hold,
            early,
            late,
            internal_transition,
        ))
    };
    let flop_constraint = measured.clock_to_flop_s.map(flop_times).transpose()?;
    let latch_constraint = measured.clock_to_close_s.map(latch_times).transpose()?;
    method.insert(
        "constraint".to_string(),
        format!(
            "set-up and hold of the capturing cell from the PDK's cell library ({}), the set-up {GUARD} times larger on the cell's own time and on the simulated delay of the clock to that cell (the earliest); the hold the latest simulated arrival of the clock plus its transition at the cell plus the cell's hold (a negative one counted as zero), {GUARD} times: the library measures each with the other relaxed, and a run with both at once failed with the times as they are. An input in a latch that is open before the clock edge also has a race: the set-up time is at least {GUARD} times the simulated time from a change of the input to the last change of a net that an enable of the access uses, minus the simulated time from the clock edge to the first such enable divided by {GUARD} ({})",
            lib_path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
            if measured.races.is_empty() {
                "no race was timed".to_string()
            } else {
                measured
                    .races
                    .iter()
                    .map(|(input, r)| format!(
                        "{input}: settled after {:.0} ps, enable after {:.0} ps",
                        r.settle_s * 1e12,
                        r.enable_s * 1e12
                    ))
                    .collect::<Vec<_>>()
                    .join("; ")
            }
        ),
    );
    // The cell that captures an input: the one whose data pin is on the net of the pin.
    let captured_in_latch = |name: &str| -> Option<bool> {
        let port = design
            .ports
            .iter()
            .find(|p| p.name == name || p.bus.as_ref().is_some_and(|(bus, _)| bus == name))?;
        let (latch_d, flop_d) = (pin_of("latch", "d").ok()?, pin_of("dffn", "d").ok()?);
        design.insts.iter().find_map(|inst| {
            let on = |pin: &str| {
                inst.pins
                    .iter()
                    .any(|(p, net)| p == pin && *net == port.net)
            };
            if inst.cell == latch.cell && on(&latch_d) {
                Some(true)
            } else if inst.cell == flop.cell && on(&flop_d) {
                Some(false)
            } else {
                None
            }
        })
    };
    // ---- tables -----------------------------------------------------------------------------------
    // The measured point, and what the library says the clock buffer and the output cell
    // do elsewhere.
    let load0 = sim.output_load_ff * 1e-15;
    let (out_role, root_role) = (role("buf")?, role("buf8")?);
    let out_delay = |table: &str, load: f64| {
        lib.delay_s(
            &out_role.cell,
            &out_role.pins["x"],
            &out_role.pins["a"],
            table,
            internal_transition,
            load,
        )
        .map_err(|e| e.to_string())
    };
    let root_delay = |transition: f64| {
        lib.delay_s(
            &root_role.cell,
            &root_role.pins["x"],
            &root_role.pins["a"],
            "cell_rise",
            transition,
            20e-15,
        )
        .map_err(|e| e.to_string())
    };
    let build = |measured_s: f64, delay_table: &str| -> Result<DelayTable, String> {
        let mut values = Vec::new();
        for transition in TRANSITIONS_S {
            let clock_shift = root_delay(transition)? - root_delay(input_transition)?;
            let mut row = Vec::new();
            for load in LOADS_F {
                let load_shift = out_delay(delay_table, load)? - out_delay(delay_table, load0)?;
                row.push(measured_s + clock_shift + load_shift);
            }
            values.push(row);
        }
        Ok(DelayTable {
            transitions_s: TRANSITIONS_S.to_vec(),
            loads_f: LOADS_F.to_vec(),
            values_s: values,
        })
    };
    let build_transition = |measured_s: f64, table: &str| -> Result<DelayTable, String> {
        let at0 = out_delay(table, load0)?;
        let mut row = Vec::new();
        for load in LOADS_F {
            row.push(measured_s * out_delay(table, load)? / at0);
        }
        Ok(DelayTable {
            transitions_s: TRANSITIONS_S.to_vec(),
            loads_f: LOADS_F.to_vec(),
            values_s: vec![row; TRANSITIONS_S.len()],
        })
    };
    let clock_name = sel.clock();
    // A critical path has a few of the outputs: the latest output of the whole macro may
    // be none of them.
    let output_spread = if inputs.compared.is_some() {
        1.0 + KEPT_OUTPUT_SPREAD
    } else {
        1.0
    };
    let arc = Arc {
        related: clock_name.clone(),
        timing_type: "rising_edge".into(),
        cell_rise: build(measured.rise_s * output_spread, "cell_rise")?,
        cell_fall: build(measured.fall_s * output_spread, "cell_fall")?,
        rise_transition: build_transition(measured.rise_transition_s, "rise_transition")?,
        fall_transition: build_transition(measured.fall_transition_s, "fall_transition")?,
    };
    method.insert(
        "delay".to_string(),
        format!(
            "clock to output simulated on the extracted netlist at a clock transition of {:.0} ps and a load of {:.1} fF ({} outputs, the latest{}); the other table entries add the difference the PDK's cell library gives for the clock buffer ({}) and the output cell ({}) at that entry",
            input_transition * 1e12,
            load0 * 1e15,
            measured.outputs,
            if inputs.compared.is_some() {
                format!(
                    ", plus {:.0} % because the macro was simulated on its critical path with these outputs only",
                    KEPT_OUTPUT_SPREAD * 100.0
                )
            } else {
                String::new()
            },
            root_role.cell,
            out_role.cell
        ),
    );
    // ---- pins -------------------------------------------------------------------------------------
    let loads = reduce::measure_loads_with(
        tech,
        inputs.pdk_root,
        corner,
        &reduce::device_classes(&inputs.prepared.whole),
        &dir.join("pin_loads"),
        inputs.limits,
    )
    .map_err(|e| e.to_string())?;
    let capacitance = pin_capacitance(&inputs.prepared.whole, design, &loads);
    method.insert(
        "capacitance".to_string(),
        "extracted capacitance of the pin's node plus the simulated gate capacitance of the transistors on it".to_string(),
    );
    let mut pins: Vec<Pin> = Vec::new();
    for (name, dir_, width) in rustsram_views::verilog::interface(design) {
        // The pins of another port come from the run of that port.
        if several && !sel.owns(&name) {
            continue;
        }
        let bits: Vec<String> = match width {
            Some(w) => (0..w).map(|i| format!("{name}[{i}]")).collect(),
            None => vec![name.clone()],
        };
        let is_clock = design
            .ports
            .iter()
            .any(|p| p.name == name && p.kind == PortKind::Clock);
        let cap = bits
            .iter()
            .filter_map(|b| capacitance.get(b))
            .copied()
            .fold(None, |m: Option<f64>, v| Some(m.map_or(v, |m| m.max(v))));
        let constraint = if dir_ != PortDir::Input || is_clock {
            None
        } else {
            let times = match captured_in_latch(&name) {
                Some(true) => latch_constraint,
                Some(false) => flop_constraint,
                None => None,
            };
            // A latched input with a race that was not timed has no set-up time.
            let raced = races.iter().any(|r| r.input == name);
            let race = measured.races.get(&name).map(RaceTimes::setup_s);
            match times {
                Some((setup, hold)) if !raced || race.is_some() => Some(Constraint {
                    related: sel.clock_of(&name),
                    setup_s: race.map_or(setup, |r| r.max(setup)),
                    hold_s: hold,
                }),
                Some(_) => {
                    not_characterised.insert(
                        format!("constraint of {name}"),
                        "its nets were not seen to settle, or no enable of the access was seen"
                            .to_string(),
                    );
                    None
                }
                None => {
                    not_characterised.insert(
                        format!("constraint of {name}"),
                        "the clock was not seen at the cell that captures it".to_string(),
                    );
                    None
                }
            }
        };
        pins.push(Pin {
            name: name.clone(),
            width,
            direction: if dir_ == PortDir::Output {
                "output"
            } else {
                "input"
            }
            .into(),
            clock: is_clock,
            capacitance_f: if dir_ == PortDir::Output { None } else { cap },
            constraint,
            arcs: if dir_ == PortDir::Output {
                vec![arc.clone()]
            } else {
                Vec::new()
            },
        });
    }
    // ---- clock requirements -------------------------------------------------------------------------
    let mut min_period = BTreeMap::new();
    let mut min_high = BTreeMap::new();
    let mut min_low = BTreeMap::new();
    if let (Some(shortest), failing) = shortest_passing(&measured.period_scan) {
        for clk in &clocks_of_run {
            min_period.insert(clk.clone(), GUARD * shortest);
        }
        method.insert(
            "min_period".to_string(),
            format!(
                "{GUARD} times the shortest simulated clock period at which the characterisation stimulus (writes and reads in consecutive cycles, each kind after each) is answered correctly, every longer simulated period passing as well: {:.0} ps passes{}; periods simulated: {}",
                shortest * 1e12,
                failing.map_or_else(
                    || ", none of the simulated periods fails".to_string(),
                    |f| format!(", {:.0} ps fails", f * 1e12)
                ),
                measured
                    .period_scan
                    .iter()
                    .map(|(p, pass)| format!("{:.0} {}", p * 1e12, if *pass { "pass" } else { "fail" }))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        );
    } else if measured.recovery_s > 0.0 {
        // The next edge may come when everything is back, and not before the output of
        // this access has switched.
        let period = GUARD
            * measured
                .recovery_s
                .max(measured.rise_s)
                .max(measured.fall_s);
        for clk in &clocks_of_run {
            min_period.insert(clk.clone(), period);
        }
        method.insert(
            "min_period".to_string(),
            format!(
                "{GUARD} times the latest of: the return of the access flag, the word lines and the watched bitlines to idle ({:.0} ps), and the clock-to-output delay",
                measured.recovery_s * 1e12
            ),
        );
    } else {
        not_characterised.insert(
            "min_period".to_string(),
            "no internal net was watched".to_string(),
        );
    }
    if let Some(busy) = measured.clock_to_busy_s {
        for clk in &clocks_of_run {
            min_high.insert(clk.clone(), GUARD * busy);
        }
        method.insert(
            "min_pulse_width_high".to_string(),
            "the clock must stay high until the access has begun: the data latches are held closed by the clock until then".to_string(),
        );
    }
    if let Some(open) = measured.clock_to_open_s {
        let (d, q) = (pin_of("latch", "d")?, pin_of("latch", "q")?);
        let through = lib
            .delay_s(&latch.cell, &q, &d, "cell_rise", input_transition, 10e-15)
            .map_err(|e| e.to_string())?;
        // An input also has to settle behind its latch while the clock is low.
        let settle = measured
            .races
            .values()
            .map(|r| r.settle_s)
            .fold(through, f64::max);
        for clk in &clocks_of_run {
            min_low.insert(clk.clone(), GUARD * (open + settle));
        }
        method.insert(
            "min_pulse_width_low".to_string(),
            "the input latches open when the clock is low: the time to open them plus the longest simulated time an input takes to settle behind its latch (at least the library delay through one)".to_string(),
        );
    }
    // ---- energy and leakage -------------------------------------------------------------------------
    // Whole macro: the energy of the run. Critical path: a second run on a netlist that
    // keeps every bit (its periphery and its columns) and only the addressed rows; its
    // energy is taken as it is. (Two critical paths of two and four bits, extended
    // linearly to the word, were used before: a kept bit keeps the leaf buffers of the
    // distribution trees it shares with its neighbours, and the extension counted them
    // once per bit. Against a run with every bit present it was 5 % high on 8 bits and
    // 2.6 times too high on 64; bench/scoreboard measured both.)
    let mut energy_j: Option<BTreeMap<String, f64>> = None;
    let every_output = spec.width as usize * spec.ports.readers() as usize;
    match (inputs.compared, inputs.fewer_compared) {
        (None, _) => {
            energy_j = Some(measured.energy_j.clone());
            method.insert(
                "energy".to_string(),
                "supply voltage times the charge drawn in one clock cycle of the simulated stimulus, mean per kind of cycle; the cycle of the first read and the last cycle excluded where incomplete".to_string(),
            );
        }
        (Some(_), Some(every)) if every.len() == every_output => {
            let (post, dut) = inputs
                .prepared
                .fewer
                .get(&corner.name)
                .ok_or_else(|| format!("no netlist of every bit for corner {}", corner.name))?;
            let second = run(
                tech,
                inputs.pdk_root,
                post,
                dut,
                design,
                &stimulus,
                corner,
                timeline,
                &[],
                &ClockNets::default(),
                &[],
                Some(every),
                &dir.join("every_bit"),
                inputs.limits,
            )?;
            energy_j = Some(second.energy_j.clone());
            method.insert(
                "energy".to_string(),
                format!(
                    "supply voltage times the charge drawn in one clock cycle, mean per kind of cycle, simulated on a netlist that keeps all {} bits and the rows of the addressed words; the cells of the other rows are frozen (their word lines tied low), and draw no supply current while they are not selected",
                    spec.width
                ),
            );
        }
        _ => {
            not_characterised.insert(
                "energy".to_string(),
                "the macro was simulated on its critical path without a netlist that keeps every bit: the supply current of the removed parts is missing".to_string(),
            );
        }
    }
    let mut energy = Vec::new();
    if let Some(energy_j) = &energy_j {
        // The energy of a cycle of the whole macro, booked on the clock of the port that
        // acts in it, under the condition that selects the kind of cycle.
        let (w, r) = (&sel.writer, &sel.reader);
        let pin_exists = |pin: String| design.ports.iter().any(|p| p.name == pin);
        let has_ce = spec.chip_enable && pin_exists(format!("{r}CE"));
        let entries: Vec<(&str, String, String)> = if w == r {
            vec![
                (
                    "read",
                    if has_ce {
                        format!("{r}CE & !{r}WE")
                    } else {
                        format!("!{r}WE")
                    },
                    sel.clock(),
                ),
                (
                    "write",
                    if has_ce {
                        format!("{r}CE & {r}WE")
                    } else {
                        format!("{r}WE")
                    },
                    sel.clock(),
                ),
                ("idle", format!("!{r}CE"), sel.clock()),
            ]
        } else {
            vec![
                ("write", format!("{w}WE"), sel.write_clock()),
                (
                    "read",
                    if has_ce {
                        format!("{r}CE")
                    } else {
                        String::new()
                    },
                    sel.clock(),
                ),
                ("idle", format!("!{r}CE & !{w}WE"), sel.clock()),
            ]
        };
        for (kind, when, pin) in entries {
            if let Some(joules) = energy_j.get(kind) {
                if kind != "idle" || has_ce {
                    energy.push(Energy {
                        kind: kind.to_string(),
                        when,
                        joules: *joules,
                        pin: Some(pin),
                    });
                }
            }
        }
    }
    let is_physical_only = |cell: &str| {
        tech.stdcells.fillers.iter().any(|(_, name)| name == cell)
            || tech.stdcells.tap.as_ref().is_some_and(|t| t.cell == cell)
    };
    let mut leakage = 0.0;
    let mut drawn_cells = 0usize;
    for (cell, count) in inputs.cell_counts {
        let each = match inputs.periphery.iter().find(|c| c.cell.name == *cell) {
            Some(drawn) => {
                drawn_cells += *count;
                drawn_leakage_with(
                    tech,
                    inputs.pdk_root,
                    corner,
                    drawn,
                    &dir.join("drawn"),
                    inputs.limits,
                )?
            }
            None => match lib.cell_leakage_w(cell) {
                Ok(w) => w,
                Err(_) if is_physical_only(cell) => 0.0,
                Err(e) => return Err(e.to_string()),
            },
        };
        leakage += each * *count as f64;
    }
    let mut cells = 0usize;
    let mut cell_ports = 1u32;
    for b in &design.blocks {
        let BlockKind::BitcellArray {
            rows,
            columns,
            reference_columns,
            ports,
        } = b.kind;
        cells += rows as usize * (columns + reference_columns) as usize;
        cell_ports = ports;
    }
    if cells > 0 {
        leakage += bitcell_leakage_with(
            tech,
            inputs.pdk_root,
            corner,
            cell_ports,
            &dir.join("bitcell"),
            inputs.limits,
        )? * cells as f64;
    }
    method.insert(
        "leakage".to_string(),
        format!(
            "sum of the cell_leakage_power of the {} standard cells in the PDK's library ({}), the simulated leakage of the {drawn_cells} drawn periphery cells (operating point with their pins at the levels of an idle macro) and the simulated leakage of the {cells} bitcells (operating point with the word line low and the bitlines high, mean of a cell in each state, storage nodes checked to be at the rails); not a simulation of the macro",
            inputs.cell_counts.values().sum::<usize>() - drawn_cells,
            corner.stdcell_liberty
        ),
    );
    Ok((
        Characterisation {
            schema: SCHEMA.into(),
            name: spec.name.clone(),
            corner: corner_label(corner),
            vdd: corner.vdd,
            temp_c: corner.temp_c,
            area_um2: inputs.area_um2,
            power: tech.stdcells.power.clone(),
            ground: tech.stdcells.ground.clone(),
            pins,
            min_period_s: min_period,
            min_pulse_high_s: min_high,
            min_pulse_low_s: min_low,
            energy_pin: Some(clock_name),
            energy,
            leakage_w: Some(leakage),
            slew_thresholds: SLEW_THRESHOLDS,
            method,
            not_characterised,
        },
        measured,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustsram_gen::netlist::PinHint;

    #[test]
    fn the_shortest_passing_period_has_only_passing_ones_above_it() {
        let scan = [(5e-9, true), (3e-9, false), (4e-9, true), (3.5e-9, true)];
        assert_eq!(shortest_passing(&scan), (Some(3.5e-9), Some(3e-9)));
        // A pass below a failure does not count.
        let scan = [(5e-9, true), (4e-9, false), (3e-9, true)];
        assert_eq!(shortest_passing(&scan), (Some(5e-9), Some(4e-9)));
        assert_eq!(shortest_passing(&[(5e-9, false)]), (None, Some(5e-9)));
        assert_eq!(shortest_passing(&[(5e-9, true)]), (Some(5e-9), None));
        assert_eq!(shortest_passing(&[]), (None, None));
    }

    #[test]
    fn the_storage_nodes_of_a_cell_are_its_two_internal_nodes() {
        let cell = "
.SUBCKT cell BLC BLT WL VDD VSS
MN0 NC NT VSS VSS n w=1 l=1
MN1 NT NC VSS VSS n w=1 l=1
MN3 NC WL BLC VSS n w=1 l=1
MN2 BLT WL NT VSS n w=1 l=1
MP1 NT NC VDD VDD p w=1 l=1
MP0 NC NT VDD VDD p w=1 l=1
.ENDS";
        assert_eq!(
            storage_nodes(cell).unwrap(),
            ("nc".to_string(), "nt".to_string())
        );
        // A cell with a third internal node is not guessed at.
        let more = cell.replace("MN2 BLT WL NT", "R9 X NT 1\nMN2 BLT WL X");
        assert!(storage_nodes(&more).is_err());
        assert!(storage_nodes(".SUBCKT cell A B\nR0 A B 1\n.ENDS").is_err());
    }

    fn design() -> Design {
        let mut d = Design::new("s", "VDD", "VSS");
        d.port("CLK", PortDir::Input, PortKind::Clock, PinHint::Corner);
        d.port("CE", PortDir::Input, PortKind::Signal, PinHint::Corner);
        d.port("WE", PortDir::Input, PortKind::Signal, PinHint::Corner);
        for i in 0..3 {
            d.bus_port("ADDR", i, PortDir::Input, PinHint::Corner);
        }
        for i in 0..2 {
            d.bus_port("DIN", i, PortDir::Input, PinHint::Bit(i));
        }
        for i in 0..2 {
            d.bus_port("DOUT", i, PortDir::Output, PinHint::Bit(i));
        }
        d
    }

    fn spec() -> MemorySpec {
        MemorySpec::from_toml(
            "name='s'\nproduct='sram'\npdk='x'\nwords=8\nwidth=2\nports='1rw'\nchip_enable=true",
        )
        .unwrap()
    }

    /// The pins of a memory with two ports of the given prefixes, as the generator names
    /// them (a port that only writes has no chip enable and no output, one that only
    /// reads no write enable and no data input).
    fn two_ports(first: &str, second: &str) -> Design {
        let mut d = Design::new("s", "VDD", "VSS");
        for p in [first, second] {
            let (writes, reads) = match p {
                "W_" => (true, false),
                "R_" => (false, true),
                _ => (true, true),
            };
            d.port(
                &format!("{p}CLK"),
                PortDir::Input,
                PortKind::Clock,
                PinHint::Corner,
            );
            if reads {
                d.port(
                    &format!("{p}CE"),
                    PortDir::Input,
                    PortKind::Signal,
                    PinHint::Corner,
                );
            }
            if writes {
                d.port(
                    &format!("{p}WE"),
                    PortDir::Input,
                    PortKind::Signal,
                    PinHint::Corner,
                );
            }
            for i in 0..3 {
                d.bus_port(&format!("{p}ADDR"), i, PortDir::Input, PinHint::Corner);
            }
            for i in 0..2 {
                if writes {
                    d.bus_port(&format!("{p}DIN"), i, PortDir::Input, PinHint::Bit(i));
                }
                if reads {
                    d.bus_port(&format!("{p}DOUT"), i, PortDir::Output, PinHint::Bit(i));
                }
            }
        }
        d
    }

    #[test]
    fn a_memory_with_two_ports_is_characterised_port_by_port() {
        let spec = |ports: &str| {
            MemorySpec::from_toml(&format!(
                "name='s'\nproduct='sram'\npdk='x'\nwords=8\nwidth=2\nports='{ports}'\nchip_enable=true"
            ))
            .unwrap()
        };
        // Two read/write ports: a run per port, the other's clock held low.
        let d = two_ports("A_", "B_");
        let sels = PortSel::of(&d);
        assert_eq!(sels.len(), 2);
        assert_eq!(
            (sels[1].clock(), sels[1].held.clone()),
            ("B_CLK".into(), vec!["A_CLK".to_string()])
        );
        let s = stimulus(&spec("2rw"), &d, 0, 7, &sels[1]);
        assert_eq!(s.clock, "B_CLK");
        assert_eq!(s.vectors.held_clocks, ["A_CLK"]);
        let at = |name: &str| s.vectors.inputs.iter().position(|n| n == name).unwrap();
        // Port A stays idle; port B writes word 7 in cycle 2 and reads it back in cycle 4.
        for (k, cycle) in s.vectors.cycles.iter().enumerate() {
            assert!(!cycle.0[at("A_CE")] && !cycle.0[at("A_WE")], "cycle {k}");
        }
        assert!(s.vectors.cycles[2].0[at("B_CE")] && s.vectors.cycles[2].0[at("B_WE")]);
        assert!(s.vectors.cycles[2].0[at("B_ADDR[2]")]);
        assert!(!s.vectors.cycles[4].0[at("B_WE")]);
        // Only port B's outputs are compared.
        let out = |name: &str| s.vectors.outputs.iter().position(|n| n == name).unwrap();
        assert!(s.vectors.cycles[4].1[out("B_DOUT[0]")].is_some());
        assert!(
            s.vectors
                .cycles
                .iter()
                .all(|c| c.1[out("A_DOUT[0]")].is_none())
        );
        assert!(sels[1].owns("B_DIN") && !sels[1].owns("A_DIN"));
        // The view holds the pins of both runs, in the interface's order.
        let order: Vec<String> = rustsram_views::verilog::interface(&d)
            .into_iter()
            .map(|(name, _, _)| name)
            .collect();
        let pin = |name: &str, direction: &str| Pin {
            name: name.into(),
            width: None,
            direction: direction.into(),
            clock: false,
            capacitance_f: None,
            constraint: None,
            arcs: Vec::new(),
        };
        let of = |run: &str| -> Vec<Pin> {
            order
                .iter()
                .filter(|n| n.starts_with(run))
                .map(|n| pin(n, run))
                .collect()
        };
        let mut pins = of("A_");
        merge_pins(&mut pins, of("B_"), &sels[1], &order);
        let names: Vec<&str> = pins.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, order.iter().map(String::as_str).collect::<Vec<_>>());
        assert!(
            pins.iter()
                .all(|p| p.name.starts_with(p.direction.as_str()))
        );
        assert!(names.contains(&"B_DOUT") && names.contains(&"A_DOUT"));

        // A write port and a read port: one run, writes through W, reads through R.
        let d = two_ports("W_", "R_");
        let sels = PortSel::of(&d);
        assert_eq!(sels.len(), 1);
        let sel = &sels[0];
        assert_eq!(
            (sel.clock(), sel.write_clock()),
            ("R_CLK".into(), "W_CLK".into())
        );
        assert_eq!(sel.clock_of("W_DIN"), "W_CLK");
        assert_eq!(sel.clock_of("R_ADDR"), "R_CLK");
        let s = stimulus(&spec("1r1w"), &d, 0, 7, sel);
        assert!(s.vectors.held_clocks.is_empty());
        let at = |name: &str| s.vectors.inputs.iter().position(|n| n == name).unwrap();
        let (write, read) = (&s.vectors.cycles[1].0, &s.vectors.cycles[3].0);
        assert!(write[at("W_WE")] && !write[at("R_CE")]);
        assert!(!read[at("W_WE")] && read[at("R_CE")]);
        assert_eq!(s.kinds[0], Cycle::Idle);

        // Without a read enable the read port reads in the writes too: never the word written.
        let mut d = two_ports("W_", "R_");
        d.ports.retain(|p| p.name != "R_CE");
        let sel = &PortSel::of(&d)[0];
        let s = stimulus(&spec("1r1w"), &d, 0, 7, sel);
        let at = |name: &str| s.vectors.inputs.iter().position(|n| n == name).unwrap();
        let word = |k: usize, port: &str| -> u32 {
            (0..3)
                .filter(|i| s.vectors.cycles[k].0[at(&format!("{port}ADDR[{i}]"))])
                .map(|i| 1 << i)
                .sum()
        };
        for k in (0..s.kinds.len()).filter(|k| s.kinds[*k] == Cycle::Write) {
            assert_ne!(word(k, "W_"), word(k, "R_"), "cycle {k}");
        }
        assert_eq!(s.kinds[0], Cycle::Read);
        // Cycle 6 writes word 0 and reads word 7 (the inverse pattern); cycle 7 reads the
        // rewritten word 0, also the inverse pattern.
        let read = |k: usize| s.vectors.cycles[k].1.clone();
        assert_eq!((word(6, "W_"), word(6, "R_")), (0, 7));
        assert_eq!(read(6), [Some(false), Some(true)]);
        assert_eq!(read(7), read(6));
        assert_eq!(read(5), [Some(true), Some(false)]);
    }

    #[test]
    fn the_stimulus_makes_every_output_rise_and_fall() {
        let sel = &PortSel::of(&design())[0];
        let s = stimulus(&spec(), &design(), 0, 7, sel);
        assert_eq!(s.vectors.cycles.len(), 10);
        assert_eq!(s.vectors.inputs[..2], ["CE".to_string(), "WE".to_string()]);
        // Cycle 2 writes word 7 (all address bits high) with the inverse pattern.
        let (ins, outs) = &s.vectors.cycles[2];
        assert_eq!(ins, &[true, true, true, true, true, false, true]);
        assert_eq!(outs, &[None, None]);
        // Reads: word 0 (pattern 1,0), word 7 (0,1), word 0, then after the rewrite 0,1.
        let read = |k: usize| s.vectors.cycles[k].1.clone();
        assert_eq!(read(3), [Some(true), Some(false)]);
        assert_eq!(read(4), [Some(false), Some(true)]);
        assert_eq!(read(5), [Some(true), Some(false)]);
        // The write of cycle 6 leaves the output as it was.
        assert_eq!(read(6), read(5));
        assert_eq!(read(7), [Some(false), Some(true)]);
        assert_eq!(read(9), read(7));
        assert_eq!(s.kinds[0], Cycle::Idle);
        assert_eq!(s.kinds[8], Cycle::Idle);
        // Idle cycles do not enable the memory.
        assert!(!s.vectors.cycles[8].0[0]);
        // Each output has a rising and a falling edge among the reads.
        for j in 0..2 {
            let values: Vec<bool> = (3..8).filter_map(|k| s.vectors.cycles[k].1[j]).collect();
            assert!(values.windows(2).any(|w| !w[0] && w[1]), "{values:?}");
            assert!(values.windows(2).any(|w| w[0] && !w[1]), "{values:?}");
        }
    }

    #[test]
    fn without_a_chip_enable_the_idle_cycles_read() {
        let mut spec = spec();
        spec.chip_enable = false;
        let mut d = design();
        d.ports.retain(|p| p.name != "CE");
        let s = stimulus(&spec, &d, 0, 7, &PortSel::of(&d)[0]);
        assert_eq!(s.kinds[0], Cycle::Read);
        assert_eq!(s.vectors.inputs[0], "WE");
    }

    #[test]
    fn corners_are_named_like_the_pdk_names_its_views() {
        let corner = |name: &str, vdd: f64, temp_c: f64| Corner {
            name: name.into(),
            vdd,
            temp_c,
            mos_section: String::new(),
            stdcell_liberty: String::new(),
            mismatch_section: None,
            timing_view: true,
        };
        assert_eq!(
            corner_label(&corner("slow", 1.08, 125.0)),
            "slow_1p08V_125C"
        );
        assert_eq!(corner_label(&corner("typ", 1.2, 25.0)), "typ_1p20V_25C");
        assert_eq!(
            corner_label(&corner("fast", 1.32, -55.0)),
            "fast_1p32V_m55C"
        );
    }
}
