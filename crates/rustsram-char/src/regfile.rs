// SPDX-License-Identifier: Apache-2.0
//! The characterisation of a register file at one corner, from a simulation of its
//! extracted netlist.
//!
//! One run of a fixed stimulus on the whole macro, answered as the behavioural model says,
//! gives:
//!
//! * the delay of read data after a change of the read address (an unregistered read) and
//!   after the clock edge (a write to the word that is read, or a read register), for
//!   every read port;
//! * the arrival of the clock at the flip-flops of the write inputs, of the read
//!   registers and at the clock gates, from which the constraints of the capturing cells
//!   in the PDK's library become constraints at the pins;
//! * for a read register, how long the read data takes to settle at its flip-flops after
//!   a change of the address: that much, and the flip-flop's own set-up time, is the
//!   set-up time of the read address;
//! * the supply energy of a cycle with a write, with a change of the read addresses, and
//!   of an idle cycle.
//!
//! The minimum clock period is found by simulating the stimulus again at shorter periods
//! ([`crate::sram::scan`]). Leakage is the sum of the library's values for the cells of
//! the macro. Every method is stated in the view.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::path::Path;

use rustsram_gen::netlist::{Design, PortDir, PortKind};
use rustsram_spec::{MemorySpec, WriteMask};
use rustsram_tech::{Corner, Tech};
use rustsram_verify::circuit::{self, Point, Prepared, Timeline, Vectors};
use rustsram_verify::raw::Waveforms;
use rustsram_verify::reduce;
use rustsram_verify::simulator;
use rustsram_verify::tools::Limits;
use rustsram_views::verilog;

use crate::liberty::CellLibrary;
use crate::model::{Arc, Characterisation, Constraint, DelayTable, Energy, Pin, SCHEMA};
use crate::sram::{
    GUARD, LOADS_F, SCAN_POINTS, SLEW_THRESHOLDS, TRANSITIONS_S, constraint, corner_label,
    first_crossing, last_crossing, pin_capacitance, scan, shortest_passing, transition,
};

/// What kind of cycle a clock edge starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cycle {
    /// Nothing changes.
    Idle,
    /// One write port writes a word with every bit changing.
    Write,
    /// Every read address changes; no write.
    Read,
}

/// The stimulus: per cycle the inputs to apply (see
/// [`verilog::directed_vector_testbench`]), the kind of cycle, and whether the read
/// addresses differ from the cycle before.
#[derive(Clone, Debug)]
pub struct Stimulus {
    /// Inputs per cycle as `(port, Verilog literal)`.
    pub rows: Vec<Vec<(String, String)>>,
    /// Kind of each cycle.
    pub kinds: Vec<Cycle>,
    /// Whether the read addresses of a cycle differ from those of the cycle before.
    pub address_changed: Vec<bool>,
}

/// The words a stimulus addresses: every word of a small register file, and otherwise the
/// words that exercise every address bit (as the circuit simulation of the gate does).
pub fn words(spec: &MemorySpec) -> Vec<u32> {
    if spec.words <= circuit::CircuitOptions::EVERY_WORD_LIMIT {
        (0..spec.words).collect()
    } else {
        verilog::focus_words(spec)
    }
}

/// The fixed stimulus over `words`. The first write port fills the words with a pattern
/// and its inverse in turn while every read port shows the first of them; the read
/// addresses then visit every word and return (every output switches at each step, after
/// an address change); the last write port writes the first word twice while it is read
/// (every output switches both ways after a clock edge); an idle cycle ends the run.
pub fn stimulus(spec: &MemorySpec, design: &Design, words: &[u32]) -> Stimulus {
    let width = spec.width as usize;
    let addr_bits = spec.organisation().addr_bits;
    let (n_read, n_write) = (spec.ports.readers(), spec.ports.writers());
    let pattern = |inverse: bool| -> String {
        // Bit i of the word is 1 when i is even; the literal lists the highest bit first.
        let bits: String = (0..width)
            .rev()
            .map(|i| if (i % 2 == 0) != inverse { '1' } else { '0' })
            .collect();
        format!("{width}'b{bits}")
    };
    let address = |word: u32| format!("{addr_bits}'d{word}");
    let has = |port: &str| {
        design
            .ports
            .iter()
            .any(|p| p.name == port || p.bus.as_ref().is_some_and(|(bus, _)| bus == port))
    };
    let mask_bits = match spec.write_mask {
        WriteMask::None => 0,
        _ => spec.width / spec.write_mask.granule(spec.width),
    };
    let first = words[0];
    let last_port = n_write.saturating_sub(1);
    // (kind, write port and word and inverse pattern, read word)
    let mut plan: Vec<(Cycle, Option<(u32, u32, bool)>, u32)> = vec![(Cycle::Idle, None, first)];
    for (i, word) in words.iter().enumerate() {
        plan.push((Cycle::Write, Some((0, *word, i % 2 == 1)), first));
    }
    for word in words.iter().skip(1).chain(std::iter::once(&first)) {
        plan.push((Cycle::Read, None, *word));
    }
    // With an even number of words the last step back to the first word changes nothing
    // at the outputs when the last word holds the same pattern; the two writes below
    // switch every output both ways in any case.
    plan.push((Cycle::Write, Some((last_port, first, true)), first));
    plan.push((Cycle::Write, Some((last_port, first, false)), first));
    plan.push((Cycle::Idle, None, first));
    let mut rows = Vec::with_capacity(plan.len());
    let mut kinds = Vec::with_capacity(plan.len());
    let mut address_changed = Vec::with_capacity(plan.len());
    let mut read_before = None;
    for (kind, write, read) in plan {
        let mut row: Vec<(String, String)> = Vec::new();
        if has("CE") {
            row.push(("CE".into(), "1'b1".into()));
        }
        for m in 0..n_write {
            let active = write.filter(|(port, _, _)| *port == m);
            row.push((
                format!("W{m}_EN"),
                format!("1'b{}", u8::from(active.is_some())),
            ));
            let (word, inverse) =
                active.map_or((first, false), |(_, word, inverse)| (word, inverse));
            row.push((format!("W{m}_ADDR"), address(word)));
            row.push((format!("W{m}_DATA"), pattern(inverse)));
            if mask_bits > 0 {
                row.push((format!("W{m}_MASK"), format!("{{{mask_bits}{{1'b1}}}}")));
            }
        }
        for n in 0..n_read {
            row.push((format!("R{n}_ADDR"), address(read)));
            if spec.registered_read {
                row.push((format!("R{n}_EN"), "1'b1".into()));
            }
        }
        rows.push(row);
        kinds.push(kind);
        address_changed.push(read_before.is_some_and(|before| before != read));
        read_before = Some(read);
    }
    Stimulus {
        rows,
        kinds,
        address_changed,
    }
}

/// Delays of one kind of arc to the outputs of one read port, in seconds.
#[derive(Clone, Copy, Debug, Default, PartialEq, serde::Serialize)]
pub struct ArcTimes {
    /// Latest delay of a rising output.
    pub rise_s: f64,
    /// Latest delay of a falling output.
    pub fall_s: f64,
    /// Longest transition of a rising output.
    pub rise_transition_s: f64,
    /// Longest transition of a falling output.
    pub fall_transition_s: f64,
}

/// What one run measured, in seconds and joules.
#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct Measured {
    /// Per read port: read data after the clock edge (write-through, or the read register).
    pub clocked: BTreeMap<u32, ArcTimes>,
    /// Per read port: read data after a change of the read address (unregistered read).
    pub from_address: BTreeMap<u32, ArcTimes>,
    /// Earliest and latest arrival of the clock at a flip-flop of a write input.
    pub clock_to_write_flop_s: Option<(f64, f64)>,
    /// Earliest and latest arrival of the clock at a flip-flop of a read register.
    pub clock_to_read_flop_s: Option<(f64, f64)>,
    /// Earliest and latest arrival of the clock at a clock gate.
    pub clock_to_gate_s: Option<(f64, f64)>,
    /// Latest settling of read data at a read register after a change of the address.
    pub address_to_register_s: Option<f64>,
    /// Longest transition of the clock at a capturing cell.
    pub internal_transition_s: f64,
    /// Mean energy of a cycle by kind (`write`, `read`, `idle`).
    pub energy_j: BTreeMap<String, f64>,
    /// The clock periods the stimulus was simulated at again, and whether it passed.
    pub period_scan: Vec<(f64, bool)>,
    /// Wall-clock seconds of the simulator.
    pub wall_s: f64,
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
    /// The technology.
    pub tech: &'a Tech,
    /// The installed PDK.
    pub pdk_root: &'a Path,
    /// The extracted netlists of the whole macro, from the labelled layout.
    pub prepared: &'a Prepared,
    /// Outline area in square micrometres.
    pub area_um2: f64,
    /// Clock period of the run in seconds.
    pub period_s: f64,
    /// Find the minimum period by simulating at shorter periods.
    pub period_scan: bool,
    /// Scan runs of a corner at a time.
    pub scan_parallel: usize,
    /// Work directory.
    pub dir: &'a Path,
    /// Limits of one simulator run.
    pub limits: Limits,
}

/// Clock period of a characterisation run when none is given, in seconds.
pub fn default_period_s(tech: &Tech) -> f64 {
    tech.simulation.regfile_period_ps * 1e-12
}

/// The nets on pin `pin` of the instances of role `role` whose name passes `keep`.
fn role_nets(
    design: &Design,
    tech: &Tech,
    role: &str,
    pin: &str,
    keep: &dyn Fn(&str) -> bool,
) -> Vec<String> {
    let mut out = Vec::new();
    let Ok(binding) = tech.role(role) else {
        return out;
    };
    let Some(pin) = binding.pins.get(pin) else {
        return out;
    };
    for inst in design
        .insts
        .iter()
        .filter(|i| i.cell == binding.cell && keep(&i.name))
    {
        if let Some((_, net)) = inst.pins.iter().find(|(p, _)| p == pin) {
            let name = &design.nets[net.0 as usize];
            if !out.contains(name) {
                out.push(name.clone());
            }
        }
    }
    out
}

fn widen(slot: &mut Option<(f64, f64)>, t: f64) {
    *slot = Some(match *slot {
        None => (t, t),
        Some((lo, hi)) => (lo.min(t), hi.max(t)),
    });
}

/// Simulates the vectors at `timeline` and returns the waveforms if every sample is right.
#[allow(clippy::too_many_arguments)]
fn simulate(
    inputs: &Inputs<'_>,
    corner: &Corner,
    vectors: &Vectors,
    timeline: Timeline,
    saved: &[String],
    dir: &Path,
    limits: Limits,
) -> Result<Result<(Waveforms, f64), String>, String> {
    let (tech, design) = (inputs.tech, inputs.design);
    let (post, dut) = inputs
        .prepared
        .netlists
        .get(&corner.name)
        .ok_or_else(|| format!("no netlist for corner {}", corner.name))?;
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let point = Point {
        label: corner.name.clone(),
        corner: corner.clone(),
        section: corner.mos_section.clone(),
        seed: None,
    };
    let text = circuit::deck(
        tech,
        inputs.pdk_root,
        post,
        design,
        vectors,
        &point,
        timeline,
        &dut.display().to_string(),
        saved,
        None,
    )?;
    fs::write(dir.join("tb.spice"), text).map_err(|e| e.to_string())?;
    let log = dir.join("tb.log");
    let (w, ran) = simulator::transient(
        tech,
        inputs.pdk_root,
        dir,
        "tb.spice",
        "tb.raw",
        &log,
        limits,
    )
    .map_err(|e| e.to_string())?;
    let outcome = circuit::judge(
        &w,
        post,
        tech,
        vectors,
        corner.vdd,
        timeline,
        &corner.name,
        &[],
    )?;
    if outcome.checks == 0 || outcome.mismatches > 0 {
        return Ok(Err(format!(
            "{} of {} samples wrong ({})",
            outcome.mismatches,
            outcome.checks,
            outcome.first_mismatches.join(", ")
        )));
    }
    Ok(Ok((w, ran.wall_s)))
}

/// Characterises the register file at `corner`.
pub fn characterise(
    inputs: &Inputs<'_>,
    corner: &Corner,
) -> Result<(Characterisation, Measured), String> {
    let (tech, design, spec) = (inputs.tech, inputs.design, inputs.spec);
    let sim = &tech.simulation;
    let (post, _) = inputs
        .prepared
        .netlists
        .get(&corner.name)
        .ok_or_else(|| format!("no netlist for corner {}", corner.name))?;
    let dir = inputs.dir.join(&corner.name);
    let stimulus = stimulus(spec, design, &words(spec));
    let vectors = circuit::directed_vectors(spec, design, &dir.join("vectors"), &stimulus.rows)
        .map_err(|e| e.to_string())?;
    let timeline = Timeline {
        period: inputs.period_s,
        slew: sim.input_slew_ps * 1e-12,
        sample_fraction: Timeline::BEFORE_INPUTS,
        lead: 0.0,
    };
    // ---- what is watched inside ---------------------------------------------------------------------
    let present = |net: &String| post.internal(net).is_some();
    let write_flop = |name: &str| name.starts_with("u_w");
    let read_flop = |name: &str| name.starts_with("u_r");
    let write_clocks = role_nets(design, tech, "dff", "clk", &write_flop);
    let read_clocks = role_nets(design, tech, "dff", "clk", &read_flop);
    let read_inputs = role_nets(design, tech, "dff", "d", &read_flop);
    let gate_clocks = role_nets(design, tech, "icg", "clk", &|_| true);
    let mut saved: Vec<String> = Vec::new();
    for net in write_clocks
        .iter()
        .chain(&read_clocks)
        .chain(&read_inputs)
        .chain(&gate_clocks)
        .filter(|n| present(n))
    {
        if !saved.contains(net) {
            saved.push(net.clone());
        }
    }
    let (w, wall_s) = simulate(
        inputs,
        corner,
        &vectors,
        timeline,
        &saved,
        &dir.join("main"),
        inputs.limits,
    )?
    .map_err(|e| {
        format!(
            "the characterisation stimulus is not answered correctly at {}: {e}",
            corner.name
        )
    })?;
    let vdd = corner.vdd;
    let half = vdd / 2.0;
    let n = vectors.cycles.len();
    let mut m = Measured {
        wall_s,
        ..Measured::default()
    };
    // ---- outputs ----------------------------------------------------------------------------------
    for (j, port) in vectors.outputs.iter().enumerate() {
        let Some((read_port, _)) = port
            .strip_prefix('R')
            .and_then(|rest| rest.split_once("_DATA["))
        else {
            continue;
        };
        let read_port: u32 = read_port
            .parse()
            .map_err(|_| format!("output {port} is not read data"))?;
        let node = post
            .node(port)
            .ok_or_else(|| format!("{port} is not a pin of the netlist"))?;
        let var = w
            .index(&format!("v({node})"))
            .ok_or_else(|| format!("{port} is not in the waveforms"))?;
        for k in 1..n {
            let (Some(before), Some(now)) = (vectors.cycles[k - 1].1[j], vectors.cycles[k].1[j])
            else {
                continue;
            };
            if before == now {
                continue;
            }
            let (from, to) = (timeline.sample(k - 1), timeline.sample(k));
            let t = last_crossing(&w, var, half, from, to, now)
                .ok_or_else(|| format!("{port} does not switch before the sample of cycle {k}"))?;
            let slew = transition(&w, var, vdd, from, to, now)
                .ok_or_else(|| format!("{port}: no transition time in cycle {k}"))?;
            // After a change of the address without a read register: from the address.
            let from_address = stimulus.address_changed[k] && !spec.registered_read;
            let (delay, slot) = if from_address {
                (
                    t - timeline.change(k - 1),
                    m.from_address.entry(read_port).or_default(),
                )
            } else {
                (
                    t - timeline.edge(k),
                    m.clocked.entry(read_port).or_default(),
                )
            };
            if delay <= 0.0 {
                return Err(format!(
                    "{port} switches {:.0} ps before its cause in cycle {k}",
                    -delay * 1e12
                ));
            }
            if now {
                slot.rise_s = slot.rise_s.max(delay);
                slot.rise_transition_s = slot.rise_transition_s.max(slew);
            } else {
                slot.fall_s = slot.fall_s.max(delay);
                slot.fall_transition_s = slot.fall_transition_s.max(slew);
            }
        }
    }
    let complete = |arcs: &BTreeMap<u32, ArcTimes>| {
        arcs.len() == spec.ports.readers() as usize
            && arcs.values().all(|a| a.rise_s > 0.0 && a.fall_s > 0.0)
    };
    if !complete(&m.clocked) || (!spec.registered_read && !complete(&m.from_address)) {
        return Err(
            "not every read port showed a rising and a falling output for each of its arcs".into(),
        );
    }
    // ---- the clock inside the macro ---------------------------------------------------------------
    let internal = |net: &String| w.index(&circuit::probe_voltage(post, tech, net)?);
    for k in 1..n {
        let edge = timeline.edge(k);
        let until = edge + timeline.period / 2.0;
        for (nets, slot) in [
            (&write_clocks, &mut m.clock_to_write_flop_s),
            (&read_clocks, &mut m.clock_to_read_flop_s),
            (&gate_clocks, &mut m.clock_to_gate_s),
        ] {
            for net in nets.iter() {
                let Some(var) = internal(net) else { continue };
                if let Some(t) = first_crossing(&w, var, half, edge - timeline.slew, until, true) {
                    widen(slot, (t - edge).max(0.0));
                    if let Some(s) = transition(&w, var, vdd, edge - timeline.slew, until, true) {
                        m.internal_transition_s = m.internal_transition_s.max(s);
                    }
                }
            }
        }
        if stimulus.address_changed[k] {
            let (from, to) = (timeline.change(k - 1) - timeline.slew, edge);
            for net in &read_inputs {
                let Some(var) = internal(net) else { continue };
                if let Some((t, _)) = w.crossings(var, half, from, to).into_iter().next_back() {
                    let after = t - timeline.change(k - 1);
                    m.address_to_register_s =
                        Some(m.address_to_register_s.map_or(after, |old| old.max(after)));
                }
            }
        }
    }
    // ---- energy -----------------------------------------------------------------------------------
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
        let name = match kind {
            Cycle::Write => "write",
            Cycle::Read => "read",
            Cycle::Idle => "idle",
        };
        let slot = sums.entry(name).or_insert((0.0, 0));
        slot.0 += -vdd * w.integral(supply, from, to);
        slot.1 += 1;
    }
    for (name, (sum, count)) in sums {
        m.energy_j.insert(name.to_string(), sum / f64::from(count));
    }
    // ---- minimum period ---------------------------------------------------------------------------
    if inputs.period_scan {
        let lower = m
            .clocked
            .values()
            .map(|a| a.rise_s.max(a.fall_s))
            .fold(0.0, f64::max);
        let scan_limits = inputs
            .limits
            .subdivide(inputs.scan_parallel.clamp(1, SCAN_POINTS));
        m.period_scan = scan(
            lower,
            inputs.period_s,
            inputs.scan_parallel,
            &dir,
            &|period, run_dir| {
                let at = Timeline { period, ..timeline };
                Ok(simulate(inputs, corner, &vectors, at, &[], run_dir, scan_limits)?.is_ok())
            },
        )?;
    }

    // ---- the PDK's cells at this corner -----------------------------------------------------------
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
    let span = SLEW_THRESHOLDS.1 - SLEW_THRESHOLDS.0;
    let input_transition = timeline.slew * span;
    let internal_transition = if m.internal_transition_s > 0.0 {
        m.internal_transition_s
    } else {
        input_transition
    };
    let mut method = BTreeMap::new();
    let mut not_characterised = BTreeMap::new();
    let lib_name = lib_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    // Set-up and hold of a cell of the library, shifted by the arrival of the clock there.
    let shifted = |cell_role: &str,
                   data: &str,
                   clock: &str,
                   arrival: Option<(f64, f64)>|
     -> Result<Option<(f64, f64)>, String> {
        let Some((early, late)) = arrival else {
            return Ok(None);
        };
        let cell = &role(cell_role)?.cell;
        let (d, c) = (pin_of(cell_role, data)?, pin_of(cell_role, clock)?);
        let setup = constraint(
            &lib,
            cell,
            &d,
            &c,
            "setup_rising",
            internal_transition,
            input_transition,
        )?;
        let hold = constraint(
            &lib,
            cell,
            &d,
            &c,
            "hold_rising",
            internal_transition,
            input_transition,
        )?;
        Ok(Some(crate::sram::captured_window(
            setup,
            hold,
            early,
            late,
            internal_transition,
        )))
    };
    let write_times = shifted("dff", "d", "clk", m.clock_to_write_flop_s)?;
    let read_flop_times = shifted("dff", "d", "clk", m.clock_to_read_flop_s)?;
    let gate_times = shifted("icg", "en", "clk", m.clock_to_gate_s)?;
    // With a chip enable, a port's enable reaches its capturing cell through the AND with
    // CE (`w<m>_en_ce` before the write enable's flip-flop, `r<n>_en_ce` before the read
    // register's clock gate), and CE through both: their set-up is longer by that gate,
    // from the library at the capturing cell's input, `GUARD` times. Without it the read
    // enable and CE of `rf_16x8_reg_ce` were stated 68 ps before the clock; the window runs
    // of `rustsram verify` (each input only inside its stated window) then never opened the
    // read registers' clock at any corner, and every read stayed 0 (2026-11-18).
    let ce_gated = design.insts.iter().any(|i| i.name.ends_with("_en_ce"));
    let through_and = |cell_role: &str, pin: &str| -> Result<f64, String> {
        if !ce_gated {
            return Ok(0.0);
        }
        let gate = role("and2")?;
        let load = lib
            .pin_capacitance_f(&role(cell_role)?.cell, &pin_of(cell_role, pin)?)
            .map_err(|e| e.to_string())?
            + 2e-15;
        let (out, a) = (&gate.pins["x"], &gate.pins["a"]);
        let rise = lib
            .delay_s(&gate.cell, out, a, "cell_rise", internal_transition, load)
            .map_err(|e| e.to_string())?;
        let fall = lib
            .delay_s(&gate.cell, out, a, "cell_fall", internal_transition, load)
            .map_err(|e| e.to_string())?;
        Ok(GUARD * rise.max(fall))
    };
    let later = |times: Option<(f64, f64)>, by: f64| times.map(|(s, h)| (s + by, h));
    let enable_write_times = later(write_times, through_and("dff", "d")?);
    let enable_gate_times = later(gate_times, through_and("icg", "en")?);
    method.insert(
        "constraint".to_string(),
        format!(
            "set-up and hold of the capturing cell from the PDK's cell library ({lib_name}), the set-up {GUARD} times larger on the cell's own time and on the simulated delay of the clock to that cell (the earliest); the hold the latest simulated arrival of the clock plus its transition at the cell plus the cell's hold (a negative one counted as zero), {GUARD} times: the library measures each with the other relaxed, and a run with both at once failed with the times as they are. The read address of a read register is captured behind the read logic: its set-up time is that of the flip-flop plus {GUARD} times the simulated time the read data takes to settle at the flip-flops after a change of the address{}; its hold time assumes no delay in the read logic. An enable that passes the AND with the chip enable (and the chip enable itself) has a set-up longer by {GUARD} times that gate's delay from the library",
            m.address_to_register_s
                .map_or_else(String::new, |t| format!(" ({:.0} ps)", t * 1e12))
        ),
    );
    // ---- tables -----------------------------------------------------------------------------------
    let load0 = sim.output_load_ff * 1e-15;
    // The cell that drives an output, with its output pin and one of its inputs.
    let driver = |port: &str| -> Option<(String, String, String)> {
        let net = design.ports.iter().find(|p| p.name == port)?.net;
        design.insts.iter().find_map(|inst| {
            let (out_pin, _) = inst.pins.iter().find(|(_, n)| *n == net)?;
            let leaf = lib.library().group("cell", &inst.cell)?;
            let is_output = leaf.groups_of("pin").any(|p| {
                p.args.first().is_some_and(|n| n == out_pin)
                    && p.simple("direction") == Some("output")
            });
            let (in_pin, _) = inst.pins.iter().find(|(p, n)| *n != net && p != out_pin)?;
            is_output.then(|| (inst.cell.clone(), out_pin.clone(), in_pin.clone()))
        })
    };
    let root = role("buf8")?;
    let root_delay = |transition_s: f64| {
        lib.delay_s(
            &root.cell,
            &root.pins["x"],
            &root.pins["a"],
            "cell_rise",
            transition_s,
            20e-15,
        )
        .map_err(|e| e.to_string())
    };
    let tables = |times: &ArcTimes, port: &str, clocked: bool| -> Result<[DelayTable; 4], String> {
        let (cell, out_pin, in_pin) =
            driver(port).ok_or_else(|| format!("no library cell drives {port}"))?;
        let out = |table: &str, load: f64| {
            lib.delay_s(&cell, &out_pin, &in_pin, table, internal_transition, load)
                .map_err(|e| e.to_string())
        };
        let delay = |measured_s: f64, table: &str| -> Result<DelayTable, String> {
            let mut values = Vec::new();
            for transition_s in TRANSITIONS_S {
                // The transition of the clock moves the delay by what the root buffer
                // adds; the transition of an address is not varied.
                let shift = if clocked {
                    root_delay(transition_s)? - root_delay(input_transition)?
                } else {
                    0.0
                };
                let mut row = Vec::new();
                for load in LOADS_F {
                    row.push(measured_s + shift + out(table, load)? - out(table, load0)?);
                }
                values.push(row);
            }
            Ok(DelayTable {
                transitions_s: TRANSITIONS_S.to_vec(),
                loads_f: LOADS_F.to_vec(),
                values_s: values,
            })
        };
        let slope = |measured_s: f64, table: &str| -> Result<DelayTable, String> {
            let at0 = out(table, load0)?;
            let mut row = Vec::new();
            for load in LOADS_F {
                row.push(measured_s * out(table, load)? / at0);
            }
            Ok(DelayTable {
                transitions_s: TRANSITIONS_S.to_vec(),
                loads_f: LOADS_F.to_vec(),
                values_s: vec![row; TRANSITIONS_S.len()],
            })
        };
        Ok([
            delay(times.rise_s, "cell_rise")?,
            delay(times.fall_s, "cell_fall")?,
            slope(times.rise_transition_s, "rise_transition")?,
            slope(times.fall_transition_s, "fall_transition")?,
        ])
    };
    method.insert(
        "delay".to_string(),
        format!(
            "read data simulated on the extracted netlist at input transitions of {:.0} ps and a load of {:.1} fF, the latest output of each read port: after the clock edge (a write to the word that is read{}) and, without a read register, after a change of the read address. The other table entries add the difference the PDK's cell library gives for the output cell at that load and, for the clock, for the clock buffer ({}) at that transition; the transition of an address is not varied",
            input_transition * 1e12,
            load0 * 1e15,
            if spec.registered_read { ", through the read register" } else { "" },
            root.cell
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
    let clocks: Vec<String> = design
        .ports
        .iter()
        .filter(|p| p.kind == PortKind::Clock)
        .map(|p| p.name.clone())
        .collect();
    let write_clock = clocks
        .iter()
        .find(|c| c.as_str() == "WCLK")
        .cloned()
        .ok_or("the design has no write clock")?;
    let read_clock = clocks.iter().find(|c| c.as_str() == "RCLK").cloned();
    let mut pins: Vec<Pin> = Vec::new();
    for (name, dir_, width) in verilog::interface(design) {
        let bits: Vec<String> = match width {
            Some(w) => (0..w).map(|i| format!("{name}[{i}]")).collect(),
            None => vec![name.clone()],
        };
        let is_clock = clocks.contains(&name);
        let cap = bits
            .iter()
            .filter_map(|b| capacitance.get(b))
            .copied()
            .fold(None, |m: Option<f64>, v| Some(m.map_or(v, |m| m.max(v))));
        let read_port: Option<u32> = name
            .strip_prefix('R')
            .and_then(|rest| rest.split('_').next())
            .and_then(|digits| digits.parse().ok());
        let mut arcs = Vec::new();
        let mut pin_constraint = None;
        if dir_ == PortDir::Output {
            let port = read_port.ok_or_else(|| format!("output {name} is not read data"))?;
            let first_bit = &bits[0];
            let clock = read_clock.clone().unwrap_or_else(|| write_clock.clone());
            let times = m.clocked[&port];
            let [cell_rise, cell_fall, rise_transition, fall_transition] =
                tables(&times, first_bit, true)?;
            arcs.push(Arc {
                related: clock,
                timing_type: "rising_edge".into(),
                cell_rise,
                cell_fall,
                rise_transition,
                fall_transition,
            });
            if let Some(times) = m.from_address.get(&port) {
                let [cell_rise, cell_fall, rise_transition, fall_transition] =
                    tables(times, first_bit, false)?;
                arcs.push(Arc {
                    related: format!("R{port}_ADDR"),
                    timing_type: "combinational".into(),
                    cell_rise,
                    cell_fall,
                    rise_transition,
                    fall_transition,
                });
            }
        } else if !is_clock {
            let unseen = |what: &str, map: &mut BTreeMap<String, String>| {
                map.insert(
                    format!("constraint of {name}"),
                    format!("the clock was not seen at {what}"),
                );
            };
            let made = |times: (f64, f64), related: &String| Constraint {
                related: related.clone(),
                setup_s: times.0,
                hold_s: times.1,
            };
            if name.starts_with('W') {
                let times = if name.ends_with("_EN") {
                    enable_write_times
                } else {
                    write_times
                };
                match times {
                    Some(t) => pin_constraint = Some(made(t, &write_clock)),
                    None => unseen("the flip-flops of the write inputs", &mut not_characterised),
                }
            } else if name == "CE" {
                // Captured with the write inputs and, with a read register, at its clock
                // gates: the longer of each.
                let both = match (enable_write_times, enable_gate_times) {
                    (Some(a), Some(b)) => Some((a.0.max(b.0), a.1.max(b.1))),
                    (a, b) => a.or(b),
                };
                match both {
                    Some(t) => pin_constraint = Some(made(t, &write_clock)),
                    None => unseen("the cells that capture it", &mut not_characterised),
                }
            } else if let (Some(clock), true) = (&read_clock, name.ends_with("_EN")) {
                match enable_gate_times {
                    Some(t) => pin_constraint = Some(made(t, clock)),
                    None => unseen(
                        "the clock gate of the read register",
                        &mut not_characterised,
                    ),
                }
            } else if let (Some(clock), true) = (&read_clock, name.ends_with("_ADDR")) {
                match (read_flop_times, m.address_to_register_s) {
                    (Some((setup, hold)), Some(settle)) => {
                        pin_constraint = Some(made((setup + GUARD * settle, hold), clock));
                    }
                    _ => unseen(
                        "the read register, or its data did not move",
                        &mut not_characterised,
                    ),
                }
            }
            // The read address of an unregistered read has no constraint: its arc is
            // combinational.
        }
        pins.push(Pin {
            name: name.clone(),
            width,
            direction: if dir_ == PortDir::Output {
                "output".into()
            } else {
                "input".into()
            },
            clock: is_clock,
            capacitance_f: if dir_ == PortDir::Output { None } else { cap },
            constraint: pin_constraint,
            arcs,
        });
    }
    // ---- clock requirements ---------------------------------------------------------------------
    let mut min_period = BTreeMap::new();
    match shortest_passing(&m.period_scan) {
        (Some(shortest), failing) => {
            for clock in &clocks {
                min_period.insert(clock.clone(), GUARD * shortest);
            }
            method.insert(
                "min_period".to_string(),
                format!(
                    "{GUARD} times the shortest simulated clock period at which the characterisation stimulus (writes in consecutive cycles, read through at once) is answered correctly, every longer simulated period passing as well: {:.0} ps passes{}; periods simulated: {}. Every clock ran at the same period and phase",
                    shortest * 1e12,
                    failing.map_or_else(
                        || ", none of the simulated periods fails".to_string(),
                        |f| format!(", {:.0} ps fails", f * 1e12)
                    ),
                    m.period_scan
                        .iter()
                        .map(|(p, pass)| format!("{:.0} {}", p * 1e12, if *pass { "pass" } else { "fail" }))
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            );
        }
        _ => {
            not_characterised.insert(
                "min_period".to_string(),
                "no period scan was run".to_string(),
            );
        }
    }
    not_characterised.insert(
        "min_pulse_width".to_string(),
        "the clock ran at 50 % duty in every simulation: no other duty was tried".to_string(),
    );
    // ---- energy and leakage -----------------------------------------------------------------------
    let ce = if spec.chip_enable { "CE & " } else { "" };
    let enables: Vec<String> = (0..spec.ports.writers())
        .map(|w| format!("W{w}_EN"))
        .collect();
    let any_write = if enables.len() == 1 {
        enables[0].clone()
    } else {
        format!("({})", enables.join(" | "))
    };
    let mut energy = Vec::new();
    if let Some(joules) = m.energy_j.get("write") {
        energy.push(Energy {
            kind: "write".into(),
            when: format!("{ce}{any_write}"),
            joules: *joules,
            pin: None,
        });
    }
    if let Some(joules) = m.energy_j.get("idle") {
        energy.push(Energy {
            kind: "idle".into(),
            when: format!("{ce}!{any_write}"),
            joules: *joules,
            pin: None,
        });
    }
    let mut text = String::from(
        "supply voltage times the charge drawn in one clock cycle of the simulated stimulus, mean per kind of cycle: `write` is a cycle in which one port writes a word with every bit changing, `idle` one in which no input changes",
    );
    if let Some(read) = m.energy_j.get("read") {
        write!(
            text,
            ". A cycle in which every read address changes and nothing is written drew {:.3} pJ: that is not a state of the clock pin and is stated here only",
            read * 1e12
        )
        .unwrap();
    }
    method.insert("energy".to_string(), text);
    let is_physical_only = |cell: &str| {
        tech.stdcells.fillers.iter().any(|(_, name)| name == cell)
            || tech.stdcells.tap.as_ref().is_some_and(|t| t.cell == cell)
    };
    let mut leakage = 0.0;
    for (cell, count) in inputs.cell_counts {
        let each = match lib.cell_leakage_w(cell) {
            Ok(w) => w,
            Err(_) if is_physical_only(cell) => 0.0,
            Err(e) => return Err(e.to_string()),
        };
        leakage += each * *count as f64;
    }
    method.insert(
        "leakage".to_string(),
        format!(
            "sum of the cell_leakage_power of the {} standard cells in the PDK's library ({}); not a simulation of the macro",
            inputs.cell_counts.values().sum::<usize>(),
            corner.stdcell_liberty
        ),
    );
    Ok((
        Characterisation {
            schema: SCHEMA.to_string(),
            name: spec.name.clone(),
            corner: corner_label(corner),
            vdd,
            temp_c: corner.temp_c,
            area_um2: inputs.area_um2,
            power: tech.stdcells.power.clone(),
            ground: tech.stdcells.ground.clone(),
            pins,
            min_period_s: min_period,
            min_pulse_high_s: BTreeMap::new(),
            min_pulse_low_s: BTreeMap::new(),
            energy_pin: Some(write_clock),
            energy,
            leakage_w: Some(leakage),
            slew_thresholds: SLEW_THRESHOLDS,
            method,
            not_characterised,
        },
        m,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustsram_gen::regfile::{RegfileOptions, build};

    fn regfile(extra: &str) -> (MemorySpec, Design) {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let tech = Tech::load(&root.join("tech/ihp-sg13g2.toml")).unwrap();
        let spec = MemorySpec::from_toml(&format!(
            "name = \"rf\"\nproduct = \"regfile\"\npdk = \"ihp-sg13g2\"\nwords = 8\nwidth = 4\n{extra}"
        ))
        .unwrap();
        let design = build(&spec, &tech, RegfileOptions::default())
            .unwrap()
            .design;
        (spec, design)
    }

    #[test]
    fn the_stimulus_names_every_input_and_changes_what_it_says() {
        let (spec, design) =
            regfile("ports = \"2r2w\"\nwrite_mask = \"bit\"\nchip_enable = true\n");
        assert_eq!(words(&spec), (0..8).collect::<Vec<_>>());
        let s = stimulus(&spec, &design, &words(&spec));
        // Idle, eight writes, eight address steps, two writes through, idle.
        assert_eq!(s.rows.len(), 20);
        assert_eq!(s.kinds.iter().filter(|k| **k == Cycle::Write).count(), 10);
        assert_eq!(s.address_changed.iter().filter(|c| **c).count(), 8);
        // No cycle both writes and changes the read address.
        assert!(
            s.kinds
                .iter()
                .zip(&s.address_changed)
                .all(|(k, c)| !(*k == Cycle::Write && *c))
        );
        // Every input bus of the design is driven in the first row.
        let inputs: std::collections::BTreeSet<String> = verilog::interface(&design)
            .into_iter()
            .filter(|(name, dir, _)| *dir == PortDir::Input && !name.ends_with("CLK"))
            .map(|(name, _, _)| name)
            .collect();
        let driven: std::collections::BTreeSet<String> =
            s.rows[0].iter().map(|(port, _)| port.clone()).collect();
        assert_eq!(inputs, driven);
        // The fill goes through port 0 with alternating patterns, the last writes
        // through port 1; the read addresses walk the words.
        let value = |row: usize, port: &str| {
            s.rows[row]
                .iter()
                .find(|(p, _)| p == port)
                .unwrap()
                .1
                .clone()
        };
        assert_eq!(value(1, "W0_EN"), "1'b1");
        assert_eq!(value(1, "W1_EN"), "1'b0");
        assert_eq!(value(1, "W0_DATA"), "4'b0101");
        assert_eq!(value(2, "W0_DATA"), "4'b1010");
        assert_eq!(value(2, "W0_ADDR"), "3'd1");
        assert_eq!(value(9, "R1_ADDR"), "3'd1");
        assert_eq!(value(15, "R1_ADDR"), "3'd7");
        assert_eq!(value(16, "R0_ADDR"), "3'd0");
        assert_eq!(value(17, "W1_EN"), "1'b1");
        assert_eq!(value(17, "W1_DATA"), "4'b1010");
    }
}
