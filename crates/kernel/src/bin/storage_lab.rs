//! Component experiment, not a SQL server or MO-compatible storage format.
use redb::{Database, Durability, ReadableDatabase, ReadableTable, TableDefinition};
use rusqlite::Connection;
use serde_json::json;
use std::{error::Error, io::Write, path::Path, time::Instant};

type Result<T> = std::result::Result<T, Box<dyn Error>>;
const ACCOUNTS: u64 = 10_000;
const INITIAL: u64 = 10_000;
const TABLE: TableDefinition<u64, u64> = TableDefinition::new("accounts");

enum Store {
    Redb(Database),
    Sqlite(Connection),
}

impl Store {
    fn open(backend: &str, dir: &Path) -> Result<Self> {
        std::fs::create_dir_all(dir)?;
        match backend {
            "redb" => Ok(Self::Redb(
                Database::builder()
                    .set_cache_size(8 * 1024 * 1024)
                    .create(dir.join("data.redb"))?,
            )),
            "sqlite" => {
                let db = Connection::open(dir.join("data.sqlite"))?;
                db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL;
                    PRAGMA fullfsync=ON; PRAGMA checkpoint_fullfsync=ON;
                    PRAGMA cache_size=-8192; PRAGMA temp_store=FILE;
                    PRAGMA wal_autocheckpoint=1000;
                    CREATE TABLE IF NOT EXISTS accounts(id INTEGER PRIMARY KEY, balance INTEGER NOT NULL);")?;
                let mode: String = db.query_row("PRAGMA journal_mode", [], |r| r.get(0))?;
                let sync: i64 = db.query_row("PRAGMA synchronous", [], |r| r.get(0))?;
                assert_eq!(mode, "wal");
                assert_eq!(sync, 2);
                Ok(Self::Sqlite(db))
            }
            _ => Err("unknown backend".into()),
        }
    }

    fn seed(&mut self) -> Result<()> {
        match self {
            Self::Redb(db) => {
                let mut tx = db.begin_write()?;
                tx.set_durability(Durability::Immediate)?;
                {
                    let mut t = tx.open_table(TABLE)?;
                    for id in 0..ACCOUNTS {
                        t.insert(id, INITIAL)?;
                    }
                }
                tx.commit()?;
            }
            Self::Sqlite(db) => {
                let tx = db.transaction()?;
                {
                    let mut stmt = tx.prepare("INSERT OR REPLACE INTO accounts VALUES(?1,?2)")?;
                    for id in 0..ACCOUNTS {
                        stmt.execute((i64::try_from(id)?, i64::try_from(INITIAL)?))?;
                    }
                }
                tx.commit()?;
            }
        }
        Ok(())
    }

    // Kill checkpoints are after debit, after both writes, or after durable commit.
    fn transfer(&mut self, checkpoint: &str, commit: bool) -> Result<()> {
        match self {
            Self::Redb(db) => {
                let mut tx = db.begin_write()?;
                tx.set_durability(Durability::Immediate)?;
                {
                    let mut t = tx.open_table(TABLE)?;
                    let a = t.get(0)?.ok_or("missing debit account")?.value();
                    let b = t.get(1)?.ok_or("missing credit account")?.value();
                    t.insert(0, a.checked_sub(1).ok_or("insufficient funds")?)?;
                    pause_at(checkpoint, "half-write");
                    t.insert(1, b + 1)?;
                }
                pause_at(checkpoint, "pre-commit");
                if commit {
                    tx.commit()?;
                } else {
                    tx.abort()?;
                }
            }
            Self::Sqlite(db) => {
                let tx = db.transaction()?;
                assert_eq!(
                    tx.execute(
                        "UPDATE accounts SET balance=balance-1 WHERE id=0 AND balance>0",
                        []
                    )?,
                    1
                );
                pause_at(checkpoint, "half-write");
                assert_eq!(
                    tx.execute("UPDATE accounts SET balance=balance+1 WHERE id=1", [])?,
                    1
                );
                pause_at(checkpoint, "pre-commit");
                if commit {
                    tx.commit()?;
                } else {
                    tx.rollback()?;
                }
            }
        }
        pause_at(checkpoint, "post-commit");
        Ok(())
    }

    fn balances(&self) -> Result<Vec<(u64, u64)>> {
        match self {
            Self::Redb(db) => {
                let tx = db.begin_read()?;
                let t = tx.open_table(TABLE)?;
                t.iter()?
                    .map(|r| {
                        let (k, v) = r?;
                        Ok((k.value(), v.value()))
                    })
                    .collect()
            }
            Self::Sqlite(db) => {
                let mut stmt = db.prepare("SELECT id,balance FROM accounts ORDER BY id")?;
                Ok(stmt
                    .query_map([], |r| {
                        Ok((
                            u64::from(r.get::<_, u32>(0)?),
                            u64::from(r.get::<_, u32>(1)?),
                        ))
                    })?
                    .collect::<rusqlite::Result<_>>()?)
            }
        }
    }

    fn check(&self, transfers: u64) -> Result<()> {
        let rows = self.balances()?;
        assert_eq!(rows.len(), ACCOUNTS as usize);
        for (expected_id, (id, balance)) in rows.into_iter().enumerate() {
            assert_eq!(id, expected_id as u64);
            let expected = match id {
                0 => INITIAL - transfers,
                1 => INITIAL + transfers,
                _ => INITIAL,
            };
            assert_eq!(balance, expected, "account {id}");
        }
        Ok(())
    }

    fn point_reads(&self, count: u64) -> Result<u64> {
        let mut checksum = 0u64;
        // Both reuse one read snapshot and a prepared lookup where applicable.
        match self {
            Self::Redb(db) => {
                let tx = db.begin_read()?;
                let t = tx.open_table(TABLE)?;
                for i in 0..count {
                    checksum += t.get((i * 7919) % ACCOUNTS)?.ok_or("missing key")?.value();
                }
            }
            Self::Sqlite(db) => {
                let tx = db.unchecked_transaction()?;
                {
                    let mut stmt = tx.prepare("SELECT balance FROM accounts WHERE id=?1")?;
                    for i in 0..count {
                        checksum += u64::from(
                            stmt.query_row([i64::try_from((i * 7919) % ACCOUNTS)?], |r| {
                                r.get::<_, u32>(0)
                            })?,
                        );
                    }
                }
                tx.rollback()?;
            }
        }
        Ok(checksum)
    }

    fn snapshot_check(&mut self, dir: &Path) -> Result<()> {
        match self {
            Self::Redb(db) => {
                let read = db.begin_read()?;
                let table = read.open_table(TABLE)?;
                assert_eq!(table.get(0)?.unwrap().value(), INITIAL);
                let tx = db.begin_write()?;
                {
                    tx.open_table(TABLE)?.insert(0, INITIAL - 1)?;
                }
                tx.commit()?;
                assert_eq!(table.get(0)?.unwrap().value(), INITIAL);
                drop(table);
                drop(read);
                assert_eq!(
                    db.begin_read()?.open_table(TABLE)?.get(0)?.unwrap().value(),
                    INITIAL - 1
                );
            }
            Self::Sqlite(db) => {
                let mut reader = Connection::open(dir.join("data.sqlite"))?;
                let tx = reader.transaction()?;
                let get = |conn: &Connection| -> Result<u64> {
                    Ok(u64::from(conn.query_row(
                        "SELECT balance FROM accounts WHERE id=0",
                        [],
                        |r| r.get::<_, u32>(0),
                    )?))
                };
                assert_eq!(get(&tx)?, INITIAL);
                db.execute("UPDATE accounts SET balance=balance-1 WHERE id=0", [])?;
                assert_eq!(get(&tx)?, INITIAL);
                tx.rollback()?;
                assert_eq!(get(&reader)?, INITIAL - 1);
            }
        }
        self.seed()?;
        self.check(0)
    }
}

fn pause_at(requested: &str, stage: &str) {
    if requested == stage {
        println!("READY {stage}");
        std::io::stdout().flush().unwrap();
        loop {
            std::thread::park();
        }
    }
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 4 {
        return Err(
            "usage: storage-lab redb|sqlite seed|check|crash|bench|idle DIR [stage|transfers]"
                .into(),
        );
    }
    let backend = &args[1];
    let op = &args[2];
    let dir = Path::new(&args[3]);
    let mut db = Store::open(backend, dir)?;
    match op.as_str() {
        "seed" => {
            db.seed()?;
            db.check(0)?;
        }
        "check" => {
            db.check(args.get(4).ok_or("missing transfer count")?.parse()?)?;
        }
        "crash" => {
            db.transfer(args.get(4).ok_or("missing kill stage")?, true)?;
        }
        "idle" => {
            db.check(0)?;
            pause_at("idle", "idle");
        }
        "bench" => {
            let start = Instant::now();
            db.seed()?;
            let seed_us = start.elapsed().as_micros();
            db.transfer("", false)?;
            db.check(0)?;
            db.snapshot_check(dir)?;
            let start = Instant::now();
            for _ in 0..200 {
                db.transfer("", true)?;
            }
            let transfer_us = start.elapsed().as_micros();
            db.check(200)?;
            let start = Instant::now();
            let checksum = db.point_reads(20_000)?;
            let point_read_us = start.elapsed().as_micros();
            assert_eq!(checksum, 20_000 * INITIAL);
            let start = Instant::now();
            let rows = db.balances()?;
            let scan_us = start.elapsed().as_micros();
            assert_eq!(rows.iter().map(|(_, b)| b).sum::<u64>(), ACCOUNTS * INITIAL);
            println!(
                "{}",
                json!({"backend": backend, "accounts": ACCOUNTS,
                "seed_us": seed_us, "transfers": 200, "transfer_us": transfer_us,
                "point_reads": 20000, "point_read_us": point_read_us, "scan_us": scan_us,
                "rollback": "passed", "snapshot": "passed", "cache_budget_bytes": 8388608,
                "sqlite_version": rusqlite::version(), "durability": if backend == "redb" {
                    "Immediate (COW)" } else { "WAL synchronous=FULL fullfsync=ON (macOS)" }})
            );
        }
        _ => return Err("unknown operation".into()),
    }
    Ok(())
}
