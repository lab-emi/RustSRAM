// SPDX-License-Identifier: Apache-2.0
//! Generators: from a specification to a placed and routed macro.
//!
//! * [`netlist`]: instances, nets, ports and floorplan zones.
//! * [`regfile`]: the logic of a register file from standard cells.
//! * [`sram`]: the logic of an SRAM around an array of bitcells.
//! * [`place`]: structured placement with fillers.
//! * [`access`]: where a cell pin can be reached from the routing grid.
//! * [`route`]: the track-grid router.
//! * [`physical`]: pins, power stripes and the drawn layout.

pub mod access;
pub mod netlist;
pub mod physical;
pub mod place;
pub mod regfile;
pub mod route;
pub mod sram;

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
