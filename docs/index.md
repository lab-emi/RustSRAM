---
title: RustSRAM
description: "Generate SRAM layouts, netlists and timing views."
---

# RustSRAM

Generate SRAM layouts, netlists and timing views. Check the exact port configuration, bitcell, corners and reference coverage for each view.

## Scope

<!-- facts:RustSRAM -->
In the IHP macro scoreboards, 94 of 108 single-port comparisons and 58 of 60 two-port comparisons favored RustSRAM. The remaining 14 and 2 entries were unmeasured. These are metric comparisons on specific macro configurations.
<!-- /facts:RustSRAM -->

## Read the guides

- [CLI guide](cli.md)
- [Drawn periphery](drawn-periphery.md)
- [One-port results](scoreboard.md)
- [Two-port results](scoreboard_2p.md)

## Acknowledgments

IHP supplied the prebuilt reference macros. OpenRAM is a separate compiler and was not the comparator for those scoreboards.
