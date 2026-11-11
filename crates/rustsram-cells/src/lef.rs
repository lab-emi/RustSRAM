// SPDX-License-Identifier: Apache-2.0
//! Reader for the cell abstracts of a LEF file: size, pins with their shapes, obstructions.
//!
//! Only `MACRO` blocks are read. Statements inside a macro that RustSRAM does not use
//! (`SYMMETRY`, `SITE`, `FOREIGN`, antenna data) are skipped by name; any other unknown
//! statement inside a `PORT` or `OBS` is an error, because it could change the geometry.

use std::collections::BTreeMap;

use rustsram_tech::{Dbu, Point, Rect};

/// Direction of a pin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PinDir {
    /// Input.
    Input,
    /// Output (including tristate outputs).
    Output,
    /// Bidirectional, or a supply.
    Inout,
}

/// What a pin carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PinUse {
    /// A signal.
    Signal,
    /// The power supply.
    Power,
    /// Ground.
    Ground,
    /// A clock.
    Clock,
}

/// A pin of a cell abstract.
#[derive(Clone, Debug)]
pub struct LefPin {
    /// Pin name.
    pub name: String,
    /// Direction.
    pub dir: PinDir,
    /// Use.
    pub use_: PinUse,
    /// Shapes as `(layer name, rectangle)`; polygons are cut into rectangles.
    pub shapes: Vec<(String, Rect)>,
}

/// A cell abstract.
#[derive(Clone, Debug)]
pub struct LefMacro {
    /// Cell name.
    pub name: String,
    /// `CLASS` value, e.g. `CORE` or `BLOCK`.
    pub class: String,
    /// Width.
    pub width: Dbu,
    /// Height.
    pub height: Dbu,
    /// Pins in file order.
    pub pins: Vec<LefPin>,
    /// Obstructions as `(layer name, rectangle)`.
    pub obs: Vec<(String, Rect)>,
}

impl LefMacro {
    /// The named pin.
    pub fn pin(&self, name: &str) -> Option<&LefPin> {
        self.pins.iter().find(|p| p.name == name)
    }
}

/// Errors of reading LEF.
#[derive(Debug, thiserror::Error)]
#[error("LEF line {line}: {message}")]
pub struct LefError {
    /// 1-based line of the offending token.
    pub line: usize,
    /// What is wrong.
    pub message: String,
}

struct Tokens<'a> {
    items: Vec<(&'a str, usize)>,
    pos: usize,
}

impl<'a> Tokens<'a> {
    fn new(text: &'a str) -> Self {
        let mut items = Vec::new();
        for (i, raw) in text.lines().enumerate() {
            let line = raw.split('#').next().unwrap_or("");
            let mut rest = line;
            while !rest.is_empty() {
                rest = rest.trim_start();
                if rest.is_empty() {
                    break;
                }
                let end = if rest.starts_with(';') {
                    1
                } else {
                    rest.find(|c: char| c.is_whitespace() || c == ';')
                        .unwrap_or(rest.len())
                };
                items.push((&rest[..end], i + 1));
                rest = &rest[end..];
            }
        }
        Self { items, pos: 0 }
    }

    fn peek(&self) -> Option<&'a str> {
        self.items.get(self.pos).map(|t| t.0)
    }

    fn line(&self) -> usize {
        self.items
            .get(self.pos.min(self.items.len().saturating_sub(1)))
            .map_or(0, |t| t.1)
    }

    fn next(&mut self) -> Result<&'a str, LefError> {
        let t = self.items.get(self.pos).ok_or(LefError {
            line: self.line(),
            message: "unexpected end of file".into(),
        })?;
        self.pos += 1;
        Ok(t.0)
    }

    fn err<T>(&self, message: impl Into<String>) -> Result<T, LefError> {
        Err(LefError {
            line: self.line(),
            message: message.into(),
        })
    }

    fn skip_statement(&mut self) -> Result<(), LefError> {
        while self.next()? != ";" {}
        Ok(())
    }

    fn expect(&mut self, what: &str) -> Result<(), LefError> {
        let t = self.next()?;
        if t == what {
            Ok(())
        } else {
            self.err(format!("expected {what}, found {t}"))
        }
    }

    fn length(&mut self, dbu_per_um: i64) -> Result<Dbu, LefError> {
        let t = self.next()?;
        let v: f64 = match t.parse() {
            Ok(v) => v,
            Err(_) => return self.err(format!("expected a number, found {t}")),
        };
        let scaled = v * dbu_per_um as f64;
        let rounded = scaled.round();
        if (scaled - rounded).abs() > 1e-6 {
            return self.err(format!("{t} um is not a whole number of database units"));
        }
        Ok(rounded as Dbu)
    }
}

/// Parses the `MACRO` blocks of a LEF text. At most `max_macros` macros are accepted.
pub fn parse(
    text: &str,
    dbu_per_um: i64,
    max_macros: usize,
) -> Result<BTreeMap<String, LefMacro>, LefError> {
    let mut t = Tokens::new(text);
    let mut out = BTreeMap::new();
    while let Some(tok) = t.peek() {
        if tok == "PROPERTYDEFINITIONS" {
            // The block lists object types such as `MACRO name STRING ;`, not macros.
            t.pos += 1;
            while !(t.next()? == "END" && t.peek() == Some("PROPERTYDEFINITIONS")) {}
            t.pos += 1;
            continue;
        }
        if tok != "MACRO" {
            t.pos += 1;
            continue;
        }
        t.pos += 1;
        let name = t.next()?.to_string();
        let mut m = LefMacro {
            name: name.clone(),
            class: String::new(),
            width: 0,
            height: 0,
            pins: Vec::new(),
            obs: Vec::new(),
        };
        loop {
            let tok = t.next()?;
            match tok {
                "END" => {
                    t.expect(&name)?;
                    break;
                }
                "CLASS" => {
                    m.class = t.next()?.to_string();
                    t.skip_statement()?;
                }
                "SIZE" => {
                    m.width = t.length(dbu_per_um)?;
                    t.expect("BY")?;
                    m.height = t.length(dbu_per_um)?;
                    t.expect(";")?;
                }
                "ORIGIN" => {
                    let (x, y) = (t.length(dbu_per_um)?, t.length(dbu_per_um)?);
                    if x != 0 || y != 0 {
                        return t.err("non-zero ORIGIN is not supported");
                    }
                    t.expect(";")?;
                }
                "PIN" => m.pins.push(pin(&mut t, dbu_per_um)?),
                "OBS" => m.obs = shapes(&mut t, dbu_per_um)?,
                "FOREIGN" | "SYMMETRY" | "SITE" | "PROPERTY" | "EEQ" | "SOURCE" => {
                    t.skip_statement()?
                }
                other => return t.err(format!("unsupported statement {other} in MACRO {name}")),
            }
        }
        if out.len() >= max_macros {
            return t.err(format!("more than {max_macros} macros"));
        }
        out.insert(name, m);
    }
    Ok(out)
}

fn pin(t: &mut Tokens<'_>, dbu_per_um: i64) -> Result<LefPin, LefError> {
    let name = t.next()?.to_string();
    let mut p = LefPin {
        name: name.clone(),
        dir: PinDir::Input,
        use_: PinUse::Signal,
        shapes: Vec::new(),
    };
    loop {
        match t.next()? {
            "END" => {
                t.expect(&name)?;
                return Ok(p);
            }
            "DIRECTION" => {
                p.dir = match t.next()? {
                    "INPUT" => PinDir::Input,
                    "OUTPUT" => PinDir::Output,
                    "INOUT" => PinDir::Inout,
                    other => return t.err(format!("unknown pin direction {other}")),
                };
                t.skip_statement()?;
            }
            "USE" => {
                p.use_ = match t.next()? {
                    "SIGNAL" | "ANALOG" => PinUse::Signal,
                    "POWER" => PinUse::Power,
                    "GROUND" => PinUse::Ground,
                    "CLOCK" => PinUse::Clock,
                    other => return t.err(format!("unknown pin use {other}")),
                };
                t.expect(";")?;
            }
            "PORT" => p.shapes.extend(shapes(t, dbu_per_um)?),
            "SHAPE"
            | "ANTENNAMODEL"
            | "ANTENNAGATEAREA"
            | "ANTENNADIFFAREA"
            | "ANTENNAPARTIALMETALAREA"
            | "ANTENNAPARTIALMETALSIDEAREA"
            | "ANTENNAPARTIALCUTAREA"
            | "ANTENNAMAXAREACAR"
            | "ANTENNAMAXSIDEAREACAR"
            | "ANTENNAMAXCUTCAR"
            | "TAPERRULE"
            | "NETEXPR"
            | "SUPPLYSENSITIVITY"
            | "GROUNDSENSITIVITY"
            | "MUSTJOIN"
            | "PROPERTY" => t.skip_statement()?,
            other => return t.err(format!("unsupported statement {other} in PIN {name}")),
        }
    }
}

/// Reads `LAYER`/`RECT`/`POLYGON` statements up to the closing `END`.
fn shapes(t: &mut Tokens<'_>, dbu_per_um: i64) -> Result<Vec<(String, Rect)>, LefError> {
    let mut out = Vec::new();
    let mut layer: Option<String> = None;
    loop {
        match t.next()? {
            "END" => return Ok(out),
            "LAYER" => {
                layer = Some(t.next()?.to_string());
                t.skip_statement()?;
            }
            "RECT" => {
                let Some(l) = layer.clone() else {
                    return t.err("RECT before LAYER");
                };
                if t.peek() == Some("MASK") {
                    t.pos += 2;
                }
                let r = Rect::new(
                    t.length(dbu_per_um)?,
                    t.length(dbu_per_um)?,
                    t.length(dbu_per_um)?,
                    t.length(dbu_per_um)?,
                );
                t.expect(";")?;
                out.push((l, r));
            }
            "POLYGON" => {
                let Some(l) = layer.clone() else {
                    return t.err("POLYGON before LAYER");
                };
                let mut pts = Vec::new();
                while t.peek() != Some(";") {
                    pts.push(Point::new(t.length(dbu_per_um)?, t.length(dbu_per_um)?));
                    if pts.len() > 4096 {
                        return t.err("polygon with more than 4096 points");
                    }
                }
                t.expect(";")?;
                match rustsram_tech::geom::rectilinear_to_rects(&pts) {
                    Some(rects) => out.extend(rects.into_iter().map(|r| (l.clone(), r))),
                    None => return t.err("polygon is not rectilinear"),
                }
            }
            "VIA" | "WIDTH" | "CLASS" => t.skip_statement()?,
            other => return t.err(format!("unsupported geometry statement {other}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"
VERSION 5.7 ;
PROPERTYDEFINITIONS
  MACRO CatenaDesignType STRING ;
END PROPERTYDEFINITIONS
MACRO demo_inv
  CLASS CORE ;
  ORIGIN 0 0 ;
  FOREIGN demo_inv 0 0 ;
  SIZE 1.44 BY 3.78 ;
  SYMMETRY X Y ;
  SITE CoreSite ;
  PIN A
    DIRECTION INPUT ;
    USE SIGNAL ;
    ANTENNAGATEAREA 0.2 LAYER Metal1 ;
    PORT
      LAYER Metal1 ;
        RECT 0.31 1.52 0.625 1.85 ;
    END
  END A
  PIN VDD
    DIRECTION INOUT ;
    USE POWER ;
    SHAPE ABUTMENT ;
    PORT
      LAYER Metal1 ;
        POLYGON 0 3.56 0 4 1.44 4 1.44 3.56 0.59 3.56 0.59 2.235 0.33 2.235 0.33 3.56 ;
    END
  END VDD
  OBS
    LAYER Metal1 ;
      RECT 0.1 0.5 0.2 0.9 ; # comment
  END
END demo_inv
END LIBRARY
"#;

    #[test]
    fn reads_size_pins_and_obstructions() {
        let macros = parse(SAMPLE, 1000, 16).unwrap();
        let m = &macros["demo_inv"];
        assert_eq!((m.width, m.height), (1440, 3780));
        assert_eq!(m.class, "CORE");
        let a = m.pin("A").unwrap();
        assert_eq!(
            a.shapes,
            vec![("Metal1".to_string(), Rect::new(310, 1520, 625, 1850))]
        );
        let vdd = m.pin("VDD").unwrap();
        assert_eq!(vdd.use_, PinUse::Power);
        assert_eq!(
            vdd.shapes.iter().map(|s| s.1.area()).sum::<i128>(),
            1440 * 440 + 260 * 1325
        );
        assert_eq!(m.obs.len(), 1);
    }

    #[test]
    fn unknown_geometry_statement_is_an_error() {
        let bad = SAMPLE.replace("RECT 0.1 0.5 0.2 0.9 ;", "PATH 0.1 0.5 0.2 0.5 ;");
        assert!(parse(&bad, 1000, 16).is_err());
    }

    #[test]
    fn off_grid_number_is_an_error() {
        let bad = SAMPLE.replace("SIZE 1.44 BY 3.78", "SIZE 1.4404 BY 3.78");
        assert!(parse(&bad, 1000, 16).is_err());
    }
}
