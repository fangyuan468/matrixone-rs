use crate::common::{Fixture, sql};
use mors_kernel::engine::Cell;

fn int(value: i64) -> Cell {
    Cell::Int(value)
}

fn text(value: &str) -> Cell {
    Cell::Text(value.into())
}

#[test]
fn row_number_partitions_orders_and_preserves_null_rows() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE window_rows(g INT, label TEXT, score INT, tie INT)",
    );
    sql(
        &mut session,
        "INSERT INTO window_rows VALUES
         (NULL,'n2',5,2),(1,'b',10,2),(1,'c',NULL,3),(2,'z',7,1),
         (NULL,'n1',5,1),(1,'a',10,1)",
    );
    let reply = sql(
        &mut session,
        "SELECT g,label,ROW_NUMBER() OVER
           (PARTITION BY g ORDER BY score DESC,tie) AS rn
         FROM window_rows ORDER BY g NULLS LAST,score DESC,tie",
    );
    assert_eq!(reply.columns[2].kind, "int");
    assert!(!reply.columns[2].name.is_empty());
    assert_eq!(
        reply.rows,
        vec![
            vec![int(1), text("a"), int(1)],
            vec![int(1), text("b"), int(2)],
            vec![int(1), text("c"), int(3)],
            vec![int(2), text("z"), int(1)],
            vec![Cell::Null, text("n1"), int(1)],
            vec![Cell::Null, text("n2"), int(2)],
        ]
    );
    let wildcard = sql(
        &mut session,
        "SELECT *,ROW_NUMBER() OVER (ORDER BY tie,label) rn
         FROM window_rows WHERE g=1 ORDER BY tie",
    );
    assert_eq!(wildcard.columns.len(), 5);
    assert_eq!(
        wildcard
            .rows
            .iter()
            .map(|row| row[4].clone())
            .collect::<Vec<_>>(),
        vec![int(1), int(2), int(3)]
    );
    assert!(
        sql(
            &mut session,
            "SELECT ROW_NUMBER() OVER (PARTITION BY g) FROM window_rows WHERE g=99"
        )
        .rows
        .is_empty()
    );
    let first = sql(
        &mut session,
        "SELECT label,ROW_NUMBER() OVER (PARTITION BY g ORDER BY score) rn
         FROM window_rows ORDER BY label",
    );
    let second = sql(
        &mut session,
        "SELECT label,ROW_NUMBER() OVER (PARTITION BY g ORDER BY score) rn
         FROM window_rows ORDER BY label",
    );
    assert_eq!(first.rows, second.rows);
}

#[test]
fn row_number_runs_after_where_and_supports_multiple_windows() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE values_t(id INT, score INT)");
    sql(
        &mut session,
        "INSERT INTO values_t VALUES(1,10),(2,30),(3,20),(4,30),(5,40)",
    );
    let query = "SELECT id,rn FROM (
                   SELECT id,ROW_NUMBER() OVER (ORDER BY id DESC) rn
                   FROM values_t WHERE id>?
                 ) ranked WHERE rn<=? ORDER BY rn";
    let prepared = session.execute(query, &[int(2), int(2)], true).unwrap();
    assert!(prepared.rows.is_empty());
    assert_eq!(prepared.parameters, 2);
    assert_eq!(
        session
            .execute(query, &[int(2), int(2)], false)
            .unwrap()
            .rows,
        vec![vec![int(5), int(1)], vec![int(4), int(2)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT id,
                    ROW_NUMBER() OVER (ORDER BY score DESC,id) high,
                    ROW_NUMBER() OVER (ORDER BY id)+10 shifted
             FROM values_t ORDER BY id"
        )
        .rows,
        vec![
            vec![int(1), int(5), int(11)],
            vec![int(2), int(2), int(12)],
            vec![int(3), int(4), int(13)],
            vec![int(4), int(3), int(14)],
            vec![int(5), int(1), int(15)],
        ]
    );
    sql(&mut session, "CREATE TABLE join_left(id INT, g INT)");
    sql(&mut session, "CREATE TABLE join_right(g INT)");
    sql(
        &mut session,
        "INSERT INTO join_left VALUES(1,1),(2,1),(3,2)",
    );
    sql(&mut session, "INSERT INTO join_right VALUES(1),(2)");
    assert_eq!(
        sql(
            &mut session,
            "SELECT l.id,ROW_NUMBER() OVER (PARTITION BY r.g ORDER BY l.id) rn
             FROM join_left l JOIN join_right r ON l.g=r.g ORDER BY l.id"
        )
        .rows,
        vec![
            vec![int(1), int(1)],
            vec![int(2), int(2)],
            vec![int(3), int(1)],
        ]
    );
    sql(&mut session, "CREATE TABLE grouped(g TEXT, v INT)");
    sql(
        &mut session,
        "INSERT INTO grouped VALUES('a',2),('a',3),('b',4),('b',6)",
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT g,ROW_NUMBER() OVER (ORDER BY SUM(v) DESC) rn
             FROM grouped GROUP BY g ORDER BY g"
        )
        .rows,
        vec![vec![text("a"), int(2)], vec![text("b"), int(1)]]
    );
}

#[test]
fn row_number_matches_matrixflow_data_share_latest_command_shape() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE saga_states(
           saga_id TEXT,context JSON,started_at DATETIME,saga_name TEXT)",
    );
    for (saga, context, started, saga_name) in [
        (
            "old-7",
            r#"{"command_json":"{\"subscription_id\":7,\"workspace_id\":\"w1\"}","data_share_command_started_at_ns":100}"#,
            "2024-01-01 00:00:00",
            "publish",
        ),
        (
            "new-7",
            r#"{"command_json":"{\"subscription_id\":7,\"workspace_id\":\"w1\"}","data_share_command_started_at_ns":100}"#,
            "2024-01-02 00:00:00",
            "publish",
        ),
        (
            "old-8",
            r#"{"command_json":"{\"subscription_id\":8,\"workspace_id\":\"w1\"}","data_share_command_started_at_ns":100}"#,
            "2024-01-02 00:00:00",
            "publish",
        ),
        (
            "new-8",
            r#"{"command_json":"{\"subscription_id\":8,\"workspace_id\":\"w1\"}","data_share_command_started_at_ns":200}"#,
            "2024-01-02 00:00:00",
            "publish",
        ),
        (
            "other-workspace",
            r#"{"command_json":"{\"subscription_id\":7,\"workspace_id\":\"w2\"}","data_share_command_started_at_ns":999}"#,
            "2024-01-03 00:00:00",
            "publish",
        ),
        (
            "other-saga",
            r#"{"command_json":"{\"subscription_id\":7,\"workspace_id\":\"w1\"}","data_share_command_started_at_ns":999}"#,
            "2024-01-03 00:00:00",
            "other",
        ),
        (
            "damaged",
            r#"{"command_json":"not-json","data_share_command_started_at_ns":999}"#,
            "2024-01-03 00:00:00",
            "publish",
        ),
    ] {
        session
            .execute(
                "INSERT INTO saga_states VALUES(?,?,?,?)",
                &[text(saga), text(context), text(started), text(saga_name)],
                false,
            )
            .unwrap();
    }
    let extract = "JSON_UNQUOTE(JSON_EXTRACT(context, '$.command_json'))";
    let snapshot = format!("IF(JSON_VALID({extract}), {extract}, NULL)");
    let identity = format!("JSON_UNQUOTE(JSON_EXTRACT({snapshot}, '$.subscription_id'))");
    let workspace = format!("JSON_UNQUOTE(JSON_EXTRACT({snapshot}, '$.workspace_id'))");
    let query = format!(
        "SELECT saga_id,resource_id FROM (
           SELECT saga_id,{identity} AS resource_id,
             ROW_NUMBER() OVER (
               PARTITION BY {identity}
               ORDER BY started_at DESC,
                 JSON_UNQUOTE(JSON_EXTRACT(context, '$.data_share_command_started_at_ns')) DESC,
                 saga_id DESC
             ) AS command_rank
           FROM saga_states
           WHERE saga_name IN (?) AND {workspace}=? AND {identity} IN (?,?)
         ) AS resource_commands
         WHERE command_rank=? ORDER BY resource_id"
    );
    let parameters = vec![text("publish"), text("w1"), text("7"), text("8"), int(1)];
    let prepared = session.execute(&query, &parameters, true).unwrap();
    assert!(prepared.rows.is_empty());
    assert_eq!(prepared.parameters, 5);
    assert_eq!(
        session.execute(&query, &parameters, false).unwrap().rows,
        vec![
            vec![text("new-7"), text("7")],
            vec![text("new-8"), text("8")],
        ]
    );
}

#[test]
fn row_number_rejects_unbound_forms_and_preserves_cancellation() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE t(id INT, payload JSON)");
    sql(&mut session, "INSERT INTO t VALUES(1,'{\"a\":1}')");
    for query in [
        "SELECT ROW_NUMBER(1) OVER () FROM t",
        "SELECT ROW_NUMBER() OVER named FROM t WINDOW named AS ()",
        "SELECT ROW_NUMBER() OVER (ORDER BY id ROWS UNBOUNDED PRECEDING) FROM t",
        "SELECT id FROM t WHERE ROW_NUMBER() OVER ()=1",
        "SELECT ROW_NUMBER() OVER (PARTITION BY payload) FROM t",
    ] {
        assert!(session.execute(query, &[], false).is_err(), "{query}");
    }
    session
        .cancel
        .store(true, std::sync::atomic::Ordering::Release);
    assert_eq!(
        session
            .execute("SELECT ROW_NUMBER() OVER (ORDER BY id) FROM t", &[], false)
            .unwrap_err()
            .code,
        1317
    );
    session
        .cancel
        .store(false, std::sync::atomic::Ordering::Release);
    assert_eq!(
        sql(
            &mut session,
            "SELECT ROW_NUMBER() OVER (ORDER BY id) FROM t"
        )
        .rows,
        vec![vec![int(1)]]
    );
}

#[test]
fn row_number_materialization_spills_past_four_mib() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE big(id INT, payload TEXT)");
    for id in 0..100 {
        sql(
            &mut session,
            &format!("INSERT INTO big VALUES({id},REPEAT('x',50000))"),
        );
    }
    let reply = sql(
        &mut session,
        "SELECT ROW_NUMBER() OVER (ORDER BY id) FROM big",
    );
    assert_eq!(reply.rows.len(), 100);
    assert_eq!(reply.rows[0], vec![int(1)]);
    assert_eq!(reply.rows[99], vec![int(100)]);
}

#[test]
fn row_number_fast_paths_multi_window_and_cancel_stride() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE items(id INT, grp INT, v INT)");
    let mut values = Vec::with_capacity(2500);
    for id in 0..2500 {
        let grp = (id % 5) - 2;
        values.push(format!("({id},{grp},{})", 2500 - id));
    }
    sql(
        &mut session,
        &format!("INSERT INTO items VALUES {}", values.join(",")),
    );

    let reply = sql(
        &mut session,
        "SELECT id,
                ROW_NUMBER() OVER (ORDER BY id) AS r_unpart,
                ROW_NUMBER() OVER (PARTITION BY grp ORDER BY v ASC) AS r_single,
                ROW_NUMBER() OVER (PARTITION BY ABS(grp) ORDER BY id DESC) AS r_expr
         FROM items
         ORDER BY id",
    );
    assert_eq!(reply.rows.len(), 2500);
    assert_eq!(reply.rows[0][1], int(1));
    assert_eq!(reply.rows[2499][1], int(2500));
    // Row id=2495 has grp=-2 and lowest v (=5), so r_single == 1 and highest id for ABS(-2)==2 so r_expr == 1.
    assert_eq!(reply.rows[2495][2], int(1));
    assert_eq!(reply.rows[2498][3], int(1));
}

#[test]
fn window_aggregates_include_order_peers_and_ignore_null_operands() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE t(id INT PRIMARY KEY, g INT, v INT)",
    );
    sql(
        &mut session,
        "INSERT INTO t VALUES(1,1,2),(2,1,NULL),(3,2,4),(4,2,4)",
    );
    let result = sql(
        &mut session,
        "SELECT id,COUNT(*) OVER (ORDER BY g),COUNT(v) OVER (ORDER BY g),SUM(v) OVER (ORDER BY g),MIN(v) OVER (PARTITION BY g),MAX(v) OVER (),FIRST_VALUE(id) OVER (PARTITION BY g ORDER BY id) FROM t ORDER BY id",
    );
    assert_eq!(
        result.rows,
        vec![
            vec![int(1), int(2), int(1), int(2), int(2), int(4), int(1)],
            vec![int(2), int(2), int(1), int(2), int(2), int(4), int(1)],
            vec![int(3), int(4), int(3), int(10), int(4), int(4), int(3)],
            vec![int(4), int(4), int(3), int(10), int(4), int(4), int(3)],
        ]
    );
}

#[test]
fn window_sum_reuses_numeric_overflow_and_value_rules() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE sums(id INT, g INT, signed_value BIGINT, unsigned_value BIGINT UNSIGNED, decimal_value DECIMAL(38,0), float_value DOUBLE, flag BOOL)",
    );
    sql(
        &mut session,
        "INSERT INTO sums VALUES
         (1,1,9223372036854775807,18446744073709551615,99999999999999999999999999999999999999,1e308,TRUE),
         (2,1,1,1,1,1e308,NULL),
         (3,2,NULL,NULL,NULL,NULL,FALSE)",
    );

    for (query, expected) in [
        (
            "SELECT SUM(signed_value) OVER () FROM sums",
            (1264, "22003"),
        ),
        (
            "SELECT SUM(unsigned_value) OVER () FROM sums",
            (1264, "22003"),
        ),
        ("SELECT SUM(float_value) OVER () FROM sums", (1264, "22003")),
        (
            "SELECT SUM(decimal_value) OVER () FROM sums",
            (20301, "HY000"),
        ),
    ] {
        let prepared = session.execute(query, &[], true).unwrap();
        assert_eq!(prepared.columns.len(), 1, "{query}");
        let error = session.execute(query, &[], false).unwrap_err();
        assert_eq!((error.code, error.state), expected, "{query}");
        assert_eq!(
            session
                .execute("SELECT COUNT(*) OVER () FROM sums WHERE id=3", &[], false)
                .unwrap()
                .rows,
            vec![vec![Cell::Int(1)]]
        );
    }

    let ordinary_decimal = "SELECT SUM(decimal_value) FROM sums";
    let ordinary_decimal_prepared = session.execute(ordinary_decimal, &[], true).unwrap();
    assert_eq!(ordinary_decimal_prepared.columns.len(), 1);
    let ordinary_decimal_error = session.execute(ordinary_decimal, &[], false).unwrap_err();
    assert_eq!(
        (ordinary_decimal_error.code, ordinary_decimal_error.state),
        (20301, "HY000")
    );

    let bool_window = session
        .execute(
            "SELECT id,SUM(flag) OVER () FROM sums ORDER BY id",
            &[],
            true,
        )
        .unwrap();
    assert_eq!(bool_window.columns[1].kind, "int");
    assert_eq!(
        session
            .execute(
                "SELECT id,SUM(flag) OVER () FROM sums ORDER BY id",
                &[],
                false,
            )
            .unwrap()
            .rows,
        vec![
            vec![Cell::Int(1), Cell::Int(1)],
            vec![Cell::Int(2), Cell::Int(1)],
            vec![Cell::Int(3), Cell::Int(1)],
        ]
    );

    let bool_error = session
        .execute("SELECT SUM(flag) FROM sums", &[], true)
        .unwrap_err();
    assert_eq!((bool_error.code, bool_error.state), (20203, "HY000"));

    let rows = sql(
        &mut session,
        "SELECT id,
                SUM(signed_value) OVER (PARTITION BY g ORDER BY id),
                SUM(decimal_value) OVER (PARTITION BY g ORDER BY id)
         FROM sums WHERE id=3",
    )
    .rows;
    assert_eq!(rows, vec![vec![Cell::Int(3), Cell::Null, Cell::Null]]);
}
