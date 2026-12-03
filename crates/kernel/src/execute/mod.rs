#[cfg(test)]
use crate::batch::{
    ChunkVector, DataBatch, DataChunk, SelectionVector, SlotId, TypedScalar, lease::Budget,
};
#[cfg(test)]
use crate::types::Cell;
use crate::types::{Field, Kind, Schema};

mod aggregate;
mod cte;
mod expression;
mod group;
mod grouped_join;
mod join;
pub(crate) mod plan;
pub(crate) mod route;
mod scheduler;
#[cfg(test)]
mod sort;

#[derive(Debug, PartialEq)]
enum Flow {
    Continue,
    #[cfg(test)]
    Stop,
}

fn schema(kinds: Vec<Kind>) -> Schema {
    Schema {
        fields: kinds
            .into_iter()
            .map(|kind| Field {
                name: "v".into(),
                kind,
                nullable: true,
                float_display: None,
                auto_increment: false,
                sequence_slot: None,
                default: None,
                on_update: None,
                comment: String::new(),
            })
            .collect(),
        id: None,
        database_id: None,
        primary_id: None,
        primary: vec![],
        indexes: vec![],
        foreign_keys: vec![],
        sequence: None,
        created_time: None,
        comment: String::new(),
        view: false,
    }
}
#[cfg(test)]
fn chunk(rows: &[Vec<Cell>], kinds: Vec<Kind>, budget: &Budget) -> DataChunk {
    let mut batch = DataBatch::new_empty(&schema(kinds), None).unwrap();
    for row in rows {
        for (i, value) in row.iter().enumerate() {
            batch.push_projected_value(i, value).unwrap();
        }
        batch.finish_projected_row();
    }
    DataChunk::from_batch(batch, budget.reserve(0).unwrap()).unwrap()
}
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
                let selected = predicate.select(early.chunk(), &mut scratch)?;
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

#[cfg(test)]
mod route_tests {
    use super::route;
    use super::route::{LAST_ROUTE, Mode, TEST_MODE};
    use crate::batch::lease::Budget;
    use crate::engine::{Engine, Session};
    use crate::types::{Cell, Reply};

    fn sql(session: &mut Session, statement: &str) -> Reply {
        session
            .execute(statement, &[], false)
            .unwrap_or_else(|error| panic!("{statement}: {error:?}"))
    }

    fn test_path(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "mors-b3-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        ))
    }

    #[test]
    fn w4_p1d2_order_by_resolves_projection_before_source() {
        use super::cte::{TEST_METRICS, TestMetrics};

        let engine = Engine::open_column_candidate(&test_path("cte-order-alias")).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut session = engine.session();
        for statement in [
            "CREATE TABLE source_rows (k INT, p DECIMAL(15,2), d DECIMAL(15,2), dt DATE)",
            "CREATE TABLE sellers (k INT, name VARCHAR(50), address VARCHAR(80), phone VARCHAR(25))",
            "INSERT INTO source_rows VALUES (1,18.00,0.00,'1995-12-01'), (2,18.00,0.00,'1995-12-01')",
            "INSERT INTO sellers VALUES (1,'z','address one','1'), (2,'a','address two','2')",
        ] {
            sql(&mut session, statement);
        }
        let statement = "WITH revenue AS (SELECT k AS supplier_no, SUM(p * (1 - d)) AS total_revenue FROM source_rows WHERE dt >= DATE '1995-12-01' AND dt < DATE '1995-12-01' + INTERVAL '3' MONTH GROUP BY k) SELECT s.k AS actual_k, s.name AS k, s.address, s.phone, r.total_revenue FROM sellers s, revenue r WHERE s.k = r.supplier_no AND r.total_revenue = (SELECT MAX(total_revenue) FROM revenue)";
        for ordering in ["k", "(k)"] {
            let query = format!("{statement} ORDER BY {ordering}");
            TEST_MODE.set(Some(Mode::Legacy));
            let expected = sql(&mut session, &query);
            assert_eq!(expected.rows[0][0], Cell::Int(2));

            TEST_MODE.set(Some(Mode::Auto));
            TEST_METRICS.set(TestMetrics::default());
            assert_eq!(sql(&mut session, &query).rows, expected.rows);
            assert_eq!(TEST_METRICS.get(), TestMetrics::default());

            TEST_MODE.set(Some(Mode::Vector));
            assert_eq!(session.execute(&query, &[], false).unwrap_err().code, 1235);
            assert_eq!(TEST_METRICS.get(), TestMetrics::default());
        }
        for ordering in ["s.k", "actual_k"] {
            let query = format!("{statement} ORDER BY {ordering}");
            TEST_MODE.set(Some(Mode::Legacy));
            let expected = sql(&mut session, &query);
            assert_eq!(expected.rows[0][0], Cell::Int(1));

            for mode in [Mode::Auto, Mode::Vector] {
                TEST_MODE.set(Some(mode));
                TEST_METRICS.set(TestMetrics::default());
                assert_eq!(sql(&mut session, &query).rows, expected.rows);
                assert_eq!(TEST_METRICS.get().starts, 1);
            }
        }
    }

    #[test]
    fn w4_p1d2_real_sql_shared_spool() {
        use super::cte::{TEST_METRICS, TestMetrics};
        let engine = Engine::open_column_candidate(&test_path("cte-shared")).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut session = engine.session();
        for ddl in [
            "CREATE TABLE source_rows (k INT, p DECIMAL(15,2), d DECIMAL(15,2), dt DATE)",
            "CREATE TABLE sellers (k INT, name VARCHAR(50), address VARCHAR(80), phone VARCHAR(25))",
        ] {
            sql(&mut session, ddl);
        }
        let statement = "WITH revenue AS (SELECT k AS supplier_no, SUM(p * (1 - d)) AS total_revenue FROM source_rows WHERE dt >= DATE '1995-12-01' AND dt < DATE '1995-12-01' + INTERVAL '3' MONTH GROUP BY k) SELECT s.k, s.name, s.address, s.phone, r.total_revenue FROM sellers s, revenue r WHERE s.k = r.supplier_no AND r.total_revenue = (SELECT MAX(total_revenue) FROM revenue) ORDER BY s.k";
        TEST_MODE.set(Some(Mode::Legacy));
        let empty = sql(&mut session, statement);
        assert!(empty.rows.is_empty());
        for mode in [Mode::Auto, Mode::Vector] {
            TEST_MODE.set(Some(mode));
            LAST_ROUTE.set(None);
            TEST_METRICS.set(TestMetrics::default());
            let actual = sql(&mut session, statement);
            assert_eq!(LAST_ROUTE.get(), Some(Mode::Vector));
            assert_eq!(actual.rows, empty.rows);
            assert_eq!(
                serde_json::to_value(&actual.columns).unwrap(),
                serde_json::to_value(&empty.columns).unwrap()
            );
            assert_eq!(
                TEST_METRICS.get(),
                TestMetrics {
                    starts: 1,
                    completes: 1,
                    ..TestMetrics::default()
                }
            );
        }
        TEST_MODE.set(Some(Mode::Legacy));
        for insert in [
            "INSERT INTO sellers VALUES (1,'one','address one','123'), (1,'duplicate','addr','456'), (2,'two','address two','789'), (3,NULL,'address','000')",
            "INSERT INTO source_rows VALUES (1, 20.00, 0.10, '1995-12-01'), (2, 18.00, 0.00, '1996-02-29'), (3, NULL, 0.00, '1996-01-01'), (NULL, 10.00, 0.00, '1996-01-01'), (1, 100.00, 0.00, '1996-03-01')",
        ] {
            sql(&mut session, insert);
        }
        {
            use crate::rocks::ReadableDatabase;
            use crate::storage::{
                View,
                column_layout::{SealBudget, try_auto_seal_table},
            };
            let db = engine.test_db();
            let source = {
                let snapshot = db.begin_read().unwrap();
                let view = View::Read(&snapshot, 0, None);
                let _access = view.column_access();
                view.schema("default.source_rows").unwrap()
            };
            assert!(
                try_auto_seal_table(
                    db,
                    0,
                    source.id.unwrap(),
                    &source.primary,
                    1,
                    16 * 1024 * 1024,
                    SealBudget {
                        max_rows: 10,
                        max_bytes: 16 * 1024 * 1024,
                        max_blocks: 1
                    }
                )
                .unwrap()
                .is_some()
            );
        }
        let legacy = sql(&mut session, statement);
        assert_eq!(legacy.rows.len(), 3);
        for mode in [Mode::Auto, Mode::Vector] {
            TEST_MODE.set(Some(mode));
            LAST_ROUTE.set(None);
            TEST_METRICS.set(TestMetrics::default());
            let parent = Budget::new(128 * 1024 * 1024);
            route::TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = Some(parent.clone()));
            crate::exec_guard::reset_stats();
            crate::join::DENY_STATS_READ.set(true);
            let actual = sql(&mut session, statement);
            crate::join::DENY_STATS_READ.set(false);
            assert_eq!(LAST_ROUTE.get(), Some(Mode::Vector));
            assert_eq!(crate::exec_guard::snapshot_stats().subquery_inner_scans, 0);
            assert_eq!(actual.rows, legacy.rows);
            assert_eq!(
                serde_json::to_value(&actual.columns).unwrap(),
                serde_json::to_value(&legacy.columns).unwrap()
            );
            assert_eq!(
                serde_json::to_value(&actual.result_schema).unwrap(),
                serde_json::to_value(&legacy.result_schema).unwrap()
            );
            assert_eq!(
                TEST_METRICS.get(),
                TestMetrics {
                    starts: 1,
                    completes: 1,
                    source_rows: 5,
                    spool_rows: 4,
                    max_rows: 4,
                    join_rows: 4
                }
            );
            assert_eq!(parent.used(), 0);
            route::TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = None);
        }
        let unqualified = "WITH revenue AS (SELECT k AS supplier_no, SUM(p * (1 - d)) AS total_revenue FROM source_rows WHERE dt >= DATE '1995-12-01' AND dt < DATE '1995-12-01' + INTERVAL '3' MONTH GROUP BY k) SELECT k, name, address, phone, total_revenue FROM sellers, revenue WHERE k = supplier_no AND total_revenue = (SELECT MAX(total_revenue) FROM revenue) ORDER BY k";
        TEST_MODE.set(Some(Mode::Legacy));
        let expected = sql(&mut session, unqualified);
        for mode in [Mode::Auto, Mode::Vector] {
            TEST_MODE.set(Some(mode));
            TEST_METRICS.set(TestMetrics::default());
            let actual = sql(&mut session, unqualified);
            assert_eq!(LAST_ROUTE.get(), Some(Mode::Vector));
            assert_eq!(actual.rows, expected.rows);
            assert_eq!(
                serde_json::to_value(&actual.columns).unwrap(),
                serde_json::to_value(&expected.columns).unwrap()
            );
            assert_eq!(
                TEST_METRICS.get(),
                TestMetrics {
                    starts: 1,
                    completes: 1,
                    source_rows: 5,
                    spool_rows: 4,
                    max_rows: 4,
                    join_rows: 4
                }
            );
        }
        let unsupported = format!("{statement} LIMIT 1");
        TEST_MODE.set(Some(Mode::Legacy));
        let expected = sql(&mut session, &unsupported);
        TEST_MODE.set(Some(Mode::Vector));
        TEST_METRICS.set(TestMetrics::default());
        LAST_ROUTE.set(None);
        let actual = sql(&mut session, &unsupported);
        assert_eq!(actual.rows, expected.rows);
        assert_eq!(TEST_METRICS.get(), TestMetrics::default());
        assert_ne!(LAST_ROUTE.get(), Some(Mode::Vector));
        let unsupported_input = statement.replace("p * (1 - d)", "p + d");
        TEST_MODE.set(Some(Mode::Legacy));
        let expected = sql(&mut session, &unsupported_input);
        TEST_MODE.set(Some(Mode::Auto));
        TEST_METRICS.set(TestMetrics::default());
        assert_eq!(sql(&mut session, &unsupported_input).rows, expected.rows);
        assert_eq!(TEST_METRICS.get(), TestMetrics::default());
        TEST_MODE.set(Some(Mode::Vector));
        assert_eq!(
            session
                .execute(&unsupported_input, &[], false)
                .unwrap_err()
                .code,
            1235
        );
        assert_eq!(TEST_METRICS.get(), TestMetrics::default());
        let parent = Budget::new(128 * 1024 * 1024);
        route::TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = Some(parent.clone()));
        let cancel = session.cancel.clone();
        route::TEST_READ_HOOK.with(|slot| {
            let cancel = cancel.clone();
            *slot.borrow_mut() = Some(Box::new(move |_| {
                cancel.store(true, std::sync::atomic::Ordering::Release)
            }));
        });
        TEST_METRICS.set(TestMetrics::default());
        assert_eq!(
            session.execute(statement, &[], false).unwrap_err().code,
            1317
        );
        assert_eq!(TEST_METRICS.get().starts, 1);
        assert_eq!(TEST_METRICS.get().completes, 0);
        assert_eq!(parent.used(), 0);
        route::TEST_READ_HOOK.with(|slot| *slot.borrow_mut() = None);
        cancel.store(false, std::sync::atomic::Ordering::Release);
        route::TEST_READ_ERROR.set(true);
        assert_eq!(
            session.execute(statement, &[], false).unwrap_err().code,
            1205
        );
        assert_eq!(parent.used(), 0);
        route::TEST_READ_ERROR.set(false);
        let small = Budget::new(256);
        route::TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = Some(small.clone()));
        assert_eq!(
            session.execute(statement, &[], false).unwrap_err().code,
            1037
        );
        assert_eq!(small.used(), 0);
        route::TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = None);
        assert_eq!(sql(&mut session, statement).rows, legacy.rows);

        sql(&mut session, "CREATE ROLE cte_reader");
        sql(
            &mut session,
            "CREATE USER cte_user IDENTIFIED BY 'synthetic' DEFAULT ROLE cte_reader",
        );
        sql(
            &mut session,
            "GRANT SELECT ON TABLE default.source_rows TO cte_reader",
        );
        let identity = engine
            .internal_account_user("sys", "cte_user", None)
            .unwrap()
            .unwrap()
            .session;
        let mut reader = engine.session_for_user(identity).unwrap();
        TEST_METRICS.set(TestMetrics::default());
        assert_eq!(
            reader.execute(statement, &[], false).unwrap_err().code,
            20101
        );
        assert_eq!(TEST_METRICS.get(), TestMetrics::default());
        sql(
            &mut session,
            "GRANT SELECT ON TABLE default.sellers TO cte_reader",
        );
        assert_eq!(sql(&mut reader, statement).rows, legacy.rows);
        assert_eq!(LAST_ROUTE.get(), Some(Mode::Vector));
        sql(
            &mut session,
            "REVOKE SELECT ON TABLE default.source_rows FROM cte_reader",
        );
        TEST_METRICS.set(TestMetrics::default());
        assert_eq!(
            reader.execute(statement, &[], false).unwrap_err().code,
            20101
        );
        assert_eq!(TEST_METRICS.get(), TestMetrics::default());

        let mut rr = engine.session();
        let mut rc = engine.session();
        sql(
            &mut rc,
            "SET SESSION transaction_isolation = 'READ-COMMITTED'",
        );
        sql(&mut rr, "BEGIN");
        sql(&mut rc, "BEGIN");
        TEST_METRICS.set(TestMetrics::default());
        assert_eq!(sql(&mut rr, statement).rows, legacy.rows);
        assert_eq!(TEST_METRICS.get().starts, 1);
        TEST_METRICS.set(TestMetrics::default());
        assert_eq!(sql(&mut rc, statement).rows, legacy.rows);
        assert_eq!(TEST_METRICS.get().starts, 0);
        sql(
            &mut session,
            "INSERT INTO source_rows VALUES (3, 50.00, 0.00, '1996-01-01')",
        );
        assert_eq!(sql(&mut rr, statement).rows, legacy.rows);
        TEST_METRICS.set(TestMetrics::default());
        let fresh = sql(&mut rc, statement);
        assert_eq!(TEST_METRICS.get().starts, 0);
        assert_eq!(fresh.rows.len(), 1);
        TEST_MODE.set(Some(Mode::Legacy));
        assert_eq!(sql(&mut rc, statement).rows, fresh.rows);
        TEST_MODE.set(Some(Mode::Vector));
        sql(&mut rr, "ROLLBACK");
        sql(&mut rc, "ROLLBACK");
        let mut private_session = engine.session();
        sql(&mut private_session, "BEGIN");
        sql(
            &mut private_session,
            "INSERT INTO source_rows VALUES (2, 100.00, 0.00, '1996-01-01')",
        );
        TEST_METRICS.set(TestMetrics::default());
        let private = sql(&mut private_session, statement);
        assert_eq!(TEST_METRICS.get(), TestMetrics::default());
        TEST_MODE.set(Some(Mode::Legacy));
        assert_eq!(sql(&mut private_session, statement).rows, private.rows);
        TEST_MODE.set(Some(Mode::Vector));
        sql(&mut private_session, "ROLLBACK");

        sql(
            &mut session,
            "CREATE VIEW source_view AS SELECT k,p,d,dt FROM source_rows",
        );
        let through_view = statement.replace("FROM source_rows WHERE", "FROM source_view WHERE");
        TEST_MODE.set(Some(Mode::Legacy));
        let view_expected = sql(&mut session, &through_view);
        TEST_MODE.set(Some(Mode::Vector));
        TEST_METRICS.set(TestMetrics::default());
        assert_eq!(sql(&mut session, &through_view).rows, view_expected.rows);
        assert_eq!(TEST_METRICS.get(), TestMetrics::default());
        sql(
            &mut session,
            "INSERT INTO source_rows VALUES (NULL, 200.00, 0.00, '1996-01-01')",
        );
        TEST_MODE.set(Some(Mode::Legacy));
        assert!(sql(&mut session, statement).rows.is_empty());
        TEST_MODE.set(Some(Mode::Vector));
        assert!(sql(&mut session, statement).rows.is_empty());
        assert_eq!(TEST_METRICS.get().join_rows, TEST_METRICS.get().spool_rows);
        sql(&mut session, "DROP TABLE sellers");
        TEST_METRICS.set(TestMetrics::default());
        assert_eq!(
            session.execute(statement, &[], false).unwrap_err().code,
            1146
        );
        assert_eq!(TEST_METRICS.get(), TestMetrics::default());
        TEST_MODE.set(None);
    }

    #[test]
    fn w4_p1c3_inner_binding_tracks_instances_and_rejects_unbound_names() {
        use sqlparser::ast::{Expr, SetExpr, Statement};
        let Statement::Query(query) =
            crate::sql::parse("SELECT a.id = b.id, b.id = c.id FROM t AS a, t AS b, t AS c")
                .unwrap()
        else {
            panic!("expected query");
        };
        let SetExpr::Select(select) = *query.body else {
            panic!("expected select");
        };
        let mut relation_schema = super::schema(vec![crate::types::Kind::Int]);
        relation_schema.fields[0].name = "id".into();
        let inputs = select
            .from
            .iter()
            .map(|source| (source.relation.clone(), relation_schema.clone()))
            .collect::<Vec<_>>();
        let mut expressions = select
            .projection
            .iter()
            .map(|item| match item {
                sqlparser::ast::SelectItem::UnnamedExpr(expr) => expr.clone(),
                _ => panic!("expected expression"),
            })
            .collect::<Vec<_>>();
        let ranges = crate::join::bind_inner_slots(&inputs, &mut expressions).unwrap();
        assert_eq!(ranges, vec![0..1, 1..2, 2..3]);
        assert_eq!(expressions[0].to_string(), "__mors_join_0 = __mors_join_1");
        assert_eq!(expressions[1].to_string(), "__mors_join_1 = __mors_join_2");
        let mut ambiguous = [Expr::Identifier(sqlparser::ast::Ident::new("id"))];
        assert!(crate::join::bind_inner_slots(&inputs, &mut ambiguous).is_err());
        let mut forged = [Expr::Identifier(sqlparser::ast::Ident::new(
            "__mors_join_0",
        ))];
        assert!(crate::join::bind_inner_slots(&inputs, &mut forged).is_err());
        let mut repeated = inputs.clone();
        repeated[1].0 = repeated[0].0.clone();
        assert!(crate::join::bind_inner_slots(&repeated, &mut []).is_err());
    }

    #[test]
    fn w4_p1c3_unsupported_derived_sql_records_legacy_only_on_execute() {
        let engine = Engine::open_column_candidate(&test_path("derived-route")).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut session = engine.session();
        sql(&mut session, "CREATE TABLE t (id INT PRIMARY KEY)");
        sql(&mut session, "INSERT INTO t VALUES (1)");
        let statement = "SELECT id FROM (SELECT id FROM t) AS d";
        TEST_MODE.set(Some(Mode::Vector));
        LAST_ROUTE.set(None);
        let prepared = session.execute(statement, &[], true).unwrap();
        assert!(prepared.rows.is_empty());
        assert_eq!(LAST_ROUTE.get(), None);
        let reply = sql(&mut session, statement);
        assert_eq!(reply.rows, vec![vec![Cell::Int(1)]]);
        assert_eq!(LAST_ROUTE.get(), Some(Mode::Legacy));
        TEST_MODE.set(None);
    }

    #[test]
    fn w4_p1c3_q9_dual_route_on_synthetic_relations() {
        use crate::rocks::ReadableDatabase;
        use crate::storage::{
            View,
            column_layout::{SealBudget, try_auto_seal_table},
        };
        use std::sync::atomic::Ordering;

        let engine = Engine::open_column_candidate(&test_path("q9-both")).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut session = engine.session();
        for ddl in [
            "CREATE TABLE part (p_partkey INT, p_name VARCHAR(55))",
            "CREATE TABLE supplier (s_suppkey INT, s_nationkey INT)",
            "CREATE TABLE lineitem (l_suppkey INT, l_partkey INT, l_orderkey INT, l_extendedprice DECIMAL(15,2), l_discount DECIMAL(15,2), l_quantity DECIMAL(15,2), id INT PRIMARY KEY)",
            "CREATE TABLE partsupp (ps_suppkey INT, ps_partkey INT, ps_supplycost DECIMAL(15,2))",
            "CREATE TABLE orders (o_orderkey INT PRIMARY KEY, o_orderdate DATE)",
            "CREATE TABLE nation (n_nationkey INT PRIMARY KEY, n_name VARCHAR(25))",
        ] {
            sql(&mut session, ddl);
        }
        let statement = "SELECT nation, o_year, SUM(amount) AS sum_profit FROM \
            (SELECT n_name AS nation, EXTRACT(YEAR FROM o_orderdate) AS o_year, \
             l_extendedprice * (1 - l_discount) - ps_supplycost * l_quantity AS amount \
             FROM part, supplier, lineitem, partsupp, orders, nation \
             WHERE s_suppkey = l_suppkey AND ps_suppkey = l_suppkey \
             AND ps_partkey = l_partkey AND p_partkey = l_partkey \
             AND o_orderkey = l_orderkey AND s_nationkey = n_nationkey \
             AND p_name LIKE '%pink%') AS profit \
             GROUP BY nation, o_year ORDER BY nation, o_year DESC";
        TEST_MODE.set(Some(Mode::Legacy));
        LAST_ROUTE.set(None);
        let empty = sql(&mut session, statement);
        assert!(empty.rows.is_empty());
        assert_eq!(LAST_ROUTE.get(), Some(Mode::Legacy));
        for insert in [
            "INSERT INTO part VALUES (1, 'hot pink'), (1, 'pink'), (2, 'black'), (3, NULL)",
            "INSERT INTO supplier VALUES (9, 4), (9, 4), (11, 99)",
            "INSERT INTO partsupp VALUES (9, 1, 3.00), (9, 2, 99.00), (9, 3, 99.00), (11, 1, 3.00)",
            "INSERT INTO lineitem VALUES (9, 1, 5, 20.00, 0.10, 2.00, 1), (9, 1, 5, 20.00, 0.10, 2.00, 2), (9, 1, 6, NULL, 0.10, 2.00, 3), (9, 2, 5, 20.00, 0.10, 2.00, 4), (9, NULL, 5, 20.00, 0.10, 2.00, 5), (9, 1, 99, 20.00, 0.10, 2.00, 6), (11, 1, 5, 20.00, 0.10, 2.00, 7)",
            "INSERT INTO orders VALUES (5, '2003-01-01'), (6, NULL)",
            "INSERT INTO nation VALUES (4, 'NZ')",
        ] {
            sql(&mut session, insert);
        }
        let db = engine.test_db();
        let line_schema = {
            let snapshot = db.begin_read().unwrap();
            let view = View::Read(&snapshot, 0, None);
            let _access = view.column_access();
            view.schema("default.lineitem").unwrap()
        };
        assert!(
            try_auto_seal_table(
                db,
                0,
                line_schema.id.unwrap(),
                &line_schema.primary,
                1,
                16 * 1024 * 1024,
                SealBudget {
                    max_rows: 1,
                    max_bytes: 16 * 1024 * 1024,
                    max_blocks: 1
                },
            )
            .unwrap()
            .is_some()
        );

        let legacy = sql(&mut session, statement);
        assert_eq!(legacy.rows.len(), 2);
        assert_eq!(
            legacy.rows[0],
            [
                Cell::Text("NZ".into()),
                Cell::Int(2003),
                Cell::Decimal("96.0000".into())
            ]
        );
        assert_eq!(
            legacy.rows[1],
            [Cell::Text("NZ".into()), Cell::Null, Cell::Null]
        );
        crate::join::DENY_STATS_READ.set(true);
        let prepared = session.execute(statement, &[], true).unwrap();
        assert!(prepared.rows.is_empty());
        assert_eq!(
            serde_json::to_value(&prepared.columns).unwrap(),
            serde_json::to_value(&legacy.columns).unwrap()
        );
        TEST_MODE.set(Some(Mode::Vector));
        LAST_ROUTE.set(None);
        let parent = Budget::new(128 * 1024 * 1024);
        route::TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = Some(parent.clone()));
        let vector = sql(&mut session, statement);
        assert_eq!(LAST_ROUTE.get(), Some(Mode::Vector));
        assert!(super::grouped_join::TEST_SMALL_ORDER.get());
        assert_eq!(vector.rows, legacy.rows);
        assert_eq!(
            serde_json::to_value(vector.columns).unwrap(),
            serde_json::to_value(legacy.columns).unwrap()
        );
        assert!(parent.peak() > 0);
        assert_eq!(parent.used(), 0);
        crate::join::DENY_STATS_READ.set(false);
        super::grouped_join::TEST_ORDER_LIMIT.set(Some(0));
        assert_eq!(sql(&mut session, statement).rows, legacy.rows);
        assert!(!super::grouped_join::TEST_SMALL_ORDER.get());
        super::grouped_join::TEST_ORDER_LIMIT.set(None);
        // Seven fact rows with at most two matches per key on each build
        // side fit 28 contributions, although the product of table sizes does not.
        super::grouped_join::TEST_MATCH_LIMIT.set(Some(28));
        assert_eq!(sql(&mut session, statement).rows, legacy.rows);
        assert!(super::grouped_join::TEST_SMALL_ORDER.get());
        super::grouped_join::TEST_MATCH_LIMIT.set(Some(27));
        assert_eq!(sql(&mut session, statement).rows, legacy.rows);
        assert!(!super::grouped_join::TEST_SMALL_ORDER.get());
        super::grouped_join::TEST_MATCH_LIMIT.set(None);

        // A synthetic legacy DATE can exist in stored rows although current
        // SQL assignment rejects it. Its YEAR error must remain unreachable
        // until both the order and nation join predicates match.
        {
            use crate::object_ids::{ColumnIdKind, reserve_column_ids};
            use crate::storage::{column_format, column_layout, column_mvcc};
            let snapshot = db.begin_read().unwrap();
            let view = View::Read(&snapshot, 0, None);
            let _access = view.column_access();
            let schema = view.schema("default.orders").unwrap();
            let row_id = *reserve_column_ids(db, ColumnIdKind::Row, 1)
                .unwrap()
                .start();
            let txn_id = *reserve_column_ids(db, ColumnIdKind::Transaction, 1)
                .unwrap()
                .start();
            let sort_key =
                column_format::sort_key_field(&schema.fields[0].kind, &Cell::Int(77)).unwrap();
            let publisher = column_mvcc::Publisher::open(db).unwrap();
            let outcome = publisher.publish(txn_id, None, None, |tx, seq| {
                column_layout::commit_row(
                    tx,
                    0,
                    schema.id.unwrap(),
                    schema.primary_id,
                    seq,
                    column_layout::RowMutation {
                        row_id,
                        expected: None,
                        sort_key,
                        row: Some(vec![Cell::Int(77), Cell::Date("0000-00-00".into())]),
                    },
                )
            });
            assert!(matches!(outcome, column_mvcc::CommitOutcome::Committed(_)));
        }
        assert_eq!(sql(&mut session, statement).rows, legacy.rows);
        assert!(
            sql(&mut session, &statement.replace("%pink%", "%absent%"))
                .rows
                .is_empty()
        );
        sql(
            &mut session,
            "INSERT INTO lineitem VALUES (11, 1, 77, 20.00, 0.10, 2.00, 101)",
        );
        assert_eq!(sql(&mut session, statement).rows, legacy.rows);
        sql(&mut session, "DELETE FROM lineitem WHERE id = 101");
        sql(
            &mut session,
            "INSERT INTO lineitem VALUES (9, 1, 77, 20.00, 0.10, 2.00, 100)",
        );
        TEST_MODE.set(Some(Mode::Legacy));
        let expected = session.execute(statement, &[], false).unwrap_err();
        TEST_MODE.set(Some(Mode::Vector));
        let actual = session.execute(statement, &[], false).unwrap_err();
        assert!(super::grouped_join::TEST_SMALL_ORDER.get());
        assert_eq!(
            (actual.code, actual.state, actual.message),
            (expected.code, expected.state, expected.message)
        );
        sql(&mut session, "DELETE FROM lineitem WHERE id = 100");
        assert_eq!(sql(&mut session, statement).rows, legacy.rows);

        let alternate = statement
            .replace("%pink%", "%hot%")
            .replace("1 - l_discount", "2 - l_discount");
        TEST_MODE.set(Some(Mode::Legacy));
        let alternate_legacy = sql(&mut session, &alternate);
        TEST_MODE.set(Some(Mode::Vector));
        LAST_ROUTE.set(None);
        assert_eq!(sql(&mut session, &alternate).rows, alternate_legacy.rows);
        assert_eq!(LAST_ROUTE.get(), Some(Mode::Vector));

        for predicate in ["ps_partkey = l_partkey AND ", "p_partkey = l_partkey AND "] {
            let missing = statement.replace(predicate, "");
            LAST_ROUTE.set(None);
            crate::join::DENY_STATS_READ.set(true);
            assert_eq!(
                session.execute(&missing, &[], false).unwrap_err().code,
                1235
            );
            crate::join::DENY_STATS_READ.set(false);
            assert_eq!(LAST_ROUTE.get(), None);
        }
        let cancel = session.cancel.clone();
        crate::join::DENY_STATS_READ.set(true);
        cancel.store(true, Ordering::Release);
        assert_eq!(
            session.execute(statement, &[], false).unwrap_err().code,
            1317
        );
        cancel.store(false, Ordering::Release);
        crate::join::DENY_STATS_READ.set(false);
        route::TEST_READ_HOOK.with(|slot| {
            let cancel = cancel.clone();
            *slot.borrow_mut() = Some(Box::new(move |_| cancel.store(true, Ordering::Release)));
        });
        LAST_ROUTE.set(None);
        assert_eq!(
            session.execute(statement, &[], false).unwrap_err().code,
            1317
        );
        assert_eq!(LAST_ROUTE.get(), Some(Mode::Vector));
        assert_eq!(parent.used(), 0);
        route::TEST_READ_HOOK.with(|slot| *slot.borrow_mut() = None);
        cancel.store(false, Ordering::Release);
        route::TEST_READ_ERROR.set(true);
        LAST_ROUTE.set(None);
        let error = session.execute(statement, &[], false).unwrap_err();
        assert_eq!(
            (error.code, error.message.as_str()),
            (1205, "injected scan I/O failure")
        );
        assert_eq!(LAST_ROUTE.get(), Some(Mode::Vector));
        assert_eq!(parent.used(), 0);
        route::TEST_READ_ERROR.set(false);

        let small = Budget::new(256);
        route::TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = Some(small.clone()));
        LAST_ROUTE.set(None);
        assert_eq!(
            session.execute(statement, &[], false).unwrap_err().code,
            1037
        );
        assert_eq!(LAST_ROUTE.get(), Some(Mode::Vector));
        assert_eq!(small.used(), 0);
        route::TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = None);

        sql(&mut session, "CREATE ROLE profit_reader");
        sql(
            &mut session,
            "CREATE USER profit_user IDENTIFIED BY 'synthetic' DEFAULT ROLE profit_reader",
        );
        for table in ["part", "supplier", "lineitem", "partsupp", "orders"] {
            sql(
                &mut session,
                &format!("GRANT SELECT ON TABLE default.{table} TO profit_reader"),
            );
        }
        let identity = engine
            .internal_account_user("sys", "profit_user", None)
            .unwrap()
            .unwrap()
            .session;
        let mut reader = engine.session_for_user(identity).unwrap();
        LAST_ROUTE.set(None);
        crate::join::DENY_STATS_READ.set(true);
        assert_eq!(
            reader.execute(statement, &[], false).unwrap_err().code,
            20101
        );
        crate::join::DENY_STATS_READ.set(false);
        assert_eq!(LAST_ROUTE.get(), None);
        sql(
            &mut session,
            "GRANT SELECT ON TABLE default.nation TO profit_reader",
        );
        assert_eq!(sql(&mut reader, statement).rows, legacy.rows);
        assert_eq!(LAST_ROUTE.get(), Some(Mode::Vector));
        for start in (1000..5100).step_by(500) {
            let values = (start..(start + 500).min(5100))
                .map(|id| format!("({id}, '2000-01-01')"))
                .collect::<Vec<_>>()
                .join(",");
            sql(&mut session, &format!("INSERT INTO orders VALUES {values}"));
        }
        assert_eq!(sql(&mut session, statement).rows, legacy.rows);
        assert!(!super::grouped_join::TEST_SMALL_ORDER.get());
        TEST_MODE.set(None);
    }

    #[test]
    fn w4_p1c3_prepare_comma_metadata_and_explain_sampling() {
        let engine = Engine::open_column_candidate(&test_path("prepare-comma")).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut session = engine.session();
        for statement in [
            "CREATE TABLE a (id INT, av DECIMAL(15,2))",
            "CREATE TABLE b (id INT, bv VARCHAR(20))",
            "CREATE TABLE c (id INT, cv DATE)",
            "INSERT INTO a VALUES (1, 2.50)",
            "INSERT INTO b VALUES (1, 'x')",
            "INSERT INTO c VALUES (1, '2001-01-01')",
        ] {
            sql(&mut session, statement);
        }
        let query = "SELECT x.av AS amount, y.bv AS label, z.cv AS day FROM a x, b y, c z WHERE x.id=y.id AND y.id=z.id";
        let executed = sql(&mut session, query);
        crate::join::DENY_STATS_READ.set(true);
        let prepared = session.execute(query, &[], true).unwrap();
        assert_eq!(
            serde_json::to_value(prepared.columns).unwrap(),
            serde_json::to_value(executed.columns).unwrap()
        );
        assert!(
            session
                .execute(
                    "SELECT id FROM a x, b y, c z WHERE x.id=y.id AND y.id=z.id",
                    &[],
                    true
                )
                .is_err()
        );
        assert_eq!(
            session
                .execute(&format!("EXPLAIN {query}"), &[], false)
                .unwrap_err()
                .code,
            1037
        );
        crate::join::DENY_STATS_READ.set(false);
    }

    #[test]
    fn w4_p1c3_small_orders_avoid_detail_build_budget() {
        let engine = Engine::open_column_candidate(&test_path("small-orders")).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut session = engine.session();
        for statement in [
            "CREATE TABLE part (p_partkey INT, p_name VARCHAR(55))",
            "CREATE TABLE supplier (s_suppkey INT, s_nationkey INT)",
            "CREATE TABLE lineitem (l_suppkey INT, l_partkey INT, l_orderkey INT, l_extendedprice DECIMAL(15,2), l_discount DECIMAL(15,2), l_quantity DECIMAL(15,2), id INT PRIMARY KEY)",
            "CREATE TABLE partsupp (ps_suppkey INT, ps_partkey INT, ps_supplycost DECIMAL(15,2))",
            "CREATE TABLE orders (o_orderkey INT PRIMARY KEY, o_orderdate DATE)",
            "CREATE TABLE nation (n_nationkey INT PRIMARY KEY, n_name VARCHAR(25))",
            "INSERT INTO part VALUES (1, 'pink')",
            "INSERT INTO supplier VALUES (9, 4)",
            "INSERT INTO partsupp VALUES (9, 1, 3.00)",
            "INSERT INTO orders VALUES (5, '2003-01-01')",
            "INSERT INTO nation VALUES (4, 'NZ')",
        ] {
            sql(&mut session, statement);
        }
        for start in (0..40_000).step_by(500) {
            let values = (start..start + 500)
                .map(|id| {
                    format!(
                        "(9, 1, {}, 20.00, 0.10, 2.00, {id})",
                        if id == 0 { 5 } else { id + 100 }
                    )
                })
                .collect::<Vec<_>>()
                .join(",");
            sql(
                &mut session,
                &format!("INSERT INTO lineitem VALUES {values}"),
            );
        }
        let statement = "SELECT nation, o_year, SUM(amount) AS sum_profit FROM \
            (SELECT n_name AS nation, EXTRACT(YEAR FROM o_orderdate) AS o_year, \
             l_extendedprice * (1 - l_discount) - ps_supplycost * l_quantity AS amount \
             FROM part, supplier, lineitem, partsupp, orders, nation \
             WHERE s_suppkey = l_suppkey AND ps_suppkey = l_suppkey \
             AND ps_partkey = l_partkey AND p_partkey = l_partkey \
             AND o_orderkey = l_orderkey AND s_nationkey = n_nationkey \
             AND p_name LIKE '%pink%') AS profit \
             GROUP BY nation, o_year ORDER BY nation, o_year DESC";
        let metadata = session.execute(statement, &[], true).unwrap().columns;
        TEST_MODE.set(Some(Mode::Vector));
        let parent = Budget::new(4 * 1024 * 1024);
        route::TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = Some(parent.clone()));
        super::grouped_join::TEST_ORDER_LIMIT.set(Some(0));
        let error = session.execute(statement, &[], false).unwrap_err();
        assert_eq!(
            error.code, 1037,
            "detail build must exceed this test budget"
        );
        assert_eq!(LAST_ROUTE.get(), Some(Mode::Vector));
        assert_eq!(parent.used(), 0);
        super::grouped_join::TEST_ORDER_LIMIT.set(None);
        let result = sql(&mut session, statement);
        assert!(super::grouped_join::TEST_SMALL_ORDER.get());
        assert_eq!(
            result.rows,
            vec![vec![
                Cell::Text("NZ".into()),
                Cell::Int(2003),
                Cell::Decimal("12.0000".into())
            ]]
        );
        assert_eq!(
            serde_json::to_value(result.columns).unwrap(),
            serde_json::to_value(metadata).unwrap()
        );
        assert_eq!(parent.used(), 0);
        route::TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = None);
        TEST_MODE.set(None);
    }

    #[test]
    fn w4_p1b3_shared_budget_limits_concurrent_sql_reads() {
        use crate::rocks::ReadableDatabase;
        use crate::storage::{
            View,
            column_layout::{SealBudget, try_auto_seal_table},
        };
        use std::sync::{Arc, Condvar, Mutex, atomic::Ordering};
        use std::time::Duration;
        let engine = Engine::open_column_candidate(&test_path("shared-budget")).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut setup = engine.session();
        sql(
            &mut setup,
            "CREATE TABLE sales (id INT PRIMARY KEY, amount DECIMAL(30,2), factor DECIMAL(10,2))",
        );
        sql(&mut setup, "INSERT INTO sales VALUES (1, 10, 2)");
        let db = engine.test_db();
        let snapshot = db.begin_read().unwrap();
        let view = View::Read(&snapshot, 0, None);
        let access = view.column_access();
        let schema = view.schema("default.sales").unwrap();
        drop(access);
        drop(snapshot);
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
                    max_blocks: 1
                }
            )
            .unwrap()
            .is_some()
        );
        let parent = Budget::new(7 * 1024 * 1024);
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let first = engine.session();
        let first_cancel = first.cancel.clone();
        let second = engine.session();
        std::thread::scope(|scope| {
            for (id, mut session) in [(0, first), (1, second)] {
                let parent = parent.clone();
                let gate = gate.clone();
                let entered = entered_tx.clone();
                let done = done_tx.clone();
                scope.spawn(move || {
                    route::TEST_MODE.set(Some(route::Mode::Vector));
                    route::TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = Some(parent));
                    let once = std::cell::Cell::new(false);
                    route::TEST_READ_HOOK.with(|slot| {
                        *slot.borrow_mut() = Some(Box::new(move |used| {
                            if used > 2 * 1024 * 1024 && !once.replace(true) {
                                entered.send(id).unwrap();
                                let (lock, ready) = &*gate;
                                let mut release = lock.lock().unwrap();
                                while !*release {
                                    release = ready.wait(release).unwrap();
                                }
                            }
                        }))
                    });
                    let result = session.execute(
                        "SELECT SUM(amount * factor) FROM sales WHERE amount > 0",
                        &[],
                        false,
                    );
                    route::TEST_READ_HOOK.with(|slot| *slot.borrow_mut() = None);
                    route::TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = None);
                    done.send((id, result.map(|_| ()))).unwrap();
                });
            }
            let arrived_a = entered_rx.recv_timeout(Duration::from_secs(60));
            let arrived_b = entered_rx.recv_timeout(Duration::from_secs(60));
            let mut third = engine.session();
            route::TEST_MODE.set(Some(route::Mode::Vector));
            route::TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = Some(parent.clone()));
            let rejected = third.execute(
                "SELECT SUM(amount * factor) FROM sales WHERE amount > 0",
                &[],
                false,
            );
            route::TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = None);
            route::TEST_MODE.set(None);
            let peak = parent.used();
            first_cancel.store(true, Ordering::Release);
            engine.cancel(&first_cancel);
            let (lock, ready) = &*gate;
            *lock.lock().unwrap() = true;
            ready.notify_all();
            let first_result = done_rx.recv_timeout(Duration::from_secs(60)).unwrap();
            let second_result = done_rx.recv_timeout(Duration::from_secs(60)).unwrap();
            assert!(
                arrived_a.is_ok() && arrived_b.is_ok(),
                "both SQL scans must reach cold read"
            );
            assert!(peak <= 7 * 1024 * 1024);
            assert_eq!(rejected.unwrap_err().code, 1037);
            for (id, result) in [first_result, second_result] {
                if id == 0 {
                    assert_eq!(result.unwrap_err().code, 1317);
                } else {
                    result.unwrap();
                }
            }
        });
        assert_eq!(parent.used(), 0);
    }

    #[test]
    fn w4_p1b3_variable_projection_is_not_a_column() {
        let engine = Engine::open_column_candidate(&test_path("variable-projection")).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut session = engine.session();
        sql(
            &mut session,
            "CREATE TABLE sales (id INT PRIMARY KEY, `@amount` DECIMAL(10,0), factor DECIMAL(10,0), eligible INT)",
        );
        sql(&mut session, "INSERT INTO sales VALUES (1, 40, 2, 1)");
        sql(&mut session, "SET @amount = 1");
        for expr in ["@amount * factor", "factor * @amount"] {
            let statement = format!("SELECT SUM({expr}) FROM sales WHERE eligible > 0");
            TEST_MODE.set(Some(Mode::Legacy));
            let expected = sql(&mut session, &statement).rows;
            assert_eq!(expected, vec![vec![Cell::Float(2.0)]]);
            TEST_MODE.set(Some(Mode::Auto));
            LAST_ROUTE.set(None);
            assert_eq!(sql(&mut session, &statement).rows, expected);
            assert_eq!(LAST_ROUTE.get(), Some(Mode::Legacy));
            TEST_MODE.set(Some(Mode::Vector));
            assert_eq!(
                session.execute(&statement, &[], false).unwrap_err().code,
                1235
            );
        }
        TEST_MODE.set(Some(Mode::Vector));
        for expr in ["`@amount` * factor", "factor * `@amount`"] {
            LAST_ROUTE.set(None);
            let statement = format!("SELECT SUM({expr}) FROM sales WHERE eligible > 0");
            assert_eq!(
                sql(&mut session, &statement).rows,
                vec![vec![Cell::Decimal("80".into())]]
            );
            assert_eq!(LAST_ROUTE.get(), Some(Mode::Vector));
        }
        TEST_MODE.set(None);
    }

    #[test]
    fn w4_p1b3_primary_prefix_keeps_lookup() {
        let engine = Engine::open_column_candidate(&test_path("primary-prefix")).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut session = engine.session();
        sql(
            &mut session,
            "CREATE TABLE sales (k INT, id INT, amount DECIMAL(10,2), factor DECIMAL(4,2), PRIMARY KEY(k,id))",
        );
        sql(
            &mut session,
            "INSERT INTO sales VALUES (7, 1, 10, 0.25), (8, 2, 40, 0.25)",
        );
        let statement = "SELECT SUM(amount * factor) FROM sales WHERE k = 7";
        TEST_MODE.set(Some(Mode::Auto));
        LAST_ROUTE.set(None);
        crate::query::PRIMARY_PREFIX_LOOKUPS.set(0);
        assert_eq!(
            sql(&mut session, statement).rows,
            vec![vec![Cell::Decimal("2.5000".into())]]
        );
        assert_eq!(LAST_ROUTE.get(), Some(Mode::Legacy));
        assert!(crate::query::PRIMARY_PREFIX_LOOKUPS.get() > 0);
        TEST_MODE.set(Some(Mode::Vector));
        assert_eq!(
            session.execute(statement, &[], false).unwrap_err().code,
            1235
        );
        TEST_MODE.set(None);
    }

    #[test]
    fn w4_p1b3_wide_scale_predicate_uses_exact_comparison() {
        let engine = Engine::open_column_candidate(&test_path("wide-scale")).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut session = engine.session();
        sql(
            &mut session,
            "CREATE TABLE sales (id INT PRIMARY KEY, amount DECIMAL(10,2), factor DECIMAL(4,2), quantity DECIMAL(15,2))",
        );
        sql(
            &mut session,
            "INSERT INTO sales VALUES (1, 10, 0.25, 1), (2, 20, 0.25, 0)",
        );
        let statement = "SELECT SUM(amount * factor) FROM sales WHERE quantity > 0.0000000000000000000000000000000000001";
        TEST_MODE.set(Some(Mode::Legacy));
        let expected = sql(&mut session, statement).rows;
        assert_eq!(expected, vec![vec![Cell::Decimal("2.5000".into())]]);
        TEST_MODE.set(Some(Mode::Vector));
        LAST_ROUTE.set(None);
        assert_eq!(sql(&mut session, statement).rows, expected);
        assert_eq!(LAST_ROUTE.get(), Some(Mode::Vector));
        TEST_MODE.set(None);
    }

    #[test]
    fn w4_p1b3_same_view_and_authorization() {
        let engine = Engine::open_column_candidate(&test_path("views")).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut writer = engine.session();
        sql(
            &mut writer,
            "CREATE TABLE sales (id INT PRIMARY KEY, amount DECIMAL(10,2), discount DECIMAL(4,2), eligible INT)",
        );
        sql(&mut writer, "INSERT INTO sales VALUES (1, 10, 0.25, 1)");
        sql(
            &mut writer,
            "CREATE SNAPSHOT initial FOR TABLE default sales",
        );
        sql(&mut writer, "CREATE ROLE restricted");
        sql(
            &mut writer,
            "CREATE USER denied IDENTIFIED BY 'synthetic' DEFAULT ROLE restricted",
        );
        let identity = engine
            .internal_account_user("sys", "denied", None)
            .unwrap()
            .unwrap()
            .session;
        let mut denied = engine.session_for_user(identity).unwrap();

        let mut rr = engine.session();
        let mut rc = engine.session();
        let statement = "SELECT SUM(amount * discount) FROM sales WHERE eligible > 0";
        TEST_MODE.set(Some(Mode::Vector));
        sql(
            &mut rr,
            "SET SESSION transaction_isolation='REPEATABLE-READ'",
        );
        sql(
            &mut rc,
            "SET SESSION transaction_isolation='READ-COMMITTED'",
        );
        sql(&mut rr, "BEGIN");
        sql(&mut rc, "BEGIN");
        let read = |session: &mut Session, expected, route| {
            LAST_ROUTE.set(None);
            assert_eq!(
                sql(session, statement).rows,
                vec![vec![Cell::Decimal(expected)]]
            );
            assert_eq!(LAST_ROUTE.get(), Some(route));
        };
        read(&mut rr, "2.5000".into(), Mode::Vector);
        read(&mut rc, "2.5000".into(), Mode::Legacy);

        sql(&mut writer, "INSERT INTO sales VALUES (2, 20, 0.25, 1)");
        read(&mut rr, "2.5000".into(), Mode::Vector);
        read(&mut rc, "7.5000".into(), Mode::Legacy);

        sql(
            &mut writer,
            "SET SESSION transaction_isolation='READ-COMMITTED'",
        );
        sql(&mut writer, "BEGIN");
        sql(&mut writer, "INSERT INTO sales VALUES (3, 40, 0.25, 1)");
        read(&mut writer, "17.5000".into(), Mode::Legacy);
        read(&mut rc, "7.5000".into(), Mode::Legacy);
        sql(&mut writer, "ROLLBACK");
        sql(&mut rr, "ROLLBACK");
        sql(&mut rc, "ROLLBACK");

        LAST_ROUTE.set(None);
        assert_eq!(
            sql(
                &mut writer,
                "SELECT SUM(amount * discount) FROM sales {snapshot='initial'} WHERE eligible > 0",
            )
            .rows,
            vec![vec![Cell::Decimal("2.5000".into())]]
        );
        assert_eq!(LAST_ROUTE.get(), None);

        let peers = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            for _ in 0..2 {
                scope.spawn(|| {
                    let mut session = engine.session();
                    TEST_MODE.set(Some(Mode::Vector));
                    peers.wait();
                    read(&mut session, "7.5000".into(), Mode::Vector);
                });
            }
        });

        LAST_ROUTE.set(None);
        assert_eq!(
            denied.execute(statement, &[], false).unwrap_err().code,
            20101
        );
        assert_eq!(LAST_ROUTE.get(), None);

        sql(
            &mut writer,
            "PREPARE product_sum FROM 'SELECT SUM(amount * discount) FROM sales WHERE eligible > ?'",
        );
        sql(&mut writer, "SET @minimum = 0");
        LAST_ROUTE.set(None);
        assert_eq!(
            sql(&mut writer, "EXECUTE product_sum USING @minimum").rows,
            vec![vec![Cell::Decimal("7.5000".into())]]
        );
        assert_eq!(LAST_ROUTE.get(), Some(Mode::Vector));
        TEST_MODE.set(None);
    }

    #[test]
    fn w4_p1b3_first_projection_or_sum_error_matches_legacy() {
        let engine = Engine::open_column_candidate(&test_path("first-error")).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut session = engine.session();
        sql(
            &mut session,
            "CREATE TABLE sales (id INT PRIMARY KEY, amount DECIMAL(38,0), multiplier DECIMAL(1,0), eligible INT)",
        );
        let almost_max = "90000000000000000000000000000000000000";
        sql(
            &mut session,
            &format!(
                "INSERT INTO sales VALUES (1, {almost_max}, 1, 1), (2, {almost_max}, 1, 1), (3, {almost_max}, 3, 1)"
            ),
        );
        let statement = "SELECT SUM(amount * multiplier) FROM sales WHERE eligible > 0";
        let error = |session: &mut Session, mode, statement: &str| {
            TEST_MODE.set(Some(mode));
            LAST_ROUTE.set(None);
            let err = session.execute(statement, &[], false).unwrap_err();
            assert_eq!(LAST_ROUTE.get(), Some(mode));
            (err.code, err.state, err.message)
        };
        let sum_legacy = error(&mut session, Mode::Legacy, statement);
        let sum_vector = error(&mut session, Mode::Vector, statement);
        assert_eq!(sum_legacy, sum_vector);
        sql(&mut session, "DELETE FROM sales WHERE id = 2");
        let product_legacy = error(&mut session, Mode::Legacy, statement);
        let product_vector = error(&mut session, Mode::Vector, statement);
        assert_eq!(product_legacy, product_vector);
        assert_ne!(product_legacy, sum_legacy);
        TEST_MODE.set(None);
    }
}
