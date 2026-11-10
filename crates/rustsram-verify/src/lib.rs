// SPDX-License-Identifier: Apache-2.0
//! Independent checks of a compiled macro. The generator is never its own judge: every
//! verdict here comes from a PDK deck or a simulator run as a separate program, and every
//! gate is also run on a copy of the macro with an injected defect that it must reject.
//!
//! * [`tools`]: bounded child processes.
//! * [`logic`]: gate-level simulation against the behavioural model.
//! * [`deck`]: the PDK's DRC and LVS decks.
//! * [`controls`]: layouts with one injected defect.
//! * [`gates`]: the physical acceptance gates as manifest records.

pub mod controls;
pub mod deck;
pub mod gates;
pub mod logic;
pub mod tools;
