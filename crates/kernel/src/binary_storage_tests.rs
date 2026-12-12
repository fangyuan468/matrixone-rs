//! Exercise the existing transactional fault points with byte-string schemas/rows.
use crate::engine::{Cell, Engine, Session};
use crate::kv::ReadableDatabase;
use crate::kv::ReadableTable;
use std::{
    fs,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

fn sql(s: &mut Session, text: &str) {
    s.execute(text, &[], false).unwrap();
}

#[test]
#[ignore = "subprocess fixture for the parent fault-injection test"]
fn binary_storage_fault_child() {
    let path = std::env::var("MORS_TEST_BINARY_PATH").expect("missing parent test fixture");
    let engine = Engine::open(std::path::Path::new(&path)).unwrap();
    let mut s = engine.session();
    let transaction = std::env::var_os("MORS_TEST_BINARY_TRANSACTION").is_some();
    if transaction {
        sql(&mut s, "BEGIN");
    }
    let statement = match std::env::var("MORS_TEST_BINARY_OP").unwrap().as_str() {
        "create" => "CREATE TABLE b(id INT PRIMARY KEY,v BINARY(3) UNIQUE,z BLOB DEFAULT X'ff00')",
        "view" => "CREATE VIEW bv AS SELECT v,z FROM b",
        "insert" => "INSERT INTO b VALUES(2,X'ff',X'0080')",
        "update" => "UPDATE b SET v=X'ff',z=X'0080' WHERE id=1",
        _ => unreachable!(),
    };
    let stage = std::env::var("MORS_TEST_OWNERSHIP_FAIL")
        .or_else(|_| std::env::var("MORS_TEST_OWNERSHIP_CRASH"))
        .unwrap();
    let error = if transaction && stage.starts_with("transaction_") {
        sql(&mut s, statement);
        s.execute("COMMIT", &[], false).unwrap_err()
    } else {
        s.execute(statement, &[], false).unwrap_err()
    };
    assert!(
        error.message.contains("injected ownership failure"),
        "{error:?}"
    );
}

#[test]
fn binary_catalog_rows_and_indexes_recover_atomically_after_fault_or_kill() {
    for op in ["create", "view", "insert", "update"] {
        for transaction in [false, true] {
            let stages: &[&str] = match (op, transaction) {
                ("create", false) => &[
                    "index_table_created",
                    "index_format_written",
                    "index_catalog_written",
                    "index_create_before_commit",
                    "index_create_after_commit",
                ],
                ("create", true) => &[
                    "index_table_created",
                    "index_format_written",
                    "index_catalog_written",
                    "transaction_before_commit",
                    "transaction_after_commit",
                ],
                ("view", false) => &["view_catalog_written", "view_definition_written"],
                ("view", true) => &[
                    "view_catalog_written",
                    "view_definition_written",
                    "transaction_before_commit",
                    "transaction_after_commit",
                ],
                (_, false) => &[
                    "index_rows_written",
                    "index_entries_written",
                    "index_before_commit",
                    "index_after_commit",
                ],
                (_, true) => &[
                    "index_rows_written",
                    "index_entries_written",
                    "transaction_before_commit",
                    "transaction_after_commit",
                ],
            };
            for &stage in stages {
                for mode in ["fail", "crash"] {
                    let path = std::env::temp_dir().join(format!(
                        "mors-binary-{}-{op}-{transaction}-{stage}-{mode}",
                        std::process::id()
                    ));
                    let engine = Engine::open(&path).unwrap();
                    let mut s = engine.session();
                    if op != "create" {
                        sql(
                            &mut s,
                            "CREATE TABLE b(id INT PRIMARY KEY,v BINARY(3) UNIQUE,z BLOB DEFAULT X'ff00')",
                        );
                        sql(&mut s, "INSERT INTO b(id,v) VALUES(1,'a')");
                    }
                    drop((s, engine));
                    let log = path.join("child.log");
                    let mut cmd = Command::new(std::env::current_exe().unwrap());
                    cmd.args([
                        "--ignored",
                        "--exact",
                        "binary_storage_tests::binary_storage_fault_child",
                        "--nocapture",
                    ])
                    .env("MORS_TEST_BINARY_PATH", &path)
                    .env("MORS_TEST_BINARY_OP", op)
                    .env(
                        if mode == "fail" {
                            "MORS_TEST_OWNERSHIP_FAIL"
                        } else {
                            "MORS_TEST_OWNERSHIP_CRASH"
                        },
                        stage,
                    )
                    .stdout(Stdio::from(fs::File::create(&log).unwrap()));
                    if transaction {
                        cmd.env("MORS_TEST_BINARY_TRANSACTION", "1");
                    }
                    let mut child = cmd.spawn().unwrap();
                    let deadline = Instant::now() + Duration::from_secs(15);
                    loop {
                        if mode == "crash"
                            && fs::read_to_string(&log)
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
                                "{op} {stage}: {}",
                                fs::read_to_string(&log).unwrap()
                            );
                            break;
                        }
                        if Instant::now() >= deadline {
                            let _ = child.kill();
                            let _ = child.wait();
                            panic!("binary checkpoint timeout: {op} {stage}");
                        }
                        thread::sleep(Duration::from_millis(10));
                    }
                    let committed = stage.ends_with("after_commit");
                    let engine = Engine::open(&path).unwrap();
                    let mut s = engine.session();
                    if op == "create" {
                        assert_eq!(s.execute("SELECT * FROM b", &[], false).is_ok(), committed);
                        if committed {
                            sql(&mut s, "INSERT INTO b(id,v) VALUES(1,X'ff')");
                            assert_eq!(
                                s.execute("SELECT v,z FROM b", &[], false).unwrap().rows,
                                vec![vec![
                                    Cell::Binary(vec![255, 0, 0]),
                                    Cell::Binary(vec![255, 0])
                                ]]
                            );
                        }
                    } else if op == "view" {
                        assert_eq!(
                            s.execute("SELECT v,z FROM bv", &[], false).is_ok(),
                            committed
                        );
                    } else {
                        let mut expected = vec![vec![
                            Cell::Int(1),
                            Cell::Binary(vec![b'a', 0, 0]),
                            Cell::Binary(vec![255, 0]),
                        ]];
                        if committed {
                            let row = vec![
                                Cell::Int(if op == "insert" { 2 } else { 1 }),
                                Cell::Binary(vec![255, 0, 0]),
                                Cell::Binary(vec![0, 128]),
                            ];
                            if op == "insert" {
                                expected.push(row);
                            } else {
                                expected[0] = row;
                            }
                        }
                        assert_eq!(
                            s.execute("SELECT * FROM b ORDER BY id", &[], false)
                                .unwrap()
                                .rows,
                            expected,
                            "{op} {stage} {mode}"
                        );
                        assert_eq!(
                            s.execute("INSERT INTO b(id,v) VALUES(3,X'ff')", &[], false)
                                .is_err(),
                            committed,
                            "byte index {op} {stage}"
                        );
                    }
                    drop((s, engine));
                    {
                        let db = crate::storage::open_test_database(&path);
                        let tx = db.begin_read().unwrap();
                        let format = tx.open_table(crate::storage::FORMAT).unwrap();
                        assert_eq!(
                            format.get("version").unwrap().unwrap().value(),
                            if op == "create" && !committed { 1 } else { 67 }
                        );
                    }
                    fs::remove_dir_all(path).unwrap();
                }
            }
        }
    }
}
