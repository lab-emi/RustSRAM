# CLI & Workspace Reference

`rustsram` follows the shared `RustEDA` daemonless workspace and CLI contract (`rusteda-workspace` + `rusteda-compute` from `RustEDA-Common`):

- Global options `-w`/`--workspace <dir>` (accepted before or after any workspace subcommand), `--device <auto|cpu|gpu|metal|cuda>` (default `auto`, honoring `$RUSTEDA_DEVICE`, propagated cleanly to native child engines with safe CPU fallback), `--threads <N>` (default `0` = all logical CPUs, partitioned across parallel corner workers without thread oversubscription), `--format <text|json>`, `-q`/`--quiet`, and `-v`/`--verbose`.
- Every workspace command acquires `workspace.lock`, never prompts interactively, and defaults to one structured `rusteda.v1` JSON envelope on `stdout` (`--format text` renders human-readable tables).
- Every mutating command requires `--base-rev <rev>` and fails cleanly with `REVISION_CONFLICT` on stale state.
- Every compiled macro records a SHA-256 manifest for the selected PDK's pinned files, tool versions, views, and gate verdicts.

## Schema Discovery & Starter Generator (`schema`, `init-spec`)

Inspect the complete `spec.toml` schema, port grammar (`1rw | 2rw | <N>r<M>w`), and valid examples, or emit a validated starter specification directly:

```sh
rustsram schema
rustsram init-spec --pdk ihp-sg13g2 --words 64 --bits 8 --ports 1rw --column-mux 4 --out spec.toml
rustsram init-spec --pdk sky130hd --product regfile --words 32 --bits 32 --ports 2r1w --chip-enable
```

## Specification Format (`spec.toml`)

```toml
name = "sram_1024x32_mux4_bit_ce"
product = "sram"          # "sram" | "regfile"
pdk = "ihp-sg13g2"
words = 1024
width = 32
ports = "1rw"             # "1rw" | "2rw" | "<N>r<M>w" (e.g. "1r1w", "2r1w", "4r4w")
column_mux = 4            # words per physical row (default: 1)
write_mask = "bit"        # "none" | "bit" | "byte" (default: "none")
registered_read = false   # register file read output flip-flops (default: false)
chip_enable = true        # chip-enable gating (default: false)
```

Example specifications ship in [`specs/`](https://github.com/lab-emi/RustSRAM/tree/main/specs) (8 register files, 4 single-port SRAMs, 2 two-port/1R1W SRAMs) and [`specs/experiments/`](https://github.com/lab-emi/RustSRAM/tree/main/specs/experiments) (all 1P and 2P scoreboard macros).

## Commands

### `rustsram init`

Initialize a new revisioned workspace (`rev0`):

```sh
rustsram init --workspace .work/ws
```

### `rustsram compile`

Compile a TOML specification into GDSII, LEF, SPICE, CDL, and Verilog views:

```sh
export RUSTSRAM_PDK_ROOT=/path/to/IHP-Open-PDK/ihp-sg13g2
rustsram compile \
  --workspace .work/ws \
  --base-rev rev0 \
  --spec specs/sram_64x8_mux4.toml
```

Options: `--tech <path>` (override built-in PDK description), `--pdk-root <dir>` (override `$RUSTSRAM_PDK_ROOT`).

Select the built-in technology with `pdk = "ihp-sg13g2"`, `"sky130hd"`, or `"gf180mcu-7t5v0"` in the specification.

### `rustsram characterize`

Characterize a compiled macro by extracting its layout and simulating it across the technology's timing corners. The command produces Liberty (`.lib`) files and `characterisation.json`.

```sh
rustsram characterize \
  --workspace .work/ws \
  --base-rev rev1 \
  --macro sram_64x8_mux4 \
  --backend native \
  --threads 3 \
  --scratch .work/scratch
```

Key flags:
- `--backend native` uses `rustrcx` and `rustspice` on `PATH`. Set `RUSTSRAM_OSDI_DIR` to the directory containing compiled compact models if they live outside the PDK. The native bindings load PSP modules for IHP and `bsim4.osdi` for SKY130 and GF180MCU. The default `--backend referee` uses Magic and ngspice.
- `--size-periphery` evaluates driver candidates with the native backend and uses the resulting timing sensitivities to select a candidate. Supply `--access-time-ps`, `--output-slew-ps`, or both. The selected candidate's views and sizing receipt are stored in the same revision.
- `--whole-macro` / `--critical-path`: override the automatic 12,000-transistor critical-path reduction threshold (supported across `1rw`, `2rw`, and `1r1w` SRAMs).
- `--no-period-scan`: derive minimum period from single-run recovery instead of scanning shorter periods.
- `--scan-parallel <N>`: parallel periods per corner during period scanning (default `4`).
- `--period-ps <ps>`, `--simulation-timeout-s <s>`, `--scratch <dir>`, `--keep-scratch`.

### `rustsram verify`

Run the selected verification backend. The referee backend runs KLayout, Icarus Verilog, Magic, and ngspice. The native backend uses RustDRC for main and antenna, RustLVS with RustRCX for connectivity, RustSim for the gate-level testbench and wiring mutant, and RustSpice for circuit simulation. Its JSON records `legacy_tool_calls: 0` and reports unavailable checks as `unverified`.

```sh
rustsram verify \
  --workspace .work/ws \
  --base-rev rev2 \
  --macro sram_64x8_mux4 \
  --backend native \
  --threads 4 \
  --scratch .work/scratch
```

Key flags:
- `--skip-simulation`: run physical + logic gates only (leaves simulation & model agreement `unverified`).
- `--cycles <N>` (default `3000`), `--circuit-cycles <N>` (default `24`), `--every-word`, `--mismatch-samples <N>`.
- `--whole-macro` / `--critical-path` (supported for `1rw`, `2rw`, and `1r1w` SRAMs), `--period-ps <ps>`, `--simulation-timeout-s <s>`.

Exit codes follow `rusteda.v1`: `0` = all release checks passed with controls rejected; non-zero = failed verdict or inconclusive (`unverified` blockers remain).

### `rustsram status`

Inspect macros, area metrics, check verdicts, and remaining release blockers at a revision:

```sh
rustsram status --workspace .work/ws --rev HEAD
```

### `rustsram release`

Export a self-contained release bundle (all views, 3-corner Liberty, manifest, and gate evidence). Refuses unless **every** gate passed and **every** defect control was rejected:

```sh
rustsram release \
  --workspace .work/ws \
  --rev HEAD \
  --macro sram_64x8_mux4 \
  --out .work/releases/sram_64x8_mux4
```

## PDK Regression Automation

Run the full compile → characterize → verify → release pipeline across a set of specifications whenever the PDK updates:

```sh
scripts/pdk_regression.sh .work/regression 4 \
  specs/sram_64x8_mux4.toml \
  specs/sram_256x8_mux4.toml \
  specs/sram2p_64x8_mux4.toml
```

## Development Build Helper

To compile specifications directly into a directory (including `.probe.gds` and `.ties.json` for scoreboard benchmarking) without a workspace:

```sh
cargo run --release -p rustsram-cli --example build -- \
  "$RUSTSRAM_PDK_ROOT" .work/out specs/sram_1024x32_mux4_bit_ce.toml
```
