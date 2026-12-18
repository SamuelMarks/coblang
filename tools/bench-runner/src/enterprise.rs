//! Enterprise-scale compilation, external `SORT` spill, and multi-process `ISAM` WAL stress suite (`--tier=enterprise`).

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use coblang_common::{CoblangError, Result, TargetOsFamily};

use crate::domain::{
    BenchmarkWorkloadRow, ByteSize, CompilerModeMetrics, Microseconds, OracleSlotState,
};
use crate::ports::BenchmarkFsPort;

/// Canonical stem for the `250,000`-LOC nested-copybook batch compilation stress workload.
pub const STRESS_01_STEM: &str = "stress_01_250k_loc_copybook_batch";

/// Canonical stem for the `4`-process concurrent `ISAM` WAL contention & durability stress workload.
pub const STRESS_02_STEM: &str = "stress_02_multiprocess_isam_wal";

/// Canonical stem for the bounded-memory (`COB_SORT_MEMORY=4194304`) external `SORT` spill-merge stress workload.
pub const STRESS_03_STEM: &str = "stress_03_external_sort_spill";

/// Bounded sort-memory ceiling (`4 MiB` = `4,194,304` bytes) forcing multi-run external k-way spill-merge.
pub const ENTERPRISE_SORT_MEMORY_BYTES: &str = "4194304";

/// Minimum permitted expanded LOC target (`1,000` lines) for [`EnterpriseLocTarget`].
pub const MIN_ENTERPRISE_LOC_TARGET: u32 = 1_000;

/// Maximum permitted expanded LOC target (`1,000,000` lines) for [`EnterpriseLocTarget`].
pub const MAX_ENTERPRISE_LOC_TARGET: u32 = 1_000_000;

/// Validated expanded lines-of-code target for `stress_01_250k_loc_copybook_batch`.
#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EnterpriseLocTarget(
    /// Target expanded lines of COBOL source (`1_000..=1_000_000`).
    u32,
);

impl EnterpriseLocTarget {
    /// Default `250,000`-LOC enterprise compilation scale.
    pub const DEFAULT_250K: Self = Self(250_000);

    /// Validates and constructs an [`EnterpriseLocTarget`].
    ///
    /// # Arguments
    ///
    /// * `raw` - Requested expanded line count (`1_000..=1_000_000`).
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidDomainValue`] if `raw` falls outside `MIN_ENTERPRISE_LOC_TARGET..=MAX_ENTERPRISE_LOC_TARGET`.
    pub fn try_new(raw: u32) -> Result<Self> {
        if !(MIN_ENTERPRISE_LOC_TARGET..=MAX_ENTERPRISE_LOC_TARGET).contains(&raw) {
            return Err(CoblangError::InvalidDomainValue {
                domain_type: "EnterpriseLocTarget",
                value: raw.to_string(),
                reason: format!(
                    "enterprise LOC target must be in {MIN_ENTERPRISE_LOC_TARGET}..={MAX_ENTERPRISE_LOC_TARGET}"
                ),
            });
        }
        Ok(Self(raw))
    }

    /// Returns the underlying `u32` expanded line target.
    #[must_use]
    pub const fn get(self) -> u32 {
        self.0
    }
}

/// Companion copybook file staged alongside enterprise `.cob` workloads in every compiler slot sandbox.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnterpriseCompanionFile {
    /// Filename inside the slot directory (e.g. `"ent_leaf.cpy"`).
    pub file_name: String,
    /// Raw UTF-8 copybook contents.
    pub contents: Vec<u8>,
}

/// Materialized enterprise suite directory, expanded `stress_01` LOC count, and companion copybooks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MaterializedEnterpriseSuite {
    /// Directory containing generated `.cob` files.
    pub suite_dir: PathBuf,
    /// Exact expanded COBOL line count generated for `stress_01_250k_loc_copybook_batch`.
    pub expanded_stress_01_loc: u64,
    /// Companion `.cpy` copybooks staged into every compiler slot sandbox.
    pub companion_files: Vec<EnterpriseCompanionFile>,
}

/// Generates clean-room Apache-2.0 nested copybooks and multi-program source for `stress_01_250k_loc_copybook_batch`.
///
/// # Arguments
///
/// * `target_loc` - Desired expanded COBOL line count (`>= 1_000`, `250_000` by default).
#[must_use]
pub fn generate_stress_01_copybook_batch(
    target_loc: EnterpriseLocTarget,
) -> (String, Vec<EnterpriseCompanionFile>, u64) {
    let leaf_stmt_lines: u32 = 100;
    let mut leaf =
        String::from("      *> SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception\n");
    for idx in 1..=leaf_stmt_lines {
        let delta = (idx % 7) + 1;
        let _ignored = writeln!(leaf, "           ADD {delta} TO :PFX:-ACC.");
    }
    let leaf_total_lines = u64::from(leaf_stmt_lines) + 1;

    let mid_copies: u32 = 25;
    let mut mid =
        String::from("      *> SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception\n");
    for _ in 0..mid_copies {
        mid.push_str("           COPY ent_leaf.\n");
    }
    let expanded_per_mid = u64::from(mid_copies).saturating_mul(leaf_total_lines) + 1;

    let subprog_count: u32 = 10;
    let target_u64 = u64::from(target_loc.get());
    let per_sub_target = target_u64.div_ceil(u64::from(subprog_count));
    let mid_per_sub_u64 = per_sub_target.div_ceil(expanded_per_mid).max(1);
    let mid_per_sub = u32::try_from(mid_per_sub_u64).unwrap_or(10);

    let mut cob =
        String::from("      *> SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception\n");
    let mut base_lines: u64 = 1;

    for p_idx in 1..=subprog_count {
        let _ignored = writeln!(
            cob,
            "       IDENTIFICATION DIVISION.\n\
                    PROGRAM-ID. ENT-SUB-{p_idx:02}.\n\
                    DATA DIVISION.\n\
                    WORKING-STORAGE SECTION."
        );
        base_lines += 4;
        for b_idx in 1..=mid_per_sub {
            let _ignored = writeln!(
                cob,
                "       01 WS-B{b_idx:02}-REC.\n\
                        05 WS-B{b_idx:02}-ACC PIC S9(11) COMP-5 VALUE 0."
            );
            base_lines += 2;
        }
        let _ignored = writeln!(
            cob,
            "       LINKAGE SECTION.\n\
                    01 LK-TOTAL PIC S9(15) COMP-5.\n\
                    PROCEDURE DIVISION USING LK-TOTAL."
        );
        base_lines += 3;
        for b_idx in 1..=mid_per_sub {
            let _ignored = writeln!(
                cob,
                "           COPY ent_mid REPLACING ==:PFX:== BY ==WS-B{b_idx:02}==.\n\
                        ADD WS-B{b_idx:02}-ACC TO LK-TOTAL."
            );
            base_lines += 1;
        }
        let _ignored = writeln!(
            cob,
            "           GOBACK.\n\
                    END PROGRAM ENT-SUB-{p_idx:02}."
        );
        base_lines += 2;
    }

    cob.push_str(
        "       IDENTIFICATION DIVISION.\n\
                PROGRAM-ID. ENT-BATCH-MAIN.\n\
                DATA DIVISION.\n\
                WORKING-STORAGE SECTION.\n\
                01 WS-GRAND-TOTAL PIC S9(15) COMP-5 VALUE 0.\n\
                01 WS-DISP-TOTAL  PIC 9(15) VALUE 0.\n\
                PROCEDURE DIVISION.\n",
    );
    base_lines += 7;
    for p_idx in 1..=subprog_count {
        let _ignored = writeln!(
            cob,
            "           CALL \"ENT-SUB-{p_idx:02}\" USING WS-GRAND-TOTAL."
        );
        base_lines += 1;
    }
    cob.push_str(
        "           MOVE WS-GRAND-TOTAL TO WS-DISP-TOTAL.\n\
                DISPLAY \"STRESS_01_250K_OK TOTAL=\" WS-DISP-TOTAL.\n\
                STOP RUN.\n\
                END PROGRAM ENT-BATCH-MAIN.\n",
    );
    base_lines += 4;

    let total_mid_inclusions = u64::from(subprog_count).saturating_mul(u64::from(mid_per_sub));
    let expanded_loc =
        base_lines.saturating_add(total_mid_inclusions.saturating_mul(expanded_per_mid));
    let companions = vec![
        EnterpriseCompanionFile {
            file_name: String::from("ent_leaf.cpy"),
            contents: leaf.into_bytes(),
        },
        EnterpriseCompanionFile {
            file_name: String::from("ent_mid.cpy"),
            contents: mid.into_bytes(),
        },
    ];
    (cob, companions, expanded_loc)
}

/// Clean-room Apache-2.0 `4`-process concurrent `LOCK MODE IS AUTOMATIC` `ISAM` WAL contention COBOL template.
const STRESS_02_COBOL_SOURCE: &str = "      *> SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception\n\
               IDENTIFICATION DIVISION.\n\
               PROGRAM-ID. STRESS-02-ISAM-WAL.\n\
               ENVIRONMENT DIVISION.\n\
               INPUT-OUTPUT SECTION.\n\
               FILE-CONTROL.\n\
                   SELECT ACCT-FILE ASSIGN TO \"ent_isam_wal.dat\"\n\
                       ORGANIZATION IS INDEXED\n\
                       ACCESS MODE IS DYNAMIC\n\
                       RECORD KEY IS ACCT-ID\n\
                       LOCK MODE IS AUTOMATIC\n\
                       FILE STATUS IS FS-CODE.\n\
                   SELECT DONE-FILE ASSIGN TO WS-DONE-NAME\n\
                       ORGANIZATION IS LINE SEQUENTIAL\n\
                       FILE STATUS IS DONE-FS.\n\
               DATA DIVISION.\n\
               FILE SECTION.\n\
               FD ACCT-FILE.\n\
               01 ACCT-REC.\n\
                   05 ACCT-ID  PIC 9(4).\n\
                   05 ACCT-BAL PIC 9(8).\n\
               FD DONE-FILE.\n\
               01 DONE-REC PIC X(8).\n\
               WORKING-STORAGE SECTION.\n\
               01 FS-CODE       PIC X(2) VALUE SPACES.\n\
               01 DONE-FS       PIC X(2) VALUE SPACES.\n\
               01 WS-ARG        PIC X(16) VALUE SPACES.\n\
               01 WS-SELF-EXE   PIC X(256) VALUE SPACES.\n\
               01 WS-CMD        PIC X(320) VALUE SPACES.\n\
               01 WS-DONE-NAME  PIC X(32) VALUE SPACES.\n\
               01 WS-IDX        PIC 9(4) VALUE 0.\n\
               01 WS-ROUND      PIC 9(4) VALUE 0.\n\
               01 WS-RETRY      PIC 9(5) VALUE 0.\n\
               01 WS-SUM        PIC 9(10) VALUE 0.\n\
               01 WS-READY-CNT  PIC 9(2) VALUE 0.\n\
               01 WS-SYS-RC     PIC S9(9) COMP-5 VALUE 0.\n\
               PROCEDURE DIVISION.\n\
               MAIN-ENTRY.\n\
                   ACCEPT WS-ARG FROM COMMAND-LINE.\n\
                   IF WS-ARG NOT = SPACES\n\
                       PERFORM RUN-WORKER\n\
                       STOP RUN\n\
                   END-IF.\n\
                   PERFORM INIT-ACCOUNTS.\n\
                   ACCEPT WS-SELF-EXE FROM ENVIRONMENT \"COBLANG_BENCH_SELF_EXE\".\n\
                   IF WS-SELF-EXE = SPACES\n\
                       MOVE \"./workload_o2\" TO WS-SELF-EXE\n\
                   END-IF.\n\
                   PERFORM SPAWN-FOUR-WORKERS.\n\
                   PERFORM WAIT-FOUR-WORKERS.\n\
                   PERFORM VERIFY-TOTAL.\n\
                   STOP RUN.\n\
               INIT-ACCOUNTS.\n\
                   PERFORM VARYING WS-IDX FROM 1 BY 1 UNTIL WS-IDX > 4\n\
                       MOVE SPACES TO WS-DONE-NAME\n\
                       STRING \"ent_w\" WS-IDX(4:1) \".done\" DELIMITED BY SIZE\n\
                           INTO WS-DONE-NAME\n\
                       OPEN OUTPUT DONE-FILE\n\
                       CLOSE DONE-FILE\n\
                   END-PERFORM.\n\
                   OPEN OUTPUT ACCT-FILE.\n\
                   PERFORM VARYING WS-IDX FROM 1 BY 1 UNTIL WS-IDX > 16\n\
                       MOVE WS-IDX TO ACCT-ID\n\
                       MOVE 1000 TO ACCT-BAL\n\
                       WRITE ACCT-REC\n\
                   END-PERFORM.\n\
                   CLOSE ACCT-FILE.\n\
               SPAWN-FOUR-WORKERS.\n\
                   PERFORM VARYING WS-IDX FROM 1 BY 1 UNTIL WS-IDX > 4\n\
                       MOVE SPACES TO WS-CMD\n\
                       STRING WS-SELF-EXE DELIMITED BY SPACE\n\
                           \" W\" WS-IDX(4:1) \" &\" DELIMITED BY SIZE\n\
                           INTO WS-CMD\n\
                       CALL \"SYSTEM\" USING WS-CMD GIVING WS-SYS-RC\n\
                   END-PERFORM.\n\
               WAIT-FOUR-WORKERS.\n\
                   MOVE 0 TO WS-READY-CNT.\n\
                   PERFORM UNTIL WS-READY-CNT = 4\n\
                       MOVE 0 TO WS-READY-CNT\n\
                       PERFORM VARYING WS-IDX FROM 1 BY 1 UNTIL WS-IDX > 4\n\
                           MOVE SPACES TO WS-DONE-NAME\n\
                           STRING \"ent_w\" WS-IDX(4:1) \".done\" DELIMITED BY SIZE\n\
                               INTO WS-DONE-NAME\n\
                           OPEN INPUT DONE-FILE\n\
                           IF DONE-FS = \"00\"\n\
                               MOVE SPACES TO DONE-REC\n\
                               READ DONE-FILE\n\
                                   AT END CONTINUE\n\
                               END-READ\n\
                               IF DONE-REC(1:2) = \"OK\"\n\
                                   ADD 1 TO WS-READY-CNT\n\
                               END-IF\n\
                               CLOSE DONE-FILE\n\
                           END-IF\n\
                       END-PERFORM\n\
                   END-PERFORM.\n\
               RUN-WORKER.\n\
                   OPEN I-O ACCT-FILE.\n\
                   PERFORM VARYING WS-ROUND FROM 1 BY 1 UNTIL WS-ROUND > 25\n\
                       PERFORM VARYING WS-IDX FROM 1 BY 1 UNTIL WS-IDX > 16\n\
                           MOVE WS-IDX TO ACCT-ID\n\
                           PERFORM UPDATE-ONE-ACCOUNT\n\
                       END-PERFORM\n\
                   END-PERFORM.\n\
                   CLOSE ACCT-FILE.\n\
                   MOVE SPACES TO WS-DONE-NAME.\n\
                   STRING \"ent_w\" WS-ARG(2:1) \".done\" DELIMITED BY SIZE\n\
                       INTO WS-DONE-NAME.\n\
                   OPEN OUTPUT DONE-FILE.\n\
                   MOVE \"OK\" TO DONE-REC.\n\
                   WRITE DONE-REC.\n\
                   CLOSE DONE-FILE.\n\
               UPDATE-ONE-ACCOUNT.\n\
                   PERFORM VARYING WS-RETRY FROM 1 BY 1 UNTIL WS-RETRY > 5000\n\
                       READ ACCT-FILE\n\
                       IF FS-CODE = \"00\"\n\
                           ADD 10 TO ACCT-BAL\n\
                           REWRITE ACCT-REC\n\
                           IF FS-CODE = \"00\"\n\
                               EXIT PARAGRAPH\n\
                           END-IF\n\
                       END-IF\n\
                   END-PERFORM.\n\
               VERIFY-TOTAL.\n\
                   MOVE 0 TO WS-SUM.\n\
                   OPEN INPUT ACCT-FILE.\n\
                   PERFORM VARYING WS-IDX FROM 1 BY 1 UNTIL WS-IDX > 16\n\
                       MOVE WS-IDX TO ACCT-ID\n\
                       READ ACCT-FILE\n\
                       IF FS-CODE = \"00\"\n\
                           ADD ACCT-BAL TO WS-SUM\n\
                       END-IF\n\
                   END-PERFORM.\n\
                   CLOSE ACCT-FILE.\n\
                   DISPLAY \"STRESS_02_ISAM_WAL_OK TOTAL=\" WS-SUM.\n\
               END PROGRAM STRESS-02-ISAM-WAL.\n";

/// Generates clean-room Apache-2.0 `4`-process concurrent `LOCK MODE IS AUTOMATIC` `ISAM` WAL contention source.
#[must_use]
pub fn generate_stress_02_multiprocess_isam_wal() -> String {
    String::from(STRESS_02_COBOL_SOURCE)
}

/// Generates clean-room Apache-2.0 bounded-memory (`COB_SORT_MEMORY=4194304`) external `SORT` spill-merge source.
#[must_use]
pub fn generate_stress_03_external_sort_spill() -> String {
    String::from(
        "      *> SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception\n\
               IDENTIFICATION DIVISION.\n\
               PROGRAM-ID. STRESS-03-SORT-SPILL.\n\
               ENVIRONMENT DIVISION.\n\
               INPUT-OUTPUT SECTION.\n\
               FILE-CONTROL.\n\
                   SELECT WORK-SORT ASSIGN TO \"ent_sort_work.tmp\".\n\
               DATA DIVISION.\n\
               FILE SECTION.\n\
               SD WORK-SORT.\n\
               01 SORT-REC.\n\
                   05 SORT-KEY     PIC 9(10).\n\
                   05 SORT-SEQ     PIC 9(08).\n\
                   05 SORT-PAYLOAD PIC X(238).\n\
               WORKING-STORAGE SECTION.\n\
               01 WS-TOTAL-RECS PIC 9(08) COMP-5 VALUE 24000.\n\
               01 WS-I          PIC 9(08) COMP-5 VALUE 0.\n\
               01 WS-SEED       PIC 9(10) COMP-5 VALUE 135791.\n\
               01 WS-PREV-KEY   PIC 9(10) VALUE 0.\n\
               01 WS-OUT-CNT    PIC 9(08) VALUE 0.\n\
               01 WS-ORDER-ERR  PIC 9(04) VALUE 0.\n\
               01 WS-EOF        PIC X(01) VALUE \"N\".\n\
               PROCEDURE DIVISION.\n\
               MAIN-SORT.\n\
                   SORT WORK-SORT\n\
                       ON ASCENDING KEY SORT-KEY\n\
                       ON ASCENDING KEY SORT-SEQ\n\
                       INPUT PROCEDURE IS GEN-RECORDS\n\
                       OUTPUT PROCEDURE IS CHECK-RECORDS.\n\
                   DISPLAY \"STRESS_03_SORT_SPILL_OK COUNT=\" WS-OUT-CNT\n\
                       \" ERR=\" WS-ORDER-ERR.\n\
                   STOP RUN.\n\
               GEN-RECORDS.\n\
                   MOVE ALL \"X\" TO SORT-PAYLOAD.\n\
                   PERFORM VARYING WS-I FROM 1 BY 1 UNTIL WS-I > WS-TOTAL-RECS\n\
                       COMPUTE WS-SEED =\n\
                           FUNCTION MOD((WS-SEED * 1103515245 + 12345), 1000000000)\n\
                       MOVE WS-SEED TO SORT-KEY\n\
                       MOVE WS-I TO SORT-SEQ\n\
                       RELEASE SORT-REC\n\
                   END-PERFORM.\n\
               CHECK-RECORDS.\n\
                   MOVE \"N\" TO WS-EOF.\n\
                   MOVE 0 TO WS-PREV-KEY.\n\
                   MOVE 0 TO WS-OUT-CNT.\n\
                   MOVE 0 TO WS-ORDER-ERR.\n\
                   PERFORM UNTIL WS-EOF = \"Y\"\n\
                       RETURN WORK-SORT\n\
                           AT END\n\
                               MOVE \"Y\" TO WS-EOF\n\
                           NOT AT END\n\
                               ADD 1 TO WS-OUT-CNT\n\
                               IF SORT-KEY < WS-PREV-KEY\n\
                                   ADD 1 TO WS-ORDER-ERR\n\
                               END-IF\n\
                               MOVE SORT-KEY TO WS-PREV-KEY\n\
                       END-RETURN\n\
                   END-PERFORM.\n\
               END PROGRAM STRESS-03-SORT-SPILL.\n",
    )
}

/// Materializes all three `--tier=enterprise` workloads and companion copybooks into `suite_dir`.
///
/// # Arguments
///
/// * `suite_dir` - Target scratch directory where generated `.cob` and `.cpy` files are written.
/// * `loc_target` - Validated expanded LOC target for `stress_01_250k_loc_copybook_batch`.
/// * `fs` - [`BenchmarkFsPort`] implementation.
///
/// # Errors
///
/// Returns [`CoblangError::Io`] if creating `suite_dir` or writing workload files fails.
pub fn materialize_enterprise_suite(
    suite_dir: &Path,
    loc_target: EnterpriseLocTarget,
    fs: &dyn BenchmarkFsPort,
) -> Result<MaterializedEnterpriseSuite> {
    fs.create_dir_all(suite_dir)?;
    let (s01_cob, companions, expanded_loc) = generate_stress_01_copybook_batch(loc_target);
    let s02_cob = generate_stress_02_multiprocess_isam_wal();
    let s03_cob = generate_stress_03_external_sort_spill();

    for companion in &companions {
        fs.write_bytes(&suite_dir.join(&companion.file_name), &companion.contents)?;
    }
    fs.write_bytes(
        &suite_dir.join(format!("{STRESS_01_STEM}.cob")),
        s01_cob.as_bytes(),
    )?;
    fs.write_bytes(
        &suite_dir.join(format!("{STRESS_02_STEM}.cob")),
        s02_cob.as_bytes(),
    )?;
    fs.write_bytes(
        &suite_dir.join(format!("{STRESS_03_STEM}.cob")),
        s03_cob.as_bytes(),
    )?;

    Ok(MaterializedEnterpriseSuite {
        suite_dir: suite_dir.to_path_buf(),
        expanded_stress_01_loc: expanded_loc,
        companion_files: companions,
    })
}

/// Computes compilation throughput in expanded COBOL lines per second (`LOC/sec`).
///
/// # Arguments
///
/// * `expanded_loc` - Total expanded COBOL lines compiled.
/// * `compile_time` - Median compilation wall-clock duration.
#[must_use]
pub fn compute_loc_per_second(expanded_loc: u64, compile_time: Microseconds) -> u64 {
    let denom = compile_time.as_u64().max(1);
    let numer = u128::from(expanded_loc).saturating_mul(1_000_000);
    let quotient = numer.checked_div(u128::from(denom)).unwrap_or(0);
    u64::try_from(quotient).unwrap_or(u64::MAX)
}

/// Formats `COBLANG_BENCH_SELF_EXE` relative executable path for `exe_name` on `host_os`.
///
/// # Arguments
///
/// * `exe_name` - Compiled binary filename inside the slot sandbox.
/// * `host_os` - Active [`TargetOsFamily`].
#[must_use]
pub fn format_self_exe_env_value(exe_name: &str, host_os: TargetOsFamily) -> String {
    match host_os {
        TargetOsFamily::Windows => format!(".\\{exe_name}"),
        TargetOsFamily::Linux
        | TargetOsFamily::MacOs
        | TargetOsFamily::Wasi
        | TargetOsFamily::WasmFreestanding
        | TargetOsFamily::OtherUnix => {
            format!("./{exe_name}")
        }
    }
}

/// Formats peak resident set size (`Peak RSS`) as `"N/A"` when `0` or human-readable `MiB` / `KiB`.
///
/// # Arguments
///
/// * `rss` - Measured peak resident set size.
#[must_use]
pub fn format_peak_rss_cell(rss: ByteSize) -> String {
    if rss.as_u64() == 0 {
        String::from("N/A")
    } else {
        rss.format_mib()
    }
}

/// Formats one compiler slot's `LOC/sec` and compiler `Peak RSS` cell for `stress_01`.
///
/// # Arguments
///
/// * `expanded_loc` - Total expanded COBOL line count.
/// * `metrics` - Measured compiler slot metrics.
#[must_use]
fn format_loc_throughput_cell(expanded_loc: u64, metrics: &CompilerModeMetrics) -> String {
    let loc_per_sec = compute_loc_per_second(expanded_loc, metrics.compile.median);
    let rss = format_peak_rss_cell(metrics.compile.peak_rss);
    format!("{loc_per_sec} LOC/s (RSS {rss})")
}

/// Formats an oracle slot's `LOC/sec` and compiler `Peak RSS` cell for `stress_01`.
///
/// # Arguments
///
/// * `expanded_loc` - Total expanded COBOL line count.
/// * `state` - Measured or unavailable oracle state.
#[must_use]
fn format_oracle_loc_cell(expanded_loc: u64, state: &OracleSlotState) -> String {
    match state {
        OracleSlotState::Measured(m) => format_loc_throughput_cell(expanded_loc, m),
        OracleSlotState::Unavailable { reason } => format!("N/A ({reason})"),
    }
}

/// Renders a supplemental GitHub-Flavored Markdown section summarizing `--tier=enterprise` stress metrics.
///
/// # Arguments
///
/// * `rows` - Measured enterprise workload rows.
/// * `expanded_stress_01_loc` - Exact expanded LOC count compiled in `stress_01_250k_loc_copybook_batch`.
/// * `cobc_header` - Calibrated `cobc` column header.
/// * `gcobol_header` - Calibrated `gcobol` column header.
#[must_use]
pub fn render_enterprise_telemetry_markdown(
    rows: &[BenchmarkWorkloadRow],
    expanded_stress_01_loc: u64,
    cobc_header: &str,
    gcobol_header: &str,
) -> String {
    let mut out = String::from(
        "\n\n### Enterprise Stress Telemetry (`--tier=enterprise`)\n\n\
         | Stress Workload | Scale / Invariant | `coblang -O2` | `coblang -O3` | `",
    );
    out.push_str(cobc_header);
    out.push_str("` | `");
    out.push_str(gcobol_header);
    out.push_str("` |\n| :--- | :--- | :--- | :--- | :--- | :--- |\n");

    for row in rows {
        let stem = row.stem.as_str();
        if stem == STRESS_01_STEM {
            let _ignored = writeln!(
                out,
                "| `{stem}` | {expanded_stress_01_loc} expanded LOC (nested `COPY ... REPLACING`) | {} | {} | {} | {} |",
                format_loc_throughput_cell(expanded_stress_01_loc, &row.coblang_o2),
                format_loc_throughput_cell(expanded_stress_01_loc, &row.coblang_o3),
                format_oracle_loc_cell(expanded_stress_01_loc, &row.cobc),
                format_oracle_loc_cell(expanded_stress_01_loc, &row.gcobol),
            );
        } else {
            let scale_desc = if stem == STRESS_02_STEM {
                "4-process `LOCK MODE IS AUTOMATIC` `ISAM` WAL contention"
            } else {
                "Bounded `COB_SORT_MEMORY=4194304` external k-way spill-merge"
            };
            let cobc_cell = match &row.cobc {
                OracleSlotState::Measured(m) => format!(
                    "{} (RSS {})",
                    m.execution.median.format_ms(),
                    format_peak_rss_cell(m.execution.peak_rss)
                ),
                OracleSlotState::Unavailable { reason } => format!("N/A ({reason})"),
            };
            let gcob_cell = match &row.gcobol {
                OracleSlotState::Measured(m) => format!(
                    "{} (RSS {})",
                    m.execution.median.format_ms(),
                    format_peak_rss_cell(m.execution.peak_rss)
                ),
                OracleSlotState::Unavailable { reason } => format!("N/A ({reason})"),
            };
            let _ignored = writeln!(
                out,
                "| `{stem}` | {scale_desc} | {} (RSS {}) | {} (RSS {}) | {cobc_cell} | {gcob_cell} |",
                row.coblang_o2.execution.median.format_ms(),
                format_peak_rss_cell(row.coblang_o2.execution.peak_rss),
                row.coblang_o3.execution.median.format_ms(),
                format_peak_rss_cell(row.coblang_o3.execution.peak_rss),
            );
        }
    }
    out
}
