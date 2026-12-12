use super::*;
use crate::kv::Database;
use crate::types::{Field, Schema};
use std::sync::atomic::AtomicBool;

#[test]
fn hot_binary_all_cells_legacy_and_corruption() {
    let row = HotRow {
        row_id: 12,
        begin_seq: 42,
        sort_key: vec![0, 255],
        row: Some(vec![
            Cell::Null,
            Cell::Int(-7),
            Cell::UInt(u64::MAX),
            Cell::Float(-1.25),
            Cell::Decimal("-12.30".into()),
            Cell::Date("2026-11-27".into()),
            Cell::DateTime("2026-11-27 12:34:56".into()),
            Cell::Timestamp("2026-11-27 12:34:56".into()),
            Cell::Time(-5),
            Cell::Json("{}".into()),
            Cell::Text("你好".into()),
            Cell::Binary(vec![0, 255]),
            Cell::Vector(vec![1.0, -2.0]),
            Cell::Vector64(vec![3.0, -4.0]),
        ]),
    };
    let bytes = encode_hot(&row).unwrap();
    assert_eq!(decode_hot(&bytes).unwrap(), row);
    assert_eq!(decode_hot(&encode(&row).unwrap()).unwrap(), row);
    let mut tampered = bytes.clone();
    *tampered.last_mut().unwrap() ^= 1;
    assert!(decode_hot(&tampered).is_err());
    let mut bad_header = bytes.clone();
    bad_header[4] = 3;
    assert!(decode_hot(&bad_header).is_err());
    let mut truncated = bytes[..bytes.len() - 1].to_vec();
    let crc = crc32fast::hash(&truncated[10..]);
    truncated[6..10].copy_from_slice(&crc.to_le_bytes());
    assert!(decode_hot(&truncated).is_err());
    let tombstone = HotRow { row: None, ..row };
    assert_eq!(
        decode_hot(&encode_hot(&tombstone).unwrap()).unwrap(),
        tombstone
    );
}

#[test]
fn w4_p1b1_hot_stream_reads_legacy_mlay_with_index_and_fallback() {
    let dir = path("p1b1-legacy-hot");
    {
        let db = Database::builder().create(&dir).unwrap();
        let publisher = mvcc::Publisher::open(&db).unwrap();
        let (_, cat) = schema();
        committed(publisher.publish(1, None, None, |tx, _| catalog::create(tx, 1, 2, &cat)));
        let seq = put(&db, 2, 11, None, 9, Some(90));
        let view = publisher.read_view().unwrap();
        let hot = hot_row(&view, 1, 2, 11, seq).unwrap();
        let change_token = token(view.snapshot().column_get(token_key(1, 2)).unwrap()).unwrap();
        drop(view);
        let tx = db.begin_write().unwrap();
        tx.column_put(
            format::row_key(1, 2, &hot.sort_key, 11, seq),
            encode(&hot).unwrap(),
        )
        .unwrap();
        tx.column_delete(meta_key(1, 2, format::TABLE_HOT_INDEX_MARKER, &[]))
            .unwrap();
        tx.commit().unwrap();
        for indexed in [false, true] {
            if indexed {
                let tx = db.begin_write().unwrap();
                tx.column_put(hot_index_key(1, 2, 11), seq.to_be_bytes())
                    .unwrap();
                tx.column_put(
                    meta_key(1, 2, format::TABLE_HOT_INDEX_MARKER, &[]),
                    change_token.to_be_bytes(),
                )
                .unwrap();
                tx.commit().unwrap();
            }
            let view = publisher.read_view().unwrap();
            let budget = crate::batch::lease::Budget::new(1_000_000);
            let cancel = AtomicBool::new(false);
            let mut actual = Vec::new();
            visit_hot_rows(&view, 1, 2, &budget, &cancel, |row, bytes| {
                assert_eq!(bytes, encode(&hot).unwrap().len());
                actual.push(row.clone());
                Ok(true)
            })
            .unwrap();
            assert_eq!(actual, vec![hot.row.clone().unwrap()]);
            assert_eq!(budget.used(), 0);
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn w4_hot_stream_reuses_exact_read_cursors() {
    let dir = path("w4-hot-cursors");
    {
        let db = Database::builder().create(&dir).unwrap();
        let publisher = mvcc::Publisher::open(&db).unwrap();
        let (_, cat) = schema();
        committed(publisher.publish(1, None, None, |tx, _| catalog::create(tx, 1, 2, &cat)));
        let first_seq = put(&db, 2, 1, None, 0, Some(2));
        for n in 2..=8 {
            put(&db, n + 1, n, None, 9 - n as i64, Some(2 * n as i64));
        }
        let budget = crate::batch::lease::Budget::new(1_000_000);
        let cancel = AtomicBool::new(false);
        let view = publisher.read_view().unwrap();
        let marker = meta_key(1, 2, format::TABLE_HOT_INDEX_MARKER, &[]);
        assert!(
            hot_index_enabled(
                view.snapshot().column_get(&marker).unwrap(),
                token(view.snapshot().column_get(token_key(1, 2)).unwrap()).unwrap(),
            )
            .unwrap()
        );
        for (indexed, cursors) in [(true, 3), (false, 2)] {
            if !indexed {
                let tx = db.begin_write().unwrap();
                tx.column_delete(&marker).unwrap();
                tx.commit().unwrap();
            }
            let view = publisher.read_view().unwrap();
            crate::rocks::take_column_borrow_cursor_count();
            let mut rows = Vec::new();
            visit_hot_rows(&view, 1, 2, &budget, &cancel, |row, _| {
                rows.push(row.clone());
                Ok(true)
            })
            .unwrap();
            assert_eq!(
                rows,
                (1..=8)
                    .map(|n| vec![Cell::Int((9 - n) % 8), Cell::Int(2 * n)])
                    .collect::<Vec<_>>()
            );
            assert_eq!(budget.used(), 0);
            assert_eq!(crate::rocks::take_column_borrow_cursor_count(), cursors);
        }
        let first = hot_row(&view, 1, 2, 1, first_seq).unwrap();
        let tx = db.begin_write().unwrap();
        tx.column_delete(format::row_key(1, 2, &first.sort_key, 1, first_seq))
            .unwrap();
        tx.commit().unwrap();
        let corrupt = publisher.read_view().unwrap();
        let err = visit_hot_rows(&corrupt, 1, 2, &budget, &cancel, |_, _| {
            panic!("a missing payload must not return another key in the same namespace")
        })
        .unwrap_err();
        assert_eq!(err.code, 1105);
        assert!(err.fatal);
        assert_eq!(err.message, "storage failure: missing column engine value");
        assert_eq!(budget.used(), 0);
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn row_publisher_preserves_markers_across_layouts_and_aborts_on_corruption() {
    let dir = path("row-publisher-layouts");
    {
        let db = Database::builder().create(&dir).unwrap();
        let publisher = mvcc::Publisher::open(&db).unwrap();
        let (_, cat) = schema();
        let marker = |table| meta_key(1, table, format::TABLE_HOT_INDEX_MARKER, &[]);
        committed(publisher.publish(1, None, None, |tx, _| {
            for table in [2, 3, 4] {
                catalog::create(tx, 1, table, &cat)?;
            }
            tx.column_delete(marker(3))?;
            tx.column_put(marker(4), [0])?;
            Ok(())
        }));
        let initial = publisher.read_view().unwrap();
        let read_token = |view: &mvcc::ReadView<'_>, table| {
            token(view.snapshot().column_get(token_key(1, table)).unwrap()).unwrap()
        };
        let t2 = read_token(&initial, 2);
        let t3 = read_token(&initial, 3);
        let row = |id| RowMutation {
            row_id: id,
            expected: None,
            sort_key: key(id as i64),
            row: Some(vec![Cell::Int(id as i64), Cell::Int(10)]),
        };
        let seq = committed(publisher.publish(2, None, None, |tx, seq| {
            let mut rows = RowPublisher::new(tx, seq);
            for (table, id) in [(2, 1), (2, 2), (3, 3), (3, 4), (2, 5)] {
                rows.apply(1, table, Some(7), row(id))?;
            }
            rows.finish()
        }));
        let view = publisher.read_view().unwrap();
        assert_eq!(read_token(&view, 2), t2 + 3);
        assert_eq!(read_token(&view, 3), t3 + 2);
        assert_eq!(read_token(&initial, 2), t2);
        assert_eq!(
            view.snapshot().column_get(marker(2)).unwrap(),
            Some((t2 + 3).to_be_bytes().to_vec()),
        );
        assert!(view.snapshot().column_get(marker(3)).unwrap().is_none());
        for id in [1, 2, 5] {
            assert_eq!(
                view.snapshot().column_get(hot_index_key(1, 2, id)).unwrap(),
                Some(seq.to_be_bytes().to_vec()),
            );
        }
        for id in [3, 4] {
            assert!(
                view.snapshot()
                    .column_get(hot_index_key(1, 3, id))
                    .unwrap()
                    .is_none()
            );
            assert!(hot_row(&view, 1, 3, id, seq).is_ok());
        }
        assert!(matches!(
            publisher.publish(3, None, None, |tx, seq| {
                let mut rows = RowPublisher::new(tx, seq);
                rows.apply(1, 2, Some(7), row(6))?;
                rows.apply(1, 4, Some(7), row(7))
            }),
            mvcc::CommitOutcome::Rejected(e) if e.to_string().contains("invalid hot index marker")
        ));
        let unchanged = publisher.read_view().unwrap();
        assert_eq!(unchanged.read_seq, seq);
        assert_eq!(read_token(&unchanged, 2), t2 + 3);
        assert!(
            unchanged
                .snapshot()
                .column_get(head_key(1, 2, 6))
                .unwrap()
                .is_none()
        );
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn rocks_seal_object_version_obeys_database_gate() {
    for version in [84, 85] {
        let dir = path("seal-format");
        {
            let db = Database::builder().create(&dir).unwrap();
            let publisher = mvcc::Publisher::open(&db).unwrap();
            let (_, cat) = schema();
            committed(publisher.publish(1, None, None, |tx, _| {
                tx.open_table(crate::storage::FORMAT)?
                    .insert("version", version)?;
                catalog::create(tx, 1, 2, &cat)
            }));
            let seq = put(&db, 2, 1, None, 1, Some(10));
            let view = publisher.read_view().unwrap();
            let candidate = prepare_seal(
                &view,
                1,
                2,
                10,
                &[0],
                &[(1, seq)],
                SealBudget {
                    max_rows: 10,
                    max_bytes: 65536,
                    max_blocks: 10,
                },
            )
            .unwrap();
            let bytes = std::fs::read(
                view.snapshot()
                    .column_object_root()
                    .unwrap()
                    .join("000000000000000a.mobj"),
            )
            .unwrap();
            assert_eq!(&bytes[4..6], if version == 84 { &[1, 0] } else { &[2, 0] });
            drop(candidate);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[test]
fn rocks_gc_protects_unbound_snapshot_roots_and_pending_seals() {
    use crate::kv::ReadableDatabase;
    let dir = path("gc-protection");
    {
        let db = Database::builder().create(&dir).unwrap();
        let publisher = mvcc::Publisher::open(&db).unwrap();
        let (_, cat) = schema();
        committed(publisher.publish(1, None, None, |tx, _| catalog::create(tx, 1, 2, &cat)));
        let a = put(&db, 2, 1, None, 1, Some(10));
        let b = put(&db, 3, 2, None, 2, Some(20));
        let c = put(&db, 4, 3, None, 3, Some(30));
        for (id, row, seq, txn) in [(10, 1, a, 5), (20, 2, b, 6)] {
            let view = publisher.read_view().unwrap();
            let candidate = prepare_seal(
                &view,
                1,
                2,
                id,
                &[0],
                &[(row, seq)],
                SealBudget {
                    max_rows: 10,
                    max_bytes: 65536,
                    max_blocks: 10,
                },
            )
            .unwrap();
            drop(view);
            committed(publish_seal(db.begin_write().unwrap(), txn, 99, candidate));
        }
        let unbound = db.begin_read().unwrap();
        put(&db, 7, 1, Some(a), 1, None);
        let view = publisher.read_view().unwrap();
        let directory = catalog::catalog_snapshot(view.snapshot(), 1, 2).unwrap();
        let generation = directory.generation;
        let cat = directory.schema.clone();
        let mut blocks = directory.block_pages().next_page(10).unwrap();
        blocks.retain(|block| block.block_id != 10);
        drop(view);
        committed(publisher.publish(8, None, None, |tx, _| {
            catalog::publish(tx, 1, 2, generation, &cat, &blocks)
        }));
        let view = publisher.read_view().unwrap();
        let pending = prepare_seal(
            &view,
            1,
            2,
            30,
            &[0],
            &[(3, c)],
            SealBudget {
                max_rows: 10,
                max_bytes: 65536,
                max_blocks: 10,
            },
        )
        .unwrap();
        let root = view.snapshot().column_object_root().unwrap().to_path_buf();
        let objects = super::super::column_objects::ColumnObjects::open(&root).unwrap();
        let orphan = format::encode_column(&Kind::Int, 1, &[Cell::Int(1)])
            .unwrap()
            .bytes;
        objects.persist(40, &[(40, 2, &orphan)], 4096).unwrap();
        std::fs::write(root.join("other.tmp"), b"keep").unwrap();
        drop(view);
        assert_eq!(
            catalog::try_reclaim_unreachable_objects(&db)
                .unwrap_err()
                .kind(),
            io::ErrorKind::WouldBlock
        );
        let old = mvcc::ReadView::borrow_snapshot(&unbound).unwrap();
        assert_eq!(rows(&old, &schema().0).len(), 3);
        drop(old);
        drop(unbound);
        let tx = db.begin_write().unwrap();
        catalog::retain(
            &tx,
            1,
            2,
            "hold",
            catalog::RetentionRoot {
                kind: catalog::RootKind::NamedSnapshot,
                read_seq: 0,
            },
        )
        .unwrap();
        tx.commit().unwrap();
        assert_eq!(
            catalog::try_reclaim_unreachable_objects(&db)
                .unwrap_err()
                .kind(),
            io::ErrorKind::WouldBlock
        );
        let tx = db.begin_write().unwrap();
        catalog::release(&tx, 1, 2, catalog::RootKind::NamedSnapshot, "hold").unwrap();
        tx.commit().unwrap();
        // A damaged object marker must not make a live MREF appear inline.
        let marker = meta_key(1, 2, 8, &20u64.to_be_bytes());
        let tx = db.begin_write().unwrap();
        tx.column_delete(&marker).unwrap();
        tx.commit().unwrap();
        assert!(catalog::try_reclaim_unreachable_objects(&db).is_err());
        assert!(root.join("0000000000000028.mobj").exists());
        let tx = db.begin_write().unwrap();
        tx.column_put(&marker, [1]).unwrap();
        tx.commit().unwrap();
        db.fail_next_column_gc_sync();
        assert!(catalog::try_reclaim_unreachable_objects(&db).is_err());
        assert!(root.join("0000000000000028.mobj").exists());
        assert_eq!(catalog::try_reclaim_unreachable_objects(&db).unwrap(), 2);
        assert!(!root.join("000000000000000a.mobj").exists());
        assert!(!root.join("0000000000000028.mobj").exists());
        assert!(root.join("0000000000000014.mobj").exists());
        assert!(root.join("000000000000001e.mobj").exists());
        assert!(root.join("other.tmp").exists());
        drop(pending);
        assert_eq!(catalog::try_reclaim_unreachable_objects(&db).unwrap(), 1);
    }
    {
        let db = Database::builder().open(&dir).unwrap();
        let publisher = mvcc::Publisher::open(&db).unwrap();
        let view = publisher.read_view().unwrap();
        assert_eq!(rows(&view, &schema().0).len(), 2);
        catalog::inspect_table(view.snapshot(), 1, 2, 10, 65536).unwrap();
        drop(view);
        put(&db, 9, 4, None, 4, Some(40));
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn rocks_legacy_table_without_hot_marker_remains_readable_after_reopen() {
    let dir = path("legacy-hot-index");
    {
        let db = Database::builder().create(&dir).unwrap();
        let publisher = mvcc::Publisher::open(&db).unwrap();
        let (_, cat) = schema();
        committed(publisher.publish(1, None, None, |tx, _| {
            catalog::create(tx, 1, 2, &cat)?;
            tx.column_delete(meta_key(1, 2, format::TABLE_HOT_INDEX_MARKER, &[]))
        }));
        put(&db, 2, 1, None, 1, Some(10));
        let view = publisher.read_view().unwrap();
        assert_eq!(
            rows(&view, &schema().0),
            vec![vec![Cell::Int(1), Cell::Int(10)]]
        );
    }
    {
        let db = Database::builder().open(&dir).unwrap();
        let publisher = mvcc::Publisher::open(&db).unwrap();
        let view = publisher.read_view().unwrap();
        assert_eq!(
            rows(&view, &schema().0),
            vec![vec![Cell::Int(1), Cell::Int(10)]]
        );
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn rocks_old_writer_invalidates_hot_index_and_scans_history() {
    let dir = path("old-writer-index");
    {
        let db = Database::builder().create(&dir).unwrap();
        let publisher = mvcc::Publisher::open(&db).unwrap();
        let (_, cat) = schema();
        committed(publisher.publish(1, None, None, |tx, _| catalog::create(tx, 1, 2, &cat)));
        put(&db, 2, 1, None, 1, Some(10));
        let marker = meta_key(1, 2, format::TABLE_HOT_INDEX_MARKER, &[]);
        committed(publisher.publish(3, None, None, |tx, seq| {
            let old_marker = tx.column_get(&marker)?.unwrap();
            commit_row(
                tx,
                1,
                2,
                Some(7),
                seq,
                RowMutation {
                    row_id: 2,
                    expected: None,
                    sort_key: key(2),
                    row: Some(vec![Cell::Int(2), Cell::Int(20)]),
                },
            )?;
            tx.column_delete(hot_index_key(1, 2, 2))?;
            tx.column_put(&marker, old_marker)
        }));
        put(&db, 4, 3, None, 3, Some(30));
        let view = publisher.read_view().unwrap();
        assert_eq!(rows(&view, &schema().0).len(), 3);
        assert_eq!(scan_inputs(&view, 1, 2, 10, 65536).unwrap().deltas.len(), 3);
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn rocks_object_root_selects_new_and_existing_legacy_on_reopen() {
    for legacy in [false, true] {
        let dir = path(if legacy { "root-legacy" } else { "root-new" });
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("mors.rocks");
        {
            let db = Database::builder().create(&db_path).unwrap();
            if legacy {
                std::fs::create_dir(db_path.join("column-objects")).unwrap();
            }
            drop(db);
        }
        let expected = if legacy {
            db_path.join("column-objects")
        } else {
            dir.join("column-objects")
        };
        for _ in 0..2 {
            let db = Database::builder().open(&db_path).unwrap();
            let view = mvcc::Publisher::open(&db).unwrap().read_view().unwrap();
            assert_eq!(
                view.snapshot().create_column_object_root().unwrap(),
                expected
            );
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[test]
fn rocks_cold_positions_do_not_consume_hot_scan_budget() {
    let dir = path("cold-budget");
    {
        let db = Database::builder().create(&dir).unwrap();
        let publisher = mvcc::Publisher::open(&db).unwrap();
        let (_, cat) = schema();
        committed(publisher.publish(1, None, None, |tx, _| catalog::create(tx, 1, 2, &cat)));
        let seq = committed(publisher.publish(2, None, None, |tx, seq| {
            for id in 1..=512 {
                commit_row(
                    tx,
                    1,
                    2,
                    Some(7),
                    seq,
                    RowMutation {
                        row_id: id,
                        expected: None,
                        sort_key: key(id as i64),
                        row: Some(vec![Cell::Int(id as i64), Cell::Int(100)]),
                    },
                )?;
            }
            Ok(())
        }));
        let old = publisher.read_view().unwrap();
        for block in 0..8 {
            let ids: Vec<_> = (1 + block * 64..=64 + block * 64)
                .map(|id| (id, seq))
                .collect();
            let current = publisher.read_view().unwrap();
            let candidate = prepare_seal(
                &current,
                1,
                2,
                10 + block,
                &[0],
                &ids,
                SealBudget {
                    max_rows: 64,
                    max_bytes: 8_000_000,
                    max_blocks: 10,
                },
            )
            .unwrap();
            committed(publish_seal(
                db.begin_write().unwrap(),
                3 + block,
                99,
                candidate,
            ));
        }
        let view = publisher.read_view().unwrap();
        assert!(scan_inputs(&old, 1, 2, 1, 10000).is_err());
        assert!(
            scan_inputs(&view, 1, 2, 1, 10000)
                .unwrap()
                .deltas
                .is_empty()
        );
        let prefix = format::table_prefix(format::KeyKind::RowPosition, 1, 2);
        assert_eq!(page_all(&view, &prefix, 600, 1_000_000).unwrap().len(), 512);
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn rocks_seal_rejects_selected_row_deleted_after_preparation() {
    let dir = path("seal-delete-conflict");
    {
        let db = Database::builder().create(&dir).unwrap();
        let publisher = mvcc::Publisher::open(&db).unwrap();
        let (_, cat) = schema();
        committed(publisher.publish(1, None, None, |tx, _| catalog::create(tx, 1, 2, &cat)));
        let seq = put(&db, 2, 1, None, 1, Some(10));
        let old = publisher.read_view().unwrap();
        let candidate = prepare_seal(
            &old,
            1,
            2,
            10,
            &[0],
            &[(1, seq)],
            SealBudget {
                max_rows: 1,
                max_bytes: 65536,
                max_blocks: 10,
            },
        )
        .unwrap();
        put(&db, 3, 1, Some(seq), 1, None);
        assert!(matches!(
            publish_seal(db.begin_write().unwrap(), 4, 99, candidate),
            mvcc::CommitOutcome::Rejected(_)
        ));
        let current = publisher.read_view().unwrap();
        assert!(rows(&current, &schema().0).is_empty());
        assert_eq!(
            rows(&old, &schema().0),
            vec![vec![Cell::Int(1), Cell::Int(10)]]
        );
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn w4_p1f1_rocks_hot_candidate_pages_exclude_deleted_and_historical_versions() {
    let dir = path("hot-candidate-pages");
    {
        let db = Database::builder().create(&dir).unwrap();
        let publisher = mvcc::Publisher::open(&db).unwrap();
        let (_, cat) = schema();
        committed(publisher.publish(1, None, None, |tx, _| catalog::create(tx, 1, 2, &cat)));
        let first = put(&db, 2, 1, None, 1, Some(10));
        let deleted = put(&db, 3, 2, None, 2, Some(20));
        let last = put(&db, 4, 3, None, 3, Some(30));
        let updated = put(&db, 5, 1, Some(first), 1, Some(11));
        put(&db, 6, 2, Some(deleted), 2, None);
        for legacy in [false, true] {
            if legacy {
                let tx = db.begin_write().unwrap();
                tx.column_delete(meta_key(1, 2, format::TABLE_HOT_INDEX_MARKER, &[]))
                    .unwrap();
                tx.commit().unwrap();
            }
            let view = publisher.read_view().unwrap();
            let first_size = hot_row_with_bytes(&view, 1, 2, 1, updated).unwrap().1;
            let last_size = hot_row_with_bytes(&view, 1, 2, 3, last).unwrap().1;
            let consumed = std::cell::Cell::new(0);
            let first_page = select_hot_candidates_observed(
                &view,
                1,
                2,
                None,
                1024,
                first_size.max(last_size),
                Some(&consumed),
            )
            .unwrap();
            assert_eq!(first_page.rows, vec![(1, updated)]);
            assert_eq!(consumed.get(), (first_size + last_size) as u64);
            let second_page = select_hot_candidates_observed(
                &view,
                1,
                2,
                first_page.next.as_deref(),
                1024,
                first_size.max(last_size),
                Some(&consumed),
            )
            .unwrap();
            assert_eq!(second_page.rows, vec![(3, last)]);
            assert_eq!(consumed.get(), (first_size + 2 * last_size) as u64);
            let mut cursor = None;
            let mut found = Vec::new();
            loop {
                let page = select_hot_candidates(&view, 1, 2, cursor.as_deref(), 1, 65536).unwrap();
                found.extend(page.rows);
                cursor = page.next;
                if cursor.is_none() {
                    break;
                }
            }
            assert_eq!(found, vec![(1, updated), (3, last)]);
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn streamed_hot_scan_reads_each_live_payload_once() {
    let dir = path("stream-hot-once");
    {
        let db = Database::builder().create(&dir).unwrap();
        let publisher = mvcc::Publisher::open(&db).unwrap();
        let (_, cat) = schema();
        committed(publisher.publish(1, None, None, |tx, _| catalog::create(tx, 1, 2, &cat)));
        let seq = put(&db, 2, 1, None, 1, Some(10));
        let other = put(&db, 3, 2, None, 2, Some(20));
        let prior_view = publisher.read_view().unwrap();
        let updated = put(&db, 4, 1, Some(seq), 1, Some(11));
        put(&db, 5, 2, Some(other), 2, None);
        let cancel = AtomicBool::new(false);
        let scan = |view: &mvcc::ReadView<'_>, ids: &[(u64, u64)]| {
            let candidate = std::cell::Cell::new(0u64);
            let delivery = std::cell::Cell::new(0u64);
            let expected = ids
                .iter()
                .map(|&(id, seq)| {
                    let (hot, bytes) = hot_row_with_bytes(view, 1, 2, id, seq).unwrap();
                    (id, seq, hot.row.unwrap(), bytes)
                })
                .collect::<Vec<_>>();
            let mut actual = Vec::new();
            TEST_HOT_PAYLOAD_READS.with(|reads| reads.set(0));
            super::super::for_each_column_hot_observed(
                view,
                1,
                2,
                &cancel,
                65_536,
                Some((&candidate, &delivery)),
                |id, seq, row, bytes| {
                    actual.push((id, seq, row, bytes));
                    Ok(true)
                },
            )
            .unwrap();
            assert_eq!(actual, expected);
            assert_eq!(
                candidate.get() as usize,
                actual.iter().map(|row| row.3).sum::<usize>()
            );
            assert_eq!(
                TEST_HOT_PAYLOAD_READS.with(|reads| reads.get()),
                actual.len()
            );
            assert_eq!(
                delivery.get(),
                0,
                "streamed delivery must reuse the payload already read"
            );
        };
        scan(&prior_view, &[(1, seq), (2, other)]);
        TEST_HOT_PAYLOAD_READS.with(|reads| reads.set(0));
        let mut first = None;
        super::super::for_each_column_hot_observed(
            &prior_view,
            1,
            2,
            &cancel,
            65_536,
            None,
            |id, seq, _, _| {
                first = Some((id, seq));
                Ok(false)
            },
        )
        .unwrap();
        assert_eq!(first, Some((1, seq)));
        assert_eq!(TEST_HOT_PAYLOAD_READS.with(|reads| reads.get()), 1);
        scan(&publisher.read_view().unwrap(), &[(1, updated)]);
        let tx = db.begin_write().unwrap();
        tx.column_delete(meta_key(1, 2, format::TABLE_HOT_INDEX_MARKER, &[]))
            .unwrap();
        tx.commit().unwrap();
        scan(&publisher.read_view().unwrap(), &[(1, updated)]);
    }
    std::fs::remove_dir_all(dir).unwrap();
}

fn compact_budget() -> SealBudget {
    SealBudget {
        max_rows: 100,
        max_bytes: 1024 * 1024,
        max_blocks: 100,
    }
}
fn make_small_blocks(db: &Database, publisher: &mvcc::Publisher<'_>) -> Vec<u64> {
    let mut seqs = Vec::new();
    for id in 1..=3 {
        let seq = put(db, 10 + id, id, None, id as i64, Some(id as i64 * 10));
        seqs.push(seq);
        let view = publisher.read_view().unwrap();
        let candidate =
            prepare_seal(&view, 1, 2, 20 + id, &[0], &[(id, seq)], compact_budget()).unwrap();
        drop(view);
        committed(publish_seal(
            db.begin_write().unwrap(),
            20 + id,
            2,
            candidate,
        ));
    }
    seqs
}
#[test]
fn legacy_named_root_allows_seal_and_compact() {
    for version in 84..=87 {
        let dir = path(&format!("legacy-root-moves-{version}"));
        {
            let db = Database::builder().create(&dir).unwrap();
            let publisher = mvcc::Publisher::open(&db).unwrap();
            let tx = db.begin_write().unwrap();
            tx.open_table(crate::storage::FORMAT)
                .unwrap()
                .insert("version", version)
                .unwrap();
            tx.commit().unwrap();
            let (_, cat) = schema();
            committed(publisher.publish(1, None, None, |tx, _| catalog::create(tx, 1, 2, &cat)));
            make_small_blocks(&db, &publisher);
            let seq = put(&db, 32, 5, None, 5, Some(50));
            let tx = db.begin_write().unwrap();
            assert_eq!(
                tx.open_table(crate::storage::FORMAT)
                    .unwrap()
                    .get("version")
                    .unwrap()
                    .unwrap()
                    .value(),
                version
            );
            catalog::retain(
                &tx,
                1,
                2,
                "legacy",
                catalog::RetentionRoot {
                    kind: catalog::RootKind::NamedSnapshot,
                    read_seq: 0,
                },
            )
            .unwrap();
            tx.commit().unwrap();
            let view = publisher.read_view().unwrap();
            let candidate =
                prepare_seal(&view, 1, 2, 50, &[0], &[(5, seq)], compact_budget()).unwrap();
            drop(view);
            committed(publish_seal(db.begin_write().unwrap(), 51, 2, candidate));
            let view = publisher.read_view().unwrap();
            let candidate = prepare_compact(&view, 1, 2, 52, 2, compact_budget())
                .unwrap()
                .unwrap();
            drop(view);
            committed(publish_compact(db.begin_write().unwrap(), 53, candidate));
            let tx = db.begin_read().unwrap();
            assert_eq!(
                tx.open_table(crate::storage::FORMAT)
                    .unwrap()
                    .get("version")
                    .unwrap()
                    .unwrap()
                    .value(),
                version
            );
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}
#[test]
fn point_directory_get_is_constant_for_cold_blocks() {
    let dir = path("point-directory-get");
    {
        let db = Database::builder().create(&dir).unwrap();
        let publisher = mvcc::Publisher::open(&db).unwrap();
        let (_, cat) = schema();
        committed(publisher.publish(1, None, None, |tx, _| catalog::create(tx, 1, 2, &cat)));
        let seqs = make_small_blocks(&db, &publisher);
        let hot = put(&db, 30, 4, None, 4, Some(40));
        let view = publisher.read_view().unwrap();
        let directory = catalog::catalog_snapshot(view.snapshot(), 1, 2).unwrap();
        catalog::BLOCK_READ_TRACE.with(|trace| trace.set((0, 0)));
        let mut pages = directory.block_pages();
        loop {
            if pages
                .next_page(1)
                .unwrap()
                .into_iter()
                .next()
                .unwrap()
                .block_id
                == 23
            {
                break;
            }
        }
        assert_eq!(catalog::BLOCK_READ_TRACE.with(|trace| trace.get()), (0, 3));
        for id in [1, 3] {
            catalog::BLOCK_READ_TRACE.with(|trace| trace.set((0, 0)));
            POINT_COLUMN_TRACE.with(|trace| trace.borrow_mut().clear());
            let (row, seq) = lookup(&view, 1, 2, 7, &key(id), 20, 65536)
                .unwrap()
                .unwrap();
            assert_eq!(row, id as u64);
            assert_eq!(seq, seqs[(id - 1) as usize]);
            assert_eq!(
                read_version_projected(&view, 1, 2, row, seq, 65536, Some(&[false, true])).unwrap(),
                Some(vec![Cell::Null, Cell::Int(id * 10)])
            );
            assert_eq!(catalog::BLOCK_READ_TRACE.with(|trace| trace.get()), (1, 0));
            POINT_COLUMN_TRACE.with(|trace| {
                assert_eq!(
                    &*trace.borrow(),
                    &[format::ROW_ID_COLUMN, format::BEGIN_SEQ_COLUMN, 3]
                )
            });
        }
        catalog::BLOCK_READ_TRACE.with(|trace| trace.set((0, 0)));
        assert_eq!(lookup(&view, 1, 2, 7, &key(99), 20, 65536).unwrap(), None);
        assert_eq!(
            read_version_projected(&view, 1, 2, 4, hot, 65536, Some(&[false, true])).unwrap(),
            Some(vec![Cell::Int(4), Cell::Int(40)])
        );
        assert_eq!(catalog::BLOCK_READ_TRACE.with(|trace| trace.get()), (0, 0));
        drop(view);
        put(&db, 31, 3, Some(seqs[2]), 3, None);
        let current = publisher.read_view().unwrap();
        assert_eq!(lookup(&current, 1, 2, 7, &key(3), 20, 65536).unwrap(), None);
        drop(current);
        let tx = db.begin_write().unwrap();
        tx.column_put(
            format::row_position_key(1, 2, 1, seqs[0]),
            encode(&Position::Block {
                block: 22,
                offset: 0,
            })
            .unwrap(),
        )
        .unwrap();
        tx.commit().unwrap();
        let damaged = publisher.read_view().unwrap();
        assert_eq!(
            read_version_projected(&damaged, 1, 2, 1, seqs[0], 65536, Some(&[false, true]))
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn rocks_compact_conflict_snapshot_gc_and_reopen() {
    let dir = path("compact-snapshot");
    {
        let db = Database::builder().create(&dir).unwrap();
        let publisher = mvcc::Publisher::open(&db).unwrap();
        let (mut sql_schema, cat) = schema();
        sql_schema.id = Some(2);
        committed(publisher.publish(1, None, None, |tx, _| {
            catalog::create(tx, 1, 2, &cat)?;
            tx.column_put(catalog::layout_key(1, 2), [1])?;
            tx.open_table(crate::storage::FORMAT)?
                .insert("version", 85)?;
            let schema_json = serde_json::to_vec(&sql_schema).map_err(io::Error::other)?;
            tx.open_table(crate::storage::CATALOG)?
                .insert("\u{1}0000000000000001/default.t", schema_json.as_slice())?;
            Ok(())
        }));
        let seqs = make_small_blocks(&db, &publisher);
        let view = publisher.read_view().unwrap();
        let stale = prepare_compact(&view, 1, 2, 40, 3, compact_budget())
            .unwrap()
            .unwrap();
        drop(view);
        put(&db, 50, 1, Some(seqs[0]), 1, Some(11));
        assert!(matches!(
            publish_compact(db.begin_write().unwrap(), 51, stale),
            mvcc::CommitOutcome::Rejected(_)
        ));
        put(&db, 52, 2, Some(seqs[1]), 2, None);
        let old = publisher.read_view().unwrap();
        let before = rows(&old, &schema().0);
        let object_root = old.snapshot().column_object_root().unwrap().to_path_buf();
        let candidate = prepare_compact(&old, 1, 2, 41, 3, compact_budget())
            .unwrap()
            .unwrap();
        assert_eq!(candidate.rows.len(), 1);
        committed(publish_compact(db.begin_write().unwrap(), 53, candidate));
        let current = publisher.read_view().unwrap();
        assert_eq!(
            catalog::catalog_snapshot(current.snapshot(), 1, 2)
                .unwrap()
                .block_count,
            1
        );
        assert_eq!(rows(&current, &schema().0), before);
        assert_eq!(rows(&old, &schema().0), before);
        let current_seq = current.read_seq;
        let current_generation = catalog::catalog_snapshot(current.snapshot(), 1, 2)
            .unwrap()
            .generation;
        let old_seq = old.read_seq;
        catalog::BLOCK_READ_TRACE.with(|trace| trace.set((0, 0)));
        assert_eq!(
            read_version_projected(&old, 1, 2, 3, seqs[2], 65536, Some(&[false, true])).unwrap(),
            Some(vec![Cell::Null, Cell::Int(30)])
        );
        assert_eq!(catalog::BLOCK_READ_TRACE.with(|trace| trace.get()), (1, 0));
        drop(current);
        let tx = db.begin_write().unwrap();
        assert!(catalog::pin_generation(&tx, 1, 2, 77, old_seq).is_err());
        assert_eq!(
            catalog::pin_generation(&tx, 1, 2, 77, current_seq)
                .unwrap()
                .generation,
            current_generation
        );
        drop(tx);
        assert_eq!(
            catalog::try_reclaim_unreachable_objects(&db)
                .unwrap_err()
                .kind(),
            io::ErrorKind::WouldBlock
        );
        for id in 21..=23 {
            assert!(object_root.join(format!("{id:016x}.mobj")).exists());
        }
        drop(old);
        assert!(catalog::try_reclaim_unreachable_objects(&db).unwrap() >= 3);
        for id in 21..=23 {
            assert!(!object_root.join(format!("{id:016x}.mobj")).exists());
        }
    }
    {
        let db = Database::builder().create(&dir).unwrap();
        let publisher = mvcc::Publisher::open(&db).unwrap();
        assert_eq!(
            rows(&publisher.read_view().unwrap(), &schema().0),
            vec![
                vec![Cell::Int(1), Cell::Int(11)],
                vec![Cell::Int(3), Cell::Int(30)]
            ]
        );
        let view = publisher.read_view().unwrap();
        let (id, seq) = lookup(&view, 1, 2, 7, &key(3), 20, 65536).unwrap().unwrap();
        assert_eq!(
            read_version_projected(&view, 1, 2, id, seq, 65536, Some(&[false, true])).unwrap(),
            Some(vec![Cell::Null, Cell::Int(30)])
        );
        let tx = db.begin_write().unwrap();
        catalog::inspect_sql_catalog(&tx, 85).unwrap();
    }
    std::fs::remove_dir_all(dir).unwrap();
}
#[test]
fn rocks_compact_all_dead_unlinks_without_new_object() {
    let dir = path("compact-empty");
    {
        let db = Database::builder().create(&dir).unwrap();
        let publisher = mvcc::Publisher::open(&db).unwrap();
        let (_, cat) = schema();
        committed(publisher.publish(1, None, None, |tx, _| catalog::create(tx, 1, 2, &cat)));
        let seqs = make_small_blocks(&db, &publisher);
        for id in 1..=3 {
            put(
                &db,
                30 + id,
                id,
                Some(seqs[(id - 1) as usize]),
                id as i64,
                None,
            );
        }
        let view = publisher.read_view().unwrap();
        let root = view.snapshot().column_object_root().unwrap().to_path_buf();
        let candidate = prepare_compact(&view, 1, 2, 41, 3, compact_budget())
            .unwrap()
            .unwrap();
        assert!(candidate.output.is_none());
        assert!(!root.join("0000000000000029.mobj").exists());
        drop(view);
        committed(publish_compact(db.begin_write().unwrap(), 42, candidate));
        let current = publisher.read_view().unwrap();
        assert_eq!(
            catalog::catalog_snapshot(current.snapshot(), 1, 2)
                .unwrap()
                .block_count,
            0
        );
        assert!(rows(&current, &schema().0).is_empty());
        drop(current);
        assert_eq!(catalog::try_reclaim_unreachable_objects(&db).unwrap(), 3);
        for id in 21..=23 {
            assert!(!root.join(format!("{id:016x}.mobj")).exists());
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}

fn key(n: i64) -> Vec<u8> {
    format::sort_key(&[Kind::Int], &[Cell::Int(n)]).unwrap()
}
fn schema() -> (Schema, catalog::SchemaVersion) {
    let fields: Vec<Field> = ["id", "v"]
        .into_iter()
        .map(|name| {
            serde_json::from_value(serde_json::json!({"name":name,"kind":"Int","nullable":false}))
                .unwrap()
        })
        .collect();
    let schema: Schema =
        serde_json::from_value(serde_json::json!({"fields":fields,"primary":[0]})).unwrap();
    let cat = catalog::SchemaVersion::new(1, schema.fields.clone(), vec![]).unwrap();
    (schema, cat)
}
fn committed(outcome: mvcc::CommitOutcome) -> u64 {
    match outcome {
        mvcc::CommitOutcome::Committed(seq) => seq,
        mvcc::CommitOutcome::Rejected(e) | mvcc::CommitOutcome::Unknown(e) => panic!("{e}"),
    }
}
fn path(label: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "mors-layout-{label}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}
fn put(
    db: &Database,
    txn_id: u64,
    row_id: u64,
    expected: Option<u64>,
    k: i64,
    value: Option<i64>,
) -> u64 {
    let tx = db.begin_write().unwrap();
    committed(mvcc::Publisher::publish_in(
        tx,
        txn_id,
        None,
        None,
        |tx, seq| {
            commit_row(
                tx,
                1,
                2,
                Some(7),
                seq,
                RowMutation {
                    row_id,
                    expected,
                    sort_key: key(k),
                    row: value.map(|v| vec![Cell::Int(k), Cell::Int(v)]),
                },
            )
        },
    ))
}

#[test]
fn historical_wide_hot_key_reserves_decode_and_physical_key() {
    let dir = path("wide-position-budget");
    {
        let db = Database::builder().create(&dir).unwrap();
        let publisher = mvcc::Publisher::open(&db).unwrap();
        let field: Field = serde_json::from_value(serde_json::json!({
            "name":"id", "kind":{"Varbinary":32732}, "nullable":false
        }))
        .unwrap();
        let cat = catalog::SchemaVersion::new(1, vec![field], vec![]).unwrap();
        committed(publisher.publish(1, None, None, |tx, _| catalog::create(tx, 1, 2, &cat)));
        let cell = Cell::Binary(vec![1; 32732]);
        let sort_key =
            format::sort_key(&[Kind::Varbinary(32732)], std::slice::from_ref(&cell)).unwrap();
        let tx = db.begin_write().unwrap();
        let seq = committed(mvcc::Publisher::publish_in(tx, 2, None, None, |tx, seq| {
            commit_row(
                tx,
                1,
                2,
                Some(7),
                seq,
                RowMutation {
                    row_id: 1,
                    expected: None,
                    sort_key: sort_key.clone(),
                    row: Some(vec![cell.clone()]),
                },
            )
        }));
        let view = publisher.read_view().unwrap();
        let read_seq = view.read_seq;
        let generation = catalog::catalog_snapshot(view.snapshot(), 1, 2)
            .unwrap()
            .generation;
        let logical = format::row_key(1, 2, &sort_key, 1, seq);
        assert_eq!(logical.len(), 32769);
        let raw = view
            .snapshot()
            .column_get(format::row_position_key(1, 2, 1, seq))
            .unwrap()
            .unwrap();
        let Position::Hot { key: decoded } = decode(&raw).unwrap() else {
            panic!("expected hot")
        };
        assert_eq!(decoded.capacity(), 65536);
        let cancel = AtomicBool::new(false);
        let mut used = 0;
        crate::rocks::column_copy_trace(true);
        let error = for_each_hot_at(
            &view,
            1,
            2,
            read_seq,
            generation,
            POSITION_KEY_SCRATCH + 4 * raw.len() - 1,
            &mut used,
            &cancel,
            None,
            |_, _| panic!("unexpected row"),
        )
        .unwrap_err();
        assert!(
            error
                .get_ref()
                .unwrap()
                .is::<crate::types::GenerationBudgetExceeded>()
        );
        assert_eq!(crate::rocks::column_copy_trace(true), (1, 0));
        let physical = crate::rocks::ReadTransaction::column_physical_key_bytes(&logical).unwrap();
        crate::rocks::column_hot_key_trace(true);
        let error =
            read_hot_key_with_expansion(&view, 1, 2, 1, seq, logical.clone(), physical - 1, 64)
                .unwrap_err();
        assert!(
            error
                .get_ref()
                .unwrap()
                .is::<crate::types::GenerationBudgetExceeded>()
        );
        assert_eq!(crate::rocks::column_hot_key_trace(true), 0);
        let mut seen = 0;
        for_each_hot_at(
            &view,
            1,
            2,
            read_seq,
            generation,
            16 * 1024 * 1024,
            &mut used,
            &cancel,
            None,
            |row, scratch| {
                assert_eq!(*scratch, POSITION_KEY_SCRATCH + row.sort_key.capacity());
                assert_eq!(row.row, Some(vec![cell.clone()]));
                seen += 1;
                Ok(false)
            },
        )
        .unwrap();
        assert_eq!(seen, 1);
        drop(view);
        let tx = db.begin_write().unwrap();
        let pin = catalog::pin_generation(&tx, 1, 2, 77, read_seq).unwrap();
        catalog::retain_named(
            &tx,
            1,
            2,
            77,
            catalog::NamedSnapshotRoot {
                read_seq,
                pinned: pin,
                private_row_count: 0,
                private_overlay_count: 0,
                private_digest: [0; 32],
            },
        )
        .unwrap();
        tx.commit().unwrap();
        let view = publisher.read_view().unwrap();
        let candidate = prepare_seal(&view, 1, 2, 50, &[0], &[(1, seq)], compact_budget()).unwrap();
        drop(view);
        committed(publish_seal(db.begin_write().unwrap(), 51, 2, candidate));
        let view = publisher.read_view().unwrap();
        let before_key = format::position_before_key(1, 2, 1, seq, generation + 1);
        let before = view.snapshot().column_get(&before_key).unwrap().unwrap();
        let mut used = 0;
        crate::rocks::column_copy_trace(true);
        let error = position_before_at(
            &view,
            1,
            2,
            1,
            seq,
            generation,
            Some((
                &cancel,
                None,
                &mut used,
                POSITION_KEY_SCRATCH + 4 * before.len() - 1,
            )),
        )
        .unwrap_err();
        assert!(
            error
                .get_ref()
                .unwrap()
                .is::<crate::types::GenerationBudgetExceeded>()
        );
        assert_eq!(crate::rocks::column_copy_trace(true), (1, 0));
        let mut seen = 0;
        for_each_hot_at(
            &view,
            1,
            2,
            read_seq,
            generation,
            16 * 1024 * 1024,
            &mut used,
            &cancel,
            None,
            |row, scratch| {
                assert_eq!(*scratch, POSITION_KEY_SCRATCH + row.sort_key.capacity());
                assert_eq!(row.row, Some(vec![cell.clone()]));
                seen += 1;
                Ok(false)
            },
        )
        .unwrap();
        assert_eq!(seen, 1);
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn historical_position_copy_reserves_keys_and_decode_before_read() {
    let dir = path("position-copy-budget");
    {
        let db = Database::builder().create(&dir).unwrap();
        let publisher = mvcc::Publisher::open(&db).unwrap();
        let (_, cat) = schema();
        committed(publisher.publish(1, None, None, |tx, _| catalog::create(tx, 1, 2, &cat)));
        let seq = put(&db, 2, 1, None, 1, Some(10));
        let before_key = format::position_before_key(1, 2, 1, seq, 2);
        let position = Position::Hot {
            key: format::row_key(1, 2, &key(1), 1, seq),
        };
        let before = catalog::encode_position_before(&before_key, position).unwrap();
        let tx = db.begin_write().unwrap();
        tx.column_put(before_key, before.clone()).unwrap();
        tx.commit().unwrap();
        let view = publisher.read_view().unwrap();
        let position_value = view
            .snapshot()
            .column_get(format::row_position_key(1, 2, 1, seq))
            .unwrap()
            .unwrap();
        let cancel = AtomicBool::new(false);
        crate::rocks::column_copy_trace(true);
        let mut used = 0;
        let budget = 34 + position_value.len();
        assert!(budget < POSITION_KEY_SCRATCH);
        let error = for_each_hot_at(
            &view,
            1,
            2,
            view.read_seq,
            0,
            budget,
            &mut used,
            &cancel,
            None,
            |_, _| panic!("unexpected row"),
        )
        .unwrap_err();
        assert!(
            error
                .get_ref()
                .unwrap()
                .is::<crate::types::GenerationBudgetExceeded>()
        );
        assert_eq!(crate::rocks::column_copy_trace(true), (0, 0));

        let budget = POSITION_KEY_SCRATCH + 2 * position_value.len() - 1;
        let error = for_each_hot_at(
            &view,
            1,
            2,
            view.read_seq,
            0,
            budget,
            &mut used,
            &cancel,
            None,
            |_, _| panic!("unexpected row"),
        )
        .unwrap_err();
        assert!(
            error
                .get_ref()
                .unwrap()
                .is::<crate::types::GenerationBudgetExceeded>()
        );
        assert_eq!(crate::rocks::column_copy_trace(true), (1, 0));

        let cancelled = AtomicBool::new(true);
        let error = for_each_hot_at(
            &view,
            1,
            2,
            view.read_seq,
            0,
            0,
            &mut used,
            &cancelled,
            None,
            |_, _| panic!("unexpected row"),
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Interrupted);
        let error = position_before_at(
            &view,
            1,
            2,
            1,
            seq,
            0,
            Some((&cancelled, None, &mut used, 0)),
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Interrupted);
        assert_eq!(crate::rocks::column_copy_trace(true), (0, 0));

        let mut used = 0;
        let budget = POSITION_KEY_SCRATCH + 2 * before.len() - 1;
        let error = position_before_at(
            &view,
            1,
            2,
            1,
            seq,
            0,
            Some((&cancel, None, &mut used, budget)),
        )
        .unwrap_err();
        assert!(
            error
                .get_ref()
                .unwrap()
                .is::<crate::types::GenerationBudgetExceeded>()
        );
        assert_eq!(crate::rocks::column_copy_trace(true), (1, 0));
        assert!(
            position_before_at(
                &view,
                1,
                2,
                1,
                seq,
                0,
                Some((&cancel, None, &mut used, 8192))
            )
            .unwrap()
            .is_some()
        );
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn rocks_paired_staged_hot_updates_publish_ordered_mvcc() {
    use std::sync::atomic::AtomicBool;
    let dir = path("paired-staged-hot");
    {
        let db = Database::builder().create(&dir).unwrap();
        let publisher = mvcc::Publisher::open(&db).unwrap();
        let (mut sql_schema, cat) = schema();
        sql_schema.id = Some(2);
        sql_schema.primary_id = Some(7);
        committed(publisher.publish(1, None, None, |tx, _| {
            catalog::create(tx, 1, 2, &cat)?;
            catalog::activate_new_table(tx, 1, 2)?;
            let mut schemas = tx.open_table(crate::storage::CATALOG)?;
            let data = serde_json::to_vec(&sql_schema).unwrap();
            schemas.insert(
                crate::keys::tenant_key(1, "default.t").as_str(),
                data.as_slice(),
            )?;
            Ok(())
        }));
        let first_seq = put(&db, 2, 11, None, 9, Some(90));
        let second_seq = put(&db, 3, 12, None, 10, Some(100));
        let old = publisher.read_view().unwrap();
        let old_token = token(old.snapshot().column_get(token_key(1, 2)).unwrap()).unwrap();
        let mut pair = db.try_seal_pair(&AtomicBool::new(false)).unwrap().unwrap();
        let [a, b] = pair.members().unwrap();
        let a = pair
            .begin_member(&db, &a)
            .unwrap()
            .into_sync_transaction()
            .unwrap();
        let b = pair
            .begin_member(&db, &b)
            .unwrap()
            .into_sync_transaction()
            .unwrap();
        for (tx, row_id, expected, k, v) in
            [(&a, 11, first_seq, 9, 91), (&b, 12, second_seq, 10, 101)]
        {
            tx.stage_column_row(
                1,
                2,
                7,
                RowMutation {
                    row_id,
                    expected: Some(expected),
                    sort_key: key(k),
                    row: Some(vec![Cell::Int(k), Cell::Int(v)]),
                },
            )
            .unwrap();
        }
        // Preflight borrows both staged transactions; publication remains
        // possible after it has inspected them.
        assert!(preflight_hot_pair(&db, &pair, &a, &b, 1, "default.t", [4, 5]).is_ok());
        let (a_seq, b_seq) = publish_hot_pair(&db, &pair, a, b, 1, "default.t", [4, 5]).unwrap();
        assert_eq!((a_seq, b_seq), (old.read_seq + 1, old.read_seq + 2));
        assert_eq!(old.committed_transaction(4).unwrap(), None);
        assert_eq!(
            hot_row(&old, 1, 2, 11, first_seq).unwrap().row.unwrap(),
            vec![Cell::Int(9), Cell::Int(90)]
        );
        assert_eq!(
            hot_row(&old, 1, 2, 12, second_seq).unwrap().row.unwrap(),
            vec![Cell::Int(10), Cell::Int(100)]
        );
        let new = publisher.read_view().unwrap();
        assert_eq!(new.read_seq, b_seq);
        assert_eq!(new.committed_transaction(4).unwrap(), Some(a_seq));
        assert_eq!(new.committed_transaction(5).unwrap(), Some(b_seq));
        assert_eq!(
            lookup(&new, 1, 2, 7, &key(9), usize::MAX, usize::MAX).unwrap(),
            Some((11, a_seq))
        );
        assert_eq!(
            lookup(&new, 1, 2, 7, &key(10), usize::MAX, usize::MAX).unwrap(),
            Some((12, b_seq))
        );
        assert_eq!(
            hot_row(&new, 1, 2, 11, a_seq).unwrap().row.unwrap(),
            vec![Cell::Int(9), Cell::Int(91)]
        );
        assert_eq!(
            hot_row(&new, 1, 2, 12, b_seq).unwrap().row.unwrap(),
            vec![Cell::Int(10), Cell::Int(101)]
        );
        assert_eq!(
            token(new.snapshot().column_get(token_key(1, 2)).unwrap()).unwrap(),
            old_token + 2
        );
        drop(new);
        drop(pair);

        let mut pair = db.try_seal_pair(&AtomicBool::new(false)).unwrap().unwrap();
        let [a, b] = pair.members().unwrap();
        let a = pair
            .begin_member(&db, &a)
            .unwrap()
            .into_sync_transaction()
            .unwrap();
        let b = pair
            .begin_member(&db, &b)
            .unwrap()
            .into_sync_transaction()
            .unwrap();
        a.stage_column_row(
            1,
            2,
            7,
            RowMutation {
                row_id: 11,
                expected: Some(a_seq),
                sort_key: key(9),
                row: Some(vec![Cell::Int(99), Cell::Int(92)]),
            },
        )
        .unwrap();
        b.stage_column_row(
            1,
            2,
            7,
            RowMutation {
                row_id: 12,
                expected: Some(b_seq),
                sort_key: key(10),
                row: Some(vec![Cell::Int(10), Cell::Int(102)]),
            },
        )
        .unwrap();
        assert!(matches!(
            preflight_hot_pair(&db, &pair, &a, &b, 1, "default.t", [6, 7]),
            Err(HotPairPreflightError::Ineligible(_))
        ));
        let (a, b) = match try_publish_hot_pair(&db, &pair, a, b, 1, "default.t", [6, 7]) {
            Err(HotPairAttemptError::Preflight {
                error: HotPairPreflightError::Ineligible(_),
                transactions,
            }) => *transactions,
            _ => panic!("expected ineligible preflight with both transactions returned"),
        };
        assert!(a.has_single_unspilled_column_mutation());
        assert!(b.has_single_unspilled_column_mutation());
        assert!(matches!(
            publish_hot_pair(&db, &pair, a, b, 1, "default.t", [6, 7]),
            Err(crate::rocks::pair_admission::PairCommitError::Rejected(_))
        ));
        drop(pair);
        let current = publisher.read_view().unwrap();
        assert_eq!(current.read_seq, b_seq);
        assert_eq!(current.committed_transaction(6).unwrap(), None);
        drop(current);

        // The merged view of two staged writes to the same row has one
        // result, but the pair boundary requires one actual mutation.
        let mut pair = db.try_seal_pair(&AtomicBool::new(false)).unwrap().unwrap();
        let [a, b] = pair.members().unwrap();
        let a = pair
            .begin_member(&db, &a)
            .unwrap()
            .into_sync_transaction()
            .unwrap();
        let b = pair
            .begin_member(&db, &b)
            .unwrap()
            .into_sync_transaction()
            .unwrap();
        for value in [92, 93] {
            a.stage_column_row(
                1,
                2,
                7,
                RowMutation {
                    row_id: 11,
                    expected: Some(a_seq),
                    sort_key: key(9),
                    row: Some(vec![Cell::Int(9), Cell::Int(value)]),
                },
            )
            .unwrap();
        }
        b.stage_column_row(
            1,
            2,
            7,
            RowMutation {
                row_id: 12,
                expected: Some(b_seq),
                sort_key: key(10),
                row: Some(vec![Cell::Int(10), Cell::Int(102)]),
            },
        )
        .unwrap();
        assert!(matches!(
            publish_hot_pair(&db, &pair, a, b, 1, "default.t", [6, 7]),
            Err(crate::rocks::pair_admission::PairCommitError::Rejected(_))
        ));
        drop(pair);

        let candidate = prepare_seal(
            &publisher.read_view().unwrap(),
            1,
            2,
            31,
            &[0],
            &[(11, a_seq)],
            SealBudget {
                max_rows: 1,
                max_bytes: 65536,
                max_blocks: 10,
            },
        )
        .unwrap();
        committed(publish_seal(db.begin_write().unwrap(), 8, 99, candidate));
        let mut pair = db.try_seal_pair(&AtomicBool::new(false)).unwrap().unwrap();
        let [a, b] = pair.members().unwrap();
        let a = pair
            .begin_member(&db, &a)
            .unwrap()
            .into_sync_transaction()
            .unwrap();
        let b = pair
            .begin_member(&db, &b)
            .unwrap()
            .into_sync_transaction()
            .unwrap();
        a.stage_column_row(
            1,
            2,
            7,
            RowMutation {
                row_id: 11,
                expected: Some(a_seq),
                sort_key: key(9),
                row: Some(vec![Cell::Int(9), Cell::Int(92)]),
            },
        )
        .unwrap();
        b.stage_column_row(
            1,
            2,
            7,
            RowMutation {
                row_id: 12,
                expected: Some(b_seq),
                sort_key: key(10),
                row: Some(vec![Cell::Int(10), Cell::Int(102)]),
            },
        )
        .unwrap();
        assert!(matches!(
            publish_hot_pair(&db, &pair, a, b, 1, "default.t", [9, 10]),
            Err(crate::rocks::pair_admission::PairCommitError::Rejected(_))
        ));
        drop(pair);
        drop(old);
        drop(db);
        let reopened = Database::builder().open(&dir).unwrap();
        let recovered = mvcc::ReadView::from_snapshot(reopened.begin_read().unwrap()).unwrap();
        assert_eq!(recovered.committed_transaction(4).unwrap(), Some(a_seq));
        assert_eq!(recovered.committed_transaction(5).unwrap(), Some(b_seq));
        assert_eq!(
            lookup(&recovered, 1, 2, 7, &key(10), usize::MAX, usize::MAX).unwrap(),
            Some((12, b_seq))
        );
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn rocks_pair_preflight_returns_transactions_for_sync_fallback() {
    use std::sync::atomic::AtomicBool;
    let dir = path("pair-preflight-fallback");
    {
        let db = Database::builder().create(&dir).unwrap();
        let publisher = mvcc::Publisher::open(&db).unwrap();
        let (mut sql_schema, cat) = schema();
        sql_schema.id = Some(2);
        sql_schema.primary_id = Some(7);
        committed(publisher.publish(1, None, None, |tx, _| {
            catalog::create(tx, 1, 2, &cat)?;
            catalog::activate_new_table(tx, 1, 2)?;
            let mut schemas = tx.open_table(crate::storage::CATALOG)?;
            let data = serde_json::to_vec(&sql_schema).unwrap();
            schemas.insert(
                crate::keys::tenant_key(1, "default.t").as_str(),
                data.as_slice(),
            )?;
            Ok(())
        }));
        let a_seq = put(&db, 2, 11, None, 9, Some(90));
        let b_seq = put(&db, 3, 12, None, 10, Some(100));
        let old = publisher.read_view().unwrap();
        let mut pair = db.try_seal_pair(&AtomicBool::new(false)).unwrap().unwrap();
        let [ma, mb] = pair.members().unwrap();
        let a = pair
            .begin_member(&db, &ma)
            .unwrap()
            .into_sync_transaction()
            .unwrap();
        let b = pair
            .begin_member(&db, &mb)
            .unwrap()
            .into_sync_transaction()
            .unwrap();
        for (tx, row_id, expected, key_value, new_key, value) in
            [(&a, 11, a_seq, 9, 99, 91), (&b, 12, b_seq, 10, 10, 101)]
        {
            tx.stage_column_row(
                1,
                2,
                7,
                RowMutation {
                    row_id,
                    expected: Some(expected),
                    sort_key: key(key_value),
                    row: Some(vec![Cell::Int(new_key), Cell::Int(value)]),
                },
            )
            .unwrap();
        }
        let (a, b) = match try_publish_hot_pair(&db, &pair, a, b, 1, "default.t", [4, 5]) {
            Err(HotPairAttemptError::Preflight {
                error: HotPairPreflightError::Ineligible(_),
                transactions,
            }) => *transactions,
            _ => panic!("expected preflight rejection and returned transactions"),
        };
        drop(a);
        let committed_b = committed(mvcc::Publisher::publish_in(b, 5, None, None, |tx, seq| {
            tx.for_each_column_row(|tenant, table, index, row| {
                commit_row(tx, tenant, table, Some(index), seq, row)
            })
        }));
        drop(pair);
        let current = publisher.read_view().unwrap();
        assert_eq!(current.committed_transaction(4).unwrap(), None);
        assert_eq!(current.committed_transaction(5).unwrap(), Some(committed_b));
        assert_eq!(
            hot_row(&old, 1, 2, 12, b_seq).unwrap().row.unwrap(),
            vec![Cell::Int(10), Cell::Int(100)]
        );
        assert_eq!(
            hot_row(&current, 1, 2, 12, committed_b)
                .unwrap()
                .row
                .unwrap(),
            vec![Cell::Int(10), Cell::Int(101)]
        );
        assert_eq!(
            lookup(&current, 1, 2, 7, &key(9), usize::MAX, usize::MAX).unwrap(),
            Some((11, a_seq))
        );
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn rocks_pair_preflight_does_not_turn_catalog_corruption_into_fallback() {
    use std::sync::atomic::AtomicBool;
    let dir = path("pair-preflight-corruption");
    {
        let db = Database::builder().create(&dir).unwrap();
        let publisher = mvcc::Publisher::open(&db).unwrap();
        committed(publisher.publish(1, None, None, |tx, _| {
            let mut schemas = tx.open_table(crate::storage::CATALOG)?;
            schemas.insert(
                crate::keys::tenant_key(1, "default.t").as_str(),
                b"invalid".as_slice(),
            )?;
            Ok(())
        }));
        let before = publisher.read_view().unwrap().read_seq;
        let mut pair = db.try_seal_pair(&AtomicBool::new(false)).unwrap().unwrap();
        let [ma, mb] = pair.members().unwrap();
        let a = pair
            .begin_member(&db, &ma)
            .unwrap()
            .into_sync_transaction()
            .unwrap();
        let b = pair
            .begin_member(&db, &mb)
            .unwrap()
            .into_sync_transaction()
            .unwrap();
        for (tx, row_id, k) in [(&a, 11, 9), (&b, 12, 10)] {
            tx.stage_column_row(
                1,
                2,
                7,
                RowMutation {
                    row_id,
                    expected: Some(1),
                    sort_key: key(k),
                    row: Some(vec![Cell::Int(k), Cell::Int(100)]),
                },
            )
            .unwrap();
        }
        let (a, b) = match try_publish_hot_pair(&db, &pair, a, b, 1, "default.t", [4, 5]) {
            Err(HotPairAttemptError::Preflight {
                error: HotPairPreflightError::Storage(_),
                transactions,
            }) => *transactions,
            _ => panic!("catalog damage must be a storage error"),
        };
        assert!(a.has_single_unspilled_column_mutation());
        assert!(b.has_single_unspilled_column_mutation());
        drop((a, b, pair));
        let after = publisher.read_view().unwrap();
        assert_eq!(after.read_seq, before);
        assert_eq!(after.committed_transaction(4).unwrap(), None);
        assert_eq!(after.committed_transaction(5).unwrap(), None);
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn rocks_hot_update_eligibility_tracks_snapshot_and_old_blocks() {
    let dir = path("hot-update-eligibility");
    {
        let db = Database::builder().create(&dir).unwrap();
        let publisher = mvcc::Publisher::open(&db).unwrap();
        let (_, cat) = schema();
        committed(publisher.publish(1, None, None, |tx, _| catalog::create(tx, 1, 2, &cat)));
        let seq = put(&db, 2, 11, None, 9, Some(90));
        let old = publisher.read_view().unwrap();
        let eligible = |view: &mvcc::ReadView<'_>, id, version, k: &[u8]| {
            hot_update_eligible(view, 1, 2, 7, id, version, k).unwrap()
        };
        assert!(eligible(&old, 11, seq, &key(9)));
        assert!(!eligible(&old, 12, seq, &key(9)));
        assert!(!eligible(&old, 11, seq, &key(8)));
        assert!(!hot_update_eligible(&old, 1, 2, 8, 11, seq, &key(9)).unwrap());
        let candidate = prepare_seal(
            &old,
            1,
            2,
            31,
            &[0],
            &[(11, seq)],
            SealBudget {
                max_rows: 1,
                max_bytes: 65536,
                max_blocks: 10,
            },
        )
        .unwrap();
        committed(publish_seal(db.begin_write().unwrap(), 3, 99, candidate));
        let sealed = publisher.read_view().unwrap();
        assert!(!eligible(&sealed, 11, seq, &key(9)));
        let updated = put(&db, 4, 11, Some(seq), 9, Some(91));
        let warm = publisher.read_view().unwrap();
        assert!(matches!(
            position(&warm, 1, 2, 11, updated).unwrap(),
            Position::Hot { .. }
        ));
        assert!(!eligible(&warm, 11, updated, &key(9)));
        assert!(!eligible(&warm, 11, seq, &key(9)));
        assert!(eligible(&old, 11, seq, &key(9)));
        let deleted = put(&db, 5, 11, Some(updated), 9, None);
        let current = publisher.read_view().unwrap();
        assert!(!eligible(&current, 11, deleted, &key(9)));
        let before_key_change = put(&db, 6, 12, None, 12, Some(120));
        let after_key_change = put(&db, 7, 12, Some(before_key_change), 13, Some(130));
        let changed = publisher.read_view().unwrap();
        assert!(!eligible(&changed, 12, after_key_change, &key(12)));
        assert!(eligible(&changed, 12, after_key_change, &key(13)));
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn rocks_hot_update_eligibility_fallback_and_corruption() {
    let dir = path("hot-update-corruption");
    {
        let db = Database::builder().create(&dir).unwrap();
        let publisher = mvcc::Publisher::open(&db).unwrap();
        let (_, cat) = schema();
        committed(publisher.publish(1, None, None, |tx, _| catalog::create(tx, 1, 2, &cat)));
        let seq = put(&db, 2, 11, None, 9, Some(90));
        let hk = head_key(1, 2, 11);
        let ik = format::index_key(1, 2, 7, &key(9), 11, seq);
        let pk = format::row_position_key(1, 2, 11, seq);
        let rk = format::row_key(1, 2, &key(9), 11, seq);
        let original = publisher.read_view().unwrap();
        let head = original.snapshot().column_get(&hk).unwrap().unwrap();
        let pos = original.snapshot().column_get(&pk).unwrap().unwrap();
        let hot = original.snapshot().column_get(&rk).unwrap().unwrap();
        drop(original);
        let check =
            || hot_update_eligible(&publisher.read_view().unwrap(), 1, 2, 7, 11, seq, &key(9));
        let tx = db.begin_write().unwrap();
        tx.column_delete(&hk).unwrap();
        tx.commit().unwrap();
        assert!(!check().unwrap()); // Headless rows conservatively fall back.
        let tx = db.begin_write().unwrap();
        tx.column_put(&hk, &head).unwrap();
        tx.column_delete(&ik).unwrap();
        tx.commit().unwrap();
        assert!(!check().unwrap());
        let tx = db.begin_write().unwrap();
        tx.column_put(&ik, [2]).unwrap();
        tx.commit().unwrap();
        assert_eq!(check().unwrap_err().kind(), io::ErrorKind::InvalidData);
        let tx = db.begin_write().unwrap();
        tx.column_put(&ik, [1]).unwrap();
        tx.column_put(&pk, b"corrupt").unwrap();
        tx.commit().unwrap();
        assert_eq!(check().unwrap_err().kind(), io::ErrorKind::InvalidData);
        let tx = db.begin_write().unwrap();
        tx.column_put(&pk, &pos).unwrap();
        tx.column_put(&rk, b"corrupt").unwrap();
        tx.commit().unwrap();
        assert_eq!(check().unwrap_err().kind(), io::ErrorKind::InvalidData);
        let tx = db.begin_write().unwrap();
        tx.column_put(&rk, &hot).unwrap();
        tx.column_put(&hk, b"corrupt").unwrap();
        tx.commit().unwrap();
        assert_eq!(check().unwrap_err().kind(), io::ErrorKind::InvalidData);
    }
    std::fs::remove_dir_all(dir).unwrap();
}

fn rows(view: &mvcc::ReadView<'_>, schema: &Schema) -> Vec<Row> {
    let inputs = scan_inputs(view, 1, 2, 100, 1024 * 1024).unwrap();
    let mut result: Vec<Row> = Vec::new();
    super::super::column_engine_read::scan(
        view,
        1,
        2,
        super::super::column_engine_read::ScanRequest {
            schema,
            projection: &[true, true],
            predicate_columns: &[false, false],
            inputs: &inputs,
            budget: 1024 * 1024,
            cancel: &AtomicBool::new(false),
        },
        |_| Ok(true),
        |_| Ok(true),
        |batch| {
            for i in 0..batch.rows() {
                result.push(
                    (0..2)
                        .map(|col| batch.row(i).value(col).unwrap().into_cell())
                        .collect(),
                );
            }
            Ok(true)
        },
    )
    .unwrap();
    result.sort_by_key(|r| match r[0] {
        Cell::Int(v) => v,
        _ => panic!(),
    });
    result
}

#[test]
fn position_before_rejects_damage_and_mismatched_identity() {
    let key = format::position_before_key(1, 2, 3, 4, 5);
    let position = Position::Hot {
        key: format::row_key(1, 2, &[], 3, 4),
    };
    let encoded = catalog::encode_position_before(&key, position.clone()).unwrap();
    assert_eq!(
        catalog::decode_position_before(&key, &encoded).unwrap(),
        position
    );
    let mut damaged = encoded.clone();
    *damaged.last_mut().unwrap() ^= 1;
    assert!(catalog::decode_position_before(&key, &damaged).is_err());
    assert!(catalog::decode_position_before(&key[..key.len() - 1], &encoded).is_err());
    let different_key = format::position_before_key(1, 2, 3, 4, 6);
    assert!(catalog::decode_position_before(&different_key, &encoded).is_err());
}

#[test]
fn staged_history_reads_frozen_values_without_a_published_table() {
    use super::super::column_engine_read as read;
    use std::sync::atomic::AtomicBool;

    let dir = path("staged-history-empty-baseline");
    {
        let db = Database::builder().create(&dir).unwrap();
        let tx = db.begin_write().unwrap();
        let (schema, catalog) = schema();
        mvcc::Publisher::initialize_in(&tx).unwrap();
        catalog::create(&tx, 1, 2, &catalog).unwrap();
        assert!(catalog::staged_named_snapshot_read(&tx, 1, 2).is_err());
        tx.record_new_column_table(1, 2);

        let pinned = catalog::pin_generation(&tx, 1, 2, 77, 0).unwrap();
        catalog::write_frozen_row(
            &tx,
            1,
            2,
            77,
            catalog::FrozenRow {
                row_id: 1,
                sort_key: key(1),
                row: Some(vec![Cell::Int(1), Cell::Int(10)]),
            },
        )
        .unwrap();
        catalog::retain_named(
            &tx,
            1,
            2,
            77,
            catalog::NamedSnapshotRoot {
                read_seq: 0,
                pinned,
                private_row_count: 0,
                private_overlay_count: 0,
                private_digest: [0; 32],
            },
        )
        .unwrap();
        commit_row(
            &tx,
            1,
            2,
            Some(7),
            1,
            RowMutation {
                row_id: 1,
                expected: None,
                sort_key: key(1),
                row: Some(vec![Cell::Int(1), Cell::Int(20)]),
            },
        )
        .unwrap();

        let inputs = read::ScanInputs::default();
        let cancel = AtomicBool::new(false);
        let mut rows = Vec::new();
        read::scan_staged_named_rows_bounded(
            &tx,
            1,
            2,
            77,
            read::ScanRowsRequest {
                scan: read::ScanRequest {
                    schema: &schema,
                    projection: &[true, true],
                    predicate_columns: &[false, false],
                    inputs: &inputs,
                    budget: 65536,
                    cancel: &cancel,
                },
                private: &[],
                target: None,
            },
            None,
            |batch, identities| {
                assert_eq!(identities.len(), 1);
                assert_eq!(identities[0].row_id, 1);
                rows.push(batch.row(0).value(1)?.into_cell());
                Ok(true)
            },
            65536,
            &mut |_, _| panic!("unexpected wide row"),
        )
        .unwrap();
        assert_eq!(rows, [Cell::Int(10)]);
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn named_history_checks_signals_after_cold_window_emit() {
    use super::super::column_engine_read as read;
    use crate::batch::BATCH_ROWS;
    use std::sync::atomic::{AtomicBool, Ordering};

    let dir = path("named-history-window-emit");
    {
        let db = Database::builder().create(&dir).unwrap();
        let publisher = mvcc::Publisher::open(&db).unwrap();
        let (schema, cat) = schema();
        committed(publisher.publish(1, None, None, |tx, _| catalog::create(tx, 1, 2, &cat)));
        let last = BATCH_ROWS as u64 + 1;
        let seq = committed(publisher.publish(2, None, None, |tx, seq| {
            for row_id in 1..=last {
                commit_row(
                    tx,
                    1,
                    2,
                    Some(7),
                    seq,
                    RowMutation {
                        row_id,
                        expected: None,
                        sort_key: key(row_id as i64),
                        row: Some(vec![Cell::Int(row_id as i64), Cell::Int(0)]),
                    },
                )?;
            }
            Ok(())
        }));
        let hot = publisher.read_view().unwrap();
        let ids: Vec<_> = (1..=last).map(|row_id| (row_id, seq)).collect();
        let candidate = prepare_seal(
            &hot,
            1,
            2,
            10,
            &schema.primary,
            &ids,
            SealBudget {
                max_rows: ids.len(),
                ..compact_budget()
            },
        )
        .unwrap();
        drop(hot);
        let read_seq = committed(publish_seal(db.begin_write().unwrap(), 3, 2, candidate));
        let tx = db.begin_write().unwrap();
        let pinned = catalog::pin_generation(&tx, 1, 2, 77, read_seq).unwrap();
        catalog::retain_named(
            &tx,
            1,
            2,
            77,
            catalog::NamedSnapshotRoot {
                read_seq,
                pinned,
                private_row_count: 0,
                private_overlay_count: 0,
                private_digest: [0; 32],
            },
        )
        .unwrap();
        tx.commit().unwrap();
        let view = publisher.read_view().unwrap();
        let inputs = read::ScanInputs::default();

        for (signal, keep_going) in [
            (None, true),
            (Some(true), true),
            (Some(true), false),
            (Some(false), true),
        ] {
            let cancel = AtomicBool::new(false);
            let stop = AtomicBool::new(false);
            let mut emitted = Vec::new();
            let trace = read::scan_rows_bounded_at(
                &view,
                1,
                2,
                77,
                read::ScanRowsRequest {
                    scan: read::ScanRequest {
                        schema: &schema,
                        projection: &[true, false],
                        predicate_columns: &[true, false],
                        inputs: &inputs,
                        budget: 16 * 1024 * 1024,
                        cancel: &cancel,
                    },
                    private: &[],
                    target: None,
                },
                Some(&stop),
                |_| Ok(true),
                |row| Ok(row[0] == Cell::Int(1) || row[0] == Cell::Int(last as i64)),
                |_, ids| {
                    assert_eq!(ids.len(), 1);
                    emitted.push(ids[0].row_id);
                    match signal {
                        Some(true) => cancel.store(true, Ordering::Release),
                        Some(false) => stop.store(true, Ordering::Release),
                        None => {}
                    }
                    Ok(keep_going)
                },
                usize::MAX,
                &mut |_, _| panic!("unexpected wide row"),
            );
            if signal == Some(true) {
                assert_eq!(trace.unwrap_err().code, 1317);
            } else {
                assert_eq!(trace.unwrap().blocks, [10]);
            }
            if signal.is_some() {
                assert_eq!(emitted, [1]);
            } else {
                assert_eq!(emitted, [1, last]);
            }
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn named_history_survives_moves_gc_and_reopen() {
    use super::super::column_engine_read as read;
    let dir = path("named-history");
    let (cold, hot5, generation, read_seq);
    {
        let db = Database::builder().create(&dir).unwrap();
        let publisher = mvcc::Publisher::open(&db).unwrap();
        let (_, cat) = schema();
        committed(publisher.publish(1, None, None, |tx, _| catalog::create(tx, 1, 2, &cat)));
        cold = make_small_blocks(&db, &publisher);
        put(&db, 31, 4, None, 4, Some(40));
        hot5 = put(&db, 32, 5, None, 5, Some(50));
        put(&db, 33, 6, None, 6, Some(60));
        put(&db, 34, 8, None, 8, Some(80));
        let view = publisher.read_view().unwrap();
        read_seq = view.read_seq;
        generation = catalog::catalog_snapshot(view.snapshot(), 1, 2)
            .unwrap()
            .generation;
        drop(view);
        let tx = db.begin_write().unwrap();
        let pin = catalog::pin_generation(&tx, 1, 2, 77, read_seq).unwrap();
        for (id, value) in [(1, Some(111)), (4, None), (6, Some(66))] {
            catalog::write_frozen_row(
                &tx,
                1,
                2,
                77,
                catalog::FrozenRow {
                    row_id: id,
                    sort_key: key(id as i64),
                    row: value.map(|value| vec![Cell::Int(id as i64), Cell::Int(value)]),
                },
            )
            .unwrap();
        }
        catalog::write_frozen_overlay(
            &tx,
            1,
            2,
            77,
            catalog::FrozenOverlay {
                block_id: 21,
                offset: 0,
                row_id: 1,
            },
        )
        .unwrap();
        catalog::retain_named(
            &tx,
            1,
            2,
            77,
            catalog::NamedSnapshotRoot {
                read_seq,
                pinned: pin,
                private_row_count: 0,
                private_overlay_count: 0,
                private_digest: [0; 32],
            },
        )
        .unwrap();
        tx.commit().unwrap();
        put(&db, 40, 2, Some(cold[1]), 22, Some(22));
        put(&db, 41, 3, Some(cold[2]), 3, None);
        put(&db, 42, 7, None, 7, Some(70));
        let view = publisher.read_view().unwrap();
        let candidate =
            prepare_seal(&view, 1, 2, 50, &[0], &[(5, hot5)], compact_budget()).unwrap();
        drop(view);
        committed(publish_seal(db.begin_write().unwrap(), 51, 2, candidate));
        let view = publisher.read_view().unwrap();
        let middle_seq = view.read_seq;
        let middle_generation = catalog::catalog_snapshot(view.snapshot(), 1, 2)
            .unwrap()
            .generation;
        drop(view);
        let tx = db.begin_write().unwrap();
        let pin = catalog::pin_generation(&tx, 1, 2, 78, middle_seq).unwrap();
        catalog::retain_named(
            &tx,
            1,
            2,
            78,
            catalog::NamedSnapshotRoot {
                read_seq: middle_seq,
                pinned: pin,
                private_row_count: 0,
                private_overlay_count: 0,
                private_digest: [0; 32],
            },
        )
        .unwrap();
        tx.commit().unwrap();
        let view = publisher.read_view().unwrap();
        let candidate = prepare_compact(&view, 1, 2, 52, 2, compact_budget())
            .unwrap()
            .unwrap();
        drop(view);
        committed(publish_compact(db.begin_write().unwrap(), 53, candidate));
        catalog::try_reclaim_unreachable_objects(&db).unwrap();
        let view = publisher.read_view().unwrap();
        assert!(matches!(
            position_at(&view, 1, 2, 5, hot5, generation).unwrap(),
            Some(Position::Hot { .. })
        ));
        assert_eq!(
            position_at(&view, 1, 2, 5, hot5, middle_generation).unwrap(),
            Some(Position::Block {
                block: 50,
                offset: 0
            })
        );
        let current_generation = catalog::catalog_snapshot(view.snapshot(), 1, 2)
            .unwrap()
            .generation;
        assert!(current_generation > middle_generation);
        assert_eq!(
            position_at(&view, 1, 2, 5, hot5, current_generation).unwrap(),
            Some(Position::Block {
                block: 52,
                offset: 1
            })
        );
        assert_eq!(
            read_version_projected_named(&view, 1, 2, 78, 5, Some(hot5), 65536, None).unwrap(),
            Some(vec![Cell::Int(5), Cell::Int(50)])
        );
        assert_eq!(
            position_at(&view, 1, 2, 1, cold[0], generation).unwrap(),
            Some(Position::Block {
                block: 21,
                offset: 0
            })
        );
    }
    {
        let db = Database::builder().create(&dir).unwrap();
        let publisher = mvcc::Publisher::open(&db).unwrap();
        let view = publisher.read_view().unwrap();
        catalog::inspect_named_roots(view.snapshot()).unwrap();
        assert!(matches!(
            position_at(&view, 1, 2, 5, hot5, generation).unwrap(),
            Some(Position::Hot { .. })
        ));
        assert_eq!(
            position_at(&view, 1, 2, 1, cold[0], generation).unwrap(),
            Some(Position::Block {
                block: 21,
                offset: 0
            })
        );
        assert_eq!(
            read_version_projected_named(&view, 1, 2, 77, 1, None, 65536, Some(&[false, true]))
                .unwrap(),
            Some(vec![Cell::Null, Cell::Int(111)])
        );
        for (row_id, seq, expected) in [(1, None, 111), (2, Some(cold[1]), 20), (5, Some(hot5), 50)]
        {
            assert_eq!(
                read_version_projected_named(&view, 1, 2, 77, row_id, seq, 65536, Some(&[false]))
                    .unwrap(),
                Some(vec![Cell::Null, Cell::Int(expected)])
            );
        }
        assert_eq!(
            read_version_projected_named(&view, 1, 2, 77, 4, None, 65536, None).unwrap(),
            None
        );
        assert_eq!(
            read_version_projected_named(
                &view,
                1,
                2,
                77,
                5,
                Some(hot5),
                65536,
                Some(&[false, true])
            )
            .unwrap(),
            Some(vec![Cell::Null, Cell::Int(50)])
        );
        assert_eq!(
            read_version_projected_named(&view, 1, 2, 77, 2, Some(cold[1]), 65536, None).unwrap(),
            Some(vec![Cell::Int(2), Cell::Int(20)])
        );
        let (schema, _) = schema();
        let inputs = read::ScanInputs::default();
        let cancel = AtomicBool::new(false);
        let check_budget = |budget, cancel: &AtomicBool, stop: Option<&AtomicBool>| {
            read::scan_rows_bounded_at(
                &view,
                1,
                2,
                77,
                read::ScanRowsRequest {
                    scan: read::ScanRequest {
                        schema: &schema,
                        projection: &[true, true],
                        predicate_columns: &[false, false],
                        inputs: &inputs,
                        budget,
                        cancel,
                    },
                    private: &[],
                    target: None,
                },
                stop,
                |_| Ok(true),
                |_| Ok(true),
                |_, _| Ok(true),
                usize::MAX,
                &mut |_, _| panic!("unexpected wide row"),
            )
        };
        let stopped = AtomicBool::new(true);
        assert_eq!(check_budget(1, &stopped, None).unwrap_err().code, 1317);
        assert_eq!(
            check_budget(1, &cancel, Some(&stopped)).unwrap_err().code,
            1037
        );
        assert_eq!(check_budget(1, &cancel, None).unwrap_err().code, 1037);
        // Find the exact historical-input threshold at which the first cold
        // block is reached, then leave only its row scratch, not a column.
        let reaches_cold = |budget: usize| {
            let reached = std::cell::Cell::new(false);
            let result = read::scan_rows_bounded_at(
                &view,
                1,
                2,
                77,
                read::ScanRowsRequest {
                    scan: read::ScanRequest {
                        schema: &schema,
                        projection: &[true, true],
                        predicate_columns: &[false, false],
                        inputs: &inputs,
                        budget,
                        cancel: &cancel,
                    },
                    private: &[],
                    target: None,
                },
                None,
                |_| {
                    reached.set(true);
                    Ok(true)
                },
                |_| Ok(true),
                |_, _| Ok(true),
                usize::MAX,
                &mut |_, _| Ok(true),
            );
            (reached.get(), result)
        };
        let (mut low, mut high) = (0, 16 * 1024 * 1024);
        assert!(reaches_cold(high).0);
        while low + 1 < high {
            let mid = low + (high - low) / 2;
            if reaches_cold(mid).0 {
                high = mid;
            } else {
                low = mid;
            }
        }
        let scratch = std::mem::size_of::<read::BaseVersion>()
            + 2 * std::mem::size_of::<u32>()
            + std::mem::size_of::<read::RowIdentity>();
        let (reached, result) = reaches_cold(high + scratch);
        assert!(reached);
        let error = result.unwrap_err();
        assert_eq!(error.code, 1037);
        assert_eq!(error.message, "column scan budget exceeded");
        // With all objects warm, find the smallest successful history scan.
        // Evicting the pinned cold block must make that same budget fail.
        assert!(check_budget(16 * 1024 * 1024, &cancel, None).is_ok());
        let (mut low, mut high) = (0, 16 * 1024 * 1024);
        while low + 1 < high {
            let mid = low + (high - low) / 2;
            if check_budget(mid, &cancel, None).is_ok() {
                high = mid;
            } else {
                low = mid;
            }
        }
        assert!(check_budget(high, &cancel, None).is_ok());
        let objects = super::super::column_objects::ColumnObjects::open(
            view.snapshot().column_object_root().unwrap(),
        )
        .unwrap();
        objects.evict_for_test(21);
        assert_eq!(check_budget(high, &cancel, None).unwrap_err().code, 1037);
        for (target, accepts) in [(1, false), (1, true), (5, false), (5, true)] {
            let stop = AtomicBool::new(false);
            let mut called = 0;
            let mut emitted = 0;
            let result = read::scan_rows_bounded_at(
                &view,
                1,
                2,
                77,
                read::ScanRowsRequest {
                    scan: read::ScanRequest {
                        schema: &schema,
                        projection: &[true, true],
                        predicate_columns: &[false, false],
                        inputs: &inputs,
                        budget: 16 * 1024 * 1024,
                        cancel: &cancel,
                    },
                    private: &[],
                    target: Some(target),
                },
                Some(&stop),
                |_| Ok(true),
                |_| {
                    called += 1;
                    stop.store(true, std::sync::atomic::Ordering::Release);
                    Ok(accepts)
                },
                |_, _| {
                    emitted += 1;
                    Ok(true)
                },
                usize::MAX,
                &mut |_, _| panic!("unexpected wide row"),
            );
            let error = result.unwrap_err();
            assert_eq!(error.code, 1037);
            assert_eq!(called, 1, "target {target}: {error:?}");
            assert_eq!(emitted, 0);
        }
        for trigger in [1, 5] {
            let stop = AtomicBool::new(false);
            let mut reached = false;
            let mut after_stop = 0;
            let result = read::scan_rows_bounded_at(
                &view,
                1,
                2,
                77,
                read::ScanRowsRequest {
                    scan: read::ScanRequest {
                        schema: &schema,
                        projection: &[true, true],
                        predicate_columns: &[true, false],
                        inputs: &inputs,
                        budget: 16 * 1024 * 1024,
                        cancel: &cancel,
                    },
                    private: &[],
                    target: None,
                },
                Some(&stop),
                |_| Ok(true),
                |row| {
                    if stop.load(std::sync::atomic::Ordering::Acquire) {
                        after_stop += 1;
                    }
                    if row[0] == Cell::Int(trigger) {
                        reached = true;
                        stop.store(true, std::sync::atomic::Ordering::Release);
                    }
                    Ok(true)
                },
                |_, _| Ok(true),
                usize::MAX,
                &mut |_, _| panic!("unexpected wide row"),
            );
            assert_eq!(result.unwrap_err().code, 1037);
            assert!(reached, "trigger {trigger} was not reached");
            assert_eq!(after_stop, 0);
        }
        let mut actual = Vec::new();
        read::scan_rows_bounded_at(
            &view,
            1,
            2,
            77,
            read::ScanRowsRequest {
                scan: read::ScanRequest {
                    schema: &schema,
                    projection: &[true, true],
                    predicate_columns: &[false, false],
                    inputs: &inputs,
                    budget: 1024 * 1024,
                    cancel: &cancel,
                },
                private: &[],
                target: None,
            },
            None,
            |_| Ok(true),
            |_| Ok(true),
            |batch, _| {
                for i in 0..batch.rows() {
                    actual.push(
                        (0..2)
                            .map(|col| batch.row(i).value(col).unwrap().into_cell())
                            .collect::<Row>(),
                    );
                }
                Ok(true)
            },
            usize::MAX,
            &mut |_, _| panic!("unexpected wide row"),
        )
        .unwrap();
        actual.sort_by_key(|row| match row[0] {
            Cell::Int(n) => n,
            _ => panic!(),
        });
        assert_eq!(
            actual,
            vec![
                vec![Cell::Int(1), Cell::Int(111)],
                vec![Cell::Int(2), Cell::Int(20)],
                vec![Cell::Int(3), Cell::Int(30)],
                vec![Cell::Int(5), Cell::Int(50)],
                vec![Cell::Int(6), Cell::Int(66)],
                vec![Cell::Int(8), Cell::Int(80)]
            ]
        );
        for expected in &actual {
            let Cell::Int(id) = expected[0] else { panic!() };
            let (row_id, seq) = lookup_at(&view, 1, 2, 77, 7, &key(id), &[0], 100, 1024 * 1024)
                .unwrap()
                .unwrap();
            assert_eq!(row_id, id as u64);
            assert_eq!(
                read_version_projected_named(&view, 1, 2, 77, row_id, seq, 1024 * 1024, None)
                    .unwrap()
                    .as_ref(),
                Some(expected)
            );
        }
        for id in [4, 7, 22] {
            assert!(
                lookup_at(&view, 1, 2, 77, 7, &key(id), &[0], 100, 1024 * 1024)
                    .unwrap()
                    .is_none()
            );
        }
        assert_eq!(
            rows(&view, &schema),
            vec![
                vec![Cell::Int(1), Cell::Int(10)],
                vec![Cell::Int(4), Cell::Int(40)],
                vec![Cell::Int(5), Cell::Int(50)],
                vec![Cell::Int(6), Cell::Int(60)],
                vec![Cell::Int(7), Cell::Int(70)],
                vec![Cell::Int(8), Cell::Int(80)],
                vec![Cell::Int(22), Cell::Int(22)],
            ]
        );
        assert_eq!(
            lookup(&view, 1, 2, 7, &key(22), 100, 1024 * 1024)
                .unwrap()
                .unwrap()
                .0,
            2
        );
        drop(view);
        let (_, other_schema) = self::schema();
        committed(publisher.publish(200, None, None, |tx, _| {
            catalog::create(tx, 1, 3, &other_schema)
        }));
        let other_seq = committed(publisher.publish(201, None, None, |tx, seq| {
            commit_row(
                tx,
                1,
                3,
                Some(7),
                seq,
                RowMutation {
                    row_id: 1,
                    expected: None,
                    sort_key: key(1),
                    row: Some(vec![Cell::Int(1), Cell::Int(10)]),
                },
            )
        }));
        let other_view = publisher.read_view().unwrap();
        let other_candidate = prepare_seal(
            &other_view,
            1,
            3,
            900,
            &[0],
            &[(1, other_seq)],
            compact_budget(),
        )
        .unwrap();
        drop(other_view);
        committed(publish_seal(
            db.begin_write().unwrap(),
            202,
            3,
            other_candidate,
        ));
        let cold_prefix_key = format::position_before_key(1, 2, 1, cold[0], 0);
        let cold_prefix = &cold_prefix_key[..cold_prefix_key.len() - 8];
        let cold_before = db
            .begin_read()
            .unwrap()
            .column_next_key(cold_prefix, cold_prefix)
            .unwrap()
            .unwrap();
        let original = db
            .begin_read()
            .unwrap()
            .column_get(&cold_before)
            .unwrap()
            .unwrap();
        drop(db);
        for position in [
            Position::Block {
                block: 21,
                offset: 1,
            },
            Position::Block {
                block: u64::MAX,
                offset: 0,
            },
            Position::Block {
                block: 52,
                offset: 0,
            },
            Position::Block {
                block: 900,
                offset: 0,
            },
        ] {
            let db = Database::builder().create(&dir).unwrap();
            let tx = db.begin_write().unwrap();
            tx.column_put(
                &cold_before,
                catalog::encode_position_before(&cold_before, position).unwrap(),
            )
            .unwrap();
            tx.commit().unwrap();
            drop(db);
            let db = Database::builder().create(&dir).unwrap();
            assert!(catalog::inspect_named_roots(&db.begin_read().unwrap()).is_err());
        }
        let db = Database::builder().create(&dir).unwrap();
        let tx = db.begin_write().unwrap();
        tx.column_put(&cold_before, original).unwrap();
        tx.commit().unwrap();
        let publisher = mvcc::Publisher::open(&db).unwrap();
        let before = format::position_before_key(1, 2, 5, hot5, generation + 1);
        let truncated = &before[..before.len() - 1];
        let tx = db.begin_write().unwrap();
        tx.column_put(truncated, b"damaged").unwrap();
        tx.commit().unwrap();
        let view = publisher.read_view().unwrap();
        assert!(position_at(&view, 1, 2, 5, hot5, generation).is_err());
        drop(view);
        let tx = db.begin_write().unwrap();
        tx.column_delete(truncated).unwrap();
        tx.commit().unwrap();
        let tx = db.begin_write().unwrap();
        tx.column_put(&before, b"corrupt").unwrap();
        tx.commit().unwrap();
        drop(db);
        let db = Database::builder().create(&dir).unwrap();
        assert_eq!(
            catalog::inspect_named_roots(&db.begin_read().unwrap())
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn compact_publication_process_kill_and_reopen() {
    const CHILD: &str = "MORS_COMPACT_KILL_CHILD";
    const ROOT: &str = "MORS_COMPACT_KILL_ROOT";
    if let Ok(mode) = std::env::var(CHILD) {
        let root = std::path::PathBuf::from(std::env::var_os(ROOT).unwrap());
        let db = Database::builder().create(root.join("db")).unwrap();
        let publisher = mvcc::Publisher::open(&db).unwrap();
        let (_, cat) = schema();
        committed(publisher.publish(1, None, None, |tx, _| catalog::create(tx, 1, 2, &cat)));
        make_small_blocks(&db, &publisher);
        let view = publisher.read_view().unwrap();
        let candidate = prepare_compact(&view, 1, 2, 41, 3, compact_budget())
            .unwrap()
            .unwrap();
        drop(view);
        if mode == "after" {
            committed(publish_compact(db.begin_write().unwrap(), 50, candidate));
        }
        std::fs::write(root.join("ready"), b"ready").unwrap();
        loop {
            std::thread::park();
        }
    }
    for mode in ["before", "after"] {
        let root = path("compact-kill");
        std::fs::create_dir(&root).unwrap();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("--exact")
            .arg("storage::column_layout::tests::compact_publication_process_kill_and_reopen")
            .env(CHILD, mode)
            .env(ROOT, &root)
            .spawn()
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while !root.join("ready").exists() && std::time::Instant::now() < deadline {
            if let Some(status) = child.try_wait().unwrap() {
                panic!("child exited before fault point: {status}");
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let reached = root.join("ready").exists();
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(reached, "child did not reach fault point");
        {
            let db = Database::builder().open(root.join("db")).unwrap();
            let publisher = mvcc::Publisher::open(&db).unwrap();
            let view = publisher.read_view().unwrap();
            assert_eq!(
                rows(&view, &schema().0),
                vec![
                    vec![Cell::Int(1), Cell::Int(10)],
                    vec![Cell::Int(2), Cell::Int(20)],
                    vec![Cell::Int(3), Cell::Int(30)]
                ]
            );
            assert_eq!(
                catalog::catalog_snapshot(view.snapshot(), 1, 2)
                    .unwrap()
                    .block_count,
                if mode == "after" { 1 } else { 3 }
            );
            assert_eq!(publisher.resolve(50).unwrap().is_some(), mode == "after");
        }
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn object_publication_process_kill_and_reopen() {
    const CHILD: &str = "MORS_OBJECT_PUBLICATION_CHILD";
    const ROOT: &str = "MORS_OBJECT_PUBLICATION_ROOT";
    if let Ok(mode) = std::env::var(CHILD) {
        let root = std::path::PathBuf::from(std::env::var_os(ROOT).unwrap());
        let db = Database::builder().create(root.join("db")).unwrap();
        let publisher = mvcc::Publisher::open(&db).unwrap();
        let (_, cat) = schema();
        committed(publisher.publish(1, None, None, |tx, _| catalog::create(tx, 1, 2, &cat)));
        let seq = put(&db, 2, 11, None, 9, Some(90));
        let view = publisher.read_view().unwrap();
        let candidate = prepare_seal(
            &view,
            1,
            2,
            31,
            &[0],
            &[(11, seq)],
            SealBudget {
                max_rows: 10,
                max_bytes: 65536,
                max_blocks: 10,
            },
        )
        .unwrap();
        if mode == "after" {
            assert_eq!(
                committed(publish_seal(db.begin_write().unwrap(), 3, 99, candidate)),
                3
            );
        }
        std::fs::write(root.join("ready"), b"ready").unwrap();
        loop {
            std::thread::park();
        }
    }
    for mode in ["before", "after"] {
        let root = path(mode);
        std::fs::create_dir(&root).unwrap();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("--exact")
            .arg("storage::column_layout::tests::object_publication_process_kill_and_reopen")
            .env(CHILD, mode)
            .env(ROOT, &root)
            .spawn()
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while !root.join("ready").exists() && std::time::Instant::now() < deadline {
            if let Some(status) = child.try_wait().unwrap() {
                panic!("child exited before fault point: {status}");
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let reached = root.join("ready").exists();
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(reached, "child did not reach fault point");
        {
            let db = Database::builder().open(root.join("db")).unwrap();
            let publisher = mvcc::Publisher::open(&db).unwrap();
            let view = publisher.read_view().unwrap();
            assert_eq!(
                read_version(&view, 1, 2, 11, 2, 65536).unwrap(),
                Some(vec![Cell::Int(9), Cell::Int(90)])
            );
            assert_eq!(
                publisher.resolve(3).unwrap(),
                if mode == "after" { Some(3) } else { None }
            );
            assert_eq!(
                view.committed_transaction(3).unwrap(),
                if mode == "after" { Some(3) } else { None }
            );
            let stored = view
                .snapshot()
                .column_get(format::column_key(1, 2, 31, 2))
                .unwrap();
            if mode == "before" {
                assert!(stored.is_none());
                assert!(matches!(
                    position(&view, 1, 2, 11, 2).unwrap(),
                    Position::Hot { .. }
                ));
            } else {
                assert!(stored.unwrap().starts_with(b"MREF"));
                let error = read_version_projected(&view, 1, 2, 11, 2, 1, Some(&[true, false]))
                    .unwrap_err();
                assert_eq!(crate::types::storage(error).code, 1037);
                assert!(matches!(
                    position(&view, 1, 2, 11, 2).unwrap(),
                    Position::Block { .. }
                ));
                assert_eq!(
                    committed(publisher.publish(3, None, None, |_, _| panic!("retry applied"))),
                    3
                );
                let directory = catalog::catalog_snapshot(view.snapshot(), 1, 2).unwrap();
                let block = directory.block_pages().next_page(1).unwrap().remove(0);
                let reference = block.columns.iter().find(|r| r.column_id == 2).unwrap();
                let old_payload =
                    catalog::read_column(view.snapshot(), 1, 2, 31, reference, 65536).unwrap();
                let tx = db.begin_write().unwrap();
                tx.column_put(format::column_key(1, 2, 31, 2), old_payload)
                    .unwrap();
                tx.commit().unwrap();
                let damaged_view = publisher.read_view().unwrap();
                assert!(read_version(&damaged_view, 1, 2, 11, 2, 65536).is_err());
                assert_eq!(
                    read_version_projected(&damaged_view, 1, 2, 11, 2, 65536, Some(&[false, true]))
                        .unwrap(),
                    Some(vec![Cell::Null, Cell::Int(90)])
                );
                assert!(read_version(&view, 1, 2, 11, 2, 65536).is_ok());
                let object = root.join("db/column-objects/000000000000001f.mobj");
                let mut damaged = std::fs::read(&object).unwrap();
                damaged[0] ^= 1;
                std::fs::write(&object, damaged).unwrap();
                assert!(read_version(&view, 1, 2, 11, 2, 65536).is_err());
                std::fs::remove_file(&object).unwrap();
                assert!(read_version(&view, 1, 2, 11, 2, 65536).is_err());
            }
        }
        std::fs::remove_dir_all(root).unwrap();
    }
}
#[test]
fn rocks_enabled_layout_preserves_marker_through_writes_seal_and_reopen() {
    let dir = path("history");
    let (schema, cat) = schema();
    {
        let db = Database::builder().create(&dir).unwrap();
        let publisher = mvcc::Publisher::open(&db).unwrap();
        let tx = db.begin_write().unwrap();
        committed(mvcc::Publisher::publish_in(tx, 1, None, None, |tx, _| {
            tx.open_table(crate::storage::CATALOG)?;
            catalog::create(tx, 1, 2, &cat)?;
            catalog::activate_new_table(tx, 1, 2)
        }));
        let a = put(&db, 2, 11, None, 9, Some(90));
        let b = put(&db, 3, 12, None, 2, Some(20));
        let old = publisher.read_view().unwrap();
        assert_eq!(
            lookup(&old, 1, 2, 7, &key(9), 100, 10000).unwrap(),
            Some((11, a))
        );
        assert_eq!(
            read_version(&old, 1, 2, 11, a, 1024 * 1024).unwrap(),
            Some(vec![Cell::Int(9), Cell::Int(90)])
        );
        let candidate = prepare_seal(
            &old,
            1,
            2,
            31,
            &[0],
            &[(11, a), (12, b)],
            SealBudget {
                max_rows: 10,
                max_bytes: 65536,
                max_blocks: 10,
            },
        )
        .unwrap();
        committed(publish_seal(db.begin_write().unwrap(), 4, 99, candidate));
        let sealed = publisher.read_view().unwrap();
        let catalog::TableLayout::Column(directory) = catalog::table_layout(&sealed, 1, 2).unwrap()
        else {
            panic!("authoritative layout marker was lost after sealing");
        };
        assert_eq!(directory.block_count, 1);
        assert!(matches!(
            position(&sealed, 1, 2, 12, b).unwrap(),
            Position::Block {
                block: 31,
                offset: 0
            }
        ));
        assert!(matches!(
            position(&sealed, 1, 2, 11, a).unwrap(),
            Position::Block {
                block: 31,
                offset: 1
            }
        ));
        assert!(matches!(
            position(&old, 1, 2, 11, a).unwrap(),
            Position::Hot { .. }
        ));
        assert_eq!(
            rows(&sealed, &schema),
            vec![
                vec![Cell::Int(2), Cell::Int(20)],
                vec![Cell::Int(9), Cell::Int(90)]
            ]
        );
        let c = put(&db, 5, 11, Some(a), 4, Some(40));
        let updated = publisher.read_view().unwrap();
        assert_eq!(
            lookup(&updated, 1, 2, 7, &key(9), 100, 10000).unwrap(),
            None
        );
        assert_eq!(
            lookup(&updated, 1, 2, 7, &key(4), 100, 10000).unwrap(),
            Some((11, c))
        );
        assert_eq!(
            rows(&updated, &schema),
            vec![
                vec![Cell::Int(2), Cell::Int(20)],
                vec![Cell::Int(4), Cell::Int(40)]
            ]
        );
        assert_eq!(
            read_version(&updated, 1, 2, 11, a, 1024 * 1024).unwrap(),
            Some(vec![Cell::Int(9), Cell::Int(90)])
        );
        assert_eq!(
            rows(&sealed, &schema),
            vec![
                vec![Cell::Int(2), Cell::Int(20)],
                vec![Cell::Int(9), Cell::Int(90)]
            ]
        );
        let candidate = prepare_seal(
            &updated,
            1,
            2,
            32,
            &[0],
            &[(11, c)],
            SealBudget {
                max_rows: 10,
                max_bytes: 65536,
                max_blocks: 10,
            },
        )
        .unwrap();
        committed(publish_seal(db.begin_write().unwrap(), 6, 99, candidate));
        let d = put(&db, 7, 11, Some(c), 4, None);
        let deleted = publisher.read_view().unwrap();
        assert_eq!(
            lookup(&deleted, 1, 2, 7, &key(4), 100, 10000).unwrap(),
            None
        );
        assert_eq!(
            read_version(&deleted, 1, 2, 11, d, 1024 * 1024).unwrap(),
            None
        );
        assert_eq!(
            rows(&deleted, &schema),
            vec![vec![Cell::Int(2), Cell::Int(20)]]
        );
        assert_eq!(
            rows(&updated, &schema),
            vec![
                vec![Cell::Int(2), Cell::Int(20)],
                vec![Cell::Int(4), Cell::Int(40)]
            ]
        );
    }
    {
        let db = Database::builder().open(&dir).unwrap();
        let publisher = mvcc::Publisher::open(&db).unwrap();
        let view = publisher.read_view().unwrap();
        assert_eq!(
            rows(&view, &schema),
            vec![vec![Cell::Int(2), Cell::Int(20)]]
        );
        let catalog::TableLayout::Column(directory) = catalog::table_layout(&view, 1, 2).unwrap()
        else {
            panic!("authoritative layout marker was lost after reopen");
        };
        assert_eq!(directory.block_count, 2);
        assert_eq!(publisher.resolve(6).unwrap(), Some(6));
        assert!(matches!(
            position(&view, 1, 2, 11, 5).unwrap(),
            Position::Block {
                block: 32,
                offset: 0
            }
        ));
    }
    std::fs::remove_dir_all(dir).unwrap();
}
#[test]
fn rocks_stale_candidate_conflicts_budgets_and_atomic_failure() {
    let dir = path("conflicts");
    {
        let db = Database::builder().create(&dir).unwrap();
        let publisher = mvcc::Publisher::open(&db).unwrap();
        let (_, cat) = schema();
        committed(publisher.publish(1, None, None, |tx, _| catalog::create(tx, 1, 2, &cat)));
        let first = put(&db, 2, 1, None, 1, Some(10));
        let view = publisher.read_view().unwrap();
        assert!(
            prepare_seal(
                &view,
                1,
                2,
                10,
                &[0],
                &[(1, first)],
                SealBudget {
                    max_rows: 0,
                    max_bytes: 65536,
                    max_blocks: 10
                },
            )
            .is_err()
        );
        assert!(
            prepare_seal(
                &view,
                1,
                2,
                10,
                &[0],
                &[(1, first)],
                SealBudget {
                    max_rows: 5,
                    max_bytes: 1,
                    max_blocks: 10
                },
            )
            .is_err()
        );
        let stale = prepare_seal(
            &view,
            1,
            2,
            10,
            &[0],
            &[(1, first)],
            SealBudget {
                max_rows: 5,
                max_bytes: 65536,
                max_blocks: 10,
            },
        )
        .unwrap();
        let second = put(&db, 3, 1, Some(first), 1, Some(11));
        assert!(matches!(
            publish_seal(db.begin_write().unwrap(), 4, 99, stale),
            mvcc::CommitOutcome::Rejected(_)
        ));
        assert!(publisher.resolve(4).unwrap().is_none());
        assert!(matches!(
            publisher.publish(5, None, None, |tx, seq| commit_row(
                tx,
                1,
                2,
                Some(7),
                seq,
                RowMutation {
                    row_id: 1,
                    expected: Some(first),
                    sort_key: key(1),
                    row: Some(vec![Cell::Int(1), Cell::Int(12)])
                },
            )),
            mvcc::CommitOutcome::Rejected(_)
        ));
        assert!(matches!(
            publisher.publish(6, None, None, |tx, seq| {
                commit_row(
                    tx,
                    1,
                    2,
                    Some(7),
                    seq,
                    RowMutation {
                        row_id: 2,
                        expected: None,
                        sort_key: key(2),
                        row: Some(vec![Cell::Int(2), Cell::Int(20)]),
                    },
                )?;
                Err(invalid("injected failure"))
            }),
            mvcc::CommitOutcome::Rejected(_)
        ));
        let current = publisher.read_view().unwrap();
        assert_eq!(
            lookup(&current, 1, 2, 7, &key(1), 100, 10000).unwrap(),
            Some((1, second))
        );
        assert_eq!(
            lookup(&current, 1, 2, 7, &key(2), 100, 10000).unwrap(),
            None
        );
        assert!(publisher.resolve(6).unwrap().is_none());
        assert!(scan_inputs(&current, 1, 2, 1, 1).is_err());
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn rocks_seal_ignores_unrelated_writes_and_tracks_only_hot_heads() {
    let dir = path("hot-index");
    {
        let db = Database::builder().create(&dir).unwrap();
        let publisher = mvcc::Publisher::open(&db).unwrap();
        let (sql_schema, cat) = schema();
        committed(publisher.publish(1, None, None, |tx, _| catalog::create(tx, 1, 2, &cat)));
        let first = put(&db, 2, 1, None, 1, Some(10));
        let second = put(&db, 3, 2, None, 2, Some(20));
        let old = publisher.read_view().unwrap();
        let candidate = prepare_seal(
            &old,
            1,
            2,
            10,
            &[0],
            &[(1, first), (2, second)],
            SealBudget {
                max_rows: 5,
                max_bytes: 65536,
                max_blocks: 10,
            },
        )
        .unwrap();
        let third = put(&db, 4, 3, None, 3, Some(30));
        committed(publish_seal(db.begin_write().unwrap(), 5, 99, candidate));
        assert_eq!(
            rows(&old, &sql_schema),
            vec![
                vec![Cell::Int(1), Cell::Int(10)],
                vec![Cell::Int(2), Cell::Int(20)]
            ]
        );
        let current = publisher.read_view().unwrap();
        let inputs = scan_inputs(&current, 1, 2, 1, 65536).unwrap();
        assert_eq!(inputs.deltas.len(), 1);
        assert_eq!(
            (inputs.deltas[0].row_id, inputs.deltas[0].begin_seq),
            (3, third)
        );
        assert_eq!(rows(&current, &sql_schema).len(), 3);
        drop(current);
        let updated = put(&db, 6, 1, Some(first), 1, Some(11));
        let deleted = put(&db, 7, 2, Some(second), 2, None);
        let current = publisher.read_view().unwrap();
        assert_eq!(
            scan_inputs(&current, 1, 2, 10, 65536).unwrap().deltas.len(),
            3
        );
        assert_eq!(
            rows(&current, &sql_schema),
            vec![
                vec![Cell::Int(1), Cell::Int(11)],
                vec![Cell::Int(3), Cell::Int(30)]
            ]
        );
        assert_eq!(
            lookup(&current, 1, 2, 7, &key(1), 20, 65536).unwrap(),
            Some((1, updated))
        );
        assert_eq!(lookup(&current, 1, 2, 7, &key(2), 20, 65536).unwrap(), None);
        assert_eq!(hot_row(&current, 1, 2, 2, deleted).unwrap().row, None);
    }
    {
        let db = Database::builder().open(&dir).unwrap();
        let view = mvcc::Publisher::open(&db).unwrap().read_view().unwrap();
        assert_eq!(
            rows(&view, &schema().0),
            vec![
                vec![Cell::Int(1), Cell::Int(11)],
                vec![Cell::Int(3), Cell::Int(30)]
            ]
        );
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn point_decode_sealed_offsets_preserves_snapshots_updates_and_deletes() {
    let dir = path("point-offset-mvcc");
    {
        let db = Database::builder().create(&dir).unwrap();
        let publisher = mvcc::Publisher::open(&db).unwrap();
        let (_, cat) = schema();
        committed(publisher.publish(1, None, None, |tx, _| catalog::create(tx, 1, 2, &cat)));
        let first = put(&db, 2, 1, None, 1, Some(10));
        let second = put(&db, 3, 2, None, 2, Some(20));
        let view = publisher.read_view().unwrap();
        let candidate = prepare_seal(
            &view,
            1,
            2,
            10,
            &[0],
            &[(1, first), (2, second)],
            SealBudget {
                max_rows: 10,
                max_bytes: 65536,
                max_blocks: 10,
            },
        )
        .unwrap();
        drop(view);
        committed(publish_seal(db.begin_write().unwrap(), 4, 99, candidate));
        let old = publisher.read_view().unwrap();
        let updated = put(&db, 5, 1, Some(first), 1, Some(11));
        let deleted = put(&db, 6, 2, Some(second), 2, None);
        let current = publisher.read_view().unwrap();
        for (id, seq, expected) in [(1, first, 10), (2, second, 20)] {
            assert_eq!(
                read_version_projected(&old, 1, 2, id, seq, 65536, Some(&[false, true])).unwrap(),
                Some(vec![Cell::Null, Cell::Int(expected)])
            );
        }
        assert_eq!(
            lookup(&current, 1, 2, 7, &key(1), 20, 65536).unwrap(),
            Some((1, updated))
        );
        assert_eq!(
            read_version_projected(&current, 1, 2, 1, updated, 65536, Some(&[false, true]))
                .unwrap(),
            Some(vec![Cell::Int(1), Cell::Int(11)])
        );
        assert_eq!(lookup(&current, 1, 2, 7, &key(2), 20, 65536).unwrap(), None);
        assert_eq!(
            read_version_projected(&current, 1, 2, 2, deleted, 65536, Some(&[false, true]))
                .unwrap(),
            None
        );
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn rocks_seal_statistics_reopen_prune_update_null_and_rollback() {
    use super::super::column_engine_read::{self as read, PruneOp, PrunePredicate};
    let dir = path("stats");
    let (mut schema, _) = schema();
    schema.fields[1].nullable = true;
    let cat = catalog::SchemaVersion::new(1, schema.fields.clone(), vec![]).unwrap();
    let run = |view: &mvcc::ReadView<'_>, pred: &PrunePredicate| {
        let snapshot = catalog::catalog_snapshot(view.snapshot(), 1, 2).unwrap();
        let inputs = scan_inputs(view, 1, 2, 100, 1_000_000).unwrap();
        let mut result = Vec::new();
        let trace = read::scan(
            view,
            1,
            2,
            read::ScanRequest {
                schema: &schema,
                projection: &[false, true],
                predicate_columns: &[true, false],
                inputs: &inputs,
                budget: 1_000_000,
                cancel: &AtomicBool::new(false),
            },
            |block| Ok(pred.may_match_block(block, &snapshot.schema)),
            |row| {
                Ok(match &pred.op {
                    PruneOp::Eq(Cell::Int(v)) => row[0] == Cell::Int(*v),
                    _ => false,
                })
            },
            |batch| {
                for i in 0..batch.rows() {
                    result.push(batch.row(i).value(1)?.into_cell());
                }
                Ok(true)
            },
        )
        .unwrap();
        (trace, result)
    };
    {
        let db = Database::builder().create(&dir).unwrap();
        let publisher = mvcc::Publisher::open(&db).unwrap();
        committed(publisher.publish(1, None, None, |tx, _| catalog::create(tx, 1, 2, &cat)));
        let a = committed(publisher.publish(2, None, None, |tx, seq| {
            commit_row(
                tx,
                1,
                2,
                Some(7),
                seq,
                RowMutation {
                    row_id: 1,
                    expected: None,
                    sort_key: key(1),
                    row: Some(vec![Cell::Int(1), Cell::Null]),
                },
            )
        }));
        let b = put(&db, 3, 2, None, 9, Some(20));
        let initial = publisher.read_view().unwrap();
        let candidate = prepare_seal(
            &initial,
            1,
            2,
            10,
            &[0],
            &[(1, a), (2, b)],
            SealBudget {
                max_rows: 10,
                max_bytes: 65536,
                max_blocks: 10,
            },
        )
        .unwrap();
        committed(publish_seal(db.begin_write().unwrap(), 4, 99, candidate));
        let c = put(&db, 5, 3, None, 101, Some(1000));
        let v = publisher.read_view().unwrap();
        let candidate = prepare_seal(
            &v,
            1,
            2,
            11,
            &[0],
            &[(3, c)],
            SealBudget {
                max_rows: 10,
                max_bytes: 65536,
                max_blocks: 10,
            },
        )
        .unwrap();
        committed(publish_seal(db.begin_write().unwrap(), 6, 99, candidate));
        let old = publisher.read_view().unwrap();
        let eq = |n| PrunePredicate {
            column_id: 2,
            kind: Kind::Int,
            op: PruneOp::Eq(Cell::Int(n)),
        };
        let (trace, result) = run(&old, &eq(1));
        assert_eq!(result, vec![Cell::Null]);
        assert_eq!(trace.blocks, vec![10]);
        assert_eq!(trace.columns, vec![(10, 0), (10, 1), (10, 2), (10, 3)]);
        let directory = catalog::catalog_snapshot(old.snapshot(), 1, 2).unwrap();
        let blocks = directory.block_pages().next_page(10).unwrap();
        assert_eq!(blocks.len(), 2);
        // All probes lie inside the persisted ZoneMap, so a miss is Bloom-only.
        assert!((2..9).any(|n| !eq(n).may_match_block(&blocks[0], &directory.schema)));
        let null = PrunePredicate {
            column_id: 3,
            kind: Kind::Int,
            op: PruneOp::IsNull,
        };
        assert!(null.may_match_block(&blocks[0], &directory.schema));
        assert!(!null.may_match_block(&blocks[1], &directory.schema));
        let inputs = scan_inputs(&old, 1, 2, 100, 1_000_000).unwrap();
        let mut projected = Vec::new();
        let key_only = read::scan(
            &old,
            1,
            2,
            read::ScanRequest {
                schema: &schema,
                projection: &[true, false],
                predicate_columns: &[true, false],
                inputs: &inputs,
                budget: 1_000_000,
                cancel: &AtomicBool::new(false),
            },
            |block| Ok(eq(1).may_match_block(block, &directory.schema)),
            |row| Ok(row[0] == Cell::Int(1)),
            |batch| {
                for i in 0..batch.rows() {
                    projected.push(batch.row(i).value(0)?.into_cell());
                }
                Ok(true)
            },
        )
        .unwrap();
        assert_eq!(projected, vec![Cell::Int(1)]);
        assert_eq!(key_only.columns, vec![(10, 0), (10, 1), (10, 2)]);
        let mut null_rows = Vec::new();
        let null_trace = read::scan(
            &old,
            1,
            2,
            read::ScanRequest {
                schema: &schema,
                projection: &[true, false],
                predicate_columns: &[false, true],
                inputs: &inputs,
                budget: 1_000_000,
                cancel: &AtomicBool::new(false),
            },
            |block| Ok(null.may_match_block(block, &directory.schema)),
            |row| Ok(matches!(row[1], Cell::Null)),
            |batch| {
                for i in 0..batch.rows() {
                    null_rows.push(batch.row(i).value(0)?.into_cell());
                }
                Ok(true)
            },
        )
        .unwrap();
        assert_eq!(null_rows, vec![Cell::Int(1)]);
        assert_eq!(null_trace.blocks, vec![10]);
        assert!(!null_trace.columns.iter().any(|(id, _)| *id == 11));
        let mut legacy = blocks[0].clone();
        legacy.statistics = Some(legacy.column_statistics[0].payload.clone());
        legacy.column_statistics.clear();
        assert!(eq(100).may_match_block(&legacy, &directory.schema));
        let json = serde_json::to_value(&legacy).unwrap();
        let mut json = json.as_object().unwrap().clone();
        json.remove("column_statistics");
        let decoded: catalog::BlockMeta = serde_json::from_value(json.into()).unwrap();
        assert!(eq(100).may_match_block(&decoded, &directory.schema));
        let mut damaged = blocks[0].clone();
        damaged
            .column_statistics
            .iter_mut()
            .find(|s| s.column_id == 2)
            .unwrap()
            .payload[4] ^= 1;
        assert!(eq(100).may_match_block(&damaged, &directory.schema));
        let mut duplicate = blocks[0].clone();
        duplicate.column_statistics.push(
            duplicate
                .column_statistics
                .iter()
                .find(|s| s.column_id == 2)
                .unwrap()
                .clone(),
        );
        assert!(eq(100).may_match_block(&duplicate, &directory.schema));
        let mut wrong_version = blocks[0].clone();
        wrong_version
            .column_statistics
            .iter_mut()
            .find(|s| s.column_id == 2)
            .unwrap()
            .schema_version += 1;
        assert!(eq(100).may_match_block(&wrong_version, &directory.schema));
        let wrong_kind = PrunePredicate {
            column_id: 2,
            kind: Kind::Uint64,
            op: PruneOp::Eq(Cell::UInt(100)),
        };
        assert!(wrong_kind.may_match_block(&blocks[0], &directory.schema));
        let _updated = put(&db, 7, 1, Some(a), 100, Some(999));
        let current = publisher.read_view().unwrap();
        let (trace, mut result) = run(&current, &eq(100));
        result.sort_by_key(|c| match c {
            Cell::Int(n) => *n,
            _ => 0,
        });
        assert_eq!(result, vec![Cell::Int(999)]);
        assert!(trace.blocks.is_empty());
        let (trace_101, result_101) = run(&current, &eq(101));
        assert_eq!(trace_101.blocks, vec![11]);
        assert_eq!(result_101, vec![Cell::Int(1000)]);
        assert!(!trace.columns.iter().any(|(id, _)| *id == 10));
        assert_eq!(run(&old, &eq(1)).1, vec![Cell::Null]);
        put(&db, 8, 2, Some(b), 9, None);
        let deleted = publisher.read_view().unwrap();
        assert!(run(&deleted, &eq(9)).1.is_empty());
        assert_eq!(run(&old, &eq(9)).1, vec![Cell::Int(20)]);
        let d = put(&db, 9, 4, None, 4, Some(40));
        let before = publisher.read_view().unwrap();
        let candidate = prepare_seal(
            &before,
            1,
            2,
            12,
            &[0],
            &[(4, d)],
            SealBudget {
                max_rows: 10,
                max_bytes: 65536,
                max_blocks: 10,
            },
        )
        .unwrap();
        assert!(matches!(
            publisher.publish(10, None, None, |tx, _| {
                candidate.apply(tx)?;
                Err(invalid("injected after seal publication"))
            }),
            mvcc::CommitOutcome::Rejected(_)
        ));
        let after = publisher.read_view().unwrap();
        assert!(
            after
                .snapshot()
                .column_get(format::column_key(1, 2, 12, 2))
                .unwrap()
                .is_none()
        );
        assert_eq!(
            catalog::catalog_snapshot(after.snapshot(), 1, 2)
                .unwrap()
                .block_count,
            2
        );
        assert!(matches!(
            position(&after, 1, 2, 4, d).unwrap(),
            Position::Hot { .. }
        ));
    }
    {
        let db = Database::builder().open(&dir).unwrap();
        let publisher = mvcc::Publisher::open(&db).unwrap();
        let view = publisher.read_view().unwrap();
        let pred = PrunePredicate {
            column_id: 2,
            kind: Kind::Int,
            op: PruneOp::Eq(Cell::Int(100)),
        };
        let (trace, mut result) = run(&view, &pred);
        result.sort_by_key(|c| match c {
            Cell::Int(n) => *n,
            _ => 0,
        });
        assert!(trace.blocks.is_empty());
        assert_eq!(result, vec![Cell::Int(999)]);
        // A previously published candidate may have only the legacy,
        // unbound field. Re-publish its real column references unchanged.
        let directory = catalog::catalog_snapshot(view.snapshot(), 1, 2).unwrap();
        let mut blocks = directory.block_pages().next_page(10).unwrap();
        blocks[0].statistics = Some(blocks[0].column_statistics[0].payload.clone());
        blocks[0].column_statistics.clear();
        committed(publisher.publish(11, None, None, |tx, _| {
            catalog::publish(tx, 1, 2, directory.generation, &directory.schema, &blocks)
        }));
    }
    {
        let db = Database::builder().open(&dir).unwrap();
        let publisher = mvcc::Publisher::open(&db).unwrap();
        let view = publisher.read_view().unwrap();
        let pred = PrunePredicate {
            column_id: 2,
            kind: Kind::Int,
            op: PruneOp::Eq(Cell::Int(100)),
        };
        let (trace, result) = run(&view, &pred);
        assert_eq!(trace.blocks, vec![10]);
        assert_eq!(result, vec![Cell::Int(999)]);
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn rocks_no_primary_key_sorts_by_row_id_and_retains_duplicates() {
    let dir = path("no-primary");
    {
        let db = Database::builder().create(&dir).unwrap();
        let publisher = mvcc::Publisher::open(&db).unwrap();
        let (schema, cat) = schema();
        committed(publisher.publish(1, None, None, |tx, _| catalog::create(tx, 1, 2, &cat)));
        let write = |txn_id, row_id| {
            committed(publisher.publish(txn_id, None, None, |tx, seq| {
                commit_row(
                    tx,
                    1,
                    2,
                    None,
                    seq,
                    RowMutation {
                        row_id,
                        expected: None,
                        sort_key: vec![],
                        row: Some(vec![Cell::Int(7), Cell::Int(7)]),
                    },
                )
            }))
        };
        let first = write(2, 15);
        let second = write(3, 3);
        let view = publisher.read_view().unwrap();
        let candidate = prepare_seal(
            &view,
            1,
            2,
            9,
            &[],
            &[(15, first), (3, second)],
            SealBudget {
                max_rows: 4,
                max_bytes: 65536,
                max_blocks: 4,
            },
        )
        .unwrap();
        committed(publish_seal(db.begin_write().unwrap(), 4, 99, candidate));
        let view = publisher.read_view().unwrap();
        assert!(matches!(
            position(&view, 1, 2, 3, second).unwrap(),
            Position::Block {
                block: 9,
                offset: 0
            }
        ));
        assert!(matches!(
            position(&view, 1, 2, 15, first).unwrap(),
            Position::Block {
                block: 9,
                offset: 1
            }
        ));
        assert_eq!(
            rows(&view, &schema),
            vec![vec![Cell::Int(7), Cell::Int(7)]; 2]
        );
    }
    std::fs::remove_dir_all(dir).unwrap();
}
