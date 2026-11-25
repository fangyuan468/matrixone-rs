use crate::types::{Cell, Error, Result};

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
