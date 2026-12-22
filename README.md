<p align="center">
  <img src="docs/assets/rustsram-wordmark.svg" alt="RustSRAM" width="360">
</p>

# RustSRAM

Memory generation, implemented in Rust. Generate SRAM layouts, netlists and timing views.

[Documentation](docs/index.md) · [RustEDA](https://github.com/lab-emi/RustEDA) · [License](LICENSE)

<picture>
  <source media="(prefers-reduced-motion: reduce)" srcset="docs/assets/rustsram-banner.svg">
  <img src="docs/assets/rustsram-banner.gif" alt="RustSRAM workflow for memory generation" width="1200">
</picture>

## What it does

RustSRAM compiles a memory specification into views of a macro. Choose the word
count, bit width, port behavior and target process before generating a layout. A
macro is useful to other design tools only when its physical pins, timing model and
functional interface describe the same memory.

## Try it

From this repository, use the pinned Rust toolchain. This command builds the CLI and
shows the available inputs without installing a PDK.

```console
$ cargo run --locked --release --bin rustsram -- schema
```

Read the port grammar and inspect the example specifications. Use `init-spec` to
create a starting file for an available process. Check the address width and write
behavior before compiling. A physical build requires the corresponding process files
and cell data.

## Use it with other tools

Use the behavioral view in digital simulation. Connect the abstract view to
placement and routing, then use the corresponding Liberty corner for timing. Compare
the pin order with the physical layout and netlist before integrating the macro.
Keep a single configuration identifier with every generated view to avoid mixing
revisions.

## How it is checked

Inspect the status of each verification gate and its planted defect control.
Characterize each available corner separately. Compare the compiled macro with a
reference of the same capacity and port configuration. Record the bitcell
assumptions, aspect ratio and measurement boundary alongside the result.

See the [CLI guide](docs/cli.md) for details.

## Results

<!-- facts:RustSRAM -->
In the IHP macro scoreboards, 94 of 108 single-port comparisons and 58 of 60 two-port comparisons favored RustSRAM. The remaining 14 and 2 entries were unmeasured. These are metric comparisons on specific macro configurations.
<!-- /facts:RustSRAM -->

## Limits

A favorable metric at one configuration cannot establish a general advantage. A
missing timing view leaves that corner untested. Review peripheral circuits and
array assumptions before using estimates in a larger chip. The suite's GF180MCU D
digital implementation flow remains a preview independently of macro tests.

## Acknowledgements

IHP supplied the prebuilt reference macros. OpenRAM is a separate compiler and was not the comparator for those scoreboards.

## Contribute and license

Include the smallest failing specification, selected process, expected read or write
behavior and status of the affected view. Sign off contributions with `git commit
-s`. See the [Apache license](LICENSE), [project notice](NOTICE) and [third-party
notices](THIRD_PARTY_NOTICES.md).
