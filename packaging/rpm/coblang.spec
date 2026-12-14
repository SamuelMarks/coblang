# SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception
Name:           coblang
Version:        0.0.2
Release:        1%{?dist}
Summary:        Memory-safe MLIR/LLVM native and WebAssembly COBOL-60..COBOL-2023 compiler
License:        Apache-2.0 WITH LLVM-exception
URL:            https://github.com/SamuelMarks/coblang
Source0:        %{url}/archive/v%{version}/%{name}-%{version}.tar.gz

BuildRequires:  cargo >= 1.85
BuildRequires:  rust >= 1.85
BuildRequires:  llvm-devel >= 20.0
BuildRequires:  mlir-devel >= 20.0
BuildRequires:  lld
BuildRequires:  zlib-devel
BuildRequires:  libzstd-devel

%description
Clean-room memory-safe COBOL-60 through COBOL-2023 compiler lowering through
MLIR 20/23 and LLVM 20/23 with a pure-Rust libcob/libgcobol-compatible runtime.

%prep
%autosetup

%build
export COBLANG_LLVM_VERSION=20
cargo build --release --locked --offline --workspace --bins
cargo build --release --locked --offline -p coblang-rt-abi --lib

%install
install -d %{buildroot}%{_bindir} %{buildroot}%{_libdir} %{buildroot}%{_includedir}
install -d %{buildroot}%{_datadir}/coblang/copy %{buildroot}%{_datadir}/coblang/gdb
install -m 0755 target/release/coblang target/release/cobc-shim target/release/cobcrun-shim target/release/gcobol-shim %{buildroot}%{_bindir}/
install -m 0644 target/release/libcoblang_rt.so target/release/libcoblang_rt.a %{buildroot}%{_libdir}/
install -m 0644 crates/coblang-rt-abi/include/* %{buildroot}%{_includedir}/
install -m 0644 crates/coblang-fileio/copy/*.cpy %{buildroot}%{_datadir}/coblang/copy/
install -m 0644 scripts/coblang_gdb.py scripts/coblang_lldb.py %{buildroot}%{_datadir}/coblang/gdb/

%files
%license LICENSE-APACHE
%doc README.md ARCHITECTURE.md USAGE.md BENCHMARKS.md
%{_bindir}/coblang
%{_bindir}/cobc-shim
%{_bindir}/cobcrun-shim
%{_bindir}/gcobol-shim
%{_libdir}/libcoblang_rt.*
%{_includedir}/libcob.h
%{_includedir}/*.cpy
%{_datadir}/coblang/
