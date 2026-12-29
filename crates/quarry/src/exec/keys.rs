//! Hash tables of rows of values, and keys for sorting.

use std::hash::{Hash, Hasher};

use crate::codec::encode_key;
use crate::error::Result;
use crate::exec::eval::Env;
use crate::plan::Scalar;
use crate::util::{FastHasher, FastMap};
use crate::value::Value;

/// Gives each different key a number, counting from 0.
///
/// All keys lie in one long list, so that looking one up allocates nothing.
#[derive(Default)]
pub struct KeyTable {
    width: usize,
    keys: Vec<Value>,
    /// The newest key for each hash, and for each key the one before it with
    /// the same hash.
    heads: FastMap<u64, u32>,
    before: Vec<u32>,
}

const NONE: u32 = u32::MAX;

fn hash(key: &[Value]) -> u64 {
    let mut hasher = FastHasher::default();
    key.iter().for_each(|value| value.hash(&mut hasher));
    hasher.finish()
}

impl KeyTable {
    pub fn new(width: usize) -> Self {
        Self { width, ..Self::default() }
    }

    pub fn len(&self) -> usize {
        self.before.len()
    }

    pub fn key(&self, index: usize) -> &[Value] {
        &self.keys[index * self.width..(index + 1) * self.width]
    }

    fn search(&self, hash: u64, key: &[Value]) -> Option<usize> {
        let mut at = *self.heads.get(&hash)?;
        while at != NONE {
            if self.key(at as usize) == key {
                return Some(at as usize);
            }
            at = self.before[at as usize];
        }
        None
    }

    pub fn find(&self, key: &[Value]) -> Option<usize> {
        self.search(hash(key), key)
    }

    /// The number of a key, and whether it is new. Empties `key` if so.
    pub fn insert(&mut self, key: &mut Vec<Value>) -> (usize, bool) {
        let hash = hash(key);
        if let Some(index) = self.search(hash, key) {
            return (index, false);
        }
        let index = self.len();
        self.keys.append(key);
        self.before.push(self.heads.insert(hash, index as u32).unwrap_or(NONE));
        (index, true)
    }
}

/// Evaluates expressions into a list that is used again and again.
pub fn eval_into(
    out: &mut Vec<Value>,
    exprs: &[Scalar],
    row: &[Value],
    env: &dyn Env,
) -> Result<()> {
    out.clear();
    for expr in exprs {
        out.push(expr.eval(row, env)?);
    }
    Ok(())
}

/// How to sort by one expression.
pub struct SortBy {
    pub expr: Scalar,
    pub descending: bool,
    pub nulls_first: bool,
}

/// Turns the sort keys of a row into bytes that compare the right way round,
/// so that sorting compares nothing but bytes.
pub fn sort_bytes(keys: &[SortBy], row: &[Value], env: &dyn Env) -> Result<Vec<u8>> {
    let mut bytes = Vec::with_capacity(keys.len() * 10);
    for key in keys {
        let value = key.expr.eval(row, env)?;
        if value.is_null() {
            bytes.push(if key.nulls_first { 0 } else { 2 });
            continue;
        }
        let start = bytes.len();
        encode_key(&mut bytes, &value);
        if key.descending {
            // The first byte says that there is a value. It stays.
            bytes[start + 1..].iter_mut().for_each(|b| *b = !*b);
        }
    }
    Ok(bytes)
}
