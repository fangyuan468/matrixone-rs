mod common;

use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};

const DEFAULT_MODE: &str = "ERROR_FOR_DIVISION_BY_ZERO,STRICT_TRANS_TABLES";
const NO_AUTO_MODE: &str = "ERROR_FOR_DIVISION_BY_ZERO,NO_AUTO_VALUE_ON_ZERO,STRICT_TRANS_TABLES";

#[test]
fn session_assignment_normalizes_supported_modes_and_preserves_atomicity() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    let mut other = fixture.session();
    assert_eq!(
        sql(&mut session, "SELECT @@sql_mode,@@global.sql_mode").rows,
        vec![vec![
            Cell::Text(DEFAULT_MODE.into()),
            Cell::Text(DEFAULT_MODE.into())
        ]]
    );

    sql(&mut session, "SET @old_sql_mode=@@sql_mode");
    sql(
        &mut session,
        "SET SESSION sql_mode='strict_trans_tables,no_auto_value_on_zero,NO_AUTO_VALUE_ON_ZERO   '",
    );
    assert_eq!(
        sql(&mut session, "SELECT @@session.sql_mode").rows,
        vec![vec![Cell::Text(
            "NO_AUTO_VALUE_ON_ZERO,STRICT_TRANS_TABLES".into()
        )]]
    );
    sql(
        &mut session,
        "SET sql_mode=CONCAT_WS(',',@@sql_mode,'ERROR_FOR_DIVISION_BY_ZERO')",
    );
    assert_eq!(
        sql(&mut session, "SELECT @@sql_mode").rows,
        vec![vec![Cell::Text(NO_AUTO_MODE.into())]]
    );
    assert_eq!(
        sql(&mut other, "SELECT @@sql_mode").rows,
        vec![vec![Cell::Text(DEFAULT_MODE.into())]]
    );
    sql(&mut session, "SET LOCAL sql_mode=@old_sql_mode");
    assert_eq!(
        sql(&mut session, "SELECT @@sql_mode").rows,
        vec![vec![Cell::Text(DEFAULT_MODE.into())]]
    );

    for statement in [
        "SET GLOBAL sql_mode=''",
        "SET @@global.sql_mode=''",
        "SET sql_mode='ONLY_FULL_GROUP_BY'",
        "SET sql_mode='STRICT_ALL_TABLES'",
        "SET sql_mode='NO_AUTO_VALUE_ON_ZERO,UNKNOWN_MODE'",
        "SET sql_mode=1",
        "SET sql_mode=NULL",
        "SET sql_mode='',autocommit=1",
    ] {
        assert!(
            session.execute(statement, &[], false).is_err(),
            "{statement}"
        );
    }
    assert_eq!(
        sql(&mut session, "SELECT @@sql_mode").rows,
        vec![vec![Cell::Text(DEFAULT_MODE.into())]]
    );
    sql(
        &mut session,
        "SET @@session.sql_mode='NO_AUTO_VALUE_ON_ZERO'",
    );
    sql(&mut session, "SET sql_mode=DEFAULT");
    assert_eq!(
        sql(&mut session, "SELECT @@sql_mode").rows,
        vec![vec![Cell::Text(DEFAULT_MODE.into())]]
    );
}

#[test]
fn division_by_zero_uses_the_live_session_mode_for_plain_and_prepared_dml() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE t(id INT PRIMARY KEY,value INT)");

    sql(&mut session, "SET sql_mode=''");
    sql(
        &mut session,
        "INSERT INTO t VALUES(1,10/0),(2,10 DIV 0),(3,10%0)",
    );
    assert_eq!(
        sql(&mut session, "SELECT value FROM t ORDER BY id").rows,
        vec![vec![Cell::Null], vec![Cell::Null], vec![Cell::Null]]
    );

    sql(&mut session, "TRUNCATE TABLE t");
    sql(&mut session, "SET sql_mode='STRICT_TRANS_TABLES'");
    sql(&mut session, "INSERT INTO t VALUES(1,10/0)");
    sql(&mut session, "SET sql_mode='ERROR_FOR_DIVISION_BY_ZERO'");
    sql(&mut session, "INSERT INTO t VALUES(2,10 DIV 0)");
    assert_eq!(
        sql(&mut session, "SELECT value FROM t ORDER BY id").rows,
        vec![vec![Cell::Null], vec![Cell::Null]]
    );

    sql(
        &mut session,
        "SET sql_mode='STRICT_TRANS_TABLES,ERROR_FOR_DIVISION_BY_ZERO'",
    );
    sql(&mut session, "INSERT INTO t VALUES(10,100)");
    for statement in [
        "INSERT INTO t VALUES(3,10/0)",
        "INSERT INTO t VALUES(4,10 DIV 0)",
        "INSERT INTO t VALUES(5,10%0)",
        "UPDATE t SET value=10/0 WHERE id=10",
    ] {
        let error = session.execute(statement, &[], false).unwrap_err();
        assert_eq!((error.code, error.state), (1365, "22001"), "{statement}");
    }
    assert_eq!(
        sql(&mut session, "SELECT value FROM t WHERE id=10").rows,
        vec![vec![Cell::Int(100)]]
    );
    assert_eq!(
        sql(&mut session, "SELECT 10/0,10 DIV 0,10%0").rows,
        vec![vec![Cell::Null, Cell::Null, Cell::Null]]
    );

    sql(
        &mut session,
        "PREPARE div_insert FROM 'INSERT INTO t VALUES(?,10/0)'",
    );
    sql(&mut session, "SET @id=11");
    assert_eq!(
        session
            .execute("EXECUTE div_insert USING @id", &[], false)
            .unwrap_err()
            .code,
        1365
    );
    sql(&mut session, "SET sql_mode=''");
    sql(&mut session, "EXECUTE div_insert USING @id");
    assert_eq!(
        sql(&mut session, "SELECT value FROM t WHERE id=11").rows,
        vec![vec![Cell::Null]]
    );
    sql(&mut session, "SET sql_mode=DEFAULT");
    sql(&mut session, "SET @id=12");
    assert_eq!(
        session
            .execute("EXECUTE div_insert USING @id", &[], false)
            .unwrap_err()
            .code,
        1365
    );
}

#[test]
fn no_auto_value_on_zero_preserves_zero_and_sequence_high_water() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE t(id INT AUTO_INCREMENT,value INT)",
    );
    sql(&mut session, "INSERT INTO t VALUES(0,1)");
    assert_eq!(
        sql(&mut session, "SELECT id,LAST_INSERT_ID() FROM t").rows,
        vec![vec![Cell::Int(1), Cell::UInt(1)]]
    );

    sql(&mut session, "SET @old_sql_mode=@@sql_mode");
    sql(
        &mut session,
        "SET sql_mode=CONCAT_WS(',',@@sql_mode,'NO_AUTO_VALUE_ON_ZERO')",
    );
    sql(
        &mut session,
        "INSERT INTO t VALUES(0,10),(NULL,11),(5,12),(0,13),(NULL,14)",
    );
    assert_eq!(
        sql(&mut session, "SELECT id FROM t ORDER BY value").rows,
        vec![
            vec![Cell::Int(1)],
            vec![Cell::Int(0)],
            vec![Cell::Int(2)],
            vec![Cell::Int(5)],
            vec![Cell::Int(0)],
            vec![Cell::Int(6)],
        ]
    );
    assert_eq!(
        sql(&mut session, "SELECT LAST_INSERT_ID()").rows,
        vec![vec![Cell::UInt(6)]]
    );

    sql(&mut session, "SET sql_mode=@old_sql_mode");
    sql(&mut session, "INSERT INTO t VALUES(0,15)");
    assert_eq!(
        sql(&mut session, "SELECT id FROM t WHERE value=15").rows,
        vec![vec![Cell::Int(7)]]
    );
    sql(
        &mut session,
        "PREPARE explicit_zero FROM 'INSERT INTO t VALUES(0,20)'",
    );
    sql(&mut session, "EXECUTE explicit_zero");
    assert_eq!(
        sql(&mut session, "SELECT id FROM t WHERE value=20").rows,
        vec![vec![Cell::Int(8)]]
    );
    sql(&mut session, "SET sql_mode='NO_AUTO_VALUE_ON_ZERO'");
    sql(&mut session, "EXECUTE explicit_zero");
    assert_eq!(
        sql(&mut session, "SELECT id FROM t WHERE value=20 ORDER BY id").rows,
        vec![vec![Cell::Int(0)], vec![Cell::Int(8)]]
    );
    assert_eq!(
        sql(&mut session, "SELECT LAST_INSERT_ID()").rows,
        vec![vec![Cell::UInt(8)]]
    );
    sql(&mut session, "INSERT INTO t VALUES(NULL,21)");
    assert_eq!(
        sql(&mut session, "SELECT id FROM t WHERE value=21").rows,
        vec![vec![Cell::Int(9)]]
    );

    sql(&mut session, "BEGIN");
    sql(&mut session, "INSERT INTO t VALUES(NULL,30)");
    sql(&mut session, "ROLLBACK");
    sql(&mut session, "INSERT INTO t VALUES(NULL,31)");
    assert_eq!(
        sql(&mut session, "SELECT id FROM t WHERE value=31").rows,
        vec![vec![Cell::Int(11)]]
    );
    let mut other = fixture.session();
    sql(&mut other, "INSERT INTO t VALUES(0,40)");
    assert_eq!(
        sql(&mut other, "SELECT id FROM t WHERE value=40").rows,
        vec![vec![Cell::Int(12)]]
    );

    sql(
        &mut session,
        "CREATE TEMPORARY TABLE temp_mode(id INT AUTO_INCREMENT,value INT)",
    );
    sql(&mut session, "INSERT INTO temp_mode VALUES(0,60),(NULL,61)");
    assert_eq!(
        sql(&mut session, "SELECT id FROM temp_mode ORDER BY value").rows,
        vec![vec![Cell::Int(0)], vec![Cell::Int(1)]]
    );

    drop(other);
    drop(session);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut session = fixture.session();
    assert_eq!(
        sql(&mut session, "SELECT @@sql_mode").rows,
        vec![vec![Cell::Text(DEFAULT_MODE.into())]]
    );
    sql(&mut session, "INSERT INTO t VALUES(0,50)");
    assert_eq!(
        sql(&mut session, "SELECT id FROM t WHERE value=50").rows,
        vec![vec![Cell::Int(13)]]
    );
}

#[test]
fn no_auto_zero_shares_all_insert_sources_and_does_not_rewrite_update() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "SET sql_mode='NO_AUTO_VALUE_ON_ZERO'");
    sql(
        &mut session,
        "CREATE TABLE u(id BIGINT UNSIGNED AUTO_INCREMENT,k INT UNIQUE,v INT)",
    );
    sql(&mut session, "INSERT INTO u VALUES(0,1,10),(NULL,2,20)");
    sql(&mut session, "CREATE TABLE src(id INT,k INT,v INT)");
    sql(&mut session, "INSERT INTO src VALUES(0,3,30),(NULL,4,40)");
    sql(&mut session, "INSERT INTO u SELECT * FROM src");
    assert_eq!(
        sql(&mut session, "SELECT id FROM u ORDER BY k").rows,
        vec![
            vec![Cell::UInt(0)],
            vec![Cell::UInt(1)],
            vec![Cell::UInt(0)],
            vec![Cell::UInt(2)],
        ]
    );
    sql(
        &mut session,
        "INSERT INTO u VALUES(0,1,99) ON DUPLICATE KEY UPDATE v=VALUES(v)",
    );
    sql(&mut session, "INSERT INTO u(k,v) VALUES(5,50)");
    assert_eq!(
        sql(&mut session, "SELECT id,v FROM u ORDER BY k").rows,
        vec![
            vec![Cell::UInt(0), Cell::Int(99)],
            vec![Cell::UInt(1), Cell::Int(20)],
            vec![Cell::UInt(0), Cell::Int(30)],
            vec![Cell::UInt(2), Cell::Int(40)],
            vec![Cell::UInt(3), Cell::Int(50)],
        ]
    );

    sql(
        &mut session,
        "CREATE TABLE multiple(a INT AUTO_INCREMENT,b INT AUTO_INCREMENT,v INT)",
    );
    sql(
        &mut session,
        "INSERT INTO multiple VALUES(0,0,1),(NULL,NULL,2)",
    );
    assert_eq!(
        sql(&mut session, "SELECT a,b FROM multiple ORDER BY v").rows,
        vec![
            vec![Cell::Int(0), Cell::Int(0)],
            vec![Cell::Int(1), Cell::Int(1)],
        ]
    );

    sql(
        &mut session,
        "CREATE TABLE updated(id INT AUTO_INCREMENT,value INT)",
    );
    sql(&mut session, "INSERT INTO updated VALUES(NULL,1)");
    sql(&mut session, "UPDATE updated SET id=0 WHERE value=1");
    sql(&mut session, "INSERT INTO updated VALUES(NULL,2)");
    assert_eq!(
        sql(&mut session, "SELECT id FROM updated ORDER BY value").rows,
        vec![vec![Cell::Int(0)], vec![Cell::Int(2)]]
    );
}
