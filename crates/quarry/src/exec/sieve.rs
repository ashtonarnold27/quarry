//! Which keys a hash join can match, as a message to the scans below it.
//!
//! A join reads its right side first. After that it is known which values the
//! left side needs, and a scan can drop all other rows before it makes them.

use std::cell::{Cell, RefCell};

use crate::codec::Raw;
use crate::util::FastSet;
use crate::value::Value;

#[derive(Default)]
pub struct Sieve {
    keys: RefCell<Keys>,
    seen: Cell<u32>,
    dropped: Cell<u32>,
}

#[derive(Default)]
enum Keys {
    /// Everything passes.
    #[default]
    Any,
    /// A bit for each number from the first one on.
    Bits(i64, Vec<u64>),
    Set(FastSet<i64>),
}

impl Sieve {
    /// After so many rows it is decided whether the sieve is worth its time.
    const TRIAL: u32 = 2048;

    /// Lists the keys. Gives the memory that they take.
    pub fn fill<'v>(&self, values: impl Iterator<Item = &'v Value> + Clone) -> u64 {
        let number = |value: &Value| match value {
            Value::Integer(i) => Some(*i),
            Value::Date(d) => Some(i64::from(*d)),
            _ => None,
        };
        self.seen.set(0);
        self.dropped.set(0);
        let (mut low, mut high, mut count) = (i64::MAX, i64::MIN, 0);
        for value in values.clone() {
            let Some(key) = number(value) else {
                *self.keys.borrow_mut() = Keys::Any;
                return 0;
            };
            (low, high, count) = (low.min(key), high.max(key), count + 1);
        }
        let numbers = values.filter_map(number);
        // Without any key nothing passes, and an empty set says just that.
        let span = if count == 0 { u64::MAX } else { high.abs_diff(low) };
        let (keys, bytes) = if span / 64 <= count + 1024 {
            let mut bits = vec![0; (span / 64 + 1) as usize];
            for key in numbers {
                let at = (key - low) as u64;
                bits[(at / 64) as usize] |= 1 << (at % 64);
            }
            let bytes = 8 * bits.len() as u64;
            (Keys::Bits(low, bits), bytes)
        } else {
            (Keys::Set(numbers.collect()), 16 * count)
        };
        *self.keys.borrow_mut() = keys;
        bytes
    }

    /// The keys, unless there are more than `most`.
    pub fn keys(&self, most: usize) -> Option<Vec<i64>> {
        match &*self.keys.borrow() {
            Keys::Any => None,
            Keys::Bits(low, words) => {
                let count: usize = words.iter().map(|w| w.count_ones() as usize).sum();
                (count <= most).then(|| {
                    let bits = |(n, word): (usize, &u64)| {
                        let (word, first) = (*word, low.wrapping_add(64 * n as i64));
                        let set = (0..64).filter(move |bit| word >> bit & 1 == 1);
                        set.map(move |bit| first.wrapping_add(bit))
                    };
                    words.iter().enumerate().flat_map(bits).collect()
                })
            }
            Keys::Set(set) => (set.len() <= most).then(|| set.iter().copied().collect()),
        }
    }

    pub fn passes(&self, raw: Raw) -> bool {
        let key = match raw {
            Raw::Integer(i) => i,
            Raw::Date(d) => i64::from(d),
            // NULL equals nothing.
            _ => return false,
        };
        let passes = match &*self.keys.borrow() {
            Keys::Any => return true,
            Keys::Bits(low, bits) => key.checked_sub(*low).is_some_and(|at| {
                let word = usize::try_from(at / 64).ok().and_then(|i| bits.get(i));
                at >= 0 && word.is_some_and(|word| word >> (at % 64) & 1 == 1)
            }),
            Keys::Set(set) => set.contains(&key),
        };
        let seen = self.seen.get() + 1;
        self.seen.set(seen);
        self.dropped.set(self.dropped.get() + u32::from(!passes));
        if seen == Self::TRIAL {
            if self.dropped.get() < seen / 8 {
                *self.keys.borrow_mut() = Keys::Any;
            }
        } else if seen > Self::TRIAL {
            self.seen.set(Self::TRIAL + 1);
            self.dropped.set(0);
        }
        passes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_listed_keys_pass() {
        let far = [i64::MIN, -3, 0, i64::MAX];
        for list in [&[][..], &[5], &[1, 2, 70, 200], &far] {
            let sieve = Sieve::default();
            let values: Vec<_> = list.iter().map(|i| Value::Integer(*i)).collect();
            sieve.fill(values.iter());
            for key in (-10..300).chain(far) {
                assert_eq!(sieve.passes(Raw::Integer(key)), list.contains(&key), "{key} {list:?}");
            }
            assert!(!sieve.passes(Raw::Null));
            assert_eq!(sieve.keys(list.len()).map(|k| k.len()), Some(list.len()));
            assert!(sieve.keys(4).unwrap().iter().all(|key| list.contains(key)));
            assert!(list.is_empty() || sieve.keys(list.len() - 1).is_none());
        }
    }

    #[test]
    fn a_sieve_that_drops_little_gives_up() {
        let sieve = Sieve::default();
        let values: Vec<_> = (0..100).map(Value::Integer).collect();
        sieve.fill(values.iter());
        for i in 0..5000 {
            assert!(sieve.passes(Raw::Integer(i % 100)));
        }
        assert!(sieve.passes(Raw::Integer(1000)));
    }
}
