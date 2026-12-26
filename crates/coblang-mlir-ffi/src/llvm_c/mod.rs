//! Audited `#[repr(C)]` LLVM 20 & LLVM 23 C-API types, enums, and `extern 'C'` declarations.

#![expect(
    non_camel_case_types,
    non_upper_case_globals,
    reason = "Verbatim LLVM-C C-ABI type and enum constant identifiers."
)]

/// Pointer prelude matching `llvm_sys::prelude`.
pub mod prelude {
    use super::{
        LLVMBasicBlock, LLVMContext, LLVMMemoryBuffer, LLVMMetadata, LLVMModule,
        LLVMOpaqueAttributeRef, LLVMOpaqueDIBuilder, LLVMOpaqueDbgRecord, LLVMOpaqueDiagnosticInfo,
        LLVMType, LLVMValue,
    };

    /// Raw pointer to an LLVM context.
    pub type LLVMContextRef = *mut LLVMContext;
    /// Raw pointer to an LLVM module.
    pub type LLVMModuleRef = *mut LLVMModule;
    /// Raw pointer to an LLVM type.
    pub type LLVMTypeRef = *mut LLVMType;
    /// Raw pointer to an LLVM value.
    pub type LLVMValueRef = *mut LLVMValue;
    /// Raw pointer to an LLVM basic block.
    pub type LLVMBasicBlockRef = *mut LLVMBasicBlock;
    /// Raw pointer to an LLVM metadata node.
    pub type LLVMMetadataRef = *mut LLVMMetadata;
    /// Raw pointer to an LLVM memory buffer.
    pub type LLVMMemoryBufferRef = *mut LLVMMemoryBuffer;
    /// Raw pointer to an LLVM debug-info builder.
    pub type LLVMDIBuilderRef = *mut LLVMOpaqueDIBuilder;
    /// Raw pointer to an LLVM debug variable record.
    pub type LLVMDbgRecordRef = *mut LLVMOpaqueDbgRecord;
    /// Raw pointer to an LLVM IR attribute.
    pub type LLVMAttributeRef = *mut LLVMOpaqueAttributeRef;
    /// Raw pointer to an LLVM context diagnostic record.
    pub type LLVMDiagnosticInfoRef = *mut LLVMOpaqueDiagnosticInfo;
    /// Optional C callback invoked by `LLVMContext` on inline-asm or IR diagnostics.
    pub type LLVMDiagnosticHandler =
        Option<unsafe extern "C" fn(LLVMDiagnosticInfoRef, *mut core::ffi::c_void)>;
}

/// Module verification routines (`<llvm-c/Analysis.h>`).
pub mod analysis {
    use std::ffi::c_char;

    use super::LLVMBool;
    use super::prelude::LLVMModuleRef;

    /// Action performed by `LLVMVerifyModule` on failure (`LLVMVerifierFailureAction`).
    #[repr(C)]
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum LLVMVerifierFailureAction {
        /// Print message to stderr and abort the process.
        LLVMAbortProcessAction = 0,
        /// Print message to stderr and return `1`.
        LLVMPrintMessageAction = 1,
        /// Return `1` without printing to stderr.
        LLVMReturnStatusAction = 2,
    }

    #[expect(
        unsafe_code,
        reason = "Audited `extern 'C'` declaration for `LLVMVerifyModule`."
    )]
    // SAFETY: Matches `<llvm-c/Analysis.h>` across LLVM 20 and LLVM 23.
    unsafe extern "C" {
        /// Verifies an LLVM IR module (`LLVMVerifyModule`).
        ///
        /// # Arguments
        ///
        /// * `M` - Module to verify.
        /// * `Action` - Failure handling mode.
        /// * `OutMessage` - Output slot receiving a heap-allocated diagnostic string.
        pub fn LLVMVerifyModule(
            M: LLVMModuleRef,
            Action: LLVMVerifierFailureAction,
            OutMessage: *mut *mut c_char,
        ) -> LLVMBool;
    }
}

/// Core LLVM IR context, module, global, function, instruction, and buffer routines (`<llvm-c/Core.h>`).
pub mod core;

/// Target registry initialization and `LLVMTargetDataRef` helpers (`<llvm-c/Target.h>`).
pub mod target {
    use std::ffi::c_char;

    /// Opaque target data layout struct (`LLVMOpaqueTargetData`).
    #[repr(C)]
    #[derive(Debug)]
    pub struct LLVMOpaqueTargetData {
        /// Private zero-sized marker field.
        _private: [u8; 0],
    }

    /// Raw pointer to an `LLVMOpaqueTargetData`.
    pub type LLVMTargetDataRef = *mut LLVMOpaqueTargetData;

    #[expect(
        unsafe_code,
        reason = "Audited `extern 'C'` declarations for target initialization and data layout."
    )]
    // SAFETY: Matches `llvm_mlir_shim.c` and `<llvm-c/Target.h>` across LLVM 20 and LLVM 23.
    unsafe extern "C" {
        /// Initializes all compiled-in LLVM target infos, targets, MCs, asm parsers, and asm printers.
        pub fn coblang_llvm_initialize_all_targets();

        /// Formats `TD` as an LLVM-allocated data-layout string (`LLVMCopyStringRepOfTargetData`).
        ///
        /// # Arguments
        ///
        /// * `TD` - Source `LLVMTargetDataRef`.
        pub fn LLVMCopyStringRepOfTargetData(TD: LLVMTargetDataRef) -> *mut c_char;

        /// Destroys an owned `LLVMTargetDataRef` (`LLVMDisposeTargetData`).
        ///
        /// # Arguments
        ///
        /// * `TD` - Owned `LLVMTargetDataRef`.
        pub fn LLVMDisposeTargetData(TD: LLVMTargetDataRef);
    }
}

/// Target triple lookup and `TargetMachine` code emission (`<llvm-c/TargetMachine.h>`).
pub mod target_machine {
    use std::ffi::c_char;

    use super::LLVMBool;
    use super::prelude::{LLVMMemoryBufferRef, LLVMModuleRef};
    use super::target::LLVMTargetDataRef;

    /// Opaque target descriptor (`LLVMTarget`).
    #[repr(C)]
    #[derive(Debug)]
    pub struct LLVMTarget {
        /// Private zero-sized marker field.
        _private: [u8; 0],
    }

    /// Opaque target machine instance (`LLVMOpaqueTargetMachine`).
    #[repr(C)]
    #[derive(Debug)]
    pub struct LLVMOpaqueTargetMachine {
        /// Private zero-sized marker field.
        _private: [u8; 0],
    }

    /// Raw pointer to an `LLVMTarget`.
    pub type LLVMTargetRef = *mut LLVMTarget;
    /// Raw pointer to an `LLVMOpaqueTargetMachine`.
    pub type LLVMTargetMachineRef = *mut LLVMOpaqueTargetMachine;

    /// Optimization tiers for `LLVMCreateTargetMachine` (`LLVMCodeGenOptLevel`).
    #[repr(C)]
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum LLVMCodeGenOptLevel {
        /// `-O0` (no optimization).
        LLVMCodeGenLevelNone = 0,
        /// `-O1` (light optimization).
        LLVMCodeGenLevelLess = 1,
        /// `-O2` / `-Os` (default optimization).
        LLVMCodeGenLevelDefault = 2,
        /// `-O3` (aggressive optimization).
        LLVMCodeGenLevelAggressive = 3,
    }

    /// Relocation models for `LLVMCreateTargetMachine` (`LLVMRelocMode`).
    #[repr(C)]
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum LLVMRelocMode {
        /// Target default relocation mode.
        LLVMRelocDefault = 0,
        /// Non-relocatable static code.
        LLVMRelocStatic = 1,
        /// Position-independent code (`-fPIC`).
        LLVMRelocPIC = 2,
        /// Dynamic-no-pic relocation mode.
        LLVMRelocDynamicNoPic = 3,
        /// Read-only position independence.
        LLVMRelocROPI = 4,
        /// Read-write position independence.
        LLVMRelocRWPI = 5,
        /// Combined ROPI + RWPI.
        LLVMRelocROPI_RWPI = 6,
    }

    /// Code models for `LLVMCreateTargetMachine` (`LLVMCodeModel`).
    #[repr(C)]
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum LLVMCodeModel {
        /// Target default code model.
        LLVMCodeModelDefault = 0,
        /// JIT default code model.
        LLVMCodeModelJITDefault = 1,
        /// Tiny code model.
        LLVMCodeModelTiny = 2,
        /// Small code model.
        LLVMCodeModelSmall = 3,
        /// Kernel code model.
        LLVMCodeModelKernel = 4,
        /// Medium code model.
        LLVMCodeModelMedium = 5,
        /// Large code model.
        LLVMCodeModelLarge = 6,
    }

    /// Output artifact kinds for `LLVMTargetMachineEmitToMemoryBuffer` (`LLVMCodeGenFileType`).
    #[repr(C)]
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum LLVMCodeGenFileType {
        /// Textual target assembly (`.s`).
        LLVMAssemblyFile = 0,
        /// Relocatable native object file (`.o`).
        LLVMObjectFile = 1,
    }

    #[expect(
        unsafe_code,
        reason = "Audited `extern 'C'` declarations for `<llvm-c/TargetMachine.h>`."
    )]
    // SAFETY: All declarations match `<llvm-c/TargetMachine.h>` identically across LLVM 20 and LLVM 23.
    unsafe extern "C" {
        /// Looks up an `LLVMTargetRef` for `Triple` (`LLVMGetTargetFromTriple`).
        ///
        /// # Arguments
        ///
        /// * `Triple` - NUL-terminated target triple string.
        /// * `T` - Output slot receiving the matched `LLVMTargetRef`.
        /// * `ErrorMessage` - Output slot receiving an error message on failure.
        pub fn LLVMGetTargetFromTriple(
            Triple: *const c_char,
            T: *mut LLVMTargetRef,
            ErrorMessage: *mut *mut c_char,
        ) -> LLVMBool;

        /// Allocates an `LLVMTargetMachineRef` (`LLVMCreateTargetMachine`).
        ///
        /// # Arguments
        ///
        /// * `T` - Target descriptor.
        /// * `Triple` - NUL-terminated target triple.
        /// * `CPU` - NUL-terminated CPU string.
        /// * `Features` - NUL-terminated target feature string.
        /// * `Level` - Optimization level.
        /// * `Reloc` - Relocation model.
        /// * `CodeModel` - Code model.
        pub fn LLVMCreateTargetMachine(
            T: LLVMTargetRef,
            Triple: *const c_char,
            CPU: *const c_char,
            Features: *const c_char,
            Level: LLVMCodeGenOptLevel,
            Reloc: LLVMRelocMode,
            CodeModel: LLVMCodeModel,
        ) -> LLVMTargetMachineRef;

        /// Destroys an owned `LLVMTargetMachineRef` (`LLVMDisposeTargetMachine`).
        ///
        /// # Arguments
        ///
        /// * `T` - Owned `LLVMTargetMachineRef`.
        pub fn LLVMDisposeTargetMachine(T: LLVMTargetMachineRef);

        /// Creates an owned `LLVMTargetDataRef` from `T` (`LLVMCreateTargetDataLayout`).
        ///
        /// # Arguments
        ///
        /// * `T` - Source `LLVMTargetMachineRef`.
        pub fn LLVMCreateTargetDataLayout(T: LLVMTargetMachineRef) -> LLVMTargetDataRef;

        /// Emits assembly or object bytes for `M` into `OutMemBuf` (`LLVMTargetMachineEmitToMemoryBuffer`).
        ///
        /// # Arguments
        ///
        /// * `T` - Configured `LLVMTargetMachineRef`.
        /// * `M` - Input `LLVMModuleRef`.
        /// * `codegen` - Desired [`LLVMCodeGenFileType`].
        /// * `ErrorMessage` - Output slot receiving an error string on failure.
        /// * `OutMemBuf` - Output slot receiving the emitted `LLVMMemoryBufferRef`.
        pub fn LLVMTargetMachineEmitToMemoryBuffer(
            T: LLVMTargetMachineRef,
            M: LLVMModuleRef,
            codegen: LLVMCodeGenFileType,
            ErrorMessage: *mut *mut c_char,
            OutMemBuf: *mut LLVMMemoryBufferRef,
        ) -> LLVMBool;

        /// Returns an LLVM-allocated string containing the host default target triple (`LLVMGetDefaultTargetTriple`).
        pub fn LLVMGetDefaultTargetTriple() -> *mut c_char;

        /// Returns an LLVM-allocated string containing the detected host CPU model name (`LLVMGetHostCPUName`).
        pub fn LLVMGetHostCPUName() -> *mut c_char;

        /// Returns an LLVM-allocated comma-separated target-feature string for the host CPU (`LLVMGetHostCPUFeatures`).
        pub fn LLVMGetHostCPUFeatures() -> *mut c_char;
    }
}

/// COFF/ELF COMDAT group selection and attachment (`<llvm-c/Comdat.h>`).
pub mod comdat {
    use std::ffi::c_char;

    use super::prelude::{LLVMModuleRef, LLVMValueRef};

    /// Opaque LLVM COMDAT group handle (`LLVMComdat`).
    #[repr(C)]
    #[derive(Debug)]
    pub struct LLVMComdat {
        /// Private zero-sized marker field.
        _private: [u8; 0],
    }

    /// Raw pointer to an [`LLVMComdat`].
    pub type LLVMComdatRef = *mut LLVMComdat;

    /// COFF/ELF linker deduplication rule for a COMDAT group (`LLVMComdatSelectionKind`).
    #[repr(C)]
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum LLVMComdatSelectionKind {
        /// Linker may select any definition (`IMAGE_COMDAT_SELECT_ANY`).
        LLVMComdatSelectionKindAny = 0,
        /// All definitions must have identical contents (`IMAGE_COMDAT_SELECT_EXACT_MATCH`).
        LLVMComdatSelectionKindExactMatch = 1,
        /// Linker selects the largest definition (`IMAGE_COMDAT_SELECT_LARGEST`).
        LLVMComdatSelectionKindLargest = 2,
        /// Linker rejects duplicate definitions (`IMAGE_COMDAT_SELECT_NODUPLICATES`).
        LLVMComdatSelectionKindNoDuplicates = 3,
        /// All definitions must have identical byte size (`IMAGE_COMDAT_SELECT_SAME_SIZE`).
        LLVMComdatSelectionKindSameSize = 4,
    }

    #[expect(
        unsafe_code,
        reason = "Audited `extern 'C'` declarations for `<llvm-c/Comdat.h>`."
    )]
    // SAFETY: Matches `<llvm-c/Comdat.h>` identically across LLVM 20 and LLVM 23.
    unsafe extern "C" {
        /// Returns or inserts the named `LLVMComdatRef` inside `M` (`LLVMGetOrInsertComdat`).
        ///
        /// # Arguments
        ///
        /// * `M` - Owning `LLVMModuleRef`.
        /// * `Name` - NUL-terminated COMDAT symbol name.
        pub fn LLVMGetOrInsertComdat(M: LLVMModuleRef, Name: *const c_char) -> LLVMComdatRef;

        /// Returns the `LLVMComdatRef` attached to `V`, or null (`LLVMGetComdat`).
        ///
        /// # Arguments
        ///
        /// * `V` - Global or function `LLVMValueRef`.
        pub fn LLVMGetComdat(V: LLVMValueRef) -> LLVMComdatRef;

        /// Attaches `C` as the COMDAT group of global or function `V` (`LLVMSetComdat`).
        ///
        /// # Arguments
        ///
        /// * `V` - Global or function `LLVMValueRef`.
        /// * `C` - Non-null `LLVMComdatRef`.
        pub fn LLVMSetComdat(V: LLVMValueRef, C: LLVMComdatRef);

        /// Queries the selection kind of COMDAT `C` (`LLVMGetComdatSelectionKind`).
        ///
        /// # Arguments
        ///
        /// * `C` - Target `LLVMComdatRef`.
        pub fn LLVMGetComdatSelectionKind(C: LLVMComdatRef) -> LLVMComdatSelectionKind;

        /// Sets the selection kind of COMDAT `C` (`LLVMSetComdatSelectionKind`).
        ///
        /// # Arguments
        ///
        /// * `C` - Target `LLVMComdatRef`.
        /// * `Kind` - Desired [`LLVMComdatSelectionKind`].
        pub fn LLVMSetComdatSelectionKind(C: LLVMComdatRef, Kind: LLVMComdatSelectionKind);
    }
}

/// LLVM bitcode serialization for `ThinLTO` / `FatLTO` object emission (`<llvm-c/BitWriter.h>`).
pub mod bit_writer {
    use super::prelude::{LLVMMemoryBufferRef, LLVMModuleRef};

    #[expect(
        unsafe_code,
        reason = "Audited `extern 'C'` declaration for `LLVMWriteBitcodeToMemoryBuffer`."
    )]
    // SAFETY: Matches `<llvm-c/BitWriter.h>` identically across LLVM 20 and LLVM 23.
    unsafe extern "C" {
        /// Serializes `M` as LLVM bitcode into a newly allocated `LLVMMemoryBufferRef` (`LLVMWriteBitcodeToMemoryBuffer`).
        ///
        /// # Arguments
        ///
        /// * `M` - Source `LLVMModuleRef`.
        pub fn LLVMWriteBitcodeToMemoryBuffer(M: LLVMModuleRef) -> LLVMMemoryBufferRef;
    }
}

/// DWARF debug metadata builder declarations (`<llvm-c/DebugInfo.h>`).
pub mod debuginfo;

/// Structured error handling declarations (`<llvm-c/Error.h>`).
pub mod error_handling {
    use std::ffi::c_char;

    /// Opaque LLVM error object (`LLVMOpaqueError`; null represents `LLVMErrorSuccess`).
    #[repr(C)]
    #[derive(Debug)]
    pub struct LLVMOpaqueError {
        /// Private zero-sized marker field.
        _private: [u8; 0],
    }

    /// Nullable handle to an `LLVMOpaqueError` (`null` on success).
    pub type LLVMErrorRef = *mut LLVMOpaqueError;

    #[expect(
        unsafe_code,
        reason = "Audited `extern 'C'` declarations for `<llvm-c/Error.h>`."
    )]
    // SAFETY: Matches `<llvm-c/Error.h>` identically across LLVM 20 and LLVM 23.
    unsafe extern "C" {
        /// Consumes `Err` and returns a heap-allocated NUL-terminated error message (`LLVMGetErrorMessage`).
        ///
        /// # Arguments
        ///
        /// * `Err` - Non-null `LLVMErrorRef` consumed by this call.
        pub fn LLVMGetErrorMessage(Err: LLVMErrorRef) -> *mut c_char;

        /// Disposes a message buffer returned by [`LLVMGetErrorMessage`] (`LLVMDisposeErrorMessage`).
        ///
        /// # Arguments
        ///
        /// * `ErrMsg` - Error string buffer allocated by `LLVMGetErrorMessage`.
        pub fn LLVMDisposeErrorMessage(ErrMsg: *mut c_char);

        /// Allocates a new `StringError` instance for testing and diagnostics (`LLVMCreateStringError`).
        ///
        /// # Arguments
        ///
        /// * `ErrMsg` - NUL-terminated C string message.
        pub fn LLVMCreateStringError(ErrMsg: *const c_char) -> LLVMErrorRef;
    }
}

/// New Pass Manager (`PassBuilder`) declarations (`<llvm-c/Transforms/PassBuilder.h>`).
pub mod transforms {
    use std::ffi::c_char;

    use super::LLVMBool;
    use super::error_handling::LLVMErrorRef;
    use super::prelude::LLVMModuleRef;
    use super::target_machine::LLVMTargetMachineRef;

    /// Opaque `PassBuilder` configuration object (`LLVMOpaquePassBuilderOptions`).
    #[repr(C)]
    #[derive(Debug)]
    pub struct LLVMOpaquePassBuilderOptions {
        /// Private zero-sized marker field.
        _private: [u8; 0],
    }

    /// Raw pointer to an `LLVMOpaquePassBuilderOptions`.
    pub type LLVMPassBuilderOptionsRef = *mut LLVMOpaquePassBuilderOptions;

    #[expect(
        unsafe_code,
        reason = "Audited `extern 'C'` declarations for `<llvm-c/Transforms/PassBuilder.h>`."
    )]
    // SAFETY: Matches `<llvm-c/Transforms/PassBuilder.h>` identically across LLVM 20 and LLVM 23.
    unsafe extern "C" {
        /// Runs the textual New Pass Manager `Passes` pipeline over `M` (`LLVMRunPasses`).
        ///
        /// # Arguments
        ///
        /// * `M` - Target `LLVMModuleRef` mutated in place.
        /// * `Passes` - NUL-terminated pass pipeline string (e.g. `"default<O2>"`).
        /// * `TM` - Optional or active `LLVMTargetMachineRef` providing target transform info.
        /// * `Options` - Configured `LLVMPassBuilderOptionsRef`.
        pub fn LLVMRunPasses(
            M: LLVMModuleRef,
            Passes: *const c_char,
            TM: LLVMTargetMachineRef,
            Options: LLVMPassBuilderOptionsRef,
        ) -> LLVMErrorRef;

        /// Allocates default `PassBuilder` options (`LLVMCreatePassBuilderOptions`).
        pub fn LLVMCreatePassBuilderOptions() -> LLVMPassBuilderOptionsRef;

        /// Enables or disables loop vectorization in `Options` (`LLVMPassBuilderOptionsSetLoopVectorization`).
        ///
        /// # Arguments
        ///
        /// * `Options` - Target `LLVMPassBuilderOptionsRef`.
        /// * `LoopVectorization` - Non-zero to enable loop vectorization.
        pub fn LLVMPassBuilderOptionsSetLoopVectorization(
            Options: LLVMPassBuilderOptionsRef,
            LoopVectorization: LLVMBool,
        );

        /// Enables or disables SLP superword-level vectorization in `Options` (`LLVMPassBuilderOptionsSetSLPVectorization`).
        ///
        /// # Arguments
        ///
        /// * `Options` - Target `LLVMPassBuilderOptionsRef`.
        /// * `SLPVectorization` - Non-zero to enable SLP vectorization.
        pub fn LLVMPassBuilderOptionsSetSLPVectorization(
            Options: LLVMPassBuilderOptionsRef,
            SLPVectorization: LLVMBool,
        );

        /// Enables or disables loop unrolling in `Options` (`LLVMPassBuilderOptionsSetLoopUnrolling`).
        ///
        /// # Arguments
        ///
        /// * `Options` - Target `LLVMPassBuilderOptionsRef`.
        /// * `LoopUnrolling` - Non-zero to enable loop unrolling.
        pub fn LLVMPassBuilderOptionsSetLoopUnrolling(
            Options: LLVMPassBuilderOptionsRef,
            LoopUnrolling: LLVMBool,
        );

        /// Enables or disables identical-function merging in `Options` (`LLVMPassBuilderOptionsSetMergeFunctions`).
        ///
        /// # Arguments
        ///
        /// * `Options` - Target `LLVMPassBuilderOptionsRef`.
        /// * `MergeFunctions` - Non-zero to enable function merging.
        pub fn LLVMPassBuilderOptionsSetMergeFunctions(
            Options: LLVMPassBuilderOptionsRef,
            MergeFunctions: LLVMBool,
        );

        /// Disposes an owned `LLVMPassBuilderOptionsRef` (`LLVMDisposePassBuilderOptions`).
        ///
        /// # Arguments
        ///
        /// * `Options` - Owned `LLVMPassBuilderOptionsRef`.
        pub fn LLVMDisposePassBuilderOptions(Options: LLVMPassBuilderOptionsRef);
    }
}

/// Suppresses unused-crate lints in integration test suites importing `llvm_sys as _`.
pub use prelude::{LLVMContextRef, LLVMMemoryBufferRef, LLVMModuleRef, LLVMValueRef};

use std::ffi::c_int;

/// C ABI boolean alias (`LLVMBool` = `int`).
pub type LLVMBool = c_int;

/// Opaque LLVM context struct (`LLVMOpaqueContext`).
#[repr(C)]
#[derive(Debug)]
pub struct LLVMContext {
    /// Private zero-sized marker field.
    _private: [u8; 0],
}

/// Opaque LLVM module struct (`LLVMOpaqueModule`).
#[repr(C)]
#[derive(Debug)]
pub struct LLVMModule {
    /// Private zero-sized marker field.
    _private: [u8; 0],
}

/// Opaque LLVM IR type struct (`LLVMOpaqueType`).
#[repr(C)]
#[derive(Debug)]
pub struct LLVMType {
    /// Private zero-sized marker field.
    _private: [u8; 0],
}

/// Opaque LLVM IR value struct (`LLVMOpaqueValue`).
#[repr(C)]
#[derive(Debug)]
pub struct LLVMValue {
    /// Private zero-sized marker field.
    _private: [u8; 0],
}

/// Opaque LLVM basic block struct (`LLVMOpaqueBasicBlock`).
#[repr(C)]
#[derive(Debug)]
pub struct LLVMBasicBlock {
    /// Private zero-sized marker field.
    _private: [u8; 0],
}

/// Opaque LLVM metadata node struct (`LLVMOpaqueMetadata`).
#[repr(C)]
#[derive(Debug)]
pub struct LLVMMetadata {
    /// Private zero-sized marker field.
    _private: [u8; 0],
}

/// Opaque LLVM memory buffer struct (`LLVMOpaqueMemoryBuffer`).
#[repr(C)]
#[derive(Debug)]
pub struct LLVMMemoryBuffer {
    /// Private zero-sized marker field.
    _private: [u8; 0],
}

/// Opaque LLVM `DIBuilder` struct (`LLVMOpaqueDIBuilder`).
#[repr(C)]
#[derive(Debug)]
pub struct LLVMOpaqueDIBuilder {
    /// Private zero-sized marker field.
    _private: [u8; 0],
}

/// Opaque LLVM `DbgRecord` struct (`LLVMOpaqueDbgRecord`).
#[repr(C)]
#[derive(Debug)]
pub struct LLVMOpaqueDbgRecord {
    /// Private zero-sized marker field.
    _private: [u8; 0],
}

/// Opaque LLVM IR attribute struct (`LLVMOpaqueAttributeRef`).
#[repr(C)]
#[derive(Debug)]
pub struct LLVMOpaqueAttributeRef {
    /// Private zero-sized marker field.
    _private: [u8; 0],
}

/// Opaque LLVM diagnostic info struct (`LLVMOpaqueDiagnosticInfo`).
#[repr(C)]
#[derive(Debug)]
pub struct LLVMOpaqueDiagnosticInfo {
    /// Private zero-sized marker field.
    _private: [u8; 0],
}

/// Global symbol linkage kinds (`LLVMLinkage`, identical across LLVM 20 and LLVM 23).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LLVMLinkage {
    /// Externally visible symbol (`external`).
    LLVMExternalLinkage = 0,
    /// Available-externally definition (`available_externally`).
    LLVMAvailableExternallyLinkage = 1,
    /// Keep one copy when linking (`linkonce`).
    LLVMLinkOnceAnyLinkage = 2,
    /// ODR-merged `linkonce_odr`.
    LLVMLinkOnceODRLinkage = 3,
    /// Deprecated auto-hide `linkonce_odr`.
    LLVMLinkOnceODRAutoHideLinkage = 4,
    /// Weak symbol (`weak`).
    LLVMWeakAnyLinkage = 5,
    /// Weak ODR symbol (`weak_odr`).
    LLVMWeakODRLinkage = 6,
    /// Appending section array (`appending`).
    LLVMAppendingLinkage = 7,
    /// Translation-unit local symbol (`internal`).
    LLVMInternalLinkage = 8,
    /// Assembler-private symbol (`private`).
    LLVMPrivateLinkage = 9,
    /// DLL import linkage.
    LLVMDLLImportLinkage = 10,
    /// DLL export linkage.
    LLVMDLLExportLinkage = 11,
    /// External weak linkage (`extern_weak`).
    LLVMExternalWeakLinkage = 12,
    /// Obsolete ghost linkage.
    LLVMGhostLinkage = 13,
    /// Tentative common definition (`common`).
    LLVMCommonLinkage = 14,
    /// Linker-private symbol.
    LLVMLinkerPrivateLinkage = 15,
    /// Linker-private weak symbol.
    LLVMLinkerPrivateWeakLinkage = 16,
}

/// PE/COFF DLL symbol import/export storage class (`LLVMDLLStorageClass`, identical across LLVM 20 and LLVM 23).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LLVMDLLStorageClass {
    /// Default storage class (no `__declspec(dllimport)` or `__declspec(dllexport)`).
    LLVMDefaultStorageClass = 0,
    /// Imported across a PE/COFF DLL boundary (`__declspec(dllimport)` / `__imp_`).
    LLVMDLLImportStorageClass = 1,
    /// Exported in the PE/COFF Export Address Table (`__declspec(dllexport)`).
    LLVMDLLExportStorageClass = 2,
}

/// Global-value address-significance mode (`LLVMUnnamedAddr`, identical across LLVM 20 and LLVM 23).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LLVMUnnamedAddr {
    /// Address of the global value is significant.
    LLVMNoUnnamedAddr = 0,
    /// Address of the global value is locally insignificant (`local_unnamed_addr`).
    LLVMLocalUnnamedAddr = 1,
    /// Address of the global value is globally insignificant (`unnamed_addr`).
    LLVMGlobalUnnamedAddr = 2,
}

/// Module-flag merge behaviors (`LLVMModuleFlagBehavior`, identical across LLVM 20 and LLVM 23).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LLVMModuleFlagBehavior {
    /// Emit an error if two module flags disagree.
    LLVMModuleFlagBehaviorError = 0,
    /// Emit a warning if two module flags disagree and keep the first.
    LLVMModuleFlagBehaviorWarning = 1,
    /// Require a matching module flag after linking.
    LLVMModuleFlagBehaviorRequire = 2,
    /// Override differing module flags.
    LLVMModuleFlagBehaviorOverride = 3,
    /// Append metadata operands.
    LLVMModuleFlagBehaviorAppend = 4,
    /// Append unique metadata operands.
    LLVMModuleFlagBehaviorAppendUnique = 5,
}
