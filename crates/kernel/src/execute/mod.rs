use crate::batch::{
    ChunkVector, DataBatch, DataChunk, SelectionVector, SlotId, TypedScalar, lease::Budget,
};
use crate::types::{Cell, Field, Kind, Schema};

mod aggregate;
mod expression;

#[derive(Debug, PartialEq)]
enum Flow {
    Continue,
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
