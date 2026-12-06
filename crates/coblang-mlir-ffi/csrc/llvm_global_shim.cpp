/* SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception
 *
 * Thin C++17 shim exposing:
 * 1. `llvm::GlobalValue::{isDSOLocal,setDSOLocal}` without colliding with `<llvm-c/Core.h>`.
 * 2. Targeted MLIR dialect, LLVM-conversion extension, and `builtin`+`llvm` translation
 *    registration (avoiding `MLIRCAPIRegisterEverything` / `MLIRCAPIConversion` link bloat
 *    across 45+ unused GPU/ML/SPIR-V dialects).
 * 3. Direct C++ pass constructors normalized across MLIR 20 and MLIR 23.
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

extern "C" LLVMBool coblang_llvm_is_dso_local(LLVMValueRef global_val) {
    const llvm::GlobalValue *gv = llvm::unwrap<llvm::GlobalValue>(global_val);
    return gv->isDSOLocal() ? 1 : 0;
}

extern "C" void coblang_llvm_set_dso_local(LLVMValueRef global_val, LLVMBool is_local) {
    llvm::GlobalValue *gv = llvm::unwrap<llvm::GlobalValue>(global_val);
    gv->setDSOLocal(is_local != 0);
}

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

extern "C" void coblang_mlir_register_llvm_translations(MlirContext c_ctx) {
    mlir::DialectRegistry registry;
    mlir::registerBuiltinDialectTranslation(registry);
    mlir::registerLLVMDialectTranslation(registry);
    unwrap(c_ctx)->appendDialectRegistry(registry);
}

extern "C" void coblang_mlir_register_passes(void) {
    /* Passes are instantiated directly via `coblang_mlir_create_*_pass` below;
     * avoiding `registerAllPasses()` eliminates transitive linkage to 45+ unused dialects. */
}

extern "C" MlirPass coblang_mlir_create_canonicalizer_pass(void) {
    return wrap(mlir::createCanonicalizerPass().release());
}

extern "C" MlirPass coblang_mlir_create_cse_pass(void) {
    return wrap(mlir::createCSEPass().release());
}

extern "C" MlirPass coblang_mlir_create_sccp_pass(void) {
    return wrap(mlir::createSCCPPass().release());
}

extern "C" MlirPass coblang_mlir_create_scf_to_control_flow_pass(void) {
#if LLVM_VERSION_MAJOR >= 23
    return wrap(mlir::createSCFToControlFlowPass().release());
#else
    return wrap(mlir::createConvertSCFToCFPass().release());
#endif
}

extern "C" MlirPass coblang_mlir_create_arith_to_llvm_pass(void) {
    return wrap(mlir::createArithToLLVMConversionPass().release());
}

extern "C" MlirPass coblang_mlir_create_control_flow_to_llvm_pass(void) {
    return wrap(mlir::createConvertControlFlowToLLVMPass().release());
}

extern "C" MlirPass coblang_mlir_create_func_to_llvm_pass(void) {
    return wrap(mlir::createConvertFuncToLLVMPass().release());
}

extern "C" MlirPass coblang_mlir_create_finalize_memref_to_llvm_pass(void) {
    return wrap(mlir::createFinalizeMemRefToLLVMConversionPass().release());
}

extern "C" MlirPass coblang_mlir_create_reconcile_unrealized_casts_pass(void) {
    return wrap(mlir::createReconcileUnrealizedCastsPass().release());
}
