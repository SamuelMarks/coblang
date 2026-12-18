//! Strongly-typed Milestone M20 HIR nodes for `XML`, `JSON`, and Object-Oriented COBOL (`CLASS-ID` / `INVOKE`).

use coblang_common::{DataItemId, ProcedureId, SourceSpan, SymbolId};

use crate::{HirCallArg, HirDataItem, HirExpr, HirPlace, HirStmt, HirType};

/// `[WITH] XML-DECLARATION` mode on [`HirXmlGenerateStmt`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HirXmlDeclMode {
    /// Do not prepend XML declaration.
    Omit,
    /// Prepend XML 1.0 version declaration header.
    Include,
}

/// `[WITH] ATTRIBUTES` mode on [`HirXmlGenerateStmt`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HirXmlAttrMode {
    /// Elementary children default to child elements.
    ElementsOnly,
    /// Elementary children default to XML attributes (`WITH ATTRIBUTES`).
    WithAttributes,
}

/// Decimal point character mode (`DPC-IN-DATA`) on `XML GENERATE` / `JSON GENERATE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HirDecimalCommaMode {
    /// Format decimal numbers with `.`.
    Period,
    /// Format decimal numbers with `,`.
    Comma,
}

/// `NAME OF` replacement target in [`HirXmlGenerateStmt`], [`HirJsonGenerateStmt`], and [`HirJsonParseStmt`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HirMarkupNameOverride {
    /// `OMITTED` anonymous wrapper suppression.
    Omitted,
    /// Explicit XML tag or JSON property string.
    Rename(String),
}

/// `TYPE OF` XML placement override on [`HirXmlGenerateStmt`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HirXmlNodeType {
    /// `ATTRIBUTE`.
    Attribute,
    /// `ELEMENT`.
    Element,
    /// `CONTENT`.
    Content,
}

/// Generic `SUPPRESS EVERY ...` specification in HIR.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct HirGenericSuppressRule {
    /// Category code (`0` = Any, `1` = Numeric, `2` = Nonnumeric).
    pub category_code: u8,
    /// XML placement code (`0` = Any, `1` = Element, `2` = Attribute, `3` = Content).
    pub placement_code: u8,
    /// Bitmask of `CobolSuppressMask` (`0` = unconditional, `1` = ZERO, `2` = SPACE, `4` = LOW-VALUE, `8` = HIGH-VALUE).
    pub cond_mask: u8,
}

/// Payload of `XML GENERATE` in [`HirM20Stmt::XmlGenerate`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirXmlGenerateStmt {
    /// Destination XML buffer place.
    pub destination: HirPlace,
    /// Source COBOL group or elementary place.
    pub source: HirPlace,
    /// Optional `COUNT IN` receiving place.
    pub count_in: Option<HirPlace>,
    /// `WITH XML-DECLARATION` mode.
    pub xml_decl: HirXmlDeclMode,
    /// `WITH ATTRIBUTES` mode.
    pub attr_mode: HirXmlAttrMode,
    /// Active `DPC-IN-DATA` decimal point mode.
    pub dpc_comma: HirDecimalCommaMode,
    /// Optional `NAMESPACE` URI expression.
    pub namespace: Option<HirExpr>,
    /// Optional `NAMESPACE-PREFIX` expression.
    pub namespace_prefix: Option<HirExpr>,
    /// `(DataItemId, override)` entries from `NAME OF`.
    pub name_overrides: Vec<(DataItemId, HirMarkupNameOverride)>,
    /// `(DataItemId, node_type)` entries from `TYPE OF`.
    pub type_overrides: Vec<(DataItemId, HirXmlNodeType)>,
    /// `(DataItemId, cond_mask)` entries from `SUPPRESS <field>` (later rule for same field wins).
    pub field_suppress: Vec<(DataItemId, u8)>,
    /// Generic `SUPPRESS EVERY ...` entries.
    pub generic_suppress: Vec<HirGenericSuppressRule>,
    /// `ON EXCEPTION` handler statements.
    pub on_exception: Vec<HirStmt>,
    /// `NOT ON EXCEPTION` handler statements.
    pub not_on_exception: Vec<HirStmt>,
    /// Statement source span.
    pub span: SourceSpan,
}

/// `XMLSS` vs `COMPAT` streaming mode on [`HirXmlParseStmt`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HirXmlStreamMode {
    /// Modern XML System Services mode (`-fxml-parse-xmlss`).
    Xmlss,
    /// Legacy compatibility mode (`-fno-xml-parse-xmlss`).
    Compat,
}

/// Resolved `VALIDATING WITH` schema source on [`HirXmlParseStmt`] (`Phase G5`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HirXmlValidationSource {
    /// In-memory XSD/DTD schema text buffer expression (`VALIDATING WITH identifier/literal`).
    InMemoryBuffer(Box<HirExpr>),
    /// Static external schema path or `SPECIAL-NAMES. XML-SCHEMA` mnemonic symbol (`VALIDATING WITH [FILE] sym`).
    ExternalFile(SymbolId),
    /// Dynamic external schema filename expression (`VALIDATING WITH FILE expr`).
    ExternalFilePath(Box<HirExpr>),
}

/// Payload of `XML PARSE` in [`HirM20Stmt::XmlParse`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirXmlParseStmt {
    /// Input XML document or segment expression (re-evaluated on `END-OF-INPUT` + `XML-CODE = 1`).
    pub source: HirExpr,
    /// Optional `WITH ENCODING <ccsid>` numeric CCSID expression (`1208` UTF-8, `1140` IBM1140, etc.).
    pub encoding_ccsid: Option<Box<HirExpr>>,
    /// Optional `VALIDATING WITH [FILE] ...` DTD/XSD schema specification.
    pub validating_schema: Option<HirXmlValidationSource>,
    /// `XMLSS` vs `COMPAT` mode.
    pub stream_mode: HirXmlStreamMode,
    /// Entry [`ProcedureId`] of `PROCESSING PROCEDURE`.
    pub proc_start: ProcedureId,
    /// Inclusive end [`ProcedureId`] of `PROCESSING PROCEDURE`.
    pub proc_end: ProcedureId,
    /// `ON EXCEPTION` handler statements.
    pub on_exception: Vec<HirStmt>,
    /// `NOT ON EXCEPTION` handler statements.
    pub not_on_exception: Vec<HirStmt>,
    /// Statement source span.
    pub span: SourceSpan,
}

/// Payload of `JSON GENERATE` in [`HirM20Stmt::JsonGenerate`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirJsonGenerateStmt {
    /// Destination JSON buffer place.
    pub destination: HirPlace,
    /// Source COBOL group or elementary place.
    pub source: HirPlace,
    /// Optional `COUNT IN` receiving place.
    pub count_in: Option<HirPlace>,
    /// Active `DPC-IN-DATA` decimal point mode.
    pub dpc_comma: HirDecimalCommaMode,
    /// `(DataItemId, override)` entries from `NAME OF`.
    pub name_overrides: Vec<(DataItemId, HirMarkupNameOverride)>,
    /// `(DataItemId, cond_mask)` entries from `SUPPRESS <field>`.
    pub field_suppress: Vec<(DataItemId, u8)>,
    /// Generic `SUPPRESS EVERY ...` entries.
    pub generic_suppress: Vec<HirGenericSuppressRule>,
    /// `(DataItemId, truth_literal)` entries from `CONVERTING ... TO BOOLEAN`.
    pub bool_fields: Vec<(DataItemId, String)>,
    /// `ON EXCEPTION` handler statements.
    pub on_exception: Vec<HirStmt>,
    /// `NOT ON EXCEPTION` handler statements.
    pub not_on_exception: Vec<HirStmt>,
    /// Statement source span.
    pub span: SourceSpan,
}

/// `WITH DETAIL` mode on [`HirJsonParseStmt`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HirJsonDetailMode {
    /// Standard anomaly handling.
    Standard,
    /// `WITH DETAIL` anomaly reporting (`JSON-CODE = 1`, `JSON-STATUS = 104`).
    WithDetail,
}

/// Payload of `JSON PARSE` in [`HirM20Stmt::JsonParse`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirJsonParseStmt {
    /// Input JSON text expression.
    pub source: HirExpr,
    /// Target COBOL group or elementary place.
    pub destination: HirPlace,
    /// `WITH DETAIL` mode.
    pub detail: HirJsonDetailMode,
    /// `(DataItemId, override)` entries from `NAME OF`.
    pub name_overrides: Vec<(DataItemId, HirMarkupNameOverride)>,
    /// Unconditionally suppressed target `DataItemId`s.
    pub suppressed_fields: Vec<DataItemId>,
    /// `(DataItemId, true_literal, false_literal)` entries from `CONVERTING ... FROM BOOLEAN`.
    pub bool_fields: Vec<(DataItemId, String, String)>,
    /// `ON EXCEPTION` handler statements.
    pub on_exception: Vec<HirStmt>,
    /// `NOT ON EXCEPTION` handler statements.
    pub not_on_exception: Vec<HirStmt>,
    /// Statement source span.
    pub span: SourceSpan,
}

/// Receiver of an OO COBOL `INVOKE` statement or inline `receiver::"method"(...)` expression.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HirOoReceiver {
    /// Static `FACTORY` dispatch on external class name (`INVOKE ClassName "new" ...`).
    FactoryClass(String),
    /// Dynamic instance/factory dispatch on an `OBJECT REFERENCE` expression (`INVOKE obj "meth" ...`).
    ObjectExpr(HirExpr),
    /// Dispatch on active `SELF` receiver inside a `METHOD-ID`.
    SelfRef,
    /// Dispatch starting at `parent_external` in the superclass chain (`INVOKE SUPER "meth" ...`).
    SuperRef {
        /// External name of the immediate superclass to start method lookup at.
        parent_external: String,
    },
}

/// Payload of `INVOKE` in [`HirM20Stmt::OoInvoke`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirOoInvokeStmt {
    /// Target class/instance/`SELF`/`SUPER` receiver.
    pub receiver: HirOoReceiver,
    /// Method name expression (literal `"new"` / `"deposit"` or dynamic string).
    pub method_name: HirExpr,
    /// Ordered `USING` arguments.
    pub args: Vec<HirCallArg>,
    /// Optional `RETURNING` destination place.
    pub returning: Option<HirPlace>,
    /// Statement source span.
    pub span: SourceSpan,
}

/// Milestone M20 statement variants carried inside [`HirStmt::M20`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HirM20Stmt {
    /// `XML GENERATE dst FROM src ...`.
    XmlGenerate(Box<HirXmlGenerateStmt>),
    /// `XML PARSE src PROCESSING PROCEDURE ...`.
    XmlParse(Box<HirXmlParseStmt>),
    /// `JSON GENERATE dst FROM src ...`.
    JsonGenerate(Box<HirJsonGenerateStmt>),
    /// `JSON PARSE src INTO dst ...`.
    JsonParse(Box<HirJsonParseStmt>),
    /// `INVOKE receiver "method" [USING ...] [RETURNING ...]`.
    OoInvoke(Box<HirOoInvokeStmt>),
    /// Binds a synthesized `BasedStorage` `01 __OO_INSTANCE_SELF` root to `coblang_rt_oo_self_data_ptr()`.
    OoBindSelfStorage {
        /// Synthesized `BasedStorage` root [`DataItemId`] holding instance `WORKING-STORAGE`.
        based_root: DataItemId,
        /// Method entry span.
        span: SourceSpan,
    },
    /// `SET obj-ref TO {SELF | NULL | other-ref | inline-invoke}`.
    OoSetRef(Box<(HirPlace, HirExpr, SourceSpan)>),
    /// Initializes an ISO-2014 `OCCURS DYNAMIC` heap-backed table descriptor at unit entry.
    DynTableInit(Box<HirDynamicTableSpec>),
    /// Resizes an ISO-2014 `OCCURS DYNAMIC` table (`SET cap-name TO n` or `SET tbl UP/DOWN BY n`).
    DynTableResize(Box<HirDynTableResizeStmt>),
    /// Declares the unit's ISO-2014 `PROCEDURE DIVISION ... RAISING ...` propagation contract.
    UnitRaisingContract(Box<HirRaisingSpec>),
    /// Enrolls `I-O-CONTROL. APPLY COMMIT ON ...` files and Working-Storage items at unit entry (`ISO/IEC 1989:2023`).
    TxEnrollScope(Box<HirTxEnrollScopeStmt>),
    /// Executes ISO/IEC 1989:2023 `COMMIT` or `ROLLBACK` with `FILE STATUS` and `EC-I-O-*` propagation.
    TxControl(HirTxControlStmt),
    /// Executes ISO/IEC 1989:2023 MCS `SEND TO ... FROM ...`.
    McsSend(Box<HirMcsSendStmt>),
    /// Executes ISO/IEC 1989:2023 MCS `RECEIVE [FROM ...] INTO ...`.
    McsReceive(Box<HirMcsReceiveStmt>),
    /// Spawns an ISO/IEC 1989:2023 asynchronous subprogram invocation (`CALL ... ASYNC ...`).
    AsyncCall(Box<HirAsyncCallStmt>),
    /// Spawns an ISO/IEC 1989:2023 asynchronous procedure or inline block (`PERFORM ... ASYNC ...`).
    AsyncPerform(Box<HirAsyncPerformStmt>),
    /// Awaits one or more ISO/IEC 1989:2023 `USAGE ASYNC-HANDLE` items (`WAIT FOR ...`).
    AsyncWait(Box<HirAsyncWaitStmt>),
}

/// Heap-backed descriptor metadata for an ISO/IEC 1989:2014 `OCCURS DYNAMIC` table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirDynamicTableSpec {
    /// Table [`DataItemId`] owning the `OCCURS DYNAMIC` dimension.
    pub table_item: DataItemId,
    /// Zero-based `OCCURS` dimension index on `table_item` that is `DYNAMIC`.
    pub dim_index: usize,
    /// Synthesized or explicit 8-byte binary integer `CAPACITY` [`DataItemId`].
    pub capacity_item: DataItemId,
    /// Single-element byte length (`>= 1`).
    pub elem_byte_len: u32,
    /// Minimum capacity floor (`FROM` clause, defaulting to `0`).
    pub min_from: u32,
    /// Optional maximum capacity ceiling (`TO` clause, `0` when unbounded).
    pub max_to: u32,
    /// Pre-encoded 1-element prototype bytes used to fill newly grown occurrences when `INITIALIZED` is active (empty when uninitialized space-fill applies).
    pub init_prototype_bytes: Vec<u8>,
    /// Declaration source span.
    pub span: SourceSpan,
}

/// Resize operation kind for [`HirDynTableResizeStmt`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HirDynTableResizeMode {
    /// `SET cap-name TO expr` (sets capacity directly to `expr`).
    Absolute,
    /// `SET tbl UP BY expr` (increments active capacity by `expr`).
    StepUp,
    /// `SET tbl DOWN BY expr` (decrements active capacity by `expr`).
    StepDown,
}

/// Explicit capacity resize statement (`SET cap-name TO n` or `SET tbl UP/DOWN BY n`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirDynTableResizeStmt {
    /// Target `OCCURS DYNAMIC` table [`DataItemId`].
    pub table_item: DataItemId,
    /// Absolute vs relative resize mode.
    pub mode: HirDynTableResizeMode,
    /// Target capacity or step delta expression.
    pub operand: HirExpr,
    /// Statement source span.
    pub span: SourceSpan,
}

/// ISO/IEC 1989:2014 `PROCEDURE DIVISION ... RAISING ...` propagation specification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirRaisingSpec {
    /// Permitted `ExceptionCode::to_abi_id()` codes (`0` = `EC-ALL` or `RAISING LAST`).
    pub ec_codes: Vec<u16>,
    /// Permitted uppercase external OO exception class/interface names.
    pub oo_classes: Vec<String>,
    /// Header source span.
    pub span: SourceSpan,
}

impl HirM20Stmt {
    /// Returns the enclosing [`SourceSpan`] of this M20 statement.
    #[must_use]
    pub fn span(&self) -> SourceSpan {
        match self {
            Self::XmlGenerate(s) => s.span,
            Self::XmlParse(s) => s.span,
            Self::JsonGenerate(s) => s.span,
            Self::JsonParse(s) => s.span,
            Self::OoInvoke(s) => s.span,
            Self::OoBindSelfStorage { span, .. } => *span,
            Self::OoSetRef(b) => b.2,
            Self::DynTableInit(s) => s.span,
            Self::DynTableResize(s) => s.span,
            Self::UnitRaisingContract(s) => s.span,
            Self::TxEnrollScope(s) => s.span,
            Self::TxControl(s) => s.span,
            Self::McsSend(s) => s.span,
            Self::McsReceive(s) => s.span,
            Self::AsyncCall(s) => s.span,
            Self::AsyncPerform(s) => s.span,
            Self::AsyncWait(s) => s.span,
        }
    }
}

/// Unit-entry enrollment of `I-O-CONTROL. APPLY COMMIT ON ...` files and Working-Storage items (`ISO/IEC 1989:2023`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirTxEnrollScopeStmt {
    /// Logical uppercase `FD` connector names paired with their optional 2-byte `FILE STATUS` place.
    pub file_entries: Vec<(String, Option<HirPlace>)>,
    /// Enrolled level-`01`/`77` Working-Storage places snapshotted on `COMMIT` and restored on `ROLLBACK`.
    pub ws_items: Vec<HirPlace>,
    /// Clause source span.
    pub span: SourceSpan,
}

/// Transaction control verb kind (`COMMIT` vs `ROLLBACK`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HirTxControlKind {
    /// `COMMIT` transaction checkpoint.
    Commit,
    /// `ROLLBACK` uncommitted file and Working-Storage changes.
    Rollback,
}

/// ISO/IEC 1989:2023 `COMMIT` or `ROLLBACK` statement node.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HirTxControlStmt {
    /// `Commit` vs `Rollback`.
    pub kind: HirTxControlKind,
    /// Statement source span.
    pub span: SourceSpan,
}

/// Conversation lifecycle disposition on ISO/IEC 1989:2023 MCS `SEND` / `RECEIVE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HirMcsConvAction {
    /// Stateless message exchange or continue without lifecycle flag.
    None,
    /// `KEEPING [CONVERSATION]` (opens or retains active conversation).
    Keeping,
    /// `ENDING [CONVERSATION]` (closes conversation after operation).
    Ending,
}

/// Blocking policy on ISO/IEC 1989:2023 MCS `SEND` / `RECEIVE`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HirMcsWaitMode {
    /// `WITH NO WAIT` (non-blocking poll).
    NoWait,
    /// `WITH WAIT` without timeout (blocks while conversation active, or polls once in single-threaded runs).
    WaitDefault,
    /// `WITH WAIT expr` timeout in seconds.
    WaitSeconds(HirExpr),
}

/// ISO/IEC 1989:2023 Message Control System `SEND` statement in HIR.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirMcsSendStmt {
    /// Optional destination endpoint/tag expression (`TO dest`).
    pub destination: Option<HirExpr>,
    /// Outgoing message payload expression (`FROM src`).
    pub source: HirExpr,
    /// Optional conversation handle storage place (`CONVERSATION [IN] h`).
    pub conversation: Option<HirPlace>,
    /// `KEEPING` / `ENDING` conversation flag.
    pub conv_action: HirMcsConvAction,
    /// `WITH [NO] WAIT` mode.
    pub wait_mode: HirMcsWaitMode,
    /// `ON EXCEPTION` handler statements.
    pub on_exception: Vec<HirStmt>,
    /// `NOT ON EXCEPTION` handler statements.
    pub not_on_exception: Vec<HirStmt>,
    /// Statement source span.
    pub span: SourceSpan,
}

/// ISO/IEC 1989:2023 Message Control System `RECEIVE` statement in HIR.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirMcsReceiveStmt {
    /// Optional source endpoint/tag expression (`FROM src`).
    pub source: Option<HirExpr>,
    /// Receiving message buffer place (`INTO dst`).
    pub destination: HirPlace,
    /// Optional conversation handle storage place (`CONVERSATION [IN] h`).
    pub conversation: Option<HirPlace>,
    /// `KEEPING` / `ENDING` conversation flag.
    pub conv_action: HirMcsConvAction,
    /// `WITH [NO] WAIT` mode.
    pub wait_mode: HirMcsWaitMode,
    /// `ON EXCEPTION` handler statements.
    pub on_exception: Vec<HirStmt>,
    /// `NOT ON EXCEPTION` handler statements.
    pub not_on_exception: Vec<HirStmt>,
    /// Statement source span.
    pub span: SourceSpan,
}

/// Handle binding or fire-and-forget `DETACH` disposition on `CALL ... ASYNC` / `PERFORM ... ASYNC`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HirAsyncBinding {
    /// Stores the spawned task handle into an `ASYNC-HANDLE` storage place (`ASYNC [IN] h`).
    Handle(HirPlace),
    /// Fire-and-forget task joined automatically at run-unit termination (`ASYNC DETACH` or bare `ASYNC`).
    Detached,
}

/// ISO/IEC 1989:2023 `CALL ... ASYNC` statement in HIR.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirAsyncCallStmt {
    /// Underlying call specification (`callee`, `args`, `returning`, `on_exception`, `not_on_exception`).
    pub call: Box<crate::HirCallSpec>,
    /// Receiving `ASYNC-HANDLE` place or `Detached`.
    pub binding: HirAsyncBinding,
    /// Statement source span.
    pub span: SourceSpan,
}

/// ISO/IEC 1989:2023 `PERFORM ... ASYNC` statement in HIR.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirAsyncPerformStmt {
    /// Lowered statements executed inside the spawned asynchronous task.
    pub body: Vec<HirStmt>,
    /// Receiving `ASYNC-HANDLE` place or `Detached`.
    pub binding: HirAsyncBinding,
    /// Statement source span.
    pub span: SourceSpan,
}

/// ISO/IEC 1989:2023 `WAIT FOR handle-1 ...` synchronization statement in HIR.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirAsyncWaitStmt {
    /// One or more `USAGE ASYNC-HANDLE` places awaited.
    pub handles: Vec<HirPlace>,
    /// Optional `COUNT [IN] cnt` receiving numeric place.
    pub count_into: Option<HirPlace>,
    /// Optional `COMPLETED [INTO flag]` receiving place.
    pub completed_into: Option<HirPlace>,
    /// `ON EXCEPTION` handler statements.
    pub on_exception: Vec<HirStmt>,
    /// `NOT ON EXCEPTION` handler statements.
    pub not_on_exception: Vec<HirStmt>,
    /// Statement source span.
    pub span: SourceSpan,
}

/// Payload of [`HirM20Expr::OoInlineInvoke`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirOoInlineInvokeExpr {
    /// Target class/instance/`SELF`/`SUPER` receiver.
    pub receiver: HirOoReceiver,
    /// Method name expression.
    pub method_name: HirExpr,
    /// Ordered arguments.
    pub args: Vec<HirCallArg>,
    /// Static return [`HirType`] of the invoked method.
    pub return_ty: HirType,
    /// Expression source span.
    pub span: SourceSpan,
}

/// Binary boolean operator on [`HirBitExpr::Binary`] (`ISO/IEC 1989:2002` §8.7.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HirBitBinOp {
    /// Boolean conjunction (`B-AND`).
    And,
    /// Boolean inclusive disjunction (`B-OR`).
    Or,
    /// Boolean exclusive disjunction (`B-XOR`).
    Xor,
}

/// Arbitrary-length `PIC 1(n)` (`USAGE BIT`) boolean bit-string expression (`DataCategory::BooleanBit`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HirBitExpr {
    /// Constant bit-string of `'0'`/`'1'` ASCII bit characters (`bits.len() == bit_len`).
    Literal {
        /// Left-to-right `'0'`/`'1'` bit bytes.
        bits: Vec<u8>,
        /// Expression source span.
        span: SourceSpan,
    },
    /// Bit-string read from a storage [`HirPlace`].
    Place(Box<HirPlace>),
    /// Unary bitwise complement (`B-NOT`) preserving operand bit-length.
    Not {
        /// Inner bit-string operand.
        operand: Box<Self>,
        /// Expression source span.
        span: SourceSpan,
    },
    /// Binary bitwise operation (`B-AND`, `B-OR`, `B-XOR`) left-aligned and right-padded with `'0'` bits.
    Binary {
        /// Boolean operator.
        op: HirBitBinOp,
        /// Left bit-string operand.
        lhs: Box<Self>,
        /// Right bit-string operand.
        rhs: Box<Self>,
        /// Expression source span.
        span: SourceSpan,
    },
}

impl HirBitExpr {
    /// Returns the [`SourceSpan`] of this bit-string expression.
    #[must_use]
    pub fn span(&self) -> SourceSpan {
        match self {
            Self::Literal { span, .. } | Self::Not { span, .. } | Self::Binary { span, .. } => {
                *span
            }
            Self::Place(pl) => pl.span,
        }
    }

    /// Computes the ISO-2002 logical bit-length (`>= 1`) of this bit-string expression.
    #[must_use]
    pub fn bit_len(&self) -> u32 {
        match self {
            Self::Literal { bits, .. } => u32::try_from(bits.len()).unwrap_or(1).max(1),
            Self::Place(pl) => match pl.effective_ty {
                HirType::Bit { bit_len } => bit_len.max(1),
                _ => pl.effective_ty.static_byte_size().saturating_mul(8).max(1),
            },
            Self::Not { operand, .. } => operand.bit_len(),
            Self::Binary { lhs, rhs, .. } => lhs.bit_len().max(rhs.bit_len()),
        }
    }
}

/// Milestone M20 expression variants carried inside [`HirExpr::M20`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HirM20Expr {
    /// `SELF` object reference handle inside a `METHOD-ID`.
    OoSelf {
        /// Expression source span.
        span: SourceSpan,
    },
    /// Inline method invocation `receiver :: "method" (args...)`.
    OoInlineInvoke(Box<HirOoInlineInvokeExpr>),
    /// Arbitrary-length ISO-2002 `PIC 1(n)` (`USAGE BIT`) boolean bit-string expression.
    Bit(Box<HirBitExpr>),
}

impl HirM20Expr {
    /// Returns the [`SourceSpan`] of this M20 expression.
    #[must_use]
    pub fn span(&self) -> SourceSpan {
        match self {
            Self::OoSelf { span } => *span,
            Self::OoInlineInvoke(e) => e.span,
            Self::Bit(b) => b.span(),
        }
    }
}

/// Compartment (`FACTORY` vs `OBJECT`) of a [`HirOoMethodSpec`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum HirOoCompartment {
    /// Class/static `FACTORY` method.
    Factory,
    /// Per-instance `OBJECT` method.
    Object,
}

/// Lowered method entry inside [`HirOoClassSpec`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirOoMethodSpec {
    /// `Factory` vs `Object` compartment.
    pub compartment: HirOoCompartment,
    /// External method name (used by `INVOKE`).
    pub method_name: String,
    /// Index into the parent [`crate::HirClass::methods`] vector.
    pub method_index: usize,
    /// Byte size of the `RETURNING` linkage item (`0` when void).
    pub return_byte_len: u32,
}

/// Complete lowered runtime registration metadata for an OO `CLASS-ID` unit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirOoClassSpec {
    /// External class name (`AS "ext"` if present, else source class name).
    pub external_name: String,
    /// Ordered external names of inherited superclasses.
    pub parent_externals: Vec<String>,
    /// Total byte size of per-instance `OBJECT` `WORKING-STORAGE` (including inherited fields).
    pub instance_byte_size: u32,
    /// Template `HirDataItem` arena used to compute initial `VALUE` bytes for `"new"` instances.
    pub instance_template_items: Vec<HirDataItem>,
    /// Registered factory and instance methods.
    pub method_specs: Vec<HirOoMethodSpec>,
}
