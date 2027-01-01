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
    let engine = Engine::open(&path).unwrap();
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

    let sql = "SELECT SUM(price * discount) AS revenue FROM synthetic_sales
        WHERE shipdate >= DATE '1994-01-01' AND shipdate < DATE '1994-01-01' + INTERVAL '1' YEAR
          AND discount BETWEEN 0.05 AND 0.07 AND quantity < 24";

    let expected = session.execute(sql, &[], false).unwrap();
    assert_eq!(crate::exec_guard::physical_select_count(), 1);

    crate::exec_guard::clear_physical_select_count();
    let prepared = session.execute(sql, &[], true).unwrap();
    assert_eq!(crate::exec_guard::physical_select_count(), 0);
    assert!(prepared.rows.is_empty());
    let actual = session.execute(sql, &[], false).unwrap();
    assert_eq!(crate::exec_guard::physical_select_count(), 1);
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
        op: crate::expr::comparison_op(&op).unwrap(),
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
        right: Box::new(slot(2, decimal)),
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

    use route::dual_scan::TEST_WINDOW;

    if std::env::var_os("MORS_DUAL_SCAN_TEST_CHILD").is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "execute::tests::dual_scan_orders_overlapping_cold_blocks",
                "--nocapture",
            ])
            .env("MORS_DUAL_SCAN_TEST_CHILD", "1")
            .env("MORS_PARALLEL_WORKERS", "2")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    let path = std::env::temp_dir().join(format!("mors-dual-scan-{}", std::process::id()));
    let engine = crate::engine::Engine::open(&path).unwrap();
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

    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn p0_native_scalar_functions_bypass_fallback_and_support_deep_nesting() {
    let path = std::env::temp_dir().join(format!(
        "mors-p0-native-expr-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let engine = crate::engine::Engine::open(&path).unwrap();
    let mut session = engine.session();
    session
        .execute("CREATE DATABASE p0test", &[], false)
        .unwrap();
    session.execute("USE p0test", &[], false).unwrap();
    session
        .execute(
            "CREATE TABLE t (id BIGINT PRIMARY KEY, a BIGINT, b BIGINT, s VARCHAR(64))",
            &[],
            false,
        )
        .unwrap();
    session
        .execute(
            "INSERT INTO t VALUES (1, -10, NULL, 'AbC'), (2, NULL, 20, 'hello'), (3, 0, 5, '中文')",
            &[],
            false,
        )
        .unwrap();

    // 1. Native functions hit TEST_NATIVE_FUNC_EVALS and never trigger ScalarFallback.
    super::expression::reset_expr_eval_counters();
    let reply = session
        .execute(
            "SELECT id, COALESCE(a, b, 99), IFNULL(a, 7), ABS(a), LOWER(s), UPPER(s), LENGTH(s), CHAR_LENGTH(s) FROM t ORDER BY id",
            &[],
            false,
        )
        .unwrap();
    let (native_hits, fallback_hits) = super::expression::expr_eval_counters();
    assert!(
        native_hits > 0,
        "expected native scalar function path to execute"
    );
    assert_eq!(
        fallback_hits, 0,
        "migrated scalar functions must not hit ScalarFallback"
    );
    assert_eq!(
        reply.rows,
        vec![
            vec![
                Cell::Int(1),
                Cell::Int(-10),
                Cell::Int(-10),
                Cell::Int(10),
                Cell::Text("abc".into()),
                Cell::Text("ABC".into()),
                Cell::Int(3),
                Cell::UInt(3),
            ],
            vec![
                Cell::Int(2),
                Cell::Int(20),
                Cell::Int(7),
                Cell::Null,
                Cell::Text("hello".into()),
                Cell::Text("HELLO".into()),
                Cell::Int(5),
                Cell::UInt(5),
            ],
            vec![
                Cell::Int(3),
                Cell::Int(0),
                Cell::Int(0),
                Cell::Int(0),
                Cell::Text("中文".into()),
                Cell::Text("中文".into()),
                Cell::Int(6),
                Cell::UInt(2),
            ],
        ]
    );

    // 2. Short-circuit COALESCE avoids evaluating division-by-zero in later argument.
    super::expression::reset_expr_eval_counters();
    let sc = session
        .execute("SELECT COALESCE(1, 1 / 0) FROM t WHERE id = 1", &[], false)
        .unwrap();
    assert_eq!(sc.rows, vec![vec![Cell::Float(1.0)]]);
    let sc_int = session
        .execute(
            "SELECT COALESCE(id, CAST(1 / 0 AS SIGNED)) FROM t WHERE id = 1",
            &[],
            false,
        )
        .unwrap();
    assert_eq!(sc_int.rows, vec![vec![Cell::Int(1)]]);

    // 3. Extended native functions (LTRIM/RTRIM/TRIM/REVERSE/CONCAT/FLOOR/CEIL) and
    // two-column arithmetic/comparison run natively with zero ScalarFallback hits.
    session
        .execute(
            "CREATE TABLE t_vec (id INT PRIMARY KEY, x INT, y INT, f DOUBLE, txt VARCHAR(64))",
            &[],
            false,
        )
        .unwrap();
    session
        .execute(
            "INSERT INTO t_vec VALUES (1, 3, 5, 2.3, '  ab  '), (2, 10, 4, -1.2, 'xy ')",
            &[],
            false,
        )
        .unwrap();
    super::expression::reset_expr_eval_counters();
    let vec_reply = session
        .execute(
            "SELECT id, x + y, LTRIM(txt), RTRIM(txt), TRIM(txt), REVERSE(txt), CONCAT(TRIM(txt), '!'), FLOOR(f), CEIL(f) FROM t_vec WHERE x < y ORDER BY id",
            &[],
            false,
        )
        .unwrap();
    let (vec_native, vec_fallback) = super::expression::expr_eval_counters();
    assert!(vec_native > 0, "expected extended native funcs to execute");
    assert_eq!(
        vec_fallback, 0,
        "extended native funcs must avoid ScalarFallback"
    );
    assert_eq!(
        vec_reply.rows,
        vec![vec![
            Cell::Int(1),
            Cell::Int(8),
            Cell::Text("ab  ".into()),
            Cell::Text("  ab".into()),
            Cell::Text("ab".into()),
            Cell::Text("  ba  ".into()),
            Cell::Text("ab!".into()),
            Cell::Float(2.0),
            Cell::Float(3.0),
        ]]
    );

    // Text digests use the bound expression path.
    super::expression::reset_expr_eval_counters();
    let ctrl = session
        .execute("SELECT MD5(s) FROM t WHERE id = 1", &[], false)
        .unwrap();
    assert_eq!(
        ctrl.rows,
        vec![vec![Cell::Text("25aa3ee1c93cad3f274567281066dc18".into())]]
    );
    let (native, fallback) = super::expression::expr_eval_counters();
    assert_eq!(fallback, 0);
    assert!(native > 0);
    super::expression::reset_expr_eval_counters();
    let other = session
        .execute("SELECT HEX(s) FROM t WHERE id = 1", &[], false)
        .unwrap();
    assert_eq!(other.rows, vec![vec![Cell::Text("416243".into())]]);
    let (native, fallback) = super::expression::expr_eval_counters();
    assert_eq!(fallback, 0);
    assert!(native > 0);
    super::expression::reset_expr_eval_counters();
    // A row-dependent count still needs the scalar fallback.
    let ctrl = session
        .execute("SELECT REPEAT(s, id + 1) FROM t WHERE id = 1", &[], false)
        .unwrap();
    assert_eq!(ctrl.rows, vec![vec![Cell::Text("AbCAbC".into())]]);
    let (_, ctrl_fallback) = super::expression::expr_eval_counters();
    assert!(
        ctrl_fallback > 0,
        "control test must detect ScalarFallback calls"
    );

    // 4. Deep expression nesting (> 16 levels) succeeds instead of failing fixed-domain depth.
    let deep = format!("SELECT id{} FROM t WHERE id = 1", " + 1".repeat(20));
    let deep_reply = session.execute(&deep, &[], false).unwrap();
    assert_eq!(deep_reply.rows, vec![vec![Cell::Int(21)]]);

    // 5. P0-3: Leading SQL comments route to session_roles instead of bypassing it.
    let commented_set_role = session.execute("/* trace */ SET ROLE public", &[], false);
    assert_eq!(commented_set_role.unwrap_err().code, 1235);

    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn signed_column_if_counts_and_short_circuit() {
    use super::expression::{TEST_COLUMN_IF_ROWS, expr_eval_counters, reset_expr_eval_counters};
    use crate::expr::TEST_SLEEP_CALLS;

    let path = std::env::temp_dir().join(format!("mors-column-if-{}", std::process::id()));
    let engine = crate::engine::Engine::open(&path).unwrap();
    let mut session = engine.session();
    for sql in [
        "CREATE TABLE choices (id INT PRIMARY KEY, c INT, a SMALLINT, b SMALLINT, seconds INT)",
        "INSERT INTO choices VALUES (1, 1, 11, 21, -1), (2, 0, 12, 22, 0), (3, NULL, 13, NULL, 0), (4, -2, NULL, 24, -1)",
    ] {
        session.execute(sql, &[], false).unwrap();
    }

    for (filter, expected) in [
        ("id IN (1, 3)", vec![vec![Cell::Int(11)], vec![Cell::Null]]),
        (
            "id > 0",
            vec![
                vec![Cell::Int(11)],
                vec![Cell::Int(22)],
                vec![Cell::Null],
                vec![Cell::Null],
            ],
        ),
    ] {
        let sql = format!("SELECT IF(c, a, b) AS chosen FROM choices WHERE {filter} ORDER BY id");
        reset_expr_eval_counters();
        let reply = session.execute(&sql, &[], false).unwrap();
        assert_eq!(reply.rows, expected);
        assert_eq!(reply.columns[0].name, "chosen");
        assert_eq!(reply.columns[0].kind, "int16");
        let counts = expr_eval_counters();
        let column_rows = TEST_COLUMN_IF_ROWS.get();
        eprintln!(
            "{filter}: native={}, fallback={}, IF column rows={column_rows}",
            counts.0, counts.1
        );
        assert_eq!(counts, (expected.len() as u64, 0));
        assert_eq!(column_rows, expected.len() as u64);
    }

    TEST_SLEEP_CALLS.set(0);
    reset_expr_eval_counters();
    let reply = session
        .execute(
            "SELECT IF(c, a, SLEEP(seconds)) FROM choices ORDER BY id",
            &[],
            false,
        )
        .unwrap();
    assert_eq!(
        reply.rows,
        vec![
            vec![Cell::Float(11.0)],
            vec![Cell::Float(0.0)],
            vec![Cell::Float(0.0)],
            vec![Cell::Null]
        ]
    );
    assert_eq!(TEST_SLEEP_CALLS.get(), 2);
    assert_eq!(expr_eval_counters(), (0, 4));
    assert_eq!(TEST_COLUMN_IF_ROWS.get(), 0);
    eprintln!("volatile control: fallback=4, SLEEP calls=2");

    TEST_SLEEP_CALLS.set(0);
    let error = session
        .execute(
            "SELECT IF(c, SLEEP(seconds), b) FROM choices WHERE id = 1",
            &[],
            false,
        )
        .unwrap_err();
    assert_eq!((error.code, error.state), (20203, "HY000"));
    assert_eq!(TEST_SLEEP_CALLS.get(), 1);
    eprintln!("failing control: code={}, SLEEP calls=1", error.code);

    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn integer_column_space_path_and_guards() {
    use super::expression::{expr_eval_counters, reset_expr_eval_counters};
    use crate::expr::TEST_SLEEP_CALLS;

    let path = std::env::temp_dir().join(format!("mors-integer-space-{}", std::process::id()));
    let engine = crate::engine::Engine::open(&path).unwrap();
    let mut session = engine.session();
    for sql in [
        "CREATE TABLE widths (id INT PRIMARY KEY, n BIGINT, u BIGINT UNSIGNED, seconds INT)",
        "CREATE TABLE selected_widths (id INT PRIMARY KEY)",
        "INSERT INTO selected_widths VALUES (1), (3)",
        "INSERT INTO widths VALUES (1, 3, 3, -1), (2, -2, NULL, 0), (3, NULL, 0, -1), (4, 8001, 18446744073709551615, 0), (5, 8000, 8000, 0)",
    ] {
        session.execute(sql, &[], false).unwrap();
    }

    let check = |label, expected| {
        let (native, fallback) = expr_eval_counters();
        eprintln!("{label}: native={native}, fallback={fallback}");
        assert_eq!((native, fallback), expected);
    };

    for column in ["n", "u"] {
        reset_expr_eval_counters();
        let reply = session
            .execute(
                &format!(
                    "SELECT SPACE({column}) AS pad FROM widths WHERE id IN (1, 2, 3, 5) ORDER BY id"
                ),
                &[],
                false,
            )
            .unwrap();
        let (second, third) = if column == "n" {
            (Cell::Text(String::new()), Cell::Null)
        } else {
            (Cell::Null, Cell::Text(String::new()))
        };
        assert_eq!(reply.columns[0].name, "pad");
        assert_eq!(reply.columns[0].kind, "varchar");
        assert_eq!(reply.columns[0].length, None);
        assert_eq!(
            reply.rows,
            vec![
                vec![Cell::Text("   ".into())],
                vec![second],
                vec![third],
                vec![Cell::Text(" ".repeat(8000))],
            ]
        );
        check(column, (4, 0));
    }

    for (label, sql, rows, calls) in [
        (
            "predicate",
            "SELECT id FROM widths WHERE id < 4 AND SPACE(n) = '   ' ORDER BY id",
            vec![vec![Cell::Int(1)]],
            3,
        ),
        (
            "derived",
            "SELECT pad FROM (SELECT id, SPACE(n) AS pad FROM widths WHERE id < 4) AS d WHERE id = 1",
            vec![vec![Cell::Text("   ".into())]],
            3,
        ),
        (
            "unmatched join",
            "SELECT w.id FROM widths w JOIN selected_widths k ON w.id=k.id WHERE SPACE(w.n) = '   ' ORDER BY w.id",
            vec![vec![Cell::Int(1)]],
            2,
        ),
        (
            "unselected case arm",
            "SELECT CASE WHEN id = 4 THEN '' ELSE SPACE(n) END FROM widths WHERE id IN (1,4) ORDER BY id",
            vec![
                vec![Cell::Text("   ".into())],
                vec![Cell::Text(String::new())],
            ],
            1,
        ),
    ] {
        reset_expr_eval_counters();
        assert_eq!(session.execute(sql, &[], false).unwrap().rows, rows);
        check(label, (calls, 0));
    }

    for column in ["n", "u"] {
        reset_expr_eval_counters();
        let error = session
            .execute(
                &format!("SELECT SPACE({column}) FROM widths WHERE id = 4"),
                &[],
                false,
            )
            .unwrap_err();
        assert_eq!((error.code, error.state), (20301, "HY000"));
        assert!(
            error
                .message
                .contains("greater than max allowed value 8000")
        );
        check("oversize", (1, 0));
    }

    TEST_SLEEP_CALLS.set(0);
    reset_expr_eval_counters();
    let reply = session
        .execute("SELECT CASE WHEN id=1 THEN SPACE(n) ELSE SPACE(SLEEP(seconds)) END FROM widths WHERE id IN (1,2,4) ORDER BY id", &[], false)
        .unwrap();
    assert_eq!(
        reply.rows,
        vec![
            vec![Cell::Text("   ".into())],
            vec![Cell::Text(String::new())],
            vec![Cell::Text(String::new())]
        ]
    );
    assert_eq!(TEST_SLEEP_CALLS.get(), 2);
    check("volatile count stays on fallback", (1, 2));

    TEST_SLEEP_CALLS.set(0);
    reset_expr_eval_counters();
    let error = session
        .execute(
            "SELECT SPACE(SLEEP(seconds)) FROM widths WHERE id = 1",
            &[],
            false,
        )
        .unwrap_err();
    assert_eq!((error.code, error.state), (20203, "HY000"));
    assert_eq!(TEST_SLEEP_CALLS.get(), 1);
    check("volatile error stays on fallback", (0, 1));

    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn text_integer_repeat_path_and_guards() {
    use super::expression::{expr_eval_counters, reset_expr_eval_counters};
    use crate::expr::TEST_SLEEP_CALLS;

    let path = std::env::temp_dir().join(format!("mors-repeat-slots-{}", std::process::id()));
    let engine = crate::engine::Engine::open(&path).unwrap();
    let mut session = engine.session();
    for sql in [
        "CREATE TABLE repeats (id INT PRIMARY KEY, s VARCHAR(32), n INT, u BIGINT UNSIGNED, seconds INT)",
        "CREATE TABLE kept_repeats (id INT PRIMARY KEY)",
        "INSERT INTO kept_repeats VALUES (1), (3)",
        "INSERT INTO repeats VALUES (1,'猫',2,2,-1),(2,'x',-1,0,0),(3,NULL,2,2,0),(4,'x',NULL,NULL,-1),(5,NULL,1,18446744073709551615,0),(6,'猫',21846,21846,0),(7,'猫',21845,21845,0),(8,'',2147483647,9223372036854775807,0)",
    ] {
        session.execute(sql, &[], false).unwrap();
    }

    let check = |label, native: u64, adjacent_fallback: u64| {
        let expected = (native, adjacent_fallback);
        let counts = expr_eval_counters();
        eprintln!("{label}: native={}, fallback={}", counts.0, counts.1);
        assert_eq!(counts, expected, "{label}");
    };

    for column in ["n", "u"] {
        reset_expr_eval_counters();
        let reply = session
            .execute(
                &format!("SELECT REPEAT(s,{column}) AS repeated FROM repeats WHERE id IN (1,2,3,4,6,7,8) ORDER BY id"),
                &[],
                false,
            )
            .unwrap();
        assert_eq!(reply.columns[0].name, "repeated");
        assert_eq!(reply.columns[0].kind, "varchar");
        assert_eq!(reply.columns[0].length, None);
        assert_eq!(
            reply.rows,
            vec![
                vec![Cell::Text("猫猫".into())],
                vec![Cell::Text(String::new())],
                vec![Cell::Null],
                vec![Cell::Null],
                vec![Cell::Null],
                vec![Cell::Text("猫".repeat(21845))],
                vec![Cell::Text(String::new())],
            ]
        );
        check(column, 7, 0);
    }

    for (label, sql, rows, calls) in [
        (
            "predicate",
            "SELECT id FROM repeats WHERE REPEAT(s,n) = '猫猫'",
            vec![vec![Cell::Int(1)]],
            8,
        ),
        (
            "derived",
            "SELECT r FROM (SELECT id, REPEAT(s,u) AS r FROM repeats WHERE id IN (1,3)) AS d ORDER BY id",
            vec![vec![Cell::Text("猫猫".into())], vec![Cell::Null]],
            2,
        ),
        (
            "join",
            "SELECT r.id FROM kept_repeats k JOIN repeats r ON k.id=r.id WHERE REPEAT(r.s,r.u) IS NOT NULL ORDER BY r.id",
            vec![vec![Cell::Int(1)]],
            2,
        ),
        (
            "empty selection",
            "SELECT REPEAT(s,u) FROM repeats WHERE id=99",
            vec![],
            0,
        ),
    ] {
        reset_expr_eval_counters();
        assert_eq!(
            session.execute(sql, &[], false).unwrap().rows,
            rows,
            "{label}"
        );
        check(label, calls, 0);
    }

    TEST_SLEEP_CALLS.set(0);
    reset_expr_eval_counters();
    let reply = session.execute(
        "SELECT CASE WHEN id IN (1,3) THEN REPEAT(s,u) ELSE REPEAT(s,SLEEP(seconds)) END FROM repeats WHERE id IN (1,2,3,5) ORDER BY id",
        &[], false,
    ).unwrap();
    assert_eq!(
        reply.rows,
        vec![
            vec![Cell::Text("猫猫".into())],
            vec![Cell::Text(String::new())],
            vec![Cell::Null],
            vec![Cell::Null],
        ]
    );
    check("mixed CASE", 2, 2);
    assert_eq!(TEST_SLEEP_CALLS.get(), 2);
    eprintln!("mixed CASE: SLEEP calls={}", TEST_SLEEP_CALLS.get());

    reset_expr_eval_counters();
    let error = session
        .execute("SELECT REPEAT(s,u) FROM repeats WHERE id=5", &[], false)
        .unwrap_err();
    assert_eq!((error.code, error.state), (1690, "22001"));
    eprintln!(
        "NULL source with unsigned overflow: {}/{}",
        error.code, error.state
    );
    check("NULL source with unsigned overflow", 1, 0);

    TEST_SLEEP_CALLS.set(0);
    reset_expr_eval_counters();
    let error = session
        .execute(
            "SELECT REPEAT(s,SLEEP(seconds)) FROM repeats WHERE id=1",
            &[],
            false,
        )
        .unwrap_err();
    assert_eq!((error.code, error.state), (20203, "HY000"));
    check("volatile control", 0, 1);
    assert_eq!(TEST_SLEEP_CALLS.get(), 1);

    reset_expr_eval_counters();
    let reply = session
        .execute("SELECT REPEAT(s,2) FROM repeats WHERE id=1", &[], false)
        .unwrap();
    assert_eq!(reply.rows, vec![vec![Cell::Text("猫猫".into())]]);
    check("literal count", 1, 0);

    let budget = Budget::new(48 * 1024);
    let (short, wide) = route::TEST_PARENT_BUDGET.with(|parent| {
        *parent.borrow_mut() = Some(budget.clone());
        let short = session.execute("SELECT REPEAT(s,n) FROM repeats WHERE id=1", &[], false);
        assert_eq!(budget.used(), 0);
        let wide = session.execute("SELECT REPEAT(s,n) FROM repeats WHERE id=7", &[], false);
        *parent.borrow_mut() = None;
        (short, wide)
    });
    assert_eq!(short.unwrap().rows, vec![vec![Cell::Text("猫猫".into())]]);
    let error = wide.unwrap_err();
    assert_eq!((error.code, error.state), (1037, "HY001"));
    assert_eq!(budget.used(), 0);
    eprintln!(
        "48 KiB budget: small result passed, wide result {}/{}, returned to {} bytes",
        error.code,
        error.state,
        budget.used()
    );

    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn signed_abs_paths_and_guards() {
    use super::expression::{expr_eval_counters, reset_expr_eval_counters};
    use crate::expr::TEST_SLEEP_CALLS;

    let path = std::env::temp_dir().join(format!("mors-signed-abs-{}", std::process::id()));
    let engine = crate::engine::Engine::open(&path).unwrap();
    let mut session = engine.session();
    for sql in [
        "CREATE TABLE numbers(id INT PRIMARY KEY, n BIGINT, txt VARCHAR(24), seconds INT)",
        "INSERT INTO numbers VALUES (1,-7,'-7',-1),(2,NULL,NULL,0),(3,9223372036854775807,'9223372036854775807',0),(4,-9223372036854775808,'-9223372036854775808',0)",
    ] {
        session.execute(sql, &[], false).unwrap();
    }

    for (sql, expected, counts) in [
        (
            "SELECT ABS(n) FROM numbers WHERE id < 4 ORDER BY id",
            vec![Cell::Int(7), Cell::Null, Cell::Int(i64::MAX)],
            (3, 0),
        ),
        (
            "SELECT ABS(txt) FROM numbers WHERE id < 4 ORDER BY id",
            vec![Cell::Int(7), Cell::Null, Cell::Int(i64::MAX)],
            (0, 3),
        ),
        (
            "SELECT id FROM numbers WHERE id < 4 AND ABS(n) = 7",
            vec![Cell::Int(1)],
            (3, 0),
        ),
    ] {
        reset_expr_eval_counters();
        let reply = session.execute(sql, &[], false).unwrap();
        assert_eq!(
            reply.rows,
            expected
                .into_iter()
                .map(|value| vec![value])
                .collect::<Vec<_>>(),
            "{sql}"
        );
        eprintln!("{sql}: counts {:?}", expr_eval_counters());
        assert_eq!(expr_eval_counters(), counts, "{sql}");
    }

    for (sql, counts) in [
        ("SELECT ABS(n) FROM numbers WHERE id = 4", (1, 0)),
        ("SELECT ABS(txt) FROM numbers WHERE id = 4", (0, 1)),
        ("SELECT id FROM numbers WHERE id = 4 AND ABS(n) = 7", (1, 0)),
    ] {
        reset_expr_eval_counters();
        let error = session.execute(sql, &[], false).unwrap_err();
        eprintln!(
            "{sql}: {}/{} {:?}, counts {:?}",
            error.code,
            error.state,
            error.message,
            expr_eval_counters()
        );
        assert_eq!((error.code, error.state), (1690, "22003"), "{sql}");
        assert_eq!(error.message, "BIGINT value is out of range", "{sql}");
        assert_eq!(expr_eval_counters(), counts, "{sql}");
    }

    TEST_SLEEP_CALLS.set(0);
    reset_expr_eval_counters();
    let reply = session
        .execute(
            "SELECT IF(id IN (1,4), 42, ABS(SLEEP(seconds))) FROM numbers ORDER BY id",
            &[],
            false,
        )
        .unwrap();
    assert_eq!(
        reply.rows,
        [42, 0, 0, 42].map(|value| vec![Cell::Int(value)]).to_vec()
    );
    assert_eq!(TEST_SLEEP_CALLS.get(), 2);
    eprintln!(
        "IF skipped invalid SLEEP input, observed {} calls",
        TEST_SLEEP_CALLS.get()
    );

    TEST_SLEEP_CALLS.set(0);
    let error = session
        .execute(
            "SELECT ABS(SLEEP(seconds)) FROM numbers WHERE id = 1",
            &[],
            false,
        )
        .unwrap_err();
    assert_eq!((error.code, error.state), (20203, "HY000"));
    assert_eq!(TEST_SLEEP_CALLS.get(), 1);

    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn instr_text_columns_and_guards() {
    use std::sync::atomic::Ordering;

    use super::expression::{expr_eval_counters, reset_expr_eval_counters};
    use crate::expr::TEST_SLEEP_CALLS;

    let path = std::env::temp_dir().join(format!(
        "mors-instr-columns-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let engine = crate::engine::Engine::open(&path).unwrap();
    let mut session = engine.session();
    for sql in [
        "CREATE DATABASE instr_test",
        "USE instr_test",
        "CREATE TABLE searches(id INT PRIMARY KEY, body TEXT, needle VARCHAR(20), seconds INT)",
        "INSERT INTO searches VALUES (1,'你Ab好','aB',0),(2,'ABC','K',0),(3,'KABC','k',0),(4,'','',0),(5,NULL,'a',0),(6,'a',NULL,0)",
        "CREATE TABLE kept(id INT PRIMARY KEY)",
        "INSERT INTO kept VALUES (1)",
    ] {
        session.execute(sql, &[], false).unwrap();
    }
    session
        .execute(
            "INSERT INTO searches VALUES (9, ?, 'a', 0)",
            &[Cell::Text("Ⱥ".repeat(1_398_102))],
            false,
        )
        .unwrap();

    let check = |label, native: u64, fallback: u64| {
        let counts = expr_eval_counters();
        eprintln!("{label}: native={}, fallback={}", counts.0, counts.1);
        assert_eq!(counts, (native, fallback), "{label}");
    };
    let check_instr = |label, rows| check(label, rows, 0);

    reset_expr_eval_counters();
    let reply = session
        .execute(
            "SELECT INSTR(body,needle) AS pos FROM searches WHERE id < 9 ORDER BY id",
            &[],
            false,
        )
        .unwrap();
    assert_eq!(reply.columns[0].name, "pos");
    assert_eq!(reply.columns[0].kind, "int");
    assert_eq!(
        reply.rows,
        vec![
            vec![Cell::Int(2)],
            vec![Cell::Int(0)],
            vec![Cell::Int(1)],
            vec![Cell::Int(1)],
            vec![Cell::Null],
            vec![Cell::Null],
        ]
    );
    check_instr("projection", 6);

    for (label, sql, rows, calls) in [
        (
            "filter",
            "SELECT id FROM (SELECT id,body,needle FROM searches WHERE id < 9 LIMIT 6) AS q WHERE INSTR(body,needle) = 2",
            vec![vec![Cell::Int(1)]],
            6,
        ),
        (
            "join",
            "SELECT s.id FROM kept k JOIN searches s ON k.id=s.id WHERE INSTR(s.body,s.needle)=2",
            vec![vec![Cell::Int(1)]],
            1,
        ),
        (
            "case",
            "SELECT CASE WHEN id=9 THEN 42 ELSE INSTR(body,needle) END FROM searches WHERE id IN (1,9) ORDER BY id",
            vec![vec![Cell::Int(2)], vec![Cell::Int(42)]],
            1,
        ),
        (
            "empty",
            "SELECT INSTR(body,needle) FROM searches WHERE id=99",
            vec![],
            0,
        ),
    ] {
        reset_expr_eval_counters();
        assert_eq!(
            session.execute(sql, &[], false).unwrap().rows,
            rows,
            "{label}"
        );
        check_instr(label, calls);
    }

    reset_expr_eval_counters();
    let error = session
        .execute(
            "SELECT INSTR(body,needle) FROM searches WHERE id=9",
            &[],
            false,
        )
        .unwrap_err();
    assert_eq!((error.code, error.state), (1037, "HY001"));
    assert_eq!(error.message, "string expression exceeds 4 MiB");
    check_instr("Unicode mapping budget error", 1);

    let check_literal = |label, calls| check(label, calls, 0);
    for (label, query, values, calls) in [
        (
            "literal projection",
            "SELECT INSTR(body,'a') AS pos FROM searches WHERE id < 9 ORDER BY id",
            vec![Some(2), Some(1), Some(2), Some(0), None, Some(1)],
            6,
        ),
        (
            "multibyte literal",
            "SELECT INSTR(body,('K')) AS pos FROM searches WHERE id < 9 ORDER BY id",
            vec![Some(0), Some(0), Some(1), Some(0), None, Some(0)],
            6,
        ),
        (
            "empty literal",
            "SELECT INSTR(body,\"\") AS pos FROM searches WHERE id < 9 ORDER BY id",
            vec![Some(1), Some(1), Some(1), Some(1), None, Some(1)],
            6,
        ),
        (
            "NULL literal skips mapping",
            "SELECT INSTR(body,NULL) AS pos FROM searches WHERE id IN (1,5,9) ORDER BY id",
            vec![None, None, None],
            3,
        ),
        (
            "derived predicate",
            "SELECT id AS pos FROM (SELECT id,body FROM searches WHERE id < 9 LIMIT 6) q WHERE INSTR(body,'a')=2 ORDER BY id",
            vec![Some(1), Some(3)],
            6,
        ),
        (
            "join excludes mapping error",
            "SELECT s.id AS pos FROM kept k JOIN searches s ON k.id=s.id WHERE INSTR(s.body,'a')=2",
            vec![Some(1)],
            1,
        ),
        (
            "literal short circuit",
            "SELECT CASE WHEN id=9 THEN 42 ELSE INSTR(body,'a') END AS pos FROM searches WHERE id IN (1,9) ORDER BY id",
            vec![Some(2), Some(42)],
            1,
        ),
        (
            "literal LIMIT stops before mapping error",
            "SELECT INSTR(body,'a') AS pos FROM searches WHERE id IN (1,9) LIMIT 1",
            vec![Some(2)],
            1,
        ),
    ] {
        reset_expr_eval_counters();
        let reply = session.execute(query, &[], false).unwrap();
        assert_eq!(reply.columns[0].name, "pos");
        let rows: Vec<_> = values
            .into_iter()
            .map(|value| vec![value.map_or(Cell::Null, Cell::Int)])
            .collect();
        assert_eq!(reply.rows, rows, "{label}");
        check_literal(label, calls);
    }
    let query = "SELECT INSTR(body,'a') AS pos FROM searches WHERE id=9";
    reset_expr_eval_counters();
    let error = session.execute(query, &[], false).unwrap_err();
    assert_eq!((error.code, error.state), (1037, "HY001"));
    assert_eq!(error.message, "string expression exceeds 4 MiB");
    check_literal("literal execution error", 1);

    let small = Budget::new(48 * 1024);
    route::TEST_PARENT_BUDGET.with(|slot| slot.replace(Some(small.clone())));
    let short = session.execute(
        "SELECT INSTR(body,'a') AS pos FROM searches WHERE id=1",
        &[],
        false,
    );
    assert_eq!(small.used(), 0);
    let wide = session.execute(query, &[], false);
    route::TEST_PARENT_BUDGET.with(|slot| slot.replace(None));
    let short = short.unwrap();
    assert_eq!(short.rows, [vec![Cell::Int(2)]]);
    assert_eq!(short.columns[0].kind, "int");
    let error = wide.unwrap_err();
    assert_eq!((error.code, error.state), (1037, "HY001"));
    assert_eq!(error.message, "execution memory budget exceeded");
    assert_eq!(small.used(), 0);
    eprintln!("48 KiB budget: small query passed, wide query returned 1037/HY001, budget released");

    let parent = Budget::new(16 * 1024 * 1024);
    route::TEST_PARENT_BUDGET.with(|slot| slot.replace(Some(parent.clone())));
    let cancel = session.cancel.clone();
    let cancel_on_read = cancel.clone();
    let reached = std::rc::Rc::new(std::cell::Cell::new(false));
    let read = reached.clone();
    route::TEST_READ_HOOK.with(|slot| {
        slot.replace(Some(Box::new(move |_| {
            read.set(true);
            cancel_on_read.store(true, Ordering::Release);
        })));
    });
    let cancelled = session.execute(query, &[], false);
    route::TEST_READ_HOOK.with(|slot| slot.replace(None));
    route::TEST_PARENT_BUDGET.with(|slot| slot.replace(None));
    cancel.store(false, Ordering::Release);
    assert!(reached.get());
    let error = cancelled.unwrap_err();
    assert_eq!((error.code, error.state), (1317, "70100"));
    assert_eq!(parent.used(), 0);
    eprintln!("scan cancellation: 1317/70100, budget released");

    TEST_SLEEP_CALLS.set(0);
    reset_expr_eval_counters();
    let reply = session
        .execute(
            "SELECT INSTR(body,CAST(SLEEP(seconds) AS CHAR)) FROM searches WHERE id=5",
            &[],
            false,
        )
        .unwrap();
    assert_eq!(reply.rows, vec![vec![Cell::Null]]);
    check("volatile fallback control", 0, 1);
    assert_eq!(TEST_SLEEP_CALLS.get(), 1);
    eprintln!("NULL body, SLEEP calls={}", TEST_SLEEP_CALLS.get());

    TEST_SLEEP_CALLS.set(0);
    reset_expr_eval_counters();
    let error = session
        .execute(
            "SELECT INSTR(body,CAST(SLEEP(seconds-1) AS CHAR)) FROM searches WHERE id=5",
            &[],
            false,
        )
        .unwrap_err();
    assert_eq!((error.code, error.state), (20203, "HY000"));
    assert_eq!(
        error.message,
        "invalid argument sleep, bad value input contains negative"
    );
    check("volatile error fallback", 0, 1);
    assert_eq!(TEST_SLEEP_CALLS.get(), 1);

    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn null_search_arguments_keep_order_and_selection() {
    use crate::execute::expression::{expr_eval_counters, reset_expr_eval_counters};
    use crate::expr::TEST_SLEEP_CALLS;

    let path = std::env::temp_dir().join(format!("mors-null-search-{}", std::process::id()));
    let engine = crate::engine::Engine::open(&path).unwrap();
    let mut session = engine.session();
    for sql in [
        "CREATE DATABASE fixture",
        "USE fixture",
        "CREATE TEMPORARY TABLE search_args(id INT PRIMARY KEY, a VARCHAR(20), b VARCHAR(20), seconds INT)",
        "INSERT INTO search_args VALUES (1,'aba','a',0),(2,NULL,'a',0),(3,'aba',NULL,0)",
    ] {
        session.execute(sql, &[], false).unwrap();
    }

    let mut execute = |expr: &str, tail: &str, counts, sleeps| {
        reset_expr_eval_counters();
        TEST_SLEEP_CALLS.set(0);
        let sql = format!("SELECT {expr} AS v FROM search_args {tail}");
        let reply = session.execute(&sql, &[], false);
        assert_eq!(expr_eval_counters(), counts, "{sql}");
        assert_eq!(TEST_SLEEP_CALLS.get(), sleeps, "{sql}");
        reply
    };
    for (function, suffix, kind, value) in [
        ("REPLACE", ",'x'", "varchar", Cell::Text("xbx".into())),
        ("STARTSWITH", "", "boolean", Cell::Int(1)),
        ("ENDSWITH", "", "boolean", Cell::Int(1)),
        ("STRCMP", "", "int8", Cell::Int(1)),
    ] {
        let regular = format!("{function}(a,b{suffix})");
        let reply = execute(&regular, "WHERE id=1", (1, 0), 0).unwrap();
        assert_eq!(reply.columns[0].kind, kind);
        assert_eq!(reply.rows, [vec![value]]);

        let later_error = format!("{function}(a,CAST(SLEEP(seconds-1) AS CHAR){suffix})");
        let fallback =
            format!("{function}(CAST(a AS BINARY),CAST(SLEEP(seconds-1) AS CHAR){suffix})");
        let earlier_error = format!(
            "{function}(CAST(SLEEP(seconds-1) AS CHAR),CAST(SLEEP(seconds) AS CHAR){suffix})"
        );
        for (expr, counts) in [
            (&later_error, (1, 1)),
            (&fallback, (0, 1)),
            (&earlier_error, (1, 1)),
        ] {
            let error = execute(expr, "WHERE id=2", counts, 1).unwrap_err();
            assert_eq!((error.code, error.state), (20203, "HY000"));
            assert_eq!(
                error.message,
                "invalid argument sleep, bad value input contains negative"
            );
        }

        let later_success = format!("{function}(a,CAST(SLEEP(seconds) AS CHAR){suffix})");
        let reply = execute(&later_success, "WHERE id=2", (1, 1), 1).unwrap();
        assert_eq!(reply.rows, [vec![Cell::Null]]);
        let raw_bytes = format!("{function}(a,INSERT(X'ff',seconds,1,'x'){suffix})");
        let reply = execute(&raw_bytes, "WHERE id=2", (1, 1), 0).unwrap();
        assert_eq!(reply.rows, [vec![Cell::Null]]);
        let guarded = format!("CASE WHEN id=2 THEN NULL ELSE {later_error} END");
        let reply = execute(&guarded, "WHERE id=2", (0, 0), 0).unwrap();
        assert_eq!(reply.rows, [vec![Cell::Null]]);
        for tail in ["WHERE id=99", "WHERE id=2 LIMIT 0"] {
            assert!(
                execute(&later_error, tail, (0, 0), 0)
                    .unwrap()
                    .rows
                    .is_empty()
            );
        }
    }
    for id in [2, 3] {
        let tail = format!("WHERE id={id}");
        let error = execute(
            "REPLACE(a,b,CAST(SLEEP(seconds-1) AS CHAR))",
            &tail,
            (1, 1),
            1,
        )
        .unwrap_err();
        assert_eq!((error.code, error.state), (20203, "HY000"));
        let reply = execute(
            "REPLACE(a,b,CAST(SLEEP(seconds) AS CHAR))",
            &tail,
            (1, 1),
            1,
        )
        .unwrap();
        assert_eq!(reply.rows, [vec![Cell::Null]]);
        let reply = execute("REPLACE(a,b,INSERT(X'ff',seconds,1,'x'))", &tail, (1, 1), 0).unwrap();
        assert_eq!(reply.rows, [vec![Cell::Null]]);
    }
    let reply = execute(
        "REPLACE(a,b,CASE WHEN id=1 THEN 'x' ELSE CAST(SLEEP(seconds-1) AS CHAR) END)",
        "WHERE id IN (1,2) LIMIT 1",
        (1, 0),
        0,
    )
    .unwrap();
    assert_eq!(reply.rows, [vec![Cell::Text("xbx".into())]]);

    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn repeat_instr_exact_leaves() {
    use super::expression::{expr_eval_counters, reset_expr_eval_counters};
    use crate::expr::TEST_SLEEP_CALLS;

    let path = std::env::temp_dir().join(format!("mors-exact-leaves-{}", std::process::id()));
    let engine = crate::engine::Engine::open(&path).unwrap();
    let mut session = engine.session();
    for sql in [
        "CREATE TEMPORARY TABLE leaves (id INT PRIMARY KEY, s VARCHAR(20), n INT, needle TEXT, u BIGINT UNSIGNED, seconds INT)",
        "INSERT INTO leaves VALUES (1,'猫',2,'er',2,0),(2,NULL,-1,NULL,18446744073709551615,0)",
        "CREATE TEMPORARY TABLE kept (k INT PRIMARY KEY, id INT)",
        "INSERT INTO kept VALUES (1,1),(2,1)",
    ] {
        session.execute(sql, &[], false).unwrap();
    }

    let mut check = |sql: &str, kind, values: Vec<Cell>, counts| {
        reset_expr_eval_counters();
        let result = session.execute(sql, &[], false).unwrap();
        assert_eq!(result.columns[0].kind, kind, "{sql}");
        let rows: Vec<_> = values.into_iter().map(|value| vec![value]).collect();
        assert_eq!(result.rows, rows, "{sql}");
        assert_eq!(expr_eval_counters(), counts, "{sql}");
    };
    let cats = || Cell::Text("猫猫".into());
    check(
        "SELECT REPEAT(s,2) FROM leaves ORDER BY id",
        "varchar",
        vec![cats(), Cell::Null],
        (2, 0),
    );
    check(
        "SELECT REPEAT('猫',n) FROM leaves ORDER BY id",
        "varchar",
        vec![cats(), Cell::Text(String::new())],
        (2, 0),
    );
    check(
        "SELECT INSTR('qwer',d.needle) FROM (SELECT id,needle FROM leaves LIMIT 2) AS d ORDER BY id",
        "int",
        vec![Cell::Int(3), Cell::Null],
        (2, 0),
    );
    check(
        "SELECT k.k FROM kept k JOIN leaves l ON k.id=l.id WHERE REPEAT(NULL,l.u) IS NULL ORDER BY k.k",
        "int32",
        vec![Cell::Int(1), Cell::Int(2)],
        (2, 0),
    );
    check(
        "SELECT REPEAT(s,2.0) FROM leaves WHERE id=1",
        "varchar",
        vec![cats()],
        (0, 1),
    );
    TEST_SLEEP_CALLS.set(0);
    check(
        "SELECT INSTR(NULL,CAST(SLEEP(seconds) AS CHAR)) FROM leaves WHERE id=1",
        "int",
        vec![Cell::Null],
        (0, 1),
    );
    assert_eq!(TEST_SLEEP_CALLS.get(), 1);

    reset_expr_eval_counters();
    let error = session
        .execute("SELECT REPEAT(NULL,u) FROM leaves WHERE id=2", &[], false)
        .unwrap_err();
    assert_eq!((error.code, error.state), (1690, "22001"));
    assert_eq!(expr_eval_counters(), (1, 0));
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}
