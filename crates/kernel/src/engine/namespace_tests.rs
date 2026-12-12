use super::*;
use std::{
    fs,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

#[test]
#[ignore = "subprocess fixture for the parent fault-injection test"]
fn fault_child() {
    let path = std::env::var("MORS_TEST_NAMESPACE_PATH").expect("missing parent test fixture");
    let engine = Engine::open(Path::new(&path)).unwrap();
    let result = engine.create_tenant_namespace(5);
    if std::env::var("MORS_TEST_NAMESPACE_FAIL").is_ok() {
        assert!(result.is_err());
        assert!(engine.stopped.load(Ordering::Acquire));
    } else {
        panic!("crash checkpoint unexpectedly returned");
    }
}

#[test]
fn namespace_failure_and_crash_are_atomic() {
    let exe = std::env::current_exe().unwrap();
    for (mode, stages) in [
        ("fail", &["marker", "database", "before_commit"][..]),
        (
            "crash",
            &["marker", "database", "before_commit", "after_commit"][..],
        ),
    ] {
        for stage in stages {
            let path = std::env::temp_dir().join(format!(
                "mors-namespace-fault-{}-{mode}-{stage}",
                std::process::id()
            ));
            fs::create_dir(&path).unwrap();
            let log_path = path.join("child.log");
            let log = fs::File::create(&log_path).unwrap();
            let mut child = Command::new(&exe)
                .args([
                    "--ignored",
                    "--exact",
                    "engine::namespace_tests::fault_child",
                    "--nocapture",
                ])
                .env("MORS_TEST_NAMESPACE_PATH", &path)
                .env(
                    if mode == "fail" {
                        "MORS_TEST_NAMESPACE_FAIL"
                    } else {
                        "MORS_TEST_NAMESPACE_CRASH"
                    },
                    stage,
                )
                .stdout(Stdio::from(log))
                .spawn()
                .unwrap();
            if mode == "fail" {
                assert!(child.wait().unwrap().success());
            } else {
                let deadline = Instant::now() + Duration::from_secs(15);
                loop {
                    if fs::read_to_string(&log_path)
                        .unwrap()
                        .contains(&format!("namespace-checkpoint:{stage}"))
                    {
                        break;
                    }
                    if child.try_wait().unwrap().is_some() || Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        panic!("child did not reach {stage}");
                    }
                    thread::sleep(Duration::from_millis(10));
                }
                child.kill().unwrap();
                child.wait().unwrap();
            }
            let engine = Engine::open(&path).unwrap();
            let exists = engine.session_for_tenant(5).is_ok();
            assert_eq!(exists, mode == "crash" && *stage == "after_commit");
            if !exists {
                engine.create_tenant_namespace(5).unwrap();
            }
            let mut session = engine.session_for_tenant(5).unwrap();
            session
                .execute("CREATE TABLE t(id INT PRIMARY KEY)", &[], false)
                .unwrap();
            drop(session);
            drop(engine);
            fs::remove_dir_all(path).unwrap();
        }
    }
}
