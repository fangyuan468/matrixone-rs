mod common;
use common::{Fixture, sql};
use mors_kernel::engine::Cell;

#[test]
fn arrow_extracts_paths_and_unquotes_scalars() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "create table docs(id int primary key, doc json)",
    );
    sql(
        &mut session,
        "insert into docs values (1, '{\"name\":\"alice\",\"a\":[10,{\"b\":true}],\"key with space\":1,\"nil\":null}'), (2, null)",
    );
    let reply = sql(
        &mut session,
        r#"select doc -> '$.name', doc ->> '$.name', doc -> '$.a[1].b', doc -> '$."key with space"' from docs where id = 1"#,
    );
    assert_eq!(
        reply.rows,
        vec![vec![
            Cell::Json("\"alice\"".into()),
            Cell::Text("alice".into()),
            Cell::Json("true".into()),
            Cell::Json("1".into()),
        ]]
    );
    assert_eq!(
        reply
            .columns
            .iter()
            .map(|column| column.length)
            .collect::<Vec<_>>(),
        vec![Some(u32::MAX as usize); 4]
    );
    let prepared = session
        .execute(
            r#"select doc -> '$.name', doc ->> '$.name' from docs where id = 1"#,
            &[],
            true,
        )
        .unwrap();
    assert_eq!(
        prepared
            .columns
            .iter()
            .map(|column| column.length)
            .collect::<Vec<_>>(),
        vec![Some(u32::MAX as usize); 2]
    );
    let plain = sql(&mut session, "select id, doc from docs where id = 1");
    assert_eq!(
        plain
            .columns
            .iter()
            .map(|column| column.length)
            .collect::<Vec<_>>(),
        vec![None, None]
    );
    let mixed = sql(
        &mut session,
        "select doc, id from docs where doc -> '$.name' = 'alice'",
    );
    assert_eq!(
        mixed
            .columns
            .iter()
            .map(|column| column.length)
            .collect::<Vec<_>>(),
        vec![None, Some(11)]
    );
    let reply = sql(
        &mut session,
        "select doc -> '$.missing', doc ->> '$.nil', doc -> '$.a[9]' from docs where id = 1",
    );
    assert_eq!(reply.rows, vec![vec![Cell::Null; 3]]);
    let reply = sql(
        &mut session,
        "select doc -> '$.name' from docs where id = 2",
    );
    assert_eq!(reply.rows, vec![vec![Cell::Null]]);
    let reply = sql(
        &mut session,
        "select json_unquote(json_extract(doc, '$.name')) from docs where id = 1",
    );
    assert_eq!(reply.rows, vec![vec![Cell::Text("alice".into())]]);
    let reply = sql(&mut session, r#"select json_unquote('"alice"')"#);
    assert_eq!(reply.rows, vec![vec![Cell::Text("alice".into())]]);
    assert!(
        session
            .execute("select json_unquote('alice')", &[], false)
            .is_err()
    );
}

#[test]
fn json_tables_support_timestamp_defaults_and_multi_table_drop() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "create table constrained(id int primary key auto_increment, doc json not null, label varchar(50) default 'none', created_at timestamp default current_timestamp)",
    );
    sql(
        &mut session,
        "insert into constrained(doc) values ('{\"k\":\"v\"}')",
    );
    let reply = sql(
        &mut session,
        "select id, doc ->> '$.k', label, created_at is not null from constrained",
    );
    assert_eq!(
        reply.rows[0][..3],
        [
            Cell::Int(1),
            Cell::Text("v".into()),
            Cell::Text("none".into())
        ]
    );
    assert_eq!(reply.rows[0][3], Cell::Int(1));
    assert_eq!(
        reply
            .columns
            .iter()
            .map(|column| column.length)
            .take(3)
            .collect::<Vec<_>>(),
        vec![Some(11), Some(u32::MAX as usize), Some(50)]
    );
    let plain = sql(&mut session, "select id, label from constrained");
    assert_eq!(
        plain
            .columns
            .iter()
            .map(|column| column.length)
            .collect::<Vec<_>>(),
        vec![None, None]
    );
    sql(
        &mut session,
        "update constrained set created_at = default where id = 1",
    );
    sql(
        &mut session,
        "alter table constrained add column updated_at timestamp default current_timestamp",
    );
    let reply = sql(
        &mut session,
        "select created_at is not null, updated_at is not null from constrained",
    );
    assert_eq!(reply.rows, vec![vec![Cell::Int(1), Cell::Int(1)]]);
    sql(&mut session, "create temporary table temp_one(id int)");
    sql(&mut session, "create temporary table temp_two(id int)");
    sql(&mut session, "drop table temp_one, temp_two");
    sql(&mut session, "create table other(id int)");
    sql(&mut session, "create temporary table temp_mixed(id int)");
    assert!(
        session
            .execute("drop table other, temp_mixed", &[], false)
            .is_err()
    );
    assert_eq!(
        sql(&mut session, "select * from other").rows,
        Vec::<Vec<Cell>>::new()
    );
    assert_eq!(
        sql(&mut session, "select * from temp_mixed").rows,
        Vec::<Vec<Cell>>::new()
    );
    sql(&mut session, "drop table temp_mixed");
    sql(&mut session, "drop table constrained, other");
    assert!(
        session
            .execute("select * from constrained", &[], false)
            .is_err()
    );
    assert!(session.execute("select * from other", &[], false).is_err());
    sql(&mut session, "create table kept(id int)");
    assert!(
        session
            .execute("drop table kept, missing", &[], false)
            .is_err()
    );
    assert_eq!(
        sql(&mut session, "select * from kept").rows,
        Vec::<Vec<Cell>>::new()
    );
}

#[test]
fn constructed_json_supports_arrow_and_predicates() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    let reply = sql(
        &mut session,
        "select j -> '$.a[1]' from (select json_object('a', json_array(10, 20)) as j) t",
    );
    assert_eq!(reply.rows, vec![vec![Cell::Json("20".into())]]);
    assert_eq!(reply.columns[0].length, Some(u32::MAX as usize));
    sql(&mut session, "create table scores(id int, doc json)");
    sql(
        &mut session,
        "insert into scores values (1, '{\"score\":90,\"status\":\"active\"}'), (2, '{\"score\":60,\"status\":\"inactive\"}')",
    );
    let reply = sql(
        &mut session,
        "select id from scores where doc -> '$.score' > 80",
    );
    assert_eq!(reply.rows, vec![vec![Cell::Int(1)]]);
    let reply = sql(
        &mut session,
        "select id from scores where doc -> '$.status' = 'active'",
    );
    assert_eq!(reply.rows, vec![vec![Cell::Int(1)]]);
    let reply = sql(
        &mut session,
        "select id from scores where cast(doc ->> '$.score' as decimal) > (select avg(cast(doc ->> '$.score' as decimal)) from scores)",
    );
    assert_eq!(reply.rows, vec![vec![Cell::Int(1)]]);
    let reply = sql(
        &mut session,
        "select doc ->> '$.status' as status, count(*) from scores group by doc ->> '$.status' order by status",
    );
    assert_eq!(
        reply.rows,
        vec![
            vec![Cell::Text("active".into()), Cell::Int(1)],
            vec![Cell::Text("inactive".into()), Cell::Int(1)],
        ]
    );
    assert_eq!(
        reply
            .columns
            .iter()
            .map(|column| column.length)
            .collect::<Vec<_>>(),
        vec![Some(u32::MAX as usize), Some(21)]
    );
    let reply = sql(
        &mut session,
        "select doc ->> '$.status' as status, count(*), sum(cast(doc ->> '$.score' as decimal)) from scores group by doc ->> '$.status' order by status",
    );
    assert_eq!(
        reply
            .columns
            .iter()
            .map(|column| column.length)
            .collect::<Vec<_>>(),
        vec![Some(u32::MAX as usize), Some(21), Some(31)]
    );
}

#[test]
fn json_valid_preserves_three_valued_scalar_and_matrixflow_predicates() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for (query, expected) in [
        (r#"SELECT JSON_VALID('{"a":1}')"#, Cell::Int(1)),
        (r#"SELECT JSON_VALID('[1,2,3]')"#, Cell::Int(1)),
        (r#"SELECT JSON_VALID('"hello"')"#, Cell::Int(1)),
        ("SELECT JSON_VALID('null')", Cell::Int(1)),
        ("SELECT JSON_VALID('hello')", Cell::Int(0)),
        ("SELECT JSON_VALID('')", Cell::Int(0)),
        ("SELECT JSON_VALID('{invalid')", Cell::Int(0)),
        ("SELECT JSON_VALID(NULL)", Cell::Null),
        ("SELECT JSON_VALID(JSON_OBJECT('a',1))", Cell::Int(1)),
        ("SELECT JSON_VALID(JSON_ARRAY(1,2,3))", Cell::Int(1)),
    ] {
        let reply = sql(&mut session, query);
        assert_eq!(reply.rows, vec![vec![expected]], "{query}");
        assert_eq!(reply.columns[0].kind, "boolean", "{query}");
    }
    for invalid in [
        "SELECT JSON_VALID(1)",
        "SELECT JSON_VALID()",
        "SELECT JSON_VALID('{}','[]')",
    ] {
        assert!(session.execute(invalid, &[], false).is_err(), "{invalid}");
        assert!(session.execute(invalid, &[], true).is_err(), "{invalid}");
    }

    sql(
        &mut session,
        "CREATE TABLE candidate_version(id INT PRIMARY KEY,workflow VARCHAR(500))",
    );
    sql(
        &mut session,
        r#"INSERT INTO candidate_version VALUES(1,'{"provenance":{"candidate_id":"candidate-1"}}'),(2,'{invalid'),(3,NULL)"#,
    );
    let query = "SELECT id FROM candidate_version WHERE CASE WHEN JSON_VALID(workflow) THEN JSON_UNQUOTE(JSON_EXTRACT(workflow,'$.provenance.candidate_id')) END IN (?) ORDER BY id";
    assert_eq!(session.execute(query, &[], true).unwrap().parameters, 1);
    assert_eq!(
        session
            .execute(query, &[Cell::Text("candidate-1".into())], false)
            .unwrap()
            .rows,
        vec![vec![Cell::Int(1)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT JSON_VALID(workflow),COUNT(*) FROM candidate_version GROUP BY JSON_VALID(workflow) ORDER BY 1",
        )
        .rows,
        vec![
            vec![Cell::Null, Cell::Int(1)],
            vec![Cell::Int(0), Cell::Int(1)],
            vec![Cell::Int(1), Cell::Int(1)],
        ]
    );

    sql(
        &mut session,
        "CREATE TABLE saga_states(id INT PRIMARY KEY,context JSON)",
    );
    sql(
        &mut session,
        "INSERT INTO saga_states SELECT 1,JSON_OBJECT('command_json','{\"publication_id\":7,\"workspace_id\":\"ws\"}')",
    );
    sql(
        &mut session,
        "INSERT INTO saga_states SELECT 2,JSON_OBJECT('command_json','bad')",
    );
    let snapshot = "IF(JSON_VALID(JSON_UNQUOTE(JSON_EXTRACT(context,'$.command_json'))),JSON_UNQUOTE(JSON_EXTRACT(context,'$.command_json')),NULL)";
    let query = format!(
        "SELECT id,JSON_UNQUOTE(JSON_EXTRACT({snapshot},'$.publication_id')) FROM saga_states ORDER BY id"
    );
    assert_eq!(
        sql(&mut session, &query).rows,
        vec![
            vec![Cell::Int(1), Cell::Text("7".into())],
            vec![Cell::Int(2), Cell::Null],
        ]
    );
}

#[test]
fn wildcard_json_paths_collect_matches_and_preserve_unquote_semantics() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for (query, expected) in [
        (
            "SELECT JSON_EXTRACT('[1,2,3]','$[*]')",
            Cell::Json("[1, 2, 3]".into()),
        ),
        (
            r#"SELECT JSON_EXTRACT('{"a":[1,2,3,{"a":4}]}','$.a[*].a')"#,
            Cell::Json("4".into()),
        ),
        (
            r#"SELECT JSON_EXTRACT('{"a":[{"x":1},{"x":2}]}','$.a[*].x')"#,
            Cell::Json("[1, 2]".into()),
        ),
        (
            r#"SELECT JSON_EXTRACT('{"a":[1,2,3,{"b":4}],"c":5}','$.*')"#,
            Cell::Json(r#"[[1, 2, 3, {"b": 4}], 5]"#.into()),
        ),
        (
            r#"SELECT JSON_EXTRACT('{"a":1}','$[0].a')"#,
            Cell::Json("1".into()),
        ),
        (
            r#"SELECT JSON_EXTRACT('{"a":null}','$.a')"#,
            Cell::Json("null".into()),
        ),
        (r#"SELECT JSON_EXTRACT('{"a":[1,2]}','$.a[9]')"#, Cell::Null),
        ("SELECT JSON_EXTRACT('[]','$[*]')", Cell::Null),
        (
            r#"SELECT JSON_EXTRACT('{"a":[1,{"b":2}]}','$.a[*].missing')"#,
            Cell::Null,
        ),
        (
            "SELECT JSON_EXTRACT('[[1,2],[3]]','$[*][1]')",
            Cell::Json("[2, null]".into()),
        ),
        ("SELECT JSON_EXTRACT('[1,2]',NULL)", Cell::Null),
    ] {
        assert_eq!(
            sql(&mut session, query).rows,
            vec![vec![expected]],
            "{query}"
        );
    }

    sql(
        &mut session,
        "CREATE TABLE turns(id INT PRIMARY KEY,snapshot_json JSON)",
    );
    sql(
        &mut session,
        r#"INSERT INTO turns VALUES(1,'{"_moi_turn":{"facts":{"messages":[{"parts":"First"},{"parts":"Second"},{"other":"ignored"}]}}}')"#,
    );
    let query = r"SELECT id FROM turns WHERE LOWER(JSON_UNQUOTE(JSON_EXTRACT(snapshot_json,'$._moi_turn.facts.messages[*].parts'))) LIKE ? ESCAPE '\\'";
    assert_eq!(session.execute(query, &[], true).unwrap().parameters, 1);
    assert_eq!(
        session
            .execute(query, &[Cell::Text("%second%".into())], false)
            .unwrap()
            .rows,
        vec![vec![Cell::Int(1)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT JSON_UNQUOTE(JSON_EXTRACT(snapshot_json,'$._moi_turn.facts.messages[*].parts')) FROM turns",
        )
        .rows,
        vec![vec![Cell::Text(r#"["First", "Second"]"#.into())]]
    );
    for invalid in [
        "SELECT JSON_EXTRACT('{\"a\":1}','$**.a')",
        "SELECT JSON_EXTRACT('[1]','$[**]')",
        "SELECT JSON_EXTRACT('{\"a\":1}','$.*suffix')",
    ] {
        let executed = session.execute(invalid, &[], false);
        assert!(executed.is_err(), "{invalid}: {executed:?}");
        let prepared = session.execute(invalid, &[], true);
        assert!(prepared.is_err(), "{invalid}: {prepared:?}");
    }
}

#[test]
fn json_columns_compare_with_text_using_matrixone_cast_semantics() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE docs(id INT PRIMARY KEY,doc JSON)",
    );
    sql(
        &mut session,
        r#"INSERT INTO docs VALUES(1,NULL),(2,'""'),(3,'{"a":1}'),(4,'"x"'),(5,'0'),(6,'null'),(7,'[1,2]'),(8,'true'),(9,'false')"#,
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT doc='',doc<>'',doc IS NOT NULL FROM docs WHERE id=1",
        )
        .rows,
        vec![vec![Cell::Null, Cell::Null, Cell::Int(0)]]
    );
    for (text, matching, not_matching) in [
        ("", vec![2], vec![3, 4, 5, 6, 7, 8, 9]),
        ("x", vec![4], vec![2, 3, 5, 6, 7, 8, 9]),
        ("0", vec![5], vec![2, 3, 4, 6, 7, 8, 9]),
        ("null", vec![6], vec![2, 3, 4, 5, 7, 8, 9]),
        ("true", vec![8], vec![2, 3, 4, 5, 6, 7, 9]),
        ("false", vec![9], vec![2, 3, 4, 5, 6, 7, 8]),
        ("{\"a\": 1}", vec![3], vec![2, 4, 5, 6, 7, 8, 9]),
        ("{\"a\":1}", vec![], vec![2, 3, 4, 5, 6, 7, 8, 9]),
        ("[1, 2]", vec![7], vec![2, 3, 4, 5, 6, 8, 9]),
        ("[1,2]", vec![], vec![2, 3, 4, 5, 6, 7, 8, 9]),
    ] {
        let mut rows = |operator: &str| {
            sql(
                &mut session,
                &format!("SELECT id FROM docs WHERE doc {operator} '{text}' ORDER BY id"),
            )
            .rows
            .into_iter()
            .map(|row| match row[0] {
                Cell::Int(id) => id,
                ref value => panic!("unexpected id: {value:?}"),
            })
            .collect::<Vec<_>>()
        };
        assert_eq!(rows("="), matching, "doc = '{text}'");
        assert_eq!(rows("<>"), not_matching, "doc <> '{text}'");
        let extracted = sql(
            &mut session,
            &format!("SELECT id FROM docs WHERE doc -> '$' = '{text}' ORDER BY id"),
        );
        assert_eq!(
            extracted
                .rows
                .into_iter()
                .map(|row| match row[0] {
                    Cell::Int(id) => id,
                    ref value => panic!("unexpected id: {value:?}"),
                })
                .collect::<Vec<_>>(),
            matching,
            "doc -> '$' = '{text}'"
        );
    }
    assert!(
        session
            .execute("SELECT id FROM docs WHERE doc > ''", &[], false)
            .is_err()
    );
    assert!(
        session
            .execute("SELECT id FROM docs WHERE doc > ''", &[], true)
            .is_err()
    );
}

#[test]
fn json_modify_distinguishes_missing_null_and_sequential_updates() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    for (call, expected) in [
        (
            r#"json_insert('{"a":null}','$.a',2,'$.b',null)"#,
            r#"{"a": null, "b": null}"#,
        ),
        (
            r#"json_replace('{"a":null}','$.a',2,'$.b',null)"#,
            r#"{"a": 2}"#,
        ),
        (
            r#"json_set('{"a":null}','$.a',2,'$.b',null)"#,
            r#"{"a": 2, "b": null}"#,
        ),
        (
            r#"json_set('{}','$.a',json_array(1),'$.a[4]',true,'$.a[last-1]',1=2,'$.b','[3]')"#,
            r#"{"a": [false, true], "b": "[3]"}"#,
        ),
        (
            r#"json_set('{"n":null}','$.m.x',2,'$.n[3]',3,'$.n.k',4)"#,
            r#"{"n": null}"#,
        ),
        ("json_set('1','$[0]',2)", "[1, 2]"),
        ("json_set('{}','$[last]',3)", "3"),
        ("json_insert('{}','$',4)", "{}"),
        ("json_replace('null','$',5)", "5"),
        ("json_insert('[1]','$[last-3]',8)", "[1, 8]"),
    ] {
        let reply = sql(&mut s, &format!("select {call}"));
        assert_eq!(
            reply.rows,
            vec![vec![Cell::Json(expected.into())]],
            "{call}"
        );
        assert_eq!(reply.columns[0].kind, "json");
        assert_eq!(reply.columns[0].length, None);
    }
    for name in ["json_set", "json_insert", "json_replace"] {
        for (args, code) in [
            ("'{}'", 20203),
            ("'{}','$.x',1,'$.a'", 20203),
            ("'bad','?',2", 20301),
            ("'bad','$',1", 20301),
            ("'bad','$[*]',1", 20203),
            ("'{}','$**.a',2", 20203),
            ("'[]','$[0 to 1]',1", 20203),
            ("'{}',json_array(),2", 20203),
        ] {
            let err = s
                .execute(&format!("select {name}({args})"), &[], false)
                .unwrap_err();
            assert_eq!(err.code, code, "{name}({args}) {err:?}");
            if args.contains("[*]") {
                assert_eq!(
                    err.message,
                    format!("invalid argument {name}, bad value invalid path expression")
                );
            }
        }
        for args in [
            "null,'?',0",
            "'bad',null,2",
            "'bad','$.a',1,null,2",
            "'null','$',null",
        ] {
            assert_eq!(
                sql(&mut s, &format!("select {name}({args})")).rows,
                vec![vec![Cell::Null]]
            );
        }
    }
}

#[test]
fn json_modify_dynamic_paths_are_atomic_and_survive_reopen() {
    let mut fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "create table docs(i int primary key,j json,p varchar(32),b boolean)",
    );
    sql(
        &mut s,
        "insert into docs values (1,'{}','$.x',true),(2,'{}','?',false)",
    );
    let update = "update docs set j=json_set(j,p,b)";
    assert_eq!(s.execute(update, &[], false).unwrap_err().code, 20301);
    let read = "select j from docs order by i";
    let empty = vec![vec![Cell::Json("{}".into())]; 2];
    assert_eq!(sql(&mut s, read).rows, empty);
    sql(&mut s, "update docs set p='$.y' where i=2");
    sql(&mut s, "begin");
    sql(&mut s, update);
    let updated = vec![
        vec![Cell::Json(r#"{"x": true}"#.into())],
        vec![Cell::Json(r#"{"y": false}"#.into())],
    ];
    assert_eq!(sql(&mut s, read).rows, updated);
    sql(&mut s, "rollback");
    assert_eq!(sql(&mut s, read).rows, empty);
    let query = "select json_set(j,?,?) from docs where i=1";
    assert_eq!(s.execute(query, &[], true).unwrap().columns[0].kind, "json");
    assert_eq!(
        s.execute(query, &[Cell::Text("$.x".into()), Cell::Int(7)], false)
            .unwrap()
            .rows,
        vec![vec![Cell::Json(r#"{"x": 7}"#.into())]]
    );
    assert!(
        s.execute(
            "create view v as select json_set(j,p,b) as x from docs",
            &[],
            false
        )
        .is_err()
    );
    sql(&mut s, update);
    drop(s);
    fixture.engine.take();
    fixture.engine = Some(mors_kernel::engine::Engine::open(&fixture.path).unwrap());
    assert_eq!(sql(&mut fixture.session(), read).rows, updated);
}
