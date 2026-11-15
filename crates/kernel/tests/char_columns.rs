mod common;
use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};
use redb::{ReadableDatabase, TableDefinition};

#[test]
fn char_values_metadata_transactions_and_restart() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE chars(id INT PRIMARY KEY,a CHAR(3),b CHAR,c CHAR(0))",
    );
    sql(
        &mut session,
        "INSERT INTO chars VALUES(1,'a  ','x',''),(2,'a','y',' '),(3,'中🙂文','z',NULL),(4,'abc','q','')",
    );
    let result = sql(&mut session, "SELECT a,b,c FROM chars ORDER BY id");
    assert_eq!(
        result.rows,
        vec![
            vec![
                Cell::Text("a  ".into()),
                Cell::Text("x".into()),
                Cell::Text("".into())
            ],
            vec![
                Cell::Text("a".into()),
                Cell::Text("y".into()),
                Cell::Text(" ".into())
            ],
            vec![
                Cell::Text("中🙂文".into()),
                Cell::Text("z".into()),
                Cell::Null
            ],
            vec![
                Cell::Text("abc".into()),
                Cell::Text("q".into()),
                Cell::Text("".into())
            ],
        ]
    );
    assert_eq!(
        result
            .columns
            .iter()
            .map(|c| c.kind.as_str())
            .collect::<Vec<_>>(),
        ["char", "char", "char"]
    );
    assert_eq!(
        result.columns.iter().map(|c| c.length).collect::<Vec<_>>(),
        [Some(3), Some(1), Some(0)]
    );
    let prepared = session
        .execute("SELECT a FROM chars WHERE id=?", &[], true)
        .unwrap();
    assert_eq!(prepared.columns[0].length, Some(3));
    assert_eq!(
        sql(&mut session, "SELECT id FROM chars WHERE a='a' ORDER BY id").rows,
        vec![vec![Cell::Int(2)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT id FROM chars WHERE a IN ('a  ') ORDER BY id"
        )
        .rows,
        vec![vec![Cell::Int(1)]]
    );
    assert_eq!(
        sql(&mut session, "SELECT MIN(a),MAX(a) FROM chars").rows,
        vec![vec![Cell::Text("a".into()), Cell::Text("中🙂文".into())]]
    );
    let description = sql(&mut session, "DESCRIBE chars");
    assert_eq!(description.rows[1][1], Cell::Text("CHAR(3)".into()));
    assert_eq!(description.rows[2][1], Cell::Text("CHAR(1)".into()));
    assert_eq!(description.rows[3][1], Cell::Text("CHAR(0)".into()));
    for (statement, code, state) in [
        (
            "INSERT INTO chars VALUES(5,'中🙂文字','x','')",
            20101,
            "HY000",
        ),
        ("UPDATE chars SET a='ab c' WHERE id=1", 1406, "22001"),
        ("UPDATE chars SET a='abc ' WHERE id=1", 1406, "22001"),
        ("INSERT INTO chars VALUES(5,'abc  ','x','')", 20101, "HY000"),
    ] {
        let error = session.execute(statement, &[], false).unwrap_err();
        assert_eq!((error.code, error.state), (code, state));
        assert_eq!(
            sql(&mut session, "SELECT a,b,c FROM chars ORDER BY id").rows,
            result.rows
        );
    }
    sql(&mut session, "BEGIN");
    sql(&mut session, "UPDATE chars SET a='xyz' WHERE id=1");
    sql(&mut session, "ROLLBACK");
    assert_eq!(
        sql(&mut session, "SELECT a FROM chars WHERE id=1").rows,
        vec![vec![Cell::Text("a  ".into())]]
    );
    sql(&mut session, "ALTER TABLE chars ADD COLUMN d CHAR(3)");
    sql(&mut session, "UPDATE chars SET d='abc' WHERE id=1");
    drop(session);
    fixture.engine.take();
    let db = redb::Database::open(fixture.path.join("mors.redb")).unwrap();
    let tx = db.begin_read().unwrap();
    let format = tx
        .open_table(TableDefinition::<&str, u64>::new("format"))
        .unwrap();
    assert_eq!(format.get("version").unwrap().unwrap().value(), 67);
    drop(format);
    drop(tx);
    drop(db);
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut session = fixture.session();
    assert_eq!(
        sql(&mut session, "SELECT a,b,c FROM chars ORDER BY id").rows,
        result.rows
    );
    assert_eq!(
        sql(&mut session, "SELECT d FROM chars WHERE id=1").rows,
        vec![vec![Cell::Text("abc".into())]]
    );
}

#[test]
fn invalid_and_noop_char_ddl_does_not_upgrade_format() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE existing(id INT)");
    let error = session
        .execute("CREATE TABLE invalid(v CHAR(256))", &[], false)
        .unwrap_err();
    assert_eq!((error.code, error.state), (1690, "22001"));
    sql(
        &mut session,
        "CREATE TABLE IF NOT EXISTS existing(v CHAR(3))",
    );
    drop(session);
    fixture.engine.take();
    let db = redb::Database::open(fixture.path.join("mors.redb")).unwrap();
    let tx = db.begin_read().unwrap();
    let format = tx
        .open_table(TableDefinition::<&str, u64>::new("format"))
        .unwrap();
    assert_eq!(format.get("version").unwrap().unwrap().value(), 67);
}

#[test]
#[ignore = "requires MORS_OLD_BINARY pointing at the v47 reader"]
fn v47_reader_refuses_char_format() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE t(v CHAR(3))");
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
