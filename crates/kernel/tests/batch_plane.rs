mod common;

use common::{Fixture, sql};
use mors_kernel::engine::Cell;

fn load_statement(path: &std::path::Path, table: &str, parallel: bool) -> String {
    format!(
        "LOAD DATA INFILE '{}' INTO TABLE {table} FIELDS TERMINATED BY '|' LINES TERMINATED BY '\\n' PARALLEL '{}';",
        path.display(),
        if parallel { "true" } else { "false" },
    )
}

#[test]
fn w4_p1b1_snapshot_projection_and_committed_overlays() {
    let fixture = Fixture::new();
    let mut writer = fixture.session();
    let mut reader = fixture.session();
    sql(
        &mut writer,
        "CREATE TABLE scan_snapshot(id BIGINT PRIMARY KEY, predicate BIGINT, payload BIGINT)",
    );
    let input = fixture.path.join("scan_snapshot.tbl");
    let rows = (0..2050)
        .map(|id| format!("{id}|{}|{}\n", id % 7, id * 10))
        .collect::<String>();
    std::fs::write(&input, rows).unwrap();
    assert_eq!(
        sql(&mut writer, &load_statement(&input, "scan_snapshot", false)).affected,
        2050
    );
    sql(&mut reader, "BEGIN");
    let query = "SELECT id,payload FROM scan_snapshot WHERE predicate=3 ORDER BY id";
    let before = sql(&mut reader, query).rows;
    assert!(before.contains(&vec![Cell::Int(3), Cell::Int(30)]));
    sql(
        &mut writer,
        "UPDATE scan_snapshot SET payload=999 WHERE id=3",
    );
    sql(&mut writer, "DELETE FROM scan_snapshot WHERE id=10");
    sql(
        &mut writer,
        "INSERT INTO scan_snapshot VALUES(3000,3,30000)",
    );
    assert_eq!(sql(&mut reader, query).rows, before);
    sql(&mut reader, "COMMIT");
    let after = sql(&mut reader, query).rows;
    assert!(after.contains(&vec![Cell::Int(3), Cell::Int(999)]));
    assert!(!after.contains(&vec![Cell::Int(10), Cell::Int(100)]));
    assert!(after.contains(&vec![Cell::Int(3000), Cell::Int(30000)]));
    assert_eq!(after.len(), before.len());
}

#[test]
fn typed_batches_match_scalar_filters_aggregates_and_point_reads() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE batch_items(\
         orderkey BIGINT NOT NULL,linenumber INT NOT NULL,returnflag VARCHAR(1),linestatus VARCHAR(1),\
         quantity DECIMAL(15,2),price DECIMAL(15,2),discount DECIMAL(15,2),tax DECIMAL(15,2),\
         shipdate DATE,PRIMARY KEY(orderkey,linenumber))",
    );
    let input = fixture.path.join("batch_items.tbl");
    let mut text = String::new();
    for id in 1..=2_050 {
        let returnflag: String = if id % 11 == 0 {
            "\\N".into()
        } else if id % 2 == 0 {
            "A".into()
        } else {
            "B".into()
        };
        let linestatus = if id % 2 == 0 { "F" } else { "O" };
        let quantity = if id % 5 == 0 {
            "\\N".into()
        } else {
            format!("{}.00", id % 10 + 1)
        };
        let price: String = if id % 7 == 0 {
            "\\N".into()
        } else {
            "10.00".into()
        };
        let discount: String = if id % 3 == 0 {
            "\\N".into()
        } else if id % 2 == 0 {
            "0.05".into()
        } else {
            "0.10".into()
        };
        let tax = if id % 13 == 0 { "\\N" } else { "0.08" };
        let shipdate = if id % 17 == 0 {
            "\\N"
        } else if id % 7 == 0 {
            "1999-01-01"
        } else if id % 3 == 0 {
            "1998-08-01"
        } else {
            "1998-09-01"
        };
        text.push_str(&format!(
            "{id}|1|{returnflag}|{linestatus}|{quantity}|{price}|{discount}|{tax}|{shipdate}\n"
        ));
    }
    std::fs::write(&input, text).unwrap();
    assert_eq!(
        sql(&mut session, &load_statement(&input, "batch_items", true)).affected,
        2_050
    );

    let q6 = "SELECT sum(price*discount) FROM batch_items \
              WHERE shipdate >= date '1998-01-01' AND shipdate < date '1999-01-01' \
              AND discount BETWEEN 0.04 AND 0.06 AND quantity < 5";
    let scalar_q6 = "SELECT sum(price*discount) FROM batch_items \
                     WHERE shipdate >= date '1998-01-01' AND shipdate < date '1999-01-01' \
                     AND discount BETWEEN 0.04 AND 0.06 AND quantity < 5 AND orderkey IS NOT NULL";
    assert_eq!(
        sql(&mut session, q6).rows,
        sql(&mut session, scalar_q6).rows
    );

    let q1 = "SELECT returnflag,linestatus,sum(quantity),sum(price),\
              sum(price*(1-discount)),sum(price*(1-discount)*(1+tax)),\
              avg(quantity),avg(price),avg(discount),count(*) FROM batch_items \
              WHERE shipdate <= date '1998-12-01' - interval '112' day \
              GROUP BY returnflag,linestatus ORDER BY returnflag,linestatus";
    let scalar_q1 = q1.replace(
        "GROUP BY returnflag",
        "AND orderkey IS NOT NULL GROUP BY returnflag",
    );
    let batched = sql(&mut session, q1);
    let scalar = sql(&mut session, &scalar_q1);
    assert!(batched.rows.len() > 1);
    assert_eq!(batched.rows, scalar.rows);

    assert_eq!(
        sql(
            &mut session,
            "SELECT orderkey,price,discount,shipdate FROM batch_items \
             WHERE orderkey=2048 AND linenumber=1",
        )
        .rows,
        vec![vec![
            Cell::Int(2_048),
            Cell::Decimal("10.00".into()),
            Cell::Decimal("0.05".into()),
            Cell::Date("1998-09-01".into()),
        ]]
    );
}

#[test]
fn batch_sum_preserves_overflow_errors() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE batch_overflow(value BIGINT PRIMARY KEY)",
    );
    sql(
        &mut session,
        "INSERT INTO batch_overflow VALUES(9223372036854775807),(1)",
    );
    let batched = session
        .execute("SELECT sum(value) FROM batch_overflow", &[], false)
        .unwrap_err();
    let scalar = session
        .execute(
            "SELECT sum(value) FROM batch_overflow WHERE value IS NOT NULL",
            &[],
            false,
        )
        .unwrap_err();
    assert_eq!(batched.code, 1264);
    assert_eq!(
        (batched.code, batched.message),
        (scalar.code, scalar.message)
    );
}

#[test]
fn decimal_group_preserves_extreme_keys() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE batch_decimal_groups(id INT PRIMARY KEY,value DECIMAL(38,0))",
    );
    sql(
        &mut session,
        "INSERT INTO batch_decimal_groups VALUES\
         (1,99999999999999999999999999999999999999),\
         (2,99999999999999999999999999999999999999),(3,0)",
    );
    let rows = sql(
        &mut session,
        "SELECT value,count(*) FROM batch_decimal_groups GROUP BY value ORDER BY value",
    )
    .rows;
    assert_eq!(
        rows,
        vec![
            vec![Cell::Decimal("0".into()), Cell::Int(1)],
            vec![
                Cell::Decimal("99999999999999999999999999999999999999".into()),
                Cell::Int(2),
            ],
        ]
    );
}

#[test]
fn parallel_and_serial_text_load_match_and_report_global_error_rows() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for table in ["serial_items", "parallel_items"] {
        sql(
            &mut session,
            &format!(
                "CREATE TABLE {table}(id BIGINT PRIMARY KEY,value VARCHAR(40),note VARCHAR(40))"
            ),
        );
    }
    let input = fixture.path.join("ordered_text.tbl");
    let mut text = String::new();
    for id in 1..=2_050 {
        let note = if id % 10 == 0 {
            "\\N".into()
        } else {
            format!("line\\n{id}")
        };
        text.push_str(&format!("{id}|value\\|{id}|{note}\n"));
    }
    std::fs::write(&input, text).unwrap();
    for (table, parallel) in [("serial_items", false), ("parallel_items", true)] {
        assert_eq!(
            sql(&mut session, &load_statement(&input, table, parallel),).affected,
            2_050
        );
    }
    assert_eq!(
        sql(&mut session, "SELECT * FROM serial_items ORDER BY id").rows,
        sql(&mut session, "SELECT * FROM parallel_items ORDER BY id").rows,
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT value,note FROM parallel_items WHERE id=2048",
        )
        .rows,
        vec![vec![
            Cell::Text("value|2048".into()),
            Cell::Text("line\n2048".into()),
        ]]
    );

    sql(
        &mut session,
        "CREATE TABLE rejected_text(id BIGINT PRIMARY KEY,value VARCHAR(40),note VARCHAR(40))",
    );
    let invalid = fixture.path.join("invalid_text.tbl");
    let mut text = String::new();
    for id in 1..=5_125 {
        text.push_str(&format!("{id}|value|note\n"));
    }
    text.push_str("5126|too|many|fields\n");
    std::fs::write(&invalid, text).unwrap();
    let error = session
        .execute(&load_statement(&invalid, "rejected_text", true), &[], false)
        .unwrap_err();
    assert!(error.message.contains("row 5126"), "{}", error.message);
    assert_eq!(
        sql(&mut session, "SELECT count(*) FROM rejected_text").rows,
        vec![vec![Cell::Int(0)]]
    );
}

#[test]
fn column_blocks_follow_commits_rollback_and_schema_replacement() {
    let fixture = Fixture::new();
    let mut writer = fixture.session();
    let mut reader = fixture.session();
    sql(
        &mut writer,
        "CREATE TABLE blocks(id BIGINT PRIMARY KEY, n BIGINT, d DATE)",
    );
    let values = (0..640)
        .map(|id| format!("({id},1,'1994-01-01')"))
        .collect::<Vec<_>>()
        .join(",");
    sql(&mut writer, &format!("INSERT INTO blocks VALUES {values}"));
    let select = "SELECT sum(n) FROM blocks WHERE d >= date '1994-01-01'";
    let value = |s: &mut mors_kernel::engine::Session, query: &str| sql(s, query).rows;
    let expected = value(
        &mut reader,
        "SELECT sum(n) FROM blocks WHERE id IS NOT NULL",
    );
    assert_eq!(value(&mut reader, select), expected);
    sql(&mut reader, "BEGIN");
    assert_eq!(value(&mut reader, select), expected);
    sql(&mut writer, "BEGIN");
    sql(
        &mut writer,
        "UPDATE blocks SET d='2099-03-04',n=7 WHERE id=257",
    );
    let future = "SELECT sum(n) FROM blocks WHERE d > date '2000-01-01'";
    let updated = value(&mut writer, future);
    assert_ne!(updated, vec![vec![Cell::Null]]);
    sql(&mut writer, "ROLLBACK");
    assert_eq!(value(&mut writer, future), vec![vec![Cell::Null]]);
    sql(
        &mut writer,
        "UPDATE blocks SET d='2099-03-04',n=7 WHERE id=257",
    );
    assert_eq!(value(&mut reader, future), vec![vec![Cell::Null]]);
    sql(&mut reader, "COMMIT");
    assert_eq!(value(&mut reader, future), updated);
    sql(&mut writer, "DELETE FROM blocks WHERE id=257");
    assert_eq!(value(&mut reader, future), vec![vec![Cell::Null]]);
    sql(&mut writer, "TRUNCATE TABLE blocks");
    sql(&mut writer, "INSERT INTO blocks VALUES(0,8,'2100-01-02')");
    assert_eq!(
        value(&mut reader, select),
        value(&mut writer, "SELECT sum(n) FROM blocks WHERE id=0")
    );
}

#[test]
fn range_columns_match_rows_after_gap_insert_key_move_and_rollback() {
    let fixture = Fixture::new();
    let mut writer = fixture.session();
    let mut reader = fixture.session();
    sql(
        &mut writer,
        "CREATE TABLE ranges(id BIGINT PRIMARY KEY, n BIGINT, d DATE)",
    );
    let input = fixture.path.join("ranges.tbl");
    let text = (0..4096)
        .map(|id| format!("{}|1|1994-01-01\n", id * 2))
        .collect::<String>();
    std::fs::write(&input, text).unwrap();
    assert_eq!(
        sql(&mut writer, &load_statement(&input, "ranges", false)).affected,
        4096
    );
    let check = |session: &mut mors_kernel::engine::Session| {
        let fast = sql(
            session,
            "SELECT sum(n) FROM ranges WHERE d >= date '1994-01-01'",
        )
        .rows;
        let rows = sql(
            session,
            "SELECT sum(n) FROM ranges WHERE d >= date '1994-01-01' AND id IS NOT NULL",
        )
        .rows;
        assert_eq!(fast, rows);
        fast
    };
    let original = check(&mut reader);
    assert_eq!(original, vec![vec![Cell::Int(4096)]]);
    assert_eq!(
        sql(
            &mut reader,
            "SELECT sum(n) FROM ranges WHERE d >= date '2094-01-01'"
        )
        .rows,
        vec![vec![Cell::Null]]
    );
    sql(&mut reader, "BEGIN");
    sql(&mut writer, "INSERT INTO ranges VALUES(101,9,'1994-01-01')");
    sql(&mut writer, "UPDATE ranges SET id=9001,n=7 WHERE id=100");
    sql(&mut writer, "DELETE FROM ranges WHERE id=102");
    assert_eq!(check(&mut reader), original);
    sql(&mut reader, "COMMIT");
    let changed = check(&mut reader);
    assert_ne!(changed, original);
    sql(&mut writer, "BEGIN");
    sql(
        &mut writer,
        "UPDATE ranges SET n=20,d='2099-01-01' WHERE id=101",
    );
    sql(&mut writer, "DELETE FROM ranges WHERE id=9001");
    sql(&mut writer, "ROLLBACK");
    assert_eq!(check(&mut reader), changed);
    sql(&mut writer, "ALTER TABLE ranges DROP COLUMN d");
    assert_eq!(
        sql(&mut reader, "SELECT count(*) FROM ranges").rows,
        vec![vec![Cell::Int(4096)]]
    );
}
