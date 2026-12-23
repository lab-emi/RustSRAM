# RustSRAM third-party notices

Project code is covered by the [Apache License 2.0](LICENSES/Apache-2.0.txt).
Retain [NOTICE](NOTICE) and all applicable upstream notices with copies.
Dependencies and external inputs keep their own terms.

## Memory characterization

Separate the [one-port macro](docs/scoreboard.md), [two-port macro](docs/scoreboard_2p.md),
[one-port cell](docs/scoreboard_standard_cell.md) and
[two-port cell](docs/scoreboard_2p_standard_cell.md) comparisons.
Each has its own source, configuration, views and process corners. Follow
the linked result files for missing measurements and exclusions.

IHP supplies the SG13G2 process and prebuilt memories used as reference
inputs. Bitcells and library views retain their provider's terms. Confirm
permission for each compiled view before redistribution. OpenRAM is a
separate project. Its name alone identifies no measured comparator.

## Documentation site

The standalone Material site includes [browser dependency notices](docs/_tools/site-notices.txt).
Run `python3 docs/_tools/package_material.py .work/docs-site` after a
fresh strict build and before sharing the export. This checks the
reviewed theme files, removes unused search languages and the unused
favicon, and includes `license.txt`, `notice.txt` and `site-notices.txt`.
Keep all three files with a copy of the site.
