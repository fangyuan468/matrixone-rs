mod common;

use common::{Fixture, sql};
use mors_kernel::engine::Cell;

#[test]
fn idle_timeout_assignments_match_session_reads_and_leave_peers_alone() {
    let fixture = Fixture::new();
    let mut a = fixture.session();
    let mut b = fixture.session();
    assert_eq!(a.initialize_client_timeout(false), 86_400);
    assert_eq!(
        sql(&mut a, "SET SESSION wait_timeout = 1+2").wait_timeout,
        3
    );
    assert_eq!(
        sql(&mut a, "SET @@session.interactive_timeout = '8'").wait_timeout,
        0
    );
    for (set, code) in [
        ("SET wait_timeout = 0", 20101),
        ("SET wait_timeout = -1", 20101),
        ("SET wait_timeout = 2.5", 20101),
        ("SET wait_timeout = 2.0", 20101),
        ("SET wait_timeout = NULL", 20101),
        ("SET wait_timeout = 86401", 20301),
        ("SET interactive_timeout = 86401", 20301),
        ("SET wait_timeout = 2147484", 20101),
        ("SET GLOBAL wait_timeout = 2", 1235),
    ] {
        assert_eq!(a.execute(set, &[], false).unwrap_err().code, code, "{set}");
    }
    assert_eq!(
        a.execute("SET wait_timeout=1", &[], true).unwrap_err().code,
        1064
    );
    assert_eq!(
        a.execute(
            "PREPARE change_wait FROM 'SET SESSION wait_timeout=1'",
            &[],
            false,
        )
        .unwrap_err()
        .code,
        20301
    );
    let reply = sql(
        &mut a,
        "SELECT @@WAIT_TIMEOUT, @@session.interactive_timeout, @@global.wait_timeout AS g",
    );
    assert_eq!(
        reply.rows,
        vec![vec![Cell::Int(3), Cell::Int(8), Cell::Int(86_400)]]
    );
    assert_eq!(
        reply
            .columns
            .iter()
            .map(|col| col.name.as_str())
            .collect::<Vec<_>>(),
        ["@@wait_timeout", "@@interactive_timeout", "g"]
    );
    assert_eq!(sql(&mut a, "SET @@local.wait_timeout = 4").wait_timeout, 4);
    assert_eq!(
        sql(&mut a, "SELECT @@local.wait_timeout").rows,
        vec![vec![Cell::Int(4)]]
    );
    assert_eq!(
        sql(&mut a, "SHOW SESSION VARIABLES LIKE 'WAIT_TIMEOUT'").rows,
        vec![vec![
            Cell::Text("wait_timeout".into()),
            Cell::Text("4".into())
        ]]
    );
    assert_eq!(b.initialize_client_timeout(true), 86_400);
    assert_eq!(
        sql(&mut b, "SELECT @@wait_timeout").rows,
        vec![vec![Cell::Int(86_400)]]
    );
    assert_eq!(a.initialize_client_timeout(true), 8);
    sql(&mut a, "BEGIN");
    assert!(sql(&mut a, "SET LOCAL wait_timeout = DEFAULT").in_transaction);
    sql(&mut a, "ROLLBACK");
    assert_eq!(
        sql(&mut a, "SELECT @@wait_timeout").rows,
        vec![vec![Cell::Int(86_400)]]
    );
}

#[test]
fn session_packet_limit_reads_expressions_and_preserves_the_connection_budget() {
    let fixture = Fixture::new();
    let mut a = fixture.session();
    let mut b = fixture.session();
    sql(&mut a, "BEGIN");
    sql(
        &mut a,
        "SET SESSION max_allowed_packet=CAST('3072' AS UNSIGNED)",
    );
    sql(&mut a, "ROLLBACK");
    for q in [
        "SHOW VARIABLES WHERE Variable_name = 'max_allowed_packet'",
        "SHOW SESSION VARIABLES LIKE 'MAX_ALLOWED_PACKET'",
    ] {
        let reply = sql(&mut a, q);
        assert_eq!(
            reply.rows,
            vec![vec![
                Cell::Text("max_allowed_packet".into()),
                Cell::Text("3072".into())
            ]]
        );
        assert!(a.execute(q, &[], true).unwrap().rows.is_empty());
    }
    for (q, code) in [
        ("SET max_allowed_packet=1023", 20101),
        ("SET max_allowed_packet=1073741825", 20101),
        ("SET max_allowed_packet=4194305", 1235),
        ("SET GLOBAL max_allowed_packet=2048", 1235),
        ("SET max_allowed_packet=NULL", 20101),
    ] {
        assert_eq!(a.execute(q, &[], false).unwrap_err().code, code, "{q}");
    }
    let default = Cell::Int(4194304);
    assert_eq!(
        sql(
            &mut a,
            "SELECT @@max_allowed_packet,@@global.max_allowed_packet"
        )
        .rows,
        vec![vec![Cell::Int(3072), default.clone()]]
    );
    assert_eq!(
        sql(&mut b, "SELECT @@max_allowed_packet").rows,
        vec![vec![default.clone()]]
    );
    sql(&mut a, "SET @@session.max_allowed_packet=1024");
    assert_eq!(
        sql(&mut a, "SELECT @@session.max_allowed_packet").rows,
        vec![vec![Cell::Int(1024)]]
    );
    sql(&mut a, "SET max_allowed_packet=DEFAULT");
    assert_eq!(
        sql(&mut a, "SELECT @@max_allowed_packet").rows,
        vec![vec![default]]
    );
}
