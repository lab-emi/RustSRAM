# RustSRAM

Memory compiler of [RustEDA](https://github.com/lab-emi/RustEDA): register
files and SRAM macros for open PDKs, with GDS, LEF, SPICE, Verilog and Liberty
views, checked again on every PDK update.

**Status: planning.** Nothing is implemented yet. The first target is IHP
SG13G2; see the [development plan](docs/development-plan.md).

A compiled macro will claim clean DRC and LVS with the PDK's open decks and
correct post-layout simulation. It will not claim silicon; use at your own
risk.

[Apache-2.0](LICENSE)
