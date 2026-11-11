use crate::engine::{Cell, Engine};
use std::{
    fs,
    path::Path,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

#[test]
fn uint64_sequence_fault_child() {
    let Ok(path) = std::env::var("MORS_TEST_UINT64_SEQUENCE_PATH") else {
        return;
    };
    let engine = Engine::open(Path::new(&path)).unwrap();
    let mut session = engine.session();
    assert!(
        session
            .execute("INSERT INTO seq VALUES(NULL)", &[], false)
            .is_err()
    );
}

#[test]
fn uint64_sequence_exhaustion_survives_fault_and_kill() {
    let executable = std::env::current_exe().unwrap();
    for stage in [
        "uint64_sequence_before_commit",
        "uint64_sequence_after_commit",
    ] {
        for mode in ["fail", "crash"] {
            let path = std::env::temp_dir().join(format!(
                "mors-uint64-sequence-{}-{stage}-{mode}",
                std::process::id()
            ));
            fs::create_dir(&path).unwrap();
            let engine = Engine::open(&path).unwrap();
            let mut session = engine.session();
            session
                .execute(
                    "CREATE TABLE seq(id BIGINT UNSIGNED AUTO_INCREMENT PRIMARY KEY)",
                    &[],
                    false,
                )
                .unwrap();
            session
                .execute("INSERT INTO seq VALUES(18446744073709551614)", &[], false)
                .unwrap();
            drop((session, engine));
            let log_path = path.join("child.log");
            let mut child = Command::new(&executable)
                .args([
                    "--exact",
                    "write::tests::uint64_sequence_fault_child",
                    "--nocapture",
                ])
                .env("MORS_TEST_UINT64_SEQUENCE_PATH", &path)
                .env(
                    if mode == "fail" {
                        "MORS_TEST_OWNERSHIP_FAIL"
                    } else {
                        "MORS_TEST_OWNERSHIP_CRASH"
                    },
                    stage,
                )
                .stdout(Stdio::from(fs::File::create(&log_path).unwrap()))
                .spawn()
                .unwrap();
            let deadline = Instant::now() + Duration::from_secs(15);
            loop {
                if mode == "crash"
                    && fs::read_to_string(&log_path)
                        .unwrap()
                        .contains(&format!("ownership-checkpoint:{stage}"))
                {
                    child.kill().unwrap();
                    child.wait().unwrap();
                    break;
                }
                if let Some(status) = child.try_wait().unwrap() {
                    assert!(
                        mode == "fail" && status.success(),
                        "child exited unexpectedly: {stage} {mode}"
                    );
                    break;
                }
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    panic!("sequence checkpoint timed out: {stage} {mode}");
                }
                thread::sleep(Duration::from_millis(10));
            }
            let engine = Engine::open(&path).unwrap();
            let mut session = engine.session();
            assert_eq!(
                session
                    .execute("SELECT id FROM seq", &[], false)
                    .unwrap()
                    .rows,
                vec![vec![Cell::UInt(u64::MAX - 1)]]
            );
            let next = session.execute("INSERT INTO seq VALUES(NULL)", &[], false);
            if stage == "uint64_sequence_before_commit" {
                assert_eq!(next.unwrap().insert_id, u64::MAX);
            } else {
                assert_eq!(next.unwrap_err().code, 1690);
            }
            drop((session, engine));
            fs::remove_dir_all(path).unwrap();
        }
    }
}

#[test]
fn truncate_fault_child() {
    let Ok(path) = std::env::var("MORS_TEST_TRUNCATE_PATH") else {
        return;
    };
    let engine = Engine::open(Path::new(&path)).unwrap();
    let mut session = engine.session();
    if std::env::var_os("MORS_TEST_TRUNCATE_TRANSACTION").is_some() {
        session.execute("BEGIN", &[], false).unwrap();
    }
    assert!(session.execute("TRUNCATE t", &[], false).is_err());
}

#[test]
fn truncate_sequence_and_rows_recover_together_after_fault_or_kill() {
    let executable = std::env::current_exe().unwrap();
    for transaction in [false, true] {
        let stages: &[&str] = if transaction {
            &["truncate_sequence", "truncate_rows"]
        } else {
            &[
                "truncate_sequence",
                "truncate_rows",
                "truncate_before_commit",
                "truncate_after_commit",
            ]
        };
        for &stage in stages {
            for mode in ["fail", "crash"] {
                let path = std::env::temp_dir().join(format!(
                    "mors-truncate-{}-{transaction}-{stage}-{mode}",
                    std::process::id()
                ));
                fs::create_dir(&path).unwrap();
                let engine = Engine::open(&path).unwrap();
                let mut session = engine.session();
                session
                    .execute(
                        "CREATE TABLE t(id INT PRIMARY KEY AUTO_INCREMENT) AUTO_INCREMENT=7",
                        &[],
                        false,
                    )
                    .unwrap();
                session
                    .execute("INSERT INTO t VALUES(NULL)", &[], false)
                    .unwrap();
                drop((session, engine));
                let log_path = path.join("child.log");
                let log = fs::File::create(&log_path).unwrap();
                let mut command = Command::new(&executable);
                command
                    .args([
                        "--exact",
                        "write::tests::truncate_fault_child",
                        "--nocapture",
                    ])
                    .env("MORS_TEST_TRUNCATE_PATH", &path)
                    .env(
                        if mode == "fail" {
                            "MORS_TEST_OWNERSHIP_FAIL"
                        } else {
                            "MORS_TEST_OWNERSHIP_CRASH"
                        },
                        stage,
                    )
                    .stdout(Stdio::from(log));
                if transaction {
                    command.env("MORS_TEST_TRUNCATE_TRANSACTION", "1");
                }
                let mut child = command.spawn().unwrap();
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
                            panic!("truncate checkpoint not reached: {transaction} {stage}");
                        }
                        thread::sleep(Duration::from_millis(10));
                    }
                    child.kill().unwrap();
                    child.wait().unwrap();
                } else {
                    while child.try_wait().unwrap().is_none() {
                        if Instant::now() >= deadline {
                            let _ = child.kill();
                            let _ = child.wait();
                            panic!("truncate fault child timed out");
                        }
                        thread::sleep(Duration::from_millis(10));
                    }
                    assert!(child.wait().unwrap().success());
                }
                let engine = Engine::open(&path).unwrap();
                let mut session = engine.session();
                let committed = stage == "truncate_after_commit";
                let rows = session
                    .execute("SELECT id FROM t", &[], false)
                    .unwrap()
                    .rows;
                assert_eq!(
                    rows,
                    if committed {
                        vec![]
                    } else {
                        vec![vec![Cell::Int(7)]]
                    }
                );
                let next = session
                    .execute("INSERT INTO t VALUES(NULL)", &[], false)
                    .unwrap()
                    .insert_id;
                assert_eq!(next, if committed { 1 } else { 8 });
                drop((session, engine));
                fs::remove_dir_all(path).unwrap();
            }
        }
    }
}

#[test]
fn alter_fault_child() {
    let Ok(path) = std::env::var("MORS_TEST_ALTER_PATH") else {
        return;
    };
    let engine = Engine::open(Path::new(&path)).unwrap();
    let mut session = engine.session();
    if std::env::var("MORS_TEST_ALTER_KIND").as_deref() == Ok("timestamp") {
        session
            .execute("SET time_zone='+08:00'", &[], false)
            .unwrap();
    }
    if std::env::var_os("MORS_TEST_ALTER_TRANSACTION").is_some() {
        session.execute("SET autocommit=0", &[], false).unwrap();
    }
    let statement = match std::env::var("MORS_TEST_ALTER_KIND").as_deref() {
        Ok("narrow") => "ALTER TABLE t ADD COLUMN n TINYINT FIRST",
        Ok("uint32") => "ALTER TABLE t ADD COLUMN n INT UNSIGNED FIRST",
        Ok("uint64") => {
            "ALTER TABLE t ADD COLUMN n BIGINT UNSIGNED DEFAULT 18446744073709551615 FIRST"
        }
        Ok("char") => "ALTER TABLE t ADD COLUMN n CHAR(3) FIRST",
        Ok("decimal") => "ALTER TABLE t ADD COLUMN n DECIMAL(65,30) FIRST",
        Ok("date") => "ALTER TABLE t ADD COLUMN n DATE FIRST",
        Ok("datetime") => "ALTER TABLE t ADD COLUMN n DATETIME(3) FIRST",
        Ok("timestamp") => {
            "ALTER TABLE t ADD COLUMN n TIMESTAMP(3) DEFAULT '2024-01-01 12:00:00' FIRST"
        }
        Ok("boolean") => "ALTER TABLE t ADD COLUMN n BOOL DEFAULT true FIRST",
        Ok("json") => "ALTER TABLE t ADD COLUMN n JSON FIRST",
        Ok("default") => "ALTER TABLE t ADD COLUMN n INT NOT NULL DEFAULT 9 FIRST",
        Ok("hyphen") => "ALTER TABLE t ADD COLUMN `n-x` INT FIRST",
        _ => "ALTER TABLE t ADD COLUMN n INT FIRST",
    };
    assert!(session.execute(statement, &[], false).is_err());
}

#[test]
fn alter_schema_and_rows_recover_together_after_fault_or_kill() {
    let executable = std::env::current_exe().unwrap();
    for kind in [
        "int",
        "narrow",
        "uint32",
        "uint64",
        "char",
        "decimal",
        "hyphen",
        "date",
        "datetime",
        "timestamp",
        "boolean",
        "json",
        "default",
    ] {
        for transaction in [false, true] {
            let stages: &[&str] = if transaction {
                &["alter_catalog_written", "alter_rows_written"]
            } else {
                &[
                    "alter_catalog_written",
                    "alter_rows_written",
                    "alter_before_commit",
                    "alter_after_commit",
                ]
            };
            for &stage in stages {
                for mode in ["fail", "crash"] {
                    let path = std::env::temp_dir().join(format!(
                        "mors-alter-{}-{kind}-{transaction}-{stage}-{mode}",
                        std::process::id()
                    ));
                    fs::create_dir(&path).unwrap();
                    let engine = Engine::open(&path).unwrap();
                    let mut session = engine.session();
                    session
                        .execute("CREATE TABLE t(id INT PRIMARY KEY)", &[], false)
                        .unwrap();
                    session
                        .execute("INSERT INTO t VALUES(42)", &[], false)
                        .unwrap();
                    session
                        .execute("CREATE VIEW v AS SELECT id AS extra, * FROM t", &[], false)
                        .unwrap();
                    session
                        .execute("CREATE VIEW v2 AS SELECT * FROM v", &[], false)
                        .unwrap();
                    drop((session, engine));
                    let log_path = path.join("child.log");
                    let log = fs::File::create(&log_path).unwrap();
                    let mut command = Command::new(&executable);
                    command
                        .args(["--exact", "write::tests::alter_fault_child", "--nocapture"])
                        .env("MORS_TEST_ALTER_PATH", &path)
                        .env(
                            if mode == "fail" {
                                "MORS_TEST_OWNERSHIP_FAIL"
                            } else {
                                "MORS_TEST_OWNERSHIP_CRASH"
                            },
                            stage,
                        )
                        .stdout(Stdio::from(log));
                    if transaction {
                        command.env("MORS_TEST_ALTER_TRANSACTION", "1");
                    }
                    command.env("MORS_TEST_ALTER_KIND", kind);
                    let mut child = command.spawn().unwrap();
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
                                panic!("alter checkpoint not reached: {transaction} {stage}");
                            }
                            thread::sleep(Duration::from_millis(10));
                        }
                        child.kill().unwrap();
                        child.wait().unwrap();
                    } else {
                        while child.try_wait().unwrap().is_none() {
                            if Instant::now() >= deadline {
                                let _ = child.kill();
                                let _ = child.wait();
                                panic!("alter fault child timed out");
                            }
                            thread::sleep(Duration::from_millis(10));
                        }
                        assert!(
                            child.wait().unwrap().success(),
                            "{}",
                            fs::read_to_string(&log_path).unwrap()
                        );
                    }
                    let engine = Engine::open(&path).unwrap();
                    let mut session = engine.session();
                    let committed = stage == "alter_after_commit";
                    let added = if kind == "uint64" {
                        Cell::UInt(u64::MAX)
                    } else if kind == "default" {
                        Cell::Int(9)
                    } else if kind == "boolean" {
                        Cell::Int(1)
                    } else if kind == "timestamp" {
                        Cell::Timestamp("2024-01-01 04:00:00.000000".into())
                    } else {
                        Cell::Null
                    };
                    let result = session.execute("SELECT * FROM t", &[], false).unwrap();
                    assert_eq!(
                        result.rows,
                        if committed {
                            vec![vec![added.clone(), Cell::Int(42)]]
                        } else {
                            vec![vec![Cell::Int(42)]]
                        }
                    );
                    let view = session.execute("SELECT * FROM v2", &[], false).unwrap();
                    assert_eq!(
                        view.rows,
                        if committed {
                            vec![vec![Cell::Int(42), added, Cell::Int(42)]]
                        } else {
                            vec![vec![Cell::Int(42), Cell::Int(42)]]
                        }
                    );
                    if committed {
                        if kind != "int" {
                            assert_eq!(
                                result.columns[0].kind,
                                match kind {
                                    "narrow" => "int8",
                                    "uint32" => "uint32",
                                    "uint64" => "uint64",
                                    "char" => "char",
                                    "decimal" => "decimal",
                                    "date" => "date",
                                    "datetime" => "datetime",
                                    "timestamp" => "timestamp",
                                    "boolean" => "boolean",
                                    "json" => "json",
                                    "hyphen" => "int32",
                                    "default" => "int32",
                                    _ => unreachable!(),
                                }
                            );
                        }
                        let (insert, expected) = match kind {
                            "char" => (
                                "INSERT INTO t(n,id) VALUES('ab ',7)",
                                Cell::Text("ab ".into()),
                            ),
                            "decimal" => (
                                "INSERT INTO t(n,id) VALUES(1.25,7)",
                                Cell::Decimal("1.250000000000000000000000000000".into()),
                            ),
                            "date" => (
                                "INSERT INTO t(n,id) VALUES('2024-02-29',7)",
                                Cell::Date("2024-02-29".into()),
                            ),
                            "datetime" => (
                                "INSERT INTO t(n,id) VALUES('2024-02-29 12:34:56.1235',7)",
                                Cell::DateTime("2024-02-29 12:34:56.124000".into()),
                            ),
                            "timestamp" => (
                                "INSERT INTO t(id) VALUES(7)",
                                Cell::Timestamp("2024-01-01 04:00:00.000000".into()),
                            ),
                            "boolean" => ("INSERT INTO t(id) VALUES(7)", Cell::Int(1)),
                            "json" => (
                                "INSERT INTO t(n,id) VALUES('{\"a\":1}',7)",
                                Cell::Json("{\"a\": 1}".into()),
                            ),
                            "uint64" => ("INSERT INTO t(id) VALUES(7)", Cell::UInt(u64::MAX)),
                            "hyphen" => ("INSERT INTO t(`n-x`,id) VALUES(5,7)", Cell::Int(5)),
                            "default" => ("INSERT INTO t(id) VALUES(7)", Cell::Int(9)),
                            _ => ("INSERT INTO t(n,id) VALUES(5,7)", Cell::Int(5)),
                        };
                        session.execute(insert, &[], false).unwrap();
                        assert_eq!(
                            session
                                .execute(
                                    if kind == "hyphen" {
                                        "SELECT `n-x` FROM t WHERE id=7"
                                    } else {
                                        "SELECT n FROM t WHERE id=7"
                                    },
                                    &[],
                                    false
                                )
                                .unwrap()
                                .rows,
                            vec![vec![expected]]
                        );
                    } else {
                        assert_eq!(
                            session
                                .execute(
                                    if kind == "hyphen" {
                                        "SELECT `n-x` FROM t"
                                    } else {
                                        "SELECT n FROM t"
                                    },
                                    &[],
                                    false
                                )
                                .unwrap_err()
                                .code,
                            1054
                        );
                    }
                    drop((session, engine));
                    if kind != "int" {
                        use redb::ReadableDatabase;
                        let db = redb::Database::open(path.join("mors.redb")).unwrap();
                        let tx = db.begin_read().unwrap();
                        let format = tx.open_table(crate::storage::FORMAT).unwrap();
                        let version = format.get("version").unwrap().unwrap().value();
                        assert_eq!(
                            version,
                            if committed {
                                match kind {
                                    "narrow" => 46,
                                    "uint32" => 47,
                                    "uint64" => 56,
                                    "char" => 48,
                                    "decimal" => 49,
                                    "date" => 51,
                                    "datetime" => 52,
                                    "timestamp" => 54,
                                    "boolean" => 55,
                                    "json" => 57,
                                    "hyphen" => 50,
                                    "default" => 53,
                                    _ => unreachable!(),
                                }
                            } else {
                                34
                            }
                        );
                    }
                    fs::remove_dir_all(path).unwrap();
                }
            }
        }
    }
}
