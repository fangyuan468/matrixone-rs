use crate::engine::Engine;
use crate::exec_guard::{ExecutionKnobs, with_knobs};
use crate::join::BATCH_PROBE_TRACE;
use std::path::PathBuf;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

struct TestDir(PathBuf);

impl TestDir {
    fn new() -> Self {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path =
            std::env::temp_dir().join(format!("mors-join-diag-{}-{nonce}", std::process::id()));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn join_diag_subprocess() {
    if let Some(batch) = std::env::var_os("MORS_JOIN_DIAG_TEST_CHILD") {
        let batch = batch == "batch";
        let _guard = with_knobs(ExecutionKnobs {
            disable_batch_probe: !batch,
            disable_runtime_filter: true,
            ..ExecutionKnobs::default()
        });
        let dir = TestDir::new();
        let engine = Engine::open(&dir.0).unwrap();
        let mut session = engine.session();
        for sql in [
            "CREATE TABLE diag_a(k INT, v INT)",
            "CREATE TABLE diag_b(k INT, v INT)",
            "INSERT INTO diag_a VALUES (1,1),(1,0),(2,1),(7,1)",
            "INSERT INTO diag_b VALUES (1,1),(1,1),(3,1)",
        ] {
            session.execute(sql, &[], false).unwrap();
        }
        BATCH_PROBE_TRACE.with(|trace| *trace.borrow_mut() = (0, 0, 0));
        for mode in ["INNER", "LEFT", "RIGHT", "FULL"] {
            let sql = format!(
                "SELECT a.k,a.v,b.k,b.v FROM diag_a a {mode} JOIN diag_b b ON a.k=b.k AND a.v>=b.v ORDER BY a.k,a.v,b.k,b.v"
            );
            let rows = session.execute(&sql, &[], false).unwrap().rows;
            println!("\nRESULT={}", serde_json::to_string(&rows).unwrap());
        }
        let rows = session
            .execute(
                "SELECT a.k,a.v,b.k,b.v FROM diag_a a LEFT JOIN diag_b b ON a.k=b.k AND a.v>=b.v LIMIT 1",
                &[],
                false,
            )
            .unwrap()
            .rows;
        assert_eq!(rows.len(), 1);
        println!("\nRESULT={}", serde_json::to_string(&rows).unwrap());
        let trace = BATCH_PROBE_TRACE.with(|trace| *trace.borrow());
        if batch {
            assert!(trace.0 > 0, "batch probe was not reached");
        } else {
            assert_eq!(trace.0, 0);
        }
        return;
    }

    let run = |enabled: bool, batch: bool| {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "storage::column_engine_read::join_diag_tests::join_diag_subprocess",
                "--nocapture",
            ])
            .env(
                "MORS_JOIN_DIAG_TEST_CHILD",
                if batch { "batch" } else { "row" },
            )
            .env_remove("MORS_JOIN_DIAG")
            .env_remove("MORS_BATCH_OPERATOR_TRACE");
        if enabled {
            command.env("MORS_JOIN_DIAG", "1");
        }
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "child failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8(output.stdout).unwrap();
        let rows: Vec<_> = stdout
            .lines()
            .filter(|line| line.starts_with("RESULT="))
            .map(str::to_owned)
            .collect();
        assert_eq!(rows.len(), 5, "{stdout}");
        let stderr = String::from_utf8(output.stderr).unwrap();
        let diagnostics: Vec<serde_json::Value> = stderr
            .lines()
            .filter(|line| line.starts_with('{'))
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        (rows, diagnostics)
    };
    let (reference, off) = run(false, false);
    assert!(off.is_empty());
    let (row_results, row_events) = run(true, false);
    let (batch_results, batch_events) = run(true, true);
    assert_eq!(reference, row_results);
    assert_eq!(reference, batch_results);
    let probes = |events: &[serde_json::Value]| {
        let admissions: Vec<_> = events
            .iter()
            .filter(|d| d["event"] == "join_side_admission")
            .collect();
        let attempts: Vec<_> = events
            .iter()
            .filter(|d| d["event"] == "join_build_attempt")
            .collect();
        let probes: Vec<_> = events.iter().filter(|d| d.get("mode").is_some()).collect();
        assert_eq!(
            (admissions.len(), attempts.len(), probes.len()),
            (5, 5, 5),
            "{events:?}"
        );
        for (index, group) in events.chunks(3).enumerate() {
            assert_eq!(group.len(), 3, "{events:?}");
            let side = ["right", "right", "left", "right", "right"][index];
            assert_eq!(group[0]["event"], "join_side_admission");
            assert_eq!(group[0]["node"], serde_json::json!([0, 2]));
            assert_eq!(group[0]["initial_side"], side);
            assert_eq!(group[1]["event"], "join_build_attempt");
            assert_eq!(group[1]["node"], group[0]["node"]);
            assert_eq!(group[1]["attempt"], 1);
            assert_eq!(group[1]["side"], side);
            assert_eq!(group[1]["carrier"], "rows");
            assert_eq!(
                group[2]["mode"],
                ["inner", "left", "right", "full", "left"][index]
            );
        }
        probes.into_iter().cloned().collect::<Vec<_>>()
    };
    let row = probes(&row_events);
    let batch = probes(&batch_events);
    for diagnostics in [&row, &batch] {
        for (index, diag) in diagnostics[..4].iter().enumerate() {
            assert_eq!(diag.as_object().unwrap().len(), 10);
            assert_eq!(diag["mode"], ["inner", "left", "right", "full"][index]);
            assert_eq!(diag["spilled"], false);
            assert_eq!(diag["rf_enabled"], false);
            assert!(diag["row_materialize_ms"].as_f64().unwrap() >= 0.0);
            assert!(diag["total_probe_ms"].as_f64().unwrap() >= 0.0);
            assert_eq!(
                diag["probe_rows_matched"],
                if index == 2 { 2 } else { 1 },
                "{diag}"
            );
            assert_eq!(diag["probe_rows_in"], if index == 2 { 3 } else { 4 });
            assert_eq!(diag["build_rows"], if index == 2 { 4 } else { 3 });
        }
    }
    // The row path stops as soon as LIMIT consumes one output. A stored
    // batch may have already looked up more rows before emitting that row.
    assert_eq!(row[4]["mode"], "left");
    assert_eq!(row[4]["probe_rows_in"], 1);
    assert_eq!(row[4]["probe_rows_matched"], 1);
    assert_eq!(batch[4]["used_batch_probe"], true);
    assert_eq!(batch[4]["probe_rows_in"], 4);
    assert_eq!(batch[4]["probe_rows_matched"], 1);
    assert!(
        row.iter()
            .all(|d| d["probe_batches"] == 0 && d["used_batch_probe"] == false)
    );
    assert!(
        batch
            .iter()
            .any(|d| d["probe_batches"].as_u64().unwrap() > 0 && d["used_batch_probe"] == true)
    );
}

#[test]
fn join_diag_existing_batch_paths() {
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "join::runtime_filter_tests::signed_batch_probe_materializes_only_hits_and_falls_back",
            "--nocapture",
        ])
        .env("MORS_JOIN_DIAG", "1")
        .env_remove("MORS_BATCH_OPERATOR_TRACE")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8(output.stderr).unwrap();
    let diagnostics: Vec<serde_json::Value> = stderr
        .lines()
        .filter(|line| line.starts_with('{'))
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    // The referenced test asserts the stored scan, intermediate batch,
    // fallback, outer join and duplicate-key result paths were reached.
    assert!(diagnostics.iter().any(|d| d["probe_rows_in"] == 2501
        && d["probe_rows_matched"] == 1
        && d["used_batch_probe"] == true));
    assert!(diagnostics.iter().any(|d| d["build_rows"] == 4
        && d["probe_rows_in"] == 3
        && d["probe_rows_matched"] == 3
        && d["probe_batches"] == 1
        && d["used_batch_probe"] == true));
}
