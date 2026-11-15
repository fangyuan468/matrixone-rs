//! Column metadata and minimum reader version share the existing DDL transaction.
use crate::engine::{Cell, Engine, Session};
use redb::ReadableDatabase;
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
fn comment_storage_fault_child() {
    let Ok(path) = std::env::var("MORS_TEST_COMMENT_PATH") else {
        return;
    };
    let engine = Engine::open(std::path::Path::new(&path)).unwrap();
    let mut s = engine.session();
    let transaction = std::env::var_os("MORS_TEST_COMMENT_TX").is_some();
    if transaction {
        sql(&mut s, "BEGIN");
    }
    let statement = if std::env::var("MORS_TEST_COMMENT_OP").unwrap() == "create" {
        "CREATE TABLE c(v TEXT DEFAULT 'default' COMMENT '姓名')"
    } else {
        "ALTER TABLE c ADD COLUMN v TEXT DEFAULT 'default' COMMENT '姓名'"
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
fn comments_and_format_recover_together_after_fault_or_kill() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(
        "../../target/comment-storage-faults-{}",
        std::process::id()
    ));
    fs::create_dir_all(&root).unwrap();
    for op in ["create", "add"] {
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
                            panic!("comment checkpoint timeout: {op} {stage}");
                        }
                        thread::sleep(Duration::from_millis(10));
                    }
                    let committed = stage.ends_with("after_commit");
                    let engine = Engine::open(&path).unwrap();
                    let mut s = engine.session();
                    if op == "create" && !committed {
                        assert!(s.execute("SHOW COLUMNS FROM c", &[], false).is_err());
                    } else {
                        let columns = s.execute("SHOW COLUMNS FROM c", &[], false).unwrap().rows;
                        assert_eq!(columns.len(), if op == "add" && committed { 2 } else { 1 });
                        if committed {
                            assert_eq!(
                                columns.last().unwrap().last(),
                                Some(&Cell::Text("姓名".into()))
                            );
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
                    let db = redb::Database::open(path.join("mors.redb")).unwrap();
                    let tx = db.begin_read().unwrap();
                    assert_eq!(
                        tx.open_table(crate::storage::FORMAT)
                            .unwrap()
                            .get("version")
                            .unwrap()
                            .unwrap()
                            .value(),
                        if op == "create" && !committed { 1 } else { 67 }
                    );
                }
            }
        }
    }
}
