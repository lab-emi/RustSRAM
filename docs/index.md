---
title: RustSRAM — Pure-Rust 3-PDK SRAM & Register-File Compiler
description: Clean-room pure-Rust memory compiler (OpenRAM alternative) for IHP SG13G2, SKY130A, and GF180MCU D. Beats IHP prebuilt macros 94/94 1P & 58/58 2P with 0 losses, 0 legacy tool calls, 8192x32 scale, and --infer-sram RTL-to-GDS closure.
hide:
  - toc
---

<div class="eda-home" markdown>

<p class="eda-eyebrow">CLEAN-ROOM · 3-PDK MEMORY COMPILER · PURE RUST</p>

# Compiled SRAM &amp; register files that beat prebuilt foundry macros.

<p class="eda-lead">Clean-room pure-Rust memory compiler across IHP SG13G2, SKY130A HD, and GF180MCU D: drawn transistor-level periphery for single-port, two-port, and 1R1W SRAMs plus multi-port register files — verified natively with zero legacy tool calls and integrated with <code>rustsys --infer-sram</code>.</p>

[CLI &amp; Workspace](cli.md){ .md-button .md-button--primary }
[Benchmarks &amp; Scoreboards](benchmarks.md){ .md-button }
[Drawn Periphery](drawn-periphery.md){ .md-button }
[All RustEDA Modules](https://lab-emi.github.io/RustEDA/){ .md-button }

<div class="eda-metrics">
  <div>
    <strong>94/94 &amp; 58/58</strong>
    <span>1P (16 sizes) &amp; 2P (10 sizes) wins vs IHP SG13G2 prebuilt macros · 0 losses</span>
  </div>
  <div>
    <strong>3 PDKs · 0 Legacy</strong>
    <span>Self-sufficient native backend on IHP SG13G2, SKY130A &amp; GF180MCU (≤ 0.56% Lib error)</span>
  </div>
  <div>
    <strong>8192×32 (256 Kb)</strong>
    <span>Banked mux-8 macro compiles with 0 routing failures, 0/103 RustDRC &amp; bit-exact GDS</span>
  </div>
  <div>
    <strong>81× Cells · 128× Power</strong>
    <span>Auto <code>--infer-sram</code> RTL-to-GDS reduction vs flip-flop array (15/15–16/16 PASS)</span>
  </div>
</div>

<picture>
  <source media="(prefers-reduced-motion: reduce)" srcset="assets/rustsram-banner.svg">
  <img src="assets/rustsram-banner.gif" alt="RustSRAM pipeline: TOML memory specifications and IHP SG13G2 PDK kits feed array tiling, drawn transistor-level periphery, detailed routing, and KLayout/ngspice verification to emit GDS, LEF, SPICE, Verilog, and Liberty views" width="1200">
</picture>

## Core Capabilities

<div class="grid cards" markdown>

- **Drawn Transistor-Level Periphery**

    Column-pitched custom bitline precharge/mux (`rs_pm`), NMOS write drivers (`rs_rm`), dual-rail self-timed sense amplifiers (`rs_sa`), and replica timing columns (`rs_rep4`/`rs_rep8`) abolish the standard-cell area, cycle, and power penalty.

    [Drawn Periphery →](drawn-periphery.md)

- **1P, 2P, 1R1W SRAM &amp; Register Files**

    One compiler supports single-port (`1rw`), dual-port (`2rw`), and simple two-port (`1r1w`) SRAMs on IHP SG13G2 bitcell kits alongside arbitrary `NrMw` multi-port register files with optional bit/byte write masks, chip enable, and registered reads.

    [Architecture →](architecture.md)

- **Complete Signoff Views &amp; Multi-Corner Liberty**

    Generates hierarchical GDSII, abstract LEF with exact obstruction geometry, SPICE/CDL netlists, behavioural &amp; gate Verilog, and SPICE-characterized `typ`/`slow`/`fast` Liberty files bound by SHA-256 manifests.

    [CLI &amp; Workspace →](cli.md)

- **Adversarial Verification Built In**

    Every check — KLayout DRC (`main`, `maximal`, `antenna`, `density`), strict-port LVS, Icarus Verilog equivalence, and 5-corner post-layout `ngspice` simulation (including critical-path reduction across `1rw`, `2rw`, and `1r1w` within `≤ 1.3%` of whole-macro timing) — pairs the clean macro with an injected defect control that must fail. Verified across 26/26 scoreboard macros and 10/10 non-official OOD dimensions.

    [Benchmarks &amp; Receipts →](benchmarks.md)

</div>

## Scoreboard Highlights vs. IHP SG13G2 Prebuilt Macros

Measured on Apple M6 (**100% CPU / 0% GPU** compilation) under identical flat Magic capacitance extraction, IHP PSP103 `ngspice` models, and corners (`bench/scoreboard/campaign.py`). Smaller is better in every column:

| Macro (RustSRAM / Prebuilt) | Outline Area (µm²) | Slow Cycle (ns) | Read Energy (pJ) | Write Energy (pJ) | Typ Leakage (µW) | KLayout DRC+LVS |
| --- | ---: | ---: | ---: | ---: | ---: | --- |
| **1P `64×64`** | **33,230** / 50,489 (−34.2%) | **5.00** / 5.60 (−10.7%) | **20.41** / 28.89 (−29.4%) | **21.57** / 37.31 (−42.2%) | **0.427** / 0.599 (−28.8%) | **5/5 PASS** |
| **1P `512×64`** | **136,442** / 150,102 (−9.1%) | **5.95** / 7.00 (−15.0%) | **32.92** / 48.26 (−31.8%) | **43.87** / 59.54 (−26.3%) | **1.262** / 1.385 (−8.9%) | **5/5 PASS** |
| **1P `1024×32`** | **136,442** / 140,183 (−2.7%) | **5.80** / 7.95 (−27.0%) | **27.23** / 31.86 (−14.5%) | **37.02** / 38.28 (−3.3%) | **1.016** / 1.186 (−14.3%) | **5/5 PASS** |
| **1P `1024×64`** | **245,723** / 263,946 (−6.9%) | **6.80** / 7.95 (−14.5%) | **36.39** / 59.54 (−38.9%) | **54.21** / 72.58 (−25.3%) | **2.126** / 2.280 (−6.8%) | **5/5 PASS** |
| **1P `4096×8`** | **131,966** / 146,413 (−9.9%) | **7.60** / 9.60 (−20.8%) | **17.99** / 23.84 (−24.5%) | **24.84** / 28.12 (−11.7%) | **1.083** / 1.225 (−11.5%) | **5/5 PASS** |
| **2P `64×32`** | **32,320** / 52,621 (−38.6%) | **4.65** / 5.70 (−18.4%) | **10.31** / 16.88 (−38.9%) | **9.52** / 22.07 (−56.9%) | **0.293** / 0.628 (−53.4%) | **5/5 PASS** |
| **2P `512×32`** | **134,873** / 150,650 (−10.5%) | **4.95** / 7.35 (−32.7%) | **20.82** / 28.29 (−26.4%) | **24.63** / 32.99 (−25.3%) | **1.183** / 1.379 (−14.2%) | **5/5 PASS** |
| **2P `1024×16`** | **131,360** / 155,154 (−15.3%) | **7.00** / 8.05 (−13.0%) | **15.55** / 22.05 (−29.5%) | **19.56** / 24.18 (−19.1%) | **1.098** / 1.325 (−17.1%) | **5/5 PASS** |

## Documentation Map

- **[Architecture](architecture.md)** — Eight-crate workspace topology, drawn-periphery data path, and verification contracts.
- **[Drawn Periphery](drawn-periphery.md)** — Transistor-level column/sense/replica circuits, layout pitch matching, and evolution from standard-cell periphery.
- **[CLI &amp; Workspace](cli.md)** — `rustsram schema` / `init-spec` generators, unified `--device auto` & `--threads 0`, daemonless workspace commands, and release manifest contract.
- **[Benchmarks &amp; Scoreboards](benchmarks.md)** — Full 1P (`94/94`) and 2P (`58/58`) scoreboards, register-file vs. `RustSys` area, KLayout physical gates, compile throughput, and Ibex 1D closure.
- **[Reference](phase0.md)** — Phase 0 IHP SG13G2 PDK facts and development plan.

</div>
