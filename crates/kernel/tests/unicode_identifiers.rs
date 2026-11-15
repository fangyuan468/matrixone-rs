mod common;

use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};
use redb::{ReadableDatabase, ReadableTable, TableDefinition};

fn version(fixture: &mut Fixture) -> u64 {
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
fn unicode_names_bind_in_writes_joins_groups_subqueries_and_prepared_results() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    for statement in [
        "CREATE DATABASE `ＤＢ`",
        "USE `ｄｂ`",
        "CREATE TABLE `Ｔ１` (`Ｃ１` INT PRIMARY KEY, `姓名` VARCHAR(30), INDEX `索引`(`姓名`))",
        "INSERT INTO `ｔ１`(`ｃ１`,`姓名`) VALUES(1,'你好'),(2,'世界')",
        "UPDATE `Ｔ１` AS `别名` SET `别名`.`Ｃ１`=3 WHERE `别名`.`Ｃ１`=2",
    ] {
        sql(&mut s, statement);
    }
    for query in [
        "SELECT REVERSE(`Ｃ１`),REVERSE(`姓名`) FROM `Ｔ１` WHERE `Ｃ１`=1",
        "SELECT REVERSE(`Ａ`.`Ｃ１`),REVERSE(`Ａ`.`姓名`) FROM `Ｔ１` AS `ａ` WHERE `ａ`.`Ｃ１`=1",
        "SELECT REVERSE(`Ａ`.`Ｃ１`),REVERSE(`Ｂ`.`姓名`) FROM `Ｔ１` AS `ａ` JOIN `Ｔ１` AS `ｂ` ON `Ａ`.`Ｃ１`=`Ｂ`.`Ｃ１` WHERE `Ａ`.`Ｃ１`=1",
        "SELECT REVERSE(`Ｃ１`),REVERSE(`姓名`) FROM `Ｔ１` WHERE `Ｃ１`=(SELECT `Ｃ１` FROM `Ｔ１` WHERE `Ｃ１`=1)",
    ] {
        assert_eq!(
            sql(&mut s, query).rows,
            vec![vec![Cell::Text("1".into()), Cell::Text("好你".into())]],
            "{query}"
        );
    }
    assert_eq!(sql(&mut s,"SELECT `Ｃ１` AS `Ｋ`,COUNT(*) FROM `Ｔ１` GROUP BY `ｃ１` HAVING `ｃ１`>0 ORDER BY `ｋ` DESC").rows,vec![vec![Cell::Int(3),Cell::Int(1)],vec![Cell::Int(1),Cell::Int(1)]]);
    for prepared in [false, true] {
        let r = s
            .execute(
                "SELECT `Ｃ１` AS `原值`,REVERSE(`姓名`) FROM `Ｔ１` WHERE `ｃ１`=1",
                &[],
                prepared,
            )
            .unwrap();
        assert_eq!(r.columns[0].name, "原值");
        if !prepared {
            assert_eq!(r.rows, vec![vec![Cell::Int(1), Cell::Text("好你".into())]]);
        }
    }
    sql(&mut s, "DELETE FROM `Ｔ１` AS `Ａ` WHERE `ａ`.`Ｃ１`=3");
    assert_eq!(
        sql(&mut s, "SELECT COUNT(*) FROM `Ｔ１`").rows,
        vec![vec![Cell::Int(1)]]
    );
}

#[test]
fn simple_case_collisions_length_and_separator_boundaries_are_explicit() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    for (original, lower) in [("Ｔ", "ｔ"), ("İ", "i"), ("ΟΣ", "οσ")] {
        sql(&mut s, &format!("CREATE TABLE `{original}`(`Ｃ` INT)"));
        sql(&mut s, &format!("INSERT INTO `{lower}` VALUES(7)"));
        assert_eq!(
            sql(&mut s, &format!("SELECT `ｃ` FROM `{lower}`")).rows,
            vec![vec![Cell::Int(7)]]
        );
        assert_eq!(
            s.execute(&format!("CREATE TABLE `{lower}`(i INT)"), &[], false)
                .unwrap_err()
                .code,
            1050
        );
    }
    assert_eq!(
        s.execute("CREATE TABLE dup(`Ｃ` INT,`ｃ` INT)", &[], false)
            .unwrap_err()
            .code,
        1060
    );
    assert!(
        s.execute(
            "SELECT * FROM `Ｔ` AS `Ａ` JOIN `İ` AS `ａ` ON true",
            &[],
            false
        )
        .is_err()
    );
    let max = "名".repeat(64);
    sql(&mut s, &format!("CREATE TABLE `{max}`(i INT)"));
    assert!(
        s.execute(&format!("CREATE TABLE `{}名`(i INT)", max), &[], false)
            .is_err()
    );
    for name in ["名.字", "名/字", "名 空", "名@字", "名:字", "名\u{1}字"] {
        assert!(
            s.execute(&format!("CREATE DATABASE `{name}`"), &[], false)
                .is_err(),
            "{name:?}"
        );
    }
    // No compatibility normalization: fullwidth ASCII and composed/decomposed
    // names are distinct keys, despite their appearance.
    for name in ["A", "é", "e\u{301}"] {
        sql(&mut s, &format!("CREATE TABLE `{name}`(i INT)"));
    }
}

#[test]
fn each_persisted_name_kind_upgrades_and_reopens() {
    for (setup, query) in [
        (
            vec![
                "CREATE DATABASE `库`",
                "CREATE TABLE `库`.t(i INT)",
                "INSERT INTO `库`.t VALUES(1)",
            ],
            "SELECT i FROM `库`.t",
        ),
        (
            vec!["CREATE TABLE `表`(i INT)", "INSERT INTO `表` VALUES(1)"],
            "SELECT i FROM `表`",
        ),
        (
            vec!["CREATE TABLE t(`列` INT)", "INSERT INTO t VALUES(1)"],
            "SELECT `列` FROM t",
        ),
        (
            vec![
                "CREATE TABLE t(i INT)",
                "INSERT INTO t VALUES(1)",
                "ALTER TABLE t ADD COLUMN `列` INT DEFAULT 1",
            ],
            "SELECT `列` FROM t",
        ),
        (
            vec![
                "CREATE TABLE t(i INT)",
                "INSERT INTO t VALUES(1)",
                "ALTER TABLE t RENAME COLUMN i TO `列`",
            ],
            "SELECT `列` FROM t",
        ),
        (
            vec![
                "CREATE TABLE t(i INT,INDEX `索引`(i))",
                "INSERT INTO t VALUES(1)",
            ],
            "SELECT i FROM t",
        ),
        (
            vec![
                "CREATE TABLE t(i INT)",
                "INSERT INTO t VALUES(1)",
                "CREATE UNIQUE INDEX `索引` ON t(i)",
            ],
            "SELECT i FROM t",
        ),
        (
            vec![
                "CREATE TABLE t(i INT)",
                "INSERT INTO t VALUES(1)",
                "CREATE VIEW `视图` AS SELECT i FROM t",
            ],
            "SELECT i FROM `视图`",
        ),
        (
            vec![
                "CREATE TABLE t(i INT)",
                "INSERT INTO t VALUES(1)",
                "CREATE VIEW v AS SELECT i AS `列` FROM t",
            ],
            "SELECT `列` FROM v",
        ),
    ] {
        let mut f = Fixture::new();
        let mut s = f.session();
        for statement in setup {
            sql(&mut s, statement);
        }
        assert_eq!(sql(&mut s, query).rows, vec![vec![Cell::Int(1)]]);
        drop(s);
        assert_eq!(version(&mut f), 67);
        f.engine = Some(Engine::open(&f.path).unwrap());
        assert_eq!(sql(&mut f.session(), query).rows, vec![vec![Cell::Int(1)]]);
    }
}

#[test]
fn failed_noop_rolled_back_and_temporary_names_do_not_upgrade_durable_storage() {
    let mut f = Fixture::new();
    let mut s = f.session();
    sql(&mut s, "CREATE TABLE t(i INT)");
    sql(&mut s, "CREATE TABLE IF NOT EXISTS t(`列` INT)");
    for statement in [
        "CREATE TABLE bad(`列` INT,`列` INT)",
        "ALTER TABLE t RENAME COLUMN missing TO `列`",
        "CREATE UNIQUE INDEX `索引` ON t(missing)",
    ] {
        assert!(s.execute(statement, &[], false).is_err());
    }
    sql(&mut s, "BEGIN");
    sql(&mut s, "CREATE TABLE `回滚`(i INT)");
    sql(&mut s, "ROLLBACK");
    sql(&mut s, "BEGIN");
    sql(&mut s, "ALTER TABLE t ADD COLUMN `回滚` INT");
    sql(&mut s, "ROLLBACK");
    sql(&mut s, "CREATE TEMPORARY TABLE `临时`(`列` INT)");
    sql(&mut s, "INSERT INTO `临时` VALUES(1)");
    assert_eq!(
        sql(&mut s, "SELECT `列` FROM `临时`").rows,
        vec![vec![Cell::Int(1)]]
    );
    drop(s);
    assert_eq!(version(&mut f), 67);
}

#[test]
fn tenant_names_grants_ownership_and_adjacent_cleanup_survive_restart() {
    let mut f = Fixture::new();
    let engine = f.engine.as_ref().unwrap();
    sql(
        &mut engine.session(),
        "CREATE ACCOUNT tenant ADMIN_NAME admin IDENTIFIED BY 'synthetic'",
    );
    for tenant in [0, 1] {
        let mut s = if tenant == 0 {
            engine.session()
        } else {
            engine.session_for_tenant(tenant).unwrap()
        };
        for db in ["库", "库甲"] {
            sql(&mut s, &format!("CREATE DATABASE `{db}`"));
            for table in ["表", "表甲"] {
                sql(
                    &mut s,
                    &format!("CREATE TABLE `{db}`.`{table}`(i INT PRIMARY KEY)"),
                );
                sql(
                    &mut s,
                    &format!("INSERT INTO `{db}`.`{table}` VALUES({})", tenant + 10),
                );
            }
        }
        for statement in [
            "CREATE ROLE reader",
            "CREATE USER r IDENTIFIED BY 'synthetic' DEFAULT ROLE reader",
            "GRANT SELECT ON TABLE `库甲`.`表甲` TO reader",
            "GRANT CREATE DATABASE ON ACCOUNT * TO reader",
            "CREATE VIEW `库甲`.`视图` AS SELECT i FROM `库甲`.`表甲`",
            "GRANT SELECT ON VIEW `库甲`.`视图` TO reader",
            "GRANT SHOW TABLES ON DATABASE `库甲` TO reader",
        ] {
            sql(&mut s, statement);
        }
        let identity = engine
            .internal_account_user(if tenant == 0 { "sys" } else { "tenant" }, "r", None)
            .unwrap()
            .unwrap()
            .session;
        let mut reader = engine.session_for_user(identity).unwrap();
        sql(&mut reader, "CREATE DATABASE `自有`");
    }
    // Both tenant catalogs contain grants and ownership records for UTF-8 names.
    let identity = engine
        .internal_account_user("sys", "r", None)
        .unwrap()
        .unwrap()
        .session;
    let mut r = engine.session_for_user(identity).unwrap();
    sql(&mut r, "CREATE TABLE `自有`.`表`(i INT)");
    drop(r);
    f.engine.take();
    f.engine = Some(Engine::open(&f.path).unwrap());
    let engine = f.engine.as_ref().unwrap();
    let identity = engine
        .internal_account_user("sys", "r", None)
        .unwrap()
        .unwrap()
        .session;
    let mut r = engine.session_for_user(identity).unwrap();
    assert_eq!(
        sql(&mut r, "SELECT i FROM `库甲`.`视图`").rows,
        vec![vec![Cell::Int(10)]]
    );
    assert!(r.execute("SELECT i FROM `库`.`表甲`", &[], false).is_err());
    let mut root = engine.session();
    sql(&mut root, "DROP DATABASE `库`");
    sql(&mut root, "DROP TABLE `库甲`.`表`");
    assert_eq!(
        sql(&mut r, "SELECT i FROM `库甲`.`表甲`").rows,
        vec![vec![Cell::Int(10)]]
    );
    let mut other = engine.session_for_tenant(1).unwrap();
    assert_eq!(
        sql(&mut other, "SELECT i FROM `库`.`表`").rows,
        vec![vec![Cell::Int(11)]]
    );
    sql(&mut root, "DROP VIEW `库甲`.`视图`");
    sql(&mut root, "DROP TABLE `库甲`.`表甲`");
    sql(&mut root, "CREATE TABLE `库甲`.`表甲`(i INT)");
    assert!(
        r.execute("SELECT i FROM `库甲`.`表甲`", &[], false)
            .is_err()
    );
}

#[test]
#[ignore = "requires MORS_V62_BINARY pointing at the frozen v62 reader"]
fn v62_reader_refuses_unicode_name_format() {
    for statement in [
        "CREATE DATABASE `库`",
        "CREATE TABLE `表`(i INT)",
        "CREATE TABLE t(`列` INT)",
        "CREATE TABLE t(i INT,INDEX `索引`(i))",
    ] {
        let mut f = Fixture::new();
        sql(&mut f.session(), statement);
        f.engine.take();
        let output = std::process::Command::new(std::env::var("MORS_V62_BINARY").unwrap())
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
}

#[test]
fn persisted_unicode_metadata_cannot_be_opened_under_a_forged_older_version() {
    for statement in [
        "CREATE DATABASE `库`",
        "CREATE TABLE `表`(i INT)",
        "CREATE TABLE t(`列` INT)",
        "CREATE TABLE t(i INT,INDEX `索引`(i))",
    ] {
        let mut f = Fixture::new();
        sql(&mut f.session(), statement);
        f.engine.take();
        {
            let db = redb::Database::open(f.path.join("mors.redb")).unwrap();
            let tx = db.begin_write().unwrap();
            let catalog = TableDefinition::<&str, &[u8]>::new("catalog_v1");
            let entries = tx
                .open_table(catalog)
                .unwrap()
                .iter()
                .unwrap()
                .map(|entry| {
                    let (key, value) = entry.unwrap();
                    (key.value().to_owned(), value.value().to_vec())
                })
                .collect::<Vec<_>>();
            let mut table = tx.open_table(catalog).unwrap();
            for (key, value) in entries {
                let mut schema: serde_json::Value = serde_json::from_slice(&value).unwrap();
                schema.as_object_mut().unwrap().remove("created_time");
                table
                    .insert(
                        key.as_str(),
                        serde_json::to_vec(&schema).unwrap().as_slice(),
                    )
                    .unwrap();
            }
            drop(table);
            tx.open_table(TableDefinition::<&str, u64>::new("format"))
                .unwrap()
                .insert("version", 62)
                .unwrap();
            tx.commit().unwrap();
        }
        match Engine::open(&f.path) {
            Ok(_) => panic!("forged version opened: {statement}"),
            Err(e) => assert!(e.message.contains("requires storage format v63"), "{e:?}"),
        }
    }
}
