mod common;

use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};
use redb::{ReadableDatabase, TableDefinition};

fn version(fixture: &mut Fixture) -> u64 {
    fixture.engine.take();
    let db = redb::Database::open(fixture.path.join("mors.redb")).unwrap();
    let tx = db.begin_read().unwrap();
    let format = tx
        .open_table(TableDefinition::<&str, u64>::new("format"))
        .unwrap();
    format.get("version").unwrap().unwrap().value()
}

#[test]
fn update_and_binary_prepare_share_automatic_timestamp_assignment() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE users(id INT PRIMARY KEY, counter INT, created_at DATETIME DEFAULT CURRENT_TIMESTAMP, updated_at DATETIME DEFAULT CURRENT_TIMESTAMP ON UPDATE CURRENT_TIMESTAMP)",
    );
    sql(&mut session, "INSERT INTO users(id,counter) VALUES(112,1)");
    let initial = sql(
        &mut session,
        "SELECT created_at,updated_at FROM users WHERE id=112",
    )
    .rows
    .remove(0);
    assert_eq!(initial[0], initial[1]);

    std::thread::sleep(std::time::Duration::from_millis(1100));
    sql(&mut session, "UPDATE users SET counter=2 WHERE id=112");
    let changed = sql(
        &mut session,
        "SELECT created_at,updated_at FROM users WHERE id=112",
    )
    .rows
    .remove(0);
    assert_eq!(changed[0], initial[0]);
    assert_ne!(changed[1], initial[1]);

    sql(
        &mut session,
        "UPDATE users SET updated_at='20121212' WHERE id=112",
    );
    assert_eq!(
        sql(&mut session, "SELECT updated_at FROM users").rows,
        vec![vec![Cell::DateTime("2012-12-12 00:00:00.000000".into())]]
    );
    let prepared = "UPDATE users SET counter=? WHERE id=112";
    assert_eq!(session.execute(prepared, &[], true).unwrap().parameters, 1);
    session.execute(prepared, &[Cell::Int(4)], false).unwrap();
    assert_ne!(
        sql(&mut session, "SELECT updated_at FROM users").rows[0][0],
        Cell::DateTime("2012-12-12 00:00:00.000000".into())
    );

    sql(
        &mut session,
        "UPDATE users SET updated_at='20010101' WHERE id=112",
    );
    drop(session);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut session = fixture.session();
    sql(&mut session, "UPDATE users SET counter=5 WHERE id=112");
    assert_eq!(
        sql(&mut session, "SELECT counter FROM users").rows,
        vec![vec![Cell::Int(5)]]
    );
    assert_ne!(
        sql(&mut session, "SELECT updated_at FROM users").rows[0][0],
        Cell::DateTime("2001-01-01 00:00:00.000000".into())
    );
}

#[test]
fn conflict_updates_use_statement_time_and_preserve_atomicity() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE users(id INT PRIMARY KEY, counter INT, created_at DATETIME DEFAULT CURRENT_TIMESTAMP, updated_at DATETIME DEFAULT CURRENT_TIMESTAMP ON UPDATE CURRENT_TIMESTAMP)",
    );
    sql(
        &mut session,
        "INSERT INTO users VALUES(112,1,DEFAULT,DEFAULT)",
    );
    let initial = sql(&mut session, "SELECT updated_at FROM users").rows[0][0].clone();
    std::thread::sleep(std::time::Duration::from_millis(1100));

    let prepared = "INSERT INTO users(id,counter) VALUES(?,?) ON DUPLICATE KEY UPDATE counter=counter+VALUES(counter),created_at=CURRENT_TIMESTAMP()";
    assert_eq!(session.execute(prepared, &[], true).unwrap().parameters, 2);
    assert_eq!(
        session
            .execute(prepared, &[Cell::Int(112), Cell::Int(2)], false)
            .unwrap()
            .affected,
        1
    );
    let conflict = sql(
        &mut session,
        "SELECT counter,created_at,updated_at FROM users",
    )
    .rows
    .remove(0);
    assert_eq!(conflict[0], Cell::Int(3));
    assert_eq!(conflict[1], conflict[2], "{conflict:?}");
    assert_eq!(
        sql(&mut session, "SELECT created_at=updated_at FROM users").rows,
        vec![vec![Cell::Int(1)]]
    );
    assert_ne!(
        sql(&mut session, "SELECT updated_at FROM users").rows[0][0],
        initial
    );

    sql(
        &mut session,
        "INSERT INTO users VALUES(112,4,DEFAULT,DEFAULT) ON DUPLICATE KEY UPDATE counter=VALUES(counter),updated_at='20010101'",
    );
    let before = sql(&mut session, "SELECT counter,updated_at FROM users").rows;
    assert_eq!(
        before,
        vec![vec![
            Cell::Int(4),
            Cell::DateTime("2001-01-01 00:00:00.000000".into())
        ]]
    );
    sql(
        &mut session,
        "PREPARE conflict_update FROM 'INSERT INTO users(id,counter) VALUES(?,?) ON DUPLICATE KEY UPDATE counter=VALUES(counter)'",
    );
    sql(&mut session, "SET @id=112,@counter=10");
    assert_eq!(
        sql(&mut session, "EXECUTE conflict_update USING @id,@counter").affected,
        1
    );
    sql(&mut session, "DEALLOCATE PREPARE conflict_update");
    let before = sql(&mut session, "SELECT counter,updated_at FROM users").rows;
    assert_eq!(before[0][0], Cell::Int(10));
    assert_ne!(
        before[0][1],
        Cell::DateTime("2001-01-01 00:00:00.000000".into())
    );
    assert!(
        session
            .execute(
                "INSERT INTO users VALUES(113,5,DEFAULT,DEFAULT),(112,9,DEFAULT,DEFAULT) ON DUPLICATE KEY UPDATE counter=1/0",
                &[],
                false
            )
            .is_err()
    );
    assert_eq!(
        sql(&mut session, "SELECT counter,updated_at FROM users").rows,
        before
    );
    assert!(
        sql(&mut session, "SELECT id FROM users WHERE id=113")
            .rows
            .is_empty()
    );
}

#[test]
fn precision_catalog_alter_and_restart_keep_automatic_metadata() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE clocks(id INT, ts TIMESTAMP(3) DEFAULT CURRENT_TIMESTAMP(3) ON UPDATE CURRENT_TIMESTAMP(3), dt DATETIME(6) ON UPDATE CURRENT_TIMESTAMP(6))",
    );
    sql(
        &mut session,
        "ALTER TABLE clocks ADD COLUMN later DATETIME ON UPDATE CURRENT_TIMESTAMP",
    );
    let ddl = sql(&mut session, "SHOW CREATE TABLE clocks")
        .rows
        .remove(0)
        .remove(1);
    let Cell::Text(ddl) = ddl else {
        panic!("missing CREATE TABLE text")
    };
    assert!(
        ddl.contains(
            "`ts` timestamp(3) DEFAULT current_timestamp(3) ON UPDATE current_timestamp(3)"
        ),
        "{ddl}"
    );
    assert!(
        ddl.contains("`dt` datetime(6) DEFAULT NULL ON UPDATE current_timestamp(6)"),
        "{ddl}"
    );
    assert!(
        ddl.contains("`later` datetime DEFAULT NULL ON UPDATE current_timestamp()"),
        "{ddl}"
    );
    let columns = sql(&mut session, "SHOW COLUMNS FROM clocks").rows;
    assert_eq!(columns[1][4], Cell::Text("current_timestamp(3)".into()));
    assert_eq!(
        columns[1][5],
        Cell::Text("on update current_timestamp(3)".into())
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT extra FROM information_schema.columns WHERE table_name='clocks' AND column_name='dt'"
        )
        .rows,
        vec![vec![Cell::Text("on update current_timestamp(6)".into())]]
    );

    sql(&mut session, "INSERT INTO clocks(id) VALUES(1)");
    assert_eq!(
        sql(&mut session, "SELECT dt IS NULL,later IS NULL FROM clocks").rows,
        vec![vec![Cell::Int(1), Cell::Int(1)]]
    );
    drop(session);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut session = fixture.session();
    sql(&mut session, "UPDATE clocks SET id=id WHERE id=1");
    assert_eq!(
        sql(
            &mut session,
            "SELECT ts IS NULL,dt IS NULL,later IS NULL FROM clocks"
        )
        .rows,
        vec![vec![Cell::Int(0), Cell::Int(0), Cell::Int(0)]]
    );
    drop(session);
    assert_eq!(version(&mut fixture), 68);
}

#[test]
fn failed_noop_and_rolled_back_automatic_ddl_stays_on_v67() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE existing(id INT)");
    sql(
        &mut session,
        "CREATE TABLE IF NOT EXISTS existing(ts TIMESTAMP ON UPDATE CURRENT_TIMESTAMP)",
    );
    for statement in [
        "ALTER TABLE existing ADD COLUMN id DATETIME ON UPDATE CURRENT_TIMESTAMP",
        "CREATE TABLE invalid(id INT ON UPDATE CURRENT_TIMESTAMP)",
        "CREATE TABLE invalid(ts TIMESTAMP ON UPDATE CURRENT_TIMESTAMP(7))",
        "CREATE TABLE invalid(ts TIMESTAMP DEFAULT CURRENT_TIMESTAMP(7))",
        "CREATE TABLE invalid(ts TIMESTAMP ON UPDATE CURRENT_DATE)",
    ] {
        assert!(
            session.execute(statement, &[], false).is_err(),
            "{statement}"
        );
    }
    sql(&mut session, "SET autocommit=0");
    sql(
        &mut session,
        "ALTER TABLE existing ADD COLUMN ts TIMESTAMP ON UPDATE CURRENT_TIMESTAMP",
    );
    sql(&mut session, "ROLLBACK");
    drop(session);
    assert_eq!(version(&mut fixture), 67);
}

#[test]
#[ignore = "requires MORS_OLD_BINARY pointing at the v67 reader"]
fn v67_reader_refuses_automatic_timestamp_metadata() {
    for statement in [
        "CREATE TABLE times(dt DATETIME DEFAULT CURRENT_TIMESTAMP)",
        "CREATE TABLE times(dt DATETIME ON UPDATE CURRENT_TIMESTAMP)",
        "ALTER TABLE existing ADD COLUMN ts TIMESTAMP ON UPDATE CURRENT_TIMESTAMP",
        "CREATE TABLE times(ts TIMESTAMP DEFAULT CURRENT_TIMESTAMP(3))",
    ] {
        let mut fixture = Fixture::new();
        let mut session = fixture.session();
        sql(&mut session, "CREATE TABLE existing(id INT)");
        sql(&mut session, statement);
        drop(session);
        assert_eq!(version(&mut fixture), 68, "{statement}");
        let output = std::process::Command::new(std::env::var("MORS_OLD_BINARY").unwrap())
            .args([
                "serve",
                "--data",
                fixture.path.to_str().unwrap(),
                "--listen",
                "127.0.0.1:0",
                "--user",
                "fixture",
            ])
            .env("MORS_PASSWORD", "synthetic-test-only")
            .output()
            .unwrap();
        assert!(!output.status.success(), "{statement}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("unsupported storage format"),
            "{statement}"
        );
    }
}
