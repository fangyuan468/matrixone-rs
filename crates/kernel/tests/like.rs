mod common;

use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};
use redb::{Database, ReadableTable, TableDefinition};

#[test]
fn wildcard_escapes_and_unicode_are_matched_as_sql_strings() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for (query, expected) in [
        (r"SELECT 'David!' LIKE 'David\_'", Cell::Int(0)),
        (r"SELECT 'David_' LIKE 'David\_'", Cell::Int(1)),
        (r"SELECT 'a%' LIKE 'a\%'", Cell::Int(1)),
        (r"SELECT 'abc' LIKE 'a\%'", Cell::Int(0)),
        ("SELECT '三\n文' LIKE '三_文'", Cell::Int(1)),
        ("SELECT 'A.c' LIKE 'A.c'", Cell::Int(1)),
        ("SELECT 'Abc' LIKE 'A.c'", Cell::Int(0)),
        ("SELECT 'AbC' ILIKE 'a_c'", Cell::Int(1)),
        ("SELECT 'AbC' NOT ILIKE 'a_c'", Cell::Int(0)),
        ("SELECT NULL LIKE '%'", Cell::Null),
        ("SELECT 'a' NOT LIKE NULL", Cell::Null),
        (r"SELECT 'a\_b'", Cell::Text(r"a\_b".into())),
        (r"SELECT 'a\\_b'", Cell::Text(r"a\_b".into())),
        (r"SELECT 'a\\\_b'", Cell::Text(r"a\\_b".into())),
    ] {
        assert_eq!(
            sql(&mut session, query).rows,
            vec![vec![expected]],
            "{query}"
        );
    }
    assert_eq!(
        sql(&mut session, "SELECT 'AbC' LIKE 'a_c'").columns[0].name,
        "AbC like a_c"
    );
    assert_eq!(
        sql(&mut session, r"SELECT 'a+b' LIKE 'a\\+b'").columns[0].name,
        r"a+b like a\\+b"
    );
    assert_eq!(
        sql(&mut session, r"SELECT 'a_b' LIKE 'a\_b'").columns[0].name,
        r"a_b like a\_b"
    );
    assert!(
        session
            .execute("SELECT '中' ILIKE '中'", &[], false)
            .is_err()
    );
    assert!(session.execute("SELECT 1 LIKE '1'", &[], false).is_err());
    assert!(
        session
            .execute("SELECT 'a' LIKE 'a' ESCAPE '#'", &[], false)
            .is_err()
    );
}

#[test]
fn like_filters_joins_writes_and_uses_bounded_parameters() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE t(id INT PRIMARY KEY,s VARCHAR(20))",
    );
    sql(
        &mut session,
        "INSERT INTO t VALUES(1,'abc'),(2,'a_c'),(3,'xyz'),(4,NULL)",
    );
    assert_eq!(
        sql(
            &mut session,
            r"SELECT id FROM t WHERE s LIKE 'a\_c' ORDER BY id"
        )
        .rows,
        vec![vec![Cell::Int(2)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT a.id FROM t a JOIN t b ON a.id=b.id WHERE b.s LIKE 'a%' ORDER BY a.id"
        )
        .rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(2)]]
    );
    let query = "SELECT id FROM t WHERE s LIKE ? ORDER BY id";
    assert_eq!(session.execute(query, &[], true).unwrap().parameters, 1);
    assert_eq!(
        session
            .execute(query, &[Cell::Text(r"a\_c".into())], false)
            .unwrap()
            .rows,
        vec![vec![Cell::Int(2)]]
    );
    assert!(
        session
            .execute(query, &[Cell::Text("_".repeat(4097))], false)
            .is_err()
    );
    assert_eq!(
        sql(&mut session, "UPDATE t SET s='hit' WHERE s LIKE 'a%'").affected,
        2
    );
    assert_eq!(
        sql(&mut session, "DELETE FROM t WHERE s NOT LIKE 'h%'").affected,
        1
    );
}

#[test]
fn persisted_views_do_not_change_literal_or_operator_semantics() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE t(s VARCHAR(20))");
    sql(&mut session, "INSERT INTO t VALUES('abc')");
    sql(&mut session, "CREATE VIEW good AS SELECT s FROM t");
    assert_eq!(
        sql(&mut session, "SELECT s FROM good WHERE s LIKE 'a%'").rows,
        vec![vec![Cell::Text("abc".into())]]
    );
    assert!(
        session
            .execute(
                "CREATE VIEW bad AS SELECT s FROM t WHERE s LIKE 'a%'",
                &[],
                false
            )
            .is_err()
    );
    assert!(
        session
            .execute(r"CREATE VIEW escaped AS SELECT '\_' AS s", &[], false)
            .is_err()
    );
}

#[test]
fn legacy_view_with_backslashes_remains_readable() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE VIEW v AS SELECT 'placeholder' AS s");
    drop(session);
    fixture.engine.take();

    // Old releases could persist this SQL after displaying a four-backslash
    // literal. Its legacy reader resolves the two stored backslashes to one.
    const DEFINITIONS: TableDefinition<&str, &[u8]> = TableDefinition::new("view_definitions_v1");
    let db = Database::open(fixture.path.join("mors.redb")).unwrap();
    let tx = db.begin_write().unwrap();
    {
        let mut definitions = tx.open_table(DEFINITIONS).unwrap();
        let (key, mut definition): (String, serde_json::Value) = {
            let (key, value) = definitions.iter().unwrap().next().unwrap().unwrap();
            (
                key.value().into(),
                serde_json::from_slice(value.value()).unwrap(),
            )
        };
        definition["sql"] = serde_json::Value::String(r"SELECT 'a\\_b' AS s".into());
        let data = serde_json::to_vec(&definition).unwrap();
        definitions.insert(key.as_str(), data.as_slice()).unwrap();
    }
    tx.commit().unwrap();
    drop(db);

    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut session = fixture.session();
    assert_eq!(
        sql(&mut session, "SELECT s FROM v").rows,
        vec![vec![Cell::Text(r"a\_b".into())]]
    );
}
