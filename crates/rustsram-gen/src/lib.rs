// SPDX-License-Identifier: Apache-2.0
//! Generators: from a specification to a placed and routed macro.
//!
//! * [`netlist`]: instances, nets, ports and floorplan zones.
//! * [`regfile`]: the logic of a register file from standard cells.

pub mod netlist;
pub mod regfile;

/// Errors of a generator.
#[derive(Debug, thiserror::Error)]
pub enum GenError {
    /// The specification is invalid.
    #[error("{0}")]
    Spec(String),
    /// The technology description lacks something the generator needs.
    #[error("technology: {0}")]
    Tech(String),
    /// A leaf cell is missing or unusable.
    #[error("cells: {0}")]
    Cells(String),
    /// The floorplan cannot be built.
    #[error("placement: {0}")]
    Place(String),
    /// A net could not be routed within the budgets.
    #[error("routing: {0}")]
    Route(String),
    /// A generator invariant was violated.
    #[error("internal: {0}")]
    Internal(String),
}
