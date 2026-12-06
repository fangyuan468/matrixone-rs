//! Opt-in JOIN observations. Missing measurements are JSON null, not zero.
use std::{
    cell::RefCell,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use serde_json::{Map, Value, json};

static NEXT_INVOCATION: AtomicU64 = AtomicU64::new(1);
#[cfg(test)]
pub(crate) static TEST_FORMAT_CALLS: AtomicU64 = AtomicU64::new(0);

struct StatementState {
    query_id: String,
    output: Arc<crate::scan_diagnostic::OutputState>,
    seen: std::cell::Cell<bool>,
}

thread_local! {
    static CURRENT: RefCell<Option<Rc<StatementState>>> = const { RefCell::new(None) };
}

pub(crate) struct Statement(Option<Rc<StatementState>>);

impl Statement {
    pub(crate) fn start(query_id: &str) -> Self {
        let state = if enabled() {
            crate::scan_diagnostic::initialize_output();
            Some(Rc::new(StatementState {
                query_id: query_id.to_owned(),
                output: Arc::default(),
                seen: std::cell::Cell::new(false),
            }))
        } else {
            None
        };
        Self(CURRENT.with(|current| current.replace(state)))
    }

    pub(crate) fn finish(&self, success: bool) {
        CURRENT.with(|current| {
            if let Some(state) = current.borrow().as_ref().filter(|state| state.seen.get()) {
                crate::scan_diagnostic::enqueue_with(&state.output, Some(false), |buffer| {
                    write!(
                        buffer,
                        "mors_join query_id={} role=terminal sql_status={}",
                        state.query_id,
                        if success { "ok" } else { "error" }
                    )
                });
            }
        });
    }
}

impl Drop for Statement {
    fn drop(&mut self) {
        #[cfg(test)]
        if std::env::var_os("MORS_P1F2_TEST_WAIT").is_some() {
            assert!(crate::scan_diagnostic::wait_for_output_for_test());
        }
        CURRENT.with(|current| {
            current.replace(self.0.take());
        });
    }
}

fn emit(fields: Map<String, Value>, state: &Option<Rc<StatementState>>) {
    if let Some(state) = state {
        state.seen.set(true);
        crate::scan_diagnostic::enqueue_with(&state.output, None, |buffer| {
            #[cfg(test)]
            TEST_FORMAT_CALLS.fetch_add(1, Ordering::Relaxed);
            write!(buffer, "mors_join_event {}", Value::Object(fields))
        });
    }
}

#[cfg(test)]
pub(crate) fn lost_for_test() -> u64 {
    CURRENT.with(|current| current.borrow().as_ref().unwrap().output.lost_for_test())
}

pub(crate) fn enabled() -> bool {
    crate::batch::join_events_enabled()
}

/// An invocation or an attempt owns its counters and emits exactly one terminal record.
pub(crate) struct Event {
    fields: RefCell<Option<Map<String, Value>>>,
    deferred: Option<Records>,
    state: Option<Rc<StatementState>>,
}

pub(crate) type Records = Rc<RefCell<Vec<Map<String, Value>>>>;

/// Settle the carrier at the actual aggregate output boundary.
pub(crate) fn emit_group_rows(
    event: Option<&Event>,
    rows: Vec<(String, crate::types::Row)>,
    precheck: &crate::query::RowPrecheck<'_>,
    emit: &mut crate::types::RowVisitor<'_>,
) -> crate::types::Result<()> {
    let result: crate::types::Result<bool> = (|| {
        if let Some(event) = event {
            event.set("output_stage", "precheck");
        }
        precheck(&rows)?;
        if let Some(event) = event {
            event.set("output_stage", "emit");
        }
        for row in rows {
            if !emit(row)? {
                return Ok(false);
            }
        }
        Ok(true)
    })();
    if let Some(event) = event {
        match &result {
            Ok(true) => event.set("status", "complete"),
            Ok(false) => event.set("status", "stopped"),
            Err(error) => {
                event.set("status", "error");
                event.set("error_code", error.code);
            }
        }
    }
    result.map(|_| ())
}

impl Event {
    pub(crate) fn new(route: &str, node: Value, attempt: usize) -> Self {
        let fields = if enabled() {
            let query =
                serde_json::from_str(&crate::batch::telemetry_query_id()).unwrap_or(Value::Null);
            let mut fields = Map::new();
            fields.insert("event".into(), json!("join"));
            fields.insert("statement_id".into(), query);
            fields.insert("route".into(), json!(route));
            fields.insert("node".into(), node);
            fields.insert(
                "invocation".into(),
                json!(NEXT_INVOCATION.fetch_add(1, Ordering::Relaxed)),
            );
            fields.insert("attempt".into(), json!(attempt));
            fields.insert("status".into(), json!("interrupted"));
            Some(fields)
        } else {
            None
        };
        Self {
            fields: RefCell::new(fields),
            deferred: None,
            state: CURRENT.with(|current| current.borrow().clone()),
        }
    }

    pub(crate) fn defer(&mut self, records: Option<&Records>) {
        self.deferred = records.cloned();
    }

    pub(crate) fn set(&self, name: &str, value: impl Into<Value>) {
        if let Some(fields) = self.fields.borrow_mut().as_mut() {
            fields.insert(name.to_owned(), value.into());
        }
    }

    pub(crate) fn add(&self, name: &str, amount: usize) {
        if let Some(fields) = self.fields.borrow_mut().as_mut() {
            if let Some(value) = fields.get_mut(name) {
                *value = json!(value.as_u64().unwrap_or(0).saturating_add(amount as u64));
            } else {
                fields.insert(name.to_owned(), json!(amount));
            }
        }
    }

    pub(crate) fn invocation(&self) -> Option<u64> {
        self.fields.borrow().as_ref()?.get("invocation")?.as_u64()
    }

    pub(crate) fn append(&self, name: &str, value: Value) {
        if let Some(fields) = self.fields.borrow_mut().as_mut() {
            let list = fields.entry(name.to_owned()).or_insert_with(|| json!([]));
            if let Some(list) = list.as_array_mut() {
                list.push(value);
            }
        }
    }

    pub(crate) fn spill_io(&self) -> Self {
        let fields = self.fields.borrow();
        let mut result = Map::new();
        if let Some(fields) = fields.as_ref() {
            for key in [
                "event",
                "statement_id",
                "route",
                "node",
                "invocation",
                "active_build_attempt",
            ] {
                if let Some(value) = fields.get(key) {
                    result.insert(key.into(), value.clone());
                }
            }
        }
        result.insert("record_type".into(), json!("spill_io"));
        Self {
            fields: RefCell::new(Some(result)),
            deferred: None,
            state: self.state.clone(),
        }
    }

    pub(crate) fn partition(&self, index: usize, build_right: bool) -> Self {
        let event = self.spill_io();
        event.set("record_type", "join_partition");
        event.set("partition", index);
        event.set("build_side", if build_right { "right" } else { "left" });
        event.set("status", "interrupted");
        event
    }

    pub(crate) fn build_attempt(&self, attempt: usize) -> Self {
        let mut fields = self.fields.borrow().as_ref().cloned().unwrap_or_default();
        fields.insert("record_type".into(), json!("build_attempt"));
        fields.insert("attempt".into(), json!(attempt));
        fields.insert("status".into(), json!("interrupted"));
        Self {
            fields: RefCell::new(Some(fields)),
            deferred: None,
            state: self.state.clone(),
        }
    }
}

/// Lifecycle timestamps share CLOCK_MONOTONIC with Linux perf events; the
/// final record is emitted after the observed owner has released its buffers.
pub(crate) struct Lifecycle {
    fields: Map<String, Value>,
    state: Option<Rc<StatementState>>,
}

fn monotonic_ns() -> Value {
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `time` is writable for the duration of the call.
    if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut time) } == 0 {
        json!(
            (time.tv_sec as u64)
                .saturating_mul(1_000_000_000)
                .saturating_add(time.tv_nsec as u64)
        )
    } else {
        Value::Null
    }
}

fn os_thread_id() -> Value {
    #[cfg(target_os = "linux")]
    {
        // SAFETY: gettid takes no pointer arguments and has no side effects.
        json!(unsafe { libc::syscall(libc::SYS_gettid) })
    }
    #[cfg(not(target_os = "linux"))]
    {
        Value::Null
    }
}

impl Lifecycle {
    pub(crate) fn new(
        event: Option<&Event>,
        owner: &str,
        partition: Option<usize>,
    ) -> Option<Self> {
        let event = event?;
        let parent = event.fields.borrow();
        let parent = parent.as_ref()?;
        let mut fields = Map::new();
        for key in [
            "event",
            "statement_id",
            "route",
            "node",
            "invocation",
            "attempt",
            "active_build_attempt",
        ] {
            if let Some(value) = parent.get(key) {
                fields.insert(key.into(), value.clone());
            }
        }
        fields.insert("record_type".into(), json!("allocation_lifecycle"));
        fields.insert("allocation_owner".into(), json!(owner));
        fields.insert("partition".into(), json!(partition));
        fields.insert("clock".into(), json!("CLOCK_MONOTONIC"));
        fields.insert("pid".into(), json!(std::process::id()));
        fields.insert("os_tid".into(), os_thread_id());
        fields.insert("start_ns".into(), monotonic_ns());
        fields.insert("complete_ns".into(), Value::Null);
        Some(Self {
            fields,
            state: event.state.clone(),
        })
    }
    pub(crate) fn set_invocation(&mut self, invocation: u64) {
        self.fields.insert("invocation".into(), json!(invocation));
    }
    pub(crate) fn complete(&mut self) {
        self.fields.insert("complete_ns".into(), monotonic_ns());
        self.fields.insert("complete_os_tid".into(), os_thread_id());
    }
}

impl Drop for Lifecycle {
    fn drop(&mut self) {
        let outcome = if self
            .fields
            .get("complete_ns")
            .is_some_and(|value| !value.is_null())
        {
            "released_after_complete"
        } else {
            "discarded_before_complete"
        };
        self.fields.insert("outcome".into(), json!(outcome));
        self.fields.insert("release_ns".into(), monotonic_ns());
        self.fields.insert("release_os_tid".into(), os_thread_id());
        emit(std::mem::take(&mut self.fields), &self.state);
    }
}

pub(crate) fn flush(records: &Records, error: Option<u16>) {
    for mut fields in records.borrow_mut().drain(..) {
        if fields.get("status") == Some(&json!("interrupted"))
            && let Some(code) = error
        {
            fields.insert("status".into(), json!("error"));
            fields.insert("error_code".into(), json!(code));
        }
        let state = CURRENT.with(|current| current.borrow().clone());
        emit(fields, &state);
    }
}

impl Drop for Event {
    fn drop(&mut self) {
        if let Some(fields) = self.fields.get_mut().take() {
            if let Some(records) = &self.deferred {
                records.borrow_mut().push(fields);
            } else {
                emit(fields, &self.state);
            }
        }
    }
}

#[cfg(test)]
pub(crate) trait TestCommandOutput {
    fn join_test_output(&mut self) -> std::io::Result<std::process::Output>;
    fn join_test_output_raw(&mut self) -> std::io::Result<std::process::Output>;
}

#[cfg(test)]
impl TestCommandOutput for std::process::Command {
    fn join_test_output(&mut self) -> std::io::Result<std::process::Output> {
        // A nonblocking queue can reject a sample under contention. Discard
        // the entire invalid sample; never use its surviving local frames.
        for attempt in 0..3 {
            let result = self.join_test_output_raw()?;
            let lost = result.status.success()
                && String::from_utf8_lossy(&result.stderr).lines().any(|line| {
                    line.starts_with("mors_join query_id=") && line.contains("evidence_status=lost")
                });
            if lost && attempt < 2 {
                eprintln!("JOIN diagnostic sample lost; retrying whole isolated fixture");
                continue;
            }
            if result.status.success() {
                validate_test_output(&result.stderr);
            }
            return Ok(result);
        }
        unreachable!()
    }

    fn join_test_output_raw(&mut self) -> std::io::Result<std::process::Output> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "mors-join-output-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let file = std::fs::File::create(&path)?;
        let result = self
            .env("MORS_P1F2_TEST_WAIT", "1")
            .stderr(std::process::Stdio::from(file))
            .output();
        let bytes = std::fs::read(&path);
        let _ = std::fs::remove_file(&path);
        let mut result = result?;
        result.stderr = bytes?;
        Ok(result)
    }
}

#[cfg(test)]
fn validate_test_output(bytes: &[u8]) {
    let text = std::str::from_utf8(bytes).expect("diagnostic UTF-8");
    let mut statements = std::collections::HashMap::<String, (u64, bool)>::new();
    for line in text.lines().filter(|line| {
        line.starts_with("mors_join_event ") || line.starts_with("mors_join query_id=")
    }) {
        let (payload, crc) = line.rsplit_once(" crc32=").expect("complete CRC");
        assert_eq!(
            u32::from_str_radix(crc, 16).unwrap(),
            crc32fast::hash(payload.as_bytes())
        );
        let (body, tail) = payload.rsplit_once(" event_seq=").expect("event sequence");
        let seq = tail
            .split_whitespace()
            .next()
            .unwrap()
            .parse::<u64>()
            .unwrap();
        let id = if let Some(json) = body.strip_prefix("mors_join_event ") {
            let event: Value = serde_json::from_str(json).unwrap();
            event["statement_id"].as_str().map(str::to_owned)
        } else {
            assert!(
                tail.contains("evidence_status=complete dropped=0"),
                "incomplete JOIN output: {line}"
            );
            Some(
                body.strip_prefix("mors_join query_id=")
                    .unwrap()
                    .split_whitespace()
                    .next()
                    .unwrap()
                    .to_owned(),
            )
        };
        if let Some(id) = id {
            let entry = statements.entry(id).or_default();
            assert!(!entry.1, "event after terminal");
            assert_eq!(seq, entry.0 + 1, "sequence gap");
            entry.0 = seq;
            if body.starts_with("mors_join query_id=") {
                entry.1 = true;
            }
        }
    }
    assert!(
        statements.values().all(|(_, terminal)| *terminal),
        "missing JOIN terminal"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn w4_p1f2_concurrent_scan_cte_join_ledgers() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "execute::tests::w4_p1f1_sql_scan_diagnostic",
                "--nocapture",
            ])
            .env("MORS_P1F1_TEST_CHILD", "1")
            .env("MORS_P1F2_SCAN_JOIN_CHILD", "1")
            .env("MORS_PARALLEL_WORKERS", "2")
            .env("MORS_JOIN_EVENTS", "1")
            .env("MORS_CTE_TELEMETRY", "1")
            .env("MORS_SCAN_DIAGNOSTIC", "1")
            .env_remove("MORS_P1F1_TEST_SINK")
            .env_remove("MORS_EXEC_ROUTE_TRACE")
            .join_test_output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let log = String::from_utf8(output.stderr).unwrap();
        let join_ids: std::collections::HashSet<_> = log
            .lines()
            .filter_map(|line| line.strip_prefix("mors_join_event "))
            .map(|line| {
                serde_json::from_str::<Value>(line.split(" event_seq=").next().unwrap())
                        .unwrap()["statement_id"]
                        .as_str()
                        .unwrap()
                        .to_owned()
            })
            .collect();
        assert_eq!(join_ids.len(), 1);
        let mut ledgers = std::collections::HashMap::<(String, String), (u64, bool)>::new();
        for line in log
            .lines()
            .filter(|line| line.starts_with("mors_scan ") || line.starts_with("mors_cte "))
        {
            let (payload, crc) = line.rsplit_once(" crc32=").unwrap();
            assert_eq!(
                u32::from_str_radix(crc, 16).unwrap(),
                crc32fast::hash(payload.as_bytes())
            );
            let (body, tail) = payload.rsplit_once(" event_seq=").unwrap();
            let (kind, rest) = body.split_once(" query_id=").unwrap();
            let id = rest.split_whitespace().next().unwrap().to_owned();
            let seq = tail
                .split_whitespace()
                .next()
                .unwrap()
                .parse::<u64>()
                .unwrap();
            let entry = ledgers.entry((kind.to_owned(), id)).or_default();
            assert!(!entry.1);
            assert_eq!(seq, entry.0 + 1);
            entry.0 = seq;
            if body.contains(" role=terminal") {
                assert!(tail.contains("evidence_status=complete dropped=0"));
                entry.1 = true;
            }
        }
        assert!(
            ledgers
                .iter()
                .any(|((kind, id), (_, done))| kind == "mors_cte"
                    && join_ids.contains(id)
                    && *done)
        );
        assert!(
            ledgers
                .iter()
                .any(|((kind, id), (_, done))| kind == "mors_scan"
                    && !join_ids.contains(id)
                    && *done)
        );
        assert!(ledgers.values().all(|(_, done)| *done));
    }

    #[test]
    fn w4_p1f2_discard_lost_sample_before_retry() {
        if let Some(path) = std::env::var_os("MORS_P1F2_RETRY_MARKER") {
            let path = std::path::PathBuf::from(path);
            let first = !path.exists();
            std::fs::write(path, "attempted").unwrap();
            let _query = crate::batch::QueryTelemetry::start("retry-test");
            let statement = Statement::start("retry-test");
            let event = Event::new("legacy", if first { "lost" } else { "complete" }.into(), 1);
            if first {
                event.set("large", "x".repeat(4096));
            }
            drop(event);
            statement.finish(true);
            return;
        }
        let path =
            std::env::temp_dir().join(format!("mors-join-retry-marker-{}", std::process::id()));
        assert!(!path.exists());
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "join::diagnostic::tests::w4_p1f2_discard_lost_sample_before_retry",
                "--nocapture",
            ])
            .env("MORS_P1F2_RETRY_MARKER", &path)
            .env("MORS_JOIN_EVENTS", "1")
            .join_test_output()
            .unwrap();
        std::fs::remove_file(path).unwrap();
        assert!(output.status.success());
        let log = String::from_utf8(output.stderr).unwrap();
        assert!(log.contains("\"node\":\"complete\""));
        assert!(!log.contains("evidence_status=lost"));
        assert!(log.contains("evidence_status=complete dropped=0"));
    }

    #[test]
    fn w4_p1f2_oversized_join_invalidates_statement() {
        if std::env::var_os("MORS_P1F2_OVERSIZED_CHILD").is_some() {
            let _query = crate::batch::QueryTelemetry::start("oversized-test");
            let statement = Statement::start("oversized-test");
            let large = Event::new("legacy", "large".into(), 1);
            large.set("large", "x".repeat(4096));
            drop(large);
            drop(Event::new("legacy", "small".into(), 1));
            statement.finish(true);
            return;
        }
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "join::diagnostic::tests::w4_p1f2_oversized_join_invalidates_statement",
                "--nocapture",
            ])
            .env("MORS_P1F2_OVERSIZED_CHILD", "1")
            .env("MORS_JOIN_EVENTS", "1")
            .join_test_output_raw()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let log = String::from_utf8(output.stderr).unwrap();
        let lines: Vec<_> = log
            .lines()
            .filter(|line| line.starts_with("mors_join"))
            .collect();
        assert_eq!(lines.len(), 2);
        for line in &lines {
            let (payload, crc) = line.rsplit_once(" crc32=").unwrap();
            assert_eq!(
                u32::from_str_radix(crc, 16).unwrap(),
                crc32fast::hash(payload.as_bytes())
            );
        }
        assert!(lines[0].contains("\"node\":\"small\""));
        assert!(lines[0].contains(" event_seq=1 "));
        assert!(lines[1].contains(" event_seq=2 evidence_status=lost dropped=1"));
    }

    #[test]
    fn w4_p1f2_concurrent_statement_identity() {
        if std::env::var_os("MORS_P1F2_IDENTITY_CHILD").is_some() {
            let path =
                std::env::temp_dir().join(format!("mors-join-identity-{}", std::process::id()));
            let engine = crate::engine::Engine::open(&path).unwrap();
            let mut setup = engine.session();
            for sql in [
                "CREATE TABLE ja (k INT)",
                "CREATE TABLE jb (k INT)",
                "INSERT INTO ja VALUES (1),(2)",
                "INSERT INTO jb VALUES (1),(2)",
            ] {
                setup.execute(sql, &[], false).unwrap();
            }
            drop(setup);
            let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
            let workers: Vec<_> = [
                "SELECT a.k FROM ja a JOIN jb b ON a.k = b.k ORDER BY a.k",
                "WITH t AS (SELECT k FROM ja) SELECT t.k FROM t JOIN jb b ON t.k = b.k ORDER BY t.k",
            ].into_iter().map(|sql| {
                let engine = engine.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    let mut session = engine.session();
                    barrier.wait();
                    let rows = session.execute(sql, &[], false).unwrap().rows;
                    assert_eq!(rows, vec![vec![crate::types::Cell::Int(1)], vec![crate::types::Cell::Int(2)]]);
                })
            }).collect();
            for worker in workers {
                worker.join().unwrap();
            }
            drop(engine);
            std::fs::remove_dir_all(path).unwrap();
            return;
        }
        for cte in [false, true] {
            let mut command = std::process::Command::new(std::env::current_exe().unwrap());
            command
                .args([
                    "--exact",
                    "join::diagnostic::tests::w4_p1f2_concurrent_statement_identity",
                    "--nocapture",
                ])
                .env("MORS_P1F2_IDENTITY_CHILD", "1")
                .env("MORS_JOIN_EVENTS", "1")
                .env_remove("MORS_SCAN_DIAGNOSTIC")
                .env_remove("MORS_CTE_TELEMETRY")
                .env_remove("MORS_EXEC_ROUTE_TRACE");
            if cte {
                command
                    .env("MORS_CTE_TELEMETRY", "1")
                    .env("MORS_SCAN_DIAGNOSTIC", "1");
            }
            let output = command.join_test_output().unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let log = String::from_utf8(output.stderr).unwrap();
            let ids: std::collections::HashSet<_> = log
                .lines()
                .filter_map(|line| line.strip_prefix("mors_join_event "))
                .map(|line| {
                    serde_json::from_str::<Value>(line.split(" event_seq=").next().unwrap())
                        .unwrap()["statement_id"]
                        .as_str()
                        .unwrap()
                        .to_owned()
                })
                .collect();
            assert_eq!(ids.len(), 2);
            if cte {
                let mut cte_ids = std::collections::HashMap::<String, (u64, bool)>::new();
                for line in log.lines().filter(|line| line.starts_with("mors_cte ")) {
                    let (payload, crc) = line.rsplit_once(" crc32=").unwrap();
                    assert_eq!(
                        u32::from_str_radix(crc, 16).unwrap(),
                        crc32fast::hash(payload.as_bytes())
                    );
                    let (body, tail) = payload.rsplit_once(" event_seq=").unwrap();
                    let id = body
                        .strip_prefix("mors_cte query_id=")
                        .unwrap()
                        .split_whitespace()
                        .next()
                        .unwrap()
                        .to_owned();
                    assert!(ids.contains(&id));
                    let seq = tail
                        .split_whitespace()
                        .next()
                        .unwrap()
                        .parse::<u64>()
                        .unwrap();
                    let entry = cte_ids.entry(id).or_default();
                    assert_eq!(seq, entry.0 + 1);
                    entry.0 = seq;
                    if body.contains(" role=terminal ") {
                        assert!(tail.contains("evidence_status=complete dropped=0"));
                        entry.1 = true;
                    }
                }
                assert_eq!(cte_ids.len(), 1);
                assert!(cte_ids.values().all(|(_, terminal)| *terminal));
            }
        }
    }

    #[test]
    fn w4_p1f2_r2_aggregate_output_terminal() {
        if std::env::var_os("MORS_P1F2_R2_OUTPUT_CHILD").is_some() {
            let _statement = Statement::start("test-output");
            for scenario in ["precheck_error", "emit_error", "stop", "complete"] {
                let event = Event::new("legacy", scenario.into(), 1);
                let rows = vec![(String::new(), vec![crate::types::Cell::Int(1)])];
                let result = emit_group_rows(
                    Some(&event),
                    rows,
                    &|_| {
                        if scenario == "precheck_error" {
                            Err(crate::types::Error::resource("injected precheck"))
                        } else {
                            Ok(())
                        }
                    },
                    &mut |_| match scenario {
                        "emit_error" => Err(crate::types::Error::new(
                            1317,
                            "70100",
                            "injected cancellation",
                        )),
                        "stop" => Ok(false),
                        _ => Ok(true),
                    },
                );
                match scenario {
                    "precheck_error" => assert_eq!(result.unwrap_err().code, 1037),
                    "emit_error" => assert_eq!(result.unwrap_err().code, 1317),
                    _ => assert!(result.is_ok()),
                }
            }
            return;
        }
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "join::diagnostic::tests::w4_p1f2_r2_aggregate_output_terminal",
                "--nocapture",
            ])
            .env("MORS_P1F2_R2_OUTPUT_CHILD", "1")
            .env("MORS_JOIN_EVENTS", "1")
            .join_test_output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stderr = String::from_utf8(output.stderr).unwrap();
        if std::env::var_os("MORS_P1F2_RAW_EVENTS").is_some() {
            eprintln!("{stderr}");
        }
        let events = stderr
            .lines()
            .filter_map(|l| l.strip_prefix("mors_join_event "))
            .map(|l| serde_json::from_str::<Value>(l.split(" event_seq=").next().unwrap()).unwrap())
            .collect::<Vec<_>>();
        for (node, status, stage, code) in [
            ("precheck_error", "error", "precheck", Some(1037)),
            ("emit_error", "error", "emit", Some(1317)),
            ("stop", "stopped", "emit", None),
            ("complete", "complete", "emit", None),
        ] {
            let e = events.iter().find(|e| e["node"] == node).unwrap();
            assert_eq!(e["status"], status);
            assert_eq!(e["output_stage"], stage);
            assert_eq!(e["error_code"].as_u64(), code);
        }
    }
}
