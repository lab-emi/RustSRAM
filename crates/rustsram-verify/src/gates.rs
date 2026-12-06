// SPDX-License-Identifier: Apache-2.0
//! The physical acceptance gates of a macro: every DRC deck of the PDK and its LVS deck,
//! each run on the macro and on a copy with an injected defect.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use rustsram_cells::{LeafLibrary, gds};
use rustsram_gen::physical::Macro;
use rustsram_spec::manifest::FileRecord;
use rustsram_spec::{CheckRecord, CheckStatus};
use rustsram_tech::{Tech, sha256_file};

use crate::controls::{self, Defect};
use crate::deck::{self, DrcReport};
use crate::tools::{self, ToolError};

/// The manifest key of a DRC deck.
pub fn drc_check_name(deck: &str) -> String {
    format!("drc_{deck}")
}

pub(crate) fn evidence(base: &Path, files: &[&Path]) -> Vec<FileRecord> {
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

fn tool_version(tech: &Tech) -> Result<String, ToolError> {
    tools::version(&tech.checks.tool, &["-v"])
}

fn list(report: &DrcReport, tech: &Tech, chip_level: bool) -> String {
    let rules: Vec<String> = report
        .violations
        .iter()
        .filter(|(rule, _)| tech.checks.chip_level.contains_key(*rule) == chip_level)
        .map(|(rule, n)| format!("{rule} x{n}"))
        .collect();
    rules.join(", ")
}

/// The defect a DRC deck is paired with.
pub(crate) fn defect_of(deck: &str) -> Defect {
    // The main deck holds the width and spacing rules; the maximal deck the enclosure,
    // minimum-area, slot and latch-up rules.
    match deck {
        "antenna" => Defect::Antenna,
        "density" => Defect::Density,
        "maximal" => Defect::MinArea,
        _ => Defect::Spacing,
    }
}

/// Runs one DRC deck on the macro's GDS and on its control. `base` is the directory the
/// evidence paths are relative to; work files go to `dir`.
pub fn drc_gate(
    m: &Macro,
    tech: &Tech,
    cells: &LeafLibrary,
    pdk_root: &Path,
    deck_name: &str,
    gds_path: &Path,
    base: &Path,
    dir: &Path,
    threads: u32,
) -> CheckRecord {
    let mut record = CheckRecord::unverified("not run");
    record.scope.insert(
        "deck".into(),
        if deck_name == "main" {
            tech.checks.drc_main.clone()
        } else {
            tech.checks
                .drc_decks
                .get(deck_name)
                .cloned()
                .unwrap_or_default()
        },
    );
    record
        .scope
        .insert("switches".into(), tech.checks.drc_args.join(" "));
    record.scope.insert(
        "layout".into(),
        "the macro alone, not placed in a chip".into(),
    );
    match tool_version(tech) {
        Ok(v) => record.tool = v,
        Err(e) => {
            record.summary = e.to_string();
            return record;
        }
    }
    let report = match deck::run_drc(
        tech,
        pdk_root,
        deck_name,
        gds_path,
        &m.name,
        &dir.join(deck_name),
        threads,
    ) {
        Ok(r) => r,
        Err(e) => {
            record.summary = e.to_string();
            return record;
        }
    };
    let own: u64 = report.macro_violations(tech).map(|(_, n)| *n).sum();
    record
        .values
        .insert("rules_evaluated".into(), report.categories as f64);
    record.values.insert("violations".into(), own as f64);
    record
        .values
        .insert("chip_level_reports".into(), (report.total() - own) as f64);
    record.values.insert("wall_s".into(), report.wall_s);
    let chip = list(&report, tech, true);
    if !chip.is_empty() {
        record.scope.insert(
            "chip_level_rules_reported".into(),
            format!("{chip}: properties of a whole chip, not decided by this check"),
        );
    }
    record.status = if own == 0 {
        CheckStatus::Passed
    } else {
        CheckStatus::Failed
    };
    record.summary = if own == 0 {
        format!("no violation in {} rules", report.categories)
    } else {
        format!("{own} violations: {}", list(&report, tech, false))
    };
    record.evidence = evidence(base, &[&report.report, &report.log]);
    // The control.
    let defect = defect_of(deck_name);
    let control_dir = dir.join(format!("{deck_name}_control"));
    let rejected = (|| -> Option<bool> {
        let layout = controls::inject(m, tech, defect)?;
        fs::create_dir_all(&control_dir).ok()?;
        let path = control_dir.join(format!("{}_{}.gds", m.name, defect.name()));
        fs::write(&path, gds::write(&layout, cells.units).ok()?).ok()?;
        let control = deck::run_drc(
            tech,
            pdk_root,
            deck_name,
            &path,
            &m.name,
            &control_dir,
            threads,
        )
        .ok()?;
        let found: u64 = control.macro_violations(tech).map(|(_, n)| *n).sum();
        record
            .values
            .insert("control_violations".into(), found as f64);
        record.scope.insert(
            "control".into(),
            format!("{} defect: {}", defect.name(), list(&control, tech, false)),
        );
        Some(found > own)
    })();
    record.control_rejected = rejected;
    record
}

/// Runs the LVS deck on the macro and on two controls (an open and a short).
pub fn lvs_gate(
    m: &Macro,
    tech: &Tech,
    cells: &LeafLibrary,
    pdk_root: &Path,
    gds_path: &Path,
    netlist: &Path,
    base: &Path,
    dir: &Path,
    threads: u32,
) -> CheckRecord {
    let mut record = CheckRecord::unverified("not run");
    record.scope.insert("deck".into(), tech.checks.lvs.clone());
    record
        .scope
        .insert("switches".into(), tech.checks.lvs_args.join(" "));
    record.scope.insert(
        "netlist".into(),
        "the macro's own LVS netlist with the PDK cell subcircuits".into(),
    );
    match tool_version(tech) {
        Ok(v) => record.tool = v,
        Err(e) => {
            record.summary = e.to_string();
            return record;
        }
    }
    let report = match deck::run_lvs(
        tech,
        pdk_root,
        gds_path,
        &m.name,
        netlist,
        &dir.join("lvs"),
        threads,
    ) {
        Ok(r) => r,
        Err(e) => {
            record.summary = e.to_string();
            return record;
        }
    };
    record.values.insert("wall_s".into(), report.wall_s);
    record.status = if report.matched {
        CheckStatus::Passed
    } else {
        CheckStatus::Failed
    };
    record.summary = if report.matched {
        "layout and netlist match, ports included".into()
    } else {
        "layout and netlist differ".into()
    };
    record.evidence = evidence(base, &[&report.report, &report.log]);
    let mut verdicts: BTreeMap<&str, Option<bool>> = BTreeMap::new();
    for defect in [Defect::Open, Defect::Short] {
        let control_dir = dir.join(format!("lvs_control_{}", defect.name()));
        let rejected = (|| -> Option<bool> {
            let layout = controls::inject(m, tech, defect)?;
            fs::create_dir_all(&control_dir).ok()?;
            let path = control_dir.join(format!("{}_{}.gds", m.name, defect.name()));
            fs::write(&path, gds::write(&layout, cells.units).ok()?).ok()?;
            let control = deck::run_lvs(
                tech,
                pdk_root,
                &path,
                &m.name,
                netlist,
                &control_dir,
                threads,
            )
            .ok()?;
            Some(!control.matched)
        })();
        verdicts.insert(defect.name(), rejected);
    }
    record.scope.insert(
        "control".into(),
        verdicts
            .iter()
            .map(|(k, v)| {
                format!(
                    "{k}: {}",
                    match v {
                        Some(true) => "rejected",
                        Some(false) => "ACCEPTED",
                        None => "not run",
                    }
                )
            })
            .collect::<Vec<_>>()
            .join("; "),
    );
    record.control_rejected = if verdicts.values().any(Option::is_none) {
        None
    } else {
        Some(verdicts.values().all(|v| *v == Some(true)))
    };
    record
}

/// Runs every physical gate. Returns the records by manifest key.
pub fn physical_gates(
    m: &Macro,
    tech: &Tech,
    cells: &LeafLibrary,
    pdk_root: &Path,
    gds_path: &Path,
    netlist: &Path,
    base: &Path,
    dir: &Path,
    threads: u32,
) -> BTreeMap<String, CheckRecord> {
    let mut out = BTreeMap::new();
    for deck_name in deck::drc_decks(tech) {
        out.insert(
            drc_check_name(&deck_name),
            drc_gate(
                m, tech, cells, pdk_root, &deck_name, gds_path, base, dir, threads,
            ),
        );
    }
    out.insert(
        "lvs".into(),
        lvs_gate(
            m, tech, cells, pdk_root, gds_path, netlist, base, dir, threads,
        ),
    );
    out
}
