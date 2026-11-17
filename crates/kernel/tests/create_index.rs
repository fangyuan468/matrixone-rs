mod common;

use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};

fn index_names(session: &mut mors_kernel::engine::Session, table: &str) -> Vec<String> {
    sql(session, &format!("SHOW INDEX FROM {table}"))
        .rows
        .into_iter()
        .map(|row| match &row[2] {
            Cell::Text(name) => name.clone(),
            value => panic!("unexpected index name: {value:?}"),
        })
        .collect()
}

#[test]
fn populated_indexes_validate_atomically_and_follow_row_changes_and_restart() {
    let mut fixture = Fixture::new();
    let mut s = fixture.session();
    sql(&mut s, "CREATE TABLE t(id INT PRIMARY KEY,a INT,b INT)");
    sql(
        &mut s,
        "INSERT INTO t VALUES(1,1,10),(2,1,20),(3,NULL,30),(4,NULL,40)",
    );
    sql(&mut s, "SET autocommit=0");
    sql(&mut s, "INSERT INTO t VALUES(5,2,50)");
    let error = s
        .execute("CREATE UNIQUE INDEX ua ON t(a)", &[], false)
        .unwrap_err();
    assert_eq!(
        (error.code, error.state, error.message.as_str()),
        (
            1062,
            "23000",
            "Duplicate entry '1' for key '__mo_index_idx_col'"
        )
    );
    assert_eq!(index_names(&mut s, "t"), ["PRIMARY"]);
    sql(&mut s, "DELETE FROM t WHERE id=2");
    sql(&mut s, "CREATE UNIQUE INDEX ua ON t(a)");
    sql(&mut s, "CREATE INDEX ab ON t(a,b)");
    assert_eq!(index_names(&mut s, "t"), ["ua", "ab", "ab", "PRIMARY"]);
    assert_eq!(
        s.execute("INSERT INTO t VALUES(6,1,60)", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    sql(&mut s, "ROLLBACK");
    assert_eq!(index_names(&mut s, "t"), ["PRIMARY"]);
    assert_eq!(sql(&mut s, "SELECT id FROM t ORDER BY id").rows.len(), 4);
    sql(&mut s, "SET autocommit=1");
    sql(&mut s, "DELETE FROM t WHERE id=2");
    sql(&mut s, "CREATE UNIQUE INDEX ua ON t(a)");
    sql(&mut s, "CREATE INDEX ab ON t(a,b)");
    sql(&mut s, "INSERT INTO t VALUES(5,NULL,50)");
    assert_eq!(
        s.execute("INSERT INTO t VALUES(6,1,60)", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    assert_eq!(
        s.execute("UPDATE t SET a=1 WHERE id=5", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    sql(&mut s, "UPDATE t SET a=2 WHERE id=1");
    sql(&mut s, "INSERT INTO t VALUES(6,1,60)");
    drop(s);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut s = fixture.session();
    assert_eq!(index_names(&mut s, "t"), ["ua", "ab", "ab", "PRIMARY"]);
    assert_eq!(
        s.execute("INSERT INTO t VALUES(7,2,70)", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    sql(&mut s, "DROP TABLE t");
    sql(&mut s, "CREATE TABLE t(id INT PRIMARY KEY,a INT)");
    sql(&mut s, "CREATE UNIQUE INDEX ua ON t(a)");
    sql(&mut s, "INSERT INTO t VALUES(1,2)");
}

#[test]
fn inline_unique_key_uses_existing_secondary_index_semantics() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE t(id INT PRIMARY KEY,uname VARCHAR(20) UNIQUE KEY,birth DATE UNIQUE KEY)",
    );
    assert_eq!(index_names(&mut s, "t"), ["uname", "birth", "PRIMARY"]);
    sql(&mut s, "INSERT INTO t VALUES(1,'SMITH','1980-12-17')");
    assert_eq!(
        s.execute("INSERT INTO t VALUES(2,'SMITH','1981-02-20')", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    assert_eq!(
        s.execute("INSERT INTO t VALUES(2,'ALLEN','1980-12-17')", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    sql(&mut s, "UPDATE t SET id=2 WHERE uname='SMITH'");
    assert_eq!(
        sql(&mut s, "SELECT id,uname,birth FROM t").rows,
        vec![vec![
            Cell::Int(2),
            Cell::Text("SMITH".into()),
            Cell::Date("1980-12-17".into()),
        ]]
    );
}

#[test]
fn inline_unique_key_auto_increment_survives_prepare_rollback_and_restart() {
    let mut fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE t(id INT UNIQUE KEY AUTO_INCREMENT,value INT) AUTO_INCREMENT=10000",
    );
    assert_eq!(index_names(&mut s, "t"), ["id"]);
    sql(
        &mut s,
        "PREPARE addrow FROM 'INSERT INTO t(value) VALUES(?)'",
    );
    for value in [10, 20, 30] {
        sql(&mut s, &format!("SET @value={value}"));
        sql(&mut s, "EXECUTE addrow USING @value");
    }
    for id in [10001, 10002] {
        assert_eq!(
            s.execute(&format!("INSERT INTO t VALUES({id},40)"), &[], false)
                .unwrap_err()
                .code,
            1062
        );
    }
    sql(&mut s, "BEGIN");
    sql(&mut s, "INSERT INTO t(value) VALUES(50)");
    sql(&mut s, "ROLLBACK");
    sql(&mut s, "INSERT INTO t(value) VALUES(60)");
    assert_eq!(
        sql(&mut s, "SELECT id,value FROM t ORDER BY id").rows,
        vec![
            vec![Cell::Int(10000), Cell::Int(10)],
            vec![Cell::Int(10001), Cell::Int(20)],
            vec![Cell::Int(10002), Cell::Int(30)],
            vec![Cell::Int(10004), Cell::Int(60)],
        ]
    );

    sql(
        &mut s,
        "CREATE TEMPORARY TABLE tmp(id INT UNIQUE KEY AUTO_INCREMENT) AUTO_INCREMENT=10000",
    );
    sql(&mut s, "INSERT INTO tmp VALUES(),(),()");
    assert_eq!(
        sql(&mut s, "SELECT id FROM tmp ORDER BY id").rows,
        vec![
            vec![Cell::Int(10000)],
            vec![Cell::Int(10001)],
            vec![Cell::Int(10002)],
        ]
    );
    assert_eq!(
        s.execute("INSERT INTO tmp VALUES(10001)", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    sql(&mut s, "DROP TABLE tmp");

    drop(s);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut s = fixture.session();
    sql(&mut s, "INSERT INTO t(value) VALUES(70)");
    assert_eq!(
        sql(&mut s, "SELECT id FROM t WHERE value=70").rows,
        vec![vec![Cell::Int(10005)]]
    );
}

#[test]
fn index_ddl_checks_table_all_ownership_and_rejects_unhandled_shapes() {
    let fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = fixture.session();
    for statement in [
        "CREATE DATABASE d",
        "CREATE TABLE d.t(a INT,b INT)",
        "CREATE ROLE r",
        "CREATE USER u IDENTIFIED BY 'synthetic' DEFAULT ROLE r",
        "GRANT SELECT ON TABLE d.t TO r",
    ] {
        sql(&mut admin, statement);
    }
    let identity = engine
        .internal_account_user("sys", "u", None)
        .unwrap()
        .unwrap()
        .session;
    let mut user = engine.session_for_user(identity).unwrap();
    assert_eq!(
        user.execute("CREATE INDEX bad ON d.t(a)", &[], false)
            .unwrap_err()
            .code,
        20101
    );
    sql(&mut admin, "GRANT ALL ON TABLE d.t TO r");
    sql(&mut user, "CREATE INDEX granted ON d.t(a)");
    sql(&mut admin, "REVOKE ALL ON TABLE d.t FROM r");
    assert_eq!(
        user.execute("CREATE INDEX denied ON d.t(b)", &[], false)
            .unwrap_err()
            .code,
        20101
    );
    sql(&mut admin, "GRANT CREATE TABLE ON DATABASE d TO r");
    sql(&mut user, "CREATE TABLE d.owned(a INT)");
    sql(&mut user, "CREATE INDEX owned_idx ON d.owned(a)");
    assert_eq!(
        admin
            .execute("CREATE INDEX granted ON d.t(b)", &[], false)
            .unwrap_err()
            .code,
        1061
    );
    assert_eq!(
        admin
            .execute("CREATE INDEX missing_col ON d.t(missing)", &[], false)
            .unwrap_err()
            .code,
        20301
    );
    for statement in [
        "CREATE INDEX prefix ON d.t(a(2))",
        "CREATE INDEX expr ON d.t((a + 1))",
        "CREATE INDEX ordered ON d.t(a DESC)",
        "CREATE INDEX partial ON d.t(a) WHERE b=1",
        "CREATE INDEX IF NOT EXISTS ignored ON d.t(a)",
    ] {
        assert!(admin.execute(statement, &[], false).is_err(), "{statement}");
    }
    assert_eq!(index_names(&mut admin, "d.t"), ["granted"]);
}
