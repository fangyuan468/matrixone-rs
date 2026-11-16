mod common;

use common::{Fixture, sql};
use mors_kernel::engine::Cell;

#[test]
fn comma_join_and_derived_sources_share_the_original_row_projection() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(&mut s, "CREATE TABLE t1(a INT,b INT DEFAULT 289)");
    sql(&mut s, "CREATE TABLE t2(a INT,b INT DEFAULT 333)");
    sql(&mut s, "INSERT INTO t1(a) VALUES(1),(2)");
    sql(&mut s, "INSERT INTO t2(a) VALUES(2),(3)");

    assert_eq!(
        sql(
            &mut s,
            "UPDATE t1,t2 SET t1.a=t2.a+10,t2.a=t1.a+100 WHERE t1.a=1 AND t2.a=2",
        )
        .affected,
        2
    );
    assert_eq!(
        sql(&mut s, "SELECT a FROM t1 ORDER BY a").rows,
        vec![vec![Cell::Int(2)], vec![Cell::Int(12)]]
    );
    assert_eq!(
        sql(&mut s, "SELECT a FROM t2 ORDER BY a").rows,
        vec![vec![Cell::Int(3)], vec![Cell::Int(101)]]
    );

    sql(&mut s, "UPDATE t2 SET a=2 WHERE a=101");
    sql(
        &mut s,
        "UPDATE t1 JOIN t2 ON t1.a=t2.a SET t1.b=DEFAULT,t2.a=DEFAULT",
    );
    assert_eq!(
        sql(&mut s, "SELECT b FROM t1 WHERE a=2").rows,
        vec![vec![Cell::Int(289)]]
    );
    assert_eq!(
        sql(&mut s, "SELECT a,b FROM t2 WHERE a IS NULL").rows,
        vec![vec![Cell::Null, Cell::Int(333)]]
    );

    sql(&mut s, "CREATE TABLE source(id INT,value INT)");
    sql(&mut s, "INSERT INTO source VALUES(2,77)");
    sql(
        &mut s,
        "UPDATE t1 AS target,(SELECT id,value FROM source) AS input SET target.b=input.value WHERE target.a=input.id",
    );
    assert_eq!(
        sql(&mut s, "SELECT b FROM t1 WHERE a=2").rows,
        vec![vec![Cell::Int(77)]]
    );

    sql(&mut s, "CREATE TABLE n1(id INT,v INT)");
    sql(&mut s, "CREATE TABLE n2(id INT,w INT)");
    sql(&mut s, "INSERT INTO n1 VALUES(1,10)");
    sql(&mut s, "INSERT INTO n2 VALUES(1,20)");
    assert_eq!(
        sql(
            &mut s,
            "UPDATE n1 NATURAL JOIN n2 SET n1.v=n2.w,n2.w=n1.v+1"
        )
        .affected,
        2
    );
    assert_eq!(
        sql(&mut s, "SELECT v,w FROM n1 JOIN n2 USING(id)").rows,
        vec![vec![Cell::Int(20), Cell::Int(11)]]
    );
}

#[test]
fn primary_keys_indexes_and_automatic_timestamps_use_the_write_owner() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE left_t(id INT PRIMARY KEY,u INT UNIQUE,v INT,stamp DATETIME ON UPDATE CURRENT_TIMESTAMP)",
    );
    sql(&mut s, "CREATE TABLE right_t(id INT PRIMARY KEY,v INT)");
    sql(
        &mut s,
        "INSERT INTO left_t VALUES(1,10,100,NULL),(2,20,200,NULL)",
    );
    sql(&mut s, "INSERT INTO right_t VALUES(1,7),(2,8)");
    sql(
        &mut s,
        "UPDATE left_t JOIN right_t ON left_t.id=right_t.id SET left_t.id=left_t.id+100,left_t.v=right_t.v,right_t.v=left_t.v+1 WHERE left_t.id=1",
    );
    assert_eq!(
        sql(
            &mut s,
            "SELECT id,u,v,stamp IS NOT NULL FROM left_t ORDER BY id"
        )
        .rows,
        vec![
            vec![Cell::Int(2), Cell::Int(20), Cell::Int(200), Cell::Int(0)],
            vec![Cell::Int(101), Cell::Int(10), Cell::Int(7), Cell::Int(1)],
        ]
    );
    assert_eq!(
        sql(&mut s, "SELECT v FROM right_t WHERE id=1").rows,
        vec![vec![Cell::Int(101)]]
    );

    let before_left = sql(&mut s, "SELECT id,u,v FROM left_t ORDER BY id").rows;
    let before_right = sql(&mut s, "SELECT id,v FROM right_t ORDER BY id").rows;
    assert_eq!(
        s.execute(
            "UPDATE left_t JOIN right_t ON right_t.id=1 AND left_t.id=101 SET left_t.id=2,right_t.v=999 WHERE left_t.id=101",
            &[],
            false,
        )
        .unwrap_err()
        .code,
        1062
    );
    assert_eq!(
        sql(&mut s, "SELECT id,u,v FROM left_t ORDER BY id").rows,
        before_left
    );
    assert_eq!(
        sql(&mut s, "SELECT id,v FROM right_t ORDER BY id").rows,
        before_right
    );

    assert!(
        s.execute(
            "UPDATE left_t JOIN right_t ON right_t.id=1 AND left_t.id=101 SET left_t.u=20,right_t.v=888 WHERE left_t.id=101",
            &[],
            false,
        )
        .is_err()
    );
    assert_eq!(
        sql(&mut s, "SELECT id,u,v FROM left_t ORDER BY id").rows,
        before_left
    );
    assert_eq!(
        sql(&mut s, "SELECT id,v FROM right_t ORDER BY id").rows,
        before_right
    );

    assert!(
        s.execute(
            "UPDATE left_t JOIN right_t ON right_t.id=1 AND left_t.id=101 SET left_t.v=777,right_t.id=2 WHERE left_t.id=101",
            &[],
            false,
        )
        .is_err()
    );
    assert_eq!(
        sql(&mut s, "SELECT id,u,v FROM left_t ORDER BY id").rows,
        before_left
    );
    assert_eq!(
        sql(&mut s, "SELECT id,v FROM right_t ORDER BY id").rows,
        before_right
    );

    assert!(
        s.execute(
            "UPDATE left_t JOIN right_t ON right_t.id=1 AND left_t.id=101 SET left_t.v=777,right_t.v='invalid' WHERE left_t.id=101",
            &[],
            false,
        )
        .is_err()
    );
    assert_eq!(
        sql(&mut s, "SELECT id,u,v FROM left_t ORDER BY id").rows,
        before_left
    );
    assert_eq!(
        sql(&mut s, "SELECT id,v FROM right_t ORDER BY id").rows,
        before_right
    );
}

#[test]
fn duplicate_rows_are_written_once_and_prepare_binds_empty_results() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(&mut s, "CREATE TABLE a(id INT,value INT)");
    sql(&mut s, "CREATE TABLE b(id INT,value INT)");
    sql(&mut s, "INSERT INTO a VALUES(1,5),(1,5)");
    sql(&mut s, "INSERT INTO b VALUES(1,20),(1,30)");
    assert_eq!(
        sql(&mut s, "UPDATE a JOIN b ON a.id=b.id SET a.value=b.value",).affected,
        2
    );
    assert_eq!(
        sql(&mut s, "SELECT count(*) FROM a WHERE value=20").rows,
        vec![vec![Cell::Int(2)]]
    );

    sql(
        &mut s,
        "PREPARE change FROM 'UPDATE a JOIN b ON a.id=b.id SET a.value=? WHERE a.id=?'",
    );
    sql(&mut s, "SET @value=55,@id=-1");
    assert_eq!(sql(&mut s, "EXECUTE change USING @value,@id").affected, 0);
    sql(&mut s, "SET @id=1");
    assert_eq!(sql(&mut s, "EXECUTE change USING @value,@id").affected, 2);
    assert_eq!(
        sql(&mut s, "SELECT DISTINCT value FROM a").rows,
        vec![vec![Cell::Int(55)]]
    );
    for statement in [
        "PREPARE invalid FROM 'UPDATE a JOIN b ON a.id=b.id SET a.value=missing'",
        "PREPARE invalid FROM 'UPDATE a JOIN b ON a.id=b.id SET b.missing=1'",
    ] {
        assert!(s.execute(statement, &[], false).is_err(), "{statement}");
    }
}

#[test]
fn privileges_cover_every_target_and_read_only_source() {
    let fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = engine.session();
    for statement in [
        "CREATE ROLE writer",
        "CREATE USER actor IDENTIFIED BY 'synthetic' DEFAULT ROLE writer",
        "CREATE TABLE a(id INT,value INT)",
        "CREATE TABLE b(id INT,value INT)",
        "INSERT INTO a VALUES(1,1)",
        "INSERT INTO b VALUES(1,10)",
        "GRANT UPDATE ON TABLE default.a TO writer",
        "GRANT SELECT ON TABLE default.b TO writer",
    ] {
        sql(&mut admin, statement);
    }
    let identity = engine
        .internal_account_user("sys", "actor", None)
        .unwrap()
        .unwrap()
        .session;
    let mut actor = engine.session_for_user(identity).unwrap();
    sql(
        &mut actor,
        "UPDATE a JOIN b ON a.id=b.id SET a.value=b.value",
    );
    assert!(
        actor
            .execute(
                "UPDATE a JOIN b ON a.id=b.id SET a.value=1,b.value=2",
                &[],
                false,
            )
            .is_err()
    );
    sql(&mut admin, "GRANT UPDATE ON TABLE default.b TO writer");
    sql(
        &mut actor,
        "UPDATE a JOIN b ON a.id=b.id SET a.value=1,b.value=2",
    );

    sql(&mut admin, "CREATE TABLE c(id INT,value INT)");
    sql(&mut admin, "INSERT INTO c VALUES(1,90)");
    assert!(
        actor
            .execute(
                "UPDATE a JOIN (SELECT id,value FROM c) AS input ON a.id=input.id SET a.value=input.value",
                &[],
                false,
            )
            .is_err()
    );
    sql(&mut admin, "GRANT SELECT ON TABLE default.c TO writer");
    sql(
        &mut actor,
        "UPDATE a JOIN c ON a.id=c.id SET a.value=c.value",
    );
    assert_eq!(
        sql(&mut admin, "SELECT value FROM a").rows,
        vec![vec![Cell::Int(90)]]
    );
}

#[test]
fn temporary_targets_are_rejected_before_any_write() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(&mut s, "CREATE TABLE a(id INT,value INT)");
    sql(&mut s, "CREATE TABLE b(id INT,value INT)");
    sql(&mut s, "CREATE TEMPORARY TABLE a(id INT,value INT)");
    sql(&mut s, "INSERT INTO a VALUES(1,1)");
    sql(&mut s, "INSERT INTO b VALUES(1,2)");
    assert!(
        s.execute(
            "UPDATE a JOIN b ON a.id=b.id SET a.value=b.value,b.value=9",
            &[],
            false,
        )
        .is_err()
    );
    assert_eq!(
        sql(&mut s, "SELECT value FROM b").rows,
        vec![vec![Cell::Int(2)]]
    );
}
