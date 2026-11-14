mod common;

use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};
use redb::{ReadableDatabase, TableDefinition};

fn text(value: &str) -> Cell {
    Cell::Text(value.into())
}

fn format_version(fixture: &mut Fixture) -> u64 {
    fixture.engine.take();
    let db = redb::Database::open(fixture.path.join("mors.redb")).unwrap();
    let tx = db.begin_read().unwrap();
    tx.open_table(TableDefinition::<&str, u64>::new("format"))
        .unwrap()
        .get("version")
        .unwrap()
        .unwrap()
        .value()
}

#[test]
fn index_options_share_schema_show_and_catalog_projections_across_restart() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE DATABASE d");
    sql(&mut session, "USE d");
    sql(
        &mut session,
        "CREATE TABLE t(id INT PRIMARY KEY,a INT COMMENT 'column only',b INT,c INT, UNIQUE KEY u_a(a) COMMENT 'inline unique', KEY k_b(b) USING BTREE COMMENT 'inline ordinary')",
    );
    for statement in [
        "CREATE UNIQUE INDEX i_c ON t(c) COMMENT 'created'",
        "CREATE INDEX i_btree USING BTREE ON t(b) COMMENT 'btree comment'",
        "CREATE INDEX i_native ON t(c) USING BTREE COMMENT 'native'",
        "ALTER TABLE t ADD UNIQUE INDEX i_alter(a) COMMENT 'alter'",
    ] {
        sql(&mut session, statement);
    }

    let catalog =
        "SELECT algo,comment FROM mo_catalog.mo_indexes WHERE name='i_btree' AND column_name='b'";
    let expected_btree = vec![vec![text("btree"), text("btree comment")]];
    assert_eq!(sql(&mut session, catalog).rows, expected_btree);
    assert_eq!(
        sql(&mut session, "SELECT name,algo,comment FROM mo_catalog.mo_indexes WHERE name IN ('u_a','k_b','i_c','i_native','i_alter') AND column_name NOT LIKE '__mo_alias_%' ORDER BY name").rows,
        vec![
            vec![text("i_alter"), text(""), text("alter")],
            vec![text("i_c"), text(""), text("created")],
            vec![text("i_native"), text("btree"), text("native")],
            vec![text("k_b"), text("btree"), text("inline ordinary")],
            vec![text("u_a"), text(""), text("inline unique")],
        ]
    );
    assert_eq!(
        sql(&mut session, "SELECT tbl.relname,idx.comment FROM mo_catalog.mo_indexes idx JOIN mo_catalog.mo_tables tbl ON idx.table_id=tbl.rel_id WHERE tbl.reldatabase='d' AND tbl.relname='t' AND idx.name='i_c' AND idx.column_name='c'").rows,
        vec![vec![text("t"), text("created")]]
    );
    for (name, algorithm, comment) in [
        ("i_btree", "btree", "btree comment"),
        ("i_c", "", "created"),
        ("k_b", "btree", "inline ordinary"),
    ] {
        assert_eq!(
            sql(&mut session, &format!("SELECT index_type,index_comment FROM information_schema.statistics WHERE table_schema='d' AND table_name='t' AND index_name='{name}'")).rows,
            vec![vec![text(algorithm), text(comment)]]
        );
    }

    let ddl = match &sql(&mut session, "SHOW CREATE TABLE t").rows[0][1] {
        Cell::Text(ddl) => ddl.clone(),
        value => panic!("unexpected SHOW CREATE value: {value:?}"),
    };
    for expected in [
        "UNIQUE KEY `u_a` (`a`) COMMENT 'inline unique'",
        "KEY `k_b` USING btree (`b`) COMMENT 'inline ordinary'",
        "UNIQUE KEY `i_c` (`c`) COMMENT 'created'",
        "KEY `i_btree` USING btree (`b`) COMMENT 'btree comment'",
        "KEY `i_native` USING btree (`c`) COMMENT 'native'",
        "UNIQUE KEY `i_alter` (`a`) COMMENT 'alter'",
        "`a` int DEFAULT NULL COMMENT 'column only'",
    ] {
        assert!(ddl.contains(expected), "missing {expected:?} in {ddl}");
    }
    let shown = sql(&mut session, "SHOW INDEX FROM t");
    let row = shown.rows.iter().find(|row| row[2] == text("k_b")).unwrap();
    assert_eq!(
        (&row[10], &row[11], &row[12]),
        (&text("btree"), &text(""), &text("inline ordinary"))
    );

    drop(session);
    assert_eq!(format_version(&mut fixture), 62);
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut session = fixture.session();
    sql(&mut session, "USE d");
    assert_eq!(sql(&mut session, catalog).rows, expected_btree);
    sql(&mut session, &ddl.replace("`t`", "`copied`"));
    assert_eq!(
        sql(&mut session, "SELECT idx.algo,idx.comment FROM mo_catalog.mo_indexes idx JOIN mo_catalog.mo_tables tbl ON idx.table_id=tbl.rel_id WHERE tbl.reldatabase='d' AND tbl.relname='copied' AND idx.name='k_b' AND idx.column_name='b'").rows,
        vec![vec![text("btree"), text("inline ordinary")]]
    );
    sql(&mut session, "DROP INDEX i_c ON t");
    assert!(
        sql(&mut session, "SELECT idx.comment FROM mo_catalog.mo_indexes idx JOIN mo_catalog.mo_tables tbl ON idx.table_id=tbl.rel_id WHERE tbl.reldatabase='d' AND tbl.relname='t' AND idx.name='i_c'")
            .rows
            .is_empty()
    );
}

#[test]
fn index_comment_escaping_and_unsupported_options_remain_explicit() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE t(id INT PRIMARY KEY,a INT,KEY k(a) COMMENT '索引\\\\''注')",
    );
    let expected_comment = text("索引\\'注");
    assert_eq!(
        sql(
            &mut session,
            "SELECT comment FROM mo_catalog.mo_indexes WHERE name='k'"
        )
        .rows,
        vec![vec![expected_comment.clone()], vec![expected_comment]]
    );
    let ddl = match &sql(&mut session, "SHOW CREATE TABLE t").rows[0][1] {
        Cell::Text(ddl) => ddl.clone(),
        value => panic!("unexpected SHOW CREATE value: {value:?}"),
    };
    assert!(ddl.contains("COMMENT '索引\\\\''注'"), "{ddl}");
    sql(&mut session, &ddl.replace("`t`", "`copied`"));

    for statement in [
        "CREATE INDEX bad_hash USING HASH ON t(a)",
        "CREATE INDEX bad_native ON t(a) USING HASH",
        "CREATE TABLE bad(a INT,KEY k(a) USING HASH)",
        "CREATE TABLE bad(a INT,KEY k(a) USING HASH USING BTREE)",
        "CREATE TABLE bad(a INT,KEY k(a) COMMENT 'x' INVISIBLE)",
        "CREATE TABLE bad(a INT,KEY k(a) INVISIBLE COMMENT 'x')",
        "ALTER TABLE t ADD INDEX bad(a) COMMENT 'x' INVISIBLE",
        "CREATE TABLE bad(a INT,PRIMARY KEY(a) COMMENT 'primary')",
    ] {
        assert!(
            session.execute(statement, &[], false).is_err(),
            "{statement}"
        );
    }
    let long = "你".repeat(2049);
    assert!(
        session
            .execute(
                &format!("CREATE INDEX too_long ON t(a) COMMENT '{long}'"),
                &[],
                false
            )
            .is_err()
    );
    assert_eq!(sql(&mut session, "SHOW INDEX FROM t").rows.len(), 2);
}
