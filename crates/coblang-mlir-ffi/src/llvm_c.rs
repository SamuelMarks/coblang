//! Audited `#[repr(C)]` LLVM 20 & LLVM 23 C-API types, enums, and `extern 'C'` declarations.

#![expect(
    non_camel_case_types,
    non_upper_case_globals,
    reason = "Verbatim LLVM-C C-ABI type and enum constant identifiers."
)]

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
pub mod core {
    use std::ffi::{c_char, c_int, c_uint, c_ulonglong};

    use super::prelude::{
        LLVMAttributeRef, LLVMBasicBlockRef, LLVMContextRef, LLVMDiagnosticHandler,
        LLVMDiagnosticInfoRef, LLVMMemoryBufferRef, LLVMMetadataRef, LLVMModuleRef, LLVMTypeRef,
        LLVMValueRef,
    };
    use super::{
        LLVMBool, LLVMDLLStorageClass, LLVMLinkage, LLVMModuleFlagBehavior, LLVMUnnamedAddr,
    };

    /// Attribute slot index targeting the function itself (`LLVMAttributeFunctionIndex = ~0U`).
    pub const LLVMAttributeFunctionIndex: c_uint = c_uint::MAX;

    #[expect(
        unsafe_code,
        reason = "Audited `extern 'C'` declarations for `<llvm-c/Core.h>`."
    )]
    // SAFETY: All declarations below match `<llvm-c/Core.h>` identically across LLVM 20 and LLVM 23.
    unsafe extern "C" {
        /// Allocates an LLVM-owned copy of a NUL-terminated message (`LLVMCreateMessage`).
        ///
        /// # Arguments
        ///
        /// * `Message` - Source NUL-terminated C string.
        pub fn LLVMCreateMessage(Message: *const c_char) -> *mut c_char;

        /// Frees an LLVM-allocated message buffer (`LLVMDisposeMessage`).
        ///
        /// # Arguments
        ///
        /// * `Message` - Heap message returned by LLVM.
        pub fn LLVMDisposeMessage(Message: *mut c_char);

        /// Creates a new isolated `LLVMContextRef` (`LLVMContextCreate`).
        pub fn LLVMContextCreate() -> LLVMContextRef;

        /// Destroys an owned `LLVMContextRef` (`LLVMContextDispose`).
        ///
        /// # Arguments
        ///
        /// * `C` - Owned `LLVMContextRef`.
        pub fn LLVMContextDispose(C: LLVMContextRef);

        /// Installs or clears a diagnostic callback on `C` (`LLVMContextSetDiagnosticHandler`).
        ///
        /// # Arguments
        ///
        /// * `C` - Target `LLVMContextRef`.
        /// * `Handler` - Optional C callback invoked on context diagnostics.
        /// * `DiagnosticContext` - Opaque user state pointer passed to `Handler`.
        pub fn LLVMContextSetDiagnosticHandler(
            C: LLVMContextRef,
            Handler: LLVMDiagnosticHandler,
            DiagnosticContext: *mut core::ffi::c_void,
        );

        /// Formats a heap-allocated description string for `DI` (`LLVMGetDiagInfoDescription`).
        ///
        /// # Arguments
        ///
        /// * `DI` - Diagnostic record passed to `LLVMDiagnosticHandler`.
        pub fn LLVMGetDiagInfoDescription(DI: LLVMDiagnosticInfoRef) -> *mut c_char;

        /// Looks up or registers a metadata kind ID in `C` (`LLVMGetMDKindIDInContext`).
        ///
        /// # Arguments
        ///
        /// * `C` - Target `LLVMContextRef`.
        /// * `Name` - Metadata kind name bytes.
        /// * `SLen` - Byte length of `Name`.
        pub fn LLVMGetMDKindIDInContext(
            C: LLVMContextRef,
            Name: *const c_char,
            SLen: c_uint,
        ) -> c_uint;

        /// Creates a new `LLVMModuleRef` inside `C` (`LLVMModuleCreateWithNameInContext`).
        ///
        /// # Arguments
        ///
        /// * `ModuleID` - NUL-terminated module name.
        /// * `C` - Owning `LLVMContextRef`.
        pub fn LLVMModuleCreateWithNameInContext(
            ModuleID: *const c_char,
            C: LLVMContextRef,
        ) -> LLVMModuleRef;

        /// Destroys an owned `LLVMModuleRef` (`LLVMDisposeModule`).
        ///
        /// # Arguments
        ///
        /// * `M` - Owned `LLVMModuleRef`.
        pub fn LLVMDisposeModule(M: LLVMModuleRef);

        /// Sets module-level assembly source text on `M` (`LLVMSetModuleInlineAsm2`).
        ///
        /// # Arguments
        ///
        /// * `M` - Target `LLVMModuleRef`.
        /// * `Asm` - UTF-8/ASCII assembly text buffer.
        /// * `Len` - Byte length of `Asm`.
        pub fn LLVMSetModuleInlineAsm2(M: LLVMModuleRef, Asm: *const c_char, Len: usize);

        /// Returns the `LLVMContextRef` owning `M` (`LLVMGetModuleContext`).
        ///
        /// # Arguments
        ///
        /// * `M` - Target `LLVMModuleRef`.
        pub fn LLVMGetModuleContext(M: LLVMModuleRef) -> LLVMContextRef;

        /// Looks up the numeric kind ID for a built-in LLVM enum attribute (`LLVMGetEnumAttributeKindForName`).
        ///
        /// # Arguments
        ///
        /// * `Name` - Attribute name bytes (e.g. `"optsize"`).
        /// * `SLen` - Byte length of `Name`.
        pub fn LLVMGetEnumAttributeKindForName(Name: *const c_char, SLen: usize) -> c_uint;

        /// Creates an enum `LLVMAttributeRef` in `C` (`LLVMCreateEnumAttribute`).
        ///
        /// # Arguments
        ///
        /// * `C` - Owning `LLVMContextRef`.
        /// * `KindID` - Enum attribute kind ID returned by `LLVMGetEnumAttributeKindForName`.
        /// * `Val` - Optional integer payload (`0` for flag attributes like `optsize`).
        pub fn LLVMCreateEnumAttribute(
            C: LLVMContextRef,
            KindID: c_uint,
            Val: u64,
        ) -> LLVMAttributeRef;

        /// Attaches attribute `A` at slot `Idx` on function `F` (`LLVMAddAttributeAtIndex`).
        ///
        /// # Arguments
        ///
        /// * `F` - Function `LLVMValueRef`.
        /// * `Idx` - Attribute index (`LLVMAttributeFunctionIndex`, `0`, or `1..=N`).
        /// * `A` - Attribute handle.
        pub fn LLVMAddAttributeAtIndex(F: LLVMValueRef, Idx: c_uint, A: LLVMAttributeRef);

        /// Assigns the target data-layout string on `M` (`LLVMSetDataLayout`).
        ///
        /// # Arguments
        ///
        /// * `M` - Target `LLVMModuleRef`.
        /// * `DataLayoutStr` - NUL-terminated data-layout string.
        pub fn LLVMSetDataLayout(M: LLVMModuleRef, DataLayoutStr: *const c_char);

        /// Assigns the target triple string on `M` (`LLVMSetTarget`).
        ///
        /// # Arguments
        ///
        /// * `M` - Target `LLVMModuleRef`.
        /// * `Triple` - NUL-terminated target triple string.
        pub fn LLVMSetTarget(M: LLVMModuleRef, Triple: *const c_char);

        /// Queries a module flag metadata entry on `M` (`LLVMGetModuleFlag`).
        ///
        /// # Arguments
        ///
        /// * `M` - Target `LLVMModuleRef`.
        /// * `Key` - Flag key bytes.
        /// * `KeyLen` - Byte length of `Key`.
        pub fn LLVMGetModuleFlag(
            M: LLVMModuleRef,
            Key: *const c_char,
            KeyLen: usize,
        ) -> LLVMMetadataRef;

        /// Adds a module-level metadata flag to `M` (`LLVMAddModuleFlag`).
        ///
        /// # Arguments
        ///
        /// * `M` - Target `LLVMModuleRef`.
        /// * `Behavior` - Merge behavior.
        /// * `Key` - Flag key bytes.
        /// * `KeyLen` - Byte length of `Key`.
        /// * `Val` - Metadata value node.
        pub fn LLVMAddModuleFlag(
            M: LLVMModuleRef,
            Behavior: LLVMModuleFlagBehavior,
            Key: *const c_char,
            KeyLen: usize,
            Val: LLVMMetadataRef,
        );

        /// Renders `M` as textual LLVM IR (`LLVMPrintModuleToString`).
        ///
        /// # Arguments
        ///
        /// * `M` - Source `LLVMModuleRef`.
        pub fn LLVMPrintModuleToString(M: LLVMModuleRef) -> *mut c_char;

        /// Adds a function declaration/definition to `M` (`LLVMAddFunction`).
        ///
        /// # Arguments
        ///
        /// * `M` - Target `LLVMModuleRef`.
        /// * `Name` - NUL-terminated symbol name.
        /// * `FunctionTy` - Function `LLVMTypeRef`.
        pub fn LLVMAddFunction(
            M: LLVMModuleRef,
            Name: *const c_char,
            FunctionTy: LLVMTypeRef,
        ) -> LLVMValueRef;

        /// Looks up a named function on `M` (`LLVMGetNamedFunctionWithLength`).
        ///
        /// # Arguments
        ///
        /// * `M` - Target `LLVMModuleRef`.
        /// * `Name` - Symbol name bytes.
        /// * `Length` - Byte length of `Name`.
        pub fn LLVMGetNamedFunctionWithLength(
            M: LLVMModuleRef,
            Name: *const c_char,
            Length: usize,
        ) -> LLVMValueRef;

        /// Returns the first function in `M` (`LLVMGetFirstFunction`).
        ///
        /// # Arguments
        ///
        /// * `M` - Target `LLVMModuleRef`.
        pub fn LLVMGetFirstFunction(M: LLVMModuleRef) -> LLVMValueRef;

        /// Advances to the next function in a module (`LLVMGetNextFunction`).
        ///
        /// # Arguments
        ///
        /// * `Fn` - Current function `LLVMValueRef`.
        pub fn LLVMGetNextFunction(Fn: LLVMValueRef) -> LLVMValueRef;

        /// Returns the `i8` type in `C` (`LLVMInt8TypeInContext`).
        ///
        /// # Arguments
        ///
        /// * `C` - Owning `LLVMContextRef`.
        pub fn LLVMInt8TypeInContext(C: LLVMContextRef) -> LLVMTypeRef;

        /// Returns the `i32` type in `C` (`LLVMInt32TypeInContext`).
        ///
        /// # Arguments
        ///
        /// * `C` - Owning `LLVMContextRef`.
        pub fn LLVMInt32TypeInContext(C: LLVMContextRef) -> LLVMTypeRef;

        /// Constructs an LLVM function type (`LLVMFunctionType`).
        ///
        /// # Arguments
        ///
        /// * `ReturnType` - Return `LLVMTypeRef`.
        /// * `ParamTypes` - Mutable pointer to parameter types.
        /// * `ParamCount` - Number of parameters.
        /// * `IsVarArg` - Non-zero if variadic.
        pub fn LLVMFunctionType(
            ReturnType: LLVMTypeRef,
            ParamTypes: *mut LLVMTypeRef,
            ParamCount: c_uint,
            IsVarArg: LLVMBool,
        ) -> LLVMTypeRef;

        /// Borrows the name and byte length of `Val` (`LLVMGetValueName2`).
        ///
        /// # Arguments
        ///
        /// * `Val` - Target `LLVMValueRef`.
        /// * `Length` - Output slot receiving name byte length.
        pub fn LLVMGetValueName2(Val: LLVMValueRef, Length: *mut usize) -> *const c_char;

        /// Creates a constant integer `LLVMValueRef` (`LLVMConstInt`).
        ///
        /// # Arguments
        ///
        /// * `IntTy` - Integer `LLVMTypeRef`.
        /// * `N` - Unsigned 64-bit value.
        /// * `SignExtend` - Non-zero to sign-extend.
        pub fn LLVMConstInt(
            IntTy: LLVMTypeRef,
            N: c_ulonglong,
            SignExtend: LLVMBool,
        ) -> LLVMValueRef;

        /// Returns non-zero if global/function `Global` is an external declaration (`LLVMIsDeclaration`).
        ///
        /// # Arguments
        ///
        /// * `Global` - Global or function `LLVMValueRef`.
        pub fn LLVMIsDeclaration(Global: LLVMValueRef) -> LLVMBool;

        /// Sets the linkage of `Global` (`LLVMSetLinkage`).
        ///
        /// # Arguments
        ///
        /// * `Global` - Global or function `LLVMValueRef`.
        /// * `Linkage` - New [`LLVMLinkage`].
        pub fn LLVMSetLinkage(Global: LLVMValueRef, Linkage: LLVMLinkage);

        /// Queries the PE/COFF DLL storage class of `Global` (`LLVMGetDLLStorageClass`).
        ///
        /// # Arguments
        ///
        /// * `Global` - Global or function `LLVMValueRef`.
        pub fn LLVMGetDLLStorageClass(Global: LLVMValueRef) -> LLVMDLLStorageClass;

        /// Sets the PE/COFF DLL storage class of `Global` (`LLVMSetDLLStorageClass`).
        ///
        /// # Arguments
        ///
        /// * `Global` - Global or function `LLVMValueRef`.
        /// * `Class` - Desired [`LLVMDLLStorageClass`].
        pub fn LLVMSetDLLStorageClass(Global: LLVMValueRef, Class: LLVMDLLStorageClass);

        /// Returns non-zero when `Global` is marked `dso_local` (`coblang_llvm_is_dso_local`).
        ///
        /// # Arguments
        ///
        /// * `Global` - Global or function `LLVMValueRef`.
        pub fn coblang_llvm_is_dso_local(Global: LLVMValueRef) -> LLVMBool;

        /// Marks `Global` as `dso_local` (`1`) or non-`dso_local` (`0`) (`coblang_llvm_set_dso_local`).
        ///
        /// # Arguments
        ///
        /// * `Global` - Global or function `LLVMValueRef`.
        /// * `Local` - Non-zero to attach `dso_local`.
        pub fn coblang_llvm_set_dso_local(Global: LLVMValueRef, Local: LLVMBool);

        /// Queries the address-significance mode of `Global` (`LLVMGetUnnamedAddress`).
        ///
        /// # Arguments
        ///
        /// * `Global` - Global or function `LLVMValueRef`.
        pub fn LLVMGetUnnamedAddress(Global: LLVMValueRef) -> LLVMUnnamedAddr;

        /// Sets the address-significance mode of `Global` (`LLVMSetUnnamedAddress`).
        ///
        /// # Arguments
        ///
        /// * `Global` - Global or function `LLVMValueRef`.
        /// * `UnnamedAddr` - Desired [`LLVMUnnamedAddr`].
        pub fn LLVMSetUnnamedAddress(Global: LLVMValueRef, UnnamedAddr: LLVMUnnamedAddr);

        /// Returns non-zero if `GlobalVar` is an immutable `constant` global (`LLVMIsGlobalConstant`).
        ///
        /// # Arguments
        ///
        /// * `GlobalVar` - Global variable `LLVMValueRef`.
        pub fn LLVMIsGlobalConstant(GlobalVar: LLVMValueRef) -> LLVMBool;

        /// Marks `GlobalVar` as an immutable `constant` (`1`) or mutable `global` (`0`) (`LLVMSetGlobalConstant`).
        ///
        /// # Arguments
        ///
        /// * `GlobalVar` - Global variable `LLVMValueRef`.
        /// * `IsConstant` - Non-zero for read-only constant globals.
        pub fn LLVMSetGlobalConstant(GlobalVar: LLVMValueRef, IsConstant: LLVMBool);

        /// Attaches metadata `MD` under `Kind` on `Global` (`LLVMGlobalSetMetadata`).
        ///
        /// # Arguments
        ///
        /// * `Global` - Global `LLVMValueRef`.
        /// * `Kind` - Metadata kind ID.
        /// * `MD` - Metadata node.
        pub fn LLVMGlobalSetMetadata(Global: LLVMValueRef, Kind: c_uint, MD: LLVMMetadataRef);

        /// Adds a global variable to `M` (`LLVMAddGlobal`).
        ///
        /// # Arguments
        ///
        /// * `M` - Target `LLVMModuleRef`.
        /// * `Ty` - Global value `LLVMTypeRef`.
        /// * `Name` - NUL-terminated global symbol name.
        pub fn LLVMAddGlobal(
            M: LLVMModuleRef,
            Ty: LLVMTypeRef,
            Name: *const c_char,
        ) -> LLVMValueRef;

        /// Looks up a named global variable on `M` (`LLVMGetNamedGlobalWithLength`).
        ///
        /// # Arguments
        ///
        /// * `M` - Target `LLVMModuleRef`.
        /// * `Name` - Global name bytes.
        /// * `Length` - Byte length of `Name`.
        pub fn LLVMGetNamedGlobalWithLength(
            M: LLVMModuleRef,
            Name: *const c_char,
            Length: usize,
        ) -> LLVMValueRef;

        /// Returns the first global variable in `M` (`LLVMGetFirstGlobal`).
        ///
        /// # Arguments
        ///
        /// * `M` - Target `LLVMModuleRef`.
        pub fn LLVMGetFirstGlobal(M: LLVMModuleRef) -> LLVMValueRef;

        /// Advances to the next global variable in `M` (`LLVMGetNextGlobal`).
        ///
        /// # Arguments
        ///
        /// * `GlobalVar` - Current global `LLVMValueRef`.
        pub fn LLVMGetNextGlobal(GlobalVar: LLVMValueRef) -> LLVMValueRef;

        /// Sets the constant initializer of `GlobalVar` (`LLVMSetInitializer`).
        ///
        /// # Arguments
        ///
        /// * `GlobalVar` - Target global `LLVMValueRef`.
        /// * `ConstantVal` - Constant initializer `LLVMValueRef`.
        pub fn LLVMSetInitializer(GlobalVar: LLVMValueRef, ConstantVal: LLVMValueRef);

        /// Wraps an `LLVMValueRef` as `LLVMMetadataRef` (`LLVMValueAsMetadata`).
        ///
        /// # Arguments
        ///
        /// * `Val` - Source `LLVMValueRef`.
        pub fn LLVMValueAsMetadata(Val: LLVMValueRef) -> LLVMMetadataRef;

        /// Returns the entry basic block of `Fn` (`LLVMGetFirstBasicBlock`).
        ///
        /// # Arguments
        ///
        /// * `Fn` - Function `LLVMValueRef`.
        pub fn LLVMGetFirstBasicBlock(Fn: LLVMValueRef) -> LLVMBasicBlockRef;

        /// Advances to the next basic block in a function (`LLVMGetNextBasicBlock`).
        ///
        /// # Arguments
        ///
        /// * `BB` - Current `LLVMBasicBlockRef`.
        pub fn LLVMGetNextBasicBlock(BB: LLVMBasicBlockRef) -> LLVMBasicBlockRef;

        /// Appends a new basic block to `Fn` in `C` (`LLVMAppendBasicBlockInContext`).
        ///
        /// # Arguments
        ///
        /// * `C` - Owning `LLVMContextRef`.
        /// * `Fn` - Parent function `LLVMValueRef`.
        /// * `Name` - NUL-terminated block label.
        pub fn LLVMAppendBasicBlockInContext(
            C: LLVMContextRef,
            Fn: LLVMValueRef,
            Name: *const c_char,
        ) -> LLVMBasicBlockRef;

        /// Returns the first instruction in `BB` (`LLVMGetFirstInstruction`).
        ///
        /// # Arguments
        ///
        /// * `BB` - Target `LLVMBasicBlockRef`.
        pub fn LLVMGetFirstInstruction(BB: LLVMBasicBlockRef) -> LLVMValueRef;

        /// Advances to the next instruction in a basic block (`LLVMGetNextInstruction`).
        ///
        /// # Arguments
        ///
        /// * `Inst` - Current instruction `LLVMValueRef`.
        pub fn LLVMGetNextInstruction(Inst: LLVMValueRef) -> LLVMValueRef;

        /// Dynamic cast returning `Val` if it is an `llvm::CallInst`, or null otherwise (`LLVMIsACallInst`).
        ///
        /// # Arguments
        ///
        /// * `Val` - Candidate `LLVMValueRef`.
        pub fn LLVMIsACallInst(Val: LLVMValueRef) -> LLVMValueRef;

        /// Dynamic cast returning `Val` if it is an `llvm::ReturnInst`, or null otherwise (`LLVMIsAReturnInst`).
        ///
        /// # Arguments
        ///
        /// * `Val` - Candidate `LLVMValueRef`.
        pub fn LLVMIsAReturnInst(Val: LLVMValueRef) -> LLVMValueRef;

        /// Returns the number of `User` operands on `Val` (`LLVMGetNumOperands`).
        ///
        /// # Arguments
        ///
        /// * `Val` - `llvm::User` `LLVMValueRef`.
        pub fn LLVMGetNumOperands(Val: LLVMValueRef) -> c_int;

        /// Returns operand `Index` of `Val` (`LLVMGetOperand`).
        ///
        /// # Arguments
        ///
        /// * `Val` - `llvm::User` `LLVMValueRef`.
        /// * `Index` - Zero-based operand index.
        pub fn LLVMGetOperand(Val: LLVMValueRef, Index: c_uint) -> LLVMValueRef;

        /// Returns the number of call argument operands on `Instr` (`LLVMGetNumArgOperands`).
        ///
        /// # Arguments
        ///
        /// * `Instr` - `CallBase` instruction `LLVMValueRef`.
        pub fn LLVMGetNumArgOperands(Instr: LLVMValueRef) -> c_uint;

        /// Queries whether `CallInst` carries the LLVM `tail` call flag (`LLVMIsTailCall`).
        ///
        /// # Arguments
        ///
        /// * `CallInst` - `llvm::CallInst` `LLVMValueRef`.
        pub fn LLVMIsTailCall(CallInst: LLVMValueRef) -> LLVMBool;

        /// Marks or clears the LLVM `tail` call flag on `CallInst` (`LLVMSetTailCall`).
        ///
        /// # Arguments
        ///
        /// * `CallInst` - `llvm::CallInst` `LLVMValueRef`.
        /// * `IsTailCall` - Non-zero (`1`) to mark as a `tail` call (`return_call` on WASM `+tail-call`).
        pub fn LLVMSetTailCall(CallInst: LLVMValueRef, IsTailCall: LLVMBool);

        /// Copies `InputData` into a new `LLVMMemoryBufferRef` (`LLVMCreateMemoryBufferWithMemoryRangeCopy`).
        ///
        /// # Arguments
        ///
        /// * `InputData` - Source byte pointer.
        /// * `InputDataLength` - Number of bytes to copy.
        /// * `BufferName` - NUL-terminated buffer label.
        pub fn LLVMCreateMemoryBufferWithMemoryRangeCopy(
            InputData: *const c_char,
            InputDataLength: usize,
            BufferName: *const c_char,
        ) -> LLVMMemoryBufferRef;

        /// Returns the start pointer of `MemBuf` (`LLVMGetBufferStart`).
        ///
        /// # Arguments
        ///
        /// * `MemBuf` - Target `LLVMMemoryBufferRef`.
        pub fn LLVMGetBufferStart(MemBuf: LLVMMemoryBufferRef) -> *const c_char;

        /// Returns the byte length of `MemBuf` (`LLVMGetBufferSize`).
        ///
        /// # Arguments
        ///
        /// * `MemBuf` - Target `LLVMMemoryBufferRef`.
        pub fn LLVMGetBufferSize(MemBuf: LLVMMemoryBufferRef) -> usize;

        /// Destroys an owned `LLVMMemoryBufferRef` (`LLVMDisposeMemoryBuffer`).
        ///
        /// # Arguments
        ///
        /// * `MemBuf` - Owned `LLVMMemoryBufferRef`.
        pub fn LLVMDisposeMemoryBuffer(MemBuf: LLVMMemoryBufferRef);
    }
}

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
pub mod debuginfo {
    use std::ffi::{c_char, c_int, c_uint};

    use super::LLVMBool;
    use super::prelude::{
        LLVMContextRef, LLVMDIBuilderRef, LLVMDbgRecordRef, LLVMMetadataRef, LLVMModuleRef,
        LLVMValueRef,
    };

    /// Bitflags passed to `LLVMDIBuilder*` routines (`LLVMDIFlags`).
    pub type LLVMDIFlags = c_int;
    /// Zero `LLVMDIFlags` constant.
    pub const LLVMDIFlagZero: LLVMDIFlags = 0;
    /// `DIFlagPrototyped` (`1 << 8`) constant.
    pub const LLVMDIFlagPrototyped: LLVMDIFlags = 1 << 8;

    /// DWARF base-type encoding code (`LLVMDWARFTypeEncoding`).
    pub type LLVMDWARFTypeEncoding = c_uint;

    /// DWARF emission verbosity level (`LLVMDWARFEmissionKind`).
    #[repr(C)]
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum LLVMDWARFEmissionKind {
        /// Disabled debug emission.
        LLVMDWARFEmissionKindNone = 0,
        /// Full DWARF debug info (`-g`).
        LLVMDWARFEmissionKindFull = 1,
        /// Line-tables-only debug info (`-gline-tables-only`).
        LLVMDWARFEmissionKindLineTablesOnly = 2,
    }

    /// DWARF source language tags (`LLVMDWARFSourceLanguage`, identical across LLVM 20 and LLVM 23).
    #[repr(C)]
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum LLVMDWARFSourceLanguage {
        /// C89.
        LLVMDWARFSourceLanguageC89 = 0,
        /// C.
        LLVMDWARFSourceLanguageC = 1,
        /// Ada83.
        LLVMDWARFSourceLanguageAda83 = 2,
        /// C++.
        LLVMDWARFSourceLanguageC_plus_plus = 3,
        /// Cobol74 (`DW_LANG_Cobol74`).
        LLVMDWARFSourceLanguageCobol74 = 4,
        /// Cobol85 (`DW_LANG_Cobol85`).
        LLVMDWARFSourceLanguageCobol85 = 5,
    }

    #[expect(
        unsafe_code,
        reason = "Audited `extern 'C'` declarations for `<llvm-c/DebugInfo.h>`."
    )]
    // SAFETY: All declarations match `<llvm-c/DebugInfo.h>` identically across LLVM 20 and LLVM 23.
    unsafe extern "C" {
        /// Returns the current LLVM debug metadata format version (`LLVMDebugMetadataVersion`).
        pub fn LLVMDebugMetadataVersion() -> c_uint;

        /// Queries the debug metadata version recorded on `Module` (`LLVMGetModuleDebugMetadataVersion`).
        ///
        /// # Arguments
        ///
        /// * `Module` - Target `LLVMModuleRef`.
        pub fn LLVMGetModuleDebugMetadataVersion(Module: LLVMModuleRef) -> c_uint;

        /// Creates an `LLVMDIBuilderRef` attached to `M` (`LLVMCreateDIBuilder`).
        ///
        /// # Arguments
        ///
        /// * `M` - Target `LLVMModuleRef`.
        pub fn LLVMCreateDIBuilder(M: LLVMModuleRef) -> LLVMDIBuilderRef;

        /// Destroys an owned `LLVMDIBuilderRef` (`LLVMDisposeDIBuilder`).
        ///
        /// # Arguments
        ///
        /// * `Builder` - Owned `LLVMDIBuilderRef`.
        pub fn LLVMDisposeDIBuilder(Builder: LLVMDIBuilderRef);

        /// Finalizes all deferred debug metadata on `Builder` (`LLVMDIBuilderFinalize`).
        ///
        /// # Arguments
        ///
        /// * `Builder` - Active `LLVMDIBuilderRef`.
        pub fn LLVMDIBuilderFinalize(Builder: LLVMDIBuilderRef);

        /// Finalizes a single `DISubprogram` node (`LLVMDIBuilderFinalizeSubprogram`).
        ///
        /// # Arguments
        ///
        /// * `Builder` - Active `LLVMDIBuilderRef`.
        /// * `Subprogram` - `DISubprogram` metadata handle.
        pub fn LLVMDIBuilderFinalizeSubprogram(
            Builder: LLVMDIBuilderRef,
            Subprogram: LLVMMetadataRef,
        );

        /// Creates a `DICompileUnit` metadata root (`LLVMDIBuilderCreateCompileUnit`).
        ///
        /// # Arguments
        ///
        /// * `Builder` - Active `LLVMDIBuilderRef`.
        /// * `Lang` - Source language tag (`LLVMDWARFSourceLanguageCobol85`).
        /// * `FileRef` - Primary `DIFile` handle.
        /// * `Producer` - Producer banner bytes.
        /// * `ProducerLen` - Producer byte length.
        /// * `isOptimized` - Non-zero when optimized (`-O1`..`-O3`).
        /// * `Flags` - Compiler flag bytes.
        /// * `FlagsLen` - Compiler flag byte length.
        /// * `RuntimeVer` - Objective-C/runtime version (`0`).
        /// * `SplitName` - Split DWARF filename bytes.
        /// * `SplitNameLen` - Split DWARF filename length.
        /// * `Kind` - Emission verbosity kind.
        /// * `DWOId` - Split DWARF DWO ID (`0`).
        /// * `SplitDebugInlining` - Non-zero to emit split debug inlining.
        /// * `DebugInfoForProfiling` - Non-zero to emit extra profiling info.
        /// * `SysRoot` - Sysroot path bytes.
        /// * `SysRootLen` - Sysroot byte length.
        /// * `SDK` - SDK name bytes.
        /// * `SDKLen` - SDK byte length.
        pub fn LLVMDIBuilderCreateCompileUnit(
            Builder: LLVMDIBuilderRef,
            Lang: LLVMDWARFSourceLanguage,
            FileRef: LLVMMetadataRef,
            Producer: *const c_char,
            ProducerLen: usize,
            isOptimized: LLVMBool,
            Flags: *const c_char,
            FlagsLen: usize,
            RuntimeVer: c_uint,
            SplitName: *const c_char,
            SplitNameLen: usize,
            Kind: LLVMDWARFEmissionKind,
            DWOId: c_uint,
            SplitDebugInlining: LLVMBool,
            DebugInfoForProfiling: LLVMBool,
            SysRoot: *const c_char,
            SysRootLen: usize,
            SDK: *const c_char,
            SDKLen: usize,
        ) -> LLVMMetadataRef;

        /// Creates a `DIFile` metadata node (`LLVMDIBuilderCreateFile`).
        ///
        /// # Arguments
        ///
        /// * `Builder` - Active `LLVMDIBuilderRef`.
        /// * `Filename` - Basename bytes.
        /// * `FilenameLen` - Basename byte length.
        /// * `Directory` - Directory path bytes.
        /// * `DirectoryLen` - Directory byte length.
        pub fn LLVMDIBuilderCreateFile(
            Builder: LLVMDIBuilderRef,
            Filename: *const c_char,
            FilenameLen: usize,
            Directory: *const c_char,
            DirectoryLen: usize,
        ) -> LLVMMetadataRef;

        /// Creates a `DISubprogram` definition (`LLVMDIBuilderCreateFunction`).
        ///
        /// # Arguments
        ///
        /// * `Builder` - Active `LLVMDIBuilderRef`.
        /// * `Scope` - Enclosing lexical/file scope.
        /// * `Name` - Source-level name bytes.
        /// * `NameLen` - Source-level name length.
        /// * `LinkageName` - Mangled linkage symbol bytes.
        /// * `LinkageNameLen` - Mangled linkage symbol length.
        /// * `File` - Defining `DIFile`.
        /// * `LineNo` - One-based declaration line.
        /// * `Ty` - `DISubroutineType` metadata handle.
        /// * `IsLocalToUnit` - Non-zero when internal to translation unit.
        /// * `IsDefinition` - Non-zero when defining body exists.
        /// * `ScopeLine` - Opening scope line number.
        /// * `Flags` - `LLVMDIFlags` bitmask.
        /// * `IsOptimized` - Non-zero when optimized.
        pub fn LLVMDIBuilderCreateFunction(
            Builder: LLVMDIBuilderRef,
            Scope: LLVMMetadataRef,
            Name: *const c_char,
            NameLen: usize,
            LinkageName: *const c_char,
            LinkageNameLen: usize,
            File: LLVMMetadataRef,
            LineNo: c_uint,
            Ty: LLVMMetadataRef,
            IsLocalToUnit: LLVMBool,
            IsDefinition: LLVMBool,
            ScopeLine: c_uint,
            Flags: LLVMDIFlags,
            IsOptimized: LLVMBool,
        ) -> LLVMMetadataRef;

        /// Creates a `DILocation` node (`LLVMDIBuilderCreateDebugLocation`).
        ///
        /// # Arguments
        ///
        /// * `Ctx` - Owning `LLVMContextRef`.
        /// * `Line` - One-based line number.
        /// * `Column` - One-based column number.
        /// * `Scope` - Enclosing `DISubprogram` or lexical block.
        /// * `InlinedAt` - Optional inlined-at location (or null).
        pub fn LLVMDIBuilderCreateDebugLocation(
            Ctx: LLVMContextRef,
            Line: c_uint,
            Column: c_uint,
            Scope: LLVMMetadataRef,
            InlinedAt: LLVMMetadataRef,
        ) -> LLVMMetadataRef;

        /// Creates a `DISubroutineType` (`LLVMDIBuilderCreateSubroutineType`).
        ///
        /// # Arguments
        ///
        /// * `Builder` - Active `LLVMDIBuilderRef`.
        /// * `File` - Defining `DIFile` (or null).
        /// * `ParameterTypes` - Pointer to return + parameter `DIType` array.
        /// * `NumParameterTypes` - Length of `ParameterTypes`.
        /// * `Flags` - `LLVMDIFlags` bitmask.
        pub fn LLVMDIBuilderCreateSubroutineType(
            Builder: LLVMDIBuilderRef,
            File: LLVMMetadataRef,
            ParameterTypes: *mut LLVMMetadataRef,
            NumParameterTypes: c_uint,
            Flags: LLVMDIFlags,
        ) -> LLVMMetadataRef;

        /// Creates a `DIBasicType` (`LLVMDIBuilderCreateBasicType`).
        ///
        /// # Arguments
        ///
        /// * `Builder` - Active `LLVMDIBuilderRef`.
        /// * `Name` - Type name bytes.
        /// * `NameLen` - Type name length.
        /// * `SizeInBits` - Bit width.
        /// * `Encoding` - DWARF `DW_ATE_*` encoding.
        /// * `Flags` - `LLVMDIFlags` bitmask.
        pub fn LLVMDIBuilderCreateBasicType(
            Builder: LLVMDIBuilderRef,
            Name: *const c_char,
            NameLen: usize,
            SizeInBits: u64,
            Encoding: LLVMDWARFTypeEncoding,
            Flags: LLVMDIFlags,
        ) -> LLVMMetadataRef;

        /// Creates a `DICompositeType` array (`LLVMDIBuilderCreateArrayType`).
        ///
        /// # Arguments
        ///
        /// * `Builder` - Active `LLVMDIBuilderRef`.
        /// * `Size` - Total size in bits.
        /// * `AlignInBits` - Alignment in bits.
        /// * `Ty` - Element `DIType`.
        /// * `Subscripts` - Pointer to `DISubrange` array.
        /// * `NumSubscripts` - Number of `DISubrange` dimensions.
        pub fn LLVMDIBuilderCreateArrayType(
            Builder: LLVMDIBuilderRef,
            Size: u64,
            AlignInBits: u32,
            Ty: LLVMMetadataRef,
            Subscripts: *mut LLVMMetadataRef,
            NumSubscripts: c_uint,
        ) -> LLVMMetadataRef;

        /// Creates or interns a `DISubrange` (`LLVMDIBuilderGetOrCreateSubrange`).
        ///
        /// # Arguments
        ///
        /// * `Builder` - Active `LLVMDIBuilderRef`.
        /// * `LowerBound` - Inclusive lower index.
        /// * `Count` - Element count.
        pub fn LLVMDIBuilderGetOrCreateSubrange(
            Builder: LLVMDIBuilderRef,
            LowerBound: i64,
            Count: i64,
        ) -> LLVMMetadataRef;

        /// Creates a `DICompositeType` structure (`DW_TAG_structure_type`, `LLVMDIBuilderCreateStructType`).
        ///
        /// # Arguments
        ///
        /// * `Builder` - Active `LLVMDIBuilderRef`.
        /// * `Scope` - Enclosing lexical or file scope.
        /// * `Name` - Structure tag name bytes.
        /// * `NameLen` - Structure tag name length.
        /// * `File` - Declaring `DIFile`.
        /// * `LineNumber` - One-based declaration line.
        /// * `SizeInBits` - Total structure size in bits.
        /// * `AlignInBits` - Structure alignment in bits.
        /// * `Flags` - `LLVMDIFlags` bitmask.
        /// * `DerivedFrom` - Optional base type (or null).
        /// * `Elements` - Pointer to member `DIDerivedType` array.
        /// * `NumElements` - Number of member elements.
        /// * `RunTimeLang` - Optional runtime language code (`0` default).
        /// * `VTableHolder` - Optional vtable holder (or null).
        /// * `UniqueId` - Optional ODR unique identifier bytes (or null).
        /// * `UniqueIdLen` - Length of `UniqueId` (`0` when null).
        pub fn LLVMDIBuilderCreateStructType(
            Builder: LLVMDIBuilderRef,
            Scope: LLVMMetadataRef,
            Name: *const c_char,
            NameLen: usize,
            File: LLVMMetadataRef,
            LineNumber: c_uint,
            SizeInBits: u64,
            AlignInBits: u32,
            Flags: LLVMDIFlags,
            DerivedFrom: LLVMMetadataRef,
            Elements: *mut LLVMMetadataRef,
            NumElements: c_uint,
            RunTimeLang: c_uint,
            VTableHolder: LLVMMetadataRef,
            UniqueId: *const c_char,
            UniqueIdLen: usize,
        ) -> LLVMMetadataRef;

        /// Creates a `DICompositeType` union (`DW_TAG_union_type`, `LLVMDIBuilderCreateUnionType`).
        ///
        /// # Arguments
        ///
        /// * `Builder` - Active `LLVMDIBuilderRef`.
        /// * `Scope` - Enclosing lexical or file scope.
        /// * `Name` - Union tag name bytes.
        /// * `NameLen` - Union tag name length.
        /// * `File` - Declaring `DIFile`.
        /// * `LineNumber` - One-based declaration line.
        /// * `SizeInBits` - Total union size in bits.
        /// * `AlignInBits` - Union alignment in bits.
        /// * `Flags` - `LLVMDIFlags` bitmask.
        /// * `Elements` - Pointer to union member `DIDerivedType` array.
        /// * `NumElements` - Number of union member elements.
        /// * `RunTimeLang` - Optional runtime language code (`0` default).
        /// * `UniqueId` - Optional ODR unique identifier bytes (or null).
        /// * `UniqueIdLen` - Length of `UniqueId` (`0` when null).
        pub fn LLVMDIBuilderCreateUnionType(
            Builder: LLVMDIBuilderRef,
            Scope: LLVMMetadataRef,
            Name: *const c_char,
            NameLen: usize,
            File: LLVMMetadataRef,
            LineNumber: c_uint,
            SizeInBits: u64,
            AlignInBits: u32,
            Flags: LLVMDIFlags,
            Elements: *mut LLVMMetadataRef,
            NumElements: c_uint,
            RunTimeLang: c_uint,
            UniqueId: *const c_char,
            UniqueIdLen: usize,
        ) -> LLVMMetadataRef;

        /// Creates a `DIDerivedType` struct/union field (`DW_TAG_member`, `LLVMDIBuilderCreateMemberType`).
        ///
        /// # Arguments
        ///
        /// * `Builder` - Active `LLVMDIBuilderRef`.
        /// * `Scope` - Enclosing struct/union scope.
        /// * `Name` - Member field name bytes.
        /// * `NameLen` - Member field name length.
        /// * `File` - Declaring `DIFile`.
        /// * `LineNo` - One-based declaration line.
        /// * `SizeInBits` - Member bit width.
        /// * `AlignInBits` - Member bit alignment.
        /// * `OffsetInBits` - Member bit offset from parent start (`0` for union members).
        /// * `Flags` - `LLVMDIFlags` bitmask.
        /// * `Ty` - Member `DIType`.
        pub fn LLVMDIBuilderCreateMemberType(
            Builder: LLVMDIBuilderRef,
            Scope: LLVMMetadataRef,
            Name: *const c_char,
            NameLen: usize,
            File: LLVMMetadataRef,
            LineNo: c_uint,
            SizeInBits: u64,
            AlignInBits: u32,
            OffsetInBits: u64,
            Flags: LLVMDIFlags,
            Ty: LLVMMetadataRef,
        ) -> LLVMMetadataRef;

        /// Creates a `DIDerivedType` typedef (`DW_TAG_typedef`, `LLVMDIBuilderCreateTypedef`).
        ///
        /// # Arguments
        ///
        /// * `Builder` - Active `LLVMDIBuilderRef`.
        /// * `Type` - Underlying aliased `DIType`.
        /// * `Name` - Typedef name bytes (e.g. `"__cobol_comp3_s13v2"`).
        /// * `NameLen` - Typedef name length.
        /// * `File` - Declaring `DIFile`.
        /// * `LineNo` - One-based declaration line.
        /// * `Scope` - Enclosing scope.
        /// * `AlignInBits` - Alignment in bits (`0` inherits underlying alignment).
        pub fn LLVMDIBuilderCreateTypedef(
            Builder: LLVMDIBuilderRef,
            Type: LLVMMetadataRef,
            Name: *const c_char,
            NameLen: usize,
            File: LLVMMetadataRef,
            LineNo: c_uint,
            Scope: LLVMMetadataRef,
            AlignInBits: u32,
        ) -> LLVMMetadataRef;

        /// Creates a `DIExpression` from DWARF opcodes (`LLVMDIBuilderCreateExpression`).
        ///
        /// # Arguments
        ///
        /// * `Builder` - Active `LLVMDIBuilderRef`.
        /// * `Addr` - Pointer to DWARF expression opcodes.
        /// * `Length` - Number of `u64` opcode words.
        pub fn LLVMDIBuilderCreateExpression(
            Builder: LLVMDIBuilderRef,
            Addr: *mut u64,
            Length: usize,
        ) -> LLVMMetadataRef;

        /// Creates a `DIGlobalVariableExpression` (`LLVMDIBuilderCreateGlobalVariableExpression`).
        ///
        /// # Arguments
        ///
        /// * `Builder` - Active `LLVMDIBuilderRef`.
        /// * `Scope` - Enclosing scope.
        /// * `Name` - Variable name bytes.
        /// * `NameLen` - Variable name length.
        /// * `Linkage` - Linkage symbol bytes.
        /// * `LinkLen` - Linkage symbol length.
        /// * `File` - Declaring `DIFile`.
        /// * `LineNo` - One-based declaration line.
        /// * `Ty` - Variable `DIType`.
        /// * `LocalToUnit` - Non-zero if internal.
        /// * `Expr` - `DIExpression` offset/addressing node.
        /// * `Decl` - Optional static member declaration (or null).
        /// * `AlignInBits` - Alignment in bits.
        pub fn LLVMDIBuilderCreateGlobalVariableExpression(
            Builder: LLVMDIBuilderRef,
            Scope: LLVMMetadataRef,
            Name: *const c_char,
            NameLen: usize,
            Linkage: *const c_char,
            LinkLen: usize,
            File: LLVMMetadataRef,
            LineNo: c_uint,
            Ty: LLVMMetadataRef,
            LocalToUnit: LLVMBool,
            Expr: LLVMMetadataRef,
            Decl: LLVMMetadataRef,
            AlignInBits: u32,
        ) -> LLVMMetadataRef;

        /// Creates a local `DILocalVariable` (`LLVMDIBuilderCreateAutoVariable`).
        ///
        /// # Arguments
        ///
        /// * `Builder` - Active `LLVMDIBuilderRef`.
        /// * `Scope` - Enclosing `DISubprogram` or lexical block.
        /// * `Name` - Variable name bytes.
        /// * `NameLen` - Variable name length.
        /// * `File` - Declaring `DIFile`.
        /// * `LineNo` - One-based declaration line.
        /// * `Ty` - Variable `DIType`.
        /// * `AlwaysPreserve` - Non-zero to preserve across optimizations.
        /// * `Flags` - `LLVMDIFlags` bitmask.
        /// * `AlignInBits` - Alignment in bits.
        pub fn LLVMDIBuilderCreateAutoVariable(
            Builder: LLVMDIBuilderRef,
            Scope: LLVMMetadataRef,
            Name: *const c_char,
            NameLen: usize,
            File: LLVMMetadataRef,
            LineNo: c_uint,
            Ty: LLVMMetadataRef,
            AlwaysPreserve: LLVMBool,
            Flags: LLVMDIFlags,
            AlignInBits: u32,
        ) -> LLVMMetadataRef;

        /// Inserts a debug value record immediately before `InsertBefore` (`LLVMDIBuilderInsertDbgValueRecordBefore`).
        ///
        /// # Arguments
        ///
        /// * `Builder` - Active `LLVMDIBuilderRef`.
        /// * `Val` - SSA `LLVMValueRef` holding the variable value/address.
        /// * `VarInfo` - `DILocalVariable` metadata handle.
        /// * `Expr` - `DIExpression` metadata handle.
        /// * `DebugLoc` - `DILocation` metadata handle.
        /// * `InsertBefore` - Anchor instruction `LLVMValueRef`.
        pub fn LLVMDIBuilderInsertDbgValueRecordBefore(
            Builder: LLVMDIBuilderRef,
            Val: LLVMValueRef,
            VarInfo: LLVMMetadataRef,
            Expr: LLVMMetadataRef,
            DebugLoc: LLVMMetadataRef,
            InsertBefore: LLVMValueRef,
        ) -> LLVMDbgRecordRef;

        /// Queries the attached `DISubprogram` of `Func` (`LLVMGetSubprogram`).
        ///
        /// # Arguments
        ///
        /// * `Func` - Function `LLVMValueRef`.
        pub fn LLVMGetSubprogram(Func: LLVMValueRef) -> LLVMMetadataRef;

        /// Attaches `SP` as the `DISubprogram` of `Func` (`LLVMSetSubprogram`).
        ///
        /// # Arguments
        ///
        /// * `Func` - Function `LLVMValueRef`.
        /// * `SP` - `DISubprogram` metadata handle.
        pub fn LLVMSetSubprogram(Func: LLVMValueRef, SP: LLVMMetadataRef);

        /// Queries the `DILocation` attached to `Inst` (`LLVMInstructionGetDebugLoc`).
        ///
        /// # Arguments
        ///
        /// * `Inst` - Instruction `LLVMValueRef`.
        pub fn LLVMInstructionGetDebugLoc(Inst: LLVMValueRef) -> LLVMMetadataRef;

        /// Sets `Loc` as the `DILocation` of `Inst` (`LLVMInstructionSetDebugLoc`).
        ///
        /// # Arguments
        ///
        /// * `Inst` - Instruction `LLVMValueRef`.
        /// * `Loc` - `DILocation` metadata handle.
        pub fn LLVMInstructionSetDebugLoc(Inst: LLVMValueRef, Loc: LLVMMetadataRef);
    }
}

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
