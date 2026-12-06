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
//! * [`extract`]: transistor-level netlists with parasitics from the layout.
//! * [`probe`]: the layout with a name on every routed net, for extraction.
//! * [`raw`]: waveforms of a circuit simulation.
//! * [`reduce`]: critical-path netlists of large macros.
//! * [`circuit`]: post-layout circuit simulation against the behavioural model.
//! * [`area`]: the area of a macro against the same memory synthesised from RTL.

pub mod area;
pub mod circuit;
pub mod controls;
pub mod deck;
pub mod extract;
pub mod gates;
pub mod logic;
pub mod native;
pub mod probe;
pub mod raw;
pub mod reduce;
pub mod simulator;
mod simulator_models;
pub mod tools;
