mod common;
use common::{Fixture, sql};
use mors_kernel::engine::Cell;

#[cfg(feature = "rocks-sql")]
#[test]
fn rocks_si_snapshot_survives_lock_only_and_aborted_transactions() {
    let f = Fixture::new();
    let mut setup = f.session();
    sql(&mut setup, "CREATE TABLE t(id INT PRIMARY KEY, value INT)");
    sql(&mut setup, "INSERT INTO t VALUES(1,10),(2,20)");

    for operation in [
        "SELECT id FROM t WHERE id=1 FOR UPDATE",
        "BEGIN;SELECT id FROM t WHERE id=1 FOR UPDATE;COMMIT",
        "BEGIN;SELECT id FROM t WHERE id=1 FOR UPDATE;ROLLBACK",
        "BEGIN;UPDATE t SET value=11 WHERE id=1;ROLLBACK",
        "BEGIN;SELECT id FROM t WHERE id=1 FOR UPDATE;UPDATE t SET value=11 WHERE id=1;ROLLBACK",
    ] {
        let mut snapshot = f.session();
        let mut other = f.session();
        sql(&mut snapshot, "BEGIN");
        assert_eq!(
            sql(&mut snapshot, "SELECT value FROM t WHERE id=1").rows,
            vec![vec![Cell::Int(10)]]
        );
        for statement in operation.split(';') {
            sql(&mut other, statement);
        }
        sql(&mut snapshot, "UPDATE t SET value=21 WHERE id=2");
        sql(&mut snapshot, "COMMIT");
        sql(&mut setup, "UPDATE t SET value=20 WHERE id=2");
    }
    assert_eq!(
        sql(&mut setup, "SELECT value FROM t WHERE id=1").rows,
        vec![vec![Cell::Int(10)]]
    );
}

#[cfg(feature = "rocks-sql")]
#[test]
fn rocks_si_snapshot_still_conflicts_after_lock_holder_commits_a_write() {
    let f = Fixture::new();
    let mut snapshot = f.session();
    let mut other = f.session();
    sql(&mut other, "CREATE TABLE t(id INT PRIMARY KEY, value INT)");
    sql(&mut other, "INSERT INTO t VALUES(1,10),(2,20)");
    sql(&mut snapshot, "BEGIN");
    sql(&mut snapshot, "SELECT value FROM t WHERE id=1");
    sql(&mut other, "BEGIN");
    sql(&mut other, "SELECT id FROM t WHERE id=1 FOR UPDATE");
    sql(&mut other, "UPDATE t SET value=11 WHERE id=1");
    sql(&mut other, "COMMIT");
    let error = snapshot
        .execute("UPDATE t SET value=21 WHERE id=2", &[], false)
        .unwrap_err();
    assert_eq!(
        (error.code, error.message.as_str()),
        (20619, "w-w conflict")
    );
    sql(&mut snapshot, "ROLLBACK");
    assert_eq!(
        sql(&mut other, "SELECT value FROM t WHERE id=1").rows,
        vec![vec![Cell::Int(11)]]
    );
}

#[test]
fn read_only_transactions_share_a_stable_snapshot_without_reserving_the_writer() {
    let f = Fixture::new();
    let mut a = f.session();
    let mut b = f.session();
    sql(&mut a, "CREATE TABLE t(id INT PRIMARY KEY)");
    sql(&mut a, "INSERT INTO t VALUES(1)");

    sql(&mut a, "BEGIN");
    assert_eq!(
        sql(&mut a, "SELECT id FROM t").rows,
        vec![vec![Cell::Int(1)]]
    );
    sql(&mut b, "INSERT INTO t VALUES(2)");
    assert_eq!(
        sql(&mut a, "SELECT id FROM t").rows,
        vec![vec![Cell::Int(1)]]
    );
    assert_eq!(
        sql(&mut b, "SELECT id FROM t ORDER BY id").rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(2)]]
    );

    // A read-only commit releases no write permit and does not invalidate a
    // different session's snapshot.
    let mut c = f.session();
    sql(&mut c, "BEGIN");
    sql(&mut a, "COMMIT");
    sql(&mut c, "INSERT INTO t VALUES(3)");
    sql(&mut c, "ROLLBACK");
    assert_eq!(
        sql(&mut a, "SELECT id FROM t ORDER BY id").rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(2)]]
    );

    sql(&mut a, "BEGIN");
    drop(a);
    sql(&mut b, "INSERT INTO t VALUES(4)");
}

#[test]
fn first_persistent_write_upgrades_only_without_an_intervening_writer() {
    let f = Fixture::new();
    let mut a = f.session();
    let mut b = f.session();
    sql(&mut a, "CREATE TABLE t(id INT PRIMARY KEY)");
    sql(&mut a, "INSERT INTO t VALUES(1)");
    sql(&mut a, "BEGIN");
    sql(&mut b, "BEGIN");
    assert_eq!(
        sql(&mut a, "SELECT id FROM t").rows,
        vec![vec![Cell::Int(1)]]
    );
    assert_eq!(
        sql(&mut b, "SELECT id FROM t").rows,
        vec![vec![Cell::Int(1)]]
    );

    // No writer finished after either snapshot, so A can upgrade. B retains
    // its original snapshot while A owns the writer.
    sql(&mut a, "INSERT INTO t VALUES(2)");
    assert_eq!(
        b.execute("INSERT INTO t VALUES(3)", &[], false)
            .unwrap_err()
            .code,
        1205
    );
    assert_eq!(
        sql(&mut b, "SELECT id FROM t").rows,
        vec![vec![Cell::Int(1)]]
    );

    // Once A commits, B must not rebase its existing snapshot onto A's write.
    sql(&mut a, "COMMIT");
    let conflict = b
        .execute("INSERT INTO t VALUES(3)", &[], false)
        .unwrap_err();
    assert_eq!((conflict.code, conflict.state), (20619, "HY000"));
    assert_eq!(conflict.message, "w-w conflict");
    assert_eq!(
        sql(&mut b, "SELECT id FROM t").rows,
        vec![vec![Cell::Int(1)]]
    );

    sql(&mut b, "ROLLBACK");
    sql(&mut b, "INSERT INTO t VALUES(3)");
    assert_eq!(
        sql(&mut a, "SELECT id FROM t ORDER BY id").rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(2)], vec![Cell::Int(3)]]
    );
}

#[test]
fn prepare_and_temporary_writes_do_not_upgrade_the_durable_snapshot() {
    let f = Fixture::new();
    let mut a = f.session();
    let mut b = f.session();
    sql(&mut a, "CREATE TABLE durable(id INT PRIMARY KEY)");
    sql(&mut a, "CREATE TEMPORARY TABLE scratch(id INT PRIMARY KEY)");
    sql(&mut a, "BEGIN");
    sql(
        &mut a,
        "PREPARE add_durable FROM 'INSERT INTO durable VALUES(?)'",
    );
    sql(&mut a, "INSERT INTO scratch VALUES(1)");

    // Neither preparation nor the session-private write acquires the durable
    // writer. The subsequent real EXECUTE observes B's finished write epoch.
    sql(&mut b, "INSERT INTO durable VALUES(1)");
    assert_eq!(
        sql(&mut a, "SELECT id FROM scratch").rows,
        vec![vec![Cell::Int(1)]]
    );
    sql(&mut a, "SET @id=2");
    assert_eq!(
        a.execute("EXECUTE add_durable USING @id", &[], false)
            .unwrap_err()
            .code,
        20619
    );
    sql(&mut a, "ROLLBACK");
    sql(&mut a, "EXECUTE add_durable USING @id");
    assert_eq!(
        sql(&mut b, "SELECT id FROM durable ORDER BY id").rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(2)]]
    );
}

#[test]
fn catalog_reads_use_the_same_snapshot_as_rows() {
    let f = Fixture::new();
    let mut a = f.session();
    let mut b = f.session();
    sql(&mut a, "BEGIN");
    sql(&mut b, "CREATE TABLE committed_later(id INT PRIMARY KEY)");
    sql(&mut b, "INSERT INTO committed_later VALUES(1)");
    assert_eq!(
        a.execute("SELECT id FROM committed_later", &[], false)
            .unwrap_err()
            .code,
        1146
    );
    sql(&mut a, "COMMIT");
    assert_eq!(
        sql(&mut a, "SELECT id FROM committed_later").rows,
        vec![vec![Cell::Int(1)]]
    );
}
