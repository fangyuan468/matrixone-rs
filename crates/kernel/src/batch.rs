//! Typed column batches shared by storage scans and compiled execution.
pub(crate) mod lease;
mod packed;
use crate::decimal::FixedDecimal;
use crate::types::*;
use serde::de::{DeserializeSeed, Error as _, IgnoredAny, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};
use std::cell::RefCell;
use std::sync::OnceLock;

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

pub(crate) struct VectorData<T> {
    values: Vec<T>,
    validity: Option<Vec<u64>>,
    legacy_validity: OnceLock<Vec<bool>>,
}

impl<T: Default> VectorData<T> {
    fn new(capacity: usize) -> Self {
        Self {
            values: Vec::with_capacity(capacity),
            validity: None,
            legacy_validity: OnceLock::new(),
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
            legacy_validity: OnceLock::new(),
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
            legacy_validity: OnceLock::new(),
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
    Date(DateColumn),
    Decimal64(CompactData<i64>, usize),
    Decimal128(CompactData<i128>, usize),
}

impl CompactFixedColumn {
    pub(crate) fn decoded_value_bytes(&self) -> usize {
        match self {
            Self::Date(DateColumn::Days(v)) => v.values.len().saturating_mul(4),
            Self::Date(DateColumn::Legacy(v)) => v.values.iter().map(String::len).sum(),
            Self::Decimal128(v, _) => v.values.len().saturating_mul(16),
            _ => self.len().saturating_mul(8),
        }
    }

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
            Kind::Date => Self::Date(DateColumn::new(capacity)),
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
            Self::Date(v) => v.len(),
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
            (Self::Date(v), BatchValue::Date(text)) => v.push(Some(text)),
            (Self::Date(v), BatchValue::DateDays(days)) => v.push_days(days),
            (Self::Date(v), BatchValue::Null) => v.push(None),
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
            Self::Date(v) => v.value(row)?,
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

// Days are counted from the proleptic Gregorian CE origin. Noncanonical
// legacy dates retain their original bytes and ordering in the legacy column.
pub(crate) fn canonical_date_days(text: &str) -> Option<i32> {
    use chrono::Datelike;
    let bytes = text.as_bytes();
    if bytes.len() != 10
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || bytes
            .iter()
            .enumerate()
            .any(|(i, b)| i != 4 && i != 7 && !b.is_ascii_digit())
    {
        return None;
    }
    let number = |from: usize, to: usize| {
        bytes[from..to]
            .iter()
            .fold(0u32, |n, b| n * 10 + u32::from(*b - b'0'))
    };
    chrono::NaiveDate::from_ymd_opt(number(0, 4) as i32, number(5, 7), number(8, 10))
        .map(|date| date.num_days_from_ce())
}

fn date_from_days(days: i32) -> String {
    use chrono::Datelike;
    let date = chrono::NaiveDate::from_num_days_from_ce_opt(days).expect("validated date days");
    format!("{:04}-{:02}-{:02}", date.year(), date.month(), date.day())
}

pub(crate) enum DateColumn {
    Days(VectorData<i32>),
    Legacy(VectorData<String>),
}

impl DateColumn {
    fn new(capacity: usize) -> Self {
        Self::Days(VectorData::new(capacity))
    }
    fn len(&self) -> usize {
        match self {
            Self::Days(v) => v.values.len(),
            Self::Legacy(v) => v.values.len(),
        }
    }
    fn value(&self, row: usize) -> Result<BatchValue<'_>> {
        Ok(match self {
            Self::Days(v) => v
                .get(row)?
                .map_or(BatchValue::Null, |v| BatchValue::DateDays(*v)),
            Self::Legacy(v) => v
                .get(row)?
                .map_or(BatchValue::Null, |v| BatchValue::Date(v)),
        })
    }
    fn legacy(&self) -> VectorData<String> {
        let mut out = VectorData::new(self.len());
        for row in 0..self.len() {
            out.push(match self.value(row).expect("valid date column") {
                BatchValue::Null => None,
                BatchValue::DateDays(v) => Some(date_from_days(v)),
                BatchValue::Date(v) => Some(v.to_owned()),
                _ => unreachable!(),
            });
        }
        out
    }
    fn push(&mut self, value: Option<&str>) {
        match (&mut *self, value) {
            (Self::Days(v), None) => {
                v.push(None);
                return;
            }
            (Self::Days(v), Some(text)) => {
                if let Some(days) = canonical_date_days(text) {
                    v.push(Some(days));
                    return;
                }
            }
            (Self::Legacy(v), value) => {
                v.push(value.map(str::to_owned));
                return;
            }
        }
        let mut legacy = self.legacy();
        legacy.push(value.map(str::to_owned));
        *self = Self::Legacy(legacy);
    }
    fn push_days(&mut self, days: i32) {
        match self {
            Self::Days(v) => v.push(Some(days)),
            Self::Legacy(v) => v.push(Some(date_from_days(days))),
        }
    }
    fn truncate(&mut self, len: usize) {
        match self {
            Self::Days(v) => v.truncate(len),
            Self::Legacy(v) => v.truncate(len),
        }
    }
    fn split_off(&mut self, at: usize) -> Self {
        match self {
            Self::Days(v) => Self::Days(v.split_off(at)),
            Self::Legacy(v) => Self::Legacy(v.split_off(at)),
        }
    }
}

impl serde::Serialize for DateColumn {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        serde::Serialize::serialize(&self.legacy(), serializer)
    }
}
impl<'de> Deserialize<'de> for DateColumn {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        VectorData::deserialize(deserializer).map(Self::Legacy)
    }
}

// Fixed-width decimal columns retain a legacy representation when values have
// mixed scales, exceed the chosen width, or require arbitrary precision.
enum DecimalColumn {
    Narrow(VectorData<i64>, usize),
    Fixed(VectorData<i128>, usize),
    Legacy(VectorData<DecimalValue>),
}

impl DecimalColumn {
    fn new(kind: &Kind, capacity: usize) -> Self {
        match kind {
            Kind::Decimal(p, scale) if (1..=18).contains(p) && scale <= p => {
                Self::Narrow(VectorData::new(capacity), *scale)
            }
            Kind::Decimal(p, scale) if (19..=38).contains(p) && scale <= p => {
                Self::Fixed(VectorData::new(capacity), *scale)
            }
            _ => Self::Legacy(VectorData::new(capacity)),
        }
    }

    fn len(&self) -> usize {
        match self {
            Self::Narrow(v, _) => v.values.len(),
            Self::Fixed(v, _) => v.values.len(),
            Self::Legacy(v) => v.values.len(),
        }
    }

    fn value(&self, row: usize) -> Result<BatchValue<'_>> {
        Ok(match self {
            Self::Narrow(v, scale) => v.get(row)?.map_or(BatchValue::Null, |v| {
                BatchValue::Decimal(FixedDecimal {
                    coefficient: i128::from(*v),
                    scale: *scale,
                })
            }),
            Self::Fixed(v, scale) => v.get(row)?.map_or(BatchValue::Null, |v| {
                BatchValue::Decimal(FixedDecimal {
                    coefficient: *v,
                    scale: *scale,
                })
            }),
            Self::Legacy(v) => match v.get(row)? {
                None => BatchValue::Null,
                Some(DecimalValue::Fixed(v)) => BatchValue::Decimal(*v),
                Some(DecimalValue::Wide(v)) => BatchValue::DecimalText(v),
            },
        })
    }

    fn legacy(&self) -> VectorData<DecimalValue> {
        let mut out = VectorData::new(self.len());
        for row in 0..self.len() {
            out.push(match self.value(row).expect("valid decimal column") {
                BatchValue::Null => None,
                BatchValue::Decimal(v) => Some(DecimalValue::Fixed(v)),
                BatchValue::DecimalText(v) => Some(DecimalValue::Wide(v.to_owned())),
                _ => unreachable!(),
            });
        }
        out
    }

    fn push(&mut self, value: Option<DecimalValue>) {
        match (&mut *self, &value) {
            (Self::Narrow(v, _), None) => {
                v.push(None);
                return;
            }
            (Self::Fixed(v, _), None) => {
                v.push(None);
                return;
            }
            (Self::Legacy(v), _) => {
                v.push(value);
                return;
            }
            (Self::Narrow(v, scale), Some(DecimalValue::Fixed(n))) if *scale == n.scale => {
                if let Ok(n) = i64::try_from(n.coefficient) {
                    v.push(Some(n));
                    return;
                }
            }
            (Self::Fixed(v, scale), Some(DecimalValue::Fixed(n))) if *scale == n.scale => {
                v.push(Some(n.coefficient));
                return;
            }
            _ => {}
        }
        let mut legacy = self.legacy();
        legacy.push(value);
        *self = Self::Legacy(legacy);
    }

    fn truncate(&mut self, len: usize) {
        match self {
            Self::Narrow(v, _) => v.truncate(len),
            Self::Fixed(v, _) => v.truncate(len),
            Self::Legacy(v) => v.truncate(len),
        }
    }

    fn split_off(&mut self, at: usize) -> Self {
        match self {
            Self::Narrow(v, scale) => Self::Narrow(v.split_off(at), *scale),
            Self::Fixed(v, scale) => Self::Fixed(v.split_off(at), *scale),
            Self::Legacy(v) => Self::Legacy(v.split_off(at)),
        }
    }
}

impl serde::Serialize for DecimalColumn {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        serde::Serialize::serialize(&self.legacy(), serializer)
    }
}

impl<'de> Deserialize<'de> for DecimalColumn {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        VectorData::deserialize(deserializer).map(Self::Legacy)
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
    Decimal(DecimalColumn),
    Date(DateColumn),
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
            Self::Decimal(v) => Self::Decimal(v.split_off(at)),
            Self::Date(v) => Self::Date(v.split_off(at)),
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
            Self::Decimal(values) => values.len(),
            Self::Date(values) => values.len(),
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
            Self::Decimal(values) => values.truncate(length),
            Self::Date(values) => values.truncate(length),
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
            Kind::Decimal(_, _) => Self::Decimal(DecimalColumn::new(kind, capacity)),
            Kind::Date => Self::Date(DateColumn::new(capacity)),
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
            (Self::Date(values), StoredValue::Date(value)) => values.push(Some(&value)),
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
            Self::Decimal(values) => values.value(row)?,
            Self::Date(values) => values.value(row)?,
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
                match dates {
                    DateColumn::Days(dates) if dates.validity.is_none() => Some((
                        date_from_days(*dates.values.iter().min()?),
                        date_from_days(*dates.values.iter().max()?),
                    )),
                    DateColumn::Legacy(dates) if dates.validity.is_none() => Some((
                        dates.values.iter().min()?.clone(),
                        dates.values.iter().max()?.clone(),
                    )),
                    _ => None,
                }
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
            let mut decoded = match packed::decode(column, &bytes, rows)? {
                Some(vector) => vector,
                None => serde_json::from_slice(&bytes).map_err(storage)?,
            };
            if let Vector::Date(data) = &mut decoded {
                let legacy = data.legacy();
                let mut compact = DateColumn::new(rows);
                for row in 0..legacy.values.len() {
                    compact.push(legacy.get(row)?.map(String::as_str));
                }
                *data = compact;
            }
            if let (Vector::Decimal(template), Vector::Decimal(data)) = (&*column, &mut decoded) {
                let mut compact = match template {
                    DecimalColumn::Narrow(_, scale) => {
                        DecimalColumn::Narrow(VectorData::new(rows), *scale)
                    }
                    DecimalColumn::Fixed(_, scale) => {
                        DecimalColumn::Fixed(VectorData::new(rows), *scale)
                    }
                    DecimalColumn::Legacy(_) => DecimalColumn::Legacy(VectorData::new(rows)),
                };
                for row in 0..data.len() {
                    let value = match data.value(row)? {
                        BatchValue::Null => None,
                        BatchValue::Decimal(value) => Some(DecimalValue::Fixed(value)),
                        BatchValue::DecimalText(value) => {
                            Some(DecimalValue::Wide(value.to_owned()))
                        }
                        _ => unreachable!(),
                    };
                    compact.push(value);
                }
                *data = compact;
            }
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
                BatchValue::DateDays(v) => StoredValue::Date(date_from_days(v)),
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
        if let (Some(Vector::Date(values)), BatchValue::DateDays(value)) =
            (self.columns.get_mut(column), value)
        {
            values.push_days(value);
            return Ok(());
        }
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

    pub(crate) fn count_valid(&self, column: usize, selection: &[u32]) -> Option<usize> {
        let column = self.columns.get(column)?;
        if column.len() != self.rows {
            return None;
        }
        let bits = match column {
            Vector::Int(v) | Vector::Time(v) => v.validity.as_deref(),
            Vector::UInt(v) => v.validity.as_deref(),
            Vector::Float(v) => v.validity.as_deref(),
            Vector::Decimal(DecimalColumn::Narrow(v, _)) => v.validity.as_deref(),
            Vector::Decimal(DecimalColumn::Fixed(v, _)) => v.validity.as_deref(),
            Vector::Decimal(DecimalColumn::Legacy(v)) => v.validity.as_deref(),
            Vector::Date(DateColumn::Days(v)) => v.validity.as_deref(),
            Vector::Date(DateColumn::Legacy(v)) | Vector::DateTime(v) | Vector::Timestamp(v) => {
                v.validity.as_deref()
            }
            Vector::Text(v) => v.validity.as_deref(),
            _ => return None,
        };
        if let Some(bits) = bits {
            let mut count = 0;
            for &row in selection {
                let row = row as usize;
                if row >= self.rows {
                    return None;
                }
                count += usize::from(bits[row / 64] & (1 << (row % 64)) != 0);
            }
            Some(count)
        } else {
            Some(selection.len())
        }
    }

    pub(crate) fn select_ordered_values(
        &self,
        column: usize,
        mut predicate: impl FnMut(BatchValue<'_>) -> Option<bool>,
    ) -> Option<Vec<u32>> {
        let column = self.columns.get(column)?;
        if column.len() != self.rows {
            return None;
        }
        let mut selected = Vec::with_capacity(self.rows);
        macro_rules! select {
            ($data:expr, $value:expr) => {{
                let data = $data;
                if let Some(valid) = &data.validity {
                    for (row, value) in data.values.iter().enumerate() {
                        if valid[row / 64] & (1 << (row % 64)) != 0 && predicate($value(value))? {
                            selected.push(row as u32);
                        }
                    }
                } else {
                    for (row, value) in data.values.iter().enumerate() {
                        if predicate($value(value))? {
                            selected.push(row as u32);
                        }
                    }
                }
            }};
        }
        match column {
            Vector::UInt(data) => select!(data, |v: &u64| BatchValue::UInt(*v)),
            Vector::Float(data) => select!(data, |v: &f64| BatchValue::Float(*v)),
            Vector::Date(DateColumn::Days(data)) => {
                select!(data, |v: &i32| BatchValue::DateDays(*v))
            }
            Vector::Text(data) => {
                for row in 0..self.rows {
                    if let Some(value) = data.get(row).ok()?
                        && predicate(BatchValue::Text(value))?
                    {
                        selected.push(row as u32);
                    }
                }
            }
            _ => return None,
        }
        Some(selected)
    }

    pub(crate) fn select_null_values(&self, column: usize, negated: bool) -> Option<Vec<u32>> {
        let column = self.columns.get(column)?;
        if matches!(column, Vector::Ignored) || column.len() != self.rows {
            return None;
        }
        let mut selected = Vec::new();
        for row in 0..self.rows {
            if column.value(row).ok()?.is_null() != negated {
                selected.push(row as u32);
            }
        }
        Some(selected)
    }

    pub(crate) fn select_date_days(
        &self,
        column: usize,
        predicate: impl Fn(i32) -> bool,
    ) -> Option<Vec<u32>> {
        let Vector::Date(DateColumn::Days(data)) = self.columns.get(column)? else {
            return None;
        };
        if data.values.len() != self.rows {
            return None;
        }
        let mut selected = Vec::with_capacity(data.values.len());
        if let Some(valid) = &data.validity {
            for (row, &value) in data.values.iter().enumerate() {
                if valid[row / 64] & (1 << (row % 64)) != 0 && predicate(value) {
                    selected.push(row as u32);
                }
            }
        } else {
            for (row, &value) in data.values.iter().enumerate() {
                if predicate(value) {
                    selected.push(row as u32);
                }
            }
        }
        Some(selected)
    }

    pub(crate) fn select_fixed_decimal(
        &self,
        column: usize,
        mut predicate: impl FnMut(FixedDecimal) -> Option<bool>,
    ) -> Option<Vec<u32>> {
        fn select<T: Copy + Into<i128>>(
            data: &VectorData<T>,
            scale: usize,
            predicate: &mut impl FnMut(FixedDecimal) -> Option<bool>,
        ) -> Option<Vec<u32>> {
            let mut selected = Vec::with_capacity(data.values.len());
            if let Some(valid) = &data.validity {
                for (row, &coefficient) in data.values.iter().enumerate() {
                    if valid[row / 64] & (1 << (row % 64)) != 0
                        && predicate(FixedDecimal {
                            coefficient: coefficient.into(),
                            scale,
                        })?
                    {
                        selected.push(row as u32);
                    }
                }
            } else {
                for (row, &coefficient) in data.values.iter().enumerate() {
                    if predicate(FixedDecimal {
                        coefficient: coefficient.into(),
                        scale,
                    })? {
                        selected.push(row as u32);
                    }
                }
            }
            Some(selected)
        }
        match self.columns.get(column)? {
            Vector::Decimal(DecimalColumn::Narrow(data, scale))
                if data.values.len() == self.rows =>
            {
                select(data, *scale, &mut predicate)
            }
            Vector::Decimal(DecimalColumn::Fixed(data, scale))
                if data.values.len() == self.rows =>
            {
                select(data, *scale, &mut predicate)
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
    DateDays(i32),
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
            Self::DateDays(value) => Cell::Date(date_from_days(value)),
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
            (Self::DateDays(left), Cell::Date(right)) => canonical_date_days(right) == Some(left),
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

pub(crate) fn cte_telemetry_enabled() -> bool {
    #[cfg(test)]
    if let Some(enabled) = TEST_CTE_TELEMETRY.get() {
        return enabled;
    }
    std::env::var_os("MORS_CTE_TELEMETRY").is_some_and(|value| value == "1")
}

pub(crate) fn join_events_enabled() -> bool {
    std::env::var_os("MORS_JOIN_EVENTS").is_some_and(|value| value == "1")
}

struct QueryContext {
    id: String,
    retry: Option<JoinRetryContext>,
}

#[derive(Clone)]
pub(crate) struct JoinRetryContext {
    pub edge: u64,
    pub carrier: &'static str,
    pub retry_from: Option<u64>,
    pub root: std::rc::Rc<std::cell::Cell<Option<u64>>>,
}

thread_local! {
    static CURRENT_QUERY_ID: RefCell<Option<QueryContext>> = const { RefCell::new(None) };
    #[cfg(test)]
    pub(crate) static TEST_CTE_TELEMETRY: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    #[cfg(test)]
    pub(crate) static TEST_CTE_QUERY_ID_BUILDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub(crate) struct JoinRetryGuard {
    previous: Option<Option<JoinRetryContext>>,
}

impl JoinRetryGuard {
    pub(crate) fn start(context: JoinRetryContext) -> Self {
        let previous = CURRENT_QUERY_ID.with(|current| {
            current
                .borrow_mut()
                .as_mut()
                .map(|query| query.retry.replace(context))
        });
        Self { previous }
    }
}

impl Drop for JoinRetryGuard {
    fn drop(&mut self) {
        if let Some(previous) = self.previous.take() {
            CURRENT_QUERY_ID.with(|current| {
                if let Some(query) = current.borrow_mut().as_mut() {
                    query.retry = previous;
                }
            });
        }
    }
}

pub(crate) fn join_retry_context() -> Option<JoinRetryContext> {
    CURRENT_QUERY_ID.with(|current| current.borrow().as_ref()?.retry.clone())
}

/// Associates all synchronous storage/execution events with the outer SQL statement.
pub(crate) struct QueryTelemetry {
    previous: Option<Option<QueryContext>>,
}

impl QueryTelemetry {
    pub(crate) fn start(query_id: &str) -> Self {
        if !telemetry_enabled()
            && !cte_telemetry_enabled()
            && !join_events_enabled()
            && !std::env::var_os("MORS_EXEC_ROUTE_TRACE").is_some_and(|v| v == "1")
        {
            return Self { previous: None };
        }
        let previous = CURRENT_QUERY_ID.with(|current| {
            current.replace(Some(QueryContext {
                id: query_id.to_owned(),
                retry: None,
            }))
        });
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

#[cfg(test)]
pub(crate) fn test_has_query_id() -> bool {
    CURRENT_QUERY_ID.with(|current| current.borrow().is_some())
}

#[cfg_attr(test, track_caller)]
pub(crate) fn telemetry_query_id() -> String {
    #[cfg(test)]
    if std::panic::Location::caller()
        .file()
        .ends_with("execute/cte.rs")
    {
        TEST_CTE_QUERY_ID_BUILDS.set(TEST_CTE_QUERY_ID_BUILDS.get() + 1);
    }
    CURRENT_QUERY_ID.with(|current| {
        current
            .borrow()
            .as_ref()
            .map_or_else(|| "null".to_string(), |query| format!("\"{}\"", query.id))
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SlotId(pub(crate) u16);

pub(crate) enum SelectionVector {
    Range { start: u32, len: u32 },
    Indices(ChargedIndices),
}
pub(crate) struct ChargedIndices {
    rows: Vec<u32>,
    ticket: lease::Reservation,
}
impl SelectionVector {
    pub(crate) fn from_indices(budget: &lease::Budget, rows: &[u32]) -> Result<Self> {
        let bytes = rows
            .len()
            .checked_mul(std::mem::size_of::<u32>())
            .ok_or_else(|| bad("selection too large"))?;
        let ticket = budget.reserve(bytes)?;
        Ok(Self::Indices(ChargedIndices {
            rows: rows.to_vec(),
            ticket,
        }))
    }
    pub(crate) fn copy_for(&self, budget: &lease::Budget) -> Result<Self> {
        match self {
            Self::Range { start, len } => Ok(Self::Range {
                start: *start,
                len: *len,
            }),
            Self::Indices(indices) => Self::from_indices(budget, &indices.rows),
        }
    }
    pub(crate) fn belongs_to(&self, budget: &lease::Budget) -> bool {
        match self {
            Self::Range { .. } => true,
            Self::Indices(v) => v.ticket.budget().same_as(budget),
        }
    }
    pub(crate) fn len(&self) -> usize {
        match self {
            Self::Range { len, .. } => *len as usize,
            Self::Indices(v) => v.rows.len(),
        }
    }
    fn validate(&self, domain: u32) -> Result<()> {
        let valid = match self {
            Self::Range { start, len } => start.checked_add(*len).is_some_and(|end| end <= domain),
            Self::Indices(v) => v.rows.iter().all(|i| *i < domain),
        };
        if valid {
            Ok(())
        } else {
            Err(bad("invalid selection"))
        }
    }
    pub(crate) fn get(&self, row: usize) -> Result<u32> {
        match self {
            Self::Range { start, len } if row < *len as usize => start
                .checked_add(row as u32)
                .ok_or_else(|| bad("invalid selection row")),
            Self::Indices(v) => v
                .rows
                .get(row)
                .copied()
                .ok_or_else(|| bad("invalid selection row")),
            _ => Err(bad("invalid selection row")),
        }
    }
}
pub(crate) struct TypedScalar {
    kind: Kind,
    value: Cell,
    _reservation: Option<lease::Reservation>,
}
impl TypedScalar {
    pub(crate) fn batch_value(&self) -> BatchValue<'_> {
        // Avoid repeatedly scanning an unbounded constant merely to recognise
        // its fixed representation; the B2 callers reject this text directly.
        match &self.value {
            Cell::Decimal(s) if s.len() > 128 || s.contains(['e', 'E']) => {
                BatchValue::DecimalText(s)
            }
            _ => BatchValue::from_cell(&self.value),
        }
    }
    pub(crate) fn new(kind: Kind, value: Cell) -> Result<Self> {
        let valid = match &value {
            Cell::Null => true,
            Cell::Int(_) => kind == Kind::Bool || (kind.is_integer() && kind != Kind::Uint64),
            Cell::UInt(_) => kind == Kind::Uint64,
            Cell::Float(_) => matches!(kind, Kind::Float | Kind::Float32),
            Cell::Decimal(_) => matches!(kind, Kind::Decimal(..)),
            Cell::Date(_) => kind == Kind::Date,
            Cell::DateTime(_) => matches!(kind, Kind::DateTime(_)),
            Cell::Timestamp(_) => matches!(kind, Kind::Timestamp(_)),
            Cell::Time(_) => matches!(kind, Kind::Time(_)),
            Cell::Json(_) => kind == Kind::Json,
            Cell::Text(_) => kind.is_text(),
            Cell::Binary(_) => kind.is_binary(),
            Cell::Vector(_) => matches!(kind, Kind::Vector(_)),
            Cell::Vector64(_) => matches!(kind, Kind::Vector64(_)),
        };
        if !valid {
            return Err(bad("scalar type mismatch"));
        }
        Ok(Self {
            kind,
            value,
            _reservation: None,
        })
    }
    pub(crate) fn kind(&self) -> &Kind {
        &self.kind
    }
    pub(crate) fn value(&self) -> &Cell {
        &self.value
    }
    pub(crate) fn with_reservation(mut self, reservation: lease::Reservation) -> Self {
        self._reservation = Some(reservation);
        self
    }
}
pub(crate) enum ChunkVector {
    Flat(lease::FlatLease),
    #[cfg(test)]
    Const(TypedScalar),
    #[cfg(test)]
    Dict {
        child: lease::FlatLease,
        indices: SelectionVector,
    },
}
impl ChunkVector {
    pub(crate) fn matches_cte_kind(&self, kind: &Kind) -> bool {
        match self {
            Self::Flat(value) => value.matches_cte_kind(kind),
            #[cfg(test)]
            _ => false,
        }
    }

    #[cfg(test)]
    pub(crate) fn belongs_to(&self, budget: &lease::Budget) -> bool {
        match self {
            Self::Flat(v) => v.belongs_to(budget),
            Self::Const(v) => v
                ._reservation
                .as_ref()
                .is_none_or(|r| r.budget().same_as(budget)),
            Self::Dict { child, indices } => child.belongs_to(budget) && indices.belongs_to(budget),
        }
    }
    #[cfg(test)]
    pub(crate) fn from_batch(batch: DataBatch, ticket: lease::Reservation) -> Result<Self> {
        let mut charged = lease::FlatLease::from_batch(lease::Owner {
            batch,
            _ticket: ticket,
        })?;
        if charged.columns.len() != 1 {
            return Err(bad("expected one output column"));
        }
        Ok(charged.columns.remove(0))
    }
    pub(crate) fn value(&self, row: usize) -> Result<BatchValue<'_>> {
        match self {
            Self::Flat(v) => v.value(row),
            #[cfg(test)]
            Self::Const(v) => Ok(v.batch_value()),
            #[cfg(test)]
            Self::Dict { child, indices } => child.value(indices.get(row)? as usize),
        }
    }
}
pub(crate) struct DataChunk {
    columns: Vec<ChunkVector>,
    _columns_ticket: lease::Reservation,
    physical_len: u32,
    selected: SelectionVector,
    budget: lease::Budget,
}
impl DataChunk {
    #[cfg(test)]
    pub(crate) fn new(
        columns: Vec<ChunkVector>,
        physical_len: u32,
        budget: lease::Budget,
    ) -> Result<Self> {
        let bytes = columns
            .capacity()
            .checked_mul(std::mem::size_of::<ChunkVector>())
            .ok_or_else(|| Error::resource("batch column slots overflow"))?;
        let ticket = budget.reserve(bytes)?;
        Self::from_charged_columns(
            lease::ChargedColumns { columns, ticket },
            physical_len,
            budget,
        )
    }
    fn from_charged_columns(
        charged: lease::ChargedColumns,
        physical_len: u32,
        budget: lease::Budget,
    ) -> Result<Self> {
        for column in &charged.columns {
            match column {
                ChunkVector::Flat(flat) if flat.len() != physical_len as usize => {
                    return Err(bad("invalid column length"));
                }
                #[cfg(test)]
                ChunkVector::Dict { child, indices } => {
                    if !indices.belongs_to(&budget) {
                        return Err(bad("dictionary budget mismatch"));
                    }
                    if indices.len() != physical_len as usize {
                        return Err(bad("invalid dictionary length"));
                    }
                    indices.validate(
                        u32::try_from(child.len()).map_err(|_| bad("child too large"))?,
                    )?;
                }
                _ => {}
            }
        }
        let lease::ChargedColumns { columns, ticket } = charged;
        Ok(Self {
            columns,
            _columns_ticket: ticket,
            physical_len,
            selected: SelectionVector::Range {
                start: 0,
                len: physical_len,
            },
            budget,
        })
    }
    #[cfg(test)]
    pub(crate) fn physical_len(&self) -> u32 {
        self.physical_len
    }
    pub(crate) fn columns(&self) -> &[ChunkVector] {
        &self.columns
    }
    /// Metrics for a single-owner CTE batch; do not retain an additional lease.
    pub(crate) fn cte_allocation(&self) -> Option<(usize, usize, usize)> {
        #[cfg(not(test))]
        let ChunkVector::Flat(first) = self.columns.first()?;
        #[cfg(test)]
        let ChunkVector::Flat(first) = self.columns.first()? else {
            return None;
        };
        if !self
            .columns
            .iter()
            .all(|column| matches!(column, ChunkVector::Flat(flat) if flat.same_owner(first)))
        {
            return None;
        }
        let (payload, capacity, owner_budget) = first.cte_allocation()?;
        Some((
            payload,
            capacity + self.columns.capacity() * std::mem::size_of::<ChunkVector>(),
            owner_budget + self._columns_ticket.bytes(),
        ))
    }

    pub(crate) fn cte_slot_width(&self, slot: SlotId) -> Option<usize> {
        match self.columns.get(slot.0 as usize)? {
            ChunkVector::Flat(flat) => flat.cte_slot_width(),
            #[cfg(test)]
            _ => None,
        }
    }
    pub(crate) fn selected(&self) -> &SelectionVector {
        &self.selected
    }
    pub(crate) fn budget(&self) -> &lease::Budget {
        &self.budget
    }
    pub(crate) fn from_batch(batch: DataBatch, ticket: lease::Reservation) -> Result<Self> {
        let owner = lease::Owner {
            batch,
            _ticket: ticket,
        };
        let physical_len = u32::try_from(owner.batch.rows).map_err(|_| bad("batch too large"))?;
        let budget = owner._ticket.budget();
        let columns = lease::FlatLease::from_batch(owner)?;
        Self::from_charged_columns(columns, physical_len, budget)
    }
    pub(crate) fn select(&mut self, rows: SelectionVector) -> Result<()> {
        if !rows.belongs_to(&self.budget) {
            return Err(bad("selection budget mismatch"));
        }
        rows.validate(u32::try_from(self.selected.len()).map_err(|_| bad("selection too large"))?)?;
        if let (SelectionVector::Range { start: base, .. }, SelectionVector::Range { start, len }) =
            (&self.selected, &rows)
        {
            let start = base
                .checked_add(*start)
                .ok_or_else(|| bad("invalid selection"))?;
            self.selected = SelectionVector::Range { start, len: *len };
            return Ok(());
        }
        let bytes = rows
            .len()
            .checked_mul(std::mem::size_of::<u32>())
            .ok_or_else(|| bad("selection too large"))?;
        let ticket = self.budget.reserve(bytes)?;
        let mut indices = Vec::with_capacity(rows.len());
        for i in 0..rows.len() {
            indices.push(self.selected.get(rows.get(i)? as usize)?);
        }
        self.selected = SelectionVector::Indices(ChargedIndices {
            rows: indices,
            ticket,
        });
        Ok(())
    }
    pub(crate) fn project_selected_from(
        &self,
        other: Option<&Self>,
        sources: &[(bool, usize)],
    ) -> Result<Self> {
        if let Some(other) = other
            && (!self.budget.same_as(&other.budget) || self.physical_len != other.physical_len)
        {
            return Err(bad("projected chunk domain mismatch"));
        }
        let mut columns = Vec::with_capacity(sources.len());
        let bytes = columns
            .capacity()
            .checked_mul(std::mem::size_of::<ChunkVector>())
            .ok_or_else(|| Error::resource("batch column slots overflow"))?;
        let ticket = self.budget.reserve(bytes)?;
        for &(from_other, slot) in sources {
            let source = if from_other {
                other.ok_or_else(|| bad("missing secondary chunk"))?
            } else {
                self
            };
            let vector = match source
                .columns
                .get(slot)
                .ok_or_else(|| bad("invalid projected slot"))?
            {
                ChunkVector::Flat(flat) => ChunkVector::Flat(flat.clone()),
                #[cfg(test)]
                ChunkVector::Const(scalar) => ChunkVector::Const(TypedScalar::new(
                    scalar.kind().clone(),
                    scalar.value().clone(),
                )?),
                #[cfg(test)]
                ChunkVector::Dict { child, indices } => ChunkVector::Dict {
                    child: child.clone(),
                    indices: indices.copy_for(&self.budget)?,
                },
            };
            columns.push(vector);
        }
        let mut chunk = Self::from_charged_columns(
            lease::ChargedColumns { columns, ticket },
            self.physical_len,
            self.budget.clone(),
        )?;
        chunk.select(self.selected.copy_for(&self.budget)?)?;
        Ok(chunk)
    }
    pub(crate) fn value(&self, column: SlotId, row: usize) -> Result<BatchValue<'_>> {
        let physical = self.selected.get(row)?;
        if physical >= self.physical_len {
            return Err(bad("invalid physical row"));
        }
        let col = self
            .columns
            .get(column.0 as usize)
            .ok_or_else(|| bad("invalid slot"))?;
        col.value(physical as usize)
    }
}

#[cfg(test)]
mod fast_scan_tests {
    use super::*;

    #[test]
    fn fixed_date_roundtrips_every_canonical_day_and_legacy_values() {
        let start = canonical_date_days("0000-01-01").unwrap();
        let end = canonical_date_days("9999-12-31").unwrap();
        for day in start..=end {
            assert_eq!(canonical_date_days(&date_from_days(day)), Some(day));
        }
        for invalid in ["1900-02-29", "0000-00-00", "2024-2-29", "10000-01-01"] {
            assert_eq!(canonical_date_days(invalid), None);
        }
        let mut dates = DateColumn::new(5);
        for date in [
            Some("0000-01-01"),
            Some("2024-02-29"),
            None,
            Some("9999-12-31"),
        ] {
            dates.push(date);
        }
        assert!(matches!(dates, DateColumn::Days(_)));
        let json = serde_json::to_vec(&dates).unwrap();
        let restored: DateColumn = serde_json::from_slice(&json).unwrap();
        for row in 0..dates.len() {
            assert_eq!(
                dates.value(row).unwrap().into_cell(),
                restored.value(row).unwrap().into_cell()
            );
        }
        dates.push(Some("0000-00-00"));
        assert!(matches!(dates, DateColumn::Legacy(_)));
        assert_eq!(
            dates.value(4).unwrap().into_cell(),
            Cell::Date("0000-00-00".into())
        );
    }

    #[test]
    fn decimal_column_width_fallback_and_legacy_json() {
        for (kind, narrow) in [(Kind::Decimal(15, 2), true), (Kind::Decimal(38, 2), false)] {
            let mut column = DecimalColumn::new(&kind, 4);
            for value in [Some(-12345), None, Some(0), Some(42)] {
                column.push(value.map(|coefficient| {
                    DecimalValue::Fixed(FixedDecimal {
                        coefficient,
                        scale: 2,
                    })
                }));
            }
            assert_eq!(matches!(column, DecimalColumn::Narrow(..)), narrow);
            assert_eq!(matches!(column, DecimalColumn::Fixed(..)), !narrow);
            let encoded = serde_json::to_vec(&column).unwrap();
            let legacy: VectorData<DecimalValue> = serde_json::from_slice(&encoded).unwrap();
            assert_eq!(legacy.values.len(), 4);
            assert!(!legacy.is_valid(1));
            let decoded: DecimalColumn = serde_json::from_slice(&encoded).unwrap();
            for row in 0..4 {
                assert_eq!(
                    column.value(row).unwrap().into_cell(),
                    decoded.value(row).unwrap().into_cell()
                );
            }
            let tail = column.split_off(2);
            assert_eq!(column.len(), 2);
            assert_eq!(
                tail.value(1).unwrap().into_cell(),
                Cell::Decimal("0.42".into())
            );
            column.push(Some(DecimalValue::Fixed(FixedDecimal {
                coefficient: 1,
                scale: 3,
            })));
            assert!(matches!(column, DecimalColumn::Legacy(_)));
            assert_eq!(
                column.value(2).unwrap().into_cell(),
                Cell::Decimal("0.001".into())
            );
        }
        let mut narrow = DecimalColumn::new(&Kind::Decimal(18, 0), 1);
        narrow.push(Some(DecimalValue::Fixed(FixedDecimal {
            coefficient: i128::from(i64::MAX) + 1,
            scale: 0,
        })));
        assert!(matches!(narrow, DecimalColumn::Legacy(_)));
        let mut wide = DecimalColumn::new(&Kind::Decimal(65, 2), 1);
        wide.push(Some(DecimalValue::Wide(
            "123456789012345678901234567890123456789.12".into(),
        )));
        assert!(matches!(wide, DecimalColumn::Legacy(_)));
    }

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
            Ok(BatchValue::DateDays(value)) => format!("date:{}", date_from_days(*value)),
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
