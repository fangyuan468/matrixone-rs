mod common;
#[cfg(feature = "rocks-sql")]
#[path = "common/physical.rs"]
#[allow(dead_code)]
mod physical;

use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};
#[cfg(not(feature = "rocks-sql"))]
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
        ("SELECT 'a' LIKE 'a' ESCAPE '#'", Cell::Int(1)),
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
    assert!(session.execute("SELECT TRUE LIKE '1'", &[], false).is_err());
    for invalid in [
        "SELECT 'a' LIKE 'a' ESCAPE ''",
        "SELECT 'a' LIKE 'a' ESCAPE '##'",
        "SELECT '中' LIKE '中' ESCAPE '界界'",
    ] {
        assert!(session.execute(invalid, &[], false).is_err(), "{invalid}");
    }
}

#[test]
fn explicit_escape_handles_wildcards_unicode_null_and_cache_keys() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for (query, expected) in [
        ("SELECT 'a%c' LIKE 'a!%c' ESCAPE '!'", Cell::Int(1)),
        ("SELECT 'abc' LIKE 'a!%c' ESCAPE '!'", Cell::Int(0)),
        ("SELECT 'a_c' LIKE 'a!_c' ESCAPE '!'", Cell::Int(1)),
        ("SELECT 'abc' LIKE 'a!_c' ESCAPE '!'", Cell::Int(0)),
        ("SELECT 'a!c' LIKE 'a!!c' ESCAPE '!'", Cell::Int(1)),
        ("SELECT '中%文' LIKE '中界%文' ESCAPE '界'", Cell::Int(1)),
        ("SELECT '中_文' LIKE '中界_文' ESCAPE '界'", Cell::Int(1)),
        ("SELECT 'A_C' ILIKE 'a!_c' ESCAPE '!'", Cell::Int(1)),
        ("SELECT NULL LIKE 'a!%' ESCAPE '!'", Cell::Null),
        ("SELECT 'a' NOT LIKE NULL ESCAPE '!'", Cell::Null),
    ] {
        assert_eq!(
            sql(&mut session, query).rows,
            vec![vec![expected]],
            "{query}"
        );
    }
    assert_eq!(
        sql(
            &mut session,
            "SELECT 'a%c' LIKE 'a!%c' ESCAPE '!', 'a!c' LIKE 'a!%c' ESCAPE '%'"
        )
        .rows,
        vec![vec![Cell::Int(1), Cell::Int(1)]]
    );
}

#[test]
fn matrixflow_escape_patterns_work_with_parameters_and_subqueries() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE export_task_record(id INT PRIMARY KEY,name VARCHAR(100),connector_name VARCHAR(100))",
    );
    sql(
        &mut session,
        "INSERT INTO export_task_record VALUES(1,'prefix A_B suffix','none'),(2,'plain','A%B'),(3,'axb','none')",
    );
    let query = "SELECT id FROM export_task_record WHERE LOWER(name) LIKE ? ESCAPE '!' OR LOWER(connector_name) LIKE ? ESCAPE '!' OR id IN (SELECT id FROM export_task_record WHERE LOWER(name) LIKE ? ESCAPE '!') ORDER BY id";
    assert_eq!(session.execute(query, &[], true).unwrap().parameters, 3);
    assert_eq!(
        session
            .execute(
                query,
                &[
                    Cell::Text("%a!_b%".into()),
                    Cell::Text("%a!_b%".into()),
                    Cell::Text("%a!_b%".into()),
                ],
                false,
            )
            .unwrap()
            .rows,
        vec![vec![Cell::Int(1)]]
    );
    assert_eq!(
        session
            .execute(
                query,
                &[
                    Cell::Text("%a!%b%".into()),
                    Cell::Text("%a!%b%".into()),
                    Cell::Text("%a!%b%".into()),
                ],
                false,
            )
            .unwrap()
            .rows,
        vec![vec![Cell::Int(2)]]
    );

    sql(
        &mut session,
        "CREATE TABLE agent_runtime_conversations(id INT PRIMARY KEY,title VARCHAR(100))",
    );
    sql(
        &mut session,
        "CREATE TABLE agent_runtime_messages(conversation_id INT,parts_json VARCHAR(100))",
    );
    sql(
        &mut session,
        "INSERT INTO agent_runtime_conversations VALUES(1,'plain'),(2,'100% ready'),(3,'under_score'),(4,'100x ready')",
    );
    sql(
        &mut session,
        "INSERT INTO agent_runtime_messages VALUES(1,'none'),(2,'none'),(3,'none'),(4,'under_score')",
    );
    let query = r"SELECT id FROM agent_runtime_conversations AS conversations WHERE LOWER(conversations.title) LIKE ? ESCAPE '\\' OR EXISTS (SELECT 1 FROM agent_runtime_messages AS messages WHERE messages.conversation_id=conversations.id AND LOWER(messages.parts_json) LIKE ? ESCAPE '\\') ORDER BY id";
    assert_eq!(session.execute(query, &[], true).unwrap().parameters, 2);
    for (pattern, expected) in [
        (r"%\% ready%", vec![vec![Cell::Int(2)]]),
        (r"%\_%", vec![vec![Cell::Int(3)], vec![Cell::Int(4)]]),
    ] {
        assert_eq!(
            session
                .execute(
                    query,
                    &[Cell::Text(pattern.into()), Cell::Text(pattern.into())],
                    false,
                )
                .unwrap()
                .rows,
            expected,
            "{pattern}"
        );
    }
    sql(
        &mut session,
        "INSERT INTO agent_runtime_conversations VALUES(5,'back\\\\slash')",
    );
    assert_eq!(
        session
            .execute(
                query,
                &[Cell::Text(r"%\\%".into()), Cell::Text(r"%\\%".into())],
                false,
            )
            .unwrap()
            .rows,
        vec![vec![Cell::Int(5)]]
    );
}

#[test]
fn numeric_like_uses_exact_type_aware_strings_for_both_operands() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    for (query, expected) in [
        ("SELECT 121 LIKE '%2%'", Cell::Int(1)),
        ("SELECT -121 NOT LIKE '-12_'", Cell::Int(0)),
        ("SELECT 121 LIKE 121", Cell::Int(1)),
        ("SELECT '121' LIKE 121", Cell::Int(1)),
        ("SELECT 121 ILIKE '%2%'", Cell::Int(1)),
        ("SELECT (1.2/2) LIKE '0.6000000'", Cell::Int(1)),
        (
            "SELECT 9007199254740993 LIKE '9007199254740993'",
            Cell::Int(1),
        ),
        (
            "SELECT 18446744073709551615 LIKE '18446744073709551615'",
            Cell::Int(1),
        ),
        ("SELECT 1.2300 LIKE '1.2300'", Cell::Int(1)),
        (
            "SELECT 9007199254740993.00 LIKE '9007199254740993.00'",
            Cell::Int(1),
        ),
        ("SELECT CAST(1.1 AS FLOAT) LIKE '1.1'", Cell::Int(1)),
        ("SELECT CAST(1e15 AS DOUBLE) LIKE '1E+15'", Cell::Int(1)),
        ("SELECT NULL LIKE 121", Cell::Null),
        ("SELECT 121 NOT LIKE NULL", Cell::Null),
    ] {
        let reply = sql(&mut s, query);
        assert_eq!(reply.rows, vec![vec![expected]], "{query}");
        assert_eq!(reply.columns[0].kind, "boolean", "{query}");
    }
    sql(
        &mut s,
        "CREATE TABLE n(a TINYINT,b SMALLINT,c INT,d BIGINT,e TINYINT UNSIGNED,f SMALLINT UNSIGNED,g INT UNSIGNED,h BIGINT UNSIGNED,v DECIMAL(20,4),x FLOAT)",
    );
    sql(
        &mut s,
        "INSERT INTO n VALUES(121,121,121,121,121,121,121,18446744073709551615,1.2300,1.1),(NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL)",
    );
    assert_eq!(sql(&mut s,"SELECT COUNT(*) FROM n WHERE a LIKE '%2%' AND b LIKE '%2%' AND c LIKE '%2%' AND d LIKE '%2%' AND e LIKE '%2%' AND f LIKE '%2%' AND g LIKE '%2%' AND h LIKE '18446744073709551615' AND v LIKE '1.2300' AND x LIKE '1.1'").rows,vec![vec![Cell::Int(1)]]);
    let query = "SELECT h LIKE ?,? LIKE v FROM n WHERE a IS NOT NULL";
    assert_eq!(s.execute(query, &[], true).unwrap().parameters, 2);
    assert_eq!(
        s.execute(
            query,
            &[Cell::UInt(u64::MAX), Cell::Text("1.2300".into())],
            false
        )
        .unwrap()
        .rows,
        vec![vec![Cell::Int(1), Cell::Int(1)]]
    );
    for invalid in [
        "SELECT CAST(1 AS BOOL) LIKE '1'",
        "SELECT CAST('[1]' AS JSON) LIKE '%'",
    ] {
        assert!(s.execute(invalid, &[], false).is_err(), "{invalid}");
    }
    sql(&mut s, "CREATE TABLE output(id INT PRIMARY KEY,hit BOOL)");
    sql(
        &mut s,
        "INSERT INTO output VALUES(1,121 LIKE '%2%'),(2,NULL LIKE 1)",
    );
    assert_eq!(
        sql(&mut s, "UPDATE output SET hit=1 WHERE id LIKE '1'").affected,
        1
    );
    assert_eq!(
        sql(&mut s, "DELETE FROM output WHERE id LIKE 2").affected,
        1
    );
    let error = s
        .execute(
            "UPDATE output SET hit=0 WHERE id LIKE ?",
            &[Cell::Text("_".repeat(4097))],
            false,
        )
        .unwrap_err();
    assert_eq!(error.code, 1037);
    assert_eq!(
        sql(&mut s, "SELECT hit FROM output").rows,
        vec![vec![Cell::Int(1)]]
    );
}

#[test]
fn date_like_uses_canonical_strings_without_expanding_ilike_or_other_temporal_types() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    for (query, expected) in [
        (
            "SELECT CAST('0001-01-01' AS DATE) LIKE '0001%'",
            Cell::Int(1),
        ),
        (
            "SELECT CAST('2024-02-29' AS DATE) NOT LIKE '2024-02-__'",
            Cell::Int(0),
        ),
        (
            "SELECT '2024-02-29' LIKE CAST('2024-02-29' AS DATE)",
            Cell::Int(1),
        ),
        (
            "SELECT CAST('9999-12-31' AS DATE) LIKE CAST('9999-12-31' AS DATE)",
            Cell::Int(1),
        ),
        ("SELECT CAST(NULL AS DATE) LIKE '%'", Cell::Null),
        (
            "SELECT CAST('2024-02-29' AS DATE) NOT LIKE NULL",
            Cell::Null,
        ),
    ] {
        let reply = sql(&mut s, query);
        assert_eq!(reply.rows, vec![vec![expected]], "{query}");
        assert_eq!(reply.columns[0].kind, "boolean", "{query}");
    }
    for invalid in [
        "SELECT CAST('2024-02-29' AS DATE) ILIKE '2024%'",
        "SELECT '2024-02-29' ILIKE CAST('2024-02-29' AS DATE)",
        "SELECT CAST('2024-02-29 00:00:00' AS DATETIME) LIKE '%'",
        "SELECT CAST('2024-02-29 00:00:00' AS TIMESTAMP) LIKE '%'",
        "SELECT CAST('12:00:00' AS TIME) LIKE '%'",
    ] {
        assert!(s.execute(invalid, &[], false).is_err(), "{invalid}");
    }
}

#[test]
fn date_like_columns_parameters_and_writes_keep_nulls_and_failure_atomicity() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE dates(id INT PRIMARY KEY,d DATE,hit BOOL)",
    );
    sql(
        &mut s,
        "INSERT INTO dates VALUES(1,'0001-01-01',false),(2,'2024-02-29',false),(3,NULL,NULL)",
    );
    assert_eq!(
        sql(
            &mut s,
            "SELECT COUNT(*) FROM dates WHERE d LIKE '0001-01-01'"
        )
        .rows,
        vec![vec![Cell::Int(1)]]
    );
    assert_eq!(sql(&mut s, "SELECT a.id FROM dates a JOIN dates b ON a.id=b.id WHERE b.d LIKE '2024%' ORDER BY a.id").rows, vec![vec![Cell::Int(2)]]);
    let query = "SELECT d LIKE ?,? LIKE d,d LIKE CAST(? AS DATE) FROM dates ORDER BY id";
    assert_eq!(s.execute(query, &[], true).unwrap().parameters, 3);
    assert_eq!(
        s.execute(
            query,
            &[
                Cell::Text("2024%".into()),
                Cell::Text("0001-01-01".into()),
                Cell::Text("2024-02-29".into())
            ],
            false
        )
        .unwrap()
        .rows,
        vec![
            vec![Cell::Int(0), Cell::Int(1), Cell::Int(0)],
            vec![Cell::Int(1), Cell::Int(0), Cell::Int(1)],
            vec![Cell::Null, Cell::Null, Cell::Null]
        ]
    );
    assert_eq!(
        sql(&mut s, "UPDATE dates SET hit=true WHERE d LIKE '2024%'").affected,
        1
    );
    let error = s
        .execute(
            "UPDATE dates SET hit=false WHERE d LIKE ?",
            &[Cell::Text("_".repeat(4097))],
            false,
        )
        .unwrap_err();
    assert_eq!(error.code, 1037);
    assert_eq!(
        sql(&mut s, "SELECT hit FROM dates WHERE id=2").rows,
        vec![vec![Cell::Int(1)]]
    );
    assert!(
        s.execute(
            "CREATE VIEW date_matches AS SELECT d LIKE '2024%' AS hit FROM dates",
            &[],
            false
        )
        .is_err()
    );
    assert_eq!(
        sql(&mut s, "DELETE FROM dates WHERE d NOT LIKE '2024%'").affected,
        1
    );
    assert_eq!(
        sql(&mut s, "SELECT COUNT(*) FROM dates").rows,
        vec![vec![Cell::Int(2)]]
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
    #[cfg(feature = "rocks-sql")]
    {
        let db = physical::open(&fixture.path);
        let keys = physical::keys_in(&db, "view_definitions_v1");
        assert_eq!(keys.len(), 1);
        let key = physical::key("view_definitions_v1", keys[0].as_bytes());
        let mut definition: serde_json::Value =
            serde_json::from_slice(&db.get(&key).unwrap().unwrap()).unwrap();
        definition["sql"] = serde_json::Value::String(r"SELECT 'a\\_b' AS s".into());
        db.put(key, serde_json::to_vec(&definition).unwrap())
            .unwrap();
    }
    #[cfg(not(feature = "rocks-sql"))]
    {
        const DEFINITIONS: TableDefinition<&str, &[u8]> =
            TableDefinition::new("view_definitions_v1");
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
    }

    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut session = fixture.session();
    assert_eq!(
        sql(&mut session, "SELECT s FROM v").rows,
        vec![vec![Cell::Text(r"a\_b".into())]]
    );
}
