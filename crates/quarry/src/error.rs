//! One error type for the whole engine.

use std::fmt;

/// A range of bytes in the SQL text.
///
/// Two spans always compare as equal, so that syntax trees can be compared by
/// meaning and not by where they were written.
#[derive(Clone, Copy, Debug, Default)]
pub struct Span {
    pub start: usize,
    pub end: usize,
}

impl PartialEq for Span {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Span {
    pub fn new(start: usize, end: usize) -> Self {
        Self { start, end }
    }

    pub fn to(self, other: Self) -> Self {
        Self { start: self.start, end: other.end.max(self.start) }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorKind {
    /// The text is not valid SQL.
    Syntax,
    /// A table, column, index or function does not exist, or exists already.
    Name,
    /// Values of the wrong type.
    Type,
    /// A constraint of a table refused the change.
    Constraint,
    /// The statement is not allowed in the present transaction state.
    Transaction,
    /// Another connection is writing. Try again later.
    Busy,
    /// Another transaction changed the database since this one began. Start again.
    Conflict,
    /// The operating system failed to read or write.
    Io,
    /// The file is damaged, or is not a Quarry database.
    Corrupt,
    /// The query failed while running, for example a division by zero.
    Runtime,
    /// The query was stopped.
    Interrupted,
    /// Valid SQL that this engine does not support.
    Unsupported,
}

impl ErrorKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Syntax => "Syntax error",
            Self::Name => "Name error",
            Self::Type => "Type error",
            Self::Constraint => "Constraint failed",
            Self::Transaction => "Transaction error",
            Self::Busy => "Database is busy",
            Self::Conflict => "Conflict",
            Self::Io => "Storage error",
            Self::Corrupt => "Damaged database",
            Self::Runtime => "Runtime error",
            Self::Interrupted => "Stopped",
            Self::Unsupported => "Not supported",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Error(Box<Details>);

#[derive(Clone, Debug, PartialEq)]
struct Details {
    kind: ErrorKind,
    message: String,
    span: Option<Span>,
    hint: Option<String>,
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self(Box::new(Details { kind, message: message.into(), span: None, hint: None }))
    }

    /// Says where in the text the mistake is, unless that is known already. An
    /// empty span at the start means that nobody knows.
    #[must_use]
    pub fn at(mut self, span: Span) -> Self {
        if span.end > 0 {
            self.0.span.get_or_insert(span);
        }
        self
    }

    /// Forgets the place, for a text that the user did not write.
    #[must_use]
    pub fn anywhere(mut self) -> Self {
        self.0.span = None;
        self
    }

    #[must_use]
    pub fn hint(mut self, hint: impl Into<String>) -> Self {
        self.0.hint = Some(hint.into());
        self
    }

    /// Notes that it happened in a trigger, whose text the reader does not see.
    #[must_use]
    pub(crate) fn inside(mut self, trigger: &str) -> Self {
        self.0.span = None;
        self.0.hint.get_or_insert_with(|| format!("this happened in trigger {trigger}"));
        self
    }

    pub fn kind(&self) -> ErrorKind {
        self.0.kind
    }

    pub fn message(&self) -> &str {
        &self.0.message
    }

    pub fn span(&self) -> Option<Span> {
        self.0.span
    }

    pub fn hint_text(&self) -> Option<&str> {
        self.0.hint.as_deref()
    }

    /// The error with the line of SQL that caused it, for a terminal.
    pub fn render(&self, sql: &str) -> String {
        let mut out = self.to_string();
        if let Some(span) = self.0.span {
            let start = floor_boundary(sql, span.start);
            let line_start = sql[..start].rfind('\n').map_or(0, |i| i + 1);
            let line_end = sql[start..].find('\n').map_or(sql.len(), |i| start + i);
            let number = sql[..start].matches('\n').count() + 1;
            let prefix = format!("line {number}: ");
            let pad = prefix.chars().count() + sql[line_start..start].chars().count();
            let end = floor_boundary(sql, span.end).clamp(start, line_end);
            let width = sql[start..end].chars().count().max(1);
            out.push_str(&format!(
                "\n{prefix}{}\n{}{}",
                &sql[line_start..line_end],
                " ".repeat(pad),
                "^".repeat(width)
            ));
        }
        if let Some(hint) = &self.0.hint {
            out.push_str(&format!("\nHint: {hint}"));
        }
        out
    }
}

fn floor_boundary(text: &str, mut at: usize) -> usize {
    at = at.min(text.len());
    while !text.is_char_boundary(at) {
        at -= 1;
    }
    at
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.0.kind.label(), self.0.message)
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(error: std::io::Error) -> Self {
        Self::new(ErrorKind::Io, error.to_string())
    }
}

macro_rules! fail {
    ($kind:ident, $($arg:tt)*) => {
        return Err($crate::error::Error::new($crate::error::ErrorKind::$kind, format!($($arg)*)))
    };
}

macro_rules! err {
    ($kind:ident, $($arg:tt)*) => {
        $crate::error::Error::new($crate::error::ErrorKind::$kind, format!($($arg)*))
    };
}

pub(crate) use {err, fail};
