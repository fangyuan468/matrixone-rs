use super::execute::{execute, execute_staged};
use crate::context::EvalContext;
use crate::sql::Command;
use crate::storage::CATALOG;
use crate::storage::FORMAT;
use crate::storage::View;
use crate::types::*;
use std::sync::atomic::AtomicBool;

use crate::kv::ReadableDatabase;
use std::sync::Arc;

fn staged_dml(column: bool) {
    let dir = std::env::temp_dir().join(format!(
        "mors-staged-{}-{:?}-{column}",
        std::process::id(),
        std::thread::current().id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let db = crate::kv::Database::builder()
        .create(dir.join(crate::storage::DATABASE_FILE))
        .unwrap();
    let cancel = AtomicBool::new(false);
    let like = crate::like::Patterns::default();
    let regexp = crate::regexp::Patterns::default();
    let zone = crate::time_zone::TimeZone::utc();
    let context = EvalContext {
        database: "default",
        current_role: "moadmin",
        tenant: 0,
        last_insert_id: 0,
        published_read_sequence: None,
        autocommit: false,
        transaction_isolation: "READ-COMMITTED",
        global_transaction_isolation: "READ-COMMITTED",
        transaction_read_only: false,
        sql_mode: "",
        character_set_results: "utf8mb4",
        auto_increment_offset: 1,
        max_allowed_packet: crate::types::MAX_SQL_REQUEST as u64,
        wait_timeout: crate::variables::DEFAULT_IDLE_TIMEOUT,
        interactive_timeout: crate::variables::DEFAULT_IDLE_TIMEOUT,
        lock_wait_timeout: 50,
        privilege_cache_enabled: false,
        privilege_cache_global: false,
        remap_hint: false,
        protected_databases: "",
        protected_databases_global: "",
        query_results: None,
        view_security_invoker: false,
        time_zone: &zone,
        block_encryption_mode: "aes-128-ecb",
        fulltext_relevancy_algorithm: "",
        fulltext_bloom_filter_pushdown: false,
        ivf_probe_limit: 1,
        ivf_preload_entries: false,
        fulltext: None,
        fulltext_filter: false,
        user_variables: None,
        statement_time: std::time::SystemTime::now(),
        password_policy: Default::default(),
        division_by_zero_is_error: false,
        cancel: &cancel,
        like_patterns: &like,
        regexp_patterns: &regexp,
        subqueries: None,
        candidate_primary_in: None,
        outer: None,
        scope_columns: None,

        evaluation_cache: None,
        validate_in_range_constants: crate::expr::validate_in_range_constants,
        spill_budget: None,
        bound_slots_only: false,
        join_reorder_forbidden: false,
        binding_only: false,
        group_bindings: None,
        lock_trace: None,
    };
    let creator = crate::views::Creator {
        role: None,
        user: None,
        definer: None,
    };
    let sequences = crate::sequences::Sequences::memory();
    {
        let tx = db.begin_write().unwrap();
        tx.open_table(FORMAT)
            .unwrap()
            .insert("version", crate::storage::STORAGE_FORMAT_VERSION)
            .unwrap();
        tx.open_table(CATALOG).unwrap();
        crate::object_ids::create_database(&tx, "default").unwrap();
        crate::indexes::initialize(&tx).unwrap();
        tx.commit().unwrap();
    }
    for sql in [
        "CREATE TABLE t(id BIGINT PRIMARY KEY, u BIGINT, v BIGINT, UNIQUE KEY uk(u), KEY ix(v))",
        "INSERT INTO t VALUES(1,10,100),(2,20,200)",
    ] {
        let native = db.begin_write().unwrap();
        let view = View::Write(&native, 0, None);
        let access = view.column_access();
        execute(
            (crate::sql::compile(sql, &[], false).unwrap(), None),
            (&native, &view),
            context,
            &cancel,
            &sequences,
            &creator,
        )
        .unwrap_or_else(|error| panic!("{sql}: {error:?}"));
        drop(access);
        if column && sql.starts_with("INSERT") {
            let id = *crate::object_ids::reserve_column_ids_in(
                &native,
                crate::object_ids::ColumnIdKind::Transaction,
                1,
            )
            .unwrap()
            .start();
            let outcome = crate::storage::column_mvcc::Publisher::publish_in(
                native,
                id,
                None,
                None,
                |tx, seq| {
                    tx.for_each_column_row(|tenant, table, index, row| {
                        crate::storage::column_layout::commit_row(
                            tx,
                            tenant,
                            table,
                            Some(index),
                            seq,
                            row,
                        )
                    })
                },
            );
            assert!(matches!(
                outcome,
                crate::storage::column_mvcc::CommitOutcome::Committed(_)
            ));
        } else {
            native.commit().unwrap();
        }
    }
    if column {
        use crate::object_ids::{ColumnIdKind, reserve_column_ids};
        use crate::storage::{column_format, column_layout, column_mvcc};
        let snapshot = db.begin_read().unwrap();
        let view = View::Read(&snapshot, 0, None);
        let access = view.column_access();
        let schema = view.schema("default.t").unwrap();
        let read = column_mvcc::ReadView::borrow_snapshot(&snapshot).unwrap();
        let key = column_format::sort_key_field(&schema.fields[0].kind, &Cell::Int(1)).unwrap();
        let identity = column_layout::lookup(
            &read,
            0,
            schema.id.unwrap(),
            schema.primary_id.unwrap(),
            &key,
            100,
            65536,
        )
        .unwrap()
        .unwrap();
        let reserve = |kind| *reserve_column_ids(&db, kind, 1).unwrap().start();
        let candidate = column_layout::prepare_seal(
            &read,
            0,
            schema.id.unwrap(),
            reserve(ColumnIdKind::Block),
            &schema.primary,
            &[identity],
            column_layout::SealBudget {
                max_rows: 100,
                max_bytes: 65536,
                max_blocks: 10,
            },
        )
        .unwrap();
        let transaction = reserve(ColumnIdKind::Transaction);
        let generation = reserve(ColumnIdKind::Generation);
        assert!(matches!(
            column_layout::publish_seal(
                db.begin_write().unwrap(),
                transaction,
                generation,
                candidate
            ),
            column_mvcc::CommitOutcome::Committed(_)
        ));
        drop(read);
        drop(access);
        drop(snapshot);
    }
    let writes = Arc::new(crate::rocks::sql_writes::SqlWrites::default());
    {
        let wtx = db.begin_write().unwrap();
        crate::views::initialize(&wtx).unwrap();
        wtx.commit().unwrap();
    }
    let tx = db.begin_read().unwrap().with_sql_writes(writes.clone());
    let view = View::Read(&tx, 0, None);
    let _access = view.column_access();
    let exec = |sql: &str| {
        execute_staged(
            (crate::sql::compile(sql, &[], false).unwrap(), None),
            &tx,
            &view,
            context,
            &cancel,
            &sequences,
            &creator,
        )
    };
    let scan = || {
        let mut rows = Vec::new();
        view.for_each_row("default.t", &cancel, None, None, &mut |(_, row)| {
            rows.push(row);
            Ok(true)
        })
        .unwrap();
        rows.sort_by_key(|row| {
            if let Cell::Int(n) = row[0] {
                n
            } else {
                panic!("unexpected key")
            }
        });
        rows
    };
    exec("INSERT INTO t VALUES(3,30,300)").unwrap();
    exec("UPDATE t SET u=11, v=101 WHERE id=1").unwrap();
    let point = writes.checkpoint();
    exec("DELETE FROM t WHERE id=2").unwrap();
    assert_eq!(
        scan(),
        vec![
            vec![Cell::Int(1), Cell::Int(11), Cell::Int(101)],
            vec![Cell::Int(3), Cell::Int(30), Cell::Int(300)]
        ]
    );
    let Command::Select(range, _, _) = crate::sql::compile(
        "SELECT id, u, v FROM t WHERE id >= 1 AND id < 3",
        &[],
        false,
    )
    .unwrap() else {
        unreachable!()
    };
    let range_reply = crate::execute::route::Route::new()
        .select(
            crate::sql::SelectInput::plain(&range),
            &view,
            crate::execute::SystemTableAccess::new(&sequences, |_, _, _, _| Ok(None)),
            context,
            &cancel,
            None,
        )
        .unwrap();
    assert_eq!(
        range_reply.rows,
        vec![vec![Cell::Int(1), Cell::Int(11), Cell::Int(101)]]
    );
    let schema = view.schema("default.t").unwrap();
    let uk = schema.indexes.iter().find(|index| index.unique).unwrap();
    let ix = schema.indexes.iter().find(|index| !index.unique).unwrap();
    assert_eq!(
        crate::storage::lookup(&view, "default.t", &schema, uk, &[Cell::Int(11)], &cancel)
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        crate::storage::lookup(&view, "default.t", &schema, ix, &[Cell::Int(101)], &cancel)
            .unwrap()
            .len(),
        1
    );
    for index in [uk, ix] {
        let value = if index.unique { 11 } else { 101 };
        let keys = crate::storage::lookup(
            &view,
            "default.t",
            &schema,
            index,
            &[Cell::Int(value)],
            &cancel,
        )
        .unwrap();
        let mut indexed_rows = Vec::new();
        view.for_each_row_by_key("default.t", keys, &cancel, &mut |(_, row)| {
            indexed_rows.push(row);
            Ok(true)
        })
        .unwrap();
        assert_eq!(
            indexed_rows,
            vec![vec![Cell::Int(1), Cell::Int(11), Cell::Int(101)]]
        );
    }
    assert_eq!(
        exec("INSERT INTO t VALUES(4,11,400)").unwrap_err().code,
        1062
    );
    assert_eq!(
        exec("INSERT INTO t VALUES(4,40,400),(5,11,500)")
            .unwrap_err()
            .code,
        1062
    );
    assert_eq!(scan().len(), 2);
    writes.rollback_to(point);
    assert_eq!(scan().len(), 3);
    assert_eq!(
        crate::storage::lookup(&view, "default.t", &schema, uk, &[Cell::Int(20)], &cancel)
            .unwrap()
            .len(),
        1
    );
    let replace_point = writes.checkpoint();
    let mut replace = crate::sql::compile("INSERT INTO t VALUES(4,20,400)", &[], false).unwrap();
    let Command::Insert(insert, _) = &mut replace else {
        unreachable!()
    };
    insert.replace_into = true;
    assert_eq!(
        execute_staged(
            (replace, None),
            &tx,
            &view,
            context,
            &cancel,
            &sequences,
            &creator
        )
        .unwrap()
        .affected,
        2
    );
    assert_eq!(
        scan().iter().map(|row| row[0].clone()).collect::<Vec<_>>(),
        vec![Cell::Int(1), Cell::Int(3), Cell::Int(4)]
    );
    writes.rollback_to(replace_point);
    if column {
        exec("DELETE FROM t WHERE id=1").unwrap();
        exec("INSERT INTO t VALUES(1,12,102)").unwrap();
        exec("UPDATE t SET id=4 WHERE id=1").unwrap();
        assert_eq!(
            scan().iter().map(|r| r[0].clone()).collect::<Vec<_>>(),
            vec![Cell::Int(2), Cell::Int(3), Cell::Int(4)]
        );
        let mut rows = Vec::new();
        view.for_each_row("default.t", &cancel, Some(4), None, &mut |(_, row)| {
            rows.push(row);
            Ok(true)
        })
        .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(
            crate::storage::lookup(&view, "default.t", &schema, uk, &[Cell::Int(12)], &cancel)
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            crate::storage::lookup(&view, "default.t", &schema, ix, &[Cell::Int(102)], &cancel)
                .unwrap()
                .len(),
            1
        );
        assert!(
            crate::storage::lookup(&view, "default.t", &schema, uk, &[Cell::Int(11)], &cancel)
                .unwrap()
                .is_empty()
        );
    }
    drop(_access);
    drop(tx);
    drop(writes);
    drop(db);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn staged_column_dml_reads_own_writes() {
    staged_dml(true);
}
