use crate::common::{Fixture, sql};
use mors_kernel::engine::Cell;

#[test]
fn standalone_unnest_has_mo_schema_and_json_rows() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    let reply = sql(
        &mut session,
        "SELECT * FROM unnest('{\"a\":1,\"b\":[true,null]}') AS f",
    );
    assert_eq!(
        reply
            .columns
            .iter()
            .map(|column| (column.name.as_str(), column.kind.as_str()))
            .collect::<Vec<_>>(),
        vec![
            ("col", "varchar"),
            ("seq", "int32"),
            ("key", "varchar"),
            ("path", "varchar"),
            ("index", "int32"),
            ("value", "json"),
            ("this", "json"),
        ]
    );
    let this = Cell::Json(r#"{"a": 1, "b": [true, null]}"#.into());
    assert_eq!(
        reply.rows,
        vec![
            vec![
                Cell::Text("UNNEST_DEFAULT".into()),
                Cell::Int(0),
                Cell::Text("a".into()),
                Cell::Text("$.a".into()),
                Cell::Null,
                Cell::Json("1".into()),
                this.clone(),
            ],
            vec![
                Cell::Text("UNNEST_DEFAULT".into()),
                Cell::Int(1),
                Cell::Text("b".into()),
                Cell::Text("$.b".into()),
                Cell::Null,
                Cell::Json("[true, null]".into()),
                this,
            ],
        ]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT seq,`key`,path,`index`,value,this FROM unnest('[10,null]') u"
        )
        .rows,
        vec![
            vec![
                Cell::Int(0),
                Cell::Null,
                Cell::Text("$[0]".into()),
                Cell::Int(0),
                Cell::Json("10".into()),
                Cell::Json("[10, null]".into()),
            ],
            vec![
                Cell::Int(1),
                Cell::Null,
                Cell::Text("$[1]".into()),
                Cell::Int(1),
                Cell::Json("null".into()),
                Cell::Json("[10, null]".into()),
            ],
        ]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT col,`key`,path,value FROM unnest(substring('{\"a\":1}...',1,7),'$') u"
        )
        .rows,
        vec![vec![
            Cell::Text("substring({\"a\":1}..., 1, 7)".into()),
            Cell::Text("a".into()),
            Cell::Text("$.a".into()),
            Cell::Json("1".into()),
        ]]
    );

    let query = "SELECT * FROM unnest(?,'$',false) u";
    let prepared = session.execute(query, &[], true).unwrap();
    assert_eq!(prepared.parameters, 1);
    assert_eq!(prepared.columns.len(), 7);
    assert!(prepared.rows.is_empty());
    assert_eq!(
        session
            .execute(query, &[Cell::Text("[1]".into())], false)
            .unwrap()
            .rows[0][5],
        Cell::Json("1".into())
    );
}

#[test]
fn unnest_outer_empty_and_null_boundaries_match_mo() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    assert_eq!(
        sql(
            &mut session,
            "SELECT path,`index`,value,this FROM unnest('{\"a\":1}','$.a',true) u"
        )
        .rows,
        vec![vec![
            Cell::Text("$.a".into()),
            Cell::Null,
            Cell::Null,
            Cell::Json("1".into()),
        ]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT path,value,this FROM unnest('[]','$',true) u"
        )
        .rows,
        vec![vec![
            Cell::Text("$".into()),
            Cell::Null,
            Cell::Json("[]".into()),
        ]]
    );
    for query in [
        "SELECT * FROM unnest('[]','$',false) u",
        "SELECT * FROM unnest(NULL,'$',true) u",
        "SELECT * FROM unnest('{\"a\":1}','$.missing',true) u",
    ] {
        assert!(sql(&mut session, query).rows.is_empty(), "{query}");
    }
    assert_eq!(
        sql(
            &mut session,
            "SELECT path,value,this FROM unnest('null','$',true) u"
        )
        .rows,
        vec![vec![
            Cell::Text("$".into()),
            Cell::Null,
            Cell::Json("null".into()),
        ]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT path,value,this FROM unnest('{\"a\":[]}','$.a',true) u"
        )
        .rows,
        vec![vec![
            Cell::Text("$.a".into()),
            Cell::Null,
            Cell::Json("[]".into()),
        ]]
    );
}

#[test]
fn lateral_unnest_binds_stored_derived_and_cross_apply_sources() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE t(a JSON,b INT)");
    sql(
        &mut session,
        "INSERT INTO t VALUES('{\"a\":1,\"b\":[{\"c\":2,\"d\":3},false,4]}',1),('[1,true,false,null,\"aaa\",1.1,{\"t\":false}]',2)",
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT f.seq,f.col,f.path,f.`index`,f.value FROM t,unnest(t.a,'$.b') f WHERE t.b=1 ORDER BY f.seq"
        )
        .rows,
        vec![
            vec![
                Cell::Int(0),
                Cell::Text("t.a".into()),
                Cell::Text("$.b[0]".into()),
                Cell::Int(0),
                Cell::Json(r#"{"c": 2, "d": 3}"#.into()),
            ],
            vec![
                Cell::Int(1),
                Cell::Text("t.a".into()),
                Cell::Text("$.b[1]".into()),
                Cell::Int(1),
                Cell::Json("false".into()),
            ],
            vec![
                Cell::Int(2),
                Cell::Text("t.a".into()),
                Cell::Text("$.b[2]".into()),
                Cell::Int(2),
                Cell::Json("4".into()),
            ],
        ]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT x.b,u.col,u.seq,u.path,u.value FROM (SELECT a,b FROM t WHERE b=2) x,unnest(x.a) u WHERE u.`index`=5"
        )
        .rows,
        vec![vec![
            Cell::Int(2),
            Cell::Text("x.a".into()),
            Cell::Int(5),
            Cell::Text("$[5]".into()),
            Cell::Json("1.1".into()),
        ]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT t.b,u.path,u.value FROM t CROSS APPLY unnest(t.a,'$.b') u WHERE t.b=1 AND u.`index`=1"
        )
        .rows,
        vec![vec![
            Cell::Int(1),
            Cell::Text("$.b[1]".into()),
            Cell::Json("false".into()),
        ]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT x.b,u.path,u.value FROM (SELECT a,b FROM t WHERE b=1) x CROSS APPLY unnest(x.a,'$.b') u WHERE u.`index`=2"
        )
        .rows,
        vec![vec![
            Cell::Int(1),
            Cell::Text("$.b[2]".into()),
            Cell::Json("4".into()),
        ]]
    );
    assert_eq!(
        sql(
            &mut session,
            "WITH x AS (SELECT a,b FROM t WHERE b=2) SELECT x.b,u.path FROM x,unnest(x.a) u",
        )
        .rows,
        (0..7)
            .map(|index| vec![Cell::Int(2), Cell::Text(format!("$[{index}]"))])
            .collect::<Vec<_>>()
    );
    for filter in ["u.value > 2", "json_extract_float64(u.value,'$') > 2"] {
        let text = format!(
            "SELECT t.b FROM t CROSS APPLY unnest(t.a,'$.b') u WHERE u.`index`=1 AND {filter}"
        );
        let error = session.execute(&text, &[], false).unwrap_err();
        assert_eq!((error.code, error.state), (1235, "0A000"));
        assert_eq!(error.message, "derived join shape is not implemented");
    }
    let invalid = session
        .execute(
            "SELECT t.b FROM t CROSS APPLY unnest(t.a,'$.b') u WHERE LENGTH(t.b,t.b)>1",
            &[],
            false,
        )
        .unwrap_err();
    assert_eq!((invalid.code, invalid.state), (20203, "HY000"));
    assert!(invalid.message.contains("length"));
    let prepared = session
        .execute("SELECT f.path FROM t,unnest(t.a,'$.b',false) f", &[], true)
        .unwrap();
    assert_eq!(prepared.columns[0].name, "path");
    assert!(prepared.rows.is_empty());
    let explain = sql(
        &mut session,
        "EXPLAIN SELECT t.*,u.* FROM t CROSS APPLY unnest(t.a,'$.b') u",
    );
    assert_eq!(
        explain.rows.last(),
        Some(&vec![Cell::Text(
            "        ->  Table Function on unnest".into()
        )])
    );
    assert!(
        session
            .execute(
                "CREATE VIEW expanded AS SELECT t.b,u.path,u.value FROM t,unnest(t.a,'$.b') u",
                &[],
                false,
            )
            .is_err()
    );
}

#[test]
fn matrixflow_export_unnest_preserves_parent_and_escaped_parameter_matching() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE export_file(task_id BIGINT,full_path JSON)",
    );
    sql(
        &mut session,
        "CREATE TABLE export_task(id BIGINT PRIMARY KEY)",
    );
    sql(
        &mut session,
        "INSERT INTO export_task VALUES(1),(2),(3),(4)",
    );
    sql(
        &mut session,
        "INSERT INTO export_file VALUES(1,'{\"full_path\":[\"/data/A!.CSV\",\"/data/other.txt\"]}'),(2,'{\"full_path\":[\"/data/other.txt\"]}'),(3,'{\"full_path\":[]}'),(4,NULL)",
    );
    let sources = "SELECT files.task_id FROM export_file AS files, UNNEST(files.full_path, '$.full_path', false) AS source_path WHERE source_path.this = JSON_EXTRACT(files.full_path, '$.full_path') AND LOWER(JSON_UNQUOTE(source_path.value)) LIKE ? ESCAPE '!'";
    let reply = session
        .execute(sources, &[Cell::Text("%a!!.csv%".into())], false)
        .unwrap();
    assert_eq!(reply.rows, vec![vec![Cell::Int(1)]]);
    let outer = format!("SELECT id FROM export_task WHERE id IN ({sources}) ORDER BY id");
    assert_eq!(
        session
            .execute(&outer, &[Cell::Text("%a!!.csv%".into())], false)
            .unwrap()
            .rows,
        vec![vec![Cell::Int(1)]]
    );
}

#[test]
fn unnest_rejects_invalid_documents_paths_and_unbound_shapes() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE t(a JSON,b INT)");
    sql(&mut session, "INSERT INTO t VALUES('{\"a\":1}',1)");
    let invalid_document = "SELECT * FROM unnest('{bad}') u";
    assert!(session.execute(invalid_document, &[], false).is_err());
    assert_eq!(
        session
            .execute(invalid_document, &[], true)
            .unwrap()
            .columns
            .len(),
        7
    );
    for query in [
        "SELECT * FROM unnest('[]')",
        "SELECT * FROM unnest(1) u",
        "SELECT * FROM unnest('[]','$',false,1) u",
        "SELECT * FROM unnest('[]',lower('$')) u",
        "SELECT * FROM unnest('[]','$',1) u",
        "SELECT * FROM unnest(t.a) f",
        "SELECT * FROM t JOIN unnest(t.a) u ON t.b=1",
    ] {
        assert!(session.execute(query, &[], false).is_err(), "{query}");
    }
    for query in [
        "SELECT * FROM unnest('[]','$**') u",
        "SELECT * FROM t,unnest(t.a,'$**') u",
    ] {
        assert!(session.execute(query, &[], false).is_err(), "{query}");
        assert!(session.execute(query, &[], true).is_err(), "{query}");
    }
}
