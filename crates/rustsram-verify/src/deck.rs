// SPDX-License-Identifier: Apache-2.0
//! Running the PDK's own DRC and LVS decks on a layout.
//!
//! The decks, their switches and the texts of their verdicts come from the technology
//! description. A run counts only if the deck wrote a report with its rule categories (DRC)
//! or logged one of its two verdicts (LVS); anything else is an error, never a pass.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use rustsram_tech::Tech;

use crate::tools::{self, Limits, ToolError};

/// The outcome of one DRC deck.
#[derive(Clone, Debug)]
pub struct DrcReport {
    /// Deck name (`main`, `maximal`, `antenna`, `density`).
    pub deck: String,
    /// Rule categories the deck evaluated.
    pub categories: usize,
    /// Violations by rule name.
    pub violations: BTreeMap<String, u64>,
    /// Wall-clock seconds.
    pub wall_s: f64,
    /// The report database.
    pub report: PathBuf,
    /// The deck's log.
    pub log: PathBuf,
}

impl DrcReport {
    /// Violations of rules that are not chip-level rules of the technology.
    pub fn macro_violations<'a>(
        &'a self,
        tech: &'a Tech,
    ) -> impl Iterator<Item = (&'a String, &'a u64)> {
        self.violations
            .iter()
            .filter(|(rule, _)| !tech.checks.chip_level.contains_key(*rule))
    }

    /// Total number of violations.
    pub fn total(&self) -> u64 {
        self.violations.values().sum()
    }
}

/// The outcome of the LVS deck.
#[derive(Clone, Debug)]
pub struct LvsReport {
    /// Whether the deck declared the netlists equal.
    pub matched: bool,
    /// Wall-clock seconds.
    pub wall_s: f64,
    /// The comparison database.
    pub report: PathBuf,
    /// The deck's log.
    pub log: PathBuf,
}

fn invalid(tool: &str, message: String) -> ToolError {
    ToolError::Io {
        tool: tool.to_string(),
        source: std::io::Error::other(message),
    }
}

fn absolute(path: &Path) -> Result<PathBuf, ToolError> {
    fs::canonicalize(path).map_err(|source| ToolError::Io {
        tool: path.display().to_string(),
        source,
    })
}

/// Names of the DRC decks of a technology, the main deck first.
pub fn drc_decks(tech: &Tech) -> Vec<String> {
    let mut out = vec!["main".to_string()];
    out.extend(tech.checks.drc_decks.keys().cloned());
    out
}

/// Runs one DRC deck on the top cell of a GDS file. Files go to `dir`.
pub fn run_drc(
    tech: &Tech,
    pdk_root: &Path,
    deck: &str,
    gds: &Path,
    top: &str,
    dir: &Path,
    threads: u32,
) -> Result<DrcReport, ToolError> {
    let c = &tech.checks;
    let rel = if deck == "main" {
        Some(&c.drc_main)
    } else {
        c.drc_decks.get(deck)
    };
    let rel = rel.ok_or_else(|| {
        invalid(
            &c.tool,
            format!("the technology has no DRC deck named {deck}"),
        )
    })?;
    fs::create_dir_all(dir).map_err(|source| ToolError::Io {
        tool: c.tool.clone(),
        source,
    })?;
    let dir = absolute(dir)?;
    let report = dir.join(format!("{deck}.lyrdb"));
    let log = dir.join(format!("{deck}.log"));
    let _ = fs::remove_file(&report);
    let mut args: Vec<String> = vec![
        "-b".into(),
        "-r".into(),
        absolute(&pdk_root.join(rel))?.display().to_string(),
    ];
    let mut rd = |key: &str, value: String| {
        args.push("-rd".into());
        args.push(format!("{key}={value}"));
    };
    rd("threads", threads.max(1).to_string());
    rd(
        "drc_json_default",
        absolute(&pdk_root.join(&c.drc_rules_default_json))?
            .display()
            .to_string(),
    );
    rd(
        "drc_json",
        absolute(&pdk_root.join(&c.drc_rules_json))?
            .display()
            .to_string(),
    );
    rd("topcell", top.to_string());
    rd("input", absolute(gds)?.display().to_string());
    rd("report", report.display().to_string());
    rd("log", log.display().to_string());
    rd("tables", deck.to_string());
    for a in &c.drc_args {
        args.push("-rd".into());
        args.push(a.clone());
    }
    let run = tools::run(
        &c.tool,
        &args,
        &dir,
        &dir.join(format!("{deck}.stdout")),
        Limits::DECK,
    )?;
    let text = fs::read_to_string(&report).map_err(|source| ToolError::Io {
        tool: c.tool.clone(),
        source,
    })?;
    let (categories, violations) = parse_report(&text).ok_or_else(|| {
        invalid(
            &c.tool,
            format!("{} is not a report database", report.display()),
        )
    })?;
    if categories == 0 {
        return Err(invalid(
            &c.tool,
            format!("deck {deck} evaluated no rule; see {}", log.display()),
        ));
    }
    Ok(DrcReport {
        deck: deck.to_string(),
        categories,
        violations,
        wall_s: run.wall_s,
        report,
        log,
    })
}

fn section<'a>(text: &'a str, tag: &str) -> Option<&'a str> {
    if text.contains(&format!("<{tag}/>")) {
        return Some("");
    }
    let start = text.find(&format!("<{tag}>"))? + tag.len() + 2;
    let end = text.rfind(&format!("</{tag}>"))?;
    (end >= start).then(|| &text[start..end])
}

/// Number of rule categories and the violations per rule of a KLayout report database.
fn parse_report(text: &str) -> Option<(usize, BTreeMap<String, u64>)> {
    let categories = section(text, "categories")?.matches("<name>").count();
    let mut violations = BTreeMap::new();
    for item in section(text, "items")?.split("<item>").skip(1) {
        let start = item.find("<category>")? + "<category>".len();
        let end = item[start..].find("</category>")? + start;
        let rule = item[start..end].trim().trim_matches('\'').to_string();
        *violations.entry(rule).or_insert(0) += 1;
    }
    Some((categories, violations))
}

/// Runs the LVS deck on the top cell of a GDS file against a netlist. Files go to `dir`.
pub fn run_lvs(
    tech: &Tech,
    pdk_root: &Path,
    gds: &Path,
    top: &str,
    netlist: &Path,
    dir: &Path,
    threads: u32,
) -> Result<LvsReport, ToolError> {
    let c = &tech.checks;
    fs::create_dir_all(dir).map_err(|source| ToolError::Io {
        tool: c.tool.clone(),
        source,
    })?;
    let dir = absolute(dir)?;
    let report = dir.join("lvs.lvsdb");
    let log = dir.join("lvs.log");
    let _ = fs::remove_file(&log);
    let mut args: Vec<String> = vec![
        "-b".into(),
        "-r".into(),
        absolute(&pdk_root.join(&c.lvs))?.display().to_string(),
    ];
    let mut rd = |key: &str, value: String| {
        args.push("-rd".into());
        args.push(format!("{key}={value}"));
    };
    rd("threads", threads.max(1).to_string());
    rd("topcell", top.to_string());
    rd("input", absolute(gds)?.display().to_string());
    rd("schematic", absolute(netlist)?.display().to_string());
    rd("report", report.display().to_string());
    rd("log", log.display().to_string());
    rd(
        "target_netlist",
        dir.join("extracted.cir").display().to_string(),
    );
    for a in &c.lvs_args {
        args.push("-rd".into());
        args.push(a.clone());
    }
    let stdout = dir.join("lvs.stdout");
    let run = tools::run(&c.tool, &args, &dir, &stdout, Limits::DECK)?;
    let mut text = fs::read_to_string(&stdout).unwrap_or_default();
    text.push_str(&fs::read_to_string(&log).unwrap_or_default());
    let matched = match (text.contains(&c.lvs_match), text.contains(&c.lvs_mismatch)) {
        (true, false) => true,
        (false, true) => false,
        _ => {
            return Err(invalid(
                &c.tool,
                format!("the LVS deck gave no verdict; see {}", stdout.display()),
            ));
        }
    };
    Ok(LvsReport {
        matched,
        wall_s: run.wall_s,
        report,
        log: stdout,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_database_is_counted_per_rule() {
        let text = "<report-database><categories><category><name>M1.a</name></category><category><name>M2.b</name>\
                    </category></categories><cells/><items><item><tags/><category>'M2.b'</category><cell>t</cell></item>\
                    <item><category>M2.b</category></item><item><category>'M1.a'</category></item></items></report-database>";
        let (categories, violations) = parse_report(text).unwrap();
        assert_eq!(categories, 2);
        assert_eq!(
            violations,
            BTreeMap::from([("M1.a".to_string(), 1), ("M2.b".to_string(), 2)])
        );
        let clean = "<report-database><categories><category><name>M1.a</name></category></categories><items/></report-database>";
        assert_eq!(parse_report(clean).unwrap(), (1, BTreeMap::new()));
        assert!(parse_report("not a report").is_none());
    }
}
