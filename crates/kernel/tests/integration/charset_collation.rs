use crate::common::{Fixture, sql};
use mors_kernel::engine::Cell;

#[test]
fn utf8mb4_declarations_and_collate_binding() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE plain(id INT PRIMARY KEY)");
    sql(&mut session, "DROP TABLE plain");
    sql(
        &mut session,
        "CREATE TABLE words(id INT PRIMARY KEY, name VARCHAR(100)) CHARACTER SET utf8mb4 COLLATE utf8mb4_general_ci",
    );
    sql(
        &mut session,
        "INSERT INTO words VALUES(1,'Apple'),(2,'apple'),(3,'中😀')",
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT id FROM words WHERE name COLLATE utf8mb4_general_ci='apple' ORDER BY id",
        )
        .rows,
        vec![vec![Cell::Int(2)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT LENGTH(name),CHAR_LENGTH(name) FROM words WHERE id=3",
        )
        .rows,
        vec![vec![Cell::Int(7), Cell::UInt(2)]]
    );
    sql(
        &mut session,
        "CREATE TABLE binary_words(id INT PRIMARY KEY, name VARCHAR(100)) CHARACTER SET utf8mb4 COLLATE utf8mb4_bin",
    );
    sql(&mut session, "INSERT INTO binary_words VALUES(1,'Test')");
    assert_eq!(
        sql(
            &mut session,
            "SELECT id FROM binary_words WHERE name COLLATE utf8mb4_bin='test'",
        )
        .rows,
        Vec::<Vec<Cell>>::new()
    );

    sql(
        &mut session,
        "CREATE TABLE old_style(k VARCHAR(16) PRIMARY KEY) CHARACTER SET utf8",
    );
    sql(
        &mut session,
        "INSERT INTO old_style VALUES('A'),('a'),('中😀')",
    );
    assert_eq!(
        sql(&mut session, "SELECT k FROM old_style WHERE k='A'").rows,
        vec![vec![Cell::Text("A".into())]]
    );
    sql(
        &mut session,
        "CREATE TABLE legacy(k VARCHAR(16) PRIMARY KEY) ENGINE=InnoDB DEFAULT CHARSET=UtF8 COLLATE UtF8_BiN",
    );
    sql(&mut session, "INSERT INTO legacy SELECT * FROM old_style");
    assert_eq!(
        sql(
            &mut session,
            "SELECT LENGTH(k),CHAR_LENGTH(k) FROM legacy WHERE k='中😀'"
        )
        .rows,
        vec![vec![Cell::Int(7), Cell::UInt(2)]]
    );

    crate::common::check_view(
        &mut session,
        "CREATE VIEW stored_collate AS SELECT name COLLATE utf8mb4_bin FROM words",
    );
    for statement in [
        "CREATE TABLE invalid_charset(id INT) CHARACTER SET unsupported_charset",
        "CREATE TABLE invalid_collation(id INT) CHARACTER SET utf8mb4 COLLATE invalid_collation",
        "CREATE TABLE invalid_engine(id INT) ENGINE=MyISAM",
        "CREATE TABLE invalid_column_charset(name VARCHAR(10) CHARACTER SET utf8mb4)",
        "CREATE TABLE invalid_column_collation(name VARCHAR(10) COLLATE utf8mb4_bin)",
        "SELECT 1 COLLATE utf8mb4_bin",
        "SELECT 'x' COLLATE latin1_bin",
    ] {
        let error = session.execute(statement, &[], false).unwrap_err();
        assert_eq!(error.code, 1235, "{statement}: {error:?}");
    }

    let error = session
        .execute(
            "CREATE TABLE binary_attr(\n id INT PRIMARY KEY,\n data VARCHAR(100) BINARY\n) CHARACTER SET utf8mb4;",
            &[],
            false,
        )
        .unwrap_err();
    assert_eq!(error.code, 1064);
    assert!(
        error
            .message
            .contains("near \" BINARY\n) CHARACTER SET utf8mb4;\"")
    );

    let error = session
        .execute("SELECT * FROM absent", &[], false)
        .unwrap_err();
    assert_eq!(
        error.message,
        "SQL parser error: table \"absent\" does not exist"
    );
    let error = session
        .execute("DROP TABLE absent", &[], false)
        .unwrap_err();
    assert_eq!(error.message, "no such table default.absent");
}

#[test]
fn explicit_binary_column_pairs_and_ddl_boundaries() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    const PAIR: &str = "CHARACTER SET ascii COLLATE ascii_bin";
    sql(
        &mut session,
        "CREATE TABLE pair_words (
            k VARCHAR(600) CHARACTER /* column encoding */ SET AsCiI COLLATE AsCiI_BiN PRIMARY KEY,
            u CHAR(15) CHARACTER SET utf8 COLLATE utf8_bin UNIQUE NOT NULL DEFAULT 'A',
            t TEXT CHARACTER SET utf8mb4 COLLATE utf8mb4_bin,
            a TINYTEXT CHARACTER SET ascii COLLATE ascii_bin,
            b MEDIUMTEXT CHARACTER SET utf8 COLLATE utf8_bin,
            c LONGTEXT CHARACTER SET utf8mb4 COLLATE utf8mb4_bin
        )",
    );
    sql(
        &mut session,
        "INSERT INTO pair_words(k,t) VALUES ('A','鲲😀')",
    );
    sql(&mut session, "INSERT INTO pair_words(k,u) VALUES ('a','a')");
    assert_eq!(
        sql(&mut session, "SELECT k,u,t FROM pair_words ORDER BY k").rows,
        vec![
            vec![
                Cell::Text("A".into()),
                Cell::Text("A".into()),
                Cell::Text("鲲😀".into())
            ],
            vec![Cell::Text("a".into()), Cell::Text("a".into()), Cell::Null],
        ]
    );
    assert_eq!(
        session
            .execute("INSERT INTO pair_words(k,u) VALUES ('x','A')", &[], false)
            .unwrap_err()
            .code,
        1062
    );

    sql(
        &mut session,
        &format!(
            "CREATE TABLE pair_links(k VARCHAR(600) {PAIR} PRIMARY KEY, FOREIGN KEY (k) REFERENCES pair_words(k))"
        ),
    );
    sql(&mut session, "INSERT INTO pair_links VALUES ('a'),('A')");
    assert_eq!(
        session
            .execute("INSERT INTO pair_links VALUES ('Z')", &[], false)
            .unwrap_err()
            .code,
        1452
    );

    sql(
        &mut session,
        &format!("CREATE TEMPORARY TABLE pair_temp(k VARCHAR(24) {PAIR} PRIMARY KEY)"),
    );
    sql(&mut session, "INSERT INTO pair_temp VALUES('中😀')");
    assert_eq!(
        sql(&mut session, "SELECT k FROM pair_temp").rows,
        vec![vec![Cell::Text("中😀".into())]]
    );

    for statement in [
        format!("CREATE TABLE bad_pair(x INT {PAIR})"),
        format!("CREATE TABLE bad_pair(x VARCHAR(24) NOT NULL {PAIR})"),
        format!("CREATE TABLE bad_pair(x VARCHAR(24) COLLATE ascii_bin {PAIR})"),
        format!("CREATE TABLE bad_pair(x VARCHAR(24) {PAIR} COLLATE ascii_bin)"),
        format!("CREATE TABLE bad_pair(x VARCHAR(24) {PAIR} COLLATE utf8_bin)"),
        format!("CREATE TABLE bad_pair(x VARCHAR(24) {PAIR} {PAIR})"),
        format!("CREATE TABLE bad_pair(x VARCHAR(24) CHARACTER SET ascii {PAIR})"),
        format!("CREATE TABLE bad_pair(x VARCHAR(24) {PAIR} CHARACTER SET ascii)"),
        format!("CREATE TABLE bad_pair(x VARCHAR(24) {PAIR}) AS SELECT 'x'"),
        format!("CREATE TABLE IF NOT EXISTS pair_words(x VARCHAR(24) {PAIR} COLLATE ascii_bin)"),
        format!("ALTER TABLE pair_words ADD COLUMN x VARCHAR(24) {PAIR}"),
        "CREATE TABLE bad_pair(x VARCHAR(24) CHARACTER SET ascii COLLATE utf8mb4_bin)".into(),
        "CREATE TABLE bad_pair(x VARCHAR(24) CHARACTER SET utf8mb4 COLLATE utf8mb4_general_ci)"
            .into(),
        "CREATE TABLE bad_pair(x VARCHAR(24) CHARACTER SET unknown COLLATE unknown_bin)".into(),
        "CREATE TABLE bad_pair(x VARCHAR(24) CHARACTER SET `ascii` COLLATE ascii_bin)".into(),
        "CREATE TABLE bad_pair(x VARCHAR(24) CHARACTER SET ascii COLLATE `ascii_bin`)".into(),
    ] {
        let error = session.execute(&statement, &[], false).unwrap_err();
        assert_eq!(error.code, 1235, "{statement}: {error:?}");
    }
    for statement in [
        format!("ALTER TABLE pair_words MODIFY COLUMN t VARCHAR(24) {PAIR}"),
        format!("CREATE TABLE bad_pair(x VARCHAR(24) {PAIR}.x)"),
        "CREATE TABLE bad_pair(x VARCHAR(24) CHARACTER SET = ascii COLLATE ascii_bin)".into(),
        "CREATE TABLE bad_pair(x VARCHAR(24) CHARACTER SET ascii COLLATE = ascii_bin)".into(),
    ] {
        let error = session.execute(&statement, &[], false).unwrap_err();
        assert_eq!(error.code, 1064, "{statement}: {error:?}");
    }
    sql(
        &mut session,
        &format!("CREATE TABLE IF NOT EXISTS pair_words(k VARCHAR(600) {PAIR} PRIMARY KEY)"),
    );
    assert_eq!(
        sql(&mut session, "SELECT u FROM pair_words WHERE k='a'").rows,
        vec![vec![Cell::Text("a".into())]]
    );
}
