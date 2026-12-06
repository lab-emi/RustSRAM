// SPDX-License-Identifier: Apache-2.0
//! `spec.toml` schema documentation and starter specification rendering.

use std::fmt::Write as _;

use rustsram_spec::{MemorySpec, Ports, Product, WriteMask, limits};
use serde::Serialize;

/// Built-in PDK names accepted without `--tech`.
pub const BUILTIN_PDKS: &[&str] = &["ihp-sg13g2", "sky130hd", "gf180mcu-7t5v0"];

/// Explicit grammar for the `ports` field in `spec.toml`.
pub const PORTS_GRAMMAR: &str = "1rw | 2rw | <N>r<M>w";

/// Valid `column_mux` values.
pub const COLUMN_MUX_VALUES: &[u32] = &[1, 2, 4, 8, 16];

/// Structured description of one field in `spec.toml`.
#[derive(Clone, Debug, Serialize)]
pub struct FieldDoc {
    /// TOML field key.
    pub name: &'static str,
    /// Value type.
    pub value_type: &'static str,
    /// Whether the field is required.
    pub required: bool,
    /// Default value when omitted.
    pub default: Option<&'static str>,
    /// Allowed values, grammar, or numeric bounds.
    pub constraints: &'static str,
    /// Human-readable description.
    pub description: &'static str,
}

/// Named, valid example `spec.toml` document.
#[derive(Clone, Debug, Serialize)]
pub struct SpecExample {
    /// Short label for the example.
    pub label: &'static str,
    /// Complete valid `spec.toml` text.
    pub toml: &'static str,
}

/// Complete machine-readable description of the `rustsram` `spec.toml` schema.
#[derive(Clone, Debug, Serialize)]
pub struct SpecSchema {
    /// Whether unknown keys in `spec.toml` are rejected.
    pub deny_unknown_fields: bool,
    /// Maximum spec file size in bytes.
    pub max_file_bytes: usize,
    /// Built-in PDKs shipped with `rustsram`.
    pub builtin_pdks: &'static [&'static str],
    /// Grammar for the `ports` field.
    pub ports_grammar: &'static str,
    /// Valid `column_mux` values.
    pub column_mux_values: &'static [u32],
    /// Valid SRAM port strings.
    pub sram_ports: &'static [&'static str],
    /// Valid register-file port pattern and bounds.
    pub regfile_ports: &'static str,
    /// Maximum SRAM capacity in bits.
    pub max_sram_bits: u64,
    /// Maximum register-file capacity in bits.
    pub max_regfile_bits: u64,
    /// Maximum word width in bits.
    pub max_width_bits: u32,
    /// Ordered list of fields in `spec.toml`.
    pub fields: Vec<FieldDoc>,
    /// Valid, parseable `spec.toml` examples.
    pub examples: Vec<SpecExample>,
}

/// Canonical example for a single-port (`1rw`) SRAM.
pub const EXAMPLE_SRAM_1RW: &str = "\
name = \"sram_64x8_mux4\"
product = \"sram\"
pdk = \"ihp-sg13g2\"
words = 64
width = 8
ports = \"1rw\"
column_mux = 4
write_mask = \"none\"
chip_enable = true
";

/// Canonical example for a two-port (`1r1w`) SRAM with byte write mask.
pub const EXAMPLE_SRAM_1R1W: &str = "\
name = \"sram_256x16_1r1w\"
product = \"sram\"
pdk = \"sky130hd\"
words = 256
width = 16
ports = \"1r1w\"
column_mux = 4
write_mask = \"byte\"
chip_enable = true
";

/// Canonical example for a multi-port (`2r1w`) register file.
pub const EXAMPLE_REGFILE_2R1W: &str = "\
name = \"rf_32x32_2r1w\"
product = \"regfile\"
pdk = \"ihp-sg13g2\"
words = 32
width = 32
ports = \"2r1w\"
column_mux = 1
write_mask = \"none\"
registered_read = false
chip_enable = true
";

/// Returns the structured `spec.toml` schema description.
pub fn spec_schema() -> SpecSchema {
    SpecSchema {
        deny_unknown_fields: true,
        max_file_bytes: 64 * 1024,
        builtin_pdks: BUILTIN_PDKS,
        ports_grammar: PORTS_GRAMMAR,
        column_mux_values: COLUMN_MUX_VALUES,
        sram_ports: &["1rw", "1r1w", "2rw"],
        regfile_ports: "<N>r<M>w with 1 <= N <= 4 and 1 <= M <= 4 (e.g. 1r1w, 2r1w)",
        max_sram_bits: limits::SRAM_BITS,
        max_regfile_bits: limits::REGFILE_BITS,
        max_width_bits: limits::WIDTH,
        fields: vec![
            FieldDoc {
                name: "name",
                value_type: "string",
                required: true,
                default: None,
                constraints: "1..=64 chars of [A-Za-z0-9_], starting with an ASCII letter",
                description: "Macro identifier and top cell name in every generated view.",
            },
            FieldDoc {
                name: "product",
                value_type: "string",
                required: true,
                default: None,
                constraints: "\"sram\" | \"regfile\"",
                description: "Memory architecture: bitcell-array SRAM or standard-cell register file.",
            },
            FieldDoc {
                name: "pdk",
                value_type: "string",
                required: true,
                default: None,
                constraints: "built-in: \"ihp-sg13g2\" | \"sky130hd\" | \"gf180mcu-7t5v0\" (or custom via --tech)",
                description: "Technology description name matching the target PDK.",
            },
            FieldDoc {
                name: "words",
                value_type: "integer",
                required: true,
                default: None,
                constraints: ">= 2; power of two for sram; words*width <= 4,194,304 (sram) or 16,384 (regfile)",
                description: "Logical word depth of the memory.",
            },
            FieldDoc {
                name: "width",
                value_type: "integer",
                required: true,
                default: None,
                constraints: "1..=256 (CLI init-spec accepts --bits or --width)",
                description: "Bits per word.",
            },
            FieldDoc {
                name: "ports",
                value_type: "string",
                required: true,
                default: None,
                constraints: "grammar: 1rw | 2rw | <N>r<M>w (sram: 1rw, 1r1w, 2rw; regfile: <1..=4>r<1..=4>w)",
                description: "Port configuration (e.g. \"1rw\", \"1r1w\", \"2rw\", \"2r1w\").",
            },
            FieldDoc {
                name: "column_mux",
                value_type: "integer",
                required: false,
                default: Some("1"),
                constraints: "1 | 2 | 4 | 8 | 16; must divide words (CLI init-spec accepts --column-mux or --mux)",
                description: "Column multiplexing factor (words stored per physical row).",
            },
            FieldDoc {
                name: "write_mask",
                value_type: "string",
                required: false,
                default: Some("\"none\""),
                constraints: "\"none\" | \"bit\" | \"byte\" (\"byte\" requires width % 8 == 0)",
                description: "Write mask granularity.",
            },
            FieldDoc {
                name: "registered_read",
                value_type: "boolean",
                required: false,
                default: Some("false"),
                constraints: "true | false (register file read output pipeline stage)",
                description: "Whether register-file read data is registered on the read clock.",
            },
            FieldDoc {
                name: "chip_enable",
                value_type: "boolean",
                required: false,
                default: Some("false"),
                constraints: "true | false",
                description: "Whether to include an active-high chip enable pin (CE / R_CE).",
            },
        ],
        examples: vec![
            SpecExample {
                label: "Single-port SRAM (1rw, column_mux = 4)",
                toml: EXAMPLE_SRAM_1RW,
            },
            SpecExample {
                label: "Two-port SRAM (1r1w, byte write mask)",
                toml: EXAMPLE_SRAM_1R1W,
            },
            SpecExample {
                label: "Multi-port register file (2r1w)",
                toml: EXAMPLE_REGFILE_2R1W,
            },
        ],
    }
}

/// Renders the full human-readable `spec.toml` schema reference and examples.
pub fn render_schema_text() -> String {
    let schema = spec_schema();
    let mut out = String::new();
    let _ = writeln!(out, "RustSRAM spec.toml Schema");
    let _ = writeln!(out, "=========================");
    let _ = writeln!(
        out,
        "Strict TOML table (unknown fields are rejected; max file size: {} KiB).\n",
        schema.max_file_bytes / 1024
    );
    let _ = writeln!(out, "Fields:");
    for field in &schema.fields {
        let req = match (field.required, field.default) {
            (true, _) => "required".to_string(),
            (false, Some(def)) => format!("optional, default = {def}"),
            (false, None) => "optional".to_string(),
        };
        let _ = writeln!(out, "  {:<16} ({}, {})", field.name, field.value_type, req);
        let _ = writeln!(out, "    {}", field.description);
        let _ = writeln!(out, "    Allowed: {}", field.constraints);
    }
    let _ = writeln!(out, "\nPorts Grammar:");
    let _ = writeln!(out, "  {}", schema.ports_grammar);
    let _ = writeln!(out, "  - sram:    {}", schema.sram_ports.join(", "));
    let _ = writeln!(out, "  - regfile: {}", schema.regfile_ports);
    let _ = writeln!(out, "\nBuilt-in PDKs (use --tech <FILE> for custom PDKs):");
    for pdk in schema.builtin_pdks {
        let _ = writeln!(out, "  - {pdk}");
    }
    let _ = writeln!(out, "\nLimits:");
    let _ = writeln!(
        out,
        "  - word width:       1..={} bits",
        schema.max_width_bits
    );
    let _ = writeln!(
        out,
        "  - sram capacity:    up to {} bits (words must be a power of two)",
        schema.max_sram_bits
    );
    let _ = writeln!(
        out,
        "  - regfile capacity: up to {} bits",
        schema.max_regfile_bits
    );
    let _ = writeln!(
        out,
        "  - column_mux:       1, 2, 4, 8, or 16 (must divide words)"
    );
    let _ = writeln!(out, "\nValid Examples:");
    for example in &schema.examples {
        let _ = writeln!(out, "\n# {}", example.label);
        out.push_str(example.toml);
    }
    let _ = writeln!(
        out,
        "\nTip: generate a starter file directly with:\n  rustsram init-spec --pdk ihp-sg13g2 --words 64 --bits 8 --ports 1rw --column-mux 4 --out spec.toml"
    );
    out
}

/// Generates a valid default macro name for `rustsram init-spec` when `--name` is omitted.
pub fn default_macro_name(
    product: Product,
    words: u32,
    width: u32,
    ports: Ports,
    column_mux: u32,
) -> String {
    let prefix = match product {
        Product::Sram => "sram",
        Product::Regfile => "rf",
    };
    if column_mux > 1 {
        format!("{prefix}_{words}x{width}_{ports}_mux{column_mux}")
    } else {
        format!("{prefix}_{words}x{width}_{ports}")
    }
}

/// Renders a validated `MemorySpec` as a documented, parseable `spec.toml` file.
pub fn render_starter_spec_toml(spec: &MemorySpec) -> String {
    let org = spec.organisation();
    let product = match spec.product {
        Product::Sram => "sram",
        Product::Regfile => "regfile",
    };
    let write_mask = match spec.write_mask {
        WriteMask::None => "none",
        WriteMask::Bit => "bit",
        WriteMask::Byte => "byte",
    };
    let mut out = String::new();
    let _ = writeln!(
        out,
        "# RustSRAM specification generated by `rustsram init-spec`"
    );
    let _ = writeln!(
        out,
        "# Organisation: {} words x {} bits = {} bits ({} rows x {} cols, {} addr bits)",
        spec.words, spec.width, org.bits, org.rows, org.columns, org.addr_bits
    );
    let _ = writeln!(out, "# Ports grammar: {PORTS_GRAMMAR}");
    let _ = writeln!(out, "name = {:?}", spec.name);
    let _ = writeln!(out, "product = {:?}", product);
    let _ = writeln!(out, "pdk = {:?}", spec.pdk);
    let _ = writeln!(out, "words = {}", spec.words);
    let _ = writeln!(out, "width = {}", spec.width);
    let _ = writeln!(out, "ports = {:?}", spec.ports.to_string());
    let _ = writeln!(out, "column_mux = {}", spec.column_mux);
    let _ = writeln!(out, "write_mask = {:?}", write_mask);
    if spec.product == Product::Regfile || spec.registered_read {
        let _ = writeln!(out, "registered_read = {}", spec.registered_read);
    }
    let _ = writeln!(out, "chip_enable = {}", spec.chip_enable);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_schema_examples_parse_and_validate() {
        let schema = spec_schema();
        assert!(!schema.examples.is_empty());
        for ex in &schema.examples {
            let parsed = MemorySpec::from_toml(ex.toml)
                .unwrap_or_else(|e| panic!("example '{}' failed to parse: {e}", ex.label));
            assert!(
                BUILTIN_PDKS.contains(&parsed.pdk.as_str()),
                "example '{}' uses unknown PDK {}",
                ex.label,
                parsed.pdk
            );
        }
    }

    #[test]
    fn starter_spec_round_trips_cleanly() {
        let spec = MemorySpec {
            name: default_macro_name(Product::Sram, 128, 16, Ports::Rw1, 4),
            product: Product::Sram,
            pdk: "ihp-sg13g2".into(),
            words: 128,
            width: 16,
            ports: Ports::Rw1,
            column_mux: 4,
            write_mask: WriteMask::Byte,
            registered_read: false,
            chip_enable: true,
        };
        spec.validate().unwrap();
        let toml = render_starter_spec_toml(&spec);
        let parsed = MemorySpec::from_toml(&toml).unwrap();
        assert_eq!(parsed, spec);
    }
}
