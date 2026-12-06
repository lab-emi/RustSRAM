// SPDX-License-Identifier: Apache-2.0
//! Post-layout circuit simulation of a macro against its behavioural model.
//!
//! The netlist is extracted from the GDS by the PDK's extractor and simulated with the
//! PDK's device models at every corner the technology description lists, and again with
//! device mismatch. The stimulus and the expected outputs are the vectors the Verilog
//! model produces under the testbench of the gate-level check, so the transistors, the
//! gates and the model answer to one stimulus. An output counts as correct only when it is
//! within a margin of the expected supply rail at the sampling point of the cycle.
//!
//! The control is the same extracted netlist without the pull-up devices of one output.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use rusteda_compute::device::DeviceChoice;
use rustsram_gen::netlist::{Design, PortDir, PortKind};
use rustsram_spec::{CheckRecord, CheckStatus, FileRecord, MemorySpec, Ports, Product};
use rustsram_tech::{Corner, Tech, sha256_file};
use rustsram_views::verilog;

use crate::extract::{self, PostLayout};
use crate::native::RCX;
use crate::raw::Waveforms;
use crate::reduce::{self, Reduction};
use crate::simulator;
use crate::tools::{self, Limits, ToolError};

/// Stimulus and expected response, one entry per clock cycle.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Vectors {
    /// Input bit ports in interface order, clocks excluded.
    pub inputs: Vec<String>,
    /// Output bit ports in interface order.
    pub outputs: Vec<String>,
    /// Per cycle: the inputs applied before its rising clock edge, and the outputs of the
    /// model at its sampling point (`None`: the model does not define the bit).
    pub cycles: Vec<(Vec<bool>, Vec<Option<bool>>)>,
    /// Clock ports held low for the whole run instead of being clocked: a port of a memory
    /// with two that is to stay idle while the other is characterised.
    pub held_clocks: Vec<String>,
}

fn io(source: std::io::Error) -> ToolError {
    ToolError::Io {
        tool: "filesystem".into(),
        source,
    }
}

fn other(tool: &str, message: String) -> ToolError {
    ToolError::Io {
        tool: tool.into(),
        source: std::io::Error::other(message),
    }
}

/// Parses the `VEC` lines of the vector testbench.
pub fn parse_vectors(text: &str, design: &Design) -> Result<Vectors, String> {
    let signal = |dir: PortDir| -> Vec<String> {
        design
            .ports
            .iter()
            .filter(|p| p.dir == dir && p.kind == PortKind::Signal)
            .map(|p| p.name.clone())
            .collect()
    };
    let (inputs, outputs) = (signal(PortDir::Input), signal(PortDir::Output));
    let mut cycles = Vec::new();
    for line in text.lines() {
        let Some(rest) = line.strip_prefix("VEC ") else {
            continue;
        };
        let mut fields = rest.split_whitespace();
        let cycle: usize = fields
            .next()
            .and_then(|c| c.parse().ok())
            .ok_or_else(|| format!("no cycle number: {line}"))?;
        if cycle != cycles.len() {
            return Err(format!(
                "cycle {cycle} follows cycle {}",
                cycles.len() as i64 - 1
            ));
        }
        let mut bits: BTreeMap<String, Option<bool>> = BTreeMap::new();
        for field in fields {
            let (name, value) = field
                .split_once('=')
                .ok_or_else(|| format!("not name=bits: {field}"))?;
            let width = value.len();
            for (i, c) in value.chars().enumerate() {
                let bit = match c {
                    '0' => Some(false),
                    '1' => Some(true),
                    'x' | 'X' | 'z' | 'Z' => None,
                    _ => return Err(format!("not a bit: {field}")),
                };
                // The most significant bit is printed first.
                bits.insert(format!("{name}[{}]", width - 1 - i), bit);
                if width == 1 {
                    bits.insert(name.to_string(), bit);
                }
            }
        }
        let mut ins = Vec::with_capacity(inputs.len());
        for name in &inputs {
            match bits.get(name) {
                Some(Some(b)) => ins.push(*b),
                Some(None) => return Err(format!("cycle {cycle}: input {name} is undefined")),
                None => return Err(format!("cycle {cycle}: no value for input {name}")),
            }
        }
        let mut outs = Vec::with_capacity(outputs.len());
        for name in &outputs {
            outs.push(
                *bits
                    .get(name)
                    .ok_or_else(|| format!("cycle {cycle}: no value for output {name}"))?,
            );
        }
        cycles.push((ins, outs));
    }
    if cycles.is_empty() {
        return Err("no vectors".into());
    }
    Ok(Vectors {
        inputs,
        outputs,
        cycles,
        held_clocks: Vec::new(),
    })
}

/// Runs the behavioural model under the testbench stimulus and returns its vectors:
/// one write to every word (or to each of `words`), for an SRAM one read of each of them,
/// then `cycles` random cycles (among `words`).
pub fn vectors(
    spec: &MemorySpec,
    design: &Design,
    dir: &Path,
    cycles: u32,
    seed: u32,
    words: Option<&[u32]>,
) -> Result<Vectors, ToolError> {
    fs::create_dir_all(dir).map_err(io)?;
    let reference = format!("{}_model", spec.name);
    fs::write(
        dir.join("model.v"),
        crate::logic::model(spec, design, &reference),
    )
    .map_err(io)?;
    fs::write(
        dir.join("vectors_tb.v"),
        verilog::vector_testbench(spec, design, &reference, cycles, seed, words),
    )
    .map_err(io)?;
    let args: Vec<String> = [
        "-g2005",
        "-o",
        "vectors.vvp",
        "-s",
        "tb",
        "model.v",
        "vectors_tb.v",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    tools::run(
        "iverilog",
        &args,
        dir,
        &dir.join("iverilog.log"),
        Limits::SMALL,
    )?;
    let run = tools::run(
        "vvp",
        &["-n".into(), "vectors.vvp".into()],
        dir,
        &dir.join("vectors.txt"),
        Limits::SMALL,
    )?;
    let text = fs::read_to_string(&run.log).map_err(io)?;
    parse_vectors(&text, design).map_err(|e| other("vvp", e))
}

/// Deterministic cycle stimulus and a storage scoreboard for a single read/write port.
/// The clock is applied by the common SPICE deck writer.
pub fn native_vectors(
    spec: &MemorySpec,
    design: &Design,
    cycles: u32,
    seed: u32,
    focus: Option<&[u32]>,
) -> Result<Vectors, String> {
    if spec.product != Product::Sram || spec.ports != Ports::Rw1 {
        return Err("native circuit stimulus requires a single read/write SRAM port".into());
    }
    let signals = |dir| {
        design
            .ports
            .iter()
            .filter(|p| p.dir == dir && p.kind == PortKind::Signal)
            .map(|p| p.name.clone())
            .collect::<Vec<_>>()
    };
    let inputs = signals(PortDir::Input);
    let outputs = signals(PortDir::Output);
    let width = spec.width as usize;
    let org = spec.organisation();
    let granule = spec.write_mask.granule(spec.width) as usize;
    let mut random = u64::from(seed).max(1);
    let mut next = || {
        random ^= random << 13;
        random ^= random >> 7;
        random ^= random << 17;
        random
    };
    let words: Vec<u32> = focus.map_or_else(|| (0..spec.words).collect(), <[u32]>::to_vec);
    let total = words.len() as u64 * 2 + u64::from(cycles);
    let samples = total.saturating_mul((inputs.len() + outputs.len()) as u64);
    if words.is_empty() || words.iter().any(|&word| word >= spec.words) || samples > 16_000_000 {
        return Err("native stimulus is empty, out of range, or exceeds its sample limit".into());
    }
    let mut state = vec![vec![None; width]; words.len()];
    let mut q = vec![None; width];
    let mut stimulus = Vec::with_capacity(total as usize);
    fn indexed(pin: &str) -> Option<(&str, usize)> {
        let (bus, bit) = pin.strip_suffix(']')?.split_once('[')?;
        Some((bus, bit.parse().ok()?))
    }
    for cycle in 0..total as usize {
        let init = cycle < words.len();
        let directed = cycle < 2 * words.len();
        let index = if directed {
            cycle % words.len()
        } else {
            next() as usize % words.len()
        };
        let addr = words[index];
        let enable = directed || !spec.chip_enable || next() & 3 != 0;
        let write = init || (!directed && next() & 1 != 0);
        let data = (0..width).map(|_| next() & 1 != 0).collect::<Vec<_>>();
        let mask = (0..org.mask_bits)
            .map(|_| init || next() & 1 != 0)
            .collect::<Vec<_>>();
        if enable && write {
            for (bit, &value) in data.iter().enumerate() {
                if mask.is_empty() || mask[bit / granule] {
                    state[index][bit] = Some(value);
                }
            }
        } else if enable {
            q.clone_from(&state[index]);
        }
        let applied = inputs
            .iter()
            .map(|pin| {
                match indexed(pin) {
                    Some(("ADDR", bit)) if bit < 32 => Some(addr & (1 << bit) != 0),
                    Some(("DIN", bit)) => data.get(bit).copied(),
                    Some(("MASK", bit)) => mask.get(bit).copied(),
                    None if pin == "CE" => Some(enable),
                    None if pin == "WE" => Some(write),
                    _ => None,
                }
                .ok_or_else(|| format!("unknown native stimulus input {pin}"))
            })
            .collect::<Result<_, _>>()?;
        let expected = outputs
            .iter()
            .map(|pin| match indexed(pin) {
                Some(("DOUT", bit)) if bit < width => Ok(q[bit]),
                _ => Err(format!("unknown native stimulus output {pin}")),
            })
            .collect::<Result<_, _>>()?;
        stimulus.push((applied, expected));
    }
    Ok(Vectors {
        inputs,
        outputs,
        cycles: stimulus,
        held_clocks: Vec::new(),
    })
}

/// The vectors of a stimulus that is given cycle by cycle (see
/// [`verilog::directed_vector_testbench`]): the behavioural model answers it.
pub fn directed_vectors(
    spec: &MemorySpec,
    design: &Design,
    dir: &Path,
    rows: &[Vec<(String, String)>],
) -> Result<Vectors, ToolError> {
    fs::create_dir_all(dir).map_err(io)?;
    let reference = format!("{}_model", spec.name);
    fs::write(
        dir.join("model.v"),
        crate::logic::model(spec, design, &reference),
    )
    .map_err(io)?;
    fs::write(
        dir.join("vectors_tb.v"),
        verilog::directed_vector_testbench(spec, design, &reference, rows),
    )
    .map_err(io)?;
    let args: Vec<String> = [
        "-g2005",
        "-o",
        "vectors.vvp",
        "-s",
        "tb",
        "model.v",
        "vectors_tb.v",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    tools::run(
        "iverilog",
        &args,
        dir,
        &dir.join("iverilog.log"),
        Limits::SMALL,
    )?;
    let run = tools::run(
        "vvp",
        &["-n".into(), "vectors.vvp".into()],
        dir,
        &dir.join("vectors.txt"),
        Limits::SMALL,
    )?;
    let text = fs::read_to_string(&run.log).map_err(io)?;
    let vectors = parse_vectors(&text, design).map_err(|e| other("vvp", e))?;
    if vectors.cycles.len() != rows.len() {
        return Err(other(
            "vvp",
            format!("{} vectors for {} cycles", vectors.cycles.len(), rows.len()),
        ));
    }
    Ok(vectors)
}

/// Words whose stored bits reach a compared output in `vectors`: the address a read port
/// presents in a cycle in which the model defines all of that port's outputs. With a read
/// register, only cycles that load the register count.
pub fn words_checked(spec: &MemorySpec, vectors: &Vectors) -> BTreeSet<u32> {
    let org = spec.organisation();
    let input = |name: &str| vectors.inputs.iter().position(|n| n == name);
    let mut words = BTreeSet::new();
    if spec.product == Product::Sram {
        // Every port that reads: `""` for `1rw`, `A_`/`B_` for `2rw`, `R_` for `1r1w`.
        // A cycle reads when the port is enabled and (if it also writes) its `WE` is low,
        // and its word is compared when the model defines every live output bit of that
        // port afterwards.
        let readers: &[(&str, bool)] = match spec.ports {
            rustsram_spec::Ports::Rw1 => &[("", true)],
            rustsram_spec::Ports::Rw2 => &[("A_", true), ("B_", true)],
            rustsram_spec::Ports::ReadWrite { .. } => &[("R_", false)],
        };
        for &(prefix, has_we) in readers {
            let address: Vec<usize> = (0..org.addr_bits)
                .filter_map(|b| input(&format!("{prefix}ADDR[{b}]")))
                .collect();
            if address.len() != org.addr_bits as usize {
                continue;
            }
            let we = if has_we {
                let Some(idx) = input(&format!("{prefix}WE")) else {
                    continue;
                };
                Some(idx)
            } else {
                None
            };
            let ce = input(&format!("{prefix}CE"));
            let out_prefix = format!("{prefix}DOUT[");
            // Outputs of this port that are compared at all: on a critical path, the kept ones.
            let live: Vec<usize> = vectors
                .outputs
                .iter()
                .enumerate()
                .filter(|(j, o)| {
                    o.starts_with(&out_prefix)
                        && vectors.cycles.iter().any(|(_, outs)| outs[*j].is_some())
                })
                .map(|(j, _)| j)
                .collect();
            if live.is_empty() {
                continue;
            }
            for (ins, outs) in &vectors.cycles {
                if we.is_none_or(|i| !ins[i])
                    && ce.is_none_or(|i| ins[i])
                    && live.iter().all(|j| outs[*j].is_some())
                {
                    let word = address
                        .iter()
                        .enumerate()
                        .fold(0u32, |w, (b, i)| w | (u32::from(ins[*i]) << b));
                    if word < spec.words {
                        words.insert(word);
                    }
                }
            }
        }
        return words;
    }
    for n in 0..spec.ports.readers() {
        let address: Vec<usize> = (0..org.addr_bits)
            .filter_map(|b| input(&format!("R{n}_ADDR[{b}]")))
            .collect();
        let prefix = format!("R{n}_DATA[");
        let outputs: Vec<usize> = vectors
            .outputs
            .iter()
            .enumerate()
            .filter(|(_, o)| o.starts_with(&prefix))
            .map(|(j, _)| j)
            .collect();
        let loads: Vec<usize> = if spec.registered_read {
            [format!("R{n}_EN"), "CE".to_string()]
                .iter()
                .filter_map(|e| input(e))
                .collect()
        } else {
            Vec::new()
        };
        if address.len() != org.addr_bits as usize || outputs.is_empty() {
            continue;
        }
        for (ins, outs) in &vectors.cycles {
            if outputs.iter().all(|j| outs[*j].is_some()) && loads.iter().all(|i| ins[*i]) {
                let word = address
                    .iter()
                    .enumerate()
                    .fold(0u32, |w, (b, i)| w | (u32::from(ins[*i]) << b));
                if word < spec.words {
                    words.insert(word);
                }
            }
        }
    }
    words
}

/// The standard normal quantile of probability `p` (0 < p < 1), by bisection on the
/// complementary error function; accurate to about 1e-6.
pub fn normal_quantile(p: f64) -> f64 {
    // Abramowitz and Stegun 7.1.26 for erfc, good to 1.5e-7.
    let upper_tail = |z: f64| -> f64 {
        let x = z.abs() / std::f64::consts::SQRT_2;
        let t = 1.0 / (1.0 + 0.327_591_1 * x);
        let poly = t
            * (0.254_829_592
                + t * (-0.284_496_736
                    + t * (1.421_413_741 + t * (-1.453_152_027 + t * 1.061_405_429))));
        let half = 0.5 * poly * (-x * x).exp();
        if z >= 0.0 { half } else { 1.0 - half }
    };
    let (mut low, mut high) = (-10.0f64, 10.0f64);
    for _ in 0..80 {
        let mid = 0.5 * (low + high);
        if 1.0 - upper_tail(mid) < p {
            low = mid;
        } else {
            high = mid;
        }
    }
    0.5 * (low + high)
}

/// What `samples` storage cells that all worked say about one cell: the failure
/// probability that is excluded with 95 % confidence, and the one-sided sigma level it
/// corresponds to. `None` without samples.
pub fn sigma_reached(samples: u64) -> Option<(f64, f64)> {
    if samples == 0 {
        return None;
    }
    let bound = 1.0 - 0.05f64.powf(1.0 / samples as f64);
    Some((bound, normal_quantile(1.0 - bound)))
}

/// One simulation point: a corner, nominal or with one sample of device mismatch.
#[derive(Clone, Debug)]
pub struct Point {
    /// Name used for the run directory and in reports (`slow`, `slow_mm1`).
    pub label: String,
    /// The corner.
    pub corner: Corner,
    /// Section of the model library.
    pub section: String,
    /// Seed of the mismatch sample; `None` for a nominal run.
    pub seed: Option<u32>,
}

/// The points of a full check: every corner, then `samples` mismatch samples at every
/// corner that has a mismatch section.
pub fn points(tech: &Tech, samples: u32) -> Vec<Point> {
    let mut out: Vec<Point> = tech
        .corners
        .iter()
        .map(|c| Point {
            label: c.name.clone(),
            corner: c.clone(),
            section: c.mos_section.clone(),
            seed: None,
        })
        .collect();
    for c in &tech.corners {
        if let Some(section) = &c.mismatch_section {
            for s in 1..=samples {
                out.push(Point {
                    label: format!("{}_mm{s}", c.name),
                    corner: c.clone(),
                    section: section.clone(),
                    seed: Some(s),
                });
            }
        }
    }
    out
}

/// Times of the stimulus, in seconds. Cycle `k` has its rising clock edge at
/// `lead + period / 2 + k * period`.
#[derive(Clone, Copy, Debug)]
pub struct Timeline {
    /// Clock period.
    pub period: f64,
    /// Transition time of inputs and clocks.
    pub slew: f64,
    /// Fraction of the period after the rising clock edge at which outputs are sampled.
    pub sample_fraction: f64,
    /// Time from the start of the run (the supply up, every node at 0 V) to the start of
    /// the first period, the clock low and the inputs at their first values. A macro has no
    /// reset: it powers up in a state of its own, often inside an access, which it leaves by
    /// itself. Measured at the slow corner, 10 ns: 0.8 to 5.6 ns, whichever way the power-up
    /// races go (`rs_1p_64x64`, standard-cell periphery: 4.45 ns), so half a period was not
    /// enough for the first access. [`Timeline::POWER_UP_PERIODS`] periods for the check.
    pub lead: f64,
}

impl Timeline {
    /// Periods before the first one of a circuit check, for the macro to leave the state it
    /// powered up in.
    pub const POWER_UP_PERIODS: f64 = 1.0;

    /// Rising clock edge of cycle `k` (its midpoint).
    pub fn edge(&self, k: usize) -> f64 {
        self.lead + self.period * (0.5 + k as f64)
    }
    /// Sampling before the inputs of the next cycle arrive: for outputs that follow an
    /// input without waiting for a clock (the read data of a register file).
    pub const BEFORE_INPUTS: f64 = verilog::SAMPLE_FRACTION;
    /// Sampling at the end of the cycle: for outputs that only a clock edge changes. What
    /// such an output must do is be valid when the next edge comes.
    pub const BEFORE_NEXT_EDGE: f64 = 0.97;

    /// Sampling point of cycle `k`.
    pub fn sample(&self, k: usize) -> f64 {
        self.edge(k) + self.sample_fraction * self.period
    }
    /// End of a run of `cycles` cycles: after the last sampling point and the last change
    /// of the inputs.
    pub fn end(&self, cycles: usize) -> f64 {
        let last = cycles.saturating_sub(1);
        self.change(last)
            .max(self.sample(last) + 0.02 * self.period)
    }
    /// Time at which the inputs of cycle `k + 1` replace those of cycle `k` (midpoint).
    pub fn change(&self, k: usize) -> f64 {
        self.edge(k) + verilog::CHANGE_FRACTION * self.period
    }
}

fn ns(t: f64) -> String {
    format!("{:.5}n", t * 1e9)
}

/// The top-level node of a macro pin in the testbench.
fn top_node<'a>(post: &'a PostLayout, tech: &Tech, port: &str) -> Option<&'a str> {
    if port == tech.stdcells.power {
        Some("vdd")
    } else if port == tech.stdcells.ground {
        Some("vss")
    } else {
        post.node(port)
    }
}

/// The testbench voltage carrying a layout label. Subcircuit ports have the voltage
/// name of the node connected to them by the DUT instance.
pub fn probe_voltage(post: &PostLayout, tech: &Tech, label: &str) -> Option<String> {
    let node = post.internal(label)?;
    if let Some((port, _)) = post.pins.iter().find(|(_, internal)| internal == node) {
        return top_node(post, tech, port).map(|name| format!("v({name})"));
    }
    Some(format!("v(xdut.{node})"))
}

/// Set-up and hold time of every input that has them, by port name, in seconds.
pub type Windows = BTreeMap<String, (f64, f64)>;

/// The changes of an input that has its value of cycle `k` only from `setup` before to
/// `hold` after the rising clock edge of that cycle, and the opposite value in between:
/// after a window the opposite of the value it just had, and from the middle of the gap on
/// the opposite of the value it is about to take. Returns the level at time zero and the
/// midpoints of the changes with their new level.
pub fn windowed(
    values: &[bool],
    timeline: Timeline,
    setup: f64,
    hold: f64,
) -> Result<(bool, Vec<(f64, bool)>), String> {
    // A transition before the window, the window, a transition after it, twice per period.
    if setup + hold <= timeline.slew || timeline.period - setup - hold < 4.0 * timeline.slew {
        return Err(format!(
            "a window from {:.0} ps before to {:.0} ps after the edge does not fit a period of {:.0} ps with transitions of {:.0} ps",
            setup * 1e12,
            hold * 1e12,
            timeline.period * 1e12,
            timeline.slew * 1e12
        ));
    }
    let Some(first) = values.first() else {
        return Err("no cycles".into());
    };
    let mut level = !*first;
    let mut changes: Vec<(f64, bool)> = Vec::new();
    let mut to = |t: f64, new: bool, level: &mut bool| {
        if *level != new {
            changes.push((t, new));
            *level = new;
        }
    };
    let initial = level;
    for (k, value) in values.iter().enumerate() {
        let (open, close) = (timeline.edge(k) - setup, timeline.edge(k) + hold);
        if open < timeline.slew {
            return Err("the window of the first cycle begins before the run".into());
        }
        to(open, *value, &mut level);
        to(close, !*value, &mut level);
        if let Some(next) = values.get(k + 1) {
            let middle = 0.5 * (close + timeline.edge(k + 1) - setup);
            to(middle, !*next, &mut level);
        }
    }
    Ok((initial, changes))
}

/// The simulator deck of one point. `dut` is the path of the extracted subcircuit as the
/// deck includes it. With `windows`, an input named there is valid only inside its
/// window around each rising clock edge (see [`windowed`]).
pub fn deck(
    tech: &Tech,
    pdk_root: &Path,
    post: &PostLayout,
    design: &Design,
    vectors: &Vectors,
    point: &Point,
    timeline: Timeline,
    dut: &str,
    observe: &[String],
    windows: Option<&Windows>,
) -> Result<String, String> {
    let sim = &tech.simulation;
    let vdd = point.corner.vdd;
    let n = vectors.cycles.len();
    let mut s = String::new();
    writeln!(
        s,
        "* {} post-layout: {} ({}, {} V, {} C), period {} ns, first period after {} ns",
        post.name,
        point.label,
        point.section,
        vdd,
        point.corner.temp_c,
        timeline.period * 1e9,
        timeline.lead * 1e9
    )
    .unwrap();
    s.push_str(&tech.models.deck_lines(pdk_root, &point.section));
    writeln!(s, ".include {dut}").unwrap();
    if simulator::portable_deck(tech) {
        writeln!(s, ".temp {}", point.corner.temp_c).unwrap();
    } else {
        writeln!(
            s,
            ".option temp={} tnom=27 klu reltol={:e} abstol={:e} vntol={:e} chgtol={:e} method={} maxord=2 noacct",
            point.corner.temp_c, sim.reltol, sim.abstol, sim.vntol, sim.chgtol, sim.method
        ).unwrap();
    }
    writeln!(s, "vvdd vdd 0 {vdd}\nvvss vss 0 0").unwrap();
    let node = |port: &str| {
        top_node(post, tech, port)
            .ok_or_else(|| format!("port {port} is not a pin of the extracted netlist"))
    };
    let mut saved: Vec<String> = Vec::new();
    for port in design.ports.iter().filter(|p| p.kind == PortKind::Clock) {
        let c = node(&port.name)?;
        if vectors.held_clocks.contains(&port.name) {
            writeln!(s, "vck_{c} {c} 0 0").unwrap();
            saved.push(format!("v({c})"));
            continue;
        }
        writeln!(
            s,
            "vck_{c} {c} 0 pulse(0 {vdd} {} {} {} {} {})",
            ns(timeline.lead + timeline.period / 2.0 - timeline.slew / 2.0),
            ns(timeline.slew),
            ns(timeline.slew),
            ns(timeline.period / 2.0 - timeline.slew),
            ns(timeline.period)
        )
        .unwrap();
        saved.push(format!("v({c})"));
    }
    for (i, port) in vectors.inputs.iter().enumerate() {
        let c = node(port)?;
        let level = |b: bool| if b { vdd } else { 0.0 };
        let mut points;
        match windows.and_then(|w| w.get(port)) {
            Some((setup, hold)) => {
                let values: Vec<bool> = vectors.cycles.iter().map(|c| c.0[i]).collect();
                let (initial, changes) = windowed(&values, timeline, *setup, *hold)
                    .map_err(|e| format!("{port}: {e}"))?;
                points = vec![format!("0 {}", level(initial))];
                for (t, new) in changes {
                    points.push(format!("{} {}", ns(t - timeline.slew / 2.0), level(!new)));
                    points.push(format!("{} {}", ns(t + timeline.slew / 2.0), level(new)));
                }
            }
            None => {
                points = vec![format!("0 {}", level(vectors.cycles[0].0[i]))];
                for k in 0..n - 1 {
                    let (old, new) = (vectors.cycles[k].0[i], vectors.cycles[k + 1].0[i]);
                    if old != new {
                        let t = timeline.change(k);
                        points.push(format!("{} {}", ns(t - timeline.slew / 2.0), level(old)));
                        points.push(format!("{} {}", ns(t + timeline.slew / 2.0), level(new)));
                    }
                }
            }
        }
        write!(s, "vin_{c} {c} 0 pwl(").unwrap();
        for (j, p) in points.iter().enumerate() {
            if j > 0 && j % 6 == 0 {
                s.push_str("\n+");
            }
            s.push(' ');
            s.push_str(p);
        }
        s.push_str(" )\n");
    }
    write!(s, "xdut").unwrap();
    for (j, (port, _)) in post.pins.iter().enumerate() {
        if j % 8 == 0 {
            s.push_str("\n+");
        }
        s.push(' ');
        s.push_str(node(port)?);
    }
    writeln!(s, " {}", post.name).unwrap();
    for port in &vectors.outputs {
        let c = node(port)?;
        writeln!(s, "cl_{c} {c} 0 {}f", sim.output_load_ff).unwrap();
        saved.push(format!("v({c})"));
    }
    for net in observe {
        let voltage = probe_voltage(post, tech, net)
            .ok_or_else(|| format!("net {net} is not a node of the extracted netlist"))?;
        saved.push(voltage);
    }
    saved.push("i(vvdd)".into());
    // No operating point: every node starts at zero with the supply on, and the first
    // cycles write every word before anything is compared.
    writeln!(s, ".ic v(vdd)={vdd}").unwrap();
    for (j, name) in saved.iter().enumerate() {
        if j % 8 == 0 {
            s.push_str(if j == 0 { ".save" } else { "\n+" });
        }
        s.push(' ');
        s.push_str(name);
    }
    s.push('\n');
    let analysis = format!(
        "tran {}p {} 0 {}p uic",
        sim.step_ps,
        ns(timeline.end(n)),
        sim.max_step_ps,
    );
    if simulator::portable_deck(tech) {
        if point.seed.is_some() {
            return Err("the shared SPICE deck does not carry a mismatch seed".into());
        }
        writeln!(s, ".{analysis}\n.end").unwrap();
        return Ok(s);
    }
    writeln!(s, ".control").unwrap();
    let osdi_dir = simulator::osdi_dir(tech, pdk_root);
    for osdi in &tech.models.osdi {
        writeln!(s, "pre_osdi {}", osdi_dir.join(osdi).display()).unwrap();
    }
    // One thread per run: the runs of a check are spread over processes instead.
    writeln!(s, "set num_threads=1\nset filetype=binary").unwrap();
    if let Some(seed) = point.seed {
        // The mismatch draws are made when the circuit is read; read it again after seeding.
        writeln!(s, "setseed {seed}\nreset").unwrap();
    }
    writeln!(s, "{analysis}\nwrite tb.raw\nquit\n.endc\n.end").unwrap();
    Ok(s)
}

/// What one run showed.
#[derive(Clone, Debug, serde::Serialize)]
pub struct Outcome {
    /// Run label.
    pub label: String,
    /// Output samples compared.
    pub checks: u64,
    /// Samples at the wrong level or not within the margin of a rail.
    pub mismatches: u64,
    /// The first wrong samples, for the report.
    pub first_mismatches: Vec<String>,
    /// Largest distance of a correct sample from its rail, as a fraction of the supply.
    pub worst_level: f64,
    /// Latest output transition after a rising clock edge, in seconds.
    pub clock_to_data_s: Option<f64>,
    /// Latest output transition after an input change, in seconds.
    pub input_to_data_s: Option<f64>,
    /// Average power drawn from the supply over the run, in watts.
    pub average_power_w: f64,
    /// Latest time after a rising clock edge at which an observed internal net came back
    /// to the level it has at the end of the cycle, in seconds, and that net. An access
    /// is over, and the next one may begin, when every observed net is back.
    pub recovery_s: Option<f64>,
    /// The net of [`Outcome::recovery_s`].
    pub recovery_net: Option<String>,
    /// Wall-clock seconds of the simulator.
    pub wall_s: f64,
}

/// Compares the waveforms of a run with the vectors.
pub fn judge(
    waves: &Waveforms,
    post: &PostLayout,
    tech: &Tech,
    vectors: &Vectors,
    vdd: f64,
    timeline: Timeline,
    label: &str,
    observe: &[String],
) -> Result<Outcome, String> {
    let n = vectors.cycles.len();
    let end = timeline.end(n);
    if waves.end() < end - timeline.slew {
        return Err(format!(
            "the run ends at {:.3} ns, before the last cycle at {:.3} ns",
            waves.end() * 1e9,
            end * 1e9
        ));
    }
    let margin = tech.simulation.level_margin;
    let mut out = Outcome {
        label: label.to_string(),
        checks: 0,
        mismatches: 0,
        first_mismatches: Vec::new(),
        worst_level: 0.0,
        clock_to_data_s: None,
        input_to_data_s: None,
        average_power_w: 0.0,
        recovery_s: None,
        recovery_net: None,
        wall_s: 0.0,
    };
    let later = |slot: &mut Option<f64>, t: f64| {
        if slot.is_none_or(|old| t > old) {
            *slot = Some(t);
        }
    };
    for (j, port) in vectors.outputs.iter().enumerate() {
        let node = top_node(post, tech, port)
            .ok_or_else(|| format!("port {port} is not a pin of the extracted netlist"))?;
        let var = waves
            .index(&format!("v({node})"))
            .ok_or_else(|| format!("v({node}) is not in the waveforms"))?;
        for (k, (_, expected)) in vectors.cycles.iter().enumerate() {
            let Some(want) = expected[j] else { continue };
            let v = waves.at(var, timeline.sample(k));
            let off_rail = if want { (vdd - v) / vdd } else { v / vdd };
            out.checks += 1;
            if off_rail > margin || !off_rail.is_finite() {
                out.mismatches += 1;
                if out.first_mismatches.len() < 8 {
                    out.first_mismatches.push(format!(
                        "cycle {k} {port}: {v:.3} V, expected {}",
                        if want { "1" } else { "0" }
                    ));
                }
            } else {
                out.worst_level = out.worst_level.max(off_rail.abs());
            }
            // Settling times, once the model defines both this sample and the previous one.
            if k >= 1 && vectors.cycles[k - 1].1[j].is_some() {
                if let Some((t, _)) = waves
                    .crossings(var, vdd / 2.0, timeline.change(k - 1), timeline.edge(k))
                    .last()
                {
                    later(&mut out.input_to_data_s, t - timeline.change(k - 1));
                }
                if let Some((t, _)) = waves
                    .crossings(var, vdd / 2.0, timeline.edge(k), timeline.sample(k))
                    .last()
                {
                    later(&mut out.clock_to_data_s, t - timeline.edge(k));
                }
            }
        }
    }
    for net in observe {
        let voltage = probe_voltage(post, tech, net)
            .ok_or_else(|| format!("net {net} is not a node of the extracted netlist"))?;
        let var = waves
            .index(&voltage)
            .ok_or_else(|| format!("{voltage} is not in the waveforms"))?;
        // From the second cycle on: the first ones start from the imposed state.
        for k in 1..n {
            let (from, to) = (
                timeline.edge(k),
                if k + 1 < n { timeline.edge(k + 1) } else { end },
            );
            // What a net does after the inputs of the next cycle change, when it was at its
            // idle level then, is not the access: the inputs couple into it (a reference
            // bitline of the two-port macro moved by 0.13 V that way). A net that is still
            // away from its idle level then is timed to the end of the cycle.
            let change = timeline.change(k).min(to);
            let idle = waves.at(var, to);
            let back_by_change = (waves.at(var, change) - idle).abs() <= margin * vdd;
            let until = if back_by_change { change } else { to };
            if let Some(t) = waves.settles(var, from, until, margin * vdd) {
                if out.recovery_s.is_none_or(|old| t - from > old) {
                    out.recovery_s = Some(t - from);
                    out.recovery_net = Some(net.clone());
                }
            }
        }
    }
    let supply = waves
        .index("i(vvdd)")
        .ok_or("i(vvdd) is not in the waveforms")?;
    let (from, to) = (timeline.edge(0), end);
    out.average_power_w = -vdd * waves.integral(supply, from, to) / (to - from);
    Ok(out)
}

/// Runs one point in `dir` (created) and judges it.
#[allow(clippy::too_many_arguments)]
pub fn run_point(
    tech: &Tech,
    pdk_root: &Path,
    post: &PostLayout,
    design: &Design,
    vectors: &Vectors,
    point: &Point,
    timeline: Timeline,
    dut: &Path,
    dir: &Path,
    limits: Limits,
    observe: &[String],
    windows: Option<&Windows>,
) -> Result<Outcome, ToolError> {
    let tool = tech.simulation.tool.as_str();
    fs::create_dir_all(dir).map_err(io)?;
    let text = deck(
        tech,
        pdk_root,
        post,
        design,
        vectors,
        point,
        timeline,
        &dut.display().to_string(),
        observe,
        windows,
    )
    .map_err(|e| other(tool, e))?;
    fs::write(dir.join("tb.spice"), text).map_err(io)?;
    let log = dir.join("tb.log");
    let (waves, run) =
        simulator::transient(tech, pdk_root, dir, "tb.spice", "tb.raw", &log, limits)?;
    let mut outcome = judge(
        &waves,
        post,
        tech,
        vectors,
        point.corner.vdd,
        timeline,
        &point.label,
        observe,
    )
    .map_err(|e| other(tool, format!("{e}; see {}", log.display())))?;
    outcome.wall_s = run.wall_s;
    Ok(outcome)
}

/// Runs `jobs` on at most `workers` threads and returns their results in order.
fn run_all<T: Send, F: FnOnce() -> T + Send>(workers: usize, jobs: Vec<F>) -> Vec<T> {
    let n = jobs.len();
    let jobs: Vec<Mutex<Option<F>>> = jobs.into_iter().map(|j| Mutex::new(Some(j))).collect();
    let results: Vec<Mutex<Option<T>>> = (0..n).map(|_| Mutex::new(None)).collect();
    let next = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..workers.clamp(1, n.max(1)) {
            scope.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    if i >= n {
                        break;
                    }
                    let job = jobs[i]
                        .lock()
                        .expect("job lock")
                        .take()
                        .expect("each job runs once");
                    *results[i].lock().expect("result lock") = Some(job());
                }
            });
        }
    });
    results
        .into_iter()
        .map(|r| r.into_inner().expect("result lock").expect("every job ran"))
        .collect()
}

fn evidence(base: &Path, files: &[PathBuf]) -> Vec<FileRecord> {
    let mut out = Vec::new();
    for f in files {
        if let (Ok(sha256), Ok(meta)) = (sha256_file(f), fs::metadata(f)) {
            let path = f.strip_prefix(base).unwrap_or(f).display().to_string();
            out.push(FileRecord {
                path,
                sha256,
                bytes: meta.len(),
            });
        }
    }
    out
}

/// Settings of one check.
#[derive(Clone, Copy, Debug)]
pub struct CircuitOptions {
    /// Random cycles after the writes that fill the memory.
    pub cycles: u32,
    /// Clock period in picoseconds.
    pub period_ps: f64,
    /// Mismatch samples per corner.
    pub mismatch_samples: u32,
    /// Simulator runs at a time.
    pub threads: u32,
    /// Address every word (`true`) or only [`verilog::focus_words`].
    pub every_word: bool,
    /// Wall-clock limit of one simulator run in seconds; `None` derives it from the
    /// number of devices and cycles.
    pub timeout_s: Option<u64>,
    /// Fraction of the period after the rising clock edge at which outputs are sampled
    /// ([`Timeline::BEFORE_INPUTS`] or [`Timeline::BEFORE_NEXT_EDGE`]).
    pub sample_fraction: f64,
    /// Compute accelerator policy propagated to native RustEDA child tools.
    pub device: DeviceChoice,
}

impl CircuitOptions {
    /// Memories up to this many words are simulated with every word addressed.
    pub const EVERY_WORD_LIMIT: u32 = 16;
    /// Wall-clock seconds allowed per device and cycle when no limit is given: about ten
    /// times what one run took on a loaded host.
    pub const SECONDS_PER_DEVICE_CYCLE: f64 = 0.25;
}

/// The netlists of a macro, ready to simulate.
#[derive(Clone, Debug)]
pub struct Prepared {
    /// The whole macro as extracted (from the labelled copy when there is one).
    pub whole: PostLayout,
    /// By corner name: the netlist that corner simulates and the file it is written to.
    /// The whole macro, or its critical path with the loads measured at that corner.
    pub netlists: BTreeMap<String, (PostLayout, PathBuf)>,
    /// By corner name: the netlist of [`Probe::fewer`], when one was asked for. Used to
    /// extend the supply energy of a critical path to every output.
    pub fewer: BTreeMap<String, (PostLayout, PathBuf)>,
    /// What the reduction to the critical path removed, when there is one.
    pub reduction: Option<reduce::Summary>,
    /// Whether the netlists come from a labelled copy of the layout.
    pub labelled: bool,
}

/// Expected values of the outputs that are not in `kept` are dropped: they are not
/// compared.
pub fn mask_outputs(vectors: &mut Vectors, kept: &[String]) {
    let keep: Vec<bool> = vectors.outputs.iter().map(|o| kept.contains(o)).collect();
    for (_, outs) in &mut vectors.cycles {
        for (out, keep) in outs.iter_mut().zip(&keep) {
            if !keep {
                *out = None;
            }
        }
    }
}

/// Extracts the layout of macro `name` and writes the netlist every corner simulates into
/// `dir`. `ports` are the macro's ports in subcircuit order.
///
/// With a `probe`, the labelled copy is extracted as well and must give the same ports,
/// devices and capacitance as `gds`; its netlist is the one used. With a reduction, each
/// corner gets the critical path with the loads of the removed parts measured there.
pub fn prepare(
    name: &str,
    ports: &[String],
    tech: &Tech,
    pdk_root: &Path,
    gds: &Path,
    probe: Option<Probe<'_>>,
    dir: &Path,
) -> Result<Prepared, String> {
    prepare_with(
        name,
        ports,
        tech,
        pdk_root,
        gds,
        probe,
        dir,
        tools::default_threads(),
        DeviceChoice::from_env_or_default(),
    )
}

/// [`prepare`] with explicit worker thread budget and compute device policy propagated to
/// native extraction (`rustrcx`) and load-measurement (`rustspice`) child processes.
#[allow(clippy::too_many_arguments)]
pub fn prepare_with(
    name: &str,
    ports: &[String],
    tech: &Tech,
    pdk_root: &Path,
    gds: &Path,
    probe: Option<Probe<'_>>,
    dir: &Path,
    threads: u32,
    device: DeviceChoice,
) -> Result<Prepared, String> {
    let effective_threads = if threads == 0 {
        tools::default_threads()
    } else {
        threads
    };
    let native = tech.extract.tool == RCX;
    let read = |file: &Path| {
        if native {
            PostLayout::read_hierarchical(file, name, ports)
        } else {
            PostLayout::read(file, name, ports)
        }
    };
    let extraction = extract::extract_with(
        tech,
        pdk_root,
        gds,
        name,
        &dir.join("extract"),
        effective_threads,
        device,
    )
    .map_err(|e| e.to_string())?;
    if let Some(missing) = ports.iter().find(|p| !extraction.ports.contains(p)) {
        return Err(format!("port {missing} is not labelled in the layout"));
    }
    let observe: &[String] = probe.map_or(&[], |p| p.observe);
    let post = match probe {
        None => read(&extraction.netlist).map_err(|e| e.to_string())?,
        Some(probe) => {
            // The labelled copy: same ports, same devices, same capacitance, or no
            // verdict. The netlist of the layout itself is only counted.
            let plain = if native {
                read(&extraction.netlist).map(|post| post.counts())
            } else {
                extract::count(&extraction.netlist)
            }
            .map_err(|e| e.to_string())?;
            let labelled = extract::extract_with(
                tech,
                pdk_root,
                probe.gds,
                name,
                &dir.join("probe"),
                effective_threads,
                device,
            )
            .map_err(|e| format!("labelled layout: {e}"))?;
            if (!native && labelled.ports != extraction.ports)
                || ports.iter().any(|p| !labelled.ports.contains(p))
            {
                return Err("the labelled layout has other ports than the layout".into());
            }
            let labelled = read(&labelled.netlist).map_err(|e| format!("labelled layout: {e}"))?;
            if !plain.same_as(&labelled.counts()) {
                return Err(format!(
                    "the labelled layout extracts to {}; the layout to {plain}",
                    labelled.counts()
                ));
            }
            if let Some(missing) = observe.iter().find(|n| labelled.internal(n).is_none()) {
                return Err(format!(
                    "net {missing} is not a node of the labelled layout"
                ));
            }
            labelled
        }
    };
    let mut netlists: BTreeMap<String, (PostLayout, PathBuf)> = BTreeMap::new();
    let mut fewer: BTreeMap<String, (PostLayout, PathBuf)> = BTreeMap::new();
    let mut summary = None;
    let load_limits = Limits::DECK.with_compute(device, Some(effective_threads));
    match probe.and_then(|p| p.reduction) {
        None => {
            let dut = dir.join("dut.spice");
            fs::write(&dut, post.to_spice()).map_err(|e| e.to_string())?;
            for corner in &tech.corners {
                netlists.insert(corner.name.clone(), (post.clone(), dut.clone()));
            }
        }
        Some(reduction) => {
            let classes = reduce::device_classes(&post);
            for corner in &tech.corners {
                let at = |e: String| format!("critical path at {}: {e}", corner.name);
                let loads = reduce::measure_loads_with(
                    tech,
                    pdk_root,
                    corner,
                    &classes,
                    &dir.join("loads").join(&corner.name),
                    load_limits,
                )
                .map_err(|e| at(e.to_string()))?;
                let (reduced, removed) = reduce::reduce_with_observed(
                    &post,
                    &tech.stdcells.power,
                    &tech.stdcells.ground,
                    &tech.extract.pull_up_model,
                    reduction,
                    &loads,
                    observe,
                )
                .map_err(at)?;
                if let Some(missing) = observe.iter().find(|n| reduced.internal(n).is_none()) {
                    return Err(format!(
                        "observed net {missing} is not part of the critical path"
                    ));
                }
                let dut = dir.join(format!("dut_{}.spice", corner.name));
                fs::write(&dut, reduced.to_spice()).map_err(|e| e.to_string())?;
                netlists.insert(corner.name.clone(), (reduced, dut));
                summary.get_or_insert(removed);
                if let Some(second) = probe.and_then(|p| p.fewer) {
                    let (reduced, _) = reduce::reduce_with_observed(
                        &post,
                        &tech.stdcells.power,
                        &tech.stdcells.ground,
                        &tech.extract.pull_up_model,
                        second,
                        &loads,
                        observe,
                    )
                    .map_err(at)?;
                    let dut = dir.join(format!("dut_{}_fewer.spice", corner.name));
                    fs::write(&dut, reduced.to_spice()).map_err(|e| e.to_string())?;
                    fewer.insert(corner.name.clone(), (reduced, dut));
                }
            }
        }
    }
    Ok(Prepared {
        whole: post,
        netlists,
        fewer,
        reduction: summary,
        labelled: probe.is_some(),
    })
}

/// What the timing views of a macro state for a corner, by corner name: the simulation
/// holds the macro to it.
#[derive(Clone, Debug, Default)]
pub struct Stated {
    /// Minimum clock period in picoseconds.
    pub periods_ps: BTreeMap<String, f64>,
    /// Set-up and hold times of the inputs.
    pub windows: BTreeMap<String, Windows>,
}

/// The layout with a name on every routed net, and what to watch in it.
#[derive(Clone, Copy, Debug)]
pub struct Probe<'a> {
    /// The labelled copy of the layout (see [`crate::probe`]).
    pub gds: &'a Path,
    /// Internal nets whose return to idle is timed in every cycle.
    pub observe: &'a [String],
    /// Simulate the critical path only (see [`crate::reduce`]): the fan-in of the kept
    /// pins with the named nets tied. Outputs that are not kept are not compared.
    pub reduction: Option<&'a Reduction>,
    /// A second critical path that keeps fewer outputs, prepared beside the first: the
    /// difference between the two is what one output costs (see [`Prepared::fewer`]).
    pub fewer: Option<&'a Reduction>,
}

/// Extracts the layout, simulates it at every point and on the control, and returns the
/// check record. `base` is the directory evidence paths are relative to; work files go to
/// `dir`.
///
/// With a `probe`, the labelled copy is extracted as well and must give the same devices
/// and the same capacitance as `gds`; its netlist is the one simulated, and the nets it
/// names can be watched.
///
/// `stated` gives what the timing views state. A corner with a stated minimum period runs
/// at it (the others at `options.period_ps`). A corner with stated set-up and hold times
/// is run once more with every input valid only inside its window around the clock edge
/// and inverted outside it: the macro must work with exactly what its view asks for.
pub fn check(
    spec: &MemorySpec,
    design: &Design,
    tech: &Tech,
    pdk_root: &Path,
    gds: &Path,
    probe: Option<Probe<'_>>,
    base: &Path,
    dir: &Path,
    options: CircuitOptions,
    stated: &Stated,
) -> CheckRecord {
    let mut record = CheckRecord::unverified("not run");
    let sim = &tech.simulation;
    let native = simulator::is_native(tech);
    let source = if native {
        "the Rust storage model"
    } else {
        "the Verilog model"
    };
    let mut all = points(tech, options.mismatch_samples);
    // One more nominal run per corner whose view states constraints.
    let window_label = |corner: &str| format!("{corner}_window");
    for corner in &tech.corners {
        if stated.windows.contains_key(&corner.name) {
            all.push(Point {
                label: window_label(&corner.name),
                corner: corner.clone(),
                section: corner.mos_section.clone(),
                seed: None,
            });
        }
    }
    if !stated.windows.is_empty() {
        record.scope.insert(
            "constraints".into(),
            format!(
                "one more run at {}: every input has its value only from the set-up time its timing view states before the rising clock edge to the stated hold time after it, and the opposite value in between",
                stated.windows.keys().cloned().collect::<Vec<_>>().join(", ")
            ),
        );
    }
    record
        .scope
        .insert("parasitics".into(), tech.extract.parasitics.clone());
    record.scope.insert(
        "corners".into(),
        tech.corners
            .iter()
            .map(|c| {
                format!(
                    "{} ({}, {} V, {} C)",
                    c.name, c.mos_section, c.vdd, c.temp_c
                )
            })
            .collect::<Vec<_>>()
            .join("; "),
    );
    record.scope.insert(
        "mismatch".into(),
        format!("{} samples per corner from the mismatch sections of the model library; a sample count, not a yield", options.mismatch_samples),
    );
    let focus = (!options.every_word).then(|| verilog::focus_words(spec));
    let read_back = if spec.product == Product::Sram {
        ", one read of each"
    } else {
        ""
    };
    record.scope.insert(
        "stimulus".into(),
        match &focus {
            None => format!("one write to every word{read_back}, then {} random cycles, seed 1; the vectors of {source}", options.cycles),
            Some(words) => format!(
                "{} of {} words addressed ({}: every address bit at both values): one write to each{read_back}, then {} random cycles among them, seed 1; the vectors of {source}",
                words.len(),
                spec.words,
                words.iter().map(u32::to_string).collect::<Vec<_>>().join(", "),
                options.cycles
            ),
        },
    );
    let period_of = |corner: &str| {
        stated
            .periods_ps
            .get(corner)
            .copied()
            .unwrap_or(options.period_ps)
    };
    record.scope.insert(
        "period_ps".into(),
        tech.corners
            .iter()
            .map(|c| format!("{} {:.0}", c.name, period_of(&c.name)))
            .collect::<Vec<_>>()
            .join(", "),
    );
    record.scope.insert(
        "inputs".into(),
        format!(
            "{} ps transitions, changing at {} % of the period after the rising clock edge",
            sim.input_slew_ps,
            verilog::CHANGE_FRACTION * 100.0
        ),
    );
    record.scope.insert(
        "outputs".into(),
        format!(
            "{} fF load; sampled at {:.0} % of the period after the rising clock edge; correct within {} % of the supply from the expected rail",
            sim.output_load_ff,
            options.sample_fraction * 100.0,
            sim.level_margin * 100.0
        ),
    );
    record.scope.insert(
        "not_covered".into(),
        "wire resistance, supply drop, crosstalk from outside the macro, clock skew between ports"
            .into(),
    );
    let simulator = match simulator::version(tech) {
        Ok(v) => v.trim_matches(['*', ' ']).to_string(),
        Err(e) => {
            record.summary = e.to_string();
            return record;
        }
    };
    let extractor = match tools::version(&tech.extract.tool, &["--version"]) {
        Ok(v) => format!("{} {v}", tech.extract.tool),
        Err(e) => {
            record.summary = e.to_string();
            return record;
        }
    };
    record.tool = format!("{simulator}; {extractor}");
    let fail = |record: &mut CheckRecord, e: String| {
        record.summary = e;
    };
    if let Err(e) = fs::create_dir_all(dir) {
        fail(&mut record, format!("{}: {e}", dir.display()));
        return record;
    }
    let dir = &match dir.canonicalize() {
        Ok(d) => d,
        Err(e) => {
            fail(&mut record, e.to_string());
            return record;
        }
    };
    let stimulus = if native {
        native_vectors(spec, design, options.cycles, 1, focus.as_deref())
    } else {
        vectors(
            spec,
            design,
            &dir.join("vectors"),
            options.cycles,
            1,
            focus.as_deref(),
        )
        .map_err(|e| e.to_string())
    };
    let vectors = match stimulus {
        Ok(v) => v,
        Err(e) => {
            fail(&mut record, e.to_string());
            return record;
        }
    };
    let ports: Vec<String> = design.ports.iter().map(|p| p.name.clone()).collect();
    let observe: &[String] = probe.map_or(&[], |p| p.observe);
    let prepared = match prepare_with(
        &spec.name,
        &ports,
        tech,
        pdk_root,
        gds,
        probe,
        dir,
        options.threads,
        options.device,
    ) {
        Ok(p) => p,
        Err(e) => {
            fail(&mut record, e);
            return record;
        }
    };
    let post = &prepared.whole;
    record.values.insert("devices".into(), post.devices as f64);
    record
        .values
        .insert("capacitors".into(), post.capacitors as f64);
    record
        .values
        .insert("capacitance_ff".into(), post.capacitance_f * 1e15);
    record
        .values
        .insert("resistors".into(), post.resistors as f64);
    if prepared.labelled {
        record.scope.insert(
            "netlist".into(),
            "extracted from a copy of the layout with a text label on every routed net; the layout itself extracts to the same devices and the same capacitance".into(),
        );
        if !observe.is_empty() {
            record.scope.insert(
                "observed".into(),
                format!(
                    "internal nets timed in every cycle: {}; recovery is the latest return of one of them to the level it has at the end of the cycle (within {} % of the supply), not counting what a net that is back by then does after the inputs of the next cycle change",
                    observe.join(", "),
                    sim.level_margin * 100.0
                ),
            );
        }
    }
    let reduction = probe.and_then(|p| p.reduction);
    let mut vectors = vectors;
    if let (Some(reduction), Some(summary)) = (reduction, &prepared.reduction) {
        record
            .values
            .insert("critical_path.devices".into(), summary.devices_out as f64);
        record
            .values
            .insert("critical_path.tied_off".into(), summary.tied_off as f64);
        record
            .values
            .insert("critical_path.gate_loads".into(), summary.gate_loads as f64);
        record.values.insert(
            "critical_path.gate_load_ff".into(),
            summary.gate_load_f * 1e15,
        );
        record.values.insert(
            "critical_path.off_load_ff".into(),
            summary.off_load_f * 1e15,
        );
        record.scope.insert(
            "critical_path".into(),
            format!(
                "{} Simulated: {} of {} transistors. A transistor whose gate is tied off is replaced by its measured off-state capacitance ({} of them), a removed transistor on a kept node by its measured gate capacitance ({}); coupling to removed nodes goes to ground. Power values are those of the kept part only.",
                reduction.description,
                summary.devices_out,
                summary.devices_in,
                summary.tied_off,
                summary.gate_loads
            ),
        );
        // Outputs outside the critical path are not compared.
        mask_outputs(&mut vectors, &reduction.keep_pins);
    }
    let vectors = vectors;
    let netlists = &prepared.netlists;
    let compared_outputs = match reduction {
        None => vectors.outputs.len(),
        Some(r) => vectors
            .outputs
            .iter()
            .filter(|o| r.keep_pins.contains(o))
            .count(),
    };
    let simulated = netlists
        .values()
        .map(|(p, _)| p.devices)
        .max()
        .unwrap_or(post.devices);
    let timeline_of = |corner: &str| Timeline {
        period: period_of(corner) * 1e-12,
        slew: sim.input_slew_ps * 1e-12,
        sample_fraction: options.sample_fraction,
        lead: Timeline::POWER_UP_PERIODS * period_of(corner) * 1e-12,
    };
    let work = simulated as f64 * vectors.cycles.len() as f64;
    let effective_threads = if options.threads == 0 {
        tools::default_threads()
    } else {
        options.threads
    };
    let mut limits = Limits {
        timeout_s: options.timeout_s.unwrap_or_else(|| {
            Limits::DECK
                .timeout_s
                .max((work * CircuitOptions::SECONDS_PER_DEVICE_CYCLE) as u64)
        }),
        ..Limits::DECK
    }
    .with_compute(options.device, None);
    record.scope.insert(
        "run_limit".into(),
        format!(
            "{} s of wall clock and {} MiB per simulator run",
            limits.timeout_s, limits.memory_mib
        ),
    );
    let typical = all
        .iter()
        .find(|p| p.label == "typ")
        .unwrap_or(&all[0])
        .clone();
    // The control: one compared output without its pull-up devices, at the typical corner.
    let control_port = match reduction {
        None => vectors.outputs.first(),
        Some(r) => vectors.outputs.iter().find(|o| r.keep_pins.contains(o)),
    };
    let control = control_port.and_then(|port| {
        netlists[&typical.corner.name]
            .0
            .without_drivers(port, &tech.extract.pull_up_model)
            .map(|c| (port.clone(), c))
    });
    let control_dut = dir.join("control").join("dut.spice");
    if let Some((_, broken)) = &control {
        let written = fs::create_dir_all(dir.join("control"))
            .and_then(|()| fs::write(&control_dut, broken.to_spice()));
        if let Err(e) = written {
            fail(&mut record, e.to_string());
            return record;
        }
    }
    let total_jobs = all.len() + usize::from(control.is_some());
    let workers = (effective_threads as usize).clamp(1, total_jobs.max(1));
    let per_worker_threads = tools::child_thread_budget(effective_threads, workers);
    limits.child_threads = Some(per_worker_threads);
    let limits = limits;
    let mut jobs: Vec<Box<dyn FnOnce() -> Result<Outcome, ToolError> + Send + '_>> = Vec::new();
    for point in &all {
        let (post, dut) = &netlists[&point.corner.name];
        let vectors = &vectors;
        let timeline = timeline_of(&point.corner.name);
        let windows = (point.label == window_label(&point.corner.name))
            .then(|| stated.windows.get(&point.corner.name))
            .flatten();
        jobs.push(Box::new(move || {
            run_point(
                tech,
                pdk_root,
                post,
                design,
                vectors,
                point,
                timeline,
                dut,
                &dir.join(&point.label),
                limits,
                observe,
                windows,
            )
        }));
    }
    if let Some((_, broken)) = &control {
        let (vectors, control_dut, typical) = (&vectors, &control_dut, &typical);
        let timeline = timeline_of(&typical.corner.name);
        jobs.push(Box::new(move || {
            run_point(
                tech,
                pdk_root,
                broken,
                design,
                vectors,
                typical,
                timeline,
                control_dut,
                &dir.join("control"),
                limits,
                &[],
                None,
            )
        }));
    }
    let mut results = run_all(workers, jobs);
    let control_result = control
        .as_ref()
        .map(|_| results.pop().expect("the control ran"));
    let mut files: Vec<PathBuf> = netlists.values().map(|(_, dut)| dut.clone()).collect();
    files.sort();
    files.dedup();
    files.push(dir.join("vectors").join("vectors.txt"));
    let (mut checks, mut mismatches) = (0u64, 0u64);
    let mut outcomes = Vec::new();
    let mut errors = Vec::new();
    for (point, result) in all.iter().zip(results) {
        files.push(dir.join(&point.label).join("tb.spice"));
        files.push(dir.join(&point.label).join("tb.log"));
        match result {
            Ok(o) => {
                checks += o.checks;
                mismatches += o.mismatches;
                record
                    .values
                    .insert(format!("{}.mismatches", o.label), o.mismatches as f64);
                record
                    .values
                    .insert(format!("{}.worst_level", o.label), o.worst_level);
                record.values.insert(
                    format!("{}.average_power_uw", o.label),
                    o.average_power_w * 1e6,
                );
                if let Some(t) = o.clock_to_data_s {
                    record
                        .values
                        .insert(format!("{}.clock_to_data_ps", o.label), t * 1e12);
                }
                if let Some(t) = o.input_to_data_s {
                    record
                        .values
                        .insert(format!("{}.input_to_data_ps", o.label), t * 1e12);
                }
                if let Some(t) = o.recovery_s {
                    record
                        .values
                        .insert(format!("{}.recovery_ps", o.label), t * 1e12);
                }
                outcomes.push(o);
            }
            Err(e) => errors.push(format!("{}: {e}", point.label)),
        }
    }
    record.values.insert("checks".into(), checks as f64);
    record.values.insert("mismatches".into(), mismatches as f64);
    record.values.insert("points".into(), all.len() as f64);
    let results_path = dir.join("results.json");
    if fs::write(
        &results_path,
        serde_json::to_string_pretty(&outcomes).expect("outcomes serialise"),
    )
    .is_ok()
    {
        files.push(results_path);
    }
    record.evidence = evidence(base, &files);
    if !errors.is_empty() {
        record.summary = format!(
            "{} of {} runs gave no result: {}",
            errors.len(),
            all.len(),
            errors.join("; ")
        );
        return record;
    }
    if checks == 0 {
        record.summary = "nothing was compared".into();
        return record;
    }
    // What the mismatch samples say about one storage cell.
    let words = words_checked(spec, &vectors);
    let mismatch_runs = outcomes
        .iter()
        .zip(&all)
        .filter(|(o, p)| p.seed.is_some() && o.mismatches == 0)
        .count() as u64;
    let cell_samples = mismatch_runs
        * words.len() as u64
        * (u64::from(spec.width) * compared_outputs as u64 / vectors.outputs.len().max(1) as u64);
    record
        .values
        .insert("words_checked".into(), words.len() as f64);
    record
        .values
        .insert("mismatch.cell_samples".into(), cell_samples as f64);
    if let Some((bound, sigma)) = sigma_reached(cell_samples) {
        record
            .values
            .insert("mismatch.cell_failure_bound".into(), bound);
        record.values.insert("mismatch.sigma_reached".into(), sigma);
        record.scope.insert(
            "mismatch".into(),
            format!(
                "{} samples per corner from the mismatch sections of the model library; {cell_samples} storage cells with mismatch were written and read back correctly, which excludes a cell failure probability above {bound:.2e} with 95 % confidence ({sigma:.2} sigma, one-sided); a sample count, not a yield",
                options.mismatch_samples
            ),
        );
    }
    record.status = if mismatches == 0 {
        CheckStatus::Passed
    } else {
        CheckStatus::Failed
    };
    record.summary = if mismatches == 0 {
        format!(
            "{checks} output samples in {} runs ({} corners, {} with mismatch, {} with inputs confined to their stated windows) equal the model",
            all.len(),
            tech.corners.len(),
            all.iter().filter(|p| p.seed.is_some()).count(),
            stated.windows.len()
        )
    } else {
        let first: Vec<String> = outcomes
            .iter()
            .filter(|o| o.mismatches > 0)
            .take(3)
            .map(|o| format!("{}: {}", o.label, o.first_mismatches.join(", ")))
            .collect();
        format!(
            "{mismatches} of {checks} output samples differ from the model ({})",
            first.join("; ")
        )
    };
    record.control_rejected = match (&control, control_result) {
        (Some((port, _)), Some(Ok(o))) => {
            record
                .values
                .insert("control.mismatches".into(), o.mismatches as f64);
            record.scope.insert("control".into(), format!("the pull-up devices of {port} removed from the extracted netlist, typical corner"));
            Some(o.mismatches > 0)
        }
        _ => None,
    };
    record
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustsram_gen::netlist::PinHint;

    fn design() -> Design {
        let mut d = Design::new("m", "VDD", "VSS");
        d.port("WCLK", PortDir::Input, PortKind::Clock, PinHint::Corner);
        d.port("W0_EN", PortDir::Input, PortKind::Signal, PinHint::Corner);
        d.bus_port("W0_DATA", 0, PortDir::Input, PinHint::Bit(0));
        d.bus_port("W0_DATA", 1, PortDir::Input, PinHint::Bit(1));
        d.bus_port("R0_DATA", 0, PortDir::Output, PinHint::Bit(0));
        d.bus_port("R0_DATA", 1, PortDir::Output, PinHint::Bit(1));
        d
    }

    #[test]
    fn the_sigma_statement_follows_the_sample_count() {
        assert!((normal_quantile(0.975) - 1.959_964).abs() < 1e-4);
        assert!((normal_quantile(0.5)).abs() < 1e-6);
        assert!((normal_quantile(0.001) + 3.090_232).abs() < 1e-4);
        assert_eq!(sigma_reached(0), None);
        // 320 cells: 1 - 0.05^(1/320) = 0.009318.
        let (bound, sigma) = sigma_reached(320).unwrap();
        assert!((bound - 0.009_318).abs() < 1e-5, "{bound}");
        assert!((sigma - 2.353).abs() < 2e-3, "{sigma}");
        // More samples reach further.
        assert!(sigma_reached(100_000).unwrap().1 > sigma);
    }

    #[test]
    fn vectors_are_read_bit_by_bit() {
        let text =
            "noise\nVEC 0 W0_EN=1 W0_DATA=10 R0_DATA=xx\nVEC 1 W0_EN=0 W0_DATA=01 R0_DATA=1x\n";
        let v = parse_vectors(text, &design()).unwrap();
        assert_eq!(v.inputs, ["W0_EN", "W0_DATA[0]", "W0_DATA[1]"]);
        assert_eq!(v.outputs, ["R0_DATA[0]", "R0_DATA[1]"]);
        assert_eq!(v.cycles[0], (vec![true, false, true], vec![None, None]));
        assert_eq!(
            v.cycles[1],
            (vec![false, true, false], vec![None, Some(true)])
        );
        assert!(parse_vectors("VEC 0 W0_EN=x W0_DATA=10 R0_DATA=00\n", &design()).is_err());
        assert!(parse_vectors("VEC 1 W0_EN=1 W0_DATA=10 R0_DATA=00\n", &design()).is_err());
        assert!(parse_vectors("VEC 0 W0_EN=1 R0_DATA=00\n", &design()).is_err());
        assert!(parse_vectors("", &design()).is_err());
    }

    #[test]
    fn the_words_of_an_sram_that_count_are_the_ones_read() {
        let spec = MemorySpec::from_toml(
            "name='s'\nproduct='sram'\npdk='x'\nwords=4\nwidth=1\nports='1rw'\nchip_enable=true",
        )
        .unwrap();
        let mut d = Design::new("s", "VDD", "VSS");
        d.port("CLK", PortDir::Input, PortKind::Clock, PinHint::Corner);
        d.port("CE", PortDir::Input, PortKind::Signal, PinHint::Corner);
        d.port("WE", PortDir::Input, PortKind::Signal, PinHint::Corner);
        d.bus_port("ADDR", 0, PortDir::Input, PinHint::Corner);
        d.bus_port("ADDR", 1, PortDir::Input, PinHint::Corner);
        d.bus_port("DIN", 0, PortDir::Input, PinHint::Bit(0));
        d.bus_port("DOUT", 0, PortDir::Output, PinHint::Bit(0));
        // A write to word 1, a disabled read of word 2, a read of word 3 before the model
        // defines the output, and a read of word 1.
        let text = "VEC 0 CE=1 WE=1 ADDR=01 DIN=1 DOUT=x\nVEC 1 CE=0 WE=0 ADDR=10 DIN=0 DOUT=0\n\
                    VEC 2 CE=1 WE=0 ADDR=11 DIN=0 DOUT=x\nVEC 3 CE=1 WE=0 ADDR=01 DIN=0 DOUT=1\n";
        let mut v = parse_vectors(text, &d).unwrap();
        assert_eq!(
            words_checked(&spec, &v).into_iter().collect::<Vec<_>>(),
            [1]
        );
        // An output that is never compared does not stand in the way; no output does.
        v.outputs.push("DOUT[1]".into());
        for (_, outs) in &mut v.cycles {
            outs.push(None);
        }
        assert_eq!(words_checked(&spec, &v).len(), 1);
        mask_outputs(&mut v, &[]);
        assert!(words_checked(&spec, &v).is_empty());
    }

    #[test]
    fn words_checked_covers_two_port_and_dual_port_srams() {
        // Dual-port (2rw): port A reads word 1 while port B writes word 2; next cycle port B
        // reads word 3 (with only bit 0 kept on a critical path).
        let spec_2rw = MemorySpec::from_toml(
            "name='s2'\nproduct='sram'\npdk='x'\nwords=4\nwidth=2\nports='2rw'",
        )
        .unwrap();
        let mut d2 = Design::new("s2", "VDD", "VSS");
        for p in ["A_", "B_"] {
            d2.port(
                &format!("{p}CLK"),
                PortDir::Input,
                PortKind::Clock,
                PinHint::Corner,
            );
            d2.port(
                &format!("{p}WE"),
                PortDir::Input,
                PortKind::Signal,
                PinHint::Corner,
            );
            for b in 0..2 {
                d2.bus_port(&format!("{p}ADDR"), b, PortDir::Input, PinHint::Corner);
                d2.bus_port(&format!("{p}DIN"), b, PortDir::Input, PinHint::Bit(b));
                d2.bus_port(&format!("{p}DOUT"), b, PortDir::Output, PinHint::Bit(b));
            }
        }
        let text_2rw = "VEC 0 A_WE=0 A_ADDR=01 A_DIN=00 B_WE=1 B_ADDR=10 B_DIN=11 A_DOUT=10 B_DOUT=xx\n\
                        VEC 1 A_WE=1 A_ADDR=00 A_DIN=01 B_WE=0 B_ADDR=11 B_DIN=00 A_DOUT=xx B_DOUT=01\n";
        let mut v2 = parse_vectors(text_2rw, &d2).unwrap();
        mask_outputs(&mut v2, &["A_DOUT[0]".into(), "B_DOUT[0]".into()]);
        assert_eq!(
            words_checked(&spec_2rw, &v2)
                .into_iter()
                .collect::<Vec<_>>(),
            [1, 3]
        );

        // Two-port (1r1w): R_ port has no WE and respects R_CE.
        let spec_1r1w = MemorySpec::from_toml(
            "name='s1r1w'\nproduct='sram'\npdk='x'\nwords=4\nwidth=2\nports='1r1w'\nchip_enable=true",
        )
        .unwrap();
        let mut d1 = Design::new("s1r1w", "VDD", "VSS");
        d1.port("W_CLK", PortDir::Input, PortKind::Clock, PinHint::Corner);
        d1.port("W_WE", PortDir::Input, PortKind::Signal, PinHint::Corner);
        d1.port("R_CLK", PortDir::Input, PortKind::Clock, PinHint::Corner);
        d1.port("R_CE", PortDir::Input, PortKind::Signal, PinHint::Corner);
        for b in 0..2 {
            d1.bus_port("W_ADDR", b, PortDir::Input, PinHint::Corner);
            d1.bus_port("W_DIN", b, PortDir::Input, PinHint::Bit(b));
            d1.bus_port("R_ADDR", b, PortDir::Input, PinHint::Corner);
            d1.bus_port("R_DOUT", b, PortDir::Output, PinHint::Bit(b));
        }
        let text_1r1w = "VEC 0 W_WE=1 W_ADDR=01 W_DIN=10 R_CE=0 R_ADDR=10 R_DOUT=00\n\
                         VEC 1 W_WE=0 W_ADDR=00 W_DIN=00 R_CE=1 R_ADDR=01 R_DOUT=10\n";
        let mut v1 = parse_vectors(text_1r1w, &d1).unwrap();
        mask_outputs(&mut v1, &["R_DOUT[0]".into()]);
        assert_eq!(
            words_checked(&spec_1r1w, &v1)
                .into_iter()
                .collect::<Vec<_>>(),
            [1]
        );
    }

    #[test]
    fn the_timeline_orders_change_edge_and_sample() {
        let t = Timeline {
            period: 10e-9,
            slew: 50e-12,
            sample_fraction: Timeline::BEFORE_INPUTS,
            lead: 0.0,
        };
        assert!((t.edge(0) - 5e-9).abs() < 1e-18);
        assert!((t.sample(0) - 10.5e-9).abs() < 1e-18);
        assert!((t.change(0) - 11e-9).abs() < 1e-18);
        assert!(t.change(0) < t.edge(1) && t.edge(1) < t.sample(1));
        // A run ends after its last change of inputs, or after its last sample when that
        // comes later.
        assert!((t.end(2) - t.change(1)).abs() < 1e-18);
        let late = Timeline {
            sample_fraction: Timeline::BEFORE_NEXT_EDGE,
            ..t
        };
        assert!(late.sample(1) > late.change(1) && late.sample(1) < late.edge(2));
        assert!(late.end(2) > late.sample(1) && late.end(2) < late.edge(2));
        // A lead moves every time of the stimulus by itself.
        let led = Timeline { lead: 10e-9, ..t };
        for k in 0..3 {
            assert!((led.edge(k) - t.edge(k) - 10e-9).abs() < 1e-18);
            assert!((led.sample(k) - t.sample(k) - 10e-9).abs() < 1e-18);
            assert!((led.change(k) - t.change(k) - 10e-9).abs() < 1e-18);
        }
        assert!((led.end(3) - t.end(3) - 10e-9).abs() < 1e-18);
    }

    #[test]
    fn a_windowed_input_is_valid_around_the_edge_and_inverted_elsewhere() {
        let t = Timeline {
            period: 10e-9,
            slew: 50e-12,
            sample_fraction: Timeline::BEFORE_NEXT_EDGE,
            lead: 0.0,
        };
        // Values 1, 1, 0: set-up 1 ns, hold 2 ns. Edges at 5, 15, 25 ns.
        let (initial, changes) = windowed(&[true, true, false], t, 1e-9, 2e-9).unwrap();
        assert!(!initial);
        let at = |time_ns: f64| {
            changes
                .iter()
                .take_while(|(t, _)| *t <= time_ns * 1e-9)
                .last()
                .map_or(initial, |(_, level)| *level)
        };
        // Cycle 0: valid from 4 to 7 ns.
        assert!(!at(3.9) && at(4.1) && at(6.9) && !at(7.1));
        // The next value is the same: the gap stays inverted, up to the window at 14 ns.
        assert!(!at(10.0) && !at(13.9) && at(14.1) && at(16.9) && !at(17.1));
        // The next value is 0: from the middle of the gap (20.5 ns) on the input shows 1,
        // the opposite of what is coming, until the window opens at 24 ns.
        assert!(!at(20.4) && at(20.6) && at(23.9) && !at(24.1) && !at(26.9) && at(27.1));
        // A negative set-up time: the value arrives after the edge.
        let (_, late) = windowed(&[true], t, -0.5e-9, 2e-9).unwrap();
        assert!((late[0].0 - 5.5e-9).abs() < 1e-15 && late[0].1);
        // Windows that do not fit are refused.
        assert!(windowed(&[true, false], t, 6e-9, 4e-9).is_err());
        assert!(windowed(&[true], t, 6e-9, 1e-9).is_err());
        assert!(windowed(&[true], t, 0.0, 0.0).is_err());
    }

    #[test]
    fn jobs_run_once_and_keep_their_order() {
        let jobs: Vec<_> = (0..20).map(|i| move || i * 2).collect();
        assert_eq!(run_all(3, jobs), (0..20).map(|i| i * 2).collect::<Vec<_>>());
    }
}
