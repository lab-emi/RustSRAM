# Phase 0: facts and harness

What was measured on the installed PDK before the SRAM generator was written, and the
decisions that follow. PDK: IHP SG13G2 open PDK v0.3.0, commit
`5cccb161f7492697cfa52eb14dc03beb00bdca9e`. Tools: KLayout 0.30.12, magic 8.3.685,
ngspice 47 (PSP103 through OSDI), netgen 1.5.325, Icarus Verilog 13.

Status of the phase-0 exit conditions of the [plan](development-plan.md):

| Exit condition | Status |
|---|---|
| Bitcell route decided and documented | done: reuse the PDK's bitcell kit (below) |
| Harness passes the prebuilt macros and rejects every control | partly: see "The prebuilt macros in the decks" |
| Baseline numbers for the first three prebuilt macros | one of three (1P 64x64); see "Baseline" |

## Bitcell route: reuse the PDK kit

The PDK ships no standalone bitcell, but every prebuilt memory GDS contains the same kit
cells. The description in `tech/ihp-sg13g2.toml` (`[bitcell_kit]`) takes them from
`libs.ref/sg13g2_sram/gds/RM_IHPSG13_1P_64x64_c2_bm_bist.gds`, pinned by SHA-256.

**Experiment.** `crates/rustsram-verify/examples/kit_array.rs` builds an array of kit
blocks that the PDK did not ship (32 rows by 4 columns), with stubs on its bitlines and
word lines, and runs the PDK decks on it:

| Check | Result |
|---|---|
| DRC main (579 rules) | 0 violations |
| DRC maximal (265 rules) | 0 violations |
| DRC antenna (31 rules) | 0 violations |
| DRC density | `AFil.g` x1 and chip-level density rules: the outline is 15 by 38 um, see the note |
| LVS against a netlist of six-transistor cells | match |
| Control: one cell on the wrong row | rejected |
| Control: bitlines of one cell swapped | rejected |
| Control: one edge cell missing from the netlist | rejected |

Note on density: `AFil.g` (minimum global Activ density) and the per-layer minimum
densities are properties of a chip, not of a macro. They are listed as chip-level in the
technology description and reported as such, never counted as passed; the measurements
behind that for `AFil.g` are under "The prebuilt macros in the decks".

**Decision.** Arrays are tiled from the kit. No custom bitcell is drawn for SG13G2.

### Kit facts

Lengths in um, from the origin of a block.

| Item | Value |
|---|---|
| Block `RM_IHPSG13_1P_BITKIT_16x2_SRAM` | 2 columns by 16 rows plus 4 well taps; outline (-0.15, -1.435) to (5.77, 17.485) |
| Block pitch | 5.62 by 18.14 |
| Cell pitch | 2.81 by 1.07 (3.0067 um2 per bit) |
| Bitlines (Metal2, 0.2 wide) | x = 0.905 (true, col 0), 1.905 (complement, col 0), 3.715 (complement, col 1), 4.715 (true, col 1); all Metal2 lines end at y = -1.41 |
| Word lines (Metal3, 0.2 wide) | y = 1.07 k; they end at x = -1.505 in the edge cell |
| Supply rows (Metal3, 0.28 wide) | VDD at y = -0.535 + 2.14 k, VSS at y = 0.535 + 2.14 k; they reach the outline at x = -1.61 |
| Edge `..._16x2_EDGE_LR` | at x = 0 and, mirrored, at the right end; outline from x = -1.61; holds a well strip from -1.61 to -0.83 |
| Power `..._16x2_POWER_ramblk` | spans two blocks (11.24); Metal4 straps VSS x = 0.16..2.97, VDD x = 5.78..8.59, y = -1.41..17.485, cut to the Metal3 rows |
| Corner, top/bottom edge and tap cells | empty |
| Layers used over the array | Metal1 to Metal3 fully, Metal4 half (straps), Metal5 free |
| Marker | `SRAM` (25/0) over the outline |

Devices (from the PDK's CDL): six transistors, nmos w = 0.30 l = 0.13 for pull-down and
access, pmos w = 0.15 l = 0.13. Three marker resistors per cell make the bitlines and the
word line chains of segments: the LVS deck extracts them as `res_metal2` and `res_metal3`,
0.264 ohm, w = 0.2 l = 0.6. Cells of odd rows are mirrored top to bottom, cells of odd
columns left to right; the netlist writer (`rustsram_views::spice::kit_array`) swaps the
`BOT`/`TOP` and `LWL`/`RWL` pins accordingly. An edge cell holds two dummy nmos per row.

Stability of the kit cell with the PDK's mismatch models (50 samples per corner, 20 fF
bitlines; `bench/prebuilt/scripts/bitcell_mc.py`): read noise margin 180 +- 9 mV at the
slow corner, 203 +- 9 mV typical, 217 +- 9 mV fast; no read disturb and no write failure
in any sample. A sample count, not a yield.

### Two-port kit facts (for phase 1C; measured, not used yet)

Read on 2026-11-11 from `RM_IHPSG13_2P_64x32_c2.gds` with `scripts/kit/cells.py`, `pins.py`
and `place.py`. The ten prebuilt two-port macros are built from a second kit with the same
structure as the one-port kit.

| Item | Value |
|---|---|
| Cell `RM_IHPSG13_2P_BITKIT_CELL` | eight transistors, two read/write ports `A` and `B`: nmos pull-down w = 0.60 (two fingers), four access nmos w = 0.30, pmos w = 0.15, all l = 0.13; six marker resistors (two bitlines and one word line per port) |
| Cell pitch | 4.42 by 1.23 (5.44 um2 per bit; one-port kit: 3.01) |
| Block `RM_IHPSG13_2P_BITKIT_16x2_SRAM` | 2 columns by 16 rows, tap cells above and below; outline (-0.545, -1.515) to (9.35, 19.97); cells at x = 2.21 and 6.63, y = 1.23 k; even rows unmirrored, odd rows mirrored top to bottom; columns are not mirrored |
| Block pitch | 8.84 by 20.7 (the top/bottom edge cell is placed at y = 20.7) |
| Bitlines (Metal2, 0.2 wide), x from the block origin | column 0: `B_BLT` 0.49, `A_BLT` 1.145, `B_BLC` 3.275, `A_BLC` 3.93; column 1: 4.42 more each. Pins at y = -1.49 and 19.94 |
| Supplies in a cell (Metal2, vertical) | `VDD` at the cell centre, `VSS` 0.575 to either side |
| Word lines (Metal3, 0.2 wide) | per row, 0.41 above (`A`) and below (`B`) the row centre in even rows, the other way round in odd rows; pins at x = -0.18..0.02 and 8.82..9.02 |
| Metal3 `VSS!` | a line through every row centre |
| Array of a prebuilt macro (`RM_IHPSG13_2P_MATRIX_16x64`) | blocks at pitch 8.84 from x = 0; `..._16x2_EDGE_LR` at x = 0 and mirrored at the right end (2.27 wide, outline from x = -1.725, word-line pins `A_WL<k>`, `B_WL<k>` on Metal3 from x = -1.725 to 0.18); one `..._16x2_POWER_ramblk` per two blocks (pitch 17.68) |
| Power cell | two Metal4 straps, y = -1.49..19.97: x = 0..4.42 is ground (Via3 to the Metal3 line of every row centre), x = 8.84..13.26 is power (Via3 to the Metal3 bar of the tap row at y = -1.275..-0.975, labelled `VDD` in the edge cell) |
| Other kit cells | `..._CORNER`, `..._TAP`, `..._16x2_EDGE_TB` and `..._16x2_CORNER` (empty) |

Both `1r1w` and `2rw` of the plan can use this cell: there is no separate eight-transistor
cell with a read buffer in the PDK. The prebuilt two-port macros have a read/write port
on each side (`A_*`, `B_*` with `WEN` and `REN` each).

## The prebuilt macros in the decks

Run with `scripts/deck/drc.sh` and `scripts/deck/lvs.sh` (the decks called directly with
the switches the PDK's own runner sets).

| Macro | Check | Result |
|---|---|---|
| 1P 64x64 | DRC main (579 rules) | 8 x `metal1_pin_Offgrid` |
| 1P 64x64 | DRC maximal (265 rules) | 0 |
| 1P 64x64 | DRC antenna (31 rules) | 0 |
| 1P 64x64 | DRC density | `M5.j`, `TM1.c`, `TM2.c` (chip-level) |
| 1P 64x64 | LVS, PDK deck and shipped CDL as they are | do not match |
| 1P 1024x32 | LVS with the prepared deck and netlist of the RustEDA integration (`integration/ibex_sg13g2_ez130/prepare_sram_lvs.py` in the superproject) | match |
| 1P 64x64 | magic extraction against the CDL | same device counts and total widths (25,957 nmos, 18,098 pmos, 12,689 marker resistors) |

Activ density over the outline of the eighteen prebuilt one-port macros (Activ area over
bounding box, KLayout; the density deck reports the same quantity as `AFil.g`, minimum
35 %):

| Macro | Outline (um) | Activ |
|---|---|---|
| 256x8 | 236.8 by 74.3 | 40.58 % |
| 64x64 | 784.5 by 64.6 | 40.86 % |
| 512x8 | 236.8 by 110.6 | 38.22 % |
| 256x16 | 236.8 by 119.0 | 37.80 % |
| 256x32 | 416.6 by 119.0 | 37.04 % |
| 256x64 | 784.5 by 119.0 | 36.87 % |
| 256x48 | 596.5 by 119.0 | 36.74 % |
| 1024x8 | 146.9 by 336.7 | 36.34 % |
| 512x16 | 236.8 by 191.6 | 36.15 % |
| 512x32 | 416.6 by 191.6 | 35.29 % |
| 512x64 | 784.5 by 191.6 | 35.08 % |
| 1024x16 | 236.8 by 336.7 | 35.01 % |
| 4096x8 | 236.8 by 618.5 | **34.35 %** |
| 1024x32 | 416.6 by 336.7 | **34.07 %** |
| 1024x64 | 784.5 by 336.7 | **33.83 %** |
| 4096x16 | 416.6 by 618.5 | **33.40 %** |
| 2048x64 | 784.5 by 626.9 | **33.06 %** |
| 8192x32 | 1520.2 by 618.5 | **32.94 %** |

One block of the bitcell kit is 30.9 % Activ over its pitch; the standard cells are 34 to
38 % (a filler cell 10 to 28 %). The density deck run on 1024x32 and on 2048x64 reports
`AFil.g` for both, next to `M5.j`, `TM1.c` and `TM2.c`. A macro that is mostly array cannot
meet the rule, and the foundry's own do not: `AFil.g` is listed as a chip-level rule in the
technology description, reported with every record and never counted as passed. Its upper
bound `AFil.g1` (55 %) remains a macro rule.

Consequences for the harness:

* The foundry macros are not clean in the open main deck: eight off-grid pin shapes. A
  harness that demands zero findings would reject the reference. The findings of a
  prebuilt macro are recorded as its own baseline, not waived for generated macros.
* The shipped CDL does not match the layout in the open LVS deck without the overlay of
  the integration. Generated macros do not need it: their netlist is written in the form
  the deck extracts (see the kit facts).
* Not done: the 18 one-port macros have not all been run, and no injected-defect control
  has been run on a prebuilt macro. This exit condition is open.

## Parasitic extraction

The open PDK has no signoff extractor for a transistor-level netlist of a macro. The
post-layout simulation gate uses magic (flat extraction, node-to-substrate and coupling
capacitance, no wire resistance) and ngspice with the PDK's PSP models. The record of
every simulation states this scope. Consequences:

* word-line and bitline RC delay is missing from every number;
* the extracted device counts and widths of a prebuilt macro equal its CDL, so the
  extractor does see the kit cells as the devices they are.

Wire resistance (magic `extresist` or a KLayout-based extractor) is the open item.

## Baseline: the prebuilt macros simulated

Harness: `bench/prebuilt/` (scripts, configuration, `results.json`). Method in
`results.json` under `method`, its deviations under `deviations`. In short: magic
extraction, ngspice with one PSP instance per extracted finger, ideal supplies and
inputs, an 18-cycle stimulus checked against a Python model, the macro's own Verilog
model and the state of every bitcell.

Whole-macro runs of the 64x64 macro (44,055 transistors) take 3 to 13 minutes per clock
cycle on a loaded host, so most runs use a reduced netlist: the fan-in cone of two or four
output bits, with removed gates replaced by linear capacitors (`cone_netlist.py`).
Against a whole-macro run at the typical corner the four-bit cone differs by 3 ps in
clock-to-output and by 1 % in extrapolated energy.

`RM_IHPSG13_1P_64x64_c2_bm_bist`, area 50,489 um2:

| Quantity | Corner | Simulated | Liberty of the PDK |
|---|---|---|---|
| Shortest clock period | slow (ss, 1.08 V, 125 C) | 5.55 ns passes, 5.50 ns fails | - |
| Clock to output | slow | 5.54 ns | 5.18 ns |
| Clock to output | typical (tt, 1.20 V, 25 C) | 3.45 ns | 3.09 ns |
| Energy per read | typical | 28.9 pJ | 39.1 pJ |
| Energy per write | typical | 37.3 pJ | 50.5 pJ |
| Leakage | typical | not usable: the open model cards leak about ten times the Liberty value | 0.0495 uW |

The period scan and the clock-to-output values are from the four-bit cone; the energy is
the whole-macro value extrapolated from the two- and four-bit cones. The campaign was
interrupted (host restart on 2026-11-11): the whole-macro runs at the slow corner, every
fast-corner run and the runs of the second macro (2P 64x32) did not finish, and the third
macro (1P 8192x32, 1.6 million transistors) was not simulated. `results.json` holds what
finished; unfinished quantities are written there as `unverified`.

These numbers are the yardstick for phase 1B. They carry the deviations listed in
`results.json`: no wire resistance, ideal supplies, start from an imposed state.
