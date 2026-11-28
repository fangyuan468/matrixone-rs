//! Typed column batches shared by storage scans and compiled execution.
mod packed;
use crate::decimal::FixedDecimal;
use crate::types::*;
use serde::de::{DeserializeSeed, Error as _, IgnoredAny, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};
use std::cell::{OnceCell, RefCell};

pub(crate) const BATCH_ROWS: usize = 1024;
pub(crate) const BATCH_BYTES: usize = 1024 * 1024;

#[derive(Clone, serde::Serialize, Deserialize)]
pub(crate) enum DecimalValue {
    Fixed(FixedDecimal),
    Wide(String),
}

impl Default for DecimalValue {
    fn default() -> Self {
        Self::Fixed(FixedDecimal {
            coefficient: 0,
            scale: 0,
        })
    }
}

struct VectorData<T> {
    values: Vec<T>,
    validity: Option<Vec<u64>>,
    legacy_validity: OnceCell<Vec<bool>>,
}

impl<T: Default> VectorData<T> {
    fn new(capacity: usize) -> Self {
        Self {
            values: Vec::with_capacity(capacity),
            validity: None,
            legacy_validity: OnceCell::new(),
        }
    }

    fn push(&mut self, value: Option<T>) {
        let row = self.values.len();
        if value.is_none() && self.validity.is_none() {
            self.validity = Some(vec![u64::MAX; row.div_ceil(64)]);
        }
        if let Some(bits) = &mut self.validity {
            if row.is_multiple_of(64) {
                bits.push(0);
            }
            if value.is_some() {
                bits[row / 64] |= 1 << (row % 64);
            } else {
                bits[row / 64] &= !(1 << (row % 64));
            }
        }
        self.legacy_validity.take();
        self.values.push(value.unwrap_or_default());
    }

    fn get(&self, row: usize) -> Result<Option<&T>> {
        let value = self
            .values
            .get(row)
            .ok_or_else(|| bad("invalid batch row reference"))?;
        Ok(self.is_valid(row).then_some(value))
    }
}

impl<T> VectorData<T> {
    fn is_valid(&self, row: usize) -> bool {
        self.validity
            .as_ref()
            .is_none_or(|bits| bits[row / 64] & (1 << (row % 64)) != 0)
    }

    fn bool_validity(&self) -> &[bool] {
        self.legacy_validity
            .get_or_init(|| (0..self.values.len()).map(|i| self.is_valid(i)).collect())
    }

    fn truncate(&mut self, len: usize) {
        self.values.truncate(len);
        if let Some(bits) = &mut self.validity {
            bits.truncate(self.values.len().div_ceil(64));
            let len = self.values.len();
            if (0..len).all(|i| bits[i / 64] & (1 << (i % 64)) != 0) {
                self.validity = None;
            }
        }
        self.legacy_validity.take();
    }

    fn split_off(&mut self, at: usize) -> Self {
        let validity = self.validity.as_ref().map(|_| {
            (at..self.values.len())
                .map(|i| self.is_valid(i))
                .collect::<Vec<_>>()
        });
        let values = self.values.split_off(at);
        self.truncate(at);
        let mut tail = Self {
            values,
            validity: None,
            legacy_validity: OnceCell::new(),
        };
        if let Some(validity) = validity {
            tail.set_validity(&validity);
        }
        tail
    }

    fn set_validity(&mut self, validity: &[bool]) {
        if validity.iter().all(|valid| *valid) {
            self.validity = None;
        } else {
            let mut bits = vec![0; validity.len().div_ceil(64)];
            for (i, valid) in validity.iter().enumerate() {
                if *valid {
                    bits[i / 64] |= 1 << (i % 64);
                }
            }
            self.validity = Some(bits);
        }
        self.legacy_validity.take();
    }
}

impl<T: serde::Serialize> serde::Serialize for VectorData<T> {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut state = serializer.serialize_struct("VectorData", 2)?;
        state.serialize_field("values", &self.values)?;
        let validity: Vec<bool> = (0..self.values.len()).map(|i| self.is_valid(i)).collect();
        state.serialize_field("validity", &validity)?;
        state.end()
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for VectorData<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Legacy<T> {
            values: Vec<T>,
            validity: Vec<bool>,
        }
        let legacy = Legacy::deserialize(deserializer)?;
        if legacy.values.len() != legacy.validity.len() {
            return Err(D::Error::custom("invalid batch column length"));
        }
        let mut data = Self {
            values: legacy.values,
            validity: None,
            legacy_validity: OnceCell::new(),
        };
        data.set_validity(&legacy.validity);
        Ok(data)
    }
}

// The JSON representation of row-store blocks remains VectorData<String>.
// These views are an in-memory representation only.
#[derive(Clone, Copy)]
struct StringView {
    len: u32,
    bytes: [u8; 12],
}

pub(crate) struct StringColumn {
    views: Vec<StringView>,
    arena: Vec<u8>,
    oversized: Vec<String>,
    validity: Option<Vec<u64>>,
}

impl StringColumn {
    fn new(capacity: usize) -> Self {
        Self {
            views: Vec::with_capacity(capacity),
            arena: Vec::new(),
            oversized: Vec::new(),
            validity: None,
        }
    }

    pub(crate) fn for_decoding(rows: usize, data_bytes: usize) -> Self {
        let mut column = Self::new(rows);
        column.arena.reserve_exact(data_bytes);
        column
    }

    pub(crate) fn len(&self) -> usize {
        self.views.len()
    }

    fn valid(&self, row: usize) -> bool {
        self.validity
            .as_ref()
            .is_none_or(|bits| bits[row / 64] & (1 << (row % 64)) != 0)
    }

    pub(crate) fn push(&mut self, value: Option<&str>) {
        let row = self.views.len();
        if value.is_none() && self.validity.is_none() {
            self.validity = Some(vec![u64::MAX; row.div_ceil(64)]);
        }
        if let Some(bits) = &mut self.validity {
            if row.is_multiple_of(64) {
                bits.push(0);
            }
            if value.is_some() {
                bits[row / 64] |= 1 << (row % 64);
            } else {
                bits[row / 64] &= !(1 << (row % 64));
            }
        }
        let value = value.unwrap_or("");
        let mut bytes = [0; 12];
        let len = u32::try_from(value.len()).unwrap_or(u32::MAX);
        if value.len() <= 12 {
            bytes[..value.len()].copy_from_slice(value.as_bytes());
        } else {
            bytes[..4].copy_from_slice(&value.as_bytes()[..4]);
            let offset = if len == u32::MAX {
                let offset = self.oversized.len();
                self.oversized.push(value.to_owned());
                offset
            } else {
                let offset = self.arena.len();
                self.arena.extend_from_slice(value.as_bytes());
                offset
            };
            bytes[4..].copy_from_slice(&(offset as u64).to_le_bytes());
        }
        self.views.push(StringView { len, bytes });
    }

    pub(crate) fn get(&self, row: usize) -> Result<Option<&str>> {
        let view = self
            .views
            .get(row)
            .ok_or_else(|| bad("invalid batch row reference"))?;
        if !self.valid(row) {
            return Ok(None);
        }
        let len = view.len as usize;
        let bytes = if len <= 12 {
            &view.bytes[..len]
        } else {
            let offset = u64::from_le_bytes(view.bytes[4..].try_into().unwrap()) as usize;
            if view.len == u32::MAX {
                return Ok(Some(&self.oversized[offset]));
            }
            &self.arena[offset..offset + len]
        };
        // All views are created from valid Rust strings.
        std::str::from_utf8(bytes).map(Some).map_err(storage)
    }

    fn truncate(&mut self, length: usize) {
        if length >= self.views.len() {
            return;
        }
        for view in self.views.drain(length..).rev() {
            if view.len > 12 {
                let offset = u64::from_le_bytes(view.bytes[4..].try_into().unwrap()) as usize;
                if view.len == u32::MAX {
                    self.oversized.truncate(offset);
                } else {
                    self.arena.truncate(offset);
                }
            }
        }
        if let Some(bits) = &mut self.validity {
            bits.truncate(length.div_ceil(64));
            if !length.is_multiple_of(64) {
                *bits.last_mut().unwrap() &= (1 << (length % 64)) - 1;
            }
            if (0..length).all(|row| bits[row / 64] & (1 << (row % 64)) != 0) {
                self.validity = None;
            }
        }
    }

    fn split_off(&mut self, at: usize) -> Self {
        let mut tail = Self::new(self.views.len() - at);
        for row in at..self.views.len() {
            tail.push(self.get(row).expect("valid string column"));
        }
        self.truncate(at);
        tail
    }
}

impl serde::Serialize for StringColumn {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut state = serializer.serialize_struct("VectorData", 2)?;
        let values: Vec<&str> = (0..self.views.len())
            .map(|row| self.get(row).expect("valid string column").unwrap_or(""))
            .collect();
        let validity: Vec<bool> = (0..self.views.len()).map(|row| self.valid(row)).collect();
        state.serialize_field("values", &values)?;
        state.serialize_field("validity", &validity)?;
        state.end()
    }
}

impl<'de> Deserialize<'de> for StringColumn {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let legacy = VectorData::<String>::deserialize(deserializer)?;
        let mut column = Self::new(legacy.values.len());
        for (row, value) in legacy.values.iter().enumerate() {
            column.push(legacy.is_valid(row).then_some(value.as_str()));
        }
        Ok(column)
    }
}

pub(crate) struct CompactData<T> {
    values: Vec<T>,
    validity: Option<Vec<u64>>,
}

impl<T: Default> CompactData<T> {
    fn new(capacity: usize) -> Self {
        Self {
            values: Vec::with_capacity(capacity),
            validity: None,
        }
    }

    fn push(&mut self, value: Option<T>) {
        let row = self.values.len();
        if value.is_none() && self.validity.is_none() {
            self.validity = Some(vec![u64::MAX; row.div_ceil(64)]);
        }
        if let Some(bits) = &mut self.validity {
            if row.is_multiple_of(64) {
                bits.push(0);
            }
            if value.is_some() {
                bits[row / 64] |= 1 << (row % 64);
            } else {
                bits[row / 64] &= !(1 << (row % 64));
            }
        }
        self.values.push(value.unwrap_or_default());
    }

    fn get(&self, row: usize) -> Result<Option<&T>> {
        let value = self
            .values
            .get(row)
            .ok_or_else(|| bad("invalid batch row reference"))?;
        Ok(self
            .validity
            .as_ref()
            .is_none_or(|bits| bits[row / 64] & (1 << (row % 64)) != 0)
            .then_some(value))
    }
}

// Temporary vectors for directly decoded fixed-width MCOL columns. Legacy
// row-store vectors remain unchanged for packed.rs and persisted formats.
pub(crate) enum CompactFixedColumn {
    Int(CompactData<i64>),
    UInt(CompactData<u64>),
    Float(CompactData<f64>),
    Time(CompactData<i64>),
    Decimal64(CompactData<i64>, usize),
    Decimal128(CompactData<i128>, usize),
}

impl CompactFixedColumn {
    pub(crate) fn new(kind: &Kind, capacity: usize) -> Option<Self> {
        Some(match kind {
            Kind::Uint64 => Self::UInt(CompactData::new(capacity)),
            Kind::Bool
            | Kind::Int
            | Kind::Int32
            | Kind::Int24
            | Kind::Int16
            | Kind::Int8
            | Kind::Uint32
            | Kind::Uint24
            | Kind::Uint16
            | Kind::Uint8 => Self::Int(CompactData::new(capacity)),
            Kind::Float | Kind::Float32 => Self::Float(CompactData::new(capacity)),
            Kind::Time(_) => Self::Time(CompactData::new(capacity)),
            Kind::Decimal(p, scale) if (1..=18).contains(p) && scale <= p => {
                Self::Decimal64(CompactData::new(capacity), *scale)
            }
            Kind::Decimal(p, scale) if (19..=38).contains(p) && scale <= p => {
                Self::Decimal128(CompactData::new(capacity), *scale)
            }
            _ => return None,
        })
    }

    pub(crate) fn len(&self) -> usize {
        match self {
            Self::Int(v) | Self::Time(v) => v.values.len(),
            Self::UInt(v) => v.values.len(),
            Self::Float(v) => v.values.len(),
            Self::Decimal64(v, _) => v.values.len(),
            Self::Decimal128(v, _) => v.values.len(),
        }
    }

    pub(crate) fn push(&mut self, value: BatchValue<'_>) -> Result<()> {
        match (self, value) {
            (Self::Int(v), BatchValue::Int(n)) => v.push(Some(n)),
            (Self::UInt(v), BatchValue::UInt(n)) => v.push(Some(n)),
            (Self::Float(v), BatchValue::Float(n)) => v.push(Some(n)),
            (Self::Time(v), BatchValue::Time(n)) => v.push(Some(n)),
            (Self::Decimal64(v, scale), BatchValue::Decimal(n)) if *scale == n.scale => {
                v.push(Some(i64::try_from(n.coefficient).map_err(storage)?))
            }
            (Self::Decimal128(v, scale), BatchValue::Decimal(n)) if *scale == n.scale => {
                v.push(Some(n.coefficient))
            }
            (Self::Int(v) | Self::Time(v), BatchValue::Null) => v.push(None),
            (Self::UInt(v), BatchValue::Null) => v.push(None),
            (Self::Float(v), BatchValue::Null) => v.push(None),
            (Self::Decimal64(v, _), BatchValue::Null) => v.push(None),
            (Self::Decimal128(v, _), BatchValue::Null) => v.push(None),
            _ => return Err(storage("invalid compact column value")),
        }
        Ok(())
    }

    pub(crate) fn value(&self, row: usize) -> Result<BatchValue<'_>> {
        Ok(match self {
            Self::Int(v) => v
                .get(row)?
                .map_or(BatchValue::Null, |n| BatchValue::Int(*n)),
            Self::UInt(v) => v
                .get(row)?
                .map_or(BatchValue::Null, |n| BatchValue::UInt(*n)),
            Self::Float(v) => v
                .get(row)?
                .map_or(BatchValue::Null, |n| BatchValue::Float(*n)),
            Self::Time(v) => v
                .get(row)?
                .map_or(BatchValue::Null, |n| BatchValue::Time(*n)),
            Self::Decimal64(v, scale) => v.get(row)?.map_or(BatchValue::Null, |n| {
                BatchValue::Decimal(FixedDecimal {
                    coefficient: i128::from(*n),
                    scale: *scale,
                })
            }),
            Self::Decimal128(v, scale) => v.get(row)?.map_or(BatchValue::Null, |n| {
                BatchValue::Decimal(FixedDecimal {
                    coefficient: *n,
                    scale: *scale,
                })
            }),
        })
    }
}

#[derive(Default, serde::Serialize, Deserialize)]
struct RawCell(Option<Cell>);

#[derive(serde::Serialize, Deserialize)]
enum Vector {
    Ignored,
    Int(VectorData<i64>),
    UInt(VectorData<u64>),
    Float(VectorData<f64>),
    Decimal(VectorData<DecimalValue>),
    Date(VectorData<String>),
    DateTime(VectorData<String>),
    Timestamp(VectorData<String>),
    Time(VectorData<i64>),
    Text(StringColumn),
    Binary(VectorData<RawCell>),
    Json(VectorData<RawCell>),
    Float32(VectorData<RawCell>),
    Vector64(VectorData<RawCell>),
}

impl Vector {
    fn split_off(&mut self, at: usize) -> Self {
        fn split<T>(data: &mut VectorData<T>, at: usize) -> VectorData<T> {
            data.split_off(at)
        }
        match self {
            Self::Ignored => Self::Ignored,
            Self::Int(v) => Self::Int(split(v, at)),
            Self::UInt(v) => Self::UInt(split(v, at)),
            Self::Float(v) => Self::Float(split(v, at)),
            Self::Decimal(v) => Self::Decimal(split(v, at)),
            Self::Date(v) => Self::Date(split(v, at)),
            Self::DateTime(v) => Self::DateTime(split(v, at)),
            Self::Timestamp(v) => Self::Timestamp(split(v, at)),
            Self::Time(v) => Self::Time(split(v, at)),
            Self::Text(v) => Self::Text(v.split_off(at)),
            Self::Binary(v) => Self::Binary(split(v, at)),
            Self::Json(v) => Self::Json(split(v, at)),
            Self::Float32(v) => Self::Float32(split(v, at)),
            Self::Vector64(v) => Self::Vector64(split(v, at)),
        }
    }
    fn len(&self) -> usize {
        match self {
            Self::Ignored => 0,
            Self::Int(values) => values.values.len(),
            Self::UInt(values) => values.values.len(),
            Self::Float(values) => values.values.len(),
            Self::Decimal(values) => values.values.len(),
            Self::Date(values) => values.values.len(),
            Self::DateTime(values) => values.values.len(),
            Self::Timestamp(values) => values.values.len(),
            Self::Time(values) => values.values.len(),
            Self::Text(values) => values.views.len(),
            Self::Binary(values) => values.values.len(),
            Self::Json(values) => values.values.len(),
            Self::Float32(values) => values.values.len(),
            Self::Vector64(values) => values.values.len(),
        }
    }

    fn truncate(&mut self, length: usize) {
        fn clip<T>(values: &mut VectorData<T>, length: usize) {
            values.truncate(length);
        }
        match self {
            Self::Ignored => {}
            Self::Int(values) => clip(values, length),
            Self::UInt(values) => clip(values, length),
            Self::Float(values) => clip(values, length),
            Self::Decimal(values) => clip(values, length),
            Self::Date(values) => clip(values, length),
            Self::DateTime(values) => clip(values, length),
            Self::Timestamp(values) => clip(values, length),
            Self::Time(values) => clip(values, length),
            Self::Text(values) => values.truncate(length),
            Self::Binary(values) => clip(values, length),
            Self::Json(values) => clip(values, length),
            Self::Float32(values) => clip(values, length),
            Self::Vector64(values) => clip(values, length),
        }
    }

    fn new(kind: &Kind, selected: bool, capacity: usize) -> Option<Self> {
        if !selected {
            return Some(Self::Ignored);
        }
        Some(match kind {
            // Bounded unsigned SQL types are persisted as range-checked Cell::Int.
            Kind::Bool
            | Kind::Int
            | Kind::Int32
            | Kind::Int24
            | Kind::Int8
            | Kind::Int16
            | Kind::Uint32
            | Kind::Uint24
            | Kind::Uint8
            | Kind::Uint16 => Self::Int(VectorData::new(capacity)),
            Kind::Uint64 => Self::UInt(VectorData::new(capacity)),
            Kind::Float | Kind::Float32 => Self::Float(VectorData::new(capacity)),
            Kind::Decimal(_, _) => Self::Decimal(VectorData::new(capacity)),
            Kind::Date => Self::Date(VectorData::new(capacity)),
            Kind::DateTime(_) => Self::DateTime(VectorData::new(capacity)),
            Kind::Timestamp(_) => Self::Timestamp(VectorData::new(capacity)),
            Kind::Time(_) => Self::Time(VectorData::new(capacity)),
            kind if kind.is_text() => Self::Text(StringColumn::new(capacity)),
            Kind::Json => Self::Json(VectorData::new(capacity)),
            Kind::Vector(_) => Self::Float32(VectorData::new(capacity)),
            Kind::Vector64(_) => Self::Vector64(VectorData::new(capacity)),
            kind if kind.is_binary() => Self::Binary(VectorData::new(capacity)),
            _ => return None,
        })
    }

    fn push(&mut self, value: StoredValue) -> std::result::Result<(), String> {
        let mismatch = || "persisted value does not match the batch column type".to_string();
        match (self, value) {
            (Self::Int(values), StoredValue::Null) => values.push(None),
            (Self::Int(values), StoredValue::Int(value)) => values.push(Some(value)),
            (Self::UInt(values), StoredValue::Null) => values.push(None),
            (Self::UInt(values), StoredValue::UInt(value)) => values.push(Some(value)),
            (Self::Float(values), StoredValue::Null) => values.push(None),
            (Self::Float(values), StoredValue::Float(value)) => values.push(Some(value)),
            (Self::Decimal(values), StoredValue::Null) => values.push(None),
            (Self::Decimal(values), StoredValue::Decimal(value)) => values.push(Some(value.0)),
            (Self::Date(values), StoredValue::Null) => values.push(None),
            (Self::Date(values), StoredValue::Date(value)) => values.push(Some(value)),
            (Self::DateTime(values), StoredValue::Null) => values.push(None),
            (Self::DateTime(values), StoredValue::DateTime(value)) => values.push(Some(value)),
            (Self::Timestamp(values), StoredValue::Null) => values.push(None),
            (Self::Timestamp(values), StoredValue::Timestamp(value)) => values.push(Some(value)),
            (Self::Time(values), StoredValue::Null) => values.push(None),
            (Self::Time(values), StoredValue::Time(value)) => values.push(Some(value)),
            (Self::Text(values), StoredValue::Null) => values.push(None),
            (Self::Text(values), StoredValue::Text(value)) => values.push(Some(&value)),
            (
                Self::Binary(values)
                | Self::Json(values)
                | Self::Float32(values)
                | Self::Vector64(values),
                StoredValue::Null,
            ) => values.push(None),
            (Self::Json(values), StoredValue::Json(v)) => {
                values.push(Some(RawCell(Some(Cell::Json(v)))))
            }
            (Self::Binary(values), StoredValue::Binary(v)) => {
                values.push(Some(RawCell(Some(Cell::Binary(v)))))
            }
            (Self::Float32(values), StoredValue::Vector(v)) => {
                values.push(Some(RawCell(Some(Cell::Vector(v)))))
            }
            (Self::Vector64(values), StoredValue::Vector64(v)) => {
                values.push(Some(RawCell(Some(Cell::Vector64(v)))))
            }
            (Self::Ignored, StoredValue::Null) => {}
            _ => return Err(mismatch()),
        }
        Ok(())
    }

    fn value(&self, row: usize) -> Result<BatchValue<'_>> {
        Ok(match self {
            Self::Ignored => BatchValue::Null,
            Self::Int(values) => values
                .get(row)?
                .map_or(BatchValue::Null, |value| BatchValue::Int(*value)),
            Self::UInt(values) => values
                .get(row)?
                .map_or(BatchValue::Null, |value| BatchValue::UInt(*value)),
            Self::Float(values) => values
                .get(row)?
                .map_or(BatchValue::Null, |value| BatchValue::Float(*value)),
            Self::Decimal(values) => match values.get(row)? {
                None => BatchValue::Null,
                Some(DecimalValue::Fixed(value)) => BatchValue::Decimal(*value),
                Some(DecimalValue::Wide(value)) => BatchValue::DecimalText(value),
            },
            Self::Date(values) => values
                .get(row)?
                .map_or(BatchValue::Null, |value| BatchValue::Date(value)),
            Self::DateTime(values) => values
                .get(row)?
                .map_or(BatchValue::Null, |value| BatchValue::DateTime(value)),
            Self::Timestamp(values) => values
                .get(row)?
                .map_or(BatchValue::Null, |value| BatchValue::Timestamp(value)),
            Self::Time(values) => values
                .get(row)?
                .map_or(BatchValue::Null, |value| BatchValue::Time(*value)),
            Self::Text(values) => values.get(row)?.map_or(BatchValue::Null, BatchValue::Text),
            Self::Binary(values)
            | Self::Json(values)
            | Self::Float32(values)
            | Self::Vector64(values) => match values.get(row)? {
                None => BatchValue::Null,
                Some(RawCell(Some(value)))
                    if matches!(
                        (self, value),
                        (Self::Binary(_), Cell::Binary(_))
                            | (Self::Json(_), Cell::Json(_))
                            | (Self::Float32(_), Cell::Vector(_))
                            | (Self::Vector64(_), Cell::Vector64(_))
                    ) =>
                {
                    BatchValue::Cell(value)
                }
                _ => return Err(storage("invalid batch cell")),
            },
        })
    }
}

pub(crate) struct DataBatch {
    columns: Vec<Vector>,
    rows: usize,
    pub(crate) encoded_bytes: usize,
    saved_lengths: Vec<usize>,
}

impl DataBatch {
    pub(crate) fn into_execution_batches(mut self) -> Vec<Self> {
        let mut batches = Vec::new();
        while self.rows > BATCH_ROWS {
            let at = self.rows - BATCH_ROWS;
            let columns = self
                .columns
                .iter_mut()
                .map(|column| column.split_off(at))
                .collect();
            batches.push(Self {
                columns,
                rows: BATCH_ROWS,
                encoded_bytes: self.encoded_bytes,
                saved_lengths: Vec::new(),
            });
            self.rows = at;
        }
        batches.push(self);
        batches.reverse();
        batches
    }
    pub(crate) fn supports(schema: &Schema, projection: Option<&[bool]>) -> bool {
        schema.fields.iter().enumerate().all(|(index, field)| {
            let selected = projection.is_none_or(|projection| projection[index]);
            // Existing row-store execution keeps its established eligibility;
            // column-engine callers can construct the wider representation directly.
            (!selected
                || !matches!(field.kind, Kind::Decimal(p, _) if p > 38)
                    && !field.kind.is_binary()
                    && !matches!(field.kind, Kind::Json | Kind::Vector(_) | Kind::Vector64(_)))
                && Vector::new(&field.kind, selected, 0).is_some()
        })
    }

    pub(crate) fn new(schema: &Schema, projection: Option<&[bool]>) -> Result<Self> {
        Self::with_capacity(schema, projection, BATCH_ROWS)
    }

    pub(crate) fn new_empty(schema: &Schema, projection: Option<&[bool]>) -> Result<Self> {
        Self::with_capacity(schema, projection, 0)
    }

    pub(crate) fn new_gather(schema: &Schema) -> Result<Self> {
        Self::with_capacity(schema, None, 0)
    }

    fn with_capacity(
        schema: &Schema,
        projection: Option<&[bool]>,
        capacity: usize,
    ) -> Result<Self> {
        let columns = schema
            .fields
            .iter()
            .enumerate()
            .map(|(index, field)| {
                Vector::new(
                    &field.kind,
                    projection.is_none_or(|projection| projection[index]),
                    capacity,
                )
                .ok_or_else(|| bad("column type is not supported by batch scans"))
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(Self {
            columns,
            rows: 0,
            encoded_bytes: 0,
            saved_lengths: Vec::with_capacity(schema.fields.len()),
        })
    }

    pub(crate) fn column_bytes(&self, column: usize) -> Result<Vec<u8>> {
        if let Some(bytes) = packed::encode(&self.columns[column]) {
            return Ok(bytes);
        }
        serde_json::to_vec(&self.columns[column]).map_err(storage)
    }

    pub(crate) fn complete_columns(&self) -> bool {
        self.columns.iter().all(|c| c.len() == self.rows)
    }

    pub(crate) fn date_bounds(&self) -> Vec<Option<(String, String)>> {
        self.columns
            .iter()
            .map(|column| {
                let Vector::Date(dates) = column else {
                    return None;
                };
                if dates.validity.is_some() {
                    return None;
                }
                Some((
                    dates.values.iter().min()?.clone(),
                    dates.values.iter().max()?.clone(),
                ))
            })
            .collect()
    }

    pub(crate) fn integer_bounds(&self) -> Vec<Option<(i64, i64)>> {
        self.columns
            .iter()
            .map(|column| {
                let Vector::Int(values) = column else {
                    return None;
                };
                if values.validity.is_some() {
                    return None;
                }
                Some((*values.values.iter().min()?, *values.values.iter().max()?))
            })
            .collect()
    }

    pub(crate) fn load_columns(
        schema: &Schema,
        projection: Option<&[bool]>,
        rows: usize,
        mut load: impl FnMut(usize) -> Result<Vec<u8>>,
    ) -> Result<Self> {
        let mut batch = Self::with_capacity(schema, projection, 0)?;
        for (index, column) in batch.columns.iter_mut().enumerate() {
            if matches!(column, Vector::Ignored) {
                continue;
            }
            let bytes = load(index)?;
            let decoded = match packed::decode(column, &bytes, rows)? {
                Some(vector) => vector,
                None => serde_json::from_slice(&bytes).map_err(storage)?,
            };
            if std::mem::discriminant(&decoded) != std::mem::discriminant(column)
                || decoded.len() != rows
            {
                return Err(storage("invalid persisted batch column"));
            }
            *column = decoded;
            batch.encoded_bytes += bytes.len();
        }
        batch.rows = rows;
        Ok(batch)
    }

    /// Materialize only key vectors from an intermediate row group. The rows
    /// remain owned by the caller for residual evaluation and output.
    pub(crate) fn from_key_rows(
        schema: &Schema,
        keys: &[usize],
        rows: &[Row],
        cancel: &std::sync::atomic::AtomicBool,
    ) -> Result<Self> {
        let mut projection = vec![false; schema.fields.len()];
        for &index in keys {
            *projection
                .get_mut(index)
                .ok_or_else(|| bad("invalid batch key column"))? = true;
        }
        let mut batch = Self::with_capacity(schema, Some(&projection), rows.len())?;
        for row in rows {
            check_cancel(cancel)?;
            if row.len() != schema.fields.len() {
                return Err(bad("invalid intermediate batch row width"));
            }
            for (index, &selected) in projection.iter().enumerate() {
                if !selected {
                    continue;
                }
                batch.push_projected_value(index, &row[index])?;
            }
            batch.rows += 1;
        }
        Ok(batch)
    }

    // Gather matched columns directly from the probe vectors and selected
    // build row. The temporary joined row used for ON evaluation is not the
    // input to this batch.
    pub(crate) fn push_join_match(
        &mut self,
        probe: BatchRow<'_>,
        probe_columns: Option<&[usize]>,
        build: &[Cell],
        build_right: bool,
    ) -> Result<()> {
        let probe_width = probe_columns.map_or(probe.batch.columns.len(), <[usize]>::len);
        if self.columns.len() != probe_width + build.len() {
            return Err(bad("invalid joined batch width"));
        }
        for (index, vector) in self.columns.iter_mut().enumerate() {
            let (is_probe, offset) = if build_right {
                (
                    index < probe_width,
                    if index < probe_width {
                        index
                    } else {
                        index - probe_width
                    },
                )
            } else {
                (
                    index >= build.len(),
                    if index >= build.len() {
                        index - build.len()
                    } else {
                        index
                    },
                )
            };
            let value = if is_probe {
                probe.value(probe_columns.map_or(offset, |columns| columns[offset]))?
            } else {
                BatchValue::from_cell(&build[offset])
            };
            if let (Vector::Text(text), BatchValue::Text(value)) = (&mut *vector, value) {
                text.push(Some(value));
                continue;
            }
            let value = match value {
                BatchValue::Null => StoredValue::Null,
                BatchValue::Int(v) => StoredValue::Int(v),
                BatchValue::UInt(v) => StoredValue::UInt(v),
                BatchValue::Float(v) => StoredValue::Float(v),
                BatchValue::Decimal(v) => {
                    StoredValue::Decimal(StoredDecimal(DecimalValue::Fixed(v)))
                }
                BatchValue::DecimalText(v) => {
                    StoredValue::Decimal(StoredDecimal(DecimalValue::Wide(v.to_owned())))
                }
                BatchValue::Date(v) => StoredValue::Date(v.to_owned()),
                BatchValue::DateTime(v) => StoredValue::DateTime(v.to_owned()),
                BatchValue::Timestamp(v) => StoredValue::Timestamp(v.to_owned()),
                BatchValue::Time(v) => StoredValue::Time(v),
                BatchValue::Text(v) => StoredValue::Text(v.to_owned()),
                BatchValue::Cell(v) => stored_cell(v)?,
            };
            vector.push(value).map_err(storage)?;
        }
        self.rows += 1;
        Ok(())
    }

    // Projection evaluates directly into the destination vectors. A failed
    // expression discards the entire unfinished batch in the caller.
    pub(crate) fn push_projected_value(&mut self, column: usize, value: &Cell) -> Result<()> {
        if let (Some(Vector::Text(text)), Cell::Text(value)) = (self.columns.get_mut(column), value)
        {
            text.push(Some(value));
            return Ok(());
        }
        let value = match value {
            Cell::Null => StoredValue::Null,
            Cell::Int(v) => StoredValue::Int(*v),
            Cell::UInt(v) => StoredValue::UInt(*v),
            Cell::Float(v) => StoredValue::Float(*v),
            Cell::Decimal(v) => StoredValue::Decimal(StoredDecimal(
                FixedDecimal::parse(v)
                    .map(DecimalValue::Fixed)
                    .unwrap_or_else(|| DecimalValue::Wide(v.clone())),
            )),
            Cell::Date(v) => StoredValue::Date(v.clone()),
            Cell::DateTime(v) => StoredValue::DateTime(v.clone()),
            Cell::Timestamp(v) => StoredValue::Timestamp(v.clone()),
            Cell::Time(v) => StoredValue::Time(*v),
            Cell::Text(v) => StoredValue::Text(v.clone()),
            Cell::Json(v) => StoredValue::Json(v.clone()),
            Cell::Binary(v) => StoredValue::Binary(v.clone()),
            Cell::Vector(v) => StoredValue::Vector(v.clone()),
            Cell::Vector64(v) => StoredValue::Vector64(v.clone()),
        };
        self.columns
            .get_mut(column)
            .ok_or_else(|| bad("invalid projected batch column"))?
            .push(value)
            .map_err(storage)
    }

    pub(crate) fn push_projected_text(&mut self, column: usize, value: Option<&str>) -> Result<()> {
        match self.columns.get_mut(column) {
            Some(Vector::Text(text)) => {
                text.push(value);
                Ok(())
            }
            _ => Err(bad("invalid projected text column")),
        }
    }

    pub(crate) fn push_projected_fixed(
        &mut self,
        column: usize,
        value: BatchValue<'_>,
    ) -> Result<()> {
        if let (Some(Vector::Decimal(values)), BatchValue::Decimal(value)) =
            (self.columns.get_mut(column), value)
        {
            values.push(Some(DecimalValue::Fixed(value)));
            return Ok(());
        }
        self.push_projected_value(column, &value.into_cell())
    }

    pub(crate) fn finish_projected_row(&mut self) {
        self.rows += 1;
    }

    pub(crate) fn rows(&self) -> usize {
        self.rows
    }

    #[allow(dead_code)] // Source-compatible legacy interface for other worktrees.
    pub(crate) fn signed_column(&self, column: usize) -> Option<(&[i64], &[bool])> {
        match self.columns.get(column) {
            Some(Vector::Int(data)) if data.values.len() == self.rows => {
                Some((&data.values, data.bool_validity()))
            }
            _ => None,
        }
    }

    pub(crate) fn signed_column_bits(&self, column: usize) -> Option<(&[i64], Option<&[u64]>)> {
        match self.columns.get(column) {
            Some(Vector::Int(data)) if data.values.len() == self.rows => {
                Some((&data.values, data.validity.as_deref()))
            }
            _ => None,
        }
    }

    pub(crate) fn row(&self, index: usize) -> BatchRow<'_> {
        BatchRow { batch: self, index }
    }

    fn push(&mut self, bytes: &[u8]) -> std::result::Result<(), serde_json::Error> {
        self.saved_lengths.clear();
        self.saved_lengths
            .extend(self.columns.iter().map(Vector::len));
        match push_row(bytes, &mut self.columns) {
            RowScan::Done => {
                self.rows += 1;
                self.encoded_bytes = self.encoded_bytes.saturating_add(bytes.len());
                Ok(())
            }
            RowScan::Retry => {
                // Older rows can have fewer columns. Restore each original
                // length, reusing the scratch allocation for the next row.
                for (column, &length) in self.columns.iter_mut().zip(&self.saved_lengths) {
                    column.truncate(length);
                }
                self.push_serde(bytes)
            }
        }
    }

    /// Original serde_json-row decoding path; also the fallback for rows the fast
    /// scanner cannot accept (escapes, non-canonical numbers, unknown tags).
    fn push_serde(&mut self, bytes: &[u8]) -> std::result::Result<(), serde_json::Error> {
        struct ColumnSeed<'a>(&'a mut Vector);
        impl<'de> DeserializeSeed<'de> for ColumnSeed<'_> {
            type Value = ();
            fn deserialize<D>(self, deserializer: D) -> std::result::Result<(), D::Error>
            where
                D: Deserializer<'de>,
            {
                if matches!(self.0, Vector::Ignored) {
                    IgnoredAny::deserialize(deserializer)?;
                    return Ok(());
                }
                let value = StoredValue::deserialize(deserializer)?;
                self.0.push(value).map_err(D::Error::custom)
            }
        }
        struct RowSeed<'a>(&'a mut [Vector]);
        impl<'de> DeserializeSeed<'de> for RowSeed<'_> {
            type Value = ();
            fn deserialize<D>(self, deserializer: D) -> std::result::Result<(), D::Error>
            where
                D: Deserializer<'de>,
            {
                struct RowVisitor<'a>(&'a mut [Vector]);
                impl<'de> Visitor<'de> for RowVisitor<'_> {
                    type Value = ();
                    fn expecting(
                        &self,
                        formatter: &mut std::fmt::Formatter<'_>,
                    ) -> std::fmt::Result {
                        formatter.write_str("a persisted row for a typed batch")
                    }
                    fn visit_seq<A>(self, mut sequence: A) -> std::result::Result<(), A::Error>
                    where
                        A: SeqAccess<'de>,
                    {
                        let mut index = 0;
                        while let Some(column) = self.0.get_mut(index) {
                            if sequence.next_element_seed(ColumnSeed(column))?.is_none() {
                                return Ok(());
                            }
                            index += 1;
                        }
                        if sequence.next_element::<IgnoredAny>()?.is_some() {
                            return Err(A::Error::custom("persisted row exceeds its schema"));
                        }
                        Ok(())
                    }
                }
                deserializer.deserialize_seq(RowVisitor(self.0))
            }
        }
        let mut deserializer = serde_json::Deserializer::from_slice(bytes);
        RowSeed(&mut self.columns).deserialize(&mut deserializer)?;
        deserializer.end()?;
        self.rows += 1;
        self.encoded_bytes = self.encoded_bytes.saturating_add(bytes.len());
        Ok(())
    }
}

#[derive(Clone, Copy)]
pub(crate) enum BatchValue<'a> {
    Null,
    Int(i64),
    UInt(u64),
    Float(f64),
    Decimal(FixedDecimal),
    DecimalText(&'a str),
    Date(&'a str),
    DateTime(&'a str),
    Timestamp(&'a str),
    Time(i64),
    Text(&'a str),
    Cell(&'a Cell),
}

impl BatchValue<'_> {
    pub(crate) fn from_cell(value: &Cell) -> BatchValue<'_> {
        match value {
            Cell::Null => BatchValue::Null,
            Cell::Int(value) => BatchValue::Int(*value),
            Cell::UInt(value) => BatchValue::UInt(*value),
            Cell::Float(value) => BatchValue::Float(*value),
            Cell::Decimal(value) => FixedDecimal::parse(value)
                .map(BatchValue::Decimal)
                .unwrap_or(BatchValue::DecimalText(value)),
            Cell::Date(value) => BatchValue::Date(value),
            Cell::DateTime(value) => BatchValue::DateTime(value),
            Cell::Timestamp(value) => BatchValue::Timestamp(value),
            Cell::Time(value) => BatchValue::Time(*value),
            Cell::Text(value) => BatchValue::Text(value),
            value => BatchValue::Cell(value),
        }
    }

    pub(crate) fn is_null(self) -> bool {
        matches!(self, Self::Null)
    }

    pub(crate) fn fixed(self) -> Option<FixedDecimal> {
        match self {
            Self::Int(value) => Some(FixedDecimal {
                coefficient: i128::from(value),
                scale: 0,
            }),
            Self::UInt(value) => Some(FixedDecimal {
                coefficient: i128::from(value),
                scale: 0,
            }),
            Self::Decimal(value) => Some(value),
            Self::DecimalText(value) => FixedDecimal::parse(value),
            Self::Cell(value) => FixedDecimal::from_cell(value),
            _ => None,
        }
    }

    pub(crate) fn into_cell(self) -> Cell {
        match self {
            Self::Null => Cell::Null,
            Self::Int(value) => Cell::Int(value),
            Self::UInt(value) => Cell::UInt(value),
            Self::Float(value) => Cell::Float(value),
            Self::Decimal(value) => value.into_cell(),
            Self::DecimalText(value) => Cell::Decimal(value.to_string()),
            Self::Date(value) => Cell::Date(value.to_string()),
            Self::DateTime(value) => Cell::DateTime(value.to_string()),
            Self::Timestamp(value) => Cell::Timestamp(value.to_string()),
            Self::Time(value) => Cell::Time(value),
            Self::Text(value) => Cell::Text(value.to_string()),
            Self::Cell(value) => value.clone(),
        }
    }

    pub(crate) fn equals_cell(self, other: &Cell) -> Result<bool> {
        let equal = match (self, other) {
            (Self::Null, Cell::Null) => true,
            (Self::Int(left), Cell::Int(right)) => left == *right,
            (Self::UInt(left), Cell::UInt(right)) => left == *right,
            (Self::Float(left), Cell::Float(right)) => {
                left.is_finite() && right.is_finite() && left == *right
            }
            (Self::Date(left), Cell::Date(right))
            | (Self::DateTime(left), Cell::DateTime(right))
            | (Self::Timestamp(left), Cell::Timestamp(right))
            | (Self::Text(left), Cell::Text(right)) => left == right,
            (Self::Time(left), Cell::Time(right)) => left == *right,
            _ => self.into_cell() == *other,
        };
        Ok(equal)
    }
}

#[derive(Clone, Copy)]
pub(crate) struct BatchRow<'a> {
    batch: &'a DataBatch,
    index: usize,
}

impl<'a> BatchRow<'a> {
    pub(crate) fn value(self, column: usize) -> Result<BatchValue<'a>> {
        self.batch
            .columns
            .get(column)
            .ok_or_else(|| bad("invalid batch column reference"))?
            .value(self.index)
    }
}

#[derive(Clone, Copy)]
pub(crate) enum RowRef<'a> {
    Cells(&'a [Cell]),
    Batch(BatchRow<'a>),
}

impl<'a> RowRef<'a> {
    pub(crate) fn value(self, column: usize) -> Result<BatchValue<'a>> {
        match self {
            Self::Cells(row) => row
                .get(column)
                .map(BatchValue::from_cell)
                .ok_or_else(|| bad("invalid row for column reference")),
            Self::Batch(row) => row.value(column),
        }
    }

    pub(crate) fn equals_cell(self, column: usize, other: Option<&Cell>) -> Result<bool> {
        let Some(other) = other else {
            return Ok(false);
        };
        match self {
            Self::Cells(row) => Ok(row.get(column) == Some(other)),
            Self::Batch(_) => self.value(column)?.equals_cell(other),
        }
    }
}

struct StoredDecimal(DecimalValue);
impl<'de> Deserialize<'de> for StoredDecimal {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct DecimalVisitor;
        impl Visitor<'_> for DecimalVisitor {
            type Value = StoredDecimal;
            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a persisted DECIMAL string")
            }
            fn visit_str<E>(self, value: &str) -> std::result::Result<StoredDecimal, E> {
                Ok(StoredDecimal(
                    FixedDecimal::parse(value)
                        .map(DecimalValue::Fixed)
                        .unwrap_or_else(|| DecimalValue::Wide(value.to_string())),
                ))
            }
        }
        deserializer.deserialize_str(DecimalVisitor)
    }
}

#[derive(Deserialize)]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
enum StoredValue {
    Null,
    Int(i64),
    #[serde(rename = "uint")]
    UInt(u64),
    Float(f64),
    Decimal(StoredDecimal),
    Date(String),
    DateTime(String),
    Timestamp(String),
    Time(i64),
    Text(String),
    Json(String),
    Binary(Vec<u8>),
    Vector(Vec<f32>),
    Vector64(Vec<f64>),
}

fn stored_cell(value: &Cell) -> Result<StoredValue> {
    Ok(match value {
        Cell::Json(v) => StoredValue::Json(v.clone()),
        Cell::Binary(v) => StoredValue::Binary(v.clone()),
        Cell::Vector(v) => StoredValue::Vector(v.clone()),
        Cell::Vector64(v) => StoredValue::Vector64(v.clone()),
        _ => return Err(bad("unsupported joined batch value")),
    })
}

pub(crate) fn decode_into(batch: &mut DataBatch, bytes: &[u8]) -> Result<()> {
    batch.push(bytes).map_err(storage)
}

/// Fast schema-order scan of one persisted row. Rows are arrays of adjacent-tagged
/// cells (`[{"type":"int","value":1},…]`); the scanner copies projection columns and
/// skips unprojected cells without serde token machinery. Anything outside the
/// canonical producer form (escapes, non-JSON-canonical numbers, unknown variants)
/// asks the caller to fall back to the serde path, so error semantics never weaken.
enum RowScan {
    Done,
    Retry,
}

struct RowScanner<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> RowScanner<'a> {
    fn skip_ws(&mut self) {
        while let Some(byte) = self.bytes.get(self.at) {
            if matches!(byte, b' ' | b'\t' | b'\n' | b'\r') {
                self.at += 1;
            } else {
                break;
            }
        }
    }

    fn accept(&mut self, byte: u8) -> bool {
        self.skip_ws();
        if self.bytes.get(self.at) == Some(&byte) {
            self.at += 1;
            true
        } else {
            false
        }
    }

    fn accept_literal(&mut self, text: &[u8]) -> bool {
        self.skip_ws();
        if self.bytes.len() - self.at.min(self.bytes.len()) >= text.len()
            && &self.bytes[self.at..self.at + text.len()] == text
        {
            self.at += text.len();
            true
        } else {
            false
        }
    }

    /// A canonical unescaped string body without the surrounding quotes.
    fn take_string(&mut self) -> Option<&'a [u8]> {
        if !self.accept(b'"') {
            return None;
        }
        let bytes: &'a [u8] = self.bytes;
        let start = self.at;
        let rest = &bytes[start..];
        let end = rest.iter().position(|byte| *byte == b'"')?;
        let body = &rest[..end];
        if rest.get(end + 1).is_some_and(|byte| *byte == b'\\') || body.contains(&b'\\') {
            return None;
        }
        self.at = start + end + 1;
        Some(body)
    }

    /// A canonical JSON number slice: optional minus, digits, fraction, exponent.
    fn take_number(&mut self) -> Option<&'a [u8]> {
        self.skip_ws();
        let bytes: &'a [u8] = self.bytes;
        let start = self.at;
        let mut at = start;
        if bytes.get(at) == Some(&b'-') {
            at += 1;
        }
        let leading = at;
        while bytes.get(at).is_some_and(|byte| byte.is_ascii_digit()) {
            at += 1;
        }
        if at == leading {
            return None;
        }
        if bytes.get(leading) == Some(&b'0') && at - leading > 1 {
            return None;
        }
        if bytes.get(at) == Some(&b'.') {
            at += 1;
            let fraction = at;
            while bytes.get(at).is_some_and(|byte| byte.is_ascii_digit()) {
                at += 1;
            }
            if at == fraction {
                return None;
            }
        }
        if matches!(bytes.get(at), Some(b'e') | Some(b'E')) {
            at += 1;
            if matches!(bytes.get(at), Some(b'+') | Some(b'-')) {
                at += 1;
            }
            let exponent = at;
            while bytes.get(at).is_some_and(|byte| byte.is_ascii_digit()) {
                at += 1;
            }
            if at == exponent {
                return None;
            }
        }
        self.at = at;
        Some(&bytes[start..at])
    }
}

fn push_tagged_value(value: StoredValue, column: &mut Vector) -> std::result::Result<(), String> {
    column.push(value)
}

fn push_row(bytes: &[u8], columns: &mut [Vector]) -> RowScan {
    let mut scanner = RowScanner { bytes, at: 0 };
    if !scanner.accept(b'[') {
        return RowScan::Retry;
    }
    let mut index = 0;
    if scanner.accept(b']') {
        scanner.skip_ws();
        if scanner.at != bytes.len() {
            return RowScan::Retry;
        }
        return RowScan::Done;
    }
    loop {
        if !scanner.accept(b'{') || !scanner.accept_literal(b"\"type\"") || !scanner.accept(b':') {
            return RowScan::Retry;
        }
        let tag = scanner.take_string();
        let Some(tag) = tag else {
            return RowScan::Retry;
        };
        let mut borrowed_text = None;
        let value = match tag {
            b"null" => StoredValue::Null,
            b"int" => {
                if !scanner.accept(b',')
                    || !scanner.accept_literal(b"\"value\"")
                    || !scanner.accept(b':')
                {
                    return RowScan::Retry;
                }
                let Some(number) = scanner.take_number() else {
                    return RowScan::Retry;
                };
                let Ok(number) = std::str::from_utf8(number) else {
                    return RowScan::Retry;
                };
                let Ok(value) = number.parse::<i64>() else {
                    return RowScan::Retry;
                };
                StoredValue::Int(value)
            }
            b"uint" => {
                if !scanner.accept(b',')
                    || !scanner.accept_literal(b"\"value\"")
                    || !scanner.accept(b':')
                {
                    return RowScan::Retry;
                }
                let Some(number) = scanner.take_number() else {
                    return RowScan::Retry;
                };
                let Ok(number) = std::str::from_utf8(number) else {
                    return RowScan::Retry;
                };
                let Ok(value) = number.parse::<u64>() else {
                    return RowScan::Retry;
                };
                StoredValue::UInt(value)
            }
            b"float" => {
                if !scanner.accept(b',')
                    || !scanner.accept_literal(b"\"value\"")
                    || !scanner.accept(b':')
                {
                    return RowScan::Retry;
                }
                let Some(number) = scanner.take_number() else {
                    return RowScan::Retry;
                };
                let Ok(number) = std::str::from_utf8(number) else {
                    return RowScan::Retry;
                };
                let Ok(value) = number.parse::<f64>() else {
                    return RowScan::Retry;
                };
                StoredValue::Float(value)
            }
            b"time" => {
                if !scanner.accept(b',')
                    || !scanner.accept_literal(b"\"value\"")
                    || !scanner.accept(b':')
                {
                    return RowScan::Retry;
                }
                let Some(number) = scanner.take_number() else {
                    return RowScan::Retry;
                };
                let Ok(number) = std::str::from_utf8(number) else {
                    return RowScan::Retry;
                };
                let Ok(value) = number.parse::<i64>() else {
                    return RowScan::Retry;
                };
                StoredValue::Time(value)
            }
            b"decimal" => {
                if !scanner.accept(b',')
                    || !scanner.accept_literal(b"\"value\"")
                    || !scanner.accept(b':')
                {
                    return RowScan::Retry;
                }
                let Some(body) = scanner.take_string() else {
                    return RowScan::Retry;
                };
                let Ok(body) = std::str::from_utf8(body) else {
                    return RowScan::Retry;
                };
                StoredValue::Decimal(StoredDecimal(
                    FixedDecimal::parse(body)
                        .map(DecimalValue::Fixed)
                        .unwrap_or_else(|| DecimalValue::Wide(body.to_string())),
                ))
            }
            b"date" | b"datetime" | b"timestamp" | b"text" => {
                if !scanner.accept(b',')
                    || !scanner.accept_literal(b"\"value\"")
                    || !scanner.accept(b':')
                {
                    return RowScan::Retry;
                }
                let Some(body) = scanner.take_string() else {
                    return RowScan::Retry;
                };
                let Ok(body) = std::str::from_utf8(body) else {
                    return RowScan::Retry;
                };
                match tag {
                    b"date" => StoredValue::Date(body.to_owned()),
                    b"datetime" => StoredValue::DateTime(body.to_owned()),
                    b"timestamp" => StoredValue::Timestamp(body.to_owned()),
                    _ => {
                        borrowed_text = Some(body);
                        StoredValue::Null
                    }
                }
            }
            _ => return RowScan::Retry,
        };
        if !scanner.accept(b'}') {
            return RowScan::Retry;
        }
        let Some(column) = columns.get_mut(index) else {
            return RowScan::Retry;
        };
        // Unprojected columns skip without type checks, exactly like the serde
        // path's IgnoredAny branch.
        if matches!(column, Vector::Ignored) {
            index += 1;
            if scanner.accept(b',') {
                continue;
            }
            if scanner.accept(b']') {
                break;
            }
            return RowScan::Retry;
        }
        if let Some(text) = borrowed_text {
            if let Vector::Text(column) = column {
                column.push(Some(text));
            } else {
                return RowScan::Retry;
            }
        } else if push_tagged_value(value, column).is_err() {
            return RowScan::Retry;
        }
        index += 1;
        if scanner.accept(b',') {
            continue;
        }
        if scanner.accept(b']') {
            break;
        }
        return RowScan::Retry;
    }
    scanner.skip_ws();
    if scanner.at != bytes.len() {
        return RowScan::Retry;
    }
    RowScan::Done
}

pub(crate) fn telemetry_enabled() -> bool {
    std::env::var_os("MORS_BATCH_TELEMETRY").is_some_and(|value| value == "1")
}

thread_local! {
    static CURRENT_QUERY_ID: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// Associates all synchronous storage/execution events with the outer SQL statement.
pub(crate) struct QueryTelemetry {
    previous: Option<Option<String>>,
}

impl QueryTelemetry {
    pub(crate) fn start(query_id: &str) -> Self {
        if !telemetry_enabled() {
            return Self { previous: None };
        }
        let previous = CURRENT_QUERY_ID.with(|current| current.replace(Some(query_id.to_owned())));
        Self {
            previous: Some(previous),
        }
    }
}

impl Drop for QueryTelemetry {
    fn drop(&mut self) {
        if let Some(previous) = self.previous.take() {
            CURRENT_QUERY_ID.with(|current| {
                current.replace(previous);
            });
        }
    }
}

pub(crate) fn telemetry_query_id() -> String {
    CURRENT_QUERY_ID.with(|current| {
        current
            .borrow()
            .as_ref()
            .map_or_else(|| "null".to_string(), |query_id| format!("\"{query_id}\""))
    })
}

#[cfg(test)]
mod fast_scan_tests {
    use super::*;

    #[test]
    fn compact_fixed_validity_crosses_word_boundaries() {
        for null_at in [None, Some(0), Some(63), Some(64), Some(129)] {
            let mut column = CompactFixedColumn::new(&Kind::Int, 130).unwrap();
            for row in 0..130 {
                column
                    .push(if null_at == Some(row) {
                        BatchValue::Null
                    } else {
                        BatchValue::Int(row as i64)
                    })
                    .unwrap();
            }
            let CompactFixedColumn::Int(data) = &column else {
                unreachable!()
            };
            assert_eq!(data.validity.is_none(), null_at.is_none());
            for row in 0..130 {
                assert_eq!(
                    column.value(row).unwrap().into_cell(),
                    if null_at == Some(row) {
                        Cell::Null
                    } else {
                        Cell::Int(row as i64)
                    }
                );
            }
        }
        let mut nulls = CompactFixedColumn::new(&Kind::Int, 130).unwrap();
        for _ in 0..130 {
            nulls.push(BatchValue::Null).unwrap();
        }
        assert!((0..130).all(|row| nulls.value(row).unwrap().is_null()));
    }

    #[test]
    fn legacy_vectors_keep_bitmap_and_json_across_splits_and_rollbacks() {
        for nulls in [vec![], vec![0, 63, 64, 129], (0..130).collect()] {
            let mut data = VectorData::<i64>::new(130);
            for i in 0..130 {
                data.push((!nulls.contains(&i)).then_some(i as i64));
            }
            assert_eq!(data.validity.is_none(), nulls.is_empty());
            let encoded = serde_json::to_vec(&data).unwrap();
            let old: serde_json::Value = serde_json::from_slice(&encoded).unwrap();
            for i in 0..130 {
                assert_eq!(old["validity"][i], !nulls.contains(&i));
            }
            let mut decoded: VectorData<i64> = serde_json::from_slice(&encoded).unwrap();
            let tail = decoded.split_off(65);
            for i in 0..130 {
                let actual = if i < 65 {
                    decoded.get(i)
                } else {
                    tail.get(i - 65)
                }
                .unwrap()
                .copied();
                assert_eq!(actual, (!nulls.contains(&i)).then_some(i as i64));
            }
            decoded.truncate(1);
            decoded.push(Some(42));
            assert_eq!(decoded.get(1).unwrap(), Some(&42));
            assert_eq!(decoded.bool_validity(), &[!nulls.contains(&0), true]);
        }
        assert!(
            serde_json::from_str::<VectorData<i64>>(r#"{"values":[1],"validity":[]}"#).is_err()
        );
    }
    use crate::types::{Field, Kind, Schema};

    #[test]
    fn compact_text_views_keep_legacy_encoding_and_split_correctly() {
        assert_eq!(std::mem::size_of::<StringView>(), 16);
        let mut text = StringColumn::new(0);
        let values = [
            Some(""),
            Some("abcdefghijkl"),
            Some("长文本😊ab"),
            None,
            Some("a long string in the arena"),
        ];
        for value in values {
            text.push(value);
        }
        assert_eq!(text.get(0).unwrap(), Some(""));
        assert_eq!(text.get(1).unwrap(), Some("abcdefghijkl"));
        assert_eq!(text.get(2).unwrap(), Some("长文本😊ab"));
        assert_eq!(text.get(3).unwrap(), None);
        assert_eq!(
            text.arena.len(),
            "长文本😊ab".len() + "a long string in the arena".len()
        );
        let encoded = serde_json::to_vec(&Vector::Text(text)).unwrap();
        let legacy: serde_json::Value = serde_json::from_slice(&encoded).unwrap();
        assert_eq!(legacy["Text"]["values"][3], "");
        assert_eq!(legacy["Text"]["validity"][3], false);
        let Vector::Text(mut decoded) = serde_json::from_slice(&encoded).unwrap() else {
            panic!()
        };
        let tail = decoded.split_off(2);
        assert_eq!(decoded.get(1).unwrap(), values[1]);
        for (row, expected) in values[2..].iter().enumerate() {
            assert_eq!(tail.get(row).unwrap(), *expected);
        }
        decoded.push(None);
        decoded.push(Some("later"));
        assert_eq!(decoded.get(2).unwrap(), None);
        assert_eq!(decoded.get(3).unwrap(), Some("later"));
        decoded.push(Some("one long retained string"));
        decoded.push(Some("another long removed string"));
        decoded.truncate(5);
        assert_eq!(decoded.get(4).unwrap(), Some("one long retained string"));
        assert_eq!(decoded.arena.len(), "one long retained string".len());
    }

    #[test]
    fn compact_text_validity_handles_word_boundaries_and_rollback() {
        let mut text = StringColumn::new(0);
        for _ in 0..130 {
            text.push(Some("short"));
        }
        assert!(text.validity.is_none());
        text.push(None);
        text.push(Some("next"));
        assert_eq!(text.get(129).unwrap(), Some("short"));
        assert_eq!(text.get(130).unwrap(), None);
        assert_eq!(text.get(131).unwrap(), Some("next"));
        text.truncate(64);
        assert!(text.validity.is_none());
        text.push(None);
        text.push(Some("ok"));
        assert_eq!(text.get(63).unwrap(), Some("short"));
        assert_eq!(text.get(64).unwrap(), None);
        assert_eq!(text.get(65).unwrap(), Some("ok"));
        assert!(
            serde_json::from_str::<Vector>(r#"{"Text":{"values":["a"],"validity":[]}}"#).is_err()
        );
    }

    fn field(name: &str, kind: Kind) -> Field {
        Field {
            name: name.to_owned(),
            kind,
            nullable: true,
            float_display: None,
            auto_increment: false,
            sequence_slot: None,
            default: None,
            on_update: None,
            comment: String::new(),
        }
    }

    fn schema(fields: Vec<Field>) -> Schema {
        Schema {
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
        }
    }

    fn mixed_schema() -> Schema {
        schema(vec![
            field("id", Kind::Int),
            field("score", Kind::Float),
            field("label", Kind::Varchar(16)),
            field("amount", Kind::Decimal(15, 2)),
            field("day", Kind::Date),
        ])
    }

    #[test]
    fn extended_values_survive_row_and_column_paths() {
        let schema = schema(vec![
            field("wide", Kind::Decimal(65, 2)),
            field("bin", Kind::Binary),
            field("json", Kind::Json),
            field("vec", Kind::Vector(2)),
            field("vec64", Kind::Vector64(2)),
        ]);
        let row = vec![
            Cell::Decimal("123456789012345678901234567890123456789.12".into()),
            Cell::Binary(vec![0, 255]),
            Cell::Json("{\"a\":1}".into()),
            Cell::Vector(vec![1.0, 2.0]),
            Cell::Vector64(vec![3.0, 4.0]),
        ];
        assert!(!DataBatch::supports(&schema, None));
        let mut batch = DataBatch::new_empty(&schema, None).unwrap();
        for (i, value) in row.iter().enumerate() {
            batch.push_projected_value(i, value).unwrap();
        }
        batch.finish_projected_row();
        for (i, value) in row.iter().enumerate() {
            assert_eq!(batch.row(0).value(i).unwrap().into_cell(), *value);
        }
        let encoded: Vec<_> = (0..row.len())
            .map(|i| batch.column_bytes(i).unwrap())
            .collect();
        let restored =
            DataBatch::load_columns(&schema, None, 1, |i| Ok(encoded[i].clone())).unwrap();
        for (i, value) in row.iter().enumerate() {
            assert_eq!(restored.row(0).value(i).unwrap().into_cell(), *value);
        }
        let mut from_row = DataBatch::new_empty(&schema, None).unwrap();
        decode_into(&mut from_row, &serde_json::to_vec(&row).unwrap()).unwrap();
        for (i, value) in row.iter().enumerate() {
            assert_eq!(from_row.row(0).value(i).unwrap().into_cell(), *value);
        }
        let mut nulls = DataBatch::new_empty(&schema, None).unwrap();
        for i in 0..row.len() {
            nulls.push_projected_value(i, &Cell::Null).unwrap();
        }
        nulls.finish_projected_row();
        for i in 0..row.len() {
            assert!(nulls.row(0).value(i).unwrap().is_null());
        }
    }

    #[test]
    fn intermediate_key_columns_respect_selection_and_cancellation() {
        let schema = mixed_schema();
        let rows = vec![mixed_row(), vec![Cell::Null; schema.fields.len()]];
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let batch = DataBatch::from_key_rows(&schema, &[0, 2, 3], &rows, &cancel).unwrap();
        assert_eq!(batch.rows(), 2);
        assert_eq!(batch.row(0).value(0).unwrap().into_cell(), rows[0][0]);
        assert_eq!(batch.row(0).value(2).unwrap().into_cell(), rows[0][2]);
        assert_eq!(batch.row(0).value(3).unwrap().into_cell(), rows[0][3]);
        assert!(batch.row(0).value(1).unwrap().is_null());
        assert!(batch.row(1).value(2).unwrap().is_null());
        cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(DataBatch::from_key_rows(&schema, &[0, 2], &rows, &cancel).is_err());
    }

    fn mixed_row() -> crate::types::Row {
        use crate::types::Cell;
        vec![
            Cell::Int(7),
            Cell::Float(0.5),
            Cell::Text("loïs".to_owned()),
            Cell::Decimal("123.45".to_owned()),
            Cell::Date("2026-11-23".to_owned()),
        ]
    }

    fn value_text(batch: &DataBatch, column: usize, row: usize) -> String {
        match &batch.columns[column].value(row) {
            Ok(BatchValue::Null) => "null".to_owned(),
            Ok(BatchValue::Int(value)) => format!("int:{value}"),
            Ok(BatchValue::UInt(value)) => format!("uint:{value}"),
            Ok(BatchValue::Float(value)) => format!("float:{value}"),
            Ok(BatchValue::Decimal(value)) => {
                format!("dec:{}:{}", value.coefficient, value.scale)
            }
            Ok(BatchValue::DecimalText(value)) => format!("dectext:{value}"),
            Ok(BatchValue::Date(value)) => format!("date:{value}"),
            Ok(BatchValue::DateTime(value)) => format!("dt:{value}"),
            Ok(BatchValue::Timestamp(value)) => format!("ts:{value}"),
            Ok(BatchValue::Time(value)) => format!("time:{value}"),
            Ok(BatchValue::Text(value)) => format!("text:{value}"),
            Ok(BatchValue::Cell(value)) => format!("cell:{value:?}"),
            Err(_) => "err".to_owned(),
        }
    }

    /// The batch columns and any value errors must agree between the fast scanner
    /// and the serde fallback for the same persisted bytes.
    fn columns_equal(fast: &DataBatch, serde_batch: &DataBatch) -> bool {
        (0..fast.columns.len())
            .all(|column| value_text(fast, column, 0) == value_text(serde_batch, column, 0))
    }

    #[test]
    fn fast_scan_matches_serde_for_all_cell_types() {
        let bytes = serde_json::to_vec(&mixed_row()).unwrap();
        let schema = mixed_schema();
        let mut probe = DataBatch::new(&schema, None).unwrap();
        assert!(
            matches!(push_row(&bytes, &mut probe.columns), RowScan::Done),
            "fast scanner rejected: {}",
            String::from_utf8_lossy(&bytes)
        );
        let mut fast = DataBatch::new(&schema, None).unwrap();
        let mut serde_batch = DataBatch::new(&schema, None).unwrap();
        fast.push(&bytes).unwrap();
        serde_batch.push_serde(&bytes).unwrap();
        assert_eq!(fast.rows(), 1);
        assert_eq!(fast.rows(), serde_batch.rows());
        assert!(columns_equal(&fast, &serde_batch));
    }

    #[test]
    fn fast_scan_matches_serde_with_partial_projections_and_nulls() {
        let mut row = mixed_row();
        row[1] = Cell::Null;
        row[3] = Cell::Decimal("12345678901234567890123456789012345678901234.9".to_owned());
        let bytes = serde_json::to_vec(&row).unwrap();
        let projection = [false, true, true, true, false];
        let schema = mixed_schema();
        let mut probe = DataBatch::new(&schema, Some(&projection)).unwrap();
        assert!(
            matches!(push_row(&bytes, &mut probe.columns), RowScan::Done),
            "fast scanner rejected: {}",
            String::from_utf8_lossy(&bytes)
        );
        let mut fast = DataBatch::new(&schema, None).unwrap();
        let mut serde_batch = DataBatch::new(&schema, None).unwrap();
        fast.push(&bytes).unwrap();
        serde_batch.push_serde(&bytes).unwrap();
        assert!(columns_equal(&fast, &serde_batch));
        // The projected wide decimal must not have narrowed through the fast path.
        assert!(matches!(
            fast.columns[3].value(0).unwrap(),
            BatchValue::DecimalText(_)
        ));
    }

    #[test]
    fn escapes_fall_back_to_serde_and_keep_their_values() {
        let mut row = mixed_row();
        row[2] = Cell::Text("quote \" tab \\ end".to_owned());
        let bytes = serde_json::to_vec(&row).unwrap();
        let schema = mixed_schema();
        let mut fast = DataBatch::new(&schema, None).unwrap();
        fast.push(&bytes).unwrap();
        assert_eq!(fast.rows(), 1);
        assert!(matches!(
            fast.columns[2].value(0).unwrap(),
            BatchValue::Text(text) if text == "quote \" tab \\ end"
        ));
    }

    #[test]
    fn retry_restores_per_column_lengths_after_short_row() {
        let schema = mixed_schema();
        let mut fast = DataBatch::new(&schema, None).unwrap();
        let mut serde_batch = DataBatch::new(&schema, None).unwrap();
        let short = serde_json::to_vec(&mixed_row()[..1]).unwrap();
        let mut escaped = mixed_row();
        escaped[2] = Cell::Text("a\"b".into());
        let escaped = serde_json::to_vec(&escaped).unwrap();
        for bytes in [&short, &escaped] {
            fast.push(bytes).unwrap();
            serde_batch.push_serde(bytes).unwrap();
        }
        for column in 0..schema.fields.len() {
            assert_eq!(
                fast.columns[column].len(),
                serde_batch.columns[column].len()
            );
            for row in 0..2 {
                assert_eq!(
                    value_text(&fast, column, row),
                    value_text(&serde_batch, column, row)
                );
            }
        }
    }

    #[test]
    fn retry_keeps_the_same_failure_state_as_pure_serde() {
        // A non-canonical leading plus is rejected by both paths; the fast
        // scanner must roll its partial columns back so the visible state equals
        // what the serde path alone would have produced.
        let bytes = br#"[{"type":"int","value":7},{"type":"float","value":+2.5},{"type":"text","value":"x"}]"#;
        let schema = mixed_schema();
        let mut fast = DataBatch::new(&schema, None).unwrap();
        let mut serde_batch = DataBatch::new(&schema, None).unwrap();
        let fast_error = fast.push(bytes).unwrap_err().to_string();
        let serde_error = serde_batch.push_serde(bytes).unwrap_err().to_string();
        assert_eq!(fast_error, serde_error);
        assert_eq!(fast.rows(), 0);
        assert_eq!(fast.rows(), serde_batch.rows());
        assert!(columns_equal(&fast, &serde_batch));
    }

    #[test]
    fn fast_scan_rejects_rows_beyond_the_schema_like_serde() {
        let bytes = serde_json::to_vec(&mixed_row()).unwrap();
        let narrow = schema(vec![field("only", Kind::Int)]);
        let mut fast = DataBatch::new(&narrow, None).unwrap();
        let err = fast.push(&bytes).unwrap_err();
        assert!(err.to_string().contains("exceeds its schema"));
        assert_eq!(fast.rows(), 0);
    }
}
