//! Reads a pattern in the syntax of PostgreSQL's "advanced" expressions.

use std::sync::OnceLock;

use crate::error::{Result, err, fail};

/// Characters from the first to the last of each pair, sorted and apart.
pub type Ranges = Vec<(u32, u32)>;

const LAST: u32 = char::MAX as u32;
const MAX_REPEAT: u32 = 255;
const MAX_DEPTH: usize = 100;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Assert {
    /// The start of the text, or of a line.
    Start {
        line: bool,
    },
    End {
        line: bool,
    },
    WordStart,
    WordEnd,
    WordEdge,
    NotWordEdge,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Node {
    /// One character out of the set with this number.
    Set(usize),
    Assert(Assert),
    Concat(Vec<Node>),
    Either(Vec<Node>),
    Repeat {
        node: Box<Node>,
        min: u32,
        max: Option<u32>,
        greedy: bool,
    },
    /// Part of the text that can be asked for by this number.
    Group(usize, Box<Node>),
}

#[derive(Debug)]
pub struct Pattern {
    pub root: Node,
    pub sets: Vec<Ranges>,
    /// How many groups there are, without the whole match.
    pub groups: usize,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Flags {
    pub ignore_case: bool,
    /// `.` and `[^…]` do not match the end of a line.
    pub dot_stops: bool,
    /// `^` and `$` match at every line.
    pub lines: bool,
    pub global: bool,
}

impl Flags {
    pub fn parse(text: &str) -> Result<Self> {
        let mut flags = Self::default();
        flags.add(text)?;
        Ok(flags)
    }

    fn add(&mut self, text: &str) -> Result<()> {
        for c in text.chars() {
            match c {
                'i' => self.ignore_case = true,
                'c' => self.ignore_case = false,
                'g' => self.global = true,
                'n' | 'm' => (self.dot_stops, self.lines) = (true, true),
                's' => (self.dot_stops, self.lines) = (false, false),
                'p' => (self.dot_stops, self.lines) = (true, false),
                'w' => (self.dot_stops, self.lines) = (false, true),
                't' => {}
                _ => fail!(Runtime, "a regular expression has no option \"{c}\""),
            }
        }
        Ok(())
    }
}

fn tidy(mut ranges: Ranges) -> Ranges {
    ranges.sort_unstable();
    let mut tidied: Ranges = Vec::with_capacity(ranges.len());
    for (from, to) in ranges {
        match tidied.last_mut() {
            Some((_, last)) if from <= last.saturating_add(1) => *last = to.max(*last),
            _ => tidied.push((from, to)),
        }
    }
    tidied
}

fn negate(ranges: &Ranges) -> Ranges {
    let mut rest = Vec::with_capacity(ranges.len() + 1);
    let mut next = 0;
    for &(from, to) in ranges {
        if from > next {
            rest.push((next, from - 1));
        }
        next = to + 1;
    }
    if next <= LAST {
        rest.push((next, LAST));
    }
    rest
}

pub fn contains(ranges: &Ranges, c: u32) -> bool {
    let after = ranges.partition_point(|(from, _)| *from <= c);
    after > 0 && ranges[after - 1].1 >= c
}

fn every(test: impl Fn(char) -> bool) -> Ranges {
    let mut ranges: Ranges = Vec::new();
    for c in ('\0'..=char::MAX).filter(|c| test(*c)) {
        match ranges.last_mut() {
            Some((_, last)) if *last + 1 == c as u32 => *last += 1,
            _ => ranges.push((c as u32, c as u32)),
        }
    }
    ranges
}

type Test = fn(char) -> bool;

/// The classes that have a name, and which characters they hold.
const CLASSES: [(&str, Test); 13] = [
    ("word", |c| c.is_alphanumeric() || c == '_'),
    ("alpha", char::is_alphabetic),
    ("upper", char::is_uppercase),
    ("lower", char::is_lowercase),
    ("alnum", char::is_alphanumeric),
    ("space", char::is_whitespace),
    ("blank", |c| matches!(c, ' ' | '\t')),
    ("digit", |c| c.is_ascii_digit()),
    ("xdigit", |c| c.is_ascii_hexdigit()),
    ("punct", |c| c.is_ascii_punctuation()),
    ("cntrl", char::is_control),
    ("graph", |c| !c.is_whitespace() && !c.is_control()),
    ("print", |c| c == ' ' || !c.is_whitespace() && !c.is_control()),
];

/// The characters of a class. To ask all of Unicode takes milliseconds, so it
/// is done once.
fn class(name: &str) -> Option<&'static Ranges> {
    static RANGES: [OnceLock<Ranges>; CLASSES.len()] = [const { OnceLock::new() }; CLASSES.len()];
    let at = CLASSES.iter().position(|(known, _)| *known == name)?;
    Some(RANGES[at].get_or_init(|| every(CLASSES[at].1)))
}

/// The letters, digits and the underscore, which words consist of.
pub fn word() -> &'static Ranges {
    class("word").expect("it has that name")
}

/// Every letter with its form in the other case.
fn cases() -> &'static [(u32, u32)] {
    static CASES: OnceLock<Vec<(u32, u32)>> = OnceLock::new();
    CASES.get_or_init(|| {
        let mut pairs = Vec::new();
        for c in '\0'..=char::MAX {
            let mut pair = |mut other: Box<dyn Iterator<Item = char>>| {
                if let (Some(o), None) = (other.next(), other.next())
                    && o != c
                {
                    pairs.push((c as u32, o as u32));
                }
            };
            pair(Box::new(c.to_lowercase()));
            pair(Box::new(c.to_uppercase()));
        }
        pairs
    })
}

struct Parser<'a> {
    rest: std::iter::Peekable<std::str::Chars<'a>>,
    flags: Flags,
    sets: Vec<Ranges>,
    groups: usize,
    depth: usize,
}

/// What a backslash can stand for.
enum Escape {
    Char(char),
    Set(Ranges),
    Assert(Assert),
}

pub fn parse(text: &str, mut flags: Flags) -> Result<Pattern> {
    let mut text = text;
    if text.starts_with("***") {
        fail!(Unsupported, "a regular expression that starts with ***");
    }
    if let Some((options, rest)) = text.strip_prefix("(?").and_then(|t| t.split_once(')'))
        && !options.is_empty()
        && options.chars().all(|c| c.is_ascii_alphabetic())
    {
        flags.add(options)?;
        text = rest;
    }
    let rest = text.chars().peekable();
    let mut parser = Parser { rest, flags, sets: Vec::new(), groups: 0, depth: 0 };
    let root = parser.either()?;
    if parser.rest.next().is_some() {
        return Err(wrong("a ) has no ("));
    }
    let Parser { sets, groups, .. } = parser;
    Ok(Pattern { root, sets, groups })
}

fn wrong(what: &str) -> crate::error::Error {
    err!(Runtime, "invalid regular expression: {what}")
}

impl Parser<'_> {
    fn take(&mut self, c: char) -> bool {
        self.rest.next_if_eq(&c).is_some()
    }

    fn set(&mut self, ranges: Ranges) -> Node {
        let at = self.sets.iter().position(|set| *set == ranges).unwrap_or_else(|| {
            self.sets.push(ranges);
            self.sets.len() - 1
        });
        Node::Set(at)
    }

    fn fold(&self, ranges: Ranges) -> Ranges {
        let mut ranges = tidy(ranges);
        if self.flags.ignore_case {
            let found = cases().iter().filter(|(c, _)| contains(&ranges, *c));
            let others: Vec<_> = found.map(|(_, other)| (*other, *other)).collect();
            ranges.extend(others);
        }
        tidy(ranges)
    }

    fn one(&mut self, c: char) -> Node {
        let ranges = self.fold(vec![(c as u32, c as u32)]);
        self.set(ranges)
    }

    fn either(&mut self) -> Result<Node> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(wrong("it is nested too deeply"));
        }
        let mut branches = vec![self.branch()?];
        while self.take('|') {
            branches.push(self.branch()?);
        }
        self.depth -= 1;
        Ok(if branches.len() == 1 { branches.remove(0) } else { Node::Either(branches) })
    }

    fn branch(&mut self) -> Result<Node> {
        let mut parts = Vec::new();
        while let Some(&c) = self.rest.peek() {
            if c == '|' || c == ')' {
                break;
            }
            let atom = self.atom()?;
            parts.push(self.repeated(atom)?);
        }
        Ok(if parts.len() == 1 { parts.remove(0) } else { Node::Concat(parts) })
    }

    /// Whether a `{` that comes next begins a number of repetitions.
    fn at_count(&self) -> bool {
        let mut ahead = self.rest.clone();
        ahead.next() == Some('{') && ahead.next().is_some_and(|c| c.is_ascii_digit())
    }

    fn quantifier(&mut self) -> Result<Option<(u32, Option<u32>)>> {
        let counts = match self.rest.peek().copied() {
            Some('*') => (0, None),
            Some('+') => (1, None),
            Some('?') => (0, Some(1)),
            Some('{') if self.at_count() => {
                self.rest.next();
                let min = self.count()?;
                let max = match self.take(',') {
                    false => Some(min),
                    true if self.rest.peek() == Some(&'}') => None,
                    true => Some(self.count()?),
                };
                if self.rest.peek() != Some(&'}') || max.is_some_and(|max| max < min) {
                    return Err(wrong("the numbers in { } are not right"));
                }
                (min, max)
            }
            _ => return Ok(None),
        };
        self.rest.next();
        Ok(Some(counts))
    }

    fn count(&mut self) -> Result<u32> {
        let mut number = None;
        while let Some(digit) = self.rest.peek().and_then(|c| c.to_digit(10)) {
            self.rest.next();
            number = Some(number.unwrap_or(0) * 10 + digit);
            if number > Some(MAX_REPEAT) {
                return Err(wrong("something can be repeated 255 times at most"));
            }
        }
        number.ok_or_else(|| wrong("the numbers in { } are not right"))
    }

    fn repeated(&mut self, atom: Node) -> Result<Node> {
        let Some((min, max)) = self.quantifier()? else { return Ok(atom) };
        if matches!(atom, Node::Assert(_)) {
            return Err(wrong("a place in the text cannot be repeated"));
        }
        let greedy = !self.take('?');
        if self.quantifier()?.is_some() {
            return Err(wrong("a repetition follows another"));
        }
        Ok(Node::Repeat { node: Box::new(atom), min, max, greedy })
    }

    fn atom(&mut self) -> Result<Node> {
        let c = self.rest.next().expect("the caller looked");
        match c {
            '(' => {
                let mut number = None;
                if self.take('?') {
                    if !self.take(':') {
                        fail!(Unsupported, "looking ahead or behind in a regular expression");
                    }
                } else {
                    self.groups += 1;
                    number = Some(self.groups);
                }
                let inner = self.either()?;
                if !self.take(')') {
                    return Err(wrong("a ( has no )"));
                }
                // Without a number it still has to be told from its surroundings.
                Ok(Node::Group(number.unwrap_or(0), Box::new(inner)))
            }
            '^' => Ok(Node::Assert(Assert::Start { line: self.flags.lines })),
            '$' => Ok(Node::Assert(Assert::End { line: self.flags.lines })),
            '.' => {
                let none = if self.flags.dot_stops { vec![(10, 10)] } else { Vec::new() };
                Ok(self.set(negate(&none)))
            }
            '[' => {
                let ranges = self.bracket()?;
                Ok(self.set(ranges))
            }
            '*' | '+' | '?' => Err(wrong("there is nothing to repeat")),
            '{' if self.rest.peek().is_some_and(char::is_ascii_digit) => {
                Err(wrong("there is nothing to repeat"))
            }
            '\\' => match self.escape()? {
                Escape::Char(c) => Ok(self.one(c)),
                Escape::Set(ranges) => Ok(self.set(ranges)),
                Escape::Assert(assert) => Ok(Node::Assert(assert)),
            },
            _ => Ok(self.one(c)),
        }
    }

    fn escape(&mut self) -> Result<Escape> {
        let c = self.rest.next().ok_or_else(|| wrong("it ends with a backslash"))?;
        let named = |name: &str| class(name).expect("it exists");
        Ok(match c {
            'a' => Escape::Char('\x07'),
            'b' => Escape::Char('\x08'),
            'B' => Escape::Char('\\'),
            'e' => Escape::Char('\x1b'),
            'f' => Escape::Char('\x0c'),
            'n' => Escape::Char('\n'),
            'r' => Escape::Char('\r'),
            't' => Escape::Char('\t'),
            'v' => Escape::Char('\x0b'),
            'x' => Escape::Char(self.hexadecimal(1, 6)?),
            'u' => Escape::Char(self.hexadecimal(4, 4)?),
            'U' => Escape::Char(self.hexadecimal(8, 8)?),
            '0' => Escape::Char('\0'),
            'd' => Escape::Set(named("digit").clone()),
            's' => Escape::Set(named("space").clone()),
            'w' => Escape::Set(word().clone()),
            'D' => Escape::Set(negate(named("digit"))),
            'S' => Escape::Set(negate(named("space"))),
            'W' => Escape::Set(negate(word())),
            'A' => Escape::Assert(Assert::Start { line: false }),
            'Z' => Escape::Assert(Assert::End { line: false }),
            'm' => Escape::Assert(Assert::WordStart),
            'M' => Escape::Assert(Assert::WordEnd),
            'y' => Escape::Assert(Assert::WordEdge),
            'Y' => Escape::Assert(Assert::NotWordEdge),
            '1'..='9' => fail!(Unsupported, "\\{c} in a regular expression"),
            c if c.is_alphanumeric() => {
                return Err(wrong(&format!("\\{c} has no meaning")));
            }
            c => Escape::Char(c),
        })
    }

    /// All characters but these, and in some modes but the end of a line.
    fn unlike(&self, ranges: &Ranges) -> Ranges {
        let mut ranges = ranges.clone();
        if self.flags.dot_stops {
            ranges.push((10, 10));
        }
        negate(&tidy(ranges))
    }

    fn hexadecimal(&mut self, least: usize, most: usize) -> Result<char> {
        let mut code = 0;
        let mut digits = 0;
        while digits < most
            && let Some(digit) = self.rest.peek().and_then(|c| c.to_digit(16))
        {
            self.rest.next();
            code = code * 16 + digit;
            digits += 1;
        }
        let c = char::from_u32(code).filter(|_| digits >= least);
        c.ok_or_else(|| wrong("a character's number is not right"))
    }

    fn bracket(&mut self) -> Result<Ranges> {
        let open = || wrong("a [ has no ]");
        let negated = self.take('^');
        let mut ranges = Ranges::new();
        let mut first = true;
        loop {
            let c = self.rest.next().ok_or_else(open)?;
            let from = match c {
                ']' if !first => break,
                '[' if matches!(self.rest.peek(), Some(':' | '.' | '=')) => {
                    let kind = self.rest.next().expect("just looked");
                    let mut name = String::new();
                    loop {
                        let c = self.rest.next().ok_or_else(open)?;
                        if c == kind && self.take(']') {
                            break;
                        }
                        name.push(c);
                    }
                    let mut letters = name.chars();
                    match (kind, letters.next(), letters.next()) {
                        (':', ..) => {
                            let found = class(&name);
                            let what = || wrong(&format!("there is no class {name}"));
                            ranges.extend(found.ok_or_else(what)?);
                            first = false;
                            continue;
                        }
                        (_, Some(c), None) => c,
                        _ => return Err(wrong("[. .] holds more than one character")),
                    }
                }
                '\\' => match self.escape()? {
                    Escape::Char(c) => c,
                    Escape::Set(set) => {
                        ranges.extend(set);
                        first = false;
                        continue;
                    }
                    Escape::Assert(_) => return Err(wrong("a place cannot stand in [ ]")),
                },
                '-' if !first && self.rest.peek() != Some(&']') => {
                    return Err(wrong("a - in [ ] has no start"));
                }
                c => c,
            };
            first = false;
            let mut ahead = self.rest.clone();
            let mut to = from;
            if ahead.next() == Some('-') && ahead.next().is_some_and(|c| c != ']') {
                self.rest.next();
                to = match self.rest.next().ok_or_else(open)? {
                    '\\' => match self.escape()? {
                        Escape::Char(c) => c,
                        _ => return Err(wrong("a range in [ ] has no end")),
                    },
                    '[' if matches!(self.rest.peek(), Some(':' | '.' | '=')) => {
                        return Err(wrong("a range in [ ] has no end"));
                    }
                    c => c,
                };
                if to < from {
                    return Err(wrong(&format!("the range {from}-{to} is backwards")));
                }
            }
            ranges.push((from as u32, to as u32));
        }
        let ranges = self.fold(ranges);
        Ok(if negated { self.unlike(&ranges) } else { ranges })
    }
}
