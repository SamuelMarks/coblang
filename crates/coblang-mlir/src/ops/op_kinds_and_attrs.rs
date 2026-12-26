//! Cohesive `op_kinds_and_attrs` submodule for `ops`.

use crate::context::CobolMlirContext;
use coblang_common::{CoblangError, Result};
use melior::ir::attribute::{IntegerAttribute, StringAttribute};
use melior::ir::operation::OperationBuilder;
use melior::ir::r#type::IntegerType;
use melior::ir::{Attribute, Identifier, Location, Operation, Region, Type};
use std::fmt::Write as _;

/// Exhaustive enumeration of all custom `cobol` MLIR dialect operation kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CobolOpKind {
    /// `cobol.program` — compilation unit procedure body.
    Program,
    /// `cobol.storage` — module-level static/working/external byte buffer.
    Storage,
    /// `cobol.field_view` — typed byte-window pointer into a `cobol.storage` buffer.
    FieldView,
    /// `cobol.subscript` — multi-dimensional table element offset calculation.
    Subscript,
    /// `cobol.refmod` — 1-based reference-modification slice calculation.
    RefMod,
    /// `cobol.move` — elementary or group data movement.
    Move,
    /// `cobol.init` — `INITIALIZE` byte-fill operation.
    Init,
    /// `cobol.arith` — exact decimal or binary arithmetic operation.
    Arith,
    /// `cobol.div_rem` — combined quotient + remainder division.
    DivRem,
    /// `cobol.cmp` — relational comparison returning `i1`.
    Cmp,
    /// `cobol.class_check` — `IS NUMERIC` / `IS ALPHABETIC` class condition returning `i1`.
    ClassCheck,
    /// `cobol.sign_check` — `IS POSITIVE` / `NEGATIVE` / `ZERO` sign condition returning `i1`.
    SignCheck,
    /// `cobol.perform_range` — out-of-line `PERFORM p1 THRU p2` invocation.
    PerformRange,
    /// `cobol.alter` — `ALTER p1 TO PROCEED TO p2` target mutation.
    Alter,
    /// `cobol.call` — static or dynamic subprogram `CALL`.
    Call,
    /// `cobol.cancel` — `CANCEL` subprogram state reset.
    Cancel,
    /// `cobol.display` — multi-operand `DISPLAY` output emission.
    Display,
    /// `cobol.accept` — `ACCEPT` input/temporal/environment capture.
    Accept,
    /// `cobol.string` — `STRING` concatenation verb.
    StringVerb,
    /// `cobol.unstring` — `UNSTRING` splitting verb.
    UnstringVerb,
    /// `cobol.inspect` — `INSPECT` tallying/replacing/converting verb.
    Inspect,
    /// `cobol.file_op` — `OPEN`/`CLOSE`/`READ`/`WRITE`/`REWRITE`/`DELETE`/`START` file operation.
    FileOp,
    /// `cobol.sort_merge` — `SORT` / `MERGE` session operation.
    SortMerge,
    /// `cobol.report` — `INITIATE` / `GENERATE` / `TERMINATE` Report Writer operation.
    Report,
    /// `cobol.screen` — `SCREEN SECTION` TUI display/accept operation.
    Screen,
    /// `cobol.xml_json` — `XML` / `JSON` parse or generate operation.
    XmlJson,
    /// `cobol.set_return_code` — writes `i32` into owning `RETURN-CODE` slot.
    SetReturnCode,
    /// `cobol.get_return_code` — reads `i32` from owning `RETURN-CODE` slot.
    GetReturnCode,
    /// `cobol.stop_run` — run-unit termination with `i32` exit code.
    StopRun,
    /// `cobol.goback` — `GOBACK` or `EXIT PROGRAM` control-flow return.
    Goback,
    /// `cobol.trim` — `FUNCTION TRIM` zero-copy `(ptr, len)` view computation.
    Trim,
    /// `cobol.rt_dispatch` — typed runtime descriptor/decimal/initialize/display C-ABI call.
    RtDispatch,
    /// `cobol.loop` — structured `PERFORM` loop (`cond`, `body`, and `step` regions).
    Loop,
    /// `cobol.sentence` — sentence scope anchoring `NEXT SENTENCE` transfers.
    Sentence,
    /// `cobol.flow_exit` — `EXIT PARAGRAPH/SECTION/PERFORM [CYCLE]` or `NEXT SENTENCE` transfer.
    FlowExit,
    /// `cobol.goto` — static, `DEPENDING ON`, or `ALTER`able paragraph jump.
    Goto,
    /// `cobol.yield` — region value/control yield inside `cobol.loop` and `cobol.sentence`.
    Yield,
}

impl CobolOpKind {
    /// Returns the canonical `"cobol.<op>"` MLIR operation name for `self`.
    #[must_use]
    pub const fn op_name(self) -> &'static str {
        match self {
            Self::Program => "cobol.program",
            Self::Storage => "cobol.storage",
            Self::FieldView => "cobol.field_view",
            Self::Subscript => "cobol.subscript",
            Self::RefMod => "cobol.refmod",
            Self::Move => "cobol.move",
            Self::Init => "cobol.init",
            Self::Arith => "cobol.arith",
            Self::DivRem => "cobol.div_rem",
            Self::Cmp => "cobol.cmp",
            Self::ClassCheck => "cobol.class_check",
            Self::SignCheck => "cobol.sign_check",
            Self::PerformRange => "cobol.perform_range",
            Self::Alter => "cobol.alter",
            Self::Call => "cobol.call",
            Self::Cancel => "cobol.cancel",
            Self::Display => "cobol.display",
            Self::Accept => "cobol.accept",
            Self::StringVerb => "cobol.string",
            Self::UnstringVerb => "cobol.unstring",
            Self::Inspect => "cobol.inspect",
            Self::FileOp => "cobol.file_op",
            Self::SortMerge => "cobol.sort_merge",
            Self::Report => "cobol.report",
            Self::Screen => "cobol.screen",
            Self::XmlJson => "cobol.xml_json",
            Self::SetReturnCode => "cobol.set_return_code",
            Self::GetReturnCode => "cobol.get_return_code",
            Self::StopRun => "cobol.stop_run",
            Self::Goback => "cobol.goback",
            Self::Trim => "cobol.trim",
            Self::RtDispatch => "cobol.rt_dispatch",
            Self::Loop => "cobol.loop",
            Self::Sentence => "cobol.sentence",
            Self::FlowExit => "cobol.flow_exit",
            Self::Goto => "cobol.goto",
            Self::Yield => "cobol.yield",
        }
    }

    /// Parses a `"cobol.<op>"` name into its strongly-typed [`CobolOpKind`].
    ///
    /// # Arguments
    ///
    /// * `name` - Full MLIR operation name string.
    #[must_use]
    pub fn from_op_name(name: &str) -> Option<Self> {
        match name {
            "cobol.program" => Some(Self::Program),
            "cobol.storage" => Some(Self::Storage),
            "cobol.field_view" => Some(Self::FieldView),
            "cobol.subscript" => Some(Self::Subscript),
            "cobol.refmod" => Some(Self::RefMod),
            "cobol.move" => Some(Self::Move),
            "cobol.init" => Some(Self::Init),
            "cobol.arith" => Some(Self::Arith),
            "cobol.div_rem" => Some(Self::DivRem),
            "cobol.cmp" => Some(Self::Cmp),
            "cobol.class_check" => Some(Self::ClassCheck),
            "cobol.sign_check" => Some(Self::SignCheck),
            "cobol.perform_range" => Some(Self::PerformRange),
            "cobol.alter" => Some(Self::Alter),
            "cobol.call" => Some(Self::Call),
            "cobol.cancel" => Some(Self::Cancel),
            "cobol.display" => Some(Self::Display),
            "cobol.accept" => Some(Self::Accept),
            "cobol.string" => Some(Self::StringVerb),
            "cobol.unstring" => Some(Self::UnstringVerb),
            "cobol.inspect" => Some(Self::Inspect),
            "cobol.file_op" => Some(Self::FileOp),
            "cobol.sort_merge" => Some(Self::SortMerge),
            "cobol.report" => Some(Self::Report),
            "cobol.screen" => Some(Self::Screen),
            "cobol.xml_json" => Some(Self::XmlJson),
            "cobol.set_return_code" => Some(Self::SetReturnCode),
            "cobol.get_return_code" => Some(Self::GetReturnCode),
            "cobol.stop_run" => Some(Self::StopRun),
            "cobol.goback" => Some(Self::Goback),
            "cobol.trim" => Some(Self::Trim),
            "cobol.rt_dispatch" => Some(Self::RtDispatch),
            "cobol.loop" => Some(Self::Loop),
            "cobol.sentence" => Some(Self::Sentence),
            "cobol.flow_exit" => Some(Self::FlowExit),
            "cobol.goto" => Some(Self::Goto),
            "cobol.yield" => Some(Self::Yield),
            _ => None,
        }
    }
}

/// Returns `true` when `name` uses the `"cobol."` dialect namespace prefix.
///
/// # Arguments
///
/// * `name` - Full MLIR operation name string.
#[must_use]
pub fn is_cobol_dialect_name(name: &str) -> bool {
    name.starts_with("cobol.")
}

/// Program `IS INITIAL` state reset attribute on [`CobolProgramOp`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InitialStateMode {
    /// Static `WORKING-STORAGE` persists across calls (default).
    Retained,
    /// `IS INITIAL` resets `WORKING-STORAGE` on each entry.
    Initial,
}

impl InitialStateMode {
    /// Returns the attribute tag string for `self`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Retained => "retained",
            Self::Initial => "initial",
        }
    }
}

/// Program `RECURSIVE` capability attribute on [`CobolProgramOp`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RecursivityMode {
    /// Non-recursive program (default).
    NonRecursive,
    /// `RECURSIVE` program.
    Recursive,
}

impl RecursivityMode {
    /// Returns the attribute tag string for `self`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NonRecursive => "non_recursive",
            Self::Recursive => "recursive",
        }
    }
}

/// Calling convention attribute on [`CobolProgramOp`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EntryConventionMode {
    /// Standard COBOL module convention.
    Cobol,
    /// Standard C calling convention.
    C,
    /// Static linkage convention.
    Static,
    /// Platform `STDCALL` convention.
    Stdcall,
}

impl EntryConventionMode {
    /// Returns the attribute tag string for `self`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Cobol => "cobol",
            Self::C => "c",
            Self::Static => "static",
            Self::Stdcall => "stdcall",
        }
    }
}

/// Backing storage section kind for [`CobolStorageOp`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StorageKind {
    /// Program-private static `WORKING-STORAGE`.
    Working,
    /// Per-invocation `LOCAL-STORAGE`.
    Local,
    /// Run-unit shared `EXTERNAL` segment.
    External,
    /// Read-only literal pool entry.
    StaticConst,
}

impl StorageKind {
    /// Returns the attribute tag string for `self`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Working => "working",
            Self::Local => "local",
            Self::External => "external",
            Self::StaticConst => "static_const",
        }
    }
}

/// Field representation descriptor carried on `CobolFieldViewOp`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FieldAttrDesc {
    /// Runtime display/codec tag (`0` raw bytes, `1` i32, `2` u32, `3` BE signed, `4` BE unsigned).
    pub kind_tag: u8,
    /// Declared decimal digit count.
    pub digits: u8,
    /// Signed decimal scale factor.
    pub scale: i16,
}

/// Elementary data movement flavor on `CobolMoveOp`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MoveEncodingKind {
    /// Store `i32` SSA source into big-endian integer destination (`1`, `2`, `4`, or `8` bytes).
    Int32ToBigEndian,
    /// Store `i32` SSA source into native-endian integer destination (`1`, `2`, `4`, or `8` bytes).
    Int32ToNativeEndian,
    /// Copy/space-pad raw alphanumeric bytes from `!llvm.ptr` source to `!llvm.ptr` destination.
    RawBytesCopyPad,
}

impl MoveEncodingKind {
    /// Returns the attribute tag string for `self`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Int32ToBigEndian => "i32_to_be",
            Self::Int32ToNativeEndian => "i32_to_ne",
            Self::RawBytesCopyPad => "bytes_copy_pad",
        }
    }
}

/// Bounds-checking mode on `CobolSubscriptOp` and `CobolRefModOp`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BoundsCheckMode {
    /// Omit runtime bounds check (`EC-BOUND-*` disabled).
    Unchecked,
    /// Emit `EC-BOUND-*` check.
    Checked,
}

impl BoundsCheckMode {
    /// Returns the attribute tag string for `self`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unchecked => "unchecked",
            Self::Checked => "checked",
        }
    }
}

/// Character byte width on `CobolRefModOp`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CharByteWidth {
    /// Single-byte ASCII / EBCDIC (`1` byte per character).
    SingleByte,
    /// `NATIONAL` UTF-16 (`2` bytes per code unit).
    Utf16TwoByte,
    /// `UTF-8` variable character width.
    Utf8Variable,
}

impl CharByteWidth {
    /// Returns the attribute tag string for `self`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SingleByte => "1",
            Self::Utf16TwoByte => "2",
            Self::Utf8Variable => "utf8",
        }
    }
}

/// `INITIALIZE` category policy on `CobolInitOp`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InitPolicy {
    /// Fill with category default byte (`0x00` binary, `'0'` zoned, `' '` alphanumeric).
    DefaultCategory,
    /// Restore Data Division `VALUE` clause.
    DefinedValue,
}

impl InitPolicy {
    /// Returns the attribute tag string for `self`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DefaultCategory => "default",
            Self::DefinedValue => "defined_value",
        }
    }
}

/// Arithmetic operator selector on `CobolArithOp`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ArithKind {
    /// Addition (`ADD` / `+`).
    Add,
    /// Subtraction (`SUBTRACT` / `-`).
    Sub,
    /// Multiplication (`MULTIPLY` / `*`).
    Mul,
    /// Division (`DIVIDE` / `/`).
    Div,
    /// Exponentiation (`**`).
    Pow,
}

impl ArithKind {
    /// Returns the attribute tag string for `self`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Add => "add",
            Self::Sub => "sub",
            Self::Mul => "mul",
            Self::Div => "div",
            Self::Pow => "pow",
        }
    }
}

/// Decimal rounding policy on `CobolArithOp` and `CobolDivRemOp`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RoundingMode {
    /// Unrounded truncation toward zero.
    Truncate,
    /// Standard `ROUNDED` nearest-away-from-zero.
    NearestAwayFromZero,
}

impl RoundingMode {
    /// Returns the attribute tag string for `self`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Truncate => "truncate",
            Self::NearestAwayFromZero => "nearest_away_from_zero",
        }
    }
}

/// `ON SIZE ERROR` handling policy on `CobolArithOp` and `CobolDivRemOp`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SizeErrorBranch {
    /// No `ON SIZE ERROR` handler attached.
    Ignore,
    /// `ON SIZE ERROR` handler or `EC-SIZE-*` active.
    CheckOverflow,
}

impl SizeErrorBranch {
    /// Returns the attribute tag string for `self`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ignore => "ignore",
            Self::CheckOverflow => "check",
        }
    }
}

/// Relational comparison operator on `CobolCmpOp`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RelOp {
    /// `=`
    Eq,
    /// `<>`
    Ne,
    /// `<`
    Lt,
    /// `<=`
    Le,
    /// `>`
    Gt,
    /// `>=`
    Ge,
}

impl RelOp {
    /// Returns the attribute tag string for `self`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Eq => "eq",
            Self::Ne => "ne",
            Self::Lt => "lt",
            Self::Le => "le",
            Self::Gt => "gt",
            Self::Ge => "ge",
        }
    }
}

/// Collating-sequence identifier newtype (`0` = native ASCII).
#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct CollatingSeqId(pub u32);

/// Character class condition kind on `CobolClassCheckOp`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ClassConditionKind {
    /// `IS NUMERIC`
    Numeric,
    /// `IS ALPHABETIC`
    Alphabetic,
    /// `IS ALPHABETIC-LOWER`
    AlphabeticLower,
    /// `IS ALPHABETIC-UPPER`
    AlphabeticUpper,
}

impl ClassConditionKind {
    /// Returns the attribute tag string for `self`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Numeric => "numeric",
            Self::Alphabetic => "alphabetic",
            Self::AlphabeticLower => "alphabetic_lower",
            Self::AlphabeticUpper => "alphabetic_upper",
        }
    }
}

/// Algebraic sign condition kind on `CobolSignCheckOp`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SignConditionKind {
    /// `IS POSITIVE`
    Positive,
    /// `IS NEGATIVE`
    Negative,
    /// `IS ZERO`
    Zero,
}

impl SignConditionKind {
    /// Returns the attribute tag string for `self`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Positive => "positive",
            Self::Negative => "negative",
            Self::Zero => "zero",
        }
    }
}

/// Subprogram resolution mode on `CobolCallOp`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CallDispatchKind {
    /// Direct intra-module function call (`CALL "nested-or-sibling"`).
    StaticSymbol,
    /// Runtime `coblang_rt_call_dynamic` shared-module resolution (`CALL "mod1"`).
    DynamicLiteral,
    /// Runtime variable-named dynamic `CALL identifier`.
    DynamicValue,
}

impl CallDispatchKind {
    /// Returns the attribute tag string for `self`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::StaticSymbol => "static",
            Self::DynamicLiteral => "dynamic_lit",
            Self::DynamicValue => "dynamic_val",
        }
    }
}

/// Exception branch policy on `CobolCallOp` and `CobolAcceptOp`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ExceptionBranches {
    /// No `ON EXCEPTION` clause attached.
    None,
    /// `ON EXCEPTION` / `NOT ON EXCEPTION` active.
    Handled,
}

impl ExceptionBranches {
    /// Returns the attribute tag string for `self`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Handled => "handled",
        }
    }
}

/// `ACCEPT` input source kind on `CobolAcceptOp`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AcceptSourceKind {
    /// Standard input (`SYSIN` / `CONSOLE`).
    Console,
    /// `ACCEPT FROM DATE [YYYYMMDD]`.
    Date,
    /// `ACCEPT FROM DAY [YYYYDDD]`.
    Day,
    /// `ACCEPT FROM DAY-OF-WEEK`.
    DayOfWeek,
    /// `ACCEPT FROM TIME`.
    Time,
    /// `ACCEPT FROM COMMAND-LINE` / `ARGUMENT-VALUE`.
    CommandLine,
    /// `ACCEPT FROM ENVIRONMENT-VALUE`.
    Environment,
}

impl AcceptSourceKind {
    /// Returns the attribute tag string for `self`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Console => "console",
            Self::Date => "date",
            Self::Day => "day",
            Self::DayOfWeek => "day_of_week",
            Self::Time => "time",
            Self::CommandLine => "command_line",
            Self::Environment => "environment",
        }
    }
}

/// File I/O verb selector on `CobolFileOp`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FileVerbKind {
    /// `OPEN`
    Open,
    /// `CLOSE`
    Close,
    /// `READ`
    Read,
    /// `WRITE`
    Write,
    /// `REWRITE`
    Rewrite,
    /// `DELETE`
    Delete,
    /// `START`
    Start,
}

impl FileVerbKind {
    /// Returns the attribute tag string for `self`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Close => "close",
            Self::Read => "read",
            Self::Write => "write",
            Self::Rewrite => "rewrite",
            Self::Delete => "delete",
            Self::Start => "start",
        }
    }
}

/// Return semantic flavor on `CobolGobackOp`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GobackMode {
    /// `GOBACK` / implicit end-of-program return.
    Goback,
    /// `EXIT PROGRAM` (returns when inside a `CALL`ed subprogram; no-op in top-level main).
    ExitProgram,
    /// Synthetic end-of-paragraph normal fallthrough (`action == 0`).
    ParaFallthrough,
}

impl GobackMode {
    /// Returns the attribute tag string for `self`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Goback => "goback",
            Self::ExitProgram => "exit_program",
            Self::ParaFallthrough => "para_fallthrough",
        }
    }
}

/// Encodes raw bytes as uppercase hexadecimal ASCII characters.
///
/// # Arguments
///
/// * `bytes` - Raw byte slice to encode.
#[must_use]
pub fn encode_hex_bytes(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().saturating_mul(2));
    for &b in bytes {
        let _ignored = write!(out, "{b:02X}");
    }
    out
}

/// Decodes an even-length hexadecimal string produced by [`encode_hex_bytes`].
///
/// # Arguments
///
/// * `hex` - Even-length ASCII hex string.
///
/// # Errors
///
/// Returns [`CoblangError::MlirVerification`] if `hex` has odd length or non-hex digits.
pub fn decode_hex_bytes(hex: &str) -> Result<Vec<u8>> {
    if !hex.len().is_multiple_of(2) {
        return Err(CoblangError::MlirVerification {
            stage: coblang_common::MlirVerifyStage::StorageHexInit,
            ir_snippet: String::from(hex),
            message: String::from("odd-length `init_hex` attribute on `cobol.storage`"),
        });
    }
    let mut out = Vec::with_capacity(hex.len() / 2);
    for pair in hex.as_bytes().as_chunks::<2>().0 {
        let s = core::str::from_utf8(pair).unwrap_or("ZZ");
        let byte = u8::from_str_radix(s, 16).map_err(|_err| CoblangError::MlirVerification {
            stage: coblang_common::MlirVerifyStage::StorageHexInit,
            ir_snippet: String::from(hex),
            message: format!("invalid hex byte `{s}` in `init_hex`"),
        })?;
        out.push(byte);
    }
    Ok(out)
}

/// Finalizes an [`OperationBuilder`] into an [`Operation`], mapping failures to [`CoblangError::MlirVerification`].
///
/// # Arguments
///
/// * `builder` - Configured `melior` [`OperationBuilder`].
/// * `op_label` - Static operation name for diagnostic attribution.
///
/// # Errors
///
/// Returns [`CoblangError::MlirVerification`] if MLIR rejects operation construction.
pub fn finish_op_build<'c>(
    builder: OperationBuilder<'c>,
    op_label: &'static str,
) -> Result<Operation<'c>> {
    match builder.build() {
        Ok(op) => Ok(op),
        Err(err) => Err(CoblangError::MlirVerification {
            stage: coblang_common::MlirVerifyStage::OperationBuild,
            ir_snippet: String::from(op_label),
            message: err.to_string(),
        }),
    }
}

/// Unwraps a constructed [`Operation`] or falls back to `llvm.unreachable` at `loc` without panicking.
///
/// # Arguments
///
/// * `res` - Operation construction result.
/// * `loc` - Fallback [`Location`].
#[must_use]
pub fn unwrap_built_op<'c>(res: Result<Operation<'c>>, loc: Location<'c>) -> Operation<'c> {
    res.unwrap_or_else(|_| melior::dialect::llvm::unreachable(loc))
}

/// Helper creating an `(Identifier, StringAttribute)` pair.
///
/// # Arguments
///
/// * `ctx` - Owning [`CobolMlirContext`].
/// * `key` - Attribute identifier name.
/// * `val` - String attribute payload.
pub(super) fn str_attr<'c>(
    ctx: &'c CobolMlirContext,
    key: &str,
    val: &str,
) -> (Identifier<'c>, Attribute<'c>) {
    (
        Identifier::new(ctx.raw(), key),
        StringAttribute::new(ctx.raw(), val).into(),
    )
}

/// Helper creating an `(Identifier, IntegerAttribute)` `i64` pair.
///
/// # Arguments
///
/// * `ctx` - Owning [`CobolMlirContext`].
/// * `key` - Attribute identifier name.
/// * `val` - Signed 64-bit integer attribute payload.
pub(super) fn i64_attr<'c>(
    ctx: &'c CobolMlirContext,
    key: &str,
    val: i64,
) -> (Identifier<'c>, Attribute<'c>) {
    let i64_ty = IntegerType::new(ctx.raw(), 64).into();
    (
        Identifier::new(ctx.raw(), key),
        IntegerAttribute::new(i64_ty, val).into(),
    )
}

/// Returns the `!llvm.ptr` opaque pointer [`Type`] in `ctx`.
///
/// # Arguments
///
/// * `ctx` - Owning [`CobolMlirContext`].
#[must_use]
pub fn llvm_ptr_type(ctx: &CobolMlirContext) -> Type<'_> {
    melior::dialect::llvm::r#type::pointer(ctx.raw(), 0)
}

/// Builder for `cobol.program`.
#[derive(Debug)]
pub struct CobolProgramOp<'c> {
    /// Canonical mangled program symbol name.
    pub sym_name: String,
    /// Optional raw C alias (`""` when omitted).
    pub raw_c_alias: String,
    /// Owning `RETURN-CODE` storage symbol name.
    pub rc_slot_sym: String,
    /// `IS INITIAL` state policy.
    pub initial_state: InitialStateMode,
    /// `RECURSIVE` policy.
    pub recursivity: RecursivityMode,
    /// Calling convention.
    pub entry_convention: EntryConventionMode,
    /// Single-region procedure body.
    pub body: Region<'c>,
}

impl<'c> CobolProgramOp<'c> {
    /// Builds the `cobol.program` [`Operation`].
    ///
    /// # Arguments
    ///
    /// * `ctx` - Owning [`CobolMlirContext`].
    /// * `location` - Source location of the `PROGRAM-ID`.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::MlirVerification`] if operation construction fails.
    pub fn build(self, ctx: &'c CobolMlirContext, location: Location<'c>) -> Result<Operation<'c>> {
        self.build_with_c_abi_params("", ctx, location)
    }

    /// Builds the `cobol.program` [`Operation`] with an optional comma-separated `c_abi_params` descriptor.
    ///
    /// # Arguments
    ///
    /// * `c_abi_params` - Comma-separated C-ABI parameter descriptors for `raw_c_alias` (`""` when none).
    /// * `ctx` - Owning [`CobolMlirContext`].
    /// * `location` - Source location of the `PROGRAM-ID` or `ENTRY`.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::MlirVerification`] if operation construction fails.
    pub fn build_with_c_abi_params(
        self,
        c_abi_params: &str,
        ctx: &'c CobolMlirContext,
        location: Location<'c>,
    ) -> Result<Operation<'c>> {
        let kind = CobolOpKind::Program;
        let mut attrs = vec![
            str_attr(ctx, "sym_name", &self.sym_name),
            str_attr(ctx, "raw_c_alias", &self.raw_c_alias),
            str_attr(ctx, "rc_slot_sym", &self.rc_slot_sym),
            str_attr(ctx, "initial_state", self.initial_state.as_str()),
            str_attr(ctx, "recursivity", self.recursivity.as_str()),
            str_attr(ctx, "entry_convention", self.entry_convention.as_str()),
        ];
        if !c_abi_params.is_empty() {
            attrs.push(str_attr(ctx, "c_abi_params", c_abi_params));
        }
        let builder = OperationBuilder::new(kind.op_name(), location)
            .add_attributes(&attrs)
            .add_regions([self.body]);
        finish_op_build(builder, kind.op_name())
    }
}

/// Builder for `cobol.storage`.
#[derive(Debug)]
pub struct CobolStorageOp<'a> {
    /// Global storage symbol name.
    pub sym_name: &'a str,
    /// Storage lifetime/visibility category.
    pub storage_kind: StorageKind,
    /// Total static byte size (`>= 1`).
    pub byte_size: u32,
    /// Byte alignment (`1`, `2`, `4`, `8`, or `16`).
    pub alignment: u32,
    /// Initial byte image (`len == byte_size`).
    pub init_bytes: &'a [u8],
}

impl CobolStorageOp<'_> {
    /// Builds the `cobol.storage` [`Operation`].
    ///
    /// # Arguments
    ///
    /// * `ctx` - Owning [`CobolMlirContext`].
    /// * `location` - Source location of the data item or literal.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::MlirVerification`] if operation construction fails.
    pub fn build<'c>(
        self,
        ctx: &'c CobolMlirContext,
        location: Location<'c>,
    ) -> Result<Operation<'c>> {
        let kind = CobolOpKind::Storage;
        let hex = encode_hex_bytes(self.init_bytes);
        let builder = OperationBuilder::new(kind.op_name(), location).add_attributes(&[
            str_attr(ctx, "sym_name", self.sym_name),
            str_attr(ctx, "storage_kind", self.storage_kind.as_str()),
            i64_attr(ctx, "byte_size", i64::from(self.byte_size)),
            i64_attr(ctx, "alignment", i64::from(self.alignment)),
            str_attr(ctx, "init_hex", &hex),
        ]);
        finish_op_build(builder, kind.op_name())
    }
}
