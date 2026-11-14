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
        vec![Some(u32::MAX as usize), Some(21), Some(32)]
    );
}
