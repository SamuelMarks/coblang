//! Pure-Rust WebAssembly Core Module (`\0asm\x01\x00\x00\x00`) and WASI Preview 2 Component Model
//! (`\0asm\x0d\x00\x01\x00`) binary parser, structural validator, signature resolver, and section profiler.

#![forbid(unsafe_code)]

use std::fmt;
use std::fs;
use std::path::Path;

use coblang_common::{CoblangError, Result};

/// Binary container format identified by the 8-byte WebAssembly header.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WasmArtifactFormat {
    /// Core WebAssembly 1.0/2.0 module (`\0asm\x01\x00\x00\x00`).
    CoreModule,
    /// WASI Preview 2 Component Model binary (`\0asm\x0d\x00\x01\x00`).
    ComponentModel,
}

/// Core WebAssembly value type (`valtype`) encoded inside `Type` section signatures.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WasmValType {
    /// 32-bit integer (`0x7F`).
    I32,
    /// 64-bit integer (`0x7E`).
    I64,
    /// 32-bit IEEE 754 float (`0x7D`).
    F32,
    /// 64-bit IEEE 754 float (`0x7C`).
    F64,
    /// 128-bit SIMD vector (`0x7B`).
    V128,
    /// Function reference (`0x70`).
    FuncRef,
    /// External host reference (`0x6F`).
    ExternRef,
}

impl WasmValType {
    /// Decodes a single-byte WebAssembly `valtype` opcode.
    ///
    /// # Arguments
    ///
    /// * `byte` - Encoded `valtype` byte.
    #[must_use]
    pub const fn from_opcode(byte: u8) -> Option<Self> {
        match byte {
            0x7F => Some(Self::I32),
            0x7E => Some(Self::I64),
            0x7D => Some(Self::F32),
            0x7C => Some(Self::F64),
            0x7B => Some(Self::V128),
            0x70 => Some(Self::FuncRef),
            0x6F => Some(Self::ExternRef),
            _ => None,
        }
    }

    /// Returns the canonical WAT type keyword (`"i32"`, `"i64"`, `"f32"`, `"f64"`, `"v128"`, etc.).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::I32 => "i32",
            Self::I64 => "i64",
            Self::F32 => "f32",
            Self::F64 => "f64",
            Self::V128 => "v128",
            Self::FuncRef => "funcref",
            Self::ExternRef => "externref",
        }
    }
}

/// Function type signature `(params) -> (results)` decoded from a Core `Type` section (`0x60`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct WasmFuncSignature {
    /// Ordered parameter value types.
    pub params: Vec<WasmValType>,
    /// Ordered result value types.
    pub results: Vec<WasmValType>,
}

impl fmt::Display for WasmFuncSignature {
    /// Formats `(param, ...) -> (result, ...)` into `f`.
    ///
    /// # Arguments
    ///
    /// * `f` - Destination formatter.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let p: Vec<&str> = self
            .params
            .iter()
            .copied()
            .map(WasmValType::as_str)
            .collect();
        let r: Vec<&str> = self
            .results
            .iter()
            .copied()
            .map(WasmValType::as_str)
            .collect();
        write!(f, "({}) -> ({})", p.join(", "), r.join(", "))
    }
}

/// WebAssembly import/export descriptor kind (`0x00..=0x04`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WasmExternalKind {
    /// Function import/export (`0x00`).
    Func,
    /// Indirect table import/export (`0x01`).
    Table,
    /// Linear memory import/export (`0x02`).
    Memory,
    /// Mutable/immutable global import/export (`0x03`).
    Global,
    /// Exception tag import/export (`0x04`).
    Tag,
}

impl WasmExternalKind {
    /// Decodes a single-byte import/export external kind discriminator.
    ///
    /// # Arguments
    ///
    /// * `byte` - External kind byte (`0x00..=0x04`).
    #[must_use]
    pub const fn from_byte(byte: u8) -> Option<Self> {
        match byte {
            0x00 => Some(Self::Func),
            0x01 => Some(Self::Table),
            0x02 => Some(Self::Memory),
            0x03 => Some(Self::Global),
            0x04 => Some(Self::Tag),
            _ => None,
        }
    }
}

/// Classified WebAssembly section identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WasmSectionKind {
    /// Custom metadata/DWARF/name section (`0`).
    Custom,
    /// Function signature type table (`1`).
    Type,
    /// Host imports (`2`).
    Import,
    /// Defined function type-index vector (`3`).
    Function,
    /// Indirect function/reference tables (`4`).
    Table,
    /// Linear memory descriptors (`5`).
    Memory,
    /// Global variables (`6`).
    Global,
    /// Exported items (`7`).
    Export,
    /// Module start function index (`8`).
    Start,
    /// Table element segments (`9`).
    Element,
    /// Function bytecode bodies (`10`).
    Code,
    /// Linear-memory active/passive data segments (`11`).
    Data,
    /// Bulk-memory passive data segment count (`12`).
    DataCount,
    /// WASI Preview 2 Component Model section (`1..=12` inside a component container).
    ComponentSection(u8),
}

impl WasmSectionKind {
    /// Maps a Core WebAssembly section ID (`0..=12`) to [`WasmSectionKind`].
    ///
    /// # Arguments
    ///
    /// * `id` - Raw section ID byte.
    #[must_use]
    pub const fn from_core_id(id: u8) -> Option<Self> {
        match id {
            0 => Some(Self::Custom),
            1 => Some(Self::Type),
            2 => Some(Self::Import),
            3 => Some(Self::Function),
            4 => Some(Self::Table),
            5 => Some(Self::Memory),
            6 => Some(Self::Global),
            7 => Some(Self::Export),
            8 => Some(Self::Start),
            9 => Some(Self::Element),
            10 => Some(Self::Code),
            11 => Some(Self::Data),
            12 => Some(Self::DataCount),
            _ => None,
        }
    }
}

/// Byte-size telemetry for a single section inside a `.wasm` binary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WasmSectionMetric {
    /// Section classification.
    pub kind: WasmSectionKind,
    /// Decoded UTF-8 custom section name when `kind == WasmSectionKind::Custom`.
    pub custom_name: Option<String>,
    /// Exact payload byte length (excluding the section ID and LEB128 length prefix).
    pub payload_bytes: usize,
}

/// Decoded import entry from a Core `Import` section (`2`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WasmImportEntry {
    /// Host module namespace (e.g. `"wasi_snapshot_preview1"` or `"env"`).
    pub module: String,
    /// Imported field name (e.g. `"fd_write"`).
    pub name: String,
    /// Imported entity kind.
    pub kind: WasmExternalKind,
    /// Type index into `ValidatedWasmArtifactSummary::types` when `kind == WasmExternalKind::Func`.
    pub func_type_idx: Option<u32>,
}

/// Decoded export entry from a Core `Export` section (`7`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WasmExportEntry {
    /// Exported symbol name (e.g. `"_start"`, `"memory"`, `"wizer.initialize"`, `"CALC_TAX"`).
    pub name: String,
    /// Exported entity kind.
    pub kind: WasmExternalKind,
    /// Entity index within its index space.
    pub index: u32,
    /// Resolved function signature when `kind == WasmExternalKind::Func`.
    pub signature: Option<WasmFuncSignature>,
}

/// Linear-memory bounds decoded from a Core `Memory` (`5`) or `Import` (`2`) section.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WasmLinearMemorySummary {
    /// Initial linear-memory allocation in `64 KiB` pages.
    pub initial_pages: u64,
    /// Optional maximum growth limit in `64 KiB` pages.
    pub max_pages: Option<u64>,
    /// Whether the memory is shared across threads (`+atomics`).
    pub shared: bool,
    /// Whether 64-bit addressing (`Memory64` / `wasm64`) is enabled.
    pub memory64: bool,
}

/// Complete validated summary and per-section byte breakdown of a `.wasm` artifact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedWasmArtifactSummary {
    /// Core module vs WASI Preview 2 component container format.
    pub format: WasmArtifactFormat,
    /// Total artifact byte size.
    pub total_bytes: usize,
    /// Ordered per-section byte-size breakdown.
    pub sections: Vec<WasmSectionMetric>,
    /// Decoded function signature table (`Type` section).
    pub types: Vec<WasmFuncSignature>,
    /// Decoded host imports (`Import` section).
    pub imports: Vec<WasmImportEntry>,
    /// Decoded exports (`Export` section).
    pub exports: Vec<WasmExportEntry>,
    /// Primary linear-memory descriptor (defined or imported), if present.
    pub memory: Option<WasmLinearMemorySummary>,
    /// `true` when custom section `"name"` is present.
    pub has_name_section: bool,
    /// `true` when at least one DWARF `.debug_*` custom section is present.
    pub has_dwarf_debug_info: bool,
}

impl ValidatedWasmArtifactSummary {
    /// Returns `true` if `symbol` appears in `self.exports`.
    ///
    /// # Arguments
    ///
    /// * `symbol` - Exact WASM export name to query.
    #[must_use]
    pub fn exports_symbol(&self, symbol: &str) -> bool {
        self.exports.iter().any(|e| e.name == symbol)
    }

    /// Looks up the [`WasmFuncSignature`] of an exported function named `symbol`.
    ///
    /// # Arguments
    ///
    /// * `symbol` - Exported function name.
    #[must_use]
    pub fn exported_func_signature(&self, symbol: &str) -> Option<&WasmFuncSignature> {
        self.exports
            .iter()
            .find(|e| e.kind == WasmExternalKind::Func && e.name == symbol)
            .and_then(|e| e.signature.as_ref())
    }

    /// Sums payload bytes across all `Code` sections.
    #[must_use]
    pub fn code_section_bytes(&self) -> usize {
        self.sections
            .iter()
            .filter(|s| s.kind == WasmSectionKind::Code)
            .map(|s| s.payload_bytes)
            .sum()
    }

    /// Sums payload bytes across all `Data` sections.
    #[must_use]
    pub fn data_section_bytes(&self) -> usize {
        self.sections
            .iter()
            .filter(|s| s.kind == WasmSectionKind::Data)
            .map(|s| s.payload_bytes)
            .sum()
    }
}

/// Bounds-checked byte cursor over a WebAssembly binary buffer (`0` `[]` indexing).
struct WasmCursor<'a> {
    /// Display path or label for [`CoblangError::WasmBinaryValidation`].
    label: &'a str,
    /// Underlying full binary slice.
    buf: &'a [u8],
    /// Current read byte offset.
    pos: usize,
}

impl<'a> WasmCursor<'a> {
    /// Creates a new cursor starting at `base_offset` over `slice`.
    ///
    /// # Arguments
    ///
    /// * `label` - Artifact display path.
    /// * `slice` - Subslice to read.
    /// * `base_offset` - Starting offset for diagnostic reporting (`0` for root).
    const fn new(label: &'a str, slice: &'a [u8], base_offset: usize) -> (Self, usize) {
        (
            Self {
                label,
                buf: slice,
                pos: 0,
            },
            base_offset,
        )
    }

    /// Constructs a [`CoblangError::WasmBinaryValidation`] at `base + self.pos`.
    ///
    /// # Arguments
    ///
    /// * `base` - Base offset of `self.buf` inside the root file.
    /// * `msg` - Validation failure message.
    fn err(&self, base: usize, msg: impl Into<String>) -> CoblangError {
        CoblangError::WasmBinaryValidation {
            path: std::path::PathBuf::from(self.label),
            offset: base.saturating_add(self.pos),
            message: msg.into(),
        }
    }

    /// Consumes and returns the next byte, or `None` when all bytes in `self.buf` are consumed.
    fn next_u8(&mut self) -> Option<u8> {
        let b = self.buf.get(self.pos).copied()?;
        self.pos += 1;
        Some(b)
    }

    /// Reads a single byte or fails with unexpected-EOF [`CoblangError::WasmBinaryValidation`].
    ///
    /// # Arguments
    ///
    /// * `base` - Base offset of `self.buf` inside the root file.
    ///
    /// # Errors
    ///
    /// Returns `CoblangError` if an input constraint, I/O operation, or lowering invariant fails.
    fn read_u8(&mut self, base: usize) -> Result<u8> {
        let b = self
            .buf
            .get(self.pos)
            .copied()
            .ok_or_else(|| self.err(base, "unexpected end of WebAssembly binary"))?;
        self.pos += 1;
        Ok(b)
    }

    /// Reads an exact subslice of `len` bytes or fails on truncation.
    ///
    /// # Arguments
    ///
    /// * `len` - Byte length to consume.
    /// * `base` - Base offset of `self.buf` inside the root file.
    ///
    /// # Errors
    ///
    /// Returns `CoblangError` if an input constraint, I/O operation, or lowering invariant fails.
    fn read_bytes(&mut self, len: usize, base: usize) -> Result<&'a [u8]> {
        let end = self.pos.saturating_add(len);
        let slice = self
            .buf
            .get(self.pos..end)
            .ok_or_else(|| self.err(base, "section payload extends past end of file"))?;
        self.pos = end;
        Ok(slice)
    }

    /// Reads an unsigned 32-bit LEB128 integer (up to 5 bytes, rejecting trailing overflow bits).
    ///
    /// # Arguments
    ///
    /// * `base` - Base offset of `self.buf` inside the root file.
    ///
    /// # Errors
    ///
    /// Returns `CoblangError::WasmBinaryValidation` (or a propagated `CoblangError`) if validation, parsing, or execution fails.
    fn read_uleb_u32(&mut self, base: usize) -> Result<u32> {
        let start_pos = self.pos;
        let mut result = 0_u32;
        let mut shift = 0_u32;
        loop {
            let byte = self.read_u8(base)?;
            if shift == 28 && (byte & 0xF0) != 0 {
                return Err(CoblangError::WasmBinaryValidation {
                    path: std::path::PathBuf::from(self.label),
                    offset: base.saturating_add(start_pos),
                    message: String::from("u32 LEB128 integer overflow"),
                });
            }
            result |= u32::from(byte & 0x7F) << shift;
            if (byte & 0x80) == 0 {
                return Ok(result);
            }
            shift += 7;
        }
    }

    /// Reads an unsigned 64-bit LEB128 integer (up to 10 bytes, used for `memory64` page limits).
    ///
    /// # Arguments
    ///
    /// * `base` - Base offset of `self.buf` inside the root file.
    ///
    /// # Errors
    ///
    /// Returns `CoblangError::WasmBinaryValidation` (or a propagated `CoblangError`) if validation, parsing, or execution fails.
    fn read_uleb_u64(&mut self, base: usize) -> Result<u64> {
        let start_pos = self.pos;
        let mut result = 0_u64;
        let mut shift = 0_u32;
        loop {
            let byte = self.read_u8(base)?;
            if shift == 63 && (byte & 0xFE) != 0 {
                return Err(CoblangError::WasmBinaryValidation {
                    path: std::path::PathBuf::from(self.label),
                    offset: base.saturating_add(start_pos),
                    message: String::from("u64 LEB128 integer overflow"),
                });
            }
            result |= u64::from(byte & 0x7F) << shift;
            if (byte & 0x80) == 0 {
                return Ok(result);
            }
            shift += 7;
        }
    }

    /// Reads a length-prefixed UTF-8 WebAssembly name string.
    ///
    /// # Arguments
    ///
    /// * `base` - Base offset of `self.buf` inside the root file.
    ///
    /// # Errors
    ///
    /// Returns `CoblangError::WasmBinaryValidation` (or a propagated `CoblangError`) if validation, parsing, or execution fails.
    fn read_name(&mut self, base: usize) -> Result<String> {
        let str_off = self.pos;
        let len = self.read_uleb_u32(base)? as usize;
        let raw = self.read_bytes(len, base)?;
        std::str::from_utf8(raw).map(String::from).map_err(|_err| {
            CoblangError::WasmBinaryValidation {
                path: std::path::PathBuf::from(self.label),
                offset: base.saturating_add(str_off),
                message: String::from("invalid UTF-8 in WebAssembly name"),
            }
        })
    }
}

/// Reads a `.wasm` file from `path` and validates/profiles its header, sections, and ABI signatures.
///
/// # Arguments
///
/// * `path` - Filesystem path to the `.wasm` module or component.
///
/// # Errors
///
/// Returns [`CoblangError::Io`] if reading `path` fails or [`CoblangError::WasmBinaryValidation`] if malformed.
pub fn validate_and_profile_wasm_file(path: &Path) -> Result<ValidatedWasmArtifactSummary> {
    let bytes = fs::read(path)?;
    let label = path.display().to_string();
    validate_and_profile_wasm_bytes(&label, &bytes)
}

/// Validates and profiles an in-memory WebAssembly Core module or WASI Preview 2 component.
///
/// # Arguments
///
/// * `path_label` - Display path or identifier for validation diagnostics.
/// * `bytes` - Raw `.wasm` binary bytes.
///
/// # Errors
///
/// Returns [`CoblangError::WasmBinaryValidation`] on malformed magic/version, truncated sections,
/// invalid LEB128 integers, invalid UTF-8 names, or out-of-range function type indices.
pub fn validate_and_profile_wasm_bytes(
    path_label: &str,
    bytes: &[u8],
) -> Result<ValidatedWasmArtifactSummary> {
    let Some((header, body)) = bytes.split_at_checked(8) else {
        return Err(CoblangError::WasmBinaryValidation {
            path: std::path::PathBuf::from(path_label),
            offset: 0,
            message: format!("truncated WebAssembly header ({} bytes < 8)", bytes.len()),
        });
    };
    if !header.starts_with(b"\0asm") {
        return Err(CoblangError::WasmBinaryValidation {
            path: std::path::PathBuf::from(path_label),
            offset: 0,
            message: String::from("missing `\\0asm` WebAssembly magic header"),
        });
    }
    let format = if header.ends_with(b"\x01\x00\x00\x00") {
        WasmArtifactFormat::CoreModule
    } else if header.ends_with(b"\x0d\x00\x01\x00") {
        WasmArtifactFormat::ComponentModel
    } else {
        return Err(CoblangError::WasmBinaryValidation {
            path: std::path::PathBuf::from(path_label),
            offset: 4,
            message: String::from(
                "unsupported WebAssembly version bytes (expected core v1 or component v13)",
            ),
        });
    };
    let (mut cur, base) = WasmCursor::new(path_label, body, 8);
    let mut summary = ValidatedWasmArtifactSummary {
        format,
        total_bytes: bytes.len(),
        sections: Vec::new(),
        types: Vec::new(),
        imports: Vec::new(),
        exports: Vec::new(),
        memory: None,
        has_name_section: false,
        has_dwarf_debug_info: false,
    };
    let mut func_type_space: Vec<u32> = Vec::new();
    let mut pending_exports: Vec<(String, WasmExternalKind, u32, usize)> = Vec::new();

    while let Some(sec_id) = cur.next_u8() {
        let sec_off = base + cur.pos - 1;
        let payload_len = cur.read_uleb_u32(base)? as usize;
        let payload_off = base + cur.pos;
        let payload = cur.read_bytes(payload_len, base)?;
        parse_single_wasm_section(
            path_label,
            (sec_id, sec_off, payload_off),
            payload,
            &mut summary,
            &mut func_type_space,
            &mut pending_exports,
        )?;
    }

    finalize_export_signatures(path_label, &mut summary, &func_type_space, pending_exports)?;
    Ok(summary)
}

/// Parses one section payload and updates `summary`, `func_type_space`, and `pending_exports`.
///
/// # Arguments
///
/// * `label` - Artifact display label.
/// * `meta` - `(sec_id, sec_off, payload_off)` tuple.
/// * `payload` - Raw section payload bytes.
/// * `summary` - Mutable [`ValidatedWasmArtifactSummary`].
/// * `func_type_space` - Accumulated function-index -> type-index vector.
/// * `pending_exports` - Deferred `(name, kind, index, byte_offset)` export records.
///
/// # Errors
///
/// Propagates [`CoblangError::WasmBinaryValidation`] if section contents are malformed.
fn parse_single_wasm_section(
    label: &str,
    meta: (u8, usize, usize),
    payload: &[u8],
    summary: &mut ValidatedWasmArtifactSummary,
    func_type_space: &mut Vec<u32>,
    pending_exports: &mut Vec<(String, WasmExternalKind, u32, usize)>,
) -> Result<()> {
    let (sec_id, sec_off, payload_off) = meta;
    if sec_id == 0 {
        let (mut sc, sb) = WasmCursor::new(label, payload, payload_off);
        let cname = sc.read_name(sb)?;
        if cname == "name" {
            summary.has_name_section = true;
        } else if cname.starts_with(".debug_") {
            summary.has_dwarf_debug_info = true;
        }
        summary.sections.push(WasmSectionMetric {
            kind: WasmSectionKind::Custom,
            custom_name: Some(cname),
            payload_bytes: payload.len(),
        });
        return Ok(());
    }
    if summary.format == WasmArtifactFormat::ComponentModel {
        if sec_id > 12 {
            return Err(CoblangError::WasmBinaryValidation {
                path: std::path::PathBuf::from(label),
                offset: sec_off,
                message: format!("invalid WASI Component section id {sec_id}"),
            });
        }
        summary.sections.push(WasmSectionMetric {
            kind: WasmSectionKind::ComponentSection(sec_id),
            custom_name: None,
            payload_bytes: payload.len(),
        });
        return Ok(());
    }

    let kind = WasmSectionKind::from_core_id(sec_id).ok_or_else(|| {
        CoblangError::WasmBinaryValidation {
            path: std::path::PathBuf::from(label),
            offset: sec_off,
            message: format!("unknown Core WebAssembly section id {sec_id}"),
        }
    })?;
    match kind {
        WasmSectionKind::Type => {
            parse_type_section(label, payload, payload_off, &mut summary.types)?;
        }
        WasmSectionKind::Import => {
            parse_import_section(label, payload, payload_off, summary, func_type_space)?;
        }
        WasmSectionKind::Function => {
            parse_function_section(label, payload, payload_off, func_type_space)?;
        }
        WasmSectionKind::Memory => {
            parse_memory_section(label, payload, payload_off, &mut summary.memory)?;
        }
        WasmSectionKind::Export => {
            parse_export_section(label, payload, payload_off, pending_exports)?;
        }
        _ => {}
    }
    summary.sections.push(WasmSectionMetric {
        kind,
        custom_name: None,
        payload_bytes: payload.len(),
    });
    Ok(())
}

/// Decodes a Core `Type` section (`1`) into `out_types`.
///
/// # Arguments
///
/// * `label` - Artifact display label.
/// * `payload` - `Type` section payload bytes.
/// * `base` - Payload file byte offset.
/// * `out_types` - Destination vector of [`WasmFuncSignature`] entries.
///
/// # Errors
///
/// Returns [`CoblangError::WasmBinaryValidation`] on unknown form tag or `valtype`.
fn parse_type_section(
    label: &str,
    payload: &[u8],
    base: usize,
    out_types: &mut Vec<WasmFuncSignature>,
) -> Result<()> {
    let (mut cur, sb) = WasmCursor::new(label, payload, base);
    let count = cur.read_uleb_u32(sb)?;
    for _ in 0..count {
        let form = cur.read_u8(sb)?;
        if form != 0x60 {
            return Err(cur.err(
                sb,
                format!("unsupported type form byte {form:#x} (expected 0x60)"),
            ));
        }
        let param_cnt = cur.read_uleb_u32(sb)? as usize;
        let mut params = Vec::with_capacity(param_cnt.min(64));
        for _ in 0..param_cnt {
            let vb = cur.read_u8(sb)?;
            let vt = WasmValType::from_opcode(vb)
                .ok_or_else(|| cur.err(sb, format!("unknown parameter valtype {vb:#x}")))?;
            params.push(vt);
        }
        let res_cnt = cur.read_uleb_u32(sb)? as usize;
        let mut results = Vec::with_capacity(res_cnt.min(16));
        for _ in 0..res_cnt {
            let vb = cur.read_u8(sb)?;
            let vt = WasmValType::from_opcode(vb)
                .ok_or_else(|| cur.err(sb, format!("unknown result valtype {vb:#x}")))?;
            results.push(vt);
        }
        out_types.push(WasmFuncSignature { params, results });
    }
    Ok(())
}

/// Decodes a Core `limits` descriptor (`flags`, `initial`, optional `maximum`) for memories or tables.
///
/// # Arguments
///
/// * `cur` - Active [`WasmCursor`].
/// * `sb` - Section base offset.
///
/// # Errors
///
/// Returns [`CoblangError::WasmBinaryValidation`] if `flags` carries unknown bits.
fn read_limits_summary(cur: &mut WasmCursor<'_>, sb: usize) -> Result<WasmLinearMemorySummary> {
    let flags = cur.read_u8(sb)?;
    if (flags & !0x07) != 0 {
        return Err(cur.err(sb, format!("invalid limits flags byte {flags:#x}")));
    }
    let has_max = (flags & 0x01) != 0;
    let shared = (flags & 0x02) != 0;
    let memory64 = (flags & 0x04) != 0;
    let initial_pages = cur.read_uleb_u64(sb)?;
    let max_pages = if has_max {
        Some(cur.read_uleb_u64(sb)?)
    } else {
        None
    };
    Ok(WasmLinearMemorySummary {
        initial_pages,
        max_pages,
        shared,
        memory64,
    })
}

/// Decodes a Core `Import` section (`2`), recording imported function type indices and imported memory bounds.
///
/// # Arguments
///
/// * `label` - Artifact display label.
/// * `payload` - `Import` section payload bytes.
/// * `base` - Payload file byte offset.
/// * `summary` - Mutable [`ValidatedWasmArtifactSummary`].
/// * `func_type_space` - Function index space updated with imported functions.
///
/// # Errors
///
/// Returns [`CoblangError::WasmBinaryValidation`] on unknown import descriptor kind or malformed limits.
fn parse_import_section(
    label: &str,
    payload: &[u8],
    base: usize,
    summary: &mut ValidatedWasmArtifactSummary,
    func_type_space: &mut Vec<u32>,
) -> Result<()> {
    let (mut cur, sb) = WasmCursor::new(label, payload, base);
    let count = cur.read_uleb_u32(sb)?;
    for _ in 0..count {
        let module = cur.read_name(sb)?;
        let name = cur.read_name(sb)?;
        let kind_b = cur.read_u8(sb)?;
        let kind = WasmExternalKind::from_byte(kind_b)
            .ok_or_else(|| cur.err(sb, format!("invalid import kind byte {kind_b:#x}")))?;
        let mut func_type_idx = None;
        match kind {
            WasmExternalKind::Func => {
                let tidx = cur.read_uleb_u32(sb)?;
                func_type_space.push(tidx);
                func_type_idx = Some(tidx);
            }
            WasmExternalKind::Table => {
                let _elem_ty = cur.read_u8(sb)?;
                let _ignored = read_limits_summary(&mut cur, sb)?;
            }
            WasmExternalKind::Memory => {
                let mem = read_limits_summary(&mut cur, sb)?;
                if summary.memory.is_none() {
                    summary.memory = Some(mem);
                }
            }
            WasmExternalKind::Global => {
                let _val_ty = cur.read_u8(sb)?;
                let _mutability = cur.read_u8(sb)?;
            }
            WasmExternalKind::Tag => {
                let _attr = cur.read_u8(sb)?;
                let _tidx = cur.read_uleb_u32(sb)?;
            }
        }
        summary.imports.push(WasmImportEntry {
            module,
            name,
            kind,
            func_type_idx,
        });
    }
    Ok(())
}

/// Decodes a Core `Function` section (`3`), appending defined function type indices to `func_type_space`.
///
/// # Arguments
///
/// * `label` - Artifact display label.
/// * `payload` - `Function` section payload bytes.
/// * `base` - Payload file byte offset.
/// * `func_type_space` - Function index space vector.
///
/// # Errors
///
/// Propagates LEB128 decoding errors.
fn parse_function_section(
    label: &str,
    payload: &[u8],
    base: usize,
    func_type_space: &mut Vec<u32>,
) -> Result<()> {
    let (mut cur, sb) = WasmCursor::new(label, payload, base);
    let count = cur.read_uleb_u32(sb)?;
    for _ in 0..count {
        func_type_space.push(cur.read_uleb_u32(sb)?);
    }
    Ok(())
}

/// Decodes a Core `Memory` section (`5`) into `out_mem`.
///
/// # Arguments
///
/// * `label` - Artifact display label.
/// * `payload` - `Memory` section payload bytes.
/// * `base` - Payload file byte offset.
/// * `out_mem` - Output slot receiving the first defined linear memory summary.
///
/// # Errors
///
/// Propagates limits decoding errors.
fn parse_memory_section(
    label: &str,
    payload: &[u8],
    base: usize,
    out_mem: &mut Option<WasmLinearMemorySummary>,
) -> Result<()> {
    let (mut cur, sb) = WasmCursor::new(label, payload, base);
    let count = cur.read_uleb_u32(sb)?;
    for _ in 0..count {
        let mem = read_limits_summary(&mut cur, sb)?;
        if out_mem.is_none() {
            *out_mem = Some(mem);
        }
    }
    Ok(())
}

/// Decodes a Core `Export` section (`7`) into `pending_exports`.
///
/// # Arguments
///
/// * `label` - Artifact display label.
/// * `payload` - `Export` section payload bytes.
/// * `base` - Payload file byte offset.
/// * `pending_exports` - Output vector of `(name, kind, index, offset)` records.
///
/// # Errors
///
/// Returns [`CoblangError::WasmBinaryValidation`] on invalid UTF-8 export names or kind bytes.
fn parse_export_section(
    label: &str,
    payload: &[u8],
    base: usize,
    pending_exports: &mut Vec<(String, WasmExternalKind, u32, usize)>,
) -> Result<()> {
    let (mut cur, sb) = WasmCursor::new(label, payload, base);
    let count = cur.read_uleb_u32(sb)?;
    for _ in 0..count {
        let entry_off = sb + cur.pos;
        let name = cur.read_name(sb)?;
        let kind_b = cur.read_u8(sb)?;
        let kind = WasmExternalKind::from_byte(kind_b)
            .ok_or_else(|| cur.err(sb, format!("invalid export kind byte {kind_b:#x}")))?;
        let index = cur.read_uleb_u32(sb)?;
        pending_exports.push((name, kind, index, entry_off));
    }
    Ok(())
}

/// Resolves function export signatures against `func_type_space` and `summary.types`.
///
/// # Arguments
///
/// * `label` - Artifact display label.
/// * `summary` - Mutable [`ValidatedWasmArtifactSummary`].
/// * `func_type_space` - Combined imported + defined function type-index vector.
/// * `pending_exports` - Raw `(name, kind, index, offset)` exports.
///
/// # Errors
///
/// Returns [`CoblangError::WasmBinaryValidation`] if an exported function index or type index is out of bounds.
fn finalize_export_signatures(
    label: &str,
    summary: &mut ValidatedWasmArtifactSummary,
    func_type_space: &[u32],
    pending_exports: Vec<(String, WasmExternalKind, u32, usize)>,
) -> Result<()> {
    for (name, kind, index, offset) in pending_exports {
        let signature = if kind == WasmExternalKind::Func {
            let type_idx = *func_type_space.get(index as usize).ok_or_else(|| {
                CoblangError::WasmBinaryValidation {
                    path: std::path::PathBuf::from(label),
                    offset,
                    message: format!(
                        "exported function `{name}` references out-of-bounds func index {index}"
                    ),
                }
            })?;
            let sig = summary
                .types
                .get(type_idx as usize)
                .cloned()
                .ok_or_else(|| CoblangError::WasmBinaryValidation {
                    path: std::path::PathBuf::from(label),
                    offset,
                    message: format!(
                        "exported function `{name}` references out-of-bounds type index {type_idx}"
                    ),
                })?;
            Some(sig)
        } else {
            None
        };
        summary.exports.push(WasmExportEntry {
            name,
            kind,
            index,
            signature,
        });
    }
    Ok(())
}
