//! Looks for transactions that did not run as if one after another, without
//! knowing anything about how the engine keeps them apart.
//!
//! Threads read lists and append to them, and write down what they saw. Every
//! appended number is different, so a list tells who wrote to it and in which
//! order. That gives a graph of who must have come before whom. If it has a
//! cycle, no order of the transactions explains what they saw. The method is
//! that of Elle, the checker of the Jepsen project (Kingsbury and Alvaro,
//! "Elle: Inferring Isolation Anomalies from Experimental Observations", 2020).

use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use quarry::storage::file::MemoryFile;
use quarry::storage::pager::PagerOptions;
use quarry::util::Rng;
use quarry::{Connection, Database, ErrorKind, Result, Value};

const LISTS: u64 = 5;
const THREADS: u64 = 6;
const EACH: usize = 250;

type List = Vec<u64>;

#[derive(Clone, Debug)]
enum Step {
    Append(u64, u64),
    Read(u64, List),
}

/// A transaction as its client saw it. The ticks come from one clock.
#[derive(Clone, Debug)]
struct Seen {
    began: u64,
    ended: u64,
    committed: bool,
    steps: Vec<Step>,
}

fn read(connection: &mut Connection, list: u64) -> Result<List> {
    let rows = connection.query(&format!("SELECT items FROM lists WHERE id = {list}"))?;
    let Value::Text(items) = &rows[0][0] else { panic!("a list is a text") };
    Ok(items.split_whitespace().map(|item| item.parse().expect("a number")).collect())
}

fn run(
    connection: &mut Connection,
    rng: &mut Rng,
    next: &AtomicU64,
    steps: &mut Vec<Step>,
) -> Result<bool> {
    connection.execute("BEGIN")?;
    for _ in 0..=rng.below(5) {
        let list = rng.below(LISTS);
        if rng.below(2) == 0 {
            steps.push(Step::Read(list, read(connection, list)?));
        } else {
            let item = next.fetch_add(1, Ordering::Relaxed);
            steps.push(Step::Append(list, item));
            let sql = format!("UPDATE lists SET items = items || ' {item}' WHERE id = {list}");
            connection.execute(&sql)?;
        }
        if rng.below(4) == 0 {
            std::thread::yield_now();
        }
    }
    let keep = rng.below(8) > 0;
    connection.execute(if keep { "COMMIT" } else { "ROLLBACK" })?;
    Ok(keep)
}

fn observe(seed: u64) -> (Vec<Seen>, BTreeMap<u64, List>) {
    // A small cache and a short log, so that old versions come from all places.
    let options = PagerOptions { cache_pages: 8, sync: true, checkpoint_frames: 40 };
    let (db, wal) = (MemoryFile::default(), MemoryFile::default());
    let database = Database::open_on(Box::new(db), Box::new(wal), options).unwrap();
    let mut connection = database.connect();
    connection.execute("CREATE TABLE lists (id INTEGER PRIMARY KEY, items TEXT)").unwrap();
    for list in 0..LISTS {
        connection.execute(&format!("INSERT INTO lists VALUES ({list}, '')")).unwrap();
    }
    let (clock, next) = (AtomicU64::new(0), AtomicU64::new(1));
    let history = Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for thread in 0..THREADS {
            let (database, clock, next, history) = (&database, &clock, &next, &history);
            scope.spawn(move || {
                let mut rng = Rng::new(seed * THREADS + thread);
                let mut connection = database.connect();
                connection.patience = Duration::from_millis(rng.below(3) * 20);
                for _ in 0..EACH {
                    let mut steps = Vec::new();
                    let began = clock.fetch_add(1, Ordering::SeqCst);
                    let result = run(&mut connection, &mut rng, next, &mut steps);
                    let ended = clock.fetch_add(1, Ordering::SeqCst);
                    if let Err(error) = &result {
                        let expected = [ErrorKind::Busy, ErrorKind::Conflict];
                        assert!(expected.contains(&error.kind()), "{error}");
                        if connection.in_transaction() {
                            connection.execute("ROLLBACK").unwrap();
                        }
                    }
                    let committed = result.unwrap_or(false);
                    history.lock().unwrap().push(Seen { began, ended, committed, steps });
                }
            });
        }
    });
    let last = (0..LISTS).map(|list| (list, read(&mut connection, list).unwrap())).collect();
    (history.into_inner().unwrap(), last)
}

/// Says what is wrong with a history, if anything is.
fn explain(history: &[Seen], last: &BTreeMap<u64, List>) -> Option<String> {
    let mut writer = HashMap::new();
    for (i, seen) in history.iter().enumerate() {
        for step in &seen.steps {
            if let Step::Append(list, item) = step {
                writer.insert(*item, (i, *list));
            }
        }
    }
    for (list, items) in last {
        for item in items {
            let (i, meant) = writer[item];
            if meant != *list || !history[i].committed {
                return Some(format!("{item} in list {list} comes from {:?}", history[i]));
            }
        }
    }
    let kept = last.values().map(Vec::len).sum::<usize>();
    let written = history.iter().filter(|seen| seen.committed).flat_map(|seen| &seen.steps);
    let written = written.filter(|step| matches!(step, Step::Append(..))).count();
    if kept != written {
        return Some(format!("{written} items were committed, and {kept} are there"));
    }

    // One node for each transaction, then one for each tick of the clock.
    let ticks = history.len();
    let mut after = vec![Vec::new(); 3 * history.len() + 1];
    for (i, seen) in history.iter().enumerate().filter(|(_, seen)| seen.committed) {
        // Whoever began after a commit was reported must see it.
        after[ticks + seen.began as usize].push(i);
        after[i].push(ticks + seen.ended as usize);
        let mut own: HashMap<u64, List> = HashMap::new();
        for step in &seen.steps {
            let (list, items) = match step {
                Step::Append(list, item) => {
                    own.entry(*list).or_default().push(*item);
                    continue;
                }
                Step::Read(list, items) => (list, items),
            };
            let mine = own.get(list).map_or(&[][..], |own| own);
            let Some(others) = items.strip_suffix(mine) else {
                return Some(format!("{seen:?} does not see its own items in list {list}"));
            };
            if !last[list].starts_with(others) {
                return Some(format!("{seen:?} saw a list {list} that never was"));
            }
            if let Some(item) = others.last() {
                after[writer[item].0].push(i);
            }
            if let Some(item) = last[list].get(others.len()).filter(|item| writer[item].0 != i) {
                after[i].push(writer[item].0);
            }
        }
    }
    for tick in ticks..after.len() - 1 {
        after[tick].push(tick + 1);
    }
    for pair in last.values().flat_map(|items| items.windows(2)) {
        let (a, b) = (writer[&pair[0]].0, writer[&pair[1]].0);
        if a != b {
            after[a].push(b);
        }
    }

    // Take away what nothing comes before, until only cycles are left.
    let mut before = vec![0; after.len()];
    after.iter().flatten().for_each(|&node| before[node] += 1);
    let mut free: Vec<_> = (0..after.len()).filter(|&node| before[node] == 0).collect();
    while let Some(node) = free.pop() {
        for &next in &after[node] {
            before[next] -= 1;
            if before[next] == 0 {
                free.push(next);
            }
        }
    }
    let stuck = (0..ticks).filter(|&i| before[i] > 0).take(4).map(|i| &history[i]);
    let stuck: Vec<_> = stuck.collect();
    (!stuck.is_empty()).then(|| format!("no order explains these: {stuck:#?}"))
}

#[test]
fn some_order_explains_every_history() {
    for seed in 0..6 {
        let (history, last) = observe(seed);
        if let Some(problem) = explain(&history, &last) {
            panic!("seed {seed}: {problem}");
        }
        let committed = history.iter().filter(|seen| seen.committed).count();
        assert!(committed > history.len() / 10, "only {committed} were committed");
    }
}

/// The checker must know a bad history when it sees one.
#[test]
fn the_checker_finds_write_skew() {
    let seen = |began, ended, steps| Seen { began, ended, committed: true, steps };
    let mut history = vec![
        seen(0, 2, vec![Step::Read(0, vec![]), Step::Append(1, 10)]),
        seen(1, 3, vec![Step::Read(1, vec![]), Step::Append(0, 20)]),
    ];
    let last = BTreeMap::from([(0, vec![20]), (1, vec![10])]);
    assert!(explain(&history, &last).is_some_and(|problem| problem.starts_with("no order")));
    // It is fine if the second one saw what the first one wrote.
    history[1].steps[0] = Step::Read(1, vec![10]);
    assert_eq!(explain(&history, &last), None);
    // But not if it began later and saw nothing.
    history = vec![seen(0, 1, vec![Step::Append(0, 20)]), seen(2, 3, vec![Step::Read(0, vec![])])];
    let last = BTreeMap::from([(0, vec![20])]);
    assert!(explain(&history, &last).is_some());
}
