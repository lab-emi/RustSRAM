// SPDX-License-Identifier: Apache-2.0
//! The layout of a macro with a name on every routed net.
//!
//! An extractor names a node after a label on it and otherwise after coordinates. The
//! released layout labels its pins only, so its extracted netlist has no name for a word
//! line, a bitline or the access flag. For simulation the same layout is written once more
//! with one text label per routed net, on the text purpose of the layer of one of its
//! wires. Labels are annotations: they add no shape to any mask. That the labelled copy
//! extracts to the same devices and the same capacitance as the released layout is checked
//! by whoever uses it (see [`crate::circuit`]).

use std::collections::{BTreeMap, BTreeSet};

use rustsram_cells::Library;
use rustsram_gen::physical::Macro;
use rustsram_tech::{Point, Tech};

/// The labels of a labelled layout.
#[derive(Clone, Debug)]
pub struct Probes {
    /// The layout: the macro's own, plus the labels.
    pub layout: Library,
    /// Name of every labelled net, as written into the layout.
    pub nets: BTreeSet<String>,
}

/// Whether an extractor and a simulator can carry `name` unchanged: a letter first, then
/// letters, digits and underscores.
fn plain(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes.next().is_some_and(|b| b.is_ascii_alphabetic())
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// The layout of `m` with one label on every routed signal net that is not a port.
///
/// The label sits at the centre of the net's longest wire above the pin layer. Ports keep
/// the labels they have; supplies and nets without a plain name get none.
pub fn labelled(m: &Macro, tech: &Tech) -> Probes {
    let mut layout = m.layout.clone();
    let ports: BTreeSet<u32> = m.design.ports.iter().map(|p| p.net.0).collect();
    // Longest wire of each net: (length, layer, centre).
    let mut best: BTreeMap<u32, (i64, usize, Point)> = BTreeMap::new();
    for w in m.wires.iter().filter(|w| w.layer >= 1) {
        let net = w.net.0;
        if ports.contains(&net) || net == m.design.vdd.0 || net == m.design.vss.0 {
            continue;
        }
        let length = w.rect.width().max(w.rect.height());
        let centre = w.rect.center();
        let candidate = (length, w.layer, Point::new(centre.x, centre.y));
        // Ties are broken by layer and position, so the choice does not depend on the
        // order of the wires.
        let better = best.get(&net).is_none_or(|old| {
            (candidate.0, candidate.1, candidate.2.x, candidate.2.y)
                > (old.0, old.1, old.2.x, old.2.y)
        });
        if better {
            best.insert(net, candidate);
        }
    }
    let mut nets = BTreeSet::new();
    let top = layout.cell_mut(m.top);
    for (net, (_, layer, at)) in best {
        let name = &m.design.nets[net as usize];
        let Some(text) = tech
            .layers
            .get(&tech.routing[layer].name)
            .and_then(|l| l.text)
        else {
            continue;
        };
        if plain(name) && nets.insert(name.clone()) {
            top.label(text, name.clone(), at);
        }
    }
    Probes { layout, nets }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_plain_names_are_written() {
        assert!(plain("n_blt12"));
        assert!(plain("n_go"));
        assert!(!plain("DOUT[3]"));
        assert!(!plain("9lives"));
        assert!(!plain(""));
        assert!(!plain("a.b"));
    }
}
