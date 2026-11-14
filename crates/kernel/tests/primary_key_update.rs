mod common;

use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};

#[test]
fn rekeys_validate_the_final_statement_and_preserve_transactions_and_indexes() {
    let mut fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE t(id INT PRIMARY KEY,u INT UNIQUE,v INT,KEY iv(v))",
    );
    sql(
        &mut s,
        "INSERT INTO t VALUES(1,10,100),(2,20,200),(3,30,300)",
    );
    assert_eq!(sql(&mut s, "UPDATE t SET id=3-id WHERE id<=2").affected, 2);
    let swapped = vec![
        vec![Cell::Int(1), Cell::Int(20), Cell::Int(200)],
        vec![Cell::Int(2), Cell::Int(10), Cell::Int(100)],
        vec![Cell::Int(3), Cell::Int(30), Cell::Int(300)],
    ];
    assert_eq!(
        sql(&mut s, "SELECT id,u,v FROM t ORDER BY id").rows,
        swapped
    );
    for statement in [
        "UPDATE t SET id=id+1 WHERE id<=2",
        "UPDATE t SET id=42",
        "UPDATE t SET id=7,u=30 WHERE id=1",
        "UPDATE t SET id=3 WHERE id<=2",
    ] {
        assert_eq!(
            s.execute(statement, &[], false).unwrap_err().code,
            1062,
            "{statement}"
        );
        assert_eq!(
            sql(&mut s, "SELECT id,u,v FROM t ORDER BY id").rows,
            swapped
        );
    }
    assert_eq!(
        sql(&mut s, "UPDATE t SET id=id+100,v=id WHERE id=1").affected,
        1
    );
    sql(&mut s, "UPDATE t SET u=u+1,v=u WHERE id=2");
    assert_eq!(
        sql(&mut s, "SELECT u,v FROM t WHERE id=2").rows,
        vec![vec![Cell::Int(11), Cell::Int(10)]]
    );
    assert_eq!(sql(&mut s, "UPDATE t SET id=id WHERE id=3").affected, 1);
    assert_eq!(sql(&mut s, "UPDATE t SET v=v WHERE id=3").affected, 1);
    assert_eq!(sql(&mut s, "UPDATE t SET id=200 WHERE id=999").affected, 0);
    assert_eq!(
        sql(&mut s, "SELECT v FROM t WHERE id=101").rows,
        vec![vec![Cell::Int(1)]]
    );

    sql(&mut s, "BEGIN");
    sql(&mut s, "UPDATE t SET id=44 WHERE id=3");
    assert_eq!(
        s.execute("UPDATE t SET id=101 WHERE id=44", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    assert_eq!(
        sql(&mut s, "SELECT id FROM t WHERE id=44").rows,
        vec![vec![Cell::Int(44)]]
    );
    sql(&mut s, "ROLLBACK");
    assert_eq!(
        sql(&mut s, "SELECT id FROM t ORDER BY id").rows,
        vec![vec![Cell::Int(2)], vec![Cell::Int(3)], vec![Cell::Int(101)]]
    );
    drop(s);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut s = fixture.session();
    // Replacing an indexed row after restart checks that its index follows the new key.
    sql(&mut s, "UPDATE t SET u=40 WHERE id=101");
    sql(&mut s, "INSERT INTO t VALUES(1,20,200)");
    assert_eq!(
        s.execute("INSERT INTO t VALUES(4,40,400)", &[], false)
            .unwrap_err()
            .code,
        1062
    );
}

#[test]
fn supported_primary_types_and_tenant_prefixes_keep_their_key_encoding() {
    let fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut s = engine.session();
    for (ddl, insert, update, message) in [
        (
            "CREATE TABLE b(id BOOL PRIMARY KEY,v INT)",
            "INSERT INTO b VALUES(false,1),(true,2)",
            "UPDATE b SET id=true WHERE v=1",
            "Duplicate entry 'true' for key 'id'",
        ),
        (
            "CREATE TABLE d(id DATE PRIMARY KEY,v INT)",
            "INSERT INTO d VALUES('2024-01-01',1),('2024-01-02',2)",
            "UPDATE d SET id='2024-01-02' WHERE v=1",
            "Duplicate entry '2024-01-02' for key 'id'",
        ),
        (
            "CREATE TABLE dt(id DATETIME(3) PRIMARY KEY,v INT)",
            "INSERT INTO dt VALUES('2024-01-01 12:00:00.123',1),('2024-01-02 12:00:00.123',2)",
            "UPDATE dt SET id='2024-01-02 12:00:00.123' WHERE v=1",
            "Duplicate entry '2024-01-02 12:00:00.123' for key 'id'",
        ),
        (
            "CREATE TABLE ts(id TIMESTAMP(3) PRIMARY KEY,v INT)",
            "INSERT INTO ts VALUES('2024-01-01 12:00:00.123',1),('2024-01-02 12:00:00.123',2)",
            "UPDATE ts SET id='2024-01-02 12:00:00.123' WHERE v=1",
            "Duplicate entry '2024-01-02 12:00:00.123' for key 'id'",
        ),
    ] {
        sql(&mut s, ddl);
        sql(&mut s, insert);
        assert_eq!(s.execute(update, &[], false).unwrap_err().message, message);
    }
    sql(&mut s, "DELETE FROM b WHERE v=2");
    sql(&mut s, "UPDATE b SET id=true WHERE v=1");
    assert_eq!(
        sql(&mut s, "SELECT v FROM b WHERE id=true").rows,
        vec![vec![Cell::Int(1)]]
    );
    sql(&mut s, "UPDATE d SET id='2024-01-03' WHERE v=1");
    sql(
        &mut s,
        "UPDATE dt SET id='2024-01-03 12:00:00.123' WHERE v=1",
    );
    sql(
        &mut s,
        "UPDATE ts SET id='2024-01-03 12:00:00.123' WHERE v=1",
    );
    for table in ["d", "dt", "ts"] {
        assert_eq!(
            sql(&mut s, &format!("SELECT v FROM {table} ORDER BY id")).rows,
            vec![vec![Cell::Int(2)], vec![Cell::Int(1)]]
        );
    }
    sql(&mut s, "SET time_zone='+08:00'");
    assert_eq!(
        s.execute(
            "UPDATE ts SET id='2024-01-02 20:00:00.123' WHERE v=1",
            &[],
            false
        )
        .unwrap_err()
        .message,
        "Duplicate entry '2024-01-02 12:00:00.123' for key 'id'"
    );
    sql(
        &mut s,
        "UPDATE ts SET id='2024-01-04 20:00:00.123' WHERE v=1",
    );
    sql(&mut s, "CREATE TABLE u(id BIGINT UNSIGNED PRIMARY KEY)");
    sql(&mut s, "INSERT INTO u VALUES(18446744073709551615),(0)");
    sql(
        &mut s,
        "UPDATE u SET id=18446744073709551614 WHERE id=18446744073709551615",
    );
    assert_eq!(
        sql(&mut s, "SELECT id FROM u ORDER BY id").rows,
        vec![vec![Cell::UInt(0)], vec![Cell::UInt(u64::MAX - 1)]]
    );

    for name in ["alpha", "beta"] {
        sql(
            &mut s,
            &format!("CREATE ACCOUNT {name} ADMIN_NAME admin IDENTIFIED BY 'synthetic'"),
        );
        let tenant = engine
            .internal_account_admin(name, "admin")
            .unwrap()
            .unwrap()
            .tenant;
        let mut tenant = engine.session_for_tenant(tenant).unwrap();
        sql(
            &mut tenant,
            "CREATE TABLE t(id INT PRIMARY KEY,u INT UNIQUE)",
        );
        sql(&mut tenant, "INSERT INTO t VALUES(1,10)");
        if name == "alpha" {
            sql(&mut tenant, "UPDATE t SET id=2 WHERE id=1");
        }
        assert_eq!(
            sql(&mut tenant, "SELECT id FROM t").rows,
            vec![vec![Cell::Int(if name == "alpha" { 2 } else { 1 })]]
        );
    }
}

#[test]
fn named_single_column_primary_keys_preserve_constraints_and_shape_checks() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE t1(access_id INT NOT NULL DEFAULT 0,name VARCHAR(20),`rank` INT NOT NULL DEFAULT 0,PRIMARY KEY idx(access_id))",
    );
    sql(
        &mut s,
        "CREATE TABLE t2(faq_group_id INT NOT NULL DEFAULT 0,faq_id INT NOT NULL DEFAULT 0,access_id INT,PRIMARY KEY idx1(faq_id))",
    );
    sql(
        &mut s,
        "INSERT INTO t1 VALUES(1,'Everyone',2),(2,'Help',3),(3,'Technical Support',1),(4,'Chat User',4)",
    );
    sql(&mut s, "INSERT INTO t2 VALUES(261,265,1),(490,494,1)");
    assert_eq!(
        sql(&mut s,"SELECT t2.faq_id FROM t1 INNER JOIN t2 ON(t1.access_id=t2.access_id) LEFT JOIN t2 t ON(t.faq_group_id=t2.faq_group_id AND FIND_IN_SET(t.access_id,'1,4')<FIND_IN_SET(t2.access_id,'1,4')) WHERE t2.access_id IN(1,4) AND t.access_id IS NULL AND t2.faq_id IN(265)").rows,
        vec![vec![Cell::Int(265)]]
    );
    for statement in [
        "INSERT INTO t1 VALUES(1,'duplicate',0)",
        "INSERT INTO t2 VALUES(261,265,4)",
    ] {
        assert_eq!(s.execute(statement, &[], false).unwrap_err().code, 1062);
    }
    sql(
        &mut s,
        "CREATE TABLE named_constraint(id INT,CONSTRAINT pk_constraint PRIMARY KEY pk_index(id))",
    );
    sql(&mut s, "INSERT INTO named_constraint VALUES(1)");
    assert_eq!(
        s.execute("INSERT INTO named_constraint VALUES(1)", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    for statement in [
        "CREATE TABLE bad_multi(a INT,b INT,PRIMARY KEY named(a,b))",
        "CREATE TABLE bad_type(a INT,PRIMARY KEY named USING BTREE(a))",
        "CREATE TABLE bad_options(a INT,PRIMARY KEY named(a) COMMENT 'x')",
        "CREATE TABLE bad_characteristics(a INT,PRIMARY KEY named(a) DEFERRABLE)",
    ] {
        assert_eq!(
            s.execute(statement, &[], false).unwrap_err().code,
            1235,
            "{statement}"
        );
    }
}
