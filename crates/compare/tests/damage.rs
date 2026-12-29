//! A database file may come from anywhere. Whatever its bytes say, opening and
//! reading it must end with a result or an error, never with a panic or never
//! at all.
//!
//! Every page has a checksum, so chance damage is found at once. Here the
//! checksums are made right again after the damage, as an attacker would.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::time::{Duration, Instant};

use compare::generate::{Generator, TABLES};
use quarry::Database;
use quarry::storage::file::MemoryFile;
use quarry::storage::page::{PAGE_SIZE, Page};
use quarry::storage::pager::PagerOptions;
use quarry::util::Rng;

fn open(db: &MemoryFile) -> quarry::Result<Database> {
    let options = PagerOptions::default();
    Database::open_on(Box::new(db.clone()), Box::new(MemoryFile::default()), options)
}

fn file(seed: u64) -> Vec<u8> {
    let file = MemoryFile::default();
    let mut connection = open(&file).unwrap().connect();
    let more = [
        "INSERT INTO t SELECT x, x % 9, x % 7, x / 3.0, repeat('ab', x % 40), NULL FROM generate_series(1000, 1400) AS s(x)",
        "CREATE TABLE long AS SELECT x AS id, repeat('long', x * 900) AS s FROM generate_series(1, 6) AS g(x)",
        "DELETE FROM t WHERE id BETWEEN 1100 AND 1250",
        "ANALYZE",
        "CHECKPOINT",
    ];
    let setup = Generator::new(seed).setup();
    for statement in setup.iter().map(String::as_str).chain(more) {
        connection.execute(statement).unwrap();
    }
    file.bytes()
}

/// Changes a few bytes of a few pages, more often in their first part, where
/// the structure is. Or it leaves each page sound, and only makes one point to
/// another one or take its place.
fn damage(bytes: &mut [u8], rng: &mut Rng) {
    let (pages, _) = bytes.as_chunks_mut::<PAGE_SIZE>();
    for _ in 0..=rng.below(2) {
        let count = pages.len() as u64;
        let id = rng.below(count) as usize;
        let other = rng.below(count + 1) as u32;
        let link = Page::from_bytes(pages[id]).cell_offset(rng.below(4) as usize);
        match rng.below(4) {
            0 => pages[id][8..12].copy_from_slice(&other.to_le_bytes()),
            1 if link + 4 <= PAGE_SIZE => {
                pages[id][link..link + 4].copy_from_slice(&other.to_le_bytes());
            }
            2 => pages[id] = pages[rng.below(count) as usize],
            _ => scribble(&mut pages[id], rng),
        }
        let mut page = Page::from_bytes(pages[id]);
        page.seal(id as u32);
        pages[id] = *page.bytes();
    }
}

fn scribble(page: &mut [u8; PAGE_SIZE], rng: &mut Rng) {
    for _ in 0..=rng.below(3) {
        let near = rng.below(3) > 0;
        let at = rng.below(if near { 64 } else { PAGE_SIZE as u64 }) as usize;
        page[at] = match rng.below(4) {
            0 => 0,
            1 => 0xFF,
            2 => page[at].wrapping_add(1),
            _ => rng.below(256) as u8,
        };
    }
}

fn read_everything(db: &MemoryFile) -> quarry::Result<()> {
    let database = open(db)?;
    let mut connection = database.connect();
    connection.max_memory = 32 << 20;
    connection.max_steps = 1_000_000;
    for table in TABLES {
        let _ = connection.execute(&format!("SELECT * FROM {table} ORDER BY s"));
        let _ = connection.execute(&format!("SELECT count(*) FROM {table} WHERE k = 3 AND n > 1"));
        let _ = connection.execute(&format!("UPDATE {table} SET n = n + 1, s = s || 'x'"));
        let _ = connection.execute(&format!("DELETE FROM {table} WHERE id % 2 = 0"));
        let _ =
            connection.execute(&format!("INSERT INTO {table} VALUES (77777, 1, 2, 3, '4', NULL)"));
    }
    let _ = connection.execute("SELECT * FROM long; UPDATE long SET s = s || 'er'");
    let _ = connection.execute("CREATE TABLE new AS SELECT * FROM t; VACUUM; CHECKPOINT");
    database.check().map(drop)
}

#[test]
fn no_file_can_cause_a_panic() {
    let number = |name| std::env::var(name).ok().and_then(|n| n.parse().ok());
    let first: u64 = number("QUARRY_SEED").unwrap_or(0);
    let cases: u64 = number("QUARRY_CASES").unwrap_or(400);
    let files: Vec<_> = (0..8).map(file).collect();
    let mut noticed = 0;
    for seed in first..first + cases {
        let mut rng = Rng::new(seed);
        let mut bytes = files[(seed % 8) as usize].clone();
        damage(&mut bytes, &mut rng);
        let start = Instant::now();
        let db = MemoryFile::new(bytes);
        match catch_unwind(AssertUnwindSafe(|| read_everything(&db))) {
            Ok(result) => noticed += u64::from(result.is_err()),
            Err(_) => panic!("seed {seed} panicked"),
        }
        assert!(start.elapsed() < Duration::from_secs(20), "seed {seed} took too long");
    }
    assert!(noticed > cases / 5, "only {noticed} of {cases} were noticed");
}
