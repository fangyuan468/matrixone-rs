use crate::batch::{
    ChunkVector, DataBatch, DataChunk, SelectionVector, SlotId, TypedScalar, lease::Budget,
};
use crate::types::{Cell, Field, Kind, Schema};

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
    let ChunkVector::Flat(flat) = &c.columns[0] else {
        panic!()
    };
    let slice = flat.slice(62, 67).unwrap();
    for i in 0..67 {
        assert_eq!(slice.value(i).unwrap().into_cell(), rows[i + 62][0]);
    }
    assert!(flat.slice(129, 2).is_err());
    c.select(SelectionVector::Indices(vec![128, 64, 63, 64, 1]))
        .unwrap();
    c.select(SelectionVector::Indices(vec![3, 0, 2])).unwrap();
    for (i, row) in [64, 128, 63].iter().enumerate() {
        assert_eq!(c.value(SlotId(0), i).unwrap().into_cell(), rows[*row][0]);
    }
    assert!(c.select(SelectionVector::Indices(vec![3])).is_err());
    assert!(
        c.select(SelectionVector::Range {
            start: u32::MAX,
            len: 2
        })
        .is_err()
    );
    assert_eq!(c.selected.len(), 3);
    c.selected = SelectionVector::Range {
        start: u32::MAX,
        len: 2,
    };
    assert!(c.value(SlotId(0), 1).is_err());
    assert_eq!(Flow::Continue, Flow::Continue);
    assert_ne!(Flow::Continue, Flow::Stop);
}
#[test]
fn w4_p1a_dictionary_and_null() {
    let budget = Budget::new(100_000);
    let rows = vec![vec![Cell::Int(1)], vec![Cell::Null], vec![Cell::Int(3)]];
    let mut c = chunk(&rows, vec![Kind::Int], &budget);
    let ChunkVector::Flat(flat) = &c.columns[0] else {
        panic!()
    };
    let child = flat.clone();
    c.columns = vec![
        ChunkVector::Dict {
            child,
            indices: SelectionVector::Indices(vec![2, 1, 2]),
        },
        ChunkVector::Const(TypedScalar {
            kind: Kind::Int,
            value: Cell::Null,
        }),
    ];
    let ChunkVector::Const(scalar) = &c.columns[1] else {
        panic!()
    };
    assert_eq!(scalar.kind, Kind::Int);
    c.select(SelectionVector::Indices(vec![1, 2, 0, 1]))
        .unwrap();
    for (i, expected) in [Cell::Null, Cell::Int(3), Cell::Int(3), Cell::Null]
        .iter()
        .enumerate()
    {
        assert_eq!(&c.value(SlotId(0), i).unwrap().into_cell(), expected);
        assert_eq!(c.value(SlotId(1), i).unwrap().into_cell(), Cell::Null);
    }
    if let ChunkVector::Dict { indices, .. } = &mut c.columns[0] {
        *indices = SelectionVector::Indices(vec![0, 1, 3]);
    }
    assert!(c.value(SlotId(0), 0).is_err());
}
#[test]
fn w4_p1a_empty_and_exact_values() {
    let budget = Budget::new(100_000);
    let mut empty = chunk(&[], vec![Kind::Int], &budget);
    assert_eq!(empty.physical_len, 0);
    assert_eq!(empty.selected.len(), 0);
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
    c.select(SelectionVector::Indices(vec![3, 1, 0, 2]))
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
    let ChunkVector::Flat(flat) = &c.columns[0] else {
        panic!()
    };
    let copy = flat.clone();
    let slice = flat.slice(0, 1).unwrap();
    assert_eq!(budget.used(), used);
    assert!(budget.reserve(10_000).is_err());
    assert_eq!(budget.used(), used);
    drop(c);
    drop(copy);
    assert_eq!(budget.used(), used);
    drop(slice);
    assert_eq!(budget.used(), 0);
    let tiny = Budget::new(1);
    let mut b = DataBatch::new_empty(&schema(vec![Kind::Int]), None).unwrap();
    b.push_projected_value(0, &Cell::Int(1)).unwrap();
    b.finish_projected_row();
    assert!(DataChunk::from_batch(b, tiny.reserve(1).unwrap()).is_err());
    assert_eq!(tiny.used(), 0);
}
