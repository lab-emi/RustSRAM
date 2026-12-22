// SPDX-License-Identifier: Apache-2.0
//! Critical-path netlists: an extracted netlist without the parts that cannot influence the
//! pins a simulation looks at.
//!
//! A large memory cannot be simulated whole, and need not be: an access exercises a few
//! rows, and every bit slice is the same cells in the same arrangement. A reduction names
//!
//! * the pins to keep, and
//! * nets that are tied to a supply for the run: word lines that the stimulus never
//!   selects, and signals of removed parts that kept gates wait for.
//!
//! From these the netlist is cut down by structure alone, with no knowledge of what the
//! macro is:
//!
//! 1. Nodes joined to a tied net through resistors are tied too.
//! 2. A transistor whose gate is tied to the level that switches it off is removed; each of
//!    its channel terminals keeps a capacitor of the measured off-state capacitance.
//! 3. Nodes are grouped into channel-connected components. The components of the kept pins
//!    are kept, and so is every component that drives the gate of a kept transistor.
//! 4. A removed transistor whose gate is on a kept node leaves a capacitor of its measured
//!    gate capacitance there. A capacitor from a kept node to a removed one goes to ground.
//!
//! What is lost: coupling from removed aggressors, the non-linearity of the removed loads,
//! and the supply current of everything removed. A reduced run is therefore a check of
//! function and of the timing of the kept paths, not a measurement of the power of the
//! macro; [`Summary`] says what was removed so that every record can state it.
//!
//! The capacitances come from the simulator itself, one small run per corner
//! ([`measure_loads`]): the charge that flows into the gate, or into an off channel
//! terminal, of one transistor of each size when it is swung across the supply.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::path::Path;

use rustsram_tech::{Corner, Tech};

use crate::extract::{PostLayout, is_pull_up_model};
use crate::simulator;
use crate::tools::{self, Limits, ToolError};

/// What to keep and what to tie.
#[derive(Clone, Debug, Default)]
pub struct Reduction {
    /// Pins (layout names) whose fan-in is kept.
    pub keep_pins: Vec<String>,
    /// Labelled nets tied to ground (`false`) or to the supply (`true`) for the run.
    pub ties: Vec<(String, bool)>,
    /// One sentence for the record of a check that uses the reduction.
    pub description: String,
}

/// A transistor size: device name and the drawn width and length as written.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct DeviceClass {
    /// Device (subcircuit) name.
    pub model: String,
    /// Width as written in the netlist.
    pub w: String,
    /// Length as written in the netlist.
    pub l: String,
}

/// The capacitances one transistor size leaves behind, in farads.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Load {
    /// Gate capacitance with both channel terminals on the transistor's own rail.
    pub gate_on: f64,
    /// Gate capacitance of a pass transistor: mean of one terminal on the opposite rail
    /// and both on it.
    pub gate_pass: f64,
    /// Capacitance of one channel terminal of the switched-off transistor without its
    /// junction: overlap and fringe to the gate.
    pub channel_off: f64,
}

/// The junction capacitance of a channel terminal of one device type, averaged over a
/// swing across the supply.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Junction {
    /// Farads per square metre of junction area.
    pub per_area: f64,
    /// Farads per metre of junction perimeter.
    pub per_perimeter: f64,
}

/// Measured loads: per transistor size, and the junction of each device type.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Loads {
    /// By transistor size.
    pub sizes: BTreeMap<DeviceClass, Load>,
    /// By device name.
    pub junctions: BTreeMap<String, Junction>,
}

impl Loads {
    /// The capacitance of a channel terminal of a switched-off transistor of size `class`
    /// with junction area `area` (square metres) and perimeter `perimeter` (metres).
    pub fn off_terminal(&self, class: &DeviceClass, area: f64, perimeter: f64) -> Option<f64> {
        let size = self.sizes.get(class)?;
        let junction = self.junctions.get(&class.model)?;
        Some(size.channel_off + junction.per_area * area + junction.per_perimeter * perimeter)
    }
}

/// What a reduction did.
#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct Summary {
    /// Transistors before.
    pub devices_in: usize,
    /// Transistors kept.
    pub devices_out: usize,
    /// Transistors removed because their gate is tied off.
    pub tied_off: usize,
    /// Removed transistors that left a gate capacitance on a kept node.
    pub gate_loads: usize,
    /// Sum of those gate capacitances in farads.
    pub gate_load_f: f64,
    /// Sum of the off-state capacitances left on kept nodes in farads.
    pub off_load_f: f64,
    /// Nodes tied, the ones reached through resistors included.
    pub tied_nodes: usize,
    /// Capacitors kept between two kept nodes.
    pub capacitors_kept: usize,
    /// Capacitors from a kept node to a removed node, now to ground.
    pub capacitors_grounded: usize,
    /// Pins whose node is no longer driven by anything kept.
    pub removed_pins: Vec<String>,
}

fn is_device(tokens: &[&str]) -> bool {
    tokens.len() >= 6 && tokens[0].starts_with(['X', 'x', 'M', 'm'])
}

fn class_of(tokens: &[&str]) -> Option<DeviceClass> {
    let value = |key: &str| {
        tokens[6..]
            .iter()
            .find_map(|t| t.strip_prefix(key))
            .map(str::to_string)
    };
    Some(DeviceClass {
        model: tokens[5].to_string(),
        w: value("w=")?,
        l: value("l=")?,
    })
}

/// The transistor sizes of a netlist.
pub fn device_classes(post: &PostLayout) -> BTreeSet<DeviceClass> {
    let mut out = BTreeSet::new();
    for line in &post.lines {
        let tokens: Vec<&str> = line.split_whitespace().collect();
        if is_device(&tokens) {
            if let Some(class) = class_of(&tokens) {
                out.insert(class);
            }
        }
    }
    out
}

/// Junction area and perimeter of the drain (`ad`, `pd`) and of the source (`as`, `ps`)
/// of a device line, in square metres and metres; zero where the line gives none.
fn junctions_of(tokens: &[&str]) -> [(f64, f64); 2] {
    let value = |key: &str| {
        tokens[6..]
            .iter()
            .find_map(|t| t.strip_prefix(key))
            .and_then(crate::extract::spice_number)
            .unwrap_or(0.0)
    };
    [(value("ad="), value("pd=")), (value("as="), value("ps="))]
}

fn io(source: std::io::Error) -> ToolError {
    ToolError::Io {
        tool: "filesystem".into(),
        source,
    }
}

/// Junction geometry that is as good as none, in the form the device model takes as
/// "given" (it computes its own from the width when the source area is zero).
const NO_JUNCTION: &str = "as=1e-18 ad=1e-18 ps=1e-9 pd=1e-9";
/// Junction area of the measurement of the area coefficient, in square metres.
const TEST_AREA: f64 = 1e-12;
/// Junction perimeter of the measurement of the perimeter coefficient, in metres.
const TEST_PERIMETER: f64 = 1e-5;

/// Measures the loads of every transistor size at one corner, and the junction
/// capacitance of each device type. Files go to `dir`.
///
/// Each value is a charge divided by the supply: the charge that flows into the gate, or
/// into a channel terminal of the switched-off device, when it is swung across the supply.
pub fn measure_loads(
    tech: &Tech,
    pdk_root: &Path,
    corner: &Corner,
    classes: &BTreeSet<DeviceClass>,
    dir: &Path,
) -> Result<Loads, ToolError> {
    measure_loads_with(tech, pdk_root, corner, classes, dir, Limits::DECK)
}

/// [`measure_loads`] with explicit simulator resource limits and compute scheduling policy.
pub fn measure_loads_with(
    tech: &Tech,
    pdk_root: &Path,
    corner: &Corner,
    classes: &BTreeSet<DeviceClass>,
    dir: &Path,
    limits: Limits,
) -> Result<Loads, ToolError> {
    let tool = tech.simulation.tool.as_str();
    let bad = |message: String| ToolError::Io {
        tool: tool.to_string(),
        source: std::io::Error::other(message),
    };
    fs::create_dir_all(dir).map_err(io)?;
    let vdd = corner.vdd;
    let mut s = String::new();
    writeln!(
        s,
        "* gate and off-state capacitance per transistor size, corner {}",
        corner.name
    )
    .unwrap();
    s.push_str(&tech.models.deck_lines(pdk_root, &corner.mos_section));
    let native = simulator::is_native(tech);
    if native {
        writeln!(s, ".temp {}", corner.temp_c).unwrap();
    } else {
        writeln!(
            s,
            ".option temp={} tnom=27 reltol=1e-4 abstol=1e-15 chgtol=1e-19 method=trap",
            corner.temp_c
        )
        .unwrap();
    }
    writeln!(s, "vhi hi 0 {vdd}").unwrap();
    let mut measures = Vec::new();
    // One channel terminal of a switched-off device, swung from its own rail to the
    // opposite one; the other terminals stay on its own rail.
    let mut channel = |s: &mut String, key: &str, class: &DeviceClass, junction: &str| {
        let pull_up = is_pull_up_model(&class.model, &tech.extract.pull_up_model);
        let (own, own_v, opp_v) = if pull_up {
            ("hi", vdd, 0.0)
        } else {
            ("0", 0.0, vdd)
        };
        writeln!(
            s,
            "vd{key} d{key} 0 pwl(0 {own_v} 100p {own_v} 300p {opp_v} 600p {opp_v})"
        )
        .unwrap();
        writeln!(
            s,
            "x{key} d{key} {own} {own} {own} {} w={} l={} {junction}",
            class.model, class.w, class.l
        )
        .unwrap();
        measures.push((key.to_string(), format!("i(vd{key})")));
    };
    let mut gate_measures = Vec::new();
    let mut models: Vec<&DeviceClass> = Vec::new();
    for (i, class) in classes.iter().enumerate() {
        let pull_up = is_pull_up_model(&class.model, &tech.extract.pull_up_model);
        // Own rail, opposite rail, and the gate levels that switch the device off and on.
        let (own, opp, off, on) = if pull_up {
            ("hi", "0", vdd, 0.0)
        } else {
            ("0", "hi", 0.0, vdd)
        };
        for (kind, d, src) in [("on", own, own), ("half", opp, own), ("off", opp, opp)] {
            let k = format!("{i}_{kind}");
            writeln!(
                s,
                "vg{k} g{k} 0 pwl(0 {off} 100p {off} 300p {on} 600p {on})"
            )
            .unwrap();
            writeln!(
                s,
                "x{k} {d} g{k} {src} {own} {} w={} l={} {NO_JUNCTION}",
                class.model, class.w, class.l
            )
            .unwrap();
            gate_measures.push((k.clone(), format!("i(vg{k})")));
        }
        channel(&mut s, &format!("{i}_chan"), class, NO_JUNCTION);
        if !models.iter().any(|m| m.model == class.model) {
            models.push(class);
        }
    }
    // The junction of each device type: the same terminal with a known area, and with a
    // known perimeter.
    for (m, class) in models.iter().enumerate() {
        channel(
            &mut s,
            &format!("j{m}_area"),
            class,
            &format!("as=1e-18 ad={TEST_AREA:e} ps=1e-9 pd=1e-9"),
        );
        channel(
            &mut s,
            &format!("j{m}_perimeter"),
            class,
            &format!("as=1e-18 ad=1e-18 ps=1e-9 pd={TEST_PERIMETER:e}"),
        );
        channel(&mut s, &format!("j{m}_none"), class, NO_JUNCTION);
    }
    measures.extend(gate_measures);
    let log = dir.join("loads.log");
    let mut charge: BTreeMap<String, f64> = BTreeMap::new();
    if native {
        writeln!(s, ".tran 1p 600p\n.end").unwrap();
        fs::write(dir.join("loads.spice"), s).map_err(io)?;
        let (waves, _) = simulator::transient(
            tech,
            pdk_root,
            dir,
            "loads.spice",
            "loads.raw",
            &log,
            limits,
        )?;
        if waves.end() < 550e-12 {
            return Err(bad("capacitance measurement ended early".into()));
        }
        for (key, current) in &measures {
            let var = waves
                .index(current)
                .ok_or_else(|| bad(format!("missing current {current}")))?;
            charge.insert(key.clone(), waves.integral(var, 50e-12, 550e-12).abs());
        }
    } else {
        writeln!(s, ".control").unwrap();
        for osdi in crate::simulator::stage_osdi(tech, pdk_root, dir)? {
            writeln!(s, "pre_osdi {osdi}").unwrap();
        }
        writeln!(s, "tran 1p 600p").unwrap();
        for (key, current) in &measures {
            writeln!(s, "meas tran q{key} integ {current} from=50p to=550p").unwrap();
        }
        writeln!(s, "quit\n.endc\n.end").unwrap();
        fs::write(dir.join("loads.spice"), s).map_err(io)?;
        tools::run(
            tool,
            &["-n".into(), "-b".into(), "loads.spice".into()],
            dir,
            &log,
            limits,
        )?;
        let text = fs::read_to_string(&log).map_err(io)?;
        for line in text.lines() {
            let mut parts = line.split_whitespace();
            if let (Some(name), Some("="), Some(value)) = (parts.next(), parts.next(), parts.next())
            {
                if let (Some(key), Ok(q)) = (name.strip_prefix('q'), value.parse::<f64>()) {
                    charge.insert(key.to_string(), q.abs());
                }
            }
        }
    }
    let q = |key: String| {
        charge
            .get(&key)
            .copied()
            .filter(|q| q.is_finite() && *q > 0.0)
            .ok_or_else(|| bad(format!("no charge q{key}; see {}", log.display())))
    };
    let mut out = Loads::default();
    for (i, class) in classes.iter().enumerate() {
        let (on, half, off, chan) = (
            q(format!("{i}_on"))?,
            q(format!("{i}_half"))?,
            q(format!("{i}_off"))?,
            q(format!("{i}_chan"))?,
        );
        out.sizes.insert(
            class.clone(),
            Load {
                gate_on: on / vdd,
                gate_pass: 0.5 * (half + off) / vdd,
                channel_off: chan / vdd,
            },
        );
    }
    for (m, class) in models.iter().enumerate() {
        let none = q(format!("j{m}_none"))?;
        let (area, perimeter) = (q(format!("j{m}_area"))?, q(format!("j{m}_perimeter"))?);
        if area <= none || perimeter <= none {
            return Err(bad(format!(
                "the junction of {} adds no charge; see {}",
                class.model,
                log.display()
            )));
        }
        out.junctions.insert(
            class.model.clone(),
            Junction {
                per_area: (area - none) / vdd / TEST_AREA,
                per_perimeter: (perimeter - none) / vdd / TEST_PERIMETER,
            },
        );
    }
    Ok(out)
}

/// Union-find over node indices.
struct Groups(Vec<u32>);

impl Groups {
    fn find(&mut self, mut x: u32) -> u32 {
        while self.0[x as usize] != x {
            let up = self.0[self.0[x as usize] as usize];
            self.0[x as usize] = up;
            x = up;
        }
        x
    }

    fn join(&mut self, a: u32, b: u32) {
        let (ra, rb) = (self.find(a), self.find(b));
        if ra != rb {
            self.0[ra.max(rb) as usize] = ra.min(rb);
        }
    }
}

/// The reduced netlist of `post` and what was done to it. `power` and `ground` are the
/// names of the supply pins in the layout.
pub fn reduce(
    post: &PostLayout,
    power: &str,
    ground: &str,
    pull_up_model: &str,
    reduction: &Reduction,
    loads: &Loads,
) -> Result<(PostLayout, Summary), String> {
    reduce_with_observed(post, power, ground, pull_up_model, reduction, loads, &[])
}

/// Also preserves the drivers of internal nets measured by the testbench.
pub(crate) fn reduce_with_observed(
    post: &PostLayout,
    power: &str,
    ground: &str,
    pull_up_model: &str,
    reduction: &Reduction,
    loads: &Loads,
    observe: &[String],
) -> Result<(PostLayout, Summary), String> {
    let vdd = post
        .node(power)
        .ok_or_else(|| format!("no pin {power}"))?
        .to_string();
    let vss = post
        .node(ground)
        .ok_or_else(|| format!("no pin {ground}"))?
        .to_string();
    // ---- nodes --------------------------------------------------------------------------
    let mut index: BTreeMap<&str, u32> = BTreeMap::new();
    let mut names: Vec<&str> = Vec::new();
    let lines: Vec<Vec<&str>> = post
        .lines
        .iter()
        .map(|l| l.split_whitespace().collect())
        .collect();
    let pin_nodes = post.pins.iter().map(|(_, node)| node.as_str());
    let line_nodes = lines.iter().flat_map(|tokens| {
        let count = if is_device(tokens) { 4 } else { 2 };
        tokens.iter().skip(1).take(count).copied()
    });
    for name in pin_nodes.chain(line_nodes) {
        if !index.contains_key(name) {
            index.insert(name, names.len() as u32);
            names.push(name);
        }
    }
    let n = names.len();
    let (vdd_id, vss_id) = (index[vdd.as_str()], index[vss.as_str()]);
    // ---- ties, spread through resistors ---------------------------------------------------
    let mut resistive = Groups((0..n as u32).collect());
    for tokens in &lines {
        if tokens[0].starts_with(['R', 'r']) {
            resistive.join(index[tokens[1]], index[tokens[2]]);
        }
    }
    // level[group root] = tied level.
    let mut level: BTreeMap<u32, bool> = BTreeMap::new();
    let mut tie = |node: u32, high: bool, what: &str, groups: &mut Groups| -> Result<(), String> {
        let root = groups.find(node);
        match level.insert(root, high) {
            Some(old) if old != high => Err(format!("{what} is tied to both supplies")),
            _ => Ok(()),
        }
    };
    tie(vdd_id, true, power, &mut resistive)?;
    tie(vss_id, false, ground, &mut resistive)?;
    for (net, high) in &reduction.ties {
        let node = post
            .internal(net)
            .ok_or_else(|| format!("tied net {net} is not a node of the netlist"))?;
        tie(index[node], *high, net, &mut resistive)?;
    }
    // rail[node] = Some(level) for every node of a tied group.
    let rail: Vec<Option<bool>> = (0..n as u32)
        .map(|x| level.get(&resistive.find(x)).copied())
        .collect();
    let mut summary = Summary {
        tied_nodes: rail.iter().filter(|r| r.is_some()).count() - 2,
        ..Summary::default()
    };
    // ---- transistors: off ones leave their channel capacitance ----------------------------
    struct Device {
        line: usize,
        nodes: [u32; 4],
        pull_up: bool,
        off: bool,
    }
    let mut devices: Vec<Device> = Vec::new();
    for (i, tokens) in lines.iter().enumerate() {
        if !is_device(tokens) {
            continue;
        }
        let nodes = [
            index[tokens[1]],
            index[tokens[2]],
            index[tokens[3]],
            index[tokens[4]],
        ];
        let pull_up = is_pull_up_model(tokens[5], pull_up_model);
        // Off: the gate is tied to the device's own rail.
        let off = rail[nodes[1] as usize] == Some(pull_up);
        devices.push(Device {
            line: i,
            nodes,
            pull_up,
            off,
        });
    }
    summary.devices_in = devices.len();
    let class_at = |tokens: &[&str]| -> Result<DeviceClass, String> {
        class_of(tokens).ok_or_else(|| format!("no size: {}", tokens.join(" ")))
    };
    let unmeasured = |class: &DeviceClass| {
        format!(
            "no measured load for {} w={} l={}",
            class.model, class.w, class.l
        )
    };
    let load_of = |tokens: &[&str]| -> Result<Load, String> {
        let class = class_at(tokens)?;
        loads
            .sizes
            .get(&class)
            .copied()
            .ok_or_else(|| unmeasured(&class))
    };
    // ---- channel-connected components -------------------------------------------------------
    let mut channel = Groups((0..n as u32).collect());
    for d in devices.iter().filter(|d| !d.off) {
        let (a, b) = (d.nodes[0], d.nodes[2]);
        if rail[a as usize].is_none() && rail[b as usize].is_none() {
            channel.join(a, b);
        }
    }
    for tokens in &lines {
        if tokens[0].starts_with(['R', 'r']) {
            let (a, b) = (index[tokens[1]], index[tokens[2]]);
            if rail[a as usize].is_none() && rail[b as usize].is_none() {
                channel.join(a, b);
            }
        }
    }
    // Gate nodes of the transistors of each component.
    let mut gates_of: BTreeMap<u32, BTreeSet<u32>> = BTreeMap::new();
    for d in devices.iter().filter(|d| !d.off) {
        let gate = d.nodes[1];
        if rail[gate as usize].is_some() {
            continue;
        }
        for terminal in [d.nodes[0], d.nodes[2]] {
            if rail[terminal as usize].is_none() {
                let component = channel.find(terminal);
                gates_of.entry(component).or_default().insert(gate);
            }
        }
    }
    let mut kept: BTreeSet<u32> = BTreeSet::new();
    let mut stack: Vec<u32> = Vec::new();
    let pins = reduction.keep_pins.iter().map(|pin| (pin, post.node(pin)));
    let probes = observe.iter().map(|net| (net, post.internal(net)));
    for (name, node) in pins.chain(probes) {
        let node = node
            .and_then(|node| index.get(node).copied())
            .ok_or_else(|| format!("kept pin or probe {name} has no node in the netlist"))?;
        if rail[node as usize].is_none() {
            stack.push(channel.find(node));
        }
    }
    while let Some(component) = stack.pop() {
        if !kept.insert(component) {
            continue;
        }
        if let Some(gates) = gates_of.get(&component) {
            for gate in gates {
                let next = channel.find(*gate);
                if !kept.contains(&next) {
                    stack.push(next);
                }
            }
        }
    }
    let is_kept = |node: u32, channel: &mut Groups| -> bool {
        rail[node as usize].is_none() && kept.contains(&channel.find(node))
    };
    // ---- the reduced netlist ------------------------------------------------------------------
    let node_name = |node: u32| -> &str {
        match rail[node as usize] {
            Some(true) => vdd.as_str(),
            Some(false) => vss.as_str(),
            None => names[node as usize],
        }
    };
    let mut out_lines: Vec<String> = Vec::new();
    // Capacitance added to kept nodes, to ground.
    let mut extra: BTreeMap<u32, f64> = BTreeMap::new();
    let mut touched: BTreeSet<u32> = BTreeSet::new();
    for d in &devices {
        let tokens = &lines[d.line];
        let (drain, gate, source) = (d.nodes[0], d.nodes[1], d.nodes[2]);
        if d.off {
            summary.tied_off += 1;
            let class = class_at(tokens)?;
            for (terminal, (area, perimeter)) in
                [drain, source].into_iter().zip(junctions_of(tokens))
            {
                if is_kept(terminal, &mut channel) {
                    let c = loads
                        .off_terminal(&class, area, perimeter)
                        .ok_or_else(|| unmeasured(&class))?;
                    *extra.entry(terminal).or_insert(0.0) += c;
                    summary.off_load_f += c;
                }
            }
            continue;
        }
        if is_kept(drain, &mut channel) || is_kept(source, &mut channel) {
            let mut line = String::from(tokens[0]);
            for node in d.nodes {
                line.push(' ');
                line.push_str(node_name(node));
                touched.insert(node);
            }
            for rest in &tokens[5..] {
                line.push(' ');
                line.push_str(rest);
            }
            out_lines.push(line);
            summary.devices_out += 1;
        } else if is_kept(gate, &mut channel) {
            // On its own rail on one side: a logic transistor. Otherwise a pass transistor.
            let own = Some(d.pull_up);
            let on_rail = rail[drain as usize] == own || rail[source as usize] == own;
            let load = load_of(tokens)?;
            let c = if on_rail {
                load.gate_on
            } else {
                load.gate_pass
            };
            *extra.entry(gate).or_insert(0.0) += c;
            summary.gate_loads += 1;
            summary.gate_load_f += c;
        }
    }
    let (mut capacitors, mut capacitance_f, mut resistors) = (0usize, 0.0f64, 0usize);
    // Capacitors between the same two nodes are merged.
    let mut merged: BTreeMap<(u32, u32), f64> = BTreeMap::new();
    for tokens in &lines {
        let first = tokens[0].chars().next().unwrap_or(' ');
        if first.eq_ignore_ascii_case(&'C') {
            let (a, b) = (index[tokens[1]], index[tokens[2]]);
            let value = crate::extract::spice_number(tokens[3])
                .ok_or_else(|| format!("value not understood: {}", tokens.join(" ")))?;
            let (ka, kb) = (is_kept(a, &mut channel), is_kept(b, &mut channel));
            // A tied or removed end is a quiet node: the kept end sees the capacitor to
            // ground.
            match (ka, kb) {
                (true, true) => {
                    *merged.entry((a.min(b), a.max(b))).or_insert(0.0) += value;
                    summary.capacitors_kept += 1;
                }
                (true, false) | (false, true) => {
                    let node = if ka { a } else { b };
                    *extra.entry(node).or_insert(0.0) += value;
                    summary.capacitors_grounded += 1;
                }
                (false, false) => {}
            }
        } else if first.eq_ignore_ascii_case(&'R') {
            let (a, b) = (index[tokens[1]], index[tokens[2]]);
            if is_kept(a, &mut channel) && is_kept(b, &mut channel) {
                out_lines.push(format!(
                    "{} {} {} {}",
                    tokens[0], names[a as usize], names[b as usize], tokens[3]
                ));
                resistors += 1;
                touched.insert(a);
                touched.insert(b);
            }
        }
    }
    for (k, ((a, b), value)) in merged.iter().enumerate() {
        out_lines.push(format!(
            "C{k} {} {} {value:.6e}",
            names[*a as usize], names[*b as usize]
        ));
        capacitors += 1;
        capacitance_f += value;
    }
    for (k, (node, value)) in extra.iter().enumerate() {
        out_lines.push(format!("CL{k} {} {vss} {value:.6e}", names[*node as usize]));
        capacitors += 1;
        capacitance_f += value;
        touched.insert(*node);
    }
    // A pin that nothing kept touches would float: a megohm to ground gives it a level.
    for (k, (pin, node)) in post.pins.iter().enumerate() {
        let node = index[node.as_str()];
        if rail[node as usize].is_none() && !touched.contains(&node) {
            out_lines.push(format!("RP{k} {} {vss} 1e6", names[node as usize]));
            summary.removed_pins.push(pin.clone());
        }
    }
    // The names a caller may ask for: kept nodes under their own name, tied ones as rails.
    let mut nodes = BTreeMap::new();
    for (original, renamed) in &post.nodes {
        let Some(&node) = index.get(renamed.as_str()) else {
            continue;
        };
        if rail[node as usize].is_some() || touched.contains(&node) {
            nodes.insert(original.clone(), node_name(node).to_string());
        }
    }
    Ok((
        PostLayout {
            name: post.name.clone(),
            pins: post.pins.clone(),
            lines: out_lines,
            devices: summary.devices_out,
            capacitors,
            capacitance_f,
            resistors,
            nodes,
        },
        summary,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn loads(classes: &BTreeSet<DeviceClass>) -> Loads {
        let mut out = Loads::default();
        for c in classes {
            out.sizes.insert(
                c.clone(),
                Load {
                    gate_on: 2e-15,
                    gate_pass: 1e-15,
                    channel_off: 0.2e-15,
                },
            );
            // 0.1 fF per square micrometre and 0.1 fF per micrometre.
            out.junctions.insert(
                c.model.clone(),
                Junction {
                    per_area: 1e-4,
                    per_perimeter: 1e-10,
                },
            );
        }
        out
    }

    /// Two inverter chains from IN: one to OUT1, one to OUT2; a pass transistor from `mid1`
    /// to a storage node behind a word line; a resistor splits the word line.
    const NETLIST: &str = "\
X0 mid1 IN VSS VSS nmos w=1u l=0.13u
X1 mid1 IN VDD VDD pmos w=2u l=0.13u
X2 OUT1 mid1 VSS VSS nmos w=1u l=0.13u
X3 OUT1 mid1 VDD VDD pmos w=2u l=0.13u
X4 mid2 IN VSS VSS nmos w=1u l=0.13u
X5 mid2 IN VDD VDD pmos w=2u l=0.13u
X6 OUT2 mid2 VSS VSS nmos w=1u l=0.13u
X7 OUT2 mid2 VDD VDD pmos w=2u l=0.13u
X8 mid1 wl.b store VSS nmos ad=1p pd=2u as=9p ps=9u w=0.3u l=0.13u
X9 store keep VSS VSS nmos w=0.3u l=0.13u
R0 wl.a wl.b 0.264
C0 mid1 mid2 1f
C1 mid1 OUT1 2f
C2 store VSS 3f
C3 mid2 VSS 4f
";

    fn post() -> PostLayout {
        let ports: Vec<String> = ["VDD", "VSS", "IN", "OUT1", "OUT2"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        PostLayout::parse(NETLIST, "t", &ports).unwrap()
    }

    #[test]
    fn the_cone_of_a_pin_is_kept_and_the_rest_becomes_load() {
        let p = post();
        let classes = device_classes(&p);
        assert_eq!(classes.len(), 3);
        let reduction = Reduction {
            keep_pins: vec!["OUT1".into()],
            ties: vec![("wl.a".into(), false)],
            description: String::new(),
        };
        let (r, s) = reduce(&p, "VDD", "VSS", "pmos", &reduction, &loads(&classes)).unwrap();
        // The chain to OUT1 stays: four transistors. The chain to OUT2 goes; the two
        // transistors of its first stage have their gates on IN, which drives kept
        // transistors, and leave their gate capacitance there. The pass transistor is off
        // (its word line is tied low through the resistor) and leaves the capacitance of
        // its drain on mid1: 0.2 fF without junction, 0.1 fF for 1 um2 and 0.2 fF for
        // 2 um. The cell behind it goes.
        assert_eq!((s.devices_in, s.devices_out, s.tied_off), (10, 4, 1));
        assert_eq!(s.tied_nodes, 2);
        assert_eq!(s.gate_loads, 2);
        assert!((s.gate_load_f - 4e-15).abs() < 1e-21);
        assert!((s.off_load_f - 0.5e-15).abs() < 1e-21);
        let text = r.to_spice();
        assert!(text.contains("X0 mid1 in vss vss nmos"), "{text}");
        assert!(!text.contains("mid2") && !text.contains("store"), "{text}");
        // C0 (to the removed mid2) and the off transistor are capacitance to ground on
        // mid1; C1 stays between two kept nodes.
        assert_eq!((s.capacitors_kept, s.capacitors_grounded), (1, 1));
        assert!(text.contains(" in vss 4.000000e-15"), "{text}");
        assert!(text.contains(" mid1 vss 1.500000e-15"), "{text}");
        assert!(text.contains(" out1 mid1 2.000000e-15"), "{text}");
        // OUT2 is a pin of nothing now.
        assert_eq!(s.removed_pins, ["OUT2"]);
        assert!(text.contains(" out2 vss 1e6"), "{text}");
        assert_eq!(r.internal("mid1"), Some("mid1"));
        assert_eq!(r.internal("wl.a"), Some("vss"));
        assert_eq!(r.internal("mid2"), None);

        let (r, s) = reduce_with_observed(
            &p,
            "VDD",
            "VSS",
            "pmos",
            &reduction,
            &loads(&classes),
            &["mid2".into()],
        )
        .unwrap();
        assert_eq!(s.devices_out, 6);
        assert_eq!(r.internal("mid2"), Some("mid2"));
    }

    #[test]
    fn a_removed_gate_on_a_kept_node_is_a_capacitor() {
        // Keep OUT1 and tie nothing: the pass transistor stays, and with it the node
        // behind it and the transistor there (X0-X3, X8, X9). The first stage of the other
        // chain is two gates on IN.
        let p = post();
        let classes = device_classes(&p);
        let reduction = Reduction {
            keep_pins: vec!["OUT1".into()],
            ties: Vec::new(),
            description: String::new(),
        };
        let (_, s) = reduce(&p, "VDD", "VSS", "pmos", &reduction, &loads(&classes)).unwrap();
        assert_eq!((s.devices_out, s.tied_off, s.gate_loads), (6, 0, 2));
        // Keep only OUT2: the first stage of the chain to OUT1 loads IN the same way; the
        // pass transistor and what is behind it are gone without a trace on a kept node.
        let reduction = Reduction {
            keep_pins: vec!["OUT2".into()],
            ..reduction
        };
        let (r, s) = reduce(&p, "VDD", "VSS", "pmos", &reduction, &loads(&classes)).unwrap();
        assert_eq!((s.devices_out, s.gate_loads), (4, 2));
        assert!((s.gate_load_f - 4e-15).abs() < 1e-21);
        let text = r.to_spice();
        assert!(text.contains("mid2") && !text.contains("mid1"), "{text}");
        // C0 went to ground on mid2, next to C3, which was there already.
        assert!(text.contains(" mid2 vss 5.000000e-15"), "{text}");
    }

    #[test]
    fn a_net_tied_both_ways_is_refused() {
        let p = post();
        let classes = device_classes(&p);
        let reduction = Reduction {
            keep_pins: vec!["OUT1".into()],
            ties: vec![("wl.a".into(), false), ("wl.b".into(), true)],
            description: String::new(),
        };
        assert!(reduce(&p, "VDD", "VSS", "pmos", &reduction, &loads(&classes)).is_err());
        let reduction = Reduction {
            keep_pins: vec!["NOPE".into()],
            ties: Vec::new(),
            description: String::new(),
        };
        assert!(reduce(&p, "VDD", "VSS", "pmos", &reduction, &loads(&classes)).is_err());
    }

    #[test]
    fn hvt_pfet_variant_with_grounded_gate_stays_on() {
        // SKY130 standard cells use `sky130_fd_pr__pfet_01v8_hvt` while `pull_up_model`
        // names the bitcell `sky130_fd_pr__pfet_01v8`. A grounded gate turns a PMOS ON,
        // so reduction must keep it rather than pruning it as an off NMOS.
        let flat = "* SKY130 HVT PMOS variant\n\
X0 OUT VGND VPWR VPWR sky130_fd_pr__pfet_01v8_hvt w=1.0u l=0.15u\n\
X1 OUT VPWR VPWR VPWR sky130_fd_pr__pfet_01v8_hvt w=1.0u l=0.15u\n\
X2 OUT VGND VGND VGND sky130_fd_pr__nfet_01v8 w=0.65u l=0.15u\n.end\n";
        let ports: Vec<String> = ["VPWR", "VGND", "OUT"]
            .into_iter()
            .map(String::from)
            .collect();
        let p = PostLayout::parse(flat, "drv", &ports).unwrap();
        let classes = device_classes(&p);
        let reduction = Reduction {
            keep_pins: vec!["OUT".into()],
            ties: Vec::new(),
            description: String::new(),
        };
        let (r, s) = reduce(
            &p,
            "VPWR",
            "VGND",
            "sky130_fd_pr__pfet_01v8",
            &reduction,
            &loads(&classes),
        )
        .unwrap();
        assert_eq!(s.devices_out, 1);
        assert_eq!(s.tied_off, 2);
        let spice = r.to_spice();
        assert!(
            spice.contains("X0 out vgnd vpwr vpwr sky130_fd_pr__pfet_01v8_hvt"),
            "{spice}"
        );
        assert!(
            r.without_drivers("OUT", "sky130_fd_pr__pfet_01v8")
                .is_some()
        );
    }
}
