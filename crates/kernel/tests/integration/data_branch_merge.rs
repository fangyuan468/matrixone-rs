use crate::common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine, Session};

fn rows(session: &mut Session, table: &str) -> Vec<Vec<Cell>> {
    sql(
        session,
        &format!("SELECT id, value FROM {table} ORDER BY id"),
    )
    .rows
}

#[test]
fn three_way_merge_survives_reopen_and_preserves_independent_writes() {
    let mut fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE parent(id INT PRIMARY KEY, value INT, UNIQUE KEY u(value))",
    );
    sql(
        &mut s,
        "INSERT INTO parent VALUES(1,10),(2,20),(3,30),(4,40)",
    );
    sql(&mut s, "DATA BRANCH CREATE TABLE child FROM parent");
    sql(&mut s, "UPDATE child SET value=11 WHERE id=1");
    sql(&mut s, "DELETE FROM child WHERE id=2");
    sql(&mut s, "INSERT INTO child VALUES(5,50)");
    sql(&mut s, "UPDATE parent SET value=33 WHERE id=3");
    sql(&mut s, "DELETE FROM parent WHERE id=4");
    sql(&mut s, "INSERT INTO parent VALUES(6,60)");
    drop(s);
    drop(fixture.engine.take());
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut s = fixture.session();
    sql(&mut s, "DATA BRANCH MERGE child INTO parent");
    assert_eq!(
        rows(&mut s, "parent"),
        vec![
            vec![Cell::Int(1), Cell::Int(11)],
            vec![Cell::Int(3), Cell::Int(33)],
            vec![Cell::Int(5), Cell::Int(50)],
            vec![Cell::Int(6), Cell::Int(60)]
        ]
    );
    assert!(
        s.execute("INSERT INTO parent VALUES(7,11)", &[], false)
            .is_err()
    );
    sql(&mut s, "INSERT INTO parent VALUES(7,20)");
    drop(s);
    drop(fixture.engine.take());
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut s = fixture.session();
    assert_eq!(rows(&mut s, "parent").len(), 5);
}

#[test]
fn conflicts_and_unique_failure_leave_target_unchanged() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE parent(id INT PRIMARY KEY, value INT, UNIQUE KEY u(value))",
    );
    sql(&mut s, "INSERT INTO parent VALUES(1,10),(2,20)");
    sql(&mut s, "DATA BRANCH CREATE TABLE child FROM parent");
    sql(&mut s, "INSERT INTO child VALUES(0,40)");
    sql(&mut s, "UPDATE child SET value=11 WHERE id=1");
    sql(&mut s, "UPDATE parent SET value=12 WHERE id=1");
    let before = rows(&mut s, "parent");
    assert!(
        s.execute("DATA BRANCH MERGE child INTO parent", &[], false)
            .is_err()
    );
    assert_eq!(rows(&mut s, "parent"), before);
    sql(&mut s, "UPDATE parent SET value=10 WHERE id=1");
    sql(&mut s, "INSERT INTO parent VALUES(3,40)");
    let before = rows(&mut s, "parent");
    assert!(
        s.execute("DATA BRANCH MERGE child INTO parent", &[], false)
            .is_err()
    );
    assert_eq!(rows(&mut s, "parent"), before);
}

#[test]
fn reverse_merge_and_identity_checks() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(&mut s, "CREATE TABLE parent(id INT PRIMARY KEY, value INT)");
    sql(&mut s, "INSERT INTO parent VALUES(1,10)");
    sql(&mut s, "DATA BRANCH CREATE TABLE child FROM parent");
    sql(&mut s, "INSERT INTO parent VALUES(2,20)");
    sql(&mut s, "INSERT INTO child VALUES(3,30)");
    sql(&mut s, "DATA BRANCH MERGE parent INTO child");
    assert_eq!(rows(&mut s, "child").len(), 3);
    sql(&mut s, "DROP TABLE parent");
    sql(&mut s, "CREATE TABLE parent(id INT PRIMARY KEY, value INT)");
    sql(&mut s, "DATA BRANCH MERGE child INTO parent");
    assert_eq!(rows(&mut s, "parent"), rows(&mut s, "child"));
    sql(&mut s, "BEGIN");
    assert!(
        s.execute("DATA BRANCH MERGE parent INTO child", &[], false)
            .is_err()
    );
    sql(&mut s, "ROLLBACK");
}

#[test]
fn conflict_shapes_and_unsupported_cases_fail_before_changes() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(&mut s, "CREATE TABLE parent(id INT PRIMARY KEY, value INT)");
    sql(&mut s, "INSERT INTO parent VALUES(1,10),(2,20),(3,30)");
    sql(&mut s, "DATA BRANCH CREATE TABLE child FROM parent");
    sql(&mut s, "DELETE FROM child WHERE id=1");
    sql(&mut s, "UPDATE parent SET value=11 WHERE id=1");
    let before = rows(&mut s, "parent");
    assert!(
        s.execute("DATA BRANCH MERGE child INTO parent", &[], false)
            .is_err()
    );
    assert_eq!(rows(&mut s, "parent"), before);
    sql(&mut s, "UPDATE parent SET value=10 WHERE id=1");
    sql(&mut s, "UPDATE child SET value=22 WHERE id=2");
    sql(&mut s, "DELETE FROM parent WHERE id=2");
    let before = rows(&mut s, "parent");
    assert!(
        s.execute("DATA BRANCH MERGE child INTO parent", &[], false)
            .is_err()
    );
    assert_eq!(rows(&mut s, "parent"), before);
    assert!(
        s.execute(
            "DATA BRANCH MERGE child INTO parent WHEN CONFLICT UNKNOWN",
            &[],
            false
        )
        .is_err()
    );
    assert!(
        s.execute("DATA BRANCH MERGE default.child INTO parent", &[], false)
            .is_err()
    );
    sql(&mut s, "ALTER TABLE child ADD COLUMN extra INT");
    assert!(
        s.execute("DATA BRANCH MERGE child INTO parent", &[], false)
            .is_err()
    );
    assert_eq!(rows(&mut s, "parent"), before);
}

#[test]
fn conflict_modes_and_diff_output_share_row_changes() {
    let mut fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE parent(a INT, b INT, value INT, PRIMARY KEY(a,b))",
    );
    sql(
        &mut s,
        "INSERT INTO parent VALUES(1,1,10),(2,2,20),(3,3,30)",
    );
    sql(&mut s, "DATA BRANCH CREATE TABLE child FROM parent");
    sql(&mut s, "UPDATE child SET value=11 WHERE a=1");
    sql(&mut s, "UPDATE parent SET value=12 WHERE a=1");
    sql(&mut s, "DELETE FROM child WHERE a=2");
    sql(&mut s, "INSERT INTO parent VALUES(4,4,40)");
    let count = sql(&mut s, "DATA BRANCH DIFF child AGAINST parent OUTPUT COUNT");
    assert_eq!(count.rows, vec![vec![Cell::Int(4)]]);
    let summary = sql(
        &mut s,
        "DATA BRANCH DIFF child AGAINST parent OUTPUT SUMMARY",
    );
    assert_eq!(
        summary.rows,
        vec![
            vec![Cell::Text("INSERTED".into()), Cell::Int(0), Cell::Int(1)],
            vec![Cell::Text("DELETED".into()), Cell::Int(1), Cell::Int(0)],
            vec![Cell::Text("UPDATED".into()), Cell::Int(1), Cell::Int(1)],
        ]
    );
    let projected = sql(
        &mut s,
        "DATA BRANCH DIFF child AGAINST parent COLUMNS (value,a,value) OUTPUT LIMIT 2",
    );
    assert_eq!(projected.rows.len(), 2);
    assert_eq!(
        projected
            .columns
            .iter()
            .map(|c| c.name.as_str())
            .collect::<Vec<_>>(),
        ["diff child against parent", "flag", "value", "a"]
    );
    assert!(
        s.execute(
            "DATA BRANCH DIFF child AGAINST parent COLUMNS (missing)",
            &[],
            false
        )
        .is_err()
    );
    let before = sql(&mut s, "SELECT * FROM parent ORDER BY a,b").rows;
    let err = s
        .execute("DATA BRANCH MERGE child INTO parent", &[], false)
        .unwrap_err();
    assert!(
        err.message
            .contains("conflict: child DELETE and parent DELETE on pk(1,1)")
    );
    assert_eq!(
        sql(&mut s, "SELECT * FROM parent ORDER BY a,b").rows,
        before
    );
    sql(
        &mut s,
        "DATA BRANCH MERGE child INTO parent WHEN CONFLICT SKIP",
    );
    assert_eq!(
        sql(&mut s, "SELECT value FROM parent WHERE a=1").rows,
        vec![vec![Cell::Int(12)]]
    );
    assert!(
        sql(&mut s, "SELECT * FROM parent WHERE a=2")
            .rows
            .is_empty()
    );
    sql(
        &mut s,
        "DATA BRANCH MERGE child INTO parent WHEN CONFLICT ACCEPT",
    );
    drop(s);
    drop(fixture.engine.take());
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut s = fixture.session();
    assert_eq!(
        sql(&mut s, "SELECT value FROM parent WHERE a=1").rows,
        vec![vec![Cell::Int(11)]]
    );
    assert_eq!(
        sql(&mut s, "SELECT value FROM parent WHERE a=4").rows,
        vec![vec![Cell::Int(40)]]
    );
}

#[test]
fn equal_changes_are_noops_and_text_values_are_supported() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE parent(id INT PRIMARY KEY, value VARCHAR(20))",
    );
    sql(&mut s, "INSERT INTO parent VALUES(1,'old'),(2,'delete')");
    sql(&mut s, "DATA BRANCH CREATE TABLE child FROM parent");
    for table in ["parent", "child"] {
        sql(
            &mut s,
            &format!("UPDATE {table} SET value='same' WHERE id=1"),
        );
        sql(&mut s, &format!("DELETE FROM {table} WHERE id=2"));
        sql(&mut s, &format!("INSERT INTO {table} VALUES(3,'same')"));
    }
    sql(&mut s, "INSERT INTO child VALUES(4,'added')");
    sql(&mut s, "DATA BRANCH MERGE child INTO parent");
    assert_eq!(
        rows(&mut s, "parent"),
        vec![
            vec![Cell::Int(1), Cell::Text("same".into())],
            vec![Cell::Int(3), Cell::Text("same".into())],
            vec![Cell::Int(4), Cell::Text("added".into())]
        ]
    );
}

#[test]
fn non_admin_is_rejected() {
    let fixture = Fixture::new();
    let mut admin = fixture.session();
    sql(
        &mut admin,
        "CREATE TABLE parent(id INT PRIMARY KEY, value INT)",
    );
    sql(&mut admin, "DATA BRANCH CREATE TABLE child FROM parent");
    sql(
        &mut admin,
        "CREATE SNAPSHOT parent_saved FOR TABLE default parent",
    );
    sql(&mut admin, "CREATE ROLE branch_reader");
    sql(
        &mut admin,
        "CREATE USER branch_user IDENTIFIED BY 'synthetic' DEFAULT ROLE branch_reader",
    );
    let engine = fixture.engine.as_ref().unwrap();
    let identity = engine
        .internal_account_user("sys", "branch_user", Some("branch_reader"))
        .unwrap()
        .unwrap()
        .session;
    let mut user = engine.session_for_user(identity).unwrap();
    assert!(
        user.execute("DATA BRANCH MERGE child INTO parent", &[], false)
            .is_err()
    );
    assert!(
        user.execute("DATA BRANCH DIFF child AGAINST parent", &[], false)
            .is_err()
    );
    assert!(
        user.execute(
            "DATA BRANCH CREATE TABLE forbidden FROM parent{snapshot='parent_saved'}",
            &[],
            false
        )
        .is_err()
    );
    assert!(
        user.execute(
            "DATA BRANCH DIFF child AGAINST parent{snapshot='parent_saved'}",
            &[],
            false
        )
        .is_err()
    );
}

#[test]
fn snapshot_branch_does_not_cross_tenants() {
    let fixture = Fixture::new();
    let mut system = fixture.session();
    sql(
        &mut system,
        "CREATE ACCOUNT branch_tenant ADMIN_NAME admin IDENTIFIED BY 'synthetic'",
    );
    let engine = fixture.engine.as_ref().unwrap();
    let tenant_id = engine
        .internal_account_admin("branch_tenant", "admin")
        .unwrap()
        .unwrap()
        .tenant;
    let mut tenant = engine.session_for_tenant(tenant_id).unwrap();
    sql(
        &mut system,
        "CREATE TABLE root(id INT PRIMARY KEY, value INT)",
    );
    sql(
        &mut tenant,
        "CREATE TABLE root(id INT PRIMARY KEY, value INT)",
    );
    sql(&mut system, "INSERT INTO root VALUES(1,10)");
    sql(&mut tenant, "INSERT INTO root VALUES(1,20)");
    sql(
        &mut system,
        "CREATE SNAPSHOT system_snap FOR TABLE default root",
    );
    sql(
        &mut tenant,
        "CREATE SNAPSHOT tenant_snap FOR TABLE default root",
    );
    for statement in [
        "DATA BRANCH CREATE TABLE forbidden FROM root{snapshot='tenant_snap'}",
        "DATA BRANCH DIFF root AGAINST root{snapshot='tenant_snap'}",
    ] {
        assert!(system.execute(statement, &[], false).is_err());
    }
    for statement in [
        "DATA BRANCH CREATE TABLE forbidden FROM root{snapshot='system_snap'}",
        "DATA BRANCH DIFF root AGAINST root{snapshot='system_snap'}",
    ] {
        assert!(tenant.execute(statement, &[], false).is_err());
    }
}

#[test]
fn multi_level_siblings_merge_after_restart_and_conflicts_are_atomic() {
    let mut fixture = Fixture::new();
    let mut s = fixture.session();
    sql(&mut s, "CREATE TABLE root(id INT PRIMARY KEY, value INT)");
    sql(&mut s, "INSERT INTO root VALUES(1,10),(2,20)");
    sql(&mut s, "DATA BRANCH CREATE TABLE left_branch FROM root");
    sql(&mut s, "DATA BRANCH CREATE TABLE right_branch FROM root");
    sql(&mut s, "DATA BRANCH CREATE TABLE leaf FROM left_branch");
    sql(&mut s, "UPDATE leaf SET value=11 WHERE id=1");
    sql(&mut s, "UPDATE right_branch SET value=21 WHERE id=2");
    drop(s);
    drop(fixture.engine.take());
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut s = fixture.session();
    sql(&mut s, "DATA BRANCH MERGE leaf INTO right_branch");
    assert_eq!(
        rows(&mut s, "right_branch"),
        vec![
            vec![Cell::Int(1), Cell::Int(11)],
            vec![Cell::Int(2), Cell::Int(21)],
        ]
    );
    sql(&mut s, "UPDATE leaf SET value=12 WHERE id=1");
    let before = rows(&mut s, "right_branch");
    assert!(
        s.execute("DATA BRANCH MERGE leaf INTO right_branch", &[], false)
            .is_err()
    );
    assert_eq!(rows(&mut s, "right_branch"), before);
}

#[test]
fn changed_fork_baselines_survive_restart_and_preserve_inherited_changes() {
    let mut fixture = Fixture::new();
    let mut s = fixture.session();
    sql(&mut s, "CREATE TABLE root(id INT PRIMARY KEY, value INT)");
    sql(&mut s, "INSERT INTO root VALUES(1,10)");
    sql(&mut s, "DATA BRANCH CREATE TABLE early FROM root");
    sql(&mut s, "UPDATE root SET value=11 WHERE id=1");
    sql(&mut s, "DATA BRANCH CREATE TABLE late FROM root");
    sql(&mut s, "INSERT INTO early VALUES(2,20)");
    sql(&mut s, "INSERT INTO late VALUES(3,30)");
    drop(s);
    drop(fixture.engine.take());
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut s = fixture.session();
    let diff = sql(&mut s, "DATA BRANCH DIFF late AGAINST early");
    assert_eq!(diff.rows.len(), 3);
    sql(&mut s, "DATA BRANCH MERGE late INTO early");
    assert_eq!(
        rows(&mut s, "early"),
        vec![
            vec![Cell::Int(1), Cell::Int(11)],
            vec![Cell::Int(2), Cell::Int(20)],
            vec![Cell::Int(3), Cell::Int(30)],
        ]
    );
}

#[test]
fn multi_level_fork_points_preserve_intermediate_writes_and_conflicts() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    for query in [
        "CREATE TABLE root(id INT PRIMARY KEY, value INT)",
        "INSERT INTO root VALUES(1,10),(2,20)",
        "DATA BRANCH CREATE TABLE left_branch FROM root",
        "UPDATE left_branch SET value=11 WHERE id=1",
        "DATA BRANCH CREATE TABLE leaf FROM left_branch",
        "UPDATE root SET value=21 WHERE id=2",
        "DATA BRANCH CREATE TABLE right_branch FROM root",
        "UPDATE right_branch SET value=12 WHERE id=1",
    ] {
        sql(&mut s, query);
    }
    let before = rows(&mut s, "right_branch");
    assert!(
        s.execute("DATA BRANCH MERGE leaf INTO right_branch", &[], false)
            .is_err()
    );
    assert_eq!(rows(&mut s, "right_branch"), before);
    sql(
        &mut s,
        "DATA BRANCH MERGE leaf INTO right_branch WHEN CONFLICT ACCEPT",
    );
    assert_eq!(
        rows(&mut s, "right_branch"),
        vec![
            vec![Cell::Int(1), Cell::Int(11)],
            vec![Cell::Int(2), Cell::Int(21)],
        ]
    );
}

#[test]
fn branch_diff_uses_one_transaction_snapshot_and_named_snapshot_stays_readable() {
    let fixture = Fixture::new();
    let mut reader = fixture.session();
    let mut writer = fixture.session();
    sql(
        &mut writer,
        "CREATE TABLE root(id INT PRIMARY KEY, value INT)",
    );
    sql(&mut writer, "INSERT INTO root VALUES(1,10)");
    sql(&mut writer, "DATA BRANCH CREATE TABLE child FROM root");
    sql(&mut writer, "CREATE SNAPSHOT kept FOR TABLE default root");
    sql(&mut reader, "BEGIN");
    assert!(
        sql(&mut reader, "DATA BRANCH DIFF child AGAINST root")
            .rows
            .is_empty()
    );
    sql(&mut writer, "UPDATE root SET value=12 WHERE id=1");
    sql(&mut writer, "UPDATE child SET value=11 WHERE id=1");
    assert!(
        sql(&mut reader, "DATA BRANCH DIFF child AGAINST root")
            .rows
            .is_empty()
    );
    sql(&mut reader, "COMMIT");
    assert_eq!(
        sql(&mut reader, "DATA BRANCH DIFF child AGAINST root")
            .rows
            .len(),
        2
    );
    assert_eq!(
        sql(&mut reader, "SELECT value FROM root {snapshot='kept'}").rows,
        vec![vec![Cell::Int(10)]]
    );
}

#[test]
fn named_snapshot_branch_order_identity_and_reopen() {
    let mut fixture = Fixture::new();
    let mut s = fixture.session();
    sql(&mut s, "CREATE TABLE root(id INT PRIMARY KEY, value INT)");
    sql(&mut s, "INSERT INTO root VALUES(1,10)");
    sql(&mut s, "CREATE SNAPSHOT early FOR TABLE default root");
    sql(&mut s, "UPDATE root SET value=20 WHERE id=1");
    sql(&mut s, "CREATE SNAPSHOT later FOR TABLE default root");
    // Create in the reverse order of the actual fork snapshots.
    sql(
        &mut s,
        "DATA BRANCH CREATE TABLE newer FROM root{snapshot='later'}",
    );
    sql(
        &mut s,
        "DATA BRANCH CREATE TABLE older FROM root{snapshot='early'}",
    );
    assert_eq!(
        rows(&mut s, "older"),
        vec![vec![Cell::Int(1), Cell::Int(10)]]
    );
    let summary = sql(
        &mut s,
        "DATA BRANCH DIFF root{snapshot='later'} AGAINST root{snapshot='early'} OUTPUT SUMMARY",
    );
    assert_eq!(
        summary.rows[2],
        vec![Cell::Text("UPDATED".into()), Cell::Int(1), Cell::Int(0)]
    );
    let reverse = sql(
        &mut s,
        "DATA BRANCH DIFF root{snapshot='early'} AGAINST root{snapshot='later'} OUTPUT SUMMARY",
    );
    assert_eq!(
        reverse.rows[2],
        vec![Cell::Text("UPDATED".into()), Cell::Int(0), Cell::Int(1)]
    );
    let summary = sql(
        &mut s,
        "DATA BRANCH DIFF older AGAINST newer OUTPUT SUMMARY",
    );
    assert_eq!(
        summary.rows[2],
        vec![Cell::Text("UPDATED".into()), Cell::Int(0), Cell::Int(1)]
    );
    let mut reader = fixture.session();
    sql(&mut reader, "BEGIN");
    let before = sql(
        &mut reader,
        "DATA BRANCH DIFF newer AGAINST root{snapshot='early'}",
    );
    sql(&mut s, "UPDATE newer SET value=30 WHERE id=1");
    assert_eq!(
        sql(
            &mut reader,
            "DATA BRANCH DIFF newer AGAINST root{snapshot='early'}"
        )
        .rows,
        before.rows
    );
    sql(&mut reader, "COMMIT");
    assert_ne!(
        sql(
            &mut reader,
            "DATA BRANCH DIFF newer AGAINST root{snapshot='early'}"
        )
        .rows,
        before.rows
    );
    drop(reader);
    sql(&mut s, "UPDATE newer SET value=20 WHERE id=1");
    drop(s);
    drop(fixture.engine.take());
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut s = fixture.session();
    assert_eq!(
        rows(&mut s, "older"),
        vec![vec![Cell::Int(1), Cell::Int(10)]]
    );
    sql(&mut s, "DROP SNAPSHOT early");
    assert!(
        s.execute(
            "DATA BRANCH DIFF root{snapshot='early'} AGAINST older",
            &[],
            false
        )
        .is_err()
    );
    assert_eq!(
        sql(&mut s, "DATA BRANCH DIFF older AGAINST newer OUTPUT COUNT").rows,
        vec![vec![Cell::Int(1)]]
    );
    // A recreated table with the same name is unrelated to the saved source.
    sql(&mut s, "DROP TABLE root");
    sql(&mut s, "CREATE TABLE root(id INT PRIMARY KEY, value INT)");
    sql(&mut s, "INSERT INTO root VALUES(1,99)");
    sql(
        &mut s,
        "DATA BRANCH CREATE TABLE old_copy FROM root{snapshot='later'}",
    );
    assert_eq!(
        rows(&mut s, "old_copy"),
        vec![vec![Cell::Int(1), Cell::Int(20)]]
    );
    let unrelated = sql(
        &mut s,
        "DATA BRANCH DIFF old_copy AGAINST root OUTPUT COUNT",
    );
    assert_eq!(unrelated.rows, vec![vec![Cell::Int(2)]]);
}

#[test]
fn unrelated_merge_preserves_target_and_rejects_conflicts_atomically() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    for table in ["source", "target"] {
        sql(
            &mut s,
            &format!("CREATE TABLE {table}(id INT PRIMARY KEY, value INT)"),
        );
    }
    sql(&mut s, "INSERT INTO source VALUES(1,10),(2,20),(3,30)");
    sql(&mut s, "INSERT INTO target VALUES(1,10),(3,31),(4,40)");
    let before = rows(&mut s, "target");
    assert!(
        s.execute("DATA BRANCH MERGE source INTO target", &[], false)
            .is_err()
    );
    assert_eq!(rows(&mut s, "target"), before);
    sql(&mut s, "UPDATE target SET value=30 WHERE id=3");
    sql(&mut s, "DATA BRANCH MERGE source INTO target");
    assert_eq!(
        rows(&mut s, "target"),
        vec![
            vec![Cell::Int(1), Cell::Int(10)],
            vec![Cell::Int(2), Cell::Int(20)],
            vec![Cell::Int(3), Cell::Int(30)],
            vec![Cell::Int(4), Cell::Int(40)],
        ]
    );
}

#[test]
fn ancestor_merge_traverses_deleted_intermediate_identity() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(&mut s, "CREATE TABLE root(id INT PRIMARY KEY, value INT)");
    sql(&mut s, "INSERT INTO root VALUES(1,10)");
    sql(&mut s, "DATA BRANCH CREATE TABLE middle FROM root");
    sql(&mut s, "DATA BRANCH CREATE TABLE leaf FROM middle");
    sql(&mut s, "DROP TABLE middle");
    sql(&mut s, "INSERT INTO leaf VALUES(2,20)");
    sql(&mut s, "DATA BRANCH MERGE leaf INTO root");
    assert_eq!(
        rows(&mut s, "root"),
        vec![
            vec![Cell::Int(1), Cell::Int(10)],
            vec![Cell::Int(2), Cell::Int(20)],
        ]
    );
}

#[test]
fn composite_keys_diff_and_merge_mixed_rows() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE parent(a INT, b INT, v DECIMAL(10,2), note TEXT, active BOOL, PRIMARY KEY(a,b))",
    );
    sql(
        &mut s,
        "INSERT INTO parent VALUES(1,1,10.00,'old',true),(1,2,20.00,NULL,false),(2,1,30.00,'x',true)",
    );
    sql(&mut s, "DATA BRANCH CREATE TABLE child FROM parent");
    sql(
        &mut s,
        "UPDATE child SET v=11.00,note=NULL WHERE a=1 AND b=1",
    );
    sql(&mut s, "DELETE FROM child WHERE a=2 AND b=1");
    sql(&mut s, "INSERT INTO child VALUES(3,3,99.99,'new',true)");
    let result = sql(&mut s, "DATA BRANCH DIFF child AGAINST parent");
    assert_eq!(
        result
            .columns
            .iter()
            .map(|c| c.name.as_str())
            .collect::<Vec<_>>(),
        [
            "diff child against parent",
            "flag",
            "a",
            "b",
            "v",
            "note",
            "active"
        ]
    );
    assert_eq!(
        result
            .rows
            .iter()
            .map(|r| (&r[1], &r[2], &r[3]))
            .collect::<Vec<_>>(),
        [
            (&Cell::Text("UPDATE".into()), &Cell::Int(1), &Cell::Int(1)),
            (&Cell::Text("DELETE".into()), &Cell::Int(2), &Cell::Int(1)),
            (&Cell::Text("INSERT".into()), &Cell::Int(3), &Cell::Int(3))
        ]
    );
    sql(&mut s, "DATA BRANCH MERGE child INTO parent");
    assert!(
        sql(&mut s, "DATA BRANCH DIFF child AGAINST parent")
            .rows
            .is_empty()
    );
    assert_eq!(
        sql(&mut s, "SELECT * FROM parent ORDER BY a,b").rows,
        sql(&mut s, "SELECT * FROM child ORDER BY a,b").rows
    );
}

#[test]
fn diff_unrelated_tables_returns_both_conflicting_rows() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    for table in ["a", "b"] {
        sql(
            &mut s,
            &format!("CREATE TABLE {table}(id INT PRIMARY KEY, value INT)"),
        );
    }
    sql(&mut s, "INSERT INTO a VALUES(1,10),(2,20)");
    sql(&mut s, "INSERT INTO b VALUES(1,11),(3,30)");
    let result = sql(&mut s, "DATA BRANCH DIFF a AGAINST b");
    assert_eq!(
        result.rows,
        vec![
            vec![
                Cell::Text("a".into()),
                Cell::Text("INSERT".into()),
                Cell::Int(1),
                Cell::Int(10)
            ],
            vec![
                Cell::Text("b".into()),
                Cell::Text("INSERT".into()),
                Cell::Int(1),
                Cell::Int(11)
            ],
            vec![
                Cell::Text("a".into()),
                Cell::Text("INSERT".into()),
                Cell::Int(2),
                Cell::Int(20)
            ],
            vec![
                Cell::Text("b".into()),
                Cell::Text("INSERT".into()),
                Cell::Int(3),
                Cell::Int(30)
            ],
        ]
    );
}

#[test]
fn diff_unrelated_no_pk_counts_duplicates_and_uses_snapshot_identity() {
    let mut fixture = Fixture::new();
    let mut s = fixture.session();
    for table in ["a", "b"] {
        sql(
            &mut s,
            &format!("CREATE TABLE {table}(n INT, v VARCHAR(10))"),
        );
    }
    sql(&mut s, "INSERT INTO a VALUES(1,NULL),(1,NULL),(2,'old')");
    sql(
        &mut s,
        "INSERT INTO b VALUES(1,NULL),(3,'other'),(3,'other')",
    );
    sql(&mut s, "CREATE SNAPSHOT sa FOR TABLE default a");
    sql(&mut s, "CREATE SNAPSHOT sb FOR TABLE default b");
    sql(&mut s, "DROP TABLE a");
    sql(&mut s, "CREATE TABLE a(n INT, v VARCHAR(10))");
    sql(&mut s, "INSERT INTO a VALUES(99,'new')");
    drop(s);
    drop(fixture.engine.take());
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut s = fixture.session();
    let statement = "DATA BRANCH DIFF a{snapshot='sa'} AGAINST b{snapshot='sb'}";
    assert_eq!(
        sql(&mut s, statement).rows,
        vec![
            vec![
                Cell::Text("a".into()),
                Cell::Text("INSERT".into()),
                Cell::Int(1),
                Cell::Null
            ],
            vec![
                Cell::Text("a".into()),
                Cell::Text("INSERT".into()),
                Cell::Int(2),
                Cell::Text("old".into())
            ],
            vec![
                Cell::Text("b".into()),
                Cell::Text("INSERT".into()),
                Cell::Int(3),
                Cell::Text("other".into())
            ],
            vec![
                Cell::Text("b".into()),
                Cell::Text("INSERT".into()),
                Cell::Int(3),
                Cell::Text("other".into())
            ],
        ]
    );
    assert_eq!(
        sql(&mut s, &format!("{statement} OUTPUT COUNT")).rows,
        vec![vec![Cell::Int(4)]]
    );
    assert!(s.execute("DATA BRANCH MERGE b INTO a", &[], false).is_err());
    assert!(
        s.execute("DATA BRANCH DIFF b AGAINST b", &[], false)
            .is_err()
    );
    sql(&mut s, "DROP SNAPSHOT sa");
    assert!(s.execute(statement, &[], false).is_err());
}

#[test]
fn column_branch_diff_reads_committed_inputs_with_qualified_names_and_table_grants() {
    use mors_kernel::engine::TransactionIsolation;

    let fixture = Fixture::new_with_isolation(TransactionIsolation::Snapshot);
    let engine = fixture.engine.as_ref().unwrap();
    let mut owner = fixture.session();
    for statement in [
        "CREATE DATABASE src_db",
        "CREATE DATABASE dst_db",
        "CREATE TABLE src_db.a(id INT PRIMARY KEY, n INT, KEY ix(n))",
        "CREATE TABLE dst_db.a(id INT PRIMARY KEY, n INT, KEY ix(n))",
        "INSERT INTO src_db.a VALUES(1,10),(2,20),(3,NULL)",
        "INSERT INTO dst_db.a VALUES(1,11),(2,20),(4,NULL)",
        "CREATE ROLE diff_reader",
        "CREATE USER diff_user IDENTIFIED BY 'synthetic' DEFAULT ROLE diff_reader",
    ] {
        sql(&mut owner, statement);
    }
    let statement = "DATA BRANCH DIFF src_db.a AGAINST dst_db.a";
    let count = format!("{statement} OUTPUT COUNT");
    let text = |s: &str| Cell::Text(s.to_owned());
    let reply = sql(&mut owner, statement);
    assert_eq!(reply.columns[0].name, "diff a against a");
    assert_eq!(
        reply.rows,
        [
            (1, Cell::Int(10)),
            (1, Cell::Int(11)),
            (3, Cell::Null),
            (4, Cell::Null)
        ]
        .into_iter()
        .map(|(id, n)| vec![text("a"), text("INSERT"), Cell::Int(id), n])
        .collect::<Vec<_>>()
    );
    let summary = sql(&mut owner, &format!("{statement} OUTPUT SUMMARY"));
    assert_eq!(
        summary
            .columns
            .iter()
            .map(|c| c.name.as_str())
            .collect::<Vec<_>>(),
        ["metric", "src_db.a", "dst_db.a"]
    );
    assert_eq!(
        summary.rows[0],
        [text("INSERTED"), Cell::Int(2), Cell::Int(2)]
    );
    let limited = sql(
        &mut owner,
        &format!("{statement} COLUMNS (n) OUTPUT LIMIT 2"),
    );
    assert_eq!(
        limited
            .columns
            .iter()
            .map(|c| c.name.as_str())
            .collect::<Vec<_>>(),
        ["diff a against a", "flag", "n"]
    );
    assert_eq!(
        limited.rows,
        [
            vec![text("a"), text("INSERT"), Cell::Int(10)],
            vec![text("a"), text("INSERT"), Cell::Int(11)]
        ]
    );
    let identity = engine
        .internal_account_user("sys", "diff_user", None)
        .unwrap()
        .unwrap()
        .session;
    let mut reader = engine.session_for_user(identity).unwrap();
    assert_eq!(reader.execute(&count, &[], false).unwrap_err().code, 20101);
    sql(&mut owner, "GRANT SELECT ON TABLE src_db.a TO diff_reader");
    assert_eq!(reader.execute(&count, &[], false).unwrap_err().code, 20101);
    sql(&mut owner, "GRANT SELECT ON TABLE dst_db.a TO diff_reader");
    assert_eq!(sql(&mut reader, &count).rows, [vec![Cell::Int(4)]]);
    assert_eq!(reader.execute(&count, &[], true).unwrap_err().code, 1235);

    sql(&mut owner, "BEGIN");
    sql(&mut owner, "UPDATE src_db.a SET n=11 WHERE id=1");
    assert_eq!(owner.execute(&count, &[], false).unwrap_err().code, 20101);
    assert_eq!(sql(&mut reader, &count).rows, [vec![Cell::Int(4)]]);
    sql(&mut owner, "ROLLBACK");
    assert_eq!(sql(&mut owner, &count).rows, [vec![Cell::Int(4)]]);
    sql(&mut owner, "SET autocommit=0");
    assert_eq!(sql(&mut owner, &count).rows, [vec![Cell::Int(4)]]);
    // The first DIFF only pins the committed snapshot. Repeating it in the
    // same clean transaction still reads that snapshot.
    assert_eq!(sql(&mut owner, &count).rows, [vec![Cell::Int(4)]]);
    sql(&mut owner, "ROLLBACK");
    assert_eq!(sql(&mut owner, &count).rows, [vec![Cell::Int(4)]]);
    sql(&mut owner, "SET autocommit=1");

    sql(
        &mut owner,
        "REVOKE SELECT ON TABLE src_db.a FROM diff_reader",
    );
    assert_eq!(reader.execute(&count, &[], false).unwrap_err().code, 20101);
    owner.clear_current_database();
    assert_eq!(
        owner
            .execute("DATA BRANCH DIFF a AGAINST a", &[], false)
            .unwrap_err()
            .code,
        1046
    );
    sql(&mut owner, "USE src_db");
    sql(
        &mut owner,
        "CREATE TABLE other(id INT PRIMARY KEY, n INT, KEY ix(n))",
    );
    sql(&mut owner, "DATA BRANCH CREATE TABLE child FROM a");
    let source_rows = sql(&mut owner, "SELECT id, n FROM a ORDER BY id").rows;
    assert_eq!(
        sql(&mut owner, "SELECT id, n FROM child ORDER BY id").rows,
        source_rows
    );
    sql(&mut owner, "DATA BRANCH MERGE a INTO other");
    assert_eq!(
        sql(&mut owner, "SELECT id, n FROM other ORDER BY id").rows,
        source_rows
    );
    sql(
        &mut owner,
        "CREATE TEMPORARY TABLE t(id INT PRIMARY KEY, n INT)",
    );
    assert_eq!(
        owner
            .execute("DATA BRANCH DIFF t AGAINST src_db.a", &[], false)
            .unwrap_err()
            .code,
        1235
    );
}

#[test]
fn column_branch_diff_rejects_an_over_budget_retained_input() {
    use mors_kernel::engine::TransactionIsolation;

    let fixture = Fixture::new_with_isolation(TransactionIsolation::Snapshot);
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE a(id INT PRIMARY KEY, payload VARCHAR(65535))",
        "CREATE TABLE b(id INT PRIMARY KEY, payload VARCHAR(65535))",
    ] {
        sql(&mut session, statement);
    }
    let diff = "DATA BRANCH DIFF a AGAINST b OUTPUT COUNT";
    for low in (1..=320).step_by(16) {
        let high = low + 15;
        sql(
            &mut session,
            &format!(
                "INSERT INTO a SELECT result, REPEAT('x',60000) FROM generate_series({low},{high}) g"
            ),
        );
        if high == 256 {
            assert_eq!(sql(&mut session, diff).rows, [vec![Cell::Int(256)]]);
            for low in [1, 17] {
                let high = low + 15;
                sql(
                    &mut session,
                    &format!(
                        "INSERT INTO b SELECT result, REPEAT('y',60000) FROM generate_series({low},{high}) g"
                    ),
                );
            }
            assert_eq!(session.execute(diff, &[], false).unwrap_err().code, 1037);
            sql(&mut session, "DELETE FROM b");
        }
    }
    assert_eq!(session.execute(diff, &[], false).unwrap_err().code, 1037);
    assert_eq!(
        sql(&mut session, "SELECT COUNT(*) FROM a").rows,
        [vec![Cell::Int(320)]]
    );
    assert_eq!(
        sql(&mut session, "SELECT COUNT(*) FROM b").rows,
        [vec![Cell::Int(0)]]
    );
}
