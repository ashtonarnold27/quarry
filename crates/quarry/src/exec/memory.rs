//! Keeps count of the memory that a query holds, so that one that wants too
//! much ends with an error and not with the whole process.

use std::cell::Cell;
use std::rc::Rc;

use super::Ctx;
use crate::error::{Result, fail};
use crate::value::Value;

/// What all operators of a query hold together, in bytes.
#[derive(Clone, Debug, Default)]
pub struct Meter(Rc<Cell<u64>>);

/// The share of one operator. It is given back when the operator starts again
/// or is dropped.
#[derive(Debug, Default)]
pub struct Held {
    bytes: u64,
    meter: Option<Meter>,
}

/// About what a row takes. A text that several rows share counts for each.
pub fn size(row: &[Value]) -> u64 {
    let texts: usize = row.iter().map(|v| if let Value::Text(t) = v { t.len() } else { 0 }).sum();
    (size_of::<Vec<Value>>() + size_of_val(row) + texts) as u64
}

impl Held {
    pub fn row(&mut self, ctx: &Ctx, row: &[Value]) -> Result<()> {
        self.bytes(ctx, size(row))
    }

    pub fn bytes(&mut self, ctx: &Ctx, bytes: u64) -> Result<()> {
        let meter = self.meter.get_or_insert_with(|| ctx.meter.clone());
        self.bytes += bytes;
        let all = meter.0.get() + bytes;
        meter.0.set(all);
        if all > ctx.options.max_memory {
            let limit = ctx.options.max_memory >> 20;
            fail!(Interrupted, "the query needs more than {limit} MB of memory");
        }
        Ok(())
    }

    pub fn release(&mut self) {
        if let Some(meter) = &self.meter {
            meter.0.set(meter.0.get() - std::mem::take(&mut self.bytes));
        }
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        self.release();
    }
}
