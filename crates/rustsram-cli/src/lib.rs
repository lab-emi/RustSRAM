// SPDX-License-Identifier: Apache-2.0
//! The commands of `rustsram` as functions on a RustEDA workspace.
//!
//! A workspace holds, per macro `<name>`, up to four tables:
//!
//! | Table | Written by | Content |
//! |---|---|---|
//! | `views-<name>` | `compile` | GDS, LEF, netlists, Verilog, the specification and the technology description used |
//! | `checks-<name>` | `verify` | the record of every gate and its evidence files |
//! | `char-<name>` | `characterize` | Liberty files and the measurements behind them |
//! | `manifest-<name>` | all three | the manifest that binds the above to a PDK revision |
//!
//! `checks` and `char` name `views` as their upstream, so a recompiled macro loses them: a
//! verdict never outlives the layout it was given for.

pub mod flow;
pub mod spec_schema;

pub use flow::{Compiled, compile, verify};
