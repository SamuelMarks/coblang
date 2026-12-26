//! LLVM/MLIR 20 & 23 toolchains, target triples, linkers, LTO modes, and WebAssembly profiles.

use super::OptimizationLevel;
use crate::error::{CoblangError, Result};

/// Supported major LLVM and MLIR toolchain versions (`20` and `23`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LlvmToolchainVersion {
    /// LLVM 20 + MLIR 20 (`20.x.y`).
    V20,
    /// LLVM 23 + MLIR 23 (`23.x.y`).
    V23,
}

impl LlvmToolchainVersion {
    /// Ordered slice of all supported LLVM/MLIR major toolchain versions.
    pub const ALL: &'static [Self] = &[Self::V20, Self::V23];

    /// Returns the numeric major version (`20` or `23`).
    #[must_use]
    pub const fn major(self) -> u32 {
        match self {
            Self::V20 => 20,
            Self::V23 => 23,
        }
    }

    /// Returns the canonical major-version token (`"20"` or `"23"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::V20 => "20",
            Self::V23 => "23",
        }
    }

    /// Returns the Cargo feature flag selecting this toolchain (`"llvm-20"` or `"llvm-23"`).
    #[must_use]
    pub const fn feature_flag(self) -> &'static str {
        match self {
            Self::V20 => "llvm-20",
            Self::V23 => "llvm-23",
        }
    }

    /// Returns the `MLIR_SYS_*_PREFIX` environment variable name for this toolchain.
    #[must_use]
    pub const fn mlir_prefix_env_var(self) -> &'static str {
        match self {
            Self::V20 => "MLIR_SYS_200_PREFIX",
            Self::V23 => "MLIR_SYS_230_PREFIX",
        }
    }

    /// Returns the `LLVM_SYS_*_PREFIX` environment variable name for this toolchain.
    #[must_use]
    pub const fn llvm_prefix_env_var(self) -> &'static str {
        match self {
            Self::V20 => "LLVM_SYS_201_PREFIX",
            Self::V23 => "LLVM_SYS_231_PREFIX",
        }
    }

    /// Returns the `TABLEGEN_*_PREFIX` environment variable name for this toolchain.
    #[must_use]
    pub const fn tablegen_prefix_env_var(self) -> &'static str {
        match self {
            Self::V20 => "TABLEGEN_200_PREFIX",
            Self::V23 => "TABLEGEN_230_PREFIX",
        }
    }

    /// Returns the `func.func` attribute dictionary key that `--convert-func-to-llvm` forwards to
    /// `llvm.func` `passthrough` attributes (`"passthrough"` in MLIR 20, `"llvm.passthrough"` in MLIR 23).
    #[must_use]
    pub const fn func_passthrough_attr_key(self) -> &'static str {
        match self {
            Self::V20 => "passthrough",
            Self::V23 => "llvm.passthrough",
        }
    }

    /// Returns the bracketed CLI `--version` tag (`"[MLIR/LLVM 20]"` or `"[MLIR/LLVM 23]"`).
    #[must_use]
    pub const fn version_banner_tag(self) -> &'static str {
        match self {
            Self::V20 => "[MLIR/LLVM 20]",
            Self::V23 => "[MLIR/LLVM 23]",
        }
    }

    /// Returns the DWARF `DW_AT_producer` string emitted in `-g` `DICompileUnit` metadata.
    #[must_use]
    pub const fn dwarf_producer(self) -> &'static str {
        match self {
            Self::V20 => "coblang 0.0.2 [MLIR/LLVM 20]",
            Self::V23 => "coblang 0.0.2 [MLIR/LLVM 23]",
        }
    }

    /// Returns the parenthesized compiler descriptor used in `--info` output.
    #[must_use]
    pub const fn info_compiler_label(self) -> &'static str {
        match self {
            Self::V20 => "coblang MLIR/LLVM 20 COBOL compiler",
            Self::V23 => "coblang MLIR/LLVM 23 COBOL compiler",
        }
    }

    /// Returns the `backend` summary line emitted in `--info` output.
    #[must_use]
    pub const fn info_backend_line(self) -> &'static str {
        match self {
            Self::V20 => "  backend          : MLIR + LLVM 20 native codegen",
            Self::V23 => "  backend          : MLIR + LLVM 23 native codegen",
        }
    }

    /// Constructs an [`LlvmToolchainVersion`] from a numeric major version (`20` or `23`).
    ///
    /// # Arguments
    ///
    /// * `major` - Numeric LLVM/MLIR major version.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::UnsupportedToolchain`] if `major` is neither `20` nor `23`.
    pub fn from_major(major: u32) -> Result<Self> {
        match major {
            20 => Ok(Self::V20),
            23 => Ok(Self::V23),
            _ => Err(CoblangError::UnsupportedToolchain {
                requested: major.to_string(),
                reason: String::from("expected LLVM/MLIR major version 20 or 23"),
            }),
        }
    }

    /// Parses an [`LlvmToolchainVersion`] from `llvm-config --version` output (e.g. `"20.1.8"` or `"23.1.6"`).
    ///
    /// # Arguments
    ///
    /// * `raw` - Raw version text emitted by `llvm-config --version`.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::UnsupportedToolchain`] if `raw` does not start with a supported major version (`20.` or `23.`).
    pub fn parse_llvm_config_version(raw: &str) -> Result<Self> {
        let trimmed = raw.trim();
        let Some((major_part, _rest)) = trimmed.split_once('.') else {
            return Err(CoblangError::UnsupportedToolchain {
                requested: String::from(trimmed),
                reason: String::from(
                    "missing `.minor` component in `llvm-config --version` output",
                ),
            });
        };
        let Ok(major) = major_part.parse::<u32>() else {
            return Err(CoblangError::UnsupportedToolchain {
                requested: String::from(trimmed),
                reason: String::from("non-numeric major version in `llvm-config --version` output"),
            });
        };
        Self::from_major(major)
    }

    /// Parses a user-provided selector token (`"20"`, `"llvm-20"`, `"mlir-20"`, `"23"`, `"llvm-23"`, `"mlir-23"`).
    ///
    /// # Arguments
    ///
    /// * `token` - Toolchain selector string from `COBLANG_LLVM_VERSION` or CLI/build config.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::UnsupportedToolchain`] if `token` does not name `20` or `23`.
    pub fn parse_selector(token: &str) -> Result<Self> {
        let normalized = token.trim().to_ascii_lowercase();
        match normalized.as_str() {
            "20" | "llvm-20" | "llvm20" | "mlir-20" | "mlir20" => Ok(Self::V20),
            "23" | "llvm-23" | "llvm23" | "mlir-23" | "mlir23" => Ok(Self::V23),
            _ => Err(CoblangError::UnsupportedToolchain {
                requested: String::from(token.trim()),
                reason: String::from(
                    "expected one of `20`, `llvm-20`, `mlir-20`, `23`, `llvm-23`, or `mlir-23`",
                ),
            }),
        }
    }
}

/// Canonical LLVM 20/23 New Pass Manager (`LLVMRunPasses`) middle-end optimization preset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LlvmPassPipelinePreset {
    /// Skip middle-end IR passes at `-O0` for fast debug builds and 1:1 DWARF step fidelity.
    NoneO0,
    /// LLVM `"default<O1>"` pipeline.
    DefaultO1,
    /// LLVM `"default<O2>"` pipeline.
    DefaultO2,
    /// LLVM `"default<O3>"` pipeline with aggressive inlining, LICM, and loop/SLP vectorization.
    DefaultO3,
    /// LLVM size-optimized preset (`"default<O2>"` paired with `optsize` function attributes across LLVM 20 & 23).
    DefaultOs,
    /// LLVM minimum-size preset (`"default<O2>"` paired with `minsize` + `optsize` function attributes across LLVM 20 & 23).
    DefaultOz,
}

impl LlvmPassPipelinePreset {
    /// Maps a workspace [`OptimizationLevel`] to its corresponding [`LlvmPassPipelinePreset`].
    ///
    /// # Arguments
    ///
    /// * `opt` - Requested compiler optimization level.
    #[must_use]
    pub const fn from_opt_level(opt: OptimizationLevel) -> Self {
        match opt {
            OptimizationLevel::O0 => Self::NoneO0,
            OptimizationLevel::O1 => Self::DefaultO1,
            OptimizationLevel::O2 => Self::DefaultO2,
            OptimizationLevel::O3 => Self::DefaultO3,
            OptimizationLevel::Os => Self::DefaultOs,
            OptimizationLevel::Oz => Self::DefaultOz,
        }
    }

    /// Returns the textual `PassBuilder` pipeline specification passed to `LLVMRunPasses`, or `None` at `-O0`.
    ///
    /// Upstream LLVM 23 removed `"default<Os>"` and `"default<Oz>"` in favor of `"default<O2>"` paired with
    /// `optsize` / `minsize` function attributes, which both LLVM 20 and LLVM 23 honor natively.
    #[must_use]
    pub const fn pipeline_str(self) -> Option<&'static str> {
        match self {
            Self::NoneO0 => None,
            Self::DefaultO1 => Some("default<O1>"),
            Self::DefaultO2 | Self::DefaultOs | Self::DefaultOz => Some("default<O2>"),
            Self::DefaultO3 => Some("default<O3>"),
        }
    }

    /// Returns `true` when defined functions in the module should receive LLVM's `optsize` attribute (`DefaultOs` or `DefaultOz`).
    #[must_use]
    pub const fn requires_optsize_attr(self) -> bool {
        matches!(self, Self::DefaultOs | Self::DefaultOz)
    }

    /// Returns `true` when defined functions in the module should receive LLVM's `minsize` attribute (`DefaultOz`).
    #[must_use]
    pub const fn requires_minsize_attr(self) -> bool {
        matches!(self, Self::DefaultOz)
    }
}

/// Whole-translation-unit symbol linkage scope for lowered COBOL `WORKING-STORAGE` and `LOCAL-STORAGE` globals.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StorageLinkageScope {
    /// Single-program `-x` image with no external/dynamic aliasing; globals may use `LLVMInternalLinkage` (`GlobalOpt`/`SROA`).
    ModuleInternalSingleImage,
    /// Shared/relocatable module (`-c`/`-m`), `EXTERNAL` storage, or multi-program/CALL unit requiring external visibility.
    ExternallyVisibleShared,
}

impl StorageLinkageScope {
    /// Returns `true` when globals are private to a standalone executable translation unit (`ModuleInternalSingleImage`).
    #[must_use]
    pub const fn is_module_internal(self) -> bool {
        matches!(self, Self::ModuleInternalSingleImage)
    }
}

/// Target machine pointer and `usize` / `size_t` storage byte width (`4` bytes on `wasm32`, `8` bytes on 64-bit targets).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PointerByteWidth {
    /// 32-bit linear addressing (`4` bytes, `wasm32-*` `ILP32`).
    Bytes4,
    /// 64-bit addressing (`8` bytes, `x86_64`, `aarch64`, and `wasm64-*` `Memory64`).
    Bytes8,
}

impl Default for PointerByteWidth {
    /// Returns the pointer byte width of the active host target (`size_of::<usize>()`).
    fn default() -> Self {
        Self::from_usize_byte_width(size_of::<usize>())
    }
}

impl PointerByteWidth {
    /// Classifies a host or target `usize` byte width (`<= 4` -> [`Self::Bytes4`], otherwise [`Self::Bytes8`]).
    ///
    /// # Arguments
    ///
    /// * `usize_bytes` - Size of `usize` / `void *` in bytes (`4` or `8`).
    #[must_use]
    pub const fn from_usize_byte_width(usize_bytes: usize) -> Self {
        if usize_bytes <= 4 {
            Self::Bytes4
        } else {
            Self::Bytes8
        }
    }

    /// Derives the pointer byte width of a target triple string.
    ///
    /// # Arguments
    ///
    /// * `triple` - LLVM/Rust target triple string.
    #[must_use]
    pub fn from_target_triple(triple: &str) -> Self {
        TargetArch::from_target_triple(triple).pointer_byte_width()
    }

    /// Returns the byte count as a `u8` (`4` or `8`).
    #[must_use]
    pub const fn as_u8(self) -> u8 {
        match self {
            Self::Bytes4 => 4,
            Self::Bytes8 => 8,
        }
    }

    /// Returns the byte count as a `u32` (`4` or `8`).
    #[must_use]
    pub const fn as_u32(self) -> u32 {
        match self {
            Self::Bytes4 => 4,
            Self::Bytes8 => 8,
        }
    }

    /// Returns the byte count as a `usize` (`4` or `8`).
    #[must_use]
    pub const fn as_usize(self) -> usize {
        match self {
            Self::Bytes4 => 4,
            Self::Bytes8 => 8,
        }
    }

    /// Returns the bit width (`32` or `64`).
    #[must_use]
    pub const fn bit_width(self) -> u32 {
        match self {
            Self::Bytes4 => 32,
            Self::Bytes8 => 64,
        }
    }
}

/// Operating-system family of a compilation or execution target triple.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TargetOsFamily {
    /// Linux ELF targets (`*-linux-*`).
    Linux,
    /// Apple Darwin Mach-O targets (`*-apple-darwin*` / `*-apple-macosx*`).
    MacOs,
    /// Microsoft Windows PE/COFF targets (`*-windows-*`).
    Windows,
    /// WebAssembly System Interface targets (`wasm32-wasip1`, `wasm32-wasip1-threads`, `wasm32-wasip2`, `*-wasi*`).
    Wasi,
    /// Freestanding / browser / JS-hosted WebAssembly targets (`wasm32-unknown-unknown`, `wasm64-unknown-unknown`, `*-emscripten`).
    WasmFreestanding,
    /// Other POSIX/Unix-like targets (`freebsd`, `openbsd`, `netbsd`, etc.).
    OtherUnix,
}

impl TargetOsFamily {
    /// Classifies the operating-system family of a target triple string.
    ///
    /// # Arguments
    ///
    /// * `triple` - LLVM/Rust target triple string (e.g. `"x86_64-pc-windows-msvc"` or `"wasm32-wasip1"`).
    #[must_use]
    pub fn from_target_triple(triple: &str) -> Self {
        let lower = triple.to_ascii_lowercase();
        if lower.contains("windows") {
            Self::Windows
        } else if lower.contains("apple-darwin") || lower.contains("apple-macosx") {
            Self::MacOs
        } else if lower.contains("linux") {
            Self::Linux
        } else if lower.contains("wasi") {
            Self::Wasi
        } else if lower.starts_with("wasm32") || lower.starts_with("wasm64") {
            Self::WasmFreestanding
        } else {
            Self::OtherUnix
        }
    }

    /// Returns `true` when this OS family targets WebAssembly (`Wasi` or `WasmFreestanding`).
    #[must_use]
    pub const fn is_wasm_family(self) -> bool {
        matches!(self, Self::Wasi | Self::WasmFreestanding)
    }

    /// Returns the default executable file extension (without leading dot) for this OS family.
    #[must_use]
    pub const fn default_exe_extension(self) -> &'static str {
        match self {
            Self::Windows => "exe",
            Self::Wasi | Self::WasmFreestanding => "wasm",
            Self::Linux | Self::MacOs | Self::OtherUnix => "",
        }
    }

    /// Returns the default dynamically loadable COBOL module extension (without leading dot).
    #[must_use]
    pub const fn default_module_extension(self) -> &'static str {
        match self {
            Self::Windows => "dll",
            Self::MacOs => "dylib",
            Self::Wasi | Self::WasmFreestanding => "wasm",
            Self::Linux | Self::OtherUnix => "so",
        }
    }

    /// Returns the default relocatable native object extension (without leading dot).
    #[must_use]
    pub const fn default_object_extension(self) -> &'static str {
        match self {
            Self::Windows => "obj",
            Self::Linux | Self::MacOs | Self::Wasi | Self::WasmFreestanding | Self::OtherUnix => {
                "o"
            }
        }
    }
}

/// Binary object container format of a target triple.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TargetObjectFormat {
    /// Executable and Linkable Format (`ELF`, Linux/BSD).
    Elf,
    /// Mach Object format (`Mach-O`, macOS/iOS).
    MachO,
    /// Portable Executable / Common Object File Format (`PE/COFF`, Windows).
    Coff,
    /// WebAssembly binary module / relocatable object format (`Wasm`, `\0asm`).
    Wasm,
}

impl TargetObjectFormat {
    /// Derives the native object container format from a target triple string.
    ///
    /// # Arguments
    ///
    /// * `triple` - LLVM/Rust target triple string.
    #[must_use]
    pub fn from_target_triple(triple: &str) -> Self {
        match TargetOsFamily::from_target_triple(triple) {
            TargetOsFamily::Windows => Self::Coff,
            TargetOsFamily::MacOs => Self::MachO,
            TargetOsFamily::Wasi | TargetOsFamily::WasmFreestanding => Self::Wasm,
            TargetOsFamily::Linux | TargetOsFamily::OtherUnix => Self::Elf,
        }
    }

    /// Returns `true` when this object format is Windows PE/COFF (`Coff`).
    #[must_use]
    pub const fn is_coff(self) -> bool {
        matches!(self, Self::Coff)
    }

    /// Returns `true` when this object format is WebAssembly (`Wasm`).
    #[must_use]
    pub const fn is_wasm(self) -> bool {
        matches!(self, Self::Wasm)
    }
}

/// Byte endianness of a target CPU or virtual architecture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum TargetEndianness {
    /// Least-significant byte at lowest memory address (`x86_64`, `aarch64`, `riscv64`, `powerpc64le`, `i686`, `armv7`, `wasm32`, `wasm64`).
    #[default]
    Little,
    /// Most-significant byte at lowest memory address (`s390x` IBM Z, `powerpc64` Linux/AIX).
    Big,
}

impl TargetEndianness {
    /// Derives the byte endianness of a target triple string.
    ///
    /// # Arguments
    ///
    /// * `triple` - LLVM/Rust target triple string.
    #[must_use]
    pub fn from_target_triple(triple: &str) -> Self {
        TargetArch::from_target_triple(triple).endianness()
    }

    /// Returns `true` when this target stores multi-byte native integers most-significant-byte first (`Big`).
    #[must_use]
    pub const fn is_big_endian(self) -> bool {
        matches!(self, Self::Big)
    }
}

/// CPU or virtual-ISA instruction-set architecture of a target triple.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TargetArch {
    /// 64-bit x86 (`x86_64` / `amd64`).
    X86_64,
    /// 64-bit ARM (`aarch64` / `arm64`).
    Aarch64,
    /// 64-bit IBM Z / z/Architecture big-endian (`s390x`).
    S390x,
    /// 64-bit little-endian Power ISA (`powerpc64le` / `ppc64le`).
    PowerPc64Le,
    /// 64-bit big-endian Power ISA (`powerpc64` / `ppc64`, including Linux & IBM AIX).
    PowerPc64,
    /// 64-bit RISC-V (`riscv64` / `riscv64gc`).
    Riscv64,
    /// 32-bit x86 (`i686` / `i586` / `i386`).
    X86,
    /// 32-bit ARM (`armv7` / `arm` / `thumbv7`).
    Arm32,
    /// 32-bit WebAssembly (`wasm32`).
    Wasm32,
    /// 64-bit `Memory64` WebAssembly (`wasm64`).
    Wasm64,
    /// Any other target architecture.
    Other,
}

impl TargetArch {
    /// Classifies the architecture prefix of `triple`.
    ///
    /// # Arguments
    ///
    /// * `triple` - LLVM/Rust target triple string.
    #[must_use]
    pub fn from_target_triple(triple: &str) -> Self {
        let lower = triple.to_ascii_lowercase();
        let arch_tok = lower.split('-').next().unwrap_or(lower.as_str());
        if arch_tok == "x86_64" || arch_tok == "amd64" {
            Self::X86_64
        } else if arch_tok.starts_with("aarch64") || arch_tok.starts_with("arm64") {
            Self::Aarch64
        } else if arch_tok == "s390x" || arch_tok == "systemz" {
            Self::S390x
        } else if arch_tok == "powerpc64le" || arch_tok == "ppc64le" {
            Self::PowerPc64Le
        } else if arch_tok == "powerpc64" || arch_tok == "ppc64" {
            Self::PowerPc64
        } else if arch_tok.starts_with("riscv64") {
            Self::Riscv64
        } else if matches!(arch_tok, "i686" | "i586" | "i486" | "i386" | "x86") {
            Self::X86
        } else if arch_tok.starts_with("arm") || arch_tok.starts_with("thumbv7") {
            Self::Arm32
        } else if arch_tok.starts_with("wasm32") {
            Self::Wasm32
        } else if arch_tok.starts_with("wasm64") {
            Self::Wasm64
        } else {
            Self::Other
        }
    }

    /// Returns `true` when this architecture is 32-bit or 64-bit WebAssembly (`Wasm32` or `Wasm64`).
    #[must_use]
    pub const fn is_wasm(self) -> bool {
        matches!(self, Self::Wasm32 | Self::Wasm64)
    }

    /// Returns the native byte order ([`TargetEndianness`]) of this target architecture.
    #[must_use]
    pub const fn endianness(self) -> TargetEndianness {
        match self {
            Self::S390x | Self::PowerPc64 => TargetEndianness::Big,
            Self::X86_64
            | Self::Aarch64
            | Self::PowerPc64Le
            | Self::Riscv64
            | Self::X86
            | Self::Arm32
            | Self::Wasm32
            | Self::Wasm64
            | Self::Other => TargetEndianness::Little,
        }
    }

    /// Returns the native pointer and `usize` storage byte width for this architecture.
    #[must_use]
    pub const fn pointer_byte_width(self) -> PointerByteWidth {
        match self {
            Self::X86 | Self::Arm32 | Self::Wasm32 => PointerByteWidth::Bytes4,
            Self::X86_64
            | Self::Aarch64
            | Self::S390x
            | Self::PowerPc64Le
            | Self::PowerPc64
            | Self::Riscv64
            | Self::Wasm64
            | Self::Other => PointerByteWidth::Bytes8,
        }
    }

    /// Returns the MSVC `link.exe` / `lld-link.exe` `/MACHINE:` flag for this architecture.
    #[must_use]
    pub const fn msvc_machine_flag(self) -> &'static str {
        match self {
            Self::Aarch64 => "/MACHINE:ARM64",
            Self::X86 => "/MACHINE:X86",
            Self::Arm32 => "/MACHINE:ARM",
            Self::X86_64
            | Self::S390x
            | Self::PowerPc64Le
            | Self::PowerPc64
            | Self::Riscv64
            | Self::Wasm32
            | Self::Wasm64
            | Self::Other => "/MACHINE:X64",
        }
    }
}

/// C integer/pointer data model (`ILP32`, `LP64`, or Windows `LLP64`) governing `SIGNED-LONG` and pointer widths.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TargetDataModel {
    /// 32-bit `int`, 32-bit `long`, and 32-bit pointers/`size_t` (`4` bytes each, standard on `wasm32-*`, `i686-*`, and `armv7-*`).
    Ilp32,
    /// 64-bit `long` and 64-bit pointers (`8` bytes for `SIGNED-LONG` and pointers, standard on 64-bit Unix and `wasm64-*`).
    Lp64,
    /// 32-bit `long` and 64-bit `long long`/pointers (`4` bytes for `SIGNED-LONG`, `8` bytes for pointers, standard on 64-bit Windows MSVC).
    Llp64,
}

impl TargetDataModel {
    /// Selects the C data model corresponding to `triple`.
    ///
    /// # Arguments
    ///
    /// * `triple` - LLVM/Rust target triple string.
    #[must_use]
    pub fn from_target_triple(triple: &str) -> Self {
        if TargetArch::from_target_triple(triple).pointer_byte_width() == PointerByteWidth::Bytes4 {
            return Self::Ilp32;
        }
        match TargetOsFamily::from_target_triple(triple) {
            TargetOsFamily::Windows => Self::Llp64,
            TargetOsFamily::Linux
            | TargetOsFamily::MacOs
            | TargetOsFamily::Wasi
            | TargetOsFamily::WasmFreestanding
            | TargetOsFamily::OtherUnix => Self::Lp64,
        }
    }

    /// Returns the compile-time byte width of C `long` (`SIGNED-LONG` / `UNSIGNED-LONG` in COBOL).
    #[must_use]
    pub const fn c_long_byte_width(self) -> u8 {
        match self {
            Self::Lp64 => 8,
            Self::Ilp32 | Self::Llp64 => 4,
        }
    }

    /// Returns the compile-time pointer / `USAGE INDEX` / `usize` byte width (`4` on `Ilp32`, `8` on `Lp64`/`Llp64`).
    #[must_use]
    pub const fn pointer_byte_width(self) -> PointerByteWidth {
        match self {
            Self::Ilp32 => PointerByteWidth::Bytes4,
            Self::Lp64 | Self::Llp64 => PointerByteWidth::Bytes8,
        }
    }

    /// Returns the bit width of `usize` / `size_t` (`32` on `Ilp32`, `64` on `Lp64`/`Llp64`).
    #[must_use]
    pub const fn usize_bit_width(self) -> u32 {
        self.pointer_byte_width().bit_width()
    }
}

/// System linker command-line flavor used to produce executables, shared modules, and `.wasm` binaries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LinkerFlavor {
    /// POSIX/Unix C compiler driver (`cc`, `clang`, `gcc`).
    UnixCc,
    /// Microsoft Visual C++ linker (`link.exe`).
    MsvcLink,
    /// LLVM COFF linker (`lld-link.exe` / `lld-link`).
    LldLink,
    /// LLVM WebAssembly linker (`wasm-ld` / `wasm-ld.exe` / `rust-lld -flavor wasm`).
    WasmLd,
}

impl LinkerFlavor {
    /// Returns `true` when this linker uses MSVC `/FLAG` command-line syntax (`MsvcLink` or `LldLink`).
    #[must_use]
    pub const fn is_msvc_style(self) -> bool {
        matches!(self, Self::MsvcLink | Self::LldLink)
    }

    /// Returns `true` when this linker is LLVM's WebAssembly linker (`WasmLd`).
    #[must_use]
    pub const fn is_wasm_ld(self) -> bool {
        matches!(self, Self::WasmLd)
    }
}

/// Host C compiler command-line flavor used for companion `.c` sources and runtime shims.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CCompilerFlavor {
    /// POSIX/GNU-style C compiler (`cc`, `clang`, `gcc`).
    PosixCc,
    /// Microsoft Visual C++ compiler (`cl.exe`).
    MsvcCl,
    /// LLVM MSVC-compatible C compiler driver (`clang-cl.exe` / `clang-cl`).
    ClangCl,
}

impl CCompilerFlavor {
    /// Returns `true` when this compiler accepts MSVC `/c`, `/MD`, `/Fo` flags (`MsvcCl` or `ClangCl`).
    #[must_use]
    pub const fn is_msvc_style(self) -> bool {
        matches!(self, Self::MsvcCl | Self::ClangCl)
    }
}

/// Runtime library linking strategy for `libcoblang_rt` / `coblang_rt`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RuntimeLinkStrategy {
    /// Link against shared runtime (`coblang_rt.dll.lib` / `libcoblang_rt.{so,dylib}`) so `.exe` and `.dll` modules share run-unit state.
    DynamicRuntime,
    /// Link against static archive (`coblang_rt.lib` / `libcoblang_rt.a`) for standalone single-file executables (`-static`).
    StaticRuntime,
    /// Emit LLVM `ThinLTO` bitcode objects and link against bitcode runtime via `lld` / `lld-link` (`-flto=thin`).
    CrossLangThinLto,
}

/// MSVC C/C++ runtime library linkage mode (`/MD` vs `/MT`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MsvcCrtLinkage {
    /// Multi-threaded dynamic UCRT DLL (`/MD`, Rust default `-C target-feature=-crt-static`).
    DynamicMd,
    /// Multi-threaded static CRT (`/MT`, `-C target-feature=+crt-static`).
    StaticMt,
}

impl MsvcCrtLinkage {
    /// Returns the MSVC `cl.exe` / `clang-cl.exe` flag string (`"/MD"` or `"/MT"`).
    #[must_use]
    pub const fn cl_flag(self) -> &'static str {
        match self {
            Self::DynamicMd => "/MD",
            Self::StaticMt => "/MT",
        }
    }
}

impl core::fmt::Display for MsvcCrtLinkage {
    /// Formats this CRT linkage mode as its MSVC flag (`"/MD"` or `"/MT"`).
    ///
    /// # Arguments
    ///
    /// * `f` - Destination formatter.
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.cl_flag())
    }
}

/// Debug metadata format emitted into compiled LLVM modules and object files when `-g` is active.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DebugInfoFormat {
    /// Debug metadata emission disabled.
    None,
    /// Standard DWARF v4 debug info (`.debug_info`, default on ELF, Mach-O, and WASM).
    DwarfV4,
    /// Standard DWARF v5 debug info (`-gdwarf-5`).
    DwarfV5,
    /// Microsoft `CodeView` debug info (`.debug$S` / `.debug$T` + `.pdb`, default on Windows PE/COFF).
    CodeViewPdb,
}

impl DebugInfoFormat {
    /// Returns the default active [`DebugInfoFormat`] when `-g` is passed for `object_format`.
    ///
    /// # Arguments
    ///
    /// * `object_format` - Target container format (`Elf`, `MachO`, `Coff`, or `Wasm`).
    #[must_use]
    pub const fn default_for_object_format(object_format: TargetObjectFormat) -> Self {
        match object_format {
            TargetObjectFormat::Coff => Self::CodeViewPdb,
            TargetObjectFormat::Elf | TargetObjectFormat::MachO | TargetObjectFormat::Wasm => {
                Self::DwarfV4
            }
        }
    }

    /// Returns the human-readable format label used in [`CoblangError::DebugInfoEmission`].
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::None => "None",
            Self::DwarfV4 => "DWARF-v4",
            Self::DwarfV5 => "DWARF-v5",
            Self::CodeViewPdb => "CodeView-PDB",
        }
    }
}

impl core::fmt::Display for DebugInfoFormat {
    /// Formats this debug info format using [`Self::label`].
    ///
    /// # Arguments
    ///
    /// * `f` - Destination formatter.
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.label())
    }
}

/// Target CPU microarchitecture selector passed via `-march=` / `-mcpu=`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum TargetCpuSpec {
    /// Use the curated target-triple baseline (`apple-m1` on macOS ARM64, `x86-64-v2` on Windows x64, `generic` elsewhere).
    BaselineForTriple,
    /// Probe the host CPU name and ISA feature bits via LLVM (`-march=native` / `-mcpu=native`).
    NativeHost,
    /// Explicit LLVM CPU model name (e.g. `"x86-64-v3"`, `"znver4"`, `"neoverse-n1"`).
    ExplicitCpu(String),
}

impl TargetCpuSpec {
    /// Parses a `-march=<val>` or `-mcpu=<val>` argument string into a [`TargetCpuSpec`].
    ///
    /// # Arguments
    ///
    /// * `raw` - Trimmed CPU/architecture name supplied on the CLI.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidCli`] if `raw` is empty or contains interior NUL bytes.
    pub fn parse_cli_value(raw: &str) -> Result<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.contains('\0') {
            return Err(CoblangError::InvalidCli {
                message: format!("invalid empty or NUL-containing CPU target `{raw}`"),
            });
        }
        if trimmed == "native" {
            Ok(Self::NativeHost)
        } else if trimmed == "baseline" || trimmed == "default" {
            Ok(Self::BaselineForTriple)
        } else {
            Ok(Self::ExplicitCpu(String::from(trimmed)))
        }
    }
}

/// Link-Time Optimization (`LTO`) mode requested on the compiler CLI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LtoMode {
    /// Standard per-unit native object emission without LTO.
    Disabled,
    /// Scalable parallel summary-driven `ThinLTO` (`-flto=thin`).
    Thin,
    /// Monolithic whole-program LTO (`-flto` / `-flto=full`).
    Fat,
}

impl LtoMode {
    /// Parses `-flto`, `-flto=thin`, `-flto=full`, or `-fno-lto` into an [`LtoMode`].
    ///
    /// # Arguments
    ///
    /// * `flag` - Raw CLI flag token.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidCli`] if `flag` specifies an unsupported `-flto=` value.
    pub fn parse_cli_flag(flag: &str) -> Result<Self> {
        match flag {
            "-fno-lto" => Ok(Self::Disabled),
            "-flto=thin" => Ok(Self::Thin),
            "-flto" | "-flto=full" | "-flto=fat" => Ok(Self::Fat),
            other => Err(CoblangError::InvalidCli {
                message: format!(
                    "unsupported LTO flag `{other}` (expected `-flto`, `-flto=thin`, `-flto=full`, or `-fno-lto`)"
                ),
            }),
        }
    }

    /// Returns the human-readable label used in [`CoblangError::LtoPipeline`].
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Disabled => "NoLTO",
            Self::Thin => "ThinLTO",
            Self::Fat => "FatLTO",
        }
    }
}

impl core::fmt::Display for LtoMode {
    /// Formats this LTO mode using [`Self::label`].
    ///
    /// # Arguments
    ///
    /// * `f` - Destination formatter.
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.label())
    }
}

/// First-class WebAssembly target triple classification supported by `coblang`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WasmTargetTripleKind {
    /// WASI Preview 1 (`wasm32-wasip1` / legacy alias `wasm32-wasi`).
    Wasm32Wasip1,
    /// WASI Preview 1 with shared linear memory and atomic threads (`wasm32-wasip1-threads`).
    Wasm32Wasip1Threads,
    /// WASI Preview 2 Component Model (`wasm32-wasip2`).
    Wasm32Wasip2,
    /// Freestanding 32-bit WebAssembly for browsers, Node.js, and edge runtimes (`wasm32-unknown-unknown`).
    Wasm32UnknownUnknown,
    /// Freestanding 64-bit `Memory64` WebAssembly (`wasm64-unknown-unknown`).
    Wasm64UnknownUnknown,
}

impl WasmTargetTripleKind {
    /// Ordered slice of all supported [`WasmTargetTripleKind`] variants.
    pub const ALL: &'static [Self] = &[
        Self::Wasm32Wasip1,
        Self::Wasm32Wasip1Threads,
        Self::Wasm32Wasip2,
        Self::Wasm32UnknownUnknown,
        Self::Wasm64UnknownUnknown,
    ];

    /// Parses a WebAssembly target triple string into a [`WasmTargetTripleKind`].
    ///
    /// # Arguments
    ///
    /// * `triple` - Candidate Rust or LLVM target triple string.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidCli`] if `triple` is not a recognized WebAssembly target triple.
    pub fn parse_triple(triple: &str) -> Result<Self> {
        let lower = triple.trim().to_ascii_lowercase();
        match lower.as_str() {
            "wasm32-wasip1" | "wasm32-wasi" | "wasm32-unknown-wasi" => Ok(Self::Wasm32Wasip1),
            "wasm32-wasip1-threads" | "wasm32-wasi-threads" => Ok(Self::Wasm32Wasip1Threads),
            "wasm32-wasip2" => Ok(Self::Wasm32Wasip2),
            "wasm32-unknown-unknown" => Ok(Self::Wasm32UnknownUnknown),
            "wasm64-unknown-unknown" => Ok(Self::Wasm64UnknownUnknown),
            _ => Err(CoblangError::InvalidCli {
                message: format!(
                    "unsupported WebAssembly target triple `{triple}` (expected `wasm32-wasip1`, `wasm32-wasip1-threads`, `wasm32-wasip2`, `wasm32-unknown-unknown`, or `wasm64-unknown-unknown`)"
                ),
            }),
        }
    }

    /// Returns the canonical Rust target triple string for this WebAssembly target.
    #[must_use]
    pub const fn canonical_triple_str(self) -> &'static str {
        match self {
            Self::Wasm32Wasip1 => "wasm32-wasip1",
            Self::Wasm32Wasip1Threads => "wasm32-wasip1-threads",
            Self::Wasm32Wasip2 => "wasm32-wasip2",
            Self::Wasm32UnknownUnknown => "wasm32-unknown-unknown",
            Self::Wasm64UnknownUnknown => "wasm64-unknown-unknown",
        }
    }

    /// Returns the LLVM 20/23 `TargetMachine` triple string corresponding to `self`
    /// (`wasm32-wasi` is accepted universally across both LLVM 20 and LLVM 23 for WASI Preview 1/2).
    #[must_use]
    pub const fn llvm_target_triple_str(self) -> &'static str {
        match self {
            Self::Wasm32Wasip1 | Self::Wasm32Wasip1Threads | Self::Wasm32Wasip2 => "wasm32-wasi",
            Self::Wasm32UnknownUnknown => "wasm32-unknown-unknown",
            Self::Wasm64UnknownUnknown => "wasm64-unknown-unknown",
        }
    }

    /// Returns `true` when this target uses 64-bit `Memory64` linear addressing (`Wasm64UnknownUnknown`).
    #[must_use]
    pub const fn is_memory64(self) -> bool {
        matches!(self, Self::Wasm64UnknownUnknown)
    }

    /// Returns `true` when this target uses shared linear memory and WebAssembly atomic threads.
    #[must_use]
    pub const fn is_threaded(self) -> bool {
        matches!(self, Self::Wasm32Wasip1Threads)
    }
}

/// WebAssembly guest module entry and lifecycle execution model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WasmExecutionModel {
    /// WASI Preview 1 command binary (`_start` via `crt1-command.o` + `@main`, default for `-x` on `wasip1`).
    WasiCommand,
    /// WASI Preview 1 reactor module (`_initialize` / `--no-entry`, default for `-m` on `wasip1`).
    WasiReactor,
    /// WASI Preview 2 Component Model binary (`.wasm` component + WIT interface, default on `wasip2`).
    WasiP2Component,
    /// Freestanding zero-OS library module (`--no-entry`, default on `wasm32-unknown-unknown` and `wasm64-unknown-unknown`).
    FreestandingReactor,
}

impl WasmExecutionModel {
    /// Selects the default [`WasmExecutionModel`] for `(kind, is_shared_module)`.
    ///
    /// # Arguments
    ///
    /// * `kind` - Target [`WasmTargetTripleKind`].
    /// * `is_shared_module` - `true` when `-m` / `-shared` (`CompileModule`) was requested, `false` for `-x`.
    #[must_use]
    pub const fn default_for_target(kind: WasmTargetTripleKind, is_shared_module: bool) -> Self {
        match kind {
            WasmTargetTripleKind::Wasm32Wasip1 | WasmTargetTripleKind::Wasm32Wasip1Threads => {
                if is_shared_module {
                    Self::WasiReactor
                } else {
                    Self::WasiCommand
                }
            }
            WasmTargetTripleKind::Wasm32Wasip2 => {
                if is_shared_module {
                    Self::WasiReactor
                } else {
                    Self::WasiP2Component
                }
            }
            WasmTargetTripleKind::Wasm32UnknownUnknown
            | WasmTargetTripleKind::Wasm64UnknownUnknown => Self::FreestandingReactor,
        }
    }

    /// Returns `true` when `wasm-ld` should link a `_start` C `@main` entrypoint (`WasiCommand` or command-wrapped `WasiP2Component`).
    #[must_use]
    pub const fn requires_command_main(self) -> bool {
        matches!(self, Self::WasiCommand | Self::WasiP2Component)
    }
}

/// Standardized WebAssembly ISA subtarget extension toggled in LLVM `TargetMachine` and Binaryen `wasm-opt`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum WasmSubtargetFeature {
    /// Bulk memory operations (`memory.copy`, `memory.fill`, `memory.init`, `data.drop`).
    BulkMemory,
    /// Sign-extension operators (`i32.extend8_s`, `i64.extend32_s`, etc.).
    SignExt,
    /// Imported and exported mutable globals.
    MutableGlobals,
    /// Non-trapping saturating float-to-integer conversions (`i32.trunc_sat_f64_s`, etc.).
    NontrappingFpToInt,
    /// Multi-value function and block results.
    MultiValue,
    /// Extended constant expressions in global/data initializers.
    ExtendedConst,
    /// `funcref` / `externref` reference types and multiple tables.
    ReferenceTypes,
    /// Fixed-width 128-bit SIMD vector instructions (`v128`).
    Simd128,
    /// Relaxed 128-bit SIMD instructions (`relaxed-simd`).
    RelaxedSimd,
    /// Tail-call instructions (`return_call`, `return_call_indirect`).
    TailCall,
    /// Shared-memory atomic instructions (`atomics`).
    Atomics,
    /// Native WebAssembly structured exception handling (`exception-handling`).
    ExceptionHandling,
    /// 64-bit linear memory addressing (`memory64`).
    Memory64,
}

impl WasmSubtargetFeature {
    /// Complete ordered slice of all [`WasmSubtargetFeature`] variants.
    pub const ALL: &'static [Self] = &[
        Self::BulkMemory,
        Self::SignExt,
        Self::MutableGlobals,
        Self::NontrappingFpToInt,
        Self::MultiValue,
        Self::ExtendedConst,
        Self::ReferenceTypes,
        Self::Simd128,
        Self::RelaxedSimd,
        Self::TailCall,
        Self::Atomics,
        Self::ExceptionHandling,
        Self::Memory64,
    ];

    /// Returns the LLVM `+feature` token (e.g. `"+simd128"`) passed to `LLVMCreateTargetMachine`.
    #[must_use]
    pub const fn llvm_enable_token(self) -> &'static str {
        match self {
            Self::BulkMemory => "+bulk-memory",
            Self::SignExt => "+sign-ext",
            Self::MutableGlobals => "+mutable-globals",
            Self::NontrappingFpToInt => "+nontrapping-fptoint",
            Self::MultiValue => "+multivalue",
            Self::ExtendedConst => "+extended-const",
            Self::ReferenceTypes => "+reference-types",
            Self::Simd128 => "+simd128",
            Self::RelaxedSimd => "+relaxed-simd",
            Self::TailCall => "+tail-call",
            Self::Atomics => "+atomics",
            Self::ExceptionHandling => "+exception-handling",
            Self::Memory64 => "+memory64",
        }
    }

    /// Returns the Binaryen `wasm-opt` `--enable-*` flag corresponding to `self`.
    #[must_use]
    pub const fn wasm_opt_enable_flag(self) -> &'static str {
        match self {
            Self::BulkMemory => "--enable-bulk-memory",
            Self::SignExt => "--enable-sign-ext",
            Self::MutableGlobals => "--enable-mutable-globals",
            Self::NontrappingFpToInt => "--enable-nontrapping-float-to-int",
            Self::MultiValue => "--enable-multivalue",
            Self::ExtendedConst => "--enable-extended-const",
            Self::ReferenceTypes => "--enable-reference-types",
            Self::Simd128 => "--enable-simd",
            Self::RelaxedSimd => "--enable-relaxed-simd",
            Self::TailCall => "--enable-tail-call",
            Self::Atomics => "--enable-threads",
            Self::ExceptionHandling => "--enable-exception-handling",
            Self::Memory64 => "--enable-memory64",
        }
    }
}

/// Curated WebAssembly ISA feature preset selectable via `-mwasm-profile=`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WasmFeatureProfile {
    /// Original 2017 WebAssembly 1.0 MVP with zero post-MVP extensions.
    Mvp,
    /// Universal modern WebAssembly baseline (`bulk-memory`, `sign-ext`, `mutable-globals`, `nontrapping-fptoint`, `multivalue`, `extended-const`, `reference-types`).
    ModernBaseline,
    /// High-throughput COBOL execution preset (`ModernBaseline` + `simd128` + `tail-call`, default at `-O2`/`-O3`).
    HighPerfSimdTailCall,
    /// Shared-memory threaded WASI preset (`HighPerfSimdTailCall` + `atomics`).
    ThreadsSharedMem,
    /// 64-bit `Memory64` preset (`HighPerfSimdTailCall` + `memory64`).
    Memory64Simd,
}

impl WasmFeatureProfile {
    /// Parses a `-mwasm-profile=<name>` CLI token into a [`WasmFeatureProfile`].
    ///
    /// # Arguments
    ///
    /// * `token` - Profile name (`"mvp"`, `"modern"`, `"max-perf"`, `"threads"`, or `"memory64"`).
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidCli`] if `token` is unrecognized.
    pub fn parse_cli_value(token: &str) -> Result<Self> {
        match token.trim() {
            "mvp" => Ok(Self::Mvp),
            "modern" | "baseline" => Ok(Self::ModernBaseline),
            "max-perf" | "simd" => Ok(Self::HighPerfSimdTailCall),
            "threads" => Ok(Self::ThreadsSharedMem),
            "memory64" | "wasm64" => Ok(Self::Memory64Simd),
            other => Err(CoblangError::InvalidCli {
                message: format!(
                    "unsupported `-mwasm-profile` value `{other}` (expected `mvp`, `modern`, `max-perf`, `threads`, or `memory64`)"
                ),
            }),
        }
    }

    /// Selects the default [`WasmFeatureProfile`] for `(kind, opt_level)`.
    ///
    /// # Arguments
    ///
    /// * `kind` - Target [`WasmTargetTripleKind`].
    /// * `opt_level` - Requested [`OptimizationLevel`].
    #[must_use]
    pub const fn default_for_target(
        kind: WasmTargetTripleKind,
        opt_level: OptimizationLevel,
    ) -> Self {
        if kind.is_memory64() {
            Self::Memory64Simd
        } else if kind.is_threaded() {
            Self::ThreadsSharedMem
        } else if matches!(opt_level, OptimizationLevel::O2 | OptimizationLevel::O3) {
            Self::HighPerfSimdTailCall
        } else {
            Self::ModernBaseline
        }
    }
}

/// Deterministic bitmask set of enabled [`WasmSubtargetFeature`] extensions for a compilation job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct WasmFeatureSet {
    /// Bit `i` indicates whether `WasmSubtargetFeature` ordinal `i` is enabled.
    bits: u32,
}

impl WasmFeatureSet {
    /// Constructs an empty [`WasmFeatureSet`] (`Mvp`).
    #[must_use]
    pub const fn empty() -> Self {
        Self { bits: 0 }
    }

    /// Constructs the [`WasmFeatureSet`] corresponding to `profile`.
    ///
    /// # Arguments
    ///
    /// * `profile` - Preset [`WasmFeatureProfile`].
    #[must_use]
    pub fn from_profile(profile: WasmFeatureProfile) -> Self {
        let mut set = Self::empty();
        if profile == WasmFeatureProfile::Mvp {
            return set;
        }
        for feat in [
            WasmSubtargetFeature::BulkMemory,
            WasmSubtargetFeature::SignExt,
            WasmSubtargetFeature::MutableGlobals,
            WasmSubtargetFeature::NontrappingFpToInt,
            WasmSubtargetFeature::MultiValue,
            WasmSubtargetFeature::ExtendedConst,
            WasmSubtargetFeature::ReferenceTypes,
        ] {
            set.enable(feat);
        }
        if matches!(
            profile,
            WasmFeatureProfile::HighPerfSimdTailCall
                | WasmFeatureProfile::ThreadsSharedMem
                | WasmFeatureProfile::Memory64Simd
        ) {
            set.enable(WasmSubtargetFeature::Simd128);
            set.enable(WasmSubtargetFeature::TailCall);
        }
        if profile == WasmFeatureProfile::ThreadsSharedMem {
            set.enable(WasmSubtargetFeature::Atomics);
        }
        if profile == WasmFeatureProfile::Memory64Simd {
            set.enable(WasmSubtargetFeature::Memory64);
        }
        set
    }

    /// Returns the bitmask `1 << ordinal` for `feature`.
    ///
    /// # Arguments
    ///
    /// * `feature` - Target [`WasmSubtargetFeature`].
    #[must_use]
    const fn mask_of(feature: WasmSubtargetFeature) -> u32 {
        1_u32 << (feature as u32)
    }

    /// Enables `feature` in this set.
    ///
    /// # Arguments
    ///
    /// * `feature` - [`WasmSubtargetFeature`] to enable.
    pub const fn enable(&mut self, feature: WasmSubtargetFeature) {
        self.bits |= Self::mask_of(feature);
    }

    /// Disables `feature` in this set.
    ///
    /// # Arguments
    ///
    /// * `feature` - [`WasmSubtargetFeature`] to disable.
    pub const fn disable(&mut self, feature: WasmSubtargetFeature) {
        self.bits &= !Self::mask_of(feature);
    }

    /// Returns `true` if `feature` is enabled in this set.
    ///
    /// # Arguments
    ///
    /// * `feature` - [`WasmSubtargetFeature`] to query.
    #[must_use]
    pub const fn contains(self, feature: WasmSubtargetFeature) -> bool {
        (self.bits & Self::mask_of(feature)) != 0
    }

    /// Applies a `-m<feat>` or `-mno-<feat>` WebAssembly CLI flag if recognized, returning `true` when matched.
    ///
    /// # Arguments
    ///
    /// * `flag` - Candidate CLI flag string (e.g. `"-msimd128"`, `"-mno-tail-call"`).
    pub fn apply_cli_toggle(&mut self, flag: &str) -> bool {
        match flag {
            "-mbulk-memory" => self.enable(WasmSubtargetFeature::BulkMemory),
            "-mno-bulk-memory" => self.disable(WasmSubtargetFeature::BulkMemory),
            "-msign-ext" => self.enable(WasmSubtargetFeature::SignExt),
            "-mno-sign-ext" => self.disable(WasmSubtargetFeature::SignExt),
            "-mmutable-globals" => self.enable(WasmSubtargetFeature::MutableGlobals),
            "-mno-mutable-globals" => self.disable(WasmSubtargetFeature::MutableGlobals),
            "-mnontrapping-fptoint" => self.enable(WasmSubtargetFeature::NontrappingFpToInt),
            "-mno-nontrapping-fptoint" => self.disable(WasmSubtargetFeature::NontrappingFpToInt),
            "-mmultivalue" => self.enable(WasmSubtargetFeature::MultiValue),
            "-mno-multivalue" => self.disable(WasmSubtargetFeature::MultiValue),
            "-mextended-const" => self.enable(WasmSubtargetFeature::ExtendedConst),
            "-mno-extended-const" => self.disable(WasmSubtargetFeature::ExtendedConst),
            "-mreference-types" => self.enable(WasmSubtargetFeature::ReferenceTypes),
            "-mno-reference-types" => self.disable(WasmSubtargetFeature::ReferenceTypes),
            "-msimd128" => self.enable(WasmSubtargetFeature::Simd128),
            "-mno-simd128" => self.disable(WasmSubtargetFeature::Simd128),
            "-mrelaxed-simd" => {
                self.enable(WasmSubtargetFeature::Simd128);
                self.enable(WasmSubtargetFeature::RelaxedSimd);
            }
            "-mno-relaxed-simd" => self.disable(WasmSubtargetFeature::RelaxedSimd),
            "-mtail-call" => self.enable(WasmSubtargetFeature::TailCall),
            "-mno-tail-call" => self.disable(WasmSubtargetFeature::TailCall),
            "-matomics" | "-pthread" => self.enable(WasmSubtargetFeature::Atomics),
            "-mno-atomics" => self.disable(WasmSubtargetFeature::Atomics),
            "-mexception-handling" => self.enable(WasmSubtargetFeature::ExceptionHandling),
            "-mno-exception-handling" => self.disable(WasmSubtargetFeature::ExceptionHandling),
            "-mmemory64" => self.enable(WasmSubtargetFeature::Memory64),
            "-mno-memory64" => self.disable(WasmSubtargetFeature::Memory64),
            _ => return false,
        }
        true
    }

    /// Formats the comma-separated LLVM target feature string (e.g. `"+bulk-memory,+simd128"`).
    #[must_use]
    pub fn to_llvm_feature_csv(self) -> String {
        let mut out = Vec::new();
        for &feat in WasmSubtargetFeature::ALL {
            if self.contains(feat) {
                out.push(feat.llvm_enable_token());
            }
        }
        out.join(",")
    }

    /// Returns the ordered Binaryen `wasm-opt` `--enable-*` flag vector for all enabled features.
    #[must_use]
    pub fn to_wasm_opt_flags(self) -> Vec<&'static str> {
        let mut out = Vec::new();
        for &feat in WasmSubtargetFeature::ALL {
            if self.contains(feat) {
                out.push(feat.wasm_opt_enable_flag());
            }
        }
        out
    }
}

/// Post-link Binaryen `wasm-opt` execution policy (`-fwasm-opt` vs `-fno-wasm-opt`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WasmOptMode {
    /// Run `wasm-opt` automatically at `-O1`..`-Oz` whenever the `wasm-opt` binary is available.
    Auto,
    /// Require `wasm-opt` to run (`-fwasm-opt`), failing compilation if `wasm-opt` cannot be found.
    Required,
    /// Skip post-link `wasm-opt` passes (`-fno-wasm-opt` or `-O0`).
    Disabled,
}
