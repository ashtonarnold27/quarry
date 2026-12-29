//! The storage layer against simple models of what it should do.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use proptest::prelude::*;
use quarry::error::ErrorKind;
use quarry::storage::btree::{BTree, MAX_KEY};
use quarry::storage::file::{MemoryFile, SimDisk};
use quarry::storage::pager::{Pager, PagerOptions};
use quarry::storage::txn::Txn;
use quarry::util::Rng;

type Model = BTreeMap<Vec<u8>, Vec<u8>>;

fn small() -> PagerOptions {
    // A tiny cache and a short log, so that tests exercise both.
    PagerOptions { cache_pages: 8, sync: true, checkpoint_frames: 40 }
}

fn memory() -> Arc<Pager> {
    let (db, wal) = (MemoryFile::default(), MemoryFile::default());
    Arc::new(Pager::open(Box::new(db), Box::new(wal), small()).unwrap().0)
}

fn on_disk(disk: &SimDisk) -> quarry::error::Result<Arc<Pager>> {
    let (db, wal) = disk.files();
    Ok(Arc::new(Pager::open(db, wal, small())?.0))
}

fn contents(tree: BTree, txn: &Txn) -> Model {
    try_contents(tree, txn).unwrap()
}

fn try_contents(tree: BTree, txn: &Txn) -> quarry::Result<Model> {
    let mut cursor = tree.cursor();
    let mut all = Model::new();
    cursor.first(txn)?;
    while let Some(entry) = cursor.entry() {
        all.insert(entry.key.to_vec(), entry.value(txn)?.into_owned());
        cursor.next(txn)?;
    }
    Ok(all)
}

/// Every page is in the tree, free, or page 0, and in only one of them.
fn check_no_leaks(tree: BTree, txn: &Txn) {
    let mut seen = vec![false; txn.meta.page_count as usize];
    let mut mark = |id: u32| {
        assert!(!std::mem::replace(&mut seen[id as usize], true), "page {id} is used twice");
    };
    mark(0);
    tree.pages(txn).unwrap().into_iter().for_each(|(id, _)| mark(id));
    let mut free = txn.meta.free_list;
    while free != 0 {
        mark(free);
        free = txn.read(free).unwrap().link();
    }
    assert!(seen.iter().all(|&s| s), "a page is lost");
}

#[derive(Clone, Debug)]
enum Step {
    Put(Vec<u8>, Vec<u8>),
    Delete(usize),
    Seek(Vec<u8>),
    Savepoint,
    Release,
    Undo,
    Commit,
    Abandon,
}

fn key() -> impl Strategy<Value = Vec<u8>> {
    prop_oneof![
        4 => proptest::collection::vec(0u8..4, 0..6),
        2 => any::<u16>().prop_map(|n| n.to_be_bytes().to_vec()),
        1 => (any::<u8>(), 200..MAX_KEY).prop_map(|(b, n)| {
            let mut key = vec![b; n];
            key[0] = b.wrapping_mul(31);
            key
        }),
    ]
}

fn step() -> impl Strategy<Value = Step> {
    let value = prop_oneof![
        4 => 0..40usize,
        2 => 200..1200usize,
        1 => 3000..15_000usize,
    ];
    prop_oneof![
        30 => (key(), value, any::<u8>()).prop_map(|(k, n, b)| Step::Put(k, vec![b; n])),
        20 => any::<usize>().prop_map(Step::Delete),
        5 => key().prop_map(Step::Seek),
        2 => Just(Step::Savepoint),
        1 => Just(Step::Release),
        1 => Just(Step::Undo),
        2 => Just(Step::Commit),
        1 => Just(Step::Abandon),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(300))]

    #[test]
    fn a_tree_behaves_like_a_sorted_map(steps in proptest::collection::vec(step(), 1..400)) {
        let pager = memory();
        let mut txn = Txn::begin(&pager).unwrap();
        txn.begin_write().unwrap();
        let tree = BTree::create(&mut txn).unwrap();
        txn.commit().unwrap();

        let mut committed = Model::new();
        let mut model = Model::new();
        let mut saved: Vec<Model> = Vec::new();
        let mut txn = Txn::begin(&pager).unwrap();
        txn.begin_write().unwrap();
        for step in steps {
            match step {
                Step::Put(key, value) => {
                    let replaced = tree.insert(&mut txn, &key, &value).unwrap();
                    prop_assert_eq!(replaced, model.insert(key, value).is_some());
                }
                Step::Delete(pick) => {
                    let key = if model.is_empty() { vec![9] } else {
                        model.keys().nth(pick % model.len()).unwrap().clone()
                    };
                    let there = model.remove(&key).is_some();
                    prop_assert_eq!(tree.delete(&mut txn, &key).unwrap(), there);
                }
                Step::Seek(key) => {
                    let mut cursor = tree.cursor();
                    cursor.seek(&txn, &key).unwrap();
                    let expected = model.range(key.clone()..).next().map(|(k, _)| &k[..]);
                    prop_assert_eq!(cursor.entry().map(|e| e.key), expected);
                    cursor.seek_before(&txn, &key).unwrap();
                    let expected = model.range(..key.clone()).next_back().map(|(k, _)| &k[..]);
                    prop_assert_eq!(cursor.entry().map(|e| e.key), expected);
                    prop_assert_eq!(tree.get(&txn, &key).unwrap(), model.get(&key).cloned());
                }
                Step::Savepoint => {
                    txn.savepoint().unwrap();
                    saved.push(model.clone());
                }
                Step::Release => {
                    txn.release();
                    saved.pop();
                }
                Step::Undo => {
                    txn.rollback_to_savepoint();
                    if let Some(before) = saved.pop() { model = before; }
                }
                Step::Commit | Step::Abandon => {
                    if matches!(step, Step::Commit) {
                        txn.commit().unwrap();
                        committed = model.clone();
                    } else {
                        drop(txn);
                        model = committed.clone();
                    }
                    saved.clear();
                    txn = Txn::begin(&pager).unwrap();
                    txn.begin_write().unwrap();
                }
            }
        }
        prop_assert_eq!(tree.check(&txn).unwrap(), model.len() as u64);
        check_no_leaks(tree, &txn);
        prop_assert_eq!(&contents(tree, &txn), &model);

        let mut backwards = Vec::new();
        let mut cursor = tree.cursor();
        cursor.last(&txn).unwrap();
        while let Some(entry) = cursor.entry() {
            backwards.push(entry.key.to_vec());
            cursor.prev(&txn).unwrap();
        }
        prop_assert!(backwards.iter().rev().eq(model.keys()));
    }

    /// Runs transactions until the power fails at a random moment. Whatever
    /// the disk kept, the database must come back as it was after some commit,
    /// and no commit that was reported as done may be missing.
    #[test]
    fn commits_survive_a_loss_of_power(seed in any::<u64>()) {
        let mut rng = Rng::new(seed);
        let mut disk = SimDisk::default();
        let mut tree = None;
        let mut states = vec![Model::new()];
        for _ in 0..4 {
            disk.cut_power_after(rng.below(60));
            // States that the disk may be in: from the last reported commit on.
            let mut safe = 0;
            let _ = (|| -> quarry::error::Result<()> {
                let pager = on_disk(&disk)?;
                loop {
                    let mut txn = Txn::begin(&pager)?;
                    txn.begin_write()?;
                    let mut model = states.last().unwrap().clone();
                    let tree = match tree {
                        Some(tree) => tree,
                        None => *tree.insert(BTree::create(&mut txn)?),
                    };
                    for _ in 0..rng.below(20) {
                        let key = rng.below(200).to_be_bytes().to_vec();
                        if rng.below(3) == 0 {
                            tree.delete(&mut txn, &key)?;
                            model.remove(&key);
                        } else {
                            let value = vec![rng.next_u64() as u8; rng.below(1500) as usize];
                            tree.insert(&mut txn, &key, &value)?;
                            model.insert(key, value);
                        }
                    }
                    // From here on the commit may be on disk, reported or not.
                    states.push(model);
                    txn.commit()?;
                    safe = states.len() - 1;
                }
            })();
            disk = disk.crash(rng.next_u64());
            let pager = on_disk(&disk).unwrap();
            let txn = Txn::begin(&pager).unwrap();
            if txn.meta.page_count == 1 {
                prop_assert_eq!(safe, 0, "a reported commit is missing");
                tree = None;
                states = vec![Model::new()];
                continue;
            }
            let found = contents(tree.unwrap(), &txn);
            tree.unwrap().check(&txn).unwrap();
            check_no_leaks(tree.unwrap(), &txn);
            prop_assert!(states[safe..].contains(&found), "the database is in no committed state");
            states = vec![found];
        }
    }
}

#[test]
fn readers_keep_their_snapshot() {
    let pager = memory();
    let mut txn = Txn::begin(&pager).unwrap();
    txn.begin_write().unwrap();
    let tree = BTree::create(&mut txn).unwrap();
    tree.insert(&mut txn, b"k", b"old").unwrap();
    txn.commit().unwrap();

    let reader = Txn::begin(&pager).unwrap();
    for i in 0..200u32 {
        let mut writer = Txn::begin(&pager).unwrap();
        writer.begin_write().unwrap();
        tree.insert(&mut writer, b"k", format!("new {i}").as_bytes()).unwrap();
        writer.commit().unwrap();
    }
    assert_eq!(tree.get(&reader, b"k").unwrap().unwrap(), b"old");
    // The reader blocks checkpoints, so the log grew past its limit.
    assert!(pager.wal_frames() > 200);
    assert_eq!(pager.checkpoint().unwrap(), None);
    drop(reader);
    assert_eq!(pager.checkpoint().unwrap(), Some(2));
    assert_eq!(pager.wal_frames(), 0);
    let reader = Txn::begin(&pager).unwrap();
    assert_eq!(tree.get(&reader, b"k").unwrap().unwrap(), b"new 199");
}

#[test]
fn only_one_transaction_writes_and_never_from_an_old_snapshot() {
    let pager = memory();
    let mut first = Txn::begin(&pager).unwrap();
    let mut second = Txn::begin(&pager).unwrap();
    first.begin_write().unwrap();
    assert_eq!(second.begin_write().unwrap_err().kind(), ErrorKind::Busy);
    BTree::create(&mut first).unwrap();
    first.commit().unwrap();
    assert_eq!(second.begin_write().unwrap_err().kind(), ErrorKind::Conflict);
    drop(second);
    Txn::begin(&pager).unwrap().begin_write().unwrap();
}

#[test]
fn rows_in_key_order_fill_their_pages() {
    let pager = memory();
    let mut txn = Txn::begin(&pager).unwrap();
    txn.begin_write().unwrap();
    let tree = BTree::create(&mut txn).unwrap();
    for i in 0..20_000u64 {
        tree.insert(&mut txn, &i.to_be_bytes(), &[7; 32]).unwrap();
    }
    assert_eq!(tree.check(&txn).unwrap(), 20_000);
    let shape = tree.estimate(&txn).unwrap();
    let bytes = 20_000.0 * 44.0;
    assert!(shape.leaves * 4080.0 < bytes * 1.05, "{shape:?}");
    assert!((shape.entries / 20_000.0 - 1.0).abs() < 0.1, "{shape:?}");
}

#[test]
fn damage_is_reported_and_never_returned_as_data() {
    let (db, wal) = (MemoryFile::default(), MemoryFile::default());
    let open = |db: &MemoryFile| {
        Pager::open(Box::new(db.clone()), Box::new(wal.clone()), small()).map(|p| Arc::new(p.0))
    };
    let pager = open(&db).unwrap();
    let mut txn = Txn::begin(&pager).unwrap();
    txn.begin_write().unwrap();
    let tree = BTree::create(&mut txn).unwrap();
    tree.insert(&mut txn, b"key", b"value").unwrap();
    txn.commit().unwrap();
    pager.checkpoint().unwrap();
    let bytes = db.bytes();
    for at in (0..bytes.len()).step_by(97) {
        let mut damaged = bytes.clone();
        damaged[at] ^= 0x10;
        let pager = open(&MemoryFile::new(damaged)).unwrap();
        let result = Txn::begin(&pager).and_then(|txn| tree.get(&txn, b"key"));
        assert_eq!(result.unwrap_err().kind(), ErrorKind::Corrupt, "byte {at}");
    }
}

#[test]
fn files_of_another_format_are_left_alone() {
    let (db, wal) = (MemoryFile::default(), MemoryFile::default());
    let open = |db: &[u8], wal: &MemoryFile| {
        let db = MemoryFile::new(db.to_vec());
        let pager = Pager::open(Box::new(db), Box::new(wal.clone()), small())?.0;
        Txn::begin(&Arc::new(pager)).map(|_| ())
    };
    let pager =
        Arc::new(Pager::open(Box::new(db.clone()), Box::new(wal.clone()), small()).unwrap().0);
    let mut txn = Txn::begin(&pager).unwrap();
    txn.begin_write().unwrap();
    BTree::create(&mut txn).unwrap();
    txn.commit().unwrap();

    // Another version may compute its checksums in another way.
    let mut other = wal.bytes();
    other[8] += 1;
    other[24] ^= 1;
    let other = MemoryFile::new(other);
    let error = open(&db.bytes(), &other).unwrap_err().to_string();
    assert!(error.contains("the log has format"), "{error}");
    assert_eq!(other.bytes().len(), wal.bytes().len());

    pager.checkpoint().unwrap();
    let mut other = db.bytes();
    other[24] += 1;
    let error = open(&other, &MemoryFile::default()).unwrap_err().to_string();
    assert!(error.contains("the file has format"), "{error}");
    let error = open(&[7; 9000], &MemoryFile::default()).unwrap_err().to_string();
    assert!(error.contains("not a Quarry database"), "{error}");
}

#[test]
fn a_tree_can_be_filled_at_once() {
    let mut rng = Rng::new(7);
    for round in 0..400 {
        let pager = memory();
        let mut txn = Txn::begin(&pager).unwrap();
        txn.begin_write().unwrap();
        // Long keys make small pages, so that trees grow several levels.
        let longest = [8, 60, MAX_KEY as u64][round % 3];
        let mut model = Model::new();
        for i in 0..rng.below(if round % 10 == 0 { 3000 } else { 90 }) {
            let mut key = vec![7; rng.below(longest) as usize];
            key.extend(((rng.below(1 << 20) << 12) + i).to_be_bytes());
            key.truncate(MAX_KEY);
            model.insert(key, Vec::new());
        }
        let keys: Vec<_> = model.keys().cloned().collect();
        let tree = BTree::create(&mut txn).unwrap();
        tree.fill(&mut txn, &keys).unwrap();
        assert_eq!(tree.check(&txn).unwrap(), keys.len() as u64);
        assert_eq!(contents(tree, &txn), model);
        check_no_leaks(tree, &txn);
        // It must also shrink like any other tree.
        for (i, key) in keys.iter().enumerate() {
            if rng.below(5) > 0 {
                assert!(tree.delete(&mut txn, key).unwrap());
                model.remove(key);
            }
            if i % 50 == 0 {
                tree.check(&txn).unwrap();
            }
        }
        assert_eq!(contents(tree, &txn), model);
        check_no_leaks(tree, &txn);
    }
}

/// Several threads commit until the power fails. Their commits share syncs, and
/// still nothing may be lost that a writer or a reader was told.
#[test]
fn commits_that_share_a_sync_survive_a_loss_of_power() {
    const WRITERS: usize = 4;
    let count = |tree: BTree, txn: &Txn| {
        let mut counts = [0_u32; WRITERS];
        // Each writer commits its numbers in order, so there may be no gaps.
        for (key, _) in try_contents(tree, txn)? {
            let number = u32::from_be_bytes(key[1..].try_into().unwrap());
            assert_eq!(number, counts[key[0] as usize], "a commit in the middle is missing");
            counts[key[0] as usize] += 1;
        }
        Ok::<_, quarry::Error>(counts)
    };
    for seed in 0..150 {
        let disk = SimDisk::default();
        let pager = on_disk(&disk).unwrap();
        let mut txn = Txn::begin(&pager).unwrap();
        txn.begin_write().unwrap();
        let tree = BTree::create(&mut txn).unwrap();
        txn.commit().unwrap();
        disk.cut_power_after(Rng::new(seed).below(200));

        let write = |writer: usize| {
            let mut done = 0_u32;
            let mut attempt = || {
                let mut txn = Txn::begin(&pager)?;
                txn.patience = Duration::from_secs(10);
                txn.begin_write()?;
                let mut key = vec![writer as u8];
                key.extend(done.to_be_bytes());
                tree.insert(&mut txn, &key, &[1; 300])?;
                txn.commit()?;
                done += 1;
                Ok::<_, quarry::Error>(())
            };
            while attempt().map_or_else(|e| e.kind() == ErrorKind::Conflict, |()| true) {}
            done
        };
        let read = || {
            let mut seen = [0; WRITERS];
            loop {
                let Ok(txn) = Txn::begin(&pager) else { return seen };
                let Ok(now) = count(tree, &txn) else { return seen };
                if txn.settle().is_err() {
                    return seen;
                }
                seen = now;
            }
        };
        let (told, seen) = std::thread::scope(|scope| {
            let writers = [0, 1, 2, 3].map(|w| scope.spawn(move || write(w)));
            let reader = scope.spawn(read);
            (writers.map(|w| w.join().unwrap()), reader.join().unwrap())
        });
        drop(pager);

        let pager = on_disk(&disk.crash(seed)).unwrap();
        let txn = Txn::begin(&pager).unwrap();
        tree.check(&txn).unwrap();
        let found = count(tree, &txn).unwrap();
        for writer in 0..WRITERS {
            assert!(found[writer] >= told[writer], "a reported commit is missing");
            assert!(found[writer] >= seen[writer], "a commit that a reader saw is missing");
        }
    }
}
