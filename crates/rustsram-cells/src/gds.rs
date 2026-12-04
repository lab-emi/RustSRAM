// SPDX-License-Identifier: Apache-2.0
//! GDSII stream reader and writer for the subset layouts of memories use: boundaries,
//! paths, boxes, texts, single and array references, with right-angle orientations.
//!
//! The reader keeps every shape of every layer, so a cell imported from the PDK is written
//! back unchanged. Magnification other than 1 and angles that are not multiples of 90
//! degrees are errors, not approximations.

use std::fs;
use std::path::Path;

use rustsram_tech::{Dbu, GdsLayer, Orient, Point, Rect, Trans};

use crate::layout::{Array, Cell, CellId, Geometry, Inst, Label, Library, Shape};

/// Errors of reading or writing a GDSII stream.
#[derive(Debug, thiserror::Error)]
pub enum GdsError {
    /// The file could not be read or written.
    #[error("{0}")]
    Io(#[from] std::io::Error),
    /// The stream is larger than the reader's budget.
    #[error("GDS stream of {size} bytes exceeds the budget of {budget} bytes")]
    Budget {
        /// Size of the stream.
        size: u64,
        /// Allowed size.
        budget: u64,
    },
    /// The stream is malformed or uses a construct outside the supported subset.
    #[error("GDS record at byte {offset}: {message}")]
    Format {
        /// Byte offset of the record.
        offset: usize,
        /// What is wrong.
        message: String,
    },
    /// A reference names a structure the stream does not define.
    #[error("GDS reference to undefined structure {0}")]
    Undefined(String),
    /// The library cannot be written.
    #[error("cannot write GDS: {0}")]
    Write(String),
}

const HEADER: u8 = 0x00;
const BGNLIB: u8 = 0x01;
const LIBNAME: u8 = 0x02;
const UNITS: u8 = 0x03;
const ENDLIB: u8 = 0x04;
const BGNSTR: u8 = 0x05;
const STRNAME: u8 = 0x06;
const ENDSTR: u8 = 0x07;
const BOUNDARY: u8 = 0x08;
const PATH: u8 = 0x09;
const SREF: u8 = 0x0a;
const AREF: u8 = 0x0b;
const TEXT: u8 = 0x0c;
const LAYER: u8 = 0x0d;
const DATATYPE: u8 = 0x0e;
const WIDTH: u8 = 0x0f;
const XY: u8 = 0x10;
const ENDEL: u8 = 0x11;
const SNAME: u8 = 0x12;
const COLROW: u8 = 0x13;
const NODE: u8 = 0x15;
const TEXTTYPE: u8 = 0x16;
const PRESENTATION: u8 = 0x17;
const STRING: u8 = 0x19;
const STRANS: u8 = 0x1a;
const MAG: u8 = 0x1b;
const ANGLE: u8 = 0x1c;
const PATHTYPE: u8 = 0x21;
const BOX: u8 = 0x2d;
const BOXTYPE: u8 = 0x2e;

/// Units of a stream.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Units {
    /// Size of a database unit in user units.
    pub user_per_dbu: f64,
    /// Size of a database unit in metres.
    pub meters_per_dbu: f64,
}

/// Reads a GDSII file of at most `budget_bytes` bytes.
pub fn read_file(path: &Path, budget_bytes: u64) -> Result<(Library, Units), GdsError> {
    let size = fs::metadata(path)?.len();
    if size > budget_bytes {
        return Err(GdsError::Budget {
            size,
            budget: budget_bytes,
        });
    }
    read(&fs::read(path)?)
}

/// Parses a GDSII stream.
pub fn read(data: &[u8]) -> Result<(Library, Units), GdsError> {
    let mut lib = Library::new("");
    let mut units = Units {
        user_per_dbu: 1e-3,
        meters_per_dbu: 1e-9,
    };
    // Placements name their targets; resolve after all structures are known.
    let mut pending: Vec<(CellId, Vec<(String, Trans, Option<Array>)>)> = Vec::new();
    let mut pos = 0usize;
    let mut cell: Option<Cell> = None;
    let mut refs: Vec<(String, Trans, Option<Array>)> = Vec::new();
    let mut element: Option<Element> = None;
    let bad = |offset: usize, message: &str| GdsError::Format {
        offset,
        message: message.into(),
    };
    loop {
        if pos + 4 > data.len() {
            return Err(bad(pos, "stream ends without ENDLIB"));
        }
        let len = u16::from_be_bytes([data[pos], data[pos + 1]]) as usize;
        let (rec, _dtype) = (data[pos + 2], data[pos + 3]);
        if len < 4 || pos + len > data.len() {
            return Err(bad(pos, "record length out of range"));
        }
        let body = &data[pos + 4..pos + len];
        let at = pos;
        pos += len;
        match rec {
            HEADER | BGNLIB => {}
            LIBNAME => lib.name = string(body),
            UNITS => {
                if body.len() != 16 {
                    return Err(bad(at, "UNITS needs two 8-byte reals"));
                }
                units = Units {
                    user_per_dbu: real8(&body[0..8]),
                    meters_per_dbu: real8(&body[8..16]),
                };
            }
            BGNSTR => cell = Some(Cell::default()),
            STRNAME => match cell.as_mut() {
                Some(c) => c.name = string(body),
                None => return Err(bad(at, "STRNAME outside a structure")),
            },
            ENDSTR => {
                let c = cell
                    .take()
                    .ok_or_else(|| bad(at, "ENDSTR outside a structure"))?;
                let id = lib.add(c);
                pending.push((id, std::mem::take(&mut refs)));
            }
            BOUNDARY | PATH | SREF | AREF | TEXT | BOX | NODE => {
                if cell.is_none() {
                    return Err(bad(at, "element outside a structure"));
                }
                element = Some(Element::new(rec));
            }
            ENDEL => {
                let e = element
                    .take()
                    .ok_or_else(|| bad(at, "ENDEL without an element"))?;
                let c = cell.as_mut().expect("element implies structure");
                e.finish(c, &mut refs).map_err(|m| bad(at, &m))?;
            }
            ENDLIB => break,
            _ => {
                if let Some(e) = element.as_mut() {
                    e.record(rec, body).map_err(|m| bad(at, &m))?;
                }
            }
        }
    }
    for (id, list) in pending {
        for (name, trans, array) in list {
            let target = lib.id(&name).ok_or(GdsError::Undefined(name))?;
            lib.cell_mut(id).insts.push(Inst {
                cell: target,
                trans,
                array,
            });
        }
    }
    Ok((lib, units))
}

struct Element {
    kind: u8,
    layer: u16,
    datatype: u16,
    width: Dbu,
    pathtype: u8,
    xy: Vec<Point>,
    sname: String,
    text: String,
    mirror: bool,
    angle: f64,
    mag: f64,
    cols: u32,
    rows: u32,
}

impl Element {
    fn new(kind: u8) -> Self {
        Self {
            kind,
            layer: 0,
            datatype: 0,
            width: 0,
            pathtype: 0,
            xy: Vec::new(),
            sname: String::new(),
            text: String::new(),
            mirror: false,
            angle: 0.0,
            mag: 1.0,
            cols: 1,
            rows: 1,
        }
    }

    fn record(&mut self, rec: u8, body: &[u8]) -> Result<(), String> {
        let int2 = |b: &[u8]| -> Result<i16, String> {
            b.get(0..2)
                .map(|s| i16::from_be_bytes([s[0], s[1]]))
                .ok_or("short record".to_string())
        };
        match rec {
            LAYER => self.layer = int2(body)? as u16,
            DATATYPE | TEXTTYPE | BOXTYPE => self.datatype = int2(body)? as u16,
            WIDTH => {
                let w = body.get(0..4).ok_or("short WIDTH")?;
                self.width = i32::from_be_bytes([w[0], w[1], w[2], w[3]]) as Dbu;
            }
            PATHTYPE => self.pathtype = int2(body)? as u8,
            XY => {
                if !body.len().is_multiple_of(8) {
                    return Err("XY length is not a multiple of 8".into());
                }
                self.xy = body
                    .as_chunks::<8>()
                    .0
                    .iter()
                    .map(|c| {
                        Point::new(
                            i32::from_be_bytes([c[0], c[1], c[2], c[3]]) as Dbu,
                            i32::from_be_bytes([c[4], c[5], c[6], c[7]]) as Dbu,
                        )
                    })
                    .collect();
            }
            SNAME => self.sname = string(body),
            STRING => self.text = string(body),
            STRANS => self.mirror = int2(body)? as u16 & 0x8000 != 0,
            MAG => self.mag = real8(body.get(0..8).ok_or("short MAG")?),
            ANGLE => self.angle = real8(body.get(0..8).ok_or("short ANGLE")?),
            COLROW => {
                self.cols = int2(body)? as u32;
                self.rows = int2(body.get(2..).ok_or("short COLROW")?)? as u32;
            }
            PRESENTATION => {}
            _ => {} // properties and extensions carry no geometry RustSRAM uses
        }
        Ok(())
    }

    fn orient(&self) -> Result<Orient, String> {
        if (self.mag - 1.0).abs() > 1e-9 {
            return Err(format!("magnification {} is not supported", self.mag));
        }
        let quarter = self.angle / 90.0;
        if (quarter - quarter.round()).abs() > 1e-9 {
            return Err(format!(
                "angle {} is not a multiple of 90 degrees",
                self.angle
            ));
        }
        Ok(Orient::from_gds(
            self.mirror,
            (quarter.round() as i64).rem_euclid(4) as u8,
        ))
    }

    fn finish(
        mut self,
        cell: &mut Cell,
        refs: &mut Vec<(String, Trans, Option<Array>)>,
    ) -> Result<(), String> {
        let layer = GdsLayer(self.layer, self.datatype);
        match self.kind {
            BOUNDARY | BOX => {
                if self.xy.len() >= 2 && self.xy.first() == self.xy.last() {
                    self.xy.pop();
                }
                if self.xy.len() < 3 {
                    return Err("boundary with fewer than three points".into());
                }
                let geometry = match as_rect(&self.xy) {
                    Some(r) => Geometry::Rect(r),
                    None => Geometry::Polygon(self.xy),
                };
                cell.shapes.push(Shape { layer, geometry });
            }
            PATH => {
                if self.xy.len() < 2 {
                    return Err("path with fewer than two points".into());
                }
                cell.shapes.push(Shape {
                    layer,
                    geometry: Geometry::Path {
                        points: self.xy,
                        width: self.width.abs(),
                        pathtype: self.pathtype,
                    },
                });
            }
            TEXT => {
                let at = *self.xy.first().ok_or("text without a position")?;
                cell.labels.push(Label {
                    layer,
                    text: self.text,
                    at,
                });
            }
            SREF => {
                let at = *self.xy.first().ok_or("SREF without a position")?;
                refs.push((
                    self.sname.clone(),
                    Trans::new(self.orient()?, at.x, at.y),
                    None,
                ));
            }
            AREF => {
                if self.xy.len() != 3 || self.cols == 0 || self.rows == 0 {
                    return Err("AREF needs three points and positive COLROW".into());
                }
                let (o, c, r) = (self.xy[0], self.xy[1], self.xy[2]);
                let (cols, rows) = (self.cols as Dbu, self.rows as Dbu);
                if (c.x - o.x) % cols != 0
                    || (c.y - o.y) % cols != 0
                    || (r.x - o.x) % rows != 0
                    || (r.y - o.y) % rows != 0
                {
                    return Err("AREF pitch is not an integer number of database units".into());
                }
                let array = Array {
                    cols: self.cols,
                    rows: self.rows,
                    col_step: Point::new((c.x - o.x) / cols, (c.y - o.y) / cols),
                    row_step: Point::new((r.x - o.x) / rows, (r.y - o.y) / rows),
                };
                refs.push((
                    self.sname.clone(),
                    Trans::new(self.orient()?, o.x, o.y),
                    Some(array),
                ));
            }
            _ => {} // NODE elements carry no mask geometry
        }
        Ok(())
    }
}

fn as_rect(pts: &[Point]) -> Option<Rect> {
    if pts.len() != 4 {
        return None;
    }
    let r = Rect::new(pts[0].x, pts[0].y, pts[2].x, pts[2].y);
    let corner = |p: &Point| (p.x == r.x0 || p.x == r.x1) && (p.y == r.y0 || p.y == r.y1);
    let distinct = pts[0] != pts[1] && pts[1] != pts[2] && pts[2] != pts[3] && pts[3] != pts[0];
    let axis = (0..4).all(|i| {
        let (a, b) = (pts[i], pts[(i + 1) % 4]);
        a.x == b.x || a.y == b.y
    });
    (pts.iter().all(corner) && distinct && axis && r.width() > 0 && r.height() > 0).then_some(r)
}

fn string(body: &[u8]) -> String {
    let end = body.iter().position(|&b| b == 0).unwrap_or(body.len());
    String::from_utf8_lossy(&body[..end]).into_owned()
}

/// GDSII 8-byte excess-64 base-16 real to `f64`.
fn real8(b: &[u8]) -> f64 {
    let sign = if b[0] & 0x80 != 0 { -1.0 } else { 1.0 };
    let exponent = (b[0] & 0x7f) as i32 - 64;
    let mut mantissa = 0u64;
    for &byte in &b[1..8] {
        mantissa = (mantissa << 8) | byte as u64;
    }
    sign * (mantissa as f64) / 2f64.powi(56) * 16f64.powi(exponent)
}

fn to_real8(v: f64) -> [u8; 8] {
    if v == 0.0 {
        return [0; 8];
    }
    let sign = if v < 0.0 { 0x80u8 } else { 0 };
    let mut m = v.abs();
    let mut e = 64i32;
    while m >= 1.0 {
        m /= 16.0;
        e += 1;
    }
    while m < 1.0 / 16.0 {
        m *= 16.0;
        e -= 1;
    }
    let mantissa = (m * 2f64.powi(56)).round() as u64;
    let mut out = [0u8; 8];
    out[0] = sign | (e as u8 & 0x7f);
    for i in 0..7 {
        out[1 + i] = (mantissa >> (8 * (6 - i))) as u8;
    }
    out
}

struct Writer {
    out: Vec<u8>,
}

impl Writer {
    fn rec(&mut self, rec: u8, dtype: u8, body: &[u8]) {
        let len = body.len() + 4;
        debug_assert!(len <= u16::MAX as usize && len.is_multiple_of(2));
        self.out.extend_from_slice(&(len as u16).to_be_bytes());
        self.out.push(rec);
        self.out.push(dtype);
        self.out.extend_from_slice(body);
    }

    fn none(&mut self, rec: u8) {
        self.rec(rec, 0, &[]);
    }

    fn int2(&mut self, rec: u8, values: &[i16]) {
        let body: Vec<u8> = values.iter().flat_map(|v| v.to_be_bytes()).collect();
        self.rec(rec, 2, &body);
    }

    fn int4(&mut self, rec: u8, values: &[i32]) {
        let body: Vec<u8> = values.iter().flat_map(|v| v.to_be_bytes()).collect();
        self.rec(rec, 3, &body);
    }

    fn text(&mut self, rec: u8, s: &str) {
        let mut body = s.as_bytes().to_vec();
        if body.len() % 2 == 1 {
            body.push(0);
        }
        self.rec(rec, 6, &body);
    }

    fn xy(&mut self, pts: &[Point]) -> Result<(), GdsError> {
        let mut body = Vec::with_capacity(pts.len() * 8);
        for p in pts {
            for v in [p.x, p.y] {
                let v = i32::try_from(v)
                    .map_err(|_| GdsError::Write(format!("coordinate {v} exceeds 32 bits")))?;
                body.extend_from_slice(&v.to_be_bytes());
            }
        }
        if body.len() + 4 > u16::MAX as usize {
            return Err(GdsError::Write("polygon with more than 8190 points".into()));
        }
        self.rec(XY, 3, &body);
        Ok(())
    }

    fn strans(&mut self, o: Orient) {
        let (mirror, rot) = o.gds();
        if mirror || rot != 0 {
            // STRANS is a bit array (data type 1), not an integer; strict readers insist.
            self.rec(STRANS, 1, &[if mirror { 0x80 } else { 0 }, 0]);
            if rot != 0 {
                self.rec(ANGLE, 5, &to_real8(90.0 * rot as f64));
            }
        }
    }
}

/// Serialises a library, children before parents, with a fixed timestamp so that equal
/// libraries give equal bytes.
pub fn write(lib: &Library, units: Units) -> Result<Vec<u8>, GdsError> {
    let order = lib
        .children_first()
        .ok_or_else(|| GdsError::Write("cell hierarchy has a cycle".into()))?;
    let mut w = Writer { out: Vec::new() };
    let stamp = [1970i16, 1, 1, 0, 0, 0, 1970, 1, 1, 0, 0, 0];
    w.int2(HEADER, &[600]);
    w.int2(BGNLIB, &stamp);
    w.text(
        LIBNAME,
        if lib.name.is_empty() {
            "LIB"
        } else {
            &lib.name
        },
    );
    let mut u = Vec::new();
    u.extend_from_slice(&to_real8(units.user_per_dbu));
    u.extend_from_slice(&to_real8(units.meters_per_dbu));
    w.rec(UNITS, 5, &u);
    for id in order {
        let cell = lib.cell(id);
        w.int2(BGNSTR, &stamp);
        w.text(STRNAME, &cell.name);
        for shape in &cell.shapes {
            let GdsLayer(layer, datatype) = shape.layer;
            match &shape.geometry {
                Geometry::Rect(r) => {
                    w.none(BOUNDARY);
                    w.int2(LAYER, &[layer as i16]);
                    w.int2(DATATYPE, &[datatype as i16]);
                    w.xy(&[
                        Point::new(r.x0, r.y0),
                        Point::new(r.x1, r.y0),
                        Point::new(r.x1, r.y1),
                        Point::new(r.x0, r.y1),
                        Point::new(r.x0, r.y0),
                    ])?;
                }
                Geometry::Polygon(pts) => {
                    w.none(BOUNDARY);
                    w.int2(LAYER, &[layer as i16]);
                    w.int2(DATATYPE, &[datatype as i16]);
                    let mut closed = pts.clone();
                    closed.push(pts[0]);
                    w.xy(&closed)?;
                }
                Geometry::Path {
                    points,
                    width,
                    pathtype,
                } => {
                    w.none(PATH);
                    w.int2(LAYER, &[layer as i16]);
                    w.int2(DATATYPE, &[datatype as i16]);
                    w.int2(PATHTYPE, &[*pathtype as i16]);
                    w.int4(WIDTH, &[*width as i32]);
                    w.xy(points)?;
                }
            }
            w.none(ENDEL);
        }
        for label in &cell.labels {
            w.none(TEXT);
            w.int2(LAYER, &[label.layer.0 as i16]);
            w.int2(TEXTTYPE, &[label.layer.1 as i16]);
            w.xy(&[label.at])?;
            w.text(STRING, &label.text);
            w.none(ENDEL);
        }
        for inst in &cell.insts {
            let name = &lib.cell(inst.cell).name;
            match inst.array {
                None => {
                    w.none(SREF);
                    w.text(SNAME, name);
                    w.strans(inst.trans.orient);
                    w.xy(&[Point::new(inst.trans.dx, inst.trans.dy)])?;
                }
                Some(a) => {
                    w.none(AREF);
                    w.text(SNAME, name);
                    w.strans(inst.trans.orient);
                    w.int2(COLROW, &[a.cols as i16, a.rows as i16]);
                    let o = Point::new(inst.trans.dx, inst.trans.dy);
                    w.xy(&[
                        o,
                        Point::new(
                            o.x + a.col_step.x * a.cols as Dbu,
                            o.y + a.col_step.y * a.cols as Dbu,
                        ),
                        Point::new(
                            o.x + a.row_step.x * a.rows as Dbu,
                            o.y + a.row_step.y * a.rows as Dbu,
                        ),
                    ])?;
                }
            }
            w.none(ENDEL);
        }
        w.none(ENDSTR);
    }
    w.none(ENDLIB);
    Ok(w.out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn real8_round_trips() {
        for v in [1e-3, 1e-9, 90.0, 180.0, 270.0, 1.0, 0.0] {
            assert!((real8(&to_real8(v)) - v).abs() <= v.abs() * 1e-15, "{v}");
        }
    }

    #[test]
    fn library_round_trips() {
        let mut lib = Library::new("demo");
        let mut leaf = Cell::new("leaf");
        leaf.rect(GdsLayer(8, 0), Rect::new(0, 0, 160, 500));
        leaf.shapes.push(Shape {
            layer: GdsLayer(5, 0),
            geometry: Geometry::Polygon(
                [(0, 0), (40, 0), (40, 20), (20, 20), (20, 50), (0, 50)]
                    .map(|(x, y)| Point::new(x, y))
                    .to_vec(),
            ),
        });
        leaf.shapes.push(Shape {
            layer: GdsLayer(10, 0),
            geometry: Geometry::Path {
                points: vec![Point::new(0, 0), Point::new(0, 900)],
                width: 200,
                pathtype: 2,
            },
        });
        leaf.label(GdsLayer(8, 25), "A", Point::new(80, 250));
        let leaf = lib.add(leaf);
        let mut top = Cell::new("top");
        top.place(leaf, Trans::new(Orient::FS, 480, 3780));
        top.place(leaf, Trans::new(Orient::W, -5, 7));
        top.insts.push(Inst {
            cell: leaf,
            trans: Trans::new(Orient::S, 1000, 2000),
            array: Some(Array {
                cols: 3,
                rows: 2,
                col_step: Point::new(480, 0),
                row_step: Point::new(0, 3780),
            }),
        });
        lib.add(top);
        let units = Units {
            user_per_dbu: 1e-3,
            meters_per_dbu: 1e-9,
        };
        let bytes = write(&lib, units).unwrap();
        let (back, back_units) = read(&bytes).unwrap();
        assert_eq!(back.name, "demo");
        assert!((back_units.meters_per_dbu - 1e-9).abs() < 1e-24);
        for name in ["leaf", "top"] {
            let (a, b) = (lib.get(name).unwrap(), back.get(name).unwrap());
            assert_eq!(a.shapes, b.shapes);
            assert_eq!(a.labels, b.labels);
            assert_eq!(a.insts.len(), b.insts.len());
            for (x, y) in a.insts.iter().zip(&b.insts) {
                assert_eq!((x.trans, x.array), (y.trans, y.array));
            }
        }
        assert_eq!(
            write(&back, units).unwrap(),
            bytes,
            "writing is deterministic"
        );
    }

    #[test]
    fn truncated_stream_is_an_error() {
        let lib = Library::new("x");
        let bytes = write(
            &lib,
            Units {
                user_per_dbu: 1e-3,
                meters_per_dbu: 1e-9,
            },
        )
        .unwrap();
        assert!(read(&bytes[..bytes.len() - 4]).is_err());
    }
}
