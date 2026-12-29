//! A recursive descent parser, with precedence climbing for expressions.

use super::ast::*;
use std::borrow::Cow;

use super::lexer::{Token, TokenKind, tokenize};
use crate::date;
use crate::decimal::{Decimal, MAX_DIGITS};
use crate::error::{Error, Result, Span, err};
use crate::time::{self, Interval};
use crate::value::{Type, Value};

/// Limits how deep a tree can get, because later stages walk it recursively.
const MAX_DEPTH: u32 = 100;
const MAX_CHAIN: u32 = 1000;

/// Words that cannot be a name without quotes.
const RESERVED: [&str; 66] = [
    "all",
    "and",
    "as",
    "asc",
    "between",
    "by",
    "case",
    "cast",
    "check",
    "constraint",
    "create",
    "cross",
    "default",
    "delete",
    "desc",
    "distinct",
    "drop",
    "else",
    "end",
    "except",
    "exists",
    "false",
    "fetch",
    "foreign",
    "from",
    "full",
    "group",
    "having",
    "ilike",
    "in",
    "inner",
    "insert",
    "intersect",
    "into",
    "is",
    "join",
    "lateral",
    "left",
    "like",
    "limit",
    "natural",
    "not",
    "null",
    "offset",
    "on",
    "or",
    "order",
    "outer",
    "primary",
    "references",
    "returning",
    "right",
    "select",
    "set",
    "table",
    "then",
    "true",
    "union",
    "unique",
    "update",
    "using",
    "values",
    "when",
    "where",
    "window",
    "with",
];

pub fn is_reserved(word: &str) -> bool {
    RESERVED.binary_search(&word).is_ok()
}

/// Every statement in the text, with the place it came from.
pub fn parse(sql: &str) -> Result<Vec<(Statement, Span)>> {
    let mut parser = Parser::new(sql)?;
    let mut statements = Vec::new();
    loop {
        while parser.take_symbol(";") {}
        if parser.peek().kind == TokenKind::End {
            return Ok(statements);
        }
        let start = parser.peek().span;
        let statement = parser.statement()?;
        statements.push((statement, start.to(parser.last)));
        if parser.peek().kind != TokenKind::End && !parser.is_symbol(";") {
            return Err(parser.unexpected("the end of the statement"));
        }
    }
}

/// Exactly one statement.
pub fn parse_one(sql: &str) -> Result<Statement> {
    let mut statements = parse(sql)?;
    match statements.len() {
        1 => Ok(statements.remove(0).0),
        0 => Err(err!(Syntax, "there is no statement here")),
        _ => Err(err!(Syntax, "expected one statement, found several").at(statements[1].1)),
    }
}

pub fn parse_expr(sql: &str) -> Result<Expr> {
    let mut parser = Parser::new(sql)?;
    let expr = parser.expr()?;
    if parser.peek().kind == TokenKind::End {
        Ok(expr)
    } else {
        Err(parser.unexpected("the end of the expression"))
    }
}

/// Names of schemas that can stand in front of a name.
const SCHEMAS: [&str; 3] = ["public", "pg_catalog", "information_schema"];

/// The operators for regular expressions, whether they ask for a match, and
/// whether they ignore case.
const MATCHES: [(&str, bool, bool); 4] =
    [("~", true, false), ("~*", true, true), ("!~", false, false), ("!~*", false, true)];

/// The operators on arrays, and the functions that they are.
const ARRAYS: [(&str, &str); 3] =
    [("@>", "array_contains"), ("<@", "array_contains"), ("&&", "array_overlaps")];

/// `a OPERATOR(pg_catalog.~) b` is a roundabout way to write `a ~ b`.
fn plain_operators(tokens: &mut Vec<Token>) {
    let is = |token: &Token, symbol| matches!(token.kind, TokenKind::Symbol(s) if s == symbol);
    let mut at = 0;
    while at + 5 < tokens.len() {
        if tokens[at].kind == TokenKind::Word
            && tokens[at].text.eq_ignore_ascii_case("operator")
            && is(&tokens[at + 1], "(")
            && is(&tokens[at + 3], ".")
            && is(&tokens[at + 5], ")")
        {
            tokens.remove(at + 5);
            tokens.drain(at..at + 4);
        }
        at += 1;
    }
}

struct Parser<'a> {
    tokens: Vec<Token<'a>>,
    /// Columns that shall count up by themselves, and have yet to become a key.
    counting: Vec<Ident>,
    at: usize,
    /// Where the newest consumed token was.
    last: Span,
    depth: u32,
}

impl<'a> Parser<'a> {
    fn new(sql: &'a str) -> Result<Self> {
        let mut tokens = tokenize(sql)?;
        tokens.retain(|t| t.kind != TokenKind::Comment);
        plain_operators(&mut tokens);
        Ok(Self { tokens, at: 0, last: Span::default(), depth: 0, counting: Vec::new() })
    }

    // Tokens.

    fn peek(&self) -> &Token<'a> {
        &self.tokens[self.at]
    }

    fn peek_at(&self, ahead: usize) -> &Token<'a> {
        &self.tokens[(self.at + ahead).min(self.tokens.len() - 1)]
    }

    fn advance(&mut self) -> Token<'a> {
        let token = self.tokens[self.at].clone();
        self.last = token.span;
        if self.at + 1 < self.tokens.len() {
            self.at += 1;
        }
        token
    }

    /// What programs written for other databases ask of a transaction. All of
    /// it is granted already, because every transaction is serializable.
    fn transaction_modes(&mut self) -> Result<()> {
        loop {
            if self.take_words(&["isolation", "level"]) {
                let known = self.take_word("serializable")
                    || self.take_words(&["repeatable", "read"])
                    || self.take_words(&["read", "committed"])
                    || self.take_words(&["read", "uncommitted"]);
                if !known {
                    return Err(self.unexpected("SERIALIZABLE"));
                }
            } else if !self.take_words(&["read", "write"])
                && !self.take_words(&["read", "only"])
                && !self.take_word("deferrable")
                && !self.take_words(&["not", "deferrable"])
            {
                return Ok(());
            }
            self.take_symbol(",");
        }
    }

    fn unexpected(&self, wanted: &str) -> Error {
        let token = self.peek();
        let found = match &token.kind {
            TokenKind::End => "the end".into(),
            TokenKind::Symbol(symbol) => format!("'{symbol}'"),
            TokenKind::Text => format!("the text '{}'", token.text),
            _ => format!("'{}'", token.text),
        };
        let error = err!(Syntax, "expected {wanted}, found {found}").at(token.span);
        let word = token.text.to_lowercase();
        if token.kind == TokenKind::Word && wanted.contains("name") && is_reserved(&word) {
            return error
                .hint(format!("{word} is a keyword; write \"{word}\" to use it as a name"));
        }
        error
    }

    fn word_at(&self, ahead: usize, word: &str) -> bool {
        let token = self.peek_at(ahead);
        token.kind == TokenKind::Word && token.text.eq_ignore_ascii_case(word)
    }

    fn is_word(&self, word: &str) -> bool {
        self.word_at(0, word)
    }

    fn take_word(&mut self, word: &str) -> bool {
        let found = self.is_word(word);
        if found {
            self.advance();
        }
        found
    }

    /// Takes several words, or none of them.
    fn take_words(&mut self, words: &[&str]) -> bool {
        let found = words.iter().enumerate().all(|(i, word)| self.word_at(i, word));
        if found {
            words.iter().for_each(|_| drop(self.advance()));
        }
        found
    }

    fn expect_word(&mut self, word: &str) -> Result<()> {
        if self.take_word(word) { Ok(()) } else { Err(self.unexpected(&word.to_uppercase())) }
    }

    fn is_symbol(&self, symbol: &str) -> bool {
        self.symbol_at(0, symbol)
    }

    fn symbol_at(&self, ahead: usize, symbol: &str) -> bool {
        matches!(self.peek_at(ahead).kind, TokenKind::Symbol(s) if s == symbol)
    }

    fn take_symbol(&mut self, symbol: &str) -> bool {
        let found = self.is_symbol(symbol);
        if found {
            self.advance();
        }
        found
    }

    fn expect_symbol(&mut self, symbol: &str) -> Result<()> {
        if self.take_symbol(symbol) { Ok(()) } else { Err(self.unexpected(&format!("'{symbol}'"))) }
    }

    fn is_name(&self) -> bool {
        match self.peek().kind {
            TokenKind::Quoted => true,
            TokenKind::Word => !is_reserved(&self.peek().text.to_lowercase()),
            _ => false,
        }
    }

    /// A table can be named with its schema, which only matters for the tables
    /// that describe the database.
    fn table_name(&mut self) -> Result<Ident> {
        let name = self.name("a table name")?;
        if !SCHEMAS.contains(&&*name.name) || !self.take_symbol(".") {
            return Ok(name);
        }
        let of = self.name("a table name")?;
        let span = name.span.to(of.span);
        let inside = name.name == "information_schema";
        let name = if inside { format!("{}.{}", name.name, of.name) } else { of.name };
        Ok(Ident { name, span })
    }

    /// Skips the schema in front of a function, a type or an operator.
    fn skip_schema(&mut self) {
        let schema = self.peek().text.to_lowercase();
        if self.symbol_at(1, ".") && SCHEMAS.contains(&&*schema) {
            self.advance();
            self.advance();
        }
    }

    fn name(&mut self, what: &str) -> Result<Ident> {
        if !self.is_name() {
            return Err(self.unexpected(what));
        }
        let token = self.advance();
        // Names ignore case unless they are quoted.
        let quoted = token.kind == TokenKind::Quoted;
        let name = if quoted { token.text.into() } else { token.text.to_lowercase() };
        Ok(Ident { name, span: token.span })
    }

    fn commas<T>(&mut self, mut item: impl FnMut(&mut Self) -> Result<T>) -> Result<Vec<T>> {
        let mut items = vec![item(self)?];
        while self.take_symbol(",") {
            items.push(item(self)?);
        }
        Ok(items)
    }

    /// Names in parentheses.
    fn names(&mut self) -> Result<Vec<Ident>> {
        self.expect_symbol("(")?;
        let names = self.commas(|p| p.name("a column name"))?;
        self.expect_symbol(")")?;
        Ok(names)
    }

    fn optional_names(&mut self) -> Result<Vec<Ident>> {
        if self.is_symbol("(") { self.names() } else { Ok(Vec::new()) }
    }

    /// Runs a rule that can contain itself.
    fn nested<T>(&mut self, rule: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        if self.depth >= MAX_DEPTH {
            return Err(err!(Syntax, "this is nested too deeply").at(self.peek().span));
        }
        self.depth += 1;
        let result = rule(self);
        self.depth -= 1;
        result
    }

    // Statements.

    fn statement(&mut self) -> Result<Statement> {
        let token = self.peek().clone();
        if self.is_symbol("(") {
            return Ok(Statement::Query(Box::new(self.query()?)));
        }
        if token.kind != TokenKind::Word {
            return Err(self.unexpected("a statement"));
        }
        match token.text.to_lowercase().as_str() {
            "select" | "with" | "values" => Ok(Statement::Query(Box::new(self.query()?))),
            "insert" => self.insert(),
            "update" => self.update(),
            "delete" => self.delete(),
            "merge" => self.merge(),
            "create" => self.create(),
            "drop" => self.drop_object(),
            "alter" => self.alter(),
            "analyze" => {
                self.advance();
                let table = if self.is_name() { Some(self.table_name()?) } else { None };
                Ok(Statement::Analyze(table))
            }
            "suggest" => {
                self.advance();
                if !self.take_word("indexes") {
                    self.expect_word("index")?;
                }
                self.expect_word("for")?;
                Ok(Statement::Suggest(Box::new(self.nested(Self::statement)?)))
            }
            "explain" => {
                self.advance();
                let analyze = self.take_word("analyze");
                let statement = Box::new(self.nested(Self::statement)?);
                Ok(Statement::Explain { analyze, statement })
            }
            "begin" => {
                self.advance();
                let immediate = self.take_word("immediate");
                let _ = self.take_word("transaction") || self.take_word("work");
                self.transaction_modes()?;
                Ok(Statement::Begin { immediate })
            }
            "start" => {
                self.advance();
                self.expect_word("transaction")?;
                self.transaction_modes()?;
                Ok(Statement::Begin { immediate: false })
            }
            "commit" | "end" => {
                self.advance();
                let _ = self.take_word("transaction") || self.take_word("work");
                Ok(Statement::Commit)
            }
            "rollback" => {
                self.advance();
                let _ = self.take_word("transaction") || self.take_word("work");
                let to = if self.take_word("to") {
                    self.take_word("savepoint");
                    Some(self.name("a savepoint name")?)
                } else {
                    None
                };
                Ok(Statement::Rollback { to })
            }
            "savepoint" => {
                self.advance();
                Ok(Statement::Savepoint(self.name("a savepoint name")?))
            }
            "release" => {
                self.advance();
                self.take_word("savepoint");
                Ok(Statement::Release(self.name("a savepoint name")?))
            }
            "truncate" => {
                self.advance();
                self.take_word("table");
                let table = self.table_name()?;
                let (alias, using, filter, returning) = (None, None, None, Vec::new());
                Ok(Statement::Delete(Box::new(Delete { table, alias, using, filter, returning })))
            }
            "checkpoint" => {
                self.advance();
                Ok(Statement::Checkpoint)
            }
            "vacuum" => {
                self.advance();
                Ok(Statement::Vacuum)
            }
            other => {
                let error = self.unexpected("a statement");
                Err(match nearest(other, &STATEMENTS) {
                    Some(word) => error.hint(format!("did you mean {}?", word.to_uppercase())),
                    None => error,
                })
            }
        }
    }

    fn insert(&mut self) -> Result<Statement> {
        self.expect_word("insert")?;
        self.expect_word("into")?;
        let table = self.table_name()?;
        let columns = if self.is_symbol("(") && !self.word_at(1, "select") {
            self.names()?
        } else {
            Vec::new()
        };
        let source = if self.take_words(&["default", "values"]) {
            // A row without any value stands for this.
            Query {
                with: Vec::new(),
                recursive: false,
                body: SetExpr::Values(vec![Vec::new()]),
                order_by: Vec::new(),
                limit: None,
                offset: None,
            }
        } else {
            self.query()?
        };
        let on_conflict = if self.take_words(&["on", "conflict"]) {
            let columns = self.optional_names()?;
            self.expect_word("do")?;
            if self.take_word("nothing") {
                Some(OnConflict { columns, set: Vec::new(), filter: None })
            } else {
                self.expect_word("update")?;
                let set = self.assignments()?;
                Some(OnConflict { columns, set, filter: self.filter()? })
            }
        } else {
            None
        };
        let returning = self.returning()?;
        Ok(Statement::Insert(Box::new(Insert { table, columns, source, on_conflict, returning })))
    }

    fn assignments(&mut self) -> Result<Vec<(Ident, Expr)>> {
        self.expect_word("set")?;
        self.commas(|p| {
            let column = p.name("a column name")?;
            p.expect_symbol("=")?;
            Ok((column, p.expr()?))
        })
    }

    fn filter(&mut self) -> Result<Option<Expr>> {
        if self.take_word("where") { self.expr().map(Some) } else { Ok(None) }
    }

    fn returning(&mut self) -> Result<Vec<SelectItem>> {
        if self.take_word("returning") { self.commas(Self::select_item) } else { Ok(Vec::new()) }
    }

    fn update(&mut self) -> Result<Statement> {
        self.expect_word("update")?;
        let table = self.table_name()?;
        let alias = self.alias()?;
        let set = self.assignments()?;
        let from = if self.take_word("from") { Some(self.from()?) } else { None };
        let filter = self.filter()?;
        let returning = self.returning()?;
        Ok(Statement::Update(Box::new(Update { table, alias, set, from, filter, returning })))
    }

    fn merge(&mut self) -> Result<Statement> {
        self.expect_word("merge")?;
        self.expect_word("into")?;
        let table = self.table_name()?;
        let alias = self.alias()?;
        self.expect_word("using")?;
        let source = self.table_ref()?;
        self.expect_word("on")?;
        let on = self.expr()?;
        let mut cases = Vec::new();
        while self.take_word("when") {
            let start = self.last;
            let matched = !self.take_word("not");
            self.expect_word("matched")?;
            let done = |case: &MergeCase| case.matched == matched && case.filter.is_none();
            if cases.iter().any(done) {
                let error = err!(Syntax, "an earlier case leaves nothing for this one");
                return Err(error.at(start.to(self.last)));
            }
            let filter = if self.take_word("and") { Some(self.expr()?) } else { None };
            self.expect_word("then")?;
            let action = if self.take_words(&["do", "nothing"]) {
                MergeAction::Nothing
            } else if matched && self.take_word("delete") {
                MergeAction::Delete
            } else if matched {
                self.expect_word("update")?;
                MergeAction::Update(self.assignments()?)
            } else {
                self.expect_word("insert")?;
                let columns = self.optional_names()?;
                self.expect_word("values")?;
                self.expect_symbol("(")?;
                let values = self.commas(Self::expr)?;
                self.expect_symbol(")")?;
                MergeAction::Insert { columns, values }
            };
            cases.push(MergeCase { matched, filter, action });
        }
        if cases.is_empty() {
            return Err(self.unexpected("WHEN"));
        }
        let returning = self.returning()?;
        let merge = Merge { table, alias, source, on, cases, returning };
        Ok(Statement::Merge(Box::new(merge)))
    }

    fn delete(&mut self) -> Result<Statement> {
        self.expect_word("delete")?;
        self.expect_word("from")?;
        let table = self.table_name()?;
        let alias = self.alias()?;
        let using = if self.take_word("using") { Some(self.from()?) } else { None };
        let filter = self.filter()?;
        let returning = self.returning()?;
        Ok(Statement::Delete(Box::new(Delete { table, alias, using, filter, returning })))
    }

    fn create(&mut self) -> Result<Statement> {
        self.expect_word("create")?;
        if self.take_word("table") {
            return self.create_table();
        }
        if self.take_word("view") {
            let name = self.name("a view name")?;
            let columns = self.optional_names()?;
            self.expect_word("as")?;
            return Ok(Statement::CreateView(CreateView { name, columns, query: self.query()? }));
        }
        if self.take_word("trigger") {
            return self.create_trigger();
        }
        let unique = self.take_word("unique");
        if !self.take_word("index") {
            let wanted = if unique { "INDEX" } else { "TABLE, INDEX, VIEW or TRIGGER" };
            return Err(self.unexpected(wanted));
        }
        let if_not_exists = self.take_words(&["if", "not", "exists"]);
        let name = self.name("an index name")?;
        self.expect_word("on")?;
        let table = self.table_name()?;
        self.expect_symbol("(")?;
        let (mut columns, mut falls) = (Vec::new(), Vec::new());
        loop {
            columns.push(self.expr()?);
            falls.push(self.take_word("desc"));
            if !falls[falls.len() - 1] {
                self.take_word("asc");
            }
            if !self.take_symbol(",") {
                break;
            }
        }
        self.expect_symbol(")")?;
        let filter = self.filter()?;
        let index = CreateIndex { name, table, columns, falls, filter, unique, if_not_exists };
        Ok(Statement::CreateIndex(index))
    }

    fn create_trigger(&mut self) -> Result<Statement> {
        let if_not_exists = self.take_words(&["if", "not", "exists"]);
        let name = self.name("a name for the trigger")?;
        if self.is_word("before") || self.is_word("instead") {
            let word = self.peek().clone();
            let error = err!(Unsupported, "a trigger runs AFTER the change").at(word.span);
            return Err(error.hint("a CHECK or a DEFAULT may do what you want"));
        }
        self.take_word("after");
        let mut events = Vec::new();
        loop {
            events.push(if self.take_word("insert") {
                TriggerEvent::Insert
            } else if self.take_word("delete") {
                TriggerEvent::Delete
            } else if self.take_word("update") {
                let some = self.take_word("of");
                TriggerEvent::Update(if some {
                    self.commas(|p| p.name("a column name"))?
                } else {
                    Vec::new()
                })
            } else {
                return Err(self.unexpected("INSERT, UPDATE or DELETE"));
            });
            if !self.take_word("or") {
                break;
            }
        }
        self.expect_word("on")?;
        let table = self.table_name()?;
        if self.take_words(&["for", "each"]) {
            if self.is_word("statement") {
                let word = self.peek().clone();
                return Err(err!(Unsupported, "a trigger runs for each row").at(word.span));
            }
            self.expect_word("row")?;
        }
        let when = if self.take_word("when") { Some(self.expr()?) } else { None };
        if self.is_word("execute") {
            let word = self.peek().clone();
            let error = err!(Unsupported, "there are no stored functions").at(word.span);
            return Err(error.hint("write the statements between BEGIN and END"));
        }
        self.expect_word("begin")?;
        let mut body = Vec::new();
        while !self.is_word("end") {
            let words = ["select", "with", "values", "insert", "update", "delete"];
            if !words.iter().any(|word| self.is_word(word)) {
                return Err(self.unexpected("SELECT, INSERT, UPDATE, DELETE or END"));
            }
            body.push(self.nested(Self::statement)?);
            self.expect_symbol(";")?;
        }
        if body.is_empty() {
            return Err(self.unexpected("a statement"));
        }
        self.expect_word("end")?;
        let trigger = CreateTrigger { name, if_not_exists, table, events, when, body };
        Ok(Statement::CreateTrigger(trigger))
    }

    fn create_table(&mut self) -> Result<Statement> {
        let if_not_exists = self.take_words(&["if", "not", "exists"]);
        let name = self.table_name()?;
        if self.take_word("as") {
            let query = Box::new(self.query()?);
            return Ok(Statement::CreateTableAs { name, if_not_exists, query });
        }
        self.expect_symbol("(")?;
        let (mut columns, mut constraints) = (Vec::new(), Vec::new());
        loop {
            match self.table_constraint()? {
                Some(constraint) => constraints.push(constraint),
                None => columns.push(self.column_def()?),
            }
            if !self.take_symbol(",") {
                break;
            }
        }
        self.expect_symbol(")")?;
        self.only_keys_count(&constraints)?;
        let table = CreateTable { name, if_not_exists, columns, constraints };
        Ok(Statement::CreateTable(Box::new(table)))
    }

    /// Only the key of a table counts by itself here. It can also be made the key
    /// after all columns: `id SERIAL, PRIMARY KEY (id)`.
    fn only_keys_count(&mut self, constraints: &[TableConstraint]) -> Result<()> {
        for column in std::mem::take(&mut self.counting) {
            let is_key = |c: &TableConstraint| matches!(c, TableConstraint::PrimaryKey(names) if names[..] == [column.clone()]);
            if !constraints.iter().any(is_key) {
                let error = err!(Unsupported, "only an INTEGER PRIMARY KEY counts up by itself");
                return Err(error.at(column.span));
            }
        }
        Ok(())
    }

    fn table_constraint(&mut self) -> Result<Option<TableConstraint>> {
        let named = self.take_word("constraint");
        if named {
            self.name("a constraint name")?;
        }
        Ok(Some(if self.take_words(&["primary", "key"]) {
            TableConstraint::PrimaryKey(self.names()?)
        } else if self.take_word("unique") {
            TableConstraint::Unique(self.names()?)
        } else if self.take_word("check") {
            TableConstraint::Check(self.parenthesised()?)
        } else if self.take_words(&["foreign", "key"]) {
            TableConstraint::ForeignKey { columns: self.names()?, references: self.references()? }
        } else if named {
            return Err(self.unexpected("PRIMARY KEY, UNIQUE, CHECK or FOREIGN KEY"));
        } else {
            return Ok(None);
        }))
    }

    fn parenthesised(&mut self) -> Result<Expr> {
        self.expect_symbol("(")?;
        let expr = self.expr()?;
        self.expect_symbol(")")?;
        Ok(expr)
    }

    fn references(&mut self) -> Result<References> {
        self.expect_word("references")?;
        let table = self.table_name()?;
        let columns = self.optional_names()?;
        let mut on_delete = OnDelete::Restrict;
        if self.take_words(&["on", "delete"]) {
            on_delete = if self.take_word("cascade") {
                OnDelete::Cascade
            } else if self.take_words(&["set", "null"]) {
                OnDelete::SetNull
            } else if self.take_word("restrict") || self.take_words(&["no", "action"]) {
                OnDelete::Restrict
            } else {
                return Err(self.unexpected("CASCADE, SET NULL or RESTRICT"));
            };
        }
        Ok(References { table, columns, on_delete })
    }

    fn column_def(&mut self) -> Result<ColumnDef> {
        let name = self.name("a column name")?;
        // SERIAL is a number that counts up by itself.
        let mut counts = ["serial", "bigserial", "smallserial"].iter().any(|w| self.is_word(w));
        let ty = if counts {
            self.advance();
            Type::Integer
        } else {
            self.type_name()?
        };
        let mut column = ColumnDef {
            name,
            ty,
            size: self.size(ty)?,
            primary_key: false,
            not_null: false,
            unique: false,
            default: None,
            generated: None,
            check: None,
            references: None,
        };
        if let Some(limit) = self.length_limit(column.ty)? {
            // VARCHAR(20) is a text with a rule about its length.
            let at = |kind| Expr { kind, span: column.name.span };
            let name = ExprKind::Column { table: None, name: column.name.clone() };
            let length = Call::new(Ident::new("length"), vec![at(name)]);
            let length = ExprKind::Call(Box::new(length));
            let (left, right) = (at(length), at(ExprKind::Literal(Value::Integer(limit))));
            column.check = Some(both(BinaryOp::LessEq, left, right));
        }
        loop {
            if self.take_words(&["primary", "key"]) {
                column.primary_key = true;
            } else if self.take_words(&["not", "null"]) {
                column.not_null = true;
            } else if self.take_word("unique") {
                column.unique = true;
            } else if self.take_word("default") {
                column.default = Some(self.primary()?);
            } else if self.take_word("check") {
                let check = self.parenthesised()?;
                column.check = Some(match column.check {
                    Some(other) => both(BinaryOp::And, other, check),
                    None => check,
                });
            } else if self.is_word("references") {
                column.references = Some(self.references()?);
            } else if self.take_word("generated") {
                let always = self.take_word("always");
                if !always {
                    self.expect_word("by")?;
                    self.expect_word("default")?;
                }
                self.expect_word("as")?;
                if always && self.is_symbol("(") {
                    column.generated = Some(self.parenthesised()?);
                    if self.is_word("virtual") {
                        let word = self.peek().clone();
                        let error = err!(Unsupported, "a generated column is STORED");
                        return Err(error.at(word.span));
                    }
                    self.take_word("stored");
                    continue;
                }
                self.expect_word("identity")?;
                counts = true;
            } else if !self.take_word("null") {
                break;
            }
        }
        if counts && !(column.primary_key && column.ty == Type::Integer) {
            self.counting.push(column.name.clone());
            if column.ty != Type::Integer {
                self.only_keys_count(&[])?;
            }
        }
        Ok(column)
    }

    fn count(&mut self, what: &str) -> Result<i64> {
        let count = self.peek().text.parse().map_err(|_| self.unexpected(what))?;
        self.advance();
        Ok(count)
    }

    /// The digits and decimal places after `NUMERIC`, if there are any.
    fn size(&mut self, ty: Type) -> Result<Option<(i64, i64)>> {
        let start = self.peek().span;
        if ty != Type::Decimal || !self.take_symbol("(") {
            return Ok(None);
        }
        let digits = self.count("the number of digits")?;
        let scale =
            if self.take_symbol(",") { self.count("the number of decimal places")? } else { 0 };
        self.expect_symbol(")")?;
        let most = i64::from(MAX_DIGITS);
        if !(1..=most).contains(&digits) || scale > digits {
            let error = err!(Syntax, "NUMERIC takes up to {most} digits, then the decimal places");
            return Err(error.at(start.to(self.last)));
        }
        Ok(Some((digits, scale)))
    }

    /// What a cast to the type that follows makes of an expression.
    fn cast(&mut self, expr: Expr) -> Result<ExprKind> {
        self.skip_schema();
        for (name, function) in
            [("regclass", "regclass"), ("regnamespace", "regnamespace"), ("regtype", "format_type")]
        {
            if self.take_word(name) {
                let call = Call::new(Ident::new(function), vec![expr]);
                return Ok(ExprKind::Call(Box::new(call)));
            }
        }
        let ty = self.data_type()?;
        let span = expr.span;
        let kind = ExprKind::Cast { expr: Box::new(expr), ty };
        let Some((digits, scale)) = self.size(ty)? else { return Ok(kind) };
        let limits = [digits, scale].map(|n| ExprKind::Literal(Value::Integer(n)));
        let args = std::iter::once(kind).chain(limits).map(|kind| Expr { kind, span });
        Ok(ExprKind::Call(Box::new(Call::new(Ident::new("numeric"), args.collect()))))
    }

    /// The type of a cast.
    fn data_type(&mut self) -> Result<Type> {
        let ty = self.type_name()?;
        if ty == Type::Text && self.is_symbol("(") {
            return Err(err!(Unsupported, "a conversion does not shorten texts")
                .at(self.peek().span)
                .hint("use substr(text, 1, 20)"));
        }
        Ok(ty)
    }

    /// The number of characters after `VARCHAR`, if there is one.
    fn length_limit(&mut self, ty: Type) -> Result<Option<i64>> {
        if ty != Type::Text || !self.take_symbol("(") {
            return Ok(None);
        }
        let limit = self.count("a length")?;
        self.expect_symbol(")")?;
        Ok(Some(limit))
    }

    fn type_name(&mut self) -> Result<Type> {
        let ty = self.item_type()?;
        if !self.take_symbol("[") {
            return Ok(ty);
        }
        self.expect_symbol("]")?;
        if self.is_symbol("[") {
            let error = err!(Unsupported, "an array cannot hold arrays");
            return Err(error.at(self.peek().span));
        }
        Ok(ty.array().expect("it is not one itself"))
    }

    fn item_type(&mut self) -> Result<Type> {
        let token = self.peek().clone();
        if token.kind != TokenKind::Word {
            return Err(self.unexpected("a type"));
        }
        let ty = match token.text.to_lowercase().as_str() {
            "integer" | "int" | "bigint" | "smallint" | "int2" | "int4" | "int8" | "oid" => {
                Type::Integer
            }
            "real" | "float" | "double" | "float4" | "float8" => Type::Real,
            "text" | "varchar" | "char" | "string" | "name" => Type::Text,
            "boolean" | "bool" => Type::Boolean,
            "date" => Type::Date,
            "numeric" | "decimal" => Type::Decimal,
            "timestamp" | "datetime" => Type::Timestamp,
            "interval" => Type::Interval,
            "time" | "timestamptz" => {
                return Err(err!(Unsupported, "there is no type {}", token.text.to_uppercase())
                    .at(token.span)
                    .hint("use TIMESTAMP, which has no time zone, with times in UTC"));
            }
            _ => {
                return Err(self
                    .unexpected("a type")
                    .hint("the types are INTEGER, REAL, NUMERIC, TEXT, BOOLEAN, DATE, TIMESTAMP and INTERVAL"));
            }
        };
        self.advance();
        if token.text.eq_ignore_ascii_case("double") {
            self.take_word("precision");
        }
        if ty == Type::Timestamp && !self.take_words(&["without", "time", "zone"]) {
            let start = self.peek().span;
            if self.take_words(&["with", "time", "zone"]) {
                return Err(err!(Unsupported, "a TIMESTAMP has no time zone")
                    .at(start.to(self.last))
                    .hint("store times in UTC"));
            }
        }
        Ok(ty)
    }

    fn drop_object(&mut self) -> Result<Statement> {
        self.expect_word("drop")?;
        let kind = if self.take_word("table") {
            ObjectKind::Table
        } else if self.take_word("index") {
            ObjectKind::Index
        } else if self.take_word("view") {
            ObjectKind::View
        } else if self.take_word("trigger") {
            ObjectKind::Trigger
        } else {
            return Err(self.unexpected("TABLE, INDEX, VIEW or TRIGGER"));
        };
        let if_exists = self.take_words(&["if", "exists"]);
        let name = self.name("a name")?;
        if kind == ObjectKind::Trigger && self.take_word("on") {
            // PostgreSQL wants to know the table, although names are unique
            // here.
            self.table_name()?;
        }
        Ok(Statement::Drop { kind, name, if_exists })
    }

    fn alter(&mut self) -> Result<Statement> {
        self.expect_word("alter")?;
        self.expect_word("table")?;
        let table = self.table_name()?;
        let change = if self.take_word("add") {
            match self.table_constraint()? {
                Some(constraint) => TableChange::AddConstraint(constraint),
                None => {
                    self.take_word("column");
                    let column = self.column_def()?;
                    self.only_keys_count(&[])?;
                    TableChange::AddColumn(Box::new(column))
                }
            }
        } else if self.take_word("alter") {
            self.take_word("column");
            let column = self.name("a column name")?;
            let set = self.take_word("set");
            if !set {
                self.expect_word("drop")?;
            }
            if self.take_word("default") {
                let default = if set { Some(self.expr()?) } else { None };
                TableChange::SetDefault { column, default }
            } else if self.take_words(&["not", "null"]) {
                TableChange::SetNotNull { column, not_null: set }
            } else {
                return Err(self.unexpected("NOT NULL or DEFAULT"));
            }
        } else if self.take_words(&["rename", "to"]) {
            TableChange::RenameTo(self.table_name()?)
        } else if self.take_word("rename") {
            self.take_word("column");
            let from = self.name("a column name")?;
            self.expect_word("to")?;
            TableChange::RenameColumn { from, to: self.name("a column name")? }
        } else if self.take_word("drop") {
            self.take_word("column");
            TableChange::DropColumn(self.name("a column name")?)
        } else {
            return Err(self.unexpected("ADD, ALTER, RENAME or DROP"));
        };
        Ok(Statement::AlterTable { table, change })
    }

    // Queries.

    fn query(&mut self) -> Result<Query> {
        self.nested(|p| {
            let (mut with, mut recursive) = (Vec::new(), false);
            if p.take_word("with") {
                recursive = p.take_word("recursive");
                with = p.commas(|p| {
                    let name = p.name("a name for this query")?;
                    let columns = p.optional_names()?;
                    p.expect_word("as")?;
                    p.expect_symbol("(")?;
                    let query = p.query()?;
                    p.expect_symbol(")")?;
                    Ok(Cte { name, columns, query })
                })?;
            }
            let body = p.set_expr(1)?;
            let order_by = p.order_by()?;
            let (mut limit, mut offset) = (None, None);
            loop {
                if limit.is_none() && p.take_word("limit") {
                    limit = Some(p.expr()?);
                } else if offset.is_none() && p.take_word("offset") {
                    offset = Some(p.expr()?);
                    let _ = p.take_word("rows") || p.take_word("row");
                } else if limit.is_none() && p.take_word("fetch") {
                    // The standard's way to write LIMIT.
                    if !p.take_word("first") {
                        p.expect_word("next")?;
                    }
                    let one = Expr { kind: ExprKind::Literal(Value::Integer(1)), span: p.last };
                    let single = p.is_word("row") || p.is_word("rows");
                    limit = Some(if single { one } else { p.primary()? });
                    if !p.take_word("rows") {
                        p.expect_word("row")?;
                    }
                    p.expect_word("only")?;
                } else {
                    return Ok(Query { with, recursive, body, order_by, limit, offset });
                }
            }
        })
    }

    fn order_by(&mut self) -> Result<Vec<OrderItem>> {
        if !self.take_words(&["order", "by"]) {
            return Ok(Vec::new());
        }
        self.commas(|p| {
            let expr = p.expr()?;
            let descending = p.take_word("desc");
            if !descending {
                p.take_word("asc");
            }
            let nulls_first = if p.take_words(&["nulls", "first"]) {
                Some(true)
            } else if p.take_words(&["nulls", "last"]) {
                Some(false)
            } else {
                None
            };
            Ok(OrderItem { expr, descending, nulls_first })
        })
    }

    /// `INTERSECT` binds tighter than `UNION` and `EXCEPT`.
    fn set_expr(&mut self, least: u8) -> Result<SetExpr> {
        let mut left = if self.take_symbol("(") {
            let query = self.query()?;
            self.expect_symbol(")")?;
            SetExpr::Nested(Box::new(query))
        } else if self.take_word("values") {
            SetExpr::Values(self.commas(|p| {
                p.expect_symbol("(")?;
                let row = p.commas(Self::expr)?;
                p.expect_symbol(")")?;
                Ok(row)
            })?)
        } else {
            SetExpr::Select(Box::new(self.select()?))
        };
        let mut chain = 0;
        loop {
            let (op, binding) = if self.is_word("union") {
                (SetOp::Union, 1)
            } else if self.is_word("except") {
                (SetOp::Except, 1)
            } else if self.is_word("intersect") {
                (SetOp::Intersect, 2)
            } else {
                return Ok(left);
            };
            if binding < least {
                return Ok(left);
            }
            self.advance();
            chain += 1;
            if chain > MAX_DEPTH {
                return Err(err!(Syntax, "too many queries are combined").at(self.last));
            }
            let all = self.take_word("all");
            if !all {
                self.take_word("distinct");
            }
            let right = Box::new(self.set_expr(binding + 1)?);
            left = SetExpr::Operation { op, all, left: Box::new(left), right };
        }
    }

    fn select(&mut self) -> Result<Select> {
        self.expect_word("select")?;
        let (mut distinct, mut distinct_on) = (self.take_word("distinct"), Vec::new());
        if distinct && self.take_word("on") {
            distinct = false;
            self.expect_symbol("(")?;
            distinct_on = self.commas(Self::expr)?;
            self.expect_symbol(")")?;
        } else if !distinct {
            self.take_word("all");
        }
        let items = self.commas(Self::select_item)?;
        let from = if self.take_word("from") { Some(self.from()?) } else { None };
        let filter = self.filter()?;
        let group_by = if self.take_words(&["group", "by"]) {
            self.commas(Self::grouping)?
        } else {
            Vec::new()
        };
        let having = if self.take_word("having") { Some(self.expr()?) } else { None };
        let windows = if self.take_word("window") {
            self.commas(|p| {
                let name = p.name("a name for this window")?;
                p.expect_word("as")?;
                Ok((name, p.window()?))
            })?
        } else {
            Vec::new()
        };
        Ok(Select { distinct, distinct_on, items, from, filter, group_by, having, windows })
    }

    fn grouping(&mut self) -> Result<Grouping> {
        let is_call = |p: &Self, word| p.is_word(word) && p.symbol_at(1, "(");
        let make = if is_call(self, "rollup") {
            Grouping::Rollup
        } else if is_call(self, "cube") {
            Grouping::Cube
        } else if self.take_words(&["grouping", "sets"]) {
            let sets = self.key_lists()?;
            return Ok(Grouping::Sets(sets));
        } else if self.is_symbol("(") && self.symbol_at(1, ")") {
            self.advance();
            self.advance();
            return Ok(Grouping::Sets(vec![Vec::new()]));
        } else {
            return self.expr().map(Grouping::By);
        };
        self.advance();
        self.key_lists().map(make)
    }

    /// `(a, (b, c), ())`
    fn key_lists(&mut self) -> Result<Vec<Vec<Expr>>> {
        self.expect_symbol("(")?;
        let lists = self.commas(|p| {
            let start = p.at;
            if p.take_symbol("(") {
                if p.take_symbol(")") {
                    return Ok(Vec::new());
                }
                let list = p.commas(Self::expr)?;
                p.expect_symbol(")")?;
                if list.len() > 1 || p.is_symbol(",") || p.is_symbol(")") {
                    return Ok(list);
                }
                // It was the beginning of an expression, such as (a + b) * 2.
                p.at = start;
            }
            Ok(vec![p.expr()?])
        })?;
        self.expect_symbol(")")?;
        Ok(lists)
    }

    fn select_item(&mut self) -> Result<SelectItem> {
        if self.take_symbol("*") {
            return Ok(SelectItem::Wildcard(self.last));
        }
        let is_dot = |t: &Token, s| matches!(t.kind, TokenKind::Symbol(found) if found == s);
        if self.is_name() && is_dot(self.peek_at(1), ".") && is_dot(self.peek_at(2), "*") {
            let table = self.table_name()?;
            self.advance();
            self.advance();
            return Ok(SelectItem::TableWildcard(table));
        }
        let expr = self.expr()?;
        Ok(SelectItem::Expr { expr, alias: self.alias()? })
    }

    fn alias(&mut self) -> Result<Option<Ident>> {
        if self.take_word("as") || self.is_name() {
            self.name("a name").map(Some)
        } else {
            Ok(None)
        }
    }

    fn from(&mut self) -> Result<TableRef> {
        let mut left = self.joins()?;
        while self.take_symbol(",") {
            let right = Box::new(self.joins()?);
            let on = JoinOn::Nothing;
            left = TableRef::Join { kind: JoinKind::Inner, left: Box::new(left), right, on };
        }
        Ok(left)
    }

    fn joins(&mut self) -> Result<TableRef> {
        let mut left = self.table_ref()?;
        let mut chain = 0;
        loop {
            let natural = self.take_word("natural");
            let (kind, cross) = if !natural && self.take_words(&["cross", "join"]) {
                (JoinKind::Inner, true)
            } else if self.take_word("join") || self.take_words(&["inner", "join"]) {
                (JoinKind::Inner, false)
            } else {
                let kind = [
                    ("left", JoinKind::Left),
                    ("right", JoinKind::Right),
                    ("full", JoinKind::Full),
                ];
                let Some((_, kind)) = kind.into_iter().find(|(word, _)| self.is_word(word)) else {
                    return if natural { Err(self.unexpected("JOIN")) } else { Ok(left) };
                };
                self.advance();
                self.take_word("outer");
                self.expect_word("join")?;
                (kind, false)
            };
            chain += 1;
            if chain > MAX_DEPTH {
                return Err(err!(Syntax, "too many tables are joined").at(self.last));
            }
            let right = Box::new(self.table_ref()?);
            let on = if cross {
                JoinOn::Nothing
            } else if natural {
                JoinOn::Natural
            } else if self.take_word("using") {
                JoinOn::Using(self.names()?)
            } else if self.take_word("on") {
                JoinOn::Expr(self.expr()?)
            } else {
                let error = self.unexpected("ON or USING");
                return Err(error.hint("use CROSS JOIN to pair every row with every other"));
            };
            left = TableRef::Join { kind, left: Box::new(left), right, on };
        }
    }

    fn table_ref(&mut self) -> Result<TableRef> {
        // A function sees the tables before it anyway.
        let lateral = self.take_word("lateral");
        if self.is_symbol("(") {
            // Either a query or joins in parentheses.
            let mut ahead = 1;
            while matches!(self.peek_at(ahead).kind, TokenKind::Symbol("(")) {
                ahead += 1;
            }
            let query = QUERY.iter().any(|w| self.word_at(ahead, w));
            self.advance();
            if !query && lateral {
                return Err(self.unexpected("a query"));
            }
            if !query {
                let inner = self.nested(Self::from)?;
                self.expect_symbol(")")?;
                return Ok(inner);
            }
            let query = Box::new(self.query()?);
            self.expect_symbol(")")?;
            self.take_word("as");
            let alias = self.name("a name for this subquery")?;
            return Ok(TableRef::Derived {
                query,
                lateral,
                alias,
                columns: self.optional_names()?,
            });
        }
        let name = self.table_name()?;
        if self.take_symbol("(") {
            let args = if self.is_symbol(")") { Vec::new() } else { self.commas(Self::expr)? };
            self.expect_symbol(")")?;
            let counted = self.take_words(&["with", "ordinality"]);
            let alias = self.alias()?;
            let columns = if alias.is_some() { self.optional_names()? } else { Vec::new() };
            return Ok(TableRef::Function { name, args, counted, alias, columns });
        }
        if lateral {
            return Err(self.unexpected("a query or a function after LATERAL"));
        }
        Ok(TableRef::Table { name, alias: self.alias()? })
    }

    // Expressions.

    fn expr(&mut self) -> Result<Expr> {
        self.binding(0)
    }

    /// Reads an expression whose operators all bind at least as tightly as
    /// `least`.
    fn binding(&mut self, least: u8) -> Result<Expr> {
        self.nested(|p| p.climb(least))
    }

    fn climb(&mut self, least: u8) -> Result<Expr> {
        let mut left = self.prefix()?;
        let mut chain = 0;
        while let Some(precedence) = self.infix_precedence() {
            if precedence < least {
                break;
            }
            chain += 1;
            if chain > MAX_CHAIN {
                return Err(err!(Syntax, "this expression is too long").at(self.peek().span));
            }
            let start = left.span;
            let kind = self.infix(left, precedence)?;
            left = Expr { kind, span: start.to(self.last) };
        }
        Ok(left)
    }

    fn prefix(&mut self) -> Result<Expr> {
        if matches!(self.peek().kind, TokenKind::Integer | TokenKind::Real | TokenKind::Text) {
            return self.primary();
        }
        let start = self.peek().span;
        let kind = if self.take_word("not") {
            ExprKind::Unary { op: UnaryOp::Not, expr: Box::new(self.binding(NOT)?) }
        } else if self.take_symbol("-") {
            // The smallest integer has no positive counterpart, so a literal
            // must be read together with its sign.
            let token = self.peek().clone();
            match token.kind {
                TokenKind::Integer | TokenKind::Real if !self.symbol_at(1, "::") => {
                    self.advance();
                    ExprKind::Literal(number(&token, "-")?)
                }
                _ => {
                    let expr = Box::new(self.binding(NEGATE)?);
                    ExprKind::Unary { op: UnaryOp::Negate, expr }
                }
            }
        } else if self.take_symbol("+") {
            return self.binding(NEGATE);
        } else {
            return self.primary();
        };
        Ok(Expr { kind, span: start.to(self.last) })
    }

    fn infix_operator(&self) -> Option<BinaryOp> {
        Some(match &self.peek().kind {
            TokenKind::Symbol(symbol) => match *symbol {
                "=" => BinaryOp::Eq,
                "<>" | "!=" => BinaryOp::NotEq,
                "<" => BinaryOp::Less,
                "<=" => BinaryOp::LessEq,
                ">" => BinaryOp::Greater,
                ">=" => BinaryOp::GreaterEq,
                "||" => BinaryOp::Concat,
                "+" => BinaryOp::Add,
                "-" => BinaryOp::Subtract,
                "*" => BinaryOp::Multiply,
                "/" => BinaryOp::Divide,
                "%" => BinaryOp::Modulo,
                _ => return None,
            },
            _ if self.is_word("and") => BinaryOp::And,
            _ if self.is_word("or") => BinaryOp::Or,
            _ => return None,
        })
    }

    fn infix_precedence(&self) -> Option<u8> {
        if let Some(op) = self.infix_operator() {
            return Some(op.precedence());
        }
        if self.is_symbol("^") {
            return Some(POWER);
        }
        let of_arrays = ARRAYS.iter().any(|(symbol, _)| self.is_symbol(symbol));
        if of_arrays || MATCHES.iter().any(|(symbol, ..)| self.is_symbol(symbol)) {
            return Some(COMPARISON);
        }
        const WORDS: [&str; 5] = ["is", "in", "like", "ilike", "between"];
        let after_not = usize::from(self.is_word("not"));
        let found = WORDS.iter().any(|word| self.word_at(after_not, word));
        found.then_some(COMPARISON)
    }

    fn infix(&mut self, left: Expr, precedence: u8) -> Result<ExprKind> {
        let left = Box::new(left);
        if let Some(op) = self.infix_operator() {
            self.advance();
            let all = self.is_word("all");
            let quantified = all || self.is_word("any") || self.is_word("some");
            let starts = |word| self.word_at(2, word);
            if quantified && self.symbol_at(1, "(") && QUERY.into_iter().any(starts) {
                if !op.is_comparison() {
                    return Err(self.unexpected("a comparison before ANY or ALL"));
                }
                self.advance();
                self.advance();
                let query = Box::new(self.query()?);
                self.expect_symbol(")")?;
                return Ok(match (op, all) {
                    (BinaryOp::Eq, false) => {
                        ExprKind::InQuery { expr: left, query, negated: false }
                    }
                    (BinaryOp::NotEq, true) => {
                        ExprKind::InQuery { expr: left, query, negated: true }
                    }
                    _ => ExprKind::Quantified { op, all, expr: left, query },
                });
            }
            if quantified && self.symbol_at(1, "(") {
                if !op.is_comparison() {
                    return Err(self.unexpected("a comparison before ANY or ALL"));
                }
                self.advance();
                self.advance();
                let array = Box::new(self.expr()?);
                self.expect_symbol(")")?;
                return Ok(ExprKind::InArray { op, all, expr: left, array });
            }
            let right = Box::new(self.binding(precedence + 1)?);
            return Ok(ExprKind::Binary { op, left, right });
        }
        if let Some((_, matches, ignore_case)) = MATCHES.iter().find(|m| self.take_symbol(m.0)) {
            let mut args = vec![*left, self.binding(COMPARISON + 1)?];
            if *ignore_case {
                let kind = ExprKind::Literal(Value::text("i"));
                args.push(Expr { kind, span: self.last });
            }
            let call = ExprKind::Call(Box::new(Call::new(Ident::new("regexp_like"), args)));
            if *matches {
                return Ok(call);
            }
            let expr = Box::new(Expr { kind: call, span: self.last });
            return Ok(ExprKind::Unary { op: UnaryOp::Not, expr });
        }
        if let Some((symbol, function)) = ARRAYS.iter().find(|a| self.take_symbol(a.0)) {
            let mut args = vec![*left, self.binding(COMPARISON + 1)?];
            if *symbol == "<@" {
                args.reverse();
            }
            return Ok(ExprKind::Call(Box::new(Call::new(Ident::new(*function), args))));
        }
        if self.take_symbol("^") {
            let right = self.binding(precedence + 1)?;
            let call = Call::new(Ident::new("power"), vec![*left, right]);
            return Ok(ExprKind::Call(Box::new(call)));
        }
        if self.take_word("is") {
            let negated = self.take_word("not");
            if self.take_words(&["distinct", "from"]) {
                let op = if negated { BinaryOp::IsNotDistinct } else { BinaryOp::IsDistinct };
                let right = Box::new(self.binding(COMPARISON + 1)?);
                return Ok(ExprKind::Binary { op, left, right });
            }
            for truth in [true, false] {
                if self.take_word(if truth { "true" } else { "false" }) {
                    let op = if negated { BinaryOp::IsDistinct } else { BinaryOp::IsNotDistinct };
                    let kind = ExprKind::Literal(Value::Boolean(truth));
                    let right = Box::new(Expr { kind, span: self.last });
                    return Ok(ExprKind::Binary { op, left, right });
                }
            }
            if !self.take_word("null") {
                return Err(self.unexpected("NULL, TRUE, FALSE or DISTINCT FROM"));
            }
            return Ok(ExprKind::IsNull { expr: left, negated });
        }
        let negated = self.take_word("not");
        if self.is_word("like") || self.is_word("ilike") {
            let ignore_case = self.is_word("ilike");
            self.advance();
            let mut pattern = Box::new(self.binding(COMPARISON + 1)?);
            if self.take_word("escape") {
                let escape = self.binding(COMPARISON + 1)?;
                let span = pattern.span;
                let call = Call::new(Ident::new("like_escape"), vec![*pattern, escape]);
                pattern = Box::new(Expr { kind: ExprKind::Call(Box::new(call)), span });
            }
            return Ok(ExprKind::Like { expr: left, pattern, negated, ignore_case });
        }
        if self.take_word("between") {
            let low = Box::new(self.binding(COMPARISON + 1)?);
            self.expect_word("and")?;
            let high = Box::new(self.binding(COMPARISON + 1)?);
            return Ok(ExprKind::Between { expr: left, low, high, negated });
        }
        self.expect_word("in")?;
        self.expect_symbol("(")?;
        let kind = if self.at_query() {
            let query = Box::new(self.query()?);
            ExprKind::InQuery { expr: left, query, negated }
        } else {
            // Nothing is in an empty list, which programs like to write.
            let empty = self.is_symbol(")");
            let list = if empty { Vec::new() } else { self.commas(Self::expr)? };
            ExprKind::InList { expr: left, list, negated }
        };
        self.expect_symbol(")")?;
        Ok(kind)
    }

    /// `INTERVAL '3 days'`, or the standard's `INTERVAL '3' DAY`.
    fn interval(&mut self) -> Result<ExprKind> {
        self.advance();
        let token = self.advance();
        let mut text = token.text.to_string();
        const UNITS: [&str; 6] = ["year", "month", "day", "hour", "minute", "second"];
        if text.trim().parse::<f64>().is_ok()
            && let Some(unit) = UNITS.iter().find(|unit| self.is_word(unit))
        {
            self.advance();
            text = format!("{text} {unit}");
        }
        let interval = Interval::parse(&text).ok_or_else(|| {
            err!(Syntax, "'{text}' is not an interval")
                .at(token.span)
                .hint("intervals are written as '2 days 3 hours'")
        })?;
        Ok(ExprKind::Literal(Value::Interval(interval)))
    }

    fn at_query(&self) -> bool {
        QUERY.iter().any(|word| self.is_word(word))
    }

    fn primary(&mut self) -> Result<Expr> {
        let start = self.peek().span;
        let kind = self.primary_kind()?;
        let mut expr = Expr { kind, span: start.to(self.last) };
        loop {
            if self.take_symbol("::") {
                let kind = self.cast(expr)?;
                expr = Expr { kind, span: start.to(self.last) };
            } else if self.take_symbol("[") {
                let mut args = vec![expr, self.expr()?];
                let name = if self.take_symbol(":") {
                    args.push(self.expr()?);
                    "array_slice"
                } else {
                    "array_get"
                };
                self.expect_symbol("]")?;
                let kind = ExprKind::Call(Box::new(Call::new(Ident::new(name), args)));
                expr = Expr { kind, span: start.to(self.last) };
            } else if self.is_word("collate") && self.peek_at(1).kind != TokenKind::End {
                self.advance();
                self.skip_schema();
                // Texts have one order, that of their bytes, as with "C".
                let plain = ["c", "posix", "default", "ucs_basic"];
                let name = self.advance();
                if !plain.contains(&&*name.text.to_lowercase()) {
                    return Err(err!(Unsupported, "there is no order {}", name.text).at(name.span));
                }
            } else {
                break;
            }
        }
        Ok(expr)
    }

    fn primary_kind(&mut self) -> Result<ExprKind> {
        let token = self.peek().clone();
        match token.kind {
            TokenKind::Integer | TokenKind::Real => {
                self.advance();
                return Ok(ExprKind::Literal(number(&token, "")?));
            }
            TokenKind::Text => {
                self.advance();
                return Ok(ExprKind::Literal(Value::text(&*token.text)));
            }
            TokenKind::Param => {
                self.advance();
                let index: Option<usize> =
                    token.text.parse().ok().filter(|n| (1..1000).contains(n));
                let index = index
                    .ok_or_else(|| err!(Syntax, "parameters are $1 to $999").at(token.span))?;
                return Ok(ExprKind::Param(index - 1));
            }
            TokenKind::Symbol("(") => {
                self.advance();
                let kind = if self.at_query() {
                    ExprKind::Subquery(Box::new(self.query()?))
                } else {
                    let first = self.expr()?;
                    if self.take_symbol(",") {
                        let mut values = vec![first];
                        values.extend(self.commas(Self::expr)?);
                        ExprKind::Row(values)
                    } else {
                        first.kind
                    }
                };
                self.expect_symbol(")")?;
                return Ok(kind);
            }
            TokenKind::Word | TokenKind::Quoted => {}
            _ => return Err(self.unexpected("an expression")),
        }
        if self.take_word("null") {
            return Ok(ExprKind::Literal(Value::Null));
        }
        if self.take_word("true") {
            return Ok(ExprKind::Literal(Value::Boolean(true)));
        }
        if self.take_word("false") {
            return Ok(ExprKind::Literal(Value::Boolean(false)));
        }
        if self.is_word("date") && self.peek_at(1).kind == TokenKind::Text {
            self.advance();
            let text = self.advance();
            let day = date::parse(&text.text).ok_or_else(|| {
                err!(Syntax, "'{}' is not a date", text.text)
                    .at(text.span)
                    .hint("dates are written as DATE '2024-02-29'")
            })?;
            return Ok(ExprKind::Literal(Value::Date(day)));
        }
        if self.is_word("timestamp") && self.peek_at(1).kind == TokenKind::Text {
            self.advance();
            let text = self.advance();
            let time = time::parse(&text.text).ok_or_else(|| {
                err!(Syntax, "'{}' is not a time", text.text)
                    .at(text.span)
                    .hint("times are written as '2024-02-29 18:30:00'")
            })?;
            return Ok(ExprKind::Literal(Value::Timestamp(time)));
        }
        if self.is_word("interval") && self.peek_at(1).kind == TokenKind::Text {
            return self.interval();
        }
        if self.is_word("numeric") && self.peek_at(1).kind == TokenKind::Text {
            self.advance();
            let text = self.advance();
            let number = Decimal::parse(&text.text)
                .ok_or_else(|| err!(Syntax, "'{}' is not a number", text.text).at(text.span))?;
            return Ok(ExprKind::Literal(Value::Decimal(number)));
        }
        if self.take_word("default") {
            return Ok(ExprKind::Default);
        }
        if self.take_word("exists") {
            self.expect_symbol("(")?;
            let query = Box::new(self.query()?);
            self.expect_symbol(")")?;
            return Ok(ExprKind::Exists(query));
        }
        if self.take_word("case") {
            return self.case();
        }
        if self.is_word("array") && self.symbol_at(1, "[") {
            self.advance();
            self.advance();
            if self.take_symbol("]") {
                // It takes the type of whatever it meets.
                return Ok(ExprKind::Literal(Value::text("{}")));
            }
            let items = self.commas(Self::expr)?;
            self.expect_symbol("]")?;
            let name = Ident { name: "array".into(), span: token.span };
            return Ok(ExprKind::Call(Box::new(Call::new(name, items))));
        }
        if self.is_word("array")
            && self.symbol_at(1, "(")
            && QUERY.into_iter().any(|word| self.word_at(2, word))
        {
            return self.array_of_query();
        }
        if self.take_word("cast") {
            self.expect_symbol("(")?;
            let expr = self.expr()?;
            self.expect_word("as")?;
            let kind = self.cast(expr)?;
            self.expect_symbol(")")?;
            return Ok(kind);
        }
        let schema = self.peek().text.to_lowercase();
        if schema == "pg_catalog"
            || schema == "public" && !self.symbol_at(3, "(") && self.symbol_at(3, ".")
        {
            self.skip_schema();
        }
        // These two are functions as well as words of a join.
        let name = if self.symbol_at(1, "(") && (self.is_word("left") || self.is_word("right")) {
            let word = self.advance();
            Ident { name: word.text.to_lowercase(), span: word.span }
        } else {
            self.name("an expression")?
        };
        if self.is_symbol("(") {
            return self.call(name);
        }
        if ["current_timestamp", "localtimestamp", "current_date"].contains(&&*name.name) {
            let span = name.span;
            let now =
                ExprKind::Call(Box::new(Call::new(Ident { name: "now".into(), span }, vec![])));
            let is_date = name.name == "current_date";
            let expr = |kind| Box::new(Expr { kind, span });
            return Ok(match is_date {
                true => ExprKind::Cast { expr: expr(now), ty: Type::Date },
                false => now,
            });
        }
        if self.take_symbol(".") {
            let column = self.name("a column name")?;
            return Ok(ExprKind::Column { table: Some(name), name: column });
        }
        Ok(ExprKind::Column { table: None, name })
    }

    /// `ARRAY(SELECT x …)`, which is `(SELECT coalesce(array_agg(x), '{}') …)`.
    fn array_of_query(&mut self) -> Result<ExprKind> {
        let span = self.advance().span;
        self.advance();
        let query = self.query()?;
        self.expect_symbol(")")?;
        let ident = |name: &str| Ident { name: name.into(), span };
        let call = |name: &str, args| ExprKind::Call(Box::new(Call::new(ident(name), args)));
        let expr = |kind| Expr { kind, span };
        let item = expr(ExprKind::Column { table: None, name: ident("item") });
        let empty = expr(ExprKind::Literal(Value::text("{}")));
        let all = expr(call("array_agg", vec![item]));
        let from = TableRef::Derived {
            query: Box::new(query),
            lateral: false,
            alias: ident("items"),
            columns: vec![ident("item")],
        };
        let select = Select {
            items: vec![SelectItem::Expr {
                expr: expr(call("coalesce", vec![all, empty])),
                alias: Some(ident("array")),
            }],
            from: Some(from),
            distinct: false,
            distinct_on: Vec::new(),
            filter: None,
            group_by: Vec::new(),
            having: None,
            windows: Vec::new(),
        };
        Ok(ExprKind::Subquery(Box::new(Query {
            with: Vec::new(),
            recursive: false,
            body: SetExpr::Select(Box::new(select)),
            order_by: Vec::new(),
            limit: None,
            offset: None,
        })))
    }

    fn case(&mut self) -> Result<ExprKind> {
        let operand = if self.is_word("when") { None } else { Some(Box::new(self.expr()?)) };
        let mut branches = Vec::new();
        while self.take_word("when") {
            let when = self.expr()?;
            self.expect_word("then")?;
            branches.push((when, self.expr()?));
        }
        if branches.is_empty() {
            return Err(self.unexpected("WHEN"));
        }
        let otherwise = if self.take_word("else") { Some(Box::new(self.expr()?)) } else { None };
        self.expect_word("end")?;
        Ok(ExprKind::Case { operand, branches, otherwise })
    }

    fn call(&mut self, name: Ident) -> Result<ExprKind> {
        self.expect_symbol("(")?;
        let mut call = Call::new(name, Vec::new());
        if call.name.name == "position" {
            // POSITION(part IN text)
            let part = self.binding(COMPARISON + 1)?;
            self.expect_word("in")?;
            call.name.name = "strpos".into();
            call.args = vec![self.expr()?, part];
        } else if call.name.name == "trim" && self.trims()? {
            // TRIM(LEADING 'x' FROM text)
            let which = ["leading", "trailing"].into_iter().find(|w| self.is_word(w));
            if which.is_some() || self.is_word("both") {
                self.advance();
            }
            let what = if self.is_word("from") { None } else { Some(self.expr()?) };
            self.expect_word("from")?;
            call.name.name = match which {
                Some("leading") => "ltrim",
                Some(_) => "rtrim",
                None => "trim",
            }
            .into();
            call.args = [self.expr()?].into_iter().chain(what).collect();
        } else if call.name.name == "raise" && self.take_word("abort") {
            // RAISE(ABORT, message), as in SQLite.
            self.expect_symbol(",")?;
            call.args = vec![self.expr()?];
        } else if call.name.name == "extract" {
            // EXTRACT(YEAR FROM day) is the standard's way to write year(day).
            call.name = self.name("YEAR, MONTH or DAY")?;
            self.expect_word("from")?;
            call.args.push(self.expr()?);
        } else if self.take_symbol("*") {
            call.star = true;
        } else if !self.is_symbol(")") {
            call.distinct = self.take_word("distinct");
            // ALL is what everybody leaves out.
            let _ = !call.distinct && self.take_word("all");
            call.args = self.commas(Self::expr)?;
            if call.name.name == "substring" && call.args.len() == 1 && self.take_word("from") {
                call.args.push(self.expr()?);
                if self.take_word("for") {
                    call.args.push(self.expr()?);
                }
            }
            call.order_by = self.order_by()?;
        }
        self.expect_symbol(")")?;
        if call.order_by.is_empty() && self.take_word("within") {
            self.expect_word("group")?;
            self.expect_symbol("(")?;
            call.order_by = self.order_by()?;
            if call.order_by.is_empty() {
                self.expect_word("order")?;
            }
            call.within = true;
            self.expect_symbol(")")?;
        }
        if self.take_word("filter") {
            self.expect_symbol("(")?;
            self.expect_word("where")?;
            call.filter = Some(self.expr()?);
            self.expect_symbol(")")?;
        }
        if self.take_word("over") {
            call.over = Some(if self.is_name() {
                let base = Some(self.name("a window")?);
                WindowSpec { base, partition_by: Vec::new(), order_by: Vec::new(), frame: None }
            } else {
                self.window()?
            });
        }
        if call.name.name == "mod" && call.args.len() == 2 && call.over.is_none() {
            let right = Box::new(call.args.remove(1));
            let left = Box::new(call.args.remove(0));
            return Ok(ExprKind::Binary { op: BinaryOp::Modulo, left, right });
        }
        Ok(ExprKind::Call(Box::new(call)))
    }

    /// Whether the arguments of `trim` are in the form of the standard.
    fn trims(&self) -> Result<bool> {
        let words = ["leading", "trailing", "both"];
        Ok(words.iter().any(|w| self.is_word(w) && !self.symbol_at(1, ")"))
            || self.is_word("from")
            || self.word_at(1, "from"))
    }

    /// `(PARTITION BY … ORDER BY … ROWS …)`
    fn window(&mut self) -> Result<WindowSpec> {
        self.expect_symbol("(")?;
        let begins = ["partition", "rows", "range", "groups"].iter().any(|w| self.is_word(w));
        let base = if self.is_name() && !begins { Some(self.name("a window")?) } else { None };
        let partition_by = if self.take_words(&["partition", "by"]) {
            self.commas(Self::expr)?
        } else {
            Vec::new()
        };
        let order_by = self.order_by()?;
        let frame = self.frame()?;
        self.expect_symbol(")")?;
        Ok(WindowSpec { base, partition_by, order_by, frame })
    }

    fn frame(&mut self) -> Result<Option<Frame>> {
        let unit = if self.take_word("rows") {
            FrameUnit::Rows
        } else if self.take_word("range") {
            FrameUnit::Range
        } else if self.take_word("groups") {
            FrameUnit::Groups
        } else {
            return Ok(None);
        };
        let place = self.peek().span;
        let (start, end) = if self.take_word("between") {
            let start = self.frame_bound()?;
            self.expect_word("and")?;
            (start, self.frame_bound()?)
        } else {
            (self.frame_bound()?, FrameBound::CurrentRow)
        };
        let order = |bound: &FrameBound| match bound {
            FrameBound::UnboundedPreceding => 0,
            FrameBound::Preceding(_) => 1,
            FrameBound::CurrentRow => 2,
            FrameBound::Following(_) => 3,
            FrameBound::UnboundedFollowing => 4,
        };
        if order(&start) > order(&end) || order(&start) == 4 || order(&end) == 0 {
            return Err(err!(Syntax, "this frame ends before it starts").at(place));
        }
        let mut without = Exclude::Nothing;
        if self.take_word("exclude") {
            without = if self.take_words(&["current", "row"]) {
                Exclude::CurrentRow
            } else if self.take_word("group") {
                Exclude::Group
            } else if self.take_word("ties") {
                Exclude::Ties
            } else if self.take_words(&["no", "others"]) {
                Exclude::Nothing
            } else {
                return Err(self.unexpected("CURRENT ROW, GROUP, TIES or NO OTHERS"));
            };
        }
        Ok(Some(Frame { unit, start, end, without }))
    }

    fn frame_bound(&mut self) -> Result<FrameBound> {
        if self.take_words(&["current", "row"]) {
            return Ok(FrameBound::CurrentRow);
        }
        if self.take_words(&["unbounded", "preceding"]) {
            return Ok(FrameBound::UnboundedPreceding);
        }
        if self.take_words(&["unbounded", "following"]) {
            return Ok(FrameBound::UnboundedFollowing);
        }
        let distance = Box::new(self.expr()?);
        if self.take_word("preceding") {
            return Ok(FrameBound::Preceding(distance));
        }
        self.expect_word("following")?;
        Ok(FrameBound::Following(distance))
    }
}

fn both(op: BinaryOp, left: Expr, right: Expr) -> Expr {
    let span = left.span;
    Expr { kind: ExprKind::Binary { op, left: Box::new(left), right: Box::new(right) }, span }
}

fn number(token: &Token, sign: &str) -> Result<Value> {
    let text: Cow<str> = if sign.is_empty() {
        (&*token.text).into()
    } else {
        format!("{sign}{}", token.text).into()
    };
    // As in PostgreSQL, a number with a point is exact. One with an exponent is
    // a real here, and so is one that is too long.
    let whole = || text.parse().ok().map(Value::Integer);
    let exact = || Decimal::parse(&text).map(Value::Decimal);
    let real = || text.parse().ok().filter(|r: &f64| r.is_finite()).map(|r| Value::Real(r + 0.0));
    let value = if text.contains(['e', 'E']) { real() } else { whole().or_else(exact) };
    let value = value.or_else(|| real().filter(|_| token.kind != TokenKind::Integer));
    value.ok_or_else(|| err!(Syntax, "{text} is too big").at(token.span))
}

/// The words that a query can begin with.
const QUERY: [&str; 3] = ["select", "with", "values"];

const STATEMENTS: [&str; 22] = [
    "merge",
    "suggest",
    "truncate",
    "vacuum",
    "select",
    "insert",
    "update",
    "delete",
    "create",
    "drop",
    "alter",
    "analyze",
    "explain",
    "begin",
    "start",
    "commit",
    "rollback",
    "savepoint",
    "release",
    "checkpoint",
    "with",
    "values",
];

/// The most similar word, if one is similar enough to be a typing mistake.
pub fn nearest<'a>(word: &str, choices: &[&'a str]) -> Option<&'a str> {
    let limit = (word.chars().count() / 3).max(1);
    let scored = choices.iter().map(|choice| (distance(word, choice), *choice));
    scored.filter(|(d, _)| *d <= limit).min().map(|(_, choice)| choice)
}

/// How many letters to add, drop, change or swap to get from one word to the
/// other.
fn distance(a: &str, b: &str) -> usize {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let mut rows = vec![vec![0; b.len() + 1]; a.len() + 1];
    for i in 0..=a.len() {
        for j in 0..=b.len() {
            rows[i][j] = if i == 0 || j == 0 {
                i + j
            } else {
                let change = rows[i - 1][j - 1] + usize::from(a[i - 1] != b[j - 1]);
                let mut best = change.min(rows[i - 1][j] + 1).min(rows[i][j - 1] + 1);
                if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                    best = best.min(rows[i - 2][j - 2] + 1);
                }
                best
            };
        }
    }
    rows[a.len()][b.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reserved_words_are_sorted() {
        assert!(RESERVED.is_sorted());
    }

    /// Writing a tree as SQL and reading it again must give the same tree.
    #[test]
    fn statements_survive_a_round_trip() {
        for sql in [
            "select 1",
            "select -(-1), - x, -(-x), 1 - -1, a - (b - c), (a - b) - c, not (a and b) or c",
            "select -9223372036854775808, 1.0, 1e300, 'it''s', date '2024-02-29', null, true",
            "select distinct a.*, * from a, b cross join c left join (d join e using (x, y)) on a.x = d.x",
            "select (a = b) = c, a between 1 and 2 + 3, (a between 1 and 2) is null, a not in (1, 2)",
            "select x is distinct from y, x is not true, x::text like 'a%', cast(x as real) not ilike y",
            "select case when a then b else c end, case x when 1 then 2 end, exists (select 1)",
            "select numeric '12', numeric '1.50', 99999999999999999999, x::numeric(10, 2) from t",
            "select percentile_cont(0.5) within group (order by x desc) filter (where x > 1), mode() within group (order by y)",
            "select count(*), count(distinct x) filter (where y > 1), sum(x) over (partition by a, b order by c desc nulls last rows between 1 preceding and unbounded following), sum(x) over (order by a range between interval '1 day' preceding and current row exclude ties)",
            "select extract(year from d), rank() over (), max(x) over (rows unbounded preceding)",
            "with recursive t (n) as (values (1) union all select n + 1 from t where n < 5) select * from t",
            "select 1 union select 2 intersect select 3 except all (select 4 order by 1 limit 2) order by 1 limit 10 offset $1",
            "select \"Select\", \"weird name\", \"order\" as \"UPPER\" from \"table\" as t",
            "select * from generate_series(1, 10) as g (n) where n in (select x from (select 1) s (x))",
            "insert into t (a, b) values (1, 2), (3, default_value) on conflict (a) do update set b = excluded.b where t.b > 1 returning *",
            "insert into t select * from u on conflict do nothing",
            "select distinct on (a, b + 1) * from t where a > all (select 1) or a = any (select 2) or a < any (select 3)",
            "select sum(x) over w, rank() over (w order by y) from t window w as (partition by z), v as (w rows 1 preceding)",
            "select string_agg(x, ', ' order by y desc, x), -2 ^ 2 * 3, mod(a, b), position('b' in a), substring(a from 2 for 3)",
            "select left(a, 1), right(b, 2), trim(leading 'x' from a), trim(both from a), trim('y' from a), trim(a) from t offset 1 rows fetch next 2 rows only",
            "alter table t alter column a set not null",
            "alter table t add constraint c foreign key (a) references u",
            "create table t (a integer generated always as identity primary key)",
            "truncate table t",
            "select a = any (array[1, b]) or a <> all (array[1]) or a < any (array[1, 2, 3]) or a >= all (array[4, 5])",
            "insert into t default values",
            "insert into t values (1, default), (default, 2)",
            "update t set a = default, b = 1 where c",
            "create table t (a integer, b integer not null generated always as (a * 2) stored)",
            "alter table t alter column a set default 1 + 2",
            "alter table t alter a drop default",
            "merge into t as x using (select 1 as a) as y on x.a = y.a when matched and x.b > 1 then update set b = y.b, c = default when matched then delete when not matched and y.a > 2 then insert (a, b) values (y.a, default) when not matched then do nothing returning *",
            "merge into t using u on t.a = u.a when not matched then insert values (u.a)",
            "update t as x set a = a + 1, b = null where a > 1 returning a as z",
            "delete from t where a = 1",
            "create table if not exists t (a integer primary key, b text not null unique default 'x' check (b <> ''), c real references u (x) on delete cascade, primary key (a, b), unique (c), check (a > 1), foreign key (a) references v on delete set null)",
            "create unique index if not exists i on t (a, b)",
            "create view v (a) as select 1",
            "drop table if exists t",
            "vacuum",
            "select * from t cross join lateral (select * from u where u.a = t.a) as x (b, c)",
            "select a, grouping(a) from t group by rollup (a, (b, c)), cube (d), grouping sets ((a), (), (a + 1) * 2), e",
            "select count(*) from t group by ()",
            "create unique index i on t (a, b) where c is null and a > 5",
            "create table if not exists t as select 1 as a",
            "alter table t drop column x",
            "select * from a natural join b natural left join c",
            "update t set a = u.a from u join v using (id) where t.id = u.id returning a",
            "delete from t using u, v where t.id = u.id",
            "alter table t add column x integer default 1",
            "alter table t rename x to y",
            "alter table t rename to y",
            "explain analyze select 1",
            "begin immediate",
            "rollback to savepoint x",
        ] {
            let tree = parse_one(sql).unwrap_or_else(|e| panic!("{}", e.render(sql)));
            let written = tree.to_string();
            let again = parse_one(&written).unwrap_or_else(|e| panic!("{}", e.render(&written)));
            assert_eq!(tree, again, "{sql}\n{written}");
            assert_eq!(written, again.to_string());
        }
    }

    #[test]
    fn mistakes_are_explained() {
        let error = |sql: &str| parse(sql).unwrap_err().render(sql);
        assert_eq!(
            error("select a\nfrom t wher x = 1"),
            "Syntax error: expected the end of the statement, found 'x'\n\
             line 2: from t wher x = 1\n                    ^"
        );
        assert!(error("selct 1").ends_with("Hint: did you mean SELECT?"));
        assert!(error("select a from order").contains("write \"order\" to use it as a name"));
        assert!(error("create table t (a decimal(40, 2))").contains("up to 28 digits"));
        assert!(error("select 1 +").contains("expected an expression, found the end"));
        assert!(error("select 99999999999999999999999999999").contains("too big"));
    }

    #[test]
    fn deep_nesting_is_an_error_and_not_a_crash() {
        let deep = |n| format!("select {}1{}", "(".repeat(n), ")".repeat(n));
        assert!(parse(&deep(40)).is_ok());
        assert!(parse(&deep(100_000)).unwrap_err().message().contains("nested too deeply"));
        assert!(parse(&format!("select {}1", "not ".repeat(100_000))).is_err());
        assert!(parse(&format!("select {}", "1+".repeat(5_000))).is_err());
        assert!(parse(&format!("select {}1", "1+".repeat(900))).is_ok());
    }
}
