use crate::types::{Cell, Error, Kind, Result};

// SQL identifiers cannot contain the marker. The system tenant keeps existing
// keys, while every other tenant has a disjoint, fixed-width numeric prefix.
pub(crate) fn prefix(tenant: u64) -> String {
    if tenant == 0 {
        String::new()
    } else {
        format!("\x01{tenant:016x}/")
    }
}

pub(crate) fn tenant_key(tenant: u64, name: &str) -> String {
    format!("{}{name}", prefix(tenant))
}

// A typed equality key avoids string conversion collisions and groups both zeros.
// Input expression kinds are fixed by binding; mixed numeric coercion is not added here.
#[derive(Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum EqualityKey {
    Null,
    Int(i64),
    UInt(u64),
    Float(u64),
    Decimal(String),
    Date(String),
    DateTime(String),
    Timestamp(String),
    Time(i64),
    Text(String),
    Binary(Vec<u8>),
    DateDays(i32),
}
pub(crate) fn equality_key(value: &Cell) -> Result<EqualityKey> {
    Ok(match value {
        Cell::Null => EqualityKey::Null,
        Cell::Int(v) => EqualityKey::Int(*v),
        Cell::UInt(v) => EqualityKey::UInt(*v),
        Cell::Float(v) if v.is_finite() => {
            EqualityKey::Float(if *v == 0.0 { 0 } else { v.to_bits() })
        }
        Cell::Decimal(v) => EqualityKey::Decimal(v.clone()),
        Cell::Date(v) => EqualityKey::Date(v.clone()),
        Cell::DateTime(v) => EqualityKey::DateTime(v.clone()),
        Cell::Timestamp(v) => EqualityKey::Timestamp(v.clone()),
        Cell::Time(v) => EqualityKey::Time(*v),
        Cell::Text(v) => EqualityKey::Text(v.clone()),
        Cell::Binary(v) => EqualityKey::Binary(v.clone()),
        _ => return Err(Error::unsupported("aggregate key must be a finite scalar")),
    })
}

/// A comparison domain chosen once for both sides of an equality predicate.
#[derive(Clone, Debug)]
#[allow(dead_code)] // Consumed by the forthcoming correlated lookup operators.
pub(crate) enum ComparisonKey {
    Signed,
    Unsigned,
    ExactNumeric,
}

#[allow(dead_code)] // The row and batch paths must share the same bound domain.
impl ComparisonKey {
    pub(crate) fn bind(left: &Kind, right: &Kind) -> Option<Self> {
        if !(left.is_integer() || matches!(left, Kind::Decimal(..)))
            || !(right.is_integer() || matches!(right, Kind::Decimal(..)))
        {
            return None;
        }
        if left.is_integer() && right.is_integer() {
            match (matches!(left, Kind::Uint64), matches!(right, Kind::Uint64)) {
                (false, false) => return Some(Self::Signed),
                (true, true) => return Some(Self::Unsigned),
                _ => {}
            }
        }
        Some(Self::ExactNumeric)
    }

    pub(crate) fn encode(&self, value: &Cell) -> Result<Option<EqualityKey>> {
        if matches!(value, Cell::Null) {
            return Ok(None);
        }
        let key = match (self, value) {
            (Self::Signed, Cell::Int(value)) => EqualityKey::Int(*value),
            (Self::Unsigned, Cell::UInt(value)) => EqualityKey::UInt(*value),
            (Self::ExactNumeric, Cell::Int(_) | Cell::UInt(_) | Cell::Decimal(_)) => {
                EqualityKey::Decimal(crate::decimal::comparison_key(value)?)
            }
            _ => return Err(Error::unsupported("value outside bound comparison domain")),
        };
        Ok(Some(key))
    }

    pub(crate) fn encode_row(
        keys: &[Self],
        row: crate::batch::RowRef<'_>,
        columns: &[usize],
    ) -> Result<Option<Vec<EqualityKey>>> {
        if keys.len() != columns.len() {
            return Err(crate::types::bad("invalid comparison key columns"));
        }
        let mut encoded = Vec::with_capacity(keys.len());
        for (key, column) in keys.iter().zip(columns) {
            let value = row.value(*column)?.into_cell();
            let Some(value) = key.encode(&value)? else {
                return Ok(None);
            };
            encoded.push(value);
        }
        Ok(Some(encoded))
    }

    pub(crate) fn encode_batch(
        keys: &[Self],
        batch: &crate::batch::DataBatch,
        columns: &[usize],
    ) -> Result<Vec<Option<Vec<EqualityKey>>>> {
        (0..batch.rows())
            .map(|index| {
                Self::encode_row(keys, crate::batch::RowRef::Batch(batch.row(index)), columns)
            })
            .collect()
    }
}

#[cfg(test)]
mod tests;
