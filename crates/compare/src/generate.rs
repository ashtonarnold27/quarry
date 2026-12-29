//! Random tables, queries and changes, in the SQL that both engines share.
//!
//! Every query has one right answer: `LIMIT` comes only with a complete order,
//! and numbers are such that sums do not depend on the order of rows.

use quarry::util::Rng;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Ty {
    Int,
    Real,
    Text,
    Date,
}

const TYPES: [Ty; 4] = [Ty::Int, Ty::Real, Ty::Text, Ty::Date];
const COLUMNS: [(&str, Ty); 6] = [
    ("id", Ty::Int),
    ("k", Ty::Int),
    ("n", Ty::Int),
    ("r", Ty::Real),
    ("s", Ty::Text),
    ("d", Ty::Date),
];
const WORDS: [&str; 8] = ["", "a", "ab", "abc", "b", "Ba", "c_d", "x%y"];

pub const TABLES: [&str; 3] = ["t", "u", "v"];

type Scope = Vec<(String, Ty)>;

pub struct Generator {
    rng: Rng,
    alias: usize,
    /// Whether the dates have a time of day.
    timed: bool,
    /// Conditions of partial indexes: a column and what must be true of it.
    /// Queries repeat them, or those indexes would hardly ever be used.
    partial: Vec<(String, String)>,
    /// Expressions in indexes.
    indexed: Vec<(Ty, &'static str)>,
}

pub struct Query {
    pub sql: String,
    /// The same for SQLite, if it has to be said in other words there.
    pub theirs: Option<String>,
    /// The columns that the result is ordered by.
    pub sorted_by: Vec<usize>,
}

/// What an index can hold instead of a column. `@` stands before each column.
const EXPRESSIONS: [(Ty, &str); 10] = [
    (Ty::Int, "length(@s)"),
    (Ty::Int, "abs(@k)"),
    (Ty::Int, "(@k + @n)"),
    (Ty::Int, "(@n % 3)"),
    (Ty::Int, "coalesce(@k, 3)"),
    (Ty::Real, "(@r + @n)"),
    (Ty::Real, "coalesce(@r, 0.5)"),
    (Ty::Text, "lower(@s)"),
    (Ty::Text, "upper(@s)"),
    (Ty::Text, "(@s || 'b')"),
];

/// A list of columns named `c0`, `c1` and so on.
fn named(exprs: &[String]) -> String {
    let list: Vec<_> = exprs.iter().enumerate().map(|(i, e)| format!("{e} AS c{i}")).collect();
    list.join(", ")
}

impl Generator {
    pub fn new(seed: u64) -> Self {
        Self {
            rng: Rng::new(seed),
            alias: 0,
            timed: seed % 4 == 1,
            partial: Vec::new(),
            indexed: Vec::new(),
        }
    }

    fn below(&mut self, n: usize) -> usize {
        (self.rng.next_u64() % n as u64) as usize
    }

    fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }

    fn pick<T: Copy>(&mut self, from: &[T]) -> T {
        from[self.below(from.len())]
    }

    fn literal(&mut self, ty: Ty) -> String {
        match ty {
            Ty::Int => (self.below(12) as i64 - 2).to_string(),
            Ty::Real => format!("{:?}", self.below(24) as f64 / 4.0 - 1.0),
            Ty::Text => format!("'{}'", self.pick(&WORDS)),
            Ty::Date => {
                let day = format!("2024-0{}-1{}", 1 + self.below(3), self.below(4));
                let clock = if self.timed { self.pick(&[" 00:00:00", " 07:30:00"]) } else { "" };
                format!("'{day}{clock}'")
            }
        }
    }

    fn value(&mut self, ty: Ty) -> String {
        if self.chance(15) { "NULL".into() } else { self.literal(ty) }
    }

    fn rows(&mut self, count: usize, first_id: usize) -> String {
        let mut rows = Vec::new();
        for i in 0..count {
            let mut row = vec![(first_id + i).to_string()];
            row.extend(COLUMNS[1..].iter().map(|(_, ty)| self.value(*ty)));
            rows.push(format!("({})", row.join(", ")));
        }
        rows.join(", ")
    }

    /// Statements that make three tables with rows and some indexes.
    pub fn setup(&mut self) -> Vec<String> {
        let mut statements = Vec::new();
        for table in TABLES {
            let real = self.pick(&["REAL", "NUMERIC"]);
            let date = if self.timed { "TIMESTAMP" } else { "DATE" };
            statements.push(format!(
                "CREATE TABLE {table} (id INTEGER PRIMARY KEY, k INTEGER, n INTEGER, r {real}, s TEXT, d {date})"
            ));
            let count = self.pick(&[0, 3, 10, 25, 40, 60]);
            if count > 0 {
                let rows = self.rows(count, 1);
                statements.push(format!("INSERT INTO {table} VALUES {rows}"));
            }
            for i in 0..self.below(4) {
                let first = self.pick(&["k", "n", "r", "s", "d"]);
                let second = self.pick(&["", "", ", id", ", k", ", s"]);
                let second = if second.ends_with(first) { "" } else { second };
                let computed = self.chance(30).then(|| self.pick(&EXPRESSIONS));
                let first = match computed {
                    Some((ty, expression)) => {
                        self.indexed.push((ty, expression));
                        expression.replace('@', "")
                    }
                    None => first.into(),
                };
                let can_fail =
                    computed.is_some_and(|(_, e)| e.contains(['+', '%']) || e.contains("abs"));
                let filter = match self.below(3) {
                    0 if !can_fail => {
                        let scope: Scope =
                            COLUMNS.iter().map(|(name, ty)| ((*name).into(), *ty)).collect();
                        let ty = self.pick(&[Ty::Int, Ty::Int, Ty::Real, Ty::Text]);
                        let column = self.column(ty, &scope).expect("there is every type");
                        let test = match self.below(4) {
                            0 => "IS NOT NULL".into(),
                            1 => "IS NULL".into(),
                            _ => {
                                let op = self.pick(&["=", "<>", "<", "<=", ">", ">="]);
                                format!("{op} {}", self.literal(ty))
                            }
                        };
                        self.partial.push((column.clone(), test.clone()));
                        format!(" WHERE {column} {test}")
                    }
                    _ => String::new(),
                };
                let way = self.pick(&["", "", " DESC"]);
                let then = if second.is_empty() { "" } else { self.pick(&["", "", " DESC"]) };
                let keys = format!("{first}{way}{second}{then}");
                statements.push(format!("CREATE INDEX {table}_{i} ON {table} ({keys}){filter}"));
            }
        }
        if self.chance(70) {
            statements.push("ANALYZE".into());
        }
        statements
    }

    /// Tables that only triggers write to, and those triggers. What they do
    /// does not depend on the order in which rows change or triggers run,
    /// which SQLite leaves open. So no sum starts as NULL.
    pub fn triggers(&mut self) -> Vec<String> {
        let mut statements = vec![
            "CREATE TABLE seen (what TEXT, a INTEGER, b TEXT)".into(),
            "CREATE TABLE totals (id INTEGER PRIMARY KEY, times INTEGER, sum INTEGER)".into(),
        ];
        for i in 0..self.below(5) {
            let table = self.pick(&TABLES);
            let event =
                self.pick(&["INSERT", "DELETE", "UPDATE", "UPDATE OF k", "UPDATE OF n, id"]);
            let rows: &[&str] = match event {
                "INSERT" => &["NEW"],
                "DELETE" => &["OLD"],
                _ => &["NEW", "OLD"],
            };
            let columns = |row: &&str| COLUMNS.map(|(name, ty)| (format!("{row}.{name}"), ty));
            let scope: Scope = rows.iter().flat_map(columns).collect();
            let when = if self.chance(40) {
                format!(" WHEN {}", self.condition(&scope, 0))
            } else {
                String::new()
            };
            let mut body = String::new();
            for _ in 0..1 + self.below(2) {
                let (number, text) =
                    (self.expr(Ty::Int, &scope, 0), self.expr(Ty::Text, &scope, 0));
                body += &match self.below(3) {
                    0 => format!("INSERT INTO seen VALUES ('{i} {event}', {number}, {text}); "),
                    1 => {
                        let condition = self.condition(&scope, 0);
                        format!(
                            "INSERT INTO seen SELECT '{i} if', {number}, {text} WHERE {condition}; "
                        )
                    }
                    _ => format!(
                        "INSERT INTO totals VALUES (abs(coalesce({number}, 0)) % 4, 1, coalesce({number}, 0)) ON CONFLICT (id) DO UPDATE SET times = totals.times + 1, sum = totals.sum + excluded.sum; "
                    ),
                };
            }
            statements.push(format!(
                "CREATE TRIGGER trigger{i} AFTER {event} ON {table} FOR EACH ROW{when} BEGIN {body}END"
            ));
        }
        if self.chance(50) {
            // One trigger sets off another.
            statements.push(
                "CREATE TRIGGER second AFTER INSERT ON seen WHEN NEW.a > 1 BEGIN INSERT INTO seen VALUES ('second', -NEW.a, NEW.b); INSERT INTO totals VALUES (NEW.a % 4, -1, 0) ON CONFLICT (id) DO UPDATE SET times = totals.times - 1; END"
                    .into(),
            );
            statements.push(
                "CREATE TRIGGER third AFTER DELETE ON totals BEGIN SELECT RAISE(ABORT, 'no'); END"
                    .into(),
            );
        }
        statements
    }

    /// An expression that some index holds, over one of the tables.
    fn indexed(&mut self, ty: Ty, scope: &Scope) -> Option<String> {
        let fitting: Vec<_> = self.indexed.iter().filter(|(t, _)| *t == ty).copied().collect();
        if fitting.is_empty() {
            return None;
        }
        let (_, expression) = self.pick(&fitting);
        // Subqueries give their columns other names.
        let tables: Vec<_> = scope
            .iter()
            .filter_map(|(name, _)| name.strip_suffix('d'))
            .filter(|table| table.is_empty() || table.ends_with('.'))
            .collect();
        let table = tables.get(self.below(tables.len().max(1)))?;
        Some(expression.replace('@', table))
    }

    fn column(&mut self, ty: Ty, scope: &Scope) -> Option<String> {
        let fitting: Vec<_> = scope.iter().filter(|(_, t)| *t == ty).collect();
        // Inner tables come last, and should be used most.
        let at = self.below(fitting.len().max(1)).max(self.below(fitting.len().max(1)));
        fitting.get(at).map(|(name, _)| name.clone())
    }

    fn atom(&mut self, ty: Ty, scope: &Scope) -> String {
        if self.chance(75)
            && let Some(column) = self.column(ty, scope)
        {
            return column;
        }
        self.literal(ty)
    }

    pub fn expr(&mut self, ty: Ty, scope: &Scope, depth: usize) -> String {
        if self.chance(12)
            && let Some(expression) = self.indexed(ty, scope)
        {
            return expression;
        }
        if depth == 0 || self.chance(45) {
            return self.atom(ty, scope);
        }
        let d = depth - 1;
        if ty == Ty::Date {
            // Two date literals would just be two texts.
            return match self.column(ty, scope) {
                Some(column) if self.chance(50) => {
                    format!("coalesce({}, {column})", self.literal(ty))
                }
                Some(column) => column,
                None => self.literal(ty),
            };
        }
        if self.chance(15) {
            let condition = self.condition(scope, d);
            let (a, b) = (self.expr(ty, scope, d), self.expr(ty, scope, d));
            return format!("CASE WHEN {condition} THEN {a} ELSE {b} END");
        }
        if self.chance(15) {
            let (a, b) = (self.expr(ty, scope, d), self.expr(ty, scope, d));
            let function =
                if ty == Ty::Date { "coalesce" } else { self.pick(&["coalesce", "nullif"]) };
            return format!("{function}({a}, {b})");
        }
        if self.chance(6) {
            return self.scalar_subquery(ty, scope, d);
        }
        match ty {
            Ty::Int => match self.below(5) {
                0 => format!("length({})", self.expr(Ty::Text, scope, d)),
                1 => format!("abs({})", self.expr(Ty::Int, scope, d)),
                2 => {
                    let (a, op) = (self.expr(Ty::Int, scope, d), self.pick(&["/", "%"]));
                    format!("({a} {op} {})", 2 + self.below(4))
                }
                _ => {
                    let op = self.pick(&["+", "-", "*"]);
                    format!("({} {op} {})", self.expr(Ty::Int, scope, d), self.atom(Ty::Int, scope))
                }
            },
            Ty::Real => {
                let other = self.pick(&[Ty::Int, Ty::Real]);
                let op = self.pick(&["+", "-"]);
                format!("({} {op} {})", self.expr(Ty::Real, scope, d), self.expr(other, scope, d))
            }
            Ty::Text => match self.below(3) {
                0 => format!("upper({})", self.expr(Ty::Text, scope, d)),
                1 => format!("lower({})", self.expr(Ty::Text, scope, d)),
                _ => format!(
                    "({} || {})",
                    self.expr(Ty::Text, scope, d),
                    self.expr(Ty::Text, scope, d)
                ),
            },
            Ty::Date => unreachable!("dates were handled above"),
        }
    }

    /// Both sides of a comparison. One of them is a column where that is
    /// possible, because two date literals would just be two texts.
    fn pair(&mut self, scope: &Scope, depth: usize) -> (String, String) {
        let ty = self.pick(&TYPES);
        if self.chance(15)
            && let Some(left) = self.indexed(ty, scope)
        {
            return (left, self.expr(ty, scope, depth));
        }
        let left = match self.column(ty, scope) {
            Some(column) if ty == Ty::Date || self.chance(60) => column,
            _ => self.expr(Ty::Int, scope, depth),
        };
        let ty = scope.iter().find(|(name, _)| *name == left).map_or(Ty::Int, |(_, ty)| *ty);
        (left, self.expr(ty, scope, depth))
    }

    /// Such as `(a, b) < (1, 2)`.
    fn rows_of_values(&mut self, scope: &Scope, depth: usize) -> String {
        let types: Vec<Ty> = (0..self.below(2) + 2)
            .map(|_| self.pick(&[Ty::Int, Ty::Int, Ty::Real, Ty::Text]))
            .collect();
        let ours: Vec<_> = types
            .iter()
            .map(|ty| self.column(*ty, scope).unwrap_or_else(|| self.literal(*ty)))
            .collect();
        let ours = ours.join(", ");
        if depth > 0 && self.chance(30) {
            let (from, inner) = self.from(scope, 1);
            let columns: Vec<_> = types
                .iter()
                .map(|ty| self.column(*ty, &inner).expect("every table has all types"))
                .collect();
            let condition = self.condition(&inner, depth - 1);
            return format!(
                "({ours}) IN (SELECT {} FROM {from} WHERE {condition})",
                columns.join(", ")
            );
        }
        let theirs: Vec<_> = types.iter().map(|ty| self.expr(*ty, scope, 0)).collect();
        let op = self.pick(&["=", "<>", "<", "<=", ">", ">=", "IS NOT DISTINCT FROM"]);
        format!("({ours}) {op} ({})", theirs.join(", "))
    }

    pub fn condition(&mut self, scope: &Scope, depth: usize) -> String {
        let d = depth.saturating_sub(1);
        if !self.partial.is_empty() && self.chance(12) {
            let at = self.below(self.partial.len());
            let (column, test) = self.partial[at].clone();
            let fits = |name: &&String| name.rsplit('.').next() == Some(&*column);
            let names: Vec<_> = scope.iter().map(|(name, _)| name).filter(fits).collect();
            if let Some(name) = names.last() {
                let name = (*name).clone();
                return format!("{name} {test} AND {}", self.condition(scope, d));
            }
        }
        if self.chance(6) {
            return self.rows_of_values(scope, d);
        }
        if depth > 0 && self.chance(35) {
            let (a, b) = (self.condition(scope, d), self.condition(scope, d));
            return match self.below(5) {
                0 | 1 => format!("({a} AND {b})"),
                2 | 3 => format!("({a} OR {b})"),
                _ => format!("NOT ({a})"),
            };
        }
        let not = if self.chance(30) { "NOT " } else { "" };
        match self.below(if depth > 0 { 9 } else { 6 }) {
            0..=2 => {
                let (a, b) = self.pair(scope, d);
                format!("{a} {} {b}", self.pick(&["=", "=", "=", "<>", "<", "<=", ">", ">="]))
            }
            3 => {
                let ty = self.pick(&TYPES);
                format!("{} IS {not}NULL", self.atom(ty, scope))
            }
            4 => {
                let text = self.expr(Ty::Text, scope, d);
                let pattern = self.pick(&["a%", "%b", "%a%", "_", "ab", "%", "", "c_d", "B%"]);
                format!("{text} {not}LIKE '{pattern}'")
            }
            5 => {
                let (a, low) = self.pair(scope, 0);
                if self.chance(50) {
                    // The same type again, by asking for the same column.
                    format!("{a} {not}BETWEEN {low} AND {low}")
                } else {
                    let ints: Vec<_> =
                        (0..1 + self.below(3)).map(|_| self.value(Ty::Int)).collect();
                    format!("{} {not}IN ({})", self.atom(Ty::Int, scope), ints.join(", "))
                }
            }
            6 => {
                let (from, inner) = self.from(scope, 1);
                let condition = self.condition(&inner, d);
                format!("{not}EXISTS (SELECT 1 FROM {from} WHERE {condition})")
            }
            7 => {
                let (from, inner) = self.from(scope, 1);
                let ty = self.pick(&[Ty::Int, Ty::Text]);
                let column = self.column(ty, &inner).expect("every table has all types");
                let outer = self.expr(ty, scope, d);
                let condition = self.condition(&inner, d);
                format!("{outer} {not}IN (SELECT {column} FROM {from} WHERE {condition})")
            }
            _ => {
                let ty = self.pick(&[Ty::Int, Ty::Real]);
                let op = self.pick(&["=", "<", ">="]);
                let subquery = self.scalar_subquery(ty, scope, d);
                format!("{} {op} {subquery}", self.expr(ty, scope, d))
            }
        }
    }

    fn aggregate(&mut self, ty: Ty, scope: &Scope, depth: usize) -> String {
        let arg = self.expr(ty, scope, depth);
        let distinct = if self.chance(20) { "DISTINCT " } else { "" };
        match ty {
            Ty::Int if self.chance(25) => "count(*)".into(),
            Ty::Int if self.chance(30) => {
                let other = self.pick(&TYPES);
                let arg = self.expr(other, scope, depth);
                format!("count({distinct}{arg})")
            }
            Ty::Int => format!("{}({distinct}{arg})", self.pick(&["sum", "min", "max"])),
            Ty::Real if self.chance(40) => {
                let arg = self.expr(Ty::Int, scope, depth);
                format!("avg({distinct}{arg})")
            }
            Ty::Real => format!("{}({distinct}{arg})", self.pick(&["sum", "min", "max", "avg"])),
            // A lone literal would be text here and a date there.
            Ty::Date => match self.column(Ty::Date, scope) {
                Some(column) => format!("{}({column})", self.pick(&["min", "max"])),
                None => "count(*)".into(),
            },
            Ty::Text => format!("{}({arg})", self.pick(&["min", "max"])),
        }
    }

    /// One row and one value, whatever the tables hold.
    fn scalar_subquery(&mut self, ty: Ty, scope: &Scope, depth: usize) -> String {
        let (from, inner) = self.from(scope, 1);
        // Only the own tables: an aggregate over outer columns would belong to
        // the outer query.
        let own: Scope = inner[scope.len()..].to_vec();
        let aggregate = self.aggregate(ty, &own, 0);
        let filter = if self.chance(80) {
            format!(" WHERE {}", self.condition(&inner, depth))
        } else {
            String::new()
        };
        format!("(SELECT {aggregate} FROM {from}{filter})")
    }

    fn source(&mut self, depth: usize) -> (String, Scope) {
        self.alias += 1;
        let alias = format!("{}{}", self.pick(&["a", "b", "c"]), self.alias);
        if depth > 0 && self.chance(18) {
            let (select, types) = self.select(depth - 1);
            let scope = types.iter().enumerate().map(|(i, ty)| (format!("{alias}.c{i}"), *ty));
            let mut scope: Scope = scope.collect();
            // Every scope has every type, so that nothing else must check.
            let (_, extra) = self.source(0);
            let table = self.pick(&TABLES);
            let other = extra[0].0.split('.').next().expect("it is qualified").to_owned();
            scope.extend(extra);
            return (format!("({select}) AS {alias} CROSS JOIN {table} AS {other}"), scope);
        }
        let table = self.pick(&TABLES);
        let scope = COLUMNS.iter().map(|(name, ty)| (format!("{alias}.{name}"), *ty)).collect();
        (format!("{table} AS {alias}"), scope)
    }

    /// A subquery in `FROM` that uses columns of the outer query.
    fn filtered_source(&mut self, outer: &Scope) -> (String, Scope) {
        let (table, own) = self.source(0);
        let alias = own[0].0.split('.').next().expect("it is qualified").to_owned();
        let mut scope = outer.clone();
        scope.extend(own.clone());
        let condition = self.condition(&scope, 0);
        (format!("(SELECT * FROM {table} WHERE {condition}) AS {alias}"), own)
    }

    /// Tables with joins. The scope begins with the outer one.
    fn from(&mut self, outer: &Scope, most: usize) -> (String, Scope) {
        let depth = most.saturating_sub(1);
        let (mut from, own) = if !outer.is_empty() && self.chance(25) {
            self.filtered_source(outer)
        } else {
            self.source(depth)
        };
        let mut scope = outer.clone();
        scope.extend(own.clone());
        let mut inside = own;
        for nth in 1..1 + self.below(most) {
            let (source, columns) = self.source(0);
            let simple = columns[1 + self.below(2)].0.clone();
            inside.extend(columns.clone());
            scope.extend(columns);
            let kind = self.pick(&[
                "JOIN",
                "JOIN",
                "JOIN",
                "LEFT JOIN",
                "LEFT JOIN",
                "FULL JOIN",
                "RIGHT JOIN",
            ]);
            // Later on a bare name could mean several tables.
            if nth == 1 && self.chance(15) {
                from = if self.chance(30) {
                    format!("{from} NATURAL {kind} {source}")
                } else {
                    let names = self.pick(&["k", "n", "s", "k, n", "id"]);
                    format!("{from} {kind} {source} USING ({names})")
                };
                continue;
            }
            let condition = match self.below(5) {
                0 => self.condition(&inside, 1),
                1 => {
                    let other = self.column(Ty::Int, &inside).expect("ids are there");
                    format!("{simple} = {other} AND {}", self.condition(&inside, 0))
                }
                _ => {
                    let other = self.column(Ty::Int, &inside).expect("ids are there");
                    format!("{simple} = {other}")
                }
            };
            from = format!("{from} {kind} {source} ON {condition}");
        }
        (from, scope)
    }

    fn window(&mut self, scope: &Scope) -> String {
        let partition = match self.below(3) {
            0 => String::new(),
            _ => format!("PARTITION BY {} ", self.atom(Ty::Int, scope)),
        };
        let order = self.column(Ty::Int, scope).expect("ids are there");
        let direction = self.pick(&["", " DESC"]);
        let arg = self.column(Ty::Int, scope).expect("ids are there");
        let call = match self.below(10) {
            0 => "rank()".into(),
            1 => "dense_rank()".into(),
            2 => "count(*)".into(),
            // Rows that are equal in order come in any order.
            3 => format!("first_value({order})"),
            4 => format!("last_value({order})"),
            5 => format!("nth_value({order}, {})", 1 + self.below(4)),
            6 => format!("round({}() ", self.pick(&["percent_rank", "cume_dist"])),
            _ => format!("{}({arg})", self.pick(&["sum", "min", "max"])),
        };
        let (is_share, looks) = (call.starts_with("round"), !call.contains("rank"));
        if !is_share && looks && !call.contains("_value") && self.chance(35) {
            return format!("{call} OVER ({partition})");
        }
        let mut frame = String::new();
        if !is_share && looks && self.chance(60) {
            let bounds = ["UNBOUNDED", "2", "1", "CURRENT ROW", "0", "1", "3", "UNBOUNDED"];
            let start = self.below(bounds.len() - 1);
            let end = start.max(1) + self.below(bounds.len() - start.max(1));
            let bound = |i: usize| match i {
                3 => bounds[i].into(),
                ..3 => format!("{} PRECEDING", bounds[i]),
                _ => format!("{} FOLLOWING", bounds[i]),
            };
            let unit = self.pick(&["RANGE", "GROUPS"]);
            frame = format!(" {unit} BETWEEN {} AND {}", bound(start), bound(end));
            let without = ["", "", " EXCLUDE CURRENT ROW", " EXCLUDE GROUP", " EXCLUDE TIES"];
            frame += self.pick(&without);
        }
        let over = format!("OVER ({partition}ORDER BY {order}{direction}{frame})");
        if is_share { format!("{call}{over}, 9)") } else { format!("{call} {over}") }
    }

    /// A `SELECT` whose columns are named `c0`, `c1` and so on.
    fn select(&mut self, depth: usize) -> (String, Vec<Ty>) {
        let most = 1 + self.below(depth + 2);
        let (from, scope) = self.from(&Vec::new(), most);
        let filter = if self.chance(75) {
            format!(" WHERE {}", self.condition(&scope, depth + 1))
        } else {
            String::new()
        };
        let width = 1 + self.below(4);
        let types: Vec<_> = (0..width).map(|_| self.pick(&TYPES)).collect();
        let mut exprs = Vec::new();
        let mut tail = String::new();
        if self.chance(35) {
            let mut keys = Vec::new();
            for ty in &types {
                // Without a group key even no rows make one group.
                if self.chance(50)
                    && let Some(column) = self.column(*ty, &scope)
                {
                    let key = match ty {
                        Ty::Int if self.chance(20) => format!("({column} % 3)"),
                        _ => column,
                    };
                    exprs.push(key.clone());
                    keys.push(key);
                } else {
                    exprs.push(self.aggregate(*ty, &scope, 1));
                }
            }
            if !keys.is_empty() {
                tail = format!(" GROUP BY {}", keys.join(", "));
            }
            if self.chance(30) {
                let ty = self.pick(&[Ty::Int, Ty::Real]);
                let aggregate = self.aggregate(ty, &scope, 0);
                let op = self.pick(&["<", ">", "<>"]);
                tail += &format!(" HAVING {aggregate} {op} {}", self.literal(ty));
            }
        } else {
            for ty in &types {
                let expr = match ty {
                    Ty::Int if self.chance(12) => self.window(&scope),
                    Ty::Date => self.column(Ty::Date, &scope).expect("every scope has dates"),
                    _ => self.expr(*ty, &scope, depth.min(2)),
                };
                exprs.push(expr);
            }
        }
        // A date that comes from an aggregate that fell back to a count.
        let distinct = if self.chance(15) { "DISTINCT " } else { "" };
        (format!("SELECT {distinct}{} FROM {from}{filter}{tail}", named(&exprs)), types)
    }

    /// Grouping by several sets of columns at once. SQLite can only group by
    /// one after the other.
    fn grouping_sets(&mut self) -> Query {
        let most = 1 + self.below(2);
        let (from, scope) = self.from(&Vec::new(), most);
        let filter = self.condition(&scope, 1);
        let mut keys: Vec<String> = Vec::new();
        for _ in 0..1 + self.below(3) {
            let ty = self.pick(&TYPES);
            let mut key = self.column(ty, &scope).expect("every scope has every type");
            if ty == Ty::Int && self.chance(20) {
                key = format!("({key} % 3)");
            }
            if !keys.contains(&key) {
                keys.push(key);
            }
        }
        let count = keys.len();
        let (how, sets): (String, Vec<Vec<usize>>) = match self.below(3) {
            0 => {
                let sets = (0..=count).map(|n| (0..n).collect()).collect();
                (format!("ROLLUP ({})", keys.join(", ")), sets)
            }
            1 => {
                let chosen = |bits: usize| (0..count).filter(|i| bits >> i & 1 == 1).collect();
                (format!("CUBE ({})", keys.join(", ")), (0..1 << count).map(chosen).collect())
            }
            _ => {
                let mut sets = Vec::new();
                for _ in 0..1 + self.below(3) {
                    sets.push((0..count).filter(|_| self.chance(50)).collect::<Vec<_>>());
                }
                let shown = |set: &Vec<usize>| {
                    let names: Vec<_> = set.iter().map(|&i| keys[i].clone()).collect();
                    format!("({})", names.join(", "))
                };
                let shown: Vec<_> = sets.iter().map(shown).collect();
                (format!("GROUPING SETS ({})", shown.join(", ")), sets)
            }
        };
        let used = |i: &usize| sets.iter().any(|set| set.contains(i));
        let mut shown: Vec<usize> = (0..count).filter(used).collect();
        shown.retain(|_| self.chance(85));
        let mut aggregates = vec![self.aggregate(Ty::Int, &scope, 1)];
        if self.chance(50) {
            aggregates.push(self.aggregate(Ty::Text, &scope, 0));
        }
        let tested = self.aggregate(Ty::Int, &scope, 0);
        let having = match self.below(4) {
            0 => format!(" HAVING {tested} > {}", self.literal(Ty::Int)),
            // The column has other values here than under the aggregate.
            1 if !shown.is_empty() => format!(" HAVING {} IS NOT NULL", keys[shown[0]]),
            _ => String::new(),
        };
        let ours = shown.iter().map(|&i| keys[i].clone()).chain(aggregates.clone());
        let ours = ours.chain(shown.iter().map(|&i| format!("grouping({})", keys[i])));
        let ours: Vec<_> = ours.collect();
        let sql =
            format!("SELECT {} FROM {from} WHERE {filter} GROUP BY {how}{having}", named(&ours));
        let one = |set: &Vec<usize>| {
            let key = |i: &usize| if set.contains(i) { keys[*i].clone() } else { "NULL".into() };
            let list = shown.iter().map(key).chain(aggregates.clone());
            let bit = |i: &usize| i32::from(!set.contains(i)).to_string();
            let list: Vec<_> = list.chain(shown.iter().map(bit)).collect();
            let by: Vec<_> = set.iter().map(|&i| keys[i].clone()).collect();
            let by =
                if by.is_empty() { String::new() } else { format!(" GROUP BY {}", by.join(", ")) };
            let having = match shown.first() {
                Some(first) if having.ends_with("IS NOT NULL") && !set.contains(first) => {
                    " HAVING count(*) < 0".into()
                }
                _ => having.clone(),
            };
            format!("SELECT {} FROM {from} WHERE {filter}{by}{having}", named(&list))
        };
        let theirs: Vec<_> = sets.iter().map(one).collect();
        let theirs = theirs.join(" UNION ALL ");
        // A filter from outside must not reach what makes the total.
        let around = |sql: String, on: bool, test: &str| {
            if on { format!("SELECT * FROM ({sql}) AS g WHERE c0 {test}") } else { sql }
        };
        let (on, test) = (self.chance(40), self.pick(&["IS NULL", "IS NOT NULL", "= c0"]));
        let (sql, theirs) = (around(sql, on, test), around(theirs, on, test));
        Query { sql, theirs: Some(theirs), sorted_by: Vec::new() }
    }

    /// A lateral join. SQLite has none, but each of these has another form.
    fn lateral(&mut self) -> Query {
        let ((left, scope), (right, inner)) = (self.source(0), self.source(0));
        let alias = |scope: &Scope| scope[0].0.split('.').next().expect("qualified").to_owned();
        let (a, b) = (alias(&scope), alias(&inner));
        let table = right.split(' ').next().expect("it begins with a table");
        let both = [scope.clone(), inner.clone()].concat();
        let mut condition = self.condition(&both, 1);
        if self.chance(60) {
            let column = self.column(Ty::Int, &scope).expect("ids are there");
            let own = self.pick(&["id", "k", "n"]);
            condition = format!("{b}.{own} = {column} AND {condition}");
        }
        let outside = self.condition(&scope, 1);
        let kind = self.pick(&["JOIN", "LEFT JOIN"]);
        let (ours, theirs) = match self.below(3) {
            0 => {
                let seen: Scope =
                    COLUMNS.iter().map(|(name, ty)| (format!("x.{name}"), *ty)).collect();
                let on = self.condition(&[scope, seen].concat(), 1);
                let list = format!("{a}.id, x.id, x.s, x.r");
                let within = condition.replace(&format!("{b}."), "x.");
                (
                    format!(
                        "SELECT {list} FROM {left} {kind} LATERAL (SELECT * FROM {right} WHERE {condition}) AS x ON {on}"
                    ),
                    format!("SELECT {list} FROM {left} {kind} {table} AS x ON {within} AND {on}"),
                )
            }
            1 => {
                let (p, q) =
                    (self.aggregate(Ty::Int, &inner, 1), self.aggregate(Ty::Text, &inner, 0));
                let from = format!("FROM {right} WHERE {condition}");
                (
                    format!(
                        "SELECT {a}.id, x.p, x.q FROM {left} {kind} LATERAL (SELECT {p} AS p, {q} AS q {from}) AS x ON x.p IS NOT NULL OR x.p IS NULL"
                    ),
                    format!("SELECT {a}.id, (SELECT {p} {from}), (SELECT {q} {from}) FROM {left}"),
                )
            }
            _ => {
                let by = self.pick(&["k", "n", "r", "s", "d"]);
                let some = format!(
                    "FROM {right} WHERE {condition} ORDER BY {b}.{by}{}, {b}.id LIMIT {}",
                    self.pick(&["", " DESC"]),
                    1 + self.below(3)
                );
                let on = self.pick(&["true", "x.k > 1"]);
                (
                    format!(
                        "SELECT {a}.id, x.id, x.k FROM {left} {kind} LATERAL (SELECT {b}.id, {b}.k {some}) AS x ON {on}"
                    ),
                    format!(
                        "SELECT {a}.id, x.id, x.k FROM {left} {kind} {table} AS x ON {on} AND x.id IN (SELECT {b}.id {some})"
                    ),
                )
            }
        };
        let end = format!(" WHERE {outside}");
        Query { sql: ours + &end, theirs: Some(theirs + &end), sorted_by: Vec::new() }
    }

    pub fn query(&mut self) -> Query {
        match self.below(100) {
            0..6 => return self.grouping_sets(),
            6..12 => return self.lateral(),
            _ => {}
        }
        let depth = self.below(3);
        let (mut sql, types) = self.select(depth);
        if self.chance(12) {
            // The other side needs the same types, so it is a plain one.
            let (from, scope) = self.from(&Vec::new(), 2);
            let columns: Vec<_> = types
                .iter()
                .map(|ty| self.column(*ty, &scope).expect("every scope has every type"))
                .collect();
            let op = self.pick(&["UNION", "UNION ALL", "INTERSECT", "EXCEPT"]);
            let condition = self.condition(&scope, 1);
            sql = format!("{sql} {op} SELECT {} FROM {from} WHERE {condition}", columns.join(", "));
        }
        let mut sorted_by = Vec::new();
        if self.chance(50) {
            let mut left: Vec<_> = (0..types.len()).collect();
            let complete = self.chance(50);
            let count = if complete { types.len() } else { 1 + self.below(types.len()) };
            for _ in 0..count {
                sorted_by.push(left.swap_remove(self.below(left.len())));
            }
            let keys: Vec<_> = sorted_by
                .iter()
                .map(|i| {
                    let nulls = self.pick(&["", "", "", " NULLS FIRST", " NULLS LAST"]);
                    format!("c{i}{}{nulls}", self.pick(&["", " DESC"]))
                })
                .collect();
            sql += &format!(" ORDER BY {}", keys.join(", "));
            if complete && self.chance(60) {
                sql += &format!(" LIMIT {}", self.below(12));
                if self.chance(40) {
                    sql += &format!(" OFFSET {}", self.below(6));
                }
            }
        }
        Query { sql, theirs: None, sorted_by }
    }

    /// A statement that changes one table.
    pub fn change(&mut self) -> String {
        if self.chance(4) {
            return "VACUUM".into();
        }
        let table = self.pick(&TABLES);
        let scope: Scope = COLUMNS.iter().map(|(name, ty)| ((*name).into(), *ty)).collect();
        match self.below(7) {
            6 => {
                // One partner for each row at most, so there is one answer.
                let other = self.pick(&TABLES);
                let columns = |table: &str| -> Scope {
                    COLUMNS.iter().map(|(name, ty)| (format!("{table}.{name}"), *ty)).collect()
                };
                let both = [columns(table), columns("o")].concat();
                let (first, second) = (self.expr(Ty::Int, &both, 1), self.expr(Ty::Text, &both, 0));
                let condition = self.condition(&both, 1);
                format!(
                    "UPDATE {table} SET k = {first}, s = {second} FROM {other} AS o WHERE o.id = {table}.{} AND {condition}",
                    self.pick(&["k", "n", "id"])
                )
            }
            0 | 1 => {
                let (count, first) = (1 + self.below(20), self.below(250));
                format!("INSERT INTO {table} VALUES {}", self.rows(count, first))
            }
            2 => {
                let (count, first) = (1 + self.below(20), self.below(250));
                format!(
                    "INSERT INTO {table} VALUES {} ON CONFLICT (id) DO UPDATE SET n = excluded.n, s = {table}.s || excluded.s",
                    self.rows(count, first)
                )
            }
            3 => {
                let condition = self.condition(&scope, 1);
                format!("DELETE FROM {table} WHERE {condition} AND id % 3 = {}", self.below(3))
            }
            4 => {
                let (first, second) =
                    (self.expr(Ty::Int, &scope, 1), self.expr(Ty::Text, &scope, 0));
                let condition = self.condition(&scope, 2);
                format!("UPDATE {table} SET k = {first}, s = {second} WHERE {condition}")
            }
            // Ids change places. From above, since SQLite checks row by row.
            _ => format!("UPDATE {table} SET id = -id WHERE id > {}", self.below(200)),
        }
    }
}
