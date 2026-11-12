mod common;

use common::{Fixture, sql};
use mors_kernel::engine::Cell;

fn text(value: &str) -> Cell {
    Cell::Text(value.into())
}

#[test]
fn show_index_renders_real_schema_and_rejects_unhandled_syntax() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE DATABASE idxprobe");
    sql(&mut session, "USE idxprobe");
    sql(
        &mut session,
        "CREATE TABLE mix(id INT PRIMARY KEY,a INT,b INT NOT NULL,c VARCHAR(9), UNIQUE KEY zu (a,b), KEY zc(c,a), UNIQUE KEY yu (b), KEY ac(a))",
    );
    let actual = sql(&mut session, "SHOW INDEX FROM mix");
    assert_eq!(
        actual
            .columns
            .iter()
            .map(|c| c.name.as_str())
            .collect::<Vec<_>>(),
        [
            "Table",
            "Non_unique",
            "Key_name",
            "Seq_in_index",
            "Column_name",
            "Collation",
            "Cardinality",
            "Sub_part",
            "Packed",
            "Null",
            "Index_type",
            "Comment",
            "Index_comment",
            "Index_params",
            "Visible",
            "Expression"
        ]
    );
    assert_eq!(actual.columns[1].kind, "int");
    assert_eq!(actual.columns[3].kind, "uint32");
    assert_eq!(actual.columns[6].kind, "int");
    assert_eq!(actual.columns[11].kind, "char");
    assert_eq!(actual.columns[11].length, Some(0));
    let row = |index: &str, unique: bool, position: i64, field: &str, nullable: bool| {
        vec![
            text("mix"),
            Cell::Int(i64::from(!unique)),
            text(index),
            Cell::Int(position),
            text(field),
            text("A"),
            Cell::Int(0),
            text("NULL"),
            text("NULL"),
            text(if nullable { "YES" } else { "" }),
            text(""),
            text(""),
            text(""),
            text(""),
            text("YES"),
            text(field),
        ]
    };
    assert_eq!(
        actual.rows,
        vec![
            row("zu", true, 1, "a", true),
            row("zu", true, 2, "b", false),
            row("yu", true, 1, "b", false),
            row("zc", false, 1, "c", true),
            row("zc", false, 2, "a", true),
            row("ac", false, 1, "a", true),
            row("PRIMARY", true, 1, "id", false),
        ]
    );
    for statement in [
        "SHOW INDEX FROM idxprobe.mix",
        "SHOW INDEX FROM mix FROM idxprobe",
        "SHOW INDEX IN mix IN idxprobe",
        "SHOW INDEXES FROM mix",
        "SHOW KEYS FROM mix",
        "SHOW /* ordinary comment */ INDEX FROM `idxprobe`.`mix`;",
        "SHOW INDEX FROM MIX",
    ] {
        assert_eq!(
            sql(&mut session, statement).rows,
            actual.rows,
            "{statement}"
        );
    }
    let prepared = session.execute("SHOW INDEX FROM mix", &[], true).unwrap();
    assert_eq!(prepared.columns.len(), actual.columns.len());
    assert!(prepared.rows.is_empty());
    for statement in [
        "SHOW INDEX FROM mix WHERE Key_name = 'zu'",
        "SHOW INDEX FROM mix + 1",
        "SHOW INDEX FROM mix; SELECT 1",
        "SHOW INDEX FROM mix, other",
        "SHOW INDEX FROM 'mix'",
        "SHOW INDEX FROM mix /*! WHERE Key_name = 'zu' */",
        "SHOW INDEX FROM mix FROM idxprobe.extra",
        "SHOW INDEX FROM SELECT",
    ] {
        assert!(
            session.execute(statement, &[], false).is_err(),
            "{statement}"
        );
    }
    assert!(
        session
            .execute("SHOW INDEX FROM mix", &[Cell::Int(1)], false)
            .is_err()
    );
    assert_eq!(
        session
            .execute("SHOW INDEX FROM absent", &[], false)
            .unwrap_err()
            .code,
        1146
    );
    assert_eq!(
        session
            .execute("SHOW INDEX FROM mix FROM absent", &[], false)
            .unwrap_err()
            .code,
        1049
    );
    sql(&mut session, "CREATE TABLE plain(a INT)");
    assert!(sql(&mut session, "SHOW INDEX FROM plain").rows.is_empty());
    sql(&mut session, "CREATE TABLE `select`(a INT, KEY k(a))");
    assert_eq!(
        sql(&mut session, "SHOW INDEX FROM `select`").rows[0][2],
        text("k")
    );
    sql(&mut session, "CREATE VIEW v AS SELECT a FROM mix");
    assert!(sql(&mut session, "SHOW INDEX FROM v").rows.is_empty());
}

#[test]
fn show_index_uses_transaction_schema_and_tenant_boundaries_without_select_privilege() {
    let fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    engine.create_tenant_namespace(1).unwrap();
    let mut admin = fixture.session();
    let mut tenant = engine.session_for_tenant(1).unwrap();
    for session in [&mut admin, &mut tenant] {
        sql(session, "CREATE DATABASE d");
    }
    sql(&mut admin, "CREATE TABLE d.t(a INT, KEY system_idx(a))");
    sql(&mut tenant, "CREATE TABLE d.t(a INT, KEY tenant_idx(a))");
    assert_eq!(
        sql(&mut admin, "SHOW INDEX FROM d.t").rows[0][2],
        text("system_idx")
    );
    assert_eq!(
        sql(&mut tenant, "SHOW INDEX FROM d.t").rows[0][2],
        text("tenant_idx")
    );
    sql(&mut admin, "CREATE ROLE reader");
    sql(
        &mut admin,
        "CREATE USER actor IDENTIFIED BY 'synthetic' DEFAULT ROLE reader",
    );
    let identity = engine
        .internal_account_user("sys", "actor", None)
        .unwrap()
        .unwrap();
    let mut actor = engine.session_for_user(identity.session).unwrap();
    assert!(actor.execute("SELECT * FROM d.t", &[], false).is_err());
    assert_eq!(
        sql(&mut actor, "SHOW INDEX FROM d.t").rows[0][2],
        text("system_idx")
    );
    assert!(
        actor
            .execute("SHOW INDEX FROM mo_catalog.mo_user", &[], false)
            .is_err()
    );

    sql(&mut admin, "SET autocommit=0");
    sql(&mut admin, "CREATE TABLE d.pending(a INT, KEY k(a))");
    assert_eq!(
        sql(&mut admin, "SHOW INDEX FROM d.pending").rows[0][2],
        text("k")
    );
    assert!(
        actor
            .execute("SHOW INDEX FROM d.pending", &[], false)
            .is_err()
    );
    sql(&mut admin, "ROLLBACK");
    assert!(
        admin
            .execute("SHOW INDEX FROM d.pending", &[], false)
            .is_err()
    );
}
