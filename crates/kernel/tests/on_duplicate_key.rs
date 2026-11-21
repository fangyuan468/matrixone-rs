mod common;

use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};

#[test]
fn insert_set_and_sql_prepare_evaluate_values_from_the_candidate_row() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE t(id INT PRIMARY KEY, amount INT, label VARCHAR(20))",
    );
    assert_eq!(
        sql(&mut s, "INSERT INTO t SET id=1,amount=10,label='old'",).affected,
        1
    );
    sql(
        &mut s,
        "PREPARE ins FROM 'INSERT INTO t SET id=?,amount=?,label=? ON DUPLICATE KEY UPDATE amount=amount+VALUES(amount),label=VALUES(label)'",
    );
    sql(&mut s, "SET @id=1,@amount=5,@label='new'");
    assert_eq!(
        sql(&mut s, "EXECUTE ins USING @id,@amount,@label").affected,
        1
    );
    sql(&mut s, "SET @amount=2,@label='latest'");
    sql(&mut s, "EXECUTE ins USING @id,@amount,@label");
    assert_eq!(
        sql(&mut s, "SELECT id,amount,label FROM t").rows,
        vec![vec![
            Cell::Int(1),
            Cell::Int(17),
            Cell::Text("latest".into())
        ]]
    );
    sql(&mut s, "DEALLOCATE PREPARE ins");
}

#[test]
fn sequential_conflicts_share_one_atomic_staged_state() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(&mut s, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    sql(&mut s, "INSERT INTO t VALUES(1,10)");
    assert_eq!(
        sql(
            &mut s,
            "INSERT INTO t VALUES(1,2),(2,5),(1,3) ON DUPLICATE KEY UPDATE v=v+VALUES(v)",
        )
        .affected,
        3
    );
    assert_eq!(
        sql(&mut s, "SELECT id,v FROM t ORDER BY id").rows,
        vec![
            vec![Cell::Int(1), Cell::Int(15)],
            vec![Cell::Int(2), Cell::Int(5)]
        ]
    );

    let error = s
        .execute(
            "INSERT INTO t VALUES(3,8),(1,20) ON DUPLICATE KEY UPDATE v=1/0",
            &[],
            false,
        )
        .unwrap_err();
    assert_ne!(error.code, 0);
    assert_eq!(
        sql(&mut s, "SELECT id,v FROM t ORDER BY id").rows,
        vec![
            vec![Cell::Int(1), Cell::Int(15)],
            vec![Cell::Int(2), Cell::Int(5)]
        ]
    );
}

#[test]
fn unique_conflicts_follow_primary_key_rules_and_preserve_indexes() {
    let mut fixture = Fixture::new();
    let mut s = fixture.session();
    sql(&mut s, "CREATE TABLE implicit_pk(a INT UNIQUE, v INT)");
    sql(
        &mut s,
        "INSERT INTO implicit_pk VALUES(1,1),(NULL,20),(NULL,30)",
    );
    sql(
        &mut s,
        "INSERT INTO implicit_pk VALUES(1,2),(3,3) ON DUPLICATE KEY UPDATE v=VALUES(v)+10",
    );
    assert_eq!(
        sql(&mut s, "SELECT a,v FROM implicit_pk ORDER BY a").rows,
        vec![
            vec![Cell::Null, Cell::Int(20)],
            vec![Cell::Null, Cell::Int(30)],
            vec![Cell::Int(1), Cell::Int(12)],
            vec![Cell::Int(3), Cell::Int(3)],
        ]
    );

    sql(
        &mut s,
        "CREATE TABLE cross_unique(a INT UNIQUE, b INT UNIQUE, v INT)",
    );
    sql(
        &mut s,
        "INSERT INTO cross_unique VALUES(10,100,0),(20,200,0)",
    );
    assert_eq!(
        s.execute(
            "INSERT INTO cross_unique VALUES(10,200,1) ON DUPLICATE KEY UPDATE v=v+1",
            &[],
            false,
        )
        .unwrap_err()
        .code,
        1062
    );
    assert_eq!(
        sql(&mut s, "SELECT a,b,v FROM cross_unique ORDER BY a").rows,
        vec![
            vec![Cell::Int(10), Cell::Int(100), Cell::Int(0)],
            vec![Cell::Int(20), Cell::Int(200), Cell::Int(0)],
        ]
    );

    sql(
        &mut s,
        "CREATE TABLE explicit_pk(id INT PRIMARY KEY, u INT UNIQUE, v INT)",
    );
    sql(
        &mut s,
        "INSERT INTO explicit_pk VALUES(1,10,100),(2,20,200)",
    );
    assert_eq!(
        sql(
            &mut s,
            "INSERT INTO explicit_pk VALUES(3,10,300) ON DUPLICATE KEY UPDATE v=v+1",
        )
        .affected,
        1
    );
    sql(
        &mut s,
        "INSERT INTO explicit_pk VALUES(1,30,300) ON DUPLICATE KEY UPDATE v=VALUES(v)",
    );
    assert_eq!(
        sql(&mut s, "SELECT id,u,v FROM explicit_pk ORDER BY id").rows,
        vec![
            vec![Cell::Int(1), Cell::Int(10), Cell::Int(300)],
            vec![Cell::Int(2), Cell::Int(20), Cell::Int(200)],
        ]
    );

    drop(s);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut s = fixture.session();
    assert_eq!(
        s.execute("INSERT INTO implicit_pk VALUES(1,99)", &[], false)
            .unwrap_err()
            .code,
        1062
    );
}

#[test]
fn insert_select_and_nested_values_expressions_share_the_conflict_path() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE dst(id INT PRIMARY KEY, v INT, label VARCHAR(50))",
    );
    sql(&mut s, "CREATE TABLE src(id INT, v INT, label VARCHAR(20))");
    sql(&mut s, "INSERT INTO dst VALUES(1,10,'old')");
    sql(&mut s, "INSERT INTO src VALUES(1,5,'new'),(2,7,'seven')");
    assert_eq!(
        sql(
            &mut s,
            "INSERT INTO dst(id,v,label) SELECT id,v,label FROM src ON DUPLICATE KEY UPDATE v=IF(v>VALUES(v),v,VALUES(v)),label=CONCAT(label,':',VALUES(label))",
        )
        .affected,
        2
    );
    assert_eq!(
        sql(&mut s, "SELECT id,v,label FROM dst ORDER BY id").rows,
        vec![
            vec![Cell::Int(1), Cell::Int(10), Cell::Text("old:new".into()),],
            vec![Cell::Int(2), Cell::Int(7), Cell::Text("seven".into())],
        ]
    );
}

#[test]
fn primary_and_unique_update_targets_are_rejected_during_prepare() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE t(id INT PRIMARY KEY, u INT UNIQUE, v INT)",
    );
    sql(&mut s, "INSERT INTO t VALUES(1,10,100)");
    for statement in [
        "INSERT INTO t VALUES(1,20,200) ON DUPLICATE KEY UPDATE id=id+1",
        "INSERT INTO t VALUES(2,10,200) ON DUPLICATE KEY UPDATE u=VALUES(u)",
    ] {
        let error = s.execute(statement, &[], false).unwrap_err();
        assert_eq!(error.code, 1105);
        assert_eq!(
            error.message,
            "internal error: do not support update primary key/unique key for on duplicate key update"
        );
    }
    let error = s
        .execute(
            "PREPARE bad FROM 'INSERT INTO t VALUES(?, ?, ?) ON DUPLICATE KEY UPDATE u=VALUES(u)'",
            &[],
            false,
        )
        .unwrap_err();
    assert_eq!(error.code, 1105);
    assert_eq!(
        sql(&mut s, "SELECT id,u,v FROM t").rows,
        vec![vec![Cell::Int(1), Cell::Int(10), Cell::Int(100)]]
    );
}

#[test]
fn auto_increment_primary_key_composite_unique_conflict_updates_existing_row() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE saga_step_states(id BIGINT AUTO_INCREMENT PRIMARY KEY,saga_id VARCHAR(255) NOT NULL,step_name VARCHAR(128) NOT NULL,step_index INT NOT NULL,status VARCHAR(32) NOT NULL DEFAULT 'pending',retry_count INT NOT NULL DEFAULT 0,UNIQUE INDEX idx_saga_step_unique(saga_id,step_index))",
    );
    sql(
        &mut s,
        "INSERT INTO saga_step_states(saga_id,step_name,step_index,status,retry_count) VALUES('saga-a','delete',0,'pending',0),('saga-b','delete',0,'pending',0)",
    );
    assert_eq!(
        sql(
            &mut s,
            "INSERT INTO saga_step_states(saga_id,step_name,step_index,status,retry_count) VALUES('saga-a','delete',0,'running',1) ON DUPLICATE KEY UPDATE status=VALUES(status),retry_count=VALUES(retry_count)",
        )
        .affected,
        1
    );
    assert_eq!(
        sql(
            &mut s,
            "SELECT id,saga_id,step_index,status,retry_count FROM saga_step_states ORDER BY id",
        )
        .rows,
        vec![
            vec![
                Cell::Int(1),
                Cell::Text("saga-a".into()),
                Cell::Int(0),
                Cell::Text("running".into()),
                Cell::Int(1),
            ],
            vec![
                Cell::Int(2),
                Cell::Text("saga-b".into()),
                Cell::Int(0),
                Cell::Text("pending".into()),
                Cell::Int(0),
            ],
        ]
    );
    sql(
        &mut s,
        "INSERT INTO saga_step_states(saga_id,step_name,step_index,status,retry_count) VALUES('saga-a','delete',0,'completed',2) ON DUPLICATE KEY UPDATE status=VALUES(status),retry_count=VALUES(retry_count)",
    );
    assert_eq!(
        sql(
            &mut s,
            "SELECT status,retry_count FROM saga_step_states WHERE id=1",
        )
        .rows,
        vec![vec![Cell::Text("completed".into()), Cell::Int(2)]]
    );
}

#[test]
fn non_unique_auto_increment_conflict_updates_share_update_high_water() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE t(id INT PRIMARY KEY,seq BIGINT AUTO_INCREMENT,value INT)",
    );
    sql(&mut s, "INSERT INTO t VALUES(1,1,10)");
    assert_eq!(
        sql(
            &mut s,
            "INSERT INTO t VALUES(1,100,20) ON DUPLICATE KEY UPDATE seq=VALUES(seq)+100,value=VALUES(value)",
        )
        .affected,
        1
    );
    sql(&mut s, "INSERT INTO t VALUES(2,NULL,30)");
    sql(
        &mut s,
        "INSERT INTO t VALUES(1,5,40) ON DUPLICATE KEY UPDATE seq=seq,value=VALUES(value)",
    );
    sql(&mut s, "INSERT INTO t VALUES(3,NULL,50)");
    sql(
        &mut s,
        "INSERT INTO t VALUES(3,1,60) ON DUPLICATE KEY UPDATE seq=0,value=VALUES(value)",
    );
    sql(&mut s, "INSERT INTO t VALUES(4,NULL,70)");
    sql(
        &mut s,
        "INSERT INTO t VALUES(4,1,70) ON DUPLICATE KEY UPDATE seq=-10",
    );
    sql(&mut s, "INSERT INTO t VALUES(5,NULL,80)");
    sql(
        &mut s,
        "INSERT INTO t VALUES(5,1,80) ON DUPLICATE KEY UPDATE seq=7",
    );
    sql(&mut s, "INSERT INTO t VALUES(6,NULL,90)");
    assert_eq!(
        sql(&mut s, "SELECT id,seq,value FROM t ORDER BY id").rows,
        vec![
            vec![Cell::Int(1), Cell::Int(200), Cell::Int(40)],
            vec![Cell::Int(2), Cell::Int(201), Cell::Int(30)],
            vec![Cell::Int(3), Cell::Int(0), Cell::Int(60)],
            vec![Cell::Int(4), Cell::Int(-10), Cell::Int(70)],
            vec![Cell::Int(5), Cell::Int(7), Cell::Int(80)],
            vec![Cell::Int(6), Cell::Int(205), Cell::Int(90)],
        ]
    );
}

#[test]
fn odku_multiple_auto_increment_prepare_rollback_and_restart_share_sequences() {
    let mut fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE t(id INT PRIMARY KEY,a INT AUTO_INCREMENT,b BIGINT AUTO_INCREMENT,v INT)",
    );
    sql(&mut s, "INSERT INTO t VALUES(1,1,1,0)");
    sql(
        &mut s,
        "PREPARE odku_auto FROM 'INSERT INTO t VALUES(?,?,?,?) ON DUPLICATE KEY UPDATE a=VALUES(a),b=VALUES(b),v=VALUES(v)'",
    );
    sql(&mut s, "SET @id=1,@a=200,@b=300,@v=9");
    sql(&mut s, "BEGIN");
    sql(&mut s, "EXECUTE odku_auto USING @id,@a,@b,@v");
    sql(&mut s, "ROLLBACK");
    assert_eq!(
        sql(&mut s, "SELECT id,a,b,v FROM t").rows,
        vec![vec![Cell::Int(1), Cell::Int(1), Cell::Int(1), Cell::Int(0)]]
    );

    sql(&mut s, "INSERT INTO t(id,v) VALUES(2,10)");
    assert_eq!(
        sql(&mut s, "SELECT a,b FROM t WHERE id=2").rows,
        vec![vec![Cell::Int(201), Cell::Int(301)]]
    );
    sql(&mut s, "SET @id=2,@a=500,@b=600,@v=11");
    sql(&mut s, "EXECUTE odku_auto USING @id,@a,@b,@v");
    sql(&mut s, "DEALLOCATE PREPARE odku_auto");
    sql(&mut s, "INSERT INTO t(id,v) VALUES(3,12)");
    assert_eq!(
        sql(
            &mut s,
            "SELECT id,a,b,v FROM t WHERE id IN(2,3) ORDER BY id"
        )
        .rows,
        vec![
            vec![Cell::Int(2), Cell::Int(500), Cell::Int(600), Cell::Int(11)],
            vec![Cell::Int(3), Cell::Int(501), Cell::Int(601), Cell::Int(12)],
        ]
    );

    drop(s);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut s = fixture.session();
    sql(&mut s, "INSERT INTO t(id,v) VALUES(4,13)");
    assert_eq!(
        sql(&mut s, "SELECT a,b FROM t WHERE id=4").rows,
        vec![vec![Cell::Int(502), Cell::Int(602)]]
    );
}

#[test]
fn odku_temporary_auto_increment_rollback_and_errors_are_atomic() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TEMPORARY TABLE tmp(id INT PRIMARY KEY,seq INT AUTO_INCREMENT,required INT NOT NULL)",
    );
    sql(&mut s, "INSERT INTO tmp VALUES(1,1,0)");
    sql(
        &mut s,
        "INSERT INTO tmp VALUES(1,50,1) ON DUPLICATE KEY UPDATE seq=VALUES(seq),required=VALUES(required)",
    );
    sql(&mut s, "BEGIN");
    sql(
        &mut s,
        "INSERT INTO tmp VALUES(1,100,2) ON DUPLICATE KEY UPDATE seq=VALUES(seq),required=VALUES(required)",
    );
    sql(&mut s, "ROLLBACK");
    assert_eq!(
        sql(&mut s, "SELECT id,seq,required FROM tmp").rows,
        vec![vec![Cell::Int(1), Cell::Int(50), Cell::Int(1)]]
    );

    sql(&mut s, "INSERT INTO tmp VALUES(2,NULL,0)");
    let error = s
        .execute(
            "INSERT INTO tmp VALUES(2,200,1) ON DUPLICATE KEY UPDATE seq=NULL",
            &[],
            false,
        )
        .unwrap_err();
    assert_eq!(error.code, 3819);
    assert_eq!(
        sql(&mut s, "SELECT id,seq,required FROM tmp WHERE id=2").rows,
        vec![vec![Cell::Int(2), Cell::Int(101), Cell::Int(0)]]
    );
    sql(&mut s, "INSERT INTO tmp VALUES(3,NULL,0)");
    assert_eq!(
        sql(&mut s, "SELECT id,seq,required FROM tmp ORDER BY id").rows,
        vec![
            vec![Cell::Int(1), Cell::Int(50), Cell::Int(1)],
            vec![Cell::Int(2), Cell::Int(101), Cell::Int(0)],
            vec![Cell::Int(3), Cell::Int(201), Cell::Int(0)],
        ]
    );
}

#[test]
fn odku_unsigned_auto_increment_exhaustion_and_unique_target_guards() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE u(id INT PRIMARY KEY,seq BIGINT UNSIGNED AUTO_INCREMENT)",
    );
    sql(&mut s, "INSERT INTO u VALUES(1,NULL)");
    sql(
        &mut s,
        "INSERT INTO u VALUES(1,18446744073709551615) ON DUPLICATE KEY UPDATE seq=VALUES(seq)",
    );
    assert_eq!(
        s.execute("INSERT INTO u VALUES(2,NULL)", &[], false)
            .unwrap_err()
            .code,
        1690
    );
    assert_eq!(
        sql(&mut s, "SELECT id,seq FROM u").rows,
        vec![vec![Cell::Int(1), Cell::UInt(u64::MAX)]]
    );

    sql(
        &mut s,
        "CREATE TABLE guarded(id INT PRIMARY KEY AUTO_INCREMENT,u INT UNIQUE AUTO_INCREMENT,seq INT AUTO_INCREMENT)",
    );
    sql(&mut s, "INSERT INTO guarded VALUES(1,1,1)");
    for statement in [
        "INSERT INTO guarded VALUES(1,1,1) ON DUPLICATE KEY UPDATE id=2",
        "INSERT INTO guarded VALUES(1,1,1) ON DUPLICATE KEY UPDATE u=2",
    ] {
        let error = s.execute(statement, &[], false).unwrap_err();
        assert_eq!(error.code, 1105, "{statement}");
    }
    assert_eq!(
        sql(&mut s, "SELECT id,u,seq FROM guarded").rows,
        vec![vec![Cell::Int(1), Cell::Int(1), Cell::Int(1)]]
    );
}
