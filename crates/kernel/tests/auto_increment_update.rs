mod common;

use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};

#[test]
fn single_table_update_preserves_zero_and_autonomous_high_water() {
    let mut fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE t(id BIGINT PRIMARY KEY AUTO_INCREMENT,value INT UNIQUE)",
    );
    sql(&mut s, "INSERT INTO t(value) VALUES(10),(20)");

    assert_eq!(sql(&mut s, "UPDATE t SET id=0 WHERE id=1").affected, 1);
    sql(&mut s, "INSERT INTO t(value) VALUES(30)");
    assert_eq!(
        sql(&mut s, "SELECT id,value FROM t ORDER BY value").rows,
        vec![
            vec![Cell::Int(0), Cell::Int(10)],
            vec![Cell::Int(2), Cell::Int(20)],
            vec![Cell::Int(3), Cell::Int(30)],
        ]
    );

    sql(&mut s, "UPDATE t SET id=200 WHERE id=3");
    sql(&mut s, "INSERT INTO t(value) VALUES(40)");
    sql(&mut s, "BEGIN");
    sql(&mut s, "UPDATE t SET id=300 WHERE id=2");
    sql(&mut s, "ROLLBACK");
    sql(&mut s, "INSERT INTO t(value) VALUES(50)");
    let before = sql(&mut s, "SELECT id,value FROM t ORDER BY value").rows;
    assert_eq!(
        before,
        vec![
            vec![Cell::Int(0), Cell::Int(10)],
            vec![Cell::Int(2), Cell::Int(20)],
            vec![Cell::Int(200), Cell::Int(30)],
            vec![Cell::Int(201), Cell::Int(40)],
            vec![Cell::Int(301), Cell::Int(50)],
        ]
    );

    let error = s
        .execute("UPDATE t SET id=400,value=10 WHERE id=2", &[], false)
        .unwrap_err();
    assert_eq!(error.code, 1062);
    assert_eq!(
        sql(&mut s, "SELECT id,value FROM t ORDER BY value").rows,
        before
    );
    sql(&mut s, "INSERT INTO t(value) VALUES(60)");
    assert_eq!(
        sql(&mut s, "SELECT id FROM t WHERE value=60").rows,
        vec![vec![Cell::Int(401)]]
    );

    drop(s);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut s = fixture.session();
    sql(&mut s, "INSERT INTO t(value) VALUES(70)");
    assert_eq!(
        sql(&mut s, "SELECT id FROM t WHERE value=70").rows,
        vec![vec![Cell::Int(402)]]
    );
}

#[test]
fn multiple_columns_reject_null_and_keep_odku_boundary() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE t(a INT AUTO_INCREMENT,b INT AUTO_INCREMENT,v INT)",
    );
    sql(&mut s, "INSERT INTO t VALUES(NULL,NULL,0),(NULL,NULL,0)");
    sql(&mut s, "INSERT INTO t VALUES(100,200,0),(NULL,NULL,0)");
    let before = sql(&mut s, "SELECT a,b FROM t ORDER BY a").rows;
    for statement in ["UPDATE t SET a=NULL", "UPDATE t SET b=NULL"] {
        let error = s.execute(statement, &[], false).unwrap_err();
        assert_eq!(error.code, 3819, "{statement}");
        assert_eq!(sql(&mut s, "SELECT a,b FROM t ORDER BY a").rows, before);
    }

    assert_eq!(
        sql(&mut s, "UPDATE t SET a=300,b=400 WHERE v=0").affected,
        4
    );
    sql(&mut s, "INSERT INTO t(v) VALUES(1)");
    assert_eq!(
        sql(&mut s, "SELECT a,b FROM t WHERE v=1").rows,
        vec![vec![Cell::Int(301), Cell::Int(401)]]
    );
    sql(
        &mut s,
        "PREPARE auto_update FROM 'UPDATE t SET a=?,b=? WHERE v=1'",
    );
    sql(&mut s, "SET @a=500,@b=600");
    sql(&mut s, "EXECUTE auto_update USING @a,@b");
    sql(&mut s, "INSERT INTO t(v) VALUES(2)");
    assert_eq!(
        sql(&mut s, "SELECT a,b FROM t WHERE v IN(1,2) ORDER BY v").rows,
        vec![
            vec![Cell::Int(500), Cell::Int(600)],
            vec![Cell::Int(501), Cell::Int(601)],
        ]
    );

    sql(
        &mut s,
        "CREATE TABLE o(k INT PRIMARY KEY,a INT AUTO_INCREMENT)",
    );
    sql(&mut s, "INSERT INTO o VALUES(1,1)");
    assert!(
        s.execute(
            "INSERT INTO o VALUES(1,2) ON DUPLICATE KEY UPDATE a=3",
            &[],
            false,
        )
        .is_err()
    );
    assert_eq!(
        sql(&mut s, "SELECT k,a FROM o").rows,
        vec![vec![Cell::Int(1), Cell::Int(1)]]
    );
}

#[test]
fn join_from_multi_target_and_ordered_updates_share_high_water() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE dst(id INT AUTO_INCREMENT PRIMARY KEY,src_id INT,value INT)",
    );
    sql(
        &mut s,
        "CREATE TABLE src(src_id INT PRIMARY KEY,new_id INT,value INT)",
    );
    sql(&mut s, "INSERT INTO dst VALUES(NULL,1,0),(NULL,2,0)");
    sql(&mut s, "INSERT INTO src VALUES(1,10,100),(2,20,200)");
    assert_eq!(
        sql(
            &mut s,
            "UPDATE dst d JOIN src s ON s.src_id=d.src_id SET d.id=s.new_id,d.value=s.value",
        )
        .affected,
        2
    );
    sql(&mut s, "INSERT INTO dst(src_id,value) VALUES(3,0)");
    assert_eq!(
        sql(&mut s, "SELECT id FROM dst WHERE src_id=3").rows,
        vec![vec![Cell::Int(21)]]
    );

    sql(&mut s, "INSERT INTO src VALUES(3,30,300)");
    sql(
        &mut s,
        "UPDATE dst d SET id=s.new_id,value=s.value FROM src s WHERE s.src_id=d.src_id AND d.id=21",
    );
    sql(
        &mut s,
        "CREATE TABLE other(id INT AUTO_INCREMENT PRIMARY KEY,dst_id INT)",
    );
    sql(&mut s, "INSERT INTO other VALUES(NULL,10)");
    sql(
        &mut s,
        "UPDATE dst d JOIN other o ON o.dst_id=d.id SET d.id=40,o.id=40",
    );
    sql(&mut s, "INSERT INTO other(dst_id) VALUES(40)");
    assert_eq!(
        sql(&mut s, "SELECT id FROM other ORDER BY id").rows,
        vec![vec![Cell::Int(40)], vec![Cell::Int(41)]]
    );

    assert_eq!(
        sql(&mut s, "UPDATE dst SET id=id+100 ORDER BY id DESC LIMIT 1").affected,
        1
    );
    sql(&mut s, "INSERT INTO dst(src_id,value) VALUES(4,0)");
    assert_eq!(
        sql(&mut s, "SELECT id FROM dst ORDER BY id").rows,
        vec![
            vec![Cell::Int(20)],
            vec![Cell::Int(30)],
            vec![Cell::Int(140)],
            vec![Cell::Int(141)],
        ]
    );
}

#[test]
fn unsigned_update_keeps_zero_and_detects_exhaustion() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE u(id BIGINT UNSIGNED AUTO_INCREMENT PRIMARY KEY)",
    );
    sql(&mut s, "INSERT INTO u VALUES(NULL)");
    sql(&mut s, "UPDATE u SET id=0 WHERE id=1");
    sql(&mut s, "INSERT INTO u VALUES(NULL)");
    assert_eq!(
        sql(&mut s, "SELECT id FROM u ORDER BY id").rows,
        vec![vec![Cell::UInt(0)], vec![Cell::UInt(2)]]
    );
    sql(&mut s, "UPDATE u SET id=18446744073709551615 WHERE id=2");
    assert_eq!(
        s.execute("INSERT INTO u VALUES(NULL)", &[], false)
            .unwrap_err()
            .code,
        1690
    );
    assert_eq!(
        sql(&mut s, "SELECT id FROM u ORDER BY id").rows,
        vec![vec![Cell::UInt(0)], vec![Cell::UInt(u64::MAX)]]
    );
}
