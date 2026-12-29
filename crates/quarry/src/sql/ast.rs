//! The syntax tree: what the text says, before anything is looked up.

use crate::error::Span;
use crate::value::{Type, Value};

#[derive(Clone, Debug)]
pub struct Ident {
    pub name: String,
    pub span: Span,
}

impl Ident {
    pub fn new(name: impl Into<String>) -> Self {
        Self { name: name.into(), span: Span::default() }
    }
}

impl PartialEq for Ident {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Expr {
    pub kind: ExprKind,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ExprKind {
    Literal(Value),
    /// `DEFAULT`, in place of a value that is stored.
    Default,
    /// `$1` is parameter 0.
    Param(usize),
    Column {
        table: Option<Ident>,
        name: Ident,
    },
    Unary {
        op: UnaryOp,
        expr: Box<Expr>,
    },
    Binary {
        op: BinaryOp,
        left: Box<Expr>,
        right: Box<Expr>,
    },
    IsNull {
        expr: Box<Expr>,
        negated: bool,
    },
    Like {
        expr: Box<Expr>,
        pattern: Box<Expr>,
        negated: bool,
        ignore_case: bool,
    },
    Between {
        expr: Box<Expr>,
        low: Box<Expr>,
        high: Box<Expr>,
        negated: bool,
    },
    InList {
        expr: Box<Expr>,
        list: Vec<Expr>,
        negated: bool,
    },
    InQuery {
        expr: Box<Expr>,
        query: Box<Query>,
        negated: bool,
    },
    /// `expr op ANY (array)`, or `ALL`.
    InArray {
        op: BinaryOp,
        all: bool,
        expr: Box<Expr>,
        array: Box<Expr>,
    },
    /// `expr op ANY (query)`, or `ALL`.
    Quantified {
        op: BinaryOp,
        all: bool,
        expr: Box<Expr>,
        query: Box<Query>,
    },
    Exists(Box<Query>),
    Subquery(Box<Query>),
    Case {
        operand: Option<Box<Expr>>,
        branches: Vec<(Expr, Expr)>,
        otherwise: Option<Box<Expr>>,
    },
    Cast {
        expr: Box<Expr>,
        ty: Type,
    },
    Call(Box<Call>),
    /// `(1, 2)`, which can only be compared with another one.
    Row(Vec<Expr>),
}

/// A function, an aggregate or a window function.
#[derive(Clone, Debug, PartialEq)]
pub struct Call {
    pub name: Ident,
    pub args: Vec<Expr>,
    /// `count(*)`
    pub star: bool,
    pub distinct: bool,
    /// The order in which `string_agg` meets its values.
    pub order_by: Vec<OrderItem>,
    /// Whether that order was written as `WITHIN GROUP (ORDER BY …)`, and holds
    /// the values themselves.
    pub within: bool,
    pub filter: Option<Expr>,
    pub over: Option<WindowSpec>,
}

impl Call {
    pub fn new(name: Ident, args: Vec<Expr>) -> Self {
        Self {
            name,
            args,
            star: false,
            distinct: false,
            order_by: Vec::new(),
            within: false,
            filter: None,
            over: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct WindowSpec {
    /// The window of the `WINDOW` clause that this one begins with.
    pub base: Option<Ident>,
    pub partition_by: Vec<Expr>,
    pub order_by: Vec<OrderItem>,
    pub frame: Option<Frame>,
}

/// `ROWS BETWEEN start AND end EXCLUDE without`
#[derive(Clone, Debug, PartialEq)]
pub struct Frame {
    pub unit: FrameUnit,
    pub start: FrameBound,
    pub end: FrameBound,
    pub without: Exclude,
}

/// What a frame counts: rows, distances in the value that sorts them, or groups
/// of rows that are equal in order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameUnit {
    Rows,
    Range,
    Groups,
}

/// The rows that a frame leaves out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exclude {
    Nothing,
    CurrentRow,
    /// The row and its equals.
    Group,
    /// Its equals, but not the row itself.
    Ties,
}

#[derive(Clone, Debug, PartialEq)]
pub enum FrameBound {
    UnboundedPreceding,
    Preceding(Box<Expr>),
    CurrentRow,
    Following(Box<Expr>),
    UnboundedFollowing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnaryOp {
    Not,
    Negate,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BinaryOp {
    Or,
    And,
    Eq,
    NotEq,
    Less,
    LessEq,
    Greater,
    GreaterEq,
    IsDistinct,
    IsNotDistinct,
    Concat,
    Add,
    Subtract,
    Multiply,
    Divide,
    Modulo,
}

impl BinaryOp {
    pub fn symbol(self) -> &'static str {
        match self {
            Self::Or => "OR",
            Self::And => "AND",
            Self::Eq => "=",
            Self::NotEq => "<>",
            Self::Less => "<",
            Self::LessEq => "<=",
            Self::Greater => ">",
            Self::GreaterEq => ">=",
            Self::IsDistinct => "IS DISTINCT FROM",
            Self::IsNotDistinct => "IS NOT DISTINCT FROM",
            Self::Concat => "||",
            Self::Add => "+",
            Self::Subtract => "-",
            Self::Multiply => "*",
            Self::Divide => "/",
            Self::Modulo => "%",
        }
    }

    /// How tightly the operator binds.
    pub fn precedence(self) -> u8 {
        match self {
            Self::Or => 1,
            Self::And => 2,
            Self::Eq
            | Self::NotEq
            | Self::Less
            | Self::LessEq
            | Self::Greater
            | Self::GreaterEq
            | Self::IsDistinct
            | Self::IsNotDistinct => COMPARISON,
            Self::Concat => 5,
            Self::Add | Self::Subtract => 6,
            Self::Multiply | Self::Divide | Self::Modulo => 7,
        }
    }

    pub fn is_comparison(self) -> bool {
        matches!(
            self,
            Self::Eq | Self::NotEq | Self::Less | Self::LessEq | Self::Greater | Self::GreaterEq
        )
    }

    /// The comparison that is true where this one is false.
    pub fn opposite(self) -> Self {
        match self {
            Self::Eq => Self::NotEq,
            Self::NotEq => Self::Eq,
            Self::Less => Self::GreaterEq,
            Self::LessEq => Self::Greater,
            Self::Greater => Self::LessEq,
            Self::GreaterEq => Self::Less,
            other => other,
        }
    }

    /// The operator that means the same with its sides exchanged.
    pub fn flipped(self) -> Self {
        match self {
            Self::Less => Self::Greater,
            Self::LessEq => Self::GreaterEq,
            Self::Greater => Self::Less,
            Self::GreaterEq => Self::LessEq,
            other => other,
        }
    }
}

pub const NOT: u8 = 3;
pub const COMPARISON: u8 = 4;
/// `^`, which is a call of `power`.
pub const POWER: u8 = 8;
pub const NEGATE: u8 = 9;

#[derive(Clone, Debug, PartialEq)]
pub struct OrderItem {
    pub expr: Expr,
    pub descending: bool,
    /// Whether `NULL` comes first. By default it counts as the smallest value.
    pub nulls_first: Option<bool>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Query {
    pub with: Vec<Cte>,
    pub recursive: bool,
    pub body: SetExpr,
    pub order_by: Vec<OrderItem>,
    pub limit: Option<Expr>,
    pub offset: Option<Expr>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Cte {
    pub name: Ident,
    pub columns: Vec<Ident>,
    pub query: Query,
}

#[derive(Clone, Debug, PartialEq)]
pub enum SetExpr {
    Select(Box<Select>),
    Values(Vec<Vec<Expr>>),
    Operation {
        op: SetOp,
        all: bool,
        left: Box<SetExpr>,
        right: Box<SetExpr>,
    },
    /// A query in parentheses.
    Nested(Box<Query>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SetOp {
    Union,
    Intersect,
    Except,
}

impl SetOp {
    pub fn name(self) -> &'static str {
        match self {
            Self::Union => "UNION",
            Self::Intersect => "INTERSECT",
            Self::Except => "EXCEPT",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Select {
    pub distinct: bool,
    /// `DISTINCT ON`: only the first row for each value of these.
    pub distinct_on: Vec<Expr>,
    pub items: Vec<SelectItem>,
    pub from: Option<TableRef>,
    pub filter: Option<Expr>,
    pub group_by: Vec<Grouping>,
    pub having: Option<Expr>,
    /// `WINDOW name AS (…)`
    pub windows: Vec<(Ident, WindowSpec)>,
}

/// One part of `GROUP BY`. Several parts combine in every way.
#[derive(Clone, Debug, PartialEq)]
pub enum Grouping {
    By(Expr),
    /// `ROLLUP (a, b)`: by a and b, by a, and all together.
    Rollup(Vec<Vec<Expr>>),
    /// `CUBE (a, b)`: by every choice of them.
    Cube(Vec<Vec<Expr>>),
    /// `GROUPING SETS ((a, b), ())`: by each of these.
    Sets(Vec<Vec<Expr>>),
}

#[derive(Clone, Debug, PartialEq)]
pub enum SelectItem {
    Wildcard(Span),
    TableWildcard(Ident),
    Expr { expr: Expr, alias: Option<Ident> },
}

#[derive(Clone, Debug, PartialEq)]
pub enum TableRef {
    Table {
        name: Ident,
        alias: Option<Ident>,
    },
    /// `generate_series(1, 10)`
    Function {
        name: Ident,
        args: Vec<Expr>,
        /// `WITH ORDINALITY`: one more column numbers the rows.
        counted: bool,
        alias: Option<Ident>,
        columns: Vec<Ident>,
    },
    Derived {
        query: Box<Query>,
        /// Sees the tables before it in `FROM`.
        lateral: bool,
        alias: Ident,
        columns: Vec<Ident>,
    },
    Join {
        kind: JoinKind,
        left: Box<TableRef>,
        right: Box<TableRef>,
        on: JoinOn,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JoinKind {
    Inner,
    Left,
    Right,
    Full,
}

#[derive(Clone, Debug, PartialEq)]
pub enum JoinOn {
    /// `CROSS JOIN`, or a comma.
    Nothing,
    Expr(Expr),
    Using(Vec<Ident>),
    /// `NATURAL`: every name that both sides have.
    Natural,
}

#[derive(Clone, Debug, PartialEq)]
#[allow(clippy::large_enum_variant)]
pub enum Statement {
    Query(Box<Query>),
    Insert(Box<Insert>),
    Update(Box<Update>),
    Delete(Box<Delete>),
    Merge(Box<Merge>),
    CreateTable(Box<CreateTable>),
    /// `CREATE TABLE … AS SELECT …`
    CreateTableAs {
        name: Ident,
        if_not_exists: bool,
        query: Box<Query>,
    },
    CreateIndex(CreateIndex),
    CreateView(CreateView),
    CreateTrigger(CreateTrigger),
    Drop {
        kind: ObjectKind,
        name: Ident,
        if_exists: bool,
    },
    AlterTable {
        table: Ident,
        change: TableChange,
    },
    /// Collects statistics about one table or all of them.
    Analyze(Option<Ident>),
    /// `SUGGEST INDEXES FOR` a query, an update or a removal.
    Suggest(Box<Statement>),
    Explain {
        analyze: bool,
        statement: Box<Statement>,
    },
    Begin {
        immediate: bool,
    },
    Commit,
    Rollback {
        to: Option<Ident>,
    },
    Savepoint(Ident),
    Release(Ident),
    /// Moves the write-ahead log into the database file.
    Checkpoint,
    /// Makes the file as small as its content.
    Vacuum,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObjectKind {
    Table,
    Index,
    View,
    Trigger,
}

impl ObjectKind {
    pub fn name(self) -> &'static str {
        match self {
            Self::Table => "table",
            Self::Index => "index",
            Self::View => "view",
            Self::Trigger => "trigger",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum TableChange {
    AddColumn(Box<ColumnDef>),
    RenameTo(Ident),
    RenameColumn { from: Ident, to: Ident },
    DropColumn(Ident),
    SetNotNull { column: Ident, not_null: bool },
    SetDefault { column: Ident, default: Option<Expr> },
    AddConstraint(TableConstraint),
}

#[derive(Clone, Debug, PartialEq)]
pub struct CreateTrigger {
    pub name: Ident,
    pub if_not_exists: bool,
    pub table: Ident,
    /// What sets it off.
    pub events: Vec<TriggerEvent>,
    pub when: Option<Expr>,
    pub body: Vec<Statement>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum TriggerEvent {
    Insert,
    /// With the columns that must be among the changed ones, if there are any.
    Update(Vec<Ident>),
    Delete,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CreateTable {
    pub name: Ident,
    pub if_not_exists: bool,
    pub columns: Vec<ColumnDef>,
    pub constraints: Vec<TableConstraint>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ColumnDef {
    pub name: Ident,
    pub ty: Type,
    /// The digits and decimal places of a `NUMERIC(10, 2)`.
    pub size: Option<(i64, i64)>,
    pub primary_key: bool,
    pub not_null: bool,
    pub unique: bool,
    pub default: Option<Expr>,
    /// Computed from the other columns whenever the row changes.
    pub generated: Option<Expr>,
    pub check: Option<Expr>,
    pub references: Option<References>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum TableConstraint {
    PrimaryKey(Vec<Ident>),
    Unique(Vec<Ident>),
    Check(Expr),
    ForeignKey { columns: Vec<Ident>, references: References },
}

#[derive(Clone, Debug, PartialEq)]
pub struct References {
    pub table: Ident,
    /// Empty means the primary key.
    pub columns: Vec<Ident>,
    pub on_delete: OnDelete,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OnDelete {
    Restrict,
    Cascade,
    SetNull,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CreateIndex {
    pub name: Ident,
    pub table: Ident,
    /// Columns, or expressions over them.
    pub columns: Vec<Expr>,
    /// Which of them are in descending order.
    pub falls: Vec<bool>,
    /// The rows to index. None means all.
    pub filter: Option<Expr>,
    pub unique: bool,
    pub if_not_exists: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CreateView {
    pub name: Ident,
    pub columns: Vec<Ident>,
    pub query: Query,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Insert {
    pub table: Ident,
    pub columns: Vec<Ident>,
    pub source: Query,
    pub on_conflict: Option<OnConflict>,
    pub returning: Vec<SelectItem>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct OnConflict {
    /// The unique columns that may clash. Empty means any.
    pub columns: Vec<Ident>,
    /// Empty means `DO NOTHING`.
    pub set: Vec<(Ident, Expr)>,
    pub filter: Option<Expr>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Update {
    pub table: Ident,
    pub alias: Option<Ident>,
    pub set: Vec<(Ident, Expr)>,
    /// Other tables, whose columns the new values can use.
    pub from: Option<TableRef>,
    pub filter: Option<Expr>,
    pub returning: Vec<SelectItem>,
}

/// Compares a table with other rows, and does something about each of those.
#[derive(Clone, Debug, PartialEq)]
pub struct Merge {
    pub table: Ident,
    pub alias: Option<Ident>,
    pub source: TableRef,
    pub on: Expr,
    /// The first one that fits is what happens.
    pub cases: Vec<MergeCase>,
    pub returning: Vec<SelectItem>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MergeCase {
    pub matched: bool,
    pub filter: Option<Expr>,
    pub action: MergeAction,
}

#[derive(Clone, Debug, PartialEq)]
pub enum MergeAction {
    Nothing,
    Delete,
    Update(Vec<(Ident, Expr)>),
    Insert { columns: Vec<Ident>, values: Vec<Expr> },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Delete {
    pub table: Ident,
    pub alias: Option<Ident>,
    /// Other tables, whose columns the condition can use.
    pub using: Option<TableRef>,
    pub filter: Option<Expr>,
    pub returning: Vec<SelectItem>,
}
