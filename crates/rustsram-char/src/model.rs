// SPDX-License-Identifier: Apache-2.0
//! What a characterisation measured, and the Liberty view written from it.
//!
//! A [`Characterisation`] holds the numbers of one corner in SI units together with a
//! sentence on how each kind of number was obtained; [`Characterisation::to_liberty`]
//! writes them as a Liberty library with one cell. Nothing is written that was not
//! measured or derived: a quantity without a value is left out of the view and named in
//! `not_characterised`.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use serde::{Deserialize, Serialize};

/// Schema identifier of a stored characterisation.
pub const SCHEMA: &str = "rustsram.characterisation.v1";

/// A two-dimensional table over an input transition time and an output load.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DelayTable {
    /// Transition times of the related pin in seconds.
    pub transitions_s: Vec<f64>,
    /// Loads on the output in farads.
    pub loads_f: Vec<f64>,
    /// `values_s[i][j]` for `transitions_s[i]` and `loads_f[j]`, in seconds.
    pub values_s: Vec<Vec<f64>>,
}

impl DelayTable {
    /// Whether the table has a value for every index pair and all of them are finite.
    pub fn is_complete(&self) -> bool {
        !self.transitions_s.is_empty()
            && !self.loads_f.is_empty()
            && self.values_s.len() == self.transitions_s.len()
            && self
                .values_s
                .iter()
                .all(|row| row.len() == self.loads_f.len() && row.iter().all(|v| v.is_finite()))
    }

    /// The value at a transition time and a load, linear between the entries and beyond
    /// them.
    pub fn at(&self, transition_s: f64, load_f: f64) -> f64 {
        crate::liberty::Table {
            index_1: self.transitions_s.clone(),
            index_2: self.loads_f.clone(),
            values: self.values_s.clone(),
        }
        .at(transition_s, load_f)
    }

    /// Largest value of the table.
    pub fn max(&self) -> f64 {
        self.values_s
            .iter()
            .flatten()
            .copied()
            .fold(f64::NEG_INFINITY, f64::max)
    }
}

/// An arc from a related pin to an output.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Arc {
    /// Pin the delay is measured from.
    pub related: String,
    /// `rising_edge` for a clock, `combinational` for an address.
    pub timing_type: String,
    /// Delay to a rising output.
    pub cell_rise: DelayTable,
    /// Delay to a falling output.
    pub cell_fall: DelayTable,
    /// Transition time of a rising output.
    pub rise_transition: DelayTable,
    /// Transition time of a falling output.
    pub fall_transition: DelayTable,
}

/// Set-up and hold of an input against the rising edge of its clock, in seconds.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Constraint {
    /// Clock pin.
    pub related: String,
    /// Time before the edge from which the input must be stable.
    pub setup_s: f64,
    /// Time after the edge until which the input must be stable.
    pub hold_s: f64,
}

/// A pin or a bus of the macro.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Pin {
    /// Pin or bus name.
    pub name: String,
    /// Bits of a bus; `None` for a scalar pin.
    pub width: Option<u32>,
    /// `input` or `output`.
    pub direction: String,
    /// Whether the pin is a clock.
    pub clock: bool,
    /// Capacitance of one bit of an input in farads (the largest of the bits).
    pub capacitance_f: Option<f64>,
    /// Constraint of an input.
    pub constraint: Option<Constraint>,
    /// Arcs to an output.
    pub arcs: Vec<Arc>,
}

/// Energy drawn from the supply in one clock cycle under a condition, in joules.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Energy {
    /// Name of the kind of cycle (`read`, `write`, `idle`).
    pub kind: String,
    /// Liberty `when` condition over the control pins.
    pub when: String,
    /// Energy per cycle.
    pub joules: f64,
    /// The clock pin the energy is booked on; `None`: [`Characterisation::energy_pin`].
    #[serde(default)]
    pub pin: Option<String>,
}

/// The characterisation of one macro at one corner.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Characterisation {
    /// Always [`SCHEMA`].
    pub schema: String,
    /// Macro (cell) name.
    pub name: String,
    /// Corner name as used in file names (`slow_1p08V_125C`).
    pub corner: String,
    /// Supply voltage in volts.
    pub vdd: f64,
    /// Temperature in degrees Celsius.
    pub temp_c: f64,
    /// Outline area in square micrometres.
    pub area_um2: f64,
    /// Name of the power pin.
    pub power: String,
    /// Name of the ground pin.
    pub ground: String,
    /// Pins and buses in interface order.
    pub pins: Vec<Pin>,
    /// Shortest clock period by clock pin, in seconds.
    pub min_period_s: BTreeMap<String, f64>,
    /// Shortest high phase of a clock by clock pin, in seconds.
    pub min_pulse_high_s: BTreeMap<String, f64>,
    /// Shortest low phase of a clock by clock pin, in seconds.
    pub min_pulse_low_s: BTreeMap<String, f64>,
    /// Clock pin the energies are attributed to.
    pub energy_pin: Option<String>,
    /// Energy per cycle by kind of cycle.
    pub energy: Vec<Energy>,
    /// Static power in watts.
    pub leakage_w: Option<f64>,
    /// Lower and upper threshold of a transition time as fractions of the supply.
    pub slew_thresholds: (f64, f64),
    /// How each kind of value was obtained, by kind (`delay`, `constraint`, `energy`, …).
    pub method: BTreeMap<String, String>,
    /// Quantities a timing view usually carries that this one does not, with the reason.
    pub not_characterised: BTreeMap<String, String>,
}

fn list(values: &[f64], scale: f64) -> String {
    values
        .iter()
        .map(|v| format!("{:.6}", v * scale))
        .collect::<Vec<_>>()
        .join(", ")
}

fn table(s: &mut String, indent: &str, kind: &str, template: &str, t: &DelayTable) {
    writeln!(s, "{indent}{kind} ({template}) {{").unwrap();
    writeln!(
        s,
        "{indent}  index_1 (\"{}\");",
        list(&t.transitions_s, 1e9)
    )
    .unwrap();
    writeln!(s, "{indent}  index_2 (\"{}\");", list(&t.loads_f, 1e12)).unwrap();
    let rows: Vec<String> = t
        .values_s
        .iter()
        .map(|row| format!("\"{}\"", list(row, 1e9)))
        .collect();
    writeln!(
        s,
        "{indent}  values ({});",
        rows.join(&format!(", \\\n{indent}          "))
    )
    .unwrap();
    writeln!(s, "{indent}}}").unwrap();
}

impl Characterisation {
    /// Name of the Liberty library: macro and corner.
    pub fn library_name(&self) -> String {
        format!("{}_{}", self.name, self.corner)
    }

    /// The Liberty view. Units: ns, pF, V, uA, kOhm, pW; internal power in pJ per cycle.
    pub fn to_liberty(&self) -> String {
        let mut s = String::new();
        let lib = self.library_name();
        writeln!(
            s,
            "/* Liberty view of {} at {} ({} V, {} C). Generated by RustSRAM; do not edit. */",
            self.name, self.corner, self.vdd, self.temp_c
        )
        .unwrap();
        for (kind, how) in &self.method {
            writeln!(s, "/* {kind}: {how} */").unwrap();
        }
        for (what, why) in &self.not_characterised {
            writeln!(s, "/* not characterised: {what}: {why} */").unwrap();
        }
        writeln!(s, "library ({lib}) {{").unwrap();
        writeln!(s, "  technology (cmos);\n  delay_model : table_lookup;").unwrap();
        writeln!(
            s,
            "  time_unit : \"1ns\";\n  voltage_unit : \"1V\";\n  current_unit : \"1uA\";"
        )
        .unwrap();
        writeln!(
            s,
            "  pulling_resistance_unit : \"1kohm\";\n  leakage_power_unit : \"1pW\";"
        )
        .unwrap();
        writeln!(s, "  capacitive_load_unit (1, pf);").unwrap();
        writeln!(
            s,
            "  nom_process : 1;\n  nom_temperature : {};\n  nom_voltage : {};",
            self.temp_c, self.vdd
        )
        .unwrap();
        writeln!(
            s,
            "  voltage_map ({}, {});\n  voltage_map ({}, 0);",
            self.power, self.vdd, self.ground
        )
        .unwrap();
        for edge in ["rise", "fall"] {
            writeln!(
                s,
                "  input_threshold_pct_{edge} : 50;\n  output_threshold_pct_{edge} : 50;"
            )
            .unwrap();
            writeln!(
                s,
                "  slew_lower_threshold_pct_{edge} : {};\n  slew_upper_threshold_pct_{edge} : {};",
                self.slew_thresholds.0 * 100.0,
                self.slew_thresholds.1 * 100.0
            )
            .unwrap();
        }
        writeln!(s, "  slew_derate_from_library : 1;").unwrap();
        writeln!(
            s,
            "  operating_conditions ({}) {{\n    process : 1;\n    temperature : {};\n    voltage : {};\n  }}",
            self.corner, self.temp_c, self.vdd
        )
        .unwrap();
        writeln!(s, "  default_operating_conditions : {};", self.corner).unwrap();
        // One template per table shape that occurs, with the axes of the first table of
        // that shape; every table states its own axes.
        let mut shapes: Vec<&DelayTable> = Vec::new();
        for arc in self.pins.iter().flat_map(|p| &p.arcs) {
            for t in [
                &arc.cell_rise,
                &arc.cell_fall,
                &arc.rise_transition,
                &arc.fall_transition,
            ] {
                let shape = (t.transitions_s.len(), t.loads_f.len());
                if !shapes
                    .iter()
                    .any(|o| (o.transitions_s.len(), o.loads_f.len()) == shape)
                {
                    shapes.push(t);
                }
            }
        }
        for t in &shapes {
            writeln!(
                s,
                "  lu_table_template (delay_{}x{}) {{",
                t.transitions_s.len(),
                t.loads_f.len()
            )
            .unwrap();
            writeln!(s, "    variable_1 : input_net_transition;").unwrap();
            writeln!(s, "    variable_2 : total_output_net_capacitance;").unwrap();
            writeln!(s, "    index_1 (\"{}\");", list(&t.transitions_s, 1e9)).unwrap();
            writeln!(s, "    index_2 (\"{}\");", list(&t.loads_f, 1e12)).unwrap();
            writeln!(s, "  }}").unwrap();
        }
        for pin in self.pins.iter().filter(|p| p.width.is_some()) {
            let width = pin.width.unwrap_or(1);
            writeln!(s, "  type ({}_bus) {{", pin.name).unwrap();
            writeln!(
                s,
                "    base_type : array;\n    data_type : bit;\n    bit_width : {width};\n    bit_from : {};\n    bit_to : 0;\n    downto : true;",
                width - 1
            )
            .unwrap();
            writeln!(s, "  }}").unwrap();
        }
        writeln!(s, "  cell ({}) {{", self.name).unwrap();
        writeln!(s, "    area : {:.4};", self.area_um2).unwrap();
        writeln!(s, "    is_macro_cell : true;\n    interface_timing : true;\n    dont_use : true;\n    dont_touch : true;").unwrap();
        if let Some(leakage) = self.leakage_w {
            writeln!(s, "    cell_leakage_power : {:.6};", leakage * 1e12).unwrap();
        }
        writeln!(
            s,
            "    pg_pin ({}) {{\n      pg_type : primary_power;\n      voltage_name : {};\n    }}",
            self.power, self.power
        )
        .unwrap();
        writeln!(
            s,
            "    pg_pin ({}) {{\n      pg_type : primary_ground;\n      voltage_name : {};\n    }}",
            self.ground, self.ground
        )
        .unwrap();
        for pin in &self.pins {
            match pin.width {
                Some(_) => writeln!(
                    s,
                    "    bus ({}) {{\n      bus_type : {}_bus;",
                    pin.name, pin.name
                )
                .unwrap(),
                None => writeln!(s, "    pin ({}) {{", pin.name).unwrap(),
            }
            writeln!(s, "      direction : {};", pin.direction).unwrap();
            writeln!(
                s,
                "      related_power_pin : {};\n      related_ground_pin : {};",
                self.power, self.ground
            )
            .unwrap();
            if pin.clock {
                writeln!(s, "      clock : true;").unwrap();
                if let Some(t) = self.min_period_s.get(&pin.name) {
                    writeln!(s, "      min_period : {:.6};", t * 1e9).unwrap();
                }
                if let Some(t) = self.min_pulse_high_s.get(&pin.name) {
                    writeln!(s, "      min_pulse_width_high : {:.6};", t * 1e9).unwrap();
                }
                if let Some(t) = self.min_pulse_low_s.get(&pin.name) {
                    writeln!(s, "      min_pulse_width_low : {:.6};", t * 1e9).unwrap();
                }
            }
            if let Some(c) = pin.capacitance_f {
                writeln!(s, "      capacitance : {:.6};", c * 1e12).unwrap();
            }
            {
                let here = |e: &&Energy| {
                    e.pin.as_deref().or(self.energy_pin.as_deref()) == Some(pin.name.as_str())
                };
                for e in self.energy.iter().filter(here) {
                    writeln!(s, "      internal_power () {{").unwrap();
                    // No condition: every cycle of the clock is of this kind.
                    if !e.when.is_empty() {
                        writeln!(s, "        when : \"{}\";", e.when).unwrap();
                    }
                    // The energy of a cycle is booked on the rising edge.
                    writeln!(
                        s,
                        "        rise_power (scalar) {{ values (\"{:.6}\"); }}",
                        e.joules * 1e12
                    )
                    .unwrap();
                    writeln!(s, "        fall_power (scalar) {{ values (\"0\"); }}").unwrap();
                    writeln!(s, "      }}").unwrap();
                }
            }
            if let Some(c) = &pin.constraint {
                for (kind, value) in [("setup_rising", c.setup_s), ("hold_rising", c.hold_s)] {
                    writeln!(s, "      timing () {{").unwrap();
                    writeln!(s, "        related_pin : \"{}\";", c.related).unwrap();
                    writeln!(s, "        timing_type : {kind};").unwrap();
                    for edge in ["rise_constraint", "fall_constraint"] {
                        writeln!(
                            s,
                            "        {edge} (scalar) {{ values (\"{:.6}\"); }}",
                            value * 1e9
                        )
                        .unwrap();
                    }
                    writeln!(s, "      }}").unwrap();
                }
            }
            for arc in &pin.arcs {
                writeln!(s, "      timing () {{").unwrap();
                writeln!(s, "        related_pin : \"{}\";", arc.related).unwrap();
                writeln!(s, "        timing_type : {};", arc.timing_type).unwrap();
                writeln!(s, "        timing_sense : non_unate;").unwrap();
                for (kind, t) in [
                    ("cell_rise", &arc.cell_rise),
                    ("rise_transition", &arc.rise_transition),
                    ("cell_fall", &arc.cell_fall),
                    ("fall_transition", &arc.fall_transition),
                ] {
                    let template = format!("delay_{}x{}", t.transitions_s.len(), t.loads_f.len());
                    table(&mut s, "        ", kind, &template, t);
                }
                writeln!(s, "      }}").unwrap();
            }
            if pin.direction == "output" {
                if let Some(max) = pin
                    .arcs
                    .iter()
                    .flat_map(|a| a.cell_rise.loads_f.iter())
                    .copied()
                    .fold(None, |m: Option<f64>, v| Some(m.map_or(v, |m| m.max(v))))
                {
                    writeln!(s, "      max_capacitance : {:.6};", max * 1e12).unwrap();
                }
            }
            writeln!(s, "    }}").unwrap();
        }
        writeln!(s, "  }}\n}}").unwrap();
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::liberty::{CellLibrary, parse};

    fn constant(value: f64) -> DelayTable {
        DelayTable {
            transitions_s: vec![20e-12, 200e-12],
            loads_f: vec![1e-15, 10e-15, 50e-15],
            values_s: vec![
                vec![value, value + 10e-12, value + 50e-12],
                vec![value + 5e-12, value + 15e-12, value + 55e-12],
            ],
        }
    }

    fn sample() -> Characterisation {
        let input = |name: &str, width: Option<u32>, setup: f64, hold: f64| Pin {
            name: name.into(),
            width,
            direction: "input".into(),
            clock: false,
            capacitance_f: Some(3e-15),
            constraint: Some(Constraint {
                related: "CLK".into(),
                setup_s: setup,
                hold_s: hold,
            }),
            arcs: Vec::new(),
        };
        Characterisation {
            schema: SCHEMA.into(),
            name: "sram_64x8".into(),
            corner: "typ_1p20V_25C".into(),
            vdd: 1.2,
            temp_c: 25.0,
            area_um2: 6977.5776,
            power: "VDD".into(),
            ground: "VSS".into(),
            pins: vec![
                Pin {
                    name: "CLK".into(),
                    width: None,
                    direction: "input".into(),
                    clock: true,
                    capacitance_f: Some(12e-15),
                    constraint: None,
                    arcs: Vec::new(),
                },
                input("WE", None, 0.2e-9, 0.05e-9),
                input("ADDR", Some(6), 0.25e-9, 0.04e-9),
                input("DIN", Some(8), -0.1e-9, 0.45e-9),
                Pin {
                    name: "DOUT".into(),
                    width: Some(8),
                    direction: "output".into(),
                    clock: false,
                    capacitance_f: None,
                    constraint: None,
                    arcs: vec![Arc {
                        related: "CLK".into(),
                        timing_type: "rising_edge".into(),
                        cell_rise: constant(2.0e-9),
                        cell_fall: constant(1.9e-9),
                        rise_transition: constant(0.1e-9),
                        fall_transition: constant(0.08e-9),
                    }],
                },
            ],
            min_period_s: BTreeMap::from([("CLK".to_string(), 4.5e-9)]),
            min_pulse_high_s: BTreeMap::from([("CLK".to_string(), 1.0e-9)]),
            min_pulse_low_s: BTreeMap::from([("CLK".to_string(), 0.8e-9)]),
            energy_pin: Some("CLK".into()),
            energy: vec![
                Energy {
                    kind: "read".into(),
                    when: "!WE".into(),
                    joules: 5.5e-12,
                    pin: None,
                },
                Energy {
                    kind: "write".into(),
                    when: "WE".into(),
                    joules: 6.5e-12,
                    pin: None,
                },
            ],
            leakage_w: Some(0.2e-6),
            slew_thresholds: (0.2, 0.8),
            method: BTreeMap::from([("delay".to_string(), "simulated".to_string())]),
            not_characterised: BTreeMap::new(),
        }
    }

    #[test]
    fn the_view_reads_back_with_the_values_it_was_written_from() {
        let c = sample();
        let text = c.to_liberty();
        let lib = CellLibrary::new(parse(&text).unwrap_or_else(|e| panic!("{e}\n{text}"))).unwrap();
        let close = |a: f64, b: f64| (a - b).abs() <= 1e-6 * b.abs().max(1e-15);
        let cell = lib.library().group("cell", "sram_64x8").unwrap();
        assert!(close(cell.number("area").unwrap(), 6977.5776));
        assert!(close(lib.cell_leakage_w("sram_64x8").unwrap(), 0.2e-6));
        let clk = cell.group("pin", "CLK").unwrap();
        assert_eq!(clk.simple("clock"), Some("true"));
        assert!(close(clk.number("min_period").unwrap(), 4.5));
        assert_eq!(clk.groups_of("internal_power").count(), 2);
        // A bus is found as a group of its own kind.
        let addr = cell.group("bus", "ADDR").unwrap();
        assert_eq!(addr.simple("bus_type"), Some("ADDR_bus"));
        let setup = addr
            .groups_of("timing")
            .find(|t| t.simple("timing_type") == Some("setup_rising"))
            .unwrap();
        let value = setup
            .groups_of("rise_constraint")
            .next()
            .unwrap()
            .table()
            .unwrap();
        assert!(close(value.at(0.0, 0.0), 0.25));
        let dout = cell.group("bus", "DOUT").unwrap();
        let arc = dout.groups_of("timing").next().unwrap();
        let rise = arc.groups_of("cell_rise").next().unwrap().table().unwrap();
        // Between the two transition times and at the middle load.
        assert!(close(rise.at(0.11, 0.010), 2.0125));
        assert!(close(dout.number("max_capacitance").unwrap(), 0.05));
        // The stored form round-trips as well.
        let json = serde_json::to_string(&c).unwrap();
        assert_eq!(serde_json::from_str::<Characterisation>(&json).unwrap(), c);
    }

    #[test]
    fn incomplete_tables_are_recognised() {
        let mut t = constant(1e-9);
        assert!(t.is_complete());
        assert!((t.max() - 1.055e-9).abs() < 1e-18);
        // At an entry and between entries.
        assert!((t.at(20e-12, 10e-15) - 1.010e-9).abs() < 1e-18);
        assert!((t.at(110e-12, 5.5e-15) - 1.0075e-9).abs() < 1e-18);
        t.values_s[1].pop();
        assert!(!t.is_complete());
        t.values_s[1].push(f64::NAN);
        assert!(!t.is_complete());
    }
}
