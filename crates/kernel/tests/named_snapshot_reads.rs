mod common;

use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};

fn column_fixture() -> Fixture {
    let mut fixture = Fixture::new();
    fixture.engine.take();
    fixture.engine = Some(Engine::open_column_candidate(&fixture.path).unwrap());
    fixture
}

#[test]
fn historical_leaves_bind_joins_ctes_and_live_relations_independently() {
    let fixture = column_fixture();
    let mut session = fixture.session();
    for statement in [
        "CREATE DATABASE archive",
        "CREATE DATABASE other_db",
        "CREATE TABLE archive.source(id INT PRIMARY KEY, v INT)",
        "CREATE TABLE archive.sibling(id INT PRIMARY KEY, v INT)",
        "CREATE TABLE other_db.source(id INT PRIMARY KEY, v INT)",
        "INSERT INTO archive.source VALUES (1,10)",
        "INSERT INTO archive.sibling VALUES (1,5)",
        "INSERT INTO other_db.source VALUES (1,99)",
        "CREATE SNAPSHOT older FOR TABLE archive source",
        "UPDATE archive.source SET v=20 WHERE id=1",
        "UPDATE archive.sibling SET v=50 WHERE id=1",
        "CREATE SNAPSHOT newer FOR DATABASE archive",
        "UPDATE archive.source SET v=30 WHERE id=1",
    ] {
        sql(&mut session, statement);
    }
    assert_eq!(
        sql(
            &mut session,
            "WITH prev AS (SELECT id,v FROM archive.source {snapshot='older'}) \
             SELECT a.v,b.v,c.v FROM prev a \
             JOIN (SELECT id,v FROM archive.source {snapshot='newer'}) b ON a.id=b.id \
             JOIN archive.source c ON a.id=c.id",
        )
        .rows,
        vec![vec![Cell::Int(10), Cell::Int(20), Cell::Int(30)]],
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT v FROM archive.sibling {snapshot='older'} WHERE id=1 \
             UNION ALL SELECT v FROM archive.sibling {snapshot='newer'} WHERE id=1",
        )
        .rows,
        vec![vec![Cell::Int(5)], vec![Cell::Int(50)]],
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT t.v FROM archive.source t WHERE EXISTS (SELECT 1 \
             FROM archive.source {snapshot='older'} s WHERE s.id=t.id AND s.v=10)",
        )
        .rows,
        vec![vec![Cell::Int(30)]],
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT v FROM archive.source {snapshot='older'} EXCEPT SELECT v FROM archive.source"
        )
        .rows,
        vec![vec![Cell::Int(10)]]
    );
    assert!(
        sql(
            &mut session,
            "SELECT v FROM archive.source INTERSECT SELECT v FROM archive.source {snapshot='older'}"
        )
        .rows
        .is_empty()
    );
    assert!(
        session
            .execute(
                "SELECT 1 EXCEPT SELECT v FROM other_db.source {snapshot='older'}",
                &[],
                false
            )
            .is_err()
    );
    for snapshot in ["older", "newer"] {
        let error = session
            .execute(
                &format!("SELECT v FROM other_db.source {{snapshot='{snapshot}'}}"),
                &[],
                false,
            )
            .unwrap_err();
        assert_eq!(error.code, 1235);
        assert!(error.message.contains("cross-database"));
    }
    let direct_key = format!("SELECT * FROM `{}0`.`source`", char::from(1));
    assert!(session.execute(&direct_key, &[], false).is_err());
}

#[test]
fn same_transaction_historical_rows_follow_the_create_cut_after_reopen() {
    let mut fixture = column_fixture();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE source(id INT PRIMARY KEY, v INT)",
        "INSERT INTO source VALUES (1,10)",
        "CREATE SNAPSHOT committed FOR TABLE default source",
        "UPDATE source SET v=15 WHERE id=1",
        "BEGIN",
        "UPDATE source SET v=20 WHERE id=1",
        "CREATE SNAPSHOT working FOR TABLE default source",
        "UPDATE source SET v=30 WHERE id=1",
    ] {
        sql(&mut session, statement);
    }
    let history = "SELECT v FROM source {snapshot='working'} WHERE id=1";
    let committed = "SELECT v FROM source {snapshot='committed'} WHERE id=1";
    assert_eq!(sql(&mut session, committed).rows, vec![vec![Cell::Int(10)]]);
    assert_eq!(sql(&mut session, history).rows, vec![vec![Cell::Int(20)]]);
    sql(&mut session, "COMMIT");
    drop(session);
    fixture.engine.take();
    fixture.engine = Some(Engine::open_column_candidate(&fixture.path).unwrap());
    let mut session = fixture.session();
    assert_eq!(sql(&mut session, history).rows, vec![vec![Cell::Int(20)]]);
    assert_eq!(
        sql(&mut session, "SELECT v FROM source WHERE id=1").rows,
        vec![vec![Cell::Int(30)]],
    );
}

#[test]
fn new_column_table_is_frozen_and_snapshot_ddl_rolls_back() {
    let mut fixture = column_fixture();
    let mut session = fixture.session();
    for statement in [
        "BEGIN",
        "CREATE TABLE first_version(id INT PRIMARY KEY, v INT)",
        "INSERT INTO first_version VALUES (1,10)",
        "CREATE SNAPSHOT kept FOR TABLE default first_version",
        "DELETE FROM first_version WHERE id=1",
        "COMMIT",
        "BEGIN",
        "DROP SNAPSHOT kept",
        "CREATE SNAPSHOT discarded FOR DATABASE default",
        "ROLLBACK",
    ] {
        sql(&mut session, statement);
    }
    let kept = "SELECT v FROM first_version {snapshot='kept'} WHERE id=1";
    assert_eq!(sql(&mut session, kept).rows, vec![vec![Cell::Int(10)]]);
    drop(session);
    fixture.engine.take();
    fixture.engine = Some(Engine::open_column_candidate(&fixture.path).unwrap());
    let mut session = fixture.session();
    assert_eq!(sql(&mut session, kept).rows, vec![vec![Cell::Int(10)]]);
    assert!(
        session
            .execute(
                "SELECT v FROM first_version {snapshot='discarded'}",
                &[],
                false,
            )
            .is_err()
    );
    assert!(
        sql(&mut session, "SELECT v FROM first_version")
            .rows
            .is_empty()
    );
}

#[test]
fn history_rechecks_grants_and_distinguishes_replacement_table_ids() {
    let fixture = column_fixture();
    let mut admin = fixture.session();
    for statement in [
        "CREATE DATABASE archive",
        "CREATE TABLE archive.source(id INT PRIMARY KEY, v INT)",
        "INSERT INTO archive.source VALUES (1,10)",
        "CREATE SNAPSHOT saved FOR TABLE archive source",
        "CREATE ROLE history_reader",
        "CREATE USER hist_user IDENTIFIED BY 'synthetic' DEFAULT ROLE history_reader",
        "GRANT SELECT ON TABLE archive.source TO history_reader",
    ] {
        sql(&mut admin, statement);
    }
    let engine = fixture.engine.as_ref().unwrap();
    let identity = engine
        .internal_account_user("sys", "hist_user", None)
        .unwrap()
        .unwrap()
        .session;
    let mut reader = engine.session_for_user(identity).unwrap();
    assert_eq!(
        reader
            .execute(
                "SHOW CREATE TABLE archive.source {snapshot='saved'}",
                &[],
                false
            )
            .unwrap_err()
            .code,
        20101
    );
    let history = "SELECT v FROM archive.source {snapshot='saved'} WHERE id=?";
    sql(&mut reader, "BEGIN");
    assert_eq!(reader.execute(history, &[], true).unwrap().parameters, 1);
    sql(
        &mut admin,
        "REVOKE SELECT ON TABLE archive.source FROM history_reader",
    );
    assert_eq!(
        reader
            .execute(history, &[Cell::Int(1)], false)
            .unwrap_err()
            .code,
        20101,
    );
    sql(&mut reader, "ROLLBACK");

    for statement in [
        "DROP TABLE archive.source",
        "CREATE TABLE archive.source(id INT PRIMARY KEY, v INT)",
        "INSERT INTO archive.source VALUES (1,99)",
        "GRANT SELECT ON TABLE archive.source TO history_reader",
    ] {
        sql(&mut admin, statement);
    }
    assert_eq!(
        sql(&mut reader, "SELECT v FROM archive.source").rows,
        vec![vec![Cell::Int(99)]],
    );
    assert_eq!(
        reader
            .execute(history, &[Cell::Int(1)], false)
            .unwrap_err()
            .code,
        20101,
    );
    sql(
        &mut admin,
        "GRANT SELECT ON TABLE archive.* TO history_reader",
    );
    assert_eq!(
        reader
            .execute(history, &[Cell::Int(1)], false)
            .unwrap()
            .rows,
        vec![vec![Cell::Int(10)]],
    );
}

#[test]
fn show_create_uses_the_frozen_table_after_replacement_shadowing_and_reopen() {
    let mut fixture = column_fixture();
    let mut s = fixture.session();
    let q = "SHOW CREATE TABLE `default`.`history` {snapshot = 'old_schema'}";
    sql(
        &mut s,
        "CREATE TABLE history(id INT PRIMARY KEY, original_col VARCHAR(17))",
    );
    let expected = sql(&mut s, "SHOW CREATE TABLE history").rows;
    sql(
        &mut s,
        "CREATE SNAPSHOT old_schema FOR TABLE default history",
    );
    sql(&mut s, "DROP TABLE history");
    let prepared = s.execute(q, &[], true).unwrap();
    assert!(prepared.rows.is_empty());
    assert_eq!(prepared.columns.len(), 2);
    assert_eq!(sql(&mut s, q).rows, expected);
    sql(&mut s, "CREATE TABLE history(other_col BIGINT)");
    sql(&mut s, "CREATE TEMPORARY TABLE history(temp_col FLOAT)");
    assert_ne!(sql(&mut s, "SHOW CREATE TABLE history").rows, expected);
    assert_eq!(
        sql(&mut s, "SHOW CREATE TABLE history{snapshot=old_schema}").rows,
        expected
    );
    for bad in [
        "SHOW CREATE TABLE history{snapshot='missing'}",
        "SHOW CREATE TABLE missing{snapshot=old_schema}",
        "SHOW CREATE TABLE history{snapshot=old_schema} extra",
        "SHOW CREATE TABLE history{snapshot=old_schema}; SELECT 1",
    ] {
        assert!(s.execute(bad, &[], false).is_err(), "{bad}");
    }
    drop(s);
    fixture.engine.take();
    fixture.engine = Some(Engine::open_column_candidate(&fixture.path).unwrap());
    let mut s = fixture.session();
    assert_eq!(sql(&mut s, q).rows, expected);
    let engine = fixture.engine.as_ref().unwrap();
    let tenant = engine
        .create_internal_account("another", "admin", [9; 20])
        .unwrap();
    let mut other = engine.session_for_tenant(tenant).unwrap();
    assert_eq!(other.execute(q, &[], false).unwrap_err().code, 20101);
    sql(&mut s, "DROP SNAPSHOT old_schema");
    assert_eq!(s.execute(q, &[], false).unwrap_err().code, 20101);
}
