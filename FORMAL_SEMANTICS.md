# Formal Semantics & Core Lowering Invariants of `coblang`

This document specifies the formal mathematical models, memory-layout equations, fixed-point rounding operators, and control-flow lowering invariants implemented in `coblang`. It serves both as an authoritative specification for compiler contributors (`crates/coblang-*`) and as the formal companion to [`ARCHITECTURE.md`](ARCHITECTURE.md) and [`EVALUATION_METHODOLOGY.md`](EVALUATION_METHODOLOGY.md).

---

## 1. Provenance-Preserving Two-Phase Source-Text Algebra (`coblang-diag`, `coblang-pp`)

Let $\mathcal{F} = \{f_0, f_1, \dots, f_k\}$ be the indexed set of source files and copybooks (`FileId`). Each token $t \in \mathcal{T}$ carries a 4-tuple provenance span:

$$\mathrm{span}(t) = (\mathrm{file} \in \mathrm{FileId},\; b_{\mathrm{start}} \in \mathbb{N},\; b_{\mathrm{len}} \in \mathbb{N},\; e \in \mathrm{ExpansionId})$$

where `ExpansionId` forms a rooted tree $(E, \mathrm{parent}, e_{\mathrm{root}} = 0)$ with edge labels $\kappa \in \{\mathsf{Copybook}, \mathsf{ReplaceStmt}, \mathsf{CdfDefine}, \mathsf{CdfCond}, \mathsf{ExecSql}, \mathsf{ExecCics}\}$ after input transcoding from `CodepageId` into canonical UTF-8.

### Two-Phase Rewrite Composition
Per ISO/IEC 1989:2023 §7, source manipulation is **not** a single macro pass; it is the strict sequential composition:

$$\mathcal{S}_{\mathrm{expanded}} = \Phi_{\mathrm{REPLACE}}(\Phi_{\mathrm{CDF}}(\Phi_{\mathrm{COPY}}(\mathcal{S}_{\mathrm{raw}})))$$

1. **Reference-Format Projection**: For `SourceFormat::Fixed` with text margin $M$ (default $M = 72$) and tab stop $W$ (default $W = 8$), each physical line $\ell$ is projected onto `(Seq[1..6], Ind[7], AreaA[8..11], AreaB[12..M])` while maintaining an injective byte-offset map $\pi_\ell : \mathrm{Col} \longrightarrow \mathrm{ByteOffset}$ so diagnostics point to pre-tab raw bytes.
2. **Pseudo-Text Equivalence (`==...==`)**: Two token sequences $\alpha = (u_1, \dots, u_m)$ and $\beta = (v_1, \dots, v_m)$ match under COBOL text-word equivalence ($\alpha \equiv_{\mathrm{cob}} \beta$) iff $m$ is equal after eliding separator spaces, comments, and blank lines, and $\forall i \in [1, m]$, $\mathrm{fold}(u_i) = \mathrm{fold}(v_i)$ (preserving literal case while case-folding COBOL words).

---

## 2. Hierarchical Storage Layout, Aliasing, & `OCCURS DEPENDING ON` (`coblang-sema/src/layout.rs`)

A COBOL record hierarchy (`01` root with children at normalized levels `02..49`, plus `66 RENAMES` and `88` conditions) is a tree of storage descriptors.

### 2.1 Static Alignment, Target-Parameterized Pointer Widths, `.bss` Splitting, & Zero-Copy Aliasing
For an elementary item $x$ with byte width $w(x)$ and alignment requirement $a(x) \in \{1, 2, 4, 8, 16\}$ (`required_type_alignment`, induced by `SYNCHRONIZED`, `DialectConfig::binary_size_policy`, and 128-bit `FloatBinary`/`FloatDecimal`/wide `BinaryInt` items), its aligned offset relative to current cursor $c$ is:

$$\mathrm{align}(c, a) = \mathrm{ceil}(c / a) \cdot a, \qquad \mathrm{slack}(c, a) = \mathrm{align}(c, a) - c$$

- **Target Data-Model & Endianness Parameterization (`TargetDataModel`, `TargetEndianness`)**: For target $\tau \in \{\mathsf{Ilp32}, \mathsf{Lp64}, \mathsf{Llp64}\}$ and endianness $\varepsilon \in \{\mathsf{Little}, \mathsf{Big}\}$, pointer-backed elementary items (`USAGE POINTER`, `PROGRAM-POINTER`, `USAGE INDEX`) have width $w_{\mathrm{ptr}}(\tau) = 4$ under `TargetDataModel::Ilp32` (`i686`, `armv7`, `wasm32-*`) and $w_{\mathrm{ptr}}(\tau) = 8$ under `Lp64` / `Llp64` (`x86_64`, `aarch64`, big-endian `s390x`/`powerpc64`, `powerpc64le`, `riscv64gc`, `wasm64-unknown-unknown`), while C `SIGNED-LONG` / `UNSIGNED-LONG` items have width $w_{\mathrm{long}}(\tau) = 4$ on `Ilp32 | Llp64` and $8$ on `Lp64`. On $\varepsilon = \mathsf{Big}$ (`s390x`, `powerpc64`), `USAGE BINARY` (`COMP` / `COMP-4`) and `COMP-5` coincide in native big-endian byte order, eliding `llvm.intr.bswap`.
- **Uniform `.bss` Decomposition (`RootInitStrategy::UniformFillBss`)**: For any root `01`/`77` storage image $B_R \in \{0,\dots,255\}^{w(R)}$, if $w(R) > 1024$ (`MIN_UNIFORM_FILL_BSS_BYTES`) and $\exists b_0 \in \{0,\dots,255\}$ such that $\forall i \in [0, w(R)),\; B_R[i] = b_0$, `storage_init.rs` replaces the static `.data` payload with a `zeroinitializer` `.bss` symbol paired with an entry `llvm.intr.memset(R, b_0, w(R))` (lowering to a single WebAssembly `memory.fill` instruction when $b_0 \neq 0$, and a zero-cost no-op when $b_0 = 0$ on linear memory).
- **`REDEFINES` Invariant**: If entry $y$ specifies `REDEFINES` $x$, then $\mathrm{offset}(y) = \mathrm{offset}(x)$, and the parent cursor advances to $\max(\mathrm{end}(x), \mathrm{end}(y))$ under permissive `Dialect::Gnu` (or rejects $w(y) > w(x)$ on `01`/subordinate levels according to `DialectConfig`). Neither `REDEFINES` nor `66 RENAMES a THRU b` allocates backing bytes; both compile to zero-copy `cobol.field_view` slices $[\mathrm{offset}(a), \mathrm{end}(b))$ over the enclosing record buffer.

### 2.2 Complex `OCCURS DEPENDING ON` (`ODO`) Address & Length Equations
Let an access path (`HirPlace`) traverse $d$ table dimensions with 1-based subscripts $(i_1, \dots, i_d)$. In simple ISO `ODO`, element strides $s_k$ are compile-time constants and only the table's upper bound $N_{\mathrm{odo}}$ is dynamic:

$$\mathrm{addr}_{\mathrm{simple}}(B, o_0, \vec{i}) = B + o_0 + \sum_{k=1}^{d} (i_k - 1) \cdot s_k, \qquad \mathrm{valid\;iff\;} \forall k:\; 1 \le i_k \le N_k$$

Under `OdoComplexity::ComplexAllowed` (subordinate item following a variably-located `ODO` table or nested `ODO`), the byte size of group $G$ parameterized by runtime `ODO` object values $\vec{v}$ is a linear combination:

$$\mathrm{size}(G, \vec{v}) = C_0 + \sum_{j=1}^{r} C_j \cdot \mathrm{clamp}(v_j, L_j, U_j)$$

which `coblang-mlir` lowers directly into SSA `arith.muli` / `arith.addi` expressions feeding `cobol.field_view`.

---

## 3. Exact 38/76-Digit Fixed-Point Algebra & ISO 2023 Rounding (`coblang-decimal`)

### 3.1 Representation & Intermediate Precision
Every numeric decimal value is represented in `FixedDecimal` as $(m, s)$ where:

$$\mathrm{val}(m, s) = m \cdot 10^{-s}, \qquad m \in \mathrm{SignedInt256} \;(|m| < 2^{256} \approx 1.1579 \cdot 10^{77}), \quad s \in [-38, 38]$$

Because $10^{76} < 2^{256}$, the product of any two 38-digit COBOL operands ($|m_1|, |m_2| < 10^{38} \implies |m_1 \cdot m_2| < 10^{76}$) and power-of-10 scale alignment ($|m_1 \cdot 10^{\Delta s}| < 10^{76}$ for $\Delta s \le 38$) execute **exact, overflow-free, zero-heap-allocation arithmetic** in 4 limb words (`[u64; 4]`).

### 3.2 Soundness of the `Bits64` / `Bits128` / `Bits256` MLIR Fast-Paths (`fast_decimal.rs` & `opt_fastpath.rs`)
Since $2^{63} - 1 \approx 9.2233 \cdot 10^{18} > 10^{18} - 1$, $2^{127} - 1 \approx 1.7014 \cdot 10^{38} > 10^{37} - 1$, and $2^{255} - 1 \approx 5.7896 \cdot 10^{76} > 10^{75} - 1$, `FastNumericWidth::from_max_digits` partitions statically bounded signed decimal intermediates into three exact SSA integer domains: `Bits64` ($0 \le P \le 18$), `Bits128` ($19 \le P \le 37$), and `Bits256` ($38 \le P \le 75$).
- On `wasm32-*` and native 64-bit targets alike, keeping $P \le 18$ intermediates in `Bits64` executes arithmetic directly in single hardware / WASM `i64` registers with `@llvm.s{add,sub,mul}.with.overflow` checks.
- For unsigned `i128` rescaling by $D = 10^k$ ($1 \le k \le 38$), `emit_udiv_rem_u128_by_pow10` decomposes $k = \sum_j s_j$ ($1 \le s_j \le 9$) into chained 64-bit constant-divisor short-division stages over 32-bit limbs, computing exact $(Q, R) = (\lfloor x / 10^k \rfloor,\; x \bmod 10^k)$ via native 64-bit magic-multiply reciprocals without emitting `__udivti3` / `__umodti3` software division libcalls on `wasm32`. Under `DecimalOutlineDigitThreshold`, `-O1`/`-O2`/`-Os`/`-Oz` deduplicate $P > 18$ pack/unpack and `div_rem_pow10_rounded` operations into module-internal helpers while `-O3` inlines them directly.

### 3.3 Formal Definition of All 8 ISO/IEC 1989:2023 Rounding Modes
When rescaling exact signed value $x = \mathrm{sgn}(x) \cdot ((Q \cdot D + R) / D)$ by positive divisor $D = 10^k$ ($Q \ge 0$, $0 \le R < D$), the rounded magnitude $Q'$ under `RoundingMode` $\mu$ is:

| ISO 2023 Mode (`RoundingMode`) | Magnitude Rule $Q'(Q, R, D, \mathrm{sgn})$ |
| :--- | :--- |
| `Truncation` | $Q$ |
| `AwayFromZero` | $Q + \mathbb{I}[R > 0]$ |
| `NearestAwayFromZero` (default `ROUNDED`) | $Q + \mathbb{I}[2R \ge D]$ |
| `NearestEven` | $Q + \mathbb{I}[2R > D \;\lor\; (2R = D \land Q \equiv 1 \pmod 2)]$ |
| `NearestTowardZero` | $Q + \mathbb{I}[2R > D]$ |
| `TowardGreater` ($+\infty$) | $Q + \mathbb{I}[R > 0 \land \mathrm{sgn} > 0]$ |
| `TowardLesser` ($-\infty$) | $Q + \mathbb{I}[R > 0 \land \mathrm{sgn} < 0]$ |
| `Prohibited` | $Q$ if $R = 0$; raises `SizeErrorStatus::Overflowed` (`EC-SIZE-TRUNCATION`) if $R > 0$ |

Post-rounding target storage check: if $Q' \ge 10^{p_{\mathrm{target}}}$ (where $p_{\mathrm{target}} \in [1, 38]$ is the target `PICTURE` digit count under `TruncateToPic`), `ON SIZE ERROR` fires and the destination buffer remains **unmodified** per standard atomic target semantics.

---

## 4. Operational Semantics of `PERFORM ... THRU`, Fallthrough, & `ALTER` (`cfg_perform.rs`)

Let a `PROCEDURE DIVISION` consist of an ordered sequence of paragraphs $P_0, P_1, \dots, P_{n-1}$. Unlike structured functions, each paragraph $P_i$ has **two** outgoing control edges at its epilogue:
1. If an active `PERFORM` range ends at $P_i$, control returns to the caller's continuation site $C_k$.
2. Otherwise, control **falls through sequentially** to $P_{i+1}$ (or implicit `GOBACK` after $P_{n-1}$).

### 4.1 Continuation-Slot & Hybrid Stack Machine
`coblang-mlir/src/cfg_perform.rs` lowers non-recursive / non-overlapping `PERFORM P_a THRU P_b` at call site $k$ with **zero heap allocation**:
- Each paragraph $P_b$ that appears as the range end of $M_b \ge 1$ `PERFORM` sites is assigned a local integer continuation slot $\sigma_b \in \{0, 1, \dots, M_b\}$ (`0` = inactive / fallthrough).
- Before branching to $P_a$, site $k$ stores $\sigma_b \leftarrow k$.
- At the epilogue of $P_b$:
  - Under **`PerformReturnStyle::OsVsContinuation`** (IBM OS/VS semantics): read $c \leftarrow \sigma_b$; if $c > 0$, reset $\sigma_b \leftarrow 0$ and `cf.switch` to return label $L_c$; else fall through to $P_{b+1}$.
  - Under **`PerformReturnStyle::IsoStack`** (ISO 2023 / recursive stack semantics): push frame $(b, k)$ onto a stack-allocated `PerformStack` $\Sigma$; at the epilogue of $P_i$, inspect $\mathrm{top}(\Sigma)$ — iff $\mathrm{top}(\Sigma).\mathrm{end\_para} = i$, pop $\Sigma$ and dispatch to $L_k$; else fall through to $P_{i+1}$.
- **`ALTER P_x TO PROCEED TO P_y`**: Paragraph $P_x$ (an alterable unconditional `GO TO` paragraph) holds a mutable target index $\alpha_x$ initialized to its syntactic target; `ALTER` assigns $\alpha_x \leftarrow y$, and $P_x$ dispatches via `cf.switch(%alpha_x)` in $O(1)$ time without indirect code modification.

### 4.2 Static Single-Exit Paragraph & Bounded `THRU` Range Promotion (`passes/promote_perform.rs`)
Let $G_{\mathrm{proc}} = (V, E_{\mathrm{perf}})$ be a program's intra-unit paragraph `PERFORM` call graph. A paragraph $P_i \in V$ belongs to `PromotablePerformPlan::promotable` iff:
1. $P_i$'s body contains no `GO TO`, `ALTER`, `EXIT SECTION`, or inverted/unbounded `PERFORM`, and $P_i$ is never the subject or target of `ALTER`; and
2. $P_i$ lies on no directed cycle in $G_{\mathrm{proc}}$ (preventing unbounded recursion without `PerformStack`), and every transitive paragraph callee of $P_i$ also satisfies (1)–(2).

Every verified single-paragraph `PERFORM P_i` ($a = b = i$) and bounded multi-paragraph range `PERFORM P_a THRU P_b` ($a \le b < a + 16$, `MAX_PROMOTED_THRU_PARAS = 16`, where $\forall k \in [a, b],\; P_k \in \mathrm{PromotablePerformPlan::promotable}$ and the program does not require mutable OS/VS continuation slots) lowers directly to structured `func.call @__cobol_proc_<prog>_<k>() -> i32` chains, bypassing continuation-slot writes and dispatcher switches (while non-promoted `PERFORM` ranges on `wasm32-*` execute inside an intra-function `cf.switch` / `br_table` loop). Furthermore, when a promoted `func.call @__cobol_proc_<prog>_<j>()` occurs in tail position immediately preceding `return` inside `@__cobol_proc_<prog>_<i>` (with matching signature `() -> i32` and zero escaping local `alloca`s), `lower_to_llvm.rs` annotates the call `musttail` / `tail`, which LLVM lowers to WebAssembly `return_call` under `+tail-call` — guaranteeing $O(1)$ VM call-frame depth across arbitrarily deep promoted `PERFORM` chains.

---

## 5. Page-Level `COBLWAL1` Undo Journaling & Cross-Process Cache Coherence (`coblang-isam`)

Let an indexed B+Tree file consist of 4096-byte CRC32-checked pages $P_0, P_1, \dots, P_{N-1}$ with monotonic header generation $g \in \mathrm{WalGeneration}$ ($g \ge 1$).
1. **Before-Image Idempotence (`WalJournal`)**: Within an active transaction starting at $(g_0, N_0)$, the first mutation to any page $p$ appends frame $(p, \mathrm{crc32}(B_p^{\mathrm{old}}), B_p^{\mathrm{old}})$ to `<file>.wal` ($p \in \mathcal{D}$, $|\mathcal{D}| \le N_{\mathrm{dirty}}$); subsequent mutations to $p$ in the same transaction skip journaling.
2. **Atomic `COMMIT` vs. `ROLLBACK`**: `COMMIT` flushes dirty pages, advances $g \leftarrow g_0 + 1$, checkpoints `<file>.wal`, and releases held `RecordLockSlotOffset` byte-range locks in $O(|\mathcal{D}|)$ I/O; `ROLLBACK` replays frames in reverse order, truncates length to $4096 \cdot N_0$, restores $g_0$, invalidates `CleanPageLruCache`, and releases locks in $O(|\mathcal{D}|)$ I/O.
3. **Cross-Process Cache Coherence**: Under shared `LockMode::{Automatic, Manual}`, any reader observing $g_{\mathrm{disk}} \neq g_{\mathrm{cached}}$ invalidates its local `CleanPageLruCache` before serving internal/leaf lookups.
