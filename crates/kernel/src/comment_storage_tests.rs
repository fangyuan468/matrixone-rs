//! Column/table metadata and minimum reader version share the DDL transaction.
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
fn comment_storage_fault_child() {
    let path = std::env::var("MORS_TEST_COMMENT_PATH").expect("missing parent test fixture");
    let engine = Engine::open(std::path::Path::new(&path)).unwrap();
    let mut s = engine.session();
    let transaction = std::env::var_os("MORS_TEST_COMMENT_TX").is_some();
    if transaction {
        sql(&mut s, "BEGIN");
    }
    let statement = match std::env::var("MORS_TEST_COMMENT_OP").unwrap().as_str() {
        "create" => "CREATE TABLE c(v TEXT DEFAULT 'default' COMMENT '姓名')",
        "table" => "CREATE TABLE c(v TEXT DEFAULT 'default') COMMENT='表注释'",
        "prefix" => "CREATE TABLE c(id INT PRIMARY KEY,v VARCHAR(512),UNIQUE KEY uk(v(255)))",
        _ => "ALTER TABLE c ADD COLUMN v TEXT DEFAULT 'default' COMMENT '姓名'",
    };
    let stage = std::env::var("MORS_TEST_OWNERSHIP_FAIL")
        .or_else(|_| std::env::var("MORS_TEST_OWNERSHIP_CRASH"))
        .unwrap();
    let error = if transaction && stage.starts_with("transaction_") {
        match s.execute(statement, &[], false) {
            Err(error) => error,
            Ok(_) => s.execute("COMMIT", &[], false).unwrap_err(),
        }
    } else {
        s.execute(statement, &[], false).unwrap_err()
    };
    if transaction && error.code == 1235 {
        println!("column-ddl-rejected");
        return;
    }
    assert!(
        error.message.contains("injected ownership failure"),
        "{error:?}"
    );
}

#[test]
fn comments_and_format_recover_together_after_fault_or_kill() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(
        "../../target/comment-storage-faults-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    for op in ["create", "table", "prefix", "add"] {
        for transaction in [false, true] {
            let stages: &[&str] = match (op, transaction) {
                ("create", false) => &[
                    "column_comment_catalog_written",
                    "index_create_before_commit",
                    "index_create_after_commit",
                ],
                ("create", true) => &[
                    "column_comment_catalog_written",
                    "transaction_before_commit",
                    "transaction_after_commit",
                ],
                ("table", false) => &[
                    "table_comment_catalog_written",
                    "index_create_before_commit",
                    "index_create_after_commit",
                ],
                ("table", true) => &[
                    "table_comment_catalog_written",
                    "transaction_before_commit",
                    "transaction_after_commit",
                ],
                ("prefix", false) => &[
                    "index_catalog_written",
                    "index_create_before_commit",
                    "index_create_after_commit",
                ],
                ("prefix", true) => &[
                    "index_catalog_written",
                    "transaction_before_commit",
                    "transaction_after_commit",
                ],
                (_, false) => &[
                    "alter_catalog_written",
                    "alter_rows_written",
                    "alter_before_commit",
                    "alter_after_commit",
                ],
                (_, true) => &[
                    "alter_catalog_written",
                    "alter_rows_written",
                    "transaction_before_commit",
                    "transaction_after_commit",
                ],
            };
            for &stage in stages {
                for mode in ["fail", "crash"] {
                    let path = root.join(format!("{op}-{transaction}-{stage}-{mode}"));
                    let engine = Engine::open(&path).unwrap();
                    let mut s = engine.session();
                    if op == "add" {
                        sql(&mut s, "CREATE TABLE c(id INT)");
                        sql(&mut s, "INSERT INTO c VALUES(1)");
                    }
                    drop((s, engine));
                    let log = path.join("child.log");
                    let mut cmd = Command::new(std::env::current_exe().unwrap());
                    cmd.args([
                        "--ignored",
                        "--exact",
                        "comment_storage_tests::comment_storage_fault_child",
                        "--nocapture",
                    ])
                    .env("MORS_TEST_COMMENT_PATH", &path)
                    .env("MORS_TEST_COMMENT_OP", op)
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
                        cmd.env("MORS_TEST_COMMENT_TX", "1");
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
                            let output = fs::read_to_string(&log).unwrap();
                            if status.success()
                                && mode == "crash"
                                && output.contains("column-ddl-rejected")
                            {
                                break;
                            }
                            assert!(mode == "fail" && status.success(), "{op} {stage}: {output}");
                            break;
                        }
                        if Instant::now() >= deadline {
                            let _ = child.kill();
                            let _ = child.wait();
                            panic!("comment checkpoint timeout: {op} {stage}");
                        }
                        thread::sleep(Duration::from_millis(10));
                    }
                    let rejected = fs::read_to_string(&log)
                        .unwrap()
                        .contains("column-ddl-rejected");
                    let committed = !rejected && stage.ends_with("after_commit");
                    let engine = Engine::open(&path).unwrap();
                    let mut s = engine.session();
                    if matches!(op, "create" | "table" | "prefix") && !committed {
                        assert!(s.execute("SHOW COLUMNS FROM c", &[], false).is_err());
                    } else {
                        let columns = s.execute("SHOW COLUMNS FROM c", &[], false).unwrap().rows;
                        assert_eq!(
                            columns.len(),
                            if (op == "add" && committed) || op == "prefix" {
                                2
                            } else {
                                1
                            }
                        );
                        if committed {
                            assert_eq!(
                                columns.last().unwrap().last(),
                                Some(&Cell::Text(
                                    if matches!(op, "table" | "prefix") {
                                        ""
                                    } else {
                                        "姓名"
                                    }
                                    .into()
                                ))
                            );
                            if op == "table" {
                                assert_eq!(
                                    s.execute(
                                        "SELECT TABLE_COMMENT FROM information_schema.TABLES WHERE TABLE_NAME='c'",
                                        &[],
                                        false,
                                    )
                                    .unwrap()
                                    .rows,
                                    vec![vec![Cell::Text("表注释".into())]]
                                );
                            }
                            if op == "prefix" {
                                assert_eq!(
                                    s.execute(
                                        "SELECT SUB_PART FROM information_schema.STATISTICS WHERE TABLE_NAME='c' AND INDEX_NAME='uk'",
                                        &[],
                                        false,
                                    )
                                    .unwrap()
                                    .rows,
                                    vec![vec![Cell::Int(255)]]
                                );
                                let prefix = "共".repeat(255);
                                sql(&mut s, &format!("INSERT INTO c VALUES(1,'{prefix}甲')"));
                                assert_eq!(
                                    s.execute(
                                        &format!("INSERT INTO c VALUES(2,'{prefix}乙')"),
                                        &[],
                                        false,
                                    )
                                    .unwrap_err()
                                    .code,
                                    1062
                                );
                            }
                        }
                        if op == "add" {
                            assert_eq!(
                                s.execute("SELECT * FROM c", &[], false).unwrap().rows,
                                vec![if committed {
                                    vec![Cell::Int(1), Cell::Text("default".into())]
                                } else {
                                    vec![Cell::Int(1)]
                                }]
                            );
                        }
                    }
                    drop((s, engine));
                    let db = crate::storage::open_test_database(&path);
                    let tx = db.begin_read().unwrap();
                    assert_eq!(
                        tx.open_table(crate::storage::FORMAT)
                            .unwrap()
                            .get("version")
                            .unwrap()
                            .unwrap()
                            .value(),
                        crate::storage::STORAGE_FORMAT_VERSION
                    );
                }
            }
        }
    }
    let _ = fs::remove_dir_all(&root);
}
