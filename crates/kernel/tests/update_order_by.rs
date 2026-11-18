mod common;

use common::{Fixture, sql};
use mors_kernel::engine::Cell;

#[test]
fn single_table_update_orders_source_rows_before_limit() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE t(id INT PRIMARY KEY,score INT,value INT)",
    );
    sql(
        &mut s,
        "INSERT INTO t VALUES(1,50,0),(2,20,0),(3,50,0),(4,40,0),(5,10,0)",
    );

    assert_eq!(
        sql(
            &mut s,
            "UPDATE t SET value=100+id WHERE id<=4 ORDER BY score DESC,id ASC LIMIT 1",
        )
        .affected,
        1
    );
    assert_eq!(
        sql(&mut s, "SELECT value FROM t WHERE id=1").rows,
        vec![vec![Cell::Int(101)]]
    );
    assert_eq!(
        sql(
            &mut s,
            "UPDATE t SET value=100+id WHERE id<=4 ORDER BY score DESC,id DESC LIMIT 1",
        )
        .affected,
        1
    );
    assert_eq!(
        sql(&mut s, "SELECT value FROM t WHERE id=3").rows,
        vec![vec![Cell::Int(103)]]
    );
    assert_eq!(
        sql(
            &mut s,
            "UPDATE t SET value=200+id WHERE id<=4 ORDER BY score ASC,id DESC LIMIT 2",
        )
        .affected,
        2
    );
    assert_eq!(
        sql(&mut s, "SELECT id,value FROM t ORDER BY id").rows,
        vec![
            vec![Cell::Int(1), Cell::Int(101)],
            vec![Cell::Int(2), Cell::Int(202)],
            vec![Cell::Int(3), Cell::Int(103)],
            vec![Cell::Int(4), Cell::Int(204)],
            vec![Cell::Int(5), Cell::Int(0)],
        ]
    );

    assert_eq!(
        sql(&mut s, "UPDATE t SET value=999 ORDER BY id DESC LIMIT 0",).affected,
        0
    );
    assert_eq!(
        sql(&mut s, "SELECT value FROM t WHERE id=5").rows,
        vec![vec![Cell::Int(0)]]
    );
    assert_eq!(
        sql(&mut s, "UPDATE t SET value=value WHERE id=1 ORDER BY id").affected,
        1
    );
}

#[test]
fn ordered_update_prepare_conflicts_and_rollback_are_atomic() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE t(id INT PRIMARY KEY,score INT,value INT UNIQUE)",
    );
    sql(&mut s, "INSERT INTO t VALUES(1,50,10),(2,20,20),(3,40,30)");

    sql(
        &mut s,
        "PREPARE ordered FROM 'UPDATE t SET value=? ORDER BY score ASC,id DESC LIMIT ?'",
    );
    sql(&mut s, "SET @value=40,@count=1");
    assert_eq!(
        sql(&mut s, "EXECUTE ordered USING @value,@count").affected,
        1
    );
    assert_eq!(
        sql(&mut s, "SELECT id,value FROM t ORDER BY id").rows,
        vec![
            vec![Cell::Int(1), Cell::Int(10)],
            vec![Cell::Int(2), Cell::Int(40)],
            vec![Cell::Int(3), Cell::Int(30)],
        ]
    );

    let before = sql(&mut s, "SELECT id,value FROM t ORDER BY id").rows;
    assert!(
        s.execute("UPDATE t SET value=60 ORDER BY id ASC LIMIT 2", &[], false)
            .is_err()
    );
    assert_eq!(
        sql(&mut s, "SELECT id,value FROM t ORDER BY id").rows,
        before
    );

    sql(&mut s, "BEGIN");
    assert_eq!(
        sql(
            &mut s,
            "UPDATE t SET value=value+100 ORDER BY id DESC LIMIT 1",
        )
        .affected,
        1
    );
    assert_eq!(
        sql(&mut s, "SELECT value FROM t WHERE id=3").rows,
        vec![vec![Cell::Int(130)]]
    );
    sql(&mut s, "ROLLBACK");
    assert_eq!(
        sql(&mut s, "SELECT id,value FROM t ORDER BY id").rows,
        before
    );

    assert!(
        s.execute(
            "PREPARE invalid FROM 'UPDATE t SET value=1 ORDER BY missing'",
            &[],
            false,
        )
        .is_err()
    );
    assert_eq!(
        sql(&mut s, "SELECT id,value FROM t ORDER BY id").rows,
        before
    );
}

#[test]
fn update_join_orders_and_limits_source_rows_and_pg_from_rejects_trailing_clauses() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(&mut s, "CREATE TABLE dst(id INT PRIMARY KEY,value INT)");
    sql(
        &mut s,
        "CREATE TABLE src(id INT PRIMARY KEY,value INT,priority INT)",
    );
    sql(&mut s, "INSERT INTO dst VALUES(1,0),(2,0)");
    sql(&mut s, "INSERT INTO src VALUES(1,10,20),(2,20,10)");

    assert_eq!(
        sql(
            &mut s,
            "UPDATE dst d JOIN src s ON s.id=d.id SET d.value=s.value ORDER BY s.priority DESC",
        )
        .affected,
        2
    );
    assert_eq!(
        sql(&mut s, "SELECT id,value FROM dst ORDER BY id").rows,
        vec![
            vec![Cell::Int(1), Cell::Int(10)],
            vec![Cell::Int(2), Cell::Int(20)],
        ]
    );

    sql(
        &mut s,
        "PREPARE ordered FROM 'UPDATE dst d JOIN src s ON s.id=d.id SET d.value=? ORDER BY s.priority ASC'",
    );
    sql(&mut s, "SET @value=99");
    assert_eq!(sql(&mut s, "EXECUTE ordered USING @value").affected, 2);
    assert_eq!(
        sql(&mut s, "SELECT DISTINCT value FROM dst").rows,
        vec![vec![Cell::Int(99)]]
    );
    assert!(
        s.execute(
            "UPDATE dst d JOIN src s ON s.id=d.id SET d.value=0 ORDER BY s.missing",
            &[],
            false,
        )
        .is_err()
    );
    assert!(
        s.execute(
            "UPDATE dst d SET value=0 FROM src s WHERE s.id=d.id ORDER BY s.priority",
            &[],
            false,
        )
        .is_err()
    );
    assert_eq!(
        sql(
            &mut s,
            "UPDATE dst d JOIN src s ON s.id=d.id SET d.value=s.value ORDER BY s.priority DESC LIMIT 1",
        )
        .affected,
        1
    );
    assert_eq!(
        sql(&mut s, "SELECT id,value FROM dst ORDER BY id").rows,
        vec![
            vec![Cell::Int(1), Cell::Int(10)],
            vec![Cell::Int(2), Cell::Int(99)]
        ]
    );
}

#[test]
fn join_update_limit_precedes_target_dedup_and_shares_prepare_and_rollback() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(&mut s, "CREATE TABLE dst(id INT PRIMARY KEY,value INT)");
    sql(&mut s, "CREATE TABLE aux(id INT PRIMARY KEY,value INT)");
    sql(
        &mut s,
        "CREATE TABLE src(dst_id INT,aux_id INT,value INT,priority INT)",
    );
    sql(&mut s, "INSERT INTO dst VALUES(1,0),(2,0)");
    sql(&mut s, "INSERT INTO aux VALUES(1,0),(2,0)");
    sql(
        &mut s,
        "INSERT INTO src VALUES(1,1,100,30),(1,1,90,20),(2,2,80,10)",
    );

    sql(
        &mut s,
        "PREPARE limited FROM 'UPDATE dst d JOIN src s ON s.dst_id=d.id JOIN aux a ON a.id=s.aux_id SET d.value=s.value,a.value=s.value ORDER BY s.priority DESC LIMIT ?'",
    );
    sql(&mut s, "SET @count=2");
    assert_eq!(sql(&mut s, "EXECUTE limited USING @count").affected, 2);
    assert_eq!(
        sql(&mut s, "SELECT id,value FROM dst ORDER BY id").rows,
        vec![
            vec![Cell::Int(1), Cell::Int(100)],
            vec![Cell::Int(2), Cell::Int(0)]
        ]
    );
    assert_eq!(
        sql(&mut s, "SELECT id,value FROM aux ORDER BY id").rows,
        vec![
            vec![Cell::Int(1), Cell::Int(100)],
            vec![Cell::Int(2), Cell::Int(0)]
        ]
    );

    sql(&mut s, "SET @count=3");
    assert_eq!(sql(&mut s, "EXECUTE limited USING @count").affected, 4);
    assert_eq!(
        sql(&mut s, "SELECT id,value FROM dst ORDER BY id").rows,
        vec![
            vec![Cell::Int(1), Cell::Int(100)],
            vec![Cell::Int(2), Cell::Int(80)]
        ]
    );
    assert_eq!(
        sql(&mut s, "SELECT id,value FROM aux ORDER BY id").rows,
        vec![
            vec![Cell::Int(1), Cell::Int(100)],
            vec![Cell::Int(2), Cell::Int(80)]
        ]
    );

    sql(&mut s, "SET @count=0");
    assert_eq!(sql(&mut s, "EXECUTE limited USING @count").affected, 0);
    let before_dst = sql(&mut s, "SELECT id,value FROM dst ORDER BY id").rows;
    let before_aux = sql(&mut s, "SELECT id,value FROM aux ORDER BY id").rows;
    sql(&mut s, "BEGIN");
    sql(&mut s, "SET @count=1");
    assert_eq!(sql(&mut s, "EXECUTE limited USING @count").affected, 2);
    sql(&mut s, "ROLLBACK");
    assert_eq!(
        sql(&mut s, "SELECT id,value FROM dst ORDER BY id").rows,
        before_dst
    );
    assert_eq!(
        sql(&mut s, "SELECT id,value FROM aux ORDER BY id").rows,
        before_aux
    );

    assert_eq!(
        sql(
            &mut s,
            "WITH chosen AS (SELECT dst_id,aux_id,value,priority FROM src WHERE priority=10) UPDATE dst d JOIN chosen s ON s.dst_id=d.id JOIN aux a ON a.id=s.aux_id SET d.value=s.value+1,a.value=s.value+1 LIMIT 1",
        )
        .affected,
        2
    );
    assert_eq!(
        sql(&mut s, "SELECT value FROM dst WHERE id=2").rows,
        vec![vec![Cell::Int(81)]]
    );
    assert_eq!(
        sql(&mut s, "SELECT value FROM aux WHERE id=2").rows,
        vec![vec![Cell::Int(81)]]
    );

    assert_eq!(
        sql(
            &mut s,
            "UPDATE dst d JOIN src s ON s.dst_id=d.id JOIN aux a ON a.id=s.aux_id SET d.value=7,a.value=7 WHERE s.dst_id=2 AND s.priority=10 LIMIT 1",
        )
        .affected,
        2
    );
    assert_eq!(
        sql(&mut s, "SELECT value FROM dst WHERE id=2").rows,
        vec![vec![Cell::Int(7)]]
    );
    assert_eq!(
        sql(&mut s, "SELECT value FROM aux WHERE id=2").rows,
        vec![vec![Cell::Int(7)]]
    );
}

#[test]
fn comma_targets_and_negative_join_limit_keep_their_errors() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(&mut s, "CREATE TABLE t1(id INT PRIMARY KEY,value INT)");
    sql(&mut s, "CREATE TABLE t2(id INT PRIMARY KEY,value INT)");
    sql(&mut s, "INSERT INTO t1 VALUES(1,10),(2,20)");
    sql(&mut s, "INSERT INTO t2 VALUES(1,10),(2,20)");
    let before_t1 = sql(&mut s, "SELECT id,value FROM t1 ORDER BY id").rows;
    let before_t2 = sql(&mut s, "SELECT id,value FROM t2 ORDER BY id").rows;

    assert!(
        s.execute(
            "UPDATE t1,t2 SET t1.value=30,t2.value=30 LIMIT 1",
            &[],
            false,
        )
        .is_err()
    );
    assert!(
        s.execute(
            "UPDATE t1 JOIN t2 ON t1.id=t2.id SET t1.value=30,t2.value=30 LIMIT -1",
            &[],
            false,
        )
        .is_err()
    );
    assert_eq!(
        sql(&mut s, "SELECT id,value FROM t1 ORDER BY id").rows,
        before_t1
    );
    assert_eq!(
        sql(&mut s, "SELECT id,value FROM t2 ORDER BY id").rows,
        before_t2
    );
}

#[test]
fn update_preserves_explicit_null_positions_through_prepare_and_rollback() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE dst(id INT PRIMARY KEY,score INT,value INT)",
    );
    sql(
        &mut s,
        "INSERT INTO dst VALUES(1,NULL,0),(2,20,0),(3,10,0),(4,NULL,0),(5,20,0)",
    );

    assert_eq!(
        sql(
            &mut s,
            "UPDATE dst SET value=id+100 ORDER BY score DESC NULLS FIRST,id ASC LIMIT 3",
        )
        .affected,
        3
    );
    let before = sql(&mut s, "SELECT id,value FROM dst ORDER BY id").rows;
    assert_eq!(
        before,
        vec![
            vec![Cell::Int(1), Cell::Int(101)],
            vec![Cell::Int(2), Cell::Int(102)],
            vec![Cell::Int(3), Cell::Int(0)],
            vec![Cell::Int(4), Cell::Int(104)],
            vec![Cell::Int(5), Cell::Int(0)],
        ]
    );

    sql(&mut s, "BEGIN");
    assert_eq!(
        sql(
            &mut s,
            "UPDATE dst SET value=id+200 ORDER BY score ASC NULLS LAST,id DESC LIMIT 2",
        )
        .affected,
        2
    );
    sql(&mut s, "ROLLBACK");
    assert_eq!(
        sql(&mut s, "SELECT id,value FROM dst ORDER BY id").rows,
        before
    );

    sql(&mut s, "CREATE TABLE aux(id INT PRIMARY KEY,note INT)");
    sql(
        &mut s,
        "INSERT INTO aux VALUES(1,NULL),(2,20),(3,10),(4,NULL),(5,20)",
    );
    sql(
        &mut s,
        "PREPARE null_update FROM 'UPDATE dst d JOIN aux a ON a.id=d.id SET d.value=? ORDER BY a.note ASC NULLS LAST,d.id DESC LIMIT ?'",
    );
    sql(&mut s, "SET @value=99,@count=1");
    assert_eq!(
        sql(&mut s, "EXECUTE null_update USING @value,@count").affected,
        1
    );
    assert_eq!(
        sql(&mut s, "SELECT value FROM dst WHERE id=3").rows,
        vec![vec![Cell::Int(99)]]
    );

    let guarded = sql(&mut s, "SELECT id,value FROM dst ORDER BY id").rows;
    for statement in [
        "UPDATE dst SET value=1 ORDER BY score ASC WITH FILL",
        "UPDATE dst SET value=1 ORDER BY score ASC NULLS FIRST LAST",
    ] {
        assert!(s.execute(statement, &[], false).is_err(), "{statement}");
    }
    assert_eq!(
        sql(&mut s, "SELECT id,value FROM dst ORDER BY id").rows,
        guarded
    );
}
