<p align="center">
  <img src="docs/assets/rustsram-wordmark.svg" alt="RustSRAM — IHP SG13G2 SRAM &amp; register-file compiler" width="360">
</p>

<p align="center">
  <strong>Clean-room, pure-Rust 3-PDK SRAM &amp; multi-port register-file compiler (OpenRAM / fixed-IP alternative for IHP SG13G2, SKY130A &amp; GF180MCU D).</strong><br>
  94/94 1P &amp; 58/58 2P wins vs prebuilt IHP macros (0 losses) · 3-PDK self-sufficient (0 legacy tool calls) · 8192×32 banked mux-8 · Automatic <code>--infer-sram</code> flow<br><br>
  <a href="https://lab-emi.github.io/RustEDA/modules/rustsram/">Documentation</a> ·
  <a href="https://github.com/lab-emi/RustEDA">RustEDA Suite</a> ·
  <a href="docs/benchmarks.md">Benchmarks</a> ·
  <a href="docs/scoreboard.md">1P Scoreboard</a> ·
  <a href="docs/scoreboard_2p.md">2P Scoreboard</a> ·
  <a href="LICENSE">Apache-2.0</a>
</p>

<picture>
  <source media="(prefers-reduced-motion: reduce)" srcset="docs/assets/rustsram-banner.svg">
  <img src="docs/assets/rustsram-banner.gif" alt="RustSRAM pipeline: TOML memory specifications and IHP SG13G2 PDK kits feed array tiling, drawn transistor-level periphery, detailed routing, and KLayout/ngspice verification to emit GDS, LEF, SPICE, Verilog, and Liberty views" width="1200">
</picture>

## Why RustSRAM

Open-source silicon flows typically depend on a fixed catalog of prebuilt SRAM hard macros (which lock designers into a handful of aspect ratios and pinouts), slow Python compilers (`OpenRAM`), or sea-of-gates flip-flop arrays that burn excess area and power. **RustSRAM** compiles arbitrary single-port (`1rw`), dual-port (`2rw`), simple two-port (`1r1w`) SRAMs and multi-port (`NrMw`) register files across **IHP SG13G2**, **SKY130A HD**, and **GF180MCU D 7T 5V0** in 100% pure Rust:

- **Beats IHP SG13G2 Prebuilt Macros Across Every Measured Metric (0 Losses)**: Under identical flat Magic capacitance extraction and IHP PSP103 `ngspice` simulation, RustSRAM's drawn transistor-level periphery wins **94 / 94** measured single-port metrics across 16 sizes (`64×64` to `4096×16`; `14` of `108` table cells remain unmeasured/`unverified`) and **58 / 58** measured two-port metrics across all 10 prebuilt sizes (`64×22` to `1024×32`; `2` of `60` cells unmeasured): **−2.7% to −39.3%** smaller area, **−8.8% to −42.2%** shorter slow-corner cycle time, **−4.7% to −38.9%** lower read energy, **−3.3% to −56.9%** lower write energy, and **−5.6% to −53.9%** lower leakage. *(No direct OpenRAM timing/area benchmark is claimed.)*
- **3-PDK Self-Sufficient Native Backend (`legacy_tool_calls == 0`) &amp; 256-Kbit Scale**: Compiles, verifies, and characterizes 3-corner Liberty across **IHP SG13G2**, **SKY130A HD**, and **GF180MCU D** using strictly native `RustDRC`, `RustLVS`, `RustRCX`, `RustSim`, and `RustSpice` OSDI (set `RUSTSRAM_OSDI_DIR` when precompiled `.osdi` models live outside the PDK tree; `0` routing failures, `0` DRC/antenna, LVS/Sim pass, same-extraction IHP Liberty within **`0.012%` `t_acc` / `0.149%` `t_setup` / `0.045%` `t_hold` / `0.555%` slew** vs `ngspice-47`). Scales up to banked **`8192×32` (256 Kbit) mux-8** compilation, routing, and main DRC (`0` routing failures, `0/103` `RustDRC`, bit-exact `4.85 MiB` GDS; full large-macro characterization and dynamic verification remain separate tracks).
- **Automatic `--infer-sram` RTL-to-GDS Integration**: Couples directly to `rustsys synth --infer-sram` inside `rusteda flow run`, automatically replacing behavioral SV-2017 memory arrays with DRC/LVS-clean compiled hard macros (**`24.55×`** fewer stdcells / `8.27×` smaller area on `sv_sram_soc` [`15/15 PASS`]; **`81.1×`** fewer stdcells / `127.7×` lower VCD power on `memory_top` [`16/16 PASS`]).
- **Drawn Transistor-Level Periphery on Bitcell Pitch**: Synthesizes custom DRC/LVS-clean transistor layouts (`rs_pm` bitline precharge/mux, `rs_rm` NMOS write drivers, `rs_sa` dual-rail self-timed sense amplifiers, `rs_rep4`/`rs_rep8` replica timing columns) directly on the bitcell array pitch—eliminating the area and power overhead of standard-cell peripheries.
- **Smaller Register Files Than Synthesized Logic**: Compiled multi-port register files cut macro outline area by **4.3% to 32.5%** (`0.675×` at `32×32 2r1w`) and cell area by **14.3% to 37.7%** compared against `RustSys` synthesis (assuming 65% utilization) across every tested spec `≥ 128` bits.
- **Adversarially Verified Physical & Functional Signoff**: All **26 / 26** drawn scoreboard macros (16 single-port + 10 two-port) and **10 / 10** out-of-distribution non-official macros (odd bitwidths `13`–`36`, mux `1`–`8`, `1rw`/`2rw`/`1r1w`/`3r1w`) pass all five KLayout PDK decks (`main` 579 rules, `maximal` 265 rules, `antenna` 31 rules, `density`, and strict-port `LVS`) with **100% defect-control rejection**. Critical-path post-layout Magic + PSP103 `ngspice` verification spans `1rw`, `2rw`, and `1r1w` (`≤ 1.28%` 5-corner timing delta vs. whole-macro simulation). All **14** reference macros pass all **8** `rustsram release` gates, and two compiled `1024×32` macros closed the full `RustEDA` Ibex RTL-to-GDS flow (`114/114` steps, 0 DRC/antenna, device-for-device LVS, 0 TT/SS timing violations).
- **Daemonless `RustEDA` Workspace Contract & Self-Documenting CLI**: Shares `rusteda-workspace` and `rusteda-compute` from `RustEDA-Common` with `--base-rev` optimistic concurrency, `rusteda.v1` JSON envelopes, SHA-256 manifests, built-in `rustsram schema` / `rustsram init-spec` starter generators, and unified global `--device <auto|cpu|gpu|metal|cuda>` (default `auto`, honoring `$RUSTEDA_DEVICE`, propagated cleanly to native child engines without thread oversubscription), `--threads 0` (all logical CPUs), `-w`/`--workspace` accepted before or after any subcommand, and `--format <text|json>`.

---

## Scoreboard Summary vs. IHP SG13G2 Prebuilt Macros

All measurements use the identical extraction (`magic` flat, C-only), simulator (`ngspice` + PSP103), corners (`slow`/`typ`/`fast`), and stimulus harness in [`bench/scoreboard/`](bench/scoreboard/) on Apple M6 (**100% CPU / 0% GPU** for macro compilation and native verification). Compiled read/write energy comes from the **untied whole-macro netlist**. Smaller is better everywhere; unmeasured cells are reported honestly as `unverified`.

| Scoreboard | Measured Better | Equal / Worse | Unverified | Area Delta | Slow Cycle Delta | Read / Write Energy Delta | Typ / Fast Leakage Delta | KLayout DRC+LVS |
| --- | ---: | ---: | ---: | --- | --- | --- | --- | --- |
| **[1P SRAM (16 sizes, `64×64`–`4096×16`)](docs/scoreboard.md)** | **94 / 94** | **0 / 0** | 14 | **−2.7% to −34.2%** | **−8.8% to −42.2%** | **−10.1% to −38.9%** / **−3.3% to −42.2%** | **−6.8% to −34.6%** / **−5.6% to −33.1%** | **16 / 16 PASS** (80/80 gates) |
| **[2P SRAM (10 sizes, `64×22`–`1024×32`)](docs/scoreboard_2p.md)** | **58 / 58** | **0 / 0** | 2 | **−9.2% to −39.3%** | **−13.0% to −40.0%** | **−4.7% to −38.9%** / **−12.8% to −56.9%** | **−8.0% to −53.6%** / **−7.1% to −53.9%** | **10 / 10 PASS** (50/50 gates) |

### Selected Single-Port & Two-Port Macro Comparisons (RustSRAM / Prebuilt)

| Macro | Area (µm²) | Slow Cycle (ns) | Read Energy (pJ) | Write Energy (pJ) | Typ Leakage (µW) | Compile Time (M6) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| **1P `64×64`** | **33,230** / 50,489 (−34.2%) | **5.00** / 5.60 (−10.7%) | **20.41** / 28.89 (−29.4%) | **21.57** / 37.31 (−42.2%) | **0.427** / 0.599 (−28.8%) | **1.1 s** |
| **1P `512×32`** | **70,502** / 79,720 (−11.6%) | **5.20** / 7.00 (−25.7%) | **17.34** / 24.58 (−29.5%) | **23.47** / 29.49 (−20.4%) | **0.580** / 0.719 (−19.3%) | **9.0 s** |
| **1P `1024×32`** | **136,442** / 140,183 (−2.7%) | **5.80** / 7.95 (−27.0%) | **27.23** / 31.86 (−14.5%) | **37.02** / 38.28 (−3.3%) | **1.016** / 1.186 (−14.3%) | **16.7 s**¹ |
| **1P `1024×64`** | **245,723** / 263,946 (−6.9%) | **6.80** / 7.95 (−14.5%) | **36.39** / 59.54 (−38.9%) | **54.21** / 72.58 (−25.3%) | **2.126** / 2.280 (−6.8%) | — |
| **1P `4096×8`** | **131,966** / 146,413 (−9.9%) | **7.60** / 9.60 (−20.8%) | **17.99** / 23.84 (−24.5%) | **24.84** / 28.12 (−11.7%) | **1.083** / 1.225 (−11.5%) | — |
| **2P `64×32`** | **32,320** / 52,621 (−38.6%) | **4.65** / 5.70 (−18.4%) | **10.31** / 16.88 (−38.9%) | **9.52** / 22.07 (−56.9%) | **0.293** / 0.628 (−53.4%) | **0.6 s** |
| **2P `512×32`** | **134,873** / 150,650 (−10.5%) | **4.95** / 7.35 (−32.7%) | **20.82** / 28.29 (−26.4%) | **24.63** / 32.99 (−25.3%) | **1.183** / 1.379 (−14.2%) | **1.8 s** |
| **2P `1024×32`** | **239,991** / 264,167 (−9.2%) | **5.95** / 8.25 (−27.9%) | `unverified` / 38.41 | `unverified` / 43.31 | **2.097** / 2.279 (−8.0%) | **2.1 s** |

¹ Timed on `specs/sram_1024x32_mux4_bit_ce.toml` (`393.12 × 338.10 µm`, 4 words/row, Ibex macro slot). See [Benchmarks & Verification Receipts](docs/benchmarks.md) for register-file vs. `RustSys` tables, all 14 released macros, and full verification logs.

### Out-of-Distribution Generalization & Multi-Port Critical-Path Signoff

Outside the IHP SG13G2 prebuilt catalog, **10 / 10** non-official specs (`128×13`, `256×19`, `128×32`, `64×128`, `512×36`, `2048×16`, `128×6` mux1, `2rw 128×15`, `1r1w 256×16`, and `3r1w 24×17` regfile) pass all five KLayout DRC/LVS decks and gate-level equivalence with **100% defect-control rejection**. Post-layout Magic + PSP103 `ngspice` `--critical-path` verification works across every SRAM port mode:

| Macro (Port Mode) | Configuration | Area (µm²) | Reduction (MOS) | 5-Corner Post-Layout SPICE | Whole vs. Critical Parity (`sram_reduction`) |
| --- | --- | ---: | ---: | --- | --- |
| `ood_1p_128x13_mux4` (`1rw`) | 128×13, mux 4, bit, CE (drawn) | 12,416 | critical path | **7/7 PASS** (`660/660`, ctrl rejected) | — |
| `ood_2p_128x15_mux4` (`2rw`) | 128×15, mux 4, bit (drawn) | 28,239 | `26,788 → 4,422` (**6.06×**) | **7/7 PASS** (`1,040/1,040`, ctrl rejected) | `sram2p_64x8_mux4`: **≤ 0.78%** (5 corners) |
| `ood_1r1w_256x16_mux4` (`1r1w`) | 256×16, mux 4, byte, CE | 43,635 | `51,772 → 4,950` (**10.46×**) | **7/7 PASS** (`600/600`, ctrl rejected) | `sram1r1w_64x8_mux4`: **≤ 1.28%** (5 corners) |

Full 10-macro OOD table and per-corner parity deltas: [Benchmarks & Verification Receipts §5](docs/benchmarks.md#5-out-of-distribution-ood-generalization-multi-port-critical-path-verification).

---

## Architecture & Crate Graph

| Crate | Responsibility |
| --- | --- |
| `rustsram-spec` | Declarative TOML memory specs (`1rw`, `2rw`, `NrMw`, bit/byte masks, mux, chip enable), SHA-256 release manifests, and `rusteda.v1` JSON schemas. |
| `rustsram-tech` | Pinned IHP SG13G2, SKY130A HD, and GF180MCU D 7T 5V0 technology rules, metal/via stacks, integer geometry, and PDK SHA-256 binding checks. |
| `rustsram-cells` | PDK standard-cell & SRAM bitcell kit ingestion, parametric GDSII device generator, and drawn periphery cells (`rs_pm`, `rs_rm`, `rs_sa`, `rs_rep4`, `rs_rep8`). |
| `rustsram-gen` | Architectural netlist synthesis, array/periphery floorplanning & placement, negotiation-based multi-layer detailed router, and power-grid generation. |
| `rustsram-views` | Hierarchical GDSII streamout, abstract LEF with exact pin/OBS geometry, SPICE/CDL netlists, and behavioural + gate-level Verilog emission. |
| `rustsram-char` | Post-layout characterization with RustSpice or ngspice, generating `typ` / `slow` / `fast` NLDM Liberty and measuring periphery drive candidates against timing budgets. |
| `rustsram-verify` | Native RustDRC, RustLVS, RustRCX, RustSim, and RustSpice integration, with defect-control injection and a referee backend for the PDK tools. |
| `rustsram-cli` | Unified `rustsram` CLI (`schema`, `init-spec`, `init`, `compile`, `verify`, `characterize`, `release`, `status`) on `rusteda-workspace` with global `--device auto`, `--threads 0`, `-w`, and `--format <text|json>`. |

See [Architecture](docs/architecture.md), [Drawn Periphery](docs/drawn-periphery.md), and [CLI & Workspace Guide](docs/cli.md).

---

## Quick Start

The example uses Rust `1.100.0` and an installed IHP SG13G2 PDK (`RUSTSRAM_PDK_ROOT`). The default referee backend uses `klayout`, `magic`, `ngspice`, and `iverilog`. Select `--backend native` on `verify` or `characterize` to use the RustEDA tools on `PATH`.

```sh
# Build the release CLI
cargo build --release -p rustsram-cli

# Inspect spec.toml schema and generate a validated starter specification
./target/release/rustsram schema
./target/release/rustsram init-spec --pdk ihp-sg13g2 --words 1024 --bits 32 \
  --ports 1rw --column-mux 4 --write-mask bit --chip-enable --out spec.toml

# Point to your IHP SG13G2 PDK checkout
export RUSTSRAM_PDK_ROOT=/path/to/ihp-sg13g2

# Initialize a revisioned workspace and compile a 1024x32 single-port SRAM (-w works before or after subcommands)
./target/release/rustsram init -w .work/ws
./target/release/rustsram -w .work/ws compile --base-rev rev0 --spec spec.toml

# Characterize & verify using the native RustEDA stack (--device auto & --threads 0 default)
./target/release/rustsram -w .work/ws characterize --base-rev rev1 \
  --macro sram_1024x32_1rw_mux4 --backend native --device auto --threads 0
./target/release/rustsram -w .work/ws verify --base-rev rev2 \
  --macro sram_1024x32_1rw_mux4 --backend native --device auto --threads 0

# Inspect status in human-readable text or package a verified release bundle
./target/release/rustsram -w .work/ws status --format text
./target/release/rustsram -w .work/ws release --base-rev rev3 \
  --macro sram_1024x32_1rw_mux4 --out .work/releases

# Run offline unit tests (no PDK required)
cargo test --workspace
```

---

## Honest Scope & Known Limits

- **PDK scope**. IHP SG13G2 is the established release target. SKY130A HD and GF180MCU D 7T 5V0 have built-in technology bindings. The opt-in `phase9` tests track signoff and Liberty parity across the installed tools and PDKs.
- **Large macros**. The drawn 8192×32 mux-8 generator uses banked row decoding and shared address spines. Its compile gate checks deterministic GDS, LEF, Verilog, SPICE, and CDL output and runs native main DRC. Full 2048×64 and 8192×32 SPICE timing and energy remain `unverified`, as does untied whole-macro energy for `1P 4096×16` and `2P 1024×32`.
- **Verification scope**. Release evidence comes from the configured open-source rule decks and simulators. The checks cover layout rules, connectivity, circuit behavior, and Liberty timing.

## License

Apache-2.0 — see [LICENSE](LICENSE). External PDKs, prebuilt reference macros, rule decks, and verification tools retain their own licenses and are invoked strictly as black-box inputs.
