mod common;

use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};
use redb::{ReadableDatabase, TableDefinition};

#[test]
fn defaults_apply_to_writes_alter_views_and_recovery() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE t(id INT PRIMARY KEY, a INT NOT NULL DEFAULT 7, b VARCHAR(30) DEFAULT 'it''s\\\\ok', c DECIMAL(8,2) DEFAULT -1.255, d DATE DEFAULT '2020-02-29', e DATETIME(3) DEFAULT '2020-02-29 23:59:59.9995')",
    );
    sql(&mut session, "INSERT INTO t(id) VALUES(1)");
    sql(&mut session, "INSERT INTO t(id,b) VALUES(2,NULL)");
    assert!(
        session
            .execute("INSERT INTO t(id,a) VALUES(3,NULL)", &[], false)
            .is_err()
    );
    let prepared = "INSERT INTO t(id,a,b,c,d,e) VALUES(?,DEFAULT,DEFAULT,DEFAULT,DEFAULT,DEFAULT)";
    assert_eq!(session.execute(prepared, &[], true).unwrap().parameters, 1);
    session.execute(prepared, &[Cell::Int(3)], false).unwrap();
    let prepared_update = "UPDATE t SET b=DEFAULT WHERE id=?";
    assert_eq!(
        session
            .execute(prepared_update, &[], true)
            .unwrap()
            .parameters,
        1
    );
    session
        .execute(prepared_update, &[Cell::Int(2)], false)
        .unwrap();
    let before = sql(&mut session, "SELECT * FROM t ORDER BY id").rows;
    assert_eq!(before.len(), 3);
    assert_eq!(
        before[0],
        before[1]
            .iter()
            .enumerate()
            .map(|(i, v)| if i == 0 { Cell::Int(1) } else { v.clone() })
            .collect::<Vec<_>>()
    );
    assert_eq!(before[0][1], Cell::Int(7));
    assert_eq!(before[0][2], Cell::Text("it's\\ok".into()));
    assert_eq!(before[0][3], Cell::Decimal("-1.26".into()));
    assert_eq!(before[0][4], Cell::Date("2020-02-29".into()));
    assert_eq!(
        before[0][5],
        Cell::DateTime("2020-03-01 00:00:00.000000".into())
    );
    assert_eq!(&before[0][1..], &before[2][1..]);

    let ddl = sql(&mut session, "SHOW CREATE TABLE t")
        .rows
        .remove(0)
        .remove(1);
    let Cell::Text(ddl) = ddl else {
        panic!("missing CREATE TABLE text")
    };
    assert!(ddl.contains("`c` decimal(8,2) DEFAULT (-1.255)"));
    let columns = sql(&mut session, "SHOW COLUMNS FROM t").rows;
    assert_eq!(columns[3][4], Cell::Text("(-1.255)".into()));
    sql(&mut session, &ddl.replacen("`t`", "`copy`", 1));
    sql(&mut session, "INSERT INTO copy(id) VALUES(1)");
    assert_eq!(
        sql(&mut session, "SELECT * FROM copy").rows,
        vec![before[0].clone()]
    );

    sql(&mut session, "CREATE VIEW v AS SELECT * FROM t");
    sql(&mut session, "SET autocommit=0");
    sql(
        &mut session,
        "ALTER TABLE t ADD COLUMN n INT NOT NULL DEFAULT 9 FIRST",
    );
    assert_eq!(
        sql(&mut session, "SELECT n FROM v ORDER BY id").rows,
        vec![vec![Cell::Int(9)]; 3]
    );
    sql(&mut session, "ROLLBACK");
    sql(&mut session, "SET autocommit=1");
    assert!(session.execute("SELECT n FROM v", &[], false).is_err());
    sql(
        &mut session,
        "ALTER TABLE t ADD COLUMN n INT NOT NULL DEFAULT 9 FIRST",
    );
    sql(
        &mut session,
        "ALTER TABLE t ADD COLUMN q VARCHAR(30) DEFAULT 'it''s\\\\ok' AFTER n",
    );
    sql(&mut session, "INSERT INTO t(id) VALUES(4)");
    let rows = sql(&mut session, "SELECT n,q FROM v ORDER BY id").rows;
    assert_eq!(
        rows,
        vec![vec![Cell::Int(9), Cell::Text("it's\\ok".into())]; 4]
    );
    drop(session);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut session = fixture.session();
    sql(&mut session, "INSERT INTO t(id) VALUES(5)");
    assert_eq!(
        sql(&mut session, "SELECT n,q FROM v ORDER BY id").rows,
        vec![rows[0].clone(); 5]
    );
}

#[test]
fn defaults_do_not_replace_explicit_null_or_bypass_other_constraints() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE t(id INT PRIMARY KEY, required INT NOT NULL, optional INT DEFAULT 5, none INT)",
    );
    for statement in [
        "INSERT INTO t(id) VALUES(1)",
        "INSERT INTO t(id,required) VALUES(1,DEFAULT)",
        "INSERT INTO t(id,required) VALUES(1,NULL)",
    ] {
        assert!(
            session.execute(statement, &[], false).is_err(),
            "{statement}"
        );
    }
    for statement in [
        "INSERT INTO t(id) VALUES(1)",
        "INSERT INTO t(id,required) VALUES(1,DEFAULT)",
        "UPDATE t SET required=DEFAULT WHERE id=1",
    ] {
        assert_eq!(
            session.execute(statement, &[], false).unwrap_err().code,
            20301,
            "{statement}"
        );
    }
    sql(&mut session, "UPDATE t SET none=DEFAULT WHERE id=1");
    sql(
        &mut session,
        "INSERT INTO t(id,required,optional,none) VALUES(1,2,NULL,DEFAULT)",
    );
    assert_eq!(
        sql(&mut session, "SELECT optional,none FROM t").rows,
        vec![vec![Cell::Null, Cell::Null]]
    );
    assert!(
        session
            .execute("INSERT INTO t(id,required) VALUES(2,2),(1,2)", &[], false)
            .is_err()
    );
    assert_eq!(
        sql(&mut session, "SELECT id FROM t").rows,
        vec![vec![Cell::Int(1)]]
    );
    sql(
        &mut session,
        "CREATE TABLE auto(id INT PRIMARY KEY AUTO_INCREMENT, n INT DEFAULT 4)",
    );
    sql(&mut session, "INSERT INTO auto(n) VALUES(DEFAULT)");
    assert_eq!(
        sql(&mut session, "SELECT * FROM auto").rows,
        vec![vec![Cell::Int(1), Cell::Int(4)]]
    );
}

#[test]
fn arithmetic_defaults_fold_for_create_alter_multi_update_and_restart() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE folded(id INT PRIMARY KEY, a INT DEFAULT (1+12), b DOUBLE DEFAULT 5/2, c DECIMAL(5,2) DEFAULT 12.345+0, d INT DEFAULT -(2+3))",
    );
    sql(&mut session, "INSERT INTO folded(id) VALUES(1)");
    assert_eq!(
        sql(&mut session, "SELECT * FROM folded").rows,
        vec![vec![
            Cell::Int(1),
            Cell::Int(13),
            Cell::Float(2.5),
            Cell::Decimal("12.35".into()),
            Cell::Int(-5),
        ]]
    );
    let prepared = "UPDATE folded SET a=DEFAULT WHERE id=?";
    session.execute(prepared, &[], true).unwrap();
    sql(&mut session, "UPDATE folded SET a=0 WHERE id=1");
    session.execute(prepared, &[Cell::Int(1)], false).unwrap();
    sql(&mut session, "UPDATE folded SET a=0 WHERE id=1");
    sql(
        &mut session,
        "INSERT INTO folded(id) VALUES(1) ON DUPLICATE KEY UPDATE a=DEFAULT",
    );
    assert_eq!(
        sql(&mut session, "SELECT a FROM folded").rows,
        vec![vec![Cell::Int(13)]]
    );

    sql(
        &mut session,
        "ALTER TABLE folded ADD COLUMN e INT DEFAULT 6*7",
    );
    assert_eq!(
        sql(&mut session, "SELECT e FROM folded").rows,
        vec![vec![Cell::Int(42)]]
    );
    let ddl = sql(&mut session, "SHOW CREATE TABLE folded")
        .rows
        .remove(0)
        .remove(1);
    let Cell::Text(ddl) = ddl else {
        panic!("missing CREATE TABLE text")
    };
    assert!(ddl.contains("DEFAULT (1 + 12)"), "{ddl}");
    assert!(ddl.contains("DEFAULT 6 * 7"), "{ddl}");

    sql(&mut session, "CREATE TABLE t1(a INT, b INT DEFAULT 251+38)");
    sql(&mut session, "INSERT INTO t1 VALUES(1,1),(2,2)");
    sql(&mut session, "CREATE TABLE t2(a INT, b INT DEFAULT 111*3)");
    sql(&mut session, "INSERT INTO t2 VALUES(1,1),(2,2)");
    sql(
        &mut session,
        "UPDATE t1 JOIN t2 ON t1.a=t2.a SET t1.b=DEFAULT,t2.a=DEFAULT",
    );
    assert_eq!(
        sql(&mut session, "SELECT * FROM t1 ORDER BY a").rows,
        vec![
            vec![Cell::Int(1), Cell::Int(289)],
            vec![Cell::Int(2), Cell::Int(289)],
        ]
    );
    assert_eq!(
        sql(&mut session, "SELECT * FROM t2 ORDER BY b").rows,
        vec![
            vec![Cell::Null, Cell::Int(1)],
            vec![Cell::Null, Cell::Int(2)],
        ]
    );

    sql(
        &mut session,
        "CREATE TABLE typed_default(d DATE DEFAULT DATE '2017-06-15 09:34:21')",
    );
    sql(&mut session, "INSERT INTO typed_default VALUES()");
    assert_eq!(
        sql(&mut session, "SELECT d FROM typed_default").rows,
        vec![vec![Cell::Date("2017-06-15".into())]]
    );

    sql(
        &mut session,
        "CREATE TABLE operators(a INT DEFAULT 7 DIV 2, b INT DEFAULT 7%3, c INT DEFAULT +(2*3))",
    );
    sql(&mut session, "INSERT INTO operators VALUES()");
    assert_eq!(
        sql(&mut session, "SELECT * FROM operators").rows,
        vec![vec![Cell::Int(3), Cell::Int(1), Cell::Int(6)]]
    );

    for statement in [
        "CREATE TABLE rejected(id INT DEFAULT missing+1)",
        "CREATE TABLE rejected(id INT DEFAULT @x+1)",
        "CREATE TABLE rejected(id INT DEFAULT rand())",
        "CREATE TABLE rejected(id INT DEFAULT 1/0)",
        "CREATE TABLE rejected(id INT AUTO_INCREMENT DEFAULT 1+2)",
        "ALTER TABLE folded ADD COLUMN rejected INT DEFAULT 1/0",
    ] {
        assert!(
            session.execute(statement, &[], false).is_err(),
            "{statement}"
        );
    }

    drop(session);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut session = fixture.session();
    sql(&mut session, "INSERT INTO folded(id) VALUES(2)");
    assert_eq!(
        sql(&mut session, "SELECT a,b,c,d,e FROM folded ORDER BY id").rows,
        vec![
            vec![
                Cell::Int(13),
                Cell::Float(2.5),
                Cell::Decimal("12.35".into()),
                Cell::Int(-5),
                Cell::Int(42),
            ];
            2
        ],
    );
}

fn version(fixture: &mut Fixture) -> u64 {
    fixture.engine.take();
    let db = redb::Database::open(fixture.path.join("mors.redb")).unwrap();
    let tx = db.begin_read().unwrap();
    let table = tx
        .open_table(TableDefinition::<&str, u64>::new("format"))
        .unwrap();
    table.get("version").unwrap().unwrap().value()
}

#[test]
fn empty_failed_and_rolled_back_defaults_do_not_upgrade_format() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE t(id INT, n INT DEFAULT NULL)");
    sql(
        &mut session,
        "CREATE TABLE IF NOT EXISTS t(id INT DEFAULT 9)",
    );
    for statement in [
        "ALTER TABLE t ADD COLUMN id INT DEFAULT 9",
        "CREATE TABLE invalid(id INT NOT NULL DEFAULT NULL)",
        "CREATE TABLE invalid(id INT AUTO_INCREMENT DEFAULT 9)",
    ] {
        assert!(
            session.execute(statement, &[], false).is_err(),
            "{statement}"
        );
    }
    assert!(
        session
            .execute(
                "CREATE TABLE parameter_default(id INT DEFAULT ?)",
                &[],
                true
            )
            .is_err()
    );
    sql(&mut session, "SET autocommit=0");
    sql(&mut session, "ALTER TABLE t ADD COLUMN x INT DEFAULT 9");
    sql(&mut session, "ROLLBACK");
    drop(session);
    assert_eq!(version(&mut fixture), 67);
}

#[test]
#[ignore = "requires MORS_OLD_BINARY pointing at the v52 reader"]
fn v52_reader_refuses_persisted_defaults() {
    for statement in [
        "CREATE TABLE defaults(id INT DEFAULT 7)",
        "ALTER TABLE existing ADD COLUMN n INT DEFAULT 7",
    ] {
        let mut fixture = Fixture::new();
        let mut session = fixture.session();
        sql(&mut session, "CREATE TABLE existing(id INT)");
        sql(&mut session, statement);
        drop(session);
        assert_eq!(version(&mut fixture), 67, "{statement}");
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
        assert!(!output.status.success(), "{statement}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("unsupported storage format"),
            "{statement}"
        );
    }
}
