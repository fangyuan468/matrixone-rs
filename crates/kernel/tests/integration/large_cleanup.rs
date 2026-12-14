use crate::common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};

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
    // Column inserts publish rows and secondary entries together. The wide
    // values are loaded in windows; cleanup still sees the committed tables.
    sql(
        &mut session,
        "INSERT INTO big.t SELECT result, result FROM generate_series(2,100001,1) g",
    );
    for start in (1..=1000).step_by(250) {
        let end = (start + 249).min(1000);
        sql(
            &mut session,
            &format!(
                "INSERT INTO big.wide SELECT result, REPEAT('x',17000) FROM generate_series({start},{end},1) g"
            ),
        );
    }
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
    {
        let keys = crate::common::physical::table_keys::<u8>(&fixture.path, "secondary_indexes_v1");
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
