use crate::engine::Engine;
use std::{
    fs,
    path::Path,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

fn sql(session: &mut crate::engine::Session, statement: &str) {
    session.execute(statement, &[], false).unwrap();
}

#[test]
#[ignore = "subprocess fixture for the parent fault-injection test"]
fn fault_child() {
    let path = std::env::var("MORS_TEST_OWNERSHIP_PATH").expect("missing parent test fixture");
    let engine = Engine::open(Path::new(&path)).unwrap();
    let identity = engine
        .internal_account_user("a", "u", None)
        .unwrap()
        .unwrap()
        .session;
    let mut user = engine.session_for_user(identity).unwrap();
    if std::env::var("MORS_TEST_OWNERSHIP_OBJECT").as_deref() == Ok("invoker_view") {
        sql(&mut user, "SET view_security_type = 'INVOKER'");
    }
    if std::env::var("MORS_TEST_OWNERSHIP_OBJECT").as_deref() == Ok("timestamp_table") {
        sql(&mut user, "SET time_zone='+08:00'");
    }
    let statement = match std::env::var("MORS_TEST_OWNERSHIP_OBJECT").as_deref() {
        Ok("table") => "CREATE TABLE mine.t(id INT)",
        Ok("narrow_table") => "CREATE TABLE mine.t(id TINYINT)",
        Ok("uint32_table") => "CREATE TABLE mine.t(id INT UNSIGNED)",
        Ok("char_table") => "CREATE TABLE mine.t(id CHAR(3))",
        Ok("decimal_table") => "CREATE TABLE mine.t(id DECIMAL(65,30))",
        Ok("date_table") => "CREATE TABLE mine.t(id DATE)",
        Ok("datetime_table") => "CREATE TABLE mine.t(id DATETIME(3))",
        Ok("time_table") => "CREATE TABLE mine.t(id TIME(3) DEFAULT '-12:34:56.1235')",
        Ok("timestamp_table") => {
            "CREATE TABLE mine.t(id TIMESTAMP(3) DEFAULT '2024-01-01 12:00:00')"
        }
        Ok("on_update_table") => {
            "CREATE TABLE mine.t(id INT, updated DATETIME ON UPDATE CURRENT_TIMESTAMP)"
        }
        Ok("default_table") => "CREATE TABLE mine.t(id INT NOT NULL DEFAULT 9)",
        Ok("date_view") => {
            "CREATE VIEW mine.v AS SELECT CAST('2024-02-29' AS DATE) AS id FROM mine.t"
        }
        Ok("datetime_view") => {
            "CREATE VIEW mine.v AS SELECT CAST('2024-02-29' AS DATETIME(3)) AS id FROM mine.t"
        }
        Ok("time_view") => {
            "CREATE VIEW mine.v AS SELECT CAST('-12:34:56.1235' AS TIME(3)) AS id FROM mine.t"
        }
        Ok("hyphen_database") => "CREATE DATABASE `owned-x`",
        Ok("hyphen_table") => "CREATE TABLE mine.`t-x`(id INT)",
        Ok("hyphen_column") => "CREATE TABLE mine.t(`i-d` INT)",
        Ok("hyphen_view") => "CREATE VIEW mine.`v-x` AS SELECT id FROM mine.t",
        Ok("hyphen_view_alias") => "CREATE VIEW mine.v AS SELECT id AS `i-d` FROM mine.t",
        Ok("drop_table") => "DROP TABLE mine.t",
        Ok("drop_database") => "DROP DATABASE mine",
        Ok("view" | "invoker_view") => "CREATE VIEW mine.v AS SELECT id FROM mine.t",
        Ok("drop_view") => "DROP VIEW mine.v",
        _ => "CREATE DATABASE owned",
    };
    assert!(user.execute(statement, &[], false).is_err());
}

#[test]
fn ownership_creation_survives_faults_and_crashes_atomically() {
    let exe = std::env::current_exe().unwrap();
    for object in [
        "database",
        "table",
        "narrow_table",
        "uint32_table",
        "char_table",
        "decimal_table",
        "date_table",
        "date_view",
        "datetime_table",
        "time_table",
        "time_view",
        "timestamp_table",
        "on_update_table",
        "default_table",
        "datetime_view",
        "hyphen_database",
        "hyphen_table",
        "hyphen_column",
        "hyphen_view",
        "hyphen_view_alias",
        "drop_database",
        "drop_table",
        "view",
        "invoker_view",
        "drop_view",
    ] {
        let stages: &[&str] = if object == "drop_database" {
            &[
                "cleanup_rows_removed",
                "cleanup_indexes_removed",
                "database_grants_removed",
                "before_commit",
                "after_commit",
            ]
        } else if object == "drop_table" {
            &[
                "cleanup_rows_removed",
                "cleanup_indexes_removed",
                "table_grants_removed",
                "before_commit",
                "after_commit",
            ]
        } else if object == "drop_view" {
            &["view_grants_removed", "before_commit", "after_commit"]
        } else if object == "time_view" {
            &[
                "index_table_created",
                "index_format_written",
                "view_catalog_written",
                "view_definition_written",
                "before_owner",
                "after_owner",
                "before_commit",
                "after_commit",
            ]
        } else if object == "time_table" {
            &[
                "index_table_created",
                "index_format_written",
                "before_owner",
                "after_owner",
                "before_commit",
                "after_commit",
            ]
        } else if matches!(
            object,
            "view"
                | "invoker_view"
                | "hyphen_view"
                | "hyphen_view_alias"
                | "date_view"
                | "datetime_view"
                | "time_view"
        ) {
            &[
                "view_catalog_written",
                "view_definition_written",
                "before_owner",
                "after_owner",
                "before_commit",
                "after_commit",
            ]
        } else {
            &[
                "before_owner",
                "after_owner",
                "before_commit",
                "after_commit",
            ]
        };
        for &stage in stages {
            for mode in ["fail", "crash"] {
                let path = std::env::temp_dir().join(format!(
                    "mors-owner-{}-{object}-{stage}-{mode}",
                    std::process::id()
                ));
                fs::create_dir(&path).unwrap();
                let engine = Engine::open(&path).unwrap();
                let mut sys = engine.session();
                sql(
                    &mut sys,
                    "CREATE ACCOUNT a ADMIN_NAME admin IDENTIFIED BY 'synthetic'",
                );
                let tenant = engine
                    .internal_account_admin("a", "admin")
                    .unwrap()
                    .unwrap()
                    .tenant;
                let mut admin = engine.session_for_tenant(tenant).unwrap();
                for stmt in [
                    "CREATE ROLE r",
                    "GRANT CREATE DATABASE ON ACCOUNT * TO r",
                    "CREATE USER u IDENTIFIED BY 'synthetic' DEFAULT ROLE r",
                ] {
                    sql(&mut admin, stmt);
                }
                let identity = engine
                    .internal_account_user("a", "u", None)
                    .unwrap()
                    .unwrap()
                    .session;
                let mut user = engine.session_for_user(identity).unwrap();
                if object == "table"
                    || object == "narrow_table"
                    || object == "uint32_table"
                    || object == "char_table"
                    || object == "decimal_table"
                    || object == "date_table"
                    || object == "date_view"
                    || object == "datetime_table"
                    || object == "time_table"
                    || object == "time_view"
                    || object == "timestamp_table"
                    || object == "on_update_table"
                    || object == "default_table"
                    || object == "datetime_view"
                    || matches!(
                        object,
                        "hyphen_table" | "hyphen_column" | "hyphen_view" | "hyphen_view_alias"
                    )
                    || object == "drop_database"
                    || object == "drop_table"
                    || object == "view"
                    || object == "invoker_view"
                    || object == "drop_view"
                {
                    sql(&mut user, "CREATE DATABASE mine");
                }
                if matches!(
                    object,
                    "view"
                        | "invoker_view"
                        | "drop_view"
                        | "hyphen_view"
                        | "hyphen_view_alias"
                        | "date_view"
                        | "datetime_view"
                        | "time_view"
                ) {
                    sql(&mut user, "CREATE TABLE mine.t (id INT)");
                    sql(&mut user, "INSERT INTO mine.t VALUES (42)");
                }
                if object == "drop_view" {
                    sql(&mut user, "CREATE VIEW mine.v AS SELECT id FROM mine.t");
                    sql(&mut admin, "CREATE ROLE worker");
                    sql(
                        &mut admin,
                        "CREATE USER w IDENTIFIED BY 'synthetic' DEFAULT ROLE worker",
                    );
                    sql(&mut admin, "GRANT SELECT ON VIEW mine.v TO worker");
                }
                if object == "drop_database" || object == "drop_table" {
                    sql(
                        &mut user,
                        "CREATE TABLE mine.t (id INT PRIMARY KEY, a INT UNIQUE)",
                    );
                    sql(&mut user, "INSERT INTO mine.t VALUES (1, 42)");
                    sql(&mut admin, "CREATE ROLE worker");
                    sql(
                        &mut admin,
                        "CREATE USER w IDENTIFIED BY 'synthetic' DEFAULT ROLE worker",
                    );
                    sql(&mut admin, "GRANT CREATE TABLE ON DATABASE mine TO worker");
                    sql(&mut admin, "GRANT SELECT ON TABLE mine.t TO worker");
                }
                drop((sys, admin, user, engine));

                let previous_version = if matches!(
                    object,
                    "narrow_table"
                        | "uint32_table"
                        | "char_table"
                        | "decimal_table"
                        | "date_table"
                        | "date_view"
                        | "datetime_table"
                        | "time_table"
                        | "time_view"
                        | "timestamp_table"
                        | "on_update_table"
                        | "default_table"
                        | "datetime_view"
                        | "hyphen_database"
                        | "hyphen_table"
                        | "hyphen_column"
                        | "hyphen_view"
                        | "hyphen_view_alias"
                ) {
                    use crate::kv::ReadableDatabase;
                    use crate::kv::ReadableTable;
                    let db = crate::storage::open_test_database(&path);
                    let tx = db.begin_read().unwrap();
                    let format = tx.open_table(crate::storage::FORMAT).unwrap();
                    format.get("version").unwrap().unwrap().value()
                } else {
                    0
                };

                let log_path = path.join("child.log");
                let log = fs::File::create(&log_path).unwrap();
                let mut child = Command::new(&exe)
                    .args([
                        "--ignored",
                        "--exact",
                        "ownership::tests::fault_child",
                        "--nocapture",
                    ])
                    .env("MORS_TEST_OWNERSHIP_PATH", &path)
                    .env("MORS_TEST_OWNERSHIP_OBJECT", object)
                    .env(
                        if mode == "fail" {
                            "MORS_TEST_OWNERSHIP_FAIL"
                        } else {
                            "MORS_TEST_OWNERSHIP_CRASH"
                        },
                        stage,
                    )
                    .stdout(Stdio::from(log))
                    .spawn()
                    .unwrap();
                let deadline = Instant::now() + Duration::from_secs(15);
                if mode == "crash" {
                    loop {
                        if fs::read_to_string(&log_path)
                            .unwrap()
                            .contains(&format!("ownership-checkpoint:{stage}"))
                        {
                            break;
                        }
                        if child.try_wait().unwrap().is_some() || Instant::now() >= deadline {
                            let _ = child.kill();
                            let _ = child.wait();
                            panic!("checkpoint not reached: {object} {stage}");
                        }
                        thread::sleep(Duration::from_millis(10));
                    }
                    child.kill().unwrap();
                    child.wait().unwrap();
                } else {
                    while child.try_wait().unwrap().is_none() {
                        if Instant::now() >= deadline {
                            let _ = child.kill();
                            panic!("fault child timed out");
                        }
                        thread::sleep(Duration::from_millis(10));
                    }
                    assert!(child.wait().unwrap().success());
                }
                let engine = Engine::open(&path).unwrap();
                let identity = engine
                    .internal_account_user("a", "u", None)
                    .unwrap()
                    .unwrap()
                    .session;
                let mut user = engine.session_for_user(identity).unwrap();
                if object == "drop_view" {
                    let committed = stage == "after_commit";
                    if committed {
                        sql(&mut user, "CREATE VIEW mine.v AS SELECT id FROM mine.t");
                    }
                    let identity = engine
                        .internal_account_user("a", "w", None)
                        .unwrap()
                        .unwrap()
                        .session;
                    let mut worker = engine.session_for_user(identity).unwrap();
                    assert_eq!(
                        worker.execute("SELECT * FROM mine.v", &[], false).is_ok(),
                        !committed
                    );
                    drop((worker, user, engine));
                    fs::remove_dir_all(path).unwrap();
                    continue;
                }
                if object == "drop_table" {
                    let committed = stage == "after_commit";
                    if committed {
                        sql(&mut user, "CREATE TABLE mine.t (id INT)");
                    }
                    let identity = engine
                        .internal_account_user("a", "w", None)
                        .unwrap()
                        .unwrap()
                        .session;
                    let mut worker = engine.session_for_user(identity).unwrap();
                    assert_eq!(
                        worker.execute("SELECT * FROM mine.t", &[], false).is_ok(),
                        !committed
                    );
                    if !committed {
                        assert_eq!(
                            user.execute("INSERT INTO mine.t VALUES (2, 42)", &[], false)
                                .unwrap_err()
                                .code,
                            1062
                        );
                    }
                    drop((worker, user, engine));
                    fs::remove_dir_all(path).unwrap();
                    continue;
                }
                if object == "drop_database" {
                    let committed = stage == "after_commit";
                    assert_eq!(
                        user.execute("CREATE TABLE mine.check_t(id INT)", &[], false)
                            .is_err(),
                        committed
                    );
                    if committed {
                        sql(&mut user, "CREATE DATABASE mine");
                        sql(&mut user, "CREATE TABLE mine.t (id INT)");
                    }
                    let identity = engine
                        .internal_account_user("a", "w", None)
                        .unwrap()
                        .unwrap()
                        .session;
                    let mut worker = engine.session_for_user(identity).unwrap();
                    assert_eq!(
                        worker.execute("SELECT * FROM mine.t", &[], false).is_ok(),
                        !committed
                    );
                    if !committed {
                        assert_eq!(
                            user.execute("INSERT INTO mine.t VALUES (2, 42)", &[], false)
                                .unwrap_err()
                                .code,
                            1062
                        );
                    }
                    assert_eq!(
                        worker
                            .execute("CREATE TABLE mine.created (id INT)", &[], false)
                            .is_ok(),
                        !committed
                    );
                    drop((worker, user, engine));
                    fs::remove_dir_all(path).unwrap();
                    continue;
                }
                let result = if matches!(
                    object,
                    "view"
                        | "invoker_view"
                        | "hyphen_view"
                        | "hyphen_view_alias"
                        | "date_view"
                        | "datetime_view"
                        | "time_view"
                ) {
                    let query = match object {
                        "hyphen_view" => "SELECT id FROM mine.`v-x`",
                        "hyphen_view_alias" => "SELECT `i-d` FROM mine.v",
                        _ => "SELECT id FROM mine.v",
                    };
                    let admin_result =
                        engine
                            .session_for_tenant(tenant)
                            .unwrap()
                            .execute(query, &[], false);
                    assert_eq!(admin_result.is_ok(), stage == "after_commit");
                    user.execute(query, &[], false)
                } else if object == "hyphen_table" {
                    user.execute("SELECT id FROM mine.`t-x`", &[], false)
                } else if object == "hyphen_column" {
                    user.execute("SELECT `i-d` FROM mine.t", &[], false)
                } else if object == "hyphen_database" {
                    user.execute("CREATE TABLE `owned-x`.check_t(id INT)", &[], false)
                } else if matches!(
                    object,
                    "table"
                        | "narrow_table"
                        | "uint32_table"
                        | "char_table"
                        | "decimal_table"
                        | "date_table"
                        | "datetime_table"
                        | "time_table"
                        | "timestamp_table"
                        | "on_update_table"
                        | "default_table"
                ) {
                    user.execute("SELECT id FROM mine.t", &[], false)
                } else {
                    user.execute("CREATE TABLE owned.check_t(id INT)", &[], false)
                };
                assert_eq!(
                    result.is_ok(),
                    stage == "after_commit",
                    "{object} {stage} {mode}: {result:?}"
                );
                if object == "default_table" && stage == "after_commit" {
                    sql(&mut user, "INSERT INTO mine.t VALUES(DEFAULT)");
                    assert_eq!(
                        user.execute("SELECT id FROM mine.t", &[], false)
                            .unwrap()
                            .rows,
                        vec![vec![crate::types::Cell::Int(9)]]
                    );
                }
                if object == "timestamp_table" && stage == "after_commit" {
                    sql(&mut user, "INSERT INTO mine.t VALUES(DEFAULT)");
                    assert_eq!(
                        user.execute("SELECT id FROM mine.t", &[], false)
                            .unwrap()
                            .rows,
                        vec![vec![crate::types::Cell::Timestamp(
                            "2024-01-01 04:00:00.000000".into()
                        )]]
                    );
                }
                if object == "on_update_table" && stage == "after_commit" {
                    sql(&mut user, "INSERT INTO mine.t VALUES(1,NULL)");
                    sql(&mut user, "UPDATE mine.t SET id=2");
                    assert_eq!(
                        user.execute("SELECT updated IS NOT NULL FROM mine.t", &[], false)
                            .unwrap()
                            .rows,
                        vec![vec![crate::types::Cell::Int(1)]]
                    );
                }
                if object == "time_table" && stage == "after_commit" {
                    sql(&mut user, "INSERT INTO mine.t VALUES(DEFAULT)");
                    assert_eq!(
                        user.execute("SELECT id FROM mine.t", &[], false)
                            .unwrap()
                            .rows,
                        vec![vec![crate::types::Cell::Time(-45_296_124_000)]]
                    );
                }
                if object == "time_view" && stage == "after_commit" {
                    assert_eq!(
                        result.unwrap().rows,
                        vec![vec![crate::types::Cell::Time(-45_296_124_000)]]
                    );
                }
                drop((user, engine));
                if matches!(
                    object,
                    "narrow_table"
                        | "uint32_table"
                        | "char_table"
                        | "decimal_table"
                        | "date_table"
                        | "date_view"
                        | "datetime_table"
                        | "time_table"
                        | "time_view"
                        | "timestamp_table"
                        | "on_update_table"
                        | "default_table"
                        | "datetime_view"
                        | "hyphen_database"
                        | "hyphen_table"
                        | "hyphen_column"
                        | "hyphen_view"
                        | "hyphen_view_alias"
                ) {
                    use crate::kv::ReadableDatabase;
                    use crate::kv::ReadableTable;
                    let db = crate::storage::open_test_database(&path);
                    let tx = db.begin_read().unwrap();
                    let format = tx.open_table(crate::storage::FORMAT).unwrap();
                    let version = format.get("version").unwrap().unwrap().value();
                    let expected = if stage == "after_commit" {
                        previous_version.max(if object == "on_update_table" { 68 } else { 67 })
                    } else {
                        previous_version
                    };
                    assert_eq!(version, expected, "{object} {stage} {mode}");
                }
                fs::remove_dir_all(path).unwrap();
            }
        }
    }
}
