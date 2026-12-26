//! Submodule `debuginfo` of `llvm_c`.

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
    pub fn LLVMDIBuilderFinalizeSubprogram(Builder: LLVMDIBuilderRef, Subprogram: LLVMMetadataRef);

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
