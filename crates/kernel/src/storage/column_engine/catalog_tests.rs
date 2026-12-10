use super::*;
use crate::kv::{Database, ReadableDatabase};
use std::sync::atomic::{AtomicU64, Ordering};
static NEXT: AtomicU64 = AtomicU64::new(0);
struct TestDir(std::path::PathBuf);
impl TestDir {
    fn new() -> Self {
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("mors-column-catalog-{}-{id}", std::process::id()));
        Self(path)
    }
    fn open(&self) -> Database {
        Database::builder().create(&self.0).unwrap()
    }
}
impl Drop for TestDir {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).unwrap();
    }
}
fn field(name: &str) -> Field {
    serde_json::from_value(serde_json::json!({"name": name, "kind": "Int", "nullable": false}))
        .unwrap()
}
#[test]
fn frozen_schema_checks_fields_and_sql_index_identity() {
    let column = SchemaVersion::new(1, vec![field("v")], vec![]).unwrap();
    let mut sql: crate::types::Schema = serde_json::from_value(serde_json::json!({
        "fields": [field("v")],
        "indexes": [{"id": 7, "name": "idx", "columns": [0], "unique": true}]
    }))
    .unwrap();
    validate_frozen_sql_schema(&column, &sql).unwrap();
    let index = sql.indexes[0].clone();
    sql.indexes.push(index.clone());
    assert!(validate_frozen_sql_schema(&column, &sql).is_err());
    sql.indexes.pop();
    sql.indexes[0].columns[0] = 1;
    assert!(validate_frozen_sql_schema(&column, &sql).is_err());
    sql.indexes[0] = index;
    sql.fields[0].name = "other".into();
    assert!(validate_frozen_sql_schema(&column, &sql).is_err());
}

fn gc_object_block(
    tx: &WriteTransaction,
    objects: &super::super::column_objects::ColumnObjects,
    table: u64,
    id: u64,
) -> BlockMeta {
    let mut columns = Vec::new();
    for column in 0..3 {
        let (kind, values) = if column < 2 {
            (
                crate::types::Kind::Uint64,
                vec![crate::types::Cell::UInt(2), crate::types::Cell::UInt(3)],
            )
        } else {
            (
                crate::types::Kind::Int,
                vec![crate::types::Cell::Int(2), crate::types::Cell::Int(3)],
            )
        };
        let data = super::super::column_format::encode_column(&kind, 1, &values)
            .unwrap()
            .bytes;
        columns.push((column, data));
    }
    let inputs: Vec<_> = columns
        .iter()
        .map(|(column, data)| (id, *column, data.as_slice()))
        .collect();
    let ranges = objects.persist(id, &inputs, 1024 * 1024).unwrap();
    mark_object_block(tx, 1, table, id).unwrap();
    let mut refs = Vec::new();
    for range in ranges {
        let location = ObjectLocation {
            object_id: range.object_id,
            block_id: range.block_id,
            column_id: range.column_id,
            offset: range.offset,
            len: range.len,
            checksum: range.checksum,
            directory_index: range.directory_index,
        };
        tx.column_put(
            column_key(1, table, id, range.column_id),
            encode_object_location(&location).unwrap(),
        )
        .unwrap();
        refs.push(ColumnRef {
            column_id: range.column_id,
            bytes: range.len,
            checksum: range.checksum,
        });
    }
    BlockMeta {
        block_id: id,
        schema_version: 1,
        rows: 2,
        encoded_bytes: refs.iter().map(|c| c.bytes).sum(),
        block_indexed: false,
        primary_columns: Vec::new(),
        min_row_id: None,
        max_row_id: None,
        min_sort_key: None,
        max_sort_key: None,
        coverage_token: None,
        statistics: None,
        filter: None,
        column_statistics: Vec::new(),
        columns: refs,
    }
}

fn gc_named(tx: &WriteTransaction, table: u64, id: u64) {
    let pinned = pin_generation(tx, 1, table, id, 0).unwrap();
    retain_named(
        tx,
        1,
        table,
        id,
        NamedSnapshotRoot {
            read_seq: 0,
            pinned,
            private_row_count: 0,
            private_overlay_count: 0,
            private_digest: [0; 32],
        },
    )
    .unwrap();
}

#[test]
fn gc_named_roots_are_independent_and_readers_protect_released_generations() {
    let root = TestDir::new();
    let db = root.open();
    super::super::column_mvcc::Publisher::open(&db).unwrap();
    let view = db.begin_read().unwrap();
    let object_root = view.create_column_object_root().unwrap().to_owned();
    let objects = super::super::column_objects::ColumnObjects::open(&object_root).unwrap();
    drop(view);
    let schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
    let tx = db.begin_write().unwrap();
    create(&tx, 1, 2, &schema).unwrap();
    create(&tx, 1, 3, &schema).unwrap();
    let a1 = gc_object_block(&tx, &objects, 2, 10);
    let shared = gc_object_block(&tx, &objects, 2, 11);
    let b1 = gc_object_block(&tx, &objects, 3, 20);
    publish(&tx, 1, 2, 0, &schema, &[a1, shared.clone()]).unwrap();
    publish(&tx, 1, 3, 0, &schema, &[b1]).unwrap();
    tx.commit().unwrap();
    let tx = db.begin_write().unwrap();
    gc_named(&tx, 2, 1);
    tx.commit().unwrap();
    let tx = db.begin_write().unwrap();
    let a2 = gc_object_block(&tx, &objects, 2, 12);
    let b2 = gc_object_block(&tx, &objects, 3, 21);
    publish(&tx, 1, 2, 1, &schema, &[shared, a2]).unwrap();
    publish(&tx, 1, 3, 1, &schema, &[b2]).unwrap();
    tx.commit().unwrap();
    let tx = db.begin_write().unwrap();
    gc_named(&tx, 2, 2);
    tx.commit().unwrap();
    let tx = db.begin_write().unwrap();
    let live = gc_object_block(&tx, &objects, 2, 13);
    publish(&tx, 1, 2, 2, &schema, &[live]).unwrap();
    tx.commit().unwrap();
    let file = |id| object_root.join(format!("{id:016x}.mobj"));
    let tx = db.begin_write().unwrap();
    retain(
        &tx,
        1,
        3,
        "history",
        RetentionRoot {
            kind: RootKind::Pitr,
            read_seq: 0,
        },
    )
    .unwrap();
    tx.commit().unwrap();
    assert_eq!(reclaim_unreachable_objects(&db).unwrap(), 0);
    assert!(file(20).exists());
    let tx = db.begin_write().unwrap();
    release(&tx, 1, 3, RootKind::Pitr, "history").unwrap();
    tx.commit().unwrap();
    assert_eq!(reclaim_unreachable_objects(&db).unwrap(), 1);
    assert!(!file(20).exists());
    let view = db.begin_read().unwrap();
    assert!(view.column_get(block_key(1, 3, 1, 20)).unwrap().is_none());
    inspect_named_roots(&view).unwrap();
    assert!(file(10).exists() && file(11).exists() && file(12).exists());
    drop(view);
    let tx = db.begin_write().unwrap();
    release_named(&tx, 1, 2, 1).unwrap();
    tx.commit().unwrap();
    assert_eq!(reclaim_unreachable_objects(&db).unwrap(), 1);
    assert!(!file(10).exists());
    assert!(file(11).exists() && file(12).exists());
    let reader = db.begin_read().unwrap();
    let tx = db.begin_write().unwrap();
    release_named(&tx, 1, 2, 2).unwrap();
    tx.commit().unwrap();
    assert_eq!(
        reclaim_unreachable_objects(&db).unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    assert!(file(11).exists() && file(12).exists());
    drop(reader);
    assert_eq!(reclaim_unreachable_objects(&db).unwrap(), 2);
    assert!(!file(11).exists() && !file(12).exists());
    assert!(file(13).exists() && file(21).exists());
}

#[test]
fn gc_clamps_floor_to_named_root_for_v88_readers() {
    use super::super::column_mvcc::{CommitOutcome, Publisher};
    let root = TestDir::new();
    let db = root.open();
    let publisher = Publisher::open(&db).unwrap();
    let schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
    let tx = db.begin_write().unwrap();
    create(&tx, 1, 2, &schema).unwrap();
    create(&tx, 1, 3, &schema).unwrap();
    tx.commit().unwrap();
    let tx = db.begin_write().unwrap();
    gc_named(&tx, 2, 1);
    tx.commit().unwrap();
    assert!(matches!(
        publisher.publish(42, None, None, |_, _| Ok(())),
        CommitOutcome::Committed(_)
    ));
    reclaim_unreachable_objects(&db).unwrap();
    let view = db.begin_read().unwrap();
    let retention = retention_snapshot(&view, 1, 2).unwrap();
    assert_eq!(retention.floor, 0);
    assert_eq!(retention_snapshot(&view, 1, 3).unwrap().floor, 1);
    assert!(
        retention
            .named
            .values()
            .all(|root| root.read_seq >= retention.floor)
    );
    inspect_named_roots(&view).unwrap();
    drop(view);
    let tx = db.begin_write().unwrap();
    let mut invalid_retention = lock_retention(&tx, 1, 2).unwrap();
    invalid_retention.floor = 1;
    tx.column_put(retention_key(1, 2), encode(&invalid_retention).unwrap())
        .unwrap();
    tx.commit().unwrap();
    let view = db.begin_read().unwrap();
    assert_eq!(
        inspect_named_roots(&view).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
    drop(view);
    let tx = db.begin_write().unwrap();
    tx.column_put(retention_key(1, 2), encode(&retention).unwrap())
        .unwrap();
    retain(
        &tx,
        1,
        2,
        "current",
        RetentionRoot {
            kind: RootKind::Pitr,
            read_seq: 1,
        },
    )
    .unwrap();
    tx.commit().unwrap();
    reclaim_unreachable_objects(&db).unwrap();
}

#[test]
fn gc_protects_phase_one_objects_across_release_and_publish() {
    for release_root in [false, true] {
        let root = TestDir::new();
        let db = root.open();
        super::super::column_mvcc::Publisher::open(&db).unwrap();
        let view = db.begin_read().unwrap();
        let object_root = view.create_column_object_root().unwrap().to_owned();
        let objects = super::super::column_objects::ColumnObjects::open(&object_root).unwrap();
        drop(view);
        let schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
        let tx = db.begin_write().unwrap();
        create(&tx, 1, 2, &schema).unwrap();
        let old = gc_object_block(&tx, &objects, 2, 10);
        publish(&tx, 1, 2, 0, &schema, &[old]).unwrap();
        tx.commit().unwrap();
        if release_root {
            let tx = db.begin_write().unwrap();
            gc_named(&tx, 2, 1);
            let live = gc_object_block(&tx, &objects, 2, 11);
            publish(&tx, 1, 2, 1, &schema, &[live]).unwrap();
            tx.commit().unwrap();
        }
        let old_file = object_root.join("000000000000000a.mobj");
        assert_eq!(
            reclaim_unreachable_objects_between(&db, false, || {
                let tx = db.begin_write()?;
                if release_root {
                    release_named(&tx, 1, 2, 1)?;
                } else {
                    let live = gc_object_block(&tx, &objects, 2, 11);
                    publish(&tx, 1, 2, 1, &schema, &[live])?;
                }
                tx.commit()?;
                Ok(())
            })
            .unwrap(),
            0
        );
        assert!(old_file.exists());
        let view = db.begin_read().unwrap();
        assert!(view.column_get(block_key(1, 2, 1, 10)).unwrap().is_some());
        assert!(view.column_get(column_key(1, 2, 10, 0)).unwrap().is_some());
        drop(view);
        assert_eq!(reclaim_unreachable_objects(&db).unwrap(), 1);
        assert!(!old_file.exists());
        let view = db.begin_read().unwrap();
        assert!(view.column_get(block_key(1, 2, 1, 10)).unwrap().is_none());
        assert!(view.column_get(column_key(1, 2, 10, 0)).unwrap().is_none());
        inspect_named_roots(&view).unwrap();
    }
}

#[test]
fn gc_preserves_intermediate_published_directory_objects() {
    let root = TestDir::new();
    let db = root.open();
    super::super::column_mvcc::Publisher::open(&db).unwrap();
    let view = db.begin_read().unwrap();
    let path = view.create_column_object_root().unwrap().to_owned();
    let objects = super::super::column_objects::ColumnObjects::open(&path).unwrap();
    drop(view);
    let schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
    let tx = db.begin_write().unwrap();
    create(&tx, 1, 2, &schema).unwrap();
    let block = gc_object_block(&tx, &objects, 2, 10);
    publish(&tx, 1, 2, 0, &schema, &[block]).unwrap();
    tx.commit().unwrap();
    reclaim_unreachable_objects_between(&db, false, || {
        for (generation, id) in [(1, 11), (2, 12)] {
            let tx = db.begin_write()?;
            let block = gc_object_block(&tx, &objects, 2, id);
            publish(&tx, 1, 2, generation, &schema, &[block])?;
            tx.commit()?;
        }
        Ok(())
    })
    .unwrap();
    assert!(path.join("000000000000000b.mobj").exists());
    assert!(
        db.begin_read()
            .unwrap()
            .column_get(block_key(1, 2, 2, 11))
            .unwrap()
            .is_some()
    );
    reclaim_unreachable_objects(&db).unwrap();
    assert!(!path.join("000000000000000b.mobj").exists());
    assert!(
        db.begin_read()
            .unwrap()
            .column_get(block_key(1, 2, 2, 11))
            .unwrap()
            .is_none()
    );
}

#[test]
fn gc_rejects_pruned_history_with_named_floor() {
    use super::super::column_mvcc::{CommitOutcome, Publisher};
    let root = TestDir::new();
    let db = root.open();
    let publisher = Publisher::open(&db).unwrap();
    let view = db.begin_read().unwrap();
    let path = view.create_column_object_root().unwrap().to_owned();
    let objects = super::super::column_objects::ColumnObjects::open(&path).unwrap();
    drop(view);
    let schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
    let tx = db.begin_write().unwrap();
    create(&tx, 1, 2, &schema).unwrap();
    let block = gc_object_block(&tx, &objects, 2, 10);
    publish(&tx, 1, 2, 0, &schema, &[block]).unwrap();
    tx.commit().unwrap();
    let tx = db.begin_write().unwrap();
    gc_named(&tx, 2, 1);
    tx.commit().unwrap();
    for (generation, id) in [(1, 11), (2, 12)] {
        assert!(matches!(
            publisher.publish(42 + generation, None, None, |_, _| Ok(())),
            CommitOutcome::Committed(_)
        ));
        let tx = db.begin_write().unwrap();
        let block = gc_object_block(&tx, &objects, 2, id);
        publish(&tx, 1, 2, generation, &schema, &[block]).unwrap();
        tx.commit().unwrap();
    }
    let tx = db.begin_write().unwrap();
    for (generation, id) in [(1, 10), (2, 11)] {
        retire(
            &tx,
            1,
            2,
            &Retirement {
                task: generation,
                generation,
                begin_seq: generation - 1,
                end_seq: generation,
                blocks: vec![id],
            },
        )
        .unwrap();
    }
    tx.commit().unwrap();
    let tx = db.begin_write().unwrap();
    retain(
        &tx,
        1,
        2,
        "before-gc",
        RetentionRoot {
            kind: RootKind::Pitr,
            read_seq: 1,
        },
    )
    .unwrap();
    release(&tx, 1, 2, RootKind::Pitr, "before-gc").unwrap();
    tx.commit().unwrap();
    reclaim_unreachable_objects(&db).unwrap();
    let view = db.begin_read().unwrap();
    assert_eq!(retention_snapshot(&view, 1, 2).unwrap().floor, 0);
    assert!(view.column_get(block_key(1, 2, 2, 11)).unwrap().is_none());
    drop(view);
    let tx = db.begin_write().unwrap();
    assert_eq!(
        retain(
            &tx,
            1,
            2,
            "future",
            RetentionRoot {
                kind: RootKind::Pitr,
                read_seq: 3
            }
        )
        .unwrap_err()
        .kind(),
        io::ErrorKind::InvalidData
    );
    release_named(&tx, 1, 2, 1).unwrap();
    tx.commit().unwrap();
    let tx = db.begin_write().unwrap();
    assert_eq!(
        retain(
            &tx,
            1,
            2,
            "old",
            RetentionRoot {
                kind: RootKind::Pitr,
                read_seq: 1
            }
        )
        .unwrap_err()
        .kind(),
        io::ErrorKind::InvalidData
    );
    retain(
        &tx,
        1,
        2,
        "current",
        RetentionRoot {
            kind: RootKind::Pitr,
            read_seq: 2,
        },
    )
    .unwrap();
    tx.commit().unwrap();
    reclaim_unreachable_objects(&db).unwrap();
    try_reclaim_unreachable_objects(&db).unwrap();
}

#[test]
fn retain_protected_history_after_watermark_advances() {
    use super::super::column_mvcc::{CommitOutcome, Publisher};
    for replace_generation in [false, true] {
        let root = TestDir::new();
        let db = root.open();
        let publisher = Publisher::open(&db).unwrap();
        let schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
        let tx = db.begin_write().unwrap();
        create(&tx, 1, 2, &schema).unwrap();
        let pitr = RetentionRoot {
            kind: RootKind::Pitr,
            read_seq: 0,
        };
        retain(&tx, 1, 2, "current", pitr.clone()).unwrap();
        tx.commit().unwrap();
        if replace_generation {
            let tx = db.begin_write().unwrap();
            publish(&tx, 1, 2, 0, &schema, &[]).unwrap();
            tx.commit().unwrap();
        }
        assert!(matches!(
            publisher.publish(42, None, None, |_, _| Ok(())),
            CommitOutcome::Committed(_)
        ));
        let tx = db.begin_write().unwrap();
        retain(&tx, 1, 2, "current", pitr).unwrap();
        retain(
            &tx,
            1,
            2,
            "b1",
            RetentionRoot {
                kind: RootKind::Backup,
                read_seq: 0,
            },
        )
        .unwrap();
        tx.commit().unwrap();
    }
}

#[test]
fn gc_batch_stops_collecting_after_budget() {
    let root = TestDir::new();
    let db = root.open();
    let tx = db.begin_write().unwrap();
    let first = column_key(1, 2, 1, 0);
    tx.column_put(&first, b"obsolete").unwrap();
    let first_block = block_key(1, 2, 1, 1);
    tx.column_put(&first_block, b"obsolete").unwrap();
    let later_block = block_key(1, 2, 1, 2);
    tx.column_put(&later_block, b"obsolete").unwrap();
    let mut later = table_prefix(KeyKind::Column, 1, 2);
    later.extend_from_slice(&2u64.to_be_bytes());
    tx.column_put(&later, b"malformed").unwrap();
    tx.commit().unwrap();
    let tx = db.begin_write().unwrap();
    let reach = Reachability {
        tables: [((1, 2), TableReachability::default())].into(),
    };
    assert!(!prune_table_history(&tx, 1, 2, &reach, &mut 2).unwrap());
    tx.commit().unwrap();
    let view = db.begin_read().unwrap();
    assert!(view.column_get(first).unwrap().is_none());
    assert!(view.column_get(first_block).unwrap().is_none());
    assert!(view.column_get(later_block).unwrap().is_some());
    assert!(view.column_get(later).unwrap().is_some());
}

#[test]
fn gc_overlay_budget_stops_before_block_scan() {
    let root = TestDir::new();
    let db = root.open();
    let tx = db.begin_write().unwrap();
    let mut overlay = table_prefix(KeyKind::Overlay, 1, 2);
    overlay.extend_from_slice(&[0; 20]);
    tx.column_put(&overlay, b"obsolete").unwrap();
    let malformed = table_prefix(KeyKind::Block, 1, 2);
    tx.column_put(&malformed, b"malformed").unwrap();
    tx.commit().unwrap();
    let tx = db.begin_write().unwrap();
    let reach = Reachability {
        tables: [((1, 2), TableReachability::default())].into(),
    };
    assert!(!prune_table_history(&tx, 1, 2, &reach, &mut 1).unwrap());
    tx.commit().unwrap();
    let view = db.begin_read().unwrap();
    assert!(view.column_get(overlay).unwrap().is_none());
    assert!(view.column_get(malformed).unwrap().is_some());
}

#[test]
fn gc_shared_block_keeps_columns_until_last_directory() {
    let root = TestDir::new();
    let db = root.open();
    super::super::column_mvcc::Publisher::open(&db).unwrap();
    let schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
    let tx = db.begin_write().unwrap();
    create(&tx, 1, 2, &schema).unwrap();
    let block = stage_with_row_ids(&tx, 9);
    publish(&tx, 1, 2, 0, &schema, std::slice::from_ref(&block)).unwrap();
    publish(&tx, 1, 2, 1, &schema, &[block]).unwrap();
    publish(&tx, 1, 2, 2, &schema, &[]).unwrap();
    tx.commit().unwrap();
    gc_phase(&db, false, |tx, _| {
        let reach = mark_live_and_named(tx.column_read_snapshot(), 128)?;
        assert!(!prune_table_history(tx, 1, 2, &reach, &mut 1)?);
        Ok(())
    })
    .unwrap();
    let view = db.begin_read().unwrap();
    assert!(view.column_get(block_key(1, 2, 1, 9)).unwrap().is_none());
    assert!(view.column_get(block_key(1, 2, 2, 9)).unwrap().is_some());
    assert!(view.column_get(column_key(1, 2, 9, 0)).unwrap().is_some());
    drop(view);
    let tx = db.begin_write().unwrap();
    retain(
        &tx,
        1,
        2,
        "current",
        RetentionRoot {
            kind: RootKind::Pitr,
            read_seq: 0,
        },
    )
    .unwrap();
    tx.commit().unwrap();
    reclaim_unreachable_objects(&db).unwrap();
}

#[test]
fn gc_batch_keeps_parent_and_columns_atomic_for_new_root() {
    let root = TestDir::new();
    let db = root.open();
    super::super::column_mvcc::Publisher::open(&db).unwrap();
    let schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
    let tx = db.begin_write().unwrap();
    create(&tx, 1, 2, &schema).unwrap();
    let blocks = [stage_with_row_ids(&tx, 9), stage_with_row_ids(&tx, 10)];
    publish(&tx, 1, 2, 0, &schema, &blocks).unwrap();
    publish(&tx, 1, 2, 1, &schema, &[]).unwrap();
    tx.commit().unwrap();
    gc_phase(&db, false, |tx, _| {
        let reach = mark_live_and_named(tx.column_read_snapshot(), 128)?;
        assert!(!prune_table_history(tx, 1, 2, &reach, &mut 4)?);
        Ok(())
    })
    .unwrap();
    let view = db.begin_read().unwrap();
    assert!(view.column_get(block_key(1, 2, 1, 9)).unwrap().is_none());
    assert!(view.column_get(column_key(1, 2, 9, 0)).unwrap().is_none());
    assert!(view.column_get(block_key(1, 2, 1, 10)).unwrap().is_some());
    assert!(view.column_get(column_key(1, 2, 10, 0)).unwrap().is_some());
    drop(view);
    let tx = db.begin_write().unwrap();
    retain(
        &tx,
        1,
        2,
        "current",
        RetentionRoot {
            kind: RootKind::Pitr,
            read_seq: 0,
        },
    )
    .unwrap();
    tx.commit().unwrap();
    reclaim_unreachable_objects(&db).unwrap();
}

#[test]
fn gc_rejects_unknown_column_on_known_block_before_any_unlink() {
    for named in [false, true] {
        let root = TestDir::new();
        let db = root.open();
        super::super::column_mvcc::Publisher::open(&db).unwrap();
        let view = db.begin_read().unwrap();
        let object_root = view.create_column_object_root().unwrap().to_owned();
        let objects = super::super::column_objects::ColumnObjects::open(&object_root).unwrap();
        drop(view);
        let schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
        let tx = db.begin_write().unwrap();
        create(&tx, 1, 2, &schema).unwrap();
        create(&tx, 1, 3, &schema).unwrap();
        let block = gc_object_block(&tx, &objects, 2, 10);
        let old = gc_object_block(&tx, &objects, 3, 20);
        publish(&tx, 1, 2, 0, &schema, &[block]).unwrap();
        publish(&tx, 1, 3, 0, &schema, &[old]).unwrap();
        tx.commit().unwrap();
        let tx = db.begin_write().unwrap();
        if named {
            gc_named(&tx, 2, 1);
        } else {
            retain(
                &tx,
                1,
                2,
                "history",
                RetentionRoot {
                    kind: RootKind::Pitr,
                    read_seq: 0,
                },
            )
            .unwrap();
        }
        tx.commit().unwrap();
        let tx = db.begin_write().unwrap();
        let live = gc_object_block(&tx, &objects, 3, 21);
        publish(&tx, 1, 3, 1, &schema, &[live]).unwrap();
        let extra = super::super::column_format::encode_column(
            &crate::types::Kind::Int,
            1,
            &[crate::types::Cell::Int(7)],
        )
        .unwrap()
        .bytes;
        let ranges = objects
            .persist(99, &[(10, 99, extra.as_slice())], 1024 * 1024)
            .unwrap();
        let range = &ranges[0];
        let location = ObjectLocation {
            object_id: range.object_id,
            block_id: range.block_id,
            column_id: range.column_id,
            offset: range.offset,
            len: range.len,
            checksum: range.checksum,
            directory_index: range.directory_index,
        };
        tx.column_put(
            column_key(1, 2, 10, 99),
            encode_object_location(&location).unwrap(),
        )
        .unwrap();
        tx.commit().unwrap();
        assert_eq!(
            reclaim_unreachable_objects(&db).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        for id in [10, 20, 21, 99] {
            assert!(object_root.join(format!("{id:016x}.mobj")).exists());
        }
    }
}

#[test]
fn gc_rejects_unowned_column_under_unmanifested_root() {
    let root = TestDir::new();
    let db = root.open();
    super::super::column_mvcc::Publisher::open(&db).unwrap();
    let view = db.begin_read().unwrap();
    let object_root = view.create_column_object_root().unwrap().to_owned();
    drop(view);
    let orphan = object_root.join("0000000000000063.mobj");
    std::fs::write(&orphan, b"orphan").unwrap();
    let schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
    let tx = db.begin_write().unwrap();
    create(&tx, 1, 2, &schema).unwrap();
    tx.column_put(column_key(1, 2, 9, 2), b"unowned").unwrap();
    retain(
        &tx,
        1,
        2,
        "history",
        RetentionRoot {
            kind: RootKind::Pitr,
            read_seq: 0,
        },
    )
    .unwrap();
    tx.commit().unwrap();
    assert_eq!(
        reclaim_unreachable_objects(&db).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
    assert!(orphan.exists());
}

#[test]
fn gc_corrupt_named_root_fails_before_any_object_is_unlinked() {
    for damage in 0..4 {
        let root = TestDir::new();
        let db = root.open();
        super::super::column_mvcc::Publisher::open(&db).unwrap();
        let view = db.begin_read().unwrap();
        let object_root = view.create_column_object_root().unwrap().to_owned();
        let objects = super::super::column_objects::ColumnObjects::open(&object_root).unwrap();
        drop(view);
        let schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
        let tx = db.begin_write().unwrap();
        create(&tx, 1, 2, &schema).unwrap();
        create(&tx, 1, 3, &schema).unwrap();
        let block = gc_object_block(&tx, &objects, 2, 10);
        let other = gc_object_block(&tx, &objects, 3, 20);
        publish(&tx, 1, 2, 0, &schema, &[block]).unwrap();
        publish(&tx, 1, 3, 0, &schema, &[other]).unwrap();
        tx.commit().unwrap();
        let tx = db.begin_write().unwrap();
        gc_named(&tx, 2, 1);
        tx.commit().unwrap();
        let tx = db.begin_write().unwrap();
        let other = gc_object_block(&tx, &objects, 3, 21);
        publish(&tx, 1, 3, 1, &schema, &[other]).unwrap();
        tx.commit().unwrap();
        let other_old = object_root.join("0000000000000014.mobj");
        let orphan = object_root.join("0000000000000063.mobj");
        std::fs::write(&orphan, b"orphan").unwrap();
        let tx = db.begin_write().unwrap();
        match damage {
            0 => tx.column_put(retention_key(1, 2), b"bad root").unwrap(),
            1 => tx
                .column_delete(super::super::column_format::pinned_generation_key(
                    1, 2, 1, 1,
                ))
                .unwrap(),
            2 => {
                let mut retention = lock_retention(&tx, 1, 2).unwrap();
                retention.named.get_mut(&1).unwrap().pinned.manifest_digest[0] ^= 1;
                tx.column_put(retention_key(1, 2), encode(&retention).unwrap())
                    .unwrap();
            }
            _ => {
                std::fs::remove_file(object_root.join("000000000000000a.mobj")).unwrap();
            }
        }
        tx.commit().unwrap();
        assert!(reclaim_unreachable_objects(&db).is_err());
        assert!(orphan.exists() && other_old.exists());
    }
}

#[test]
fn named_pin_survives_publication_reopen_and_shared_release() {
    let root = TestDir::new();
    let pinned;
    {
        let db = root.open();
        super::super::column_mvcc::Publisher::open(&db).unwrap();
        let schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
        let tx = db.begin_write().unwrap();
        tx.open_table(crate::storage::FORMAT)
            .unwrap()
            .insert("version", 87)
            .unwrap();
        create(&tx, 1, 2, &schema).unwrap();
        let blocks = [stage_with_row_ids(&tx, 9), stage_with_row_ids(&tx, 10)];
        publish(&tx, 1, 2, 0, &schema, &blocks).unwrap();
        tx.commit().unwrap();
        let tx = db.begin_write().unwrap();
        pinned = pin_generation(&tx, 1, 2, 11, 0).unwrap();
        assert_eq!(pinned, pin_generation(&tx, 1, 2, 12, 0).unwrap());
        let named = NamedSnapshotRoot {
            read_seq: 0,
            pinned: pinned.clone(),
            private_row_count: 0,
            private_overlay_count: 0,
            private_digest: [0; 32],
        };
        write_frozen_row(
            &tx,
            1,
            2,
            11,
            FrozenRow {
                row_id: 3,
                sort_key: vec![9],
                row: None,
            },
        )
        .unwrap();
        write_frozen_overlay(
            &tx,
            1,
            2,
            11,
            FrozenOverlay {
                block_id: 9,
                offset: 1,
                row_id: 3,
            },
        )
        .unwrap();
        retain_named(&tx, 1, 2, 11, named.clone()).unwrap();
        retain_named(&tx, 1, 2, 12, named).unwrap();
        assert!(
            write_frozen_row(
                &tx,
                1,
                2,
                11,
                FrozenRow {
                    row_id: 4,
                    sort_key: vec![],
                    row: None
                }
            )
            .is_err()
        );
        tx.commit().unwrap();
        let view = db.begin_read().unwrap();
        inspect_named_roots(&view).unwrap();
        let mut rows = Vec::new();
        visit_frozen_snapshot(
            &view,
            1,
            2,
            11,
            |row| {
                rows.push(row);
                Ok(())
            },
            |_| Ok(()),
        )
        .unwrap();
        assert_eq!(rows.len(), 1);
        drop(view);
        let tx = db.begin_write().unwrap();
        let mut later_schema = schema.clone();
        later_schema.add(field("b")).unwrap();
        later_schema.version = 2;
        publish(&tx, 1, 2, 1, &later_schema, &blocks[..1]).unwrap();
        release_named(&tx, 1, 2, 11).unwrap();
        tx.commit().unwrap();
        let view = db.begin_read().unwrap();
        let historical = catalog_snapshot_at(&view, 1, 2, &pinned).unwrap();
        assert_eq!(catalog_snapshot(&view, 1, 2).unwrap().schema.version, 2);
        assert_eq!(
            (
                historical.generation,
                historical.block_count,
                historical.schema.version
            ),
            (1, 2, 1)
        );
        assert_eq!(historical.block_by_id(10).unwrap().block_id, 10);
        assert_eq!(historical.block_pages().next_page(10).unwrap().len(), 2);
        assert_eq!(retention_snapshot(&view, 1, 2).unwrap().named.len(), 1);
        inspect_named_roots(&view).unwrap();
    }
    {
        let db = root.open();
        let view = db.begin_read().unwrap();
        let historical = catalog_snapshot_at(&view, 1, 2, &pinned).unwrap();
        assert_eq!(historical.schema.version, 1);
        assert_eq!(historical.schema.columns[0].field.name, "a");
        assert_eq!(historical.block_pages().next_page(10).unwrap().len(), 2);
        inspect_named_roots(&view).unwrap();
        drop(view);
        let tx = db.begin_write().unwrap();
        release_named(&tx, 1, 2, 12).unwrap();
        tx.commit().unwrap();
        assert!(
            retention_snapshot(&db.begin_read().unwrap(), 1, 2)
                .unwrap()
                .roots
                .is_empty()
        );
    }
}

#[test]
fn frozen_row_is_bounded_before_decoding() {
    let root = TestDir::new();
    let db = root.open();
    let tx = db.begin_write().unwrap();
    write_frozen_row(
        &tx,
        1,
        2,
        7,
        FrozenRow {
            row_id: 3,
            sort_key: vec![9],
            row: Some(vec![crate::types::Cell::Text("x".repeat(100_000))]),
        },
    )
    .unwrap();
    tx.commit().unwrap();
    let view = db.begin_read().unwrap();
    for budget in [1, 10_000] {
        let used = std::cell::Cell::new(0);
        let error = visit_frozen_with(
            |key| budgeted_get(&view, key, budget, &used),
            1,
            2,
            7,
            |_| panic!("oversized row decoded"),
            |_| panic!("unexpected overlay"),
        )
        .unwrap_err();
        assert_eq!(crate::types::storage(error).code, 1037);
        assert!(used.get() <= budget);
    }
}

#[test]
fn frozen_delta_is_transactional_and_clearable() {
    let root = TestDir::new();
    let db = root.open();
    let row = FrozenRow {
        row_id: 3,
        sort_key: vec![9],
        row: None,
    };
    let overlay = FrozenOverlay {
        block_id: 5,
        offset: 1,
        row_id: 3,
    };
    let tx = db.begin_write().unwrap();
    tx.open_table(crate::storage::FORMAT)
        .unwrap()
        .insert("version", 87)
        .unwrap();
    let schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
    create(&tx, 1, 2, &schema).unwrap();
    let block = stage_with_row_ids(&tx, 5);
    publish(&tx, 1, 2, 0, &schema, &[block]).unwrap();
    tx.commit().unwrap();
    let tx = db.begin_write().unwrap();
    write_frozen_row(&tx, 1, 2, 7, row.clone()).unwrap();
    write_frozen_overlay(&tx, 1, 2, 7, overlay.clone()).unwrap();
    let mut rows = Vec::new();
    let mut overlays = Vec::new();
    visit_frozen(
        &tx,
        1,
        2,
        7,
        |row| {
            rows.push(row);
            Ok(())
        },
        |overlay| {
            overlays.push(overlay);
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(rows.as_slice(), std::slice::from_ref(&row));
    assert_eq!(overlays.as_slice(), std::slice::from_ref(&overlay));
    drop(tx);
    let tx = db.begin_write().unwrap();
    assert_eq!(
        tx.open_table(crate::storage::FORMAT)
            .unwrap()
            .get("version")
            .unwrap()
            .unwrap()
            .value(),
        87
    );
    visit_frozen(
        &tx,
        1,
        2,
        7,
        |_| panic!("row escaped rollback"),
        |_| panic!("overlay escaped rollback"),
    )
    .unwrap();
    write_frozen_row(&tx, 1, 2, 7, row).unwrap();
    write_frozen_overlay(&tx, 1, 2, 7, overlay).unwrap();
    tx.commit().unwrap();
    let tx = db.begin_write().unwrap();
    clear_frozen(&tx, 1, 2, 7).unwrap();
    drop(tx);
    let tx = db.begin_write().unwrap();
    let mut count = 0;
    visit_frozen(
        &tx,
        1,
        2,
        7,
        |_| {
            count += 1;
            Ok(())
        },
        |_| Ok(()),
    )
    .unwrap();
    assert_eq!(count, 1);
    clear_frozen(&tx, 1, 2, 7).unwrap();
    tx.commit().unwrap();
    let tx = db.begin_write().unwrap();
    visit_frozen(
        &tx,
        1,
        2,
        7,
        |_| panic!("row survived clear"),
        |_| panic!("overlay survived clear"),
    )
    .unwrap();
}

#[test]
fn legacy_named_roots_block_unsafe_upgrade() {
    let root = TestDir::new();
    let db = root.open();
    super::super::column_mvcc::Publisher::open(&db).unwrap();
    let schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
    let tx = db.begin_write().unwrap();
    tx.open_table(crate::storage::FORMAT)
        .unwrap()
        .insert("version", 87)
        .unwrap();
    create(&tx, 1, 2, &schema).unwrap();
    retain(
        &tx,
        1,
        2,
        "legacy",
        RetentionRoot {
            kind: RootKind::NamedSnapshot,
            read_seq: 0,
        },
    )
    .unwrap();
    tx.commit().unwrap();
    let tx = db.begin_write().unwrap();
    assert!(pin_generation(&tx, 1, 2, 7, 0).is_err());
    assert!(
        write_frozen_row(
            &tx,
            1,
            3,
            7,
            FrozenRow {
                row_id: 1,
                sort_key: vec![],
                row: None
            }
        )
        .is_err()
    );
    assert_eq!(
        tx.open_table(crate::storage::FORMAT)
            .unwrap()
            .get("version")
            .unwrap()
            .unwrap()
            .value(),
        87
    );
}

#[test]
fn legacy_named_root_staged_in_same_transaction_blocks_upgrade() {
    let root = TestDir::new();
    let db = root.open();
    super::super::column_mvcc::Publisher::open(&db).unwrap();
    let schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
    let tx = db.begin_write().unwrap();
    tx.open_table(crate::storage::FORMAT)
        .unwrap()
        .insert("version", 87)
        .unwrap();
    create(&tx, 1, 2, &schema).unwrap();
    create(&tx, 1, 3, &schema).unwrap();
    retain(
        &tx,
        1,
        2,
        "old",
        RetentionRoot {
            kind: RootKind::NamedSnapshot,
            read_seq: 0,
        },
    )
    .unwrap();
    assert_eq!(
        pin_generation(&tx, 1, 3, 7, 0).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
}

#[test]
fn v88_rejects_truncated_position_before_key() {
    let root = TestDir::new();
    drop(crate::engine::Engine::open_column_candidate(&root.0).unwrap());
    let db = Database::builder()
        .create(root.0.join(crate::storage::DATABASE_FILE))
        .unwrap();
    super::super::column_mvcc::Publisher::open(&db).unwrap();
    let schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
    let tx = db.begin_write().unwrap();
    tx.open_table(crate::storage::FORMAT)
        .unwrap()
        .insert("version", 88)
        .unwrap();
    create(&tx, 1, 2, &schema).unwrap();
    let mut key = table_prefix(KeyKind::Table, 1, 2);
    key.push(super::super::column_format::TABLE_POSITION_BEFORE);
    tx.column_put(key, []).unwrap();
    tx.commit().unwrap();
    assert_eq!(
        inspect_named_roots(&db.begin_read().unwrap())
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidData
    );
    drop(db);
    assert!(crate::engine::Engine::open_column_candidate(&root.0).is_err());
}

#[test]
fn pin_and_retain_reject_missing_or_corrupt_objects() {
    let root = TestDir::new();
    let db = root.open();
    super::super::column_mvcc::Publisher::open(&db).unwrap();
    let view = db.begin_read().unwrap();
    let object_root = view.create_column_object_root().unwrap().to_owned();
    let objects = super::super::column_objects::ColumnObjects::open(&object_root).unwrap();
    let object = object_root.join("000000000000002a.mobj");
    drop(view);
    let tx = db.begin_write().unwrap();
    let schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
    create(&tx, 1, 2, &schema).unwrap();
    let block = stage_with_row_ids(&tx, 9);
    let columns: Vec<_> = block
        .columns
        .iter()
        .map(|c| {
            (
                c.column_id,
                tx.column_get(column_key(1, 2, 9, c.column_id))
                    .unwrap()
                    .unwrap(),
            )
        })
        .collect();
    let inputs: Vec<_> = columns
        .iter()
        .map(|(id, bytes)| (9, *id, bytes.as_slice()))
        .collect();
    let ranges = objects.persist(42, &inputs, 1024 * 1024).unwrap();
    mark_object_block(&tx, 1, 2, 9).unwrap();
    for range in ranges {
        let location = ObjectLocation {
            object_id: range.object_id,
            block_id: range.block_id,
            column_id: range.column_id,
            offset: range.offset,
            len: range.len,
            checksum: range.checksum,
            directory_index: range.directory_index,
        };
        tx.column_put(
            column_key(1, 2, 9, range.column_id),
            encode_object_location(&location).unwrap(),
        )
        .unwrap();
    }
    publish(&tx, 1, 2, 0, &schema, &[block]).unwrap();
    tx.commit().unwrap();
    let saved = std::fs::read(&object).unwrap();
    std::fs::remove_file(&object).unwrap();
    let tx = db.begin_write().unwrap();
    assert!(pin_generation(&tx, 1, 2, 7, 0).is_err());
    drop(tx);
    std::fs::write(&object, &saved).unwrap();
    let tx = db.begin_write().unwrap();
    let pinned = pin_generation(&tx, 1, 2, 7, 0).unwrap();
    std::fs::remove_file(&object).unwrap();
    assert!(
        retain_named(
            &tx,
            1,
            2,
            7,
            NamedSnapshotRoot {
                read_seq: 0,
                pinned,
                private_row_count: 0,
                private_overlay_count: 0,
                private_digest: [0; 32],
            }
        )
        .is_err()
    );
    drop(tx);
    std::fs::write(&object, &saved).unwrap();
    let tx = db.begin_write().unwrap();
    let pinned = pin_generation(&tx, 1, 2, 7, 0).unwrap();
    tx.commit().unwrap();
    for bytes in [None, Some(vec![0; saved.len()])] {
        match bytes {
            None => std::fs::remove_file(&object).unwrap(),
            Some(bytes) => std::fs::write(&object, bytes).unwrap(),
        }
        let tx = db.begin_write().unwrap();
        assert!(pin_generation(&tx, 1, 2, 8, 0).is_err());
        assert!(
            retain_named(
                &tx,
                1,
                2,
                7,
                NamedSnapshotRoot {
                    read_seq: 0,
                    pinned: pinned.clone(),
                    private_row_count: 0,
                    private_overlay_count: 0,
                    private_digest: [0; 32],
                }
            )
            .is_err()
        );
        drop(tx);
    }
}

#[test]
fn gc_rejects_physical_keys_without_table_head() {
    let root = TestDir::new();
    let db = root.open();
    super::super::column_mvcc::Publisher::open(&db).unwrap();
    let view = db.begin_read().unwrap();
    let object_root = view.create_column_object_root().unwrap().to_owned();
    let objects = super::super::column_objects::ColumnObjects::open(&object_root).unwrap();
    let object = object_root.join("000000000000002a.mobj");
    drop(view);
    let tx = db.begin_write().unwrap();
    let schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
    create(&tx, 1, 2, &schema).unwrap();
    let block = stage_with_row_ids(&tx, 9);
    let columns: Vec<_> = block
        .columns
        .iter()
        .map(|c| {
            (
                c.column_id,
                tx.column_get(column_key(1, 2, 9, c.column_id))
                    .unwrap()
                    .unwrap(),
            )
        })
        .collect();
    let inputs: Vec<_> = columns
        .iter()
        .map(|(id, bytes)| (9, *id, bytes.as_slice()))
        .collect();
    let ranges = objects.persist(42, &inputs, 1024 * 1024).unwrap();
    mark_object_block(&tx, 1, 2, 9).unwrap();
    for range in ranges {
        let location = ObjectLocation {
            object_id: range.object_id,
            block_id: range.block_id,
            column_id: range.column_id,
            offset: range.offset,
            len: range.len,
            checksum: range.checksum,
            directory_index: range.directory_index,
        };
        tx.column_put(
            column_key(1, 2, 9, range.column_id),
            encode_object_location(&location).unwrap(),
        )
        .unwrap();
    }
    publish(&tx, 1, 2, 0, &schema, &[block]).unwrap();
    tx.commit().unwrap();
    let saved_object = std::fs::read(&object).unwrap();
    let tx = db.begin_write().unwrap();
    for key in tx.column_keys(&table_prefix(KeyKind::Table, 1, 2)).unwrap() {
        tx.column_delete(key).unwrap();
    }
    tx.commit().unwrap();
    assert_eq!(
        reclaim_unreachable_objects(&db).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
    assert_eq!(std::fs::read(object).unwrap(), saved_object);
}

#[test]
fn gc_rejects_each_published_key_kind_without_head() {
    let root = TestDir::new();
    let db = root.open();
    super::super::column_mvcc::Publisher::open(&db).unwrap();
    for kind in KeyKind::Block as u8..=KeyKind::Overlay as u8 {
        let mut key = vec![1, kind];
        key.extend_from_slice(&u64::MAX.to_be_bytes());
        key.extend_from_slice(&u64::MAX.to_be_bytes());
        key.push(1);
        let tx = db.begin_write().unwrap();
        tx.column_put(&key, [1]).unwrap();
        tx.commit().unwrap();
        assert_eq!(
            gc_tables(&db.begin_read().unwrap()).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        let tx = db.begin_write().unwrap();
        tx.column_delete(&key).unwrap();
        tx.commit().unwrap();
    }
    // Short key under KeyKind::Table (18 bytes < 19) must still be rejected.
    let mut short_table_key = vec![1, KeyKind::Table as u8];
    short_table_key.extend_from_slice(&1_u64.to_be_bytes());
    short_table_key.extend_from_slice(&2_u64.to_be_bytes());
    let tx = db.begin_write().unwrap();
    tx.column_put(&short_table_key, [1]).unwrap();
    tx.commit().unwrap();
    assert_eq!(
        gc_tables(&db.begin_read().unwrap()).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
}

#[test]
fn named_delta_rejects_independent_clear_and_missing_index() {
    let root = TestDir::new();
    drop(crate::engine::Engine::open_column_candidate(&root.0).unwrap());
    let db = Database::builder()
        .create(root.0.join(crate::storage::DATABASE_FILE))
        .unwrap();
    super::super::column_mvcc::Publisher::open(&db).unwrap();
    let schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
    let tx = db.begin_write().unwrap();
    create(&tx, 1, 2, &schema).unwrap();
    tx.commit().unwrap();
    let tx = db.begin_write().unwrap();
    let pinned = pin_generation(&tx, 1, 2, 7, 0).unwrap();
    write_frozen_row(
        &tx,
        1,
        2,
        7,
        FrozenRow {
            row_id: 3,
            sort_key: vec![],
            row: None,
        },
    )
    .unwrap();
    retain_named(
        &tx,
        1,
        2,
        7,
        NamedSnapshotRoot {
            read_seq: 0,
            pinned,
            private_row_count: 0,
            private_overlay_count: 0,
            private_digest: [0; 32],
        },
    )
    .unwrap();
    tx.commit().unwrap();
    let tx = db.begin_write().unwrap();
    assert_eq!(
        clear_frozen(&tx, 1, 2, 7).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
    tx.column_delete(frozen_index_key(
        1,
        2,
        7,
        super::super::column_format::TABLE_FROZEN_ROW,
    ))
    .unwrap();
    tx.commit().unwrap();
    let view = db.begin_read().unwrap();
    assert_eq!(
        inspect_named_roots(&view).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
    assert_eq!(
        visit_frozen_snapshot(&view, 1, 2, 7, |_| Ok(()), |_| Ok(()))
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidData
    );
    drop(view);
    drop(db);
    assert!(crate::engine::Engine::open_column_candidate(&root.0).is_err());
}

#[test]
fn pin_rejects_old_sequence_after_generation_advances() {
    let root = TestDir::new();
    let db = root.open();
    super::super::column_mvcc::Publisher::open(&db).unwrap();
    let schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
    let tx = db.begin_write().unwrap();
    create(&tx, 1, 2, &schema).unwrap();
    let block = stage_with_row_ids(&tx, 9);
    publish(&tx, 1, 2, 0, &schema, &[block]).unwrap();
    tx.column_put([1, 9, 1], 1u64.to_be_bytes()).unwrap();
    tx.commit().unwrap();
    let tx = db.begin_write().unwrap();
    assert_eq!(
        pin_generation(&tx, 1, 2, 7, 0).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
    let pin = pin_generation(&tx, 1, 2, 7, 1).unwrap();
    assert_eq!(pin.generation, 1);
    retain_named(
        &tx,
        1,
        2,
        7,
        NamedSnapshotRoot {
            read_seq: 1,
            pinned: pin,
            private_row_count: 0,
            private_overlay_count: 0,
            private_digest: [0; 32],
        },
    )
    .unwrap();
}

#[test]
fn frozen_overlay_rejects_wrong_row_id_at_slot() {
    let root = TestDir::new();
    drop(crate::engine::Engine::open_column_candidate(&root.0).unwrap());
    let db = Database::builder()
        .create(root.0.join(crate::storage::DATABASE_FILE))
        .unwrap();
    super::super::column_mvcc::Publisher::open(&db).unwrap();
    let schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
    let tx = db.begin_write().unwrap();
    create(&tx, 1, 2, &schema).unwrap();
    let block = stage_with_row_ids(&tx, 9);
    publish(&tx, 1, 2, 0, &schema, &[block]).unwrap();
    tx.commit().unwrap();
    let tx = db.begin_write().unwrap();
    let bad = FrozenOverlay {
        block_id: 9,
        offset: 1,
        row_id: 2,
    };
    assert_eq!(
        write_frozen_overlay(&tx, 1, 2, 7, bad.clone())
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidData
    );
    let pinned = pin_generation(&tx, 1, 2, 7, 0).unwrap();
    for row_id in [2, 3] {
        write_frozen_row(
            &tx,
            1,
            2,
            7,
            FrozenRow {
                row_id,
                sort_key: vec![],
                row: None,
            },
        )
        .unwrap();
    }
    write_frozen_overlay(
        &tx,
        1,
        2,
        7,
        FrozenOverlay {
            block_id: 9,
            offset: 1,
            row_id: 3,
        },
    )
    .unwrap();
    retain_named(
        &tx,
        1,
        2,
        7,
        NamedSnapshotRoot {
            read_seq: 0,
            pinned,
            private_row_count: 0,
            private_overlay_count: 0,
            private_digest: [0; 32],
        },
    )
    .unwrap();
    tx.commit().unwrap();
    let tx = db.begin_write().unwrap();
    tx.column_put(
        super::super::column_format::frozen_overlay_key(1, 2, 7, 9, 1),
        encode_snapshot_record(
            b"MPO1",
            &FrozenValue {
                tenant: 1,
                table: 2,
                snapshot: 7,
                value: bad,
            },
        )
        .unwrap(),
    )
    .unwrap();
    let mut retention = lock_retention(&tx, 1, 2).unwrap();
    let (rows, overlays, digest) = frozen_summary(|key| tx.column_get(key), 1, 2, 7).unwrap();
    let named = retention.named.get_mut(&7).unwrap();
    named.private_row_count = rows;
    named.private_overlay_count = overlays;
    named.private_digest = digest;
    tx.column_put(retention_key(1, 2), encode(&retention).unwrap())
        .unwrap();
    tx.commit().unwrap();
    let view = db.begin_read().unwrap();
    assert_eq!(
        inspect_named_roots(&view).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
    drop(view);
    drop(db);
    assert!(crate::engine::Engine::open_column_candidate(&root.0).is_err());
}

#[test]
fn v88_column_inspection_rejects_missing_segments_and_corrupt_roots() {
    let root = TestDir::new();
    drop(crate::engine::Engine::open_column_candidate(&root.0).unwrap());
    let store = root.0.join(crate::storage::DATABASE_FILE);
    // This physical fixture has no SQL snapshot catalog. The engine also
    // checks the correspondence between physical roots and SQL members.
    let inspect_roots = || {
        let db = Database::builder().create(&store).unwrap();
        inspect_named_roots(&db.begin_read().unwrap())
    };
    let saved_segment;
    let saved_retention;
    let saved_row;
    {
        let db = Database::builder().create(&store).unwrap();
        super::super::column_mvcc::Publisher::open(&db).unwrap();
        let schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
        let tx = db.begin_write().unwrap();
        tx.open_table(crate::storage::FORMAT)
            .unwrap()
            .insert("version", 87)
            .unwrap();
        create(&tx, 1, 2, &schema).unwrap();
        let block = stage_with_row_ids(&tx, 9);
        publish(&tx, 1, 2, 0, &schema, &[block]).unwrap();
        tx.commit().unwrap();
        let tx = db.begin_write().unwrap();
        pin_generation(&tx, 1, 2, 7, 0).unwrap();
        drop(tx);
        assert_eq!(
            db.begin_read()
                .unwrap()
                .open_table(crate::storage::FORMAT)
                .unwrap()
                .get("version")
                .unwrap()
                .unwrap()
                .value(),
            87
        );
        let tx = db.begin_write().unwrap();
        let pinned = pin_generation(&tx, 1, 2, 7, 0).unwrap();
        write_frozen_row(
            &tx,
            1,
            2,
            7,
            FrozenRow {
                row_id: 3,
                sort_key: vec![9],
                row: None,
            },
        )
        .unwrap();
        write_frozen_overlay(
            &tx,
            1,
            2,
            7,
            FrozenOverlay {
                block_id: 9,
                offset: 1,
                row_id: 3,
            },
        )
        .unwrap();
        retain_named(
            &tx,
            1,
            2,
            7,
            NamedSnapshotRoot {
                read_seq: 0,
                pinned,
                private_row_count: 0,
                private_overlay_count: 0,
                private_digest: [0; 32],
            },
        )
        .unwrap();
        tx.commit().unwrap();
        let view = db.begin_read().unwrap();
        saved_segment = view
            .column_get(super::super::column_format::pinned_generation_key(
                1, 2, 1, 1,
            ))
            .unwrap()
            .unwrap();
        saved_retention = view.column_get(retention_key(1, 2)).unwrap().unwrap();
        saved_row = view
            .column_get(super::super::column_format::frozen_row_key(1, 2, 7, 3))
            .unwrap()
            .unwrap();
    }
    inspect_roots().unwrap();
    {
        let db = Database::builder().create(&store).unwrap();
        let tx = db.begin_write().unwrap();
        tx.column_delete(super::super::column_format::frozen_row_key(1, 2, 7, 3))
            .unwrap();
        tx.commit().unwrap();
    }
    assert!(inspect_roots().is_err());
    {
        let db = Database::builder().create(&store).unwrap();
        let tx = db.begin_write().unwrap();
        tx.column_put(
            super::super::column_format::frozen_row_key(1, 2, 7, 3),
            &saved_row,
        )
        .unwrap();
        tx.column_delete(super::super::column_format::pinned_generation_key(
            1, 2, 1, 1,
        ))
        .unwrap();
        tx.commit().unwrap();
    }
    assert!(inspect_roots().is_err());
    {
        let db = Database::builder().create(&store).unwrap();
        let tx = db.begin_write().unwrap();
        tx.column_put(
            super::super::column_format::pinned_generation_key(1, 2, 1, 1),
            &saved_segment,
        )
        .unwrap();
        let mut retention: Retention = decode(&saved_retention).unwrap();
        retention.named.get_mut(&7).unwrap().pinned.manifest_digest[0] ^= 1;
        tx.column_put(retention_key(1, 2), encode(&retention).unwrap())
            .unwrap();
        tx.commit().unwrap();
    }
    assert!(inspect_roots().is_err());
    {
        let db = Database::builder().create(&store).unwrap();
        let tx = db.begin_write().unwrap();
        tx.column_delete(retention_key(1, 2)).unwrap();
        tx.commit().unwrap();
    }
    assert!(inspect_roots().is_err());
}

#[test]
fn v88_column_sql_remains_writable() {
    let root = TestDir::new();
    let engine = crate::engine::Engine::open_column_candidate(&root.0).unwrap();
    engine
        .session()
        .execute("CREATE TABLE t(id INT PRIMARY KEY)", &[], false)
        .unwrap();
    drop(engine);
    {
        let db = Database::builder()
            .create(root.0.join(crate::storage::DATABASE_FILE))
            .unwrap();
        let tx = db.begin_write().unwrap();
        tx.open_table(crate::storage::FORMAT)
            .unwrap()
            .insert("version", 88)
            .unwrap();
        tx.commit().unwrap();
    }
    assert!(crate::engine::Engine::open(&root.0).is_err());
    let engine = crate::engine::Engine::open_column_candidate(&root.0).unwrap();
    let mut session = engine.session();
    session
        .execute("INSERT INTO t VALUES (1)", &[], false)
        .unwrap();
    session
        .execute("UPDATE t SET id=2 WHERE id=1", &[], false)
        .unwrap();
    session
        .execute("CREATE TABLE t2(id INT PRIMARY KEY)", &[], false)
        .unwrap();
    session
        .execute("INSERT INTO t2 VALUES (3)", &[], false)
        .unwrap();
    drop(session);
    drop(engine);
    drop(crate::engine::Engine::open_column_candidate(&root.0).unwrap());
}
#[test]
fn snapshot_record_envelope_rejects_corruption() {
    let bytes = encode_snapshot_record(b"MPG1", &42u64).unwrap();
    assert_eq!(&bytes[..10], b"MPG1\x01\x00\x02\x00\x00\x00");
    assert_eq!(
        bytes,
        b"MPG1\x01\x00\x02\x00\x00\x00\x88\xb0\x24\x32\x34\x32"
    );
    assert_eq!(decode_snapshot_record::<u64>(b"MPG1", &bytes).unwrap(), 42);
    assert!(decode_snapshot_record::<u64>(b"MPR1", &bytes).is_err());
    for index in [4, 6, 10, 14] {
        let mut damaged = bytes.clone();
        damaged[index] ^= 1;
        assert!(decode_snapshot_record::<u64>(b"MPG1", &damaged).is_err());
    }
    let mut trailing = bytes.clone();
    trailing.push(0);
    assert!(decode_snapshot_record::<u64>(b"MPG1", &trailing).is_err());
    assert!(decode_snapshot_record::<u64>(b"MPG1", &bytes[..13]).is_err());
}
#[test]
fn gc_distinguishes_empty_namespace_from_damaged_metadata() {
    let root = TestDir::new();
    let db = root.open();
    assert_eq!(reclaim_unreachable_objects(&db).unwrap(), 0);
    let snapshot = db.begin_read().unwrap();
    let object_root = snapshot.create_column_object_root().unwrap().to_owned();
    drop(snapshot);
    let orphan = object_root.join("000000000000002a.mobj");
    std::fs::write(&orphan, b"orphan").unwrap();

    let tx = db.begin_write().unwrap();
    tx.column_put([1, 9, 0], [1]).unwrap();
    tx.commit().unwrap();
    assert_eq!(
        reclaim_unreachable_objects(&db).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
    assert!(orphan.exists());
    let tx = db.begin_write().unwrap();
    tx.column_delete([1, 9, 0]).unwrap();
    tx.column_put([1, 4, 42], [1]).unwrap();
    tx.commit().unwrap();
    assert_eq!(
        reclaim_unreachable_objects(&db).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
    assert!(orphan.exists());
}

#[test]
fn gc_allows_private_fragment_without_initialized_mvcc() {
    let root = TestDir::new();
    let db = root.open();
    let tx = db.begin_write().unwrap();
    let key = crate::column_buffer::FragmentRef {
        tenant: 0,
        table: 0,
        owner: 1,
        generation: 1,
        piece: 0,
        bytes: 0,
        checksum: 0,
        first_sequence: 0,
        end_sequence: 0,
    }
    .key();
    tx.column_stage_private(&key, b"private").unwrap();
    drop(tx);
    assert_eq!(reclaim_unreachable_objects(&db).unwrap(), 0);
}

#[test]
fn gc_with_initialized_empty_catalog_reclaims_orphan() {
    let root = TestDir::new();
    let db = root.open();
    super::super::column_mvcc::Publisher::open(&db).unwrap();
    let snapshot = db.begin_read().unwrap();
    let object_root = snapshot.create_column_object_root().unwrap().to_owned();
    drop(snapshot);
    let orphan = object_root.join("000000000000002a.mobj");
    std::fs::write(&orphan, b"orphan").unwrap();
    assert_eq!(reclaim_unreachable_objects(&db).unwrap(), 1);
    assert!(!orphan.exists());
}
#[test]
fn table_gate_atomic_snapshots_rollback_and_reopen() {
    use super::super::column_mvcc::{CommitOutcome, Publisher};
    let root = TestDir::new();
    {
        let db = root.open();
        let tx = db.begin_write().unwrap();
        tx.open_table(crate::storage::FORMAT)
            .unwrap()
            .insert("version", crate::snapshots::SNAPSHOT_BRANCH_FORMAT_VERSION)
            .unwrap();
        tx.commit().unwrap();
        let publisher = Publisher::open(&db).unwrap();
        let old = publisher.read_view().unwrap();
        assert!(matches!(
            table_layout(&old, 1, 2).unwrap(),
            TableLayout::Rocks
        ));
        let schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
        let index_key = [1, 5, 42];
        let rejected = publisher.publish(1, None, None, |tx, _| {
            create(tx, 1, 2, &schema)?;
            activate_new_table(tx, 1, 2)?;
            let block = stage(tx, 9, &[0, 1, 2]);
            publish(tx, 1, 2, 0, &schema, &[block])?;
            tx.column_put(index_key, b"index")?;
            Err(invalid("injected rejection"))
        });
        assert!(matches!(rejected, CommitOutcome::Rejected(_)));
        assert!(matches!(
            table_layout(&publisher.read_view().unwrap(), 1, 2).unwrap(),
            TableLayout::Rocks
        ));
        let after_abort = publisher.read_view().unwrap();
        assert_eq!(
            after_abort
                .snapshot()
                .open_table(crate::storage::FORMAT)
                .unwrap()
                .get("version")
                .unwrap()
                .unwrap()
                .value(),
            crate::snapshots::SNAPSHOT_BRANCH_FORMAT_VERSION
        );
        for key in [
            layout_key(1, 2),
            head_key(1, 2),
            column_key(1, 2, 9, 2),
            index_key.to_vec(),
        ] {
            assert!(after_abort.snapshot().column_get(key).unwrap().is_none());
        }
        let outcome = std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    publisher.publish(2, None, None, |tx, _| {
                        create(tx, 1, 2, &schema)?;
                        activate_new_table(tx, 1, 2)?;
                        let block = stage(tx, 9, &[0, 1, 2]);
                        publish(tx, 1, 2, 0, &schema, &[block])?;
                        tx.column_put(index_key, b"index")
                    })
                })
                .join()
                .unwrap()
        });
        assert!(matches!(outcome, CommitOutcome::Committed(_)));
        assert!(matches!(
            table_layout(&old, 1, 2).unwrap(),
            TableLayout::Rocks
        ));
        let current = publisher.read_view().unwrap();
        let TableLayout::Column(catalog) = table_layout(&current, 1, 2).unwrap() else {
            panic!("missing column layout")
        };
        assert_eq!(catalog.generation, 1);
        assert_eq!(catalog.block_count, 1);
        inspect_table(current.snapshot(), 1, 2, 1, 100).unwrap();
        assert_eq!(
            current.snapshot().column_get(index_key).unwrap().unwrap(),
            b"index"
        );
        assert!(old.snapshot().column_get(index_key).unwrap().is_none());
        let version = current
            .snapshot()
            .open_table(crate::storage::FORMAT)
            .unwrap()
            .get("version")
            .unwrap()
            .unwrap()
            .value();
        assert_eq!(version, HOT_V2_FORMAT_VERSION);
        assert!(version > crate::snapshots::SNAPSHOT_BRANCH_FORMAT_VERSION);
    }
    {
        let db = root.open();
        let publisher = Publisher::open(&db).unwrap();
        let view = publisher.read_view().unwrap();
        assert!(matches!(
            table_layout(&view, 1, 2).unwrap(),
            TableLayout::Column(_)
        ));
        inspect_table(view.snapshot(), 1, 2, 1, 100).unwrap();
    }
}

#[test]
fn table_gate_refuses_corruption_and_unvalidated_existing_tables() {
    use super::super::column_mvcc::Publisher;
    let root = TestDir::new();
    let db = root.open();
    let publisher = Publisher::open(&db).unwrap();
    let schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
    let tx = db.begin_write().unwrap();
    create(&tx, 1, 2, &schema).unwrap();
    let legacy = serde_json::json!({"fields": [], "id": 2, "primary": [], "sequence": null});
    tx.open_table(crate::storage::CATALOG)
        .unwrap()
        .insert("default.t", serde_json::to_vec(&legacy).unwrap().as_slice())
        .unwrap();
    assert!(
        activate_new_table(&tx, 1, 2)
            .unwrap_err()
            .to_string()
            .contains("validated migration")
    );
    drop(tx);
    let tx = db.begin_write().unwrap();
    tx.column_put(layout_key(1, 2), [2]).unwrap();
    tx.commit().unwrap();
    assert!(table_layout(&publisher.read_view().unwrap(), 1, 2).is_err());
    let tx = db.begin_write().unwrap();
    tx.column_put(layout_key(1, 2), [1]).unwrap();
    tx.commit().unwrap();
    assert!(table_layout(&publisher.read_view().unwrap(), 1, 2).is_err());
    let tx = db.begin_write().unwrap();
    tx.open_table(crate::storage::FORMAT)
        .unwrap()
        .insert("version", AUTHORITATIVE_FORMAT_VERSION)
        .unwrap();
    tx.commit().unwrap();
    assert!(table_layout(&publisher.read_view().unwrap(), 1, 2).is_err());
}

#[test]
fn table_gate_legacy_sql_reopen_and_engine_rejects_new_format() {
    let root = TestDir::new();
    {
        let engine = crate::engine::Engine::open(&root.0).unwrap();
        let mut session = engine.session();
        session
            .execute("create table t (id int primary key)", &[], false)
            .unwrap();
        session
            .execute("insert into t values (1)", &[], false)
            .unwrap();
    }
    {
        let engine = crate::engine::Engine::open(&root.0).unwrap();
        let mut session = engine.session();
        let result = session.execute("select * from t", &[], false).unwrap();
        assert_eq!(result.rows.len(), 1);
        assert!(matches!(
            result.rows[0].as_slice(),
            [crate::types::Cell::Int(1)]
        ));
    }
    {
        let db = Database::builder()
            .create(root.0.join(crate::storage::DATABASE_FILE))
            .unwrap();
        let tx = db.begin_write().unwrap();
        let sql = tx.open_table(crate::storage::CATALOG).unwrap();
        let entry = sql.get("default.t").unwrap().unwrap();
        let legacy: crate::types::Schema = serde_json::from_slice(entry.value()).unwrap();
        drop(sql);
        let id = legacy.id.unwrap();
        let schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
        create(&tx, 0, id, &schema).unwrap();
        assert!(
            activate_new_table(&tx, 0, id)
                .unwrap_err()
                .to_string()
                .contains("validated migration")
        );
        drop(tx);
        let tx = db.begin_write().unwrap();
        tx.open_table(crate::storage::FORMAT)
            .unwrap()
            .insert("version", AUTHORITATIVE_FORMAT_VERSION)
            .unwrap();
        tx.commit().unwrap();
    }
    let error = match crate::engine::Engine::open(&root.0) {
        Ok(_) => panic!("SQL engine accepted an unsupported layout"),
        Err(error) => error,
    };
    assert!(error.message.contains("unsupported storage format"));
}

#[test]
fn table_gate_process_restart_before_and_after_commit() {
    use super::super::column_mvcc::{CommitOutcome, Publisher};
    const CHILD: &str = "MORS_COLUMN_GATE_CHILD";
    const ROOT: &str = "MORS_COLUMN_GATE_ROOT";
    if let Ok(mode) = std::env::var(CHILD) {
        let root = std::path::PathBuf::from(std::env::var_os(ROOT).unwrap());
        let db = Database::builder().create(root.join("db")).unwrap();
        let tx = db.begin_write().unwrap();
        tx.open_table(crate::storage::FORMAT)
            .unwrap()
            .insert("version", 83)
            .unwrap();
        tx.commit().unwrap();
        let publisher = Publisher::open(&db).unwrap();
        let schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
        let hold = || -> ! {
            std::fs::write(root.join("ready"), b"ready").unwrap();
            loop {
                std::thread::park();
            }
        };
        let result = publisher.publish(91, None, None, |tx, _| {
            create(tx, 1, 2, &schema)?;
            activate_new_table(tx, 1, 2)?;
            let block = stage(tx, 9, &[0, 1, 2]);
            publish(tx, 1, 2, 0, &schema, &[block])?;
            tx.column_put([1, 5, 42], b"index")?;
            if mode == "before" {
                hold();
            }
            Ok(())
        });
        assert!(matches!(result, CommitOutcome::Committed(_)));
        hold();
    }
    for mode in ["before", "after"] {
        let root = TestDir::new();
        std::fs::create_dir(&root.0).unwrap();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("--exact")
            .arg("storage::column_catalog::tests::table_gate_process_restart_before_and_after_commit")
            .env(CHILD, mode).env(ROOT, &root.0).spawn().unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while !root.0.join("ready").exists() && std::time::Instant::now() < deadline {
            if let Some(status) = child.try_wait().unwrap() {
                panic!("child exited before fault point: {status}");
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let reached = root.0.join("ready").exists();
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(reached, "child did not reach fault point");
        let db = Database::builder().open(root.0.join("db")).unwrap();
        let publisher = Publisher::open(&db).unwrap();
        let view = publisher.read_view().unwrap();
        let version = view
            .snapshot()
            .open_table(crate::storage::FORMAT)
            .unwrap()
            .get("version")
            .unwrap()
            .unwrap()
            .value();
        if mode == "before" {
            assert_eq!(version, 83);
            assert!(matches!(
                table_layout(&view, 1, 2).unwrap(),
                TableLayout::Rocks
            ));
            assert!(view.snapshot().column_get([1, 5, 42]).unwrap().is_none());
            assert_eq!(publisher.resolve(91).unwrap(), None);
        } else {
            assert_eq!(version, HOT_V2_FORMAT_VERSION);
            assert!(matches!(
                table_layout(&view, 1, 2).unwrap(),
                TableLayout::Column(_)
            ));
            inspect_table(view.snapshot(), 1, 2, 1, 100).unwrap();
            assert_eq!(
                view.snapshot().column_get([1, 5, 42]).unwrap().unwrap(),
                b"index"
            );
            assert_eq!(publisher.resolve(91).unwrap(), Some(1));
        }
    }
}
#[test]
fn inspect_and_versioned_statistics_survive_reopen_and_detect_damage() {
    let root = TestDir::new();
    let stats = TableStatistics {
        version: 1,
        schema_version: 1,
        sampled_at_seq: 2,
        sampled_rows: 2,
        estimated_rows: 3,
        estimated_bytes: 40,
    };
    {
        let db = root.open();
        let schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
        let tx = db.begin_write().unwrap();
        create(&tx, 1, 2, &schema).unwrap();
        let block = stage(&tx, 9, &[0, 1, 2]);
        publish(&tx, 1, 2, 0, &schema, &[block]).unwrap();
        publish_statistics(&tx, 1, 2, &stats).unwrap();
        publish_statistics(&tx, 1, 2, &stats).unwrap();
        let mut different = stats.clone();
        different.estimated_rows += 1;
        assert!(publish_statistics(&tx, 1, 2, &different).is_err());
        tx.commit().unwrap();
    }
    {
        let db = root.open();
        let view = db.begin_read().unwrap();
        inspect_table(&view, 1, 2, 1, 10).unwrap();
        assert_eq!(statistics(&view, 1, 2, 1).unwrap(), stats);
        assert!(inspect_table(&view, 1, 2, 0, 10).is_err());
        assert!(inspect_table(&view, 1, 2, 1, 1).is_err());
        let tx = db.begin_write().unwrap();
        tx.column_delete(column_key(1, 2, 9, 2)).unwrap();
        tx.commit().unwrap();
        assert!(inspect_table(&db.begin_read().unwrap(), 1, 2, 1, 10).is_err());
        // The original physical snapshot remains consistent.
        inspect_table(&view, 1, 2, 1, 10).unwrap();
    }
}
fn stage(tx: &WriteTransaction, block: u64, ids: &[u32]) -> BlockMeta {
    let columns: Vec<_> = ids
        .iter()
        .map(|&id| {
            let data = vec![id as u8, 42];
            tx.column_put(column_key(1, 2, block, id), &data).unwrap();
            ColumnRef {
                column_id: id,
                bytes: data.len() as u64,
                checksum: crc32fast::hash(&data),
            }
        })
        .collect();
    BlockMeta {
        block_id: block,
        schema_version: 1,
        rows: 2,
        encoded_bytes: columns.iter().map(|c| c.bytes).sum(),
        block_indexed: false,
        primary_columns: Vec::new(),
        min_row_id: None,
        max_row_id: None,
        min_sort_key: None,
        max_sort_key: None,
        coverage_token: None,
        statistics: None,
        filter: None,
        column_statistics: Vec::new(),
        columns,
    }
}

fn stage_with_row_ids(tx: &WriteTransaction, id: u64) -> BlockMeta {
    let mut block = stage(tx, id, &[0, 1, 2]);
    for column in 0..3 {
        let (kind, values) = if column < 2 {
            (
                crate::types::Kind::Uint64,
                vec![crate::types::Cell::UInt(2), crate::types::Cell::UInt(3)],
            )
        } else {
            (
                crate::types::Kind::Int,
                vec![crate::types::Cell::Int(2), crate::types::Cell::Int(3)],
            )
        };
        let data = super::super::column_format::encode_column(&kind, 1, &values)
            .unwrap()
            .bytes;
        tx.column_put(column_key(1, 2, id, column), &data).unwrap();
        block.columns[column as usize].bytes = data.len() as u64;
        block.columns[column as usize].checksum = crc32fast::hash(&data);
    }
    block.encoded_bytes = block.columns.iter().map(|column| column.bytes).sum();
    block
}

#[test]
fn lz4_inline_publication_upgrades_format_and_rejects_downgrade() {
    use crate::types::{Cell, Kind};
    let root = TestDir::new();
    let db = root.open();
    let schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
    let tx = db.begin_write().unwrap();
    tx.open_table(crate::storage::FORMAT)
        .unwrap()
        .insert("version", HOT_V2_FORMAT_VERSION)
        .unwrap();
    create(&tx, 1, 2, &schema).unwrap();
    let mut block = stage(&tx, 9, &[0, 1, 2]);
    let values = vec![Cell::Int(42); 256];
    let bytes =
        super::super::column_format::encode_column_compressed(&Kind::Int, 1, &values, false)
            .unwrap()
            .bytes;
    assert_eq!(bytes[9], 2);
    tx.column_put(column_key(1, 2, 9, 2), &bytes).unwrap();
    block.rows = 256;
    block.columns[2].bytes = bytes.len() as u64;
    block.columns[2].checksum = crc32fast::hash(&bytes);
    block.encoded_bytes = block.columns.iter().map(|c| c.bytes).sum();
    publish(&tx, 1, 2, 0, &schema, std::slice::from_ref(&block)).unwrap();
    tx.commit().unwrap();
    let view = db.begin_read().unwrap();
    assert_eq!(
        view.open_table(crate::storage::FORMAT)
            .unwrap()
            .get("version")
            .unwrap()
            .unwrap()
            .value(),
        COMPRESSED_MCOL_FORMAT_VERSION
    );
    inspect_table(&view, 1, 2, 1, crate::types::MAX_SCAN).unwrap();
    drop(view);
    let tx = db.begin_write().unwrap();
    tx.open_table(crate::storage::FORMAT)
        .unwrap()
        .insert("version", BLOCK_INDEX_FORMAT_VERSION)
        .unwrap();
    tx.commit().unwrap();
    let view = db.begin_read().unwrap();
    assert!(read_column(&view, 1, 2, 9, &block.columns[2], crate::types::MAX_SCAN).is_err());
    drop(view);
    let tx = db.begin_write().unwrap();
    assert!(publish(&tx, 1, 2, 1, &schema, std::slice::from_ref(&block)).is_err());
}

#[test]
fn lz4_object_publish_version_gate_and_old_engine_reject() {
    use super::super::column_format as format;
    use super::super::column_objects::ColumnObjects;
    use crate::types::{Cell, Kind, Schema};
    let child_mode = std::env::var("MORS_LZ4_CATALOG_CHILD").ok();
    let root = match child_mode {
        Some(_) => TestDir(std::env::var_os("MORS_LZ4_CATALOG_ROOT").unwrap().into()),
        None => TestDir::new(),
    };
    let checkpoint = |point: &str| {
        if child_mode.as_deref() == Some(point) {
            std::fs::write(root.0.join("ready"), point).unwrap();
            loop {
                std::thread::park();
            }
        }
    };
    let schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
    let sql = Schema {
        fields: vec![field("a")],
        primary: vec![0],
        primary_id: Some(7),
        id: Some(2),
        database_id: None,
        indexes: Vec::new(),
        foreign_keys: Vec::new(),
        sequence: None,
        view: false,
        created_time: None,
        comment: String::new(),
    };
    {
        std::fs::create_dir_all(&root.0).unwrap();
        let db = Database::builder()
            .create(root.0.join(crate::storage::DATABASE_FILE))
            .unwrap();
        let tx = db.begin_write().unwrap();
        tx.open_table(crate::storage::FORMAT)
            .unwrap()
            .insert("version", HOT_V2_FORMAT_VERSION)
            .unwrap();
        create(&tx, 0, 2, &schema).unwrap();
        activate_new_table(&tx, 0, 2).unwrap();
        tx.open_table(crate::storage::CATALOG)
            .unwrap()
            .insert("default.t", serde_json::to_vec(&sql).unwrap().as_slice())
            .unwrap();
        tx.commit().unwrap();
        let view = db.begin_read().unwrap();
        let objects = ColumnObjects::open(view.create_column_object_root().unwrap()).unwrap();
        let mut blocks = Vec::new();
        let tx = db.begin_write().unwrap();
        for block_id in [9, 10] {
            let mut cols = Vec::new();
            for id in 0..3 {
                let kind = if id < 2 { Kind::Uint64 } else { Kind::Int };
                let value = if id < 2 { Cell::UInt(7) } else { Cell::Int(7) };
                let values = vec![value; 256];
                let bytes = format::encode_cold_column(&kind, 1, &values, false, block_id == 10)
                    .unwrap()
                    .bytes;
                assert_eq!(bytes[9], if block_id == 10 { 2 } else { 0 });
                cols.push((id, bytes));
            }
            let inputs: Vec<_> = cols
                .iter()
                .map(|(id, bytes)| (block_id, *id, bytes.as_slice()))
                .collect();
            let ranges = objects.persist(block_id, &inputs, 1024 * 1024).unwrap();
            mark_object_block(&tx, 0, 2, block_id).unwrap();
            let mut refs = Vec::new();
            for (range, (id, bytes)) in ranges.iter().zip(&cols) {
                let loc = ObjectLocation {
                    object_id: range.object_id,
                    block_id,
                    column_id: *id,
                    offset: range.offset,
                    len: range.len,
                    checksum: range.checksum,
                    directory_index: range.directory_index,
                };
                tx.column_put(
                    column_key(0, 2, block_id, *id),
                    encode_object_location(&loc).unwrap(),
                )
                .unwrap();
                refs.push(ColumnRef {
                    column_id: *id,
                    bytes: bytes.len() as u64,
                    checksum: crc32fast::hash(bytes),
                });
            }
            blocks.push(BlockMeta {
                block_id,
                schema_version: 1,
                rows: 256,
                encoded_bytes: refs.iter().map(|r| r.bytes).sum(),
                block_indexed: false,
                primary_columns: Vec::new(),
                min_row_id: None,
                max_row_id: None,
                min_sort_key: None,
                max_sort_key: None,
                coverage_token: None,
                statistics: None,
                filter: None,
                column_statistics: Vec::new(),
                columns: refs,
            });
        }
        publish(&tx, 0, 2, 0, &schema, &blocks).unwrap();
        assert_eq!(
            tx.open_table(crate::storage::FORMAT)
                .unwrap()
                .get("version")
                .unwrap()
                .unwrap()
                .value(),
            COMPRESSED_MCOL_FORMAT_VERSION
        );
        checkpoint("before");
        tx.commit().unwrap();
        checkpoint("after");
        drop(view);
        let tx = db.begin_write().unwrap();
        inspect_sql_catalog(&tx, COMPRESSED_MCOL_FORMAT_VERSION).unwrap();
        drop(tx);
        let tx = db.begin_write().unwrap();
        tx.open_table(crate::storage::FORMAT)
            .unwrap()
            .insert("version", BLOCK_INDEX_FORMAT_VERSION)
            .unwrap();
        tx.commit().unwrap();
        let view = db.begin_read().unwrap();
        assert!(read_column(&view, 0, 2, 10, &blocks[1].columns[2], 1024 * 1024).is_err());
        assert!(read_column(&view, 0, 2, 9, &blocks[0].columns[2], 1024 * 1024).is_ok());
        drop(view);
        let tx = db.begin_write().unwrap();
        tx.open_table(crate::storage::FORMAT)
            .unwrap()
            .insert("version", COMPRESSED_MCOL_FORMAT_VERSION)
            .unwrap();
        tx.commit().unwrap();
    }
    let error = match crate::engine::Engine::open(&root.0) {
        Ok(_) => panic!("baseline reader opened format 87"),
        Err(error) => error,
    };
    assert!(error.message.contains("unsupported storage format"));
    {
        let db = Database::builder()
            .open(root.0.join(crate::storage::DATABASE_FILE))
            .unwrap();
        let tx = db.begin_write().unwrap();
        tx.open_table(crate::storage::FORMAT)
            .unwrap()
            .insert("version", NAMED_SNAPSHOT_FORMAT_VERSION + 1)
            .unwrap();
        tx.commit().unwrap();
    }
    let future_error = match crate::engine::Engine::open_column_candidate(&root.0) {
        Ok(_) => panic!("candidate reader opened unsupported future format 88"),
        Err(error) => error,
    };
    assert!(future_error.message.contains("unsupported storage format"));
}

#[test]
fn lz4_object_publication_sigkill_recovery() {
    use std::os::unix::process::ExitStatusExt;
    for mode in ["before", "after"] {
        let root = TestDir::new();
        std::fs::create_dir_all(&root.0).unwrap();
        let child_root = root.0.join("child");
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("--exact")
            .arg("storage::column_catalog::tests::lz4_object_publish_version_gate_and_old_engine_reject")
            .env("MORS_LZ4_CATALOG_CHILD", mode)
            .env("MORS_LZ4_CATALOG_ROOT", &child_root)
            .spawn().unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while !child_root.join("ready").exists() && std::time::Instant::now() < deadline {
            if let Some(status) = child.try_wait().unwrap() {
                panic!("child exited before checkpoint: {status}");
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let reached = child_root.join("ready").exists();
        child.kill().unwrap();
        assert_eq!(child.wait().unwrap().signal(), Some(9));
        assert!(reached, "child did not reach checkpoint");
        let db = Database::builder()
            .open(child_root.join(crate::storage::DATABASE_FILE))
            .unwrap();
        let view = db.begin_read().unwrap();
        let version = view
            .open_table(crate::storage::FORMAT)
            .unwrap()
            .get("version")
            .unwrap()
            .unwrap()
            .value();
        assert_eq!(
            version,
            if mode == "after" {
                COMPRESSED_MCOL_FORMAT_VERSION
            } else {
                HOT_V2_FORMAT_VERSION
            }
        );
        let cat = catalog_snapshot(&view, 0, 2).unwrap();
        assert_eq!(cat.block_count, if mode == "after" { 2 } else { 0 });
        drop(view);
        let tx = db.begin_write().unwrap();
        inspect_sql_catalog(&tx, version).unwrap();
    }
}

#[test]
fn lz4_wide_50000_rows_object_measurement() {
    use super::super::{column_format as format, column_objects::ColumnObjects};
    use crate::types::{Cell, Kind};
    let root = TestDir::new();
    let db = root.open();
    let kinds = [
        Kind::Uint64,
        Kind::Uint64,
        Kind::Int,
        Kind::Decimal(15, 2),
        Kind::Date,
        Kind::Text,
    ];
    let mut fields = Vec::new();
    for (i, kind) in kinds[2..].iter().enumerate() {
        let mut f = field(&format!("c{i}"));
        f.kind = kind.clone();
        f.nullable = true;
        fields.push(f);
    }
    let schema = SchemaVersion::new(1, fields, vec![]).unwrap();
    let view = db.begin_read().unwrap();
    let objects = ColumnObjects::open(view.create_column_object_root().unwrap()).unwrap();
    let mut columns = Vec::new();
    let mut original = 0usize;
    let mut compressed = 0usize;
    for (id, kind) in kinds.iter().enumerate() {
        let values: Vec<Cell> = (0..50_000)
            .map(|row| {
                if id >= 2 && row % 19 == 0 {
                    return Cell::Null;
                }
                match id {
                    0 => Cell::UInt(row as u64 + 1),
                    1 => Cell::UInt(10),
                    2 => Cell::Int((row % 1000) as i64),
                    3 => Cell::Decimal(format!("{}.00", row % 100)),
                    4 => Cell::Date(format!("2024-{:02}-{:02}", row % 12 + 1, row % 28 + 1)),
                    _ => Cell::Text(format!("category-{:02}", row % 16)),
                }
            })
            .collect();
        let raw = format::encode_column(kind, 1, &values).unwrap();
        let packed = format::encode_column_compressed(kind, 1, &values, true).unwrap();
        original += raw.bytes.len();
        compressed += packed.bytes.len();
        assert_eq!(
            format::decode_column_bounded(kind, 1, &packed.bytes, crate::types::MAX_SCAN).unwrap(),
            values
        );
        columns.push((id as u32, packed.bytes));
    }
    eprintln!(
        "50000 rows, six MCOL columns: raw={original} compressed={compressed} ratio={:.4}",
        compressed as f64 / original as f64
    );
    assert!(compressed < original);
    let inputs: Vec<_> = columns
        .iter()
        .map(|(id, bytes)| (42, *id, bytes.as_slice()))
        .collect();
    let ranges = objects
        .persist(42, &inputs, crate::types::MAX_SCAN)
        .unwrap();
    let tx = db.begin_write().unwrap();
    tx.open_table(crate::storage::FORMAT)
        .unwrap()
        .insert("version", HOT_V2_FORMAT_VERSION)
        .unwrap();
    create(&tx, 0, 2, &schema).unwrap();
    mark_object_block(&tx, 0, 2, 42).unwrap();
    let mut refs = Vec::new();
    for (range, (id, bytes)) in ranges.iter().zip(&columns) {
        let loc = ObjectLocation {
            object_id: range.object_id,
            block_id: 42,
            column_id: *id,
            offset: range.offset,
            len: range.len,
            checksum: range.checksum,
            directory_index: range.directory_index,
        };
        tx.column_put(
            column_key(0, 2, 42, *id),
            encode_object_location(&loc).unwrap(),
        )
        .unwrap();
        refs.push(ColumnRef {
            column_id: *id,
            bytes: bytes.len() as u64,
            checksum: crc32fast::hash(bytes),
        });
    }
    let block = BlockMeta {
        block_id: 42,
        schema_version: 1,
        rows: 50_000,
        encoded_bytes: refs.iter().map(|r| r.bytes).sum(),
        block_indexed: false,
        primary_columns: Vec::new(),
        min_row_id: None,
        max_row_id: None,
        min_sort_key: None,
        max_sort_key: None,
        coverage_token: None,
        statistics: None,
        filter: None,
        column_statistics: Vec::new(),
        columns: refs,
    };
    publish(&tx, 0, 2, 0, &schema, std::slice::from_ref(&block)).unwrap();
    tx.commit().unwrap();
    drop(view);
    let view = db.begin_read().unwrap();
    for (reference, (_, expected)) in block.columns.iter().zip(&columns) {
        assert_eq!(
            read_column(&view, 0, 2, 42, reference, crate::types::MAX_SCAN).unwrap(),
            *expected
        );
    }
}
#[test]
fn block_index_metadata_defaults_and_validation() {
    let root = TestDir::new();
    let db = root.open();
    let tx = db.begin_write().unwrap();
    let schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
    let mut block = stage(&tx, 9, &[0, 1, 2]);
    assert_eq!(
        encoded_block_bytes(&block).unwrap(),
        encode_block(&block).unwrap().len()
    );
    let legacy = serde_json::to_value(&block).unwrap();
    assert!(legacy.get("block_indexed").is_none());
    assert!(legacy.get("primary_columns").is_none());
    let decoded: BlockMeta = serde_json::from_value(legacy).unwrap();
    assert!(!decoded.block_indexed);
    assert!(decoded.primary_columns.is_empty());
    validate_block(&decoded, &schema).unwrap();
    block.block_indexed = true;
    block.min_sort_key = Some(vec![0, 42, 255]);
    assert_eq!(
        encoded_block_bytes(&block).unwrap(),
        encode_block(&block).unwrap().len()
    );
    assert!(validate_block(&block, &schema).is_err());
    block.primary_columns = vec![2];
    block.min_row_id = Some(10);
    block.max_row_id = Some(11);
    block.min_sort_key = Some(vec![1]);
    block.max_sort_key = Some(vec![2]);
    validate_block(&block, &schema).unwrap();
    let mut bad_span = block.clone();
    bad_span.max_row_id = Some(10);
    assert!(validate_block(&bad_span, &schema).is_err());
    block.primary_columns.push(2);
    assert!(validate_block(&block, &schema).is_err());
    block.primary_columns.pop();
    block.min_row_id = Some(12);
    assert!(validate_block(&block, &schema).is_err());
    block.min_row_id = Some(10);
    tx.open_table(crate::storage::FORMAT)
        .unwrap()
        .insert("version", HOT_V2_FORMAT_VERSION)
        .unwrap();
    create(&tx, 1, 2, &schema).unwrap();
    publish(&tx, 1, 2, 0, &schema, &[block]).unwrap();
    tx.commit().unwrap();
    let view = db.begin_read().unwrap();
    assert_eq!(
        view.open_table(crate::storage::FORMAT)
            .unwrap()
            .get("version")
            .unwrap()
            .unwrap()
            .value(),
        BLOCK_INDEX_FORMAT_VERSION
    );
    let cat = catalog_snapshot(&view, 1, 2).unwrap();
    let blocks = cat.block_pages().next_page(4).unwrap();
    assert_eq!(blocks.len(), 1);
    assert!(blocks[0].block_indexed);
    assert_eq!(blocks[0].primary_columns, vec![2]);
    assert_eq!(blocks[0].min_row_id, Some(10));
    assert_eq!(blocks[0].max_row_id, Some(11));
    assert!(cat.block_by_id(9).unwrap().block_indexed);
    drop(view);
    let tx = db.begin_write().unwrap();
    set_head_counts_for_test(&tx, 1, 2, 1, 0).unwrap();
    tx.commit().unwrap();
    let view = db.begin_read().unwrap();
    assert_eq!(
        catalog_snapshot(&view, 1, 2)
            .unwrap()
            .block_by_id(9)
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidData
    );
    drop(view);
    let tx = db.begin_write().unwrap();
    set_head_counts_for_test(&tx, 1, 2, 1, 1).unwrap();
    tx.commit().unwrap();
    // Format gate must fail closed if format version is below 86.
    let tx = db.begin_write().unwrap();
    tx.open_table(crate::storage::FORMAT)
        .unwrap()
        .insert("version", HOT_V2_FORMAT_VERSION)
        .unwrap();
    tx.commit().unwrap();
    let view = db.begin_read().unwrap();
    let cat = catalog_snapshot(&view, 1, 2).unwrap();
    assert!(cat.block_pages().next_page(4).is_err());
}
#[test]
fn column_key_matches_adr_fixture() {
    let hex = "010300000000000000010000000000000002000000000000000300000004";
    let expected: Vec<u8> = (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect();
    assert_eq!(column_key(1, 2, 3, 4), expected);
}
#[test]
fn real_database_snapshot_reopen_and_missing_published_reference() {
    let root = TestDir::new();
    {
        let db = root.open();
        let schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
        let tx = db.begin_write().unwrap();
        create(&tx, 1, 2, &schema).unwrap();
        tx.commit().unwrap();
        let view = db.begin_read().unwrap();
        let tx = db.begin_write().unwrap();
        let block = stage(&tx, 9, &[0, 1, 2]);
        publish(&tx, 1, 2, 0, &schema, &[block]).unwrap();
        tx.commit().unwrap();
        assert_eq!(catalog_snapshot(&view, 1, 2).unwrap().generation, 0);
        assert_eq!(
            catalog_snapshot(&db.begin_read().unwrap(), 1, 2)
                .unwrap()
                .block_pages()
                .next_page(2)
                .unwrap()
                .len(),
            1
        );
    }
    {
        let db = root.open();
        assert_eq!(
            catalog_snapshot(&db.begin_read().unwrap(), 1, 2)
                .unwrap()
                .generation,
            1
        );
        let tx = db.begin_write().unwrap();
        tx.column_delete(block_key(1, 2, 1, 9)).unwrap();
        tx.commit().unwrap();
        let view = db.begin_read().unwrap();
        let catalog = catalog_snapshot(&view, 1, 2).unwrap();
        assert!(catalog.block_pages().next_page(2).is_err());
        assert_eq!(
            catalog.block_by_id(9).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }
}
#[test]
fn abort_orphan_schema_ids_and_generation_conflict() {
    let root = TestDir::new();
    let db = root.open();
    let mut schema = SchemaVersion::new(1, vec![field("a"), field("b")], vec![]).unwrap();
    let tx = db.begin_write().unwrap();
    create(&tx, 1, 2, &schema).unwrap();
    tx.commit().unwrap();
    let tx = db.begin_write().unwrap();
    let block = stage(&tx, 9, &[0, 1, 2, 3]);
    publish(&tx, 1, 2, 0, &schema, &[block]).unwrap();
    drop(tx);
    assert!(
        catalog_snapshot(&db.begin_read().unwrap(), 1, 2)
            .unwrap()
            .block_pages()
            .next_page(2)
            .unwrap()
            .is_empty()
    );
    schema.drop_column(2).unwrap();
    assert_eq!(schema.add(field("a")).unwrap(), 4);
    schema.version = 2;
    let tx = db.begin_write().unwrap();
    publish(&tx, 1, 2, 0, &schema, &[]).unwrap();
    tx.commit().unwrap();
    let tx = db.begin_write().unwrap();
    assert!(publish(&tx, 1, 2, 0, &schema, &[]).is_err());
    drop(tx);
    let mut illegal = schema.clone();
    illegal.version = 3;
    illegal.columns[1].id = 2;
    let tx = db.begin_write().unwrap();
    assert!(publish(&tx, 1, 2, 1, &illegal, &[]).is_err());
}

#[test]
fn direct_block_lookup_rejects_corrupt_metadata() {
    let root = TestDir::new();
    let db = root.open();
    let schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
    let tx = db.begin_write().unwrap();
    create(&tx, 1, 2, &schema).unwrap();
    let block = stage(&tx, 9, &[0, 1, 2]);
    publish(&tx, 1, 2, 0, &schema, std::slice::from_ref(&block)).unwrap();
    tx.commit().unwrap();
    for damaged in [
        {
            let mut b = block.clone();
            b.block_id = 10;
            b
        },
        {
            let mut b = block.clone();
            b.rows = 0;
            b
        },
        {
            let mut b = block.clone();
            b.schema_version = 2;
            b
        },
    ] {
        let tx = db.begin_write().unwrap();
        tx.column_put(block_key(1, 2, 1, 9), encode_block(&damaged).unwrap())
            .unwrap();
        tx.commit().unwrap();
        let view = db.begin_read().unwrap();
        let catalog = catalog_snapshot(&view, 1, 2).unwrap();
        assert_eq!(
            catalog.block_by_id(9).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(
            catalog.block_pages().next_page(1).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }
}

#[test]
fn block_pages_keep_order_and_snapshot_across_layout_publication() {
    let root = TestDir::new();
    let db = root.open();
    let schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
    let tx = db.begin_write().unwrap();
    create(&tx, 1, 2, &schema).unwrap();
    let blocks = [u64::MAX, 3, 7].map(|id| stage(&tx, id, &[0, 1, 2]));
    publish(&tx, 1, 2, 0, &schema, &blocks).unwrap();
    tx.commit().unwrap();
    let view = db.begin_read().unwrap();
    let catalog = catalog_snapshot(&view, 1, 2).unwrap();
    assert_eq!((catalog.generation, catalog.block_count), (1, 3));
    assert_eq!(catalog.block_by_id(7).unwrap().block_id, 7);
    let mut pages = catalog.block_pages();
    assert!(pages.next_page(0).is_err());
    assert_eq!(pages.next_page(1).unwrap()[0].block_id, 3);

    let tx = db.begin_write().unwrap();
    publish(&tx, 1, 2, 1, &schema, &blocks[..1]).unwrap();
    tx.column_delete(block_key(1, 2, 1, 7)).unwrap();
    tx.commit().unwrap();
    assert_eq!(catalog.block_by_id(7).unwrap().block_id, 7);
    let ids: Vec<_> = pages
        .next_page(2)
        .unwrap()
        .into_iter()
        .map(|block| block.block_id)
        .collect();
    assert_eq!(ids, [7, u64::MAX]);
    assert!(pages.next_page(2).unwrap().is_empty());

    let view = db.begin_read().unwrap();
    let catalog = catalog_snapshot(&view, 1, 2).unwrap();
    assert_eq!((catalog.generation, catalog.block_count), (2, 1));
    let mut pages = catalog.block_pages();
    assert_eq!(pages.next_page(1).unwrap()[0].block_id, u64::MAX);
    assert!(pages.next_page(1).unwrap().is_empty());
}

#[test]
fn persisted_unpublished_payload_is_not_visible_after_reopen() {
    let root = TestDir::new();
    {
        let db = root.open();
        let schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
        let tx = db.begin_write().unwrap();
        create(&tx, 1, 2, &schema).unwrap();
        tx.commit().unwrap();
        let tx = db.begin_write().unwrap();
        stage(&tx, 77, &[0, 1, 2]);
        tx.commit().unwrap();
    }
    let db = root.open();
    let snapshot = db.begin_read().unwrap();
    assert!(
        snapshot
            .column_get(column_key(1, 2, 77, 2))
            .unwrap()
            .is_some()
    );
    assert!(
        catalog_snapshot(&snapshot, 1, 2)
            .unwrap()
            .block_pages()
            .next_page(2)
            .unwrap()
            .is_empty()
    );
}
#[test]
fn old_schema_block_survives_layout_change() {
    let root = TestDir::new();
    let db = root.open();
    let mut schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
    let tx = db.begin_write().unwrap();
    create(&tx, 1, 2, &schema).unwrap();
    let block = stage(&tx, 9, &[0, 1, 2]);
    publish(&tx, 1, 2, 0, &schema, std::slice::from_ref(&block)).unwrap();
    tx.commit().unwrap();
    schema.version = 2;
    schema.add(field("b")).unwrap();
    let tx = db.begin_write().unwrap();
    publish(&tx, 1, 2, 1, &schema, &[block]).unwrap();
    tx.commit().unwrap();
    let snapshot = db.begin_read().unwrap();
    let current = catalog_snapshot(&snapshot, 1, 2).unwrap();
    assert_eq!(current.schema.version, 2);
    assert_eq!(
        current.block_pages().next_page(1).unwrap()[0].schema_version,
        1
    );
}

#[test]
fn historical_schema_payload_must_match_its_key() {
    let root = TestDir::new();
    let db = root.open();
    let mut schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
    let tx = db.begin_write().unwrap();
    create(&tx, 1, 2, &schema).unwrap();
    let block = stage(&tx, 9, &[0, 1, 2]);
    publish(&tx, 1, 2, 0, &schema, std::slice::from_ref(&block)).unwrap();
    schema.version = 2;
    publish(&tx, 1, 2, 1, &schema, &[block]).unwrap();
    tx.commit().unwrap();
    let tx = db.begin_write().unwrap();
    tx.column_put(schema_key(1, 2, 1), encode(&schema).unwrap())
        .unwrap();
    tx.commit().unwrap();
    let view = db.begin_read().unwrap();
    let catalog = catalog_snapshot(&view, 1, 2).unwrap();
    assert!(catalog.block_pages().next_page(1).is_err());
    assert!(catalog.block_by_id(9).is_err());
}
#[test]
fn catalog_does_not_read_corrupt_unprojected_payload_after_reopen() {
    let root = TestDir::new();
    {
        let db = root.open();
        let schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
        let tx = db.begin_write().unwrap();
        create(&tx, 1, 2, &schema).unwrap();
        let block = stage(&tx, 9, &[0, 1, 2]);
        publish(&tx, 1, 2, 0, &schema, &[block]).unwrap();
        tx.commit().unwrap();
        let tx = db.begin_write().unwrap();
        tx.column_put(column_key(1, 2, 9, 2), b"damaged").unwrap();
        tx.commit().unwrap();
    }
    let db = root.open();
    let snapshot = db.begin_read().unwrap();
    let catalog = catalog_snapshot(&snapshot, 1, 2).unwrap();
    let page = catalog.block_pages().next_page(1).unwrap();
    let block = &page[0];
    assert_eq!(
        read_column(&snapshot, 1, 2, block.block_id, &block.columns[0], 2).unwrap(),
        [0, 42]
    );
    assert!(read_column(&snapshot, 1, 2, block.block_id, &block.columns[2], 2).is_err());
    assert_eq!(
        read_column(&snapshot, 1, 2, block.block_id, &block.columns[0], 1)
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidInput
    );
}
#[test]
fn durable_roots_and_retirement_are_atomic_and_idempotent() {
    let root = TestDir::new();
    {
        let db = root.open();
        let tx = db.begin_write().unwrap();
        let protected = RetentionRoot {
            kind: RootKind::NamedSnapshot,
            read_seq: 8,
        };
        retain(&tx, 1, 2, "snapshot", protected.clone()).unwrap();
        retain(&tx, 1, 2, "snapshot", protected).unwrap();
        retain(
            &tx,
            1,
            2,
            "snapshot",
            RetentionRoot {
                kind: RootKind::Pitr,
                read_seq: 7,
            },
        )
        .unwrap();
        let entry = Retirement {
            task: 4,
            generation: 1,
            begin_seq: 3,
            end_seq: 9,
            blocks: vec![9],
        };
        retire(&tx, 1, 2, &entry).unwrap();
        retire(&tx, 1, 2, &entry).unwrap();
        assert!(
            retire(
                &tx,
                1,
                2,
                &Retirement {
                    end_seq: 10,
                    ..entry
                }
            )
            .is_err()
        );
        tx.commit().unwrap();
    }
    {
        let db = root.open();
        let snapshot = db.begin_read().unwrap();
        assert_eq!(
            retention_snapshot(&snapshot, 1, 2).unwrap().roots["snapshot:snapshot"].read_seq,
            8
        );
        assert_eq!(retirement(&snapshot, 1, 2, 4).unwrap().blocks, vec![9]);
        assert_eq!(retirements(&snapshot, 1, 2, None, 1).unwrap()[0].task, 4);
        assert!(retirements(&snapshot, 1, 2, Some(4), 1).unwrap().is_empty());
        let tx = db.begin_write().unwrap();
        release(&tx, 1, 2, RootKind::NamedSnapshot, "snapshot").unwrap();
        tx.commit().unwrap();
        let current = retention_snapshot(&db.begin_read().unwrap(), 1, 2).unwrap();
        assert_eq!(current.roots.len(), 1);
        assert!(current.roots.contains_key("pitr:snapshot"));
        assert_eq!(retention_snapshot(&snapshot, 1, 2).unwrap().roots.len(), 2);
    }
}

#[test]
fn object_location_rejects_damage_and_wrong_identity() {
    let reference = ColumnRef {
        column_id: 2,
        bytes: 49,
        checksum: 123,
    };
    let location = ObjectLocation {
        object_id: 7,
        block_id: 8,
        column_id: 2,
        offset: 64,
        len: 49,
        checksum: 123,
        directory_index: None,
    };
    let encoded = encode_object_location(&location).unwrap();
    assert_eq!(
        object_location(&encoded, 8, &reference).unwrap(),
        Some(location)
    );
    assert!(object_location(&encoded, 9, &reference).is_err());
    let mut damaged = encoded;
    *damaged.last_mut().unwrap() ^= 1;
    assert!(object_location(&damaged, 8, &reference).is_err());
    assert!(
        object_location(b"unknown", 8, &reference)
            .unwrap()
            .is_none()
    );
    assert!(object_location(b"MCOL", 8, &reference).unwrap().is_none());
    assert!(resolve_location(Some(&[1]), b"MCOL", 8, &reference).is_err());
    assert!(resolve_location(Some(&[2]), b"MCOL", 8, &reference).is_err());
}

#[test]
fn block_meta_v2_binary_roundtrip_and_damage_rejection() {
    let block = BlockMeta {
        block_id: 42,
        schema_version: 3,
        rows: 8192,
        encoded_bytes: 1_234_567,
        block_indexed: true,
        primary_columns: vec![1, 2],
        min_row_id: Some(100),
        max_row_id: Some(8291),
        min_sort_key: Some(vec![0, 1, 2, 3]),
        max_sort_key: Some(vec![9, 8, 7, 6]),
        coverage_token: Some(77),
        statistics: Some(vec![11, 22]),
        filter: None,
        column_statistics: vec![ColumnStatistics {
            column_id: 1,
            schema_version: 3,
            payload: vec![0xAA; 64],
        }],
        columns: vec![
            ColumnRef {
                column_id: 1,
                bytes: 4096,
                checksum: 0x1234_5678,
            },
            ColumnRef {
                column_id: 2,
                bytes: 2048,
                checksum: 0x9ABC_DEF0,
            },
        ],
    };
    let encoded = encode_block(&block).unwrap();
    assert_eq!(
        u16::from_le_bytes([encoded[4], encoded[5]]),
        BLOCK_BINARY_VERSION
    );
    assert_eq!(encoded_block_bytes(&block).unwrap(), encoded.len());
    let decoded = decode_block(&encoded).unwrap();
    assert_eq!(decoded.block_id, block.block_id);
    assert_eq!(decoded.schema_version, block.schema_version);
    assert_eq!(decoded.rows, block.rows);
    assert_eq!(decoded.encoded_bytes, block.encoded_bytes);
    assert_eq!(decoded.block_indexed, block.block_indexed);
    assert_eq!(decoded.primary_columns, block.primary_columns);
    assert_eq!(decoded.min_row_id, block.min_row_id);
    assert_eq!(decoded.max_row_id, block.max_row_id);
    assert_eq!(decoded.min_sort_key, block.min_sort_key);
    assert_eq!(decoded.max_sort_key, block.max_sort_key);
    assert_eq!(decoded.coverage_token, block.coverage_token);
    assert_eq!(decoded.statistics, block.statistics);
    assert_eq!(decoded.filter, block.filter);
    assert_eq!(decoded.column_statistics.len(), 1);
    assert_eq!(decoded.column_statistics[0].payload, vec![0xAA; 64]);
    assert_eq!(decoded.columns.len(), 2);
    assert_eq!(decoded.columns[1].checksum, 0x9ABC_DEF0);

    // Bit-flip CRC rejection
    let mut damaged = encoded.clone();
    *damaged.last_mut().unwrap() ^= 1;
    assert!(decode_block(&damaged).is_err());

    // Truncated payload with recomputed CRC must fail
    let mut trunc = encoded[..encoded.len() - 4].to_vec();
    let crc = crc32fast::hash(&trunc[HEADER..]).to_le_bytes();
    trunc[6..10].copy_from_slice(&crc);
    assert!(decode_block(&trunc).is_err());

    // Trailing garbage with recomputed CRC must fail
    let mut trailing = encoded;
    trailing.push(0);
    let crc = crc32fast::hash(&trailing[HEADER..]).to_le_bytes();
    trailing[6..10].copy_from_slice(&crc);
    assert!(decode_block(&trailing).is_err());
}

#[test]
fn tiered_startup_checks_mobj_headers_only_and_full_verify_catches_payload_damage() {
    let root = TestDir::new();
    let (object_root, block_meta) = {
        let db = root.open();
        let object_root = db
            .begin_read()
            .unwrap()
            .create_column_object_root()
            .unwrap()
            .to_owned();
        let objects = super::super::column_objects::ColumnObjects::open(&object_root).unwrap();
        let schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
        let tx = db.begin_write().unwrap();
        create(&tx, 1, 2, &schema).unwrap();
        let block = gc_object_block(&tx, &objects, 2, 9);
        publish(&tx, 1, 2, 0, &schema, std::slice::from_ref(&block)).unwrap();
        tx.commit().unwrap();
        (object_root, block)
    };
    let object_path = object_root.join(format!("{:016x}.mobj", block_meta.block_id));
    let original = std::fs::read(&object_path).unwrap();

    // Healthy store passes both fast startup and full verification.
    {
        let db = root.open();
        let view = db.begin_read().unwrap();
        assert_eq!(
            inspect_table_with_mode(&view, 1, 2, 256, crate::types::MAX_SCAN, InspectMode::Fast)
                .unwrap()
                .blocks,
            1
        );
        assert_eq!(
            inspect_table_with_mode(&view, 1, 2, 16, crate::types::MAX_SCAN, InspectMode::Full)
                .unwrap()
                .columns,
            3
        );
        inspect_table(&view, 1, 2, 16, crate::types::MAX_SCAN).unwrap();
    }

    // Corrupt a payload byte past header(32)+entry(32) without touching MOBJ header or MEND footer.
    let mut corrupt_payload = original.clone();
    corrupt_payload[68] ^= 0xff;
    std::fs::write(&object_path, &corrupt_payload).unwrap();
    {
        let db = root.open();
        let view = db.begin_read().unwrap();
        inspect_table_with_mode(&view, 1, 2, 256, crate::types::MAX_SCAN, InspectMode::Fast)
            .unwrap();
        assert!(
            inspect_table_with_mode(&view, 1, 2, 16, crate::types::MAX_SCAN, InspectMode::Full)
                .is_err()
        );
        assert!(inspect_table(&view, 1, 2, 16, crate::types::MAX_SCAN).is_err());
        assert!(read_column(&view, 1, 2, block_meta.block_id, &block_meta.columns[0], 2).is_err());
    }

    // Corrupt MEND footer -> fast startup must fail immediately.
    let mut corrupt_footer = original.clone();
    let last = corrupt_footer.len() - 1;
    corrupt_footer[last] ^= 0xff;
    std::fs::write(&object_path, &corrupt_footer).unwrap();
    {
        let db = root.open();
        let view = db.begin_read().unwrap();
        assert!(
            inspect_table_with_mode(&view, 1, 2, 256, crate::types::MAX_SCAN, InspectMode::Fast)
                .is_err()
        );
    }

    // Remove .mobj file -> fast startup must fail immediately.
    std::fs::remove_file(&object_path).unwrap();
    {
        let db = root.open();
        let view = db.begin_read().unwrap();
        assert!(
            inspect_table_with_mode(&view, 1, 2, 256, crate::types::MAX_SCAN, InspectMode::Fast)
                .is_err()
        );
    }
}
