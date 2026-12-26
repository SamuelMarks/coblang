//! Canonical, strongly-typed, symbol-resolved High-Level IR for COBOL.

/// ANSI COBOL-68/74/85 Communications Module HIR nodes.
pub mod comm_hir;
/// Milestone M18 (`REPORT SECTION`) and Milestone M19 (`SCREEN SECTION` & TUI) HIR nodes.
pub mod m18_m19_hir;
/// Milestone M20 HIR nodes for `XML`, `JSON`, and Object-Oriented COBOL (`CLASS-ID` / `INVOKE`).
pub mod m20_hir;
pub use comm_hir::*;
pub use m18_m19_hir::*;
pub use m20_hir::*;

/// Submodule `places_and_exprs` of `src`.
mod places_and_exprs;
/// Submodule `stmts_and_program` of `src`.
mod stmts_and_program;
/// Submodule `types_and_storage` of `src`.
mod types_and_storage;

pub use self::places_and_exprs::{
    HirAdvancingSide, HirAlgebraicSpec, HirAltEntrySpec, HirCheckExceptionStmt,
    HirCloseDisposition, HirCondition, HirDebugContents, HirDebugTraceStmt, HirDeclRef,
    HirDeletePhysicalEntry, HirExtIntrinsic, HirFileCloseEntry, HirFileCloseStmt, HirFileDeclSet,
    HirFileDeletePhysicalStmt, HirFileDeleteStmt, HirFileOpenEntry, HirFileOpenStmt,
    HirFileReadStmt, HirFileRetrySpec, HirFileRewriteStmt, HirFileStartStmt, HirFileUnlockStmt,
    HirFileWriteStmt, HirFlowExitKind, HirInlineClausePresence, HirLoopKind, HirM12Arg,
    HirM12Callee, HirM12FunctionCall, HirOpenMode, HirOpenOption, HirRaiseStmt, HirRaiseTarget,
    HirReadLockPolicy, HirReadMode, HirRelOp, HirResumeStmt, HirResumeTarget, HirRewriteLockPolicy,
    HirSeqReadDir, HirSetTurnStmt, HirSliceBound, HirSortKeyDesc, HirStartMode, HirStartRelation,
    HirStmt, HirTableSlice, HirTruthValue, HirTurnMode, HirTurnTarget, HirWriteAdvancing,
    HirWriteHandlerKind,
};
pub use self::stmts_and_program::{
    HirAcceptSourceKind, HirAcceptSpec, HirAcceptTarget, HirAdvancing, HirAllocateInit,
    HirAllocateSize, HirAllocateSpec, HirAlphabetTable, HirArithmeticMode, HirCallArg,
    HirCallReturning, HirCallSpec, HirClass, HirCustomClass, HirDebugCompileMode,
    HirDeclarativeFileKey, HirDeclarativeRule, HirDeclarativeTrigger, HirDisplayDevice,
    HirDisplayStyle, HirDivideRemainderSpec, HirEcDeclarativeRule, HirEnvTargetKind, HirFreeTarget,
    HirFunction, HirGlobalFlag, HirInitFiller, HirInitValueMode, HirInitialState, HirInspectAction,
    HirInspectConvertSpec, HirInspectQualifier, HirInspectReplaceClause, HirInspectSpec,
    HirInspectTallyClause, HirInspectWindow, HirInternalCharset, HirLoopTest, HirM13UnitSpec,
    HirMergeFileStmt, HirModule, HirOdoSlideMode, HirParagraph, HirParamLengthMode,
    HirParamOptionality, HirParamSource, HirPassingMode, HirPerformStyle, HirPointerTarget,
    HirPointerValue, HirProcKind, HirProgram, HirProgramFormatting, HirRecursivity, HirReleaseStmt,
    HirReturnMode, HirReturnStmt, HirRounding, HirSetPointerSpec, HirSignConvention,
    HirSortDuplicates, HirSortFileStmt, HirSortInput, HirSortOutput, HirSortTableKey,
    HirSortTableSpec, HirSortTransferFile, HirStepDir, HirStringDelim, HirStringSpec,
    HirSwitchSpec, HirUnstringMode, HirUnstringSpec, HirUnstringTargetSpec, HirUsingParam,
    ResolvedHirModule,
};
pub use self::types_and_storage::{
    BinaryEndianness, BlankZeroSpec, Comp6Mode, DataCategory, DynamicOdoPresence, FloatBinaryWidth,
    FloatDecimalWidth, HirAltKeySpec, HirAltKeySuppression, HirAssignSpec, HirBinOp,
    HirCondition88, HirConnectorKind, HirConnectorSharing, HirConstValue, HirDataItem,
    HirDecimalSign, HirDuplicateKeyPolicy, HirExpr, HirExternalCaseMode, HirFigurative,
    HirFileAccessMode, HirFileConnector, HirFileFormatOverride, HirFileLockMode,
    HirFileOptionality, HirFileOrganization, HirFileSharingMode, HirKeyCollationOverride,
    HirKeySegment, HirLinageClause, HirLinageParam, HirOccursDim, HirPlace, HirPrintAdvancingMode,
    HirRecordFormat, HirRefMod, HirSortDirection, HirStorageSection, HirTableKey, HirType,
    JustifiedSpec, NumericSignSpec, PicEditOp, Signedness, TruncationPolicy,
};

/// Bitmask of active `EC-*` runtime checks enabled via `>>TURN` or dialect flags at a statement/place.
#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct ExceptionCheckMask(u32);
