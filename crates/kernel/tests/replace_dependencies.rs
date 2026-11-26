mod common;
#[path = "common/physical.rs"]
#[allow(dead_code)]
mod physical;
use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};
#[cfg(not(feature = "rocks-sql"))]
use redb::{ReadableTable, TableDefinition};

fn text(value: &str) -> Cell {
    Cell::Text(value.into())
}

fn version(f: &mut Fixture) -> u64 {
    f.engine.take();
    physical::format_version(&f.path)
}

#[test]
fn column_comments_roundtrip_reopen_and_follow_existing_alter_and_temporary_owners() {
    let mut f = Fixture::new();
    let mut s = f.session();
    sql(
        &mut s,
        "CREATE TABLE comments(id INT PRIMARY KEY, name VARCHAR(20) DEFAULT 'x' COMMENT '姓名\\\\''注')",
    );
    sql(&mut s, "INSERT INTO comments(id) VALUES(1)");
    let ddl = sql(&mut s, "SHOW CREATE TABLE comments").rows[0][1].clone();
    let Cell::Text(ddl) = ddl else { panic!() };
    assert!(ddl.contains("COMMENT '姓名\\\\''注'"), "{ddl}");
    sql(&mut s, &ddl.replace("`comments`", "`copied`"));
    assert_eq!(
        sql(&mut s, "SHOW FULL COLUMNS FROM copied").rows[1].last(),
        Some(&text("姓名\\'注"))
    );
    sql(&mut s, "CREATE VIEW comment_view AS SELECT * FROM comments");
    sql(
        &mut s,
        "ALTER TABLE comments ADD COLUMN phone VARCHAR(11) DEFAULT '123' COMMENT '电\\\\''话' FIRST",
    );
    assert!(matches!(
        &sql(&mut s, "SHOW CREATE TABLE comments").rows[0][1],
        Cell::Text(ddl) if ddl.contains("COMMENT '电\\\\''话'")
    ));
    sql(&mut s, "ALTER TABLE comments RENAME COLUMN name TO renamed");
    assert_eq!(
        sql(&mut s, "SHOW COLUMNS FROM comments").rows[0].last(),
        Some(&text("电\\'话"))
    );
    assert_eq!(
        sql(&mut s, "SHOW COLUMNS FROM comments").rows[2].last(),
        Some(&text("姓名\\'注"))
    );
    assert_eq!(
        sql(&mut s, "SHOW COLUMNS FROM comment_view").rows[0].last(),
        Some(&text(""))
    );
    sql(
        &mut s,
        "CREATE TEMPORARY TABLE comments(v TEXT COMMENT '临时')",
    );
    assert_eq!(
        sql(&mut s, "SHOW COLUMNS FROM comments").rows[0].last(),
        Some(&text("临时"))
    );
    let mut peer = f.session();
    assert_eq!(
        sql(&mut peer, "SHOW COLUMNS FROM comments").rows[0].last(),
        Some(&text("电\\'话"))
    );
    drop((s, peer));
    assert_eq!(version(&mut f), 67);
    f.engine = Some(Engine::open(&f.path).unwrap());
    let mut s = f.session();
    assert_eq!(
        sql(&mut s, "SHOW COLUMNS FROM comments").rows[0].last(),
        Some(&text("电\\'话"))
    );
    assert_eq!(
        sql(&mut s, "SHOW COLUMNS FROM comments").rows[2].last(),
        Some(&text("姓名\\'注"))
    );
    assert_eq!(
        sql(&mut s, "SELECT * FROM comments").rows,
        vec![vec![text("123"), Cell::Int(1), text("x")]]
    );
    sql(&mut s, "ALTER TABLE comments DROP COLUMN phone");
    assert_eq!(
        sql(&mut s, "SHOW COLUMNS FROM comments").rows[1].last(),
        Some(&text("姓名\\'注"))
    );
    sql(&mut s, "DROP TABLE copied");
    drop(s);
    assert_eq!(version(&mut f), 67);
}

#[test]
fn comment_limits_failures_rollbacks_and_noops_do_not_upgrade_storage() {
    let mut f = Fixture::new();
    let mut s = f.session();
    sql(&mut s, "CREATE TABLE existing(id INT COMMENT '')");
    let long = "你".repeat(1025);
    assert_eq!(
        s.execute(
            &format!("CREATE TABLE bad(v TEXT COMMENT '{long}')"),
            &[],
            false
        )
        .unwrap_err()
        .code,
        20301
    );
    assert!(
        s.execute(
            &format!("ALTER TABLE existing ADD COLUMN v TEXT COMMENT '{long}'"),
            &[],
            false
        )
        .is_err()
    );
    sql(
        &mut s,
        "CREATE TABLE IF NOT EXISTS existing(v TEXT COMMENT 'no-op')",
    );
    sql(&mut s, "BEGIN");
    sql(&mut s, "CREATE TABLE rolled(v TEXT COMMENT '回滚')");
    sql(
        &mut s,
        "ALTER TABLE existing ADD COLUMN c TEXT COMMENT '回滚'",
    );
    sql(&mut s, "ROLLBACK");
    assert!(s.execute("SHOW COLUMNS FROM rolled", &[], false).is_err());
    assert_eq!(sql(&mut s, "SHOW COLUMNS FROM existing").rows.len(), 1);
    sql(&mut s, "CREATE TEMPORARY TABLE tmp(v TEXT COMMENT '内存')");
    drop(s);
    assert_eq!(version(&mut f), 67);
    f.engine = Some(Engine::open(&f.path).unwrap());
    let mut s = f.session();
    sql(
        &mut s,
        &format!(
            "CREATE TABLE boundary(v TEXT COMMENT '{}')",
            "你".repeat(1024)
        ),
    );
    drop(s);
    assert_eq!(version(&mut f), 67);
}

#[test]
fn table_comments_roundtrip_catalogs_like_clone_ctas_alter_and_reopen() {
    let mut f = Fixture::new();
    let mut s = f.session();
    sql(
        &mut s,
        "CREATE TABLE table_comments(id INT PRIMARY KEY, note VARCHAR(20) COMMENT '列') ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COMMENT=' durable \\'表'",
    );
    let comment = " durable '表";
    let Cell::Text(ddl) = sql(&mut s, "SHOW CREATE TABLE table_comments")
        .rows
        .remove(0)
        .remove(1)
    else {
        panic!()
    };
    assert!(ddl.ends_with(") COMMENT=' durable ''表'"), "{ddl}");
    sql(&mut s, &ddl.replace("`table_comments`", "`rendered_copy`"));
    assert_eq!(
        sql(&mut s, "SELECT TABLE_COMMENT FROM information_schema.TABLES WHERE TABLE_SCHEMA='default' AND TABLE_NAME='table_comments'").rows,
        vec![vec![text(comment)]]
    );
    assert_eq!(
        sql(&mut s, "SELECT rel_comment FROM mo_catalog.mo_tables WHERE reldatabase='default' AND relname='table_comments'").rows,
        vec![vec![text(comment)]]
    );
    sql(&mut s, "CREATE TABLE liked LIKE table_comments");
    sql(&mut s, "CREATE TABLE cloned CLONE table_comments");
    sql(&mut s, "CREATE TABLE ctas AS SELECT * FROM table_comments");
    sql(
        &mut s,
        "CREATE TABLE ctas_commented COMMENT='explicit' AS SELECT * FROM table_comments",
    );
    assert_eq!(
        sql(&mut s, "SELECT TABLE_NAME,TABLE_COMMENT FROM information_schema.TABLES WHERE TABLE_SCHEMA='default' AND TABLE_NAME IN ('liked','cloned','ctas','ctas_commented','rendered_copy') ORDER BY TABLE_NAME").rows,
        vec![
            vec![text("cloned"), text(comment)],
            vec![text("ctas"), text("")],
            vec![text("ctas_commented"), text("explicit")],
            vec![text("liked"), text(comment)],
            vec![text("rendered_copy"), text(comment)],
        ]
    );
    sql(
        &mut s,
        "ALTER TABLE table_comments MODIFY COLUMN note VARCHAR(40) COMMENT '新列'",
    );
    assert_eq!(
        sql(&mut s, "SELECT TABLE_COMMENT FROM information_schema.TABLES WHERE TABLE_SCHEMA='default' AND TABLE_NAME='table_comments'").rows,
        vec![vec![text(comment)]]
    );
    drop(s);
    assert_eq!(version(&mut f), 76);
    f.engine = Some(Engine::open(&f.path).unwrap());
    let mut s = f.session();
    assert_eq!(
        sql(&mut s, "SELECT rel_comment,rel_createsql FROM mo_catalog.mo_tables WHERE reldatabase='default' AND relname='table_comments'").rows,
        vec![vec![text(comment), text(&ddl.replace("`rendered_copy`", "`table_comments`").replace("varchar(20)", "varchar(40)").replace("COMMENT '列'", "COMMENT '新列'"))]]
    );
}

#[test]
fn table_comment_limits_noops_and_rollback_do_not_upgrade_storage() {
    let mut f = Fixture::new();
    let mut s = f.session();
    sql(&mut s, "CREATE TABLE existing(id INT) COMMENT=''");
    sql(
        &mut s,
        "CREATE TABLE IF NOT EXISTS existing(id INT) COMMENT='no-op'",
    );
    for statement in [
        "CREATE TABLE wrong_engine(id INT) ENGINE=MyISAM",
        "CREATE TABLE wrong_engine(id INT) ENGINE=InnoDB(unbounded)",
    ] {
        let error = s.execute(statement, &[], false).unwrap_err();
        assert_eq!(error.code, 1235, "{statement}: {error:?}");
    }
    let error = s
        .execute(
            &format!("CREATE TABLE bad(id INT) COMMENT='{}'", "你".repeat(2049)),
            &[],
            false,
        )
        .unwrap_err();
    assert_eq!(error.code, 20301);
    assert!(
        error
            .message
            .contains("comment for field 'bad' is too long")
    );
    sql(&mut s, "BEGIN");
    sql(&mut s, "CREATE TABLE rolled(id INT) COMMENT='回滚'");
    sql(&mut s, "ROLLBACK");
    assert!(s.execute("SHOW CREATE TABLE rolled", &[], false).is_err());
    drop(s);
    assert_eq!(version(&mut f), 67);
    f.engine = Some(Engine::open(&f.path).unwrap());
    let mut s = f.session();
    sql(
        &mut s,
        &format!(
            "CREATE TABLE boundary(id INT) COMMENT='{}'",
            "你".repeat(2048)
        ),
    );
    drop(s);
    assert_eq!(version(&mut f), 76);
}

#[test]
fn table_comment_storage_rejects_early_versions_and_oversized_metadata() {
    for corruption in ["version", "length"] {
        let mut f = Fixture::new();
        let mut s = f.session();
        sql(&mut s, "CREATE TABLE commented(id INT) COMMENT='kept'");
        drop(s);
        f.engine.take();
        #[cfg(feature = "rocks-sql")]
        {
            let db = physical::open(&f.path);
            let key = physical::key("catalog_v1", b"default.commented");
            let mut schema: serde_json::Value =
                serde_json::from_slice(&db.get(&key).unwrap().unwrap()).unwrap();
            if corruption == "version" {
                db.put(physical::key("format", b"version"), 75u64.to_le_bytes())
                    .unwrap();
            } else {
                schema["comment"] = "你".repeat(2049).into();
                db.put(key, serde_json::to_vec(&schema).unwrap()).unwrap();
            }
        }
        #[cfg(not(feature = "rocks-sql"))]
        {
            let db = redb::Database::open(f.path.join("mors.redb")).unwrap();
            let tx = db.begin_write().unwrap();
            {
                let mut catalog = tx
                    .open_table(TableDefinition::<&str, &[u8]>::new("catalog_v1"))
                    .unwrap();
                let original = catalog
                    .get("default.commented")
                    .unwrap()
                    .unwrap()
                    .value()
                    .to_vec();
                let mut schema: serde_json::Value = serde_json::from_slice(&original).unwrap();
                if corruption == "version" {
                    tx.open_table(TableDefinition::<&str, u64>::new("format"))
                        .unwrap()
                        .insert("version", 75)
                        .unwrap();
                } else {
                    schema["comment"] = "你".repeat(2049).into();
                    catalog
                        .insert(
                            "default.commented",
                            serde_json::to_vec(&schema).unwrap().as_slice(),
                        )
                        .unwrap();
                }
            }
            tx.commit().unwrap();
            drop(db);
        }
        let error = match Engine::open(&f.path) {
            Ok(_) => panic!("accepted corrupt table comment metadata: {corruption}"),
            Err(error) => error,
        };
        let expected = if corruption == "version" {
            "table comment requires storage format v76"
        } else {
            "invalid persisted table comment length"
        };
        assert!(error.message.contains(expected), "{corruption}: {error:?}");
    }
}

#[test]
#[ignore = "requires MORS_OLD_BINARY pointing at the v75 reader"]
fn v75_reader_refuses_table_comment_metadata() {
    let mut f = Fixture::new();
    let mut s = f.session();
    sql(&mut s, "CREATE TABLE commented(id INT) COMMENT='durable'");
    drop(s);
    assert_eq!(version(&mut f), 76);
    let output = std::process::Command::new(std::env::var("MORS_OLD_BINARY").unwrap())
        .args([
            "serve",
            "--data",
            f.path.to_str().unwrap(),
            "--listen",
            "127.0.0.1:0",
            "--user",
            "fixture",
        ])
        .env("MORS_PASSWORD", "synthetic-test-only")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("unsupported storage format"));
}

#[test]
fn index_prefixes_enforce_composite_uniqueness_and_survive_ddl_replay_and_reopen() {
    let mut f = Fixture::new();
    let mut s = f.session();
    sql(
        &mut s,
        "CREATE TABLE prefix_keys(id INT PRIMARY KEY, workspace_id INT, target VARCHAR(512), note VARCHAR(32), UNIQUE KEY uk_target(workspace_id,target(3)), KEY ik_note(note(2)))",
    );
    sql(
        &mut s,
        "INSERT INTO prefix_keys VALUES(1,7,'甲乙丙丁','alpha-one'),(2,8,'甲乙丙丁','beta-one'),(3,7,'甲乙X','gamma-one')",
    );
    let duplicate = s
        .execute(
            "INSERT INTO prefix_keys VALUES(4,7,'甲乙丙X','delta-one')",
            &[],
            false,
        )
        .unwrap_err();
    assert_eq!(duplicate.code, 1062);
    assert_eq!(
        duplicate.message,
        "Duplicate entry '(7,甲乙丙)' for key '(workspace_id,target)'"
    );

    let Cell::Text(ddl) = sql(&mut s, "SHOW CREATE TABLE prefix_keys")
        .rows
        .remove(0)
        .remove(1)
    else {
        panic!()
    };
    assert!(
        ddl.contains("UNIQUE KEY `uk_target` (`workspace_id`,`target`(3))"),
        "{ddl}"
    );
    assert!(ddl.contains("KEY `ik_note` (`note`(2))"), "{ddl}");
    let shown = sql(&mut s, "SHOW INDEX FROM prefix_keys");
    let target = shown
        .rows
        .iter()
        .filter(|row| row[2] == text("uk_target"))
        .collect::<Vec<_>>();
    assert_eq!(target.len(), 2);
    assert_eq!(target[0][7], text("NULL"));
    assert_eq!(target[1][7], text("3"));
    assert_eq!(
        sql(&mut s, "SELECT column_name,sub_part FROM information_schema.statistics WHERE table_schema='default' AND table_name='prefix_keys' AND index_name='uk_target' ORDER BY seq_in_index").rows,
        vec![vec![text("workspace_id"), Cell::Null], vec![text("target"), Cell::Int(3)]]
    );

    sql(&mut s, "CREATE TABLE prefix_like LIKE prefix_keys");
    sql(&mut s, &ddl.replace("`prefix_keys`", "`prefix_rendered`"));
    for table in ["prefix_like", "prefix_rendered"] {
        assert!(
            matches!(&sql(&mut s, &format!("SHOW CREATE TABLE {table}")).rows[0][1], Cell::Text(ddl) if ddl.contains("`target`(3)"))
        );
        sql(
            &mut s,
            &format!("INSERT INTO {table} VALUES(1,7,'甲乙丙丁','alpha-one')"),
        );
        assert_eq!(
            s.execute(
                &format!("INSERT INTO {table} VALUES(2,7,'甲乙丙X','beta-one')"),
                &[],
                false,
            )
            .unwrap_err()
            .code,
            1062
        );
    }
    sql(&mut s, "CREATE TABLE prefix_clone CLONE prefix_keys");
    assert_eq!(
        sql(&mut s, "SELECT count(*) FROM prefix_clone").rows,
        vec![vec![Cell::Int(3)]]
    );
    assert_eq!(
        s.execute(
            "INSERT INTO prefix_clone VALUES(4,7,'甲乙丙X','delta-one')",
            &[],
            false,
        )
        .unwrap_err()
        .code,
        1062
    );

    sql(
        &mut s,
        "ALTER TABLE prefix_keys ADD UNIQUE KEY uk_note(note(4))",
    );
    assert_eq!(
        s.execute(
            "INSERT INTO prefix_keys VALUES(4,9,'other','alphabet')",
            &[],
            false,
        )
        .unwrap_err()
        .code,
        1062
    );
    drop(s);
    assert_eq!(version(&mut f), 76);
    f.engine = Some(Engine::open(&f.path).unwrap());
    let mut s = f.session();
    assert_eq!(
        s.execute(
            "INSERT INTO prefix_keys VALUES(4,7,'甲乙丙X','delta-one')",
            &[],
            false,
        )
        .unwrap_err()
        .code,
        1062
    );
}

#[test]
fn index_prefix_backfill_is_atomic_and_create_index_uses_the_same_key_projection() {
    let mut f = Fixture::new();
    let mut s = f.session();
    sql(
        &mut s,
        "CREATE TABLE backfill(id INT PRIMARY KEY,v VARCHAR(20))",
    );
    sql(
        &mut s,
        "INSERT INTO backfill VALUES(1,'abcdef'),(2,'abcXYZ')",
    );
    let duplicate = s
        .execute("CREATE UNIQUE INDEX uk_v ON backfill(v(3))", &[], false)
        .unwrap_err();
    assert_eq!(duplicate.code, 1062);
    assert_eq!(
        duplicate.message,
        "Duplicate entry 'abc' for key '__mo_index_idx_col'"
    );
    assert_eq!(sql(&mut s, "SHOW INDEX FROM backfill").rows.len(), 1);
    sql(&mut s, "DELETE FROM backfill WHERE id=2");
    sql(&mut s, "BEGIN");
    sql(&mut s, "CREATE UNIQUE INDEX uk_v ON backfill(v(3))");
    sql(&mut s, "ROLLBACK");
    assert_eq!(sql(&mut s, "SHOW INDEX FROM backfill").rows.len(), 1);
    sql(
        &mut s,
        "CREATE UNIQUE INDEX uk_v USING BTREE ON backfill(v(3))",
    );
    assert_eq!(
        s.execute("INSERT INTO backfill VALUES(3,'abcXYZ')", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    sql(&mut s, "INSERT INTO backfill VALUES(3,'abdXYZ')");
    drop(s);
    assert_eq!(version(&mut f), 76);
    f.engine = Some(Engine::open(&f.path).unwrap());
    let mut s = f.session();
    assert_eq!(
        s.execute("INSERT INTO backfill VALUES(4,'abcXYZ')", &[], false)
            .unwrap_err()
            .code,
        1062
    );
}

#[test]
fn invalid_or_rolled_back_index_prefixes_do_not_upgrade_storage() {
    let mut f = Fixture::new();
    let mut s = f.session();
    for statement in [
        "CREATE TABLE bad(id INT,n INT,UNIQUE KEY uk(n(2)))",
        "CREATE TABLE bad(id INT,v VARCHAR(20),UNIQUE KEY uk(v(0)))",
        "CREATE TABLE bad(id INT,v VARCHAR(20),UNIQUE KEY uk(v(21)))",
        "CREATE TABLE bad(id INT,v TEXT,UNIQUE KEY uk(v(3)))",
    ] {
        assert!(s.execute(statement, &[], false).is_err(), "{statement}");
    }
    sql(&mut s, "BEGIN");
    sql(
        &mut s,
        "CREATE TABLE rolled(id INT,v VARCHAR(20),UNIQUE KEY uk(v(3)))",
    );
    sql(&mut s, "ROLLBACK");
    assert!(s.execute("SHOW CREATE TABLE rolled", &[], false).is_err());
    drop(s);
    assert_eq!(version(&mut f), 1);
}

#[test]
fn index_prefix_storage_rejects_early_versions_and_invalid_metadata() {
    for corruption in ["version", "length"] {
        let mut f = Fixture::new();
        let mut s = f.session();
        sql(
            &mut s,
            "CREATE TABLE prefixed(id INT,v VARCHAR(20),UNIQUE KEY uk(v(3)))",
        );
        drop(s);
        f.engine.take();
        #[cfg(feature = "rocks-sql")]
        {
            let db = physical::open(&f.path);
            let key = physical::key("catalog_v1", b"default.prefixed");
            let mut schema: serde_json::Value =
                serde_json::from_slice(&db.get(&key).unwrap().unwrap()).unwrap();
            if corruption == "version" {
                db.put(physical::key("format", b"version"), 75u64.to_le_bytes())
                    .unwrap();
            } else {
                schema["indexes"][0]["prefix_lengths"][0] = 0.into();
                db.put(key, serde_json::to_vec(&schema).unwrap()).unwrap();
            }
        }
        #[cfg(not(feature = "rocks-sql"))]
        {
            let db = redb::Database::open(f.path.join("mors.redb")).unwrap();
            let tx = db.begin_write().unwrap();
            {
                let mut catalog = tx
                    .open_table(TableDefinition::<&str, &[u8]>::new("catalog_v1"))
                    .unwrap();
                let original = catalog
                    .get("default.prefixed")
                    .unwrap()
                    .unwrap()
                    .value()
                    .to_vec();
                let mut schema: serde_json::Value = serde_json::from_slice(&original).unwrap();
                if corruption == "version" {
                    tx.open_table(TableDefinition::<&str, u64>::new("format"))
                        .unwrap()
                        .insert("version", 75)
                        .unwrap();
                } else {
                    schema["indexes"][0]["prefix_lengths"][0] = 0.into();
                    catalog
                        .insert(
                            "default.prefixed",
                            serde_json::to_vec(&schema).unwrap().as_slice(),
                        )
                        .unwrap();
                }
            }
            tx.commit().unwrap();
            drop(db);
        }
        let error = match Engine::open(&f.path) {
            Ok(_) => panic!("accepted corrupt index prefix metadata: {corruption}"),
            Err(error) => error,
        };
        let expected = if corruption == "version" {
            "index prefix requires storage format v76"
        } else {
            "invalid persisted secondary index options"
        };
        assert!(error.message.contains(expected), "{corruption}: {error:?}");
    }
}

#[test]
fn text_division_reuses_double_conversion_nulls_and_atomic_writes() {
    let f = Fixture::new();
    let mut s = f.session();
    assert_eq!(sql(&mut s,"SELECT REPLACE(NULL,NULL,'')/2,REPLACE('15','1','2')/2,'-7' DIV 2,'invalid'/2,2/'invalid',18446744073709551615/'2'").rows,
        vec![vec![Cell::Null,Cell::Float(12.5),Cell::Int(-3),Cell::Float(0.0),Cell::Null,Cell::Float(u64::MAX as f64/2.0)]]);
    sql(
        &mut s,
        "CREATE TABLE division_values(id INT PRIMARY KEY,s VARCHAR(20),v DOUBLE)",
    );
    sql(
        &mut s,
        "INSERT INTO division_values VALUES(1,'2',10),(2,'0',20)",
    );
    assert_eq!(
        s.execute("UPDATE division_values SET v=10/s", &[], false)
            .unwrap_err()
            .code,
        1365
    );
    assert_eq!(
        sql(&mut s, "SELECT v FROM division_values ORDER BY id").rows,
        vec![vec![Cell::Float(10.0)], vec![Cell::Float(20.0)]]
    );
    let query = "SELECT REPLACE(?, 'a','')/2,? DIV 2";
    assert_eq!(s.execute(query, &[], true).unwrap().parameters, 2);
    assert_eq!(
        s.execute(query, &[text("8a"), text("9")], false)
            .unwrap()
            .rows,
        vec![vec![Cell::Float(4.0), Cell::Int(4)]]
    );
    assert_eq!(
        sql(&mut s, "SELECT '3'/1.2").rows,
        vec![vec![Cell::Float(2.5)]]
    );
    for q in [
        "SELECT '3'/TRUE",
        "CREATE VIEW forbidden AS SELECT s/2 FROM division_values",
    ] {
        assert!(s.execute(q, &[], false).is_err(), "{q}");
    }
}

#[test]
fn extract_preserves_overload_metadata_format_nulls_and_time_zone() {
    let f = Fixture::new();
    let mut s = f.session();
    let result = sql(
        &mut s,
        "SELECT EXTRACT(MONTH FROM DATE '2024-02-29'),EXTRACT(MONTH FROM '2024-02-29'),EXTRACT(YEAR_MONTH FROM DATE '2024-02-29'),EXTRACT(YEAR_MONTH FROM '2024-02-29'),EXTRACT(WEEK FROM '2021-01-01'),EXTRACT(DAY_MICROSECOND FROM '2024-02-29 01:02:03.123456'),EXTRACT(MINUTE_SECOND FROM TIME '30:02:03'),EXTRACT(HOUR FROM TIME '30:02:03'),EXTRACT(YEAR FROM NULL),EXTRACT(YEAR FROM '')",
    );
    assert_eq!(
        result.rows,
        vec![vec![
            Cell::Int(2),
            text("02"),
            Cell::Int(202402),
            text("2024 02"),
            text("53"),
            text("29  1:02:03.123456"),
            text(" 2 3"),
            text("30"),
            Cell::Null,
            text("")
        ]]
    );
    assert_eq!(result.columns[0].kind, "uint32");
    assert_eq!(result.columns[1].kind, "varchar");
    assert_eq!(result.columns[1].name, "extract(month, 2024-02-29)");
    sql(&mut s, "SET time_zone='+08:00'");
    sql(
        &mut s,
        "CREATE TABLE extraction(id INT PRIMARY KEY,t TIMESTAMP(6),v VARCHAR(4))",
    );
    sql(
        &mut s,
        "INSERT INTO extraction VALUES(1,'2024-03-01 01:02:03.123456',NULL),(2,NULL,NULL)",
    );
    sql(&mut s, "SET time_zone='+00:00'");
    assert_eq!(sql(&mut s,"SELECT EXTRACT(MONTH FROM t),EXTRACT(YEAR FROM REPLACE(t,'2024','2124')),EXTRACT(MICROSECOND FROM t) FROM extraction ORDER BY id").rows,
        vec![vec![text("02"),text("2124"),text("123456")],vec![Cell::Null,Cell::Null,Cell::Null]]);
    sql(&mut s, "UPDATE extraction SET v=EXTRACT(YEAR FROM t)");
    assert_eq!(
        sql(&mut s, "SELECT MAX(EXTRACT(MONTH FROM t)) FROM extraction").rows,
        vec![vec![text("02")]]
    );
    let q = "SELECT EXTRACT(MONTH FROM ?)";
    assert_eq!(s.execute(q, &[], true).unwrap().columns[0].kind, "varchar");
    assert_eq!(
        s.execute(q, &[text("2024-02-29")], false).unwrap().rows,
        vec![vec![text("02")]]
    );
    for q in [
        "SELECT EXTRACT(YEAR FROM 'bad')",
        "SELECT EXTRACT(HOUR FROM DATE '2024-01-01')",
        "SELECT EXTRACT(YEAR FROM TIME '01:02:03')",
        "SELECT EXTRACT(EPOCH FROM '2024-01-01')",
        "SET @v=EXTRACT(EPOCH FROM '2024-01-01')",
        "CREATE VIEW forbidden AS SELECT EXTRACT(YEAR FROM t) FROM extraction",
    ] {
        assert!(s.execute(q, &[], false).is_err(), "{q}");
    }
}

#[test]
fn comment_catalog_rejects_forged_version_and_oversized_persisted_metadata() {
    for oversized in [false, true] {
        let mut f = Fixture::new();
        let mut s = f.session();
        sql(&mut s, "CREATE TABLE c(v TEXT COMMENT 'persisted')");
        drop(s);
        f.engine.take();
        #[cfg(feature = "rocks-sql")]
        if oversized {
            let db = physical::open(&f.path);
            let keys = physical::keys_in(&db, "catalog_v1");
            assert_eq!(keys.len(), 1);
            let key = physical::key("catalog_v1", keys[0].as_bytes());
            let mut data: serde_json::Value =
                serde_json::from_slice(&db.get(&key).unwrap().unwrap()).unwrap();
            data["fields"][0]["comment"] = serde_json::Value::String("x".repeat(1025));
            db.put(key, serde_json::to_vec(&data).unwrap()).unwrap();
        } else {
            physical::downgrade_v67_metadata(&f.path, 61);
        }
        #[cfg(not(feature = "rocks-sql"))]
        {
            let db = redb::Database::open(f.path.join("mors.redb")).unwrap();
            let tx = db.begin_write().unwrap();
            if oversized {
                let mut catalog = tx
                    .open_table(TableDefinition::<&str, &[u8]>::new("catalog_v1"))
                    .unwrap();
                let (key, data) = {
                    let mut it = catalog.iter().unwrap();
                    let (key, data) = it.next().unwrap().unwrap();
                    (key.value().to_owned(), data.value().to_vec())
                };
                let mut data: serde_json::Value = serde_json::from_slice(&data).unwrap();
                data["fields"][0]["comment"] = serde_json::Value::String("x".repeat(1025));
                catalog
                    .insert(key.as_str(), serde_json::to_vec(&data).unwrap().as_slice())
                    .unwrap();
            } else {
                common::downgrade_v67_metadata(&tx, 61);
            }
            tx.commit().unwrap();
        }
        assert!(Engine::open(&f.path).is_err());
    }
}

#[test]
#[ignore = "requires MORS_V61_BINARY pointing at the frozen v61 reader"]
fn v61_reader_refuses_column_comments_created_or_added() {
    for statement in [
        "CREATE TABLE c(v TEXT COMMENT '姓名')",
        "CREATE TABLE c(id INT); ALTER TABLE c ADD COLUMN v TEXT COMMENT '电话'",
    ] {
        let mut f = Fixture::new();
        let mut s = f.session();
        for q in statement.split(';') {
            sql(&mut s, q);
        }
        drop(s);
        assert_eq!(version(&mut f), 67);
        let out = std::process::Command::new(std::env::var("MORS_V61_BINARY").unwrap())
            .args([
                "serve",
                "--data",
                f.path.to_str().unwrap(),
                "--listen",
                "127.0.0.1:0",
                "--user",
                "fixture",
            ])
            .env("MORS_PASSWORD", "synthetic-test-only")
            .output()
            .unwrap();
        assert!(!out.status.success());
        assert!(String::from_utf8_lossy(&out.stderr).contains("unsupported storage format"));
    }
}
