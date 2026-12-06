// SPDX-License-Identifier: Apache-2.0
//! Runs the generated SPICE decks and reads the simulator's raw output.

use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{BufRead as _, BufReader};
use std::path::Path;

use rustsram_tech::Tech;

use crate::native::{LIMITS, RCX, SPICE, path, tool_error};
use crate::raw::{OperatingPoint, Waveforms};
use crate::tools::{self, Limits, Run, ToolError};

/// Whether the technology has been selected for a RustSpice run.
pub fn is_native(tech: &Tech) -> bool {
    tech.simulation.tool == SPICE
}

/// Whether the transient deck can be run by both simulators as written.
pub(crate) fn portable_deck(tech: &Tech) -> bool {
    is_native(tech) || tech.extract.tool == RCX
}

/// The version command appropriate to the selected simulator.
pub fn version(tech: &Tech) -> Result<String, ToolError> {
    let flag = if is_native(tech) { "--version" } else { "-v" };
    tools::version(&tech.simulation.tool, &[flag])
}

fn rustspice(
    tech: &Tech,
    pdk_root: &Path,
    dir: &Path,
    deck: &str,
    raw: &str,
    log: &Path,
    transient: bool,
    limits: Limits,
) -> Result<Run, ToolError> {
    let deck = crate::simulator_models::prepare(tech, pdk_root, dir, deck)
        .map_err(|error| tool_error(SPICE, error))?;
    let mut args = vec![
        "run".into(),
        deck,
        "--device".into(),
        limits.device.name().into(),
        "--raw".into(),
        raw.into(),
        "--strict".into(),
        "--max-points".into(),
        LIMITS.spice_points.to_string(),
        "--max-result-mib".into(),
        LIMITS.spice_result_mib.to_string(),
        "--max-subckt-depth".into(),
        LIMITS.hierarchy_depth.to_string(),
        "--max-expanded-cards".into(),
        LIMITS.spice_cards.to_string(),
        "--max-expanded-mib".into(),
        LIMITS.spice_expanded_mib.to_string(),
    ];
    if let Some(threads) = limits.child_threads {
        args.extend(["--threads".into(), threads.max(1).to_string()]);
    }
    if transient {
        args.extend(["--internal-points".into(), "--osdi-time-invariant".into()]);
    }
    let osdi_dir = osdi_dir(tech, pdk_root);
    let models = tech
        .models
        .native_osdi
        .as_ref()
        .unwrap_or(&tech.models.osdi);
    for model in models {
        let file = osdi_dir.join(model);
        let file = file
            .canonicalize()
            .map_err(|e| tool_error(SPICE, format!("compact model {}: {e}", file.display())))?;
        args.extend(["--osdi".into(), path(&file)]);
    }
    let run_once = |run_deck: &str| -> Result<Run, ToolError> {
        let mut run_args = args.clone();
        run_args[1] = run_deck.to_string();
        match tools::run(SPICE, &run_args, dir, log, limits) {
            Err(err @ ToolError::Failed { .. }) => {
                let failure = File::open(log).ok().and_then(|file| {
                    BufReader::new(file)
                        .lines()
                        .map_while(Result::ok)
                        .find(|line| line.starts_with("Error:"))
                });
                Err(tool_error(
                    SPICE,
                    failure.map_or_else(
                        || err.to_string(),
                        |failure| format!("{failure}; {}", log.display()),
                    ),
                ))
            }
            result => result,
        }
    };
    let first_deck = args[1].clone();
    match run_once(&first_deck) {
        Err(err)
            if transient
                && err
                    .to_string()
                    .contains("Step convergence failed after retries") =>
        {
            // Retry a rare discrete-step NR limit cycle with standard SPICE gmin conditioning
            // (1e-11 S), and if needed a slightly shifted nominal output grid (+5 ps).
            let source = fs::read_to_string(dir.join(&first_deck))
                .map_err(|e| tool_error(SPICE, e.to_string()))?;
            let retry1 = path(&Path::new(&first_deck).with_extension("retry1.spice"));
            let deck1 = source.replacen(".temp ", ".options gmin=1e-11\n.temp ", 1);
            fs::write(dir.join(&retry1), &deck1).map_err(|e| tool_error(SPICE, e.to_string()))?;
            match run_once(&retry1) {
                Err(err2)
                    if err2
                        .to_string()
                        .contains("Step convergence failed after retries") =>
                {
                    let retry2 = path(&Path::new(&first_deck).with_extension("retry2.spice"));
                    let deck2 = source
                        .lines()
                        .map(|line| {
                            let trimmed = line.trim();
                            if let Some(rest) = trimmed.strip_prefix(".tran ")
                                && let Some((step, tail)) = rest.split_once(' ')
                                && let Some(ps) = step.strip_suffix('p')
                                && let Ok(v) = ps.parse::<f64>()
                            {
                                format!(".tran {}p {tail}", v + 5.0)
                            } else {
                                line.to_string()
                            }
                        })
                        .collect::<Vec<_>>()
                        .join("\n")
                        + "\n";
                    fs::write(dir.join(&retry2), &deck2)
                        .map_err(|e| tool_error(SPICE, e.to_string()))?;
                    run_once(&retry2)
                }
                other => other,
            }
        }
        result => result,
    }
}

/// Directory containing compiled OSDI compact models for `tech`.
pub fn osdi_dir(tech: &Tech, pdk_root: &Path) -> std::path::PathBuf {
    std::env::var_os("RUSTSRAM_OSDI_DIR").map_or_else(
        || pdk_root.join(&tech.models.osdi_dir),
        std::path::PathBuf::from,
    )
}

/// Stages the technology's OSDI libraries into `dir/osdi` under space-free relative paths
/// so ngspice's `pre_osdi` command reads them verbatim without quotes.
pub fn stage_osdi(tech: &Tech, pdk_root: &Path, dir: &Path) -> Result<Vec<String>, ToolError> {
    let error = |message| tool_error(&tech.simulation.tool, message);
    let staging = dir.join("osdi");
    if !tech.models.osdi.is_empty() {
        fs::create_dir_all(&staging).map_err(|e| error(e.to_string()))?;
    }
    let mut staged = Vec::with_capacity(tech.models.osdi.len());
    for (index, model) in tech.models.osdi.iter().enumerate() {
        let file = osdi_dir(tech, pdk_root).join(model);
        let name = format!("{index}.osdi");
        let dst = staging.join(&name);
        if !dst.exists() {
            fs::copy(&file, &dst)
                .map_err(|e| error(format!("compact model {}: {e}", file.display())))?;
        }
        staged.push(format!("./osdi/{name}"));
    }
    Ok(staged)
}

fn ngspice_deck(tech: &Tech, pdk_root: &Path, dir: &Path, deck: &str) -> Result<String, ToolError> {
    let error = |message| tool_error(&tech.simulation.tool, message);
    let source = fs::read_to_string(dir.join(deck)).map_err(|e| error(e.to_string()))?;
    let (title, body) = source
        .split_once('\n')
        .ok_or_else(|| error("missing SPICE deck body".into()))?;
    let sim = &tech.simulation;
    let mut text = format!(
        "{title}\n.options tnom=27 klu reltol={:e} abstol={:e} vntol={:e} chgtol={:e} trtol=1 method={} maxord=2 noacct\n.control\nset num_threads=1\nset filetype=binary\n",
        sim.reltol, sim.abstol, sim.vntol, sim.chgtol, sim.method
    );
    for model in stage_osdi(tech, pdk_root, dir)? {
        // pre_osdi reads its argument literally, including any quote characters.
        writeln!(text, "pre_osdi {model}").unwrap();
    }
    // Load the models while ngspice reads the deck. Batch mode then runs the
    // unchanged top-level analysis and writes its selected vectors to the raw file.
    writeln!(text, ".endc\n{body}").unwrap();
    let run_deck = path(&Path::new(deck).with_extension("ngspice.spice"));
    fs::write(dir.join(&run_deck), text).map_err(|e| error(e.to_string()))?;
    Ok(run_deck)
}

/// Runs a transient deck. The referee deck writes its own raw file through its control
/// block. The native deck has a top-level .tran and asks RustSpice for the raw file.
pub fn transient(
    tech: &Tech,
    pdk_root: &Path,
    dir: &Path,
    deck: &str,
    raw: &str,
    log: &Path,
    limits: Limits,
) -> Result<(Waveforms, Run), ToolError> {
    let raw_path = dir.join(raw);
    if raw_path.exists() {
        fs::remove_file(&raw_path).map_err(|e| {
            tool_error(
                &tech.simulation.tool,
                format!("{}: {e}", raw_path.display()),
            )
        })?;
    }
    let run = if is_native(tech) {
        rustspice(tech, pdk_root, dir, deck, raw, log, true, limits)?
    } else if portable_deck(tech) {
        let run_deck = ngspice_deck(tech, pdk_root, dir, deck)?;
        tools::run(
            &tech.simulation.tool,
            &["-n".into(), "-b".into(), "-r".into(), raw.into(), run_deck],
            dir,
            log,
            limits,
        )?
    } else {
        tools::run(
            &tech.simulation.tool,
            &["-b".into(), deck.into()],
            dir,
            log,
            limits,
        )?
    };
    let waves = if is_native(tech) {
        let deck =
            fs::read_to_string(dir.join(deck)).map_err(|e| tool_error(SPICE, e.to_string()))?;
        let mut saved = Vec::new();
        let mut in_save = false;
        for line in deck.lines() {
            let mut fields = line.split_whitespace();
            in_save = match fields.next() {
                Some(".save") => true,
                Some("+") => in_save,
                _ => false,
            };
            if in_save {
                saved.extend(fields.map(str::to_ascii_lowercase));
            }
        }
        Waveforms::read_selected(
            &raw_path,
            &saved,
            ((LIMITS.spice_result_mib as u64) + 8) << 20,
        )
    } else {
        Waveforms::read(&raw_path)
    }
    .map_err(|e| tool_error(&tech.simulation.tool, format!("{e}; see {}", log.display())))?;
    Ok((waves, run))
}

/// Runs a native .op deck and returns the node voltages and source branch currents.
pub fn operating_point(
    tech: &Tech,
    pdk_root: &Path,
    dir: &Path,
    deck: &str,
    log: &Path,
    limits: Limits,
) -> Result<OperatingPoint, ToolError> {
    let raw = Path::new(deck).with_extension("raw");
    let raw = path(&raw);
    rustspice(tech, pdk_root, dir, deck, &raw, log, false, limits)?;
    OperatingPoint::read(&dir.join(raw))
        .map_err(|e| tool_error(SPICE, format!("{e}; see {}", log.display())))
}
