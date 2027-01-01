use super::*;

#[test]
fn column_sql_fulltext_dense_and_sparse_candidates_share_visibility() {
    use crate::storage::COLUMN_OUTPUT_KEY_TRACE;
    let path = r17b_test_path("dense-fulltext");
    {
        let engine = Engine::open(&path).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut session = engine.session();
        sql(
            &mut session,
            "CREATE TABLE docs(id INT PRIMARY KEY, body VARCHAR(80))",
        );
        sql(
            &mut session,
            "INSERT INTO docs SELECT result, 'common words' FROM generate_series(1,8192) g",
        );
        sql(&mut session, "INSERT INTO docs VALUES (0,'rare term')");
        sql(&mut session, "CREATE FULLTEXT INDEX ft ON docs(body)");
        let dense =
            "SELECT COUNT(*) FROM docs WHERE MATCH(body) AGAINST('+common +words' IN BOOLEAN MODE)";
        let sparse = "SELECT id FROM docs WHERE MATCH(body) AGAINST('rare' IN BOOLEAN MODE)";
        COLUMN_OUTPUT_KEY_TRACE.with(|count| count.set(0));
        assert_eq!(sql(&mut session, dense).rows, vec![vec![Cell::Int(8192)]]);
        assert_eq!(COLUMN_OUTPUT_KEY_TRACE.with(|count| count.replace(0)), 8193);
        assert_eq!(sql(&mut session, sparse).rows, vec![vec![Cell::Int(0)]]);
        assert_eq!(COLUMN_OUTPUT_KEY_TRACE.with(|count| count.replace(0)), 1);
        sql(&mut session, "BEGIN");
        sql(&mut session, "DELETE FROM docs WHERE id=3");
        sql(
            &mut session,
            "UPDATE docs SET body='common only' WHERE id=5",
        );
        COLUMN_OUTPUT_KEY_TRACE.with(|count| count.set(0));
        assert_eq!(sql(&mut session, dense).rows, vec![vec![Cell::Int(8190)]]);
        assert_eq!(COLUMN_OUTPUT_KEY_TRACE.with(|count| count.replace(0)), 8192);
        sql(&mut session, "INSERT INTO docs VALUES (-1,'common words')");
        assert_eq!(
            sql(
                &mut session,
                "SELECT id FROM docs WHERE MATCH(body) AGAINST('common' IN BOOLEAN MODE) LIMIT 1"
            )
            .rows,
            vec![vec![Cell::Int(-1)]]
        );
        sql(&mut session, "ROLLBACK");
        assert_eq!(sql(&mut session, dense).rows, vec![vec![Cell::Int(8192)]]);
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_fulltext_text_json_checks_existing_and_new_rows() {
    let path = r17b_test_path("json-text-validation");
    {
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        sql(
            &mut session,
            "CREATE TABLE docs(id INT PRIMARY KEY, a TEXT, b VARCHAR(120))",
        );
        sql(
            &mut session,
            r#"INSERT INTO docs VALUES (1,'["green"]','{"x":"blue"}'),(2,'bad','true')"#,
        );
        let create = "CREATE FULLTEXT INDEX ft ON docs(a,b) WITH PARSER json";
        assert!(session.execute(create, &[], false).is_err());
        sql(&mut session, "DELETE FROM docs WHERE id=2");
        sql(&mut session, create);
        assert!(
            session
                .execute(
                    "INSERT INTO docs VALUES(2,'[]','[]'),(3,'bad','true')",
                    &[],
                    false
                )
                .is_err()
        );
        assert_eq!(
            sql(&mut session, "SELECT id FROM docs").rows,
            vec![vec![Cell::Int(1)]]
        );
        assert!(
            session
                .execute("UPDATE docs SET a='bad' WHERE id=1", &[], false)
                .is_err()
        );
        sql(&mut session, "BEGIN");
        sql(&mut session, r#"UPDATE docs SET a='["orange"]' WHERE id=1"#);
        assert_eq!(
            sql(
                &mut session,
                "SELECT id FROM docs WHERE MATCH(a,b) AGAINST('+orange +blue' IN BOOLEAN MODE)"
            )
            .rows,
            vec![vec![Cell::Int(1)]]
        );
        sql(&mut session, "ROLLBACK");
    }
    {
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        assert_eq!(
            sql(
                &mut session,
                "SELECT id FROM docs WHERE MATCH(a,b) AGAINST('+green +blue' IN BOOLEAN MODE)"
            )
            .rows,
            vec![vec![Cell::Int(1)]]
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_insert_select_injective_concat_and_bigint_width() {
    use crate::storage::column_layout::bulk_load::FAIL_BULK_LOAD_BEFORE_PUBLISH;
    let path = r17b_test_path("series-concat");
    {
        let engine = Engine::open(&path).unwrap();
        let mut s = engine.session();
        sql(
            &mut s,
            "CREATE TABLE docs(id VARCHAR(6) PRIMARY KEY, n INT)",
        );
        sql(
            &mut s,
            "CREATE TABLE ints(id BIGINT PRIMARY KEY, n VARCHAR(16))",
        );
        sql(&mut s, "CREATE TABLE small(id VARCHAR(3) PRIMARY KEY)");
        for statement in [
            r#"INSERT INTO docs SELECT "a" || 'bc' || result,7 FROM generate_series(-10,9) g"#,
            "INSERT INTO ints SELECT result,result%3 FROM generate_series(-10,9) g",
        ] {
            FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.set(true));
            let result = s.execute(statement, &[], false);
            assert!(
                !FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.replace(false)),
                "missed publication for {statement}"
            );
            assert!(
                result
                    .unwrap_err()
                    .message
                    .contains("injected column bulk load")
            );
            assert_eq!(sql(&mut s, statement).affected, 20);
        }
        assert_eq!(
            sql(&mut s, "SELECT n FROM docs WHERE id='abc-10'").rows,
            vec![vec![Cell::Int(7)]]
        );
        FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.set(true));
        assert!(
            s.execute(
                "INSERT INTO small SELECT CONCAT('ab',result) FROM generate_series(8,10) g",
                &[],
                false
            )
            .is_err()
        );
        assert!(FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.replace(false)));
        assert_eq!(
            sql(&mut s, "SELECT COUNT(*) FROM small").rows,
            vec![vec![Cell::Int(0)]]
        );
        assert_eq!(
            s.execute(
                "INSERT INTO small SELECT CONCAT('a',result%2) FROM generate_series(1,4) g",
                &[],
                false
            )
            .unwrap_err()
            .code,
            1062
        );
        assert_eq!(
            sql(
                &mut s,
                "INSERT INTO small SELECT CONCAT('b',result,'a') FROM generate_series(3) g"
            )
            .affected,
            3
        );
    }
    Engine::verify_storage(&path).unwrap();
    {
        let engine = Engine::open(&path).unwrap();
        let mut s = engine.session();
        assert_eq!(
            sql(&mut s, "SELECT COUNT(*) FROM docs").rows,
            vec![vec![Cell::Int(20)]]
        );
        assert_eq!(
            sql(&mut s, "SELECT n FROM ints WHERE id=8").rows,
            vec![vec![Cell::Text("2".into())]]
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_insert_select_nullable_unique_projection_and_transitions() {
    use crate::storage::column_layout::bulk_load::FAIL_BULK_LOAD_BEFORE_PUBLISH;
    let path = r17b_test_path("series-null-unique");
    {
        let engine = Engine::open(&path).unwrap();
        let mut s = engine.session();
        sql(
            &mut s,
            "CREATE TABLE t(id INT PRIMARY KEY, a INT, b INT, UNIQUE KEY u(a,b))",
        );
        let load =
            "INSERT INTO t(b,id,a) SELECT NULL,result,result%2 FROM generate_series(1,8193) g";
        FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.set(true));
        let failed = s.execute(load, &[], false);
        assert!(
            !FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.replace(false)),
            "missed publication"
        );
        assert!(
            failed
                .unwrap_err()
                .message
                .contains("injected column bulk load")
        );
        assert_eq!(
            sql(&mut s, "SELECT count(*) FROM t").rows,
            vec![vec![Cell::Int(0)]]
        );
        assert_eq!(sql(&mut s, load).affected, 8193);
        sql(&mut s, "UPDATE t SET b=5 WHERE id=1");
        assert_eq!(
            s.execute("UPDATE t SET b=5 WHERE id=3", &[], false)
                .unwrap_err()
                .code,
            1062
        );
        sql(&mut s, "BEGIN");
        sql(&mut s, "UPDATE t SET b=NULL WHERE id=1");
        sql(&mut s, "UPDATE t SET b=5 WHERE id=3");
        sql(&mut s, "ROLLBACK");
        assert_eq!(
            sql(&mut s, "SELECT id FROM t WHERE a=1 AND b=5").rows,
            vec![vec![Cell::Int(1)]]
        );
        sql(
            &mut s,
            "CREATE TABLE blocked(id INT PRIMARY KEY,a INT,b INT,UNIQUE KEY u(a,b),UNIQUE KEY other_key(a))",
        );
        FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.set(true));
        let result = s.execute(
            "INSERT INTO blocked SELECT result,result%2,NULL FROM generate_series(1,4) g",
            &[],
            false,
        );
        assert!(FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.replace(false)));
        assert_eq!(result.unwrap_err().code, 1062);
        assert_eq!(
            sql(&mut s, "SELECT count(*) FROM blocked").rows,
            vec![vec![Cell::Int(0)]]
        );
    }
    Engine::verify_storage(&path).unwrap();
    {
        let engine = Engine::open(&path).unwrap();
        let mut s = engine.session();
        assert_eq!(
            sql(&mut s, "SELECT count(*) FROM t WHERE b IS NULL").rows,
            vec![vec![Cell::Int(8192)]]
        );
        sql(&mut s, "UPDATE t SET b=NULL WHERE id=1");
        sql(&mut s, "UPDATE t SET b=5 WHERE id=3");
        assert_eq!(
            sql(&mut s, "SELECT id FROM t WHERE a=1 AND b=5").rows,
            vec![vec![Cell::Int(3)]]
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn integer_block_delete_reuses_verified_offsets_without_caching_visibility() {
    use crate::storage::column_layout::{bulk_load::BLOCK_MAX_ROWS, take_hidden_id_decodes};
    let path = r17b_test_path("integer-block-delete");
    let n = BLOCK_MAX_ROWS as i64;
    {
        let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
        engine.column_maintenance.as_ref().unwrap().stop_for_test();
        let mut w = engine.session();
        let mut r = engine.session();
        sql(&mut w, "CREATE TABLE t(k BIGINT PRIMARY KEY,v INT)");
        sql(
            &mut w,
            &format!(
                "INSERT INTO t SELECT result,result%3 FROM generate_series(-100,{}) g",
                n - 101
            ),
        );
        for end in ["ROLLBACK", "COMMIT"] {
            sql(&mut w, "BEGIN");
            take_hidden_id_decodes();
            assert_eq!(
                sql(&mut w, "DELETE FROM t WHERE k>=-32 AND k<32").affected,
                64
            );
            let staged = take_hidden_id_decodes();
            assert_eq!(
                sql(&mut r, "SELECT count(*) FROM t").rows,
                vec![vec![Cell::Int(n)]]
            );
            take_hidden_id_decodes();
            sql(&mut w, end);
            let published = take_hidden_id_decodes();
            assert!(
                (1..=4).contains(&staged) && published <= 4,
                "staged {staged}, published {published}"
            );
        }
        sql(&mut w, "INSERT INTO t VALUES(-1,77)");
        sql(&mut w, "UPDATE t SET k=9000 WHERE k=32");
        assert_eq!(
            sql(&mut r, "SELECT v FROM t WHERE k=-1").rows,
            vec![vec![Cell::Int(77)]]
        );
        assert!(sql(&mut r, "SELECT v FROM t WHERE k=32").rows.is_empty());
        sql(&mut w, "CREATE TABLE gaps(k INT PRIMARY KEY)");
        sql(
            &mut w,
            "INSERT INTO gaps SELECT result FROM generate_series(-200,200,2) g",
        );
        assert_eq!(
            sql(&mut w, "DELETE FROM gaps WHERE k>=-8 AND k<8").affected,
            8
        );
        sql(&mut w, "INSERT INTO gaps VALUES(-1)");
        assert_eq!(
            w.execute("INSERT INTO gaps VALUES(8)", &[], false)
                .unwrap_err()
                .code,
            1062
        );
    }
    Engine::verify_storage(&path).unwrap();
    {
        let engine = Engine::open(&path).unwrap();
        let mut r = engine.session();
        assert_eq!(
            sql(&mut r, "SELECT v FROM t WHERE k=9000").rows,
            vec![vec![Cell::Int(2)]]
        );
        assert_eq!(
            sql(&mut r, "SELECT count(*) FROM t").rows,
            vec![vec![Cell::Int(n - 63)]]
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn hidden_typed_append_retains_source_order_and_statement_atomicity() {
    let path = r17b_test_path("hidden-typed-append");
    let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
    let mut w = engine.session();
    let mut r = engine.session();
    sql(&mut w, "CREATE TABLE t(a INT NOT NULL, b VARCHAR(8))");
    sql(&mut w, "INSERT INTO t VALUES (1,'x'),(1,NULL)");
    sql(&mut w, "BEGIN");
    assert_eq!(sql(&mut w, "INSERT INTO t SELECT * FROM t").affected, 2);
    sql(&mut w, "SAVEPOINT start_append");
    assert_eq!(sql(&mut w, "INSERT INTO t SELECT * FROM t").affected, 4);
    assert_eq!(
        sql(&mut w, "SELECT COUNT(*),COUNT(b) FROM t").rows,
        vec![vec![Cell::Int(8), Cell::Int(4)]]
    );
    assert_eq!(
        sql(&mut r, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(2)]]
    );
    sql(&mut w, "ROLLBACK TO SAVEPOINT start_append");
    assert_eq!(
        sql(&mut w, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(4)]]
    );
    sql(&mut w, "ROLLBACK");
    sql(&mut w, "BEGIN");
    assert!(
        w.execute("INSERT INTO t SELECT NULL,b FROM t", &[], false)
            .is_err()
    );
    assert_eq!(
        sql(&mut w, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(2)]]
    );
    assert_eq!(
        sql(
            &mut w,
            "INSERT INTO t(b,a) SELECT 'data',result FROM generate_series(1,5000) g"
        )
        .affected,
        5000
    );
    let Some(Transaction::Write(tx)) = w.transaction.as_ref() else {
        panic!("expected private writes")
    };
    assert!(tx.column_appends_only());
    let mut last = 0;
    let mut n = 0;
    tx.for_each_column_row(|_, _, _, row| {
        n += 1;
        assert!(row.row_id > last && row.expected.is_none());
        last = row.row_id;
        assert_eq!(row.row, Some(vec![Cell::Int(n), Cell::Text("data".into())]));
        Ok(())
    })
    .unwrap();
    assert_eq!(n, 5000);
    sql(&mut w, "COMMIT");
    drop((w, r, engine));
    let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
    let mut s = engine.session();
    assert_eq!(
        sql(&mut s, "SELECT COUNT(*),COUNT(b),MAX(a) FROM t").rows,
        vec![vec![Cell::Int(5002), Cell::Int(5001), Cell::Int(5000)]]
    );
    drop((s, engine));
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_insert_select_integer_projection_matches_scalar_execution() {
    let path = r17b_test_path("integer-projection");
    {
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        for (table, projection, src) in [
            (
                "descending_ids",
                "result AS n, *, result",
                "generate_series(9,-13,-4)",
            ),
            ("empty_ids", "*, result, *", "generate_series(1,0,2)"),
            (
                "mixed_ids",
                "result, result % 3, 7",
                "generate_series(-8,8,2)",
            ),
            (
                "filtered_ids",
                "result, *, *",
                "generate_series(1,6) s WHERE result > 2 LIMIT 2",
            ),
        ] {
            sql(
                &mut session,
                &format!("CREATE TABLE {table}(a INT PRIMARY KEY, b BIGINT, c INT)"),
            );
            let query = format!("SELECT {projection} FROM {src}");
            let mut expected = sql(&mut session, &query).rows;
            expected.sort_by_key(|row| match row[0] {
                Cell::Int(n) => n,
                _ => unreachable!(),
            });
            let insert = format!("INSERT INTO {table}(a,c,b) {query}");
            assert_eq!(sql(&mut session, &insert).affected, expected.len() as u64);
            assert_eq!(
                sql(
                    &mut session,
                    &format!("SELECT a,c,b FROM {table} ORDER BY a")
                )
                .rows,
                expected
            );
        }
    }
    Engine::verify_storage(&path).unwrap();
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn hidden_series_assigns_literals_and_rolls_back_late_overflow() {
    let path = r17b_test_path("staged-literal");
    {
        let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
        let mut w = engine.session();
        let mut r = engine.session();
        sql(&mut w, "CREATE TABLE t(a INT, b VARCHAR(4), c BIGINT)");
        sql(&mut w, "BEGIN");
        assert_eq!(sql(&mut w,r#"INSERT INTO t(c,b,a) SELECT *, "数据", result AS n FROM generate_series(3,-1,-2) g"#).affected,3);
        let expected = vec![-1, 1, 3]
            .into_iter()
            .map(|n| vec![Cell::Int(n), Cell::Text("数据".into()), Cell::Int(n)])
            .collect::<Vec<_>>();
        let read = "SELECT a,b,c FROM t ORDER BY a";
        assert_eq!(sql(&mut w, read).rows, expected);
        assert!(sql(&mut r, read).rows.is_empty());
        for bad in [
            "INSERT INTO t SELECT *, 'x', * FROM generate_series(2147483646,2147483649) g",
            "INSERT INTO t SELECT *, 'toolong', * FROM generate_series(2) g",
            "INSERT INTO t SELECT unknown, 'x', * FROM generate_series(2) g",
        ] {
            assert!(w.execute(bad, &[], false).is_err(), "{bad}");
            assert_eq!(sql(&mut w, read).rows, expected);
        }
        sql(&mut w, "ROLLBACK");
        assert!(sql(&mut r, read).rows.is_empty());
    }
    Engine::verify_storage(&path).unwrap();
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_transaction_replace_committed_table() {
    let path = r17b_test_path("replace-committed");
    {
        let engine = Engine::open(&path).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut w = engine.session();
        let mut r = engine.session();
        sql(&mut w, "CREATE TABLE t(id INT PRIMARY KEY, v INT UNIQUE)");
        sql(&mut w, "INSERT INTO t VALUES(1,9)");
        let original = vec![vec![Cell::Int(1), Cell::Int(9)]];
        for finish in ["ROLLBACK", "COMMIT"] {
            sql(&mut w, "BEGIN");
            assert_eq!(sql(&mut w, "SELECT * FROM t").rows, original);
            sql(&mut w, "TRUNCATE t");
            assert!(sql(&mut w, "SELECT * FROM t").rows.is_empty());
            sql(&mut w, "INSERT INTO t VALUES(1,9),(2,8),(3,7),(4,6)");
            sql(&mut w, "TRUNCATE TABLE t");
            sql(&mut w, "INSERT INTO t VALUES(2,9)");
            assert_eq!(
                sql(&mut w, "SELECT id FROM t WHERE v=9").rows,
                vec![vec![Cell::Int(2)]]
            );
            assert_eq!(sql(&mut r, "SELECT * FROM t").rows, original);
            sql(&mut w, "DROP TABLE t");
            sql(&mut w, "CREATE TABLE t(k INT PRIMARY KEY)");
            sql(&mut w, "INSERT INTO t VALUES (15)");
            assert_eq!(sql(&mut r, "SELECT * FROM t").rows, original);
            sql(&mut w, finish);
            if finish == "ROLLBACK" {
                assert_eq!(sql(&mut r, "SELECT * FROM t").rows, original);
            }
        }
        sql(&mut w, "BEGIN");
        sql(&mut w, "DROP TABLE t");
        sql(&mut w, "CREATE TABLE t(k INT PRIMARY KEY)");
        sql(&mut w, "INSERT INTO t VALUES(16)");
        sql(&mut w, "ROLLBACK");
        sql(&mut w, "BEGIN");
        sql(&mut w, "INSERT INTO t VALUES(18)");
        assert_eq!(w.execute("TRUNCATE t", &[], false).unwrap_err().code, 1235);
        sql(&mut w, "DROP TABLE t");
        sql(&mut w, "ROLLBACK");
        assert_eq!(
            sql(&mut r, "SELECT * FROM t").rows,
            vec![vec![Cell::Int(15)]]
        );
        sql(&mut w, "BEGIN");
        sql(&mut w, "TRUNCATE t");
        sql(&mut w, "INSERT INTO t VALUES(99)");
        FAIL_COLUMN_SQL_BEFORE_PUBLISH.with(|armed| armed.set(true));
        assert!(w.execute("COMMIT", &[], false).is_err());
        assert_eq!(
            sql(&mut r, "SELECT * FROM t").rows,
            vec![vec![Cell::Int(15)]]
        );
    }
    {
        let engine = Engine::open(&path).unwrap();
        let mut s = engine.session();
        assert_eq!(
            sql(&mut s, "SELECT * FROM t").rows,
            vec![vec![Cell::Int(15)]]
        );
        sql(&mut s, "BEGIN");
        sql(&mut s, "TRUNCATE TABLE t");
        sql(&mut s, "INSERT INTO t VALUES(22)");
        sql(&mut s, "COMMIT");
    }
    {
        let engine = Engine::open(&path).unwrap();
        assert_eq!(
            sql(&mut engine.session(), "SELECT * FROM t").rows,
            vec![vec![Cell::Int(22)]]
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_show_accounts_is_scoped_and_counts_pinned_blocks() {
    let path = r17b_test_path("show-accounts");
    {
        let engine = Engine::open(&path).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut sys = engine.session();
        let tenant = engine
            .create_internal_account("reports", "owner", [14; 20])
            .unwrap();
        let mut admin = engine.session_for_tenant(tenant).unwrap();
        create_column_test_user(&engine);
        assert!(
            column_test_user(&engine)
                .execute("SHOW ACCOUNTS", &[], false)
                .is_err()
        );
        assert!(
            admin
                .execute("SHOW ACCOUNTS LIKE 'sys'", &[], false)
                .is_err()
        );
        let reply = sql(&mut admin, "SHOW ACCOUNTS");
        assert_eq!(reply.columns.len(), 10);
        assert_eq!(reply.rows.len(), 1);
        let initial = &reply.rows[0];
        assert_eq!(
            &initial[..2],
            &[Cell::Text("reports".into()), Cell::Text("owner".into())]
        );
        assert!(matches!(initial[2], Cell::Timestamp(_)));
        assert_eq!(initial[3], Cell::Text("open".into()));
        assert_eq!(initial[4], Cell::Null);
        assert_eq!(
            sql(&mut sys, "SHOW ACCOUNTS LIKE 'repo_ts'").rows,
            reply.rows
        );
        assert!(sql(&mut sys, "SHOW ACCOUNTS LIKE 'nope%'").rows.is_empty());
        sql(&mut admin, "CREATE DATABASE inventory");
        sql(
            &mut admin,
            "CREATE TABLE inventory.events (id INT PRIMARY KEY)",
        );
        sql(
            &mut admin,
            "INSERT INTO inventory.events SELECT result FROM generate_series(1,20000) g",
        );
        let live = sql(&mut admin, "SHOW ACCOUNTS").rows.remove(0);
        for i in [5, 6] {
            let Cell::Int(n) = initial[i] else { panic!() };
            assert_eq!(live[i], Cell::Int(n + 1));
        }
        assert!(matches!(live[7],Cell::Float(n) if n>0.0));
        assert_eq!(live[8], Cell::Float(0.0));
        sql(
            &mut admin,
            "CREATE SNAPSHOT audit_one FOR TABLE inventory events",
        );
        sql(
            &mut admin,
            "CREATE SNAPSHOT audit_two FOR TABLE inventory events",
        );
        assert_eq!(
            sql(&mut admin, "SHOW ACCOUNTS").rows[0][8],
            Cell::Float(0.0)
        );
        sql(&mut admin, "DROP TABLE inventory.events");
        let pinned = sql(&mut admin, "SHOW ACCOUNTS").rows.remove(0);
        assert_eq!(pinned[7], Cell::Float(0.0));
        assert_eq!(pinned[8], live[7]);
        sql(&mut admin, "DROP SNAPSHOT audit_one");
        assert_eq!(sql(&mut admin, "SHOW ACCOUNTS").rows[0][8], live[7]);
        sql(&mut admin, "DROP SNAPSHOT audit_two");
        assert_eq!(
            sql(&mut admin, "SHOW ACCOUNTS").rows[0][8],
            Cell::Float(0.0)
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_insert_select_regular_indexes_share_publication() {
    use crate::storage::column_layout::bulk_load::FAIL_BULK_LOAD_BEFORE_PUBLISH;
    let path = r17b_test_path("series-secondary");
    {
        let engine = Engine::open(&path).unwrap();
        let mut w = engine.session();
        let mut reader = engine.session();
        reader.isolation = TransactionIsolation::Snapshot;
        sql(
            &mut w,
            "CREATE TABLE t(id BIGINT PRIMARY KEY, a INT, b INT, KEY k(a), KEY ab(a,b))",
        );
        sql(&mut reader, "BEGIN");
        assert!(
            sql(&mut reader, "SELECT id FROM t WHERE a=7")
                .rows
                .is_empty()
        );
        let insert =
            "INSERT INTO t(b,id,a) SELECT result%3,result,result FROM generate_series(1,8193) g";
        FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.set(true));
        let result = w.execute(insert, &[], false);
        assert!(
            !FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.replace(false)),
            "missed publication"
        );
        assert!(
            result
                .unwrap_err()
                .message
                .contains("injected column bulk load")
        );
        assert!(sql(&mut w, "SELECT id FROM t WHERE a=7").rows.is_empty());
        assert_eq!(sql(&mut w, insert).affected, 8193);
        assert!(
            sql(&mut reader, "SELECT id FROM t WHERE a=7")
                .rows
                .is_empty()
        );
        sql(&mut reader, "COMMIT");
        crate::exec_guard::reset_stats();
        assert_eq!(
            sql(&mut reader, "SELECT id FROM t WHERE a=7").rows,
            vec![vec![Cell::Int(7)]]
        );
        assert!(crate::exec_guard::snapshot_stats().secondary_index_lookups > 0);
        sql(&mut w, "UPDATE t SET a=8 WHERE id=7");
        sql(&mut w, "DELETE FROM t WHERE id=8193");
        assert_eq!(w.execute(insert, &[], false).unwrap_err().code, 1062);
        sql(
            &mut w,
            "CREATE TABLE u(id INT PRIMARY KEY, v INT, UNIQUE KEY uq(v), KEY idx(v))",
        );
        assert_eq!(
            w.execute(
                "INSERT INTO u SELECT result,result%2 FROM generate_series(1,5) g",
                &[],
                false
            )
            .unwrap_err()
            .code,
            1062
        );
        assert!(sql(&mut w, "SELECT id FROM u").rows.is_empty());
    }
    Engine::verify_storage(&path).unwrap();
    {
        let engine = Engine::open(&path).unwrap();
        let mut s = engine.session();
        assert_eq!(
            sql(&mut s, "SELECT id FROM t WHERE a=8 ORDER BY id").rows,
            vec![vec![Cell::Int(7)], vec![Cell::Int(8)]]
        );
        assert!(sql(&mut s, "SELECT id FROM t WHERE a=8193").rows.is_empty());
        assert_eq!(
            sql(&mut s, "SELECT id FROM t WHERE a=8 AND b=1").rows,
            vec![vec![Cell::Int(7)]]
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_insert_select_injective_unique_index_keeps_conflicts_atomic() {
    use crate::storage::column_layout::bulk_load::FAIL_BULK_LOAD_BEFORE_PUBLISH;
    let path = r17b_test_path("series-unique");
    {
        let engine = Engine::open(&path).unwrap();
        let mut w = engine.session();
        sql(
            &mut w,
            "CREATE TABLE t(a INT,b INT,c INT,d INT,PRIMARY KEY(a,b),KEY kd(d),UNIQUE KEY u(c),UNIQUE KEY both_keys(d,c))",
        );
        let insert = "INSERT INTO t(c,b,d,a) SELECT result,result,result%3,result FROM generate_series(8194,1,-1) s";
        FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.set(true));
        let result = w.execute(insert, &[], false);
        assert!(
            !FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.replace(false)),
            "missed unique publication"
        );
        assert!(
            result
                .unwrap_err()
                .message
                .contains("injected column bulk load")
        );
        assert!(sql(&mut w, "SELECT a FROM t WHERE c=2").rows.is_empty());
        assert_eq!(sql(&mut w, insert).affected, 8194);
        assert_eq!(
            w.execute("INSERT INTO t VALUES(0,0,2,3)", &[], false)
                .unwrap_err()
                .code,
            1062
        );
        assert_eq!(
            w.execute("UPDATE t SET c=2 WHERE a=4 AND b=4", &[], false)
                .unwrap_err()
                .code,
            1062
        );
        sql(&mut w, "UPDATE t SET c=NULL WHERE a=2 AND b=2");
        sql(&mut w, "INSERT INTO t VALUES(0,0,2,3)");
        assert_eq!(
            sql(&mut w, "SELECT a FROM t WHERE c=2").rows,
            vec![vec![Cell::Int(0)]]
        );
        sql(
            &mut w,
            "CREATE TABLE reject_dup(id INT PRIMARY KEY,b INT NOT NULL,UNIQUE KEY uk(b))",
        );
        FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.set(true));
        assert_eq!(
            w.execute(
                "INSERT INTO reject_dup SELECT result,result%2 FROM generate_series(1,5) s",
                &[],
                false
            )
            .unwrap_err()
            .code,
            1062
        );
        assert!(FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|f| f.replace(false)));
        assert!(sql(&mut w, "SELECT id FROM reject_dup").rows.is_empty());
    }
    Engine::verify_storage(&path).unwrap();
    {
        let engine = Engine::open(&path).unwrap();
        let mut s = engine.session();
        assert_eq!(
            sql(&mut s, "SELECT a FROM t WHERE c=8194").rows,
            vec![vec![Cell::Int(8194)]]
        );
        assert_eq!(
            s.execute("INSERT INTO t VALUES(0,1,2,3)", &[], false)
                .unwrap_err()
                .code,
            1062
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn private_replace_probes_fragments_once_per_statement() {
    let path = r17b_test_path("private-replace");
    WriteTransaction::set_sql_spill_rows_for_test(16);
    {
        let engine = Engine::open(&path).unwrap();
        let mut w = engine.session();
        let mut r = engine.session();
        sql(&mut w, "CREATE TABLE t(k INT PRIMARY KEY, v INT)");
        sql(&mut w, "INSERT INTO t VALUES(-5,42),(0,0)");
        sql(&mut w, "BEGIN");
        sql(
            &mut w,
            "REPLACE INTO t SELECT result,result FROM generate_series(1,128) g",
        );
        sql(&mut w, "SAVEPOINT s");
        for (lo, hi, old) in [(65, 192, 64), (97, 224, 96)] {
            let Some(Transaction::Write(tx)) = w.transaction.as_ref() else {
                panic!("expected native writer")
            };
            let pieces = tx.sql_private_fragment_count_for_test();
            assert!(pieces >= 8);
            WriteTransaction::take_sql_merge_reads_for_test();
            let reply = sql(
                &mut w,
                &format!("REPLACE INTO t SELECT result,{hi} FROM generate_series({lo},{hi}) g"),
            );
            let reads = WriteTransaction::take_sql_merge_reads_for_test();
            assert_eq!(reply.affected, 128 + old);
            assert!(
                reads <= 4 * pieces,
                "fragment reads {reads} for {pieces} pieces"
            );
            assert_eq!(
                sql(&mut w, "SELECT v FROM t WHERE k=100").rows,
                vec![vec![Cell::Int(hi)]]
            );
        }
        assert!(sql(&mut r, "SELECT v FROM t WHERE k=100").rows.is_empty());
        sql(&mut w, "ROLLBACK TO SAVEPOINT s");
        assert_eq!(
            sql(&mut w, "SELECT v FROM t WHERE k=100").rows,
            vec![vec![Cell::Int(100)]]
        );
        sql(&mut w, "DELETE FROM t WHERE k IN (-5,2,4)");
        sql(
            &mut w,
            "REPLACE INTO t SELECT result,9 FROM generate_series(-8,20) g",
        );
        sql(&mut w, "COMMIT");
        assert_eq!(
            sql(&mut r, "SELECT COUNT(*) FROM t").rows,
            vec![vec![Cell::Int(137)]]
        );
    }
    WriteTransaction::set_sql_spill_rows_for_test(4);
    Engine::verify_storage(&path).unwrap();
    {
        let engine = Engine::open(&path).unwrap();
        let mut s = engine.session();
        assert_eq!(
            sql(
                &mut s,
                "SELECT k FROM t WHERE k IN (-5,2,4) AND v=9 ORDER BY k"
            )
            .rows,
            vec![vec![Cell::Int(-5)], vec![Cell::Int(2)], vec![Cell::Int(4)]]
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_dense_secondary_materializes_in_index_order() {
    use crate::storage::COLUMN_OUTPUT_KEY_TRACE;
    let path = r17b_test_path("dense-secondary");
    {
        let engine = Engine::open(&path).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut w = engine.session();
        let mut r = engine.session();
        sql(
            &mut w,
            "CREATE TABLE t(k INT PRIMARY KEY,v INT, KEY idx(v))",
        );
        sql(
            &mut w,
            "INSERT INTO t SELECT result,result%2 FROM generate_series(1,4096) s",
        );
        sql(&mut w, "INSERT INTO t VALUES (-5,1),(0,3)");
        let query = "SELECT k FROM t WHERE v=1 LIMIT 3";
        COLUMN_OUTPUT_KEY_TRACE.with(|c| c.set(0));
        assert_eq!(
            sql(&mut w, query).rows,
            vec![vec![Cell::Int(-5)], vec![Cell::Int(1)], vec![Cell::Int(3)]]
        );
        assert_eq!(COLUMN_OUTPUT_KEY_TRACE.with(|c| c.replace(0)), 4098);
        assert_eq!(
            sql(&mut w, "SELECT k FROM t WHERE v=3").rows,
            vec![vec![Cell::Int(0)]]
        );
        assert_eq!(COLUMN_OUTPUT_KEY_TRACE.with(|c| c.replace(0)), 1);
        sql(&mut w, "BEGIN");
        sql(&mut w, "UPDATE t SET v=2 WHERE k=1");
        sql(&mut w, "DELETE FROM t WHERE k=3");
        sql(&mut w, "INSERT INTO t VALUES(-9,1)");
        assert_eq!(
            sql(&mut w, query).rows,
            vec![vec![Cell::Int(-9)], vec![Cell::Int(-5)], vec![Cell::Int(5)]]
        );
        assert_eq!(
            sql(&mut r, query).rows,
            vec![vec![Cell::Int(-5)], vec![Cell::Int(1)], vec![Cell::Int(3)]]
        );
        sql(&mut w, "ROLLBACK");
        assert_eq!(
            sql(&mut w, "SELECT k FROM t WHERE v=1 ORDER BY k DESC LIMIT 2").rows,
            vec![vec![Cell::Int(4095)], vec![Cell::Int(4093)]]
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_duplicate_probes_share_the_statement_layout() {
    use crate::storage::COLUMN_TABLE_LOOKUPS;
    let path = r17b_test_path("duplicate-layout");
    {
        let engine = Engine::open(&path).unwrap();
        let mut w = engine.session();
        let mut r = engine.session();
        sql(&mut w, "CREATE TABLE t(id INT PRIMARY KEY, a INT)");
        sql(&mut w, "INSERT INTO t VALUES(1,42)");
        for suffix in ["", " ON DUPLICATE KEY UPDATE a=99"] {
            let mut probes = Vec::new();
            for n in [3, 128] {
                let op = if suffix.is_empty() {
                    "INSERT IGNORE"
                } else {
                    "INSERT"
                };
                let values = (1..=n)
                    .map(|i| format!("({i},{i})"))
                    .collect::<Vec<_>>()
                    .join(",");
                let query = format!("{op} INTO t VALUES {values}{suffix}");
                sql(&mut w, "BEGIN");
                COLUMN_TABLE_LOOKUPS.with(|c| c.set(0));
                sql(&mut w, &query);
                probes.push(COLUMN_TABLE_LOOKUPS.with(|c| c.replace(0)));
                let expected = if suffix.is_empty() { 42 } else { 99 };
                assert_eq!(
                    sql(&mut w, "SELECT a FROM t WHERE id=1").rows,
                    vec![vec![Cell::Int(expected)]]
                );
                assert_eq!(
                    sql(&mut w, "SELECT COUNT(*) FROM t").rows,
                    vec![vec![Cell::Int(n)]]
                );
                assert_eq!(
                    sql(&mut r, "SELECT a FROM t").rows,
                    vec![vec![Cell::Int(42)]]
                );
                sql(&mut w, "ROLLBACK");
            }
            assert!(probes[0] > 0);
            assert_eq!(probes[0], probes[1], "{suffix}");
        }
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_whole_delete_keeps_sequence_reader_and_index_semantics() {
    let path = r17b_test_path("whole-delete");
    {
        let engine = Engine::open(&path).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut w = engine.session();
        let mut r = engine.session();
        let identity = || {
            let snapshot = engine.db.begin_read().unwrap();
            let view = View::Read(&snapshot, 0, None);
            let _access = view.column_access();
            let schema = view.schema("default.t").unwrap();
            (schema.id.unwrap(), schema.sequence.unwrap())
        };
        sql(
            &mut w,
            "CREATE TABLE t(k BIGINT AUTO_INCREMENT PRIMARY KEY, a INT, b INT, KEY ix(a), UNIQUE KEY ux(b))",
        );
        sql(
            &mut w,
            "INSERT INTO t(k,a,b) SELECT result,result,result FROM generate_series(1,8192) g",
        );
        sql(&mut w, "INSERT INTO t(a,b) VALUES(-3,NULL)");
        let old = identity();
        sql(&mut w, "BEGIN");
        assert_eq!(sql(&mut w, "DELETE FROM t LIMIT 1").affected, 1);
        sql(&mut w, "ROLLBACK");
        assert_eq!(identity(), old);
        sql(&mut r, "BEGIN");
        let query = "SELECT k FROM t WHERE b=2";
        assert_eq!(sql(&mut r, query).rows, vec![vec![Cell::Int(2)]]);
        assert_eq!(sql(&mut w, "DELETE FROM t").affected, 8193);
        let new = identity();
        assert_ne!(new.0, old.0);
        assert_eq!(new.1, old.1);
        assert_eq!(sql(&mut r, query).rows, vec![vec![Cell::Int(2)]]);
        assert!(sql(&mut w, query).rows.is_empty());
        sql(&mut w, "INSERT INTO t(a,b) VALUES(-1,2)");
        assert_eq!(sql(&mut w, query).rows, vec![vec![Cell::Int(8194)]]);
        sql(&mut r, "COMMIT");
        assert_eq!(sql(&mut r, query).rows, vec![vec![Cell::Int(8194)]]);
    }
    {
        let engine = Engine::open(&path).unwrap();
        let mut w = engine.session();
        assert_eq!(
            sql(&mut w, "SELECT k FROM t WHERE a=-1").rows,
            vec![vec![Cell::Int(8194)]]
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_whole_delete_rejects_missing_index_and_preserves_named_snapshot() {
    use crate::storage::SECONDARY_ENTRIES;
    let path = r17b_test_path("whole-delete-index");
    {
        let engine = Engine::open(&path).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut w = engine.session();
        w.isolation = TransactionIsolation::ReadCommitted;
        sql(
            &mut w,
            "CREATE TABLE t(k INT PRIMARY KEY, v INT, KEY ix(v))",
        );
        sql(
            &mut w,
            "INSERT INTO t SELECT result,result FROM generate_series(1,4096) g",
        );
        let identity = || {
            let read = engine.db.begin_read().unwrap();
            let view = View::Read(&read, 0, None);
            let _access = view.column_access();
            view.schema("default.t").unwrap().id.unwrap()
        };
        let old = identity();
        let key = {
            let tx = engine.db.begin_write().unwrap();
            let mut entries = tx.open_table(SECONDARY_ENTRIES).unwrap();
            let key = entries.first().unwrap().unwrap().0.value().to_owned();
            entries.remove(key.as_str()).unwrap();
            drop(entries);
            tx.commit().unwrap();
            key
        };
        assert!(
            w.execute("DELETE FROM t", &[], false)
                .unwrap_err()
                .message
                .contains("secondary index entry")
        );
        assert_eq!(identity(), old);
        assert!(engine.stopped.load(Ordering::Acquire));
        // Restore the deliberately removed fixture entry before reopening.
        let tx = engine.db.begin_write().unwrap();
        tx.open_table(SECONDARY_ENTRIES)
            .unwrap()
            .insert(key.as_str(), 1)
            .unwrap();
        tx.commit().unwrap();
        drop((w, engine));
        let engine = Engine::open(&path).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut w = engine.session();
        w.isolation = TransactionIsolation::ReadCommitted;
        let identity = || {
            let read = engine.db.begin_read().unwrap();
            let view = View::Read(&read, 0, None);
            let _access = view.column_access();
            view.schema("default.t").unwrap().id.unwrap()
        };
        assert_eq!(
            sql(&mut w, "SELECT COUNT(*) FROM t").rows,
            vec![vec![Cell::Int(4096)]]
        );
        sql(&mut w, "CREATE SNAPSHOT preserved FOR TABLE default t");
        assert_eq!(sql(&mut w, "DELETE FROM t").affected, 4096);
        assert_eq!(identity(), old);
        assert_eq!(
            sql(&mut w, "SELECT COUNT(*) FROM t{snapshot='preserved'}").rows,
            vec![vec![Cell::Int(4096)]]
        );
        assert!(sql(&mut w, "SELECT k FROM t WHERE v=1").rows.is_empty());
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_insert_groups_blocks_without_losing_visibility_or_gc_roots() {
    use crate::storage::{column_catalog, column_layout::bulk_load::BLOCK_MAX_ROWS};
    let path = r17b_test_path("grouped-blocks");
    let n = BLOCK_MAX_ROWS * 9;
    {
        let engine = Engine::open(&path).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut w = engine.session();
        sql(&mut w, "CREATE TABLE t(k INT PRIMARY KEY, v INT)");
        sql(&mut w, "INSERT INTO t VALUES(7,-1)");
        let statement =
            format!("INSERT IGNORE INTO t SELECT result,result FROM generate_series(1,{n}) g");
        assert_eq!(sql(&mut w, &statement).affected, n as u64 - 1);
        let snap = engine.db.begin_read().unwrap();
        let objects = r17b_mobj_files(snap.column_object_root().unwrap());
        assert_eq!(objects.len(), 2);
        drop(snap);
        sql(&mut w, "CREATE SNAPSHOT multi FOR TABLE default t");
        sql(&mut w, "UPDATE t SET v=1 WHERE k=12345");
        sql(&mut w, "DELETE FROM t WHERE k=65000");
        column_catalog::reclaim_unreachable_objects(&engine.db).unwrap();
    }
    {
        let engine = Engine::open(&path).unwrap();
        let mut r = engine.session();
        assert_eq!(
            sql(
                &mut r,
                "SELECT v FROM t WHERE k IN (7,12345,65000,70000) ORDER BY k"
            )
            .rows,
            vec![
                vec![Cell::Int(-1)],
                vec![Cell::Int(1)],
                vec![Cell::Int(70000)]
            ]
        );
        assert_eq!(
            sql(
                &mut r,
                "SELECT v FROM t{snapshot='multi'} WHERE k IN (7,12345,65000,70000) ORDER BY k"
            )
            .rows,
            vec![
                vec![Cell::Int(-1)],
                vec![Cell::Int(12345)],
                vec![Cell::Int(65000)],
                vec![Cell::Int(70000)]
            ]
        );
        assert_eq!(
            sql(&mut r, "SELECT COUNT(*) FROM t").rows,
            vec![vec![Cell::Int(n as i64 - 1)]]
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_drop_primary_reuses_ordered_blocks_atomically() {
    use crate::storage::{COLUMN_OUTPUT_KEY_TRACE, column_catalog, column_layout};
    let path = r17b_test_path("drop-primary-reuse");
    let alter = "ALTER TABLE t DROP PRIMARY KEY";
    let data = "SELECT COUNT(*), SUM(k), SUM(v) FROM t";
    let original = vec![vec![
        Cell::Int(16384),
        Cell::Int(134225920),
        Cell::Int(16384),
    ]];
    {
        let engine = Engine::open(&path).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut w = engine.session();
        let mut r = engine.session();
        sql(&mut w, "CREATE TABLE t(k INT PRIMARY KEY, v INT)");
        sql(
            &mut w,
            "INSERT INTO t SELECT *,1 FROM generate_series(1,16384) g",
        );
        let before = engine.db.begin_read().unwrap();
        let old_view = View::Read(&before, 0, None);
        let _access = old_view.column_access();
        let old = old_view.schema("default.t").unwrap().id.unwrap();
        let root = before.column_object_root().unwrap();
        let objects = r17b_mobj_files(root);
        assert!(!objects.is_empty());
        sql(&mut r, "BEGIN");
        let expected = sql(&mut r, data).rows;
        assert_eq!(expected, original);

        COLUMN_OUTPUT_KEY_TRACE.with(|trace| trace.set(0));
        sql(&mut w, alter);
        assert_eq!(COLUMN_OUTPUT_KEY_TRACE.with(|trace| trace.replace(0)), 0);
        let after = engine.db.begin_read().unwrap();
        let new_view = View::Read(&after, 0, None);
        let _new_access = new_view.column_access();
        let schema = new_view.schema("default.t").unwrap();
        assert!(schema.primary.is_empty());
        assert!(!schema.fields[0].nullable);
        let new = schema.id.unwrap();
        assert_ne!(old, new);
        assert_eq!(
            column_catalog::catalog_snapshot(&before, 0, old)
                .unwrap()
                .block_count,
            2
        );
        assert_eq!(
            column_catalog::catalog_snapshot(&after, 0, old)
                .unwrap()
                .block_count,
            0
        );
        let cat = column_catalog::catalog_snapshot(&after, 0, new).unwrap();
        let blocks = cat.indexed_blocks().unwrap();
        assert_eq!(blocks.len(), 2);
        assert!(blocks.iter().all(column_catalog::BlockMeta::hidden_key));
        assert_eq!(r17b_mobj_files(root), objects);
        let read = crate::storage::column_mvcc::ReadView::borrow_snapshot(&after).unwrap();
        let raw = crate::storage::column_format::sort_key_field(
            &crate::types::Kind::Uint64,
            &Cell::UInt(blocks[0].min_row_id.unwrap()),
        )
        .unwrap();
        assert!(
            column_layout::lookup_located(
                &read,
                0,
                new,
                u64::MAX,
                &raw,
                10,
                crate::types::MAX_SCAN
            )
            .unwrap()
            .is_some()
        );
        assert_eq!(sql(&mut w, data).rows, expected);
        sql(&mut w, "UPDATE t SET v=7 WHERE k=1");
        sql(&mut w, "DELETE FROM t WHERE k=2");
        sql(&mut w, "INSERT INTO t VALUES (1,9)");
        assert_eq!(
            sql(&mut r, "SELECT v FROM t WHERE k=1").rows,
            vec![vec![Cell::Int(1)]]
        );
        assert_eq!(sql(&mut r, data).rows, expected);
        sql(&mut r, "COMMIT");
        let root = root.to_owned();
        drop((_access, _new_access));
        drop((before, after));
        column_catalog::reclaim_unreachable_objects(&engine.db).unwrap();
        assert_eq!(r17b_mobj_files(&root), objects);
    }
    Engine::verify_storage(&path).unwrap();
    {
        let engine = Engine::open(&path).unwrap();
        let mut r = engine.session();
        assert_eq!(
            sql(&mut r, "SELECT v FROM t WHERE k=1 ORDER BY v").rows,
            vec![vec![Cell::Int(7)], vec![Cell::Int(9)]]
        );
        assert!(sql(&mut r, "SELECT v FROM t WHERE k=2").rows.is_empty());
        assert_eq!(
            sql(&mut r, "SELECT COUNT(*) FROM t").rows,
            vec![vec![Cell::Int(16384)]]
        );
        assert_eq!(r.execute(alter, &[], false).unwrap_err().code, 1091);
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_drop_primary_survives_process_kill() {
    use crate::storage::column_catalog;
    const PATH_ENV: &str = "MORS_TEST_DROP_PRIMARY_KILL_PATH";
    if let Some(path) = std::env::var_os(PATH_ENV) {
        let path = std::path::PathBuf::from(path);
        let engine = Engine::open(&path).unwrap();
        engine.stop_column_maintenance_for_test();
        sql(&mut engine.session(), "ALTER TABLE t DROP PRIMARY KEY");
        std::fs::write(path.join("ready"), b"committed").unwrap();
        loop {
            std::thread::park();
        }
    }
    for after in [false, true] {
        let path = r17b_test_path("drop-primary-kill");
        let old = {
            let engine = Engine::open(&path).unwrap();
            engine.stop_column_maintenance_for_test();
            let mut w = engine.session();
            sql(&mut w, "CREATE TABLE t(k INT PRIMARY KEY, v INT)");
            sql(
                &mut w,
                "INSERT INTO t SELECT *,1 FROM generate_series(1,8192) g",
            );
            let snapshot = engine.db.begin_read().unwrap();
            let view = View::Read(&snapshot, 0, None);
            let _access = view.column_access();
            view.schema("default.t").unwrap().id.unwrap()
        };
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "engine::column_txn_tests::part6_tests::column_drop_primary_survives_process_kill",
            ])
            .env(PATH_ENV, &path)
            .stdout(std::process::Stdio::null());
        kill_column_create_at_checkpoint(command, &path, false, after);
        let report = Engine::verify_storage(&path).unwrap();
        assert_eq!(
            report.format_version,
            crate::storage::STORAGE_FORMAT_VERSION
        );
        {
            let engine = Engine::open(&path).unwrap();
            engine.stop_column_maintenance_for_test();
            let snapshot = engine.db.begin_read().unwrap();
            let view = View::Read(&snapshot, 0, None);
            let _access = view.column_access();
            let schema = view.schema("default.t").unwrap();
            assert_eq!(schema.primary.is_empty(), after);
            assert_eq!(schema.id != Some(old), after);
            let old_blocks = column_catalog::catalog_snapshot(&snapshot, 0, old)
                .unwrap()
                .block_count;
            assert_eq!(old_blocks, u64::from(!after));
            assert_eq!(
                sql(&mut engine.session(), "SELECT COUNT(*) FROM t").rows,
                vec![vec![Cell::Int(8192)]]
            );
        }
        std::fs::remove_dir_all(path).unwrap();
    }
}

#[test]
fn column_drop_primary_with_row_overrides_uses_copy() {
    use crate::storage::COLUMN_OUTPUT_KEY_TRACE;
    let path = r17b_test_path("drop-primary-overrides");
    let engine = Engine::open(&path).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut w = engine.session();
    sql(&mut w, "CREATE TABLE t(k INT PRIMARY KEY, v INT)");
    sql(
        &mut w,
        "INSERT INTO t SELECT *,1 FROM generate_series(1,8192) g",
    );
    sql(&mut w, "DELETE FROM t WHERE k=2");
    sql(&mut w, "UPDATE t SET v=7 WHERE k=1");
    COLUMN_OUTPUT_KEY_TRACE.with(|trace| trace.set(0));
    sql(&mut w, "ALTER TABLE t DROP PRIMARY KEY");
    assert_eq!(COLUMN_OUTPUT_KEY_TRACE.with(|trace| trace.replace(0)), 8191);
    assert_eq!(
        sql(&mut w, "SELECT * FROM t WHERE k<4 ORDER BY k").rows,
        vec![
            vec![Cell::Int(1), Cell::Int(7)],
            vec![Cell::Int(3), Cell::Int(1)]
        ]
    );
    drop((w, engine));
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_insert_select_batches_durable_hidden_row_reservations() {
    let path = r17b_test_path("insert-select-batched-row-ids");
    let engine = Engine::open(&path).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut writer = engine.session();
    let mut reader = engine.session();
    sql(&mut writer, "CREATE TABLE src(a INT PRIMARY KEY)");
    sql(
        &mut writer,
        "INSERT INTO src SELECT result FROM generate_series(1,16385) g",
    );
    sql(&mut writer, "CREATE TABLE empty_src(a INT)");
    sql(&mut writer, "CREATE TABLE dst(a INT)");
    sql(&mut writer, "BEGIN");
    sql(&mut writer, "SAVEPOINT before_insert");
    let count = "SELECT COUNT(*) FROM dst";
    let copy = "INSERT INTO dst SELECT a FROM src";
    let series = "INSERT INTO dst SELECT result FROM generate_series(1,16385) g";
    WriteTransaction::take_column_row_reservations_for_test();
    assert_eq!(
        sql(&mut writer, "INSERT INTO dst SELECT a FROM empty_src").affected,
        0
    );
    assert_eq!(WriteTransaction::take_column_row_reservations_for_test(), 0);
    let reservations = [series, copy].map(|insert| {
        assert_eq!(sql(&mut writer, insert).affected, 16385);
        let reservations = WriteTransaction::take_column_row_reservations_for_test();
        assert_eq!(sql(&mut writer, count).rows, vec![vec![Cell::Int(16385)]]);
        assert_eq!(sql(&mut reader, count).rows, vec![vec![Cell::Int(0)]]);
        sql(&mut writer, "ROLLBACK TO SAVEPOINT before_insert");
        assert_eq!(sql(&mut writer, count).rows, vec![vec![Cell::Int(0)]]);
        reservations
    });
    assert_eq!(reservations, [1, 1], "series and table-copy reservations");
    sql(&mut writer, "RELEASE SAVEPOINT before_insert");
    sql(&mut writer, copy);
    sql(&mut writer, "COMMIT");
    assert_eq!(sql(&mut reader, count).rows, vec![vec![Cell::Int(16385)]]);
    drop((writer, reader, engine));
    Engine::verify_storage(&path).unwrap();
    let engine = Engine::open(&path).unwrap();
    let mut writer = engine.session();
    sql(&mut writer, "INSERT INTO dst VALUES (0)");
    assert_eq!(sql(&mut writer, count).rows, vec![vec![Cell::Int(16386)]]);
    drop((writer, engine));
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_insert_select_direct_copy_into_private_table() {
    use super::insert_select::MATERIALIZED_INSERT_ROWS;

    let path = r17b_test_path("insert-select-private-copy");
    {
        let engine = Engine::open(&path).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut writer = engine.session();
        let mut reader = engine.session();
        sql(&mut writer, "CREATE TABLE src(a INT PRIMARY KEY, b INT)");
        sql(
            &mut writer,
            "INSERT INTO src VALUES (1,NULL),(2,7),(3,7),(4,8)",
        );
        sql(&mut writer, "BEGIN");
        sql(&mut writer, "CREATE TABLE dst(x INT, y INT)");
        let check = "SELECT x,y FROM dst ORDER BY y";
        let copy = "INSERT INTO dst(y,x) SELECT s.* FROM src AS s";
        MATERIALIZED_INSERT_ROWS.with(|count| count.set(0));
        assert_eq!(sql(&mut writer, copy).affected, 4);
        assert_eq!(MATERIALIZED_INSERT_ROWS.with(|count| count.get()), 0);
        let rows = vec![
            vec![Cell::Null, Cell::Int(1)],
            vec![Cell::Int(7), Cell::Int(2)],
            vec![Cell::Int(7), Cell::Int(3)],
            vec![Cell::Int(8), Cell::Int(4)],
        ];
        assert_eq!(sql(&mut writer, check).rows, rows);
        assert_eq!(reader.execute(check, &[], false).unwrap_err().code, 1146);
        sql(&mut writer, "DROP TABLE dst");
        sql(&mut writer, "COMMIT");
        assert_eq!(reader.execute(check, &[], false).unwrap_err().code, 1146);
        assert_eq!(
            sql(&mut reader, "SELECT COUNT(*) FROM src").rows,
            vec![vec![Cell::Int(4)]]
        );
    }
    Engine::verify_storage(&path).unwrap();
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_insert_select_direct_copy_uses_bounded_statement_workspace() {
    use super::insert_select::MATERIALIZED_INSERT_ROWS;

    let path = r17b_test_path("insert-select-direct-copy");
    let engine = Engine::open(&path).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut writer = engine.session();
    let mut reader = engine.session();
    sql(&mut writer, "CREATE TABLE src(a INT PRIMARY KEY, b INT)");
    sql(
        &mut writer,
        "INSERT INTO src SELECT result,7 FROM generate_series(1,8192) g",
    );
    sql(&mut writer, "CREATE TABLE dst(x INT, y INT)");
    let copy = "INSERT INTO dst(x,y) SELECT s.b,s.a FROM src AS s";
    let data = "SELECT COUNT(*), MIN(x), MAX(y) FROM dst";
    let empty = vec![vec![Cell::Int(0), Cell::Null, Cell::Null]];
    let copied = vec![vec![Cell::Int(8192), Cell::Int(7), Cell::Int(8192)]];

    sql(&mut writer, "BEGIN");
    sql(&mut writer, "SAVEPOINT before_copy");
    MATERIALIZED_INSERT_ROWS.with(|count| count.set(0));
    crate::storage::COLUMN_OUTPUT_KEY_TRACE.with(|count| count.set(0));
    assert_eq!(sql(&mut writer, copy).affected, 8192);
    assert_eq!(MATERIALIZED_INSERT_ROWS.with(|count| count.get()), 0);
    assert_eq!(
        crate::storage::COLUMN_OUTPUT_KEY_TRACE.with(|count| count.get()),
        0
    );
    assert_eq!(sql(&mut writer, data).rows, copied);
    assert_eq!(sql(&mut reader, data).rows, empty);
    sql(&mut writer, "ROLLBACK TO SAVEPOINT before_copy");
    assert_eq!(sql(&mut writer, data).rows, empty);
    sql(&mut writer, "UPDATE src SET b=9 WHERE a=1");
    MATERIALIZED_INSERT_ROWS.with(|count| count.set(0));
    assert_eq!(sql(&mut writer, copy).affected, 8192);
    assert_eq!(MATERIALIZED_INSERT_ROWS.with(|count| count.get()), 8192);
    assert_eq!(
        sql(&mut writer, "SELECT x FROM dst WHERE y=1").rows,
        vec![vec![Cell::Int(9)]]
    );
    sql(&mut writer, "ROLLBACK");
    assert_eq!(sql(&mut reader, data).rows, empty);
    sql(&mut writer, "BEGIN");
    assert_eq!(sql(&mut writer, copy).affected, 8192);
    sql(&mut writer, "COMMIT");
    assert_eq!(sql(&mut reader, data).rows, copied);
    drop((writer, reader, engine));
    Engine::verify_storage(&path).unwrap();
    let engine = Engine::open(&path).unwrap();
    assert_eq!(sql(&mut engine.session(), data).rows, copied);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_insert_select_reuses_assigned_hidden_series_row() {
    use crate::write::SELECTED_HIDDEN_ROW_PREPARATIONS;

    let path = r17b_test_path("insert-select-assigned-series");
    let engine = Engine::open(&path).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut writer = engine.session();
    let mut reader = engine.session();
    sql(
        &mut writer,
        "CREATE TABLE dst(a INT NOT NULL, b BIGINT, c VARCHAR(2))",
    );
    sql(&mut writer, "BEGIN");
    sql(&mut writer, "SAVEPOINT before_insert");
    SELECTED_HIDDEN_ROW_PREPARATIONS.with(|count| count.set(0));
    let insert = "INSERT INTO dst(c,b,a) SELECT '甲乙',*,result FROM generate_series(8192,1,-1) g";
    assert_eq!(sql(&mut writer, insert).affected, 8192);
    let preparations = SELECTED_HIDDEN_ROW_PREPARATIONS.with(|count| count.replace(0));
    assert_eq!(
        sql(&mut writer, "SELECT a,b,c FROM dst WHERE a=8192").rows,
        vec![vec![
            Cell::Int(8192),
            Cell::Int(8192),
            Cell::Text("甲乙".into())
        ]]
    );
    let count = "SELECT COUNT(*) FROM dst";
    assert_eq!(sql(&mut reader, count).rows, vec![vec![Cell::Int(0)]]);
    let overflow = "INSERT INTO dst(c,b,a) SELECT '甲乙',*,result FROM generate_series(2147483647,2147483648) g";
    let error = writer.execute(overflow, &[], false).unwrap_err();
    assert_eq!(error.code, 1690);
    assert!(error.message.contains("2147483648"), "{error:?}");
    assert_eq!(sql(&mut writer, count).rows, vec![vec![Cell::Int(8192)]]);
    sql(&mut writer, "ROLLBACK TO SAVEPOINT before_insert");
    assert_eq!(sql(&mut writer, count).rows, vec![vec![Cell::Int(0)]]);
    sql(&mut writer, "RELEASE SAVEPOINT before_insert");
    sql(&mut writer, insert);
    sql(&mut writer, "COMMIT");
    assert_eq!(sql(&mut reader, count).rows, vec![vec![Cell::Int(8192)]]);
    drop((writer, reader, engine));
    Engine::verify_storage(&path).unwrap();
    let engine = Engine::open(&path).unwrap();
    assert_eq!(
        sql(&mut engine.session(), count).rows,
        vec![vec![Cell::Int(8192)]]
    );
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
    assert_eq!(
        preparations, 0,
        "proven series uses the borrowed assigned row"
    );
}

#[test]
fn column_sql_commit_dropped_private_append_under_merge_budget() {
    for corrupt in [false, true] {
        let path = r17b_test_path(&format!("commit-dropped-append-{corrupt}"));
        {
            let engine = Engine::open(&path).unwrap();
            engine.stop_column_maintenance_for_test();
            let mut writer = engine.session();
            let mut reader = engine.session();
            sql(&mut writer, "BEGIN");
            sql(&mut writer, "CREATE TABLE t(a INT)");
            sql(
                &mut writer,
                "INSERT INTO t SELECT * FROM generate_series(1,48) g",
            );
            sql(&mut writer, "DROP TABLE t");
            let Some(Transaction::Write(tx)) = writer.transaction.as_ref() else {
                panic!("missing SQL writer")
            };
            assert!(tx.sql_private_fragment_count_for_test() > 0);
            if corrupt {
                tx.corrupt_sql_private_for_test().unwrap();
            }
            let limit = WriteTransaction::set_sql_merge_bytes_for_test(256);
            let result = writer.execute("COMMIT", &[], false);
            WriteTransaction::set_sql_merge_bytes_for_test(limit);
            if corrupt {
                let error = result.unwrap_err();
                assert!(error.message.contains("checksum"), "{error:?}");
            } else {
                result.unwrap();
            }
            assert_eq!(
                reader
                    .execute("SELECT * FROM t", &[], false)
                    .unwrap_err()
                    .code,
                1146
            );
        }
        Engine::verify_storage(&path).unwrap();
        std::fs::remove_dir_all(path).unwrap();
    }
}

#[test]
fn column_sql_transaction_alter_primary_on_private_spilled_rows() {
    let path = r17b_test_path("alter-private-primary");
    {
        let engine = Engine::open(&path).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut writer = engine.session();
        let mut reader = engine.session();
        sql(&mut writer, "BEGIN");
        sql(&mut writer, "CREATE TABLE t(a INT, b DECIMAL)");
        let rows = "SELECT a,b FROM t ORDER BY a";
        let add = "ALTER TABLE t ADD PRIMARY KEY (b)";
        let drop = "ALTER TABLE t DROP PRIMARY KEY";
        sql(
            &mut writer,
            "INSERT INTO t VALUES (1,10),(2,20),(3,30),(4,40),(5,10)",
        );
        let before = sql(&mut writer, rows).rows;
        assert_eq!(writer.execute(add, &[], false).unwrap_err().code, 1062);
        assert_eq!(sql(&mut writer, rows).rows, before);
        sql(&mut writer, "UPDATE t SET b=50 WHERE a=5");
        let values = sql(&mut writer, rows).rows;
        sql(&mut writer, "SAVEPOINT before_primary");
        assert_eq!(writer.execute(add, &[], false).unwrap_err().code, 1235);
        sql(&mut writer, "RELEASE SAVEPOINT before_primary");
        sql(&mut writer, add);
        assert_eq!(sql(&mut writer, rows).rows, values);
        let duplicate = "INSERT INTO t VALUES (6,10)";
        assert_eq!(
            writer.execute(duplicate, &[], false).unwrap_err().code,
            1062
        );
        assert_eq!(reader.execute(rows, &[], false).unwrap_err().code, 1146);
        sql(&mut writer, drop);
        sql(&mut writer, duplicate);
        let released = sql(&mut writer, rows).rows;
        assert_eq!(released.len(), 6);
        sql(&mut writer, "COMMIT");
        assert_eq!(sql(&mut reader, rows).rows, released);
    }
    Engine::verify_storage(&path).unwrap();
    let engine = Engine::open(&path).unwrap();
    assert_eq!(
        sql(&mut engine.session(), "SELECT COUNT(*) FROM t WHERE b=10").rows,
        vec![vec![Cell::Int(2)]]
    );
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn service_repeatable_read_keeps_hot_cold_and_index_views_until_last_reader_ends() {
    use crate::storage::{column_catalog, column_layout};

    let path = r17b_test_path("service-rr-cold");
    let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, true).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut writer = engine.session();
    sql(
        &mut writer,
        "CREATE TABLE rr(id INT PRIMARY KEY, v INT, KEY iv(v))",
    );
    sql(&mut writer, "INSERT INTO rr VALUES (1,10),(2,20)");
    let (table_id, primary, object_root) = {
        let snapshot = engine.db.begin_read().unwrap();
        let view = View::Read(&snapshot, 0, None);
        let _access = view.column_access();
        let schema = view.schema("default.rr").unwrap();
        (
            schema.id.unwrap(),
            schema.primary,
            snapshot.column_object_root().unwrap().to_owned(),
        )
    };
    let limits = || column_layout::SealBudget {
        max_rows: 16,
        max_bytes: 65536,
        max_blocks: 10,
    };
    let committed = |stage, result| {
        use crate::storage::column_mvcc::CommitOutcome;
        match result {
            Some(CommitOutcome::Committed(_)) => (),
            Some(CommitOutcome::Rejected(error) | CommitOutcome::Unknown(error)) => {
                panic!("{stage}: {error}")
            }
            None => panic!("{stage}: no candidate"),
        }
    };
    let seal = || {
        let result = column_layout::try_auto_seal_table(
            &engine.db,
            0,
            table_id,
            &primary,
            1,
            65536,
            limits(),
        )
        .unwrap();
        committed("seal", result);
    };
    seal();
    let old = r17b_mobj_files(&object_root);
    assert_eq!(old.len(), 1);
    sql(&mut writer, "INSERT INTO rr VALUES(3,30)");

    let mut readers = [engine.session(), engine.session(), engine.session()];
    for reader in &mut readers {
        sql(reader, "BEGIN");
    }
    sql(&mut writer, "UPDATE rr SET v=11 WHERE id=1");
    sql(&mut writer, "DELETE FROM rr WHERE id=2");
    sql(&mut writer, "INSERT INTO rr VALUES(4,40)");
    seal();
    let compacted = column_layout::try_compact_table(&engine.db, 0, table_id, 2, limits()).unwrap();
    committed("compact", compacted);
    assert_eq!(
        column_catalog::reclaim_unreachable_objects(&engine.db)
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::WouldBlock
    );
    assert!(old[0].exists());
    for reader in &mut readers {
        assert_eq!(
            sql(reader, "SELECT v FROM rr WHERE id=1").rows,
            vec![vec![Cell::Int(10)]]
        );
        for query in [
            "SELECT id,v FROM rr WHERE v BETWEEN 10 AND 30 ORDER BY id",
            "SELECT id,v FROM rr WHERE v+0 BETWEEN 10 AND 30 ORDER BY id",
        ] {
            assert_eq!(
                sql(reader, query).rows,
                vec![
                    vec![Cell::Int(1), Cell::Int(10)],
                    vec![Cell::Int(2), Cell::Int(20)],
                    vec![Cell::Int(3), Cell::Int(30)],
                ]
            );
        }
    }
    let [mut commit, mut rollback, disconnect] = readers;
    sql(&mut commit, "COMMIT");
    sql(&mut rollback, "ROLLBACK");
    assert_eq!(
        column_catalog::reclaim_unreachable_objects(&engine.db)
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::WouldBlock
    );
    assert!(old[0].exists());
    drop(disconnect);
    column_catalog::reclaim_unreachable_objects(&engine.db).unwrap();
    assert!(!old[0].exists());
    assert_eq!(
        sql(&mut commit, "SELECT v FROM rr ORDER BY id").rows,
        vec![
            vec![Cell::Int(11)],
            vec![Cell::Int(30)],
            vec![Cell::Int(40)]
        ]
    );
    drop((writer, commit, rollback, engine));
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn repeatable_read_replay_checks_each_unique_index_projection() {
    let path = r17b_test_path("rr-replay-unique-projection");
    let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut writer = engine.session();
    let mut other = engine.session();
    sql(
        &mut writer,
        concat!(
            "CREATE TABLE rr(id INT PRIMARY KEY, label VARCHAR(12), payload VARBINARY(16), ",
            "category INT, n INT, UNIQUE KEY by_prefix(label(3), category), UNIQUE KEY by_n(n))",
        ),
    );
    let cases = [
        (
            "INSERT INTO rr VALUES (1,'abc-one',UNHEX('0102'),7,11)",
            "INSERT INTO rr VALUES (2,'abc-two',UNHEX('0304'),7,12)",
            "Duplicate entry '(abc,7)' for key '(label,category)'",
        ),
        (
            "INSERT INTO rr VALUES (1,'xyz-one',UNHEX('0102'),NULL,21)",
            "INSERT INTO rr VALUES (3,'xyz-two',UNHEX('0304'),NULL,21)",
            "Duplicate entry '21' for key 'n'",
        ),
    ];
    for (insert, concurrent, message) in cases {
        sql(&mut writer, "BEGIN");
        sql(&mut writer, insert);
        sql(&mut other, concurrent);
        let error = writer.execute("COMMIT", &[], false).unwrap_err();
        assert_eq!((error.code, error.state), (1062, "HY000"));
        assert_eq!(error.message, message);
        assert_eq!(
            sql(&mut other, "SELECT COUNT(*) FROM rr WHERE id=1").rows,
            [[Cell::Int(0)]]
        );
    }
    sql(&mut writer, "BEGIN");
    sql(
        &mut writer,
        "INSERT INTO rr VALUES (1,'xyz-one',UNHEX('0102'),NULL,22)",
    );
    sql(&mut writer, "COMMIT");
    assert_eq!(
        sql(&mut other, "SELECT HEX(payload) FROM rr WHERE id=1").rows,
        [[Cell::Text("0102".into())]]
    );
    drop((writer, other, engine));
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn repeatable_read_replay_unique_projection_budget_fallback() {
    use crate::rocks::sql_writes::{BudgetKind, InstanceBudget, LIMIT, TxnBudget};
    use crate::storage::ROW_DECODE_TRACE;
    use BudgetKind::{Locks, Workspace};

    const SHARED_LIMIT: usize = 2 * LIMIT;
    const FIELDS: usize = 3;
    for (case, all_fields) in [("transaction", false), ("instance", false), ("all", true)] {
        let path = r17b_test_path(&format!("rr-replay-budget-{case}"));
        let mut engine =
            Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
        engine.stop_column_maintenance_for_test();
        let instance = Arc::new(InstanceBudget::with_limit(SHARED_LIMIT));
        let inner = Arc::get_mut(&mut engine).unwrap();
        inner.instance_budget = instance.clone();
        inner.logical_locks = Arc::new(row_locks::Owner::new(instance.clone()));
        let other_budget = TxnBudget::new(instance.clone(), SHARED_LIMIT);
        let mut writer = engine.session();
        let mut other = engine.session();
        let extra_index = if all_fields {
            ", UNIQUE KEY all_fields(id,u,p)"
        } else {
            ""
        };
        sql(
            &mut other,
            &format!(
                "CREATE TABLE rr(id INT PRIMARY KEY,u INT,p VARCHAR(16),UNIQUE KEY by_u(u){extra_index})"
            ),
        );

        for conflict in [false, true] {
            sql(&mut other, "DELETE FROM rr");
            sql(&mut writer, "BEGIN");
            sql(
                &mut writer,
                "INSERT INTO rr VALUES(1,10,'first'),(2,20,'second')",
            );
            let Some(Transaction::Staged(staged)) = &writer.transaction else {
                panic!("expected staged writes");
            };
            let budget = staged.writes.budget();
            let staged_bytes = budget.used_kind(Workspace);
            assert_eq!(instance.used(Workspace), staged_bytes);

            // Measure the original reservation on this exact write set and abort
            // the private native transaction before exercising SQL COMMIT.
            let native = engine.db.begin_write().unwrap();
            budget.reset_workspace_peak();
            ROW_DECODE_TRACE.with(|trace| trace.set(0));
            staged.replay_into(&native, &writer.cancel).unwrap();
            let replay_bytes = budget.used_kind(Workspace) - staged_bytes;
            assert!(replay_bytes > 0);
            assert_eq!(
                budget.workspace_peak(),
                staged_bytes + replay_bytes + FIELDS
            );
            assert_eq!(
                ROW_DECODE_TRACE.with(|trace| trace.get()),
                if all_fields { 0 } else { 2 }
            );
            native.abort().unwrap();
            assert_eq!(budget.used_kind(Workspace), staged_bytes);
            assert_eq!(instance.used(Workspace), staged_bytes);

            if conflict {
                sql(&mut other, "INSERT INTO rr VALUES(3,20,'winner')");
            }
            let exact = staged_bytes + replay_bytes;
            let blocker = match case {
                "transaction" => Some(budget.reserve(Workspace, LIMIT - exact).unwrap()),
                "instance" => Some(
                    other_budget
                        .reserve(Workspace, SHARED_LIMIT - exact)
                        .unwrap(),
                ),
                _ => None,
            };
            let live = budget.used_kind(Workspace);
            let shared_live = instance.used(Workspace);
            if blocker.is_some() {
                let base = budget.reserve(Workspace, replay_bytes).unwrap();
                assert!(budget.reserve(Workspace, 1).is_err());
                drop(base);
                assert_eq!(budget.used_kind(Workspace), live);
                assert_eq!(instance.used(Workspace), shared_live);

                budget.reset_workspace_peak();
                let native = engine.db.begin_write().unwrap();
                let error = staged
                    .replay_into(&native, &AtomicBool::new(true))
                    .unwrap_err();
                assert_eq!((error.code, error.state), (1317, "70100"));
                assert_eq!(budget.workspace_peak(), live + replay_bytes);
                native.abort().unwrap();
                assert_eq!(budget.used_kind(Workspace), live);
                assert_eq!(instance.used(Workspace), shared_live);
            }

            budget.reset_workspace_peak();
            ROW_DECODE_TRACE.with(|trace| trace.set(0));
            let result = writer.execute("COMMIT", &[], false);
            let projected = ROW_DECODE_TRACE.with(|trace| trace.get());
            let peak = budget.workspace_peak();
            assert_eq!(projected, 0, "{case} conflict={conflict}");
            assert_eq!(
                peak,
                live + replay_bytes + if all_fields { FIELDS } else { 0 }
            );
            eprintln!(
                "case={case} conflict={conflict} staged={staged_bytes} base={replay_bytes} workspace_peak={peak} projected_rows={projected}"
            );
            assert!(writer.transaction.is_none());
            assert_eq!(budget.used_kind(Workspace), live - staged_bytes);
            assert_eq!(instance.used(Workspace), shared_live - staged_bytes);
            assert_eq!(budget.used_kind(Locks), 0);
            assert_eq!(instance.used(Locks), 0);
            drop(blocker);
            assert_eq!(budget.used_kind(Workspace), 0);
            assert_eq!(instance.used(Workspace), 0);
            if conflict {
                let error = result.unwrap_err();
                assert_eq!((error.code, error.state), (1062, "HY000"));
                assert_eq!(error.message, "Duplicate entry '20' for key 'u'");
                assert_eq!(
                    sql(&mut other, "SELECT id,u,p FROM rr ORDER BY id").rows,
                    [[Cell::Int(3), Cell::Int(20), Cell::Text("winner".into())]]
                );
                sql(&mut writer, "INSERT INTO rr VALUES(4,10,'reused')");
                assert_eq!(
                    sql(&mut other, "SELECT id FROM rr WHERE u=10").rows,
                    [[Cell::Int(4)]]
                );
            } else {
                result.unwrap();
                assert_eq!(
                    sql(&mut other, "SELECT id,u,p FROM rr ORDER BY id").rows,
                    [
                        [Cell::Int(1), Cell::Int(10), Cell::Text("first".into())],
                        [Cell::Int(2), Cell::Int(20), Cell::Text("second".into())],
                    ]
                );
            }
        }
        drop((writer, other, engine));
        std::fs::remove_dir_all(path).unwrap();
    }
}

#[test]
fn service_repeatable_read_commit_rejection_and_unknown_have_distinct_outcomes() {
    let path = r17b_test_path("service-rr-commit-errors");
    let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
    let mut writer = engine.session();
    let mut reader = engine.session();
    sql(&mut writer, "CREATE TABLE rr(id INT PRIMARY KEY, v INT)");
    sql(&mut writer, "INSERT INTO rr VALUES(1,10)");
    sql(&mut writer, "BEGIN");
    sql(&mut writer, "UPDATE rr SET v=11 WHERE id=1");
    sql(&mut reader, "UPDATE rr SET v=12 WHERE id=1");
    let conflict = writer.execute("COMMIT", &[], false).unwrap_err();
    assert_eq!((conflict.code, conflict.state), (20619, "HY000"));
    assert!(!conflict.fatal);
    assert!(!engine.stopped.load(Ordering::Acquire));
    assert_eq!(
        sql(&mut reader, "SELECT v FROM rr").rows,
        vec![vec![Cell::Int(12)]]
    );

    sql(&mut writer, "BEGIN");
    sql(&mut writer, "UPDATE rr SET v=13 WHERE id=1");
    crate::rocks::FAIL_SQL_AFTER_NATIVE_COMMIT.with(|armed| armed.set(true));
    assert!(writer.execute("COMMIT", &[], false).unwrap_err().fatal);
    assert!(engine.stopped.load(Ordering::Acquire));
    assert!(
        reader
            .execute("SELECT v FROM rr", &[], false)
            .unwrap_err()
            .fatal
    );
    drop((writer, reader, engine));
    let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
    assert_eq!(
        sql(&mut engine.session(), "SELECT v FROM rr").rows,
        vec![vec![Cell::Int(13)]]
    );
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}
