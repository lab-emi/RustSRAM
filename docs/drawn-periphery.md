# Drawn periphery: small-swing reads with a sense amplifier

Owner's decision of 2026-11-12: build drawn transistor-level periphery cells to remove the
energy and cycle-time losses of the scoreboard (`docs/scoreboard.md`), instead of accepting
them. This document records the design target, architecture, and measured state.

## Why

Measured on `rs_1p_256x8` (typical corner, untied run, `bench/scoreboard/energy_split.py`):
a read costs 10.5 pJ against the prebuilt macro's 7.46 pJ, and 6.7 pJ of it is the
precharge and its control:

| part | pJ |
|---|---|
| bitline recharge: every bitline pair of the row swings to the rail | 3.24 |
| enables of the tri-state precharge drivers (two `sg13g2_einvn_2` TE_B per column) | 1.84 |
| inside those drivers | 0.79 |
| the precharge tree | 0.85 |

The standard-cell library has no cell that precharges a bitline more cheaply than a tri-state
inverter, and no cell that senses a small swing. Holding the unselected columns (+17 to 29 %
energy) and stronger word-line or bitline drivers (slower) were measured and do not help.
The cycle losses of the 64-row arrays come from the chain of
standard-cell gates around a full-swing bitline (about 1 ns each from start to word line,
from bitline to report, from report to reset, at the slow corner).

## Target

* Read: the word line is on only until the selected bitline pairs have developed a
  differential of about 100 to 150 mV; a sense amplifier per bit resolves it. Bitline energy
  per read falls to roughly a tenth of the swing it has now (and so does the recharge).
* Precharge: three small PMOS per column (two pull-ups and an equaliser), one gate net per
  group of columns: a gate load of about 1 fF per device instead of 4.9 fF per TE_B pin.
* Write: NMOS pull-downs on the selected column only (through the column multiplexer), so a
  write switches the drivers of the bits it writes, not every column.
* Timing: a replica bitline sets when the sense amplifiers fire (no delay chain): a replica
  column whose bitline is discharged by k cells at once crosses the gate threshold when a
  data bitline has fallen by about VDD/(2k).
* Scoreboard goals, per size: read and write energy below the prebuilt macro's, and the
  shortest cycle at the slow corner below the prebuilt's, without giving up area or leakage.

## Layer rules used (IHP SG13G2 layout rules rev. 0.4, values in um)

| rule | value | | rule | value |
|---|---|---|---|---|
| Act.a Activ width | 0.15 | | Cnt.a contact width (exact) | 0.16 |
| Act.b Activ space | 0.21 | | Cnt.b contact space | 0.18 |
| Act.c drain/source extension | 0.23 | | Cnt.c Activ enclosure of contact | 0.07 |
| Act.d Activ area | 0.122 um2 | | Cnt.d GatPoly enclosure of contact | 0.07 |
| Gat.a GatPoly width | 0.13 | | Cnt.e contact on GatPoly to Activ | 0.14 |
| Gat.b GatPoly space | 0.18 | | Cnt.f contact on Activ to GatPoly | 0.11 |
| Gat.c end cap over Activ | 0.18 | | Cnt.g1/g2 pSD to/over contact | 0.09 |
| Gat.d GatPoly to Activ | 0.07 | | M1.a/b Metal1 width/space | 0.16/0.18 |
| Gat.e GatPoly area | 0.09 um2 | | M1.c/c1 enclosure of contact | 0/0.05 (two sides) |
| pSD.c enclosure of P+Activ in NWell | 0.18 | | M1.d Metal1 area | 0.09 um2 |
| pSD.d space to N+Activ in PWell | 0.18 | | NW.a/b NWell width/space | 0.62/0.62 |
| pSD.i enclosure of PFET gate | 0.30 | | NW.c NWell enclosure of P+Activ | 0.31 |
| pSD.j space to NFET gate | 0.30 | | NW.d NWell to N+Activ | 0.31 |
| pSD.a/b/k pSD width/space/area | 0.31/0.31/0.25 um2 | | NW.e/f NWell ties | 0.24/0.24 |
| LU.a/b distance to a substrate/NWell tie | 20 | | | |

N+ Activ is Activ outside pSD; a PFET is GatPoly over Activ inside pSD and NWell. The source
of these numbers is the PDK's own document (`libs.doc/doc/SG13G2_os_layout_rules.pdf`) and
the default values of its KLayout deck (`rule_decks/sg13g2_tech_default.json`); the decks
remain the judge.

## Integration: cells in the standard-cell rows (decided 2026-11-12)

The drawn periphery is a set of cells in the frame of the library's own cells (rails, ties,
n-well, p+ implant as `sg13g2_fill_1` draws them, `[devices.frame]` in the tech file), with
pins on Metal1 over routing grid points. The placer and the router treat them like library
cells, in the column zones where the tri-state drivers and the sensing gates stood:

| cell | per | content | width |
|---|---|---|---|
| `rs_pm` | column | PMOS precharge and equaliser on `PCHB`; NMOS write multiplexer on `WSEL` to `DW`/`DWB` | 2.88 um |
| `rs_rm` | column | PMOS read multiplexer on `RSELB` to `DL`/`DLB` | 2.40 um |
| `rs_sa` | bit | latch sense amplifier: PMOS isolation until `SAE`, cross-coupled latch, an enable NMOS per side | 4.32 um |
| `rs_rep<k>` | reference bitline | `k` replicas of the cell's read path, opened by `RWL` | 4.8 to 8.2 um |

A pitch-matched strip under the array was considered first and set aside: every vertical
connection would have had to fit the eight free Metal2 columns per kit block. The data
lines are precharged through the selected column (the read multiplexers follow the column
select, which the address latches settle before the clock edge), so the sense amplifier
needs no precharge devices of its own.

## Geometry constraints

The kit's columns repeat every 2.81 um (blocks of two columns, 5.62 um, mirrored; bitlines
on Metal2, 1.0 um apart within a column). A precharge cell is one column wide (2.81 um).
The sense amplifier and the write driver sit after the column multiplexer, one per bit,
`mux` columns wide (11.24 um at mux 4, 22.48 um at mux 8). Wells: the periphery rows
alternate NWell and PWell like standard-cell rows, so the drawn cells abut the standard
cells' rails (row height 3.78 um) or stand in their own band with their own ties.

## Milestones and acceptance

1. **Device generator** (`rustsram-cells`): one MOSFET or a row of them sharing diffusion,
   any width and finger count, contacts, Metal1 straps, implant and well; rules in the
   technology description. Accept: every generated variant (n/p, W 0.3 to 4 um, 1 to 8
   fingers) passes the PDK's main and maximal decks; an inverter and a NAND2 drawn with it
   match their netlists in LVS.
2. **Cells**: precharge/equaliser, read multiplexer (PMOS), write multiplexer and driver
   (NMOS), latch sense amplifier with its own precharge; each DRC- and LVS-clean alone,
   simulated with the kit's bitline load at five corners; the sense amplifier's offset by
   Monte Carlo on the PDK's mismatch models (accept: a 6-sigma offset below the designed
   differential).
3. **Replica timing**: the replica column (k cells on one replica word line, the rest a
   matched load), its detection and the sense enable; accept on the critical path at five
   corners with mismatch, every read correct, the differential at firing above the
   amplifier's 6-sigma offset.
4. **Macro**: the generator builds the drawn read/write path as an option, then by default
   once it beats the standard-cell one; every gate of `rustsram verify` passes; the
   scoreboard sizes are measured again.

## State (2026-12-04)

1. Device generator: done (`crates/rustsram-verify/tests/drawn_devices.rs`).
2. Cells: layout done, DRC and LVS clean alone and between library cells
   (`tests/drawn_periphery.rs`); sense-amplifier offset by Monte Carlo at five corners
   (6-sigma 66 to 85 mV across corners). Since 2026-11-13 (v6) `rs_sa` buffers its latch
   nodes with a mirror pair of inverters inside the cell (pins `QO`, `QBO`): unbuffered,
   the router's unequal loads on Q and QB (up to 2.75 fF) offset the latch by up to
   166 mV, and the drawn 1024x8 misread a bit. Characterisation of the cells alone: open.
3. Replica timing (`drawn_columns()` in `sram.rs`): `k` replica stacks on both bitlines of
   reference column 0 (`replica_stacks`), a NAND detects the first to fall; sense enable =
   that report AND read. After layout, `sram_64x8_mux4` reads every bit right at five
   corners with mismatch, at least 333 mV between the data lines when the sense enable
   arrives.
4. A read ends the word line and the replica word line when the sense enable rises
   (`wlgo = rstb AND NOT sae`); writes keep them until their completion. Not with four
   decode groups (1,024 rows). The replica word line's start waits for a delay cell, its
   end does not (`rwl = driver(nand2s(on, delay(on)))`, `on = run AND wlgo`).
5. Completion of a read: one report per leaf of the sense enable (12 bits), from its last
   bit, instead of one per bit (a tree that took 1.15 ns on 64 bits).
6. The reference column's cells: the replica stacks pull both bitlines of reference column 0
   while the active row's word line is on, which writes that row's reference cell either
   way. It holds no data and the detector is symmetric; the scoreboard's check of stored
   data leaves the reference columns out (`reference_bitlines`).
7. Scoreboard, one port (same method as every other macro): `docs/scoreboard.md` tracks the
   drawn periphery (`table.py`, series `d6,d7,d8`). **94 of 94 measured numbers are better
   than the PDK's prebuilt macros, across 16 of 18 sizes (15 complete on all 6 metrics plus
   4096x16 on area, slow cycle, and typical/fast leakage)**, with zero losses.
   The standard-cell periphery (`docs/scoreboard_standard_cell.md`) has 22 losses: read
   and write energy at every narrow size, and the cycle at 64x64, 256x16, 256x32 and
   512x8. Still unverified:
   - 4096x16 whole-macro untied energy (multi-day ngspice run);
   - 2048x64 and 8192x32 post-layout simulation (multi-day ngspice runs on both sides;
     `2048x64` already compiles cleanly to 467,162 um2 vs 491,634 prebuilt, -5.0 %).

   Every completed whole-macro run reads every background bit right and flips exactly the
   predicted cells.
8. Default (milestone 4, from 2026-11-13): `SramOptions::drawn = None` gives every
   one-port and two-port read-write macro with a column multiplexer the drawn periphery. The
   characterisation simulates the drawn cells' leakage (`drawn_leakage`) and times their
   races (`setup_races_for`). Released with every gate passed (8/8 checks + defect controls):
   `sram_64x8_mux4`, `sram_64x16_mux4_byte_ce`, and `sram_256x8_mux4`.
9. Two read/write ports (`2rw`, v8 to v10): `drawn_for` allows `2rw` ports with mux >= 2.
   `1r1w` stays on the standard-cell periphery, because its ports only read or only write.
   - v8 held the unselected columns with a precharge tree per select line. That DC was half
     a read's energy (measured on the 2P 512x8 energy split).
   - v10 lets them float, as one port does; `SramOptions::hold_drawn` keeps v8's choice as
     an option. The hazard is a floating bitline beside a write by the other port to the
     same row. The circuit check of `sram2p_64x8_mux4` covered it: 120 instances over five
     corners with mismatch, all right.
   - Both `sram2p_64x8_mux4` (drawn v10b) and `sram1r1w_64x8_mux4` passed all 8 release gates.
   - Two-port scoreboard (`docs/scoreboard_2p.md`, `table.py --two-port`, series `d10`):
     **58 of 58 measured numbers better across all 10 of 10 prebuilt sizes** (9 complete on
     all 6 metrics plus 1024x32 on area, slow cycle, and typical/fast leakage), with zero
     losses. The standard-cell two-port baseline is archived in
     `docs/scoreboard_2p_standard_cell.md` (21 losses).
10. Changes after v6, each one a fix the checks found:
    - **v7:** the replica stacks' pull-down gates (`rs_rep<k>`, pin `HI`) are tied to the
      reference zone's `tiehi`. Before, they were tied to the VDD rail inside the cell, and
      on 1024x16 the power grid became their antenna (Ant.e on Metal4 and up).
    - **v8:** drawn `2rw`; a GatPoly filler (`[poly_fill]`, GFil.a-f) for the global poly
      density, which the small two-port missed at 14.9 %. All macros get the filler.
    - **v9:** the latches of two-port macros are gated by the chip enable. Two fixes for
      register files: the enables behind the AND with CE get its delay added to their
      set-up, and the testbench reads words back in the characterisation's order.
    - **v10:** floating unselected columns for two ports. The gate-level two-port cell
      model tells the cell's own pull from a driver's (`<p>_t_own`, `<p>_c_own`).
    - **v10b:** a build that fails returns an error (it had printed FAILED and exited 0).
      At 4096 words a drawn column periphery of 16 columns per bit does not route, so
      4096x8 and 4096x16 use mux 8.

Not in scope here: drawn bitcells (the kit stays), a drawn word-line driver.

Next lever (not built): fire the sense enable earlier (`replica_stacks`). A read's bitline
charge is set by the time to the enable, and v6 senses with at least 356 mV between the
data lines at slow with mismatch, against an amplifier offset under 90 mV at 6 sigma.
Firing earlier would cut every read's bitline energy, on one port and two, and the cycle
with it.
