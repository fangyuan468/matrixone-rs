#[test]
fn historical_delta_reserves_vec_growth_before_allocating() {
    use super::{DeltaRow, reserve_historical_delta};
    let mut rows = Vec::new();
    let mut used = 0;
    let slot = std::mem::size_of::<DeltaRow>();
    let error = reserve_historical_delta(&mut rows, &mut used, 4 * slot - 1).unwrap_err();
    assert!(
        error
            .get_ref()
            .unwrap()
            .is::<crate::types::GenerationBudgetExceeded>()
    );
    assert_eq!(rows.capacity(), 0);
    assert_eq!(used, 0);
    reserve_historical_delta(&mut rows, &mut used, 4 * slot).unwrap();
    assert_eq!(used, rows.capacity() * slot);
    for row_id in 1..=4 {
        rows.push(DeltaRow {
            row_id,
            begin_seq: 1,
            row: None,
        });
    }
    let old_capacity = rows.capacity();
    let old_used = used;
    let growth_peak = used + old_capacity * 2 * slot;
    let error = reserve_historical_delta(&mut rows, &mut used, growth_peak - 1).unwrap_err();
    assert!(
        error
            .get_ref()
            .unwrap()
            .is::<crate::types::GenerationBudgetExceeded>()
    );
    assert_eq!(rows.capacity(), old_capacity);
    assert_eq!(used, old_used);
    reserve_historical_delta(&mut rows, &mut used, growth_peak).unwrap();
    assert_eq!(used, rows.capacity() * slot);
}

// A minimal reducer exercises storage failure and cancellation independently
// of SQL aggregate types.
pub(super) struct TestReducer;
impl super::super::ParallelBlockReducer for TestReducer {
    type State = (usize, usize);
    fn new_state(&self, budget: usize) -> Self::State {
        (0, budget)
    }
    fn add_row(
        &self,
        state: &mut Self::State,
        _: crate::batch::RowRef<'_>,
    ) -> crate::types::Result<()> {
        if state.1 < 1024 {
            return Err(crate::types::Error::resource("test group budget exceeded"));
        }
        state.0 += 1;
        Ok(())
    }
    fn validate(
        &self,
        _: &Self::State,
        _: &mut dyn FnMut() -> crate::types::Result<()>,
    ) -> crate::types::Result<()> {
        Ok(())
    }
    fn merge(&self, state: &mut Self::State, partial: Self::State) -> crate::types::Result<()> {
        state.0 += partial.0;
        Ok(())
    }
}
use super::*;
use crate::kv::{Database, ReadableDatabase};
use crate::storage::{
    column_catalog as catalog, column_format as format, column_mvcc as mvcc, column_objects,
};
use crate::types::{Cell, Field, Kind, Schema};
use std::sync::atomic::Ordering;

#[test]
fn three_predicates_only_read_wide_column_for_matching_blocks() {
    let dir = std::env::temp_dir().join(format!(
        "mors-column-late-three-predicates-{}",
        std::process::id()
    ));
    let db = Database::builder().create(&dir).unwrap();
    {
        let tx = db.begin_write().unwrap();
        tx.open_table(crate::storage::FORMAT)
            .unwrap()
            .insert("version", crate::storage::STORAGE_FORMAT_VERSION)
            .unwrap();
        tx.commit().unwrap();
    }
    let publisher = mvcc::Publisher::open(&db).unwrap();
    let fields: Vec<Field> = [
        ("a", Kind::Int),
        ("b", Kind::Int),
        ("c", Kind::Int),
        ("wide", Kind::Binary),
    ]
    .into_iter()
    .map(|(name, kind)| {
        serde_json::from_value(serde_json::json!({"name": name, "kind": kind, "nullable": true}))
            .unwrap()
    })
    .collect();
    let schema: Schema =
        serde_json::from_value(serde_json::json!({"fields": fields, "primary": null})).unwrap();
    let cs = catalog::SchemaVersion::new(1, schema.fields.clone(), vec![]).unwrap();
    let sizes = std::cell::RefCell::new(std::collections::BTreeMap::new());
    let snapshot = db.begin_read().unwrap();
    let objects =
        column_objects::ColumnObjects::open(snapshot.create_column_object_root().unwrap()).unwrap();
    assert!(matches!(
        publisher.publish(1, None, None, |tx, seq| {
            catalog::create(tx, 1, 2, &cs)?;
            let mut blocks = Vec::new();
            for block_id in [10u64, 11] {
                let mut encoded = Vec::new();
                for col in 0..6 {
                    let kind = match col {
                        0 | 1 => Kind::Uint64,
                        2..=4 => Kind::Int,
                        _ => Kind::Binary,
                    };
                    let values: Vec<Cell> = (0..128)
                        .map(|row| match col {
                            0 => Cell::UInt((block_id - 10) * 128 + row + 1),
                            1 => Cell::UInt(seq),
                            2 => Cell::Int(row as i64),
                            3 => Cell::Int(block_id as i64),
                            4 => Cell::Int((row % 7) as i64),
                            _ => Cell::Binary(vec![row as u8; 1024]),
                        })
                        .collect();
                    let payload = format::encode_column(&kind, 1, &values).unwrap().bytes;
                    sizes.borrow_mut().insert((block_id, col), payload.len());
                    encoded.push(payload);
                }
                let columns: Vec<_> = encoded
                    .iter()
                    .enumerate()
                    .map(|(col, bytes)| (block_id, col as u32, bytes.as_slice()))
                    .collect();
                let ranges = objects.persist(block_id, &columns, 1_000_000)?;
                catalog::mark_object_block(tx, 1, 2, block_id)?;
                let mut refs = Vec::new();
                for range in ranges {
                    tx.column_put(
                        format::column_key(1, 2, block_id, range.column_id),
                        catalog::encode_object_location(&catalog::ObjectLocation {
                            object_id: range.object_id,
                            block_id,
                            column_id: range.column_id,
                            offset: range.offset,
                            len: range.len,
                            checksum: range.checksum,
                            directory_index: range.directory_index,
                        })?,
                    )?;
                    refs.push(catalog::ColumnRef {
                        column_id: range.column_id,
                        bytes: range.len,
                        checksum: range.checksum,
                    });
                }
                blocks.push(catalog::BlockMeta {
                    block_id,
                    schema_version: 1,
                    rows: 128,
                    encoded_bytes: refs.iter().map(|v| v.bytes).sum(),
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
            catalog::publish(tx, 1, 2, 0, &cs, &blocks)
        }),
        mvcc::CommitOutcome::Committed(1)
    ));
    let view = publisher.read_view().unwrap();
    let cancel = AtomicBool::new(false);
    let inputs = ScanInputs::default();
    let request = || ScanRequest {
        schema: &schema,
        projection: &[false, false, false, true],
        predicate_columns: &[true, true, true, false],
        inputs: &inputs,
        budget: 4_000_000,
        cancel: &cancel,
    };
    let mut output = Vec::new();
    crate::exec_guard::reset_stats();
    let trace = scan(
        &view,
        1,
        2,
        request(),
        |_| Ok(true),
        |row| Ok(row[0] == Cell::Int(7) && row[1] == Cell::Int(10) && row[2] == Cell::Int(0)),
        |batch| {
            for row in 0..batch.rows() {
                output.push(batch.row(row).value(3)?.into_cell());
            }
            Ok(true)
        },
    )
    .unwrap();
    assert_eq!(output, vec![Cell::Binary(vec![7; 1024])]);
    assert!(trace.columns.contains(&(10, 5)));
    assert!(!trace.columns.contains(&(11, 5)));
    let sizes = sizes.borrow();
    let expected: usize = trace.columns.iter().map(|key| sizes[key]).sum();
    assert_eq!(trace.column_bytes, expected);
    let wide_size = sizes[&(10, 5)];
    drop(sizes);
    let stats = crate::exec_guard::snapshot_stats();
    assert_eq!(stats.blocks_total, 2);
    assert_eq!(stats.columns_read, trace.columns.len());
    assert_eq!(stats.column_bytes_read, trace.column_bytes);
    crate::exec_guard::reset_stats();
    let empty = scan(
        &view,
        1,
        2,
        request(),
        |_| Ok(true),
        |_| Ok(false),
        |_| panic!("empty selection must not emit"),
    )
    .unwrap();
    assert!(empty.columns.iter().all(|(_, column)| *column != 5));
    assert_eq!(trace.column_bytes - empty.column_bytes, wide_size);
    let stats = crate::exec_guard::snapshot_stats();
    assert_eq!(stats.blocks_total, 2);
    assert_eq!(stats.columns_read, empty.columns.len());
    assert_eq!(stats.column_bytes_read, empty.column_bytes);
    eprintln!(
        "three-predicate scan: zero-match={} bytes, one-match={} bytes, wide-column={} bytes",
        empty.column_bytes, trace.column_bytes, wide_size
    );
    drop(view);
    drop(objects);
    drop(snapshot);
    drop(db);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn prune_exact_decimal_text_and_float_boundaries() {
    use PruneOp::*;
    for kind in [Kind::Decimal(10, 2), Kind::Decimal(65, 2)] {
        let values = [
            Cell::Decimal("-10.50".into()),
            Cell::Decimal("-2.10".into()),
            Cell::Decimal("1.00".into()),
        ];
        let encoded = format::encode_column(&kind, 1, &values).unwrap();
        let stats = format::encode_stats(&encoded.stats).unwrap();
        let check = |op| {
            PrunePredicate {
                column_id: 1,
                kind: kind.clone(),
                op,
            }
            .may_match(3, Some(&stats))
        };
        assert!(check(Eq(Cell::Decimal("01.0".into()))));
        assert!(check(Eq(Cell::Decimal("-2.1".into()))));
        assert!(!check(Lt(Cell::Decimal("-10.50".into()))));
        assert!(check(Eq(Cell::Decimal("1.001".into())))); // nonrepresentable: keep
    }
    let encoded = format::encode_column(&Kind::Float, 1, &[Cell::Float(-0.0)]).unwrap();
    let stats = format::encode_stats(&encoded.stats).unwrap();
    for value in [0.0, -0.0, f64::NAN, f64::INFINITY] {
        assert!(
            PrunePredicate {
                column_id: 1,
                kind: Kind::Float,
                op: Eq(Cell::Float(value))
            }
            .may_match(1, Some(&stats))
        );
    }
    let kind = Kind::Varchar(20);
    let encoded = format::encode_column(
        &kind,
        1,
        &[Cell::Text("A\0a".into()), Cell::Text("é".into())],
    )
    .unwrap();
    let stats = format::encode_stats(&encoded.stats).unwrap();
    assert!(
        PrunePredicate {
            column_id: 1,
            kind,
            op: Eq(Cell::Text("A\0a".into()))
        }
        .may_match(2, Some(&stats))
    );
}

#[test]
fn int32_statistics_keep_out_of_range_and_handle_null_and_boundaries() {
    use PruneOp::*;
    let values = [
        Cell::Int(i32::MIN.into()),
        Cell::Null,
        Cell::Int(i32::MAX.into()),
    ];
    let encoded = format::encode_column(&Kind::Int32, 1, &values).unwrap();
    let stats = format::encode_stats(&encoded.stats).unwrap();
    let check = |op| {
        PrunePredicate {
            column_id: 2,
            kind: Kind::Int32,
            op,
        }
        .may_match(3, Some(&stats))
    };
    assert!(check(IsNull));
    assert!(check(Eq(Cell::Int(i32::MIN.into()))));
    assert!(check(Eq(Cell::Int(i32::MAX.into()))));
    assert!(!check(Lt(Cell::Int(i32::MIN.into()))));
    assert!(!check(Gt(Cell::Int(i32::MAX.into()))));
    assert!(check(Eq(Cell::Int(i64::MAX))));
    assert!(check(Eq(Cell::Int(i64::MIN))));
}

#[test]
fn bound_statistics_are_conservative_and_use_null_range_and_bloom() {
    use PruneOp::*;
    let encoded =
        format::encode_column(&Kind::Int, 1, &[Cell::Int(1), Cell::Null, Cell::Int(100)]).unwrap();
    let bytes = format::encode_stats(&encoded.stats).unwrap();
    let check = |op| {
        PrunePredicate {
            column_id: 2,
            kind: Kind::Int,
            op,
        }
        .may_match(3, Some(&bytes))
    };
    assert!(check(IsNull));
    assert!(check(IsNotNull));
    assert!(check(Eq(Cell::Int(1))));
    assert!(!check(Lt(Cell::Int(1))));
    assert!(check(Le(Cell::Int(1))));
    assert!(!check(Gt(Cell::Int(100))));
    assert!(check(Ge(Cell::Int(100))));
    // Probe a gap inside the ZoneMap and find a definite Bloom miss.
    assert!((2..100).any(|n| !check(Eq(Cell::Int(n)))));
    let pred = PrunePredicate {
        column_id: 2,
        kind: Kind::Int,
        op: Eq(Cell::Int(999)),
    };
    assert!(pred.may_match(3, None));
    assert!(pred.may_match(4, Some(&bytes)));
    let mut corrupt = bytes.clone();
    corrupt[4] ^= 1;
    assert!(pred.may_match(3, Some(&corrupt)));
    let mixed = PrunePredicate {
        column_id: 2,
        kind: Kind::Int,
        op: Eq(Cell::UInt(999)),
    };
    assert!(mixed.may_match(3, Some(&bytes)));
    let nulls = format::encode_column(&Kind::Int, 1, &[Cell::Null, Cell::Null]).unwrap();
    let null_bytes = format::encode_stats(&nulls.stats).unwrap();
    assert!(
        !PrunePredicate {
            column_id: 2,
            kind: Kind::Int,
            op: IsNotNull
        }
        .may_match(2, Some(&null_bytes))
    );
    assert!(
        !PrunePredicate {
            column_id: 2,
            kind: Kind::Int,
            op: Eq(Cell::Int(1))
        }
        .may_match(2, Some(&null_bytes))
    );
    assert!(
        PrunePredicate {
            column_id: 2,
            kind: Kind::Int,
            op: IsNull
        }
        .may_match(2, Some(&null_bytes))
    );
}

#[test]
fn real_catalog_pruning_projection_and_independent_delta() {
    let dir = std::env::temp_dir().join(format!("mors-column-read-{}", std::process::id()));
    let db = Database::builder().create(&dir).unwrap();
    {
        let tx = db.begin_write().unwrap();
        tx.open_table(crate::storage::FORMAT)
            .unwrap()
            .insert("version", crate::storage::STORAGE_FORMAT_VERSION)
            .unwrap();
        tx.commit().unwrap();
    }
    let publisher = mvcc::Publisher::open(&db).unwrap();
    let mut fields: Vec<Field> = ["k", "v", "unused"]
        .iter()
        .map(|name| {
            serde_json::from_value(
                serde_json::json!({"name": name, "kind": "Int", "nullable": true}),
            )
            .unwrap()
        })
        .collect();
    for (name, kind) in [
        ("bytes", Kind::Binary),
        ("wide", Kind::Decimal(65, 2)),
        ("json", Kind::Json),
        ("vec", Kind::Vector64(2)),
    ] {
        fields.push(
            serde_json::from_value(
                serde_json::json!({"name": name, "kind": kind, "nullable": true}),
            )
            .unwrap(),
        );
    }
    let schema: Schema =
        serde_json::from_value(serde_json::json!({"fields": fields, "primary": null})).unwrap();
    let cs = catalog::SchemaVersion::new(1, schema.fields.clone(), vec![]).unwrap();
    let stats = std::cell::RefCell::new(std::collections::BTreeMap::new());
    let make_block = |tx: &crate::kv::WriteTransaction,
                      id,
                      rows: Vec<Vec<Cell>>|
     -> std::io::Result<catalog::BlockMeta> {
        let mut refs = Vec::new();
        for (col, values) in rows.iter().enumerate() {
            let kind = match col {
                0 | 1 => Kind::Uint64,
                2..=4 => Kind::Int,
                5 => Kind::Binary,
                6 => Kind::Decimal(65, 2),
                7 => Kind::Json,
                8 => Kind::Vector64(2),
                _ => unreachable!(),
            };
            let encoded = format::encode_column(&kind, 1, values).unwrap();
            stats.borrow_mut().insert(
                (id, col as u32),
                format::encode_stats(&encoded.stats).unwrap(),
            );
            let payload = encoded.bytes;
            tx.column_put(format::column_key(1, 2, id, col as u32), &payload)?;
            refs.push(catalog::ColumnRef {
                column_id: col as u32,
                bytes: payload.len() as u64,
                checksum: crc32fast::hash(&payload),
            });
        }
        Ok(catalog::BlockMeta {
            block_id: id,
            schema_version: 1,
            rows: 2,
            encoded_bytes: refs.iter().map(|v| v.bytes).sum(),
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
        })
    };
    assert!(matches!(
        publisher.publish(1, None, None, |tx, seq| {
            catalog::create(tx, 1, 2, &cs)?;
            let block = make_block(
                tx,
                10,
                vec![
                    vec![Cell::UInt(5), Cell::UInt(6)],
                    vec![Cell::UInt(seq), Cell::UInt(seq)],
                    vec![Cell::Int(1), Cell::Int(2)],
                    vec![Cell::Int(11), Cell::Int(22)],
                    vec![Cell::Int(111), Cell::Int(222)],
                    vec![Cell::Binary(vec![0, 255]), Cell::Null],
                    vec![
                        Cell::Decimal("1234567890123456789012345678901234567890.10".into()),
                        Cell::Null,
                    ],
                    vec![Cell::Json("{\"v\":1}".into()), Cell::Null],
                    vec![Cell::Vector64(vec![1.0, 2.0]), Cell::Null],
                ],
            )?;
            catalog::publish(tx, 1, 2, 0, &cs, &[block])
        }),
        mvcc::CommitOutcome::Committed(1)
    ));
    let old = publisher.read_view().unwrap();
    assert!(matches!(
        publisher.publish(2, None, None, |_, _| Ok(())),
        mvcc::CommitOutcome::Committed(2)
    ));
    let view = publisher.read_view().unwrap();
    let inputs = ScanInputs {
        coverage: [(
            10,
            vec![
                Coverage {
                    offset: 0,
                    row_id: 5,
                    begin_seq: 2,
                },
                Coverage {
                    offset: 1,
                    row_id: 6,
                    begin_seq: 2,
                },
            ],
        )]
        .into_iter()
        .collect(),
        deltas: vec![
            DeltaRow {
                row_id: 5,
                begin_seq: 2,
                row: Some(vec![
                    Cell::Int(9),
                    Cell::Int(99),
                    Cell::Int(999),
                    Cell::Binary(vec![7]),
                    Cell::Decimal("1.00".into()),
                    Cell::Json("{}".into()),
                    Cell::Vector64(vec![3.0, 4.0]),
                ]),
            },
            DeltaRow {
                row_id: 6,
                begin_seq: 2,
                row: None,
            },
        ],
    };
    let cancel = AtomicBool::new(false);
    let mut output = Vec::new();
    let trace = scan(
        &old,
        1,
        2,
        ScanRequest {
            schema: &schema,
            projection: &[false, true, false, false, false, false, false],
            predicate_columns: &[true, false, false, false, false, false, false],
            inputs: &inputs,
            budget: 1_000_000,
            cancel: &cancel,
        },
        |_| Ok(true),
        |r| Ok(matches!(r[0], Cell::Int(n) if n >= 2)),
        |b| {
            for i in 0..b.rows() {
                output.push(b.row(i).value(1)?.into_cell());
            }
            Ok(true)
        },
    )
    .unwrap();
    assert_eq!(output, vec![Cell::Int(22)]);
    assert_eq!(trace.blocks, vec![10]);
    assert_eq!(trace.columns, vec![(10, 0), (10, 1), (10, 2), (10, 3)]);
    output.clear();
    scan(
        &view,
        1,
        2,
        ScanRequest {
            schema: &schema,
            projection: &[false, true, false, false, false, false, false],
            predicate_columns: &[false, false, false, false, false, false, false],
            inputs: &inputs,
            budget: 1_000_000,
            cancel: &cancel,
        },
        |_| Ok(true),
        |_| Ok(true),
        |batch| {
            for i in 0..batch.rows() {
                output.push(batch.row(i).value(1)?.into_cell());
            }
            Ok(true)
        },
    )
    .unwrap();
    assert_eq!(output, vec![Cell::Int(99)]); // update survives; deleted base is suppressed
    output.clear();
    let prune = PrunePredicate {
        column_id: 2,
        kind: Kind::Int,
        op: PruneOp::Eq(Cell::Int(9)),
    };
    let trace = scan(
        &view,
        1,
        2,
        ScanRequest {
            schema: &schema,
            projection: &[false, true, false, false, false, false, false],
            predicate_columns: &[true, false, false, false, false, false, false],
            inputs: &inputs,
            budget: 1_000_000,
            cancel: &cancel,
        },
        |block| {
            Ok(prune.may_match(
                block.rows,
                stats
                    .borrow()
                    .get(&(block.block_id, prune.column_id))
                    .map(Vec::as_slice),
            ))
        },
        |r| Ok(matches!(r[0], Cell::Int(9))),
        |b| {
            output.push(b.row(0).value(1)?.into_cell());
            Ok(true)
        },
    )
    .unwrap();
    assert!(trace.blocks.is_empty());
    assert!(trace.columns.is_empty());
    assert_eq!(output, vec![Cell::Int(99)]);
    // Backpressure stops after the first full batch, even with more deltas.
    let many = ScanInputs {
        deltas: (0..(crate::batch::BATCH_ROWS + 1))
            .map(|i| DeltaRow {
                row_id: i as u64 + 100,
                begin_seq: 1,
                row: Some(vec![
                    Cell::Int(i as i64),
                    Cell::Int(i as i64),
                    Cell::Null,
                    Cell::Null,
                    Cell::Null,
                    Cell::Null,
                    Cell::Null,
                ]),
            })
            .collect(),
        ..Default::default()
    };
    let mut batches = Vec::new();
    let trace = scan(
        &view,
        1,
        2,
        ScanRequest {
            schema: &schema,
            projection: &[false, true, false, false, false, false, false],
            predicate_columns: &[false, false, false, false, false, false, false],
            inputs: &many,
            budget: 1_000_000,
            cancel: &cancel,
        },
        |_| Ok(false),
        |_| Ok(true),
        |batch| {
            batches.push(batch.rows());
            Ok(false)
        },
    )
    .unwrap();
    assert_eq!(batches, vec![crate::batch::BATCH_ROWS]);
    assert!(trace.blocks.is_empty() && trace.columns.is_empty());
    output.clear();
    let mut wide_rows = Vec::new();
    let trace = scan(
        &old,
        1,
        2,
        ScanRequest {
            schema: &schema,
            projection: &[false, false, false, true, true, true, true],
            predicate_columns: &[true, false, false, false, false, false, false],
            inputs: &ScanInputs::default(),
            budget: 1_000_000,
            cancel: &cancel,
        },
        |_| Ok(true),
        |row| Ok(matches!(row[0], Cell::Int(1 | 2))),
        |batch| {
            for i in 0..batch.rows() {
                wide_rows.push(
                    (3..7)
                        .map(|c| batch.row(i).value(c).unwrap().into_cell())
                        .collect::<Vec<_>>(),
                );
            }
            Ok(true)
        },
    )
    .unwrap();
    assert_eq!(
        wide_rows,
        vec![
            vec![
                Cell::Binary(vec![0, 255]),
                Cell::Decimal("1234567890123456789012345678901234567890.10".into()),
                Cell::Json("{\"v\":1}".into()),
                Cell::Vector64(vec![1.0, 2.0])
            ],
            vec![Cell::Null, Cell::Null, Cell::Null, Cell::Null]
        ]
    );
    assert_eq!(
        trace.columns,
        vec![
            (10, 0),
            (10, 1),
            (10, 2),
            (10, 5),
            (10, 6),
            (10, 7),
            (10, 8)
        ]
    );
    // Even a wide projection must not be read when the predicate rejects
    // every visible base row. Disable block pruning to exercise the scan.
    let trace = scan(
        &old,
        1,
        2,
        ScanRequest {
            schema: &schema,
            projection: &[false, false, false, true, true, true, true],
            predicate_columns: &[true, false, false, false, false, false, false],
            inputs: &ScanInputs::default(),
            budget: 1_000_000,
            cancel: &cancel,
        },
        |_| Ok(true),
        |_| Ok(false),
        |_| panic!("empty selection must not emit a batch"),
    )
    .unwrap();
    assert_eq!(trace.blocks, vec![10]);
    assert_eq!(trace.columns, vec![(10, 0), (10, 1), (10, 2)]);
    scan(
        &old,
        1,
        2,
        ScanRequest {
            schema: &schema,
            projection: &[false, true, false, false, false, false, false],
            predicate_columns: &[true, false, false, false, false, false, false],
            inputs: &inputs,
            budget: 1_000_000,
            cancel: &cancel,
        },
        |_| Ok(true),
        |_| Ok(true),
        |b| {
            for i in 0..b.rows() {
                output.push(b.row(i).value(1)?.into_cell());
            }
            Ok(true)
        },
    )
    .unwrap();
    assert_eq!(output, vec![Cell::Int(11), Cell::Int(22)]);
    assert!(
        scan(
            &view,
            1,
            2,
            ScanRequest {
                schema: &schema,
                projection: &[true, true, true, true, true, true, true],
                predicate_columns: &[false, false, false, false, false, false, false],
                inputs: &inputs,
                budget: 1,
                cancel: &cancel
            },
            |_| Ok(true),
            |_| Ok(true),
            |_| Ok(true),
        )
        .is_err()
    );
    assert_eq!(
        scan(
            &old,
            1,
            2,
            ScanRequest {
                schema: &schema,
                projection: &[false, true, false, false, false, false, false],
                predicate_columns: &[false, false, false, false, false, false, false],
                inputs: &ScanInputs::default(),
                budget: 1_000_000,
                cancel: &cancel
            },
            |_| Ok(true),
            |_| Ok(true),
            |_| {
                cancel.store(true, Ordering::Release);
                Ok(true)
            },
        )
        .unwrap_err()
        .code,
        1317
    );
    cancel.store(true, Ordering::Release);
    assert_eq!(
        scan(
            &view,
            1,
            2,
            ScanRequest {
                schema: &schema,
                projection: &[true, true, true, true, true, true, true],
                predicate_columns: &[false, false, false, false, false, false, false],
                inputs: &inputs,
                budget: 1_000_000,
                cancel: &cancel
            },
            |_| Ok(true),
            |_| Ok(true),
            |_| Ok(true),
        )
        .unwrap_err()
        .code,
        1317
    );
    drop(view);
    drop(old);
    drop(db);
    std::fs::remove_dir_all(dir).unwrap();
}
