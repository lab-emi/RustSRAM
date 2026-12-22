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

## Scope

<!-- facts:RustSRAM -->
In the IHP macro scoreboards, 94 of 108 single-port comparisons and 58 of 60 two-port comparisons favored RustSRAM. The remaining 14 and 2 entries were unmeasured. These are metric comparisons on specific macro configurations.
<!-- /facts:RustSRAM -->

Check the exact port configuration, bitcell, corners and reference coverage for each view.

## Quick start

Build the command-line tool from a recursive checkout and inspect its
supported options before selecting a backend or process.

```sh
cargo build --locked --release --bin rustsram
target/release/rustsram --help
```

## Documentation

- [CLI guide](docs/cli.md)
- [Drawn periphery](docs/drawn-periphery.md)
- [One-port results](docs/scoreboard.md)
- [Two-port results](docs/scoreboard_2p.md)

## Acknowledgments

IHP supplied the prebuilt reference macros. OpenRAM is a separate compiler and was not the comparator for those scoreboards.

## License

See the [Apache license](LICENSE), [project notice](NOTICE) and
[third-party notices](THIRD_PARTY_NOTICES.md).
