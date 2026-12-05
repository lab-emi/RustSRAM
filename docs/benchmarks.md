# Benchmarks & Verification Receipts

All numbers below come from reproducible local runs against the pinned IHP SG13G2 PDK (`tech/ihp-sg13g2.toml`, 43/43 SHA-256 hashes verified). Anything not measured is explicitly marked `unverified`.

---

## 1. Single-Port SRAM Scoreboard vs. IHP SG13G2 Prebuilt Macros

Measured under identical extraction (Magic flat, capacitance-only), simulator (`ngspice` with IHP PSP103 models), corners (`slow` 1.08 V / 125 °C, `typ` 1.20 V / 25 °C, `fast` 1.32 V / −55 °C), and stimulus via `bench/scoreboard/campaign.py`. Compiled energy comes from the **untied whole-macro netlist** (no completion ties).

**Result (drawn periphery, series `d6–d8`): 94 / 94 measured metrics better than prebuilt, 0 equal, 0 worse** (14 cells `unverified`). Full tables: [1P SRAM Scoreboard](scoreboard.md) (replaced standard-cell baseline: [1P Standard-Cell](scoreboard_standard_cell.md), 22 losses).

| Metric | Sizes Measured | Better | Equal | Worse | Unverified | Margin Range vs. Prebuilt |
| --- | ---: | ---: | ---: | ---: | ---: | --- |
| Macro outline area (µm²) | 16 / 18 | **16** | 0 | 0 | 2 (`2048×64`, `8192×32`) | **−2.7% to −34.2%** |
| Shortest cycle, slow corner (ns) | 16 / 18 | **16** | 0 | 0 | 2 (`2048×64`, `8192×32`) | **−8.8% to −42.2%** |
| Read energy, typical (pJ, untied) | 15 / 18 | **15** | 0 | 0 | 3 (`4096×16`, `2048×64`, `8192×32`) | **−10.1% to −38.9%** |
| Write energy, typical (pJ, untied) | 15 / 18 | **15** | 0 | 0 | 3 (`4096×16`, `2048×64`, `8192×32`) | **−3.3% to −42.2%** |
| Leakage, typical (µW) | 16 / 18 | **16** | 0 | 0 | 2 (`2048×64`, `8192×32`) | **−6.8% to −34.6%** |
| Leakage, fast (µW) | 16 / 18 | **16** | 0 | 0 | 2 (`2048×64`, `8192×32`) | **−5.6% to −33.1%** |

Selected single-port highlights (RustSRAM / Prebuilt):

| Macro | Area (µm²) | Slow Cycle (ns) | Read Energy (pJ) | Write Energy (pJ) | Typ Leakage (µW) |
| --- | ---: | ---: | ---: | ---: | ---: |
| `64×64` | **33,230** / 50,489 (−34.2%) | **5.00** / 5.60 (−10.7%) | **20.41** / 28.89 (−29.4%) | **21.57** / 37.31 (−42.2%) | **0.427** / 0.599 (−28.8%) |
| `256×32` | **42,113** / 49,488 (−14.9%) | **4.60** / 5.60 (−17.9%) | **15.85** / 19.12 (−17.1%) | **18.55** / 23.80 (−22.1%) | **0.355** / 0.484 (−26.5%) |
| `512×64` | **136,442** / 150,102 (−9.1%) | **5.95** / 7.00 (−15.0%) | **32.92** / 48.26 (−31.8%) | **43.87** / 59.54 (−26.3%) | **1.262** / 1.385 (−8.9%) |
| `1024×32` | **136,442** / 140,183 (−2.7%) | **5.80** / 7.95 (−27.0%) | **27.23** / 31.86 (−14.5%) | **37.02** / 38.28 (−3.3%) | **1.016** / 1.186 (−14.3%) |
| `1024×64` | **245,723** / 263,946 (−6.9%) | **6.80** / 7.95 (−14.5%) | **36.39** / 59.54 (−38.9%) | **54.21** / 72.58 (−25.3%) | **2.126** / 2.280 (−6.8%) |
| `4096×8` | **131,966** / 146,413 (−9.9%) | **7.60** / 9.60 (−20.8%) | **17.99** / 23.84 (−24.5%) | **24.84** / 28.12 (−11.7%) | **1.083** / 1.225 (−11.5%) |
| `4096×16` | **241,391** / 257,609 (−6.3%) | **7.60** / 9.70 (−21.6%) | `unverified` / 39.84 | `unverified` / 47.05 | **1.865** / 2.066 (−9.7%) |

*Note on `2048×64` and `8192×32`:* Compiled `2048×64` (131,072 bits, mux 4, drawn periphery) builds in **45.1 s** at `760.80 × 614.04 µm = 467,162 µm²` (`3.564 µm²/bit`, **−5.0%** vs. prebuilt `491,634 µm²`), passes DRC main (`0/579`), antenna (`0/31`), and density (`0` max-density violations; controls rejected), while `sg13g2_maximal.drc` stalled in KLayout deep mode and SPICE timing/energy remain `unverified`. `8192×32` routes with standard-cell periphery at mux 16 (`927,029 µm²`, −1.4% vs. prebuilt `939,915 µm²`), whereas drawn periphery at mux 8 currently fails routing under row-decoder congestion (`840` shared nets after 30 rounds).

---

## 2. Two-Port (`2rw`) SRAM Scoreboard vs. IHP SG13G2 Prebuilt Macros

Measured with the same methodology on all 10 prebuilt two-port sizes (`64×22` through `1024×32`, drawn periphery series `d10`).

**Result: 58 / 58 measured metrics better than prebuilt, 0 equal, 0 worse** (2 cells `unverified`: `1024×32` untied read/write energy, where whole-macro transient simulation exceeds practical single-host runtime). Full tables: [2P SRAM Scoreboard](scoreboard_2p.md) (standard-cell baseline: [2P Standard-Cell](scoreboard_2p_standard_cell.md), 21 losses).

| Metric | Sizes Measured | Better | Equal | Worse | Unverified | Margin Range vs. Prebuilt |
| --- | ---: | ---: | ---: | ---: | ---: | --- |
| Macro outline area (µm²) | 10 / 10 | **10** | 0 | 0 | 0 | **−9.2% to −39.3%** |
| Shortest cycle, slow corner (ns) | 10 / 10 | **10** | 0 | 0 | 0 | **−13.0% to −40.0%** |
| Read energy, typical (pJ, untied) | 9 / 10 | **9** | 0 | 0 | 1 (`1024×32`) | **−4.7% to −38.9%** |
| Write energy, typical (pJ, untied) | 9 / 10 | **9** | 0 | 0 | 1 (`1024×32`) | **−12.8% to −56.9%** |
| Leakage, typical (µW) | 10 / 10 | **10** | 0 | 0 | 0 | **−8.0% to −53.6%** |
| Leakage, fast (µW) | 10 / 10 | **10** | 0 | 0 | 0 | **−7.1% to −53.9%** |

Selected two-port highlights (RustSRAM / Prebuilt):

| Macro | Area (µm²) | Slow Cycle (ns) | Read Energy (pJ) | Write Energy (pJ) | Typ Leakage (µW) |
| --- | ---: | ---: | ---: | ---: | ---: |
| `2p:64×22` | **23,921** / 39,384 (−39.3%) | **4.20** / 5.60 (−25.0%) | **7.99** / 12.72 (−37.2%) | **7.51** / 15.94 (−52.9%) | **0.210** / 0.453 (−53.6%) |
| `2p:64×32` | **32,320** / 52,621 (−38.6%) | **4.65** / 5.70 (−18.4%) | **10.31** / 16.88 (−38.9%) | **9.52** / 22.07 (−56.9%) | **0.293** / 0.628 (−53.4%) |
| `2p:256×32` | **81,638** / 96,267 (−15.2%) | **4.65** / 5.70 (−18.4%) | **19.61** / 22.17 (−11.6%) | **18.35** / 26.92 (−31.8%) | **0.723** / 0.995 (−27.3%) |
| `2p:512×32` | **134,873** / 150,650 (−10.5%) | **4.95** / 7.35 (−32.7%) | **20.82** / 28.29 (−26.4%) | **24.63** / 32.99 (−25.3%) | **1.183** / 1.379 (−14.2%) |
| `2p:1024×16` | **131,360** / 155,154 (−15.3%) | **7.00** / 8.05 (−13.0%) | **15.55** / 22.05 (−29.5%) | **19.56** / 24.18 (−19.1%) | **1.098** / 1.325 (−17.1%) |
| `2p:1024×32` | **239,991** / 264,167 (−9.2%) | **5.95** / 8.25 (−27.9%) | `unverified` / 38.41 | `unverified` / 43.31 | **2.097** / 2.279 (−8.0%) |

---

## 3. Compiled Register Files vs. Synthesized `RustSys`

Measured by `cargo test --release -p rustsram-verify --test regfile_area -- --ignored` (Apple M6, 39.77 s). `RustSRAM` outline area is compared against `RustSys` standard-cell area divided by 0.65 placement utilization (a generous baseline for synthesized logic). At or above the 128-bit claim threshold, **every compiled register file beats synthesized `RustSys` in both cell area and macro outline**:

| Spec | Bits | RustSRAM Cell (µm²) | RustSys Cell (µm²) | Cell Ratio | RustSRAM Outline (µm²) | RustSys @ 65% Util (µm²) | Outline Ratio |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `rf_16x8_1r2w` | 128 | **6,385** | 7,450 | **0.857×** | **10,972** | 11,462 | **0.957×** (−4.3%) |
| `rf_16x8_2r1w` | 128 | **5,112** | 6,914 | **0.739×** | **8,606** | 10,637 | **0.809×** (−19.1%) |
| `rf_16x8_reg_ce` | 128 | **5,738** | 7,691 | **0.746×** | **9,869** | 11,832 | **0.834×** (−16.6%) |
| `rf_16x16_bytemask` | 256 | **8,450** | 12,174 | **0.694×** | **14,689** | 18,729 | **0.784×** (−21.6%) |
| `rf_32x8_mux4` | 256 | **8,337** | 12,294 | **0.678×** | **14,914** | 18,914 | **0.789×** (−21.1%) |
| `rf_32x32_2r1w` | 1024 | **32,812** | 52,693 | **0.623×** | **54,751** | 81,067 | **0.675×** (−32.5%) |
| *`rf_8x4_1r1w`* *(below 128b)* | *32* | *1,580* | *1,727* | *0.915×* | *2,659* | *2,447* | *1.087×* |
| *`rf_8x8_bitmask_2r2w`* *(below 128b)* | *64* | *6,158* | *5,029* | *1.225×* | *10,657* | *7,762* | *1.373×* |

---

## 4. Physical Signoff Gates (KLayout DRC + LVS + Defect Controls)

Every drawn SRAM scoreboard macro was verified through all five KLayout PDK decks (`sg13g2_minimal`/`main` 579 rules, `sg13g2_maximal` 265 rules, `antenna` 31 rules, `density` 11–15 rules, and strict-port `sg13g2.lvs`), with **injected defect controls** (spacing, min-area, antenna, max-density, open, and short) verified to fail every time:

- **Single-port drawn scoreboard (`16 / 16` macros, `80 / 80` gates + `80 / 80` controls PASSED)**:
  - Small & medium (`64×64`, `256×8/16/32/48/64`, `512×8/16/32`, `1024×8/16`): 11/11 passed all 5 decks + controls.
  - Large macros verified cleanly on Apple M6 (2026-12-04):
    - `rs_1p_512x64d8` (`760.80 × 179.34 µm`, 2,201 cells, 2,129 nets, 12 rounds): **5/5 PASS** (antenna 11 s, density 3 s, main 17 s, maximal 109 s, LVS 63 s).
    - `rs_1p_1024x32d8` (`760.80 × 179.34 µm`, 2,109 cells, 1,552 nets, 22 rounds): **5/5 PASS** (antenna 9 s, density 3 s, main 14 s, maximal 95 s, LVS 73 s).
    - `rs_1p_1024x64d8` (`760.80 × 322.98 µm`, 2,432 cells, 2,411 nets, 20 rounds): **5/5 PASS** (antenna 95 s, density 23 s, main 29 s, maximal 833 s, LVS 523 s).
    - `rs_1p_4096x8d8` (`213.60 × 617.82 µm`, 1,580 cells, 1,542 nets, 72 rounds): **5/5 PASS** (antenna 11 s, density 4 s, main 16 s, maximal 110 s, LVS 297 s).
    - `rs_1p_4096x16d8` (`393.12 × 614.04 µm`, 1,948 cells, 1,825 nets, 94 rounds): **5/5 PASS** (antenna 97 s, density 24 s, main 27 s, maximal 821 s, LVS 542 s).
- **Two-port drawn scoreboard (`10 / 10` macros, `50 / 50` gates + `50 / 50` controls PASSED)**:
  - `2p:64×22`, `2p:64×32`, `2p:256×8`, `2p:256×16`, `2p:256×32`, `2p:512×8`, `2p:512×16`, `2p:512×32`, `2p:1024×16`, `2p:1024×32` — all 10 passed 5/5 decks + controls.
- **Drawn primitives & periphery (`15 / 15` cells PASSED)**:
  - `drawn_devices`: 10 MOSFET / inverter / NAND2 variants — DRC main (579) & maximal (265) 0 violations, LVS 10/10 match, controls rejected (`M1.b`, `Gat.c`).
  - `drawn_periphery`: `rs_pm`, `rs_rm`, `rs_sa`, `rs_rep4`, `rs_rep8` — DRC main & maximal 0 violations, LVS 5/5 match.
- **Gate-level logic & extraction suites**:
  - `regfile_logic`: 18/18 register-file variants (`2×1`–`256×8`, up to `4r4w`), 0 diffs over 3,000+ cycles + scattered delays, 18/18 controls rejected.
  - `sram_logic`: 25/25 SRAM variants (`1rw`, `2rw`, `1r1w`, drawn & stdcell, mux 1–16), 0 diffs, 25/25 controls rejected.
  - `sram_probe`: `sram_64x8_mux4` exact extracted device/cap/resistor parity (5,201 devices, 27,630 caps = 4,292.331 fF, 1,632 resistors, 279 labelled nets).

---

## 5. Out-of-Distribution (OOD) Generalization & Multi-Port Critical-Path Verification

Beyond the fixed IHP SG13G2 prebuilt catalog sizes, a 10-macro out-of-distribution (OOD) suite exercises non-official depths, odd bitwidths (`13`, `15`, `17`, `19`, `36`), non-power-of-two register-file depth (`24`), every column-mux factor (`1`, `2`, `4`, `8`), bit/byte write masks, chip enable, drawn and standard-cell peripheries, and every supported port mode (`1rw`, `2rw`, `1r1w`, `3r1w`).

All **10 / 10** OOD macros passed all five KLayout physical signoff decks (`drc_main` 579 rules, `drc_maximal` 265 rules, `drc_antenna` 31 rules, `drc_density`, strict-port `lvs`) and Icarus Verilog gate-level `logic` equivalence (including 5 scattered-delay runs) with **100% defect-control rejection**. One representative macro from each SRAM port mode (`1rw`, `2rw`, and `1r1w`) additionally passed **5-corner (`typ`, `slow`, `fast`, `sf`, `fs`) post-layout Magic + PSP103 `ngspice` `--critical-path` simulation** (`--mismatch-samples 0`, defect control rejected); the remaining 7 OOD macros were checked with `--skip-simulation` (`simulation` remains `unverified`).

| Macro | Configuration | Dimensions (µm) | Area (µm², µm²/b) | Cells / Nets / Layers (Rounds) | Compile (M6) | Signoff Verdict |
| --- | --- | ---: | ---: | --- | ---: | --- |
| `ood_1p_128x13_mux4` | `1rw`, 128×13, mux 4, bit mask, CE (drawn) | 178.08 × 69.72 | 12,416 (7.46) | 443 / 516 / 3L (50r) | 0.67 s | **7/7 PASS** (5-corner SPICE: `660/660`, ctrl rejected) |
| `ood_1p_256x19_mux4` | `1rw`, 256×19, mux 4 (drawn) | 245.76 × 107.52 | 26,424 (5.43) | 614 / 698 / 4L (10r) | 133.5 s | **6/6 PASS** (`simulation` unverified) |
| `ood_1p_128x32_mux4` | `1rw`, 128×32, mux 4, byte mask, CE (drawn) | 391.68 × 65.94 | 25,827 (6.31) | 834 / 974 / 4L (47r) | 8.81 s | **6/6 PASS** (`simulation` unverified) |
| `ood_1p_64x128_mux2` | `1rw`, 64×128, mux 2, byte mask (drawn) | 757.44 × 81.06 | 61,398 (7.49) | 2,319 / 2,853 / 3L (20r) | 1.58 s | **6/6 PASS** (`simulation` unverified) |
| `ood_1p_512x36_mux4` | `1rw`, 512×36, mux 4, bit mask (drawn) | 445.92 × 179.34 | 79,971 (4.34) | 1,184 / 1,373 / 4L (26r) | 322.3 s | **6/6 PASS** (`simulation` unverified) |
| `ood_1p_2048x16_mux8` | `1rw`, 2048×16, mux 8 (drawn) | 393.12 × 322.98 | 126,970 (3.87) | 1,119 / 1,194 / 4L (45r) | 547.3 s | **6/6 PASS** (logic `--cycles 200`, `2,247` samples) |
| `ood_1p_128x6_mux1` | `1rw`, 128×6, mux 1 (stdcell) | 50.40 × 198.24 | 9,991 (13.01) | 428 / 443 / 3L (6r) | 0.30 s | **6/6 PASS** (`simulation` unverified) |
| `ood_2p_128x15_mux4` | `2rw`, 128×15, mux 4, bit mask (drawn) | 322.56 × 87.55 | 28,239 (14.71) | 970 / 1,134 / 4L (16r) | 0.97 s | **7/7 PASS** (5-corner SPICE: `26,788 → 4,422` MOS, `1,040/1,040`, `8` words, ctrl rejected) |
| `ood_1r1w_256x16_mux4` | `1r1w`, 256×16, mux 4, byte mask, CE | 338.40 × 128.95 | 43,635 (10.65) | 1,192 / 1,230 / 4L (22r) | 1.11 s | **7/7 PASS** (5-corner SPICE: `51,772 → 4,950` MOS, `600/600`, `10` words, ctrl rejected) |
| `ood_rf_24x17_3r1w` | `regfile`, 24×17, `3r1w`, reg read, CE | 280.80 × 115.08 | 32,315 (79.20) | 2,023 / 2,067 / 3L (96r) | 3.31 s | **6/6 PASS** (`simulation` unverified) |

### Critical-Path vs. Whole-Macro Timing Parity (`2rw` & `1r1w`)

Critical-path netlist reduction keeps up to four bit slices (`0`, `W/3`, `2W/3`, `W−1`) plus the addressed rows across every port, tying off unused wordlines and replacing pruned transistors with measured corner-specific off-state and gate capacitances. Verified by `cargo test --release -p rustsram-verify --test sram_reduction -- --ignored` across all five corners (`slow`, `typ`, `fast`, `sf`, `fs`, 5% tolerance):

| Macro (Port Mode) | Devices (Whole → Critical) | Samples (Whole / Critical) | `slow` `t_cd` / `rec` Delta | `typ` `t_cd` / `rec` Delta | `fast` `t_cd` / `rec` Delta | `sf` / `fs` Max Delta | Max Abs Error |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `sram2p_64x8_mux4` (`2rw`, drawn) | 9,250 → 3,298 (**2.80×**) | 1,600 / 600 (0 diff) | −0.68% / −0.36% | −0.77% / −0.51% | −0.74% / −0.55% | −0.78% / −0.77% | **0.78%** (≤ 5%) |
| `sram1r1w_64x8_mux4` (`1r1w`) | 9,906 → 3,282 (**3.02×**) | 800 / 300 (0 diff) | −1.02% / −0.21% | −1.09% / −0.19% | −0.51% / +0.14% | −0.74% / −1.28% | **1.28%** (≤ 5%) |

On larger OOD macros, reduction scales further: `ood_2p_128x15_mux4` (`2rw`) reduces **26,788 → 4,422** transistors (**6.06×**, `slow` `t_cd = 3.40 ns`, `rec = 6.58 ns`), and `ood_1r1w_256x16_mux4` (`1r1w`) reduces **51,772 → 4,950** transistors (**10.46×**, `slow` `t_cd = 4.51 ns`, `rec = 7.57 ns`).

---

## 6. Full Release Suite (14 Reference Macros, 8/8 Checks) & Ibex 1D Closure

All 14 reference macros in `specs/` completed `rustsram release`, emitting all 9 views (GDS, LEF, CDL, behavioural Verilog, gate Verilog, 3 Liberty corners, SHA-256 manifest) and passing all **8 release gates** (`drc_main`, `drc_maximal`, `drc_antenna`, `drc_density`, `lvs`, `logic`, `simulation`, `model_agreement`) with every defect control rejected:

- **8 Register Files**: `rf_8x4_1r1w` (`2,659 µm²`), `rf_8x8_bitmask_2r2w` (`10,657 µm²`), `rf_16x8_1r2w` (`10,972 µm²`), `rf_16x8_2r1w` (`8,606 µm²`), `rf_16x8_reg_ce` (`9,869 µm²`), `rf_16x16_bytemask` (`14,689 µm²`), `rf_32x8_mux4` (`14,914 µm²`), `rf_32x32_2r1w` (`54,751 µm²`).
- **4 Single-Port SRAMs**: `sram_64x8_mux4` (`6,196 µm²`), `sram_64x16_mux4_byte_ce` (`10,782 µm²`), `sram_256x8_mux4` (`13,570 µm²`), `sram_1024x32_mux4_bit_ce` (`132,914 µm²` at `393.12 × 338.10 µm` — fits the prebuilt `416.64 × 336.46 µm` slot).
- **2 Two-Port / 1R1W SRAMs**: `sram2p_64x8_mux4` (`12,995 µm²`), `sram1r1w_64x8_mux4` (`12,995 µm²`).
- **Ibex SoC RTL-to-GDS Integration (Phase 1D)**: Two released `sram_1024x32_mux4_bit_ce` macros replaced the prebuilt IHP SRAMs inside the `RustEDA` Ibex RTL-to-GDS flow targeted at IHP's native `sg13g2_stdcell` library. The run completed **114 / 114 producer steps** with **0 foundry DRC violations**, **0 antenna violations**, **device-for-device LVS match** across both compiled macros, **0 TT/SS timing violations**, and passing macro-contract and vendor-model simulation checks.

---

## 7. Release Compile Throughput (Apple M6, 12 Cores)

End-to-end `rustsram compile` wall time (placement, detailed routing, GDSII, LEF, SPICE/CDL, Verilog):

| Macro | Family | Dimensions (µm) | Area (µm²) | Compile Wall Time |
| --- | --- | ---: | ---: | ---: |
| `rf_8x4_1r1w` | Register file (`1r1w`) | 52.32 × 50.82 | 2,659 | **0.1 s** |
| `rf_16x16_bytemask` | Register file (`1r1w`, byte mask) | 190.08 × 77.28 | 14,689 | **0.2 s** |
| `rf_32x32_2r1w` | Register file (`2r1w`) | 397.44 × 137.76 | 54,751 | **0.7 s** |
| `sram_64x8_mux4` | 1P SRAM (drawn) | 121.92 × 50.82 | 6,196 | **0.3 s** |
| `sram_256x8_mux4` | 1P SRAM (drawn) | 121.92 × 111.30 | 13,570 | **0.5 s** |
| `sram2p_64x8_mux4` | 2P SRAM (drawn) | 194.40 × 66.85 | 12,995 | **0.5 s** |
| `sram1r1w_64x8_mux4` | 1R1W SRAM (drawn) | 194.40 × 66.85 | 12,995 | **0.4 s** |
| `rs_2p_64x32d10` | 2P SRAM (drawn) | 339.84 × 95.11 | 32,320 | **0.6 s** |
| `rs_1p_64x64d6` | 1P SRAM (drawn) | 391.68 × 84.84 | 33,230 | **1.1 s** |
| `rs_2p_512x32d10` | 2P SRAM (drawn) | 636.96 × 211.75 | 134,873 | **1.8 s** |
| `rs_2p_1024x32d10` | 2P SRAM (drawn) | 636.00 × 377.35 | 239,991 | **2.1 s** |
| `rs_1p_256x8d6` | 1P SRAM (drawn) | 212.16 × 65.94 | 13,990 | **6.7 s** |
| `rs_1p_512x32d7` | 1P SRAM (drawn) | 393.12 × 179.34 | 70,502 | **9.0 s** |
| `sram_1024x32_mux4_bit_ce` | 1P SRAM (drawn, Ibex macro) | 393.12 × 338.10 | 126,970 | **16.7 s** |
| `rs_1p_2048x64` | 1P SRAM (drawn, 131 kbit) | 760.80 × 614.04 | 467,162 | **45.1 s** |

---

## 8. Honest Scope & Known Limits

- **IHP SG13G2 production focus**: Current verification and release gates cover IHP SG13G2 (`ihp-sg13g2`). An exploratory GF180MCU 7T 5V0 technology file (`tech/gf180mcu-7t5v0.toml`) is parked and unverified.
- **Large-macro SPICE & routing boundaries**: Whole-macro untied SPICE energy remains `unverified` for `1P 4096×16` (148k MOS) and `2P 1024×32` (160k MOS), and full SPICE characterization remains `unverified` for `2048×64` and `8192×32`. `2048×64` passes DRC main/antenna/density but stalled in KLayout deep-mode `maximal.drc`. `8192×32` compiles with standard-cell periphery at mux 16, not yet with drawn periphery at mux 8.
- **No silicon tapeout claim**: Verification uses open-source PDK decks (KLayout DRC/LVS), Magic extraction, `ngspice` with IHP PSP103 models, and Icarus Verilog; it is not foundry silicon signoff.
