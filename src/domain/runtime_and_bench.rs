//! Character codepages, sanitizers, and strongly-typed error/benchmark domain classifications.

use crate::error::{CoblangError, Result};

/// Internal runtime character set configuration.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum TextEncoding {
    /// Standard ASCII / UTF-8 execution character set.
    Ascii,
    /// Internal EBCDIC character set (`-finternal-ebcdic`).
    Ebcdic,
    /// Explicit `iconv` codepage name (e.g., `CP1140`).
    Codepage(String),
}

impl TextEncoding {
    /// Encodes this [`TextEncoding`] as a single manifest token.
    #[must_use]
    pub fn to_token(&self) -> String {
        match self {
            Self::Ascii => String::from("ascii"),
            Self::Ebcdic => String::from("ebcdic"),
            Self::Codepage(cp) => format!("codepage:{cp}"),
        }
    }

    /// Parses a [`TextEncoding`] from a manifest token produced by [`Self::to_token`].
    ///
    /// # Arguments
    ///
    /// * `token` - Encoded token (`"ascii"`, `"ebcdic"`, or `"codepage:<NAME>"`).
    /// * `line` - Manifest line number used for error reporting.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::ManifestFormat`] if `token` is malformed.
    pub fn parse_token(token: &str, line: usize) -> Result<Self> {
        if token == "ascii" {
            return Ok(Self::Ascii);
        }
        if token == "ebcdic" {
            return Ok(Self::Ebcdic);
        }
        if let Some(cp) = token.strip_prefix("codepage:")
            && !cp.is_empty()
        {
            return Ok(Self::Codepage(String::from(cp)));
        }
        Err(CoblangError::ManifestFormat {
            line: crate::span::LineNumber::from_one_based_clamped(line),
            message: format!("unknown text encoding `{token}`"),
        })
    }
}

/// Batch I/O optimization hint specified on `FILE-CONTROL` `LOCK MODE` (`WITH MASS-UPDATE` / `WITH BULK-ADDITION`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum FileLockBatchHint {
    /// Standard per-operation lock and write-through semantics.
    #[default]
    None,
    /// `WITH MASS-UPDATE`: exclusive file write gate with retained clean-page cache coherence.
    MassUpdate,
    /// `WITH BULK-ADDITION`: deferred leaf-split flush for high-throughput indexed bulk loading.
    BulkAddition,
}

/// Strongly-typed character encoding / CCSID identifier supported by the clean-room transcoding engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CodepageId {
    /// 7-bit US-ASCII (`CCSID 367`).
    Ascii,
    /// Unicode UTF-8 (`CCSID 1208`).
    Utf8,
    /// Unicode UTF-16 little-endian (`CCSID 1202`).
    Utf16Le,
    /// Unicode UTF-16 big-endian (`CCSID 1200`).
    Utf16Be,
    /// Unicode UTF-32 little-endian (`CCSID 1234`).
    Utf32Le,
    /// Unicode UTF-32 big-endian (`CCSID 1232`).
    Utf32Be,
    /// ISO/IEC 8859-1 Western European Latin-1 (`CCSID 819`).
    Iso8859_1,
    /// ISO/IEC 8859-2 Central/Eastern European Latin-2 (`CCSID 912`).
    Iso8859_2,
    /// ISO/IEC 8859-15 Western European Latin-9 with Euro sign (`CCSID 923`).
    Iso8859_15,
    /// Microsoft Windows-1252 Western European (`CCSID 1252`).
    Windows1252,
    /// IBM PC OEM US (`CP437`, `CCSID 437`).
    Cp437,
    /// IBM PC OEM Multilingual Latin-1 (`CP850`, `CCSID 850`).
    Cp850,
    /// IBM PC OEM Multilingual Latin-1 + Euro (`CP858`, `CCSID 858`).
    Cp858,
    /// IBM EBCDIC US/Canada (`CP037`, `CCSID 37`).
    Ibm037,
    /// IBM EBCDIC Germany/Austria (`CP273`, `CCSID 273`).
    Ibm273,
    /// IBM EBCDIC Denmark/Norway (`CP277`, `CCSID 277`).
    Ibm277,
    /// IBM EBCDIC Finland/Sweden (`CP278`, `CCSID 278`).
    Ibm278,
    /// IBM EBCDIC Italy (`CP280`, `CCSID 280`).
    Ibm280,
    /// IBM EBCDIC Spain/Latin America (`CP284`, `CCSID 284`).
    Ibm284,
    /// IBM EBCDIC United Kingdom (`CP285`, `CCSID 285`).
    Ibm285,
    /// IBM EBCDIC France (`CP297`, `CCSID 297`).
    Ibm297,
    /// IBM EBCDIC International (`CP500`, `CCSID 500`).
    Ibm500,
    /// IBM EBCDIC Open Systems / z/OS USS Latin-1 (`CP1047`, `CCSID 1047`).
    Ibm1047,
    /// IBM EBCDIC US/Canada with Euro (`CP1140`, `CCSID 1140`).
    Ibm1140,
    /// Japanese `Shift_JIS` / Microsoft CP932 (`CCSID 932`).
    ShiftJisCp932,
    /// Japanese Extended Unix Code (`EUC-JP`, `CCSID 954`).
    EucJp,
    /// Chinese National Standard `GB18030` (`CCSID 54936` / `1392`).
    Gb18030,
    /// Traditional Chinese `Big5` (`CCSID 950`).
    Big5,
}

impl CodepageId {
    /// Complete ordered slice of all built-in [`CodepageId`] variants (`28` codepages).
    pub const ALL: &'static [Self] = &[
        Self::Ascii,
        Self::Utf8,
        Self::Utf16Le,
        Self::Utf16Be,
        Self::Utf32Le,
        Self::Utf32Be,
        Self::Iso8859_1,
        Self::Iso8859_2,
        Self::Iso8859_15,
        Self::Windows1252,
        Self::Cp437,
        Self::Cp850,
        Self::Cp858,
        Self::Ibm037,
        Self::Ibm273,
        Self::Ibm277,
        Self::Ibm278,
        Self::Ibm280,
        Self::Ibm284,
        Self::Ibm285,
        Self::Ibm297,
        Self::Ibm500,
        Self::Ibm1047,
        Self::Ibm1140,
        Self::ShiftJisCp932,
        Self::EucJp,
        Self::Gb18030,
        Self::Big5,
    ];

    /// Returns the canonical IANA / IBM display name for this codepage.
    #[must_use]
    pub const fn canonical_name(self) -> &'static str {
        match self {
            Self::Ascii => "US-ASCII",
            Self::Utf8 => "UTF-8",
            Self::Utf16Le => "UTF-16LE",
            Self::Utf16Be => "UTF-16BE",
            Self::Utf32Le => "UTF-32LE",
            Self::Utf32Be => "UTF-32BE",
            Self::Iso8859_1 => "ISO-8859-1",
            Self::Iso8859_2 => "ISO-8859-2",
            Self::Iso8859_15 => "ISO-8859-15",
            Self::Windows1252 => "WINDOWS-1252",
            Self::Cp437 => "CP437",
            Self::Cp850 => "CP850",
            Self::Cp858 => "CP858",
            Self::Ibm037 => "IBM037",
            Self::Ibm273 => "IBM273",
            Self::Ibm277 => "IBM277",
            Self::Ibm278 => "IBM278",
            Self::Ibm280 => "IBM280",
            Self::Ibm284 => "IBM284",
            Self::Ibm285 => "IBM285",
            Self::Ibm297 => "IBM297",
            Self::Ibm500 => "IBM500",
            Self::Ibm1047 => "IBM1047",
            Self::Ibm1140 => "IBM1140",
            Self::ShiftJisCp932 => "SHIFT_JIS",
            Self::EucJp => "EUC-JP",
            Self::Gb18030 => "GB18030",
            Self::Big5 => "BIG5",
        }
    }

    /// Returns the primary IBM Coded Character Set Identifier (`CCSID`) number for this codepage.
    #[must_use]
    pub const fn ccsid(self) -> u32 {
        match self {
            Self::Ascii => 367,
            Self::Utf8 => 1208,
            Self::Utf16Le => 1202,
            Self::Utf16Be => 1200,
            Self::Utf32Le => 1234,
            Self::Utf32Be => 1232,
            Self::Iso8859_1 => 819,
            Self::Iso8859_2 => 912,
            Self::Iso8859_15 => 923,
            Self::Windows1252 => 1252,
            Self::Cp437 => 437,
            Self::Cp850 => 850,
            Self::Cp858 => 858,
            Self::Ibm037 => 37,
            Self::Ibm273 => 273,
            Self::Ibm277 => 277,
            Self::Ibm278 => 278,
            Self::Ibm280 => 280,
            Self::Ibm284 => 284,
            Self::Ibm285 => 285,
            Self::Ibm297 => 297,
            Self::Ibm500 => 500,
            Self::Ibm1047 => 1047,
            Self::Ibm1140 => 1140,
            Self::ShiftJisCp932 => 932,
            Self::EucJp => 954,
            Self::Gb18030 => 54936,
            Self::Big5 => 950,
        }
    }

    /// Resolves a [`CodepageId`] from an IBM numeric `CCSID` code (e.g. `1208`, `1140`, `37`, `932`, `1392`).
    ///
    /// # Arguments
    ///
    /// * `ccsid` - Numeric IBM/ISO CCSID identifier.
    #[must_use]
    pub const fn from_ccsid(ccsid: u32) -> Option<Self> {
        match ccsid {
            367 | 20127 => Some(Self::Ascii),
            1208 | 65001 => Some(Self::Utf8),
            1202 | 1201 => Some(Self::Utf16Le),
            1200 => Some(Self::Utf16Be),
            1234 => Some(Self::Utf32Le),
            1232 => Some(Self::Utf32Be),
            819 | 28591 => Some(Self::Iso8859_1),
            912 | 28592 => Some(Self::Iso8859_2),
            923 | 28605 => Some(Self::Iso8859_15),
            1252 | 5348 => Some(Self::Windows1252),
            437 => Some(Self::Cp437),
            850 => Some(Self::Cp850),
            858 => Some(Self::Cp858),
            37 => Some(Self::Ibm037),
            273 => Some(Self::Ibm273),
            277 => Some(Self::Ibm277),
            278 => Some(Self::Ibm278),
            280 => Some(Self::Ibm280),
            284 => Some(Self::Ibm284),
            285 => Some(Self::Ibm285),
            297 => Some(Self::Ibm297),
            500 => Some(Self::Ibm500),
            1047 => Some(Self::Ibm1047),
            1140 => Some(Self::Ibm1140),
            932 | 943 => Some(Self::ShiftJisCp932),
            954 | 51932 => Some(Self::EucJp),
            1392 | 54936 | 936 => Some(Self::Gb18030),
            950 => Some(Self::Big5),
            _ => None,
        }
    }

    /// Resolves a [`CodepageId`] from a case-insensitive `iconv`, CLI `-fexec-charset`, or numeric CCSID string.
    ///
    /// # Arguments
    ///
    /// * `raw` - Encoding alias (e.g. `"IBM1140"`, `"CP1140"`, `"Shift_JIS"`, `"UTF-8"`, `"1208"`).
    #[must_use]
    pub fn from_alias(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        let base = trimmed.split("//").next().unwrap_or(trimmed).trim();
        if let Ok(num) = base.parse::<u32>() {
            return Self::from_ccsid(num);
        }
        let norm: String = base
            .chars()
            .filter(|c| !matches!(c, '-' | '_' | ' ' | ':' | '.'))
            .map(|c| c.to_ascii_lowercase())
            .collect();
        match norm.as_str() {
            "ascii" | "usascii" | "ansix341968" | "iso646us" => Some(Self::Ascii),
            "utf8" => Some(Self::Utf8),
            "utf16le" | "ucs2le" => Some(Self::Utf16Le),
            "utf16" | "utf16be" | "ucs2" | "ucs2be" => Some(Self::Utf16Be),
            "utf32le" | "ucs4le" => Some(Self::Utf32Le),
            "utf32" | "utf32be" | "ucs4" | "ucs4be" => Some(Self::Utf32Be),
            "iso88591" | "latin1" | "cp819" | "ibm819" => Some(Self::Iso8859_1),
            "iso88592" | "latin2" | "cp912" | "ibm912" => Some(Self::Iso8859_2),
            "iso885915" | "latin9" | "cp923" | "ibm923" => Some(Self::Iso8859_15),
            "windows1252" | "cp1252" | "msansi" => Some(Self::Windows1252),
            "cp437" | "ibm437" => Some(Self::Cp437),
            "cp850" | "ibm850" => Some(Self::Cp850),
            "cp858" | "ibm858" => Some(Self::Cp858),
            "ebcdic" | "cp037" | "ibm037" | "cp37" | "ibm37" | "ebcdicus" => Some(Self::Ibm037),
            "cp273" | "ibm273" => Some(Self::Ibm273),
            "cp277" | "ibm277" => Some(Self::Ibm277),
            "cp278" | "ibm278" => Some(Self::Ibm278),
            "cp280" | "ibm280" => Some(Self::Ibm280),
            "cp284" | "ibm284" => Some(Self::Ibm284),
            "cp285" | "ibm285" => Some(Self::Ibm285),
            "cp297" | "ibm297" => Some(Self::Ibm297),
            "cp500" | "ibm500" => Some(Self::Ibm500),
            "cp1047" | "ibm1047" => Some(Self::Ibm1047),
            "cp1140" | "ibm1140" => Some(Self::Ibm1140),
            "shiftjis" | "sjis" | "cp932" | "ms932" | "windows31j" => Some(Self::ShiftJisCp932),
            "eucjp" | "cp954" => Some(Self::EucJp),
            "gb18030" | "gbk" | "gb2312" | "cp936" | "cp54936" => Some(Self::Gb18030),
            "big5" | "cp950" => Some(Self::Big5),
            _ => None,
        }
    }

    /// Returns `true` when this codepage belongs to the IBM EBCDIC single-byte family.
    #[must_use]
    pub const fn is_ebcdic(self) -> bool {
        matches!(
            self,
            Self::Ibm037
                | Self::Ibm273
                | Self::Ibm277
                | Self::Ibm278
                | Self::Ibm280
                | Self::Ibm284
                | Self::Ibm285
                | Self::Ibm297
                | Self::Ibm500
                | Self::Ibm1047
                | Self::Ibm1140
        )
    }

    /// Returns `true` when characters in this encoding may span more than 1 byte (`UTF-*`, `Shift_JIS`, `EUC-JP`, `GB18030`, `Big5`).
    #[must_use]
    pub const fn is_multibyte(self) -> bool {
        matches!(
            self,
            Self::Utf8
                | Self::Utf16Le
                | Self::Utf16Be
                | Self::Utf32Le
                | Self::Utf32Be
                | Self::ShiftJisCp932
                | Self::EucJp
                | Self::Gb18030
                | Self::Big5
        )
    }
}

/// LLVM runtime sanitizer instrumentation kind (`-fsanitize=address` / `-fsanitize=undefined`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SanitizerKind {
    /// `AddressSanitizer` (`-fsanitize=address`, memory out-of-bounds & use-after-free checks).
    Address = 0,
    /// `UndefinedBehaviorSanitizer` (`-fsanitize=undefined`, trap/bounds checks).
    Undefined = 1,
}

/// Compact bitset tracking active [`SanitizerKind`] instrumentations requested on the compiler CLI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct SanitizerSet {
    /// Bitmask indexed by `SanitizerKind as u8`.
    bits: u8,
}

impl SanitizerSet {
    /// Empty sanitizer set (`No sanitizers active`).
    pub const NONE: Self = Self { bits: 0 };

    /// Computes the single-bit mask for `kind`.
    ///
    /// # Arguments
    ///
    /// * `kind` - [`SanitizerKind`] variant.
    #[must_use]
    const fn mask(kind: SanitizerKind) -> u8 {
        1_u8 << (kind as u8)
    }

    /// Returns `true` if no sanitizers are enabled.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.bits == 0
    }

    /// Returns `true` if `kind` is active in this set.
    ///
    /// # Arguments
    ///
    /// * `kind` - [`SanitizerKind`] to test.
    #[must_use]
    pub const fn contains(self, kind: SanitizerKind) -> bool {
        (self.bits & Self::mask(kind)) != 0
    }

    /// Enables `kind` in this set.
    ///
    /// # Arguments
    ///
    /// * `kind` - [`SanitizerKind`] to enable.
    pub const fn enable(&mut self, kind: SanitizerKind) {
        self.bits |= Self::mask(kind);
    }

    /// Disables `kind` in this set.
    ///
    /// # Arguments
    ///
    /// * `kind` - [`SanitizerKind`] to disable.
    pub const fn disable(&mut self, kind: SanitizerKind) {
        self.bits &= !Self::mask(kind);
    }

    /// Parses and applies `-fsanitize=<csv>` or `-fno-sanitize=<csv>`, returning `Ok(true)` when `flag` is a sanitizer flag.
    ///
    /// # Arguments
    ///
    /// * `flag` - Candidate CLI flag string.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidCli`] if `<csv>` is empty or names an unsupported sanitizer.
    pub fn apply_cli_flag(&mut self, flag: &str) -> Result<bool> {
        let (enable, csv) = if let Some(rest) = flag.strip_prefix("-fsanitize=") {
            (true, rest)
        } else if let Some(rest) = flag.strip_prefix("-fno-sanitize=") {
            (false, rest)
        } else {
            return Ok(false);
        };
        if csv.trim().is_empty() {
            return Err(CoblangError::InvalidCli {
                message: format!("empty sanitizer list in `{flag}`"),
            });
        }
        for tok in csv.split(',') {
            let trimmed = tok.trim();
            if trimmed == "all" && !enable {
                self.bits = 0;
                continue;
            }
            let kind = match trimmed {
                "address" => SanitizerKind::Address,
                "undefined" => SanitizerKind::Undefined,
                _ => {
                    return Err(CoblangError::InvalidCli {
                        message: format!(
                            "unsupported sanitizer `{trimmed}` in `{flag}` (expected `address` or `undefined`)"
                        ),
                    });
                }
            };
            if enable {
                self.enable(kind);
            } else {
                self.disable(kind);
            }
        }
        Ok(true)
    }
}

/// Link-Time Optimization (`LTO`) pipeline stage classification for [`CoblangError::LtoPipeline`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LtoPipelineStage {
    /// Pre-link LLVM New Pass Manager bitcode optimization pipeline (`"pre-link-passes"`).
    PreLinkPasses,
    /// Bitcode module summary and object serialization (`"bitcode-write"`).
    BitcodeWrite,
    /// Cross-module `lld` LTO link stage (`"lld-link"`).
    LldLink,
}

impl LtoPipelineStage {
    /// Returns the canonical diagnostic slug for this LTO pipeline stage.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PreLinkPasses => "pre-link-passes",
            Self::BitcodeWrite => "bitcode-write",
            Self::LldLink => "lld-link",
        }
    }
}

impl core::fmt::Display for LtoPipelineStage {
    /// Formats this LTO pipeline stage via [`Self::as_str`].
    ///
    /// # Arguments
    ///
    /// * `f` - Destination formatter.
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Structured markup payload format classification for [`CoblangError::XmlJsonProcess`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MarkupFormatKind {
    /// ISO COBOL `XML PARSE` / `XML GENERATE` (`"XML"`).
    Xml,
    /// ISO COBOL `JSON PARSE` / `JSON GENERATE` (`"JSON"`).
    Json,
}

impl MarkupFormatKind {
    /// Returns `"XML"` or `"JSON"`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Xml => "XML",
            Self::Json => "JSON",
        }
    }
}

impl core::fmt::Display for MarkupFormatKind {
    /// Formats this markup format via [`Self::as_str`].
    ///
    /// # Arguments
    ///
    /// * `f` - Destination formatter.
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Embedded host precompiler statement family for [`CoblangError::ExecPreprocess`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ExecStatementKind {
    /// Embedded `EXEC SQL ... END-EXEC` block (`"EXEC SQL"`).
    Sql,
    /// Embedded `EXEC CICS ... END-EXEC` block (`"EXEC CICS"`).
    Cics,
}

impl ExecStatementKind {
    /// Returns `"EXEC SQL"` or `"EXEC CICS"`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Sql => "EXEC SQL",
            Self::Cics => "EXEC CICS",
        }
    }
}

impl core::fmt::Display for ExecStatementKind {
    /// Formats this embedded statement family via [`Self::as_str`].
    ///
    /// # Arguments
    ///
    /// * `f` - Destination formatter.
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// External compiler, runtime, or timing binary role for [`CoblangError::BenchmarkToolMissing`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BenchmarkToolRole {
    /// Primary `coblang` compiler under benchmark (`"coblang"`).
    Coblang,
    /// `GnuCOBOL` oracle compiler (`"cobc"`).
    Cobc,
    /// GCC COBOL oracle compiler (`"gcobol"`).
    Gcobol,
    /// Either `GnuCOBOL` (`cobc`) or GCC COBOL (`gcobol`) when at least one oracle is required (`"cobc|gcobol"`).
    CobcOrGcobol,
    /// `hyperfine` statistical benchmark harness (`"hyperfine"`).
    Hyperfine,
    /// `wasmtime` WebAssembly runtime (`"wasmtime"`).
    Wasmtime,
    /// Binaryen `wasm-opt` WebAssembly optimizer (`"wasm-opt"`).
    WasmOpt,
}

impl BenchmarkToolRole {
    /// Returns the canonical CLI tool role identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Coblang => "coblang",
            Self::Cobc => "cobc",
            Self::Gcobol => "gcobol",
            Self::CobcOrGcobol => "cobc|gcobol",
            Self::Hyperfine => "hyperfine",
            Self::Wasmtime => "wasmtime",
            Self::WasmOpt => "wasm-opt",
        }
    }
}

impl core::fmt::Display for BenchmarkToolRole {
    /// Formats this benchmark tool role via [`Self::as_str`].
    ///
    /// # Arguments
    ///
    /// * `f` - Destination formatter.
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Performance ratchet metric category for [`CoblangError::BenchmarkRegressionExceeded`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BenchmarkRegressionMetric {
    /// Individual workload runtime ratio ceiling (`"workload-ratio"`).
    WorkloadRatio,
    /// Geometric-mean runtime ratio ceiling (`"geomean-ratio"`).
    GeomeanRatio,
    /// Aggregate wall-time ratio ceiling (`"total-ratio"`).
    TotalRatio,
    /// `-O3` vs `-O2` non-regression ratio (`"o3-vs-o2"`).
    O3VsO2,
    /// WebAssembly `-O3` JIT vs `-O2` JIT non-regression ratio (`"wasm-o3-jit-vs-o2"`).
    WasmO3JitVsO2,
    /// WebAssembly `-O3` AOT vs `-O2` JIT non-regression ratio (`"wasm-o3-aot-vs-o2"`).
    WasmO3AotVsO2,
    /// `-Oz` WebAssembly code-size ceiling (`"wasm-oz-bytes"`).
    WasmOzBytes,
}

impl BenchmarkRegressionMetric {
    /// Returns the canonical metric identifier string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::WorkloadRatio => "workload-ratio",
            Self::GeomeanRatio => "geomean-ratio",
            Self::TotalRatio => "total-ratio",
            Self::O3VsO2 => "o3-vs-o2",
            Self::WasmO3JitVsO2 => "wasm-o3-jit-vs-o2",
            Self::WasmO3AotVsO2 => "wasm-o3-aot-vs-o2",
            Self::WasmOzBytes => "wasm-oz-bytes",
        }
    }
}

impl core::fmt::Display for BenchmarkRegressionMetric {
    /// Formats this benchmark regression metric via [`Self::as_str`].
    ///
    /// # Arguments
    ///
    /// * `f` - Destination formatter.
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Probed Windows/MSVC toolchain component for [`CoblangError::MsvcToolchainDiscovery`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MsvcDiscoveryComponent {
    /// Target architecture validation (`"arch"`).
    Arch,
    /// Visual Studio `vswhere.exe` locator (`"vswhere"`).
    VsWhere,
    /// Visual C++ `VC/Tools/MSVC` installation (`"vc-tools"`).
    VcTools,
    /// Windows 10/11 SDK Universal CRT & `um` libraries (`"windows-sdk-ucrt"`).
    WindowsSdkUcrt,
    /// PE/COFF linker (`lld-link.exe` / `link.exe`, `"linker"`).
    Linker,
    /// C/C++ companion compiler (`cl.exe` / `clang-cl.exe`, `"cl"`).
    Cl,
}

impl MsvcDiscoveryComponent {
    /// Returns the canonical component identifier string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Arch => "arch",
            Self::VsWhere => "vswhere",
            Self::VcTools => "vc-tools",
            Self::WindowsSdkUcrt => "windows-sdk-ucrt",
            Self::Linker => "linker",
            Self::Cl => "cl",
        }
    }
}

impl core::fmt::Display for MsvcDiscoveryComponent {
    /// Formats this MSVC discovery component via [`Self::as_str`].
    ///
    /// # Arguments
    ///
    /// * `f` - Destination formatter.
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// WASI Preview 2 component packaging stage for [`CoblangError::WasmComponentPackaging`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WasmComponentStage {
    /// Locating `wasm-tools` binary (`"tool-locate"`).
    ToolLocate,
    /// Spawning `wasm-tools` subprocess (`"tool-spawn"`).
    ToolSpawn,
    /// Locating WASI Preview 1->2 adapter `.wasm` (`"adapter-locate"`).
    AdapterLocate,
    /// Embedding WIT custom section via `wasm-tools component embed` (`"wit-embed"`).
    WitEmbed,
    /// Building component via `wasm-tools component new` (`"component-new"`).
    ComponentNew,
}

impl WasmComponentStage {
    /// Returns the canonical packaging stage slug.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ToolLocate => "tool-locate",
            Self::ToolSpawn => "tool-spawn",
            Self::AdapterLocate => "adapter-locate",
            Self::WitEmbed => "wit-embed",
            Self::ComponentNew => "component-new",
        }
    }
}

impl core::fmt::Display for WasmComponentStage {
    /// Formats this WASI component stage via [`Self::as_str`].
    ///
    /// # Arguments
    ///
    /// * `f` - Destination formatter.
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// MLIR dialect verification stage for [`CoblangError::MlirVerification`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MlirVerifyStage {
    /// Builtin MLIR module structural verifier (`"cobol.builtin"`).
    BuiltinModule,
    /// `cobol.*` dialect operation name lookup (`"cobol.dialect"`).
    DialectLookup,
    /// `cobol.*` operation arity, attribute, or region schema check (`"cobol.operation"`).
    DialectOperation,
    /// `cobol.storage` hexadecimal initializer decoding (`"cobol.storage"`).
    StorageHexInit,
    /// `cobol.*` `OperationBuilder` construction check (`"cobol.op_build"`).
    OperationBuild,
    /// Post-pass or lowering invariant check (`"cobol.pass"`).
    PassInvariant,
}

impl MlirVerifyStage {
    /// Returns the canonical MLIR verification stage label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::BuiltinModule => "cobol.builtin",
            Self::DialectLookup => "cobol.dialect",
            Self::DialectOperation => "cobol.operation",
            Self::StorageHexInit => "cobol.storage",
            Self::OperationBuild => "cobol.op_build",
            Self::PassInvariant => "cobol.pass",
        }
    }
}

impl core::fmt::Display for MlirVerifyStage {
    /// Formats this MLIR verification stage via [`Self::as_str`].
    ///
    /// # Arguments
    ///
    /// * `f` - Destination formatter.
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// HIR construct classification for [`CoblangError::HirLowering`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HirConstructKind {
    /// Whole `HirModule` compilation group (`"HirModule"`).
    HirModule,
    /// AST-to-HIR compilation group lowering (`"lower_compilation_group"`).
    CompilationGroup,
    /// `MOVE CORRESPONDING` group-item lowering (`"MOVE CORRESPONDING"`).
    MoveCorresponding,
    /// Single `PROGRAM-ID` / `FUNCTION-ID` unit (`"ProgramUnit"`).
    ProgramUnit,
}

impl HirConstructKind {
    /// Returns the canonical HIR construct label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::HirModule => "HirModule",
            Self::CompilationGroup => "lower_compilation_group",
            Self::MoveCorresponding => "MOVE CORRESPONDING",
            Self::ProgramUnit => "ProgramUnit",
        }
    }
}

impl core::fmt::Display for HirConstructKind {
    /// Formats this HIR construct via [`Self::as_str`].
    ///
    /// # Arguments
    ///
    /// * `f` - Destination formatter.
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// MLIR C-API IR construction locus for [`CoblangError::MlirIrBuild`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MlirBuildConstruct {
    /// `cf.switch` operation builder (`"cf.switch"`).
    CfSwitch,
    /// `DenseElementsAttribute::new` (`"DenseElementsAttribute::new"`).
    DenseElementsAttributeNew,
    /// `DenseI32ArrayAttribute::element` (`"DenseI32ArrayAttribute::element"`).
    DenseI32ArrayAttributeElement,
    /// `DenseI32ArrayAttribute::try_from` (`"DenseI32ArrayAttribute::try_from"`).
    DenseI32ArrayAttributeTryFrom,
    /// `IntegerAttribute::try_from` (`"IntegerAttribute::try_from"`).
    IntegerAttributeTryFrom,
    /// `StringAttribute::try_from` (`"StringAttribute::try_from"`).
    StringAttributeTryFrom,
    /// `BlockLike::argument` (`"BlockLike::argument"`).
    BlockArgument,
    /// `OperationBuilder::build` (`"OperationBuilder::build"`).
    OperationBuilderBuild,
    /// `OperationLike::attribute` (`"OperationLike::attribute"`).
    OperationAttribute,
    /// `OperationLike::operand` (`"OperationLike::operand"`).
    OperationOperand,
    /// `OperationLike::region` (`"OperationLike::region"`).
    OperationRegion,
    /// `OperationLike::result` (`"OperationLike::result"`).
    OperationResult,
    /// `Attribute::parse` (`"Attribute::parse"`).
    AttributeParse,
    /// `Module::parse` (`"Module::parse"`).
    ModuleParse,
    /// `Type::parse` (`"Type::parse"`).
    TypeParse,
}

impl MlirBuildConstruct {
    /// Returns the canonical MLIR builder construct identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CfSwitch => "cf.switch",
            Self::DenseElementsAttributeNew => "DenseElementsAttribute::new",
            Self::DenseI32ArrayAttributeElement => "DenseI32ArrayAttribute::element",
            Self::DenseI32ArrayAttributeTryFrom => "DenseI32ArrayAttribute::try_from",
            Self::IntegerAttributeTryFrom => "IntegerAttribute::try_from",
            Self::StringAttributeTryFrom => "StringAttribute::try_from",
            Self::BlockArgument => "BlockLike::argument",
            Self::OperationBuilderBuild => "OperationBuilder::build",
            Self::OperationAttribute => "OperationLike::attribute",
            Self::OperationOperand => "OperationLike::operand",
            Self::OperationRegion => "OperationLike::region",
            Self::OperationResult => "OperationLike::result",
            Self::AttributeParse => "Attribute::parse",
            Self::ModuleParse => "Module::parse",
            Self::TypeParse => "Type::parse",
        }
    }
}

impl core::fmt::Display for MlirBuildConstruct {
    /// Formats this MLIR build construct via [`Self::as_str`].
    ///
    /// # Arguments
    ///
    /// * `f` - Destination formatter.
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Exact decimal, BCD, or floating-point operation category for [`CoblangError::DecimalDomain`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DecimalOpKind {
    /// Binary integer (`COMP` / `COMP-4` / `COMP-5`) layout or decoding (`"binary-codec"`).
    BinaryCodec,
    /// Packed BCD (`COMP-3` / `PACKED-DECIMAL`) decoding (`"packed-codec"`).
    PackedCodec,
    /// Zoned `USAGE DISPLAY` overpunch decoding (`"zoned-codec"`).
    ZonedCodec,
    /// IEEE / IBM HFP binary float (`COMP-1`, `COMP-2`, `FLOAT-EXTENDED`) conversion (`"float-binary-codec"`).
    FloatBinaryCodec,
    /// IEEE 754-2008 BID/DPD decimal float (`FLOAT-DECIMAL-16` / `FLOAT-DECIMAL-34`) conversion (`"float-decimal-codec"`).
    FloatDecimalCodec,
    /// `FixedDecimal` construction or precision check (`"fixed-decimal-construct"`).
    FixedDecimalConstruct,
    /// `FixedDecimal` ASCII literal parsing (`"fixed-decimal-parse"`).
    FixedDecimalParse,
    /// `FixedDecimal` scale alignment or rounding (`"fixed-decimal-rescale"`).
    FixedDecimalRescale,
    /// Division or remainder (`DIVIDE` / `checked_div`, `"divide"`).
    Divide,
    /// Power-of-10 or exponentiation (`"power"`).
    Power,
    /// Wide integer digit parsing (`"wide-int-parse"`).
    WideIntParse,
    /// Numeric `MOVE` conversion (`"move-numeric"`).
    MoveNumeric,
    /// Numeric `DISPLAY` formatting (`"format-display"`).
    FormatDisplay,
    /// Runtime `DecimalEvalStack` push, pop, or store (`"decimal-eval-stack"`).
    EvalStack,
    /// `INITIALIZE ... REPLACING` numeric conversion (`"initialize-replacing"`).
    InitializeReplacing,
    /// Compile-time decimal constant folding (`"constant-fold"`).
    ConstantFold,
}

impl DecimalOpKind {
    /// Returns the canonical decimal operation slug.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::BinaryCodec => "binary-codec",
            Self::PackedCodec => "packed-codec",
            Self::ZonedCodec => "zoned-codec",
            Self::FloatBinaryCodec => "float-binary-codec",
            Self::FloatDecimalCodec => "float-decimal-codec",
            Self::FixedDecimalConstruct => "fixed-decimal-construct",
            Self::FixedDecimalParse => "fixed-decimal-parse",
            Self::FixedDecimalRescale => "fixed-decimal-rescale",
            Self::Divide => "divide",
            Self::Power => "power",
            Self::WideIntParse => "wide-int-parse",
            Self::MoveNumeric => "move-numeric",
            Self::FormatDisplay => "format-display",
            Self::EvalStack => "decimal-eval-stack",
            Self::InitializeReplacing => "initialize-replacing",
            Self::ConstantFold => "constant-fold",
        }
    }
}

impl core::fmt::Display for DecimalOpKind {
    /// Formats this decimal operation category via [`Self::as_str`].
    ///
    /// # Arguments
    ///
    /// * `f` - Destination formatter.
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// WIT interface generation construct category for [`CoblangError::WitGeneration`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WitConstructKind {
    /// WIT identifier sanitization (`"IDENTIFIER"`).
    Identifier,
    /// HIR module unit discovery (`"MODULE"`).
    Module,
    /// WIT `package namespace:name` header (`"PACKAGE"`).
    Package,
    /// COBOL `LINKAGE SECTION` item mapping (`"LINKAGE SECTION"`).
    LinkageSection,
    /// `PROCEDURE DIVISION USING` parameter mapping (`"PROCEDURE USING"`).
    ProcedureUsing,
    /// `PROCEDURE DIVISION RETURNING` value mapping (`"PROCEDURE RETURNING"`).
    ProcedureReturning,
    /// `FUNCTION-ID` `RETURNING` value mapping (`"FUNCTION RETURNING"`).
    FunctionReturning,
    /// Group `01`/nested record child mapping (`"GROUP RECORD"`).
    GroupRecord,
}

impl WitConstructKind {
    /// Returns the canonical WIT construct label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Identifier => "IDENTIFIER",
            Self::Module => "MODULE",
            Self::Package => "PACKAGE",
            Self::LinkageSection => "LINKAGE SECTION",
            Self::ProcedureUsing => "PROCEDURE USING",
            Self::ProcedureReturning => "PROCEDURE RETURNING",
            Self::FunctionReturning => "FUNCTION RETURNING",
            Self::GroupRecord => "GROUP RECORD",
        }
    }
}

impl core::fmt::Display for WitConstructKind {
    /// Formats this WIT construct category via [`Self::as_str`].
    ///
    /// # Arguments
    ///
    /// * `f` - Destination formatter.
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.as_str())
    }
}
