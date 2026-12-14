# SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception
# Clean-room Homebrew formula for coblang (macOS arm64 & x86_64, Linuxbrew).

class Coblang < Formula
  desc "Memory-safe MLIR/LLVM native & WebAssembly COBOL-60..COBOL-2023 compiler"
  homepage "https://github.com/SamuelMarks/coblang"
  url "https://github.com/SamuelMarks/coblang/archive/refs/tags/v0.0.2.tar.gz"
  version "0.0.2"
  license "Apache-2.0" => { with: "LLVM-exception" }

  depends_on "rust" => :build
  depends_on "llvm@20"
  depends_on "zstd"

  def install
    llvm_prefix = Formula["llvm@20"].opt_prefix
    ENV["COBLANG_LLVM_VERSION"] = "20"
    ENV["MLIR_SYS_200_PREFIX"] = llvm_prefix.to_s
    ENV["LLVM_SYS_201_PREFIX"] = llvm_prefix.to_s
    ENV["TABLEGEN_200_PREFIX"] = llvm_prefix.to_s

    system "cargo", "build", "--release", "--locked", "--workspace", "--bins"
    system "cargo", "build", "--release", "--locked", "-p", "coblang-rt-abi", "--lib"

    %w[coblang cobc-shim cobcrun-shim gcobol-shim coblang-test coblang-bench coblang-wasm].each do |bin_name|
      bin.install "target/release/#{bin_name}" if File.exist?("target/release/#{bin_name}")
    end
    lib.install Dir["target/release/libcoblang_rt.*"]
    include.install Dir["crates/coblang-rt-abi/include/*"]
    (pkgshare/"copy").install Dir["crates/coblang-fileio/copy/*.cpy"]
    (pkgshare/"gdb").install "scripts/coblang_gdb.py", "scripts/coblang_lldb.py"
  end

  test do
    (testpath/"hello.cob").write <<~COBOL
      IDENTIFICATION DIVISION.
      PROGRAM-ID. HELLO.
      PROCEDURE DIVISION.
          DISPLAY "HELLOBREW".
          STOP RUN.
    COBOL
    system bin/"coblang", "-x", "-free", "-std=cobol2023", "hello.cob", "-o", "hello"
    assert_equal "HELLOBREW\n", shell_output("./hello")
  end
end
