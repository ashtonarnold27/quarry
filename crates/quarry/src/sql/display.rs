//! Writes a syntax tree as SQL that parses back to the same tree.
//!
//! The catalog stores tables and views this way, and plans show expressions
//! with it.

use std::fmt::{Display, Formatter, Result};

use super::ast::*;
use super::parser::is_reserved;
use crate::value::Value;

/// Writes items with a separator between them.
struct List<'a, T>(&'a [T], &'a str);

impl<T: Display> Display for List<'_, T> {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        for (i, item) in self.0.iter().enumerate() {
            if i > 0 {
                f.write_str(self.1)?;
            }
            item.fmt(f)?;
        }
        Ok(())
    }
}

fn commas<T>(items: &[T]) -> List<'_, T> {
    List(items, ", ")
}

fn columns(f: &mut Formatter<'_>, names: &[Ident]) -> Result {
    if names.is_empty() { Ok(()) } else { write!(f, " ({})", commas(names)) }
}

impl Display for Ident {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        let name = &self.name;
        let simple = name.starts_with(|c: char| c.is_lowercase() || c == '_')
            && name.chars().all(|c| c.is_lowercase() || c.is_ascii_digit() || c == '_');
        if simple && !is_reserved(name) {
            f.write_str(name)
        } else {
            write!(f, "\"{}\"", name.replace('"', "\"\""))
        }
    }
}

impl Expr {
    fn precedence(&self) -> u8 {
        match &self.kind {
            ExprKind::Literal(Value::Integer(i)) if *i < 0 => NEGATE,
            ExprKind::Literal(Value::Real(r)) if r.is_sign_negative() => NEGATE,
            ExprKind::Binary { op, .. } => op.precedence(),
            ExprKind::Unary { op: UnaryOp::Not, .. } => NOT,
            ExprKind::Unary { op: UnaryOp::Negate, .. } => NEGATE,
            ExprKind::IsNull { .. }
            | ExprKind::Like { .. }
            | ExprKind::Between { .. }
            | ExprKind::InList { .. }
            | ExprKind::InQuery { .. }
            | ExprKind::InArray { .. }
            | ExprKind::Quantified { .. } => COMPARISON,
            _ => u8::MAX,
        }
    }

    /// Writes the expression, in parentheses if it binds less than `least`.
    fn within(&self, f: &mut Formatter<'_>, least: u8) -> Result {
        if self.precedence() < least { write!(f, "({self})") } else { write!(f, "{self}") }
    }
}

fn not(negated: bool) -> &'static str {
    if negated { "NOT " } else { "" }
}

impl Display for Expr {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        const OPERAND: u8 = COMPARISON + 1;
        match &self.kind {
            ExprKind::Literal(value) => f.write_str(&value.to_sql()),
            ExprKind::Default => f.write_str("DEFAULT"),
            ExprKind::Param(index) => write!(f, "${}", index + 1),
            ExprKind::Column { table: Some(table), name } => write!(f, "{table}.{name}"),
            ExprKind::Column { table: None, name } => write!(f, "{name}"),
            ExprKind::Unary { op: UnaryOp::Not, expr } => {
                f.write_str("NOT ")?;
                expr.within(f, NOT)
            }
            ExprKind::Unary { op: UnaryOp::Negate, expr } => {
                f.write_str("-")?;
                // Two minus signs would begin a comment.
                expr.within(f, u8::MAX)
            }
            ExprKind::Binary { op, left, right } => {
                let own = op.precedence();
                // Comparisons do not chain, so both sides must bind tighter.
                left.within(f, if own == COMPARISON { own + 1 } else { own })?;
                write!(f, " {} ", op.symbol())?;
                right.within(f, own + 1)
            }
            ExprKind::IsNull { expr, negated } => {
                expr.within(f, OPERAND)?;
                write!(f, " IS {}NULL", not(*negated))
            }
            ExprKind::Like { expr, pattern, negated, ignore_case } => {
                expr.within(f, OPERAND)?;
                let word = if *ignore_case { "ILIKE" } else { "LIKE" };
                write!(f, " {}{word} ", not(*negated))?;
                pattern.within(f, OPERAND)
            }
            ExprKind::Between { expr, low, high, negated } => {
                expr.within(f, OPERAND)?;
                write!(f, " {}BETWEEN ", not(*negated))?;
                low.within(f, OPERAND)?;
                f.write_str(" AND ")?;
                high.within(f, OPERAND)
            }
            ExprKind::InList { expr, list, negated } => {
                expr.within(f, OPERAND)?;
                write!(f, " {}IN ({})", not(*negated), commas(list))
            }
            ExprKind::InQuery { expr, query, negated } => {
                expr.within(f, OPERAND)?;
                write!(f, " {}IN ({query})", not(*negated))
            }
            ExprKind::Quantified { op, all, expr, query } => {
                expr.within(f, OPERAND)?;
                write!(f, " {} {} ({query})", op.symbol(), if *all { "ALL" } else { "ANY" })
            }
            ExprKind::InArray { op, all, expr, array } => {
                expr.within(f, OPERAND)?;
                write!(f, " {} {} ({array})", op.symbol(), if *all { "ALL" } else { "ANY" })
            }
            ExprKind::Row(values) => write!(f, "({})", commas(values)),
            ExprKind::Exists(query) => write!(f, "EXISTS ({query})"),
            ExprKind::Subquery(query) => write!(f, "({query})"),
            ExprKind::Case { operand, branches, otherwise } => {
                f.write_str("CASE")?;
                if let Some(operand) = operand {
                    write!(f, " {operand}")?;
                }
                for (when, then) in branches {
                    write!(f, " WHEN {when} THEN {then}")?;
                }
                if let Some(otherwise) = otherwise {
                    write!(f, " ELSE {otherwise}")?;
                }
                f.write_str(" END")
            }
            ExprKind::Cast { expr, ty } => write!(f, "CAST({expr} AS {ty})"),
            ExprKind::Call(call) => call.fmt(f),
        }
    }
}

impl Display for Call {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        write!(f, "{}(", self.name)?;
        if self.distinct {
            f.write_str("DISTINCT ")?;
        }
        if self.star {
            f.write_str("*")?
        } else {
            commas(&self.args).fmt(f)?
        }
        if self.within {
            write!(f, ") WITHIN GROUP (ORDER BY {}", commas(&self.order_by))?;
        } else if !self.order_by.is_empty() {
            write!(f, " ORDER BY {}", commas(&self.order_by))?;
        }
        f.write_str(")")?;
        if let Some(filter) = &self.filter {
            write!(f, " FILTER (WHERE {filter})")?;
        }
        if let Some(over) = &self.over {
            write!(f, " OVER ({over})")?;
        }
        Ok(())
    }
}

impl Display for WindowSpec {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        let mut parts = Vec::new();
        parts.extend(self.base.iter().map(Ident::to_string));
        if !self.partition_by.is_empty() {
            parts.push(format!("PARTITION BY {}", commas(&self.partition_by)));
        }
        if !self.order_by.is_empty() {
            parts.push(format!("ORDER BY {}", commas(&self.order_by)));
        }
        if let Some(frame) = &self.frame {
            let unit = match frame.unit {
                FrameUnit::Rows => "ROWS",
                FrameUnit::Range => "RANGE",
                FrameUnit::Groups => "GROUPS",
            };
            parts.push(format!("{unit} BETWEEN {} AND {}", frame.start, frame.end));
            match frame.without {
                Exclude::Nothing => {}
                Exclude::CurrentRow => parts.push("EXCLUDE CURRENT ROW".into()),
                Exclude::Group => parts.push("EXCLUDE GROUP".into()),
                Exclude::Ties => parts.push("EXCLUDE TIES".into()),
            }
        }
        f.write_str(&parts.join(" "))
    }
}

impl Display for FrameBound {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        match self {
            Self::UnboundedPreceding => f.write_str("UNBOUNDED PRECEDING"),
            Self::Preceding(n) => write!(f, "{n} PRECEDING"),
            Self::CurrentRow => f.write_str("CURRENT ROW"),
            Self::Following(n) => write!(f, "{n} FOLLOWING"),
            Self::UnboundedFollowing => f.write_str("UNBOUNDED FOLLOWING"),
        }
    }
}

impl Display for OrderItem {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        write!(f, "{}", self.expr)?;
        if self.descending {
            f.write_str(" DESC")?;
        }
        match self.nulls_first {
            Some(true) => f.write_str(" NULLS FIRST"),
            Some(false) => f.write_str(" NULLS LAST"),
            None => Ok(()),
        }
    }
}

impl Display for Query {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        if !self.with.is_empty() {
            f.write_str(if self.recursive { "WITH RECURSIVE " } else { "WITH " })?;
            write!(f, "{} ", commas(&self.with))?;
        }
        write!(f, "{}", self.body)?;
        if !self.order_by.is_empty() {
            write!(f, " ORDER BY {}", commas(&self.order_by))?;
        }
        if let Some(limit) = &self.limit {
            write!(f, " LIMIT {limit}")?;
        }
        if let Some(offset) = &self.offset {
            write!(f, " OFFSET {offset}")?;
        }
        Ok(())
    }
}

impl Display for Cte {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        write!(f, "{}", self.name)?;
        columns(f, &self.columns)?;
        write!(f, " AS ({})", self.query)
    }
}

impl Display for SetExpr {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        match self {
            Self::Select(select) => select.fmt(f),
            Self::Values(rows) if rows.iter().all(Vec::is_empty) => f.write_str("DEFAULT VALUES"),
            Self::Values(rows) => {
                f.write_str("VALUES ")?;
                for (i, row) in rows.iter().enumerate() {
                    write!(f, "{}({})", if i > 0 { ", " } else { "" }, commas(row))?;
                }
                Ok(())
            }
            Self::Operation { op, all, left, right } => {
                write!(f, "{left} {}{} {right}", op.name(), if *all { " ALL" } else { "" })
            }
            Self::Nested(query) => write!(f, "({query})"),
        }
    }
}

impl Display for Select {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        f.write_str(if self.distinct { "SELECT DISTINCT " } else { "SELECT " })?;
        if !self.distinct_on.is_empty() {
            write!(f, "DISTINCT ON ({}) ", commas(&self.distinct_on))?;
        }
        commas(&self.items).fmt(f)?;
        if let Some(from) = &self.from {
            write!(f, " FROM {from}")?;
        }
        if let Some(filter) = &self.filter {
            write!(f, " WHERE {filter}")?;
        }
        if !self.group_by.is_empty() {
            write!(f, " GROUP BY {}", commas(&self.group_by))?;
        }
        if let Some(having) = &self.having {
            write!(f, " HAVING {having}")?;
        }
        for (i, (name, window)) in self.windows.iter().enumerate() {
            write!(f, "{} {name} AS ({window})", if i > 0 { "," } else { " WINDOW" })?;
        }
        Ok(())
    }
}

impl Display for Grouping {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        let (word, lists) = match self {
            Self::By(expr) => return expr.fmt(f),
            Self::Rollup(lists) => ("ROLLUP", lists),
            Self::Cube(lists) => ("CUBE", lists),
            Self::Sets(lists) => ("GROUPING SETS", lists),
        };
        write!(f, "{word} (")?;
        for (i, list) in lists.iter().enumerate() {
            write!(f, "{}({})", if i > 0 { ", " } else { "" }, commas(list))?;
        }
        f.write_str(")")
    }
}

impl Display for SelectItem {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        match self {
            Self::Wildcard(_) => f.write_str("*"),
            Self::TableWildcard(table) => write!(f, "{table}.*"),
            Self::Expr { expr, alias: Some(alias) } => write!(f, "{expr} AS {alias}"),
            Self::Expr { expr, alias: None } => expr.fmt(f),
        }
    }
}

impl Display for TableRef {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        match self {
            Self::Table { name, alias } => {
                write!(f, "{name}")?;
                alias.iter().try_for_each(|alias| write!(f, " AS {alias}"))
            }
            Self::Function { name, args, counted, alias, columns: names } => {
                write!(f, "{name}({})", commas(args))?;
                f.write_str(if *counted { " WITH ORDINALITY" } else { "" })?;
                alias.iter().try_for_each(|alias| write!(f, " AS {alias}"))?;
                columns(f, names)
            }
            Self::Derived { query, lateral, alias, columns: names } => {
                write!(f, "{}({query}) AS {alias}", if *lateral { "LATERAL " } else { "" })?;
                columns(f, names)
            }
            Self::Join { kind, left, right, on } => {
                let word = match (kind, on) {
                    (JoinKind::Inner, JoinOn::Nothing) => "CROSS JOIN",
                    (JoinKind::Inner, _) => "JOIN",
                    (JoinKind::Left, _) => "LEFT JOIN",
                    (JoinKind::Right, _) => "RIGHT JOIN",
                    (JoinKind::Full, _) => "FULL JOIN",
                };
                let natural = if *on == JoinOn::Natural { "NATURAL " } else { "" };
                write!(f, "{left} {natural}{word} ")?;
                if matches!(**right, Self::Join { .. }) {
                    write!(f, "({right})")?;
                } else {
                    write!(f, "{right}")?;
                }
                match on {
                    JoinOn::Nothing | JoinOn::Natural => Ok(()),
                    JoinOn::Expr(expr) => write!(f, " ON {expr}"),
                    JoinOn::Using(names) => write!(f, " USING ({})", commas(names)),
                }
            }
        }
    }
}

impl Display for References {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        write!(f, "REFERENCES {}", self.table)?;
        columns(f, &self.columns)?;
        f.write_str(match self.on_delete {
            OnDelete::Restrict => "",
            OnDelete::Cascade => " ON DELETE CASCADE",
            OnDelete::SetNull => " ON DELETE SET NULL",
        })
    }
}

impl Display for ColumnDef {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        write!(f, "{} {}", self.name, self.ty)?;
        if let Some((digits, scale)) = self.size {
            write!(f, "({digits}, {scale})")?;
        }
        for (on, words) in [
            (self.primary_key, " PRIMARY KEY"),
            (self.not_null, " NOT NULL"),
            (self.unique, " UNIQUE"),
        ] {
            f.write_str(if on { words } else { "" })?;
        }
        if let Some(default) = &self.default {
            write!(f, " DEFAULT ({default})")?;
        }
        if let Some(expr) = &self.generated {
            write!(f, " GENERATED ALWAYS AS ({expr}) STORED")?;
        }
        if let Some(check) = &self.check {
            write!(f, " CHECK ({check})")?;
        }
        self.references.iter().try_for_each(|references| write!(f, " {references}"))
    }
}

impl Display for TableConstraint {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        match self {
            Self::PrimaryKey(names) => write!(f, "PRIMARY KEY ({})", commas(names)),
            Self::Unique(names) => write!(f, "UNIQUE ({})", commas(names)),
            Self::Check(expr) => write!(f, "CHECK ({expr})"),
            Self::ForeignKey { columns, references } => {
                write!(f, "FOREIGN KEY ({}) {references}", commas(columns))
            }
        }
    }
}

fn assignments(f: &mut Formatter<'_>, set: &[(Ident, Expr)]) -> Result {
    for (i, (name, expr)) in set.iter().enumerate() {
        write!(f, "{}{name} = {expr}", if i > 0 { ", " } else { " " })?;
    }
    Ok(())
}

fn tail(f: &mut Formatter<'_>, filter: Option<&Expr>, returning: &[SelectItem]) -> Result {
    if let Some(filter) = filter {
        write!(f, " WHERE {filter}")?;
    }
    if !returning.is_empty() {
        write!(f, " RETURNING {}", commas(returning))?;
    }
    Ok(())
}

impl Display for Statement {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        match self {
            Self::Query(query) => query.fmt(f),
            Self::Insert(insert) => {
                write!(f, "INSERT INTO {}", insert.table)?;
                columns(f, &insert.columns)?;
                write!(f, " {}", insert.source)?;
                if let Some(conflict) = &insert.on_conflict {
                    f.write_str(" ON CONFLICT")?;
                    columns(f, &conflict.columns)?;
                    if conflict.set.is_empty() {
                        f.write_str(" DO NOTHING")?;
                    } else {
                        f.write_str(" DO UPDATE SET")?;
                        assignments(f, &conflict.set)?;
                        tail(f, conflict.filter.as_ref(), &[])?;
                    }
                }
                tail(f, None, &insert.returning)
            }
            Self::Update(update) => {
                write!(f, "UPDATE {}", update.table)?;
                update.alias.iter().try_for_each(|alias| write!(f, " AS {alias}"))?;
                f.write_str(" SET")?;
                assignments(f, &update.set)?;
                update.from.iter().try_for_each(|from| write!(f, " FROM {from}"))?;
                tail(f, update.filter.as_ref(), &update.returning)
            }
            Self::Delete(delete) => {
                write!(f, "DELETE FROM {}", delete.table)?;
                delete.alias.iter().try_for_each(|alias| write!(f, " AS {alias}"))?;
                delete.using.iter().try_for_each(|using| write!(f, " USING {using}"))?;
                tail(f, delete.filter.as_ref(), &delete.returning)
            }
            Self::Merge(merge) => {
                write!(f, "MERGE INTO {}", merge.table)?;
                merge.alias.iter().try_for_each(|alias| write!(f, " AS {alias}"))?;
                write!(f, " USING {} ON {}", merge.source, merge.on)?;
                for case in &merge.cases {
                    f.write_str(if case.matched { " WHEN MATCHED" } else { " WHEN NOT MATCHED" })?;
                    case.filter.iter().try_for_each(|filter| write!(f, " AND ({filter})"))?;
                    f.write_str(" THEN ")?;
                    match &case.action {
                        MergeAction::Nothing => f.write_str("DO NOTHING")?,
                        MergeAction::Delete => f.write_str("DELETE")?,
                        MergeAction::Update(set) => {
                            f.write_str("UPDATE SET")?;
                            assignments(f, set)?;
                        }
                        MergeAction::Insert { columns, values } => {
                            f.write_str("INSERT")?;
                            if !columns.is_empty() {
                                write!(f, " ({})", commas(columns))?;
                            }
                            write!(f, " VALUES ({})", commas(values))?;
                        }
                    }
                }
                tail(f, None, &merge.returning)
            }
            Self::CreateTable(table) => {
                let maybe = if table.if_not_exists { "IF NOT EXISTS " } else { "" };
                write!(f, "CREATE TABLE {maybe}{} ({}", table.name, commas(&table.columns))?;
                for constraint in &table.constraints {
                    write!(f, ", {constraint}")?;
                }
                f.write_str(")")
            }
            Self::CreateTrigger(trigger) => {
                let maybe = if trigger.if_not_exists { "IF NOT EXISTS " } else { "" };
                write!(f, "CREATE TRIGGER {maybe}{} AFTER ", trigger.name)?;
                for (i, event) in trigger.events.iter().enumerate() {
                    f.write_str(if i == 0 { "" } else { " OR " })?;
                    match event {
                        TriggerEvent::Insert => f.write_str("INSERT")?,
                        TriggerEvent::Delete => f.write_str("DELETE")?,
                        TriggerEvent::Update(columns) if columns.is_empty() => {
                            f.write_str("UPDATE")?;
                        }
                        TriggerEvent::Update(columns) => {
                            write!(f, "UPDATE OF {}", commas(columns))?;
                        }
                    }
                }
                write!(f, " ON {} FOR EACH ROW", trigger.table)?;
                trigger.when.iter().try_for_each(|when| write!(f, " WHEN ({when})"))?;
                f.write_str(" BEGIN")?;
                trigger.body.iter().try_for_each(|statement| write!(f, " {statement};"))?;
                f.write_str(" END")
            }
            Self::CreateTableAs { name, if_not_exists, query } => {
                let maybe = if *if_not_exists { "IF NOT EXISTS " } else { "" };
                write!(f, "CREATE TABLE {maybe}{name} AS {query}")
            }
            Self::CreateIndex(index) => {
                let unique = if index.unique { "UNIQUE " } else { "" };
                let maybe = if index.if_not_exists { "IF NOT EXISTS " } else { "" };
                let (name, table) = (&index.name, &index.table);
                write!(f, "CREATE {unique}INDEX {maybe}{name} ON {table} (")?;
                for (i, expr) in index.columns.iter().enumerate() {
                    f.write_str(if i == 0 { "" } else { ", " })?;
                    // PostgreSQL wants brackets round anything but a call.
                    match expr.kind {
                        ExprKind::Column { .. } | ExprKind::Call { .. } => write!(f, "{expr}")?,
                        _ => write!(f, "({expr})")?,
                    }
                    f.write_str(if index.falls[i] { " DESC" } else { "" })?;
                }
                f.write_str(")")?;
                tail(f, index.filter.as_ref(), &[])
            }
            Self::CreateView(view) => {
                write!(f, "CREATE VIEW {}", view.name)?;
                columns(f, &view.columns)?;
                write!(f, " AS {}", view.query)
            }
            Self::Drop { kind, name, if_exists } => {
                let maybe = if *if_exists { "IF EXISTS " } else { "" };
                write!(f, "DROP {} {maybe}{name}", kind.name().to_uppercase())
            }
            Self::AlterTable { table, change } => {
                write!(f, "ALTER TABLE {table} ")?;
                match change {
                    TableChange::AddColumn(column) => write!(f, "ADD COLUMN {column}"),
                    TableChange::RenameTo(name) => write!(f, "RENAME TO {name}"),
                    TableChange::RenameColumn { from, to } => {
                        write!(f, "RENAME COLUMN {from} TO {to}")
                    }
                    TableChange::DropColumn(name) => write!(f, "DROP COLUMN {name}"),
                    TableChange::SetNotNull { column, not_null } => {
                        let word = if *not_null { "SET" } else { "DROP" };
                        write!(f, "ALTER COLUMN {column} {word} NOT NULL")
                    }
                    TableChange::SetDefault { column, default: Some(default) } => {
                        write!(f, "ALTER COLUMN {column} SET DEFAULT ({default})")
                    }
                    TableChange::SetDefault { column, default: None } => {
                        write!(f, "ALTER COLUMN {column} DROP DEFAULT")
                    }
                    TableChange::AddConstraint(constraint) => write!(f, "ADD {constraint}"),
                }
            }
            Self::Analyze(None) => f.write_str("ANALYZE"),
            Self::Analyze(Some(table)) => write!(f, "ANALYZE {table}"),
            Self::Suggest(statement) => write!(f, "SUGGEST INDEXES FOR {statement}"),
            Self::Explain { analyze, statement } => {
                write!(f, "EXPLAIN {}{statement}", if *analyze { "ANALYZE " } else { "" })
            }
            Self::Begin { immediate } => {
                f.write_str(if *immediate { "BEGIN IMMEDIATE" } else { "BEGIN" })
            }
            Self::Commit => f.write_str("COMMIT"),
            Self::Rollback { to: None } => f.write_str("ROLLBACK"),
            Self::Rollback { to: Some(name) } => write!(f, "ROLLBACK TO {name}"),
            Self::Savepoint(name) => write!(f, "SAVEPOINT {name}"),
            Self::Release(name) => write!(f, "RELEASE {name}"),
            Self::Checkpoint => f.write_str("CHECKPOINT"),
            Self::Vacuum => f.write_str("VACUUM"),
        }
    }
}
