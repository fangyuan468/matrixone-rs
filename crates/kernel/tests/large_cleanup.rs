mod common;
#[path = "common/physical.rs"]
#[allow(dead_code)]
mod physical;

use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};
#[cfg(not(feature = "rocks-sql"))]
use redb::{ReadableDatabase, TableDefinition};
use std::fmt::Write;

#[cfg(not(feature = "rocks-sql"))]
const ROWS: TableDefinition<&str, &[u8]> = TableDefinition::new("rows_v1");
#[cfg(not(feature = "rocks-sql"))]
const INDEXES: TableDefinition<&str, u8> = TableDefinition::new("secondary_indexes_v1");

#[test]
fn cleanup_large_object_ranges_preserves_transactions_and_neighbors() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE DATABASE big",
        "CREATE DATABASE big2",
        "CREATE TABLE big.t(id INT PRIMARY KEY, a INT, UNIQUE KEY ua(a), KEY ka(a))",
        "CREATE TABLE big.t0(id INT PRIMARY KEY, a INT UNIQUE)",
        "CREATE TABLE big.wide(id INT PRIMARY KEY, value VARCHAR(20000))",
        "CREATE TABLE big2.t(id INT PRIMARY KEY, a INT UNIQUE)",
        "INSERT INTO big.t VALUES(1,1)",
        "INSERT INTO big.t0 VALUES(1,7)",
        "INSERT INTO big2.t VALUES(1,8)",
    ] {
        sql(&mut session, statement);
    }
    drop(session);
    fixture.engine.take();

    // Seed valid rows and index entries beyond the materialized scan limit
    // without using the INSERT/write-set budget exercised by cleanup.
    #[cfg(feature = "rocks-sql")]
    {
        let db = physical::open(&fixture.path);
        let mut batch = rocksdb::WriteBatch::default();
        let wide = "x".repeat(17_000);
        for id in 1_i64..=1_000 {
            let identity = format!("{:016x}", (id as u64) ^ (1 << 63));
            let row = serde_json::to_vec(&[Cell::Int(id), Cell::Text(wide.clone())]).unwrap();
            batch.put(
                physical::key("rows_v1", format!("big.wide/{identity}").as_bytes()),
                row,
            );
        }
        for id in 2_i64..=100_001 {
            let identity = format!("{:016x}", (id as u64) ^ (1 << 63));
            let row = serde_json::to_vec(&[Cell::Int(id), Cell::Int(id)]).unwrap();
            batch.put(
                physical::key("rows_v1", format!("big.t/{identity}").as_bytes()),
                row,
            );
            let encoded = serde_json::to_vec(&[Cell::Int(id)]).unwrap().iter().fold(
                String::new(),
                |mut output, byte| {
                    write!(&mut output, "{byte:02x}").unwrap();
                    output
                },
            );
            for index in ["ua", "ka"] {
                batch.put(
                    physical::key(
                        "secondary_indexes_v1",
                        format!("big.t/{index}/{encoded}/{identity}").as_bytes(),
                    ),
                    [1u8],
                );
            }
        }
        db.write(batch).unwrap();
    }
    #[cfg(not(feature = "rocks-sql"))]
    {
        let database = redb::Database::open(fixture.path.join("mors.redb")).unwrap();
        let tx = database.begin_write().unwrap();
        {
            let mut rows = tx.open_table(ROWS).unwrap();
            let mut indexes = tx.open_table(INDEXES).unwrap();
            let wide = "x".repeat(17_000);
            for id in 1_i64..=1_000 {
                let identity = format!("{:016x}", (id as u64) ^ (1 << 63));
                let row = serde_json::to_vec(&[Cell::Int(id), Cell::Text(wide.clone())]).unwrap();
                rows.insert(format!("big.wide/{identity}").as_str(), row.as_slice())
                    .unwrap();
            }
            for id in 2_i64..=100_001 {
                let identity = format!("{:016x}", (id as u64) ^ (1 << 63));
                let row = serde_json::to_vec(&[Cell::Int(id), Cell::Int(id)]).unwrap();
                rows.insert(format!("big.t/{identity}").as_str(), row.as_slice())
                    .unwrap();
                let encoded = serde_json::to_vec(&[Cell::Int(id)]).unwrap().iter().fold(
                    String::new(),
                    |mut output, byte| {
                        write!(&mut output, "{byte:02x}").unwrap();
                        output
                    },
                );
                for index in ["ua", "ka"] {
                    indexes
                        .insert(format!("big.t/{index}/{encoded}/{identity}").as_str(), 1)
                        .unwrap();
                }
            }
        }
        tx.commit().unwrap();
        drop(database);
    }
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut session = fixture.session();
    // ADR 0120 streams ordinary SELECT input and bounds the final response;
    // these projections fit that response budget despite their stored size.
    assert_eq!(sql(&mut session, "SELECT * FROM big.t").rows.len(), 100_001);
    assert_eq!(
        sql(&mut session, "SELECT id FROM big.wide").rows.len(),
        1_000
    );

    sql(&mut session, "BEGIN");
    sql(&mut session, "DROP INDEX ka ON big.t");
    sql(&mut session, "ROLLBACK");
    assert_eq!(sql(&mut session, "SHOW INDEX FROM big.t").rows.len(), 3);

    sql(&mut session, "BEGIN");
    sql(&mut session, "TRUNCATE big.t");
    assert!(sql(&mut session, "SELECT id FROM big.t").rows.is_empty());
    sql(&mut session, "ROLLBACK");
    assert_eq!(
        sql(&mut session, "SELECT id FROM big.t WHERE id=1")
            .rows
            .len(),
        1
    );

    sql(&mut session, "BEGIN");
    sql(&mut session, "DROP TABLE big.t");
    assert!(session.execute("SELECT id FROM big.t", &[], false).is_err());
    sql(&mut session, "ROLLBACK");
    assert_eq!(
        sql(&mut session, "SELECT id FROM big.t WHERE id=1")
            .rows
            .len(),
        1
    );

    sql(&mut session, "BEGIN");
    sql(&mut session, "DROP TABLE big.wide");
    sql(&mut session, "ROLLBACK");
    assert_eq!(
        sql(&mut session, "SELECT id FROM big.wide WHERE id=1")
            .rows
            .len(),
        1
    );

    sql(&mut session, "BEGIN");
    sql(&mut session, "DROP DATABASE big");
    sql(&mut session, "ROLLBACK");
    assert_eq!(
        sql(&mut session, "SELECT id FROM big.t WHERE id=1")
            .rows
            .len(),
        1
    );
    assert_eq!(
        session
            .execute("INSERT INTO big.t VALUES(100002,1)", &[], false)
            .unwrap_err()
            .code,
        1062
    );

    sql(&mut session, "DROP INDEX ka ON big.t");
    drop(session);
    fixture.engine.take();
    #[cfg(feature = "rocks-sql")]
    {
        let keys = physical::table_keys::<u8>(&fixture.path, "secondary_indexes_v1");
        assert_eq!(
            keys.iter()
                .filter(|key| key.starts_with("big.t/ka/"))
                .count(),
            0
        );
        assert_eq!(
            keys.iter()
                .filter(|key| key.starts_with("big.t/ua/"))
                .count(),
            100_001
        );
    }
    #[cfg(not(feature = "rocks-sql"))]
    {
        let database = redb::Database::open(fixture.path.join("mors.redb")).unwrap();
        let read = database.begin_read().unwrap();
        let indexes = read.open_table(INDEXES).unwrap();
        assert_eq!(indexes.range("big.t/ka/".."big.t/ka0").unwrap().count(), 0);
        assert_eq!(
            indexes.range("big.t/ua/".."big.t/ua0").unwrap().count(),
            100_001
        );
        drop((indexes, read, database));
    }

    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut session = fixture.session();
    sql(&mut session, "TRUNCATE big.t");
    sql(&mut session, "INSERT INTO big.t VALUES(1,1)");
    sql(&mut session, "DROP TABLE big.t");
    assert_eq!(
        sql(&mut session, "SELECT a FROM big.t0 WHERE id=1").rows,
        vec![vec![Cell::Int(7)]]
    );
    sql(&mut session, "DROP DATABASE big");
    assert_eq!(
        sql(&mut session, "SELECT a FROM big2.t WHERE id=1").rows,
        vec![vec![Cell::Int(8)]]
    );
    sql(&mut session, "CREATE DATABASE big");
    sql(
        &mut session,
        "CREATE TABLE big.wide(id INT PRIMARY KEY, value VARCHAR(20000))",
    );
    assert!(sql(&mut session, "SELECT id FROM big.wide").rows.is_empty());
}
