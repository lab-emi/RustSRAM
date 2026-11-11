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

use rustsram_gen::netlist::{Design, PortDir, PortKind};
use rustsram_spec::{CheckRecord, CheckStatus, FileRecord, MemorySpec};
use rustsram_tech::{Corner, Tech, sha256_file};
use rustsram_views::verilog;

use crate::extract::{self, PostLayout};
use crate::raw::Waveforms;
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
    })
}

/// Runs the behavioural model under the testbench stimulus and returns its vectors:
/// one write to every word (or to each of `words`), then `cycles` random cycles (among
/// `words`).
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

/// Words whose stored bits reach a compared output in `vectors`: the address a read port
/// presents in a cycle in which the model defines all of that port's outputs. With a read
/// register, only cycles that load the register count.
pub fn words_checked(spec: &MemorySpec, vectors: &Vectors) -> BTreeSet<u32> {
    let org = spec.organisation();
    let input = |name: &str| vectors.inputs.iter().position(|n| n == name);
    let mut words = BTreeSet::new();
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
/// `period / 2 + k * period`.
#[derive(Clone, Copy, Debug)]
pub struct Timeline {
    /// Clock period.
    pub period: f64,
    /// Transition time of inputs and clocks.
    pub slew: f64,
}

impl Timeline {
    /// Rising clock edge of cycle `k` (its midpoint).
    pub fn edge(&self, k: usize) -> f64 {
        self.period * (0.5 + k as f64)
    }
    /// Sampling point of cycle `k`.
    pub fn sample(&self, k: usize) -> f64 {
        self.edge(k) + verilog::SAMPLE_FRACTION * self.period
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

/// The simulator deck of one point. `dut` is the path of the extracted subcircuit as the
/// deck includes it.
pub fn deck(
    tech: &Tech,
    pdk_root: &Path,
    post: &PostLayout,
    design: &Design,
    vectors: &Vectors,
    point: &Point,
    timeline: Timeline,
    dut: &str,
) -> Result<String, String> {
    let sim = &tech.simulation;
    let vdd = point.corner.vdd;
    let n = vectors.cycles.len();
    let mut s = String::new();
    writeln!(
        s,
        "* {} post-layout: {} ({}, {} V, {} C), period {} ns",
        post.name,
        point.label,
        point.section,
        vdd,
        point.corner.temp_c,
        timeline.period * 1e9
    )
    .unwrap();
    writeln!(
        s,
        ".lib {} {}",
        pdk_root.join(&tech.models.mos_lib).display(),
        point.section
    )
    .unwrap();
    writeln!(s, ".include {dut}").unwrap();
    writeln!(
        s,
        ".option temp={} tnom=27 klu reltol={:e} abstol={:e} vntol={:e} chgtol={:e} method={} maxord=2 noacct",
        point.corner.temp_c, sim.reltol, sim.abstol, sim.vntol, sim.chgtol, sim.method
    )
    .unwrap();
    writeln!(s, "vvdd vdd 0 {vdd}\nvvss vss 0 0").unwrap();
    let node = |port: &str| {
        top_node(post, tech, port)
            .ok_or_else(|| format!("port {port} is not a pin of the extracted netlist"))
    };
    let mut saved: Vec<String> = Vec::new();
    for port in design.ports.iter().filter(|p| p.kind == PortKind::Clock) {
        let c = node(&port.name)?;
        writeln!(
            s,
            "vck_{c} {c} 0 pulse(0 {vdd} {} {} {} {} {})",
            ns(timeline.period / 2.0 - timeline.slew / 2.0),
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
        let mut points = vec![format!("0 {}", level(vectors.cycles[0].0[i]))];
        for k in 0..n - 1 {
            let (old, new) = (vectors.cycles[k].0[i], vectors.cycles[k + 1].0[i]);
            if old != new {
                let t = timeline.change(k);
                points.push(format!("{} {}", ns(t - timeline.slew / 2.0), level(old)));
                points.push(format!("{} {}", ns(t + timeline.slew / 2.0), level(new)));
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
    writeln!(s, ".control").unwrap();
    for osdi in &tech.models.osdi {
        writeln!(
            s,
            "pre_osdi {}",
            pdk_root.join(&tech.models.osdi_dir).join(osdi).display()
        )
        .unwrap();
    }
    // One thread per run: the runs of a check are spread over processes instead.
    writeln!(s, "set num_threads=1\nset filetype=binary").unwrap();
    if let Some(seed) = point.seed {
        // The mismatch draws are made when the circuit is read; read it again after seeding.
        writeln!(s, "setseed {seed}\nreset").unwrap();
    }
    writeln!(
        s,
        "tran {}p {} 0 {}p uic",
        sim.step_ps,
        ns(timeline.change(n - 1)),
        sim.max_step_ps
    )
    .unwrap();
    writeln!(s, "write tb.raw\nquit\n.endc\n.end").unwrap();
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
) -> Result<Outcome, String> {
    let n = vectors.cycles.len();
    let end = timeline.change(n - 1);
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
    )
    .map_err(|e| other(tool, e))?;
    fs::write(dir.join("tb.spice"), text).map_err(io)?;
    let _ = fs::remove_file(dir.join("tb.raw"));
    let log = dir.join("tb.log");
    let run = tools::run(tool, &["-b".into(), "tb.spice".into()], dir, &log, limits)?;
    let waves = Waveforms::read(&dir.join("tb.raw"))
        .map_err(|e| other(tool, format!("{e}; see {}", log.display())))?;
    let mut outcome = judge(
        &waves,
        post,
        tech,
        vectors,
        point.corner.vdd,
        timeline,
        &point.label,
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
}

impl CircuitOptions {
    /// Memories up to this many words are simulated with every word addressed.
    pub const EVERY_WORD_LIMIT: u32 = 16;
    /// Wall-clock seconds allowed per device and cycle when no limit is given: about ten
    /// times what one run took on a loaded host.
    pub const SECONDS_PER_DEVICE_CYCLE: f64 = 0.25;
}

/// Extracts the layout, simulates it at every point and on the control, and returns the
/// check record. `base` is the directory evidence paths are relative to; work files go to
/// `dir`.
pub fn check(
    spec: &MemorySpec,
    design: &Design,
    tech: &Tech,
    pdk_root: &Path,
    gds: &Path,
    base: &Path,
    dir: &Path,
    options: CircuitOptions,
) -> CheckRecord {
    let mut record = CheckRecord::unverified("not run");
    let sim = &tech.simulation;
    let all = points(tech, options.mismatch_samples);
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
    record.scope.insert(
        "stimulus".into(),
        match &focus {
            None => format!("one write to every word, then {} random cycles, seed 1; the vectors of the Verilog model", options.cycles),
            Some(words) => format!(
                "{} of {} words addressed ({}: every address bit at both values): one write to each, then {} random cycles among them, seed 1; the vectors of the Verilog model",
                words.len(),
                spec.words,
                words.iter().map(u32::to_string).collect::<Vec<_>>().join(", "),
                options.cycles
            ),
        },
    );
    record
        .scope
        .insert("period_ps".into(), format!("{}", options.period_ps));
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
            "{} fF load; sampled at {} % of the period after the rising clock edge; correct within {} % of the supply from the expected rail",
            sim.output_load_ff,
            verilog::SAMPLE_FRACTION * 100.0,
            sim.level_margin * 100.0
        ),
    );
    record.scope.insert(
        "not_covered".into(),
        "wire resistance, supply drop, crosstalk from outside the macro, clock skew between ports"
            .into(),
    );
    let simulator = match tools::version(&sim.tool, &["-v"]) {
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
    let vectors = match vectors(
        spec,
        design,
        &dir.join("vectors"),
        options.cycles,
        1,
        focus.as_deref(),
    ) {
        Ok(v) => v,
        Err(e) => {
            fail(&mut record, e.to_string());
            return record;
        }
    };
    let extraction = match extract::extract(tech, pdk_root, gds, &spec.name, &dir.join("extract")) {
        Ok(x) => x,
        Err(e) => {
            fail(&mut record, e.to_string());
            return record;
        }
    };
    let ports: Vec<String> = design.ports.iter().map(|p| p.name.clone()).collect();
    if let Some(missing) = ports.iter().find(|p| !extraction.ports.contains(p)) {
        fail(
            &mut record,
            format!("port {missing} is not labelled in the layout"),
        );
        return record;
    }
    let post = match PostLayout::read(&extraction.netlist, &spec.name, &ports) {
        Ok(p) => p,
        Err(e) => {
            fail(&mut record, e.to_string());
            return record;
        }
    };
    let dut = dir.join("dut.spice");
    if let Err(e) = fs::write(&dut, post.to_spice()) {
        fail(&mut record, e.to_string());
        return record;
    }
    record.values.insert("devices".into(), post.devices as f64);
    record
        .values
        .insert("capacitors".into(), post.capacitors as f64);
    record
        .values
        .insert("capacitance_ff".into(), post.capacitance_f * 1e15);
    let timeline = Timeline {
        period: options.period_ps * 1e-12,
        slew: sim.input_slew_ps * 1e-12,
    };
    let work = post.devices as f64 * vectors.cycles.len() as f64;
    let limits = Limits {
        timeout_s: options.timeout_s.unwrap_or_else(|| {
            Limits::DECK
                .timeout_s
                .max((work * CircuitOptions::SECONDS_PER_DEVICE_CYCLE) as u64)
        }),
        ..Limits::DECK
    };
    record.scope.insert(
        "run_limit".into(),
        format!(
            "{} s of wall clock and {} MiB per simulator run",
            limits.timeout_s, limits.memory_mib
        ),
    );
    // The control: one output without its pull-up devices, at the first corner.
    let control = vectors.outputs.first().and_then(|port| {
        post.without_drivers(port, &tech.extract.pull_up_model)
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
    let typical = all
        .iter()
        .find(|p| p.label == "typ")
        .unwrap_or(&all[0])
        .clone();
    let mut jobs: Vec<Box<dyn FnOnce() -> Result<Outcome, ToolError> + Send + '_>> = Vec::new();
    for point in &all {
        let (post, vectors, dut) = (&post, &vectors, &dut);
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
            )
        }));
    }
    if let Some((_, broken)) = &control {
        let (vectors, control_dut, typical) = (&vectors, &control_dut, &typical);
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
            )
        }));
    }
    let mut results = run_all(options.threads.max(1) as usize, jobs);
    let control_result = control
        .as_ref()
        .map(|_| results.pop().expect("the control ran"));
    let mut files = vec![dut.clone(), dir.join("vectors").join("vectors.txt")];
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
    let cell_samples = mismatch_runs * words.len() as u64 * u64::from(spec.width);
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
            "{checks} output samples in {} runs ({} corners, {} with mismatch) equal the model",
            all.len(),
            tech.corners.len(),
            all.len() - tech.corners.len()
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
    fn the_timeline_orders_change_edge_and_sample() {
        let t = Timeline {
            period: 10e-9,
            slew: 50e-12,
        };
        assert!((t.edge(0) - 5e-9).abs() < 1e-18);
        assert!((t.sample(0) - 10.5e-9).abs() < 1e-18);
        assert!((t.change(0) - 11e-9).abs() < 1e-18);
        assert!(t.change(0) < t.edge(1) && t.edge(1) < t.sample(1));
    }

    #[test]
    fn jobs_run_once_and_keep_their_order() {
        let jobs: Vec<_> = (0..20).map(|i| move || i * 2).collect();
        assert_eq!(run_all(3, jobs), (0..20).map(|i| i * 2).collect::<Vec<_>>());
    }
}
