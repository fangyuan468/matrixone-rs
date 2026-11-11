mod common;

use common::{Fixture, sql};
use mors_kernel::engine::Cell;

#[test]
fn settings_are_session_local_bounded_and_survive_rollback() {
    let fixture = Fixture::new();
    let mut a = fixture.session();
    let mut b = fixture.session();
    assert_eq!(
        sql(
            &mut a,
            "SELECT @@foreign_key_checks, @@probe_limit, @@ft_relevancy_algorithm"
        )
        .rows,
        vec![vec![
            Cell::Int(1),
            Cell::Int(5),
            Cell::Text("TF-IDF".into())
        ]]
    );
    sql(&mut a, "BEGIN");
    sql(&mut a, "SET FOREIGN_KEY_CHECKS=0");
    sql(&mut a, "SET SESSION probe_limit=10");
    sql(&mut a, "SET @@session.ft_relevancy_algorithm='BM25'");
    sql(&mut a, "ROLLBACK");
    let result = sql(
        &mut a,
        "SELECT @@foreign_key_checks, @@probe_limit, @@ft_relevancy_algorithm",
    );
    assert_eq!(
        result.rows,
        vec![vec![Cell::Int(0), Cell::Int(10), Cell::Text("BM25".into())]]
    );
    assert_eq!(result.columns[0].name, "@@foreign_key_checks");
    assert_eq!(result.columns[1].name, "@@probe_limit");
    assert_eq!(
        sql(
            &mut b,
            "SELECT @@foreign_key_checks, @@probe_limit, @@ft_relevancy_algorithm"
        )
        .rows,
        vec![vec![
            Cell::Int(1),
            Cell::Int(5),
            Cell::Text("TF-IDF".into())
        ]]
    );
    sql(&mut a, "SET probe_limit=DEFAULT");
    sql(&mut a, "SET foreign_key_checks=DEFAULT");
    assert_eq!(
        sql(&mut a, "SELECT @@probe_limit, @@foreign_key_checks").rows,
        vec![vec![Cell::Int(5), Cell::Int(1)]]
    );
    assert_eq!(
        sql(
            &mut a,
            "SELECT @@session.probe_limit AS p, @@local.foreign_key_checks AS f"
        )
        .rows,
        vec![vec![Cell::Int(5), Cell::Int(1)]]
    );
    // The pinned MO frontend distinguishes boolean TRUE from string 'TRUE'.
    sql(&mut a, "SET experimental_ivf_index='TRUE'");
    assert_eq!(
        sql(&mut a, "SELECT @@experimental_ivf_index").rows,
        vec![vec![Cell::Int(1)]]
    );
    sql(&mut a, "SET experimental_ivf_index=TRUE");
    sql(&mut a, "SET probe_limit=TRUE");
    sql(&mut a, "SET ft_relevancy_algorithm=TRUE");
    assert_eq!(
        sql(
            &mut a,
            "SELECT @@experimental_ivf_index, @@probe_limit, @@ft_relevancy_algorithm"
        )
        .rows,
        vec![vec![
            Cell::Int(0),
            Cell::Int(5),
            Cell::Text("TF-IDF".into())
        ]]
    );
    for invalid in [
        "SET probe_limit=0",
        "SET probe_limit=80001",
        "SET foreign_key_checks=2",
        "SET foreign_key_checks='null'",
        "SET enable_remap_hint=1",
        "SET GLOBAL probe_limit=10",
        "SET ft_relevancy_algorithm=123",
        "SET probe_limit=1, foreign_key_checks=0",
    ] {
        assert!(a.execute(invalid, &[], false).is_err(), "{invalid}");
    }
    assert_eq!(
        sql(&mut a, "SELECT @@probe_limit, @@foreign_key_checks").rows,
        vec![vec![Cell::Int(5), Cell::Int(1)]]
    );
    assert!(
        a.execute("SELECT @@global.probe_limit", &[], false)
            .is_err()
    );
    assert!(a.execute("SELECT @@probe_limit", &[], true).is_err());
    for index in 0..128 {
        sql(&mut a, &format!("SET @v{index}=1"));
    }
    assert!(a.execute("SET @overflow=1", &[], false).is_err());
    assert_eq!(
        sql(&mut a, "SELECT @@probe_limit").rows,
        vec![vec![Cell::Int(5)]]
    );
}

#[test]
fn reads_bind_values_without_reparsing_data_or_crossing_user_namespace() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        r"SET ft_relevancy_algorithm = 'a''b\\tail; DROP TABLE t; --'",
    );
    sql(&mut s, "SET probe_limit = 3");
    sql(&mut s, "SET @probe_limit = 42");
    sql(&mut s, "PREPARE user_value FROM 'SELECT ?'");
    assert_eq!(
        sql(&mut s, "EXECUTE user_value USING @probe_limit").rows,
        vec![vec![Cell::Int(42)]]
    );
    let result = s
        .execute(
            "SELECT ? AS first, @@ft_relevancy_algorithm AS setting, ? AS last",
            &[Cell::Int(7), Cell::Int(9)],
            false,
        )
        .unwrap();
    assert_eq!(
        result.rows,
        vec![vec![
            Cell::Int(7),
            Cell::Text("a'b\\tail; DROP TABLE t; --".into()),
            Cell::Int(9)
        ]]
    );
    assert_eq!(result.parameters, 2);
    sql(&mut s, "CREATE TABLE t(id INT PRIMARY KEY)");
    sql(&mut s, "INSERT INTO t VALUES (1),(3),(4)");
    assert_eq!(
        s.execute(
            "SELECT ? AS p, id FROM t WHERE id < @@probe_limit AND id >= ? ORDER BY id",
            &[Cell::Int(7), Cell::Int(1)],
            false,
        )
        .unwrap()
        .rows,
        vec![vec![Cell::Int(7), Cell::Int(1)]]
    );
    assert_eq!(
        sql(
            &mut s,
            "SELECT id FROM t WHERE id < @@probe_limit ORDER BY id"
        )
        .rows,
        vec![vec![Cell::Int(1)]]
    );
    assert_eq!(
        sql(&mut s, "SELECT * FROM t WHERE id < @@probe_limit").rows,
        vec![vec![Cell::Int(1)]]
    );
    assert!(
        s.execute("SELECT *, @@probe_limit FROM t", &[], false)
            .is_err()
    );
    assert_eq!(
        s.execute("SELECT @@probe_limit + ? AS n", &[Cell::Int(4)], false)
            .unwrap()
            .rows,
        vec![vec![Cell::Int(7)]]
    );
    assert!(
        s.execute(r"SELECT @@probe_limit, 'a\\b'", &[], false)
            .is_err()
    );
    assert!(
        s.execute("SELECT @@probe_limit /* hint */", &[], false)
            .is_err()
    );
    assert!(s.execute("SELECT @@probe_limit, ?", &[], false).is_err());
    assert_eq!(
        sql(&mut s, "SELECT @@probe_limit").rows,
        vec![vec![Cell::Int(3)]]
    );
    assert!(
        s.execute(
            &format!("SET ft_relevancy_algorithm='{}'", "x".repeat(4097)),
            &[],
            false
        )
        .is_err()
    );
    assert_eq!(
        sql(&mut s, "SELECT @@ft_relevancy_algorithm").rows,
        vec![vec![Cell::Text("a'b\\tail; DROP TABLE t; --".into())]]
    );
    assert!(
        s.execute(
            "CREATE TABLE fk(a INT, FOREIGN KEY (a) REFERENCES t(id))",
            &[],
            false
        )
        .is_err()
    );
    for setting in [
        "experimental_fulltext_index",
        "experimental_hnsw_index",
        "experimental_ivf_index",
        "ivf_preload_entries",
        "fulltext_bloom_filter_pushdown",
    ] {
        sql(&mut s, &format!("SET {setting}=1"));
        assert_eq!(
            sql(&mut s, &format!("SELECT @@{setting}")).rows,
            vec![vec![Cell::Int(1)]]
        );
    }
    for unsupported in [
        "CREATE FULLTEXT INDEX ft ON t(id)",
        "CREATE INDEX ivf USING ivfflat ON t(id)",
        "CREATE INDEX hnsw USING hnsw ON t(id)",
    ] {
        assert!(s.execute(unsupported, &[], false).is_err(), "{unsupported}");
    }
}
