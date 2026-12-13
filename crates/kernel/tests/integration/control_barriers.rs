use crate::common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine, Reply, TransactionIsolation};

fn only_text(reply: &Reply) -> &str {
    assert_eq!(reply.rows.len(), 1);
    assert_eq!(reply.rows[0].len(), 1);
    match &reply.rows[0][0] {
        Cell::Text(value) => value,
        other => panic!("expected text control result, got {other:?}"),
    }
}

fn assert_ok(reply: &Reply, method: &str) {
    assert_eq!(reply.columns[0].kind, "varchar");
    assert_eq!(reply.columns[0].length, None);
    let value: serde_json::Value = serde_json::from_str(only_text(reply)).unwrap();
    assert_eq!(value["method"], method);
    assert_eq!(value["result"][0]["returnStr"], "OK");
    assert!(only_text(reply).ends_with("\n"));
}

#[test]
fn flush_and_checkpoint_preserve_transaction_and_prepare_boundaries() {
    let fixture = Fixture::new();
    let mut sys = fixture.session();
    sql(&mut sys, "CREATE TABLE barrier_t(id INT PRIMARY KEY)");
    sql(&mut sys, "INSERT INTO barrier_t VALUES (42)");

    let flush = sql(&mut sys, "SELECT mo_ctl('dn','flush','default.barrier_t')");
    assert_eq!(
        flush.columns[0].name,
        "mo_ctl(dn, flush, default.barrier_t)"
    );
    assert_ok(&flush, "Flush");

    let relation_id = sql(
        &mut sys,
        "SELECT rel_id FROM mo_catalog.mo_tables WHERE reldatabase='default' AND relname='barrier_t'",
    );
    let id = match &relation_id.rows[0][0] {
        Cell::UInt(id) => *id,
        Cell::Int(id) => u64::try_from(*id).unwrap(),
        other => panic!("unexpected relation id {other:?}"),
    };
    assert_ok(
        &sql(&mut sys, &format!("SELECT mo_ctl('dn','flush','{id}')")),
        "Flush",
    );

    sql(&mut sys, "BEGIN");
    sql(&mut sys, "INSERT INTO barrier_t VALUES (99)");
    assert_ok(
        &sql(&mut sys, "SELECT mo_ctl('dn','flush','default.barrier_t')"),
        "Flush",
    );
    assert_ok(
        &sql(&mut sys, "SELECT mo_ctl('dn','checkpoint','')"),
        "Checkpoint",
    );
    assert_ok(
        &sql(&mut sys, "SELECT mo_ctl('dn','globalcheckpoint','1.5s')"),
        "GlobalCheckpoint",
    );

    let mut other = fixture.session();
    assert!(
        sql(&mut other, "SELECT id FROM barrier_t WHERE id=99")
            .rows
            .is_empty()
    );
    assert_eq!(
        sql(&mut sys, "SELECT id FROM barrier_t WHERE id=99").rows,
        vec![vec![Cell::Int(99)]]
    );
    sql(&mut sys, "ROLLBACK");
    assert!(
        sql(&mut other, "SELECT id FROM barrier_t WHERE id=99")
            .rows
            .is_empty()
    );
    assert_eq!(
        sql(&mut other, "SELECT id FROM barrier_t WHERE id=42").rows,
        vec![vec![Cell::Int(42)]]
    );

    let prepared = sys
        .execute(
            "SELECT mo_ctl('dn','flush','default.barrier_t') AS barrier",
            &[],
            true,
        )
        .unwrap();
    assert!(prepared.rows.is_empty());
    assert_eq!(prepared.columns[0].kind, "varchar");
    assert_eq!(prepared.columns[0].length, None);
    assert_eq!(prepared.columns[0].name, "barrier");
    assert_ok(
        &sys.execute(
            "SELECT mo_ctl('dn','flush','default.barrier_t') AS barrier",
            &[],
            false,
        )
        .unwrap(),
        "Flush",
    );

    let engine = fixture.engine.as_ref().unwrap();
    sql(
        &mut sys,
        "CREATE ACCOUNT barrier_account ADMIN_NAME admin IDENTIFIED BY 'synthetic'",
    );
    let tenant = engine
        .internal_account_admin("barrier_account", "admin")
        .unwrap()
        .unwrap()
        .tenant;
    let mut admin = engine.session_for_tenant(tenant).unwrap();
    sql(&mut admin, "CREATE DATABASE barrier_db");
    sql(&mut admin, "USE barrier_db");
    sql(&mut admin, "CREATE TABLE barrier_t(id INT PRIMARY KEY)");
    assert_ok(
        &sql(
            &mut sys,
            &format!("SELECT mo_ctl('dn','flush','barrier_db.barrier_t.{tenant}')"),
        ),
        "Flush",
    );

    for query in [
        "SELECT mo_ctl('cn','flush','default.barrier_t')",
        "SELECT mo_ctl('dn','flush','default.missing')",
        "SELECT mo_ctl('dn','flush','not-a-table-id')",
        "SELECT mo_ctl('dn','checkpoint','1')",
    ] {
        assert!(sys.execute(query, &[], false).is_err(), "{query}");
    }
}

#[test]
fn column_flush_by_name_preserves_authorization_and_transaction() {
    let fixture = Fixture::new();
    let path = fixture.path.join("column");
    let engine = Engine::open_service(&path, TransactionIsolation::ReadCommitted, true).unwrap();
    let mut sys = engine.session();
    let mut reader = engine.session();
    sql(&mut sys, "USE default");
    sql(&mut sys, "CREATE TABLE barrier_t(id INT PRIMARY KEY)");
    sql(&mut sys, "INSERT INTO barrier_t VALUES (42)");
    sql(
        &mut sys,
        "CREATE ACCOUNT barrier_account ADMIN_NAME admin IDENTIFIED BY 'synthetic'",
    );
    let tenant = engine
        .internal_account_admin("barrier_account", "admin")
        .unwrap()
        .unwrap()
        .tenant;
    let mut admin = engine.session_for_tenant(tenant).unwrap();
    sql(&mut admin, "CREATE DATABASE barrier_db");
    sql(
        &mut admin,
        "CREATE TABLE barrier_db.barrier_t(id INT PRIMARY KEY)",
    );

    let by_name = "SELECT mo_ctl('dn','flush','default.barrier_t') AS barrier";
    let missing = "SELECT mo_ctl('dn','flush','default.missing') AS barrier";
    let prepared = sys.execute(missing, &[], true).unwrap();
    assert!(prepared.rows.is_empty());
    assert_eq!(prepared.columns[0].name, "barrier");
    assert_eq!(sys.execute(missing, &[], false).unwrap_err().code, 1146);
    for prepare in [false, true] {
        assert_eq!(
            admin.execute(by_name, &[], prepare).unwrap_err().code,
            20101
        );
    }

    let relation_id = sql(
        &mut sys,
        "SELECT rel_id FROM mo_catalog.mo_tables WHERE reldatabase='default' AND relname='barrier_t'",
    );
    let id = match &relation_id.rows[0][0] {
        Cell::UInt(id) => *id,
        Cell::Int(id) => u64::try_from(*id).unwrap(),
        other => panic!("unexpected relation id {other:?}"),
    };
    sql(&mut sys, "BEGIN");
    sql(&mut sys, "INSERT INTO barrier_t VALUES (99)");
    for query in [
        by_name.to_owned(),
        "SELECT mo_ctl('dn','flush','default.barrier_t.0')".to_owned(),
        format!("SELECT mo_ctl('dn','flush','barrier_db.barrier_t.{tenant}')"),
        format!("SELECT mo_ctl('dn','flush','{id}')"),
    ] {
        let reply = sql(&mut sys, &query);
        assert_ok(&reply, "Flush");
        assert!(reply.in_transaction);
    }
    let lookup = "SELECT id FROM default.barrier_t ORDER BY id";
    assert_eq!(
        sql(&mut sys, lookup).rows,
        vec![vec![Cell::Int(42)], vec![Cell::Int(99)]]
    );
    assert_eq!(sql(&mut reader, lookup).rows, vec![vec![Cell::Int(42)]]);
    sql(&mut sys, "ROLLBACK");
    assert_eq!(sql(&mut reader, lookup).rows, vec![vec![Cell::Int(42)]]);
}

#[test]
fn committed_control_barrier_recovers_after_process_kill() {
    let mut fixture = Fixture::new();
    fixture.engine.take();
    let log = fixture.path.join("control-child.log");
    let output = std::fs::File::create(&log).unwrap();
    let errors = output.try_clone().unwrap();
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .arg("--exact")
        .arg(crate::common::spawned_test_name(concat!(
            module_path!(),
            "::control_barrier_child"
        )))
        .arg("--ignored")
        .arg("--nocapture")
        .env("MORS_CONTROL_CHILD", &fixture.path)
        .stdout(std::process::Stdio::from(output))
        .stderr(std::process::Stdio::from(errors))
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !std::fs::read_to_string(&log)
        .unwrap_or_default()
        .contains("control-barrier:committed")
    {
        assert!(
            child.try_wait().unwrap().is_none(),
            "control child exited: {}",
            std::fs::read_to_string(&log).unwrap_or_default()
        );
        assert!(
            std::time::Instant::now() < deadline,
            "control child timed out"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    child.kill().unwrap();
    child.wait().unwrap();

    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut sys = fixture.session();
    assert_eq!(
        sql(&mut sys, "SELECT id FROM barrier_kill ORDER BY id").rows,
        vec![vec![Cell::Int(7)], vec![Cell::Int(8)]]
    );
}

#[test]
#[ignore = "spawned by committed_control_barrier_recovers_after_process_kill"]
fn control_barrier_child() {
    use std::io::Write;
    let path = std::env::var_os("MORS_CONTROL_CHILD").unwrap();
    let engine = Engine::open(std::path::Path::new(&path)).unwrap();
    let mut sys = engine.session();
    sql(&mut sys, "CREATE TABLE barrier_kill(id INT PRIMARY KEY)");
    sql(&mut sys, "INSERT INTO barrier_kill VALUES (7),(8)");
    assert_ok(
        &sql(
            &mut sys,
            "SELECT mo_ctl('dn','flush','default.barrier_kill')",
        ),
        "Flush",
    );
    assert_ok(
        &sql(&mut sys, "SELECT mo_ctl('dn','checkpoint','')"),
        "Checkpoint",
    );
    assert_ok(
        &sql(&mut sys, "SELECT mo_ctl('dn','globalcheckpoint','')"),
        "GlobalCheckpoint",
    );
    println!("control-barrier:committed");
    std::io::stdout().flush().unwrap();
    loop {
        std::thread::park();
    }
}
