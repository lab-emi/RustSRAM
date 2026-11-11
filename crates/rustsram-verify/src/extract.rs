// SPDX-License-Identifier: Apache-2.0
//! Transistor-level netlists of a layout, with parasitics, from the PDK's extractor.
//!
//! The extractor is run as a separate program on the GDS. Its flat netlist names nodes
//! after layout labels and coordinates (`R0_DATA[3]`, `a_8792_9054#`, `cell_4.Y`);
//! [`wrap`] turns it into one subcircuit whose nodes are plain identifiers, so that every
//! simulator command can name them, and whose pins are the labelled ports of the layout.
//!
//! The same procedure extracts the PDK's prebuilt memories for the comparison baseline:
//! the cell is flattened, extracted with node and coupling capacitance and no threshold,
//! and written without merging parallel devices.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use rustsram_tech::Tech;

use crate::tools::{self, Limits, ToolError};

/// Largest flat netlist that is read (bytes).
const MAX_NETLIST_BYTES: u64 = 2 << 30;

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
}

/// Why an extracted netlist could not be used.
#[derive(Debug, thiserror::Error)]
#[error("extracted netlist: {0}")]
pub struct NetlistError(pub String);

fn spice_number(text: &str) -> Option<f64> {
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

impl PostLayout {
    /// Reads the extractor's flat netlist. `ports` are the labelled ports in the pin order
    /// wanted; every one must be a node of the netlist.
    pub fn read(path: &Path, name: &str, ports: &[String]) -> Result<Self, NetlistError> {
        let size = fs::metadata(path)
            .map_err(|e| NetlistError(format!("{}: {e}", path.display())))?
            .len();
        if size > MAX_NETLIST_BYTES {
            return Err(NetlistError(format!(
                "{} is larger than {MAX_NETLIST_BYTES} bytes",
                path.display()
            )));
        }
        let text = fs::read_to_string(path)
            .map_err(|e| NetlistError(format!("{}: {e}", path.display())))?;
        Self::parse(&text, name, ports)
    }

    /// Parses the text of a flat netlist.
    pub fn parse(text: &str, name: &str, ports: &[String]) -> Result<Self, NetlistError> {
        // Join continuation lines.
        let mut cards: Vec<String> = Vec::new();
        for line in text.lines() {
            let line = line.trim_end();
            if let Some(rest) = line.strip_prefix('+') {
                match cards.last_mut() {
                    Some(last) => {
                        last.push(' ');
                        last.push_str(rest.trim());
                    }
                    None => return Err(NetlistError("continuation line without a card".into())),
                }
            } else {
                cards.push(line.to_string());
            }
        }
        let mut names: BTreeMap<String, String> = BTreeMap::new();
        let mut used: BTreeMap<String, u32> = BTreeMap::new();
        let mut rename = |node: &str| -> String {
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
        let pins: Vec<(String, String)> = ports.iter().map(|p| (p.clone(), rename(p))).collect();
        let mut lines = Vec::new();
        let (mut devices, mut capacitors, mut capacitance_f) = (0usize, 0usize, 0.0f64);
        let mut seen: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        for card in &cards {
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
                        seen.insert((*node).to_string());
                        line.push(' ');
                        line.push_str(&rename(node));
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
                    if first.eq_ignore_ascii_case(&'R') {
                        return Err(NetlistError(format!(
                            "resistors are not expected in this extraction: {card}"
                        )));
                    }
                    if value == 0.0 {
                        continue;
                    }
                    seen.insert(tokens[1].to_string());
                    seen.insert(tokens[2].to_string());
                    lines.push(format!(
                        "{} {} {} {}",
                        tokens[0],
                        rename(tokens[1]),
                        rename(tokens[2]),
                        tokens[3]
                    ));
                    capacitors += 1;
                    capacitance_f += value;
                }
                _ => return Err(NetlistError(format!("unsupported element: {card}"))),
            }
        }
        if devices == 0 {
            return Err(NetlistError("no devices".into()));
        }
        for port in ports {
            if !seen.contains(port) {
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
        })
    }

    /// The node of a port.
    pub fn node(&self, port: &str) -> Option<&str> {
        self.pins
            .iter()
            .find(|(p, _)| p == port)
            .map(|(_, n)| n.as_str())
    }

    /// The subcircuit as SPICE text.
    pub fn to_spice(&self) -> String {
        let mut s = format!(
            "* {}: extracted from the layout, {} devices, {} capacitors\n",
            self.name, self.devices, self.capacitors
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

    /// A copy in which the devices of type `model` with a channel terminal on `port` are
    /// removed: the output can no longer be driven to that device's rail. Returns `None`
    /// when no such device exists.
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
            !(is_device && tokens[params - 1] == model && (tokens[1] == node || tokens[3] == node))
        });
        let removed = before - out.lines.len();
        if removed == 0 {
            return None;
        }
        out.devices -= removed;
        Some(out)
    }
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
        assert!(PostLayout::parse("R0 a b 10\nX0 a b c d m w=1\n", "x", &[]).is_err());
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
}
