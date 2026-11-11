use crate::engine::{Cell, Engine};
use std::{
    fs,
    path::Path,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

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
