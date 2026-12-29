//! Splits a file into cells, as RFC 4180 says and spreadsheets do.

use std::borrow::Cow;

use quarry::{Error, ErrorKind, Result};

/// What may stand between two cells, most likely first.
const DELIMITERS: &[u8] = b",\t;|";
/// Records that are enough to tell which one it is.
const SAMPLE: usize = 20;

#[derive(Debug, PartialEq)]
pub struct Cell<'a> {
    pub text: Cow<'a, str>,
    /// In quotes even an empty cell is a text.
    pub quoted: bool,
}

impl Cell<'_> {
    pub fn is_null(&self) -> bool {
        self.text.is_empty() && !self.quoted
    }
}

#[derive(Debug)]
pub struct Record<'a> {
    /// Where it starts, counted from 1.
    pub line: usize,
    pub cells: Vec<Cell<'a>>,
}

struct Reader<'a> {
    text: &'a str,
    delimiter: u8,
    at: usize,
    line: usize,
}

impl<'a> Reader<'a> {
    fn new(text: &'a str, delimiter: u8) -> Self {
        Self { text, delimiter, at: 0, line: 1 }
    }

    fn peek(&self) -> Option<u8> {
        self.text.as_bytes().get(self.at).copied()
    }

    /// The end of the text from here up to one of these bytes.
    fn until(&self, stop: impl Fn(u8) -> bool) -> usize {
        let rest = &self.text.as_bytes()[self.at..];
        rest.iter().position(|b| stop(*b)).map_or(self.text.len(), |n| self.at + n)
    }

    fn cell(&mut self) -> Result<Cell<'a>> {
        let delimiter = self.delimiter;
        let mut quoted = None;
        if self.peek() == Some(b'"') {
            quoted = Some(self.quoted()?);
        }
        let end = self.until(|b| b == delimiter || b == b'\n' || b == b'\r');
        let rest = &self.text[self.at..end];
        self.at = end;
        Ok(match quoted {
            // Text after the closing quote is wrong, but harmless.
            Some(text) if rest.trim().is_empty() => Cell { text, quoted: true },
            Some(text) => Cell { text: Cow::Owned(text.into_owned() + rest), quoted: true },
            None => Cell { text: Cow::Borrowed(rest.trim()), quoted: false },
        })
    }

    /// The text between two quotes, where a pair of quotes stands for one.
    fn quoted(&mut self) -> Result<Cow<'a, str>> {
        let line = self.line;
        let mut text = Cow::Borrowed("");
        loop {
            self.at += 1;
            let end = self.until(|b| b == b'"');
            if end == self.text.len() {
                return Err(Error::new(
                    ErrorKind::Syntax,
                    format!("the quote on line {line} never ends"),
                ));
            }
            let part = &self.text[self.at..end];
            self.line += part.bytes().filter(|b| *b == b'\n').count();
            if text.is_empty() {
                text = Cow::Borrowed(part)
            } else {
                text.to_mut().push_str(part)
            }
            self.at = end + 1;
            if self.peek() != Some(b'"') {
                return Ok(text);
            }
            text.to_mut().push('"');
        }
    }

    fn record(&mut self) -> Result<Option<Record<'a>>> {
        loop {
            if self.peek().is_none() {
                return Ok(None);
            }
            let line = self.line;
            let mut cells = vec![self.cell()?];
            while self.peek() == Some(self.delimiter) {
                self.at += 1;
                cells.push(self.cell()?);
            }
            if self.peek() == Some(b'\r') {
                self.at += 1;
            }
            if self.peek() == Some(b'\n') {
                self.at += 1;
            }
            self.line += 1;
            let is_blank = matches!(&cells[..], [only] if only.is_null());
            if !is_blank {
                return Ok(Some(Record { line, cells }));
            }
        }
    }
}

/// The delimiter that cuts the first records into the most cells, all of them
/// into the same number.
fn delimiter(text: &str) -> u8 {
    let width = |delimiter: &u8| {
        let mut reader = Reader::new(text, *delimiter);
        let mut widths = Vec::new();
        while widths.len() < SAMPLE
            && let Ok(Some(record)) = reader.record()
        {
            widths.push(record.cells.len());
        }
        let first = widths.first().copied().unwrap_or(0);
        (first > 1 && widths.iter().all(|w| *w == first), first)
    };
    let best = DELIMITERS.iter().rev().max_by_key(|d| width(d));
    best.copied().unwrap_or(b',')
}

/// All records that are not blank.
pub fn read(text: &str) -> Result<Vec<Record<'_>>> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut reader = Reader::new(text, delimiter(text));
    let mut records = Vec::new();
    while let Some(record) = reader.record()? {
        records.push(record);
    }
    Ok(records)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cells(text: &str) -> Vec<Vec<String>> {
        let records = read(text).unwrap();
        records.iter().map(|r| r.cells.iter().map(|c| c.text.to_string()).collect()).collect()
    }

    #[test]
    fn quotes_hide_delimiters_lines_and_quotes() {
        let text = "\u{feff}a,b\r\n\"x, \"\"y\"\"\",\"two\nlines\"\r\n\r\n , last ";
        assert_eq!(cells(text), [["a", "b"], ["x, \"y\"", "two\nlines"], ["", "last"]]);
        let records = read(text).unwrap();
        assert_eq!(records.iter().map(|r| r.line).collect::<Vec<_>>(), [1, 2, 5]);
        assert!(records[2].cells[0].is_null());
        assert!(!read("a,\"\"").unwrap()[0].cells[1].is_null());
    }

    #[test]
    fn a_text_may_start_and_end_with_a_quote() {
        assert_eq!(cells(r#""""a""","""""#), [["\"a\"", "\""]]);
    }

    #[test]
    fn the_delimiter_is_found() {
        assert_eq!(cells("a;b\n1,5;2"), [["a", "b"], ["1,5", "2"]]);
        assert_eq!(cells("a\tb\n1, 2, 3\t4"), [["a", "b"], ["1, 2, 3", "4"]]);
        assert_eq!(cells("only\none"), [["only"], ["one"]]);
    }

    #[test]
    fn an_open_quote_is_an_error() {
        let error = read("a,b\n1,\"2\n3,4").unwrap_err();
        assert_eq!(error.message(), "the quote on line 2 never ends");
    }
}
