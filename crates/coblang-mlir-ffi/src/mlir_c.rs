//! Audited `#[repr(C)]` MLIR 20 & MLIR 23 C-API types and `extern 'C'` declarations.

#![expect(
    non_snake_case,
    reason = "Verbatim MLIR-C C-ABI function and field identifiers."
)]

use core::ffi::{c_char, c_int, c_uint, c_void};

/// Opaque LLVM context type paired with `mlirTranslateModuleToLLVMIR`.
#[repr(C)]
#[derive(Debug)]
pub struct LLVMOpaqueContext {
    /// Zero-sized private field preventing value construction outside FFI.
    _private: [u8; 0],
}

/// Opaque LLVM module type returned by `mlirTranslateModuleToLLVMIR`.
#[repr(C)]
#[derive(Debug)]
pub struct LLVMOpaqueModule {
    /// Zero-sized private field preventing value construction outside FFI.
    _private: [u8; 0],
}

/// Raw MLIR context handle (`MlirContext`).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct MlirContext {
    /// Underlying C++ `mlir::MLIRContext*`.
    pub ptr: *mut c_void,
}

/// Raw MLIR dialect registry handle (`MlirDialectRegistry`).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct MlirDialectRegistry {
    /// Underlying C++ `mlir::DialectRegistry*`.
    pub ptr: *mut c_void,
}

/// Raw MLIR location handle (`MlirLocation`).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct MlirLocation {
    /// Underlying C++ `mlir::LocationAttr` opaque pointer.
    pub ptr: *const c_void,
}

/// Raw MLIR module handle (`MlirModule`).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct MlirModule {
    /// Underlying C++ `mlir::ModuleOp` opaque pointer.
    pub ptr: *const c_void,
}

/// Raw MLIR operation handle (`MlirOperation`).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct MlirOperation {
    /// Underlying C++ `mlir::Operation*`.
    pub ptr: *mut c_void,
}

/// Raw MLIR region handle (`MlirRegion`).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct MlirRegion {
    /// Underlying C++ `mlir::Region*`.
    pub ptr: *mut c_void,
}

/// Raw MLIR basic block handle (`MlirBlock`).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct MlirBlock {
    /// Underlying C++ `mlir::Block*`.
    pub ptr: *mut c_void,
}

/// Raw MLIR SSA value handle (`MlirValue`).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct MlirValue {
    /// Underlying C++ `mlir::Value` opaque pointer.
    pub ptr: *const c_void,
}

/// Raw MLIR interned identifier handle (`MlirIdentifier`).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct MlirIdentifier {
    /// Underlying C++ `mlir::StringAttr` opaque pointer.
    pub ptr: *const c_void,
}

/// Raw MLIR type handle (`MlirType`).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct MlirType {
    /// Underlying C++ `mlir::Type` opaque pointer.
    pub ptr: *const c_void,
}

/// Raw MLIR attribute handle (`MlirAttribute`).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct MlirAttribute {
    /// Underlying C++ `mlir::Attribute` opaque pointer.
    pub ptr: *const c_void,
}

/// Raw MLIR pass manager handle (`MlirPassManager`).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct MlirPassManager {
    /// Underlying C++ `mlir::PassManager*`.
    pub ptr: *mut c_void,
}

/// Raw MLIR nested operation pass manager handle (`MlirOpPassManager`).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct MlirOpPassManager {
    /// Underlying C++ `mlir::OpPassManager*`.
    pub ptr: *mut c_void,
}

/// Raw MLIR pass handle (`MlirPass`).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct MlirPass {
    /// Underlying C++ `mlir::Pass*`.
    pub ptr: *mut c_void,
}

/// Borrowed byte-slice descriptor passed across the MLIR C API (`MlirStringRef`).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct MlirStringRef {
    /// Pointer to the first byte (need not be NUL-terminated).
    pub data: *const c_char,
    /// Number of bytes in the string slice.
    pub length: usize,
}

impl MlirStringRef {
    /// Creates an [`MlirStringRef`] borrowing `text`.
    ///
    /// # Arguments
    ///
    /// * `text` - Rust UTF-8 string slice whose lifetime outlives the FFI call.
    #[must_use]
    pub const fn from_str(text: &str) -> Self {
        Self {
            data: text.as_ptr().cast::<c_char>(),
            length: text.len(),
        }
    }
}

/// Boolean status wrapper returned by fallible MLIR C-API routines (`MlirLogicalResult`).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct MlirLogicalResult {
    /// Non-zero on success, zero on failure.
    pub value: i8,
}

impl MlirLogicalResult {
    /// Returns `true` when `self.value != 0`.
    #[must_use]
    pub const fn is_success(self) -> bool {
        self.value != 0
    }
}

/// Key/value pair passed when constructing an MLIR operation (`MlirNamedAttribute`).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct MlirNamedAttribute {
    /// Attribute identifier key.
    pub name: MlirIdentifier,
    /// Attribute payload value.
    pub attribute: MlirAttribute,
}

/// Mutable descriptor consumed by `mlirOperationCreate` (`MlirOperationState`).
#[repr(C)]
#[derive(Debug)]
pub struct MlirOperationState {
    /// Full dialect-prefixed operation name.
    pub name: MlirStringRef,
    /// Source location attached to the operation.
    pub location: MlirLocation,
    /// Number of result types.
    pub nResults: isize,
    /// Owned C buffer of result types.
    pub results: *mut MlirType,
    /// Number of SSA operands.
    pub nOperands: isize,
    /// Owned C buffer of operands.
    pub operands: *mut MlirValue,
    /// Number of attached regions.
    pub nRegions: isize,
    /// Owned C buffer of regions.
    pub regions: *mut MlirRegion,
    /// Number of successor blocks.
    pub nSuccessors: isize,
    /// Owned C buffer of successor blocks.
    pub successors: *mut MlirBlock,
    /// Number of named attributes.
    pub nAttributes: isize,
    /// Owned C buffer of named attributes.
    pub attributes: *mut MlirNamedAttribute,
    /// Whether `InferTypeOpInterface` should infer result types.
    pub enableResultTypeInference: bool,
}

/// Callback signature invoked by `mlir*Print` functions (`MlirStringCallback`).
pub type MlirStringCallback = Option<unsafe extern "C" fn(MlirStringRef, *mut c_void)>;

#[expect(
    unsafe_code,
    reason = "Audited `extern 'C'` FFI declarations for MLIR 20/23 C API and `llvm_mlir_shim.c`."
)]
// SAFETY: All declarations below match the stable `<mlir-c/*.h>` C ABI across MLIR 20 and MLIR 23
// as well as the audited `csrc/llvm_mlir_shim.c` pass-constructor shims.
unsafe extern "C" {
    /// Returns the compiled LLVM/MLIR major version (`20` or `23`) from `llvm_mlir_shim.c`.
    pub fn coblang_llvm_compiled_major_version() -> c_uint;

    /// Creates a new MLIR context (`mlirContextCreate`).
    pub fn mlirContextCreate() -> MlirContext;

    /// Destroys an owned MLIR context (`mlirContextDestroy`).
    ///
    /// # Arguments
    ///
    /// * `context` - Owned `MlirContext` to destroy.
    pub fn mlirContextDestroy(context: MlirContext);

    /// Configures whether unregistered dialects are permitted (`mlirContextSetAllowUnregisteredDialects`).
    ///
    /// # Arguments
    ///
    /// * `context` - Target `MlirContext`.
    /// * `allow` - Whether unregistered dialect operations are allowed.
    pub fn mlirContextSetAllowUnregisteredDialects(context: MlirContext, allow: bool);

    /// Appends `registry` to `ctx` (`mlirContextAppendDialectRegistry`).
    ///
    /// # Arguments
    ///
    /// * `ctx` - Target `MlirContext`.
    /// * `registry` - Source `MlirDialectRegistry`.
    pub fn mlirContextAppendDialectRegistry(ctx: MlirContext, registry: MlirDialectRegistry);

    /// Eagerly loads all dialects registered on `context` (`mlirContextLoadAllAvailableDialects`).
    ///
    /// # Arguments
    ///
    /// * `context` - Target `MlirContext`.
    pub fn mlirContextLoadAllAvailableDialects(context: MlirContext);

    /// Enables or disables MLIR context multi-threading (`mlirContextEnableMultithreading`).
    ///
    /// # Arguments
    ///
    /// * `context` - Target `MlirContext`.
    /// * `enable` - Multi-threading flag.
    pub fn mlirContextEnableMultithreading(context: MlirContext, enable: bool);

    /// Allocates a new `MlirDialectRegistry` (`mlirDialectRegistryCreate`).
    pub fn mlirDialectRegistryCreate() -> MlirDialectRegistry;

    /// Destroys an owned `MlirDialectRegistry` (`mlirDialectRegistryDestroy`).
    ///
    /// # Arguments
    ///
    /// * `registry` - Owned `MlirDialectRegistry` to destroy.
    pub fn mlirDialectRegistryDestroy(registry: MlirDialectRegistry);

    /// Registers all required COBOL/LLVM MLIR dialects and conversion extensions into `registry` (`coblang_mlir_register_dialects`).
    ///
    /// # Arguments
    ///
    /// * `registry` - Target `MlirDialectRegistry`.
    pub fn coblang_mlir_register_dialects(registry: MlirDialectRegistry);

    /// Registers `builtin` and `llvm` dialect LLVM IR translation interfaces on `context` (`coblang_mlir_register_llvm_translations`).
    ///
    /// # Arguments
    ///
    /// * `context` - Target `MlirContext`.
    pub fn coblang_mlir_register_llvm_translations(context: MlirContext);

    /// Performs one-time MLIR pass-subsystem initialization (`coblang_mlir_register_passes`).
    pub fn coblang_mlir_register_passes();

    /// Creates a file/line/column `MlirLocation` (`mlirLocationFileLineColGet`).
    ///
    /// # Arguments
    ///
    /// * `context` - Owning `MlirContext`.
    /// * `filename` - Source file path slice.
    /// * `line` - One-based line number.
    /// * `col` - One-based column number.
    pub fn mlirLocationFileLineColGet(
        context: MlirContext,
        filename: MlirStringRef,
        line: c_uint,
        col: c_uint,
    ) -> MlirLocation;

    /// Creates an unknown `MlirLocation` (`mlirLocationUnknownGet`).
    ///
    /// # Arguments
    ///
    /// * `context` - Owning `MlirContext`.
    pub fn mlirLocationUnknownGet(context: MlirContext) -> MlirLocation;

    /// Interns `str_ref` as an `MlirIdentifier` (`mlirIdentifierGet`).
    ///
    /// # Arguments
    ///
    /// * `context` - Owning `MlirContext`.
    /// * `str_ref` - Identifier text.
    pub fn mlirIdentifierGet(context: MlirContext, str_ref: MlirStringRef) -> MlirIdentifier;

    /// Compares two `MlirIdentifier` handles (`mlirIdentifierEqual`).
    ///
    /// # Arguments
    ///
    /// * `ident` - Left-hand identifier.
    /// * `other` - Right-hand identifier.
    pub fn mlirIdentifierEqual(ident: MlirIdentifier, other: MlirIdentifier) -> bool;

    /// Returns the underlying `MlirStringRef` of `ident` (`mlirIdentifierStr`).
    ///
    /// # Arguments
    ///
    /// * `ident` - Target `MlirIdentifier`.
    pub fn mlirIdentifierStr(ident: MlirIdentifier) -> MlirStringRef;

    /// Creates an empty `builtin.module` at `location` (`mlirModuleCreateEmpty`).
    ///
    /// # Arguments
    ///
    /// * `location` - Module location.
    pub fn mlirModuleCreateEmpty(location: MlirLocation) -> MlirModule;

    /// Parses textual MLIR into an `MlirModule` (`mlirModuleCreateParse`).
    ///
    /// # Arguments
    ///
    /// * `context` - Owning `MlirContext`.
    /// * `module` - Textual MLIR module source.
    pub fn mlirModuleCreateParse(context: MlirContext, module: MlirStringRef) -> MlirModule;

    /// Returns the body `MlirBlock` of `module` (`mlirModuleGetBody`).
    ///
    /// # Arguments
    ///
    /// * `module` - Target `MlirModule`.
    pub fn mlirModuleGetBody(module: MlirModule) -> MlirBlock;

    /// Destroys an owned `MlirModule` (`mlirModuleDestroy`).
    ///
    /// # Arguments
    ///
    /// * `module` - Owned `MlirModule`.
    pub fn mlirModuleDestroy(module: MlirModule);

    /// Views `module` as its underlying `MlirOperation` (`mlirModuleGetOperation`).
    ///
    /// # Arguments
    ///
    /// * `module` - Target `MlirModule`.
    pub fn mlirModuleGetOperation(module: MlirModule) -> MlirOperation;

    /// Converts an `MlirOperation` into an `MlirModule` if it is a `builtin.module` (`mlirModuleFromOperation`).
    ///
    /// # Arguments
    ///
    /// * `op` - Candidate `MlirOperation`.
    pub fn mlirModuleFromOperation(op: MlirOperation) -> MlirModule;

    /// Initializes an `MlirOperationState` (`mlirOperationStateGet`).
    ///
    /// # Arguments
    ///
    /// * `name` - Full operation name.
    /// * `loc` - Operation location.
    pub fn mlirOperationStateGet(name: MlirStringRef, loc: MlirLocation) -> MlirOperationState;

    /// Appends result types to `state` (`mlirOperationStateAddResults`).
    ///
    /// # Arguments
    ///
    /// * `state` - Target `MlirOperationState`.
    /// * `n` - Result count.
    /// * `results` - Pointer to `n` `MlirType` values.
    pub fn mlirOperationStateAddResults(
        state: *mut MlirOperationState,
        n: isize,
        results: *const MlirType,
    );

    /// Appends SSA operands to `state` (`mlirOperationStateAddOperands`).
    ///
    /// # Arguments
    ///
    /// * `state` - Target `MlirOperationState`.
    /// * `n` - Operand count.
    /// * `operands` - Pointer to `n` `MlirValue` values.
    pub fn mlirOperationStateAddOperands(
        state: *mut MlirOperationState,
        n: isize,
        operands: *const MlirValue,
    );

    /// Transfers ownership of `n` regions into `state` (`mlirOperationStateAddOwnedRegions`).
    ///
    /// # Arguments
    ///
    /// * `state` - Target `MlirOperationState`.
    /// * `n` - Region count.
    /// * `regions` - Pointer to `n` `MlirRegion` handles.
    pub fn mlirOperationStateAddOwnedRegions(
        state: *mut MlirOperationState,
        n: isize,
        regions: *const MlirRegion,
    );

    /// Appends successor blocks to `state` (`mlirOperationStateAddSuccessors`).
    ///
    /// # Arguments
    ///
    /// * `state` - Target `MlirOperationState`.
    /// * `n` - Successor count.
    /// * `successors` - Pointer to `n` `MlirBlock` handles.
    pub fn mlirOperationStateAddSuccessors(
        state: *mut MlirOperationState,
        n: isize,
        successors: *const MlirBlock,
    );

    /// Appends named attributes to `state` (`mlirOperationStateAddAttributes`).
    ///
    /// # Arguments
    ///
    /// * `state` - Target `MlirOperationState`.
    /// * `n` - Attribute count.
    /// * `attributes` - Pointer to `n` `MlirNamedAttribute` entries.
    pub fn mlirOperationStateAddAttributes(
        state: *mut MlirOperationState,
        n: isize,
        attributes: *const MlirNamedAttribute,
    );

    /// Requests result-type inference during `mlirOperationCreate` (`mlirOperationStateEnableResultTypeInference`).
    ///
    /// # Arguments
    ///
    /// * `state` - Target `MlirOperationState`.
    pub fn mlirOperationStateEnableResultTypeInference(state: *mut MlirOperationState);

    /// Finalizes `state` into an `MlirOperation` (`mlirOperationCreate`).
    ///
    /// # Arguments
    ///
    /// * `state` - Populated `MlirOperationState`.
    pub fn mlirOperationCreate(state: *mut MlirOperationState) -> MlirOperation;

    /// Deep-clones `op` (`mlirOperationClone`).
    ///
    /// # Arguments
    ///
    /// * `op` - Source `MlirOperation`.
    pub fn mlirOperationClone(op: MlirOperation) -> MlirOperation;

    /// Destroys an unparented `MlirOperation` (`mlirOperationDestroy`).
    ///
    /// # Arguments
    ///
    /// * `op` - Unparented `MlirOperation`.
    pub fn mlirOperationDestroy(op: MlirOperation);

    /// Unlinks `op` from its parent block without destroying it (`mlirOperationRemoveFromParent`).
    ///
    /// # Arguments
    ///
    /// * `op` - Parented `MlirOperation`.
    pub fn mlirOperationRemoveFromParent(op: MlirOperation);

    /// Compares two `MlirOperation` handles (`mlirOperationEqual`).
    ///
    /// # Arguments
    ///
    /// * `op` - Left-hand operation.
    /// * `other` - Right-hand operation.
    pub fn mlirOperationEqual(op: MlirOperation, other: MlirOperation) -> bool;

    /// Returns the source `MlirLocation` of `op` (`mlirOperationGetLocation`).
    ///
    /// # Arguments
    ///
    /// * `op` - Target `MlirOperation`.
    pub fn mlirOperationGetLocation(op: MlirOperation) -> MlirLocation;

    /// Returns the operation identifier of `op` (`mlirOperationGetName`).
    ///
    /// # Arguments
    ///
    /// * `op` - Target `MlirOperation`.
    pub fn mlirOperationGetName(op: MlirOperation) -> MlirIdentifier;

    /// Returns the number of regions attached to `op` (`mlirOperationGetNumRegions`).
    ///
    /// # Arguments
    ///
    /// * `op` - Target `MlirOperation`.
    pub fn mlirOperationGetNumRegions(op: MlirOperation) -> isize;

    /// Returns region `pos` attached to `op` (`mlirOperationGetRegion`).
    ///
    /// # Arguments
    ///
    /// * `op` - Target `MlirOperation`.
    /// * `pos` - Zero-based region index.
    pub fn mlirOperationGetRegion(op: MlirOperation, pos: isize) -> MlirRegion;

    /// Returns the parent `MlirBlock` owning `op`, or a null `MlirBlock` when `op` is unparented (`mlirOperationGetBlock`).
    ///
    /// # Arguments
    ///
    /// * `op` - Target `MlirOperation`.
    pub fn mlirOperationGetBlock(op: MlirOperation) -> MlirBlock;

    /// Returns the next operation after `op` in its parent block (`mlirOperationGetNextInBlock`).
    ///
    /// # Arguments
    ///
    /// * `op` - Current `MlirOperation`.
    pub fn mlirOperationGetNextInBlock(op: MlirOperation) -> MlirOperation;

    /// Returns the number of operands consumed by `op` (`mlirOperationGetNumOperands`).
    ///
    /// # Arguments
    ///
    /// * `op` - Target `MlirOperation`.
    pub fn mlirOperationGetNumOperands(op: MlirOperation) -> isize;

    /// Returns operand `pos` of `op` (`mlirOperationGetOperand`).
    ///
    /// # Arguments
    ///
    /// * `op` - Target `MlirOperation`.
    /// * `pos` - Zero-based operand index.
    pub fn mlirOperationGetOperand(op: MlirOperation, pos: isize) -> MlirValue;

    /// Returns the number of SSA results produced by `op` (`mlirOperationGetNumResults`).
    ///
    /// # Arguments
    ///
    /// * `op` - Target `MlirOperation`.
    pub fn mlirOperationGetNumResults(op: MlirOperation) -> isize;

    /// Returns result `pos` of `op` (`mlirOperationGetResult`).
    ///
    /// # Arguments
    ///
    /// * `op` - Target `MlirOperation`.
    /// * `pos` - Zero-based result index.
    pub fn mlirOperationGetResult(op: MlirOperation, pos: isize) -> MlirValue;

    /// Looks up an attribute by `name` on `op` (`mlirOperationGetAttributeByName`).
    ///
    /// # Arguments
    ///
    /// * `op` - Target `MlirOperation`.
    /// * `name` - Attribute key slice.
    pub fn mlirOperationGetAttributeByName(op: MlirOperation, name: MlirStringRef)
    -> MlirAttribute;

    /// Returns the number of named attributes attached to `op` (`mlirOperationGetNumAttributes`).
    ///
    /// # Arguments
    ///
    /// * `op` - Target `MlirOperation`.
    pub fn mlirOperationGetNumAttributes(op: MlirOperation) -> isize;

    /// Returns named attribute `pos` attached to `op` (`mlirOperationGetAttribute`).
    ///
    /// # Arguments
    ///
    /// * `op` - Target `MlirOperation`.
    /// * `pos` - Zero-based attribute index.
    pub fn mlirOperationGetAttribute(op: MlirOperation, pos: isize) -> MlirNamedAttribute;

    /// Sets attribute `name` to `attr` on `op` (`mlirOperationSetAttributeByName`).
    ///
    /// # Arguments
    ///
    /// * `op` - Target `MlirOperation`.
    /// * `name` - Attribute key slice.
    /// * `attr` - Attribute value.
    pub fn mlirOperationSetAttributeByName(
        op: MlirOperation,
        name: MlirStringRef,
        attr: MlirAttribute,
    );

    /// Prints `op` as textual MLIR via `callback` (`mlirOperationPrint`).
    ///
    /// # Arguments
    ///
    /// * `op` - Operation to print.
    /// * `callback` - Chunk sink callback.
    /// * `user_data` - Opaque state pointer passed to `callback`.
    pub fn mlirOperationPrint(
        op: MlirOperation,
        callback: MlirStringCallback,
        user_data: *mut c_void,
    );

    /// Runs MLIR's structural verifier on `op` (`mlirOperationVerify`).
    ///
    /// # Arguments
    ///
    /// * `op` - Operation to verify.
    pub fn mlirOperationVerify(op: MlirOperation) -> bool;

    /// Allocates an empty owned `MlirRegion` (`mlirRegionCreate`).
    pub fn mlirRegionCreate() -> MlirRegion;

    /// Destroys an unattached `MlirRegion` (`mlirRegionDestroy`).
    ///
    /// # Arguments
    ///
    /// * `region` - Owned `MlirRegion`.
    pub fn mlirRegionDestroy(region: MlirRegion);

    /// Returns the entry block of `region` (`mlirRegionGetFirstBlock`).
    ///
    /// # Arguments
    ///
    /// * `region` - Target `MlirRegion`.
    pub fn mlirRegionGetFirstBlock(region: MlirRegion) -> MlirBlock;

    /// Appends `block` to the end of `region` (`mlirRegionAppendOwnedBlock`).
    ///
    /// # Arguments
    ///
    /// * `region` - Target `MlirRegion`.
    /// * `block` - Owned `MlirBlock` transferred into `region`.
    pub fn mlirRegionAppendOwnedBlock(region: MlirRegion, block: MlirBlock);

    /// Creates a new owned `MlirBlock` with `n_args` typed arguments (`mlirBlockCreate`).
    ///
    /// # Arguments
    ///
    /// * `n_args` - Number of block arguments.
    /// * `args` - Pointer to `n_args` argument types.
    /// * `locs` - Pointer to `n_args` argument locations.
    pub fn mlirBlockCreate(
        n_args: isize,
        args: *const MlirType,
        locs: *const MlirLocation,
    ) -> MlirBlock;

    /// Destroys an unattached `MlirBlock` (`mlirBlockDestroy`).
    ///
    /// # Arguments
    ///
    /// * `block` - Owned `MlirBlock`.
    pub fn mlirBlockDestroy(block: MlirBlock);

    /// Compares two `MlirBlock` handles (`mlirBlockEqual`).
    ///
    /// # Arguments
    ///
    /// * `block` - Left-hand block.
    /// * `other` - Right-hand block.
    pub fn mlirBlockEqual(block: MlirBlock, other: MlirBlock) -> bool;

    /// Returns the parent `MlirRegion` enclosing `block`, or a null `MlirRegion` when `block` is unattached (`mlirBlockGetParentRegion`).
    ///
    /// # Arguments
    ///
    /// * `block` - Target `MlirBlock`.
    pub fn mlirBlockGetParentRegion(block: MlirBlock) -> MlirRegion;

    /// Returns the next block after `block` in its enclosing region (`mlirBlockGetNextInRegion`).
    ///
    /// # Arguments
    ///
    /// * `block` - Current `MlirBlock`.
    pub fn mlirBlockGetNextInRegion(block: MlirBlock) -> MlirBlock;

    /// Returns the first operation inside `block` (`mlirBlockGetFirstOperation`).
    ///
    /// # Arguments
    ///
    /// * `block` - Target `MlirBlock`.
    pub fn mlirBlockGetFirstOperation(block: MlirBlock) -> MlirOperation;

    /// Appends `operation` to `block` (`mlirBlockAppendOwnedOperation`).
    ///
    /// # Arguments
    ///
    /// * `block` - Target `MlirBlock`.
    /// * `operation` - Owned `MlirOperation` transferred into `block`.
    pub fn mlirBlockAppendOwnedOperation(block: MlirBlock, operation: MlirOperation);

    /// Inserts `operation` immediately after `reference` in `block` (`mlirBlockInsertOwnedOperationAfter`).
    ///
    /// # Arguments
    ///
    /// * `block` - Enclosing `MlirBlock`.
    /// * `reference` - Anchor `MlirOperation` (or null for front).
    /// * `operation` - Owned `MlirOperation` transferred into `block`.
    pub fn mlirBlockInsertOwnedOperationAfter(
        block: MlirBlock,
        reference: MlirOperation,
        operation: MlirOperation,
    );

    /// Inserts `operation` immediately before `reference` in `block` (`mlirBlockInsertOwnedOperationBefore`).
    ///
    /// # Arguments
    ///
    /// * `block` - Enclosing `MlirBlock`.
    /// * `reference` - Anchor `MlirOperation` (or null for back).
    /// * `operation` - Owned `MlirOperation` transferred into `block`.
    pub fn mlirBlockInsertOwnedOperationBefore(
        block: MlirBlock,
        reference: MlirOperation,
        operation: MlirOperation,
    );

    /// Returns the number of arguments defined on `block` (`mlirBlockGetNumArguments`).
    ///
    /// # Arguments
    ///
    /// * `block` - Target `MlirBlock`.
    pub fn mlirBlockGetNumArguments(block: MlirBlock) -> isize;

    /// Returns block argument `pos` of `block` (`mlirBlockGetArgument`).
    ///
    /// # Arguments
    ///
    /// * `block` - Target `MlirBlock`.
    /// * `pos` - Zero-based argument index.
    pub fn mlirBlockGetArgument(block: MlirBlock, pos: isize) -> MlirValue;

    /// Compares two `MlirValue` handles (`mlirValueEqual`).
    ///
    /// # Arguments
    ///
    /// * `value1` - Left-hand value.
    /// * `value2` - Right-hand value.
    pub fn mlirValueEqual(value1: MlirValue, value2: MlirValue) -> bool;

    /// Returns the `MlirType` of `value` (`mlirValueGetType`).
    ///
    /// # Arguments
    ///
    /// * `value` - Target `MlirValue`.
    pub fn mlirValueGetType(value: MlirValue) -> MlirType;

    /// Parses textual MLIR type syntax (`mlirTypeParseGet`).
    ///
    /// # Arguments
    ///
    /// * `context` - Owning `MlirContext`.
    /// * `type_str` - Textual MLIR type.
    pub fn mlirTypeParseGet(context: MlirContext, type_str: MlirStringRef) -> MlirType;

    /// Compares two `MlirType` handles (`mlirTypeEqual`).
    ///
    /// # Arguments
    ///
    /// * `t1` - Left-hand type.
    /// * `t2` - Right-hand type.
    pub fn mlirTypeEqual(t1: MlirType, t2: MlirType) -> bool;

    /// Prints `type_val` via `callback` (`mlirTypePrint`).
    ///
    /// # Arguments
    ///
    /// * `type_val` - Target `MlirType`.
    /// * `callback` - Chunk sink callback.
    /// * `user_data` - Opaque callback context.
    pub fn mlirTypePrint(type_val: MlirType, callback: MlirStringCallback, user_data: *mut c_void);

    /// Creates a signless integer `MlirType` (`mlirIntegerTypeGet`).
    ///
    /// # Arguments
    ///
    /// * `ctx` - Owning `MlirContext`.
    /// * `bitwidth` - Bit width (`1`, `8`, `16`, `32`, `64`, `128`, ...).
    pub fn mlirIntegerTypeGet(ctx: MlirContext, bitwidth: c_uint) -> MlirType;

    /// Creates the `index` `MlirType` (`mlirIndexTypeGet`).
    ///
    /// # Arguments
    ///
    /// * `ctx` - Owning `MlirContext`.
    pub fn mlirIndexTypeGet(ctx: MlirContext) -> MlirType;

    /// Creates the IEEE-754 `f32` `MlirType` (`mlirF32TypeGet`).
    ///
    /// # Arguments
    ///
    /// * `ctx` - Owning `MlirContext`.
    pub fn mlirF32TypeGet(ctx: MlirContext) -> MlirType;

    /// Creates the IEEE-754 `f64` `MlirType` (`mlirF64TypeGet`).
    ///
    /// # Arguments
    ///
    /// * `ctx` - Owning `MlirContext`.
    pub fn mlirF64TypeGet(ctx: MlirContext) -> MlirType;

    /// Creates a `FunctionType` (`mlirFunctionTypeGet`).
    ///
    /// # Arguments
    ///
    /// * `ctx` - Owning `MlirContext`.
    /// * `num_inputs` - Parameter count.
    /// * `inputs` - Pointer to `num_inputs` parameter types.
    /// * `num_results` - Result count.
    /// * `results` - Pointer to `num_results` result types.
    pub fn mlirFunctionTypeGet(
        ctx: MlirContext,
        num_inputs: isize,
        inputs: *const MlirType,
        num_results: isize,
        results: *const MlirType,
    ) -> MlirType;

    /// Creates a `RankedTensorType` (`mlirRankedTensorTypeGet`).
    ///
    /// # Arguments
    ///
    /// * `rank` - Number of dimensions.
    /// * `shape` - Pointer to `rank` dimension sizes.
    /// * `element_type` - Scalar element `MlirType`.
    /// * `encoding` - Optional encoding attribute (or null attribute).
    pub fn mlirRankedTensorTypeGet(
        rank: isize,
        shape: *const i64,
        element_type: MlirType,
        encoding: MlirAttribute,
    ) -> MlirType;

    /// Returns `true` if `type_val` implements `ShapedType` (`mlirTypeIsAShaped`).
    ///
    /// # Arguments
    ///
    /// * `type_val` - Candidate `MlirType`.
    pub fn mlirTypeIsAShaped(type_val: MlirType) -> bool;

    /// Creates an opaque `!llvm.ptr` type (`mlirLLVMPointerTypeGet`).
    ///
    /// # Arguments
    ///
    /// * `ctx` - Owning `MlirContext`.
    /// * `address_space` - LLVM address space (`0` for default).
    pub fn mlirLLVMPointerTypeGet(ctx: MlirContext, address_space: c_uint) -> MlirType;

    /// Creates an `!llvm.array<num_elements x element_type>` (`mlirLLVMArrayTypeGet`).
    ///
    /// # Arguments
    ///
    /// * `element_type` - Array element `MlirType`.
    /// * `num_elements` - Element count.
    pub fn mlirLLVMArrayTypeGet(element_type: MlirType, num_elements: c_uint) -> MlirType;

    /// Parses textual MLIR attribute syntax (`mlirAttributeParseGet`).
    ///
    /// # Arguments
    ///
    /// * `context` - Owning `MlirContext`.
    /// * `attr` - Textual MLIR attribute.
    pub fn mlirAttributeParseGet(context: MlirContext, attr: MlirStringRef) -> MlirAttribute;

    /// Returns the `MlirType` of `attribute` (`mlirAttributeGetType`).
    ///
    /// # Arguments
    ///
    /// * `attribute` - Target `MlirAttribute`.
    pub fn mlirAttributeGetType(attribute: MlirAttribute) -> MlirType;

    /// Compares two `MlirAttribute` handles (`mlirAttributeEqual`).
    ///
    /// # Arguments
    ///
    /// * `a1` - Left-hand attribute.
    /// * `a2` - Right-hand attribute.
    pub fn mlirAttributeEqual(a1: MlirAttribute, a2: MlirAttribute) -> bool;

    /// Prints `attr` via `callback` (`mlirAttributePrint`).
    ///
    /// # Arguments
    ///
    /// * `attr` - Target `MlirAttribute`.
    /// * `callback` - Chunk sink callback.
    /// * `user_data` - Opaque callback context.
    pub fn mlirAttributePrint(
        attr: MlirAttribute,
        callback: MlirStringCallback,
        user_data: *mut c_void,
    );

    /// Creates a `unit` `MlirAttribute` (`mlirUnitAttrGet`).
    ///
    /// # Arguments
    ///
    /// * `ctx` - Owning `MlirContext`.
    pub fn mlirUnitAttrGet(ctx: MlirContext) -> MlirAttribute;

    /// Creates a boolean `MlirAttribute` (`mlirBoolAttrGet`).
    ///
    /// # Arguments
    ///
    /// * `ctx` - Owning `MlirContext`.
    /// * `value` - Non-zero for `true`, zero for `false`.
    pub fn mlirBoolAttrGet(ctx: MlirContext, value: c_int) -> MlirAttribute;

    /// Returns `true` if `attr` is an `IntegerAttr` (`mlirAttributeIsAInteger`).
    ///
    /// # Arguments
    ///
    /// * `attr` - Candidate `MlirAttribute`.
    pub fn mlirAttributeIsAInteger(attr: MlirAttribute) -> bool;

    /// Creates an integer `MlirAttribute` (`mlirIntegerAttrGet`).
    ///
    /// # Arguments
    ///
    /// * `attr_type` - Integer or index `MlirType`.
    /// * `value` - Signed 64-bit integer bit pattern.
    pub fn mlirIntegerAttrGet(attr_type: MlirType, value: i64) -> MlirAttribute;

    /// Extracts the signed 64-bit value of an `IntegerAttr` (`mlirIntegerAttrGetValueInt`).
    ///
    /// # Arguments
    ///
    /// * `attr` - Verified `IntegerAttr`.
    pub fn mlirIntegerAttrGetValueInt(attr: MlirAttribute) -> i64;

    /// Returns `true` if `attr` is a `StringAttr` (`mlirAttributeIsAString`).
    ///
    /// # Arguments
    ///
    /// * `attr` - Candidate `MlirAttribute`.
    pub fn mlirAttributeIsAString(attr: MlirAttribute) -> bool;

    /// Creates a `StringAttr` (`mlirStringAttrGet`).
    ///
    /// # Arguments
    ///
    /// * `ctx` - Owning `MlirContext`.
    /// * `str_ref` - String content slice.
    pub fn mlirStringAttrGet(ctx: MlirContext, str_ref: MlirStringRef) -> MlirAttribute;

    /// Extracts the `MlirStringRef` of a `StringAttr` (`mlirStringAttrGetValue`).
    ///
    /// # Arguments
    ///
    /// * `attr` - Verified `StringAttr`.
    pub fn mlirStringAttrGetValue(attr: MlirAttribute) -> MlirStringRef;

    /// Creates a `FlatSymbolRefAttr` (`mlirFlatSymbolRefAttrGet`).
    ///
    /// # Arguments
    ///
    /// * `ctx` - Owning `MlirContext`.
    /// * `symbol` - Referenced symbol name.
    pub fn mlirFlatSymbolRefAttrGet(ctx: MlirContext, symbol: MlirStringRef) -> MlirAttribute;

    /// Creates a `TypeAttr` (`mlirTypeAttrGet`).
    ///
    /// # Arguments
    ///
    /// * `type_val` - Wrapped `MlirType`.
    pub fn mlirTypeAttrGet(type_val: MlirType) -> MlirAttribute;

    /// Returns `true` if `attr` is a `DenseI32ArrayAttr` (`mlirAttributeIsADenseI32Array`).
    ///
    /// # Arguments
    ///
    /// * `attr` - Candidate `MlirAttribute`.
    pub fn mlirAttributeIsADenseI32Array(attr: MlirAttribute) -> bool;

    /// Creates a `DenseI32ArrayAttr` (`mlirDenseI32ArrayGet`).
    ///
    /// # Arguments
    ///
    /// * `ctx` - Owning `MlirContext`.
    /// * `size` - Element count.
    /// * `values` - Pointer to `size` `i32` elements.
    pub fn mlirDenseI32ArrayGet(ctx: MlirContext, size: isize, values: *const i32)
    -> MlirAttribute;

    /// Returns the element count of a `DenseArrayAttr` (`mlirDenseArrayGetNumElements`).
    ///
    /// # Arguments
    ///
    /// * `attr` - Verified `DenseArrayAttr`.
    pub fn mlirDenseArrayGetNumElements(attr: MlirAttribute) -> isize;

    /// Returns element `pos` of a `DenseI32ArrayAttr` (`mlirDenseI32ArrayGetElement`).
    ///
    /// # Arguments
    ///
    /// * `attr` - Verified `DenseI32ArrayAttr`.
    /// * `pos` - Zero-based element index.
    pub fn mlirDenseI32ArrayGetElement(attr: MlirAttribute, pos: isize) -> i32;

    /// Creates a `DenseElementsAttr` over `shaped_type` (`mlirDenseElementsAttrGet`).
    ///
    /// # Arguments
    ///
    /// * `shaped_type` - Shaped `MlirType` whose element count matches `num_elements`.
    /// * `num_elements` - Number of element attributes.
    /// * `elements` - Pointer to `num_elements` `MlirAttribute` items.
    pub fn mlirDenseElementsAttrGet(
        shaped_type: MlirType,
        num_elements: isize,
        elements: *const MlirAttribute,
    ) -> MlirAttribute;

    /// Creates a top-level `MlirPassManager` (`mlirPassManagerCreate`).
    ///
    /// # Arguments
    ///
    /// * `ctx` - Owning `MlirContext`.
    pub fn mlirPassManagerCreate(ctx: MlirContext) -> MlirPassManager;

    /// Destroys an owned `MlirPassManager` (`mlirPassManagerDestroy`).
    ///
    /// # Arguments
    ///
    /// * `pass_manager` - Owned `MlirPassManager`.
    pub fn mlirPassManagerDestroy(pass_manager: MlirPassManager);

    /// Executes `pass_manager` on `op` (`mlirPassManagerRunOnOp`).
    ///
    /// # Arguments
    ///
    /// * `pass_manager` - Configured `MlirPassManager`.
    /// * `op` - Root module operation.
    pub fn mlirPassManagerRunOnOp(
        pass_manager: MlirPassManager,
        op: MlirOperation,
    ) -> MlirLogicalResult;

    /// Enables or disables post-pass IR verification (`mlirPassManagerEnableVerifier`).
    ///
    /// # Arguments
    ///
    /// * `pass_manager` - Target `MlirPassManager`.
    /// * `enable` - Verifier flag.
    pub fn mlirPassManagerEnableVerifier(pass_manager: MlirPassManager, enable: bool);

    /// Returns a nested `MlirOpPassManager` scoped to `operation_name` (`mlirPassManagerGetNestedUnder`).
    ///
    /// # Arguments
    ///
    /// * `pass_manager` - Parent `MlirPassManager`.
    /// * `operation_name` - Nested anchor op name (e.g. `"func.func"`).
    pub fn mlirPassManagerGetNestedUnder(
        pass_manager: MlirPassManager,
        operation_name: MlirStringRef,
    ) -> MlirOpPassManager;

    /// Adds an owned `MlirPass` to `pass_manager` (`mlirPassManagerAddOwnedPass`).
    ///
    /// # Arguments
    ///
    /// * `pass_manager` - Target `MlirPassManager`.
    /// * `pass` - Owned `MlirPass`.
    pub fn mlirPassManagerAddOwnedPass(pass_manager: MlirPassManager, pass: MlirPass);

    /// Adds an owned `MlirPass` to nested `pass_manager` (`mlirOpPassManagerAddOwnedPass`).
    ///
    /// # Arguments
    ///
    /// * `pass_manager` - Nested `MlirOpPassManager`.
    /// * `pass` - Owned `MlirPass`.
    pub fn mlirOpPassManagerAddOwnedPass(pass_manager: MlirOpPassManager, pass: MlirPass);

    /// Creates the MLIR canonicalizer pass (normalized across MLIR 20 and MLIR 23).
    pub fn coblang_mlir_create_canonicalizer_pass() -> MlirPass;

    /// Creates the MLIR CSE pass (normalized across MLIR 20 and MLIR 23).
    pub fn coblang_mlir_create_cse_pass() -> MlirPass;

    /// Creates the MLIR SCCP pass (normalized across MLIR 20 and MLIR 23).
    pub fn coblang_mlir_create_sccp_pass() -> MlirPass;

    /// Creates the `scf`-to-`cf` conversion pass (normalized across MLIR 20 and MLIR 23).
    pub fn coblang_mlir_create_scf_to_control_flow_pass() -> MlirPass;

    /// Creates the `arith`-to-`llvm` conversion pass.
    pub fn coblang_mlir_create_arith_to_llvm_pass() -> MlirPass;

    /// Creates the `cf`-to-`llvm` conversion pass.
    pub fn coblang_mlir_create_control_flow_to_llvm_pass() -> MlirPass;

    /// Creates the `func`-to-`llvm` conversion pass.
    pub fn coblang_mlir_create_func_to_llvm_pass() -> MlirPass;

    /// Creates the `finalize-memref-to-llvm` conversion pass.
    pub fn coblang_mlir_create_finalize_memref_to_llvm_pass() -> MlirPass;

    /// Creates the `reconcile-unrealized-casts` pass (normalized across MLIR 20 and MLIR 23).
    pub fn coblang_mlir_create_reconcile_unrealized_casts_pass() -> MlirPass;

    /// Translates an `llvm`-dialect `MlirOperation` into an `LLVMOpaqueModule` inside `context` (`mlirTranslateModuleToLLVMIR`).
    ///
    /// # Arguments
    ///
    /// * `module` - Lowered `llvm`-dialect module operation.
    /// * `context` - Destination `LLVMOpaqueContext` pointer.
    pub fn mlirTranslateModuleToLLVMIR(
        module: MlirOperation,
        context: *mut LLVMOpaqueContext,
    ) -> *mut LLVMOpaqueModule;
}
