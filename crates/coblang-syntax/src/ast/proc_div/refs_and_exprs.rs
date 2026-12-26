//! Cohesive `refs_and_exprs` submodule for `proc_div`.

use super::{Paragraph, Sentence, Stmt};
use crate::ast::data_div::{GlobalVisibility, ValueAtom};
use coblang_common::{SourceSpan, SymbolId};

/// Parameter passing convention (`BY REFERENCE`, `BY CONTENT`, `BY VALUE`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PassingMode {
    /// Pass address of storage (`BY REFERENCE`, default).
    ByReference,
    /// Pass address of temporary copy (`BY CONTENT`).
    ByContent,
    /// Pass scalar value in register/stack (`BY VALUE`).
    ByValue,
}

/// Parameter optionality in `PROCEDURE DIVISION USING [OPTIONAL] param`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ParamOptionality {
    /// Argument must be supplied (`EC-PROGRAM-ARG-OMITTED` otherwise).
    Required,
    /// Caller may pass `OMITTED` (`IS OMITTED` testable).
    Optional,
}

/// Formal parameter in `PROCEDURE DIVISION USING ...` or `ENTRY ... USING ...`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsingParam {
    /// Parameter passing mode.
    pub mode: PassingMode,
    /// Parameter optionality.
    pub optionality: ParamOptionality,
    /// `LINKAGE SECTION` item symbol.
    pub name: SymbolId,
    /// Source span.
    pub span: SourceSpan,
}

/// Target exception permitted to propagate out of a unit via `PROCEDURE DIVISION ... RAISING ...` (`ISO/IEC 1989:2014`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RaisingTarget {
    /// `RAISING [EXCEPTION] [CONDITION] ec-name` (standard `EC-*` condition or `EC-ALL`).
    Condition {
        /// Exception condition symbol (e.g. `EC-SIZE-ZERO-DIVIDE`, `EC-ALL`).
        ec_sym: SymbolId,
        /// Clause item span.
        span: SourceSpan,
    },
    /// `RAISING [EXCEPTION] [OBJECT] [FACTORY [OF]] class-name` (OO exception class or interface).
    ExceptionObject {
        /// Target class or interface symbol.
        class_sym: SymbolId,
        /// Whether `FACTORY [OF]` was specified.
        is_factory: bool,
        /// Clause item span.
        span: SourceSpan,
    },
    /// `RAISING LAST [EXCEPTION]` (permits whatever last exception is active).
    Last(SourceSpan),
}

/// `PROCEDURE DIVISION [USING ...] [RETURNING ...] [CHAINING ...] [RAISING ...]` header.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProcedureHeader {
    /// `USING` formal parameters.
    pub using_params: Vec<UsingParam>,
    /// `CHAINING` formal parameters.
    pub chaining_params: Vec<SymbolId>,
    /// Optional `RETURNING` / `GIVING` target item symbol.
    pub returning: Option<SymbolId>,
    /// Source span when `RETURNING OMITTED` / `RETURNING NOTHING` was explicitly specified.
    pub returning_omitted: Option<SourceSpan>,
    /// Source span when `RAISING ...` was explicitly specified on `PROCEDURE DIVISION`.
    pub raising_span: Option<SourceSpan>,
    /// Declared ISO-2014 `RAISING` exception propagation targets.
    pub raising: Vec<RaisingTarget>,
}

/// Monitored subject in a `USE FOR DEBUGGING ON ...` declarative clause (NIST `DB` module).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DebugUseTarget {
    /// `ALL PROCEDURES`.
    AllProcedures(SourceSpan),
    /// `ALL [REFERENCES] [OF] identifier`.
    AllReferencesOf(DataRef),
    /// Named procedure, file, or identifier (`proc-name`, `file-name`, or `identifier`).
    Target(DataRef),
}

/// `USE` declarative trigger specification inside `DECLARATIVES`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UseClause {
    /// `USE [GLOBAL] AFTER STANDARD {EXCEPTION | ERROR} PROCEDURE ON {INPUT | OUTPUT | I-O | EXTEND | files/ec}`.
    AfterException {
        /// `GLOBAL` scope flag.
        global: GlobalVisibility,
        /// Target open-mode keywords, file names, or `EC-*` names.
        targets: Vec<SymbolId>,
    },
    /// `USE [GLOBAL] BEFORE REPORTING group-name`.
    BeforeReporting {
        /// `GLOBAL` scope flag.
        global: GlobalVisibility,
        /// Report group identifier.
        group: SymbolId,
        /// Source span of the `USE BEFORE REPORTING` clause.
        use_span: SourceSpan,
    },
    /// `USE FOR DEBUGGING ON ...` (NIST `DB` module).
    ForDebugging {
        /// Monitored procedure, file, `[ALL REFERENCES OF] identifier`, or `ALL PROCEDURES` targets.
        targets: Vec<DebugUseTarget>,
    },
}

/// Single declarative section inside `DECLARATIVES. ... END DECLARATIVES.`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeclarativeSection {
    /// Section name.
    pub name: SymbolId,
    /// `USE` trigger clause.
    pub use_clause: UseClause,
    /// Sentences preceding the first named paragraph in the section.
    pub initial_sentences: Vec<Sentence>,
    /// Named paragraphs inside the declarative section.
    pub paragraphs: Vec<Paragraph>,
    /// Source span.
    pub span: SourceSpan,
}

/// Qualified COBOL identifier (`A IN B OF C`), ordered from innermost name `base` to outermost qualifier.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QualifiedName {
    /// Unqualified leaf identifier (`A`).
    pub base: SymbolId,
    /// Enclosing group/file/section qualifiers (`[B, C]`).
    pub qualifiers: Vec<SymbolId>,
    /// Source span.
    pub span: SourceSpan,
}

/// Subscript expression (`expr`, `ALL`, or relative index `IDX + 2` / `IDX - 1`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubscriptItem {
    /// Standard numeric/index expression or relative index arithmetic (`IDX + 1` parsed as `Expr::Add`).
    Expr(Expr),
    /// Intrinsic table slice wildcard (`ALL`).
    AllWildcard(SourceSpan),
}

/// 1-based `identifier(offset : [length])` reference modification slice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefModSpec {
    /// 1-based starting character/byte offset expression.
    pub offset: Box<Expr>,
    /// Optional character/byte length expression.
    pub length: Option<Box<Expr>>,
    /// Source span.
    pub span: SourceSpan,
}

/// Prefix modifier on a [`DataRef`] (`Plain`, `ADDRESS OF`, `LENGTH OF`, `BYTE-LENGTH OF`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DataRefModifier {
    /// Direct storage reference.
    Plain,
    /// `ADDRESS OF identifier` pointer value/target.
    AddressOf,
    /// `LENGTH OF identifier` special register expression.
    LengthOf,
}

/// Qualified, subscripted, and/or reference-modified COBOL data reference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataRef {
    /// Optional `ADDRESS OF` / `LENGTH OF` modifier.
    pub modifier: DataRefModifier,
    /// Base and `IN`/`OF` qualifier chain.
    pub name: QualifiedName,
    /// Optional table subscripts.
    pub subscripts: Vec<SubscriptItem>,
    /// Optional `(offset : [length])` reference modification.
    pub refmod: Option<RefModSpec>,
    /// Source span.
    pub span: SourceSpan,
}

/// Binary arithmetic or concatenation operator in [`Expr::Binary`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BinaryOp {
    /// Addition (`+`).
    Add,
    /// Subtraction (`-`).
    Sub,
    /// Multiplication (`*`).
    Mul,
    /// Division (`/`).
    Div,
    /// Exponentiation (`**`).
    Pow,
    /// String concatenation (`&`).
    Concat,
    /// Bitwise `B-AND`.
    BitAnd,
    /// Bitwise `B-OR`.
    BitOr,
    /// Bitwise `B-XOR`.
    BitXor,
    /// Bitwise logical left shift (`B-LEFT` / `B-SHIFT-L`).
    BitShiftLeft,
    /// Bitwise logical right shift (`B-RIGHT` / `B-SHIFT-R`).
    BitShiftRight,
    /// Bitwise circular left rotate (`B-SHIFT-LC`).
    BitRotateLeft,
    /// Bitwise circular right rotate (`B-SHIFT-RC`).
    BitRotateRight,
}

/// Unary arithmetic or bitwise operator in [`Expr::Unary`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UnaryOp {
    /// Unary `+`.
    Plus,
    /// Unary `-`.
    Minus,
    /// Unary `B-NOT`.
    BitNot,
}

/// Arithmetic, string, intrinsic, UDF, or inline-method COBOL expression AST.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Expr {
    /// Data item, special register, or `78` constant reference.
    Data(DataRef),
    /// Literal or figurative constant value.
    Literal {
        /// Literal value atom.
        atom: ValueAtom,
        /// Source span.
        span: SourceSpan,
    },
    /// `FUNCTION name([arg ...])` or bare repository-imported intrinsic/UDF call.
    FunctionCall {
        /// Function name symbol.
        name: SymbolId,
        /// Explicit `FUNCTION` keyword presence (`ExplicitKeyword` vs `BareRepository`).
        syntax: FunctionCallSyntax,
        /// Call arguments (`SubscriptItem` supports `ALL` table slices!).
        args: Vec<SubscriptItem>,
        /// Optional reference modification on alphanumeric/national function result!
        refmod: Option<RefModSpec>,
        /// Source span.
        span: SourceSpan,
    },
    /// Inline OO method call `receiver::"method-name"([args])`.
    InlineInvoke {
        /// Target object or class receiver.
        receiver: Box<Self>,
        /// Method name symbol or string literal symbol.
        method: SymbolId,
        /// Arguments.
        args: Vec<CallArg>,
        /// Source span.
        span: SourceSpan,
    },
    /// Unary `+expr` or `-expr`.
    Unary {
        /// Operator (`Plus` or `Minus`).
        op: UnaryOp,
        /// Inner operand.
        operand: Box<Self>,
        /// Source span.
        span: SourceSpan,
    },
    /// Binary arithmetic or `&` concatenation expression.
    Binary {
        /// Operator.
        op: BinaryOp,
        /// Left-hand operand.
        lhs: Box<Self>,
        /// Right-hand operand.
        rhs: Box<Self>,
        /// Source span.
        span: SourceSpan,
    },
}

/// Whether a function call used the `FUNCTION` keyword or bare `REPOSITORY` syntax.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FunctionCallSyntax {
    /// `FUNCTION UPPER-CASE(X)`.
    ExplicitKeyword,
    /// `UPPER-CASE(X)` via `REPOSITORY. FUNCTION ALL INTRINSIC`.
    BareRepository,
}

impl Expr {
    /// Returns the [`SourceSpan`] of any [`Expr`] variant.
    #[must_use]
    pub const fn span(&self) -> SourceSpan {
        match self {
            Self::Data(d) => d.span,
            Self::Literal { span, .. }
            | Self::FunctionCall { span, .. }
            | Self::InlineInvoke { span, .. }
            | Self::Unary { span, .. }
            | Self::Binary { span, .. } => *span,
        }
    }
}

/// Relational comparison operator (`=`, `<>`, `<`, `<=`, `>`, `>=`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RelOp {
    /// `=` / `EQUAL TO`.
    Eq,
    /// `<>` / `NOT =` / `NOT EQUAL TO`.
    Ne,
    /// `<` / `LESS THAN`.
    Lt,
    /// `<=` / `LESS THAN OR EQUAL TO` / `NOT >`.
    Le,
    /// `>` / `GREATER THAN`.
    Gt,
    /// `>=` / `GREATER THAN OR EQUAL TO` / `NOT <`.
    Ge,
}

/// Polarity (`IS` vs `IS NOT`) on class, sign, and omitted conditions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NegationMode {
    /// Unnegated (`IS NUMERIC`).
    Positive,
    /// Negated (`IS NOT NUMERIC`).
    Negated,
}

/// Built-in or user-defined character class in `expr IS [NOT] <class>`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ClassCheckKind {
    /// `NUMERIC`.
    Numeric,
    /// `ALPHABETIC`.
    Alphabetic,
    /// `ALPHABETIC-LOWER`.
    AlphabeticLower,
    /// `ALPHABETIC-UPPER`.
    AlphabeticUpper,
    /// `KANJI` / `DBCS`.
    Kanji,
    /// User-defined `CLASS` name from `SPECIAL-NAMES`.
    Custom(SymbolId),
}

/// Algebraic sign check in `expr IS [NOT] {POSITIVE | NEGATIVE | ZERO}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SignCheckKind {
    /// `> 0`.
    Positive,
    /// `< 0`.
    Negative,
    /// `= 0`.
    Zero,
}

/// Right-hand tree of an ANSI-85 abbreviated combined relation (`IF A = B OR > C AND NOT D`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AbbrevRhs {
    /// Leaf `[NOT] [rel_op] expr` inheriting subject (and optional `rel_op`) from enclosing relation.
    Leaf {
        /// Optional `NOT` prefix before operator/object.
        negated: NegationMode,
        /// Optional explicit relational operator (inherits prior `RelOp` when `None`).
        op: Option<RelOp>,
        /// Right-hand comparison expression.
        object: Expr,
        /// Source span.
        span: SourceSpan,
    },
    /// Parenthesized or `AND`/`OR` combined abbreviated subtree.
    Binary {
        /// Logical connective (`And` or `Or`).
        logic: AbbrevLogicOp,
        /// Left abbreviated branch.
        lhs: Box<Self>,
        /// Right abbreviated branch.
        rhs: Box<Self>,
    },
}

/// Logical connective (`AND`, `XOR`, or `OR`) inside [`AbbrevRhs`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AbbrevLogicOp {
    /// `AND`.
    And,
    /// `XOR` (`ISO/IEC 1989:2023`).
    Xor,
    /// `OR`.
    Or,
}

/// Conditional boolean expression AST (`IF`, `EVALUATE`, `PERFORM UNTIL`, `WHEN`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Condition {
    /// Standard or abbreviated relation condition (`subject rel_op rhs` or `subject rel_op AbbrevRhs`).
    Relation {
        /// Left-hand subject expression.
        subject: Expr,
        /// Initial relational operator.
        op: RelOp,
        /// Right-hand expression or abbreviated `AND`/`OR` continuation tree.
        rhs: AbbrevRhs,
        /// Source span.
        span: SourceSpan,
    },
    /// Class condition (`expr IS [NOT] NUMERIC | ALPHABETIC | custom-class`).
    ClassCheck {
        /// Tested expression.
        subject: Expr,
        /// `NOT` polarity.
        polarity: NegationMode,
        /// Character class.
        class: ClassCheckKind,
        /// Source span.
        span: SourceSpan,
    },
    /// Sign condition (`expr IS [NOT] POSITIVE | NEGATIVE | ZERO`).
    SignCheck {
        /// Tested arithmetic expression.
        subject: Expr,
        /// `NOT` polarity.
        polarity: NegationMode,
        /// Sign category.
        sign: SignCheckKind,
        /// Source span.
        span: SourceSpan,
    },
    /// Formal parameter omission test (`param IS [NOT] OMITTED`).
    OmittedCheck {
        /// Tested `LINKAGE` item.
        target: DataRef,
        /// `NOT` polarity.
        polarity: NegationMode,
        /// Source span.
        span: SourceSpan,
    },
    /// Level-`88` condition-name or `SPECIAL-NAMES` switch-status condition reference.
    ConditionRef(DataRef),
    /// Boolean literal (`TRUE` / `FALSE` inside `EVALUATE`).
    BooleanConst {
        /// Truth value (`TruthValue::True` or `TruthValue::False`).
        value: TruthValue,
        /// Source span.
        span: SourceSpan,
    },
    /// Logical negation (`NOT cond`).
    Not {
        /// Inner condition.
        inner: Box<Self>,
        /// Source span.
        span: SourceSpan,
    },
    /// Logical conjunction (`lhs AND rhs`).
    And {
        /// Left condition.
        lhs: Box<Self>,
        /// Right condition.
        rhs: Box<Self>,
        /// Source span.
        span: SourceSpan,
    },
    /// Logical exclusive disjunction (`lhs XOR rhs`, `ISO/IEC 1989:2023`).
    Xor {
        /// Left condition.
        lhs: Box<Self>,
        /// Right condition.
        rhs: Box<Self>,
        /// Source span.
        span: SourceSpan,
    },
    /// Logical disjunction (`lhs OR rhs`).
    Or {
        /// Left condition.
        lhs: Box<Self>,
        /// Right condition.
        rhs: Box<Self>,
        /// Source span.
        span: SourceSpan,
    },
}

impl Condition {
    /// Returns the [`SourceSpan`] of any [`Condition`] variant.
    #[must_use]
    pub const fn span(&self) -> SourceSpan {
        match self {
            Self::ConditionRef(d) => d.span,
            Self::Relation { span, .. }
            | Self::ClassCheck { span, .. }
            | Self::SignCheck { span, .. }
            | Self::OmittedCheck { span, .. }
            | Self::BooleanConst { span, .. }
            | Self::Not { span, .. }
            | Self::And { span, .. }
            | Self::Xor { span, .. }
            | Self::Or { span, .. } => *span,
        }
    }
}

/// Strongly-typed boolean constant (`TRUE` vs `FALSE`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TruthValue {
    /// `TRUE`.
    True,
    /// `FALSE`.
    False,
}

/// Target variable of an arithmetic verb with optional `ROUNDED [MODE IS ...]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoundedTarget {
    /// Destination storage reference.
    pub target: DataRef,
    /// Rounding specification.
    pub rounding: RoundingSpec,
}

/// Rounding clause on an arithmetic destination.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RoundingSpec {
    /// Truncate toward zero (or `DEFAULT ROUNDED` if set).
    Unrounded,
    /// `ROUNDED [MODE IS mode-sym]`.
    Rounded(Option<SymbolId>),
}

/// Paired `[ON] SIZE ERROR` / `NOT [ON] SIZE ERROR` imperative statement blocks.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SizeErrorHandlers {
    /// Statements executed on overflow / division-by-zero.
    pub on_size_error: Vec<Stmt>,
    /// Statements executed when no size error occurred.
    pub not_on_size_error: Vec<Stmt>,
}

/// Paired `[ON] EXCEPTION` / `NOT [ON] EXCEPTION` or `OVERFLOW` / `AT END` / `INVALID KEY` handlers.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct EventHandlers {
    /// Primary exception / overflow / at-end / invalid-key branch.
    pub on_event: Vec<Stmt>,
    /// Complementary `NOT ON ...` branch.
    pub not_on_event: Vec<Stmt>,
}

/// `CORRESPONDING` / `CORR` / `TABLE` mode on `MOVE`, `ADD`, and `SUBTRACT`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CorrespondingMode {
    /// Standard elementary/group operation.
    Standard,
    /// `CORRESPONDING` / `CORR` by-name group operation.
    Corresponding,
    /// Unimplemented `ADD TABLE` / `SUBTRACT TABLE` table-slice operation (`syn_misc/0090`).
    Table,
}

/// `CALL` / `INVOKE` actual argument (`BY REFERENCE/CONTENT/VALUE expr` or `OMITTED`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallArg {
    /// Value/reference argument with passing mode and optional `LENGTH OF` / `SIZE` modifier.
    Value {
        /// Passing mode (`ByReference`, `ByContent`, `ByValue`).
        mode: PassingMode,
        /// Argument expression.
        expr: Expr,
    },
    /// Explicit `OMITTED` placeholder.
    Omitted(SourceSpan),
}

/// Loop condition check position (`WITH TEST BEFORE` vs `WITH TEST AFTER`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PerformTestPosition {
    /// Evaluate `UNTIL` before each iteration (`TEST BEFORE`, default).
    Before,
    /// Evaluate `UNTIL` after each iteration (`TEST AFTER`).
    After,
}

/// Single `VARYING` or `AFTER` counter clause in `PERFORM`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PerformVaryingClause {
    /// Loop variable or index target.
    pub counter: DataRef,
    /// Initial `FROM` expression.
    pub from: Expr,
    /// Step `BY` expression.
    pub by: Expr,
    /// Termination `UNTIL` condition.
    pub until: Condition,
}

/// Loop iteration control on inline or out-of-line `PERFORM`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PerformControl {
    /// Execute once (`PERFORM para-a [THRU para-b]` or `PERFORM ... END-PERFORM`).
    Once,
    /// Execute `n TIMES`.
    Times(Expr),
    /// Execute `[WITH TEST BEFORE|AFTER] UNTIL cond`.
    Until {
        /// Test position.
        test_pos: PerformTestPosition,
        /// Termination condition.
        condition: Condition,
    },
    /// Execute `[WITH TEST BEFORE|AFTER] VARYING ... [AFTER ...]`.
    Varying {
        /// Test position.
        test_pos: PerformTestPosition,
        /// Primary `VARYING` clause followed by zero or more `AFTER` clauses.
        clauses: Vec<PerformVaryingClause>,
    },
}

/// Selection subject in `EVALUATE subject [ALSO subject ...]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EvaluateSubject {
    /// Value expression (`EVALUATE WS-CODE`).
    Expr(Expr),
    /// Truth expression (`EVALUATE TRUE` / `EVALUATE FALSE` / `EVALUATE A > B`).
    Condition(Condition),
}

/// Single test object inside `WHEN obj [ALSO obj ...]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EvaluateObject {
    /// `ANY` wildcard matching any subject value.
    Any,
    /// `[NOT] low [THRU high]` value or range comparison.
    Range {
        /// Optional `NOT` negation.
        negated: NegationMode,
        /// Single value or lower bound.
        low: Expr,
        /// Optional inclusive `THRU` upper bound.
        high: Option<Expr>,
    },
    /// Condition predicate (`WHEN TRUE`, `WHEN FALSE`, `WHEN cond-88`, `WHEN X > 5`).
    Condition(Condition),
}

/// `WHEN` arm inside `EVALUATE` (one or more stacked `WHEN` tuples sharing a body).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvaluateWhenBranch {
    /// Stacked `WHEN` tuple alternatives (`Vec<EvaluateObject>` matches `subjects.len()`).
    pub alternatives: Vec<Vec<EvaluateObject>>,
    /// Imperative body statements.
    pub body: Vec<Stmt>,
}

/// Source kind of an `ACCEPT` statement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AcceptSource {
    /// Console / `SYSIN` / device mnemonic (`Option<SymbolId>`).
    InputDevice(Option<SymbolId>),
    /// System date/time/day register (`DATE`, `DATE YYYYMMDD`, `DAY`, `DAY YYYYDDD`, `DAY-OF-WEEK`, `TIME`, `MICROSECOND-TIME`).
    SystemClock(SymbolId),
    /// Command-line / environment (`ARGUMENT-NUMBER`, `ARGUMENT-VALUE`, `COMMAND-LINE`, `ENVIRONMENT-NAME`, `ENVIRONMENT-VALUE`).
    ProcessInfo(SymbolId),
    /// `ACCEPT target FROM ENVIRONMENT <expr>` (sets `ENVIRONMENT-NAME` then reads `ENVIRONMENT-VALUE`).
    EnvironmentVar(Box<Expr>),
    /// `ACCEPT target FROM COMMAND-LINE(<expr>)` / `ARGUMENT-VALUE(<expr>)` (sets `ARGUMENT-NUMBER` then reads `ARGUMENT-VALUE`).
    ArgumentAt(Box<Expr>),
    /// `ACCEPT screen-name` TUI form.
    Screen,
}

/// Line advancing policy on `DISPLAY`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DisplayAdvancing {
    /// Append newline (`WITH ADVANCING`, default).
    AdvanceLine,
    /// Suppress trailing newline (`WITH NO ADVANCING`).
    NoAdvancing,
}
