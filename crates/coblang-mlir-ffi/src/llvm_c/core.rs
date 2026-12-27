//! Submodule `core` of `llvm_c`.

use std::ffi::{c_char, c_int, c_uint, c_ulonglong};

use super::prelude::{
    LLVMAttributeRef, LLVMBasicBlockRef, LLVMContextRef, LLVMDiagnosticHandler,
    LLVMDiagnosticInfoRef, LLVMMemoryBufferRef, LLVMMetadataRef, LLVMModuleRef, LLVMTypeRef,
    LLVMValueRef,
};
use super::{LLVMBool, LLVMDLLStorageClass, LLVMLinkage, LLVMModuleFlagBehavior, LLVMUnnamedAddr};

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
    pub fn LLVMGetMDKindIDInContext(C: LLVMContextRef, Name: *const c_char, SLen: c_uint)
    -> c_uint;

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
    pub fn LLVMCreateEnumAttribute(C: LLVMContextRef, KindID: c_uint, Val: u64)
    -> LLVMAttributeRef;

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
    pub fn LLVMConstInt(IntTy: LLVMTypeRef, N: c_ulonglong, SignExtend: LLVMBool) -> LLVMValueRef;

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
    pub fn LLVMAddGlobal(M: LLVMModuleRef, Ty: LLVMTypeRef, Name: *const c_char) -> LLVMValueRef;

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
