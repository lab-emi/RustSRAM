// SPDX-License-Identifier: Apache-2.0
//! A reader for Liberty files: groups, attributes and look-up tables, as much as it takes
//! to read the constraints, capacitances and leakage of the PDK's cells.
//!
//! The file is parsed into a tree of [`Group`]s without interpreting it. Anything the
//! syntax does not allow is an error with its line; nothing is skipped silently. Size and
//! nesting are bounded.

use std::path::Path;

/// Largest Liberty file that is read (bytes).
pub const MAX_BYTES: u64 = 256 * 1024 * 1024;
/// Deepest nesting of groups.
const MAX_DEPTH: usize = 32;

/// Why a Liberty file could not be read.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum LibertyError {
    /// The file could not be read.
    #[error("{0}")]
    Io(String),
    /// The text is not Liberty.
    #[error("line {line}: {message}")]
    Syntax {
        /// Line of the offending token, from 1.
        line: usize,
        /// What was expected.
        message: String,
    },
    /// The file does not hold what was asked for.
    #[error("{0}")]
    Missing(String),
}

/// The value of an attribute.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Value {
    /// `name : value ;`
    Simple(String),
    /// `name (a, b, …) ;`
    Complex(Vec<String>),
}

/// A group: `kind (args) { attributes and groups }`.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Group {
    /// Group keyword (`library`, `cell`, `pin`, `timing`, …).
    pub kind: String,
    /// Arguments in the parentheses, unquoted.
    pub args: Vec<String>,
    /// Attributes in file order.
    pub attributes: Vec<(String, Value)>,
    /// Nested groups in file order.
    pub groups: Vec<Group>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Token {
    Word(String),
    Open,
    Close,
    Left,
    Right,
    Colon,
    Semicolon,
    Comma,
}

fn tokens(text: &str) -> Result<Vec<(Token, usize)>, LibertyError> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let (mut i, mut line) = (0usize, 1usize);
    let syntax = |line: usize, message: &str| LibertyError::Syntax {
        line,
        message: message.to_string(),
    };
    while i < bytes.len() {
        let c = bytes[i];
        match c {
            b'\n' => {
                line += 1;
                i += 1;
            }
            b' ' | b'\t' | b'\r' => i += 1,
            // A backslash before a line end continues the line.
            b'\\' => i += 1,
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                let start = line;
                i += 2;
                loop {
                    match bytes.get(i) {
                        None => return Err(syntax(start, "comment without an end")),
                        Some(b'*') if bytes.get(i + 1) == Some(&b'/') => {
                            i += 2;
                            break;
                        }
                        Some(b'\n') => {
                            line += 1;
                            i += 1;
                        }
                        Some(_) => i += 1,
                    }
                }
            }
            b'"' => {
                let start = line;
                let mut s = String::new();
                i += 1;
                loop {
                    match bytes.get(i) {
                        None => return Err(syntax(start, "string without an end")),
                        Some(b'"') => {
                            i += 1;
                            break;
                        }
                        // A continued string: the backslash and the line end are not part
                        // of it.
                        Some(b'\\') if matches!(bytes.get(i + 1), Some(b'\n' | b'\r')) => {
                            i += 1;
                        }
                        Some(b'\n') => {
                            line += 1;
                            i += 1;
                        }
                        Some(b'\r') => i += 1,
                        Some(&b) => {
                            s.push(b as char);
                            i += 1;
                        }
                    }
                }
                out.push((Token::Word(s), start));
            }
            b'(' => {
                out.push((Token::Left, line));
                i += 1;
            }
            b')' => {
                out.push((Token::Right, line));
                i += 1;
            }
            b'{' => {
                out.push((Token::Open, line));
                i += 1;
            }
            b'}' => {
                out.push((Token::Close, line));
                i += 1;
            }
            b':' => {
                out.push((Token::Colon, line));
                i += 1;
            }
            b';' => {
                out.push((Token::Semicolon, line));
                i += 1;
            }
            b',' => {
                out.push((Token::Comma, line));
                i += 1;
            }
            _ => {
                let start = i;
                while i < bytes.len()
                    && !matches!(
                        bytes[i],
                        b' ' | b'\t'
                            | b'\r'
                            | b'\n'
                            | b'('
                            | b')'
                            | b'{'
                            | b'}'
                            | b':'
                            | b';'
                            | b','
                            | b'"'
                            | b'\\'
                    )
                {
                    i += 1;
                }
                if i == start {
                    return Err(syntax(line, "unexpected character"));
                }
                out.push((Token::Word(text[start..i].to_string()), line));
            }
        }
    }
    Ok(out)
}

struct Parser {
    tokens: Vec<(Token, usize)>,
    at: usize,
}

impl Parser {
    fn line(&self) -> usize {
        self.tokens
            .get(self.at)
            .or(self.tokens.last())
            .map_or(1, |t| t.1)
    }

    fn error<T>(&self, message: &str) -> Result<T, LibertyError> {
        Err(LibertyError::Syntax {
            line: self.line(),
            message: message.to_string(),
        })
    }

    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.at).map(|t| &t.0)
    }

    fn word(&mut self) -> Result<String, LibertyError> {
        match self.tokens.get(self.at) {
            Some((Token::Word(w), _)) => {
                let w = w.clone();
                self.at += 1;
                Ok(w)
            }
            _ => self.error("expected a name or a value"),
        }
    }

    /// The words between `(` and `)`, separated by commas or spaces.
    fn arguments(&mut self) -> Result<Vec<String>, LibertyError> {
        let mut out = Vec::new();
        loop {
            match self.peek() {
                Some(Token::Right) => {
                    self.at += 1;
                    return Ok(out);
                }
                Some(Token::Comma) => self.at += 1,
                Some(Token::Word(_)) => out.push(self.word()?),
                _ => return self.error("expected a value or `)`"),
            }
        }
    }

    /// The statements of a group body up to its closing brace, into `group`.
    fn body(&mut self, group: &mut Group, depth: usize) -> Result<(), LibertyError> {
        if depth > MAX_DEPTH {
            return self.error("groups are nested too deeply");
        }
        loop {
            match self.peek() {
                Some(Token::Close) => {
                    self.at += 1;
                    return Ok(());
                }
                Some(Token::Semicolon) => self.at += 1,
                Some(Token::Word(_)) => {
                    let name = self.word()?;
                    match self.peek() {
                        Some(Token::Colon) => {
                            self.at += 1;
                            // A value may be several words (an expression).
                            let mut value = self.word()?;
                            while let Some(Token::Word(_)) = self.peek() {
                                value.push(' ');
                                value.push_str(&self.word()?);
                            }
                            if self.peek() == Some(&Token::Semicolon) {
                                self.at += 1;
                            }
                            group.attributes.push((name, Value::Simple(value)));
                        }
                        Some(Token::Left) => {
                            self.at += 1;
                            let args = self.arguments()?;
                            if self.peek() == Some(&Token::Open) {
                                self.at += 1;
                                let mut inner = Group {
                                    kind: name,
                                    args,
                                    ..Group::default()
                                };
                                self.body(&mut inner, depth + 1)?;
                                group.groups.push(inner);
                            } else {
                                if self.peek() == Some(&Token::Semicolon) {
                                    self.at += 1;
                                }
                                group.attributes.push((name, Value::Complex(args)));
                            }
                        }
                        _ => return self.error("expected `:` or `(` after a name"),
                    }
                }
                None => return self.error("a group is not closed"),
                _ => return self.error("expected a statement"),
            }
        }
    }
}

/// Parses the text of a Liberty file into its `library` group.
pub fn parse(text: &str) -> Result<Group, LibertyError> {
    let mut parser = Parser {
        tokens: tokens(text)?,
        at: 0,
    };
    let kind = parser.word()?;
    if parser.peek() != Some(&Token::Left) {
        return parser.error("expected `(` after the first group name");
    }
    parser.at += 1;
    let args = parser.arguments()?;
    if parser.peek() != Some(&Token::Open) {
        return parser.error("expected `{`");
    }
    parser.at += 1;
    let mut library = Group {
        kind,
        args,
        ..Group::default()
    };
    parser.body(&mut library, 1)?;
    if parser.at != parser.tokens.len() {
        return parser.error("text after the end of the library");
    }
    Ok(library)
}

/// Reads and parses a Liberty file of at most [`MAX_BYTES`].
pub fn read(path: &Path) -> Result<Group, LibertyError> {
    let io = |e: std::io::Error| LibertyError::Io(format!("{}: {e}", path.display()));
    if std::fs::metadata(path).map_err(io)?.len() > MAX_BYTES {
        return Err(LibertyError::Io(format!(
            "{} is larger than {MAX_BYTES} bytes",
            path.display()
        )));
    }
    parse(&std::fs::read_to_string(path).map_err(io)?)
}

/// A look-up table: one or two axes and the values, row by row.
#[derive(Clone, Debug, PartialEq)]
pub struct Table {
    /// First axis (rows); one entry for a table with one axis or none.
    pub index_1: Vec<f64>,
    /// Second axis (columns); empty for a table with one axis.
    pub index_2: Vec<f64>,
    /// `values[i][j]` belongs to `index_1[i]` and `index_2[j]`.
    pub values: Vec<Vec<f64>>,
}

fn numbers(words: &[String]) -> Option<Vec<f64>> {
    words
        .iter()
        .flat_map(|w| w.split([',', ' ']))
        .filter(|t| !t.trim().is_empty())
        .map(|t| t.trim().parse::<f64>().ok())
        .collect()
}

/// Position of `x` on `axis` as a segment and a fraction along it; values outside the axis
/// are extrapolated from the nearest segment.
fn segment(axis: &[f64], x: f64) -> (usize, f64) {
    if axis.len() < 2 {
        return (0, 0.0);
    }
    let i = axis
        .partition_point(|a| *a <= x)
        .saturating_sub(1)
        .min(axis.len() - 2);
    let span = axis[i + 1] - axis[i];
    (
        i,
        if span == 0.0 {
            0.0
        } else {
            (x - axis[i]) / span
        },
    )
}

impl Table {
    /// The value at `(x1, x2)`, linear between the grid points and beyond them.
    pub fn at(&self, x1: f64, x2: f64) -> f64 {
        let (i, fi) = segment(&self.index_1, x1);
        let row = |r: usize| -> f64 {
            let v = &self.values[r.min(self.values.len() - 1)];
            if v.len() < 2 {
                return v[0];
            }
            let (j, fj) = segment(&self.index_2, x2);
            let j = j.min(v.len() - 2);
            v[j] + (v[j + 1] - v[j]) * fj
        };
        if self.values.len() < 2 {
            return row(0);
        }
        row(i) + (row(i + 1) - row(i)) * fi
    }
}

impl Group {
    /// The first nested group of `kind` whose first argument is `name`.
    pub fn group(&self, kind: &str, name: &str) -> Option<&Group> {
        self.groups
            .iter()
            .find(|g| g.kind == kind && g.args.first().is_some_and(|a| a == name))
    }

    /// Every nested group of `kind`.
    pub fn groups_of<'a>(&'a self, kind: &'a str) -> impl Iterator<Item = &'a Group> + 'a {
        self.groups.iter().filter(move |g| g.kind == kind)
    }

    /// The value of a simple attribute.
    pub fn simple(&self, name: &str) -> Option<&str> {
        self.attributes.iter().find_map(|(n, v)| match v {
            Value::Simple(s) if n == name => Some(s.as_str()),
            _ => None,
        })
    }

    /// The value of a simple attribute as a number.
    pub fn number(&self, name: &str) -> Option<f64> {
        self.simple(name)?.trim().parse().ok()
    }

    /// The arguments of a complex attribute.
    pub fn complex(&self, name: &str) -> Option<&[String]> {
        self.attributes.iter().find_map(|(n, v)| match v {
            Value::Complex(a) if n == name => Some(a.as_slice()),
            _ => None,
        })
    }

    /// This group as a look-up table (`index_1`, `index_2`, `values`).
    pub fn table(&self) -> Option<Table> {
        let flat = numbers(self.complex("values")?)?;
        let index_1 = self
            .complex("index_1")
            .and_then(numbers)
            .unwrap_or_default();
        let index_2 = self
            .complex("index_2")
            .and_then(numbers)
            .unwrap_or_default();
        let columns = match (index_1.len(), index_2.len()) {
            (_, 0) if index_1.is_empty() => flat.len(),
            // One axis: a single row along it.
            (n, 0) => n,
            (_, m) => m,
        };
        if columns == 0 || flat.len() % columns != 0 {
            return None;
        }
        let (index_1, index_2) = if index_2.is_empty() {
            // The single axis is the one the values run along.
            (Vec::new(), index_1)
        } else {
            (index_1, index_2)
        };
        let values: Vec<Vec<f64>> = flat.chunks(columns).map(<[f64]>::to_vec).collect();
        if !index_1.is_empty() && index_1.len() != values.len() {
            return None;
        }
        Some(Table {
            index_1,
            index_2,
            values,
        })
    }
}

/// The scale of a unit attribute such as `"1ns"` or `"1pW"` in SI units (`1e-9`, `1e-12`).
pub fn unit(text: &str) -> Option<f64> {
    let t = text.trim();
    let digits = t
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(t.len());
    let number: f64 = t[..digits].parse().ok()?;
    let prefix = match t[digits..].chars().next()? {
        'f' => 1e-15,
        'p' => 1e-12,
        'n' => 1e-9,
        'u' => 1e-6,
        'm' => 1e-3,
        'k' => 1e3,
        'V' | 'A' | 'W' | 's' | 'F' => 1.0,
        _ => return None,
    };
    Some(number * prefix)
}

/// The cells of a library that a characterisation reads, with the library's units.
#[derive(Clone, Debug)]
pub struct CellLibrary {
    library: Group,
    /// Seconds per time unit.
    pub time: f64,
    /// Farads per capacitance unit.
    pub capacitance: f64,
    /// Watts per leakage unit.
    pub leakage: f64,
}

impl CellLibrary {
    /// Wraps a parsed library after reading its units.
    pub fn new(library: Group) -> Result<Self, LibertyError> {
        let missing = |what: &str| LibertyError::Missing(format!("the library has no {what}"));
        let time = library
            .simple("time_unit")
            .and_then(unit)
            .ok_or_else(|| missing("time_unit"))?;
        let leakage = library
            .simple("leakage_power_unit")
            .and_then(unit)
            .ok_or_else(|| missing("leakage_power_unit"))?;
        let capacitance = match library.complex("capacitive_load_unit") {
            Some([number, prefix]) => {
                let n: f64 = number
                    .parse()
                    .map_err(|_| missing("capacitive_load_unit"))?;
                let scale = match prefix.to_ascii_lowercase().as_str() {
                    "ff" => 1e-15,
                    "pf" => 1e-12,
                    _ => return Err(missing("capacitive_load_unit in fF or pF")),
                };
                n * scale
            }
            _ => return Err(missing("capacitive_load_unit")),
        };
        Ok(Self {
            library,
            time,
            capacitance,
            leakage,
        })
    }

    /// Reads a library from a file.
    pub fn read(path: &Path) -> Result<Self, LibertyError> {
        Self::new(read(path)?)
    }

    /// The parsed library.
    pub fn library(&self) -> &Group {
        &self.library
    }

    fn cell(&self, cell: &str) -> Result<&Group, LibertyError> {
        self.library
            .group("cell", cell)
            .ok_or_else(|| LibertyError::Missing(format!("no cell {cell}")))
    }

    fn pin<'a>(&'a self, cell: &str, pin: &str) -> Result<&'a Group, LibertyError> {
        self.cell(cell)?
            .group("pin", pin)
            .ok_or_else(|| LibertyError::Missing(format!("{cell}: no pin {pin}")))
    }

    /// Static power of a cell in watts.
    pub fn cell_leakage_w(&self, cell: &str) -> Result<f64, LibertyError> {
        let group = self.cell(cell)?;
        if let Some(v) = group.number("cell_leakage_power") {
            return Ok(v * self.leakage);
        }
        // Standard Liberty fallback when a library provides `leakage_power()` groups
        // instead of a scalar `cell_leakage_power` attribute (e.g. GF180MCU).
        if let Some(v) = group
            .groups_of("leakage_power")
            .find(|g| g.simple("when").is_none())
            .and_then(|g| g.number("value"))
        {
            return Ok(v * self.leakage);
        }
        let values: Vec<f64> = group
            .groups_of("leakage_power")
            .filter_map(|g| g.number("value"))
            .collect();
        if !values.is_empty() {
            return Ok((values.iter().sum::<f64>() / values.len() as f64) * self.leakage);
        }
        Err(LibertyError::Missing(format!(
            "{cell}: no cell_leakage_power"
        )))
    }

    /// Input capacitance of a pin in farads.
    pub fn pin_capacitance_f(&self, cell: &str, pin: &str) -> Result<f64, LibertyError> {
        self.pin(cell, pin)?
            .number("capacitance")
            .map(|v| v * self.capacitance)
            .ok_or_else(|| LibertyError::Missing(format!("{cell}/{pin}: no capacitance")))
    }

    /// A constraint of `pin` against `related` in seconds: `timing_type` is for example
    /// `setup_rising` or `hold_falling`, `table` is `rise_constraint` or `fall_constraint`.
    /// The table is read at the transition times of the related pin and of the constrained
    /// pin (seconds).
    pub fn constraint_s(
        &self,
        cell: &str,
        pin: &str,
        related: &str,
        timing_type: &str,
        table: &str,
        related_transition_s: f64,
        constrained_transition_s: f64,
    ) -> Result<f64, LibertyError> {
        let missing = || {
            LibertyError::Missing(format!(
                "{cell}/{pin}: no {table} of {timing_type} against {related}"
            ))
        };
        let timing = self
            .pin(cell, pin)?
            .groups_of("timing")
            .find(|t| {
                t.simple("related_pin") == Some(related)
                    && t.simple("timing_type") == Some(timing_type)
            })
            .ok_or_else(missing)?;
        let values = timing
            .groups_of(table)
            .next()
            .and_then(Group::table)
            .ok_or_else(missing)?;
        // Constraint tables: index_1 is the related pin, index_2 the constrained pin.
        Ok(values.at(
            related_transition_s / self.time,
            constrained_transition_s / self.time,
        ) * self.time)
    }

    /// Delay from `related` to output `pin` in seconds from table `table` (`cell_rise`,
    /// `cell_fall`, `rise_transition`, `fall_transition`), at an input transition time in
    /// seconds and a load in farads. The first timing group against `related` is used.
    pub fn delay_s(
        &self,
        cell: &str,
        pin: &str,
        related: &str,
        table: &str,
        transition_s: f64,
        load_f: f64,
    ) -> Result<f64, LibertyError> {
        let missing =
            || LibertyError::Missing(format!("{cell}/{pin}: no {table} against {related}"));
        let timing = self
            .pin(cell, pin)?
            .groups_of("timing")
            .find(|t| t.simple("related_pin") == Some(related))
            .ok_or_else(missing)?;
        let values = timing
            .groups_of(table)
            .next()
            .and_then(Group::table)
            .ok_or_else(missing)?;
        Ok(values.at(transition_s / self.time, load_f / self.capacitance) * self.time)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXT: &str = r#"
/* a comment
   over two lines */
library (demo) {
  time_unit : "1ns";
  leakage_power_unit : "1pW";
  capacitive_load_unit (1,pf);
  nom_voltage : 1.2;
  lu_table_template (t) { variable_1 : related_pin_transition; index_1 ("1,2"); }
  cell (dff) {
    area : 48.9;
    cell_leakage_power : 1250.5;
    pin (D) {
      capacitance : 0.0019;
      direction : "input";
      timing () {
        related_pin : "CLK";
        timing_type : setup_rising;
        rise_constraint (t) {
          index_1 ("0.01, 0.1");
          index_2 ("0.02, 0.2");
          values ("0.10, 0.12", \
                  "0.20, 0.22");
        }
      }
    }
    pin (Q) {
      direction : output;
      function : "IQ";
      timing () {
        related_pin : "CLK";
        cell_rise (t) { index_1 ("0.01, 0.1"); index_2 ("0.001, 0.101"); values ("0.2, 0.4", "0.3, 0.5"); }
      }
    }
  }
}
"#;

    #[test]
    fn groups_attributes_and_tables_are_read() {
        let lib = parse(TEXT).unwrap();
        assert_eq!(
            (lib.kind.as_str(), lib.args.as_slice()),
            ("library", &["demo".to_string()][..])
        );
        assert_eq!(lib.number("nom_voltage"), Some(1.2));
        let cell = lib.group("cell", "dff").unwrap();
        assert_eq!(cell.number("area"), Some(48.9));
        assert_eq!(
            cell.group("pin", "Q").unwrap().simple("function"),
            Some("IQ")
        );
        let cells = CellLibrary::new(lib).unwrap();
        assert!((cells.cell_leakage_w("dff").unwrap() - 1250.5e-12).abs() < 1e-18);
        assert!((cells.pin_capacitance_f("dff", "D").unwrap() - 1.9e-15).abs() < 1e-21);
        // On a grid point, between two, and beyond the table.
        let setup = |related: f64, own: f64| {
            cells
                .constraint_s(
                    "dff",
                    "D",
                    "CLK",
                    "setup_rising",
                    "rise_constraint",
                    related,
                    own,
                )
                .unwrap()
        };
        assert!((setup(0.01e-9, 0.02e-9) - 0.10e-9).abs() < 1e-15);
        assert!((setup(0.055e-9, 0.11e-9) - 0.16e-9).abs() < 1e-15);
        assert!((setup(0.19e-9, 0.2e-9) - 0.32e-9).abs() < 1e-15);
        let delay = cells
            .delay_s("dff", "Q", "CLK", "cell_rise", 0.01e-9, 0.051e-12)
            .unwrap();
        assert!((delay - 0.3e-9).abs() < 1e-15);
        assert!(cells.cell_leakage_w("nope").is_err());
        assert!(
            cells
                .constraint_s(
                    "dff",
                    "D",
                    "CLK",
                    "hold_rising",
                    "rise_constraint",
                    0.0,
                    0.0
                )
                .is_err()
        );
    }

    #[test]
    fn broken_text_is_an_error_with_its_line() {
        assert!(matches!(
            parse("library (x) {\n  a : 1;\n"),
            Err(LibertyError::Syntax { line: 2, .. })
        ));
        assert!(matches!(
            parse("library (x) {\n  cell (a) {\n    b }\n}"),
            Err(LibertyError::Syntax { line: 3, .. })
        ));
        assert!(parse("library (x) { } trailing").is_err());
        assert!(parse("/* open").is_err());
        assert!(parse("library (x) { a : \"open").is_err());
    }

    #[test]
    fn leakage_falls_back_to_leakage_power_groups() {
        let lib = parse(
            r#"
library (gf) {
  time_unit : "1ns";
  capacitive_load_unit (1, pf);
  leakage_power_unit : "1uW";
  cell (with_default) {
    leakage_power () {
      when : "!A";
      value : "0.001";
    }
    leakage_power () {
      value : "0.002";
    }
  }
  cell (states_only) {
    leakage_power () {
      when : "!A";
      value : "0.001";
    }
    leakage_power () {
      when : "A";
      value : "0.003";
    }
  }
}
"#,
        )
        .unwrap();
        let cells = CellLibrary::new(lib).unwrap();
        assert!((cells.cell_leakage_w("with_default").unwrap() - 2e-9).abs() < 1e-18);
        assert!((cells.cell_leakage_w("states_only").unwrap() - 2e-9).abs() < 1e-18);
    }

    #[test]
    fn units_and_one_dimensional_tables() {
        assert_eq!(unit("1ns"), Some(1e-9));
        assert_eq!(unit("1pW"), Some(1e-12));
        assert_eq!(unit("10ps"), Some(1e-11));
        assert_eq!(unit("1V"), Some(1.0));
        assert_eq!(unit("ns"), None);
        let lib = parse(
            "library (x) { g (t) { index_1 (\"1, 3\"); values (\"10, 30\"); } s (t) { values (\"7\"); } }",
        )
        .unwrap();
        let one = lib.groups_of("g").next().unwrap().table().unwrap();
        assert_eq!(one.at(0.0, 2.0), 20.0);
        let scalar = lib.groups_of("s").next().unwrap().table().unwrap();
        assert_eq!(scalar.at(5.0, 5.0), 7.0);
    }
}
