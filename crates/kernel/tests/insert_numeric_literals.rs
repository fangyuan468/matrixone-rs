mod common;

use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};

#[test]
fn bare_values_float_tokens_truncate_after_the_insert_range_check() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE n(id INT PRIMARY KEY,signed_v TINYINT,unsigned_v TINYINT UNSIGNED,value_v INT)",
    );
    sql(
        &mut session,
        "INSERT INTO n VALUES(1,16.898291,254.4,124312.4321424324),(2,126.5,255.4,1e2)",
    );
    sql(
        &mut session,
        "PREPARE literal_insert FROM 'INSERT INTO n VALUES(3,1.5,1.5,1.5)'",
    );
    sql(&mut session, "EXECUTE literal_insert");
    sql(
        &mut session,
        "INSERT INTO n SET id=4,signed_v=2.9,unsigned_v=2.9,value_v=2.9",
    );
    assert_eq!(
        sql(&mut session, "SELECT * FROM n ORDER BY id").rows,
        vec![
            vec![
                Cell::Int(1),
                Cell::Int(16),
                Cell::Int(254),
                Cell::Int(124312)
            ],
            vec![Cell::Int(2), Cell::Int(126), Cell::Int(255), Cell::Int(100)],
            vec![Cell::Int(3), Cell::Int(1), Cell::Int(1), Cell::Int(1)],
            vec![Cell::Int(4), Cell::Int(2), Cell::Int(2), Cell::Int(2)],
        ]
    );

    for statement in [
        "INSERT INTO n VALUES(5,127.5,0,0)",
        "INSERT INTO n VALUES(6,0,255.5,0),(7,0,0,0)",
    ] {
        let error = session.execute(statement, &[], false).unwrap_err();
        assert_eq!((error.code, error.state), (1690, "22001"), "{statement}");
    }
    assert_eq!(
        sql(&mut session, "SELECT COUNT(*) FROM n").rows,
        vec![vec![Cell::Int(4)]]
    );
}

#[test]
fn expressions_keep_general_numeric_assignment_rounding() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE n(id INT PRIMARY KEY,v INT)");
    sql(
        &mut session,
        "INSERT INTO n VALUES(1,CAST(1.5 AS DECIMAL(4,1)))",
    );
    sql(&mut session, "INSERT INTO n SELECT 2,1.5");
    sql(&mut session, "INSERT INTO n VALUES(3,(1.5)),(4,-1.5)");
    sql(&mut session, "INSERT INTO n VALUES(5,1.5)");
    sql(&mut session, "INSERT INTO n VALUES(6,CAST(1.5 AS SIGNED))");
    sql(&mut session, "UPDATE n SET v=2.5 WHERE id=1");
    assert_eq!(
        sql(&mut session, "SELECT * FROM n ORDER BY id").rows,
        vec![
            vec![Cell::Int(1), Cell::Int(3)],
            vec![Cell::Int(2), Cell::Int(2)],
            vec![Cell::Int(3), Cell::Int(2)],
            vec![Cell::Int(4), Cell::Int(-2)],
            vec![Cell::Int(5), Cell::Int(1)],
            vec![Cell::Int(6), Cell::Int(2)],
        ]
    );
}

#[test]
fn truncated_auto_increment_values_drive_the_existing_high_water() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE ai(id INT AUTO_INCREMENT PRIMARY KEY) AUTO_INCREMENT=10",
    );
    sql(&mut session, "INSERT INTO ai VALUES(NULL),(NULL)");
    sql(
        &mut session,
        "INSERT INTO ai VALUES(16.898291),(124312.4321424324)",
    );
    let generated = sql(&mut session, "INSERT INTO ai VALUES(NULL)");
    assert_eq!(generated.insert_id, 124313);
    assert_eq!(
        sql(&mut session, "SELECT LAST_INSERT_ID()").rows,
        vec![vec![Cell::UInt(124313)]]
    );
    assert_eq!(
        sql(&mut session, "SELECT id FROM ai ORDER BY id").rows,
        vec![
            vec![Cell::Int(10)],
            vec![Cell::Int(11)],
            vec![Cell::Int(16)],
            vec![Cell::Int(124312)],
            vec![Cell::Int(124313)],
        ]
    );

    sql(
        &mut session,
        "CREATE TEMPORARY TABLE temporary_ai(id INT AUTO_INCREMENT PRIMARY KEY) AUTO_INCREMENT=10",
    );
    sql(&mut session, "INSERT INTO temporary_ai VALUES(NULL),(NULL)");
    sql(&mut session, "INSERT INTO temporary_ai VALUES(16.898291)");
    assert_eq!(
        sql(&mut session, "INSERT INTO temporary_ai VALUES(NULL)").insert_id,
        17
    );
    assert_eq!(
        sql(&mut session, "SELECT id FROM temporary_ai ORDER BY id").rows,
        vec![
            vec![Cell::Int(10)],
            vec![Cell::Int(11)],
            vec![Cell::Int(16)],
            vec![Cell::Int(17)],
        ]
    );

    sql(
        &mut session,
        "CREATE TABLE rollback_ai(id INT AUTO_INCREMENT PRIMARY KEY)",
    );
    sql(&mut session, "BEGIN");
    sql(&mut session, "INSERT INTO rollback_ai VALUES(2.9)");
    sql(&mut session, "ROLLBACK");
    assert_eq!(
        sql(&mut session, "INSERT INTO rollback_ai VALUES(NULL)").insert_id,
        3
    );
    assert_eq!(
        sql(&mut session, "SELECT id FROM rollback_ai").rows,
        vec![vec![Cell::Int(3)]]
    );

    drop(session);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut session = fixture.session();
    assert_eq!(
        sql(&mut session, "INSERT INTO rollback_ai VALUES(NULL)").insert_id,
        4
    );
    assert_eq!(
        sql(&mut session, "SELECT id FROM rollback_ai ORDER BY id").rows,
        vec![vec![Cell::Int(3)], vec![Cell::Int(4)]]
    );
}
