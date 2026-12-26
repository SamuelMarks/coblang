//! Cohesive `places_and_exprs` submodule for `src`.

use super::{
    DataCategory, HirAcceptSpec, HirAdvancing, HirAllocateSpec, HirCallSpec, HirDisplayDevice,
    HirDivideRemainderSpec, HirEnvTargetKind, HirExpr, HirFreeTarget, HirInitFiller,
    HirInitValueMode, HirInspectSpec, HirLoopTest, HirMergeFileStmt, HirPlace, HirRefMod,
    HirReleaseStmt, HirReturnMode, HirReturnStmt, HirRounding, HirSetPointerSpec, HirSortDirection,
    HirSortFileStmt, HirSortTableSpec, HirStringSpec, HirType, HirUnstringSpec, HirUsingParam,
    Signedness,
};
use crate::HirCommStmt;
use crate::HirM18Stmt;
use crate::HirM19Stmt;
use crate::HirM20Stmt;
use coblang_common::{
    DataItemId, FileConnectorId, ProcedureId, ProgramUnitId, SourceSpan, SymbolId,
};

/// Dialect extension intrinsics beyond `coblang_intrinsics::IntrinsicId` (`GnuCOBOL` locale/pointer helpers).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HirExtIntrinsic {
    /// `FUNCTION CONTENT-LENGTH(ptr)` (`strlen` of C pointer; `0` on `NULL`).
    ContentLength,
    /// `FUNCTION MONETARY-DECIMAL-POINT()`.
    MonetaryDecimalPoint,
    /// `FUNCTION MONETARY-THOUSANDS-SEPARATOR()`.
    MonetaryThousandsSeparator,
    /// `FUNCTION NUMERIC-DECIMAL-POINT()`.
    NumericDecimalPoint,
    /// `FUNCTION NUMERIC-THOUSANDS-SEPARATOR()`.
    NumericThousandsSeparator,
}

/// Resolved callee of [`HirM12FunctionCall`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HirM12Callee {
    /// Standard ISO/`GnuCOBOL` intrinsic identified by `IntrinsicId::to_abi_code()`.
    Intrinsic {
        /// Canonical ABI code (`1..=116`).
        abi_code: u16,
    },
    /// `GnuCOBOL` extension intrinsic.
    ExtIntrinsic(HirExtIntrinsic),
    /// User-Defined Function (`FUNCTION-ID. name [AS "ext"]`).
    UserDefined {
        /// External linkage symbol (`AS "ext"` if present, else canonical uppercase `name`).
        external_name: SymbolId,
    },
    /// Indirect User-Defined Function invocation through an ISO-2014 `USAGE FUNCTION-POINTER` place.
    FunctionPointer {
        /// Resolved `USAGE FUNCTION-POINTER` storage place.
        ptr_place: Box<HirPlace>,
        /// Optional external linkage symbol of the bound function prototype for argument coercion.
        proto_external: Option<SymbolId>,
    },
}

/// Upper bound of one `ALL`-wildcard table dimension in [`HirTableSlice`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HirSliceBound {
    /// Fixed compile-time `OCCURS n TIMES` count.
    StaticCount(u32),
    /// Dynamic `OCCURS min TO max DEPENDING ON dep_place` count clamped to `0..=max_occurs`.
    DynamicOdo {
        /// Resolved `DEPENDING ON` counter place.
        dep_place: HirPlace,
        /// Declared maximum `OCCURS` ceiling.
        max_occurs: u32,
    },
}

/// Multi-dimensional `ALL` table-slice expansion descriptor (`TAB(ALL)`, `TAB(i, ALL)`, `TAB(ALL, ALL)`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirTableSlice {
    /// Base element [`HirPlace`] with fixed subscript dimensions retained and `ALL` dimensions anchored at `1`.
    pub base_place: HirPlace,
    /// Ordered `(bound, byte_stride)` pairs for each `ALL` wildcard dimension.
    pub varying_dims: Vec<(HirSliceBound, u32)>,
}

/// Compile-time algebraic type probe for `HIGHEST-ALGEBRAIC`, `LOWEST-ALGEBRAIC`, and `SMALLEST-ALGEBRAIC`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct HirAlgebraicSpec {
    /// Total decimal digits (`1..=38`), or `0` when probing an IEEE float target (`COMP-1`/`COMP-2`/`FLOAT-*`).
    pub digits: u16,
    /// Decimal scale factor.
    pub scale: i16,
    /// Signed vs unsigned capability.
    pub signedness: Signedness,
}

/// Resolved argument item inside [`HirM12FunctionCall`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HirM12Arg {
    /// Evaluated scalar expression.
    Expr(HirExpr),
    /// Direct storage [`HirPlace`] preserving raw bytes and encoding (`BIT-OF`, `HEX-OF`, `LENGTH`, `CONTENT-OF`, `DISPLAY-OF`, `NATIONAL-OF`, `U*`).
    RawStoragePlace(HirPlace),
    /// `ALL`-subscripted table slice (`MAX`, `MIN`, `ORD-MAX`, `ORD-MIN`, `SUM`, `MEAN`, `MEDIAN`, `MIDRANGE`, `RANGE`, `VARIANCE`, `STANDARD-DEVIATION`).
    TableSlice(HirTableSlice),
    /// Compile-time numeric layout probe (`HIGHEST-ALGEBRAIC`, `LOWEST-ALGEBRAIC`, `SMALLEST-ALGEBRAIC`).
    AlgebraicProbe(HirAlgebraicSpec),
    /// Variable-length `OCCURS DEPENDING ON` group byte/character length probe (`base_bytes + odo * elem_stride`).
    OdoLengthProbe {
        /// Fixed prefix byte count preceding the variable table.
        base_bytes: u32,
        /// `DEPENDING ON` object place.
        odo_place: HirPlace,
        /// Byte or character stride per element.
        elem_stride: u32,
    },
    /// Canonical uppercase modifier keyword (`LEADING`, `TRAILING`, `SYSTEM-OFFSET`, `LAST`, `ANYCASE`, `PHYSICAL`, etc.).
    Keyword(SymbolId),
    /// Explicitly or trailing `OMITTED` argument.
    Omitted,
}

/// Fully resolved Milestone M12 intrinsic or User-Defined Function call expression.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirM12FunctionCall {
    /// Target intrinsic or UDF callee.
    pub callee: HirM12Callee,
    /// Lowered argument list.
    pub args: Vec<HirM12Arg>,
    /// Optional `(offset : [length])` reference modification applied to alphanumeric/national results.
    pub refmod: Option<HirRefMod>,
    /// Static or upper-bound result [`HirType`].
    pub return_ty: HirType,
    /// Interned ISO exception location `"<unit>; <proc>; <line>"` recorded on `EC-ARGUMENT-FUNCTION`.
    pub location_sym: SymbolId,
    /// Source span.
    pub span: SourceSpan,
}

/// Relational operator in [`HirCondition::Compare`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HirRelOp {
    /// `=`.
    Eq,
    /// `<>`.
    Ne,
    /// `<`.
    Lt,
    /// `<=`.
    Le,
    /// `>`.
    Gt,
    /// `>=`.
    Ge,
}

/// Strongly-typed boolean truth constant in [`HirCondition::BoolConst`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HirTruthValue {
    /// `TRUE`.
    True,
    /// `FALSE`.
    False,
}

/// Desugared canonical boolean condition in HIR (all abbreviated relations & `88`s expanded!).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HirCondition {
    /// Constant boolean (`TRUE` / `FALSE`).
    BoolConst(HirTruthValue),
    /// Binary comparison (`lhs op rhs`).
    Compare {
        /// Relational operator.
        op: HirRelOp,
        /// Left operand.
        lhs: HirExpr,
        /// Right operand.
        rhs: HirExpr,
    },
    /// Character class check (`NUMERIC`, `ALPHABETIC`, etc.) with `SymbolId` class tag.
    ClassCheck {
        /// Subject expression.
        expr: HirExpr,
        /// Class identifier symbol.
        class_name: SymbolId,
    },
    /// Sign check (`> 0`, `< 0`, `= 0` mapped to `Compare` or dedicated sign op).
    Omitted {
        /// Tested `LINKAGE` item.
        item: DataItemId,
    },
    /// External hardware/software switch test (`SWITCH-0..36`).
    Switch {
        /// Zero-based switch slot (`0..=36`).
        switch_index: u8,
        /// Expected switch status (`True` for `ON`, `False` for `OFF`).
        expected: HirTruthValue,
    },
    /// Logical negation (`!cond`).
    Not(Box<Self>),
    /// Logical conjunction (`a && b`).
    And(Box<Self>, Box<Self>),
    /// Logical exclusive disjunction (`a ^ b`, `ISO/IEC 1989:2023`).
    Xor(Box<Self>, Box<Self>),
    /// Logical disjunction (`a || b`).
    Or(Box<Self>, Box<Self>),
}

/// Distinguishes outermost user `PERFORM` loops from nested internal `AFTER` counter tiers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HirLoopKind {
    /// Outermost user `PERFORM` loop (`EXIT PERFORM` breaks out past this loop).
    UserPerform,
    /// Nested inner `AFTER` tier inside `PERFORM VARYING ... AFTER ...`.
    InternalAfterTier,
}

/// Structured control-transfer statement kinds inside `PROCEDURE DIVISION`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HirFlowExitKind {
    /// `EXIT PARAGRAPH` (jump to current paragraph epilogue).
    ExitParagraph,
    /// `EXIT SECTION` (jump to enclosing section's final paragraph epilogue).
    ExitSection,
    /// `EXIT PERFORM` (break out of enclosing inline `PERFORM`).
    ExitPerformBreak,
    /// `EXIT PERFORM CYCLE` (continue next iteration of enclosing inline `PERFORM`).
    ExitPerformCycle,
    /// `NEXT SENTENCE` (jump to end of enclosing period-terminated sentence).
    NextSentence,
}

/// Canonical lowered HIR statement (`CORRESPONDING`, `88`, and abbreviated conditions desugared!).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HirStmt {
    /// Elementary or group `MOVE src TO dst`.
    Move {
        /// Source expression.
        src: HirExpr,
        /// Destination storage place.
        dst: HirPlace,
        /// Source span.
        span: SourceSpan,
    },
    /// `COMPUTE` / desugared `ADD` / `SUBTRACT` / `MULTIPLY` / `DIVIDE` assignment.
    AssignArith {
        /// Target places with rounding flag (`true` via `Signedness`-style enum `HirRounding`).
        targets: Vec<(HirPlace, HirRounding)>,
        /// Computed expression.
        expr: HirExpr,
        /// Optional `ON SIZE ERROR` handler statements.
        on_size_error: Vec<Self>,
        /// Optional `NOT ON SIZE ERROR` handler statements.
        not_on_size_error: Vec<Self>,
        /// Source span.
        span: SourceSpan,
    },
    /// `DISPLAY` output statement.
    Display {
        /// Displayed expressions.
        operands: Vec<HirExpr>,
        /// Output stream (`Stdout`, `Stderr`, `Printer`, or `Syspunch`).
        device: HirDisplayDevice,
        /// Newline suppression (`HirAdvancing`).
        advancing: HirAdvancing,
        /// Source span.
        span: SourceSpan,
    },
    /// `DISPLAY` output statement carrying `ON EXCEPTION` / `NOT ON EXCEPTION` handlers.
    DisplayGuarded {
        /// Displayed expressions.
        operands: Vec<HirExpr>,
        /// Output stream (`Stdout`, `Stderr`, `Printer`, or `Syspunch`).
        device: HirDisplayDevice,
        /// Newline suppression (`HirAdvancing`).
        advancing: HirAdvancing,
        /// Statements executed when output routing fails (`-1`, e.g. invalid `COB_DISPLAY_PUNCH_FILE`).
        on_exception: Vec<Self>,
        /// Statements executed when output routing succeeds (`0`).
        not_on_exception: Vec<Self>,
        /// Source span.
        span: SourceSpan,
    },
    /// `IF cond THEN ... ELSE ...`.
    If {
        /// Desugared condition.
        cond: HirCondition,
        /// True branch.
        then_body: Vec<Self>,
        /// False branch.
        else_body: Vec<Self>,
        /// Source span.
        span: SourceSpan,
    },
    /// Sentence scope wrapper anchoring `NEXT SENTENCE` branch targets.
    Sentence {
        /// Statements belonging to this period-terminated sentence.
        body: Vec<Self>,
        /// Source span.
        span: SourceSpan,
    },
    /// Out-of-line `PERFORM start_proc ..= end_proc`.
    PerformRange {
        /// Start procedure handle.
        start_proc: ProcedureId,
        /// Inclusive end procedure handle.
        end_proc: ProcedureId,
        /// Source span.
        span: SourceSpan,
    },
    /// Structured loop (`PERFORM UNTIL / TIMES / VARYING`).
    Loop {
        /// Outermost user `PERFORM` vs internal `AFTER` counter tier.
        kind: HirLoopKind,
        /// Test-before vs test-after mode.
        test_before: HirLoopTest,
        /// Termination condition.
        until: HirCondition,
        /// Loop body statements.
        body: Vec<Self>,
        /// End-of-iteration step statements executed on normal loop latch and `EXIT PERFORM CYCLE`.
        cycle_step: Vec<Self>,
        /// Source span.
        span: SourceSpan,
    },
    /// Structured intra-procedure exit (`EXIT PARAGRAPH/SECTION/PERFORM [CYCLE]` or `NEXT SENTENCE`).
    FlowExit {
        /// Specific control-transfer target.
        kind: HirFlowExitKind,
        /// Source span.
        span: SourceSpan,
    },
    /// `ALTER para-1 TO [PROCEED TO] para-2 ...` runtime target update.
    Alter {
        /// `(altered_paragraph, new_target_paragraph)` pairs.
        pairs: Vec<(ProcedureId, ProcedureId)>,
        /// Source span.
        span: SourceSpan,
    },
    /// `SET switch-mnemonic TO {ON | OFF}` runtime switch update.
    SetSwitch {
        /// Zero-based switch index (`0..=36`).
        switch_index: u8,
        /// Desired switch status (`True` for `ON`, `False` for `OFF`).
        state: HirTruthValue,
        /// Source span.
        span: SourceSpan,
    },
    /// Unconditional or `DEPENDING ON` jump to resolved [`ProcedureId`]\(s\).
    Jump {
        /// Target procedure handles.
        targets: Vec<ProcedureId>,
        /// Optional selector expression.
        depending_on: Option<HirExpr>,
        /// Source span.
        span: SourceSpan,
    },
    /// Subprogram `CALL` (`BY REFERENCE` / `BY CONTENT` / `BY VALUE` / `OMITTED`, `RETURNING`, `ON EXCEPTION`).
    Call(Box<HirCallSpec>),
    /// Subprogram `CANCEL` (`CANCEL target ...`).
    Cancel {
        /// Module name expressions to cancel.
        targets: Vec<HirExpr>,
        /// Source span.
        span: SourceSpan,
    },
    /// `DIVIDE dividend BY divisor GIVING quotient [ROUNDED] REMAINDER remainder`.
    DivideRemainder(Box<HirDivideRemainderSpec>),
    /// Category-aware `INITIALIZE target ... [WITH FILLER] [ALL TO VALUE] [REPLACING ...]`.
    Initialize {
        /// Resolved target places to initialize.
        targets: Vec<HirPlace>,
        /// Whether `FILLER` items participate.
        filler: HirInitFiller,
        /// Whether `VALUE` clauses are restored.
        value_mode: HirInitValueMode,
        /// Explicit `(DataCategory, replacement_expr)` pairs.
        replacements: Vec<(DataCategory, HirExpr)>,
        /// Source span.
        span: SourceSpan,
    },
    /// `GOBACK` / `STOP RUN` / `EXIT`.
    Return {
        /// Termination scope (`StopRun`, `Goback`, or `ExitProgram`).
        mode: HirReturnMode,
        /// Optional return code expression.
        code: Option<HirExpr>,
        /// Source span.
        span: SourceSpan,
    },
    /// In-memory table `SORT table-name [ON {ASCENDING|DESCENDING} KEY ...] [COLLATING SEQUENCE ...]`.
    SortTable(Box<HirSortTableSpec>),
    /// ANSI COBOL-68 / 74 / 85 Communications Module statement (`ENABLE`, `DISABLE`, `SEND`, `RECEIVE`, `PURGE`, `ACCEPT ... COUNT`).
    Comm(Box<HirCommStmt>),
    /// `DISPLAY operand ... UPON {ENVIRONMENT-NAME | ENVIRONMENT-VALUE | ARGUMENT-NUMBER | COMMAND-LINE}`.
    DisplayEnv {
        /// Displayed operand expressions.
        operands: Vec<HirExpr>,
        /// Environment or argument target register.
        target: HirEnvTargetKind,
        /// Source span.
        span: SourceSpan,
    },
    /// `ACCEPT dst [FROM ...]` (`Milestone M10`).
    Accept(Box<HirAcceptSpec>),
    /// `STRING ... DELIMITED BY ... INTO dst [WITH POINTER ptr] [ON OVERFLOW ...]` (`Milestone M10`).
    StringVerb(Box<HirStringSpec>),
    /// `UNSTRING src [DELIMITED BY ...] INTO ... [WITH POINTER ptr] [TALLYING IN tally] [ON OVERFLOW ...]` (`Milestone M10`).
    Unstring(Box<HirUnstringSpec>),
    /// `INSPECT target {TALLYING | REPLACING | CONVERTING} ...` and `TRANSFORM` (`Milestone M10`).
    Inspect(Box<HirInspectSpec>),
    /// `SET` pointer / `ADDRESS OF` / `PROGRAM-POINTER` operation (`Milestone M11`).
    SetPointer(Box<HirSetPointerSpec>),
    /// `ALLOCATE {expr CHARACTERS | based-item} [INITIALIZED [TO expr]] [RETURNING ptr]` (`Milestone M11`).
    Allocate(Box<HirAllocateSpec>),
    /// `FREE {based-item | ADDRESS OF based-item | ptr} ...` (`Milestone M11`).
    Free {
        /// Ordered targets to release and reset to `NULL`.
        targets: Vec<HirFreeTarget>,
        /// Source span.
        span: SourceSpan,
    },
    /// `OPEN {INPUT | OUTPUT | I-O | EXTEND} file ...` (`Milestone M14`/`M15`).
    FileOpen(Box<HirFileOpenStmt>),
    /// `CLOSE file [WITH LOCK | WITH NO REWIND | REEL/UNIT] ...` (`Milestone M14`/`M15`).
    FileClose(Box<HirFileCloseStmt>),
    /// `READ file [NEXT | PREVIOUS] [INTO dst] [KEY IS key] [AT END / INVALID KEY ...]` (`Milestone M14`/`M15`).
    FileRead(Box<HirFileReadStmt>),
    /// `WRITE record [FROM src] [ADVANCING ...] [AT EOP / INVALID KEY ...]` (`Milestone M14`/`M15`).
    FileWrite(Box<HirFileWriteStmt>),
    /// `REWRITE record [FROM src] [INVALID KEY ...]` (`Milestone M14`/`M15`).
    FileRewrite(Box<HirFileRewriteStmt>),
    /// `DELETE file [RECORD] [INVALID KEY ...]` (`Milestone M14`/`M15`).
    FileDelete(Box<HirFileDeleteStmt>),
    /// `DELETE FILE file ... [ON EXCEPTION ...]` (`Milestone M14`/`M15`).
    FileDeletePhysical(Box<HirFileDeletePhysicalStmt>),
    /// `START file [FIRST | LAST | KEY IS rel_op key] [INVALID KEY ...]` (`Milestone M14`/`M15`).
    FileStart(Box<HirFileStartStmt>),
    /// `UNLOCK file [RECORD | RECORDS]` (`Milestone M14`/`M15`).
    FileUnlock(Box<HirFileUnlockStmt>),
    /// `SORT sd-file ON {ASCENDING|DESCENDING} KEY ... {USING | INPUT PROCEDURE} {GIVING | OUTPUT PROCEDURE}` (`Milestone M16`).
    SortFile(Box<HirSortFileStmt>),
    /// `MERGE sd-file ON {ASCENDING|DESCENDING} KEY ... USING f1 f2 ... {GIVING | OUTPUT PROCEDURE}` (`Milestone M16`).
    MergeFile(Box<HirMergeFileStmt>),
    /// `RELEASE sd-record [FROM src]` (`Milestone M16`).
    ReleaseRecord(Box<HirReleaseStmt>),
    /// `RETURN sd-file RECORD [INTO dst] AT END ... [NOT AT END ...]` (`Milestone M16`).
    ReturnRecord(Box<HirReturnStmt>),
    /// `>>TURN ec-name ... CHECKING {ON [WITH LOCATION] | OFF}` runtime state update (`Milestone M13`).
    SetTurn(HirSetTurnStmt),
    /// `SET LAST EXCEPTION TO OFF` (`Milestone M13`).
    SetLastExceptionOff {
        /// Source span.
        span: SourceSpan,
    },
    /// `RAISE [EXCEPTION ec-name]` (`Milestone M13`).
    Raise(HirRaiseStmt),
    /// `RESUME [AT NEXT STATEMENT | AT proc-name]` (`Milestone M13`).
    Resume(HirResumeStmt),
    /// Post-statement active exception check and `DECLARATIVES` / `RESUME` router (`Milestone M13`).
    CheckException(HirCheckExceptionStmt),
    /// NIST CCVS-85 `DB` Debug Module `DEBUG-ITEM` population & `USE FOR DEBUGGING` hook (`Milestone M13`).
    DebugTrace(Box<HirDebugTraceStmt>),
    /// Milestone M18 declarative `REPORT SECTION` operations (`INITIATE`, `GENERATE`, `TERMINATE`, `SUPPRESS`).
    M18(Box<HirM18Stmt>),
    /// Milestone M19 `SCREEN SECTION` & TUI `DISPLAY` / `ACCEPT` / `SET ... ATTRIBUTE` operations.
    M19(Box<HirM19Stmt>),
    /// Milestone M20 `XML`, `JSON`, and Object-Oriented `INVOKE` operations.
    M20(Box<HirM20Stmt>),
    /// Alternate callable subprogram entry point (`ENTRY "name" [USING ...]`).
    AltEntry(Box<HirAltEntrySpec>),
    /// Generic preserved high-level operation (Report, Screen, XML/JSON, Set, etc.) for M12–M20 lowering.
    HighLevelOp {
        /// Interned verb tag (`"INITIATE"`, `"GENERATE"`, `"XML"`, etc.).
        verb: SymbolId,
        /// Source span.
        span: SourceSpan,
    },
}

/// Payload of [`HirStmt::AltEntry`] (`ENTRY "name" [USING ...]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirAltEntrySpec {
    /// Entry point literal symbol.
    pub entry_name: SymbolId,
    /// Resolved `USING` formal parameters bound at this alternate entry point.
    pub using_params: Vec<HirUsingParam>,
    /// Source span.
    pub span: SourceSpan,
}

/// Runtime checking disposition in [`HirSetTurnStmt`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HirTurnMode {
    /// `CHECKING OFF`.
    Off,
    /// `CHECKING ON` (without `WITH LOCATION`).
    On,
    /// `CHECKING ON WITH LOCATION`.
    OnWithLocation,
}

/// Target exception set in [`HirSetTurnStmt`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HirTurnTarget {
    /// `EC-ALL`.
    All,
    /// Expanded leaf/category `ExceptionCode::to_abi_id()` codes.
    Codes(Vec<u16>),
    /// File-scoped `>>TURN EC-I-O file-name... CHECKING ...` (`ISO/IEC 1989:2023` §14.11).
    FileScoped {
        /// Expanded `EC-I-O*` `ExceptionCode::to_abi_id()` codes.
        codes: Vec<u16>,
        /// Canonical uppercase COBOL file names targeted by the directive.
        file_names: Vec<String>,
    },
}

/// Payload of [`HirStmt::SetTurn`] (`Milestone M13`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirSetTurnStmt {
    /// Target `EC-*` codes or `EC-ALL`.
    pub target: HirTurnTarget,
    /// New checking mode.
    pub mode: HirTurnMode,
    /// Source span.
    pub span: SourceSpan,
}

/// Target exception raised by [`HirStmt::Raise`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HirRaiseTarget {
    /// Bare `RAISE` re-raising `LAST EXCEPTION`.
    LastException,
    /// `RAISE [EXCEPTION] ec-name` identified by `ExceptionCode::to_abi_id()`.
    EcCode(u16),
}

/// Payload of [`HirStmt::Raise`] (`Milestone M13`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct HirRaiseStmt {
    /// Exception target to raise.
    pub target: HirRaiseTarget,
    /// Interned ISO exception location `"<unit>; <proc>; <line>"`.
    pub location_sym: SymbolId,
    /// Interned COBOL verb name (`"RAISE"`).
    pub statement_sym: SymbolId,
    /// Source span.
    pub span: SourceSpan,
}

/// Continuation target of [`HirStmt::Resume`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HirResumeTarget {
    /// `RESUME [AT] NEXT STATEMENT`.
    NextStatement,
    /// `RESUME AT proc-name`.
    Procedure(ProcedureId),
}

/// Payload of [`HirStmt::Resume`] (`Milestone M13`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct HirResumeStmt {
    /// Continuation target.
    pub target: HirResumeTarget,
    /// Source span.
    pub span: SourceSpan,
}

/// Payload of [`HirStmt::CheckException`] (`Milestone M13`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct HirCheckExceptionStmt {
    /// Interned ISO exception location `"<unit>; <proc>; <line>"`.
    pub location_sym: SymbolId,
    /// Interned COBOL verb name (`"MOVE"`, `"COMPUTE"`, `"DISPLAY"`, etc.).
    pub statement_sym: SymbolId,
    /// Source span.
    pub span: SourceSpan,
}

/// Payload of [`HirStmt::DebugTrace`] (`Milestone M13` NIST `DB` Debug Module).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirDebugTraceStmt {
    /// Target `USE FOR DEBUGGING` declarative section.
    pub section: HirDeclRef,
    /// 6-character `DEBUG-LINE` text (1-based line number formatted for `PIC X(6)`).
    pub line_text: String,
    /// 30-character `DEBUG-NAME` subject identifier/procedure/file name.
    pub name_text: String,
    /// Up to 3 evaluated subscript expressions (`DEBUG-SUB-1..3`).
    pub subscripts: Vec<HirExpr>,
    /// Optional `DEBUG-CONTENTS` text/expression (`"START PROGRAM"`, `"PERFORM LOOP"`, `"FALL THROUGH"`, procedure target, or referenced variable value).
    pub contents: HirDebugContents,
    /// Source span.
    pub span: SourceSpan,
}

/// Source value written into `DEBUG-CONTENTS` on a [`HirDebugTraceStmt`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HirDebugContents {
    /// Fill `DEBUG-CONTENTS` with spaces.
    Spaces,
    /// Static ASCII status label (`"START PROGRAM"`, `"SORT INPUT"`, `"PERFORM LOOP"`, `"FALL THROUGH"`, target procedure name).
    StaticText(String),
    /// Dynamic runtime value of a referenced/modified `HirPlace`.
    PlaceValue(HirPlace),
}

/// Resolved target reference to a `USE [GLOBAL] AFTER ERROR/EXCEPTION` declarative section.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct HirDeclRef {
    /// Compilation unit owning the declarative section.
    pub owner_unit: ProgramUnitId,
    /// Entry [`ProcedureId`] of the declarative section.
    pub proc_start: ProcedureId,
    /// Inclusive final [`ProcedureId`] of the declarative section.
    pub proc_end: ProcedureId,
}

/// Complete 5-slot candidate `USE AFTER ERROR/EXCEPTION` declarative bindings for a file I/O verb.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct HirFileDeclSet {
    /// Specific `USE AFTER ERROR PROCEDURE ON file-name` (highest priority).
    pub on_file: Option<HirDeclRef>,
    /// `USE AFTER ERROR PROCEDURE ON INPUT`.
    pub on_input: Option<HirDeclRef>,
    /// `USE AFTER ERROR PROCEDURE ON OUTPUT`.
    pub on_output: Option<HirDeclRef>,
    /// `USE AFTER ERROR PROCEDURE ON I-O`.
    pub on_io: Option<HirDeclRef>,
    /// `USE AFTER ERROR PROCEDURE ON EXTEND`.
    pub on_extend: Option<HirDeclRef>,
}

/// File open mode in HIR (`INPUT`, `OUTPUT`, `I-O`, `EXTEND`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HirOpenMode {
    /// Read-only `OPEN INPUT`.
    Input,
    /// Create/truncate `OPEN OUTPUT`.
    Output,
    /// Read-write `OPEN I-O`.
    Io,
    /// Append `OPEN EXTEND`.
    Extend,
}

/// Per-entry option on [`HirFileOpenEntry`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HirOpenOption {
    /// Standard `OPEN`.
    Standard,
    /// `OPEN ... WITH NO REWIND` (`"07"` on disk files).
    WithNoRewind,
    /// `OPEN INPUT ... REVERSED`.
    Reversed,
    /// `OPEN ... WITH LOCK` (exclusive file lock).
    WithLock,
    /// `OPEN ... SHARING WITH ALL OTHER`.
    SharingAllOther,
    /// `OPEN ... SHARING WITH NO OTHER`.
    SharingNoOther,
    /// `OPEN ... SHARING WITH READ ONLY`.
    SharingReadOnly,
    /// Implicit `OPEN INPUT` performed by `SORT` / `MERGE` `USING` (absorbs missing file without fatal abort).
    SortUsing,
}

/// Cross-process lock retry specification on `OPEN`, `READ`, and `REWRITE` (`RETRY` phrase).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum HirFileRetrySpec {
    /// No `RETRY` phrase specified (single non-blocking lock attempt).
    #[default]
    None,
    /// `RETRY FOREVER` (poll until lock contention clears).
    Forever,
    /// `RETRY [FOR] n SECONDS` (`0` = single attempt).
    Seconds(u16),
    /// `RETRY n TIMES` (`0` = single attempt).
    Times(u16),
}

impl HirFileRetrySpec {
    /// Encodes this retry specification into bits `8..26` of an ABI `i32` flag word,
    /// leaving bits `0..8` untouched for `option`, `lock_mode`, or `inl_flags`.
    #[must_use]
    pub const fn encode_abi_bits(self) -> i32 {
        match self {
            Self::None => 0,
            Self::Forever => 1 << 8,
            Self::Seconds(secs) => (2 << 8) | ((secs as i32) << 10),
            Self::Times(cnt) => (3 << 8) | ((cnt as i32) << 10),
        }
    }

    /// Decodes a [`HirFileRetrySpec`] from bits `8..26` of a packed ABI `i32` flag word.
    ///
    /// # Arguments
    ///
    /// * `packed` - Packed ABI `i32` option, lock-mode, or inline-flags word.
    #[must_use]
    pub const fn decode_abi_bits(packed: i32) -> Self {
        let bits = u32::from_ne_bytes(packed.to_ne_bytes());
        let kind = (bits >> 8) & 0x3;
        let [b0, b1, _, _] = (bits >> 10).to_le_bytes();
        let arg = u16::from_le_bytes([b0, b1]);
        match kind {
            1 => Self::Forever,
            2 => Self::Seconds(arg),
            3 => Self::Times(arg),
            _ => Self::None,
        }
    }
}

/// Single file entry inside [`HirFileOpenStmt`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirFileOpenEntry {
    /// Target [`FileConnectorId`].
    pub file: FileConnectorId,
    /// Requested [`HirOpenMode`].
    pub mode: HirOpenMode,
    /// Entry option modifier.
    pub option: HirOpenOption,
    /// Optional lock-contention retry specification.
    pub retry: HirFileRetrySpec,
    /// Candidate `DECLARATIVES` bindings.
    pub decls: HirFileDeclSet,
}

/// Payload of [`HirStmt::FileOpen`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirFileOpenStmt {
    /// Ordered open entries executed left-to-right.
    pub entries: Vec<HirFileOpenEntry>,
    /// Statement source span.
    pub span: SourceSpan,
}

/// Per-file disposition on [`HirFileCloseEntry`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HirCloseDisposition {
    /// Standard `CLOSE`.
    Standard,
    /// `CLOSE ... WITH LOCK` (`"38"` permanent run-unit lock).
    WithLock,
    /// `CLOSE ... WITH NO REWIND` (`"07"` on disk files).
    WithNoRewind,
    /// `CLOSE ... REEL/UNIT` (`"07"` on disk files).
    ReelUnit,
    /// `CLOSE ... REEL/UNIT FOR REMOVAL` (`"07"` on disk files).
    ReelUnitForRemoval,
}

/// Single file entry inside [`HirFileCloseStmt`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirFileCloseEntry {
    /// Target [`FileConnectorId`].
    pub file: FileConnectorId,
    /// Close disposition.
    pub disposition: HirCloseDisposition,
    /// Candidate `DECLARATIVES` bindings.
    pub decls: HirFileDeclSet,
}

/// Payload of [`HirStmt::FileClose`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirFileCloseStmt {
    /// Ordered close entries executed left-to-right.
    pub entries: Vec<HirFileCloseEntry>,
    /// Statement source span.
    pub span: SourceSpan,
}

/// Direction of a sequential `READ` in HIR.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HirSeqReadDir {
    /// `READ NEXT`.
    Next,
    /// `READ PREVIOUS`.
    Previous,
}

/// Sequential vs random keyed `READ` mode in [`HirFileReadStmt`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HirReadMode {
    /// Sequential cursor `READ` (`AT END` / `NOT AT END`).
    Sequential {
        /// `Next` vs `Previous`.
        direction: HirSeqReadDir,
    },
    /// Keyed random `READ` (`INVALID KEY` / `NOT INVALID KEY`).
    Random {
        /// Key index (`0` = primary/relative key, `1..` = 1-based alternate key).
        key_index: u16,
        /// Optional explicit key source place when `KEY IS` names an external/subordinate field.
        key_place: Option<HirPlace>,
    },
}

/// Per-statement record lock modifier on [`HirFileReadStmt`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HirReadLockPolicy {
    /// Governed by connector `LOCK MODE`.
    Default,
    /// `READ ... WITH LOCK`.
    WithLock,
    /// `READ ... WITH KEPT LOCK`.
    WithKeptLock,
    /// `READ ... WITH NO LOCK`.
    WithNoLock,
    /// `READ ... IGNORING LOCK`.
    IgnoreLock,
    /// `READ NEXT ... ADVANCING ON LOCK` (skip locked records without acquiring a lock).
    AdvancingOnLock,
}

/// Presence of an inline conditional handler clause (`AT END`, `INVALID KEY`, `AT EOP`, `ON EXCEPTION`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HirInlineClausePresence {
    /// Inline clause omitted (fall back to `DECLARATIVES` / `FILE STATUS`).
    Absent,
    /// Inline clause explicitly written on the statement.
    Present,
}

/// Payload of [`HirStmt::FileRead`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirFileReadStmt {
    /// Target [`FileConnectorId`].
    pub file: FileConnectorId,
    /// Sequential vs random read mode.
    pub mode: HirReadMode,
    /// Record lock modifier.
    pub lock_policy: HirReadLockPolicy,
    /// Optional lock-contention retry specification.
    pub retry: HirFileRetrySpec,
    /// Pre-lowered `MOVE fd_rec TO dst` statements executed on `0x` success (`READ ... INTO`).
    pub into_moves: Vec<HirStmt>,
    /// Whether an inline `AT END` or `INVALID KEY` handler clause was written.
    pub inline_presence: HirInlineClausePresence,
    /// `AT END` or `INVALID KEY` handler statements.
    pub on_condition: Vec<HirStmt>,
    /// `NOT AT END` or `NOT INVALID KEY` handler statements.
    pub not_on_condition: Vec<HirStmt>,
    /// Candidate `DECLARATIVES` bindings.
    pub decls: HirFileDeclSet,
    /// Statement source span.
    pub span: SourceSpan,
}

/// `BEFORE` vs `AFTER` advancing side on [`HirWriteAdvancing`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HirAdvancingSide {
    /// `BEFORE ADVANCING`.
    Before,
    /// `AFTER ADVANCING`.
    After,
}

/// Line/page advancing specification on [`HirFileWriteStmt`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HirWriteAdvancing {
    /// No explicit `ADVANCING` clause (`NoneRaw` or `DefaultSingleLine` depending on connector `print_mode`).
    Default,
    /// `{BEFORE | AFTER} ADVANCING expr LINE(S)`.
    Lines {
        /// `Before` vs `After`.
        side: HirAdvancingSide,
        /// Line count expression (`>= 0`).
        count: HirExpr,
    },
    /// `{BEFORE | AFTER} ADVANCING PAGE` (or top-of-page mnemonic).
    Page {
        /// `Before` vs `After`.
        side: HirAdvancingSide,
    },
}

/// Conditional handler flavor on [`HirFileWriteStmt`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HirWriteHandlerKind {
    /// No conditional handler clause specified.
    None,
    /// `[NOT] AT END-OF-PAGE` / `EOP`.
    EndOfPage,
    /// `[NOT] INVALID KEY`.
    InvalidKey,
}

/// Payload of [`HirStmt::FileWrite`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirFileWriteStmt {
    /// Target [`FileConnectorId`].
    pub file: FileConnectorId,
    /// Written `01` record place (determines record byte length when `depending_on_item` is absent).
    pub record_place: HirPlace,
    /// Pre-lowered `MOVE src TO record` statements executed before writing (`WRITE ... FROM`).
    pub pre_from_moves: Vec<HirStmt>,
    /// Advancing specification.
    pub advancing: HirWriteAdvancing,
    /// Conditional handler flavor.
    pub handler_kind: HirWriteHandlerKind,
    /// `AT EOP` or `INVALID KEY` handler statements.
    pub on_event: Vec<HirStmt>,
    /// `NOT AT EOP` or `NOT INVALID KEY` handler statements.
    pub not_on_event: Vec<HirStmt>,
    /// Candidate `DECLARATIVES` bindings.
    pub decls: HirFileDeclSet,
    /// Statement source span.
    pub span: SourceSpan,
}

/// Per-statement record lock modifier on [`HirFileRewriteStmt`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum HirRewriteLockPolicy {
    /// Governed by connector `LOCK MODE` (retains manual record lock unless `AUTOMATIC`).
    #[default]
    Default,
    /// `REWRITE ... WITH NO LOCK` (releases any held lock on the rewritten record).
    WithNoLock,
    /// `REWRITE ... WITH [KEPT] LOCK` (retains record lock after rewrite).
    WithKeptLock,
}

/// Payload of [`HirStmt::FileRewrite`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirFileRewriteStmt {
    /// Target [`FileConnectorId`].
    pub file: FileConnectorId,
    /// Rewritten `01` record place.
    pub record_place: HirPlace,
    /// Pre-lowered `MOVE src TO record` statements executed before rewriting (`REWRITE ... FROM`).
    pub pre_from_moves: Vec<HirStmt>,
    /// Record lock retention/release modifier (`WITH NO LOCK` / `WITH LOCK`).
    pub lock_policy: HirRewriteLockPolicy,
    /// Optional lock-contention retry specification.
    pub retry: HirFileRetrySpec,
    /// Whether an inline `INVALID KEY` handler was written.
    pub inline_presence: HirInlineClausePresence,
    /// `INVALID KEY` handler statements.
    pub on_invalid_key: Vec<HirStmt>,
    /// `NOT INVALID KEY` handler statements.
    pub not_on_invalid_key: Vec<HirStmt>,
    /// Candidate `DECLARATIVES` bindings.
    pub decls: HirFileDeclSet,
    /// Statement source span.
    pub span: SourceSpan,
}

/// Payload of [`HirStmt::FileDelete`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirFileDeleteStmt {
    /// Target [`FileConnectorId`].
    pub file: FileConnectorId,
    /// Whether an inline `INVALID KEY` handler was written.
    pub inline_presence: HirInlineClausePresence,
    /// `INVALID KEY` handler statements.
    pub on_invalid_key: Vec<HirStmt>,
    /// `NOT INVALID KEY` handler statements.
    pub not_on_invalid_key: Vec<HirStmt>,
    /// Candidate `DECLARATIVES` bindings.
    pub decls: HirFileDeclSet,
    /// Statement source span.
    pub span: SourceSpan,
}

/// Single target entry in [`HirFileDeletePhysicalStmt`] (`DELETE FILE`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirDeletePhysicalEntry {
    /// Target [`FileConnectorId`].
    pub file: FileConnectorId,
    /// Candidate `DECLARATIVES` bindings.
    pub decls: HirFileDeclSet,
}

/// Payload of [`HirStmt::FileDeletePhysical`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirFileDeletePhysicalStmt {
    /// Target files to physically remove.
    pub entries: Vec<HirDeletePhysicalEntry>,
    /// Whether an inline `ON EXCEPTION` / `INVALID KEY` handler was written.
    pub inline_presence: HirInlineClausePresence,
    /// `ON EXCEPTION` handler statements.
    pub on_exception: Vec<HirStmt>,
    /// `NOT ON EXCEPTION` handler statements.
    pub not_on_exception: Vec<HirStmt>,
    /// Statement source span.
    pub span: SourceSpan,
}

/// Relational operator on `START ... KEY IS ...` in HIR.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HirStartRelation {
    /// `KEY = k`.
    Equal,
    /// `KEY > k`.
    Greater,
    /// `KEY >= k` (`NOT <`).
    GreaterOrEqual,
    /// `KEY < k`.
    Less,
    /// `KEY <= k` (`NOT >`).
    LessOrEqual,
}

/// Positioning mode on [`HirFileStartStmt`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HirStartMode {
    /// ISO 2023 `START file FIRST`.
    First,
    /// ISO 2023 `START file LAST`.
    Last,
    /// Key comparison positioning (`START file [KEY IS rel_op key [WITH SIZE n]]`).
    Relation {
        /// Comparison relation.
        relation: HirStartRelation,
        /// Key index (`0` = primary/relative key, `1..` = 1-based alternate key).
        key_index: u16,
        /// Optional explicit key source place (for partial/subordinate key prefixes).
        key_place: Option<Box<HirPlace>>,
        /// Optional explicit `WITH SIZE/LENGTH` expression.
        key_length: Option<Box<HirExpr>>,
    },
}

/// Payload of [`HirStmt::FileStart`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirFileStartStmt {
    /// Target [`FileConnectorId`].
    pub file: FileConnectorId,
    /// Positioning mode.
    pub mode: HirStartMode,
    /// Whether an inline `INVALID KEY` handler was written.
    pub inline_presence: HirInlineClausePresence,
    /// `INVALID KEY` handler statements.
    pub on_invalid_key: Vec<HirStmt>,
    /// `NOT INVALID KEY` handler statements.
    pub not_on_invalid_key: Vec<HirStmt>,
    /// Candidate `DECLARATIVES` bindings.
    pub decls: HirFileDeclSet,
    /// Statement source span.
    pub span: SourceSpan,
}

/// Payload of [`HirStmt::FileUnlock`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirFileUnlockStmt {
    /// Target [`FileConnectorId`].
    pub file: FileConnectorId,
    /// Candidate `DECLARATIVES` bindings.
    pub decls: HirFileDeclSet,
    /// Statement source span.
    pub span: SourceSpan,
}

/// Single sort/merge key field descriptor inside an `SD` record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirSortKeyDesc {
    /// `Ascending` vs `Descending`.
    pub direction: HirSortDirection,
    /// Zero-based byte offset from the start of the `SD` record area.
    pub offset: u32,
    /// Key field byte width (`>= 1`).
    pub length: u32,
    /// Resolved key [`HirType`] (selects alphanumeric vs algebraic decimal/binary/float comparison).
    pub ty: HirType,
}
