//! Cuts SQL text into tokens.

use std::borrow::Cow;

use crate::error::{Result, Span, err};

#[derive(Clone, Debug, PartialEq)]
pub enum TokenKind {
    /// A keyword or a name. The parser decides which.
    Word,
    /// A name in double quotes.
    Quoted,
    Integer,
    Real,
    /// A text in single quotes.
    Text,
    /// `$1`
    Param,
    Symbol(&'static str),
    Comment,
    End,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Token<'a> {
    pub kind: TokenKind,
    /// The token without its quotes, or empty for a symbol.
    pub text: Cow<'a, str>,
    pub span: Span,
}

/// Longer symbols come first, so that `<=` is not read as `<`.
const SYMBOLS: [&str; 30] = [
    "<@", "@>", "&&", "<=", ">=", "<>", "!=", "||", "::", "!~*", "!~", "~*", "~", "(", ")", ",",
    ".", ";", "+", "-", "*", "/", "%", "=", "<", ">", "[", "]", ":", "^",
];

/// All tokens and comments, closed by an `End`.
pub fn tokenize(sql: &str) -> Result<Vec<Token<'_>>> {
    let mut tokens = Vec::with_capacity(sql.len() / 4 + 2);
    let mut at = 0;
    while let Some(first) = sql[at..].chars().next() {
        if first.is_whitespace() {
            at += first.len_utf8();
            continue;
        }
        let (kind, text, len) = next_token(&sql[at..], first)
            .map_err(|(message, len)| err!(Syntax, "{message}").at(Span::new(at, at + len)))?;
        tokens.push(Token { kind, text, span: Span::new(at, at + len) });
        at += len;
    }
    let end = Span::new(sql.len(), sql.len());
    tokens.push(Token { kind: TokenKind::End, text: "".into(), span: end });
    Ok(tokens)
}

type Scanned<'a> = std::result::Result<(TokenKind, Cow<'a, str>, usize), (String, usize)>;

fn next_token(rest: &str, first: char) -> Scanned<'_> {
    if rest.starts_with("--") {
        let len = rest.find('\n').unwrap_or(rest.len());
        return Ok((TokenKind::Comment, "".into(), len));
    }
    if rest.starts_with("/*") {
        let end = rest.find("*/").ok_or(("this comment never ends".into(), 2))?;
        return Ok((TokenKind::Comment, "".into(), end + 2));
    }
    if first == '\'' || first == '"' {
        return quoted(rest, first);
    }
    if matches!(first, 'e' | 'E') && rest[1..].starts_with('\'') {
        return escaped(rest);
    }
    if first.is_alphabetic() || first == '_' {
        let len = run(rest, |c| c.is_alphanumeric() || c == '_');
        return Ok((TokenKind::Word, rest[..len].into(), len));
    }
    let digit_next = rest[first.len_utf8()..].starts_with(|c: char| c.is_ascii_digit());
    if first.is_ascii_digit() || (first == '.' && digit_next) {
        return number(rest);
    }
    if first == '$' && digit_next {
        let len = 1 + run(&rest[1..], |c| c.is_ascii_digit());
        return Ok((TokenKind::Param, rest[1..len].into(), len));
    }
    match SYMBOLS.iter().find(|s| rest.starts_with(**s)) {
        Some(symbol) => Ok((TokenKind::Symbol(symbol), "".into(), symbol.len())),
        None => Err((format!("unexpected character '{first}'"), first.len_utf8())),
    }
}

fn run(text: &str, keep: impl Fn(char) -> bool) -> usize {
    text.find(|c| !keep(c)).unwrap_or(text.len())
}

/// A quote inside the text is written twice.
fn quoted(rest: &str, quote: char) -> Scanned<'_> {
    let kind = if quote == '"' { TokenKind::Quoted } else { TokenKind::Text };
    if let Some(end) = rest[1..].find(quote)
        && !rest[end + 2..].starts_with(quote)
    {
        return Ok((kind, rest[1..=end].into(), end + 2));
    }
    let mut text = String::new();
    let mut chars = rest.char_indices().skip(1).peekable();
    while let Some((at, c)) = chars.next() {
        if c != quote {
            text.push(c);
        } else if chars.next_if(|(_, next)| *next == quote).is_some() {
            text.push(quote);
        } else {
            return Ok((kind, text.into(), at + 1));
        }
    }
    let what = if quote == '"' { "name" } else { "text" };
    Err((format!("this {what} has no closing quote"), 1))
}

/// `E'a\nb'`, in which a backslash has a meaning.
fn escaped(rest: &str) -> Scanned<'_> {
    let mut text = String::new();
    let mut chars = rest.char_indices().skip(2).peekable();
    while let Some((at, c)) = chars.next() {
        match c {
            '\'' if chars.next_if(|(_, next)| *next == '\'').is_some() => text.push('\''),
            '\'' => return Ok((TokenKind::Text, text.into(), at + 1)),
            '\\' => match chars.next() {
                Some((_, 'n')) => text.push('\n'),
                Some((_, 't')) => text.push('\t'),
                Some((_, 'r')) => text.push('\r'),
                Some((_, 'b')) => text.push('\x08'),
                Some((_, 'f')) => text.push('\x0c'),
                Some((_, c @ ('x' | 'u'))) => {
                    let most = if c == 'x' { 2 } else { 4 };
                    let mut code = 0;
                    for _ in 0..most {
                        let Some((_, digit)) = chars.next_if(|(_, c)| c.is_ascii_hexdigit()) else {
                            break;
                        };
                        code = code * 16 + digit.to_digit(16).unwrap_or(0);
                    }
                    let Some(c) = char::from_u32(code).filter(|c| *c != '\0') else {
                        return Err((
                            "this character does not exist".into(),
                            chars.peek().map_or(at, |c| c.0),
                        ));
                    };
                    text.push(c);
                }
                Some((_, c)) => text.push(c),
                None => break,
            },
            c => text.push(c),
        }
    }
    Err(("this text has no closing quote".into(), 2))
}

fn number(rest: &str) -> Scanned<'_> {
    let digits = |text: &str| run(text, |c| c.is_ascii_digit());
    let mut len = digits(rest);
    let mut kind = TokenKind::Integer;
    if rest[len..].starts_with('.') {
        kind = TokenKind::Real;
        len += 1;
        len += digits(&rest[len..]);
    }
    if rest[len..].starts_with(['e', 'E']) {
        let sign = usize::from(rest[len + 1..].starts_with(['+', '-']));
        let exponent = digits(&rest[len + 1 + sign..]);
        if exponent > 0 {
            kind = TokenKind::Real;
            len += 1 + sign + exponent;
        }
    }
    let tail = run(&rest[len..], |c| c.is_alphanumeric() || c == '_');
    if tail > 0 {
        return Err((format!("'{}' is not a number", &rest[..len + tail]), len + tail));
    }
    Ok((kind, rest[..len].into(), len))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(sql: &str) -> Vec<(TokenKind, String)> {
        tokenize(sql).unwrap().into_iter().map(|t| (t.kind, t.text.into())).collect()
    }

    #[test]
    fn reads_each_kind_of_token() {
        use TokenKind::*;
        let expected = [
            (Word, "select"),
            (Quoted, "a \"b\""),
            (Symbol("<="), ""),
            (Text, "it's"),
            (Real, "1.5e-3"),
            (Integer, "42"),
            (Param, "1"),
            (Comment, ""),
            (End, ""),
        ];
        let found = kinds("select \"a \"\"b\"\"\"<='it''s' 1.5e-3 42 $1 -- end");
        assert_eq!(found, expected.map(|(k, t)| (k, t.to_string())));
    }

    #[test]
    fn points_at_what_is_wrong() {
        for (sql, start, end) in
            [("a 'b", 2, 3), ("1 12abc", 2, 7), ("a ? b", 2, 3), ("é /*", 3, 5)]
        {
            let span = tokenize(sql).unwrap_err().span().unwrap();
            assert_eq!((span.start, span.end), (start, end), "{sql}");
        }
    }
}
