//! Name metadata and its reader gate must have the same commit boundary.
use crate::engine::{Engine, Session};
use crate::kv::ReadableDatabase;
use crate::kv::ReadableTable;
use std::{
    fs,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

// setup, mutation, probe. A successful probe observes the new metadata.
const CASES: &[(&str, &str, &str)] = &[
    ("", "CREATE DATABASE `库`", "USE `库`"),
    ("", "CREATE TABLE `表`(i INT)", "SELECT i FROM `表`"),
    ("", "CREATE TABLE t(`列` INT)", "SELECT `列` FROM t"),
    (
        "CREATE TABLE t(i INT)",
        "ALTER TABLE t ADD COLUMN `列` INT",
        "SELECT `列` FROM t",
    ),
    (
        "CREATE TABLE t(i INT)",
        "ALTER TABLE t RENAME COLUMN i TO `列`",
        "SELECT `列` FROM t",
    ),
    (
        "CREATE TABLE t(i INT)",
        "CREATE INDEX `索引` ON t(i)",
        "DROP INDEX `索引` ON t",
    ),
    (
        "",
        "CREATE TABLE t(i INT, INDEX `索引`(i))",
        "SELECT i FROM t",
    ),
    (
        "CREATE TABLE t(i INT)",
        "CREATE VIEW `视图` AS SELECT i FROM t",
        "SELECT i FROM `视图`",
    ),
    (
        "CREATE TABLE t(i INT)",
        "CREATE VIEW v AS SELECT i AS `列` FROM t",
        "SELECT `列` FROM v",
    ),
];
fn sql(s: &mut Session, text: &str) {
    s.execute(text, &[], false).unwrap();
}

#[test]
#[ignore = "subprocess fixture for the parent fault-injection test"]
fn unicode_name_fault_child() {
    let path = std::env::var("MORS_TEST_UNICODE_PATH").expect("missing parent test fixture");
    let case = std::env::var("MORS_TEST_UNICODE_CASE")
        .unwrap()
        .parse::<usize>()
        .unwrap();
    let engine = Engine::open(std::path::Path::new(&path)).unwrap();
    let mut s = engine.session();
    sql(&mut s, "BEGIN");
    let stage = std::env::var("MORS_TEST_OWNERSHIP_FAIL")
        .or_else(|_| std::env::var("MORS_TEST_OWNERSHIP_CRASH"))
        .unwrap();
    if let Err(error) = s.execute(CASES[case].1, &[], false) {
        if error.code == 1235 {
            println!("column-ddl-rejected");
            return;
        }
        panic!("{stage}: {error:?}");
    }
    let error = s.execute("COMMIT", &[], false).unwrap_err();
    assert!(
        error.message.contains("injected ownership failure"),
        "{stage}: {error:?}"
    );
}

#[test]
fn unicode_names_and_reader_gate_recover_together_after_fault_or_kill() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(
        "../../target/unicode-name-faults-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    for (case, &(setup, _, probe)) in CASES.iter().enumerate() {
        for stage in ["transaction_before_commit", "transaction_after_commit"] {
            for mode in ["fail", "crash"] {
                let path = root.join(format!("{case}-{stage}-{mode}"));
                let engine = Engine::open(&path).unwrap();
                let mut s = engine.session();
                if !setup.is_empty() {
                    sql(&mut s, setup);
                    sql(&mut s, "INSERT INTO t VALUES(42)");
                }
                drop((s, engine));
                let log = path.join("child.log");
                let stderr = path.join("child.stderr.log");
                let mut child = Command::new(std::env::current_exe().unwrap())
                    .args([
                        "--ignored",
                        "--exact",
                        "unicode_name_storage_tests::unicode_name_fault_child",
                        "--nocapture",
                    ])
                    .env("MORS_TEST_UNICODE_PATH", &path)
                    .env("MORS_TEST_UNICODE_CASE", case.to_string())
                    .env(
                        if mode == "fail" {
                            "MORS_TEST_OWNERSHIP_FAIL"
                        } else {
                            "MORS_TEST_OWNERSHIP_CRASH"
                        },
                        stage,
                    )
                    .stdout(Stdio::from(fs::File::create(&log).unwrap()))
                    .stderr(Stdio::from(fs::File::create(&stderr).unwrap()))
                    .spawn()
                    .unwrap();
                let deadline = Instant::now() + Duration::from_secs(15);
                loop {
                    if mode == "crash"
                        && fs::read_to_string(&log)
                            .unwrap()
                            .contains(&format!("ownership-checkpoint:{stage}"))
                    {
                        child.kill().unwrap();
                        let status = child.wait().unwrap();
                        if case == 4 && stage == "transaction_before_commit" {
                            eprintln!(
                                "Unicode case {case} {stage} {mode}: {status}; stdout: {:?}; stderr: {:?}",
                                fs::read_to_string(&log).unwrap(),
                                fs::read_to_string(&stderr).unwrap()
                            );
                        }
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
                        if case == 4 && stage == "transaction_before_commit" {
                            eprintln!(
                                "Unicode case {case} {stage} {mode}: {status}; stdout: {:?}; stderr: {:?}",
                                fs::read_to_string(&log).unwrap(),
                                fs::read_to_string(&stderr).unwrap()
                            );
                        }
                        assert!(
                            mode == "fail" && status.success(),
                            "{case} {stage} {mode}: {status}; stdout: {}; stderr: {}",
                            fs::read_to_string(&log).unwrap(),
                            fs::read_to_string(&stderr).unwrap()
                        );
                        break;
                    }
                    if Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        panic!(
                            "Unicode checkpoint timeout: {case} {stage} {mode}; stdout: {}; stderr: {}",
                            fs::read_to_string(&log).unwrap(),
                            fs::read_to_string(&stderr).unwrap()
                        );
                    }
                    thread::sleep(Duration::from_millis(10));
                }
                let rejected = fs::read_to_string(&log)
                    .unwrap()
                    .contains("column-ddl-rejected");
                let committed = !rejected && stage == "transaction_after_commit";
                {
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
                let engine = Engine::open(&path).unwrap();
                let mut s = engine.session();
                assert_eq!(
                    s.execute(probe, &[], false).is_ok(),
                    committed,
                    "{case} {stage} {mode}"
                );
                if !setup.is_empty() {
                    let rows = s.execute("SELECT * FROM t", &[], false).unwrap().rows;
                    assert_eq!(rows[0].first(), Some(&crate::types::Cell::Int(42)));
                }
                if case == 4 && stage == "transaction_before_commit" {
                    eprintln!(
                        "Unicode case {case} {stage} {mode}: recovered format 67, renamed-column probe rejected, original row 42 retained"
                    );
                }
            }
        }
    }
    let _ = fs::remove_dir_all(&root);
}
