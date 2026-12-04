// SPDX-License-Identifier: Apache-2.0
//! The netlist of a macro: instances of leaf cells, nets and ports, in arenas indexed by
//! typed ids. Every instance carries the floorplan zone it belongs to; placement turns
//! zones into coordinates.

use std::collections::BTreeMap;

use rustsram_tech::{Dbu, Orient};

/// Index of a net.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct NetId(pub u32);

/// Index of an instance.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct InstId(pub u32);

/// Direction of a macro port.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PortDir {
    /// Driven from outside.
    Input,
    /// Driven by the macro.
    Output,
    /// Supply.
    Inout,
}

/// What a macro port carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PortKind {
    /// Data, address or control.
    Signal,
    /// A clock.
    Clock,
    /// The power supply.
    Power,
    /// Ground.
    Ground,
}

/// A macro port. Bits of a bus are separate ports named `BUS[i]`.
#[derive(Clone, Debug)]
pub struct Port {
    /// Name, with the bit index in brackets for a bus bit.
    pub name: String,
    /// Direction.
    pub dir: PortDir,
    /// Kind.
    pub kind: PortKind,
    /// Net of the port.
    pub net: NetId,
    /// Bus name and bit index, for a bus bit.
    pub bus: Option<(String, u32)>,
    /// Where the pin should sit along the bottom edge.
    pub hint: PinHint,
}

/// Where a pin belongs along the bottom edge of the macro.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PinHint {
    /// Below the control corner.
    Corner,
    /// Below the storage of bit `0`.
    Bit(u32),
    /// A supply: no signal pin.
    None,
}

/// Where an instance belongs in the floorplan.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Zone {
    /// The control corner below the row periphery.
    Corner,
    /// Below the storage of a bit: input registers and output drivers of that bit.
    Column {
        /// Bit index.
        bit: u32,
    },
    /// Left of a storage row: decoders and write-pulse gates of that row.
    RowPeriphery {
        /// Physical row.
        row: u32,
    },
    /// Storage and read gates of one bit in one row (all words of the row).
    Bit {
        /// Physical row.
        row: u32,
        /// Bit index.
        bit: u32,
    },
    /// Read-tree cells shared by a group of adjacent bits.
    Strip {
        /// Preferred physical row.
        row: u32,
        /// Bit group.
        group: u32,
    },
}

/// A placed position.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Loc {
    /// Lower-left x of the cell outline.
    pub x: Dbu,
    /// Lower-left y of the cell outline.
    pub y: Dbu,
    /// Orientation (`N` or `FS` in standard-cell rows).
    pub orient: Orient,
}

/// An instance of a leaf cell.
#[derive(Clone, Debug)]
pub struct Instance {
    /// Instance name, unique in the design.
    pub name: String,
    /// Leaf cell name.
    pub cell: String,
    /// Signal connections as `(cell pin name, net)`. Supplies are implicit.
    pub pins: Vec<(String, NetId)>,
    /// Floorplan zone.
    pub zone: Zone,
    /// Position, once placed.
    pub loc: Option<Loc>,
}

/// An instance of a hard block: a cell that is not from the leaf library and has its own
/// layout, netlist and model (the bitcell array of an SRAM).
#[derive(Clone, Debug)]
pub struct Block {
    /// Instance name.
    pub name: String,
    /// Name of the block's cell.
    pub cell: String,
    /// What the block is.
    pub kind: BlockKind,
    /// Pin name and net, in the order of the cell's ports.
    pub pins: Vec<(String, NetId)>,
}

/// The kinds of hard block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockKind {
    /// An array of bitcells: pins `BLT_c`, `BLC_c` for each column, `WL_r` for each row,
    /// then the supplies. With two ports per cell the lines of the first port come first,
    /// named `A_BLT_c`, `A_BLC_c`, `B_BLT_c`, `B_BLC_c`, `A_WL_r`, `B_WL_r`.
    BitcellArray {
        /// Rows of cells.
        rows: u32,
        /// Data columns.
        columns: u32,
        /// Reference columns after the data columns; their cells are never written.
        reference_columns: u32,
        /// Ports of a cell: 1 or 2.
        ports: u32,
    },
}

/// The netlist of one macro.
#[derive(Clone, Debug)]
pub struct Design {
    /// Macro name.
    pub name: String,
    /// Net names by id.
    pub nets: Vec<String>,
    /// Instances by id.
    pub insts: Vec<Instance>,
    /// Hard blocks.
    pub blocks: Vec<Block>,
    /// Ports in interface order.
    pub ports: Vec<Port>,
    /// The power net.
    pub vdd: NetId,
    /// The ground net.
    pub vss: NetId,
    names: BTreeMap<String, NetId>,
}

impl Design {
    /// An empty design with its two supply nets and ports.
    pub fn new(name: &str, power: &str, ground: &str) -> Self {
        let mut d = Self {
            name: name.to_string(),
            nets: Vec::new(),
            insts: Vec::new(),
            blocks: Vec::new(),
            ports: Vec::new(),
            vdd: NetId(0),
            vss: NetId(0),
            names: BTreeMap::new(),
        };
        d.vdd = d.net(power);
        d.vss = d.net(ground);
        d.ports.push(Port {
            name: power.into(),
            dir: PortDir::Inout,
            kind: PortKind::Power,
            net: d.vdd,
            bus: None,
            hint: PinHint::None,
        });
        d.ports.push(Port {
            name: ground.into(),
            dir: PortDir::Inout,
            kind: PortKind::Ground,
            net: d.vss,
            bus: None,
            hint: PinHint::None,
        });
        d
    }

    /// The net of the given name, created on first use.
    pub fn net(&mut self, name: &str) -> NetId {
        if let Some(&id) = self.names.get(name) {
            return id;
        }
        let id = NetId(self.nets.len() as u32);
        self.nets.push(name.to_string());
        self.names.insert(name.to_string(), id);
        id
    }

    /// The id of an existing net.
    pub fn find_net(&self, name: &str) -> Option<NetId> {
        self.names.get(name).copied()
    }

    /// Adds a scalar port and returns its net.
    pub fn port(&mut self, name: &str, dir: PortDir, kind: PortKind, hint: PinHint) -> NetId {
        let net = self.net(name);
        self.ports.push(Port {
            name: name.into(),
            dir,
            kind,
            net,
            bus: None,
            hint,
        });
        net
    }

    /// Adds bit `index` of a bus port and returns its net.
    pub fn bus_port(&mut self, bus: &str, index: u32, dir: PortDir, hint: PinHint) -> NetId {
        let name = format!("{bus}[{index}]");
        let net = self.net(&name);
        self.ports.push(Port {
            name,
            dir,
            kind: PortKind::Signal,
            net,
            bus: Some((bus.into(), index)),
            hint,
        });
        net
    }

    /// Adds an instance.
    pub fn inst(
        &mut self,
        name: String,
        cell: &str,
        zone: Zone,
        pins: Vec<(String, NetId)>,
    ) -> InstId {
        let id = InstId(self.insts.len() as u32);
        self.insts.push(Instance {
            name,
            cell: cell.to_string(),
            pins,
            zone,
            loc: None,
        });
        id
    }

    /// For every net, the instance pins on it as `(instance, index into its pins)`.
    pub fn net_pins(&self) -> Vec<Vec<(InstId, usize)>> {
        let mut out = vec![Vec::new(); self.nets.len()];
        for (i, inst) in self.insts.iter().enumerate() {
            for (p, (_, net)) in inst.pins.iter().enumerate() {
                out[net.0 as usize].push((InstId(i as u32), p));
            }
        }
        out
    }

    /// Number of instances per leaf cell.
    pub fn cell_counts(&self) -> BTreeMap<String, usize> {
        let mut out = BTreeMap::new();
        for inst in &self.insts {
            *out.entry(inst.cell.clone()).or_insert(0) += 1;
        }
        out
    }
}
