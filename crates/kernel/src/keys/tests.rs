use super::*;
use crate::batch::{DataBatch, RowRef};
use crate::types::{Field, Schema};

#[test]
fn exact_numeric_keys_follow_comparison() {
    let key = ComparisonKey::bind(&Kind::Int, &Kind::Uint64).unwrap();
    let decimal = ComparisonKey::bind(&Kind::Decimal(65, 4), &Kind::Uint64).unwrap();
    let pairs = [
        (Cell::Int(0), Cell::UInt(0)),
        (Cell::Int(-1), Cell::UInt(u64::MAX)),
        (Cell::Int(i64::MAX), Cell::UInt(i64::MAX as u64)),
    ];
    for (left, right) in pairs {
        assert_eq!(
            key.encode(&left).unwrap() == key.encode(&right).unwrap(),
            crate::expr::compare(&left, &right).unwrap().is_eq()
        );
    }
    let pairs = [
        (Cell::Decimal("-0.000".into()), Cell::UInt(0)),
        (
            Cell::Decimal("18446744073709551615.0000".into()),
            Cell::UInt(u64::MAX),
        ),
        (
            Cell::Decimal("12345678901234567890123456789012345678901234567890.0000".into()),
            Cell::Decimal("12345678901234567890123456789012345678901234567890.0".into()),
        ),
    ];
    for (left, right) in pairs {
        assert!(crate::expr::compare(&left, &right).unwrap().is_eq());
        assert!(decimal.encode(&left).unwrap() == decimal.encode(&right).unwrap());
    }
    let values = [
        Cell::Int(-1),
        Cell::Int(0),
        Cell::UInt(0),
        Cell::Decimal("-0.00".into()),
        Cell::Decimal("1.00".into()),
        Cell::UInt(1),
        Cell::UInt(u64::MAX),
        Cell::Decimal("12345678901234567890123456789012345678901234567890.00".into()),
    ];
    for left in &values {
        for right in &values {
            assert_eq!(
                decimal.encode(left).unwrap() == decimal.encode(right).unwrap(),
                crate::expr::compare(left, right).unwrap().is_eq()
            );
        }
    }
    assert!(ComparisonKey::bind(&Kind::Float, &Kind::Int).is_none());
    let signed = ComparisonKey::bind(&Kind::Int32, &Kind::Int).unwrap();
    assert!(signed.encode(&Cell::Int(-7)).unwrap() == signed.encode(&Cell::Int(-7)).unwrap());
}

#[test]
fn row_and_batch_composite_keys_agree_and_null_is_unmatchable() {
    let fields = vec![("i", Kind::Int), ("d", Kind::Decimal(20, 2))]
        .into_iter()
        .map(|(name, kind)| Field {
            origin_name: None,
            name: name.into(),
            kind,
            nullable: true,
            float_display: None,
            auto_increment: false,
            sequence_slot: None,
            default: None,
            on_update: None,
            comment: String::new(),
        })
        .collect();
    let schema = Schema {
        fields,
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
    };
    let keys = [
        ComparisonKey::bind(&Kind::Int, &Kind::Uint64).unwrap(),
        ComparisonKey::bind(&Kind::Decimal(20, 2), &Kind::Int).unwrap(),
    ];
    let mut batch = DataBatch::new_gather(&schema).unwrap();
    let rows = [
        vec![Cell::Int(3), Cell::Decimal("12.00".into())],
        vec![Cell::Null, Cell::Decimal("0.00".into())],
        vec![Cell::Int(1), Cell::Null],
    ];
    for row in &rows {
        for (column, value) in row.iter().enumerate() {
            batch.push_projected_value(column, value).unwrap();
        }
        batch.finish_projected_row();
    }
    let encoded_batch = ComparisonKey::encode_batch(&keys, &batch, &[0, 1]).unwrap();
    for (index, row) in rows.iter().enumerate() {
        let from_row = ComparisonKey::encode_row(&keys, RowRef::Cells(row), &[0, 1]).unwrap();
        let from_batch =
            ComparisonKey::encode_row(&keys, RowRef::Batch(batch.row(index)), &[0, 1]).unwrap();
        assert!(from_row == from_batch);
        assert!(from_row == encoded_batch[index]);
        assert_eq!(from_row.is_none(), index > 0);
    }
}
