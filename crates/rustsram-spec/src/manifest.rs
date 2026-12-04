// SPDX-License-Identifier: Apache-2.0
//! The manifest of a compiled macro: which PDK revision and tools it was built and checked
//! with, the hash of every view, and the outcome of every check.
//!
//! A check that did not run, or whose tool is missing, is [`CheckStatus::Unverified`]. It is
//! never recorded as passed, and a manifest with an unverified or failed check is not a
//! release.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::MemorySpec;

/// Schema identifier of the manifest.
pub const SCHEMA: &str = "rustsram.manifest.v1";

/// What a release never claims, written into every manifest.
pub const NO_SILICON_CLAIM: &str = "This macro is not silicon-proven. Latch-up, electromigration, \
IR drop, yield and ageing are not established by the recorded checks. Use at your own risk.";

/// Outcome of one check.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CheckStatus {
    /// The check ran and accepted the macro.
    Passed,
    /// The check ran and rejected the macro.
    Failed,
    /// The check did not run to a verdict (tool missing, budget exceeded, not yet attempted).
    Unverified,
}

/// A file with its identity.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileRecord {
    /// Path relative to the manifest.
    pub path: String,
    /// SHA-256 of the content.
    pub sha256: String,
    /// Size in bytes.
    pub bytes: u64,
}

/// The record of one check.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CheckRecord {
    /// Outcome.
    pub status: CheckStatus,
    /// Tool and version that gave the verdict, empty when the check did not run.
    pub tool: String,
    /// One line: what was checked, or why there is no verdict.
    pub summary: String,
    /// Scope of the check (deck, corner, parasitics, stimulus), so that a pass is not read
    /// as more than it is.
    #[serde(default)]
    pub scope: BTreeMap<String, String>,
    /// Numbers the check reports (violation counts, device counts, margins).
    #[serde(default)]
    pub values: BTreeMap<String, f64>,
    /// Whether the same check rejected a copy of the macro with an injected defect.
    /// `None` when no control was run.
    #[serde(default)]
    pub control_rejected: Option<bool>,
    /// Evidence files.
    #[serde(default)]
    pub evidence: Vec<FileRecord>,
}

impl CheckRecord {
    /// A record for a check without a verdict.
    pub fn unverified(reason: impl Into<String>) -> Self {
        Self {
            status: CheckStatus::Unverified,
            tool: String::new(),
            summary: reason.into(),
            scope: BTreeMap::new(),
            values: BTreeMap::new(),
            control_rejected: None,
            evidence: Vec::new(),
        }
    }
}

/// The PDK a macro is bound to.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PdkRecord {
    /// Name of the technology description.
    pub name: String,
    /// Where the PDK is published.
    pub source: String,
    /// Version tag the description was written against.
    pub version: String,
    /// Commit the description pins.
    pub pinned_revision: String,
    /// Commit of the installed checkout, if it could be read.
    pub installed_revision: Option<String>,
    /// SHA-256 of every pinned PDK file as installed (`None`: missing).
    pub files: BTreeMap<String, Option<String>>,
    /// Whether every pinned file matched.
    pub matches_description: bool,
    /// SHA-256 of every file built on the host from pinned PDK sources (compiled device
    /// models), as installed (`None`: missing). Recorded, not compared: the content depends
    /// on the compiler and the machine.
    #[serde(default)]
    pub built: BTreeMap<String, Option<String>>,
}

/// The manifest of a compiled macro.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Manifest {
    /// Always [`SCHEMA`].
    pub schema: String,
    /// The specification the macro was compiled from.
    pub spec: MemorySpec,
    /// Version of RustSRAM.
    pub generator_version: String,
    /// The PDK binding.
    pub pdk: PdkRecord,
    /// Version line of each external tool, by tool name.
    pub tools: BTreeMap<String, String>,
    /// Views by name (`gds`, `lef`, `cdl`, `spice`, `verilog`, `liberty_<corner>`).
    pub views: BTreeMap<String, FileRecord>,
    /// Measured properties of the layout (area, cell counts, wire length).
    pub metrics: BTreeMap<String, f64>,
    /// Checks by name.
    pub checks: BTreeMap<String, CheckRecord>,
    /// What the macro does not claim.
    pub disclaimer: String,
}

/// The checks a release needs, in the order they are reported.
pub const RELEASE_CHECKS: &[&str] = &[
    "drc_main",
    "drc_maximal",
    "drc_antenna",
    "drc_density",
    "lvs",
    "simulation",
    "model_agreement",
];

impl Manifest {
    /// A manifest with no views and no verdicts yet.
    pub fn new(spec: MemorySpec, pdk: PdkRecord) -> Self {
        let checks = RELEASE_CHECKS
            .iter()
            .map(|name| (name.to_string(), CheckRecord::unverified("not run")))
            .collect();
        Self {
            schema: SCHEMA.to_string(),
            spec,
            generator_version: env!("CARGO_PKG_VERSION").to_string(),
            pdk,
            tools: BTreeMap::new(),
            views: BTreeMap::new(),
            metrics: BTreeMap::new(),
            checks,
            disclaimer: NO_SILICON_CLAIM.to_string(),
        }
    }

    /// Why this manifest is not a release; empty when it is one.
    pub fn release_blockers(&self) -> Vec<String> {
        let mut out = Vec::new();
        if !self.pdk.matches_description {
            out.push("the installed PDK differs from the pinned revision".to_string());
        }
        for name in RELEASE_CHECKS {
            match self.checks.get(*name) {
                None => out.push(format!("{name}: no record")),
                Some(c) if c.status != CheckStatus::Passed => {
                    out.push(format!("{name}: {:?} ({})", c.status, c.summary).to_lowercase())
                }
                Some(c) if c.control_rejected != Some(true) => out.push(format!(
                    "{name}: no defect control was rejected by this check"
                )),
                Some(_) => {}
            }
        }
        out
    }

    /// The manifest as pretty JSON with a trailing newline.
    pub fn to_json(&self) -> String {
        let mut s = serde_json::to_string_pretty(self).expect("a manifest serialises");
        s.push('\n');
        s
    }

    /// Parses a manifest and checks its schema identifier.
    pub fn from_json(text: &str) -> Result<Self, String> {
        let m: Manifest = serde_json::from_str(text).map_err(|e| e.to_string())?;
        if m.schema != SCHEMA {
            return Err(format!("schema {} is not {SCHEMA}", m.schema));
        }
        Ok(m)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest() -> Manifest {
        let spec = MemorySpec::from_toml(
            "name='m'\nproduct='regfile'\npdk='ihp-sg13g2'\nwords=4\nwidth=4\nports='1r1w'",
        )
        .unwrap();
        let pdk = PdkRecord {
            name: "ihp-sg13g2".into(),
            source: "s".into(),
            version: "v".into(),
            pinned_revision: "abc".into(),
            installed_revision: Some("abc".into()),
            files: BTreeMap::new(),
            matches_description: true,
            built: BTreeMap::new(),
        };
        Manifest::new(spec, pdk)
    }

    #[test]
    fn a_fresh_manifest_is_not_a_release() {
        let m = manifest();
        assert_eq!(m.release_blockers().len(), RELEASE_CHECKS.len());
        assert!(
            m.checks
                .values()
                .all(|c| c.status == CheckStatus::Unverified)
        );
        assert_eq!(Manifest::from_json(&m.to_json()).unwrap(), m);
    }

    #[test]
    fn a_pass_without_a_rejected_control_blocks_a_release() {
        let mut m = manifest();
        for check in m.checks.values_mut() {
            check.status = CheckStatus::Passed;
            check.control_rejected = Some(true);
        }
        assert!(m.release_blockers().is_empty());
        m.checks.get_mut("lvs").unwrap().control_rejected = None;
        assert_eq!(m.release_blockers().len(), 1);
        m.pdk.matches_description = false;
        assert_eq!(m.release_blockers().len(), 2);
    }
}
