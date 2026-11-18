mod common;

use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};

#[test]
fn values_and_set_skip_stored_and_batch_conflicts() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE t(id INT PRIMARY KEY,u INT UNIQUE,v INT)",
    );
    sql(&mut session, "INSERT INTO t VALUES(1,10,100),(2,20,200)");
    assert_eq!(
        sql(
            &mut session,
            "INSERT IGNORE INTO t VALUES(1,30,999),(3,30,300),(3,40,999),(4,20,400),(5,50,500),(5,50,999),(6,10,999)",
        )
        .affected,
        2
    );
    assert_eq!(
        sql(&mut session, "INSERT IGNORE INTO t SET id=2,u=60,v=999",).affected,
        0
    );
    assert_eq!(
        sql(&mut session, "INSERT IGNORE INTO t SET id=7,u=70,v=700",).affected,
        1
    );
    assert_eq!(
        sql(&mut session, "SELECT id,u,v FROM t ORDER BY id").rows,
        vec![
            vec![Cell::Int(1), Cell::Int(10), Cell::Int(100)],
            vec![Cell::Int(2), Cell::Int(20), Cell::Int(200)],
            vec![Cell::Int(3), Cell::Int(30), Cell::Int(300)],
            vec![Cell::Int(5), Cell::Int(50), Cell::Int(500)],
            vec![Cell::Int(7), Cell::Int(70), Cell::Int(700)],
        ]
    );

    let error = session
        .execute(
            "INSERT IGNORE INTO t VALUES(8,80,800) ON DUPLICATE KEY UPDATE v=90",
            &[],
            false,
        )
        .unwrap_err();
    assert_ne!(error.code, 0);

    sql(&mut session, "CREATE TABLE plain(v INT)");
    assert_eq!(
        sql(&mut session, "INSERT IGNORE INTO plain VALUES(1),(1)").affected,
        2
    );

    sql(
        &mut session,
        "CREATE TABLE required(id INT PRIMARY KEY,v INT NOT NULL)",
    );
    let error = session
        .execute(
            "INSERT IGNORE INTO required VALUES(1,1),(2,NULL)",
            &[],
            false,
        )
        .unwrap_err();
    assert_eq!((error.code, error.state), (3819, "HY000"));
    assert!(sql(&mut session, "SELECT * FROM required").rows.is_empty());
    assert_eq!(
        session
            .execute("INSERT IGNORE INTO required VALUES(1)", &[], false)
            .unwrap_err()
            .code,
        1136
    );
}

#[test]
fn unique_nulls_and_persistent_indexes_share_the_ignore_path() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE implicit_pk(u INT UNIQUE,v INT)");
    assert_eq!(
        sql(
            &mut session,
            "INSERT IGNORE INTO implicit_pk VALUES(1,10),(NULL,20),(1,99),(NULL,30),(2,40),(2,99)",
        )
        .affected,
        4
    );
    assert_eq!(
        sql(&mut session, "SELECT u,v FROM implicit_pk ORDER BY v",).rows,
        vec![
            vec![Cell::Int(1), Cell::Int(10)],
            vec![Cell::Null, Cell::Int(20)],
            vec![Cell::Null, Cell::Int(30)],
            vec![Cell::Int(2), Cell::Int(40)],
        ]
    );

    drop(session);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut session = fixture.session();
    assert_eq!(
        sql(
            &mut session,
            "INSERT IGNORE INTO implicit_pk VALUES(1,100),(2,200),(NULL,50)",
        )
        .affected,
        1
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT v FROM implicit_pk WHERE u IS NULL ORDER BY v"
        )
        .rows,
        vec![
            vec![Cell::Int(20)],
            vec![Cell::Int(30)],
            vec![Cell::Int(50)],
        ]
    );
}

#[test]
fn ignored_rows_consume_sequences_and_rollback_preserves_autonomous_high_water() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE auto_ids(id INT AUTO_INCREMENT PRIMARY KEY,u INT UNIQUE,v INT)",
    );
    sql(
        &mut session,
        "INSERT INTO auto_ids VALUES(NULL,1,10),(NULL,2,20)",
    );
    assert_eq!(
        sql(
            &mut session,
            "INSERT IGNORE INTO auto_ids VALUES(NULL,1,99),(NULL,3,30),(10,10,100),(NULL,3,99),(NULL,NULL,50)",
        )
        .affected,
        3
    );
    assert_eq!(
        sql(&mut session, "SELECT id,u FROM auto_ids ORDER BY id").rows,
        vec![
            vec![Cell::Int(1), Cell::Int(1)],
            vec![Cell::Int(2), Cell::Int(2)],
            vec![Cell::Int(4), Cell::Int(3)],
            vec![Cell::Int(10), Cell::Int(10)],
            vec![Cell::Int(12), Cell::Null],
        ]
    );
    assert_eq!(
        sql(
            &mut session,
            "INSERT IGNORE INTO auto_ids VALUES(NULL,3,999)",
        )
        .affected,
        0
    );
    sql(&mut session, "INSERT INTO auto_ids(u,v) VALUES(4,40)");
    assert_eq!(
        sql(&mut session, "SELECT id FROM auto_ids WHERE u=4").rows,
        vec![vec![Cell::Int(14)]]
    );

    sql(&mut session, "BEGIN");
    assert_eq!(
        sql(
            &mut session,
            "INSERT IGNORE INTO auto_ids VALUES(NULL,1,999)",
        )
        .affected,
        0
    );
    sql(&mut session, "ROLLBACK");
    sql(&mut session, "INSERT INTO auto_ids(u,v) VALUES(5,50)");
    assert_eq!(
        sql(&mut session, "SELECT id FROM auto_ids WHERE u=5").rows,
        vec![vec![Cell::Int(16)]]
    );

    sql(
        &mut session,
        "CREATE TEMPORARY TABLE temp_ignore(id INT PRIMARY KEY,u INT UNIQUE)",
    );
    assert_eq!(
        sql(
            &mut session,
            "INSERT IGNORE INTO temp_ignore VALUES(1,10),(1,20),(2,10),(2,20),(3,30)",
        )
        .affected,
        3
    );
    sql(&mut session, "BEGIN");
    sql(
        &mut session,
        "INSERT IGNORE INTO temp_ignore VALUES(1,99),(4,40)",
    );
    sql(&mut session, "ROLLBACK");
    assert_eq!(
        sql(&mut session, "SELECT id,u FROM temp_ignore ORDER BY id").rows,
        vec![
            vec![Cell::Int(1), Cell::Int(10)],
            vec![Cell::Int(2), Cell::Int(20)],
            vec![Cell::Int(3), Cell::Int(30)],
        ]
    );

    drop(session);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut session = fixture.session();
    assert_eq!(
        sql(&mut session, "INSERT IGNORE INTO auto_ids VALUES(1,1,999)",).affected,
        0
    );
    sql(&mut session, "INSERT INTO auto_ids(u,v) VALUES(6,60)");
    assert_eq!(
        sql(&mut session, "SELECT id FROM auto_ids WHERE u=6").rows,
        vec![vec![Cell::Int(17)]]
    );
}

#[test]
fn insert_ignore_division_and_prepare_always_store_null() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE division(id INT PRIMARY KEY,a INT,b INT)",
    );
    assert_eq!(
        sql(
            &mut session,
            "INSERT IGNORE INTO division VALUES(1,10/0,10 DIV 0),(2,10%0,6)",
        )
        .affected,
        2
    );
    assert_eq!(
        session
            .execute("INSERT INTO division VALUES(3,10/0,6)", &[], false)
            .unwrap_err()
            .code,
        1365
    );

    sql(
        &mut session,
        "PREPARE ignored FROM 'INSERT IGNORE INTO division VALUES(?,10/?,5)'",
    );
    sql(&mut session, "SET @id=4,@zero=0");
    assert_eq!(
        sql(&mut session, "EXECUTE ignored USING @id,@zero").affected,
        1
    );
    sql(&mut session, "SET @id=5,@zero=2");
    assert_eq!(
        sql(&mut session, "EXECUTE ignored USING @id,@zero").affected,
        1
    );
    sql(
        &mut session,
        "PREPARE strict FROM 'INSERT INTO division VALUES(?,10/?,6)'",
    );
    sql(&mut session, "SET @id=6,@zero=0");
    assert_eq!(
        session
            .execute("EXECUTE strict USING @id,@zero", &[], false)
            .unwrap_err()
            .code,
        1365
    );

    sql(&mut session, "INSERT IGNORE INTO division SELECT 7,10/0,7");
    sql(
        &mut session,
        "INSERT IGNORE INTO division SET id=8,a=10 DIV 0,b=10%0",
    );
    assert_eq!(
        sql(&mut session, "SELECT id,a,b FROM division ORDER BY id").rows,
        vec![
            vec![Cell::Int(1), Cell::Null, Cell::Null],
            vec![Cell::Int(2), Cell::Null, Cell::Int(6)],
            vec![Cell::Int(4), Cell::Null, Cell::Int(5)],
            vec![Cell::Int(5), Cell::Int(5), Cell::Int(5)],
            vec![Cell::Int(7), Cell::Null, Cell::Int(7)],
            vec![Cell::Int(8), Cell::Null, Cell::Null],
        ]
    );
}

#[test]
fn on_duplicate_key_ignore_shares_insert_sources_prepare_and_error_guards() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE t(id INT PRIMARY KEY,u INT UNIQUE,v INT)",
    );
    sql(&mut session, "INSERT INTO t VALUES(1,10,100),(2,20,200)");
    assert_eq!(
        sql(
            &mut session,
            "INSERT INTO t VALUES(1,30,999),(3,30,300),(3,40,999),(4,40,400) ON DUPLICATE KEY IGNORE",
        )
        .affected,
        2
    );
    assert_eq!(
        sql(
            &mut session,
            "INSERT INTO t SET id=2,u=60,v=999 ON DUPLICATE KEY IGNORE",
        )
        .affected,
        0
    );
    assert_eq!(
        sql(
            &mut session,
            "INSERT INTO t SET id=5,u=50,v=500 ON DUPLICATE KEY IGNORE",
        )
        .affected,
        1
    );

    sql(&mut session, "CREATE TABLE source(id INT,u INT,v INT)");
    sql(
        &mut session,
        "INSERT INTO source VALUES(5,50,999),(6,60,600)",
    );
    assert_eq!(
        sql(
            &mut session,
            "INSERT INTO t SELECT id,u,v FROM source ON DUPLICATE KEY IGNORE",
        )
        .affected,
        1
    );
    sql(
        &mut session,
        "PREPARE ignored FROM 'INSERT INTO t VALUES(?,?,?) ON DUPLICATE KEY IGNORE'",
    );
    sql(&mut session, "SET @id=6,@u=60,@v=999");
    assert_eq!(
        sql(&mut session, "EXECUTE ignored USING @id,@u,@v").affected,
        0
    );
    sql(&mut session, "SET @id=7,@u=70,@v=700");
    assert_eq!(
        sql(&mut session, "EXECUTE ignored USING @id,@u,@v").affected,
        1
    );
    sql(&mut session, "DEALLOCATE PREPARE ignored");
    assert_eq!(
        sql(
            &mut session,
            "INSERT INTO t VALUES(8,80,10/0) ON DUPLICATE KEY IGNORE",
        )
        .affected,
        1
    );
    assert_eq!(
        sql(&mut session, "SELECT id,u,v FROM t ORDER BY id").rows,
        vec![
            vec![Cell::Int(1), Cell::Int(10), Cell::Int(100)],
            vec![Cell::Int(2), Cell::Int(20), Cell::Int(200)],
            vec![Cell::Int(3), Cell::Int(30), Cell::Int(300)],
            vec![Cell::Int(4), Cell::Int(40), Cell::Int(400)],
            vec![Cell::Int(5), Cell::Int(50), Cell::Int(500)],
            vec![Cell::Int(6), Cell::Int(60), Cell::Int(600)],
            vec![Cell::Int(7), Cell::Int(70), Cell::Int(700)],
            vec![Cell::Int(8), Cell::Int(80), Cell::Null],
        ]
    );

    for statement in [
        "INSERT IGNORE INTO t VALUES(9,90,900) ON DUPLICATE KEY IGNORE",
        "INSERT INTO t VALUES(9,90,900) ON CONFLICT DO NOTHING",
    ] {
        assert!(
            session.execute(statement, &[], false).is_err(),
            "{statement}"
        );
    }
}

#[test]
fn on_duplicate_key_ignore_reuses_sequence_atomicity_rollback_and_restart() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE auto_ids(id INT AUTO_INCREMENT PRIMARY KEY,u INT UNIQUE)",
    );
    sql(&mut session, "INSERT INTO auto_ids VALUES(NULL,1)");
    sql(&mut session, "BEGIN");
    assert_eq!(
        sql(
            &mut session,
            "INSERT INTO auto_ids VALUES(NULL,1),(NULL,2) ON DUPLICATE KEY IGNORE",
        )
        .affected,
        1
    );
    sql(&mut session, "ROLLBACK");
    sql(&mut session, "INSERT INTO auto_ids(u) VALUES(3)");
    assert_eq!(
        sql(&mut session, "SELECT id,u FROM auto_ids ORDER BY id").rows,
        vec![
            vec![Cell::Int(1), Cell::Int(1)],
            vec![Cell::Int(4), Cell::Int(3)]
        ]
    );

    sql(
        &mut session,
        "CREATE TABLE required(id INT PRIMARY KEY,u INT UNIQUE)",
    );
    let error = session
        .execute(
            "INSERT INTO required VALUES(10,10),(NULL,20) ON DUPLICATE KEY IGNORE",
            &[],
            false,
        )
        .unwrap_err();
    assert_eq!((error.code, error.state), (3819, "HY000"));
    assert!(sql(&mut session, "SELECT * FROM required").rows.is_empty());

    sql(
        &mut session,
        "CREATE TEMPORARY TABLE temp_ignore(id INT PRIMARY KEY,u INT UNIQUE)",
    );
    sql(&mut session, "BEGIN");
    assert_eq!(
        sql(
            &mut session,
            "INSERT INTO temp_ignore VALUES(1,10),(1,20),(2,20) ON DUPLICATE KEY IGNORE",
        )
        .affected,
        2
    );
    sql(&mut session, "ROLLBACK");
    assert!(
        sql(&mut session, "SELECT * FROM temp_ignore")
            .rows
            .is_empty()
    );

    drop(session);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut session = fixture.session();
    assert_eq!(
        sql(
            &mut session,
            "INSERT INTO auto_ids VALUES(NULL,4) ON DUPLICATE KEY IGNORE",
        )
        .affected,
        1
    );
    sql(&mut session, "INSERT INTO auto_ids(u) VALUES(5)");
    assert_eq!(
        sql(&mut session, "SELECT id,u FROM auto_ids ORDER BY id").rows,
        vec![
            vec![Cell::Int(1), Cell::Int(1)],
            vec![Cell::Int(4), Cell::Int(3)],
            vec![Cell::Int(5), Cell::Int(4)],
            vec![Cell::Int(6), Cell::Int(5)],
        ]
    );
}
