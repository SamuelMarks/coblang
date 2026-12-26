//! Strongly-typed `cobol.*` MLIR 20 operation builders and attribute descriptors.
//!
//! Zero raw `"cobol.*"` operation name strings appear outside this module.

/// Submodule `arith_call_and_flow_ops` of `ops`.
mod arith_call_and_flow_ops;
/// Submodule `decl_and_data_ops` of `ops`.
mod decl_and_data_ops;
/// Submodule `op_kinds_and_attrs` of `ops`.
mod op_kinds_and_attrs;

pub use self::arith_call_and_flow_ops::{
    CobolFlowExitOp, CobolGobackOp, CobolGotoOp, CobolLoopOp, CobolRtDispatchOp, CobolSentenceOp,
    CobolStopRunOp, CobolTrimOp, CobolYieldOp, RtDispatchTarget, RtReturnKind,
};
pub use self::decl_and_data_ops::{
    CobolAcceptOp, CobolAlterOp, CobolArithOp, CobolCallOp, CobolCancelOp, CobolClassCheckOp,
    CobolCmpOp, CobolDisplayOp, CobolDivRemOp, CobolFieldViewOp, CobolFileOp, CobolInitOp,
    CobolInspectOp, CobolMoveOp, CobolPerformRangeOp, CobolRefModOp, CobolReportOp, CobolScreenOp,
    CobolSetReturnCodeOp, CobolSignCheckOp, CobolSortMergeOp, CobolStringOp, CobolSubscriptOp,
    CobolUnstringOp, CobolXmlJsonOp,
};
pub use self::op_kinds_and_attrs::{
    AcceptSourceKind, ArithKind, BoundsCheckMode, CallDispatchKind, CharByteWidth,
    ClassConditionKind, CobolOpKind, CobolProgramOp, CobolStorageOp, CollatingSeqId,
    EntryConventionMode, ExceptionBranches, FieldAttrDesc, FileVerbKind, GobackMode, InitPolicy,
    InitialStateMode, MoveEncodingKind, RecursivityMode, RelOp, RoundingMode, SignConditionKind,
    SizeErrorBranch, StorageKind, decode_hex_bytes, encode_hex_bytes, finish_op_build,
    is_cobol_dialect_name, llvm_ptr_type, unwrap_built_op,
};

/// Builder for `cobol.get_return_code` (`-> i32`).
#[derive(Debug)]
pub struct CobolGetReturnCodeOp;
