/* SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception */
/**
 * @file llvm_mlir_shim.c
 * @brief Thin C17 shim exposing `LLVM_VERSION_MAJOR` and inline target initialization macros
 * (`<llvm/Config/Targets.def>`) across LLVM/MLIR 20 and LLVM/MLIR 23.
 */

#include <llvm/Config/llvm-config.h>
#include <llvm-c/Target.h>

/**
 * @brief Returns the major version of the LLVM/MLIR C headers compiled into this FFI crate.
 * @return Compiled `LLVM_VERSION_MAJOR` integer (`20` or `23`).
 */
unsigned int coblang_llvm_compiled_major_version(void) {
    return (unsigned int)LLVM_VERSION_MAJOR;
}

/**
 * @brief Initializes target info, target machines, MC layers, asm parsers, and asm printers
 * for every architecture compiled into the linked LLVM distribution.
 */
void coblang_llvm_initialize_all_targets(void) {
    LLVMInitializeAllTargetInfos();
    LLVMInitializeAllTargets();
    LLVMInitializeAllTargetMCs();
    LLVMInitializeAllAsmParsers();
    LLVMInitializeAllAsmPrinters();
}
