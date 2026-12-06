#[test]
fn w4_p1b1_cold_json_with_live_predicate_budget() {
    use crate::{
        batch::lease::Budget,
        engine::Engine,
        storage::{
            View,
            column_layout::{SealBudget, try_auto_seal_table},
            column_mvcc,
        },
    };
    let path = std::env::temp_dir().join(format!("mors-w4-p1b1-json-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&path);
    let engine = Engine::open_column_candidate(&path).unwrap();
    let mut session = engine.session();
    session
        .execute(
            "CREATE TABLE docs(id INT PRIMARY KEY, payload JSON)",
            &[],
            false,
        )
        .unwrap();
    let json = format!("[{}0]", "0,".repeat(20_000));
    session
        .execute(
            &format!("INSERT INTO docs VALUES (1, '{json}')"),
            &[],
            false,
        )
        .unwrap();
    let expected = session
        .execute("SELECT payload FROM docs WHERE id = 1", &[], false)
        .unwrap()
        .rows[0][0]
        .clone();
    let db = engine.test_db();
    let snapshot = db.begin_read().unwrap();
    let view = View::Read(&snapshot, 0, None);
    let access = view.column_access();
    let schema = view.schema("default.docs").unwrap();
    drop(access);
    drop(snapshot);
    assert!(matches!(
        try_auto_seal_table(
            db,
            0,
            schema.id.unwrap(),
            &schema.primary,
            1,
            16 * 1024 * 1024,
            SealBudget {
                max_rows: 1,
                max_bytes: 16 * 1024 * 1024,
                max_blocks: 1
            }
        )
        .unwrap(),
        Some(column_mvcc::CommitOutcome::Committed(_))
    ));
    let snapshot = db.begin_read().unwrap();
    let view = View::Read(&snapshot, 0, None);
    let budget = Budget::new(64 * 1024 * 1024);
    let cancel = AtomicBool::new(false);
    view.with_scan(
        "default.docs",
        &ScanSpec::default(),
        &budget,
        &cancel,
        |source| {
            source.for_each_morsel(&cancel, |morsel| {
                assert!(!morsel.is_hot());
                let predicate =
                    source.decode(morsel, &ColumnMask::new(vec![true, false])?, None, &cancel)?;
                let pressure = budget.reserve(budget.remaining() - 128)?;
                let used = budget.used();
                let err = source
                    .decode(morsel, &ColumnMask::new(vec![false, true])?, None, &cancel)
                    .err()
                    .unwrap();
                assert_eq!(err.code, 1037);
                assert_eq!(budget.used(), used);
                drop(pressure);
                let result =
                    source.decode(morsel, &ColumnMask::new(vec![false, true])?, None, &cancel)?;
                assert!(
                    result
                        .chunk()
                        .value(crate::batch::SlotId(1), 0)?
                        .into_cell()
                        == expected
                );
                assert!(result.read_bytes().decoded >= json.len() as u64);
                drop(predicate);
                Ok(false)
            })
        },
    )
    .unwrap();
    assert_eq!(budget.used(), 0);
    drop((snapshot, session, engine));
    let _ = std::fs::remove_dir_all(path);
}
#[test]
fn w4_p1b1_catalog_budget_and_subscription_identity() {
    use crate::{batch::lease::Budget, engine::Engine, kv::ReadableTable, storage::View};
    let path = std::env::temp_dir().join(format!("mors-w4-p1b1-schema-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&path);
    let engine = Engine::open_column_candidate(&path).unwrap();
    let mut system = engine.session();
    for name in ["publisher", "subscriber"] {
        system
            .execute(
                &format!("CREATE ACCOUNT {name} ADMIN_NAME admin IDENTIFIED BY 'synthetic'"),
                &[],
                false,
            )
            .unwrap();
    }
    let publisher_id = engine
        .internal_account_admin("publisher", "admin")
        .unwrap()
        .unwrap()
        .tenant;
    let subscriber_id = engine
        .internal_account_admin("subscriber", "admin")
        .unwrap()
        .unwrap()
        .tenant;
    let mut publisher = engine.session_for_tenant(publisher_id).unwrap();
    let mut subscriber = engine.session_for_tenant(subscriber_id).unwrap();
    for sql in [
        "CREATE DATABASE source",
        "CREATE TABLE source.items(id INT PRIMARY KEY, v VARCHAR(64) DEFAULT 'synthetic')",
        "INSERT INTO source.items VALUES (1, 'a')",
        "CREATE PUBLICATION shared_items DATABASE source ACCOUNT subscriber",
    ] {
        publisher.execute(sql, &[], false).unwrap();
    }
    subscriber
        .execute(
            "CREATE DATABASE shared FROM publisher PUBLICATION shared_items",
            &[],
            false,
        )
        .unwrap();
    let snapshot = engine.test_db().begin_read().unwrap();
    let view = View::Read(&snapshot, subscriber_id, None);
    let cancel = AtomicBool::new(false);
    let tiny = Budget::new(1);
    let err = view
        .with_scan("shared.items", &ScanSpec::default(), &tiny, &cancel, |_| {
            panic!("schema must be reserved before decoding")
        })
        .unwrap_err();
    assert_eq!(err.code, 1037);
    assert_eq!(tiny.used(), 0);
    let budget = Budget::new(8 * 1024 * 1024);
    assert_eq!(
        view.with_scan(
            "missing.items",
            &ScanSpec::default(),
            &budget,
            &cancel,
            |_| Ok(())
        )
        .unwrap_err()
        .code,
        1049
    );
    assert_eq!(
        view.with_scan(
            "mo_catalog.mo_account",
            &ScanSpec::default(),
            &budget,
            &cancel,
            |_| Ok(())
        )
        .unwrap_err()
        .code,
        1064
    );
    assert_eq!(
        view.with_scan(
            "mo_catalog.mo_pitr",
            &ScanSpec::default(),
            &budget,
            &cancel,
            |_| Ok(())
        )
        .unwrap_err()
        .code,
        1146
    );
    View::Read(&snapshot, publisher_id, None)
        .with_scan(
            "source.items",
            &ScanSpec::default(),
            &budget,
            &cancel,
            |_| Ok(()),
        )
        .unwrap();
    assert_eq!(budget.used(), 0);
    let mut table_id = 0;
    view.with_scan(
        "shared.items",
        &ScanSpec::default(),
        &budget,
        &cancel,
        |source| {
            assert!(budget.used() > 0);
            assert_eq!(source.tenant, publisher_id);
            table_id = source.table;
            let mut count = 0;
            source.for_each_morsel(&cancel, |morsel| {
                let chunk =
                    source.decode(morsel, &ColumnMask::new(vec![true, true])?, None, &cancel)?;
                count += chunk.chunk().selected().len();
                Ok(true)
            })?;
            assert_eq!(count, 1);
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(budget.used(), 0);
    drop(snapshot);

    // The subscription fits, but a large publication does not. A malformed
    // publication distinguishes reservation failure from JSON decoding.
    let db = engine.test_db();
    let publication_key = crate::publication_storage::publication_key(publisher_id, "shared_items");
    let subscription_key = crate::publication_storage::subscription_key(subscriber_id, "shared");
    let snap = db.begin_read().unwrap();
    let publication = crate::publication_storage::read_publication(
        &snap
            .open_table(crate::publication_storage::PUBLICATIONS)
            .unwrap(),
        publisher_id,
        "shared_items",
    )
    .unwrap()
    .unwrap();
    let sub_len = snap
        .open_table(crate::publication_storage::SUBSCRIPTIONS)
        .unwrap()
        .get(subscription_key.as_str())
        .unwrap()
        .unwrap()
        .value()
        .len();
    drop(snap);
    let mut large = publication.clone();
    large.comment = "x".repeat(32 * 1024);
    let large_bytes = serde_json::to_vec(&large).unwrap();
    let tight = Budget::new(sub_len * 128 + 4096 + 1024);
    let malformed = vec![b'!'; 32 * 1024];
    for bytes in [&large_bytes, &malformed] {
        let tx = db.begin_write().unwrap();
        tx.open_table(crate::publication_storage::PUBLICATIONS)
            .unwrap()
            .insert(publication_key.as_str(), bytes.as_slice())
            .unwrap();
        tx.commit().unwrap();
        let snap = db.begin_read().unwrap();
        let view = View::Read(&snap, subscriber_id, None);
        assert_eq!(
            view.with_scan(
                "shared.items",
                &ScanSpec::default(),
                &tight,
                &cancel,
                |_| Ok(())
            )
            .unwrap_err()
            .code,
            1037
        );
        assert_eq!(tight.used(), 0);
        let result = view.with_scan(
            "shared.items",
            &ScanSpec::default(),
            &budget,
            &cancel,
            |_| {
                assert!(budget.used() >= (sub_len + large_bytes.len()) * 128 + 8192);
                Ok(())
            },
        );
        if bytes == &large_bytes {
            result.unwrap();
            let error = view
                .with_scan(
                    "shared.items",
                    &ScanSpec::default(),
                    &budget,
                    &cancel,
                    |_| Err(crate::types::Error::resource("synthetic early exit")),
                )
                .unwrap_err();
            assert_eq!(error.code, 1037);
        } else {
            assert_ne!(result.unwrap_err().code, 1037);
        }
        assert_eq!(budget.used(), 0);
    }
    let tx = db.begin_write().unwrap();
    tx.open_table(crate::publication_storage::PUBLICATIONS)
        .unwrap()
        .insert(
            publication_key.as_str(),
            serde_json::to_vec(&publication).unwrap().as_slice(),
        )
        .unwrap();
    tx.commit().unwrap();
    let marker = crate::storage::column_catalog::layout_key(publisher_id, table_id);
    for value in [None, Some(&[2u8][..]), Some(&[2u8, 3][..])] {
        let tx = engine.test_db().begin_write().unwrap();
        if let Some(value) = value {
            tx.column_put(&marker, value).unwrap();
        } else {
            tx.column_delete(&marker).unwrap();
        }
        tx.commit().unwrap();
        let snapshot = engine.test_db().begin_read().unwrap();
        let view = View::Read(&snapshot, subscriber_id, None);
        let access = view.column_access();
        let expected = view.column_table("shared.items");
        drop(access);
        let actual = view.with_scan(
            "shared.items",
            &ScanSpec::default(),
            &budget,
            &cancel,
            |_| Ok(()),
        );
        match value {
            None => {
                assert!(matches!(expected, Ok(None)));
                assert!(actual.is_err());
            }
            Some(_) => assert_eq!(actual.unwrap_err().message, expected.err().unwrap().message),
        }
        assert_eq!(budget.used(), 0);
    }
    // A malformed synthetic catalog record proves the reservation fails
    // before schema deserialization, rather than at a later scan step.
    let snapshot = engine.test_db().begin_read().unwrap();
    let key = View::Read(&snapshot, subscriber_id, None)
        .read_key("shared.items")
        .unwrap();
    drop(snapshot);
    let tx = engine.test_db().begin_write().unwrap();
    tx.open_table(crate::storage::CATALOG)
        .unwrap()
        .insert(key.as_str(), b"{malformed".as_slice())
        .unwrap();
    tx.commit().unwrap();
    let snapshot = engine.test_db().begin_read().unwrap();
    let view = View::Read(&snapshot, subscriber_id, None);
    let error = view
        .with_scan("shared.items", &ScanSpec::default(), &tiny, &cancel, |_| {
            Ok(())
        })
        .unwrap_err();
    assert_eq!(error.code, 1037);
    let malformed = view
        .with_scan(
            "shared.items",
            &ScanSpec::default(),
            &budget,
            &cancel,
            |_| Ok(()),
        )
        .unwrap_err();
    assert_ne!(malformed.code, 1037);
    assert_eq!(tiny.used(), 0);
    assert_eq!(budget.used(), 0);
    drop(snapshot);
    drop((subscriber, publisher, system, engine));
    let _ = std::fs::remove_dir_all(path);
}
use super::*;
use crate::rocks::ReadableDatabase;

#[test]
fn w4_p1b1_budget_remaining_tracks_reservations() {
    let budget = crate::batch::lease::Budget::new(32);
    assert_eq!(budget.remaining(), 32);
    let first = budget.reserve(12).unwrap();
    let second = budget.reserve(20).unwrap();
    assert_eq!(budget.remaining(), 0);
    assert!(budget.reserve(1).is_err());
    drop(first);
    assert_eq!(budget.remaining(), 12);
    drop(second);
    assert_eq!(budget.remaining(), 32);
    assert_eq!(budget.used(), 0);
}

#[test]
fn w4_p1b1_selection_rejects_other_morsels_and_out_of_bounds() {
    use crate::batch::{SelectionVector, lease::Budget};

    let first = MorselDomain::new(3).unwrap();
    let second = MorselDomain::new(3).unwrap();
    let range = SelectionVector::Range { start: 1, len: 2 };
    first
        .validate_selection(first.bind_selection(&range))
        .unwrap();
    assert!(
        second
            .validate_selection(first.bind_selection(&range))
            .is_err()
    );
    let budget = Budget::new(32);
    let indices = SelectionVector::from_indices(&budget, &[0, 3]).unwrap();
    assert!(
        first
            .validate_selection(first.bind_selection(&indices))
            .is_err()
    );
    drop(indices);
    assert_eq!(budget.used(), 0);
    let overflow = SelectionVector::Range {
        start: u32::MAX,
        len: 2,
    };
    assert!(
        first
            .validate_selection(first.bind_selection(&overflow))
            .is_err()
    );
}

#[test]
fn w4_p1b1_fixed_span_rejects_corruption_and_refunds_budget() {
    use crate::batch::lease::Budget;
    use crate::storage::column_format::{decode_fixed_span, encode_column};
    use crate::types::{Cell, Kind};

    let cancel = AtomicBool::new(false);
    let encoded = encode_column(&Kind::Int, 7, &[Cell::Int(4), Cell::Null, Cell::Int(9)]).unwrap();
    let budget = Budget::new(4096);
    let (column, ticket) =
        decode_fixed_span(&Kind::Int, 7, &encoded.bytes, 3, 1..3, &budget, &cancel).unwrap();
    assert_eq!(column.len(), 2);
    assert_eq!(column.value(0).unwrap().into_cell(), Cell::Null);
    assert_eq!(column.value(1).unwrap().into_cell(), Cell::Int(9));
    drop((column, ticket));
    assert_eq!(budget.used(), 0);
    let mut damaged = encoded.bytes.clone();
    *damaged.last_mut().unwrap() ^= 1;
    assert!(decode_fixed_span(&Kind::Int, 7, &damaged, 3, 0..1, &budget, &cancel).is_err());
    assert!(
        decode_fixed_span(
            &Kind::Int,
            7,
            &encoded.bytes[..31],
            3,
            0..1,
            &budget,
            &cancel
        )
        .is_err()
    );
    assert!(decode_fixed_span(&Kind::Int, 7, &encoded.bytes, 4, 0..1, &budget, &cancel).is_err());
    assert_eq!(budget.used(), 0);
    let tiny = Budget::new(1);
    assert!(decode_fixed_span(&Kind::Int, 7, &encoded.bytes, 3, 0..1, &tiny, &cancel).is_err());
    assert_eq!(tiny.used(), 0);
    cancel.store(true, std::sync::atomic::Ordering::Release);
    assert!(decode_fixed_span(&Kind::Int, 7, &encoded.bytes, 3, 0..1, &budget, &cancel).is_err());
    assert_eq!(budget.used(), 0);
}

#[test]
fn w4_p1b1_fixed_span_preserves_supported_types() {
    use crate::batch::lease::Budget;
    use crate::storage::column_format::{decode_fixed_span, encode_column};
    use crate::types::{Cell, Kind};

    let examples = [
        (Kind::Uint64, Cell::UInt(u64::MAX)),
        (Kind::Float, Cell::Float(3.5)),
        (Kind::Date, Cell::Date("2024-02-29".into())),
        (
            Kind::Decimal(20, 2),
            Cell::Decimal("1234567890123456.78".into()),
        ),
    ];
    let cancel = AtomicBool::new(false);
    let budget = Budget::new(4096);
    for (kind, value) in examples {
        let bytes = encode_column(&kind, 1, &[Cell::Null, value.clone()])
            .unwrap()
            .bytes;
        let (column, ticket) =
            decode_fixed_span(&kind, 1, &bytes, 2, 1..2, &budget, &cancel).unwrap();
        assert_eq!(column.value(0).unwrap().into_cell(), value);
        drop((column, ticket));
        assert_eq!(budget.used(), 0);
    }
    let dates = [
        Cell::Date("2024-02-29".into()),
        Cell::Date("0000-00-00".into()),
    ];
    let encoded = encode_column(&Kind::Date, 1, &dates).unwrap();
    let tight = Budget::new(100);
    let error = decode_fixed_span(&Kind::Date, 1, &encoded.bytes, 2, 0..2, &tight, &cancel)
        .err()
        .unwrap();
    assert_eq!(error.code, 1037);
    assert_eq!(tight.used(), 0);
    let (column, ticket) =
        decode_fixed_span(&Kind::Date, 1, &encoded.bytes, 2, 0..2, &budget, &cancel).unwrap();
    assert_eq!(column.decoded_value_bytes(), 20);
    for (i, date) in dates.iter().enumerate() {
        assert_eq!(column.value(i).unwrap().into_cell(), *date);
    }
    drop((column, ticket));
    assert_eq!(budget.used(), 0);
}

#[test]
fn w4_p1b1_wide_decimal_cold_and_hot_match_sql() {
    use crate::batch::{SelectionVector, SlotId, lease::Budget};
    use crate::engine::Engine;
    use crate::storage::{
        View,
        column_layout::{SealBudget, try_auto_seal_table},
    };

    let path = std::env::temp_dir().join(format!("mors-w4-p1b1-wide-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&path);
    let engine = Engine::open_column_candidate(&path).unwrap();
    let mut session = engine.session();
    session
        .execute(
            "CREATE TABLE wide_values(id INT PRIMARY KEY, v DECIMAL(39,2))",
            &[],
            false,
        )
        .unwrap();
    session.execute("INSERT INTO wide_values VALUES (1, '1234567890123456789012345678901234567.89'), (2, NULL)", &[], false).unwrap();
    let db = engine.test_db();
    let snapshot = db.begin_read().unwrap();
    let view = View::Read(&snapshot, 0, None);
    let access = view.column_access();
    let schema = view.schema("default.wide_values").unwrap();
    drop(access);
    drop(snapshot);
    assert!(
        try_auto_seal_table(
            db,
            0,
            schema.id.unwrap(),
            &schema.primary,
            2,
            16 * 1024 * 1024,
            SealBudget {
                max_rows: 2,
                max_bytes: 16 * 1024 * 1024,
                max_blocks: 1
            }
        )
        .unwrap()
        .is_some()
    );
    session.execute("INSERT INTO wide_values VALUES (3, '9876543210987654321098765432101234567.89'), (4, NULL)", &[], false).unwrap();
    let expected = session
        .execute("SELECT id, v FROM wide_values ORDER BY id", &[], false)
        .unwrap()
        .rows;
    let snapshot = db.begin_read().unwrap();
    let view = View::Read(&snapshot, 0, None);
    let budget = Budget::new(8 * 1024 * 1024);
    let cancel = AtomicBool::new(false);
    let mask = ColumnMask::new(vec![true, true]).unwrap();
    let mut actual = Vec::new();
    view.with_scan(
        "default.wide_values",
        &ScanSpec::default(),
        &budget,
        &cancel,
        |source| {
            let mut saw_hot = false;
            let mut saw_cold = false;
            source.for_each_morsel(&cancel, |morsel| {
                saw_hot |= morsel.is_hot();
                saw_cold |= !morsel.is_hot();
                let chunk = source.decode(morsel, &mask, None, &cancel)?;
                if morsel.physical_len() >= 2 {
                    let indices = [morsel.physical_len() - 1, 0, morsel.physical_len() - 1];
                    let selection = SelectionVector::from_indices(&budget, &indices)?;
                    let projected = source.decode(
                        morsel,
                        &mask,
                        Some(morsel.bind_selection(&selection)),
                        &cancel,
                    )?;
                    for (logical, &physical) in indices.iter().enumerate() {
                        for column in 0..2 {
                            assert_eq!(
                                projected
                                    .chunk()
                                    .value(SlotId(column), logical)?
                                    .into_cell(),
                                chunk
                                    .chunk()
                                    .value(SlotId(column), physical as usize)?
                                    .into_cell()
                            );
                        }
                    }
                }
                for row in 0..chunk.chunk().selected().len() {
                    actual.push(vec![
                        chunk.chunk().value(SlotId(0), row)?.into_cell(),
                        chunk.chunk().value(SlotId(1), row)?.into_cell(),
                    ]);
                }
                Ok(true)
            })?;
            assert!(saw_hot && saw_cold);
            Ok(())
        },
    )
    .unwrap();
    actual.sort_by_key(|row| match &row[0] {
        crate::types::Cell::Int(id) => *id,
        _ => unreachable!(),
    });
    assert_eq!(actual, expected);
    assert_eq!(budget.used(), 0);
    drop((snapshot, session, engine));
    let _ = std::fs::remove_dir_all(&path);
}

#[test]
fn w4_p1f_q6_visibility_io_releases_metrics_lock() {
    use crate::batch::{SlotId, lease::Budget};
    use crate::engine::Engine;
    use crate::storage::{
        View, column_format,
        column_layout::{SealBudget, try_auto_seal_table},
    };
    use crate::types::Cell;
    use std::sync::mpsc;
    use std::time::Duration;

    let path = std::env::temp_dir().join(format!(
        "mors-q6-visibility-lock-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let engine = Engine::open_column_candidate(&path).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    session
        .execute(
            "CREATE TABLE items(id INT PRIMARY KEY, qty INT)",
            &[],
            false,
        )
        .unwrap();
    session
        .execute("INSERT INTO items VALUES (1, 7), (2, 8)", &[], false)
        .unwrap();
    let db = engine.test_db();
    let snapshot = db.begin_read().unwrap();
    let view = View::Read(&snapshot, 0, None);
    let access = view.column_access();
    let schema = view.schema("default.items").unwrap();
    drop(access);
    drop(snapshot);
    assert!(
        try_auto_seal_table(
            db,
            0,
            schema.id.unwrap(),
            &schema.primary,
            2,
            16 * 1024 * 1024,
            SealBudget {
                max_rows: 2,
                max_bytes: 16 * 1024 * 1024,
                max_blocks: 1
            },
        )
        .unwrap()
        .is_some()
    );
    let snapshot = db.begin_read().unwrap();
    let view = View::Read(&snapshot, 0, None);
    let budget = Budget::new(8 * 1024 * 1024);
    let cancel = AtomicBool::new(false);
    let _diagnostic = crate::scan_diagnostic::StatementGuard::start("q6-visibility-lock");
    view.with_scan(
        "default.items",
        &ScanSpec::default(),
        &budget,
        &cancel,
        |source| {
            // Count the directory handoffs separately so a later empty-seen
            // handoff proves that the first internal column has been reached.
            let directory_calls = std::cell::Cell::new(0usize);
            let directory_io = |read: &mut dyn FnMut() -> Result<()>| {
                directory_calls.set(directory_calls.get() + 1);
                read()
            };
            let mut pages = source.catalog.block_pages();
            drop(pages.next_scan_block(&budget, Some(&directory_io))?);
            assert!(directory_calls.get() > 0);

            std::thread::scope(|scope| -> Result<()> {
                let (probe_tx, probe_rx) = mpsc::channel::<()>();
                let (result_tx, result_rx) = mpsc::channel();
                let source_ref = &source;
                let probe = scope.spawn(move || {
                    while probe_rx.recv().is_ok() {
                        let seen = source_ref.metrics.try_lock().ok().map(|metrics| {
                            metrics
                                .seen_columns
                                .iter()
                                .map(|(_, column)| *column)
                                .collect::<Vec<_>>()
                        });
                        if result_tx.send(seen).is_err() {
                            break;
                        }
                    }
                });
                let empty_calls = std::cell::Cell::new(0usize);
                let second_column = std::cell::Cell::new(false);
                let io = |read: &mut dyn FnMut() -> Result<()>| {
                    // Probe from another thread on both sides of the actual
                    // native read, including the permit-reacquisition edge.
                    let check = || -> Result<()> {
                        probe_tx.send(()).map_err(crate::types::storage)?;
                        let seen = result_rx
                            .recv_timeout(Duration::from_secs(10))
                            .map_err(crate::types::storage)?
                            .ok_or_else(|| {
                                crate::types::storage("metrics lock held during scan I/O")
                            })?;
                        if seen.is_empty() {
                            empty_calls.set(empty_calls.get() + 1);
                        }
                        if seen == [column_format::ROW_ID_COLUMN] {
                            second_column.set(true);
                        }
                        Ok(())
                    };
                    check()?;
                    read()?;
                    check()
                };
                let mut visibility = ReadBytes::default();
                let scan = source.for_each_morsel_with_io(&cancel, Some(&io), |morsel, _| {
                    let MorselKind::Cold { block, .. } = &morsel.kind else {
                        panic!("expected cold block")
                    };
                    let state = block.state.lock().unwrap();
                    visibility = state.visibility_bytes;
                    let encoded: u64 = block
                        .meta
                        .columns
                        .iter()
                        .filter(|column| {
                            [
                                column_format::ROW_ID_COLUMN,
                                column_format::BEGIN_SEQ_COLUMN,
                            ]
                            .contains(&column.column_id)
                        })
                        .map(|column| column.bytes)
                        .sum();
                    assert_eq!(visibility.compressed, encoded);
                    assert_eq!(visibility.decoded, 2 * 2 * 8);
                    assert_eq!(source.metrics().compressed_bytes, encoded);
                    assert_eq!(source.metrics().decoded_bytes, visibility.decoded);
                    drop(state);
                    let chunk = source.decode(
                        morsel,
                        &ColumnMask::new(vec![true, false])?,
                        None,
                        &cancel,
                    )?;
                    assert_eq!(chunk.chunk().value(SlotId(0), 0)?.into_cell(), Cell::Int(1));
                    assert_eq!(chunk.chunk().value(SlotId(0), 1)?.into_cell(), Cell::Int(2));
                    Ok(false)
                });
                drop(probe_tx);
                probe.join().unwrap();
                scan?;
                assert!(
                    empty_calls.get() > 2 * directory_calls.get(),
                    "first internal column did not issue I/O"
                );
                assert!(
                    second_column.get(),
                    "second internal column did not issue I/O"
                );
                let before = source.metrics();
                source.for_each_morsel(&cancel, |_| Ok(false))?;
                let after = source.metrics();
                assert_eq!(
                    after.repeated_column_reads - before.repeated_column_reads,
                    2
                );
                assert_eq!(
                    after.compressed_bytes - before.compressed_bytes,
                    visibility.compressed
                );
                assert_eq!(
                    after.decoded_bytes - before.decoded_bytes,
                    visibility.decoded
                );
                if let Some(diagnostic) = source.diagnostic_metrics() {
                    assert_eq!(diagnostic.visibility_bytes, visibility.compressed * 2);
                    assert_eq!(diagnostic.repeated_payload_bytes, visibility.compressed);
                }
                Ok(())
            })
        },
    )
    .unwrap();
    assert_eq!(budget.used(), 0);
    drop((snapshot, session, engine));
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn w4_p1b1_cold_hot_switch_and_late_projection() {
    use crate::batch::{SelectionVector, SlotId, lease::Budget};
    use crate::engine::Engine;
    use crate::storage::{
        View,
        column_layout::{SealBudget, try_auto_seal_table},
        column_mvcc,
    };
    use crate::types::Cell;

    let path = std::env::temp_dir().join(format!("mors-w4-p1b1-cold-hot-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&path);
    let engine = Engine::open_column_candidate(&path).unwrap();
    let mut session = engine.session();
    session
        .execute(
            "CREATE TABLE items(id INT PRIMARY KEY, qty INT, price DECIMAL(10,2), tag VARCHAR(32))",
            &[],
            false,
        )
        .unwrap();
    for id in 1..=16 {
        session
            .execute(
                &format!(
                    "INSERT INTO items VALUES ({id}, {}, '{}.50', 'cold-{id}')",
                    id % 4,
                    id * 10
                ),
                &[],
                false,
            )
            .unwrap();
    }
    let db = engine.test_db();
    let snapshot = db.begin_read().unwrap();
    let view = View::Read(&snapshot, 0, None);
    let access = view.column_access();
    let schema = view.schema("default.items").unwrap();
    drop(access);
    drop(snapshot);
    assert!(matches!(
        try_auto_seal_table(
            db,
            0,
            schema.id.unwrap(),
            &schema.primary,
            16,
            16 * 1024 * 1024,
            SealBudget {
                max_rows: 16,
                max_bytes: 16 * 1024 * 1024,
                max_blocks: 1,
            },
        )
        .unwrap(),
        Some(column_mvcc::CommitOutcome::Committed(_))
    ));
    // Mutate cold rows (update + delete) and add new hot rows.
    session
        .execute(
            "UPDATE items SET qty = 2, tag = 'upd-4' WHERE id = 4",
            &[],
            false,
        )
        .unwrap();
    session
        .execute("DELETE FROM items WHERE id = 2", &[], false)
        .unwrap();
    session
        .execute(
            "INSERT INTO items VALUES (17, 2, '170.50', 'hot-17'), (18, 1, '180.50', 'hot-18')",
            &[],
            false,
        )
        .unwrap();
    let sql_expected = session
        .execute(
            "SELECT id, price, tag FROM items WHERE qty = 2 ORDER BY id",
            &[],
            false,
        )
        .unwrap()
        .rows;
    drop(session);

    let snapshot = db.begin_read().unwrap();
    let view = View::Read(&snapshot, 0, None);
    let budget = Budget::new(8 * 1024 * 1024);
    let cancel = AtomicBool::new(false);
    let pred_mask = ColumnMask::new(vec![false, true, false, false]).unwrap();
    let proj_mask = ColumnMask::new(vec![true, false, true, true]).unwrap();
    assert_eq!(pred_mask.as_slice().len(), schema.fields.len());
    let mut actual = Vec::new();
    let mut final_metrics = ScanMetrics::default();
    let spec = ScanSpec {
        batch_rows: 5,
        ..ScanSpec::default()
    };
    let _diagnostic = crate::scan_diagnostic::StatementGuard::start("p1f-window-test");
    view.with_scan("default.items", &spec, &budget, &cancel, |source| {
        source.for_each_morsel(&cancel, |morsel| {
            if morsel.is_hot() {
                return Ok(false);
            }
            let barrier = std::sync::Barrier::new(3);
            let results = std::thread::scope(|scope| {
                let workers: Vec<_> = (0..2)
                    .map(|_| {
                        scope.spawn(|| {
                            barrier.wait();
                            source
                                .decode(morsel, &pred_mask, None, &cancel)
                                .map(|c| c.read_bytes())
                        })
                    })
                    .collect();
                barrier.wait();
                workers
                    .into_iter()
                    .map(|w| w.join().unwrap())
                    .collect::<Result<Vec<_>>>()
            })?;
            assert_eq!(
                results
                    .iter()
                    .filter(|b| **b != ReadBytes::default())
                    .count(),
                1
            );
            assert!(results.iter().any(|b| b.compressed > 0 && b.decoded > 0));
            Ok(false)
        })
    })
    .unwrap();
    // Force an empty-selection decoder to wait behind the ownership lock.
    // Its allocation proves it passed the entry cancellation check.
    let cancelled = view
        .with_scan("default.items", &spec, &budget, &cancel, |source| {
            source.for_each_morsel(&cancel, |morsel| {
                let MorselKind::Cold { block, .. } = &morsel.kind else {
                    panic!("expected cold morsel")
                };
                let guard = block.state.lock().unwrap();
                let before = budget.used();
                let empty = SelectionVector::Range { start: 0, len: 0 };
                std::thread::scope(|scope| {
                    let worker = scope.spawn(|| {
                        source.decode(
                            morsel,
                            &pred_mask,
                            Some(morsel.bind_selection(&empty)),
                            &cancel,
                        )
                    });
                    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
                    while budget.used() == before && std::time::Instant::now() < deadline {
                        std::thread::yield_now();
                    }
                    let waiting = budget.used() > before;
                    cancel.store(true, std::sync::atomic::Ordering::Release);
                    drop(guard);
                    let result = worker.join().unwrap();
                    assert!(waiting, "decoder did not reach the ownership lock");
                    assert_eq!(result.err().unwrap().code, 1317);
                });
                assert!(block.state.lock().unwrap().visibility_bytes.compressed > 0);
                Ok(false)
            })
        })
        .unwrap_err();
    assert_eq!(cancelled.code, 1317);
    cancel.store(false, std::sync::atomic::Ordering::Release);
    assert_eq!(budget.used(), 0);
    view.with_scan("default.items", &spec, &budget, &cancel, |source| {
        let pressure = budget.reserve(budget.remaining() - 100)?;
        let used = budget.used();
        let error = source.for_each_morsel(&cancel, |_| Ok(true)).unwrap_err();
        assert_eq!(error.code, 1037);
        assert_eq!(budget.used(), used);
        assert_eq!(source.metrics(), ScanMetrics::default());
        drop(pressure);
        let mut cold_windows = Vec::new();
        let mut first_cold_bytes = None;
        let mut retained: Option<(DecodedChunk, ReadBytes)> = None;
        let mut hot_rows = 0;
        let range = SelectionVector::Range { start: 0, len: 1 };
        let mut first_selection = None;
        source.for_each_morsel(&cancel, |morsel| {
            if let Some((chunk, bytes)) = &retained {
                assert_eq!(chunk.read_bytes(), *bytes);
            }
            if morsel.is_hot() {
                hot_rows += morsel.physical_len();
            } else {
                cold_windows.push(morsel.physical_len());
            }
            if let Some(first) = first_selection {
                assert!(
                    source
                        .decode(morsel, &pred_mask, Some(first), &cancel)
                        .is_err()
                );
            } else {
                first_selection = Some(morsel.bind_selection(&range));
            }
            let empty = SelectionVector::Range { start: morsel.physical_len(), len: 0 };
            let preread = source.metrics();
            let empty_chunk = source.decode(
                morsel,
                &proj_mask,
                Some(morsel.bind_selection(&empty)),
                &cancel,
            )?;
            assert_eq!(empty_chunk.chunk().selected().len(), 0);
            assert_eq!(empty_chunk.chunk().physical_len(), morsel.physical_len());
            assert_eq!(empty_chunk.morsel_id(), morsel.id());
            assert_eq!(empty_chunk.is_hot(), morsel.is_hot());
            assert!(matches!(empty_chunk.chunk().selected(), SelectionVector::Range { start, len: 0 } if *start == morsel.physical_len()));
            assert_eq!(source.metrics(), preread);
            let empty_bytes = empty_chunk.read_bytes();
            let empty_indices = SelectionVector::from_indices(&budget, &[])?;
            let second_empty = source.decode(morsel, &proj_mask, Some(morsel.bind_selection(&empty_indices)), &cancel)?;
            assert!(matches!(second_empty.chunk().selected(), SelectionVector::Indices(_)));
            assert_eq!(second_empty.chunk().physical_len(), morsel.physical_len());
            assert_eq!(second_empty.read_bytes(), ReadBytes::default());
            assert_eq!(source.metrics(), preread);
            assert!(morsel.physical_len() as usize <= spec.batch_rows);
            let mut pred = source.decode(morsel, &pred_mask, None, &cancel)?;
            assert_eq!(pred.morsel_id(), morsel.id());
            assert_eq!(
                pred.chunk().selected().len(),
                morsel.physical_len() as usize
            );
            let mut matched = Vec::new();
            for logical in 0..pred.chunk().selected().len() {
                if pred.chunk().value(SlotId(1), logical)?.into_cell() == Cell::Int(2) {
                    matched.push(logical as u32);
                }
            }
            let sel = SelectionVector::from_indices(&budget, &matched)?;
            pred.chunk_mut().select(sel)?;
            let proj =
                source.decode(morsel, &proj_mask, Some(pred.morsel_selection()), &cancel)?;
            if !morsel.is_hot()
                && pred.chunk().selected().len() != 0
                && source.diagnostic_metrics().is_some()
            {
                let before = source.metrics().compressed_bytes;
                let cache_before = source.diagnostic_metrics().unwrap().decoded_cache_requests;
                let _overlap = source.decode(morsel, &pred_mask, Some(pred.morsel_selection()), &cancel)?;
                assert_eq!(source.metrics().compressed_bytes, before);
                assert!(source.diagnostic_metrics().unwrap().decoded_cache_requests > cache_before);
            }
            assert_eq!(proj.is_hot(), morsel.is_hot());
            assert_eq!(empty_chunk.read_bytes(), empty_bytes);
            if !morsel.is_hot() {
                let bytes = source.metrics().compressed_bytes;
                if let Some(first) = first_cold_bytes {
                    assert_eq!(bytes, first, "cold windows must reuse each column read");
                    assert_eq!(pred.read_bytes(), ReadBytes::default());
                    assert_eq!(proj.read_bytes(), ReadBytes::default());
                } else {
                    assert!(empty_bytes.compressed > 0 && empty_bytes.decoded > 0);
                    assert!(pred.read_bytes().compressed > 0 && pred.read_bytes().decoded > 0);
                    assert!(proj.read_bytes().compressed > 0 && proj.read_bytes().decoded > 0);
                    first_cold_bytes = Some(bytes);
                }
            } else {
                assert!(empty_bytes.compressed > 0 && empty_bytes.decoded > 0);
                assert_eq!(pred.read_bytes(), ReadBytes::default());
                assert_eq!(proj.read_bytes(), ReadBytes::default());
            }
            for logical in 0..proj.chunk().selected().len() {
                actual.push(vec![
                    proj.chunk().value(SlotId(0), logical)?.into_cell(),
                    proj.chunk().value(SlotId(2), logical)?.into_cell(),
                    proj.chunk().value(SlotId(3), logical)?.into_cell(),
                ]);
            }
            if !morsel.is_hot() && retained.is_none() {
                let bytes = pred.read_bytes();
                retained = Some((pred, bytes));
            }
            Ok(true)
        })?;
        assert_eq!(cold_windows, [5, 5, 4]);
        assert_eq!(hot_rows, 3);
        final_metrics = source.metrics();
        source.for_each_morsel(&cancel, |_| Ok(false))?;
        let retried = source.metrics();
        assert_eq!(
            retried.repeated_column_reads - final_metrics.repeated_column_reads,
            2
        );
        assert!(retried.compressed_bytes > final_metrics.compressed_bytes);
        if let Some(diagnostic) = source.diagnostic_metrics() {
            assert_eq!(
                diagnostic.repeated_payload_bytes,
                retried.compressed_bytes - final_metrics.compressed_bytes
            );
            assert!(diagnostic.decoded_cache_requests > 0);
            assert!(diagnostic.decoded_cache_value_bytes > 0);
            println!(
                "scan_window_metrics initial_encoded_bytes={} revisited_encoded_bytes={} repeated_payload_bytes={} decoded_cache_requests={} decoded_cache_value_bytes={}",
                final_metrics.compressed_bytes,
                retried.compressed_bytes,
                diagnostic.repeated_payload_bytes,
                diagnostic.decoded_cache_requests,
                diagnostic.decoded_cache_value_bytes
            );
        }
        Ok(())
    })
    .unwrap();
    assert_eq!(budget.used(), 0);
    assert!(final_metrics.compressed_bytes > 0);
    assert!(final_metrics.decoded_bytes > 0);
    assert!(final_metrics.cold_rows > 0);
    assert!(final_metrics.hot_rows > 0);
    assert_eq!(final_metrics.repeated_column_reads, 0);
    assert_eq!(final_metrics.cold_rows, 14);
    assert_eq!(final_metrics.hot_rows, 3);
    assert_eq!(
        actual.iter().map(|row| row[0].clone()).collect::<Vec<_>>(),
        vec![
            Cell::Int(6),
            Cell::Int(10),
            Cell::Int(14),
            Cell::Int(4),
            Cell::Int(17)
        ]
    );
    actual.sort_by_key(|row| match &row[0] {
        Cell::Int(v) => *v,
        other => panic!("unexpected id {other:?}"),
    });
    assert_eq!(actual, sql_expected);
    drop(snapshot);
    if std::env::var_os("MORS_SCAN_DIAGNOSTIC").as_deref() == Some(std::ffi::OsStr::new("1")) {
        let mut session = engine.session();
        session.execute("DELETE FROM items", &[], false).unwrap();
        let snapshot = db.begin_read().unwrap();
        let view = View::Read(&snapshot, 0, None);
        view.with_scan("default.items", &spec, &budget, &cancel, |source| {
            source.for_each_morsel(&cancel, |_| panic!("deleted block delivered a morsel"))?;
            let diagnostic = source.diagnostic_metrics().unwrap();
            assert_eq!(diagnostic.cold_blocks, 1);
            assert_eq!(diagnostic.invisible_blocks, 1);
            assert!(diagnostic.visibility_bytes > 0);
            println!(
                "scan_invisible_block blocks={} invisible_blocks={} visibility_bytes={}",
                diagnostic.cold_blocks, diagnostic.invisible_blocks, diagnostic.visibility_bytes
            );
            Ok(())
        })
        .unwrap();
    }
    drop(engine);
    let _ = std::fs::remove_dir_all(&path);
}

#[test]
fn w4_p1b1_hot_stream_early_stop_cancel_and_budget_refund() {
    use crate::batch::lease::Budget;
    use crate::engine::Engine;
    use crate::storage::View;
    use std::sync::atomic::Ordering;

    let path = std::env::temp_dir().join(format!("mors-w4-p1b1-hot-stream-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&path);
    let engine = Engine::open_column_candidate(&path).unwrap();
    let mut session = engine.session();
    session
        .execute(
            "CREATE TABLE stream(id INT PRIMARY KEY, v VARCHAR(64))",
            &[],
            false,
        )
        .unwrap();
    session
        .execute(
            "INSERT INTO stream VALUES (1, 'a'), (2, 'b'), (3, 'c')",
            &[],
            false,
        )
        .unwrap();
    let snapshot = engine.test_db().begin_read().unwrap();
    let view = View::Read(&snapshot, 0, None);
    let budget = Budget::new(2 * 1024 * 1024);
    let cancel = AtomicBool::new(false);
    let mask = ColumnMask::new(vec![true, true]).unwrap();
    view.with_scan(
        "default.stream",
        &ScanSpec::default(),
        &budget,
        &cancel,
        |source| {
            let mut visits = 0;
            source.for_each_morsel(&cancel, |morsel| {
                visits += 1;
                assert!(morsel.is_hot());
                assert_eq!(morsel.physical_len(), 1);
                let _chunk = source.decode(morsel, &mask, None, &cancel)?;
                let before = budget.used();
                std::thread::scope(|scope| {
                    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
                    let (release_tx, release_rx) = std::sync::mpsc::channel();
                    let competing_budget = budget.clone();
                    scope.spawn(move || {
                        let _ticket = competing_budget
                            .reserve(competing_budget.remaining() - 128)
                            .unwrap();
                        ready_tx.send(()).unwrap();
                        let _ = release_rx.recv();
                    });
                    ready_rx.recv().unwrap();
                    let peak = budget.used();
                    let error = source.decode(morsel, &mask, None, &cancel).err().unwrap();
                    assert_eq!(error.code, 1037);
                    assert_eq!(budget.used(), peak);
                    release_tx.send(()).unwrap();
                });
                assert_eq!(budget.used(), before);
                Ok(false)
            })?;
            assert_eq!(visits, 1);
            let metrics = source.metrics();
            assert_eq!(metrics.hot_rows, 1);
            assert!(metrics.compressed_bytes > 0);
            assert_eq!(metrics.decoded_bytes, 9);
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(budget.used(), 0);
    view.with_scan(
        "default.stream",
        &ScanSpec::default(),
        &budget,
        &cancel,
        |source| {
            let mut previous = None;
            let mut visits = 0;
            source.for_each_morsel(&cancel, |morsel| {
                visits += 1;
                let before = budget.used();
                let current = source.decode(morsel, &mask, None, &cancel)?;
                assert!(budget.used() > before);
                if visits == 1 {
                    previous = Some(current);
                    Ok(true)
                } else {
                    assert!(previous.is_some());
                    drop(current);
                    assert_eq!(budget.used(), before);
                    Ok(false)
                }
            })?;
            assert_eq!(visits, 2);
            drop(previous);
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(budget.used(), 0);
    let result = view.with_scan(
        "default.stream",
        &ScanSpec::default(),
        &budget,
        &cancel,
        |source| {
            source.for_each_morsel(&cancel, |morsel| {
                let _chunk = source.decode(morsel, &mask, None, &cancel)?;
                cancel.store(true, Ordering::Release);
                Ok(true)
            })
        },
    );
    assert!(result.is_err());
    assert_eq!(budget.used(), 0);
    cancel.store(false, Ordering::Release);
    let tight = Budget::new(32);
    let error = view
        .with_scan(
            "default.stream",
            &ScanSpec::default(),
            &tight,
            &cancel,
            |source| source.for_each_morsel(&cancel, |_| Ok(true)),
        )
        .unwrap_err();
    assert_eq!(error.code, 1037);
    assert_eq!(tight.used(), 0);
    drop((snapshot, session, engine));
    let _ = std::fs::remove_dir_all(&path);
}

#[test]
fn w4_p1b1_corrupt_crc_rejected() {
    use crate::batch::lease::Budget;
    use crate::engine::Engine;
    use crate::storage::{
        View,
        column_layout::{SealBudget, try_auto_seal_table},
        column_mvcc,
    };

    let path = std::env::temp_dir().join(format!("mors-w4-p1b1-crc-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&path);
    let engine = Engine::open_column_candidate(&path).unwrap();
    let mut session = engine.session();
    session
        .execute("CREATE TABLE c(id INT PRIMARY KEY, v INT)", &[], false)
        .unwrap();
    for id in 1..=8 {
        session
            .execute(
                &format!("INSERT INTO c VALUES ({id}, {})", id * 3),
                &[],
                false,
            )
            .unwrap();
    }
    drop(session);
    let db = engine.test_db();
    let snapshot = db.begin_read().unwrap();
    let view = View::Read(&snapshot, 0, None);
    let access = view.column_access();
    let schema = view.schema("default.c").unwrap();
    drop(access);
    drop(snapshot);
    assert!(matches!(
        try_auto_seal_table(
            db,
            0,
            schema.id.unwrap(),
            &schema.primary,
            8,
            8 * 1024 * 1024,
            SealBudget {
                max_rows: 8,
                max_bytes: 8 * 1024 * 1024,
                max_blocks: 1,
            },
        )
        .unwrap(),
        Some(column_mvcc::CommitOutcome::Committed(_))
    ));
    let snapshot = db.begin_read().unwrap();
    let view = View::Read(&snapshot, 0, None);
    let budget = Budget::new(4 * 1024 * 1024);
    let cancel = AtomicBool::new(false);
    let mask = ColumnMask::new(vec![true, true]).unwrap();
    let mut checked_empty = false;
    let outcome = view.with_scan(
        "default.c",
        &ScanSpec::default(),
        &budget,
        &cancel,
        |source| {
            source.for_each_morsel(&cancel, |morsel| {
                // Internal visibility columns have already been read. Damage the
                // object before projection to exercise the empty-selection path.
                let mut flipped = false;
                let mut stack = vec![path.clone()];
                while let Some(dir) = stack.pop() {
                    for entry in std::fs::read_dir(&dir).unwrap() {
                        let p = entry.unwrap().path();
                        if p.is_dir() {
                            stack.push(p);
                        } else if p.extension().is_some_and(|e| e == "mobj") {
                            let mut data = std::fs::read(&p).unwrap();
                            if let Some(last) = data.last_mut() {
                                *last ^= 0xff;
                                std::fs::write(&p, &data).unwrap();
                                flipped = true;
                                break;
                            }
                        }
                    }
                    if flipped {
                        break;
                    }
                }
                assert!(flipped, "expected persisted .mobj file");
                let empty = crate::batch::SelectionVector::Range { start: 0, len: 0 };
                let before = source.metrics();
                let chunk =
                    source.decode(morsel, &mask, Some(morsel.bind_selection(&empty)), &cancel)?;
                assert_eq!(chunk.chunk().selected().len(), 0);
                assert_eq!(source.metrics(), before);
                checked_empty = true;
                let result = source.decode(morsel, &mask, None, &cancel);
                assert!(result.is_err());
                assert_eq!(source.metrics(), before);
                let cooperative =
                    source.decode_with_io(morsel, &mask, None, &cancel, Some(&|read| read()));
                let error = result.as_ref().err().unwrap();
                let other = cooperative.as_ref().err().unwrap();
                assert_eq!(
                    (error.code, error.state, &error.message),
                    (other.code, other.state, &other.message)
                );
                let _ = result?;
                Ok(true)
            })
        },
    );
    assert!(checked_empty);
    assert!(outcome.is_err());
    assert_eq!(budget.used(), 0);
    drop(snapshot);
    drop(engine);
    let _ = std::fs::remove_dir_all(&path);
}

#[test]
fn w4_p1b1_snapshot_isolation_and_unsupported_views() {
    use crate::batch::{SlotId, lease::Budget};
    use crate::engine::Engine;
    use crate::storage::View;
    use crate::types::Cell;

    let path = std::env::temp_dir().join(format!("mors-w4-p1b1-snap-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&path);
    let engine = Engine::open_column_candidate(&path).unwrap();
    let mut session = engine.session();
    session
        .execute("CREATE TABLE s(id INT PRIMARY KEY, v INT)", &[], false)
        .unwrap();
    session
        .execute("INSERT INTO s VALUES (1, 10)", &[], false)
        .unwrap();
    let db = engine.test_db();
    let old_snap = db.begin_read().unwrap();
    session
        .execute("INSERT INTO s VALUES (2, 20)", &[], false)
        .unwrap();
    let new_snap = db.begin_read().unwrap();

    let budget = Budget::new(4 * 1024 * 1024);
    let cancel = AtomicBool::new(false);
    let mask = ColumnMask::new(vec![true, true]).unwrap();
    let count_rows = |snap: &crate::rocks::ReadTransaction| -> Vec<Cell> {
        let view = View::Read(snap, 0, None);
        let mut ids = Vec::new();
        view.with_scan(
            "default.s",
            &ScanSpec::default(),
            &budget,
            &cancel,
            |source| {
                source.for_each_morsel(&cancel, |morsel| {
                    let chunk = source.decode(morsel, &mask, None, &cancel)?;
                    for i in 0..chunk.chunk().selected().len() {
                        ids.push(chunk.chunk().value(SlotId(0), i)?.into_cell());
                    }
                    Ok(true)
                })
            },
        )
        .unwrap();
        ids
    };
    assert_eq!(count_rows(&old_snap), vec![Cell::Int(1)]);
    assert_eq!(count_rows(&new_snap), vec![Cell::Int(1), Cell::Int(2)]);
    assert_eq!(budget.used(), 0);

    // A temporary relation shadows the same qualified persistent name.
    let temporary_path = path.with_extension("temporary");
    let _ = std::fs::remove_dir_all(&temporary_path);
    let temporary_engine = Engine::open_column_candidate(&temporary_path).unwrap();
    let mut temporary_session = temporary_engine.session();
    temporary_session
        .execute("CREATE TABLE s(id INT PRIMARY KEY)", &[], false)
        .unwrap();
    let temporary_snapshot = temporary_engine.test_db().begin_read().unwrap();
    let temporary_view = View::Read(
        &new_snap,
        0,
        crate::storage::ViewLayers::temporary(Some(&temporary_snapshot)),
    );
    assert!(
        temporary_view
            .with_scan("default.s", &ScanSpec::default(), &budget, &cancel, |_| Ok(
                ()
            ))
            .unwrap_err()
            .message
            .contains("temporary")
    );
    assert_eq!(budget.used(), 0);
    drop((temporary_snapshot, temporary_session, temporary_engine));
    let _ = std::fs::remove_dir_all(temporary_path);

    // Explicit write transaction view must be rejected as unsupported.
    let write_tx = db.begin_write().unwrap();
    let write_view = View::Write(&write_tx, 0, None);
    assert!(
        write_view
            .with_scan("default.s", &ScanSpec::default(), &budget, &cancel, |_| Ok(
                ()
            ))
            .is_err()
    );
    write_tx.abort().unwrap();

    // Staged uncommitted read view must be rejected as unsupported.
    let staged = db
        .begin_read()
        .unwrap()
        .with_sql_writes(std::sync::Arc::new(
            crate::rocks::sql_writes::SqlWrites::default(),
        ));
    let staged_view = View::Read(&staged, 0, None);
    assert!(
        staged_view
            .with_scan("default.s", &ScanSpec::default(), &budget, &cancel, |_| Ok(
                ()
            ))
            .is_err()
    );
    assert_eq!(budget.used(), 0);

    drop((staged, old_snap, new_snap, session, engine));
    let _ = std::fs::remove_dir_all(&path);
}

#[test]
fn w4_p1b1_cancel_and_tight_budget_refund() {
    use crate::batch::lease::Budget;
    use crate::engine::Engine;
    use crate::storage::View;

    let path = std::env::temp_dir().join(format!("mors-w4-p1b1-cancel-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&path);
    let engine = Engine::open_column_candidate(&path).unwrap();
    let mut session = engine.session();
    session
        .execute(
            "CREATE TABLE b(id INT PRIMARY KEY, v VARCHAR(64))",
            &[],
            false,
        )
        .unwrap();
    session
        .execute(
            "INSERT INTO b VALUES (1, 'payload-one'), (2, 'payload-two')",
            &[],
            false,
        )
        .unwrap();
    drop(session);

    let db = engine.test_db();
    let snapshot = db.begin_read().unwrap();
    let view = View::Read(&snapshot, 0, None);
    let tiny = Budget::new(1);
    let cancel = AtomicBool::new(false);
    assert!(
        view.with_scan(
            "default.b",
            &ScanSpec::default(),
            &tiny,
            &cancel,
            |source| source.for_each_morsel(&cancel, |_| Ok(true))
        )
        .is_err()
    );
    assert_eq!(tiny.used(), 0);

    let ample = Budget::new(4 * 1024 * 1024);
    cancel.store(true, std::sync::atomic::Ordering::Release);
    let err = view
        .with_scan("default.b", &ScanSpec::default(), &ample, &cancel, |_| {
            Ok(())
        })
        .unwrap_err();
    assert_eq!(err.code, 1317);
    assert_eq!(ample.used(), 0);
    drop((snapshot, engine));
    let _ = std::fs::remove_dir_all(&path);
}

#[test]
fn snapshots_replacements_deletes_and_private_writes() {
    let cancel = AtomicBool::new(false);
    let base = [
        BaseVersion {
            row_id: 5,
            begin_seq: 8,
        },
        BaseVersion {
            row_id: 6,
            begin_seq: 8,
        },
        BaseVersion {
            row_id: 7,
            begin_seq: 10,
        },
    ];
    // Offset 0 is replaced at 9; offset 1 is deleted at 9. Both only
    // suppress the old base here; replacement payloads are read elsewhere.
    let coverage = [
        Coverage {
            offset: 0,
            row_id: 5,
            begin_seq: 9,
        },
        Coverage {
            offset: 0,
            row_id: 5,
            begin_seq: 8,
        },
        Coverage {
            offset: 1,
            row_id: 6,
            begin_seq: 9,
        },
    ];
    let mut old = vec![0, 1, 2];
    retain_visible_base(&base, &mut old, &coverage, &[], 8, &cancel).unwrap();
    assert_eq!(old, [0, 1]);
    let mut new = vec![0, 1, 2];
    retain_visible_base(&base, &mut new, &coverage, &[], 10, &cancel).unwrap();
    assert_eq!(new, [2]);
    let mut own = vec![0, 1, 2];
    retain_visible_base(
        &base,
        &mut own,
        &coverage,
        &[PrivateCoverage {
            offset: 1,
            row_id: 6,
        }],
        8,
        &cancel,
    )
    .unwrap();
    assert_eq!(own, [0]);
}

#[test]
fn rejects_invalid_input_and_honors_cancellation() {
    let cancel = AtomicBool::new(false);
    let base = [BaseVersion {
        row_id: 5,
        begin_seq: 8,
    }];
    let mut selected = vec![0];
    assert!(
        retain_visible_base(
            &base,
            &mut selected,
            &[Coverage {
                offset: 0,
                row_id: 6,
                begin_seq: 9
            }],
            &[],
            9,
            &cancel
        )
        .is_err()
    );
    let mut selected = vec![0, 0];
    assert!(retain_visible_base(&base, &mut selected, &[], &[], 9, &cancel).is_err());
    let mut selected = vec![0];
    cancel.store(true, std::sync::atomic::Ordering::Release);
    assert_eq!(
        retain_visible_base(&base, &mut selected, &[], &[], 9, &cancel)
            .unwrap_err()
            .code,
        1317
    );
}

#[test]
fn sparse_selection_ignores_future_and_relocated_versions() {
    let cancel = AtomicBool::new(false);
    let base = [
        BaseVersion {
            row_id: 1,
            begin_seq: 3,
        },
        BaseVersion {
            row_id: 2,
            begin_seq: 5,
        },
        BaseVersion {
            row_id: 3,
            begin_seq: 7,
        },
    ];
    let coverage = [
        Coverage {
            offset: 0,
            row_id: 1,
            begin_seq: 10,
        },
        Coverage {
            offset: 0,
            row_id: 1,
            begin_seq: 3,
        },
        Coverage {
            offset: 1,
            row_id: 2,
            begin_seq: 6,
        },
        Coverage {
            offset: 2,
            row_id: 3,
            begin_seq: 8,
        },
        Coverage {
            offset: 2,
            row_id: 3,
            begin_seq: 7,
        },
    ];
    let mut selected = vec![0, 2];
    retain_visible_base(&base, &mut selected, &coverage, &[], 7, &cancel).unwrap();
    assert_eq!(selected, [0, 2]);
    let mut selected = vec![0, 2];
    retain_visible_base(&base, &mut selected, &coverage, &[], 8, &cancel).unwrap();
    assert_eq!(selected, [0]);
    let mut selected = vec![0, 2];
    retain_visible_base(&base, &mut selected, &coverage, &[], 10, &cancel).unwrap();
    assert!(selected.is_empty());
}

#[test]
fn rejects_unordered_or_out_of_range_coverage() {
    let cancel = AtomicBool::new(false);
    let base = [BaseVersion {
        row_id: 5,
        begin_seq: 8,
    }];
    let mut selected = vec![0];
    let unordered = [
        Coverage {
            offset: 0,
            row_id: 5,
            begin_seq: 8,
        },
        Coverage {
            offset: 0,
            row_id: 5,
            begin_seq: 9,
        },
    ];
    assert!(retain_visible_base(&base, &mut selected, &unordered, &[], 9, &cancel).is_err());
    let private = [PrivateCoverage {
        offset: 1,
        row_id: 5,
    }];
    assert!(retain_visible_base(&base, &mut selected, &[], &private, 9, &cancel).is_err());
}
