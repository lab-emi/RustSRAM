# RustSRAM development plan

Written 2026-11-10. This is a plan: nothing in it is implemented yet.

## Goal

RustSRAM is the memory compiler of [RustEDA](https://github.com/lab-emi/RustEDA).
From one specification it writes a register file or an SRAM macro with every
view a digital flow needs (GDS, LEF, SPICE netlist, Verilog model, Liberty),
and it reruns its own checks whenever the PDK changes.

The long-term target is every open PDK that can be taped out. The first phase
is IHP SG13G2.

## What a compiled macro claims

A macro is released only when all of the following hold for the PDK revision
named in its manifest:

- the PDK's open DRC decks report no violation;
- the PDK's open LVS deck matches the layout against the netlist RustSRAM wrote;
- post-layout simulation reads and writes correctly at every corner the PDK
  models, and with device mismatch;
- the Verilog model and the Liberty file agree with that simulation.

A macro does **not** claim silicon. Latch-up, electromigration, IR drop, yield
and ageing are not established by these checks. Every release says so, and
users tape out at their own risk. A check whose tool is missing is recorded as
`unverified`, never as passed.

## Performance target

For every memory macro IHP ships prebuilt in SG13G2, the RustSRAM macro of the
same words, width and ports is to be better on each of these, measured after
layout:

| Metric | Measured as |
|---|---|
| Maximum clock frequency | shortest cycle at which every read and write is correct, at the slow corner |
| Area | macro area, and bits per µm² |
| Dynamic energy | energy per read and per write access, at the typical corner |
| Leakage | static power with the clock stopped, at the typical and the fast corner |

How the comparison is kept honest:

- **Same method on both sides.** The prebuilt GDS and the compiled GDS go
  through the same extraction, the same simulator, the same corners
  (1.08 V / 125 °C, 1.20 V / 25 °C, 1.32 V / −55 °C) and the same stimulus.
  Numbers from IHP's Liberty files are reported beside them, not used as the
  baseline.
- **Same function.** Most prebuilt macros carry a bit mask and a BIST
  interface (`_bm_bist`). A compiled macro is compared with the same features,
  or the difference is stated in the result.
- **A scoreboard, not a slogan.** Results are published per macro and per
  metric, losses included. "Better than the prebuilt macros" is said only for
  the macros and metrics where the measurement shows it.

What the baseline looks like, from the PDK's Liberty files (v0.3.0): the
one-port 1024 × 32 macro is 140,183 µm² (4.28 µm² per bit), the 8192 × 32 one
939,915 µm² (3.59 µm² per bit), the two-port 1024 × 32 one 264,167 µm². At
these densities the area target cannot be met with a bitcell drawn to logic
rules; it needs the PDK's bitcell kit or a cell of the same class. That makes
the bitcell decision of phase 0 the first thing the target depends on. If the
kit cannot be reused, the area target is dropped for SRAM and said so, and the
other three remain.

The target applies to SRAM. Register files have no prebuilt counterpart; they
are measured against the same memory synthesised from RTL.

## Scope of phase 1

### Products

| Product | Storage | Use |
|---|---|---|
| Register file | latches or flip-flops from the PDK's standard cells | up to a few kilobits, many ports, any PDK with a cell library |
| SRAM | 6T and 8T bitcells | kilobits to megabits |

### Port configurations

| Name | Ports | Product |
|---|---|---|
| `1rw` | one read/write port | SRAM |
| `1r1w` | one read port, one write port, separate clocks allowed | SRAM (8T), register file |
| `2rw` | two read/write ports (true dual port) | SRAM |
| `NrMw` | N read ports, M write ports | register file |

Options on every configuration: word count, word width, column multiplexing,
bit or byte write mask, registered or unregistered read data, chip enable.
Read-only memories, CAMs and built-in self-test are out of scope for phase 1.

## What is known about SG13G2

Read from IHP-Open-PDK v0.3.0 (`5cccb161`, Apache-2.0) on 2026-11-10. Each
point decides part of the plan and is confirmed again in phase 0.

- The PDK ships 28 prebuilt memory macros (`sg13g2_sram`, one- and two-port)
  but no generator.
- Their GDS contains a bitcell kit (`RM_IHPSG13_1P_BITKIT_*`), with a cell
  `…_CELL_SUB` of 1.76 × 1.99 µm; how many bits one such cell holds is not
  checked yet.
- The open KLayout DRC deck exempts shapes under the `SRAM` marker layer
  (25/0) from part of the logic rules, and the LVS deck has SRAM helpers. A
  bitcell drawn to tighter rules is therefore checkable with open tools, which
  is not the case for SKY130.
- DRC (including antenna and density) and LVS run in KLayout.
- The ngspice models of the low-voltage MOS devices come with corner and
  mismatch libraries.

Not yet known: whether the bitcell kit may be reused in new arrays under the
rules the deck applies to it, which parasitic extractor is accurate enough,
and how the prebuilt macros behave in our own simulation.

## Architecture

One Rust workspace, built like the other RustEDA modules: no daemon, layout
coordinates in integer database units, explicit memory and work budgets, and
reference tools used only as executables.

| Crate | Responsibility |
|---|---|
| `rustsram-spec` | The specification, its validation and the derived organisation (rows, columns, banks) |
| `rustsram-tech` | One description per PDK: layers, rules the generators need, device names, leaf cells, check commands. Tied to a PDK revision by hash |
| `rustsram-cells` | Leaf cells: imported from the PDK or drawn by generators |
| `rustsram-gen` | Arrays, decoders, sense and write circuits, timing, power grid, pins |
| `rustsram-views` | GDS, LEF, SPICE, Verilog, Liberty |
| `rustsram-verify` | Runs DRC, LVS, extraction and simulation, with defect controls |
| `rustsram-char` | Characterisation into Liberty |
| `rustsram-cli` | `rustsram compile`, `verify`, `characterize`, `release` |

Rules that follow from what went wrong with existing compilers:

1. **The generator is never its own judge.** Every acceptance gate is a PDK
   deck or an independent simulator. Each gate also runs on a layout with an
   injected defect and must reject it.
2. **Nothing technology-specific in the generators.** A second PDK is a new
   `rustsram-tech` description and new leaf cells.
3. **A macro is bound to a PDK revision.** The manifest records the PDK
   commit, tool versions and the hash of every view.
4. **PDK updates are a regression run.** A new PDK tag recompiles the
   reference set and reruns every gate; the result table is published per PDK
   revision, failures included.
5. **Clean room.** Existing compilers are not read or translated. Their
   outputs may be compared as black boxes.

## Phases

Each phase ends when its exit criteria are met on recorded evidence.

### 0. Facts and harness

- Settle the three unknowns above.
- Run the PDK's DRC and LVS on two prebuilt macros and on defect controls, so
  the harness is trusted before it judges our own layouts.
- Build the baseline of the performance target: extract and simulate the
  prebuilt macros with the method that will later measure ours, starting with
  one small and one large one-port macro and one two-port macro.
- Fix the specification format and the manifest.

Exit: a documented decision on the bitcell route (reuse the PDK kit, or draw
6T and 8T cells to logic rules), a harness that passes the prebuilt macros and
rejects every control, and baseline numbers for the first three macros.

### 1A. Register files from standard cells

- Latch and flip-flop arrays with structured placement, decoders, read
  multiplexers and clock gating, built only from `sg13g2_stdcell`.
- All `NrMw` configurations.
- Every view, and the full set of gates.

Exit: a reference set of register files clean in DRC and LVS, correct in
post-layout simulation at all corners, and smaller than the same memory
synthesised from RTL by RustSys.

This comes first because it needs no custom cell, exercises every view and
gate, and carries over to any PDK with a cell library.

### 1B. Single-port SRAM

- Bitcell array with edge and tap cells, row decoder, word-line drivers,
  column multiplexer, sense amplifier, write driver, self-timed control with a
  replica path.
- One fixed small macro end to end first, then the parameters.
- Margins by simulation: read stability, write margin and sense offset across
  corners and mismatch.

Exit: for each of the PDK's 18 prebuilt one-port macros, the `1rw` macro of
the same size passes every gate, and the scoreboard of the four metrics is
published. The phase is not closed on a macro that loses a metric without a
stated reason and a decision to accept it.

### 1C. Two-port and dual-port SRAM

- `1r1w` with an 8T cell and `2rw` with a dual-port cell.
- Behaviour for simultaneous access to one address, defined in the Verilog
  model and checked in simulation.

Exit: both configurations pass every gate over a reference set, and the
PDK's 10 prebuilt two-port macros are on the scoreboard against the
configuration their ports correspond to (read from their views in phase 0).

### 1D. Characterisation, release and tracking

- Liberty from extracted simulation: timing, constraints, power, at the PDK's
  corners. Spot samples checked against direct simulation.
- `rustsram release`: the macro, its manifest and its evidence in one bundle.
- The PDK regression of rule 4.
- Use in RustEDA: one benchmark design implemented with compiled macros in
  place of the prebuilt ones.

Exit: a tagged release of the reference set, and one RustEDA RTL-to-GDS run
that uses it.

### 2. SKY130 and GF180MCU

SKY130 has foundry bitcells and open decks that do not cover them fully;
GF180MCU has prebuilt macros only. Register files port first on both.

### 3. Other open PDKs

As they gain decks and models that allow the same claims.

## Risks

| Risk | Handling |
|---|---|
| The PDK bitcell kit cannot be reused | Logic-rule 6T and 8T cells: larger, but clean by construction |
| Open parasitic extraction is too coarse for sense timing | Compare extractors on the prebuilt macro; keep timing margins explicit |
| Whole-macro simulation is too slow | Critical-path netlists checked against whole-macro runs on small sizes; RustSpice for scale |
| Mismatch models are optimistic | State the sigma level reached, not a yield |
| The PDK changes rules or cells | Rule 4; a release names the revisions it passed on |
| The prebuilt macros are tuned by the foundry and may not be beaten on all four metrics at once | Per-macro scoreboard; trade-offs chosen per metric and stated; no blanket claim |
| Our extraction flatters our own layout | The same extraction on both sides; cross-check a sample with a second extractor |
| No silicon | Stated in every release; IHP's open shuttles are the path to measured macros later |

## Open decisions

- Bitcell route for SG13G2 (phase 0).
- Whether the first SRAM release needs redundancy or a test interface.
- Which benchmark design carries the first compiled macros.
