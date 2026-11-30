/* SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception
 *
 * Thin C shim normalizing inline target initialization macros and MLIR 20 vs MLIR 23
 * TableGen C-API pass constructor names across LLVM/MLIR 20 and LLVM/MLIR 23.
 */

#include <llvm/Config/llvm-config.h>
#include <llvm-c/Target.h>
#include <mlir-c/Conversion.h>
#include <mlir-c/Pass.h>
#include <mlir-c/Transforms.h>

unsigned int coblang_llvm_compiled_major_version(void) {
    return (unsigned int)LLVM_VERSION_MAJOR;
}

void coblang_llvm_initialize_all_targets(void) {
    LLVMInitializeAllTargetInfos();
    LLVMInitializeAllTargets();
    LLVMInitializeAllTargetMCs();
    LLVMInitializeAllAsmParsers();
    LLVMInitializeAllAsmPrinters();
}

MlirPass coblang_mlir_create_canonicalizer_pass(void) {
#if LLVM_VERSION_MAJOR >= 23
    return mlirCreateTransformsCanonicalizerPass();
#else
    return mlirCreateTransformsCanonicalizer();
#endif
}

MlirPass coblang_mlir_create_cse_pass(void) {
#if LLVM_VERSION_MAJOR >= 23
    return mlirCreateTransformsCSEPass();
#else
    return mlirCreateTransformsCSE();
#endif
}

MlirPass coblang_mlir_create_sccp_pass(void) {
#if LLVM_VERSION_MAJOR >= 23
    return mlirCreateTransformsSCCPPass();
#else
    return mlirCreateTransformsSCCP();
#endif
}

MlirPass coblang_mlir_create_scf_to_control_flow_pass(void) {
#if LLVM_VERSION_MAJOR >= 23
    return mlirCreateConversionSCFToControlFlowPass();
#else
    return mlirCreateConversionSCFToControlFlow();
#endif
}

MlirPass coblang_mlir_create_arith_to_llvm_pass(void) {
    return mlirCreateConversionArithToLLVMConversionPass();
}

MlirPass coblang_mlir_create_control_flow_to_llvm_pass(void) {
    return mlirCreateConversionConvertControlFlowToLLVMPass();
}

MlirPass coblang_mlir_create_func_to_llvm_pass(void) {
    return mlirCreateConversionConvertFuncToLLVMPass();
}

MlirPass coblang_mlir_create_finalize_memref_to_llvm_pass(void) {
    return mlirCreateConversionFinalizeMemRefToLLVMConversionPass();
}

MlirPass coblang_mlir_create_reconcile_unrealized_casts_pass(void) {
#if LLVM_VERSION_MAJOR >= 23
    return mlirCreateConversionReconcileUnrealizedCastsPass();
#else
    return mlirCreateConversionReconcileUnrealizedCasts();
#endif
}
