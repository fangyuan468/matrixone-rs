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
fn fault_child() {
    let Ok(path) = std::env::var("MORS_TEST_OWNERSHIP_PATH") else {
        return;
    };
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
    let statement = match std::env::var("MORS_TEST_OWNERSHIP_OBJECT").as_deref() {
        Ok("table") => "CREATE TABLE mine.t(id INT)",
        Ok("narrow_table") => "CREATE TABLE mine.t(id TINYINT)",
        Ok("uint32_table") => "CREATE TABLE mine.t(id INT UNSIGNED)",
        Ok("char_table") => "CREATE TABLE mine.t(id CHAR(3))",
        Ok("decimal_table") => "CREATE TABLE mine.t(id DECIMAL(65,30))",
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
        "drop_database",
        "drop_table",
        "view",
        "invoker_view",
        "drop_view",
    ] {
        let stages: &[&str] = if object == "drop_database" {
            &["database_grants_removed", "before_commit", "after_commit"]
        } else if object == "drop_table" {
            &["table_grants_removed", "before_commit", "after_commit"]
        } else if object == "drop_view" {
            &["view_grants_removed", "before_commit", "after_commit"]
        } else if matches!(object, "view" | "invoker_view") {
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
                    || object == "drop_database"
                    || object == "drop_table"
                    || object == "view"
                    || object == "invoker_view"
                    || object == "drop_view"
                {
                    sql(&mut user, "CREATE DATABASE mine");
                }
                if matches!(object, "view" | "invoker_view" | "drop_view") {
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
                    sql(&mut user, "CREATE TABLE mine.t (id INT)");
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
                    "narrow_table" | "uint32_table" | "char_table" | "decimal_table"
                ) {
                    use redb::ReadableDatabase;
                    let db = redb::Database::open(path.join("mors.redb")).unwrap();
                    let tx = db.begin_read().unwrap();
                    let format = tx.open_table(crate::storage::FORMAT).unwrap();
                    let version = format.get("version").unwrap().unwrap().value();
                    assert!(version < 46);
                    version
                } else {
                    0
                };

                let log_path = path.join("child.log");
                let log = fs::File::create(&log_path).unwrap();
                let mut child = Command::new(&exe)
                    .args(["--exact", "ownership::tests::fault_child", "--nocapture"])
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
                let result = if matches!(object, "view" | "invoker_view") {
                    let admin_result = engine.session_for_tenant(tenant).unwrap().execute(
                        "SELECT id FROM mine.v",
                        &[],
                        false,
                    );
                    assert_eq!(admin_result.is_ok(), stage == "after_commit");
                    user.execute("SELECT id FROM mine.v", &[], false)
                } else if matches!(
                    object,
                    "table" | "narrow_table" | "uint32_table" | "char_table" | "decimal_table"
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
                drop((user, engine));
                if matches!(
                    object,
                    "narrow_table" | "uint32_table" | "char_table" | "decimal_table"
                ) {
                    use redb::ReadableDatabase;
                    let db = redb::Database::open(path.join("mors.redb")).unwrap();
                    let tx = db.begin_read().unwrap();
                    let format = tx.open_table(crate::storage::FORMAT).unwrap();
                    let version = format.get("version").unwrap().unwrap().value();
                    assert_eq!(
                        version,
                        if stage == "after_commit" {
                            match object {
                                "narrow_table" => 46,
                                "uint32_table" => 47,
                                "char_table" => 48,
                                "decimal_table" => 49,
                                _ => unreachable!(),
                            }
                        } else {
                            previous_version
                        }
                    );
                }
                fs::remove_dir_all(path).unwrap();
            }
        }
    }
}
