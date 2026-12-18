/* SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception */
/**
 * @file llvm_global_shim.cpp
 * @brief Thin C++17 shim exposing `llvm::GlobalValue` DSO-locality accessors, targeted MLIR
 * dialect/translation registration, and direct pass constructors across MLIR 20 and MLIR 23.
 */

#include <llvm/Config/llvm-config.h>
#include <llvm-c/Core.h>
#include <llvm/IR/GlobalValue.h>
#include <llvm/IR/Value.h>

#include <mlir/CAPI/IR.h>
#include <mlir/CAPI/Pass.h>
#include <mlir/Conversion/ArithToLLVM/ArithToLLVM.h>
#include <mlir/Conversion/ControlFlowToLLVM/ControlFlowToLLVM.h>
#include <mlir/Conversion/FuncToLLVM/ConvertFuncToLLVM.h>
#include <mlir/Conversion/FuncToLLVM/ConvertFuncToLLVMPass.h>
#include <mlir/Conversion/IndexToLLVM/IndexToLLVM.h>
#include <mlir/Conversion/MemRefToLLVM/MemRefToLLVM.h>
#include <mlir/Conversion/ReconcileUnrealizedCasts/ReconcileUnrealizedCasts.h>
#include <mlir/Conversion/SCFToControlFlow/SCFToControlFlow.h>
#include <mlir/Conversion/UBToLLVM/UBToLLVM.h>
#include <mlir/Dialect/Arith/IR/Arith.h>
#include <mlir/Dialect/ControlFlow/IR/ControlFlow.h>
#include <mlir/Dialect/DLTI/DLTI.h>
#include <mlir/Dialect/Func/Extensions/AllExtensions.h>
#include <mlir/Dialect/Func/IR/FuncOps.h>
#include <mlir/Dialect/Index/IR/IndexDialect.h>
#include <mlir/Dialect/LLVMIR/LLVMDialect.h>
#include <mlir/Dialect/LLVMIR/Transforms/InlinerInterfaceImpl.h>
#include <mlir/Dialect/MemRef/IR/MemRef.h>
#include <mlir/Dialect/SCF/IR/SCF.h>
#include <mlir/Dialect/UB/IR/UBOps.h>
#include <mlir/Interfaces/CastInterfaces.h>
#include <mlir/Target/LLVMIR/Dialect/Builtin/BuiltinToLLVMIRTranslation.h>
#include <mlir/Target/LLVMIR/Dialect/LLVMIR/LLVMToLLVMIRTranslation.h>
#include <mlir/Transforms/Passes.h>

/**
 * @brief Queries whether `global_val` is marked `dso_local` in LLVM IR.
 * @param global_val Non-null `LLVMValueRef` wrapping an `llvm::GlobalValue`.
 * @return `1` if `global_val` is `dso_local`, or `0` otherwise.
 */
extern "C" LLVMBool coblang_llvm_is_dso_local(LLVMValueRef global_val) {
    const llvm::GlobalValue *gv = llvm::unwrap<llvm::GlobalValue>(global_val);
    return gv->isDSOLocal() ? 1 : 0;
}

/**
 * @brief Sets or clears the `dso_local` attribute on `global_val` in LLVM IR.
 * @param global_val Non-null `LLVMValueRef` wrapping an `llvm::GlobalValue`.
 * @param is_local Non-zero to mark `dso_local`, or `0` to clear `dso_local`.
 */
extern "C" void coblang_llvm_set_dso_local(LLVMValueRef global_val, LLVMBool is_local) {
    llvm::GlobalValue *gv = llvm::unwrap<llvm::GlobalValue>(global_val);
    gv->setDSOLocal(is_local != 0);
}

/**
 * @brief Registers only the MLIR dialects and LLVM-conversion interfaces required by `coblang`.
 * @param c_registry Target `MlirDialectRegistry` handle to populate.
 */
extern "C" void coblang_mlir_register_dialects(MlirDialectRegistry c_registry) {
    mlir::DialectRegistry &registry = *unwrap(c_registry);
    registry.insert<
        mlir::DLTIDialect,
        mlir::LLVM::LLVMDialect,
        mlir::arith::ArithDialect,
        mlir::cf::ControlFlowDialect,
        mlir::func::FuncDialect,
        mlir::index::IndexDialect,
        mlir::memref::MemRefDialect,
        mlir::scf::SCFDialect,
        mlir::ub::UBDialect>();

    mlir::builtin::registerCastOpInterfaceExternalModels(registry);
    mlir::LLVM::registerInlinerInterface(registry);
    mlir::arith::registerConvertArithToLLVMInterface(registry);
    mlir::cf::registerConvertControlFlowToLLVMInterface(registry);
    mlir::func::registerAllExtensions(registry);
    mlir::registerConvertFuncToLLVMInterface(registry);
    mlir::index::registerConvertIndexToLLVMInterface(registry);
    mlir::registerConvertMemRefToLLVMInterface(registry);
    mlir::ub::registerConvertUBToLLVMInterface(registry);
}

/**
 * @brief Registers `builtin` and `llvm` MLIR-to-LLVM-IR dialect translations on `c_ctx`.
 * @param c_ctx Active `MlirContext` receiving the translation interfaces.
 */
extern "C" void coblang_mlir_register_llvm_translations(MlirContext c_ctx) {
    mlir::DialectRegistry registry;
    mlir::registerBuiltinDialectTranslation(registry);
    mlir::registerLLVMDialectTranslation(registry);
    unwrap(c_ctx)->appendDialectRegistry(registry);
}

/**
 * @brief Retains C-ABI pass-registration hook compatibility without linking unused dialects.
 */
extern "C" void coblang_mlir_register_passes(void) {
    /* Passes are instantiated directly via `coblang_mlir_create_*_pass` below;
     * avoiding `registerAllPasses()` eliminates transitive linkage to 45+ unused dialects. */
}

/**
 * @brief Instantiates an MLIR Canonicalizer optimization pass.
 * @return Owned `MlirPass` handle transferred to the caller.
 */
extern "C" MlirPass coblang_mlir_create_canonicalizer_pass(void) {
    return wrap(mlir::createCanonicalizerPass().release());
}

/**
 * @brief Instantiates an MLIR Common Subexpression Elimination (CSE) pass.
 * @return Owned `MlirPass` handle transferred to the caller.
 */
extern "C" MlirPass coblang_mlir_create_cse_pass(void) {
    return wrap(mlir::createCSEPass().release());
}

/**
 * @brief Instantiates an MLIR Sparse Conditional Constant Propagation (SCCP) pass.
 * @return Owned `MlirPass` handle transferred to the caller.
 */
extern "C" MlirPass coblang_mlir_create_sccp_pass(void) {
    return wrap(mlir::createSCCPPass().release());
}

/**
 * @brief Instantiates the SCF-to-ControlFlow lowering pass across MLIR 20 and MLIR 23.
 * @return Owned `MlirPass` handle transferred to the caller.
 */
extern "C" MlirPass coblang_mlir_create_scf_to_control_flow_pass(void) {
#if LLVM_VERSION_MAJOR >= 23
    return wrap(mlir::createSCFToControlFlowPass().release());
#else
    return wrap(mlir::createConvertSCFToCFPass().release());
#endif
}

/**
 * @brief Instantiates the `arith`-to-`llvm` conversion pass.
 * @return Owned `MlirPass` handle transferred to the caller.
 */
extern "C" MlirPass coblang_mlir_create_arith_to_llvm_pass(void) {
    return wrap(mlir::createArithToLLVMConversionPass().release());
}

/**
 * @brief Instantiates the `cf` (ControlFlow)-to-`llvm` conversion pass.
 * @return Owned `MlirPass` handle transferred to the caller.
 */
extern "C" MlirPass coblang_mlir_create_control_flow_to_llvm_pass(void) {
    return wrap(mlir::createConvertControlFlowToLLVMPass().release());
}

/**
 * @brief Instantiates the `func`-to-`llvm` conversion pass.
 * @return Owned `MlirPass` handle transferred to the caller.
 */
extern "C" MlirPass coblang_mlir_create_func_to_llvm_pass(void) {
    return wrap(mlir::createConvertFuncToLLVMPass().release());
}

/**
 * @brief Instantiates the `finalize-memref-to-llvm` conversion pass.
 * @return Owned `MlirPass` handle transferred to the caller.
 */
extern "C" MlirPass coblang_mlir_create_finalize_memref_to_llvm_pass(void) {
    return wrap(mlir::createFinalizeMemRefToLLVMConversionPass().release());
}

/**
 * @brief Instantiates the `reconcile-unrealized-casts` cleanup pass.
 * @return Owned `MlirPass` handle transferred to the caller.
 */
extern "C" MlirPass coblang_mlir_create_reconcile_unrealized_casts_pass(void) {
    return wrap(mlir::createReconcileUnrealizedCastsPass().release());
}
