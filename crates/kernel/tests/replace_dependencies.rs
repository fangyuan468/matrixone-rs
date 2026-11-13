mod common;
use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};
use redb::{ReadableDatabase, ReadableTable, TableDefinition};

fn text(value: &str) -> Cell {
    Cell::Text(value.into())
}

fn version(f: &mut Fixture) -> u64 {
    f.engine.take();
    let db = redb::Database::open(f.path.join("mors.redb")).unwrap();
    let tx = db.begin_read().unwrap();
    tx.open_table(TableDefinition::<&str, u64>::new("format"))
        .unwrap()
        .get("version")
        .unwrap()
        .unwrap()
        .value()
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
    assert_eq!(version(&mut f), 62);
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
    assert_eq!(version(&mut f), 62);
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
    assert_eq!(version(&mut f), 1);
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
    assert_eq!(version(&mut f), 62);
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
    for q in [
        "SELECT '3' % 2",
        "SELECT '3'/TRUE",
        "SELECT '3'/1.2",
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
                tx.open_table(TableDefinition::<&str, u64>::new("format"))
                    .unwrap()
                    .insert("version", 61)
                    .unwrap();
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
        assert_eq!(version(&mut f), 62);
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
