// SPDX-License-Identifier: Apache-2.0
//! The specification of a memory, its validation, the organisation derived from it, and the
//! manifest that binds a compiled macro to a PDK revision and to the evidence of its checks.

pub mod manifest;

use std::fmt;
use std::path::Path;

use serde::{Deserialize, Serialize};

pub use manifest::{CheckRecord, CheckStatus, FileRecord, Manifest, PdkRecord};

/// What kind of memory is built.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Product {
    /// Latches from the standard-cell library with decoders and read multiplexers.
    Regfile,
    /// Bitcell array with custom periphery.
    Sram,
}

/// Granularity of the write mask.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum WriteMask {
    /// A write always writes the whole word.
    #[default]
    None,
    /// One mask bit per data bit.
    Bit,
    /// One mask bit per eight data bits.
    Byte,
}

impl WriteMask {
    /// Data bits covered by one mask bit for a word of `width` bits.
    pub fn granule(self, width: u32) -> u32 {
        match self {
            WriteMask::None => width,
            WriteMask::Bit => 1,
            WriteMask::Byte => 8,
        }
    }
}

/// Port configuration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ports {
    /// One read/write port.
    Rw1,
    /// Two read/write ports.
    Rw2,
    /// `read` read ports and `write` write ports (`1r1w` is the smallest).
    ReadWrite {
        /// Number of read ports.
        read: u32,
        /// Number of write ports.
        write: u32,
    },
}

impl Ports {
    /// Number of ports that can read.
    pub fn readers(self) -> u32 {
        match self {
            Ports::Rw1 => 1,
            Ports::Rw2 => 2,
            Ports::ReadWrite { read, .. } => read,
        }
    }

    /// Number of ports that can write.
    pub fn writers(self) -> u32 {
        match self {
            Ports::Rw1 => 1,
            Ports::Rw2 => 2,
            Ports::ReadWrite { write, .. } => write,
        }
    }
}

impl fmt::Display for Ports {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Ports::Rw1 => f.write_str("1rw"),
            Ports::Rw2 => f.write_str("2rw"),
            Ports::ReadWrite { read, write } => write!(f, "{read}r{write}w"),
        }
    }
}

impl std::str::FromStr for Ports {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, String> {
        let bad = || format!("ports `{s}`: expected 1rw, 2rw or <N>r<M>w such as 1r1w or 2r1w");
        match s {
            "1rw" => return Ok(Ports::Rw1),
            "2rw" => return Ok(Ports::Rw2),
            _ => {}
        }
        let body = s.strip_suffix('w').ok_or_else(bad)?;
        let (r, w) = body.split_once('r').ok_or_else(bad)?;
        let digits =
            |t: &str| !t.is_empty() && t.len() <= 2 && t.bytes().all(|b| b.is_ascii_digit());
        if !digits(r) || !digits(w) {
            return Err(bad());
        }
        let (read, write): (u32, u32) =
            (r.parse().map_err(|_| bad())?, w.parse().map_err(|_| bad())?);
        if read == 0 || write == 0 {
            return Err(bad());
        }
        Ok(Ports::ReadWrite { read, write })
    }
}

impl Serialize for Ports {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Ports {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

/// The specification of one memory macro.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemorySpec {
    /// Name of the macro; the top cell of every view.
    pub name: String,
    /// Register file or SRAM.
    pub product: Product,
    /// Name of the technology description.
    pub pdk: String,
    /// Number of words.
    pub words: u32,
    /// Bits per word.
    pub width: u32,
    /// Port configuration.
    pub ports: Ports,
    /// Words per physical row.
    #[serde(default = "one")]
    pub column_mux: u32,
    /// Write mask granularity.
    #[serde(default)]
    pub write_mask: WriteMask,
    /// Whether read data is registered at the read clock.
    #[serde(default)]
    pub registered_read: bool,
    /// Whether the macro has a chip enable.
    #[serde(default)]
    pub chip_enable: bool,
}

fn one() -> u32 {
    1
}

/// A specification that cannot be built, with the field at fault.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("specification: {field}: {message}")]
pub struct SpecError {
    /// Field at fault.
    pub field: &'static str,
    /// What is wrong and what is allowed.
    pub message: String,
}

/// Hard limits of the specification. A register file beyond these is an SRAM job.
pub mod limits {
    /// Largest register file in bits.
    pub const REGFILE_BITS: u64 = 16_384;
    /// Largest SRAM in bits.
    pub const SRAM_BITS: u64 = 4 * 1024 * 1024;
    /// Largest word width.
    pub const WIDTH: u32 = 256;
    /// Most read ports of a register file.
    pub const READ_PORTS: u32 = 4;
    /// Most write ports of a register file.
    pub const WRITE_PORTS: u32 = 4;
}

/// The physical organisation that follows from a specification.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Organisation {
    /// Physical rows.
    pub rows: u32,
    /// Physical storage columns (`width × column_mux`).
    pub columns: u32,
    /// Address bits.
    pub addr_bits: u32,
    /// Address bits that select the row.
    pub row_addr_bits: u32,
    /// Address bits that select the word within a row.
    pub col_addr_bits: u32,
    /// Mask bits per write port (0 without a mask).
    pub mask_bits: u32,
    /// Stored bits.
    pub bits: u64,
}

impl MemorySpec {
    /// Reads a specification from TOML text and validates it.
    pub fn from_toml(text: &str) -> Result<Self, SpecError> {
        let spec: MemorySpec = toml::from_str(text).map_err(|e| SpecError {
            field: "file",
            message: e.to_string(),
        })?;
        spec.validate()?;
        Ok(spec)
    }

    /// Reads a specification from a file of at most 64 KiB and validates it.
    pub fn from_file(path: &Path) -> Result<Self, SpecError> {
        let io = |e: std::io::Error| SpecError {
            field: "file",
            message: format!("{}: {e}", path.display()),
        };
        if std::fs::metadata(path).map_err(io)?.len() > 64 * 1024 {
            return Err(SpecError {
                field: "file",
                message: "larger than 64 KiB".into(),
            });
        }
        Self::from_toml(&std::fs::read_to_string(path).map_err(io)?)
    }

    /// The specification as canonical TOML.
    pub fn to_toml(&self) -> String {
        toml::to_string(self).expect("a specification serialises")
    }

    /// Checks every field and their combinations.
    pub fn validate(&self) -> Result<(), SpecError> {
        let err = |field: &'static str, message: String| Err(SpecError { field, message });
        let name_ok = !self.name.is_empty()
            && self.name.len() <= 64
            && self
                .name
                .bytes()
                .next()
                .is_some_and(|b| b.is_ascii_alphabetic())
            && self
                .name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_');
        if !name_ok {
            return err(
                "name",
                "must be 1 to 64 characters of [A-Za-z0-9_] starting with a letter".into(),
            );
        }
        if self.pdk.is_empty()
            || !self
                .pdk
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return err(
                "pdk",
                "must name a technology description, e.g. ihp-sg13g2".into(),
            );
        }
        if self.words < 2 {
            return err("words", "at least 2".into());
        }
        if self.width == 0 || self.width > limits::WIDTH {
            return err("width", format!("1 to {}", limits::WIDTH));
        }
        if !self.column_mux.is_power_of_two() || self.column_mux > 16 {
            return err("column_mux", "1, 2, 4, 8 or 16".into());
        }
        if !self.words.is_multiple_of(self.column_mux) {
            return err(
                "column_mux",
                format!("must divide the {} words", self.words),
            );
        }
        if self.write_mask == WriteMask::Byte && !self.width.is_multiple_of(8) {
            return err(
                "write_mask",
                "byte mask needs a width that is a multiple of 8".into(),
            );
        }
        let bits = self.words as u64 * self.width as u64;
        match self.product {
            Product::Regfile => {
                let Ports::ReadWrite { read, write } = self.ports else {
                    return err(
                        "ports",
                        "a register file has separate read and write ports: <N>r<M>w".into(),
                    );
                };
                if read > limits::READ_PORTS || write > limits::WRITE_PORTS {
                    return err(
                        "ports",
                        format!(
                            "at most {} read and {} write ports",
                            limits::READ_PORTS,
                            limits::WRITE_PORTS
                        ),
                    );
                }
                if bits > limits::REGFILE_BITS {
                    return err(
                        "words",
                        format!(
                            "a register file holds at most {} bits; use product = \"sram\"",
                            limits::REGFILE_BITS
                        ),
                    );
                }
            }
            Product::Sram => {
                match self.ports {
                    Ports::Rw1 | Ports::Rw2 | Ports::ReadWrite { read: 1, write: 1 } => {}
                    _ => return err("ports", "an SRAM is 1rw, 1r1w or 2rw".into()),
                }
                if !self.words.is_power_of_two() {
                    return err("words", "an SRAM needs a power of two".into());
                }
                if bits > limits::SRAM_BITS {
                    return err("words", format!("at most {} bits", limits::SRAM_BITS));
                }
            }
        }
        Ok(())
    }

    /// The organisation of a validated specification.
    pub fn organisation(&self) -> Organisation {
        let addr_bits = bits_for(self.words);
        let col_addr_bits = self.column_mux.trailing_zeros();
        let mask_bits = match self.write_mask {
            WriteMask::None => 0,
            m => self.width / m.granule(self.width),
        };
        Organisation {
            rows: self.words / self.column_mux,
            columns: self.width * self.column_mux,
            addr_bits,
            row_addr_bits: addr_bits - col_addr_bits,
            col_addr_bits,
            mask_bits,
            bits: self.words as u64 * self.width as u64,
        }
    }
}

/// Bits needed to address `n` items (`n >= 2`).
pub fn bits_for(n: u32) -> u32 {
    32 - (n - 1).leading_zeros()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rf() -> MemorySpec {
        MemorySpec::from_toml(
            r#"
            name = "rf_32x32"
            product = "regfile"
            pdk = "ihp-sg13g2"
            words = 32
            width = 32
            ports = "2r1w"
            "#,
        )
        .unwrap()
    }

    #[test]
    fn defaults_and_organisation() {
        let spec = rf();
        assert_eq!(spec.ports, Ports::ReadWrite { read: 2, write: 1 });
        assert_eq!(spec.column_mux, 1);
        assert_eq!(spec.write_mask, WriteMask::None);
        let org = spec.organisation();
        assert_eq!(
            (
                org.rows,
                org.columns,
                org.addr_bits,
                org.mask_bits,
                org.bits
            ),
            (32, 32, 5, 0, 1024)
        );
        let again = MemorySpec::from_toml(&spec.to_toml()).unwrap();
        assert_eq!(again, spec);
    }

    #[test]
    fn non_power_of_two_words_round_up_the_address() {
        let mut spec = rf();
        spec.words = 31;
        spec.validate().unwrap();
        assert_eq!(spec.organisation().addr_bits, 5);
        spec.words = 33;
        assert_eq!(spec.organisation().addr_bits, 6);
    }

    #[test]
    fn rejected_specifications_name_the_field() {
        let cases: Vec<(&str, Box<dyn Fn(&mut MemorySpec)>)> = vec![
            ("name", Box::new(|s| s.name = "9lives".into())),
            ("name", Box::new(|s| s.name = "a b".into())),
            ("words", Box::new(|s| s.words = 1)),
            ("width", Box::new(|s| s.width = 0)),
            ("column_mux", Box::new(|s| s.column_mux = 3)),
            (
                "column_mux",
                Box::new(|s| {
                    s.words = 6;
                    s.column_mux = 4
                }),
            ),
            (
                "write_mask",
                Box::new(|s| {
                    s.width = 12;
                    s.write_mask = WriteMask::Byte
                }),
            ),
            ("ports", Box::new(|s| s.ports = Ports::Rw1)),
            (
                "ports",
                Box::new(|s| s.ports = Ports::ReadWrite { read: 5, write: 1 }),
            ),
            (
                "words",
                Box::new(|s| {
                    s.words = 1024;
                    s.width = 64
                }),
            ),
            (
                "ports",
                Box::new(|s| {
                    s.product = Product::Sram;
                    s.ports = Ports::ReadWrite { read: 2, write: 1 }
                }),
            ),
            (
                "words",
                Box::new(|s| {
                    s.product = Product::Sram;
                    s.ports = Ports::Rw1;
                    s.words = 48
                }),
            ),
        ];
        for (field, change) in cases {
            let mut spec = rf();
            change(&mut spec);
            assert_eq!(spec.validate().unwrap_err().field, field, "{spec:?}");
        }
    }

    #[test]
    fn unknown_keys_and_port_strings_are_rejected() {
        assert!(
            MemorySpec::from_toml(
                "name='a'\nproduct='regfile'\npdk='x'\nwords=4\nwidth=4\nports='1r1w'\nbist=true"
            )
            .is_err()
        );
        for bad in [
            "", "rw", "0r1w", "1r0w", "1r1", "r1w", "1w1r", "100r1w", "+1r1w",
        ] {
            assert!(bad.parse::<Ports>().is_err(), "{bad}");
        }
        assert_eq!("1r1w".parse::<Ports>().unwrap().to_string(), "1r1w");
        assert_eq!("2rw".parse::<Ports>().unwrap(), Ports::Rw2);
    }
}
