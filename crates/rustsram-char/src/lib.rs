// SPDX-License-Identifier: Apache-2.0
//! Characterisation of a compiled macro into Liberty views.
//!
//! * [`liberty`]: a reader for the PDK's Liberty files (cell constraints, capacitance and
//!   leakage).
//! * [`model`]: what a characterisation measured, and the Liberty view written from it.
//! * [`sram`]: the characterisation of a single-port SRAM at one corner.
//! * [`regfile`]: the characterisation of a register file at one corner.

pub mod liberty;
pub mod model;
pub mod regfile;
pub mod sizing;
pub mod sram;
