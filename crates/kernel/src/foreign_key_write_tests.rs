use crate::engine::{Cell, Engine};
use crate::kv::{ReadableDatabase, ReadableTableMetadata, TableDefinition};
use std::{
    fs,
    path::Path,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

#[test]
#[ignore = "subprocess fixture for the parent fault-injection test"]
fn foreign_key_fault_child() {
    let path = std::env::var("MORS_TEST_FOREIGN_KEY_PATH").expect("missing parent test fixture");
    let engine = Engine::open(Path::new(&path)).unwrap();
    let mut session = engine.session();
    if std::env::var_os("MORS_TEST_FOREIGN_KEY_TRANSACTION").is_some() {
        session.execute("BEGIN", &[], false).unwrap();
    }
    let statement = match std::env::var("MORS_TEST_FOREIGN_KEY_OPERATION")
        .unwrap()
        .as_str()
    {
        "update" => "UPDATE p SET id=10 WHERE id=1",
        "delete" => "DELETE FROM p WHERE id=1",
        "delete_limit" => "DELETE FROM p WHERE id=1 LIMIT 1",
        _ => panic!("unknown foreign-key operation"),
    };
    let error = session.execute(statement, &[], false).unwrap_err();
    assert!(
        error.message.contains("injected ownership failure"),
        "{error:?}"
    );
}

#[test]
fn foreign_key_cascades_recover_atomically_after_fault_or_kill() {
    let executable = std::env::current_exe().unwrap();
    for operation in ["update", "delete", "delete_limit"] {
        for transaction in ["auto", "explicit"] {
            for stage in ["index_rows_written", "index_entries_written"] {
                for mode in ["fail", "crash"] {
                    let path = std::env::temp_dir().join(format!(
                        "mors-foreign-key-{}-{operation}-{transaction}-{stage}-{mode}",
                        std::process::id()
                    ));
                    fs::create_dir(&path).unwrap();
                    let engine = Engine::open(&path).unwrap();
                    let mut session = engine.session();
                    for statement in [
                        "CREATE TABLE p(id INT PRIMARY KEY)",
                        "CREATE TABLE c(id INT PRIMARY KEY,pid INT UNIQUE,\
                         CONSTRAINT fk_c FOREIGN KEY(pid) REFERENCES p(id) ON DELETE CASCADE ON UPDATE CASCADE)",
                        "CREATE TABLE g(id INT PRIMARY KEY,cid INT UNIQUE,\
                         CONSTRAINT fk_g FOREIGN KEY(cid) REFERENCES c(pid) ON DELETE SET NULL ON UPDATE CASCADE)",
                        "INSERT INTO p VALUES(1),(2)",
                        "INSERT INTO c VALUES(1,1),(2,2)",
                        "INSERT INTO g VALUES(1,1),(2,2)",
                    ] {
                        session.execute(statement, &[], false).unwrap();
                    }
                    drop((session, engine));

                    let log_path = path.join("child.log");
                    let mut command = Command::new(&executable);
                    command
                        .args([
                            "--ignored",
                            "--exact",
                            "write::foreign_key_tests::foreign_key_fault_child",
                            "--nocapture",
                        ])
                        .env("MORS_TEST_FOREIGN_KEY_PATH", &path)
                        .env("MORS_TEST_FOREIGN_KEY_OPERATION", operation)
                        .env(
                            if mode == "fail" {
                                "MORS_TEST_OWNERSHIP_FAIL"
                            } else {
                                "MORS_TEST_OWNERSHIP_CRASH"
                            },
                            stage,
                        )
                        .stdout(Stdio::from(fs::File::create(&log_path).unwrap()));
                    if transaction == "explicit" {
                        command.env("MORS_TEST_FOREIGN_KEY_TRANSACTION", "1");
                    }
                    let mut child = command.spawn().unwrap();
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
                                "child exited unexpectedly: {operation} {transaction} {stage} {mode}\n{}",
                                fs::read_to_string(&log_path).unwrap()
                            );
                            break;
                        }
                        if Instant::now() >= deadline {
                            let _ = child.kill();
                            let _ = child.wait();
                            panic!(
                                "foreign-key checkpoint timed out: {operation} {transaction} {stage} {mode}"
                            );
                        }
                        thread::sleep(Duration::from_millis(10));
                    }

                    let engine = Engine::open(&path).unwrap();
                    let mut session = engine.session();
                    for (query, expected) in [
                        (
                            "SELECT id FROM p ORDER BY id",
                            vec![vec![Cell::Int(1)], vec![Cell::Int(2)]],
                        ),
                        (
                            "SELECT id,pid FROM c ORDER BY id",
                            vec![
                                vec![Cell::Int(1), Cell::Int(1)],
                                vec![Cell::Int(2), Cell::Int(2)],
                            ],
                        ),
                        (
                            "SELECT id,cid FROM g ORDER BY id",
                            vec![
                                vec![Cell::Int(1), Cell::Int(1)],
                                vec![Cell::Int(2), Cell::Int(2)],
                            ],
                        ),
                    ] {
                        assert_eq!(
                            session.execute(query, &[], false).unwrap().rows,
                            expected,
                            "{operation} {transaction} {stage} {mode}"
                        );
                    }
                    drop((session, engine));
                    let db = crate::storage::open_test_database(&path);
                    let read = db.begin_read().unwrap();
                    let entries = read
                        .open_table(TableDefinition::<&str, u8>::new("secondary_indexes_v1"))
                        .unwrap()
                        .len()
                        .unwrap();
                    assert_eq!(entries, 4, "{operation} {transaction} {stage} {mode}");
                    drop((read, db));

                    // Repeating without injection checks that recovery left no
                    // stale unique-index entries and that the cascade is usable.
                    let engine = Engine::open(&path).unwrap();
                    let mut session = engine.session();
                    let statement = match operation {
                        "update" => "UPDATE p SET id=10 WHERE id=1",
                        "delete_limit" => "DELETE FROM p WHERE id=1 LIMIT 1",
                        _ => "DELETE FROM p WHERE id=1",
                    };
                    session.execute(statement, &[], false).unwrap();
                    let (parents, children, grandchildren) = if operation == "update" {
                        (
                            vec![vec![Cell::Int(2)], vec![Cell::Int(10)]],
                            vec![
                                vec![Cell::Int(1), Cell::Int(10)],
                                vec![Cell::Int(2), Cell::Int(2)],
                            ],
                            vec![
                                vec![Cell::Int(1), Cell::Int(10)],
                                vec![Cell::Int(2), Cell::Int(2)],
                            ],
                        )
                    } else {
                        (
                            vec![vec![Cell::Int(2)]],
                            vec![vec![Cell::Int(2), Cell::Int(2)]],
                            vec![
                                vec![Cell::Int(1), Cell::Null],
                                vec![Cell::Int(2), Cell::Int(2)],
                            ],
                        )
                    };
                    assert_eq!(
                        session
                            .execute("SELECT id FROM p ORDER BY id", &[], false)
                            .unwrap()
                            .rows,
                        parents
                    );
                    assert_eq!(
                        session
                            .execute("SELECT id,pid FROM c ORDER BY id", &[], false)
                            .unwrap()
                            .rows,
                        children
                    );
                    assert_eq!(
                        session
                            .execute("SELECT id,cid FROM g ORDER BY id", &[], false)
                            .unwrap()
                            .rows,
                        grandchildren
                    );
                    drop((session, engine));
                    fs::remove_dir_all(path).unwrap();
                }
            }
        }
    }
}
