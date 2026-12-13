use crate::common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};

fn text(value: &str) -> Cell {
    Cell::Text(value.into())
}

fn format_version(fixture: &mut Fixture) -> u64 {
    fixture.engine.take();
    crate::common::physical::format_version(&fixture.path)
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
    assert_eq!(format_version(&mut fixture), 67);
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

#[test]
fn primary_backed_unique_preserves_identity_and_materializes_on_drop_primary() {
    use mors_kernel::engine::TransactionIsolation;
    let isolation = TransactionIsolation::Snapshot;
    for column in [false, true] {
        let mut f = if column {
            Fixture::new_column_service(isolation)
        } else {
            Fixture::new()
        };
        let mut s = f.session();
        sql(&mut s, "CREATE TABLE t(k VARCHAR(80) PRIMARY KEY, v INT)");
        sql(&mut s, "INSERT INTO t VALUES('aa',1),('ab',2)");
        assert_eq!(
            s.execute("CREATE UNIQUE INDEX short_key ON t(k(1))", &[], false)
                .unwrap_err()
                .code,
            1062
        );
        assert!(
            s.execute("CREATE UNIQUE INDEX bad USING primary ON t(k)", &[], false)
                .is_err()
        );
        sql(
            &mut s,
            "ALTER TABLE t ADD UNIQUE KEY uid(k) USING BTREE COMMENT 'shared'",
        );
        let ddl = sql(&mut s, "SHOW CREATE TABLE t");
        assert!(
            matches!(&ddl.rows[0][1],Cell::Text(v) if v.contains("UNIQUE KEY `uid` (`k`) COMMENT 'shared'")),
            "{:?}",
            ddl.rows
        );
        assert_eq!(
            sql(
                &mut s,
                "SELECT algo,comment FROM mo_catalog.mo_indexes WHERE name='uid'"
            )
            .rows,
            vec![vec![text(""), text("shared")]]
        );
        assert_eq!(
            sql(&mut s, "SELECT v FROM t WHERE k='aa'").rows,
            vec![vec![Cell::Int(1)]]
        );
        assert_eq!(
            s.execute("UPDATE t SET k='ab' WHERE k='aa'", &[], false)
                .unwrap_err()
                .code,
            1062
        );
        sql(&mut s, "BEGIN");
        sql(&mut s, "DELETE FROM t WHERE k='ab'");
        sql(&mut s, "ROLLBACK");
        drop(s);
        f.engine.take();
        assert!(
            crate::common::physical::keys_in(
                &crate::common::physical::open(&f.path),
                "secondary_indexes_v1"
            )
            .is_empty()
        );
        f.engine = Some(if column {
            Engine::open_service(&f.path, isolation, false).unwrap()
        } else {
            Engine::open(&f.path).unwrap()
        });
        let mut s = f.session();
        assert_eq!(
            s.execute("INSERT INTO t VALUES('ab',4)", &[], false)
                .unwrap_err()
                .code,
            1062
        );
        sql(&mut s, "UPDATE t SET k='cc' WHERE k='aa'");
        sql(&mut s, "ALTER TABLE t DROP PRIMARY KEY");
        assert_eq!(
            sql(&mut s, "SELECT v FROM t WHERE k='cc'").rows,
            vec![vec![Cell::Int(1)]]
        );
        assert_eq!(
            s.execute("INSERT INTO t VALUES('cc',9)", &[], false)
                .unwrap_err()
                .code,
            1062
        );
        sql(&mut s, "DROP INDEX uid ON t");
        sql(&mut s, "INSERT INTO t VALUES('cc',9)");
    }
}

#[test]
fn primary_backed_unique_checks_order_format_and_corruption() {
    let mut f = Fixture::new();
    let mut s = f.session();
    sql(
        &mut s,
        "CREATE TABLE t(a INT,b VARCHAR(20),PRIMARY KEY(a,b),UNIQUE KEY exact_key(a,b),UNIQUE KEY reversed_key(b,a),KEY ordinary_key(a,b))",
    );
    sql(&mut s, "INSERT INTO t VALUES(1,'a'),(1,'b')");
    assert_eq!(
        sql(&mut s, "SELECT b FROM t WHERE a=1 AND b='a'").rows,
        vec![vec![text("a")]]
    );
    drop(s);
    f.engine.take();
    let db = crate::common::physical::open(&f.path);
    let key = crate::common::physical::key("catalog_v1", b"default.t");
    let mut saved: serde_json::Value =
        serde_json::from_slice(&db.get(&key).unwrap().unwrap()).unwrap();
    let indexes = saved["indexes"].as_array_mut().unwrap();
    assert_eq!(indexes[0]["algorithm"], serde_json::json!({"primary":{}}));
    assert!(serde_json::from_value::<String>(indexes[0]["algorithm"].clone()).is_err());
    assert!(indexes[1].get("algorithm").is_none() && indexes[2].get("algorithm").is_none());
    let entries = crate::common::physical::keys_in(&db, "secondary_indexes_v1");
    assert_eq!(entries.len(), 4);
    assert!(entries.iter().all(|k| !k.contains("/exact_key/")));
    indexes[0]["columns"] = serde_json::json!([1, 0]);
    db.put(key, serde_json::to_vec(&saved).unwrap()).unwrap();
    drop(db);
    let error = Engine::open(&f.path)
        .err()
        .expect("reversed shared index was accepted");
    assert!(
        error
            .message
            .contains("invalid persisted secondary index options"),
        "{error:?}"
    );
}

#[test]
fn primary_backed_unique_survives_snapshot_restore_and_independent_drop() {
    let f = Fixture::new_column_service(mors_kernel::engine::TransactionIsolation::Snapshot);
    let mut s = f.session();
    sql(
        &mut s,
        "CREATE TABLE t(k INT PRIMARY KEY, v INT, UNIQUE KEY uid(k), UNIQUE KEY uv(v))",
    );
    sql(&mut s, "INSERT INTO t VALUES(1,2)");
    sql(&mut s, "CREATE SNAPSHOT saved FOR ACCOUNT sys");
    sql(&mut s, "DROP INDEX uid ON t");
    sql(&mut s, "DELETE FROM t WHERE k=1");
    sql(&mut s, "RESTORE TABLE default.t{snapshot='saved'}");
    assert_eq!(sql(&mut s, "SHOW INDEX FROM t").rows.len(), 3);
    assert_eq!(
        sql(&mut s, "SELECT v FROM t WHERE k=1").rows,
        vec![vec![Cell::Int(2)]]
    );
    assert_eq!(
        s.execute("INSERT INTO t VALUES(3,2)", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    sql(&mut s, "DROP INDEX uid ON t");
    assert_eq!(
        s.execute("INSERT INTO t VALUES(1,3)", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    sql(&mut s, "INSERT INTO t VALUES(2,3)");
}

#[test]
fn nullable_unique_indexes_omit_only_incomplete_keys_and_rebuild_atomically() {
    let mut f = Fixture::new();
    let mut s = f.session();
    sql(&mut s, "CREATE TABLE t(id INT PRIMARY KEY,a INT,b INT)");
    sql(
        &mut s,
        "INSERT INTO t VALUES(1,1,NULL),(2,NULL,2),(3,1,3),(4,NULL,NULL)",
    );
    sql(&mut s, "CREATE UNIQUE INDEX pair_key ON t(a,b)");
    sql(&mut s, "CREATE UNIQUE INDEX single_key ON t(b)");
    sql(&mut s, "CREATE INDEX all_rows ON t(b)");
    sql(&mut s, "BEGIN");
    sql(&mut s, "UPDATE t SET b=NULL WHERE id=3");
    sql(&mut s, "UPDATE t SET b=3 WHERE id=1");
    sql(&mut s, "ROLLBACK");
    drop(s);
    f.engine.take();
    let entries = crate::common::physical::keys_in(
        &crate::common::physical::open(&f.path),
        "secondary_indexes_v1",
    );
    for (name, count) in [("pair_key", 1), ("single_key", 2), ("all_rows", 4)] {
        assert_eq!(
            entries
                .iter()
                .filter(|key| key.contains(&format!("/{name}/")))
                .count(),
            count
        );
    }
    f.engine = Some(Engine::open(&f.path).unwrap());
    let mut s = f.session();
    assert_eq!(
        sql(&mut s, "SELECT id FROM t WHERE a=1 AND b=3").rows,
        vec![vec![Cell::Int(3)]]
    );
    assert_eq!(
        s.execute("UPDATE t SET b=3 WHERE id=1", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    sql(&mut s, "DROP INDEX single_key ON t");
    sql(&mut s, "INSERT INTO t VALUES(5,NULL,3)");
    assert_eq!(
        s.execute("ALTER TABLE t DROP COLUMN a", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    sql(&mut s, "DELETE FROM t WHERE id=5");
    sql(&mut s, "ALTER TABLE t DROP COLUMN a");
    assert_eq!(
        s.execute("INSERT INTO t VALUES(6,3)", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    sql(&mut s, "INSERT INTO t VALUES(6,NULL)");
    assert_eq!(
        sql(&mut s, "SELECT count(*) FROM t WHERE b IS NULL").rows,
        vec![vec![Cell::Int(3)]]
    );
}

#[test]
fn packed_integer_keys_survive_rollback_and_reopen_with_legacy_entries() {
    let mut f = Fixture::new();
    let mut s = f.session();
    sql(
        &mut s,
        "CREATE TABLE t(i INT,j INT,a BIGINT,b BIGINT UNSIGNED,PRIMARY KEY(i,j), KEY signed_key(a), UNIQUE KEY unsigned_key(b), KEY old_key USING BTREE (a))",
    );
    sql(
        &mut s,
        "INSERT INTO t VALUES(1,1,-1,18446744073709551615),(2,1,0,NULL),(3,1,NULL,NULL)",
    );
    sql(&mut s, "BEGIN");
    sql(&mut s, "UPDATE t SET a=5,b=7 WHERE i=1");
    sql(&mut s, "ROLLBACK");
    drop(s);
    f.engine.take();
    let db = crate::common::physical::open(&f.path);
    let entries = crate::common::physical::keys_in(&db, "secondary_indexes_v1");
    for piece in [
        "/signed_key/iffffffffffffffff/",
        "/signed_key/i0/",
        "/signed_key/n/",
        "/unsigned_key/uffffffffffffffff/",
        "/old_key/5b",
    ] {
        assert!(entries.iter().any(|k| k.contains(piece)), "{piece}");
    }
    assert_eq!(entries.len(), 7);
    drop(db);
    f.engine = Some(Engine::open(&f.path).unwrap());
    let mut s = f.session();
    assert_eq!(
        sql(&mut s, "SELECT i FROM t WHERE a=-1").rows,
        vec![vec![Cell::Int(1)]]
    );
    assert_eq!(
        s.execute(
            "INSERT INTO t VALUES (4,1,42,18446744073709551615)",
            &[],
            false
        )
        .unwrap_err()
        .code,
        1062
    );
    sql(&mut s, "DELETE FROM t WHERE i=1");
    sql(&mut s, "INSERT INTO t VALUES(4,1,42,18446744073709551615)");
    assert_eq!(
        sql(&mut s, "SELECT i FROM t WHERE b=18446744073709551615").rows,
        vec![vec![Cell::Int(4)]]
    );
}
