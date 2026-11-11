mod common;
use common::{Fixture, sql};
use mors_kernel::engine::Cell;
use redb::{ReadableDatabase, TableDefinition};

#[test]
fn integer_32_bounds_widths_and_catalog_survive_restart() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE old(id INT PRIMARY KEY)");
    sql(&mut session, "INSERT INTO old VALUES(7)");
    sql(
        &mut session,
        "CREATE TABLE n(id INT PRIMARY KEY,a INT(11),b INTEGER(256) UNSIGNED,c MEDIUMINT,d MEDIUMINT UNSIGNED,e BIGINT(20),f TINYINT(256),g SMALLINT(256))",
    );
    sql(
        &mut session,
        "INSERT INTO n VALUES(1,-2147483648,4294967295,-2147483648,4294967295,-9223372036854775808,-128,-32768),(2,2147483647,0,8388608,16777216,9223372036854775807,127,32767)",
    );
    let expected = vec![
        vec![
            Cell::Int(-2147483648),
            Cell::Int(4294967295),
            Cell::Int(-2147483648),
            Cell::Int(4294967295),
            Cell::Int(i64::MIN),
            Cell::Int(-128),
            Cell::Int(-32768),
        ],
        vec![
            Cell::Int(2147483647),
            Cell::Int(0),
            Cell::Int(8388608),
            Cell::Int(16777216),
            Cell::Int(i64::MAX),
            Cell::Int(127),
            Cell::Int(32767),
        ],
    ];
    let result = sql(&mut session, "SELECT a,b,c,d,e,f,g FROM n ORDER BY id");
    assert_eq!(result.rows, expected);
    assert_eq!(
        result
            .columns
            .iter()
            .map(|c| c.kind.as_str())
            .collect::<Vec<_>>(),
        ["int32", "uint32", "int32", "uint32", "int", "int8", "int16"]
    );
    let description = sql(&mut session, "DESCRIBE n");
    assert_eq!(
        description.rows[2][1],
        Cell::Text("INT UNSIGNED(32)".into())
    );
    assert_eq!(description.rows[3][1], Cell::Text("INT(24)".into()));
    assert_eq!(
        description.rows[4][1],
        Cell::Text("INT UNSIGNED(24)".into())
    );
    assert_eq!(
        sql(&mut session, "SELECT MIN(b),MAX(d) FROM n").rows,
        vec![vec![Cell::Int(0), Cell::Int(4294967295)]]
    );
    for (statement, kind, value) in [
        (
            "UPDATE n SET a=2147483648 WHERE id=1",
            "int32",
            "2147483648",
        ),
        (
            "UPDATE n SET c=-2147483649 WHERE id=1",
            "int32",
            "-2147483649",
        ),
        ("UPDATE n SET b=-1 WHERE id=1", "uint32", "-1"),
        (
            "UPDATE n SET d=4294967296 WHERE id=1",
            "uint32",
            "4294967296",
        ),
        (
            "INSERT INTO n VALUES(3,0,0,0,0,0,0,0),(4,0,4294967296,0,0,0,0,0)",
            "uint32",
            "4294967296",
        ),
    ] {
        let error = session.execute(statement, &[], false).unwrap_err();
        assert_eq!((error.code, error.state), (1690, "22001"));
        assert_eq!(
            error.message,
            format!("data out of range: data type {kind}, value '{value}'")
        );
        assert_eq!(
            sql(&mut session, "SELECT a,b,c,d,e,f,g FROM n ORDER BY id").rows,
            expected
        );
    }
    sql(&mut session, "ALTER TABLE old ADD COLUMN v INT UNSIGNED");
    sql(&mut session, "UPDATE old SET v=4294967295");
    drop(session);
    fixture.engine.take();
    let db = redb::Database::open(fixture.path.join("mors.redb")).unwrap();
    let tx = db.begin_read().unwrap();
    let format = tx
        .open_table(TableDefinition::<&str, u64>::new("format"))
        .unwrap();
    assert_eq!(format.get("version").unwrap().unwrap().value(), 47);
    drop(format);
    drop(tx);
    drop(db);
    fixture.engine = Some(mors_kernel::engine::Engine::open(&fixture.path).unwrap());
    let mut session = fixture.session();
    assert_eq!(
        sql(&mut session, "SELECT a,b,c,d,e,f,g FROM n ORDER BY id").rows,
        expected
    );
    assert_eq!(
        sql(&mut session, "SELECT id,v FROM old").rows,
        vec![vec![Cell::Int(7), Cell::Int(4294967295)]]
    );
}

#[test]
fn unsigned_32_primary_key_and_auto_increment_boundaries() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE ids(id INT UNSIGNED PRIMARY KEY AUTO_INCREMENT) AUTO_INCREMENT=4294967295",
    );
    assert_eq!(
        sql(&mut session, "INSERT INTO ids VALUES(NULL)").insert_id,
        4294967295
    );
    assert_eq!(
        session
            .execute("INSERT INTO ids VALUES(NULL)", &[], false)
            .unwrap_err()
            .code,
        1264
    );
    assert_eq!(
        sql(&mut session, "SELECT id FROM ids").rows,
        vec![vec![Cell::Int(4294967295)]]
    );
}

#[test]
#[ignore = "requires MORS_OLD_BINARY pointing at the v46 reader"]
fn v46_reader_refuses_integer_32_format() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE t(v INT UNSIGNED)");
    drop(session);
    fixture.engine.take();
    let output = std::process::Command::new(std::env::var("MORS_OLD_BINARY").unwrap())
        .args([
            "serve",
            "--data",
            fixture.path.to_str().unwrap(),
            "--listen",
            "127.0.0.1:0",
            "--user",
            "fixture",
        ])
        .env("MORS_PASSWORD", "synthetic-test-only")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("unsupported storage format"));
}
