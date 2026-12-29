//! Regular expressions, as PostgreSQL understands them.
//!
//! Whether a text matches is found in one pass, whatever the pattern: the time
//! never explodes, as it can where a matcher tries one way after another.

mod automaton;
mod parse;

use std::cell::RefCell;

use automaton::Automaton;
use parse::{Assert, Flags, Node};

use crate::error::Result;

/// A place in a text: where it begins and ends.
pub type Span = (usize, usize);

pub struct Regex {
    pattern: String,
    options: String,
    global: bool,
    automaton: Automaton,
}

const KEPT: usize = 16;

thread_local! {
    /// The patterns that were used last, with the latest at the end.
    static RECENT: RefCell<Vec<Regex>> = const { RefCell::new(Vec::new()) };
}

/// Runs something with a pattern, which is compiled when it is new.
pub fn with<T>(
    pattern: &str,
    options: &str,
    run: impl FnOnce(&mut Regex) -> Result<T>,
) -> Result<T> {
    RECENT.with_borrow_mut(|recent| {
        let known = recent.iter().rposition(|r| r.pattern == pattern && r.options == options);
        match known {
            Some(at) if at + 1 == recent.len() => {}
            Some(at) => {
                let regex = recent.remove(at);
                recent.push(regex);
            }
            None => {
                let regex = Regex::new(pattern, options)?;
                if recent.len() == KEPT {
                    recent.remove(0);
                }
                recent.push(regex);
            }
        }
        run(recent.last_mut().expect("it was just put there"))
    })
}

impl Regex {
    pub fn new(pattern: &str, options: &str) -> Result<Self> {
        let flags = Flags::parse(options)?;
        let automaton = Automaton::new(&parse::parse(pattern, flags)?)?;
        let (pattern, options) = (pattern.into(), options.into());
        Ok(Self { pattern, options, global: flags.global, automaton })
    }

    pub fn is_match(&mut self, text: &str) -> bool {
        self.automaton.is_match(text)
    }

    pub fn is_global(&self) -> bool {
        self.global
    }

    pub fn groups(&self) -> usize {
        self.automaton.groups
    }

    /// The matches from a place on, one after the other. `each` says whether to
    /// go on.
    pub fn matches(
        &mut self,
        text: &str,
        from: usize,
        mut each: impl FnMut(&mut Self, Span) -> bool,
    ) {
        let mut starts = self.automaton.starts(text);
        let mut from = from;
        while let Some(start) = starts.pop() {
            if start < from {
                continue;
            }
            let end = self.automaton.end(text, start).expect("a match begins here");
            if !each(self, (start, end)) {
                return;
            }
            // An empty match moves on by one character.
            let next = text[end..].chars().next().map_or(1, char::len_utf8);
            from = if end > start { end } else { end + next };
        }
    }

    /// The whole match and the parts of it that the groups matched.
    pub fn groups_of(&mut self, text: &str, span: Span) -> Vec<Option<Span>> {
        let mut found = vec![None; self.automaton.groups + 1];
        found[0] = Some(span);
        if self.automaton.groups > 0 {
            let plain = automaton::Part::empty();
            let root = std::mem::replace(&mut self.automaton.root, plain);
            self.automaton.dissect(&root, text, span, &mut found);
            self.automaton.root = root;
        }
        found
    }
}

/// What each text that matches begins with, as far as it is plain.
pub fn prefix(pattern: &str) -> String {
    let mut prefix = String::new();
    let Ok(parsed) = parse::parse(pattern, Flags::default()) else { return prefix };
    let Node::Concat(parts) = &parsed.root else { return prefix };
    let [Node::Assert(Assert::Start { line: false }), rest @ ..] = &parts[..] else {
        return prefix;
    };
    for part in rest {
        match part {
            Node::Set(set) => match parsed.sets[*set][..] {
                [(from, to)] if from == to => prefix.extend(char::from_u32(from)),
                _ => break,
            },
            _ => break,
        }
    }
    prefix
}

/// `\1` to `\9` and `\&` in a replacement stand for parts of the match.
/// Gives up when the result gets longer than `most` bytes.
pub fn replace(regex: &mut Regex, text: &str, with: &str, most: usize) -> Option<String> {
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    let wants_groups = with.contains('\\');
    regex.matches(text, 0, |regex, span| {
        out.push_str(&text[copied..span.0]);
        copied = span.1;
        if wants_groups {
            let groups = regex.groups_of(text, span);
            let mut rest = with.chars();
            while let Some(c) = rest.next() {
                if c != '\\' {
                    out.push(c);
                    continue;
                }
                let group = match rest.next() {
                    Some('&') => 0,
                    Some(digit @ '1'..='9') => digit as usize - '0' as usize,
                    Some('\\') | None => {
                        out.push('\\');
                        continue;
                    }
                    Some(c) => {
                        out.extend(['\\', c]);
                        continue;
                    }
                };
                if let Some(Some((from, to))) = groups.get(group) {
                    out.push_str(&text[*from..*to]);
                }
            }
        } else {
            out.push_str(with);
        }
        regex.global && out.len() <= most
    });
    out.push_str(&text[copied..]);
    (out.len() <= most).then_some(out)
}
