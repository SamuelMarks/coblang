/* SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception
 *
 * Thin C shim exposing `LLVM_VERSION_MAJOR` and inline target initialization macros
 * (`<llvm/Config/Targets.def>`) across LLVM/MLIR 20 and LLVM/MLIR 23.
 */

#include <llvm/Config/llvm-config.h>
#include <llvm-c/Target.h>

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
