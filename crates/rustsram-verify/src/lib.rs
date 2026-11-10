// SPDX-License-Identifier: Apache-2.0
//! The acceptance gates of a compiled macro. Every gate is a PDK deck or an independent
//! simulator, and every gate is also run on a copy with an injected defect that it must
//! reject.

pub mod logic;
pub mod tools;
