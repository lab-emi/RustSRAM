// SPDX-License-Identifier: Apache-2.0
//! Transistor-level netlists of a layout, with parasitics, from the PDK's extractor.
//!
//! The extractor is run as a separate program on the GDS. Its flat netlist names nodes
//! after layout labels and coordinates (`R0_DATA[3]`, `a_8792_9054#`, `cell_4.Y`);
//! [`PostLayout::read`] and [`PostLayout::to_spice`] turn it into one subcircuit whose nodes
//! are plain identifiers, so that every simulator command can name them, and whose pins
//! are the labelled ports of the layout.
//!
//! The same procedure extracts the PDK's prebuilt memories for the comparison baseline:
//! the cell is flattened, extracted with node and coupling capacitance and no threshold,
//! and written without merging parallel devices.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use rusteda_compute::device::DeviceChoice;
use rustsram_tech::Tech;

use crate::native::{self, LIMITS, RCX};
use crate::tools::{self, Limits, ToolError};

/// Largest flat netlist that is read (bytes). A netlist is read line by line and kept
/// without its zero-valued capacitors, in about as much memory as half its size on disk;
/// the netlist of the largest reference macro (8192 words of 32 bits) is about 3 GiB.
const MAX_NETLIST_BYTES: u64 = 6 << 30;

/// The files of one extraction.
#[derive(Clone, Debug)]
pub struct Extraction {
    /// Flat netlist as the extractor wrote it.
    pub netlist: PathBuf,
    /// Names of the labelled ports of the layout, in the extractor's order, without
    /// duplicates.
    pub ports: Vec<String>,
    /// Wall-clock seconds.
    pub wall_s: f64,
    /// Log of the run.
    pub log: PathBuf,
}

fn io(source: std::io::Error) -> ToolError {
    ToolError::Io {
        tool: "filesystem".into(),
        source,
    }
}

/// Extracts cell `top` of `gds` into `dir`.
pub fn extract(
    tech: &Tech,
    pdk_root: &Path,
    gds: &Path,
    top: &str,
    dir: &Path,
) -> Result<Extraction, ToolError> {
    extract_with(
        tech,
        pdk_root,
        gds,
        top,
        dir,
        tools::default_threads(),
        DeviceChoice::from_env_or_default(),
    )
}

/// Extracts cell `top` of `gds` into `dir`, propagating `threads` and `device` when using
/// native `rustrcx`.
pub fn extract_with(
    tech: &Tech,
    pdk_root: &Path,
    gds: &Path,
    top: &str,
    dir: &Path,
    threads: u32,
    device: DeviceChoice,
) -> Result<Extraction, ToolError> {
    if tech.extract.tool == RCX {
        let effective_threads = if threads == 0 {
            tools::default_threads()
        } else {
            threads
        };
        return extract_native(tech, gds, top, dir, effective_threads, device, true);
    }
    fs::create_dir_all(dir.join("ext")).map_err(io)?;
    let dir = dir.canonicalize().map_err(io)?;
    let gds = gds.canonicalize().map_err(io)?;
    let out = dir.join(format!("{top}.spice"));
    let ext = dir.join("ext");
    let mut script = String::new();
    writeln!(
        script,
        "crashbackups stop\ndrc off\ngds readonly false\ngds flatglob none"
    )
    .unwrap();
    writeln!(
        script,
        "gds read {}\nload {top}\nselect top cell",
        gds.display()
    )
    .unwrap();
    // One flat cell: every capacitance lands on a node of one netlist.
    writeln!(script, "flatten {top}_flat\nload {top}_flat\ncellname delete {top}\ncellname rename {top}_flat {top}\nload {top}\nselect top cell").unwrap();
    writeln!(
        script,
        "extract path {}\nextract unique notopports\nextract all",
        ext.display()
    )
    .unwrap();
    writeln!(
        script,
        "feedback save {}",
        dir.join("feedback.txt").display()
    )
    .unwrap();
    // The default netlist form keeps the capacitance of every node as extracted; the
    // subcircuit form of this extractor moves substrate capacitance between port nodes.
    writeln!(script, "ext2spice default\next2spice format ngspice\next2spice cthresh 0\next2spice rthresh infinite\next2spice merge none").unwrap();
    for setting in &tech.extract.ext2spice {
        writeln!(script, "ext2spice {setting}").unwrap();
    }
    writeln!(
        script,
        "ext2spice -p {} -o {}",
        ext.display(),
        out.display()
    )
    .unwrap();
    writeln!(script, "puts \"EXTRACT_DONE\"\nquit -noprompt").unwrap();
    let script_path = dir.join("extract.tcl");
    fs::write(&script_path, script).map_err(io)?;
    let log = dir.join("extract.log");
    let args: Vec<String> = vec![
        "-dnull".into(),
        "-noconsole".into(),
        "-rcfile".into(),
        pdk_root.join(&tech.extract.rcfile).display().to_string(),
        script_path.display().to_string(),
    ];
    let run = tools::run(&tech.extract.tool, &args, &dir, &log, Limits::DECK)?;
    let failed = || ToolError::Failed {
        tool: tech.extract.tool.clone(),
        status: 0,
        log: log.clone(),
    };
    let log_text = fs::read_to_string(&log).map_err(io)?;
    if !log_text.contains("EXTRACT_DONE") || !out.is_file() {
        return Err(failed());
    }
    let ext_text = fs::read_to_string(ext.join(format!("{top}.ext"))).map_err(io)?;
    let mut ports: Vec<String> = Vec::new();
    for line in ext_text.lines() {
        if let Some(rest) = line.strip_prefix("port \"") {
            if let Some((name, _)) = rest.split_once('"') {
                if !ports.iter().any(|p| p == name) {
                    ports.push(name.to_string());
                }
            }
        }
    }
    if ports.is_empty() {
        return Err(failed());
    }
    Ok(Extraction {
        netlist: out,
        ports,
        wall_s: run.wall_s,
        log,
    })
}

#[derive(serde::Deserialize)]
struct RcxReport {
    schema: String,
    status: String,
    cell: String,
}

fn rustrcx_extract_args(
    gds: &Path,
    pdk: &str,
    top: &str,
    threads: u32,
    device: DeviceChoice,
    capacitance: bool,
    netlist: &Path,
) -> Vec<String> {
    let effective_threads = if threads == 0 {
        tools::default_threads()
    } else {
        threads
    };
    vec![
        "extract-gds".into(),
        native::path(gds),
        "--pdk".into(),
        pdk.into(),
        "--cell".into(),
        top.into(),
        "--threads".into(),
        effective_threads.to_string(),
        "--device".into(),
        device.name().into(),
        "--hierarchical".into(),
        "--port-labels".into(),
        "top".into(),
        "--mode".into(),
        if capacitance { "cc" } else { "devices" }.into(),
        "--out-spice".into(),
        native::path(netlist),
        "--json".into(),
    ]
}

/// Extracts hierarchical SPICE from artwork. LVS uses the device topology without
/// parasitic elements. Simulation keeps the capacitance of the same layout.
pub(crate) fn extract_native(
    tech: &Tech,
    gds: &Path,
    top: &str,
    dir: &Path,
    threads: u32,
    device: DeviceChoice,
    capacitance: bool,
) -> Result<Extraction, ToolError> {
    let error = |message| native::tool_error(RCX, message);
    fs::create_dir_all(dir).map_err(io)?;
    let dir = dir.canonicalize().map_err(io)?;
    let gds = gds.canonicalize().map_err(io)?;
    native::check_size(&gds, LIMITS.input_bytes).map_err(error)?;
    let netlist = dir.join("layout.spice");
    let log = dir.join("extract.log");
    let report = dir.join("extract.json");
    let pdk = native::pdk(tech).map_err(error)?;
    let effective_threads = if threads == 0 {
        tools::default_threads()
    } else {
        threads
    };
    let args = rustrcx_extract_args(
        &gds,
        pdk,
        top,
        effective_threads,
        device,
        capacitance,
        &netlist,
    );
    let limits = Limits::DECK.with_compute(device, Some(effective_threads));
    let run = tools::run_with_stdout(RCX, &args, &dir, &report, &log, limits)?;
    let report: RcxReport = native::read_report(&report).map_err(error)?;
    if report.schema != "rustrcx.extract.v1" || report.status != "ok" || report.cell != top {
        return Err(error(format!("invalid extraction report for {top}")));
    }
    let ports = if capacitance {
        hierarchical_ports(&netlist, top).map_err(|e| error(e.to_string()))?
    } else {
        Vec::new()
    };
    Ok(Extraction {
        netlist,
        ports,
        wall_s: run.wall_s,
        log,
    })
}

fn hierarchical_ports(path: &Path, top: &str) -> Result<Vec<String>, NetlistError> {
    use std::io::BufRead as _;
    native::check_size(path, LIMITS.input_bytes).map_err(NetlistError)?;
    let fail = |e| NetlistError(format!("{}: {e}", path.display()));
    let file = fs::File::open(path).map_err(fail)?;
    for line in std::io::BufReader::new(file).lines() {
        let line = line.map_err(fail)?;
        let mut words = line.split_whitespace();
        if words
            .next()
            .is_some_and(|s| s.eq_ignore_ascii_case(".subckt"))
            && words.next().is_some_and(|s| s.eq_ignore_ascii_case(top))
        {
            return Ok(words.map(String::from).collect());
        }
    }
    Err(NetlistError(format!(
        "no .subckt {top} in {}",
        path.display()
    )))
}

/// A template from the SPICE emitted by RustRCX.
struct Template<'a> {
    ports: Vec<&'a str>,
    cards: Vec<&'a str>,
}

fn templates(text: &str) -> Result<BTreeMap<&str, Template<'_>>, NetlistError> {
    let mut out = BTreeMap::new();
    let mut current: Option<(&str, Template<'_>)> = None;
    for line in text.lines().map(str::trim) {
        let mut words = line.split_whitespace();
        match words.next() {
            None => (),
            Some(word) if word.starts_with('*') => (),
            Some(".subckt") if current.is_none() => {
                let name = words
                    .next()
                    .ok_or_else(|| NetlistError("missing .subckt name".into()))?;
                let ports = words.collect();
                current = Some((
                    name,
                    Template {
                        ports,
                        cards: Vec::new(),
                    },
                ));
            }
            Some(".ends") => {
                let (name, template) = current
                    .take()
                    .ok_or_else(|| NetlistError("orphan .ends".into()))?;
                if out.insert(name, template).is_some() {
                    return Err(NetlistError(format!("duplicate .subckt {name}")));
                }
            }
            Some(".end") if current.is_none() => (),
            Some(_) => match current.as_mut() {
                Some((_, template)) if !line.starts_with(['.', '+']) => template.cards.push(line),
                _ => return Err(NetlistError(format!("unsupported RustRCX card: {line}"))),
            },
        }
    }
    if current.is_some() {
        return Err(NetlistError("unterminated RustRCX subcircuit".into()));
    }
    Ok(out)
}

struct Flatten<'a> {
    templates: BTreeMap<&'a str, Template<'a>>,
    lines: Vec<String>,
    visited: usize,
    bytes: usize,
}

impl Flatten<'_> {
    fn expand(
        &mut self,
        name: &str,
        pins: &BTreeMap<&str, String>,
        instance: usize,
        depth: usize,
    ) -> Result<(), NetlistError> {
        if depth > LIMITS.hierarchy_depth {
            return Err(NetlistError("RustRCX hierarchy depth limit reached".into()));
        }
        let template = self
            .templates
            .get(name)
            .ok_or_else(|| NetlistError(format!("no extracted .subckt {name}")))?;
        let node = |n: &str| {
            if n == "0" || instance == 0 {
                n.to_string()
            } else {
                pins.get(n)
                    .cloned()
                    .unwrap_or_else(|| format!("@{instance}/{n}"))
            }
        };
        // Cards are borrowed from the input text so recursive calls can update the output.
        for i in 0..template.cards.len() {
            let card = self.templates[name].cards[i];
            self.visited += 1;
            if self.visited > LIMITS.spice_cards {
                return Err(NetlistError("RustRCX expanded card limit reached".into()));
            }
            let tokens: Vec<&str> = card.split_whitespace().collect();
            let kind = tokens[0].as_bytes()[0].to_ascii_uppercase();
            let model_at = tokens
                .iter()
                .position(|t| t.contains('='))
                .unwrap_or(tokens.len())
                - 1;
            let node_end = match kind {
                b'C' | b'R' if tokens.len() == 4 => 3,
                b'X' | b'M' if model_at >= 2 => model_at,
                _ => return Err(NetlistError(format!("unsupported RustRCX element: {card}"))),
            };
            if kind == b'X'
                && let Some(child) = self.templates.get(tokens[model_at])
            {
                if model_at - 1 != child.ports.len() {
                    return Err(NetlistError(format!("wrong port count of {card}")));
                }
                let pins = child
                    .ports
                    .iter()
                    .zip(&tokens[1..model_at])
                    .map(|(&port, net)| (port, node(net)))
                    .collect();
                self.expand(tokens[model_at], &pins, self.visited, depth + 1)?;
                continue;
            }
            let mut line = format!("{}{}", kind as char, self.visited);
            for name in &tokens[1..node_end] {
                write!(line, " {}", node(name)).unwrap();
            }
            let model = tokens[node_end];
            write!(line, " {model}").unwrap();
            for param in &tokens[node_end + 1..] {
                // RustRCX uses common MOS finger and multiplier parameters. The SG13G2
                // compact model wrappers call fingers ng, and SKY130 calls multiplier mult.
                if matches!(model, "sg13_lv_nmos" | "sg13_lv_pmos")
                    && let Some(nf) = param.strip_prefix("nf=")
                {
                    write!(line, " ng={nf}").unwrap();
                } else if model.starts_with("sky130_fd_pr__")
                    && let Some(m) = param.strip_prefix("m=")
                {
                    write!(line, " mult={m}").unwrap();
                } else {
                    write!(line, " {param}").unwrap();
                }
            }
            self.bytes += line.len() + 1;
            if self.bytes > LIMITS.spice_expanded_mib << 20 {
                return Err(NetlistError("RustRCX expanded byte limit reached".into()));
            }
            self.lines.push(line);
        }
        Ok(())
    }
}

/// A flat extracted netlist as one subcircuit.
#[derive(Clone, Debug)]
pub struct PostLayout {
    /// Name of the subcircuit.
    pub name: String,
    /// Pins in subcircuit order as `(port name in the layout, node name in the netlist)`.
    pub pins: Vec<(String, String)>,
    /// Element lines of the body, nodes renamed.
    pub lines: Vec<String>,
    /// Transistors and other devices.
    pub devices: usize,
    /// Capacitors.
    pub capacitors: usize,
    /// Sum of all capacitors in farads.
    pub capacitance_f: f64,
    /// Resistors: the marker resistors a layout carries on purpose (the segments of the
    /// bitlines and word lines of a bitcell kit). The extraction adds no wire resistance.
    pub resistors: usize,
    /// Node name in the netlist by node name in the extractor's output.
    pub nodes: BTreeMap<String, String>,
}

/// Why an extracted netlist could not be used.
#[derive(Debug, thiserror::Error)]
#[error("extracted netlist: {0}")]
pub struct NetlistError(pub String);

/// A SPICE number with an optional unit suffix (`1.5f`, `3meg`), or `None`.
pub fn spice_number(text: &str) -> Option<f64> {
    let t = text.trim();
    if !t.starts_with(|c: char| c.is_ascii_digit() || matches!(c, '.' | '-' | '+')) {
        return None;
    }
    // The longest prefix that is a number; the rest is the unit suffix.
    let end = (1..=t.len())
        .rev()
        .find(|&i| t.is_char_boundary(i) && t[..i].parse::<f64>().is_ok())?;
    let value: f64 = t[..end].parse().ok()?;
    let scale = match t[end..].to_ascii_lowercase().as_str() {
        "" => 1.0,
        "a" => 1e-18,
        "f" => 1e-15,
        "p" => 1e-12,
        "n" => 1e-9,
        "u" => 1e-6,
        "m" => 1e-3,
        "k" => 1e3,
        "meg" => 1e6,
        _ => return None,
    };
    Some(value * scale)
}

/// What a flat netlist holds, counted without keeping it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Counts {
    /// Transistors and other devices.
    pub devices: usize,
    /// Capacitors with a value above zero.
    pub capacitors: usize,
    /// Sum of all capacitors in farads.
    pub capacitance_f: f64,
    /// Resistors.
    pub resistors: usize,
}

impl Counts {
    /// Whether two netlists hold the same circuit as far as counting can tell: the same
    /// numbers of elements, and the same total capacitance to one part in a billion.
    pub fn same_as(&self, other: &Counts) -> bool {
        (self.devices, self.capacitors, self.resistors)
            == (other.devices, other.capacitors, other.resistors)
            && (self.capacitance_f - other.capacitance_f).abs() <= 1e-9 * self.capacitance_f.abs()
    }
}

impl std::fmt::Display for Counts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} devices, {} capacitors ({:.4} fF), {} resistors",
            self.devices,
            self.capacitors,
            self.capacitance_f * 1e15,
            self.resistors
        )
    }
}

/// Counts the elements of the extractor's flat netlist at `path`, one line at a time: a
/// netlist of any size is counted in constant memory.
pub fn count(path: &Path) -> Result<Counts, NetlistError> {
    use std::io::BufRead as _;
    let file =
        fs::File::open(path).map_err(|e| NetlistError(format!("{}: {e}", path.display())))?;
    let mut out = Counts {
        devices: 0,
        capacitors: 0,
        capacitance_f: 0.0,
        resistors: 0,
    };
    for line in std::io::BufReader::new(file).lines() {
        let line = line.map_err(|e| NetlistError(format!("{}: {e}", path.display())))?;
        // A continuation line belongs to the card before it, which was counted already.
        let card = line.split(';').next().unwrap_or("").trim();
        let Some(first) = card.chars().next() else {
            continue;
        };
        match first.to_ascii_uppercase() {
            'X' | 'M' => out.devices += 1,
            'R' => out.resistors += 1,
            'C' => {
                let value = card
                    .split_whitespace()
                    .nth(3)
                    .and_then(spice_number)
                    .ok_or_else(|| NetlistError(format!("value not understood: {card}")))?;
                if value != 0.0 {
                    out.capacitors += 1;
                    out.capacitance_f += value;
                }
            }
            '*' | '.' | '+' => {}
            _ => return Err(NetlistError(format!("unsupported element: {card}"))),
        }
    }
    Ok(out)
}

impl PostLayout {
    /// Reads the hierarchical SPICE emitted by RustRCX and expands it for the critical
    /// path and waveform code, which refer to the named nets of the placed macro.
    pub fn read_hierarchical(
        path: &Path,
        name: &str,
        ports: &[String],
    ) -> Result<Self, NetlistError> {
        native::check_size(path, LIMITS.input_bytes).map_err(NetlistError)?;
        let text = fs::read_to_string(path)
            .map_err(|e| NetlistError(format!("{}: {e}", path.display())))?;
        let mut flat = Flatten {
            templates: templates(&text)?,
            lines: Vec::new(),
            visited: 0,
            bytes: 0,
        };
        flat.expand(name, &BTreeMap::new(), 0, 0)?;
        Self::from_lines(flat.lines.into_iter().map(Ok), name, ports)
    }
    /// What the netlist holds.
    pub fn counts(&self) -> Counts {
        Counts {
            devices: self.devices,
            capacitors: self.capacitors,
            capacitance_f: self.capacitance_f,
            resistors: self.resistors,
        }
    }

    /// Reads the extractor's flat netlist. `ports` are the labelled ports in the pin order
    /// wanted; every one must be a node of the netlist.
    pub fn read(path: &Path, name: &str, ports: &[String]) -> Result<Self, NetlistError> {
        use std::io::BufRead as _;
        let failed = |e: std::io::Error| NetlistError(format!("{}: {e}", path.display()));
        let size = fs::metadata(path).map_err(failed)?.len();
        if size > MAX_NETLIST_BYTES {
            return Err(NetlistError(format!(
                "{} is larger than {MAX_NETLIST_BYTES} bytes",
                path.display()
            )));
        }
        // Line by line: the text of a large netlist is never held as a whole.
        let file = fs::File::open(path).map_err(failed)?;
        let lines = std::io::BufReader::new(file)
            .lines()
            .map(|l| l.map_err(failed));
        Self::from_lines(lines, name, ports)
    }

    /// Parses the text of a flat netlist.
    pub fn parse(text: &str, name: &str, ports: &[String]) -> Result<Self, NetlistError> {
        Self::from_lines(text.lines().map(|l| Ok(l.to_string())), name, ports)
    }

    /// Parses the lines of a flat netlist as they come.
    fn from_lines(
        lines: impl Iterator<Item = Result<String, NetlistError>>,
        name: &str,
        ports: &[String],
    ) -> Result<Self, NetlistError> {
        // A card is a line and the continuation lines after it: the card before the
        // current line is complete when a line arrives that does not continue it.
        let mut pending: Option<String> = None;
        let mut cards = lines.map(Some).chain(std::iter::once(None)).filter_map(
            move |line| -> Option<Result<String, NetlistError>> {
                match line {
                    Some(Err(e)) => Some(Err(e)),
                    Some(Ok(line)) => {
                        let line = line.trim_end();
                        match line.strip_prefix('+') {
                            Some(rest) => match pending.as_mut() {
                                Some(card) => {
                                    card.push(' ');
                                    card.push_str(rest.trim());
                                    None
                                }
                                None => Some(Err(NetlistError(
                                    "continuation line without a card".into(),
                                ))),
                            },
                            None => pending.replace(line.to_string()).map(Ok),
                        }
                    }
                    None => pending.take().map(Ok),
                }
            },
        );
        let mut names: BTreeMap<String, String> = BTreeMap::new();
        let mut used: BTreeMap<String, u32> = BTreeMap::new();
        let mut rename = |names: &mut BTreeMap<String, String>, node: &str| -> String {
            if node == "0" {
                return "0".into();
            }
            if let Some(n) = names.get(node) {
                return n.clone();
            }
            let mut safe: String = node
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || c == '_' {
                        c.to_ascii_lowercase()
                    } else {
                        '_'
                    }
                })
                .collect();
            if safe.is_empty() || safe.starts_with(|c: char| c.is_ascii_digit()) {
                safe.insert(0, 'n');
            }
            let count = used.entry(safe.clone()).or_insert(0);
            *count += 1;
            if *count > 1 {
                safe = format!("{safe}__{}", *count);
                used.insert(safe.clone(), 1);
            }
            names.insert(node.to_string(), safe.clone());
            safe
        };
        // Ports first, so that their names are the plain ones.
        let pins: Vec<(String, String)> = ports
            .iter()
            .map(|p| (p.clone(), rename(&mut names, p)))
            .collect();
        let mut lines = Vec::new();
        let (mut devices, mut capacitors, mut capacitance_f) = (0usize, 0usize, 0.0f64);
        let mut resistors = 0usize;
        // Ports that an element connects to.
        let wanted: std::collections::BTreeSet<&str> = ports.iter().map(String::as_str).collect();
        let mut seen: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        let see = |node: &str, seen: &mut std::collections::BTreeSet<String>| {
            if wanted.contains(node) && !seen.contains(node) {
                seen.insert(node.to_string());
            }
        };
        for card in &mut cards {
            let card = card?;
            // The extractor annotates capacitor lines after a semicolon (`; **FLOATING` on
            // internal nodes, whether or not devices connect to them); a comment is not data.
            let card = if card.starts_with('*') {
                card.as_str()
            } else {
                card.split(';').next().unwrap_or("")
            };
            let card = card.trim();
            let Some(first) = card.chars().next() else {
                continue;
            };
            let tokens: Vec<&str> = card.split_whitespace().collect();
            match first.to_ascii_uppercase() {
                '*' => {}
                '.' => {
                    let word = tokens[0].to_ascii_lowercase();
                    if word != ".end" && word != ".option" {
                        return Err(NetlistError(format!("unsupported card: {card}")));
                    }
                    if word == ".option" && card.to_ascii_lowercase().contains("scale") {
                        return Err(NetlistError(format!(
                            "a scale option changes every dimension: {card}"
                        )));
                    }
                }
                'X' | 'M' => {
                    // Nodes run up to the model name, the last token before the parameters.
                    let params = tokens
                        .iter()
                        .position(|t| t.contains('='))
                        .unwrap_or(tokens.len());
                    if params < 3 {
                        return Err(NetlistError(format!("device without nodes: {card}")));
                    }
                    let mut line = String::from(tokens[0]);
                    for node in &tokens[1..params - 1] {
                        see(node, &mut seen);
                        line.push(' ');
                        line.push_str(&rename(&mut names, node));
                    }
                    for rest in &tokens[params - 1..] {
                        line.push(' ');
                        line.push_str(rest);
                    }
                    lines.push(line);
                    devices += 1;
                }
                'C' | 'R' => {
                    if tokens.len() != 4 {
                        return Err(NetlistError(format!(
                            "expected two nodes and a value: {card}"
                        )));
                    }
                    let value = spice_number(tokens[3])
                        .ok_or_else(|| NetlistError(format!("value not understood: {card}")))?;
                    let resistor = first.eq_ignore_ascii_case(&'R');
                    if resistor && !(value > 0.0 && value.is_finite()) {
                        // A resistor of zero ohms would join two nodes behind the back of
                        // every check that names them.
                        return Err(NetlistError(format!(
                            "a resistor needs a positive value: {card}"
                        )));
                    }
                    if value == 0.0 {
                        continue;
                    }
                    see(tokens[1], &mut seen);
                    see(tokens[2], &mut seen);
                    lines.push(format!(
                        "{} {} {} {}",
                        tokens[0],
                        rename(&mut names, tokens[1]),
                        rename(&mut names, tokens[2]),
                        tokens[3]
                    ));
                    if resistor {
                        resistors += 1;
                    } else {
                        capacitors += 1;
                        capacitance_f += value;
                    }
                }
                _ => return Err(NetlistError(format!("unsupported element: {card}"))),
            }
        }
        if devices == 0 {
            return Err(NetlistError("no devices".into()));
        }
        for port in ports {
            if !seen.contains(port.as_str()) {
                return Err(NetlistError(format!(
                    "port {port} is not a node of the netlist"
                )));
            }
        }
        Ok(Self {
            name: name.to_string(),
            pins,
            lines,
            devices,
            capacitors,
            capacitance_f,
            resistors,
            nodes: names,
        })
    }

    /// The node of a port.
    pub fn node(&self, port: &str) -> Option<&str> {
        self.pins
            .iter()
            .find(|(p, _)| p == port)
            .map(|(_, n)| n.as_str())
    }

    /// The node that carries label `name` of the layout, if the netlist has one.
    pub fn internal(&self, name: &str) -> Option<&str> {
        self.nodes.get(name).map(String::as_str)
    }

    /// The subcircuit as SPICE text.
    pub fn to_spice(&self) -> String {
        let mut s = format!(
            "* {}: extracted from the layout, {} devices, {} capacitors, {} resistors\n",
            self.name, self.devices, self.capacitors, self.resistors
        );
        s.push_str(&format!(".subckt {}", self.name));
        for (i, (_, node)) in self.pins.iter().enumerate() {
            if i % 8 == 0 {
                s.push_str("\n+");
            }
            s.push(' ');
            s.push_str(node);
        }
        s.push('\n');
        for line in &self.lines {
            s.push_str(line);
            s.push('\n');
        }
        s.push_str(&format!(".ends {}\n", self.name));
        s
    }

    /// A copy in which the devices of type `model` (including threshold/flavor variants of
    /// the same pull-up MOSFET family) with a channel terminal on `port` are removed: the
    /// output can no longer be driven to that device's rail. Returns `None` when no such
    /// device exists.
    pub fn without_drivers(&self, port: &str, model: &str) -> Option<Self> {
        let node = self.node(port)?.to_string();
        let mut out = self.clone();
        let before = out.lines.len();
        out.lines.retain(|line| {
            let tokens: Vec<&str> = line.split_whitespace().collect();
            let params = tokens
                .iter()
                .position(|t| t.contains('='))
                .unwrap_or(tokens.len());
            let is_device = tokens[0].starts_with(['X', 'x', 'M', 'm']) && params >= 6;
            // A four-terminal device: drain, gate, source, body.
            !(is_device
                && is_pull_up_model(tokens[params - 1], model)
                && (tokens[1] == node || tokens[3] == node))
        });
        let removed = before - out.lines.len();
        if removed == 0 {
            return None;
        }
        out.devices -= removed;
        Some(out)
    }
}

/// Returns `true` when `model` belongs to the PDK's pull-up MOSFET family: exact match,
/// an underscore-delimited variant of `pull_up_model` (such as `sky130_fd_pr__pfet_01v8_hvt`
/// for `sky130_fd_pr__pfet_01v8`), or another explicit foundry PFET/PMOS model name.
pub(crate) fn is_pull_up_model(model: &str, pull_up_model: &str) -> bool {
    if model.eq_ignore_ascii_case(pull_up_model) {
        return true;
    }
    let lower = model.to_ascii_lowercase();
    let base = pull_up_model.to_ascii_lowercase();
    (lower.starts_with(&base) && lower.as_bytes().get(base.len()) == Some(&b'_'))
        || lower.contains("pfet")
        || lower.contains("pmos")
}

#[cfg(test)]
mod tests {
    use super::*;

    const FLAT: &str = "* NGSPICE file\n\
X0 a_1_2# IN[0] VSS VSS sg13_lv_nmos ad=0.1p pd=1u as=0.1p ps=1u w=0.74u l=0.13u\n\
X1 a_1_2# IN[0] VDD VDD sg13_lv_pmos ad=0.1p pd=1u as=0.1p ps=1u w=1.12u l=0.13u\n\
X2 OUT a_1_2# VSS VSS sg13_lv_nmos ad=0.1p pd=1u as=0.1p ps=1u\n+ w=0.74u l=0.13u\n\
X3 OUT a_1_2# VDD VDD sg13_lv_pmos ad=0.1p pd=1u as=0.1p ps=1u w=1.12u l=0.13u\n\
C0 OUT VSS 1.5f ; **FLOATING\nC1 a_1_2# IN[0] 0\nC2 a_1_2! OUT 0.25f\n.end\n";

    fn ports() -> Vec<String> {
        ["VDD", "VSS", "IN[0]", "OUT"]
            .iter()
            .map(|s| s.to_string())
            .collect()
    }

    #[test]
    fn nodes_become_identifiers_and_stay_distinct() {
        let p = PostLayout::parse(FLAT, "buf", &ports()).unwrap();
        assert_eq!(p.devices, 4);
        assert_eq!(p.capacitors, 2);
        assert!((p.capacitance_f - 1.75e-15).abs() < 1e-21);
        assert_eq!(p.node("IN[0]"), Some("in_0_"));
        // `a_1_2#` and `a_1_2!` both map to `a_1_2_`; the second gets a suffix.
        let text = p.to_spice();
        assert!(
            text.contains(
                "X2 out a_1_2_ vss vss sg13_lv_nmos ad=0.1p pd=1u as=0.1p ps=1u w=0.74u l=0.13u"
            ),
            "{text}"
        );
        assert!(text.contains("C2 a_1_2___2 out 0.25f"), "{text}");
        assert!(
            text.contains(".subckt buf\n+ vdd vss in_0_ out\n"),
            "{text}"
        );
    }

    #[test]
    fn a_missing_port_and_unknown_cards_are_errors() {
        let mut wanted = ports();
        wanted.push("NOPE".into());
        assert!(PostLayout::parse(FLAT, "buf", &wanted).is_err());
        assert!(PostLayout::parse("R0 a b 0\nX0 a b c d m w=1\n", "x", &[]).is_err());
        assert!(PostLayout::parse("R0 a b\nX0 a b c d m w=1\n", "x", &[]).is_err());
        assert!(PostLayout::parse(".option scale=5000u\nX0 a b c d m w=1\n", "x", &[]).is_err());
        assert!(PostLayout::parse("V1 a 0 1\n", "x", &[]).is_err());
    }

    #[test]
    fn the_control_loses_the_pull_up_of_one_output() {
        let p = PostLayout::parse(FLAT, "buf", &ports()).unwrap();
        let broken = p.without_drivers("OUT", "sg13_lv_pmos").unwrap();
        assert_eq!(broken.devices, 3);
        assert!(!broken.to_spice().contains("X3 "));
        assert!(broken.to_spice().contains("X1 "));
        assert!(p.without_drivers("IN[0]", "sg13_lv_pmos").is_none());
    }

    #[test]
    fn marker_resistors_are_kept_between_their_nodes() {
        let text =
            "R0 bl.1 bl.2 0.264000\nX0 bl.1 wl q VSS sg13_lv_nmos w=0.3u l=0.13u\nC0 bl.2 VSS 1f\n";
        let p = PostLayout::parse(text, "cell", &["VSS".to_string()]).unwrap();
        assert_eq!((p.devices, p.capacitors, p.resistors), (1, 1, 1));
        assert!((p.capacitance_f - 1e-15).abs() < 1e-21);
        assert!(
            p.to_spice().contains("R0 bl_1 bl_2 0.264000\n"),
            "{}",
            p.to_spice()
        );
        // Removing drivers leaves resistors alone.
        assert!(p.without_drivers("VSS", "sg13_lv_pmos").is_none());
        // A node is found under the name the extractor gave it.
        assert_eq!(p.internal("bl.1"), Some("bl_1"));
        assert_eq!(p.internal("VSS"), Some("vss"));
        assert_eq!(p.internal("nope"), None);
    }

    #[test]
    fn a_netlist_is_counted_line_by_line_like_it_is_parsed() {
        let dir = std::env::temp_dir().join(format!("rustsram-count-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("flat.spice");
        fs::write(&path, FLAT).unwrap();
        let counted = count(&path).unwrap();
        let parsed = PostLayout::parse(FLAT, "buf", &ports()).unwrap();
        assert_eq!(counted, parsed.counts());
        assert_eq!(
            (counted.devices, counted.capacitors, counted.resistors),
            (4, 2, 0)
        );
        assert!(counted.same_as(&parsed.counts()));
        let mut other = counted;
        other.capacitance_f *= 1.0 + 1e-6;
        assert!(!counted.same_as(&other));
        fs::write(&path, "V1 a 0 1\n").unwrap();
        assert!(count(&path).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn numbers_with_suffixes() {
        let close = |text: &str, want: f64| {
            spice_number(text).is_some_and(|v| (v - want).abs() <= want.abs() * 1e-12)
        };
        assert!(close("1.5f", 1.5e-15));
        assert_eq!(spice_number("0"), Some(0.0));
        assert!(close("2e-3", 2e-3));
        assert!(close("3meg", 3e6));
        assert_eq!(spice_number("nan"), None);
        assert_eq!(spice_number("abc"), None);
    }

    #[test]
    fn rustrcx_args_propagate_threads_and_device() {
        let args = rustrcx_extract_args(
            Path::new("macro.gds"),
            "ihp-sg13g2",
            "sram_64x8",
            6,
            DeviceChoice::Auto,
            true,
            Path::new("layout.spice"),
        );
        let pair = |flag: &str| {
            args.windows(2)
                .find(|w| w[0] == flag)
                .map(|w| w[1].as_str())
        };
        assert_eq!(pair("--threads"), Some("6"));
        assert_eq!(pair("--device"), Some("auto"));
        assert_eq!(pair("--mode"), Some("cc"));
    }
}
