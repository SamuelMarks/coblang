/* SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception
 *
 * Thin C++17 shim exposing `llvm::GlobalValue::{isDSOLocal,setDSOLocal}` to C/Rust FFI
 * across LLVM 20 and LLVM 23 without colliding with `<llvm-c/Core.h>` symbol names.
 */

#include <llvm-c/Core.h>
#include <llvm/IR/GlobalValue.h>
#include <llvm/IR/Value.h>

extern "C" LLVMBool coblang_llvm_is_dso_local(LLVMValueRef global_val) {
    const llvm::GlobalValue *gv = llvm::unwrap<llvm::GlobalValue>(global_val);
    return gv->isDSOLocal() ? 1 : 0;
}

extern "C" void coblang_llvm_set_dso_local(LLVMValueRef global_val, LLVMBool is_local) {
    llvm::GlobalValue *gv = llvm::unwrap<llvm::GlobalValue>(global_val);
    gv->setDSOLocal(is_local != 0);
}
