use super::*;
use crate::batch::{ChunkVector, SelectionVector, SlotId, TypedScalar, lease::Budget};
use crate::types::Cell;
#[test]
fn w4_r5_chunk_slots_have_their_own_lifetime_and_budget() {
    let budget = Budget::new(10_000);
    let c = chunk(&[vec![Cell::Int(42)]], vec![Kind::Int], &budget);
    let ChunkVector::Flat(flat) = &c.columns()[0] else {
        panic!()
    };
    let retained = flat.clone();
    let slice = flat.slice(0, 1).unwrap();
    let mut derived = DataChunk::new(
        vec![ChunkVector::Dict {
            child: slice,
            indices: SelectionVector::from_indices(&budget, &[0]).unwrap(),
        }],
        1,
        budget.clone(),
    )
    .unwrap();
    derived
        .select(SelectionVector::Range { start: 0, len: 1 })
        .unwrap();
    let before_derived = budget.used();
    drop(derived);
    assert!(budget.used() < before_derived);
    let used = budget.used();
    drop(c);
    assert!(
        budget.used() < used,
        "column slots must be refunded when their chunk is dropped"
    );
    assert!(
        budget.used() > 0,
        "retained flat column must keep its own buffer charged"
    );
    assert_eq!(retained.value(0).unwrap().into_cell(), Cell::Int(42));
    drop(retained);
    assert_eq!(budget.used(), 0);
    let tight = Budget::new(0);
    let scalar = TypedScalar::new(Kind::Int, Cell::Int(1)).unwrap();
    assert!(DataChunk::new(vec![ChunkVector::Const(scalar)], 1, tight.clone()).is_err());
    assert_eq!(tight.used(), 0);
}

#[test]
fn w4_p1b3_shared_lease_keeps_parent_charge_until_last_owner() {
    let parent = Budget::new(10_000);
    let budget = Budget::with_parent(10_000, &parent);
    let chunk = chunk(&[vec![Cell::Int(42)]], vec![Kind::Int], &budget);
    let ChunkVector::Flat(flat) = &chunk.columns()[0] else {
        panic!()
    };
    let lease = flat.clone();
    assert_eq!(parent.used(), budget.used());
    drop(chunk);
    assert!(parent.used() > 0);
    assert_eq!(parent.used(), budget.used());
    assert_eq!(lease.value(0).unwrap().into_cell(), Cell::Int(42));
    drop(lease);
    assert_eq!((parent.used(), budget.used()), (0, 0));
}

#[test]
fn w4_p1a_bitmap_slice_and_composition() {
    let budget = Budget::new(100_000);
    let rows: Vec<_> = (0..130)
        .map(|i| {
            vec![if [0, 63, 64, 127].contains(&i) {
                Cell::Null
            } else {
                Cell::Int(i)
            }]
        })
        .collect();
    let mut c = chunk(&rows, vec![Kind::Int], &budget);
    let ChunkVector::Flat(flat) = &c.columns()[0] else {
        panic!()
    };
    let slice = flat.slice(62, 67).unwrap();
    for i in 0..67 {
        assert_eq!(slice.value(i).unwrap().into_cell(), rows[i + 62][0]);
    }
    assert!(flat.slice(129, 2).is_err());
    assert!(flat.slice(usize::MAX, 1).is_err());
    assert!(c.value(SlotId(1), 0).is_err());
    c.select(SelectionVector::from_indices(&budget, &[128, 64, 63, 64, 1]).unwrap())
        .unwrap();
    c.select(SelectionVector::from_indices(&budget, &[3, 0, 2]).unwrap())
        .unwrap();
    for (i, row) in [64, 128, 63].iter().enumerate() {
        assert_eq!(c.value(SlotId(0), i).unwrap().into_cell(), rows[*row][0]);
    }
    assert!(
        c.select(SelectionVector::from_indices(&budget, &[3]).unwrap())
            .is_err()
    );
    assert!(
        c.select(SelectionVector::Range {
            start: u32::MAX,
            len: 2
        })
        .is_err()
    );
    assert_eq!(c.selected().len(), 3);
    assert_eq!(Flow::Continue, Flow::Continue);
    assert_ne!(Flow::Continue, Flow::Stop);
}
#[test]
fn w4_p1a_dictionary_and_null() {
    let budget = Budget::new(100_000);
    let rows = vec![vec![Cell::Int(1)], vec![Cell::Null], vec![Cell::Int(3)]];
    let mut c = chunk(&rows, vec![Kind::Int], &budget);
    let ChunkVector::Flat(flat) = &c.columns()[0] else {
        panic!()
    };
    let child = flat.clone();
    assert!(
        DataChunk::new(
            vec![ChunkVector::Dict {
                child: child.clone(),
                indices: SelectionVector::from_indices(&budget, &[0, 1]).unwrap(),
            }],
            3,
            budget.clone()
        )
        .is_err()
    );
    assert!(
        DataChunk::new(
            vec![ChunkVector::Dict {
                child: child.clone(),
                indices: SelectionVector::from_indices(&budget, &[0, 1, 3]).unwrap(),
            }],
            3,
            budget.clone()
        )
        .is_err()
    );
    assert!(TypedScalar::new(Kind::Int, Cell::Text("wrong".into())).is_err());
    let scalar = TypedScalar::new(Kind::Int, Cell::Null).unwrap();
    assert_eq!(scalar.kind(), &Kind::Int);
    c = DataChunk::new(
        vec![
            ChunkVector::Dict {
                child,
                indices: SelectionVector::from_indices(&budget, &[2, 1, 2]).unwrap(),
            },
            ChunkVector::Const(scalar),
        ],
        3,
        budget.clone(),
    )
    .unwrap();
    c.select(SelectionVector::from_indices(&budget, &[1, 2, 0, 1]).unwrap())
        .unwrap();
    for (i, expected) in [Cell::Null, Cell::Int(3), Cell::Int(3), Cell::Null]
        .iter()
        .enumerate()
    {
        assert_eq!(&c.value(SlotId(0), i).unwrap().into_cell(), expected);
        assert_eq!(c.value(SlotId(1), i).unwrap().into_cell(), Cell::Null);
    }
}
#[test]
fn w4_p1a_dictionary_indices_budget() {
    let budget = Budget::new(10_000);
    let original = chunk(
        &[vec![Cell::Int(1)], vec![Cell::Int(2)], vec![Cell::Int(3)]],
        vec![Kind::Int],
        &budget,
    );
    let ChunkVector::Flat(flat) = &original.columns()[0] else {
        panic!()
    };
    let child = flat.clone();
    drop(original);
    let base = budget.used();
    let full = budget.reserve(10_000 - base).unwrap();
    assert!(SelectionVector::from_indices(&budget, &[2, 1, 2]).is_err());
    assert_eq!(budget.used(), 10_000);
    drop(full);
    let other = Budget::new(100);
    assert!(
        DataChunk::new(
            vec![ChunkVector::Dict {
                child: child.clone(),
                indices: SelectionVector::from_indices(&other, &[2, 1, 2]).unwrap(),
            }],
            3,
            budget.clone()
        )
        .is_err()
    );
    assert_eq!(other.used(), 0);
    let indices = SelectionVector::from_indices(&budget, &[2, 1, 2]).unwrap();
    assert_eq!(budget.used(), base + 12);
    let dictionary = DataChunk::new(
        vec![ChunkVector::Dict { child, indices }],
        3,
        budget.clone(),
    )
    .unwrap();
    assert!(budget.used() > base + 12);
    drop(dictionary);
    assert_eq!(budget.used(), 0);
}
#[test]
fn w4_p1a_empty_and_exact_values() {
    let budget = Budget::new(100_000);
    let mut empty = chunk(&[], vec![Kind::Int], &budget);
    assert_eq!(empty.physical_len(), 0);
    assert_eq!(empty.selected().len(), 0);
    empty
        .select(SelectionVector::Range { start: 0, len: 0 })
        .unwrap();
    assert!(empty.value(SlotId(0), 0).is_err());
    let rows: Vec<_> = [
        ("99999999999999999999999999999999999999", "0000-01-01"),
        ("-99999999999999999999999999999999999999", "-0001-12-31"),
        ("0.99999999999999999999999999999999999999", "2000-02-29"),
        ("-0.99999999999999999999999999999999999999", "9999-12-31"),
    ]
    .into_iter()
    .map(|(d, date)| vec![Cell::Decimal(d.into()), Cell::Date(date.into())])
    .collect();
    let mut c = chunk(&rows, vec![Kind::Decimal(38, 0), Kind::Date], &budget);
    c.select(SelectionVector::from_indices(&budget, &[3, 1, 0, 2]).unwrap())
        .unwrap();
    for (i, source) in [3, 1, 0, 2].iter().enumerate() {
        for (col, expected) in rows[*source].iter().enumerate() {
            assert_eq!(
                &c.value(SlotId(col as u16), i).unwrap().into_cell(),
                expected
            );
        }
    }
}
#[test]
fn w4_p1a_budget_lifetimes_and_failures() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<crate::batch::lease::FlatLease>();
    let budget = Budget::new(10_000);
    let before = budget.used();
    let c = chunk(&[vec![Cell::Int(42)]], vec![Kind::Int], &budget);
    let used = budget.used();
    assert!(used > before);
    let ChunkVector::Flat(flat) = &c.columns()[0] else {
        panic!()
    };
    let copy = flat.clone();
    let slice = flat.slice(0, 1).unwrap();
    assert_eq!(budget.used(), used);
    assert!(budget.reserve(10_000).is_err());
    assert_eq!(budget.used(), used);
    drop(c);
    let retained = budget.used();
    assert!(retained < used);
    drop(copy);
    assert_eq!(budget.used(), retained);
    drop(slice);
    assert_eq!(budget.used(), 0);
    let tiny = Budget::new(1);
    let mut b = DataBatch::new_empty(&schema(vec![Kind::Int]), None).unwrap();
    b.push_projected_value(0, &Cell::Int(1)).unwrap();
    b.finish_projected_row();
    assert!(DataChunk::from_batch(b, tiny.reserve(1).unwrap()).is_err());
    assert_eq!(tiny.used(), 0);
}

#[test]
fn w4_p1a_selection_budget_peak_and_rollback() {
    let budget = Budget::new(10_000);
    let mut c = chunk(
        &[vec![Cell::Int(1)], vec![Cell::Int(2)]],
        vec![Kind::Int],
        &budget,
    );
    let base = budget.used();
    let full = budget.reserve(10_000 - base).unwrap();
    c.select(SelectionVector::Range { start: 1, len: 1 })
        .unwrap();
    assert_eq!(budget.used(), 10_000);
    assert!(matches!(
        c.selected(),
        SelectionVector::Range { start: 1, len: 1 }
    ));
    assert!(SelectionVector::from_indices(&budget, &[0]).is_err());
    assert!(matches!(
        c.selected(),
        SelectionVector::Range { start: 1, len: 1 }
    ));
    assert_eq!(c.value(SlotId(0), 0).unwrap().into_cell(), Cell::Int(2));
    assert_eq!(budget.used(), 10_000);
    drop(full);
    c.select(SelectionVector::from_indices(&budget, &[0, 0]).unwrap())
        .unwrap();
    assert_eq!(budget.used(), base + 8);
    let almost_full = budget.reserve(10_000 - budget.used() - 7).unwrap();
    assert!(
        c.select(SelectionVector::Range { start: 0, len: 2 })
            .is_err()
    );
    assert_eq!(budget.used(), 9_993);
    assert_eq!(
        (c.selected().get(0).unwrap(), c.selected().get(1).unwrap()),
        (1, 1)
    );
    drop(almost_full);
    c.select(SelectionVector::from_indices(&budget, &[1]).unwrap())
        .unwrap();
    assert_eq!(budget.used(), base + 4);
    drop(c);
    assert_eq!(budget.used(), 0);
}

#[test]
fn w4_p1a_budget_overflow_and_concurrency() {
    use std::sync::{Arc, Barrier};
    let overflow = Budget::new(usize::MAX);
    let ticket = overflow.reserve(1).unwrap();
    assert!(overflow.reserve(usize::MAX).is_err());
    assert_eq!(overflow.used(), 1);
    drop(ticket);
    assert_eq!(overflow.used(), 0);

    let budget = Budget::new(28);
    let barrier = Arc::new(Barrier::new(9));
    let (observed, successes) = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..8)
            .map(|_| {
                let budget = budget.clone();
                let barrier = barrier.clone();
                scope.spawn(move || {
                    let ticket = budget.reserve(7).ok();
                    barrier.wait();
                    barrier.wait();
                    ticket.is_some()
                })
            })
            .collect();
        barrier.wait();
        let observed = budget.used();
        barrier.wait();
        let successes = handles
            .into_iter()
            .map(|h| h.join().unwrap())
            .filter(|ok| *ok)
            .count();
        (observed, successes)
    });
    assert_eq!(observed, 28);
    assert_eq!(successes, 4);
    assert_eq!(budget.used(), 0);
    assert_eq!(budget.peak(), 28);
}

#[test]
fn w4_p1a_rejects_unequal_batch_columns() {
    let budget = Budget::new(10_000);
    let mut batch = DataBatch::new_empty(&schema(vec![Kind::Int, Kind::Int]), None).unwrap();
    batch.push_projected_value(0, &Cell::Int(1)).unwrap();
    batch.finish_projected_row();
    assert!(DataChunk::from_batch(batch, budget.reserve(0).unwrap()).is_err());
    assert_eq!(budget.used(), 0);
}

#[test]
fn w4_p1b3_scan_filter_late_sum_matches_sql() {
    use crate::engine::Engine;
    use crate::execute::aggregate::DecimalSum;
    use crate::execute::expression::{BoundExpr, BoundPredicate, ExprScratch};
    use crate::kv::ReadableDatabase;
    use crate::storage::{
        View,
        column_engine_read::{ColumnMask, ScanSpec},
        column_layout::{SealBudget, try_auto_seal_table},
        column_mvcc::CommitOutcome,
    };
    use sqlparser::ast::{BinaryOperator as Op, Expr, Ident};
    use std::sync::atomic::AtomicBool;

    let path = std::env::temp_dir().join(format!(
        "mors-b3-pipeline-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let engine = Engine::open_column_candidate(&path).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    session.execute("CREATE TABLE synthetic_sales(id INT PRIMARY KEY, shipdate DATE, discount DECIMAL(10,2), quantity INT, price DECIMAL(10,2))", &[], false).unwrap();
    session.execute("INSERT INTO synthetic_sales VALUES (1, '1994-01-01', 0.05, 2, 100.00), (2, '1994-12-31', 0.07, 23, 200.00), (3, '1995-01-01', 0.06, 2, 999.00)", &[], false).unwrap();
    let db = engine.test_db();
    let snapshot = db.begin_read().unwrap();
    let view = View::Read(&snapshot, 0, None);
    let access = view.column_access();
    let schema = view.schema("default.synthetic_sales").unwrap();
    drop(access);
    drop(snapshot);
    assert!(matches!(
        try_auto_seal_table(
            db,
            0,
            schema.id.unwrap(),
            &schema.primary,
            3,
            16 * 1024 * 1024,
            SealBudget {
                max_rows: 3,
                max_bytes: 16 * 1024 * 1024,
                max_blocks: 1
            }
        )
        .unwrap(),
        Some(CommitOutcome::Committed(_))
    ));
    session.execute("INSERT INTO synthetic_sales VALUES (4, '1994-06-01', 0.06, 24, 999.00), (5, '1994-06-01', 0.06, 2, NULL), (6, NULL, 0.06, 2, 999.00)", &[], false).unwrap();
    use route::{LAST_ROUTE, Mode, TEST_MODE};
    let sql = "SELECT SUM(price * discount) AS revenue FROM synthetic_sales
        WHERE shipdate >= DATE '1994-01-01' AND shipdate < DATE '1994-01-01' + INTERVAL '1' YEAR
          AND discount BETWEEN 0.05 AND 0.07 AND quantity < 24";
    TEST_MODE.set(Some(Mode::Legacy));
    let expected = session.execute(sql, &[], false).unwrap();
    assert_eq!(LAST_ROUTE.get(), Some(Mode::Legacy));
    TEST_MODE.set(Some(Mode::Vector));
    LAST_ROUTE.set(None);
    let prepared = session.execute(sql, &[], true).unwrap();
    assert_eq!(LAST_ROUTE.get(), None);
    assert!(prepared.rows.is_empty());
    let actual = session.execute(sql, &[], false).unwrap();
    assert_eq!(LAST_ROUTE.get(), Some(Mode::Vector));
    assert_eq!(actual.rows, expected.rows);
    assert_eq!(actual.rows, vec![vec![Cell::Decimal("19.0000".into())]]);
    assert_eq!(
        serde_json::to_value(&actual.columns).unwrap(),
        serde_json::to_value(&expected.columns).unwrap()
    );
    assert_eq!(
        serde_json::to_value(&actual.columns).unwrap(),
        serde_json::to_value(&prepared.columns).unwrap()
    );
    let empty = session
        .execute(&format!("{sql} AND quantity > 99"), &[], false)
        .unwrap();
    assert_eq!(empty.rows, vec![vec![Cell::Null]]);
    let null_only = session
        .execute(&format!("{sql} AND price IS NULL"), &[], false)
        .unwrap();
    assert_eq!(null_only.rows, vec![vec![Cell::Null]]);
    TEST_MODE.set(None);
    let snapshot = db.begin_read().unwrap();
    let view = View::Read(&snapshot, 0, None);
    let budget = Budget::new(64 * 1024 * 1024);
    let cancel = AtomicBool::new(false);
    let slot = |index, kind| BoundExpr::Slot {
        slot: SlotId(index),
        kind,
    };
    let constant = |kind, value| BoundExpr::Const(TypedScalar::new(kind, value).unwrap());
    let compare = |left, op, right| BoundPredicate::Compare {
        left: Box::new(left),
        op,
        right: Box::new(right),
    };
    let and = |left, right| BoundPredicate::And(Box::new(left), Box::new(right));
    let decimal = Kind::Decimal(10, 2);
    let predicate = and(
        and(
            and(
                and(
                    compare(
                        slot(1, Kind::Date),
                        Op::GtEq,
                        constant(Kind::Date, Cell::Date("1994-01-01".into())),
                    ),
                    compare(
                        slot(1, Kind::Date),
                        Op::Lt,
                        constant(Kind::Date, Cell::Date("1995-01-01".into())),
                    ),
                ),
                compare(
                    slot(2, decimal.clone()),
                    Op::GtEq,
                    constant(decimal.clone(), Cell::Decimal("0.05".into())),
                ),
            ),
            compare(
                slot(2, decimal.clone()),
                Op::LtEq,
                constant(decimal.clone(), Cell::Decimal("0.07".into())),
            ),
        ),
        compare(
            slot(3, Kind::Int),
            Op::Lt,
            constant(Kind::Int, Cell::Int(24)),
        ),
    );
    let left_expr = Expr::Identifier(Ident::new("price"));
    let right_expr = Expr::Identifier(Ident::new("discount"));
    let plan =
        crate::decimal::arithmetic_plan(&Op::Multiply, &left_expr, &decimal, &right_expr, &decimal)
            .unwrap()
            .unwrap();
    let result_kind = plan.result().clone();
    let projection = BoundExpr::Multiply {
        left: Box::new(slot(4, decimal.clone())),
        right: Box::new(slot(2, decimal.clone())),
        left_expr: Box::new(left_expr),
        right_expr: Box::new(right_expr),
        left_kind: decimal.clone(),
        right_kind: decimal,
        plan,
    };
    let mut sum = DecimalSum::new(result_kind.clone(), &budget).unwrap();
    let mut scratch = ExprScratch::new(&budget);
    let mut morsels = 0;
    let mut saw_cold = false;
    let mut saw_hot = false;
    view.with_scan(
        "default.synthetic_sales",
        &ScanSpec::default(),
        &budget,
        &cancel,
        |source| {
            source.for_each_morsel(&cancel, |morsel| {
                morsels += 1;
                saw_hot |= morsel.is_hot();
                saw_cold |= !morsel.is_hot();
                let mut early = source.decode(
                    morsel,
                    &ColumnMask::new(vec![false, true, true, true, false])?,
                    None,
                    &cancel,
                )?;
                let selected =
                    predicate.select(early.chunk(), &mut scratch, &AtomicBool::new(false))?;
                early.chunk_mut().select(selected)?;
                let late = source.decode(
                    morsel,
                    &ColumnMask::new(vec![false, false, true, false, true])?,
                    Some(early.morsel_selection()),
                    &cancel,
                )?;
                for i in 0..late.chunk().selected().len() {
                    let physical = late.chunk().selected().get(i)? as usize;
                    let value = projection.row(late.chunk(), physical)?;
                    let vector = ChunkVector::Const(TypedScalar::new(result_kind.clone(), value)?);
                    sum.push(&vector, &SelectionVector::Range { start: 0, len: 1 })?;
                }
                Ok(true)
            })
        },
    )
    .unwrap();
    assert!(morsels > 0);
    assert!(saw_hot && saw_cold);
    let result = sum.finish().unwrap();
    assert_eq!(expected.rows, vec![vec![result.value().clone()]]);
    assert_eq!(expected.columns[0].name, "revenue");
    assert_eq!(expected.columns[0].kind, "decimal");
    assert_eq!(
        expected.columns[0].length,
        match result.kind() {
            Kind::Decimal(p, _) => Some(*p),
            _ => None,
        }
    );
    assert_eq!(
        expected.columns[0].scale,
        match result.kind() {
            Kind::Decimal(_, s) => Some(*s),
            _ => None,
        }
    );
}

#[test]
fn dual_scan_orders_overlapping_cold_blocks() {
    use crate::kv::ReadableDatabase;
    use crate::storage::{
        View,
        column_layout::{SealBudget, try_auto_seal_table},
    };
    use std::sync::atomic::Ordering;
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::Duration;

    use route::{Mode, TEST_MODE, dual_scan::TEST_WINDOW};

    if std::env::var_os("MORS_DUAL_SCAN_TEST_CHILD").is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "execute::tests::dual_scan_orders_overlapping_cold_blocks",
                "--nocapture",
            ])
            .env("MORS_DUAL_SCAN_TEST_CHILD", "1")
            .env("MORS_PARALLEL_WORKERS", "2")
            .env_remove("MORS_EXEC_ROUTE_TRACE")
            .env_remove("MORS_SCAN_DIAGNOSTIC")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    let path = std::env::temp_dir().join(format!("mors-dual-scan-{}", std::process::id()));
    let engine = crate::engine::Engine::open_column_candidate(&path).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    let sql = "SELECT SUM(price * discount) FROM sales WHERE qty < 24 AND discount > 0.04";
    session.execute("CREATE TABLE sales (id INT PRIMARY KEY, qty INT, price DECIMAL(10,2), discount DECIMAL(10,2))", &[], false).unwrap();
    let db = engine.test_db();
    let snapshot = db.begin_read().unwrap();
    let view = View::Read(&snapshot, 0, None);
    let access = view.column_access();
    let schema = view.schema("default.sales").unwrap();
    drop(access);
    drop(snapshot);
    for id in 1..=2 {
        session
            .execute(
                &format!("INSERT INTO sales VALUES ({id}, 3, 100.00, 0.05)"),
                &[],
                false,
            )
            .unwrap();
        assert!(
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
                    max_blocks: 128
                },
            )
            .unwrap()
            .is_some()
        );
    }
    session
        .execute("INSERT INTO sales VALUES (3, 4, 50.00, 0.05)", &[], false)
        .unwrap();
    TEST_MODE.set(Some(Mode::Vector));
    let reference = session.execute(sql, &[], false).unwrap();
    let parent = Budget::new(128 * 1024 * 1024);
    route::TEST_PARENT_BUDGET.with(|hook| *hook.borrow_mut() = Some(parent.clone()));

    for (front_error, peer_error, cancel) in [
        (false, false, false),
        (true, true, false),
        (false, true, false),
        (false, false, true),
    ] {
        let reached = Arc::new((Mutex::new(Vec::new()), Condvar::new()));
        let cancel_flag = session.cancel.clone();
        let observed = reached.clone();
        TEST_WINDOW.with(|hook| {
            *hook.borrow_mut() = Some(Arc::new(move |block, peer| {
                let (slots, ready) = &*observed;
                let mut slots = slots.lock().unwrap();
                slots.push((block, peer, std::thread::current().id()));
                ready.notify_all();
                let (slots, timeout) = ready
                    .wait_timeout_while(slots, Duration::from_secs(10), |slots| slots.len() < 2)
                    .unwrap();
                assert!(
                    !timeout.timed_out(),
                    "a second cold scanner did not reach the projected window"
                );
                assert_eq!(slots.len(), 2);
                if cancel {
                    cancel_flag.store(true, Ordering::Release);
                }
                if peer && peer_error {
                    return Err(crate::types::Error::new(
                        1205,
                        "HY000",
                        "later cold block read",
                    ));
                }
                if !peer && front_error {
                    return Err(crate::types::Error::new(
                        1690,
                        "22003",
                        "earlier cold window",
                    ));
                }
                Ok(())
            }));
        });
        let reply = session.execute(sql, &[], false);
        TEST_WINDOW.with(|hook| *hook.borrow_mut() = None);
        assert_eq!(parent.used(), 0);
        assert_eq!(
            route::TEST_QUERY_BUDGET.with(|slot| slot.borrow().as_ref().unwrap().used()),
            0
        );
        let observed = reached.0.lock().unwrap();
        assert_eq!(observed.len(), 2);
        assert_ne!(observed[0].0, observed[1].0);
        assert_ne!(observed[0].1, observed[1].1);
        assert_ne!(observed[0].2, observed[1].2);
        if front_error || peer_error || cancel {
            let code = if front_error {
                1690
            } else if peer_error {
                1205
            } else {
                1317
            };
            assert_eq!(reply.unwrap_err().code, code);
        } else {
            assert_eq!(reply.unwrap().rows, reference.rows);
        }
        session.cancel.store(false, Ordering::Release);
        assert_eq!(
            session.execute(sql, &[], false).unwrap().rows,
            reference.rows
        );
    }
    route::TEST_PARENT_BUDGET.with(|hook| *hook.borrow_mut() = None);
    route::TEST_QUERY_BUDGET.with(|hook| *hook.borrow_mut() = None);
    TEST_MODE.set(None);
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn w4_p1f1_sql_scan_diagnostic() {
    use std::io::Read;
    use std::os::fd::FromRawFd;
    use std::os::unix::process::{CommandExt, ExitStatusExt};
    use std::process::{Command, Stdio};
    if std::env::var_os("MORS_P1F1_TEST_CHILD").is_none() {
        let executable = std::env::current_exe().unwrap();
        let mut disabled_budgets = None;
        for sink_mode in [
            "disabled",
            "pipe",
            "pipe-default",
            "normal",
            "trace",
            "blocked",
            "broken",
            "mask-fail",
        ] {
            let enabled = sink_mode != "disabled";
            let mut command = Command::new(&executable);
            command
                .args([
                    "--exact",
                    "execute::tests::w4_p1f1_sql_scan_diagnostic",
                    "--nocapture",
                ])
                .env("MORS_P1F1_TEST_CHILD", "1")
                .env("MORS_PARALLEL_WORKERS", "2")
                .env_remove("MORS_BATCH_TELEMETRY")
                .env_remove("MORS_BATCH_OPERATOR_TRACE")
                .env_remove("MORS_EXEC_ROUTE_TRACE");
            if sink_mode == "trace" {
                command
                    .env("MORS_P1F1_TEST_SINK", "trace")
                    .env("MORS_EXEC_ROUTE_TRACE", "1");
            }
            if enabled {
                command.env("MORS_SCAN_DIAGNOSTIC", "1");
            } else {
                command.env_remove("MORS_SCAN_DIAGNOSTIC");
            }
            if sink_mode == "blocked" || sink_mode == "broken" || sink_mode == "mask-fail" {
                command.env("MORS_P1F1_TEST_SINK", sink_mode);
            }
            if sink_mode == "blocked" || sink_mode == "broken" {
                command.env("MORS_EXEC_ROUTE_TRACE", "1");
            }
            command.stdout(Stdio::piped());
            #[cfg(target_os = "macos")]
            let mut stderr_path = None;
            if sink_mode == "pipe" || sink_mode == "pipe-default" {
                command.env("MORS_P1F1_TEST_SINK", sink_mode);
                let mut fds = [-1; 2];
                // SAFETY: fds is writable storage for two descriptors; only this
                // test child receives the write end, with its read end closed.
                assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
                assert_eq!(unsafe { libc::close(fds[0]) }, 0);
                let pipe = unsafe { std::fs::File::from_raw_fd(fds[1]) };
                command.stderr(Stdio::from(pipe));
                // SAFETY: pre_exec runs in the isolated child before exec and
                // calls only the async-signal-safe POSIX signal function.
                unsafe {
                    command.pre_exec(|| {
                        if libc::signal(libc::SIGPIPE, libc::SIG_DFL) == libc::SIG_ERR {
                            return Err(std::io::Error::last_os_error());
                        }
                        Ok(())
                    });
                }
            } else {
                #[cfg(target_os = "macos")]
                {
                    let path = std::env::temp_dir().join(format!(
                        "mors-p1f1-stderr-{}-{}-{}",
                        std::process::id(),
                        sink_mode,
                        std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .unwrap()
                            .as_nanos()
                    ));
                    let file = std::fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(&path)
                        .unwrap();
                    command.stderr(Stdio::from(file));
                    stderr_path = Some(path);
                }
                #[cfg(not(target_os = "macos"))]
                command.stderr(Stdio::piped());
            }
            let mut child = command.spawn().unwrap();
            let mut out = child.stdout.take().unwrap();
            let err = child.stderr.take();
            let stdout_reader = std::thread::spawn(move || {
                let mut bytes = Vec::new();
                out.read_to_end(&mut bytes).unwrap();
                bytes
            });
            let stderr_reader = std::thread::spawn(move || {
                let mut bytes = Vec::new();
                if let Some(mut err) = err {
                    err.read_to_end(&mut bytes).unwrap();
                }
                bytes
            });
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
            let exit = loop {
                if let Some(exit) = child.try_wait().unwrap() {
                    break exit;
                }
                if std::time::Instant::now() >= deadline {
                    child.kill().unwrap();
                    child.wait().unwrap();
                    panic!("SQL child timed out with sink {sink_mode}");
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            };
            let stderr = String::from_utf8(stderr_reader.join().unwrap()).unwrap();
            #[cfg(target_os = "macos")]
            let stderr = if let Some(path) = stderr_path {
                let contents = std::fs::read_to_string(&path).unwrap();
                std::fs::remove_file(path).unwrap();
                contents
            } else {
                stderr
            };
            let stdout = String::from_utf8(stdout_reader.join().unwrap()).unwrap();
            eprintln!(
                "diagnostic_sink={sink_mode} child_status={exit} child_code={:?} child_signal={:?}\n{stdout}\n{stderr}",
                exit.code(),
                exit.signal()
            );
            assert!(exit.success(), "child failed: {exit}; stderr={stderr}");
            #[cfg(not(target_os = "macos"))]
            if sink_mode == "pipe" {
                assert!(stdout.contains("p1f1_real_epipe=true sql_recovered=true"));
            }
            #[cfg(target_os = "macos")]
            if sink_mode == "pipe" || sink_mode == "pipe-default" {
                assert!(stdout.contains("p1f1_signal_unavailable=true sql_recovered=true"));
            }
            #[cfg(not(target_os = "macos"))]
            if sink_mode == "pipe-default" {
                assert!(stdout.contains("p1f1_real_epipe=true sql_recovered=true"));
            }
            let budget_results: Vec<String> = stdout
                .lines()
                .filter(|line| line.starts_with("p1f1_budget "))
                .map(|line| {
                    let peak: usize = line
                        .split_whitespace()
                        .find_map(|part| part.strip_prefix("peak="))
                        .unwrap()
                        .parse()
                        .unwrap();
                    assert!(peak > 0 && peak <= 16 * 1024 * 1024);
                    if line.contains("error=1317") {
                        line.split_whitespace()
                            .filter(|part| !part.starts_with("peak="))
                            .collect::<Vec<_>>()
                            .join(" ")
                    } else {
                        line.to_owned()
                    }
                })
                .collect();
            assert_eq!(budget_results.len(), 4);
            if enabled {
                assert_eq!(Some(&budget_results), disabled_budgets.as_ref());
            } else {
                disabled_budgets = Some(budget_results);
            }
            if sink_mode == "trace" {
                let first = stderr
                    .lines()
                    .find(|line| line.starts_with("mors_cte "))
                    .expect("missing CTE event");
                let query_id = first
                    .split_whitespace()
                    .find_map(|part| part.strip_prefix("query_id="))
                    .unwrap();
                let mut sequence = 0;
                let mut saw_trace = false;
                let mut saw_terminal = false;
                for line in stderr
                    .lines()
                    .filter(|line| line.starts_with("mors_cte ") || line.starts_with("mors_exec "))
                {
                    let Some(id) = line
                        .split_whitespace()
                        .find_map(|part| part.strip_prefix("query_id="))
                    else {
                        continue;
                    };
                    if id.trim_matches('"') != query_id {
                        continue;
                    }
                    let (body, crc) = line.rsplit_once(" crc32=").expect("missing trace checksum");
                    assert_eq!(
                        u32::from_str_radix(crc, 16).unwrap(),
                        crc32fast::hash(body.as_bytes())
                    );
                    let actual: u64 = body
                        .split_whitespace()
                        .find_map(|part| part.strip_prefix("event_seq="))
                        .unwrap()
                        .parse()
                        .unwrap();
                    sequence += 1;
                    assert_eq!(actual, sequence);
                    saw_trace |= line.starts_with("mors_exec ");
                    if line.contains("role=terminal") {
                        assert!(line.contains("evidence_status=complete dropped=0"));
                        saw_terminal = true;
                    }
                }
                assert!(
                    saw_trace && saw_terminal,
                    "missing trace or CTE terminal for {query_id}"
                );
            }
            if sink_mode == "normal" {
                let cte: Vec<_> = stderr
                    .lines()
                    .filter(|line| line.starts_with("mors_cte "))
                    .collect();
                assert!(!cte.is_empty(), "missing CTE events");
                let mut cte_sequences = std::collections::HashMap::<String, u64>::new();
                let mut cte_terminals = std::collections::HashSet::new();
                for line in &cte {
                    let (body, crc) = line.rsplit_once(" crc32=").expect("missing CTE checksum");
                    assert_eq!(
                        u32::from_str_radix(crc, 16).unwrap(),
                        crc32fast::hash(body.as_bytes())
                    );
                    let field = |key: &str| {
                        body.split_whitespace()
                            .find_map(|v| v.strip_prefix(key))
                            .unwrap()
                    };
                    let id = field("query_id=").to_owned();
                    let sequence: u64 = field("event_seq=").parse().unwrap();
                    let previous = cte_sequences.entry(id.clone()).or_default();
                    *previous += 1;
                    assert_eq!(sequence, *previous);
                    if body.contains("role=terminal") {
                        assert!(body.contains("evidence_status=complete dropped=0"));
                        assert!(cte_terminals.insert(id));
                    }
                }
                assert_eq!(cte_sequences.len(), cte_terminals.len());
                let oversized = stderr
                    .lines()
                    .find(|line| line.starts_with("mors_test query_id=overlong "))
                    .expect("missing overlong terminal");
                let (body, crc) = oversized.rsplit_once(" crc32=").unwrap();
                assert_eq!(
                    u32::from_str_radix(crc, 16).unwrap(),
                    crc32fast::hash(body.as_bytes())
                );
                assert!(body.contains("event_seq=1 evidence_status=lost dropped=1"));
                let mut sequences = std::collections::HashMap::<String, u64>::new();
                for line in stderr.lines().filter(|line| line.starts_with("mors_scan ")) {
                    let (body, checksum) = line.rsplit_once(" crc32=").expect("missing checksum");
                    assert_eq!(
                        u32::from_str_radix(checksum, 16).unwrap(),
                        crc32fast::hash(body.as_bytes())
                    );
                    let field = |key: &str| {
                        body.split_whitespace()
                            .find_map(|part| part.strip_prefix(key))
                            .unwrap()
                    };
                    let expected = sequences.entry(field("query_id=").to_owned()).or_default();
                    *expected += 1;
                    assert_eq!(field("event_seq=").parse::<u64>().unwrap(), *expected);
                }
                assert!(stderr.contains("route=legacy worker=0"));
                assert!(stderr.contains("route=legacy worker=1"));
                assert!(stderr.contains("route=legacy role=hot"));
                assert!(stderr.contains("route=vector role=coordinator"));
                assert!(stderr.contains("route=vector role=storage"));
                assert!(stderr.contains("route=vector role=sum_worker"));
                let value = |line: &str, key: &str| -> u64 {
                    line.split_whitespace()
                        .find_map(|part| part.strip_prefix(key))
                        .unwrap_or_else(|| panic!("missing {key}: {line}"))
                        .parse()
                        .unwrap()
                };
                let legacy: Vec<_> = stderr
                    .lines()
                    .filter(|line| line.contains("route=legacy worker="))
                    .collect();
                let first_id = legacy[0]
                    .split_whitespace()
                    .find(|part| part.starts_with("query_id="))
                    .unwrap();
                let legacy: Vec<_> = legacy
                    .into_iter()
                    .filter(|line| line.split_whitespace().any(|part| part == first_id))
                    .collect();
                assert_eq!(legacy.len(), 10);
                assert_eq!(
                    legacy
                        .iter()
                        .map(|line| value(line, "pruned="))
                        .sum::<u64>(),
                    1
                );
                assert_eq!(
                    legacy
                        .iter()
                        .map(|line| value(line, "visible_rows="))
                        .sum::<u64>(),
                    9
                );
                assert_eq!(
                    legacy
                        .iter()
                        .map(|line| value(line, "selected_rows="))
                        .sum::<u64>(),
                    9
                );
                assert!(
                    legacy
                        .iter()
                        .map(|line| value(line, "predicate_bytes="))
                        .sum::<u64>()
                        > 0
                );
                assert!(
                    legacy
                        .iter()
                        .map(|line| value(line, "projection_bytes="))
                        .sum::<u64>()
                        > 0
                );
                assert!(
                    legacy
                        .iter()
                        .all(|line| value(line, "scan_cpu_ns=") >= value(line, "decode_cpu_ns="))
                );
                for line in &legacy {
                    assert_eq!(
                        value(line, "predicate_bytes=")
                            + value(line, "projection_bytes=")
                            + value(line, "visibility_bytes="),
                        value(line, "object_bytes=") + value(line, "inline_bytes=")
                    );
                }
                assert!(
                    legacy
                        .iter()
                        .map(|line| value(line, "decoded_bytes="))
                        .sum::<u64>()
                        > 0
                );
                assert!(
                    legacy
                        .iter()
                        .map(|line| value(line, "object_handle_misses="))
                        .sum::<u64>()
                        > 0
                );
                assert!(
                    legacy
                        .iter()
                        .map(|line| value(line, "object_handle_hits="))
                        .sum::<u64>()
                        > 0
                );
                let hot = stderr
                    .lines()
                    .find(|line| line.contains("route=legacy role=hot"))
                    .unwrap();
                let storage = stderr
                    .lines()
                    .find(|line| line.contains("route=vector role=storage"))
                    .unwrap();
                let coordinator = stderr
                    .lines()
                    .find(|line| line.contains("route=vector role=coordinator"))
                    .unwrap();
                let field = |line: &str, key: &str| -> String {
                    line.split_whitespace()
                        .find_map(|part| part.strip_prefix(key))
                        .unwrap_or_else(|| panic!("missing {key}: {line}"))
                        .to_owned()
                };
                for route in [
                    "route=parallel_count role=entry",
                    "route=parallel_group_count role=entry",
                ] {
                    let entries: Vec<_> =
                        stderr.lines().filter(|line| line.contains(route)).collect();
                    assert_eq!(entries.len(), 4, "{route}");
                    for (index, entry) in entries.iter().enumerate() {
                        let id = field(entry, "query_id=");
                        let statement = stderr
                            .lines()
                            .find(|line| {
                                line.contains("role=statement") && field(line, "query_id=") == id
                            })
                            .unwrap();
                        assert_eq!(field(statement, "strict_cold_candidate="), "false");
                        assert_eq!(
                            field(statement, "sql_status="),
                            if index == 2 { "error" } else { "ok" }
                        );
                        if index < 2 {
                            assert!(value(statement, "routes=") >= 2);
                        }
                        assert!(stderr.lines().any(|line| line.contains("role=terminal")
                            && field(line, "query_id=") == id
                            && field(line, "evidence_status=") == "complete"
                            && field(line, "strict_cold_eligible=") == "false"));
                    }
                }
                let legacy_query = field(legacy[0], "query_id=");
                assert!(
                    legacy
                        .iter()
                        .all(|line| field(line, "query_id=") == legacy_query)
                );
                assert_eq!(field(hot, "query_id="), legacy_query);
                let attempt = stderr
                    .lines()
                    .find(|line| line.contains("route=legacy role=attempt"))
                    .unwrap();
                assert_eq!(field(attempt, "query_id="), legacy_query);
                assert_eq!(field(attempt, "scan="), field(legacy[0], "scan="));
                assert_eq!(field(attempt, "attempt="), field(legacy[0], "attempt="));
                assert_eq!(field(attempt, "status="), "ok");
                assert_eq!(field(storage, "query_id="), field(coordinator, "query_id="));
                let sum_workers: Vec<_> = stderr
                    .lines()
                    .filter(|line| {
                        line.contains("route=vector role=sum_worker")
                            && field(line, "query_id=") == field(coordinator, "query_id=")
                    })
                    .collect();
                assert_eq!(
                    sum_workers
                        .iter()
                        .map(|line| value(line, "morsels="))
                        .sum::<u64>(),
                    11
                );
                assert!(
                    sum_workers
                        .iter()
                        .all(|line| field(line, "scan=") == field(coordinator, "scan=")
                            && field(line, "worker=").starts_with("ThreadId("))
                );
                let fallback = stderr
                    .lines()
                    .find(|line| {
                        line.contains("route=legacy role=hot") && line.contains("status=fallback")
                    })
                    .expect("missing hot fallback");
                let fallback_id = field(fallback, "query_id=");
                assert_ne!(fallback_id, legacy_query);
                assert_eq!(value(fallback, "hot_rows="), 1);
                assert!(value(fallback, "hot_bytes=") > 0);
                assert!(
                    stderr
                        .lines()
                        .any(|line| line.contains("route=sequential role=cold")
                            && field(line, "query_id=") == fallback_id)
                );
                assert!(
                    stderr
                        .lines()
                        .any(|line| line.contains("route=sequential role=hot")
                            && field(line, "query_id=") == fallback_id
                            && value(line, "candidate_bytes=") > 0
                            && value(line, "delivery_bytes=") == 0)
                );
                assert!(
                    stderr
                        .lines()
                        .any(|line| line.contains("route=legacy worker=")
                            && field(line, "query_id=") == fallback_id)
                );
                let cancelled = stderr
                    .lines()
                    .find(|line| {
                        line.contains("route=legacy role=attempt")
                            && field(line, "status=") == "cancelled"
                    })
                    .expect("missing cancelled attempt");
                let cancelled_id = field(cancelled, "query_id=");
                let failed_read = stderr
                    .lines()
                    .find(|line| {
                        line.contains("route=legacy worker=")
                            && line.contains("status=error")
                            && value(line, "object_payload_read_bytes=")
                                > value(line, "object_bytes=")
                    })
                    .expect("missing object read before failure");
                let failed_read_id = field(failed_read, "query_id=");
                let inline_failed = stderr
                    .lines()
                    .find(|line| {
                        line.contains("route=legacy worker=")
                            && line.contains("status=error")
                            && value(line, "inline_payload_read_bytes=")
                                > value(line, "inline_bytes=")
                    })
                    .expect("missing inline read before checksum failure");
                let inline_failed_id = field(inline_failed, "query_id=");
                assert!(
                    stderr
                        .lines()
                        .any(|line| line.contains("route=legacy role=attempt")
                            && field(line, "query_id=") == inline_failed_id
                            && field(line, "status=") == "fallback")
                );
                assert!(
                    stderr
                        .lines()
                        .any(|line| line.contains("route=legacy role=attempt")
                            && line.contains("status=fallback")
                            && field(line, "query_id=") == failed_read_id)
                );
                assert!(
                    stderr
                        .lines()
                        .any(|line| line.contains("route=legacy worker=")
                            && field(line, "query_id=") == cancelled_id
                            && line.contains("status=error"))
                );
                assert_eq!(value(hot, "hot_rows="), 2);
                assert_eq!(value(hot, "selected_rows="), 2);
                assert_eq!(value(hot, "candidate_bytes="), value(storage, "hot_bytes="));
                assert_eq!(value(hot, "delivery_bytes="), 0);
                assert_eq!(value(hot, "hot_bytes="), value(storage, "hot_bytes="));
                assert_eq!(
                    legacy
                        .iter()
                        .map(|line| value(line, "logical_projection_bytes="))
                        .sum::<u64>()
                        + value(hot, "logical_projection_bytes="),
                    value(storage, "logical_projection_bytes=")
                );
                assert_eq!(value(storage, "cold_blocks="), 10);
                assert_eq!(value(storage, "cold_rows="), 10);
                assert_eq!(value(storage, "hot_rows="), 2);
                assert!(value(storage, "object_bytes=") > 0);
                assert!(value(storage, "inline_bytes=") > 0);
                assert_eq!(
                    value(storage, "object_bytes=") + value(storage, "inline_bytes="),
                    value(storage, "predicate_bytes=")
                        + value(storage, "projection_bytes=")
                        + value(storage, "visibility_bytes=")
                );
                assert_eq!(value(coordinator, "selected_rows="), 11);
                for (physical, consumed) in [
                    ("inline_payload_read_bytes=", "inline_bytes="),
                    ("hot_payload_read_bytes=", "hot_bytes="),
                ] {
                    assert!(
                        stderr
                            .lines()
                            .filter(|line| line.contains("route=vector role=coordinator")
                                && line.contains("status=error"))
                            .any(|line| {
                                let id = field(line, "query_id=");
                                stderr
                                    .lines()
                                    .find(|storage| {
                                        storage.contains("route=vector role=storage")
                                            && field(storage, "query_id=") == id
                                    })
                                    .is_some_and(|storage| {
                                        value(line, physical) > value(storage, consumed)
                                    })
                            }),
                        "missing physical-before-consumption failure for {physical}"
                    );
                }
                assert!(value(coordinator, "object_side_bytes=") > 0);
                assert_eq!(
                    value(coordinator, "object_payload_read_bytes="),
                    value(storage, "object_bytes=")
                );
                assert!(value(coordinator, "object_handle_hits=") > 0);
                assert!(value(coordinator, "directory_delivery_bytes=") > 0);
                assert!(
                    stderr
                        .lines()
                        .any(|line| line.contains("route=vector role=coordinator")
                            && value(line, "selected_rows=") == 0)
                );
                let empty_vector = stderr
                    .lines()
                    .find(|line| {
                        line.contains("route=vector role=coordinator")
                            && value(line, "selected_rows=") == 0
                    })
                    .unwrap();
                let empty_id = field(empty_vector, "query_id=");
                assert!(stderr.lines().any(|line| line.contains("role=statement")
                    && field(line, "query_id=") == empty_id
                    && value(line, "hot_payload_bytes=") > 0
                    && field(line, "strict_cold_candidate=") == "false"));
                let cold: Vec<_> = stderr
                    .lines()
                    .filter(|line| {
                        line.contains("role=statement")
                            && field(line, "strict_cold_candidate=") == "true"
                    })
                    .collect();
                assert_eq!(cold.len(), 2);
                for line in &cold {
                    let id = field(line, "query_id=");
                    assert!(
                        stderr
                            .lines()
                            .any(|terminal| terminal.contains("role=terminal")
                                && field(terminal, "query_id=") == id
                                && field(terminal, "evidence_status=") == "complete"
                                && field(terminal, "dropped=") == "0"
                                && field(terminal, "strict_cold_eligible=") == "true")
                    );
                }
                assert!(cold.iter().any(|line| field(line, "route_kind=") == "1"));
                assert!(cold.iter().any(|line| field(line, "route_kind=") == "2"));
                let union = stderr
                    .lines()
                    .find(|line| {
                        line.contains("role=statement")
                            && value(line, "routes=") >= 2
                            && value(line, "hot_payload_bytes=") > 0
                            && field(line, "strict_cold_candidate=") == "false"
                    })
                    .expect("missing multi-scan rejection");
                let union_id = field(union, "query_id=");
                assert!(
                    stderr
                        .lines()
                        .any(|line| line.contains("route=legacy role=attempt")
                            && field(line, "query_id=") == union_id
                            && field(line, "status=") == "ok")
                );
                assert!(
                    stderr
                        .lines()
                        .any(|line| line.contains("route=sequential role=hot")
                            && field(line, "query_id=") == union_id
                            && value(line, "candidate_bytes=") > 0
                            && value(line, "delivery_bytes=") == 0)
                );
                let cold_legacy_id = field(
                    cold.iter()
                        .find(|line| field(line, "route_kind=") == "1")
                        .unwrap(),
                    "query_id=",
                );
                let cold_vector_id = field(
                    cold.iter()
                        .find(|line| field(line, "route_kind=") == "2")
                        .unwrap(),
                    "query_id=",
                );
                let cold_workers: Vec<_> = stderr
                    .lines()
                    .filter(|line| {
                        line.contains("route=legacy worker=")
                            && field(line, "query_id=") == cold_legacy_id
                    })
                    .collect();
                let cold_storage = stderr
                    .lines()
                    .find(|line| {
                        line.contains("route=vector role=storage")
                            && field(line, "query_id=") == cold_vector_id
                    })
                    .unwrap();
                assert!(
                    cold_workers
                        .iter()
                        .any(|line| value(line, "delivered_batches=") > 0)
                );
                assert!(
                    cold_workers
                        .iter()
                        .any(|line| value(line, "delivered_batches=") == 0)
                );
                assert!(
                    cold_workers
                        .iter()
                        .all(|line| value(line, "repeated_payload_bytes=") == 0)
                );
                assert_eq!(value(cold_storage, "repeated_payload_bytes="), 0);
                assert_eq!(value(cold_storage, "encoded_cache_delivery_bytes="), 0);
                let cold_coordinator = stderr
                    .lines()
                    .find(|line| {
                        line.contains("route=vector role=coordinator")
                            && field(line, "query_id=") == cold_vector_id
                    })
                    .unwrap();
                assert!(value(cold_coordinator, "zero_selected_morsels=") > 0);
                assert!(value(cold_coordinator, "no_selected_blocks=") > 0);
                assert!(value(cold_coordinator, "projected_morsels=") > 0);
                assert_eq!(
                    field(cold_coordinator, "scan="),
                    field(cold_storage, "scan=")
                );
                assert_eq!(
                    field(cold_coordinator, "attempt="),
                    field(cold_storage, "attempt=")
                );
                assert_eq!(
                    cold_workers
                        .iter()
                        .map(|line| value(line, "object_bytes=") + value(line, "inline_bytes="))
                        .sum::<u64>(),
                    2790
                );
                assert_eq!(
                    value(cold_storage, "object_bytes=") + value(cold_storage, "inline_bytes="),
                    3013
                );
                for line in &cold_workers {
                    assert_eq!(
                        value(line, "inline_payload_read_bytes="),
                        value(line, "inline_bytes=")
                    );
                }
                assert!(
                    stderr
                        .lines()
                        .any(|line| line.contains("route=legacy role=coordinator")
                            && field(line, "query_id=") == cold_legacy_id
                            && field(line, "scan_cpu_ns=") != "NA")
                );
                assert_eq!(
                    cold_workers
                        .iter()
                        .map(|line| value(line, "logical_projection_bytes="))
                        .sum::<u64>(),
                    value(cold_storage, "logical_projection_bytes=")
                );
                assert_eq!(value(cold_storage, "hot_bytes="), 0);
                assert_eq!(
                    value(cold_storage, "predicate_bytes=")
                        + value(cold_storage, "projection_bytes=")
                        + value(cold_storage, "visibility_bytes="),
                    value(cold_storage, "inline_bytes=") + value(cold_storage, "object_bytes=")
                );
                assert!(
                    stderr
                        .lines()
                        .any(|line| line.contains("route=vector role=coordinator")
                            && field(line, "query_id=") == cold_vector_id
                            && field(line, "scan_cpu_ns=") != "NA")
                );
                let sequential_hot = stderr
                    .lines()
                    .find(|line| {
                        line.contains("route=sequential role=hot")
                            && field(line, "query_id=") == fallback_id
                    })
                    .expect("missing sequential hot scan after fallback");
                let fallback_bytes = value(fallback, "hot_bytes=")
                    + value(sequential_hot, "candidate_bytes=")
                    + value(sequential_hot, "delivery_bytes=");
                assert!(stderr.lines().any(|line| line.contains("role=statement")
                    && field(line, "query_id=") == fallback_id
                    && field(line, "strict_cold_candidate=") == "false"
                    && value(line, "hot_payload_bytes=") == fallback_bytes
                    && value(line, "hot_delivered_rows=") == 3));
                assert!(value(storage, "decoded_cache_requests=") > 0);
                assert_eq!(value(storage, "decoded_cache_value_bytes="), 72);
                assert_eq!(
                    value(storage, "compressed_bytes="),
                    value(storage, "predicate_bytes=")
                        + value(storage, "projection_bytes=")
                        + value(storage, "visibility_bytes=")
                        + value(storage, "hot_bytes=")
                );
                assert!(value(storage, "decoded_bytes=") > 0);
                assert_eq!(field(coordinator, "scan_cpu_ns="), "NA");
            } else if !enabled
                || sink_mode == "blocked"
                || sink_mode == "broken"
                || sink_mode == "pipe"
                || sink_mode == "pipe-default"
                || sink_mode == "mask-fail"
            {
                assert!(!stderr.contains("mors_scan "));
            }
        }
        return;
    }
    use crate::engine::Engine;
    use crate::kv::ReadableDatabase;
    use crate::storage::{
        TEST_HOT_FAIL_ONCE, View,
        column_engine_read::{
            PARALLEL_AGGREGATE_PRODUCTIVE_THREADS, PARALLEL_COUNT_BUDGET, PARALLEL_COUNT_CANCEL,
            PARALLEL_COUNT_COMPLETE, PARALLEL_COUNT_STARTED, PARALLEL_COUNT_TEST_ENABLED,
            PARALLEL_OUTCOME,
        },
        column_layout::{SealBudget, try_auto_seal_table},
        column_mvcc::CommitOutcome,
    };
    use route::{LAST_ROUTE, Mode, TEST_MODE};
    let sink_mode = std::env::var("MORS_P1F1_TEST_SINK").unwrap_or_default();
    if sink_mode == "pipe" || sink_mode == "pipe-default" {
        // SAFETY: this changes only the isolated test subprocess, before the
        // diagnostic writer starts; Rust startup otherwise ignores SIGPIPE.
        #[cfg(target_os = "macos")]
        let disposition = if sink_mode == "pipe" {
            libc::SIG_IGN
        } else {
            libc::SIG_DFL
        };
        #[cfg(not(target_os = "macos"))]
        let disposition = libc::SIG_DFL;
        assert_ne!(
            unsafe { libc::signal(libc::SIGPIPE, disposition) },
            libc::SIG_ERR
        );
    }
    macro_rules! budget_log {
        ($($arg:tt)*) => {
            println!($($arg)*);
        };
    }
    assert!(std::thread::available_parallelism().unwrap().get() >= 2);
    let path = std::env::temp_dir().join(format!("mors-p1f1-{}", std::process::id()));
    let engine = Engine::open_column_candidate(&path).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    session.execute("CREATE TABLE p1f1(id INT PRIMARY KEY, day_col DATE, qty INT, price DECIMAL(10,2), discount DECIMAL(10,2))", &[], false).unwrap();
    session.execute("CREATE TABLE p1f1_hot(id INT PRIMARY KEY, price DECIMAL(10,2), discount DECIMAL(10,2))", &[], false).unwrap();
    session
        .execute("INSERT INTO p1f1_hot VALUES (1, 100.00, 0.05)", &[], false)
        .unwrap();
    let db = engine.test_db();
    let snapshot = db.begin_read().unwrap();
    let view = View::Read(&snapshot, 0, None);
    let access = view.column_access();
    let schema = view.schema("default.p1f1").unwrap();
    drop(access);
    drop(snapshot);
    for id in 0..10 {
        let date = if id == 9 { "1995-01-01" } else { "1994-01-01" };
        session
            .execute(
                &format!("INSERT INTO p1f1 VALUES ({id}, '{date}', 3, 100.00, 0.05)"),
                &[],
                false,
            )
            .unwrap();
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
                    max_blocks: 128
                }
            )
            .unwrap(),
            Some(CommitOutcome::Committed(_))
        ));
    }
    session
        .execute(
            "INSERT INTO p1f1 VALUES (10, '1994-06-01', 3, 100.00, 0.05), (11, '1994-06-02', 3, 100.00, 0.05)",
            &[],
            false,
        )
        .unwrap();
    // The synthetic fixture contains both supported encodings. Preserve each
    // block's original payload and metadata while storing the first inline.
    let snapshot = db.begin_read().unwrap();
    let catalog =
        crate::storage::column_catalog::catalog_snapshot(&snapshot, 0, schema.id.unwrap()).unwrap();
    let block = catalog.block_pages().next_page(1).unwrap().remove(0);
    let inline: Vec<_> = block
        .columns
        .iter()
        .map(|reference| {
            (
                reference.column_id,
                crate::storage::column_catalog::read_column(
                    &snapshot,
                    0,
                    schema.id.unwrap(),
                    block.block_id,
                    reference,
                    usize::MAX,
                )
                .unwrap(),
            )
        })
        .collect();
    drop(snapshot);
    let tx = db.begin_write().unwrap();
    for (column, bytes) in inline {
        tx.column_put(
            crate::storage::column_format::column_key(
                0,
                schema.id.unwrap(),
                block.block_id,
                column,
            ),
            bytes,
        )
        .unwrap();
    }
    crate::storage::column_catalog::unmark_object_block_for_test(
        &tx,
        0,
        schema.id.unwrap(),
        block.block_id,
    )
    .unwrap();
    tx.commit().unwrap();
    let sql = "SELECT SUM(price * discount) FROM p1f1 WHERE day_col >= DATE '1994-01-01' AND day_col < DATE '1995-01-01' AND qty < 24 AND discount > 0.04";
    if std::env::var_os("MORS_P1F2_SCAN_JOIN_CHILD").is_some() {
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let scan_engine = engine.clone();
        let scan_barrier = barrier.clone();
        let scan = std::thread::spawn(move || {
            TEST_MODE.set(Some(Mode::Legacy));
            PARALLEL_COUNT_TEST_ENABLED.with(|slot| slot.set(true));
            let mut session = scan_engine.session();
            scan_barrier.wait();
            assert_eq!(
                session.execute(sql, &[], false).unwrap().rows,
                vec![vec![Cell::Decimal("55.0000".into())]]
            );
        });
        let join_engine = engine.clone();
        let join = std::thread::spawn(move || {
            TEST_MODE.set(Some(Mode::Legacy));
            let mut session = join_engine.session();
            barrier.wait();
            let rows = session.execute("WITH a AS (SELECT id FROM p1f1) SELECT a.id FROM a JOIN p1f1 b ON a.id=b.id WHERE a.id=1", &[], false).unwrap().rows;
            assert_eq!(rows, vec![vec![Cell::Int(1)]]);
        });
        scan.join().unwrap();
        join.join().unwrap();
        drop(session);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
        return;
    }
    crate::storage::column_objects::clear_cache_for_test();
    PARALLEL_COUNT_TEST_ENABLED.with(|slot| slot.set(true));
    PARALLEL_AGGREGATE_PRODUCTIVE_THREADS.with(|slot| slot.set(0));
    TEST_MODE.set(Some(Mode::Legacy));
    let legacy = session.execute(sql, &[], false).unwrap();
    assert_eq!(LAST_ROUTE.get(), Some(Mode::Legacy));
    assert!(PARALLEL_AGGREGATE_PRODUCTIVE_THREADS.with(|slot| slot.get()) >= 2);
    TEST_MODE.set(Some(Mode::Vector));
    let vector = session.execute(sql, &[], false).unwrap();
    assert_eq!(LAST_ROUTE.get(), Some(Mode::Vector));
    assert_eq!(vector.rows, legacy.rows);
    assert_eq!(vector.rows, vec![vec![Cell::Decimal("55.0000".into())]]);
    crate::storage::column_layout::FAIL_HOT_BUDGET_ONCE
        .store(true, std::sync::atomic::Ordering::Release);
    let hot_error = session.execute(sql, &[], false).unwrap_err();
    assert!(
        !crate::storage::column_layout::FAIL_HOT_BUDGET_ONCE
            .load(std::sync::atomic::Ordering::Acquire),
        "hot failure not reached: {hot_error:?}"
    );
    assert_eq!(LAST_ROUTE.get(), Some(Mode::Vector));
    assert_eq!(hot_error.code, 1037);
    assert_eq!(session.execute(sql, &[], false).unwrap().rows, legacy.rows);
    if std::env::var_os("MORS_P1F1_TEST_SINK").as_deref() == Some(std::ffi::OsStr::new("blocked")) {
        TEST_MODE.set(Some(Mode::Legacy));
        let join_error_sql =
            "SELECT a.id FROM p1f1 a JOIN p1f1 b ON a.id=b.id WHERE a.missing_column=1";
        let join_error = crate::join::diagnostic::enabled().then(|| {
            assert!(!crate::scan_diagnostic::output_queue_is_full_for_test());
            let error = session.execute(join_error_sql, &[], false).unwrap_err();
            (error.code, error.state, error.message)
        });
        for _ in 0..50 {
            assert_eq!(session.execute(sql, &[], false).unwrap().rows, legacy.rows);
        }
        assert!(crate::scan_diagnostic::output_queue_is_full_for_test());
        if let Some(expected) = join_error {
            let error = session.execute(join_error_sql, &[], false).unwrap_err();
            assert_eq!((error.code, error.state, error.message), expected);
            let rows = session
                .execute(
                    "SELECT a.id FROM p1f1 a JOIN p1f1 b ON a.id=b.id WHERE a.id=1",
                    &[],
                    false,
                )
                .unwrap()
                .rows;
            assert_eq!(rows, vec![vec![Cell::Int(1)]]);
            let _join = crate::join::diagnostic::Statement::start("full-join-test");
            let before = crate::join::diagnostic::TEST_FORMAT_CALLS
                .load(std::sync::atomic::Ordering::Relaxed);
            drop(crate::join::diagnostic::Event::new(
                "legacy",
                "full".into(),
                1,
            ));
            assert_eq!(
                crate::join::diagnostic::TEST_FORMAT_CALLS
                    .load(std::sync::atomic::Ordering::Relaxed),
                before
            );
            assert_eq!(crate::join::diagnostic::lost_for_test(), 1);
        }
        let state = std::sync::Arc::new(crate::scan_diagnostic::OutputState::default());
        let formatted = std::cell::Cell::new(false);
        crate::scan_diagnostic::enqueue_with(&state, None, |buffer| {
            formatted.set(true);
            buffer.write_str("unexpected")
        });
        assert!(!formatted.get());
        assert_eq!(state.lost_for_test(), 1);
        {
            let _guard = crate::scan_diagnostic::StatementGuard::start("full-field-test");
            let scan = crate::scan_diagnostic::current().unwrap();
            let field_built = std::cell::Cell::new(false);
            scan.emit_with(|buffer| {
                field_built.set(true);
                buffer.write_str("unexpected")
            });
            assert!(!field_built.get());
            assert_eq!(scan.lost_for_test(), 1);
        }
        crate::cte_diagnostics::TEST_CAPTURE_EVENTS.set(false);
        let fields_before = crate::cte_diagnostics::TEST_FIELDS_RUN.get();
        let before = crate::cte_diagnostics::TEST_CTE_DROPPED.get();
        crate::batch::TEST_CTE_TELEMETRY.set(Some(true));
        session
            .execute(
                "WITH a AS (SELECT id FROM p1f1) SELECT id FROM a",
                &[],
                false,
            )
            .unwrap();
        crate::batch::TEST_CTE_TELEMETRY.set(None);
        assert!(crate::cte_diagnostics::TEST_CTE_DROPPED.get() > before);
        assert_eq!(crate::cte_diagnostics::TEST_FIELDS_RUN.get(), fields_before);
        crate::cte_diagnostics::TEST_CAPTURE_EVENTS.set(true);
        println!("p1f3_full_queue_drop=true fields_skipped=true sql_recovered=true");
        TEST_MODE.set(Some(Mode::Vector));
    }
    let empty_sql = "SELECT SUM(price * discount) FROM p1f1 WHERE day_col >= DATE '1994-01-01' AND day_col < DATE '1995-01-01' AND qty < 0 AND discount > 0.04";
    TEST_MODE.set(Some(Mode::Legacy));
    let empty_legacy = session.execute(empty_sql, &[], false).unwrap();
    assert_eq!(LAST_ROUTE.get(), Some(Mode::Legacy));
    TEST_MODE.set(Some(Mode::Vector));
    let empty_vector = session.execute(empty_sql, &[], false).unwrap();
    assert_eq!(LAST_ROUTE.get(), Some(Mode::Vector));
    assert_eq!(empty_vector.rows, empty_legacy.rows);
    assert_eq!(empty_vector.rows, vec![vec![Cell::Null]]);
    TEST_MODE.set(Some(Mode::Legacy));
    PARALLEL_OUTCOME.with(|slot| slot.set(0));
    TEST_HOT_FAIL_ONCE.with(|slot| slot.set(Some(1)));
    let fallback = session.execute(sql, &[], false).unwrap();
    assert!(TEST_HOT_FAIL_ONCE.with(|slot| slot.get().is_none()));
    assert_eq!(LAST_ROUTE.get(), Some(Mode::Legacy));
    assert_ne!(PARALLEL_OUTCOME.with(|slot| slot.get()) & 2, 0);
    assert_eq!(fallback.rows, legacy.rows);
    crate::storage::column_catalog::FAIL_INLINE_CHECK_ONCE
        .store(true, std::sync::atomic::Ordering::Release);
    let inline_fallback = session.execute(sql, &[], false).unwrap();
    assert!(
        !crate::storage::column_catalog::FAIL_INLINE_CHECK_ONCE
            .load(std::sync::atomic::Ordering::Acquire)
    );
    assert_eq!(inline_fallback.rows, legacy.rows);
    crate::storage::column_objects::FAIL_AFTER_PAYLOAD_ONCE
        .store(true, std::sync::atomic::Ordering::Release);
    let object_fallback = session.execute(sql, &[], false).unwrap();
    assert!(
        !crate::storage::column_objects::FAIL_AFTER_PAYLOAD_ONCE
            .load(std::sync::atomic::Ordering::Acquire)
    );
    assert_eq!(object_fallback.rows, legacy.rows);
    PARALLEL_COUNT_CANCEL.with(|slot| slot.set(true));
    let cancelled = session.execute(sql, &[], false).unwrap_err();
    PARALLEL_COUNT_CANCEL.with(|slot| slot.set(false));
    assert_eq!(cancelled.code, 1317);
    session
        .cancel
        .store(false, std::sync::atomic::Ordering::Release);
    assert_eq!(session.execute(sql, &[], false).unwrap().rows, legacy.rows);
    // Exercise the real typed SQL owner with a competing parent reservation.
    // The hook runs at the existing I/O handoff, while query reservations live.
    TEST_MODE.set(Some(Mode::Vector));
    for during_scan in [false, true] {
        let parent = crate::batch::lease::Budget::new(16 * 1024 * 1024);
        let held = std::rc::Rc::new(std::cell::RefCell::new(None));
        let held_bytes = std::rc::Rc::new(std::cell::Cell::new(0usize));
        let entered = std::rc::Rc::new(std::cell::Cell::new(false));
        route::TEST_MORSEL_SUBMITTED.with(|slot| slot.set(false));
        route::TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = Some(parent.clone()));
        route::TEST_READ_HOOK.with(|slot| {
            let parent = parent.clone();
            let held = held.clone();
            let held_bytes = held_bytes.clone();
            let entered = entered.clone();
            *slot.borrow_mut() = Some(Box::new(move |used| {
                if !entered.get()
                    && (!during_scan || route::TEST_MORSEL_SUBMITTED.with(|slot| slot.get()))
                {
                    assert!(used > 0);
                    entered.set(true);
                    loop {
                        let bytes = parent.remaining();
                        if let Ok(ticket) = parent.reserve(bytes) {
                            held_bytes.set(bytes);
                            *held.borrow_mut() = Some(ticket);
                            break;
                        }
                    }
                }
            }));
        });
        let error = session.execute(sql, &[], false).unwrap_err();
        route::TEST_READ_HOOK.with(|slot| *slot.borrow_mut() = None);
        assert!(entered.get());
        assert_eq!(error.code, 1037);
        assert_eq!(LAST_ROUTE.get(), Some(Mode::Vector));
        assert_eq!(
            route::TEST_QUERY_BUDGET.with(|slot| slot.borrow().as_ref().unwrap().used()),
            0
        );
        assert_eq!(parent.used(), held_bytes.get());
        held.borrow_mut().take();
        assert_eq!(parent.used(), 0);
        assert_eq!(session.execute(sql, &[], false).unwrap().rows, legacy.rows);
        assert_eq!(
            route::TEST_QUERY_BUDGET.with(|slot| slot.borrow().as_ref().unwrap().used()),
            0
        );
        assert_eq!(parent.used(), 0);
        budget_log!(
            "p1f1_budget during_scan={during_scan} peak={} error=1037 recovered=true",
            parent.peak()
        );
        route::TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = None);
    }
    for during_scan in [false, true] {
        let parent = crate::batch::lease::Budget::new(16 * 1024 * 1024);
        route::TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = Some(parent.clone()));
        let entered = std::rc::Rc::new(std::cell::Cell::new(false));
        route::TEST_MORSEL_SUBMITTED.with(|slot| slot.set(false));
        route::TEST_READ_HOOK.with(|slot| {
            let cancel = session.cancel.clone();
            let entered = entered.clone();
            *slot.borrow_mut() = Some(Box::new(move |used| {
                if !during_scan || route::TEST_MORSEL_SUBMITTED.with(|slot| slot.get()) {
                    assert!(used > 0);
                    entered.set(true);
                    cancel.store(true, std::sync::atomic::Ordering::Release);
                }
            }));
        });
        let error = session.execute(sql, &[], false).unwrap_err();
        route::TEST_READ_HOOK.with(|slot| *slot.borrow_mut() = None);
        assert!(entered.get());
        assert_eq!(error.code, 1317);
        assert_eq!(LAST_ROUTE.get(), Some(Mode::Vector));
        assert_eq!(
            route::TEST_QUERY_BUDGET.with(|slot| slot.borrow().as_ref().unwrap().used()),
            0
        );
        assert_eq!(parent.used(), 0);
        session
            .cancel
            .store(false, std::sync::atomic::Ordering::Release);
        assert_eq!(session.execute(sql, &[], false).unwrap().rows, legacy.rows);
        assert_eq!(
            route::TEST_QUERY_BUDGET.with(|slot| slot.borrow().as_ref().unwrap().used()),
            0
        );
        assert_eq!(parent.used(), 0);
        budget_log!(
            "p1f1_budget during_scan={during_scan} peak={} error=1317 recovered=true",
            parent.peak()
        );
        route::TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = None);
    }
    route::TEST_QUERY_BUDGET.with(|slot| *slot.borrow_mut() = None);
    assert!(matches!(
        try_auto_seal_table(
            db,
            0,
            schema.id.unwrap(),
            &schema.primary,
            1,
            16 * 1024 * 1024,
            SealBudget {
                max_rows: 2,
                max_bytes: 16 * 1024 * 1024,
                max_blocks: 128
            }
        )
        .unwrap(),
        Some(CommitOutcome::Committed(_))
    ));
    TEST_MODE.set(Some(Mode::Legacy));
    PARALLEL_OUTCOME.with(|slot| slot.set(0));
    PARALLEL_AGGREGATE_PRODUCTIVE_THREADS.with(|slot| slot.set(0));
    let cold_legacy = session.execute(sql, &[], false).unwrap();
    assert_eq!(LAST_ROUTE.get(), Some(Mode::Legacy));
    assert_eq!(PARALLEL_OUTCOME.with(|slot| slot.get()) & 2, 0);
    assert!(PARALLEL_AGGREGATE_PRODUCTIVE_THREADS.with(|slot| slot.get()) >= 2);
    TEST_MODE.set(Some(Mode::Vector));
    let cold_vector = session.execute(sql, &[], false).unwrap();
    assert_eq!(LAST_ROUTE.get(), Some(Mode::Vector));
    assert_eq!(cold_legacy.rows, legacy.rows);
    assert_eq!(cold_vector.rows, legacy.rows);
    {
        use sha2::{Digest, Sha256};
        let legacy_json = serde_json::to_vec(&cold_legacy.rows).unwrap();
        let vector_json = serde_json::to_vec(&cold_vector.rows).unwrap();
        println!(
            "scan_cold_result encoding=serde_json legacy_sha256={:x} vector_sha256={:x} result={}",
            Sha256::digest(&legacy_json),
            Sha256::digest(&vector_json),
            String::from_utf8(legacy_json).unwrap()
        );
    }
    session
        .execute(
            "CREATE TABLE p1f1_count(id INT PRIMARY KEY, qty INT)",
            &[],
            false,
        )
        .unwrap();
    let snapshot = db.begin_read().unwrap();
    let view = View::Read(&snapshot, 0, None);
    let access = view.column_access();
    let count_schema = view.schema("default.p1f1_count").unwrap();
    drop(access);
    drop(snapshot);
    for id in 0..9 {
        session
            .execute(
                &format!("INSERT INTO p1f1_count VALUES ({id}, 3)"),
                &[],
                false,
            )
            .unwrap();
        assert!(matches!(
            try_auto_seal_table(
                db,
                0,
                count_schema.id.unwrap(),
                &count_schema.primary,
                1,
                16 * 1024 * 1024,
                SealBudget {
                    max_rows: 1,
                    max_bytes: 16 * 1024 * 1024,
                    max_blocks: 128
                }
            )
            .unwrap(),
            Some(CommitOutcome::Committed(_))
        ));
    }
    session
        .execute("INSERT INTO p1f1_count VALUES (9, 3)", &[], false)
        .unwrap();
    let snapshot = db.begin_read().unwrap();
    let count_catalog =
        crate::storage::column_catalog::catalog_snapshot(&snapshot, 0, count_schema.id.unwrap())
            .unwrap();
    assert!(count_catalog.block_pages().next_page(100).unwrap().len() >= 9);
    drop(snapshot);
    TEST_MODE.set(Some(Mode::Legacy));
    PARALLEL_OUTCOME.with(|slot| slot.set(0));
    let union_sql = "SELECT SUM(price * discount) FROM p1f1 WHERE day_col >= DATE '1994-01-01' AND day_col < DATE '1995-01-01' AND qty < 24 AND discount > 0.04 UNION ALL SELECT price * discount FROM p1f1_hot";
    let union = session.execute(union_sql, &[], false).unwrap();
    assert_eq!(union.rows.len(), 2);
    assert_ne!(PARALLEL_OUTCOME.with(|slot| slot.get()) & 1, 0);
    PARALLEL_COUNT_COMPLETE.with(|slot| slot.set(false));
    let count_union = "SELECT SUM(price * discount) FROM p1f1 WHERE day_col >= DATE '1994-01-01' AND day_col < DATE '1995-01-01' AND qty < 24 AND discount > 0.04 UNION ALL SELECT COUNT(*) FROM p1f1_count";
    let count_result = session.execute(count_union, &[], false).unwrap();
    assert_eq!(
        count_result.rows,
        vec![
            legacy.rows[0].clone(),
            vec![Cell::Decimal("10.0000".into())]
        ]
    );
    assert!(
        PARALLEL_COUNT_COMPLETE.with(|slot| slot.get()),
        "parallel count not reached"
    );
    PARALLEL_OUTCOME.with(|slot| slot.set(0));
    let grouped_union = "SELECT SUM(price * discount) FROM p1f1 WHERE day_col >= DATE '1994-01-01' AND day_col < DATE '1995-01-01' AND qty < 24 AND discount > 0.04 UNION ALL SELECT COUNT(*) FROM p1f1_count GROUP BY qty";
    let grouped_result = session.execute(grouped_union, &[], false).unwrap();
    assert_eq!(grouped_result.rows, count_result.rows);
    assert_eq!(
        PARALLEL_OUTCOME.with(|slot| slot.get()) & 7,
        5,
        "parallel grouped count not completed"
    );
    for count_sql in [
        "SELECT COUNT(*) FROM p1f1_count",
        "SELECT COUNT(*) FROM p1f1_count GROUP BY qty",
    ] {
        PARALLEL_COUNT_COMPLETE.with(|slot| slot.set(false));
        PARALLEL_COUNT_STARTED.with(|slot| slot.set(0));
        PARALLEL_OUTCOME.with(|slot| slot.set(0));
        PARALLEL_COUNT_BUDGET.with(|slot| slot.set(Some(1)));
        let fallback_count = session.execute(count_sql, &[], false).unwrap();
        PARALLEL_COUNT_BUDGET.with(|slot| slot.set(None));
        assert_eq!(fallback_count.rows, vec![vec![Cell::Int(10)]]);
        if count_sql.contains("GROUP BY") {
            assert_eq!(PARALLEL_OUTCOME.with(|slot| slot.get()) & 3, 3);
        } else {
            assert!(PARALLEL_COUNT_STARTED.with(|slot| slot.get()) > 0);
        }
        assert!(!PARALLEL_COUNT_COMPLETE.with(|slot| slot.get()));
        PARALLEL_COUNT_CANCEL.with(|slot| slot.set(true));
        let cancelled_count = session.execute(count_sql, &[], false).unwrap_err();
        PARALLEL_COUNT_CANCEL.with(|slot| slot.set(false));
        assert_eq!(cancelled_count.code, 1317);
        session
            .cancel
            .store(false, std::sync::atomic::Ordering::Release);
        assert_eq!(
            session.execute(count_sql, &[], false).unwrap().rows,
            fallback_count.rows
        );
    }
    if std::env::var_os("MORS_SCAN_DIAGNOSTIC").is_some() && sink_mode != "blocked" {
        if sink_mode == "broken"
            || sink_mode == "mask-fail"
            || sink_mode == "pipe"
            || sink_mode == "pipe-default"
        {
            assert!(crate::scan_diagnostic::wait_for_output_for_test());
            assert!(crate::scan_diagnostic::output_unavailable_for_test());
            assert!(crate::scan_diagnostic::output_queue_is_empty_for_test());
            if crate::join::diagnostic::enabled() {
                let _join = crate::join::diagnostic::Statement::start("failed-join-test");
                let before = crate::join::diagnostic::TEST_FORMAT_CALLS
                    .load(std::sync::atomic::Ordering::Relaxed);
                drop(crate::join::diagnostic::Event::new(
                    "legacy",
                    "failed".into(),
                    1,
                ));
                assert_eq!(
                    crate::join::diagnostic::TEST_FORMAT_CALLS
                        .load(std::sync::atomic::Ordering::Relaxed),
                    before
                );
                assert_eq!(crate::join::diagnostic::lost_for_test(), 1);
            }
        }
        if sink_mode == "broken"
            || sink_mode == "mask-fail"
            || sink_mode == "pipe"
            || sink_mode == "pipe-default"
        {
            struct CountingDisplay<'a>(&'a std::cell::Cell<bool>);
            impl std::fmt::Display for CountingDisplay<'_> {
                fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    self.0.set(true);
                    f.write_str("unexpected formatting")
                }
            }
            let formatted = std::cell::Cell::new(false);
            let state = std::sync::Arc::new(crate::scan_diagnostic::OutputState::default());
            crate::scan_diagnostic::enqueue(
                &state,
                format_args!("{}", CountingDisplay(&formatted)),
                None,
            );
            assert!(!formatted.get());
            assert_eq!(state.lost_for_test(), 1);
            let closure_called = std::cell::Cell::new(false);
            crate::scan_diagnostic::enqueue_with(&state, None, |buffer| {
                closure_called.set(true);
                buffer.write_str("unexpected")
            });
            assert!(!closure_called.get());
            assert_eq!(state.lost_for_test(), 2);
            {
                let _guard = crate::scan_diagnostic::StatementGuard::start("failed-field-test");
                let scan = crate::scan_diagnostic::current().unwrap();
                let field_built = std::cell::Cell::new(false);
                scan.emit_with(|buffer| {
                    field_built.set(true);
                    buffer.write_str("unexpected")
                });
                assert!(!field_built.get());
                assert_eq!(scan.lost_for_test(), 1);
            }
        }
        if sink_mode.is_empty() {
            let state = std::sync::Arc::new(crate::scan_diagnostic::OutputState::default());
            let oversized = "x".repeat(4096);
            crate::scan_diagnostic::enqueue(&state, format_args!("{oversized}"), None);
            crate::scan_diagnostic::enqueue(
                &state,
                format_args!("mors_test query_id=overlong role=terminal"),
                Some(false),
            );
        }
        TEST_MODE.set(Some(Mode::Legacy));
        crate::batch::TEST_CTE_TELEMETRY.set(Some(true));
        let sink_failed = sink_mode == "broken"
            || sink_mode == "mask-fail"
            || sink_mode == "pipe"
            || sink_mode == "pipe-default";
        if sink_failed {
            crate::cte_diagnostics::TEST_CAPTURE_EVENTS.set(false);
        }
        let fields_before = crate::cte_diagnostics::TEST_FIELDS_RUN.get();
        let before = crate::cte_diagnostics::TEST_CTE_DROPPED.get();
        assert_eq!(
            session
                .execute(
                    "WITH a AS (SELECT id FROM p1f1) SELECT id FROM a",
                    &[],
                    false
                )
                .unwrap()
                .rows
                .len(),
            12
        );
        crate::batch::TEST_CTE_TELEMETRY.set(None);
        if sink_mode == "broken"
            || sink_mode == "mask-fail"
            || sink_mode == "pipe"
            || sink_mode == "pipe-default"
        {
            assert!(crate::cte_diagnostics::TEST_CTE_DROPPED.get() > before);
            assert_eq!(crate::cte_diagnostics::TEST_FIELDS_RUN.get(), fields_before);
            crate::cte_diagnostics::TEST_CAPTURE_EVENTS.set(true);
            println!(
                "p1f3_failed_sink_drop=true queue_empty=true fields_skipped=true sql_recovered=true"
            );
        }
    }
    if std::env::var_os("MORS_SCAN_DIAGNOSTIC").is_some() {
        for statement in [
            "CREATE TABLE f3_source (k INT, p DECIMAL(15,2), d DECIMAL(15,2), dt DATE)",
            "CREATE TABLE f3_sellers (k INT, name VARCHAR(50), address VARCHAR(80), phone VARCHAR(25))",
            "INSERT INTO f3_source VALUES (1,18.00,0.00,'1995-12-01'), (2,NULL,0.00,'1995-12-01')",
            "INSERT INTO f3_sellers VALUES (1,'one','address','1'), (2,'two','address','2')",
        ] {
            session.execute(statement, &[], false).unwrap();
        }
        let query = "WITH revenue AS (SELECT k AS supplier_no, SUM(p * (1 - d)) AS total_revenue FROM f3_source WHERE dt >= DATE '1995-12-01' AND dt < DATE '1995-12-01' + INTERVAL '3' MONTH GROUP BY k) SELECT s.k, s.name, s.address, s.phone, r.total_revenue FROM f3_sellers s, revenue r WHERE s.k = r.supplier_no AND r.total_revenue = (SELECT MAX(total_revenue) FROM revenue) ORDER BY s.k";
        TEST_MODE.set(Some(Mode::Vector));
        crate::batch::TEST_CTE_TELEMETRY.set(Some(true));
        let is_lost = sink_mode == "blocked"
            || sink_mode == "broken"
            || sink_mode == "mask-fail"
            || sink_mode == "pipe"
            || sink_mode == "pipe-default";
        let before = crate::cte_diagnostics::TEST_CTE_DROPPED.get();
        let trace_ids_before = crate::batch::TEST_CTE_QUERY_ID_BUILDS.get();
        let expected = session.execute(query, &[], false).unwrap();
        assert_eq!(LAST_ROUTE.get(), Some(Mode::Vector));
        assert_eq!(expected.rows.len(), 1);
        if is_lost {
            assert!(crate::cte_diagnostics::TEST_CTE_DROPPED.get() > before);
            assert_eq!(
                crate::batch::TEST_CTE_QUERY_ID_BUILDS.get(),
                trace_ids_before
            );
        } else if sink_mode == "trace" {
            assert!(crate::batch::TEST_CTE_QUERY_ID_BUILDS.get() > trace_ids_before);
        }
        let before = crate::cte_diagnostics::TEST_CTE_DROPPED.get();
        let cancel = session.cancel.clone();
        route::TEST_READ_HOOK.with(|slot| {
            let cancel = cancel.clone();
            *slot.borrow_mut() = Some(Box::new(move |_| {
                cancel.store(true, std::sync::atomic::Ordering::Release)
            }));
        });
        route::TEST_READ_ERROR.set(true);
        let error = session.execute(query, &[], false).unwrap_err();
        route::TEST_READ_ERROR.set(false);
        route::TEST_READ_HOOK.with(|slot| *slot.borrow_mut() = None);
        cancel.store(false, std::sync::atomic::Ordering::Release);
        assert_eq!(
            (error.code, error.state, error.message.as_str()),
            (1205, "HY000", "injected scan I/O failure")
        );
        if is_lost {
            assert!(crate::cte_diagnostics::TEST_CTE_DROPPED.get() > before);
        }
        let before = crate::cte_diagnostics::TEST_CTE_DROPPED.get();
        assert_eq!(
            session.execute(query, &[], false).unwrap().rows,
            expected.rows
        );
        if is_lost {
            assert!(crate::cte_diagnostics::TEST_CTE_DROPPED.get() > before);
        }
        crate::batch::TEST_CTE_TELEMETRY.set(None);
        println!(
            "p1f3_typed_sink={} old_error=1205 recovered=true",
            sink_mode
        );
    }
    TEST_MODE.set(Some(Mode::Vector));
    crate::storage::column_catalog::FAIL_INLINE_CHECK_ONCE
        .store(true, std::sync::atomic::Ordering::Release);
    let inline_error = session.execute(sql, &[], false).unwrap_err();
    assert!(
        !crate::storage::column_catalog::FAIL_INLINE_CHECK_ONCE
            .load(std::sync::atomic::Ordering::Acquire)
    );
    assert_eq!(LAST_ROUTE.get(), Some(Mode::Vector));
    assert!(inline_error.message.contains("checksum"));
    TEST_MODE.set(None);
    PARALLEL_COUNT_TEST_ENABLED.with(|slot| slot.set(false));
    if std::env::var_os("MORS_SCAN_DIAGNOSTIC").is_none() {
        assert_eq!(
            crate::scan_diagnostic::TEST_CLOCK_CALLS.load(std::sync::atomic::Ordering::Relaxed),
            0
        );
    }
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
    if std::env::var_os("MORS_P1F1_TEST_SINK").as_deref() == Some(std::ffi::OsStr::new("mask-fail"))
    {
        assert!(crate::scan_diagnostic::output_unavailable_for_test());
    }
    #[cfg(not(target_os = "macos"))]
    if sink_mode == "pipe" || sink_mode == "pipe-default" {
        assert!(crate::scan_diagnostic::wait_for_output_for_test());
        assert!(crate::scan_diagnostic::TEST_EPIPE.load(std::sync::atomic::Ordering::Acquire));
        println!("p1f1_real_epipe=true sql_recovered=true");
    }
    #[cfg(target_os = "macos")]
    if sink_mode == "pipe" || sink_mode == "pipe-default" {
        assert!(crate::scan_diagnostic::output_unavailable_for_test());
        println!("p1f1_signal_unavailable=true sql_recovered=true");
    }
    if std::env::var_os("MORS_SCAN_DIAGNOSTIC").is_some()
        && (std::env::var_os("MORS_P1F1_TEST_SINK").is_none() || sink_mode == "trace")
    {
        assert!(crate::scan_diagnostic::wait_for_output_for_test());
    }
}
