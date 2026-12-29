//! A pattern as a program that moves through a text one character at a time.
//!
//! The program is a Thompson automaton. It is in many places at once, so it
//! never goes back in the text. A set of places that came up before is a state
//! of a second, deterministic automaton, which is built while it runs: from
//! then on, a character costs one look at a table.

use std::collections::HashMap;

use super::parse::{Assert, Node, Pattern, Ranges, contains, word};
use crate::error::{Result, err};

const MAX_OPS: usize = 5_000;
/// Entries of the table before it starts anew.
const MAX_TABLE: usize = 1 << 18;

#[derive(Clone, Copy, Debug)]
pub enum Op {
    Set(usize),
    Assert(Assert),
    Split(usize, usize),
    Jump(usize),
    Match,
}

/// A part of a pattern that is as long, or as short, as it can be.
#[derive(Debug)]
pub struct Part {
    pub kind: Kind,
    /// Where the code of this part begins and ends, forwards and backwards.
    pub code: [(usize, usize); 2],
    /// It has a group inside.
    pub grouped: bool,
    pub short: bool,
}

#[derive(Debug)]
pub enum Kind {
    Plain,
    Concat(Vec<Part>),
    Either(Vec<Part>),
    Group(usize, Box<Part>),
    Maybe(Box<Part>),
    /// Another round after the first.
    More(Box<Part>),
    Star(Box<Part>),
}

/// What stands on one side of a place in the text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Side {
    Edge,
    Line,
    Word,
    Other,
}

/// Characters that no part of a pattern tells apart are in one class.
#[derive(Debug)]
pub struct Classes {
    ascii: [u16; 128],
    /// The first character of each stretch, with its class.
    stretches: Vec<(u32, u16)>,
    sides: Vec<Side>,
    /// For each set, whether it holds each class.
    sets: Vec<Vec<bool>>,
}

impl Classes {
    fn new(sets: &[Ranges]) -> Self {
        let line: Ranges = vec![(10, 10)];
        let mut all: Vec<&Ranges> = vec![&line, word()];
        all.extend(sets);
        let mut starts = vec![0];
        for (from, to) in all.iter().copied().flatten() {
            starts.extend([*from, to + 1]);
        }
        starts.sort_unstable();
        starts.dedup();
        let mut known: HashMap<Vec<bool>, u16> = HashMap::new();
        let mut kinds: Vec<Vec<bool>> = Vec::new();
        let mut stretches = Vec::with_capacity(starts.len());
        for start in starts {
            let holds: Vec<bool> = all.iter().map(|set| contains(set, start)).collect();
            let class = *known.entry(holds).or_insert_with_key(|holds| {
                kinds.push(holds.clone());
                kinds.len() as u16 - 1
            });
            stretches.push((start, class));
        }
        let side = |holds: &Vec<bool>| match (holds[0], holds[1]) {
            (true, _) => Side::Line,
            (_, true) => Side::Word,
            _ => Side::Other,
        };
        let mut classes = Self {
            ascii: [0; 128],
            sides: kinds.iter().map(side).collect(),
            sets: (2..all.len()).map(|set| kinds.iter().map(|k| k[set]).collect()).collect(),
            stretches,
        };
        for c in 0..128 {
            classes.ascii[c as usize] = classes.look_up(c);
        }
        classes
    }

    fn look_up(&self, c: u32) -> u16 {
        let after = self.stretches.partition_point(|(start, _)| *start <= c);
        self.stretches[after - 1].1
    }

    fn of(&self, c: char) -> usize {
        usize::from(self.ascii.get(c as usize).copied().unwrap_or_else(|| self.look_up(c as u32)))
    }

    /// The number of classes, which also stands for the edge of the text.
    fn count(&self) -> usize {
        self.sides.len()
    }

    fn side(&self, class: usize) -> Side {
        self.sides.get(class).copied().unwrap_or(Side::Edge)
    }

    /// The class of the character that comes next, and where the one after it is.
    pub fn next(&self, text: &str, at: usize, backwards: bool) -> (usize, usize) {
        let bytes = text.as_bytes();
        let byte =
            if backwards { at.checked_sub(1).map(|i| bytes[i]) } else { bytes.get(at).copied() };
        match byte {
            None => (self.count(), at),
            Some(b) if b < 128 => {
                (usize::from(self.ascii[usize::from(b)]), if backwards { at - 1 } else { at + 1 })
            }
            Some(_) => {
                let c = if backwards {
                    text[..at].chars().next_back()
                } else {
                    text[at..].chars().next()
                };
                let c = c.expect("there is a byte");
                let length = c.len_utf8();
                (self.of(c), if backwards { at - length } else { at + length })
            }
        }
    }
}

fn holds(assert: Assert, before: Side, after: Side) -> bool {
    let (left, right) = (before == Side::Word, after == Side::Word);
    match assert {
        Assert::Start { line } => before == Side::Edge || line && before == Side::Line,
        Assert::End { line } => after == Side::Edge || line && after == Side::Line,
        Assert::WordStart => !left && right,
        Assert::WordEnd => left && !right,
        Assert::WordEdge => left != right,
        Assert::NotWordEdge => left == right,
    }
}

/// Places in a program, each at most once.
#[derive(Clone, Debug, Default)]
struct Places {
    list: Vec<usize>,
    seen: Vec<bool>,
}

impl Places {
    fn add(&mut self, at: usize) -> bool {
        let new = !std::mem::replace(&mut self.seen[at], true);
        if new {
            self.list.push(at);
        }
        new
    }

    fn clear(&mut self) {
        for at in self.list.drain(..) {
            self.seen[at] = false;
        }
    }
}

#[derive(Debug)]
pub struct Program {
    pub ops: Vec<Op>,
    pub backwards: bool,
}

struct Compiler {
    programs: [Program; 2],
}

/// Whether something would rather be short, if it has a preference.
fn short(node: &Node) -> Option<bool> {
    match node {
        Node::Set(_) | Node::Assert(_) => None,
        Node::Concat(parts) => parts.iter().find_map(short),
        Node::Either(_) => Some(false),
        Node::Group(_, node) => short(node),
        Node::Repeat { max: Some(0), .. } => None,
        Node::Repeat { node, min, max, .. } if Some(*min) == *max => short(node),
        Node::Repeat { greedy, .. } => Some(!greedy),
    }
}

fn grouped(node: &Node) -> bool {
    match node {
        Node::Set(_) | Node::Assert(_) => false,
        Node::Concat(parts) | Node::Either(parts) => parts.iter().any(grouped),
        Node::Group(0, node) | Node::Repeat { node, .. } => grouped(node),
        Node::Group(..) => true,
    }
}

/// The same without anything to ask for.
fn without_groups(node: &Node) -> Node {
    let all = |parts: &[Node]| parts.iter().map(without_groups).collect();
    match node {
        Node::Set(_) | Node::Assert(_) => node.clone(),
        Node::Concat(parts) => Node::Concat(all(parts)),
        Node::Either(parts) => Node::Either(all(parts)),
        Node::Group(_, node) => Node::Group(0, Box::new(without_groups(node))),
        Node::Repeat { node, min, max, greedy } => {
            let node = Box::new(without_groups(node));
            Node::Repeat { node, min: *min, max: *max, greedy: *greedy }
        }
    }
}

impl Compiler {
    fn at(&self) -> [usize; 2] {
        [self.programs[0].ops.len(), self.programs[1].ops.len()]
    }

    fn push(&mut self, op: impl Fn(usize) -> Op) {
        for (side, program) in self.programs.iter_mut().enumerate() {
            program.ops.push(op(side));
        }
    }

    fn part(&mut self, node: &Node) -> Result<Part> {
        let start = self.at();
        let wants_short = short(node).unwrap_or(false);
        let kind = match node {
            Node::Set(set) => {
                self.push(|_| Op::Set(*set));
                Kind::Plain
            }
            Node::Assert(assert) => {
                self.push(|_| Op::Assert(*assert));
                Kind::Plain
            }
            Node::Concat(parts) => {
                let nodes: Vec<&Node> = parts.iter().collect();
                self.concat(&nodes, |this, node| this.part(node))?
            }
            Node::Either(branches) => {
                let mut parts = Vec::new();
                let mut ends = Vec::new();
                for (i, branch) in branches.iter().enumerate() {
                    let split = self.at();
                    let last = i + 1 == branches.len();
                    if !last {
                        self.push(|_| Op::Match);
                    }
                    parts.push(self.part(branch)?);
                    if !last {
                        ends.push(self.at());
                        self.push(|_| Op::Match);
                        let next = self.at();
                        self.set(split, |side| Op::Split(split[side] + 1, next[side]));
                    }
                }
                let end = self.at();
                for at in ends {
                    self.set(at, |side| Op::Jump(end[side]));
                }
                Kind::Either(parts)
            }
            Node::Group(number, inner) => Kind::Group(*number, Box::new(self.part(inner)?)),
            Node::Repeat { node, min, max, greedy } if *min > 0 && grouped(node) => {
                // Only the last round is of interest, and the others go first.
                let rest = Node::Repeat {
                    node: Box::new(without_groups(node)),
                    min: min - 1,
                    max: max.map(|max| max - 1),
                    greedy: *greedy,
                };
                self.concat(&[&rest, node], |this, node| this.part(node))?
            }
            Node::Repeat { node, min, max, .. } => self.rounds(node, *min, *max)?,
        };
        self.finish(start, kind, grouped(node), wants_short)
    }

    fn finish(&self, start: [usize; 2], kind: Kind, grouped: bool, short: bool) -> Result<Part> {
        let end = self.at();
        if end[0] > MAX_OPS {
            return Err(err!(Runtime, "the regular expression is too long"));
        }
        let code = [(start[0], end[0]), (start[1], end[1])];
        Ok(Part { kind, code, grouped, short })
    }

    fn set(&mut self, at: [usize; 2], op: impl Fn(usize) -> Op) {
        for (side, program) in self.programs.iter_mut().enumerate() {
            program.ops[at[side]] = op(side);
        }
    }

    /// Backwards, the last part comes first. So the parts are compiled one after
    /// the other in both directions, each time into one program only.
    fn concat<T>(
        &mut self,
        items: &[T],
        mut part: impl FnMut(&mut Self, &T) -> Result<Part>,
    ) -> Result<Kind> {
        let backwards = self.programs[1].ops.len();
        let mut parts = Vec::with_capacity(items.len());
        for item in items {
            parts.push(part(self, item)?);
        }
        if parts.len() > 1 {
            // Turn the order of the parts around, and move their code with them.
            let old = self.programs[1].ops.split_off(backwards);
            let mut to = backwards;
            for part in parts.iter_mut().rev() {
                let (from, end) = part.code[1];
                self.programs[1].ops.extend(old[from - backwards..end - backwards].iter().map(
                    |op| match *op {
                        Op::Split(a, b) => Op::Split(a - from + to, b - from + to),
                        Op::Jump(a) => Op::Jump(a - from + to),
                        op => op,
                    },
                ));
                part.shift(from, to);
                to += end - from;
            }
        }
        Ok(Kind::Concat(parts))
    }

    /// `x{2,4}` is `xx(x(x)?)?`, and `x{2,}` is `xxx*`.
    fn rounds(&mut self, node: &Node, min: u32, max: Option<u32>) -> Result<Kind> {
        let has = grouped(node);
        let prefers = short(node).unwrap_or(false);
        let more = max != Some(min);
        if min > 0 {
            let rounds: Vec<bool> = (0..min).map(|_| true).chain(more.then_some(false)).collect();
            return self.concat(&rounds, |this, once| {
                if *once {
                    return this.part(node);
                }
                let start = this.at();
                let kind = this.rounds(node, 0, max.map(|max| max - min))?;
                this.finish(start, kind, has, prefers)
            });
        }
        let start = self.at();
        if max == Some(0) {
            return Ok(Kind::Concat(Vec::new()));
        }
        self.push(|_| Op::Match);
        let kind = match max {
            None => {
                let part = self.part(node)?;
                // The start is passed only once, so it tells where the part begins.
                let again = self.at();
                self.push(|side| Op::Split(start[side] + 1, again[side] + 1));
                Kind::Star(Box::new(part))
            }
            Some(max) => {
                let inside = self.at();
                let rounds: Vec<bool> = if max > 1 { vec![true, false] } else { vec![true] };
                let kind = self.concat(&rounds, |this, once| {
                    if *once {
                        return this.part(node);
                    }
                    let start = this.at();
                    let kind = match this.rounds(node, 0, Some(max - 1))? {
                        Kind::Maybe(more) => Kind::More(more),
                        kind => kind,
                    };
                    this.finish(start, kind, has, prefers)
                })?;
                Kind::Maybe(Box::new(self.finish(inside, kind, has, prefers)?))
            }
        };
        let end = self.at();
        self.set(start, |side| Op::Split(start[side] + 1, end[side]));
        Ok(kind)
    }
}

impl Part {
    pub fn empty() -> Self {
        Self { kind: Kind::Plain, code: [(0, 0); 2], grouped: false, short: false }
    }

    /// Another round begins, so what the groups matched before does not count.
    fn forget(&self, found: &mut [Option<(usize, usize)>]) {
        match &self.kind {
            Kind::Plain => {}
            Kind::Concat(parts) | Kind::Either(parts) => {
                parts.iter().for_each(|part| part.forget(found));
            }
            Kind::Group(number, part) => {
                if *number > 0 {
                    found[*number] = None;
                }
                part.forget(found);
            }
            Kind::Maybe(part) | Kind::More(part) | Kind::Star(part) => part.forget(found),
        }
    }

    /// Its code backwards has moved.
    fn shift(&mut self, from: usize, to: usize) {
        let (start, end) = self.code[1];
        self.code[1] = (start - from + to, end - from + to);
        match &mut self.kind {
            Kind::Plain => {}
            Kind::Concat(parts) | Kind::Either(parts) => {
                parts.iter_mut().for_each(|part| part.shift(from, to));
            }
            Kind::Group(_, part) | Kind::Maybe(part) | Kind::More(part) | Kind::Star(part) => {
                part.shift(from, to);
            }
        }
    }
}

/// The deterministic automaton, as far as it is known.
#[derive(Debug)]
struct Table {
    /// The program starts again at every character.
    everywhere: bool,
    /// For each state and class, the next state plus one. The lowest bit says
    /// that a match ends before the character.
    next: Vec<u32>,
    states: Vec<State>,
    numbers: HashMap<State, u32>,
    /// The state at the start, for each side.
    begins: [Option<u32>; 4],
}

type State = (Side, Box<[usize]>);

#[derive(Debug)]
pub struct Automaton {
    pub root: Part,
    pub groups: usize,
    pub short: bool,
    /// Every match begins at the start of the text.
    anchored: bool,
    classes: Classes,
    programs: [Program; 2],
    /// Forwards from everywhere, forwards from one place, backwards from everywhere.
    tables: [Table; 3],
    places: Places,
    stack: Vec<usize>,
}

const SEARCH: usize = 0;
const EXTEND: usize = 1;
const STARTS: usize = 2;

impl Automaton {
    pub fn new(pattern: &Pattern) -> Result<Self> {
        let program = |backwards| Program { ops: Vec::new(), backwards };
        let mut compiler = Compiler { programs: [program(false), program(true)] };
        let root = compiler.part(&pattern.root)?;
        compiler.push(|_| Op::Match);
        let first = match &pattern.root {
            Node::Concat(parts) => parts.first(),
            node => Some(node),
        };
        let table = |everywhere| Table {
            everywhere,
            next: Vec::new(),
            states: Vec::new(),
            numbers: HashMap::new(),
            begins: [None; 4],
        };
        let seen = vec![false; compiler.programs[0].ops.len()];
        Ok(Self {
            root,
            groups: pattern.groups,
            short: short(&pattern.root).unwrap_or(false),
            anchored: first == Some(&Node::Assert(Assert::Start { line: false })),
            classes: Classes::new(&pattern.sets),
            programs: compiler.programs,
            tables: [table(true), table(false), table(true)],
            places: Places { list: Vec::new(), seen },
            stack: Vec::new(),
        })
    }

    /// Follows the program from the places in `stack` as far as it gets without
    /// a character. `end` is where it stops, and `watch` hears of each place.
    fn close(
        &mut self,
        backwards: bool,
        before: Side,
        after: Side,
        end: usize,
        mut watch: impl FnMut(usize),
    ) {
        let program = &self.programs[usize::from(backwards)];
        // The first place on the stack is handled last, but order means nothing.
        while let Some(at) = self.stack.pop() {
            if !self.places.add(at) {
                continue;
            }
            watch(at);
            if at == end {
                continue;
            }
            match program.ops[at] {
                Op::Jump(to) => self.stack.push(to),
                Op::Split(a, b) => self.stack.extend([a, b]),
                Op::Assert(assert) => {
                    let (left, right) =
                        if program.backwards { (after, before) } else { (before, after) };
                    if holds(assert, left, right) {
                        self.stack.push(at + 1);
                    }
                }
                Op::Set(_) | Op::Match => {}
            }
        }
    }

    /// Takes a character of this class from all places.
    fn step(&mut self, backwards: bool, class: usize) {
        let program = &self.programs[usize::from(backwards)];
        for &at in &self.places.list {
            if let Op::Set(set) = program.ops[at]
                && self.classes.sets[set][class]
            {
                self.stack.push(at + 1);
            }
        }
        self.places.clear();
    }

    fn number(&mut self, which: usize, state: State) -> u32 {
        let table = &mut self.tables[which];
        if let Some(number) = table.numbers.get(&state) {
            return *number;
        }
        let number = table.states.len() as u32;
        table.next.resize(table.next.len() + self.classes.count() + 1, 0);
        table.states.push(state.clone());
        table.numbers.insert(state, number);
        number
    }

    fn begin(&mut self, which: usize, before: Side) -> u32 {
        if let Some(number) = self.tables[which].begins[before as usize] {
            return number;
        }
        let number = self.number(which, (before, Box::from([0])));
        self.tables[which].begins[before as usize] = Some(number);
        number
    }

    /// Fills in one entry of a table.
    fn learn(&mut self, which: usize, state: u32, class: usize) -> u32 {
        let backwards = which == STARTS;
        let everywhere = self.tables[which].everywhere;
        let (before, places) = self.tables[which].states[state as usize].clone();
        self.stack.extend(places);
        let end = self.programs[0].ops.len() - 1;
        let mut matched = false;
        let after = self.classes.side(class);
        self.close(backwards, before, after, end, |at| matched |= at == end);
        if class == self.classes.count() {
            self.places.clear();
            let entry = 1 << 1 | u32::from(matched);
            let at = state as usize * (self.classes.count() + 1) + class;
            self.tables[which].next[at] = entry;
            return entry;
        }
        self.step(backwards, class);
        let mut places = std::mem::take(&mut self.stack);
        if everywhere {
            places.push(0);
        }
        places.sort_unstable();
        places.dedup();
        let full = self.tables[which].next.len() > MAX_TABLE;
        if full {
            let table = &mut self.tables[which];
            table.next.clear();
            table.states.clear();
            table.numbers.clear();
            table.begins = [None; 4];
        }
        let next = self.number(which, (after, places.into()));
        let entry = (next + 1) << 1 | u32::from(matched);
        if !full {
            let at = state as usize * (self.classes.count() + 1) + class;
            self.tables[which].next[at] = entry;
        }
        entry
    }

    /// Runs a table from a place in the text to its end. `found` hears of each
    /// place where a match ends, and says whether to go on.
    fn run(&mut self, which: usize, text: &str, from: usize, mut found: impl FnMut(usize) -> bool) {
        let backwards = which == STARTS;
        let width = self.classes.count() + 1;
        let (class, _) = self.classes.next(text, from, !backwards);
        let mut state = self.begin(which, self.classes.side(class));
        let mut at = from;
        loop {
            let (class, next) = self.classes.next(text, at, backwards);
            let mut entry = self.tables[which].next[state as usize * width + class];
            if entry == 0 {
                entry = self.learn(which, state, class);
            }
            if entry & 1 == 1 && !found(at) || next == at {
                return;
            }
            state = (entry >> 1) - 1;
            at = next;
            if self.tables[which].states[state as usize].1.is_empty() {
                return;
            }
        }
    }

    pub fn is_match(&mut self, text: &str) -> bool {
        let mut any = false;
        let which = if self.anchored { EXTEND } else { SEARCH };
        self.run(which, text, 0, |_| {
            any = true;
            false
        });
        any
    }

    /// All places where a match can begin, the last one first.
    pub fn starts(&mut self, text: &str) -> Vec<usize> {
        let mut starts = Vec::new();
        self.run(STARTS, text, text.len(), |at| {
            starts.push(at);
            true
        });
        starts
    }

    /// The end of the match that begins here.
    pub fn end(&mut self, text: &str, start: usize) -> Option<usize> {
        let mut end = None;
        let short = self.short;
        self.run(EXTEND, text, start, |at| {
            end = Some(at);
            !short
        });
        end
    }

    /// Runs one part of the program and tells `watch` each of its places that is
    /// reached, with the place in the text.
    fn trace(
        &mut self,
        backwards: bool,
        code: (usize, usize),
        text: &str,
        (from, to): (usize, usize),
        mut watch: impl FnMut(usize, usize),
    ) {
        let (class, _) = self.classes.next(text, from, !backwards);
        let mut before = self.classes.side(class);
        self.stack.push(code.0);
        let mut at = from;
        loop {
            let (class, next) = self.classes.next(text, at, backwards);
            let after = self.classes.side(class);
            self.close(backwards, before, after, code.1, |place| watch(place, at));
            if at == to {
                self.places.clear();
                return;
            }
            // The place where it stops is part of what comes after.
            if let Some(stop) = self.places.list.iter().position(|place| *place == code.1) {
                self.places.list.swap_remove(stop);
                self.places.seen[code.1] = false;
            }
            self.step(backwards, class);
            if self.stack.is_empty() {
                return;
            }
            before = after;
            at = next;
        }
    }

    /// Finds the part of the text for each group inside `part`, which is known to
    /// match from the one place to the other.
    ///
    /// The rule is PostgreSQL's: what begins earlier is as long as the rest
    /// allows, or as short, whichever it prefers.
    pub fn dissect(
        &mut self,
        part: &Part,
        text: &str,
        (from, to): (usize, usize),
        found: &mut [Option<(usize, usize)>],
    ) {
        if !part.grouped {
            return;
        }
        match &part.kind {
            Kind::Plain => {}
            Kind::Group(number, inner) => {
                if *number > 0 {
                    found[*number] = Some((from, to));
                }
                self.dissect(inner, text, (from, to), found);
            }
            Kind::Either(branches) => {
                let fits = branches.iter().find(|branch| self.fits(branch, text, (from, to)));
                self.dissect(fits.expect("one of them matches"), text, (from, to), found);
            }
            Kind::More(_) if from == to => {}
            // PostgreSQL goes round once for nothing, but not for what is short.
            Kind::Maybe(inner) | Kind::Star(inner) if from == to => {
                if !inner.short && self.fits(inner, text, (from, to)) {
                    self.dissect(inner, text, (from, to), found);
                }
            }
            Kind::More(inner) => {
                inner.forget(found);
                self.dissect(inner, text, (from, to), found);
            }
            Kind::Maybe(inner) => self.dissect(inner, text, (from, to), found),
            Kind::Star(inner) => {
                // Where the rest can be made of whole rounds.
                let mut rest = vec![false; to - from + 1];
                let code = part.code[1];
                self.trace(true, code, text, (to, from), |place, at| {
                    rest[at - from] |= place == code.0 || place == code.1 - 1;
                });
                let mut at = from;
                while at < to {
                    let next =
                        self.split(inner, text, (at, to), |end| end > at && rest[end - from]);
                    inner.forget(found);
                    self.dissect(inner, text, (at, next), found);
                    at = next;
                }
            }
            Kind::Concat(parts) => {
                let mut rest = vec![vec![false; to - from + 1]; parts.len()];
                self.trace(true, part.code[1], text, (to, from), |place, at| {
                    // Backwards, a part's code begins where the parts after it end.
                    let after = parts.partition_point(|part| part.code[1].0 >= place);
                    for (i, part) in parts.iter().enumerate().take(after).rev() {
                        if part.code[1].0 != place {
                            break;
                        }
                        rest[i][at - from] = true;
                    }
                });
                let mut at = from;
                // A round before others that may be left out is never for nothing.
                let is_round = matches!(parts.last(), Some(Part { kind: Kind::More(_), .. }));
                for (i, part) in parts.iter().enumerate() {
                    let least = if is_round && i == 0 { (from + 1).min(to) } else { at };
                    let next =
                        self.split(part, text, (at, to), |end| end >= least && rest[i][end - from]);
                    self.dissect(part, text, (at, next), found);
                    at = next;
                }
            }
        }
    }

    /// Whether a part matches exactly from the one place to the other.
    fn fits(&mut self, part: &Part, text: &str, span: (usize, usize)) -> bool {
        let mut fits = false;
        let code = part.code[0];
        self.trace(false, code, text, span, |place, at| {
            fits |= place == code.1 && at == span.1;
        });
        fits
    }

    /// The end of a part that begins here, such that the rest fits as well.
    fn split(
        &mut self,
        part: &Part,
        text: &str,
        (at, to): (usize, usize),
        fits: impl Fn(usize) -> bool,
    ) -> usize {
        let code = part.code[0];
        let (mut first, mut last) = (None, None);
        self.trace(false, code, text, (at, to), |place, end| {
            if place == code.1 && fits(end) {
                first = first.or(Some(end));
                last = Some(end);
            }
        });
        if part.short { first } else { last }.expect("the whole matches")
    }
}
