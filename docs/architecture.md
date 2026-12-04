# Architecture & Crate Graph

RustSRAM is a clean-room, pure-Rust memory compiler (`#![deny(unsafe_code)]`) built around deterministic integer-DBU layout generation, PDK-agnostic generators driven by SHA-256-pinned technology files, and independent black-box verification with mandatory defect controls.

## Workspace Crate Graph

| Crate | Responsibility |
| --- | --- |
| `rustsram-spec` | TOML memory specification (`MemorySpec`), validation, derived array organization (`rows`, `columns`, `column_mux`), revisioned `Manifest`, and release-blocker evaluation. |
| `rustsram-tech` | Technology description (`Tech`): GDS layers, design rules, standard-cell roles & drive ratings, 1P/2P bitcell kit geometry, front-end MOSFET drawing rules, corner/mismatch definitions, and SHA-256 PDK file bindings. |
| `rustsram-cells` | Native GDSII & LEF readers/writers, leaf library importer, parametric transistor-level device generator (`draw.rs`, `drawn.rs`), and drawn periphery leaf cells (`rs_pm`, `rs_rm`, `rs_sa`, `rs_rep4/6/8/12`). |
| `rustsram-gen` | Structural generators for `NrMw` standard-cell register files (`regfile.rs`) and `1rw` / `2rw` / `1r1w` SRAMs (`sram.rs`), structured floorplanning & placement (`place.rs`), pin access analysis (`access.rs`), negotiated track routing (`route.rs`), power grid, and GatPoly density filler (`physical.rs`). |
| `rustsram-views` | Deterministic emitters for GDSII, LEF (with pin obstructions), SPICE/CDL netlists (including bitcell array chain orientations and drawn-cell subcircuits), behavioral & switch-level Verilog models, and gate-level testbenches. |
| `rustsram-verify` | Independent black-box acceptance gates with defect controls: KLayout DRC (main, maximal, antenna, density) and LVS, Icarus Verilog gate-level simulation with scattered cell delays, Magic flat parasitic extraction with probe-net identity verification, critical-path netlist reduction (`reduce.rs`), and 5-corner + Monte Carlo mismatch ngspice simulation. |
| `rustsram-char` | PDK Liberty reader (`liberty.rs`), Liberty writer (`model.rs`), post-layout SPICE characterization for SRAMs (`sram.rs`) and register files (`regfile.rs`), period scanning, constraint propagation, and drawn/bitcell leakage simulation. |
| `rustsram-cli` | Daemonless `rustsram` CLI (`init`, `compile`, `characterize`, `verify`, `status`, `release`) emitting `rusteda.v1` JSON envelopes over `rusteda-workspace` from `RustEDA-Common`. |

## Memory Architectures

### 1. Multi-Port Register Files (`product = "regfile"`)

- Supports arbitrary **`NrMw`** read/write port counts (verified up to `4r4w`), optional column multiplexing, bit or byte write masks, registered or combinational read outputs, and chip enable.
- Built exclusively from standard cells (`sg13g2_dlhrq_1` storage latches with clock gating via `sg13g2_lgcp_1`, read multiplexers, and structured column placement).
- Deterministic floorplan packs word rows tightly with alternating well orientations, vertical Metal4 power stripes, and 3-layer track routing (`Metal2`–`Metal4`).

### 2. Single-Port & Two-Port SRAMs (`product = "sram"`)

- **Bitcell array**: Tiles IHP SG13G2's 6T (`1rw`, `3.01 µm²/bit`) and 8T (`2rw` / `1r1w`, `5.44 µm²/bit`) `16×2` bitcell kit blocks (`RM_IHPSG13_1P_BITKIT_*` / `RM_IHPSG13_2P_BITKIT_*`) together with left/right edge cells and Metal4 power-strap blocks, verified DRC/LVS-clean at arbitrary array dimensions.
- **Drawn transistor-level periphery** (default for `1rw` and `2rw` with `column_mux >= 2`; see [Drawn Periphery](drawn-periphery.md)):
  - `rs_pm`: per-column PMOS precharge/equalizer + NMOS write multiplexer (`2.88 × 3.78 µm`).
  - `rs_rm`: per-column PMOS read multiplexer (`2.40 × 3.78 µm`).
  - `rs_sa`: buffered cross-coupled latch sense amplifier with mirrored output inverters isolating latch symmetry from router capacitance (`7.20 × 3.78 µm`, 6σ Monte Carlo offset `66–85 mV` across 5 corners).
  - `rs_rep<k>`: replica bitline discharge stacks (`4`–`12` cells) firing `SAE` without delay chains, terminating the word line immediately on sense completion.
- **Self-timed control & two-port isolation**: All inputs except chip enable are captured in latches open during idle/precharge so address decoding precedes the clock edge. For `2rw` macros, unselected columns float during accesses while `rs_pm`/`rs_rm` isolate bitlines, cutting dynamic energy below prebuilt macros across every measured size.
- **Technology-agnostic physical implementation**: Every routing width, spacing, via enclosure, minimum area, well cap, and GatPoly density filler (`[poly_fill]`, GFil.a–f) is read from `tech/ihp-sg13g2.toml` and verified by KLayout's full open rule decks.

## Verification & Defect-Control Principle

RustSRAM never acts as its own judge. Every release gate invokes an external reference tool on standard interchange files **and** runs an injected-defect control that the gate **must reject**:

| Gate | Tool | Defect Control (Must Reject) |
| --- | --- | --- |
| `drc_main` | KLayout (`ihp-sg13g2.drc`, 579 rules) | Metal spacing violation (`M3.b` / `M4.b`) |
| `drc_maximal` | KLayout (`sg13g2_maximal.drc`, 265 rules) | Under-minimum-area metal shape (`M2.d`) |
| `drc_antenna` | KLayout (`antenna.drc`, 31 rules) | Top-metal antenna plate (`Ant.b_*`) |
| `drc_density` | KLayout (`density.drc`) | Flooded metal density violation (`M4.k`) |
| `lvs` | KLayout (`sg13g2.lvs`) | Injected open and short in layout/netlist |
| `logic` | Icarus Verilog (3,000+ cycles + scattered delays) | Crossed storage/write drivers |
| `simulation` | Magic flat extraction + ngspice (5 corners + MC mismatch) | Pull-up drivers removed from an output pin |
| `model_agreement` | Liberty vs simulated delays & constraint windows | Stated clock-to-output delays shortened by 20% |

A check whose external tool is absent is recorded as `unverified` and blocks `rustsram release`.
