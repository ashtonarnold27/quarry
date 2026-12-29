//! A database on a disk whose power can be cut at any write.

use quarry::storage::file::SimDisk;
use quarry::storage::pager::PagerOptions;
use quarry::storage::wal::{FRAME, Recovery};
use quarry::util::Rng;
use quarry::{Connection, Database, Result, Value};
use wasm_bindgen::prelude::*;

use crate::fail;
use crate::json::{Json, object};

/// Moves money between accounts, one transaction after the other, until the
/// power fails.
#[wasm_bindgen]
pub struct CrashLab {
    disk: SimDisk,
    /// None while the power is off.
    connection: Option<Connection>,
    /// Whether a commit waits until the disk has everything.
    sync: bool,
    rng: Rng,
    /// Transactions that were reported as done.
    reported: i64,
}

fn number(connection: &mut Connection, sql: &str) -> Result<i64> {
    Ok(match connection.query(sql)?.first().map(|row| &row[0]) {
        Some(Value::Integer(i)) => *i,
        _ => 0,
    })
}

impl CrashLab {
    fn start(sync: bool, seed: u64) -> Result<Self> {
        let disk = SimDisk::default();
        // The accounts are on the disk for certain, whatever comes after.
        let mut connection = open(&disk, true)?.0;
        connection.execute(
            "CREATE TABLE accounts (id INTEGER PRIMARY KEY, balance INTEGER NOT NULL);
             CREATE TABLE transfers (id INTEGER PRIMARY KEY, sender INTEGER, receiver INTEGER, amount INTEGER);
             CREATE INDEX by_sender ON transfers (sender);
             INSERT INTO accounts SELECT n, 100 FROM generate_series(1, 6) AS n;
             CHECKPOINT",
        )?;
        drop(connection);
        let connection = Some(open(&disk, sync)?.0);
        Ok(Self { disk, connection, sync, rng: Rng::new(seed), reported: 0 })
    }

    fn step(&mut self) -> Result<Json> {
        let Some(connection) = &mut self.connection else { return Ok(Json::Null) };
        let sender = 1 + self.rng.below(6) as i64;
        let receiver = 1 + (sender + self.rng.below(5) as i64) % 6;
        let amount = 1 + self.rng.below(20) as i64;
        let result = connection.execute(&format!(
            "BEGIN;
             UPDATE accounts SET balance = balance - {amount} WHERE id = {sender};
             UPDATE accounts SET balance = balance + {amount} WHERE id = {receiver};
             INSERT INTO transfers (sender, receiver, amount) VALUES ({sender}, {receiver}, {amount});
             COMMIT"
        ));
        self.reported += i64::from(result.is_ok());
        Ok(object! {
            sender: sender as f64,
            receiver: receiver as f64,
            amount: amount as f64,
            done: result.is_ok(),
        })
    }

    fn state(&mut self) -> Result<Json> {
        let unsynced = self.disk.unsynced_bytes();
        let Some(connection) = &mut self.connection else {
            return Ok(
                object! { power: false, reported: self.reported as f64, unsynced: unsynced },
            );
        };
        let balances = connection.query("SELECT balance FROM accounts ORDER BY id")?;
        let transfers = number(connection, "SELECT count(*) FROM transfers")?;
        let frames = connection.database().pager().list_wal(0)?;
        let frames = frames.iter().map(|(page, commit, last)| {
            Json::List(vec![(*page).into(), (*commit).into(), (*last).into()])
        });
        Ok(object! {
            power: true,
            reported: self.reported as f64,
            unsynced: unsynced,
            balances: Json::list(balances.iter().map(|row| Json::from(&row[0]))),
            transfers: transfers as f64,
            frames: Json::list(frames),
        })
    }

    /// Lets one more transaction run into the loss of power.
    fn cut(&mut self, after: u32) -> Result<Json> {
        self.disk.cut_power_after(after.into());
        let last = self.step()?;
        self.connection = None;
        Ok(last)
    }

    /// Turns the power on again and lets the database look at what is left.
    fn recover(&mut self) -> Result<Json> {
        self.disk = self.disk.crash(self.rng.next_u64());
        let found = self.disk.files().1.len()?;
        let (connection, recovery) = open(&self.disk, self.sync)?;
        let database = connection.database().clone();
        let check = database.check().err().map(|e| e.to_string());
        let connection = self.connection.insert(connection);
        let transfers = number(connection, "SELECT count(*) FROM transfers")?;
        let total = number(connection, "SELECT sum(balance) FROM accounts")?;
        let lost = (self.reported - transfers).max(0);
        // Commits that reached the disk, although nobody was told.
        let unreported = (transfers - self.reported).max(0);
        self.reported = transfers;
        Ok(object! {
            commits: recovery.commits,
            frames: recovery.frames,
            discarded: recovery.discarded.div_ceil(FRAME as u64),
            bytes: found,
            transfers: transfers as f64,
            lost: lost as f64,
            unreported: unreported as f64,
            total: total as f64,
            damage: check,
        })
    }
}

fn open(disk: &SimDisk, sync: bool) -> Result<(Connection, Recovery)> {
    let (file, wal) = disk.files();
    let options = PagerOptions { sync, ..PagerOptions::default() };
    let database = Database::open_on(file, wal, options)?;
    Ok((database.connect(), database.recovery()))
}

#[wasm_bindgen]
impl CrashLab {
    #[wasm_bindgen(constructor)]
    pub fn new(sync: bool, seed: u32) -> std::result::Result<Self, JsError> {
        Self::start(sync, seed.into()).map_err(|e| fail(&e))
    }

    /// Runs one transfer.
    pub fn transfer(&mut self) -> std::result::Result<String, JsError> {
        self.step().map(|j| j.to_string()).map_err(|e| fail(&e))
    }

    /// Accounts, the log and what is not on the disk yet.
    pub fn look(&mut self) -> std::result::Result<String, JsError> {
        self.state().map(|j| j.to_string()).map_err(|e| fail(&e))
    }

    /// Cuts the power after this many writes of the next transfer.
    pub fn crash(&mut self, after: u32) -> std::result::Result<String, JsError> {
        self.cut(after).map(|j| j.to_string()).map_err(|e| fail(&e))
    }

    /// Turns the power on again.
    pub fn restart(&mut self) -> std::result::Result<String, JsError> {
        self.recover().map(|j| j.to_string()).map_err(|e| fail(&e))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waiting_for_the_disk_keeps_every_transfer() {
        let (mut lost, mut damaged) = (false, false);
        for seed in 0..40 {
            for sync in [true, false] {
                let mut lab = CrashLab::start(sync, seed).unwrap();
                for _ in 0..5 {
                    lab.step().unwrap();
                }
                lab.cut(seed as u32 % 4).unwrap();
                let result = lab.recover().unwrap().to_string();
                let is_lost = !result.contains("\"lost\":0,");
                let is_damaged = !result.contains("\"damage\":null");
                // Even without waiting, what is left is always whole.
                assert!(result.contains("\"total\":600"), "{result}");
                if sync {
                    assert!(!is_lost && !is_damaged, "{result}");
                } else {
                    lost |= is_lost;
                    damaged |= is_damaged;
                }
                lab.state().unwrap();
            }
        }
        assert!(lost && !damaged);
    }
}
