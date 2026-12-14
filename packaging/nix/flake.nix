# SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception
{
  description = "coblang: clean-room MLIR/LLVM native & WebAssembly COBOL-60..COBOL-2023 compiler";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
  };

  outputs = { self, nixpkgs }:
    let
      systems = [ "x86_64-linux" "aarch64-linux" "x86_64-darwin" "aarch64-darwin" ];
      forAllSystems = nixpkgs.lib.genAttrs systems;
    in
    {
      packages = forAllSystems (system:
        let
          pkgs = import nixpkgs { inherit system; };
          llvmPkgs = pkgs.llvmPackages_20;
        in
        {
          default = pkgs.rustPlatform.buildRustPackage {
            pname = "coblang";
            version = "0.0.2";
            src = ../..;
            cargoLock.lockFile = ../../Cargo.lock;
            nativeBuildInputs = [ llvmPkgs.llvm llvmPkgs.mlir llvmPkgs.lld pkgs.pkg-config ];
            buildInputs = [ llvmPkgs.llvm llvmPkgs.mlir pkgs.zlib pkgs.zstd ];
            COBLANG_LLVM_VERSION = "20";
            MLIR_SYS_200_PREFIX = "${llvmPkgs.mlir.dev}";
            LLVM_SYS_201_PREFIX = "${llvmPkgs.llvm.dev}";
            TABLEGEN_200_PREFIX = "${llvmPkgs.llvm.dev}";
            postInstall = ''
              mkdir -p $out/include $out/share/coblang/copy $out/share/coblang/gdb
              cp crates/coblang-rt-abi/include/* $out/include/
              cp crates/coblang-fileio/copy/*.cpy $out/share/coblang/copy/
              cp scripts/coblang_gdb.py scripts/coblang_lldb.py $out/share/coblang/gdb/
            '';
            meta = {
              description = "Memory-safe MLIR/LLVM COBOL-60..COBOL-2023 compiler";
              homepage = "https://github.com/SamuelMarks/coblang";
              license = pkgs.lib.licenses.asl20LLVM;
            };
          };
        });
    };
}
