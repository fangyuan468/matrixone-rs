//! Typed column batches shared by storage scans and compiled execution.
pub(crate) mod column_result;
pub(crate) mod lease;
use crate::decimal::FixedDecimal;
use crate::types::*;
use serde::de::{Error as _, Visitor};
use serde::{Deserialize, Deserializer};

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
}

impl<T: Default> VectorData<T> {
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
        Ok(self.is_valid(row).then_some(value))
    }
}

impl<T> VectorData<T> {
    fn is_valid(&self, row: usize) -> bool {
        self.validity
            .as_ref()
            .is_none_or(|bits| bits[row / 64] & (1 << (row % 64)) != 0)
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
    let mut out = [0; 10];
    format_date_days(days, &mut out);
    String::from_utf8(out.to_vec()).expect("date ASCII")
}
pub fn format_date_days(days: i32, out: &mut [u8; 10]) {
    use chrono::Datelike;
    use std::io::Write;
    let date = chrono::NaiveDate::from_num_days_from_ce_opt(days).expect("validated date days");
    write!(
        &mut out[..],
        "{:04}-{:02}-{:02}",
        date.year(),
        date.month(),
        date.day()
    )
    .expect("validated date")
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
    Projected(VectorData<RawCell>),
}

pub(crate) enum FixedColumnSlice<'a> {
    Int(&'a [i64], Option<&'a [u64]>, usize),
    UInt(&'a [u64], Option<&'a [u64]>, usize),
    Float(&'a [f64], Option<&'a [u64]>, usize),
    DateDays(&'a [i32], Option<&'a [u64]>, usize),
    Decimal64(&'a [i64], usize, Option<&'a [u64]>, usize),
    Decimal128(&'a [i128], usize, Option<&'a [u64]>, usize),
}

impl Vector {
    pub(crate) fn fixed_slice(&self, start: usize, len: usize) -> Option<FixedColumnSlice<'_>> {
        let end = start.checked_add(len)?;
        match self {
            Self::Int(v) => Some(FixedColumnSlice::Int(
                v.values.get(start..end)?,
                v.validity.as_deref(),
                start,
            )),
            Self::UInt(v) => Some(FixedColumnSlice::UInt(
                v.values.get(start..end)?,
                v.validity.as_deref(),
                start,
            )),
            Self::Float(v) => Some(FixedColumnSlice::Float(
                v.values.get(start..end)?,
                v.validity.as_deref(),
                start,
            )),
            Self::Date(DateColumn::Days(v)) => Some(FixedColumnSlice::DateDays(
                v.values.get(start..end)?,
                v.validity.as_deref(),
                start,
            )),
            Self::Decimal(DecimalColumn::Narrow(v, scale)) => Some(FixedColumnSlice::Decimal64(
                v.values.get(start..end)?,
                *scale,
                v.validity.as_deref(),
                start,
            )),
            Self::Decimal(DecimalColumn::Fixed(v, scale)) => Some(FixedColumnSlice::Decimal128(
                v.values.get(start..end)?,
                *scale,
                v.validity.as_deref(),
                start,
            )),
            _ => None,
        }
    }

    pub(crate) fn validity_bitmap(&self) -> Option<Option<&[u64]>> {
        match self {
            Self::Ignored => None,
            Self::Int(v) | Self::Time(v) => Some(v.validity.as_deref()),
            Self::UInt(v) => Some(v.validity.as_deref()),
            Self::Float(v) => Some(v.validity.as_deref()),
            Self::Date(DateColumn::Days(v)) => Some(v.validity.as_deref()),
            Self::Date(DateColumn::Legacy(v)) | Self::DateTime(v) | Self::Timestamp(v) => {
                Some(v.validity.as_deref())
            }
            Self::Decimal(DecimalColumn::Narrow(v, _)) => Some(v.validity.as_deref()),
            Self::Decimal(DecimalColumn::Fixed(v, _)) => Some(v.validity.as_deref()),
            Self::Decimal(DecimalColumn::Legacy(v)) => Some(v.validity.as_deref()),
            Self::Text(v) => Some(v.validity.as_deref()),
            Self::Binary(v)
            | Self::Json(v)
            | Self::Float32(v)
            | Self::Vector64(v)
            | Self::Projected(v) => Some(v.validity.as_deref()),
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
            Self::Vector64(values) | Self::Projected(values) => values.values.len(),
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
            Self::Projected(values) => values
                .get(row)?
                .and_then(|raw| raw.0.as_ref())
                .map_or(BatchValue::Null, BatchValue::Cell),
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
}

impl DataBatch {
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

    #[cfg(test)]
    pub(crate) fn new_gather(schema: &Schema) -> Result<Self> {
        Self::with_capacity(schema, None, 0)
    }

    pub(crate) fn with_capacity(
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
        Ok(Self { columns, rows: 0 })
    }

    pub(crate) fn complete_columns(&self) -> bool {
        self.columns.iter().all(|c| c.len() == self.rows)
    }

    /// Materialize only key vectors from an intermediate row group. The rows
    /// remain owned by the caller for residual evaluation and output.
    #[cfg(test)]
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

    pub(crate) fn push_projected_exec_value(&mut self, column: usize, value: &Cell) -> Result<()> {
        // SQL projections can carry text and binary byte strings in the
        // same column. Saved SHOW results can also carry numeric cells under
        // a text heading. Preserve their values without changing metadata.
        if matches!(
            (self.columns.get(column), value),
            (
                Some(Vector::Text(_)),
                Cell::Binary(_) | Cell::Int(_) | Cell::UInt(_) | Cell::Float(_)
            ) | (Some(Vector::Binary(_)), Cell::Text(_))
                | (Some(Vector::Int(_)), Cell::UInt(_))
        ) {
            let old = &self.columns[column];
            let mut raw = VectorData::new(old.len() + 1);
            for row in 0..old.len() {
                let cell = old.value(row)?;
                raw.push((!cell.is_null()).then(|| RawCell(Some(cell.into_cell()))));
            }
            self.columns[column] = Vector::Projected(raw);
        }
        if let Some(Vector::Projected(raw)) = self.columns.get_mut(column) {
            raw.push((*value != Cell::Null).then(|| RawCell(Some(value.clone()))));
            return Ok(());
        }
        self.push_projected_value(column, value)
    }

    pub(crate) fn push_projected_text(&mut self, column: usize, value: Option<&str>) -> Result<()> {
        match self.columns.get_mut(column) {
            Some(Vector::Text(text)) => {
                text.push(value);
                Ok(())
            }
            _ => match value {
                Some(s) => self.push_projected_exec_value(column, &Cell::Text(s.to_owned())),
                None => self.push_projected_exec_value(column, &Cell::Null),
            },
        }
    }

    pub(crate) fn push_projected_int(&mut self, column: usize, value: Option<i64>) -> Result<()> {
        match self.columns.get_mut(column) {
            Some(Vector::Int(values)) => {
                values.push(value);
                Ok(())
            }
            _ => match value {
                Some(v) => self.push_projected_exec_value(column, &Cell::Int(v)),
                None => self.push_projected_exec_value(column, &Cell::Null),
            },
        }
    }

    pub(crate) fn push_projected_uint(&mut self, column: usize, value: Option<u64>) -> Result<()> {
        match self.columns.get_mut(column) {
            Some(Vector::UInt(values)) => {
                values.push(value);
                Ok(())
            }
            _ => match value {
                Some(v) => self.push_projected_exec_value(column, &Cell::UInt(v)),
                None => self.push_projected_exec_value(column, &Cell::Null),
            },
        }
    }

    pub(crate) fn push_projected_float(&mut self, column: usize, value: Option<f64>) -> Result<()> {
        match self.columns.get_mut(column) {
            Some(Vector::Float(values)) => {
                values.push(value);
                Ok(())
            }
            _ => match value {
                Some(v) => self.push_projected_exec_value(column, &Cell::Float(v)),
                None => self.push_projected_exec_value(column, &Cell::Null),
            },
        }
    }

    pub(crate) fn set_projected_rows(&mut self, rows: usize) {
        self.rows = rows;
    }

    pub(crate) fn push_projected_fixed(
        &mut self,
        column: usize,
        value: BatchValue<'_>,
    ) -> Result<()> {
        match (self.columns.get_mut(column), value) {
            (Some(Vector::Int(values)), BatchValue::Null) => {
                values.push(None);
                return Ok(());
            }
            (Some(Vector::Int(values)), BatchValue::Int(v)) => {
                values.push(Some(v));
                return Ok(());
            }
            (Some(Vector::UInt(values)), BatchValue::Null) => {
                values.push(None);
                return Ok(());
            }
            (Some(Vector::UInt(values)), BatchValue::UInt(v)) => {
                values.push(Some(v));
                return Ok(());
            }
            (Some(Vector::Float(values)), BatchValue::Null) => {
                values.push(None);
                return Ok(());
            }
            (Some(Vector::Float(values)), BatchValue::Float(v)) => {
                values.push(Some(v));
                return Ok(());
            }
            (Some(Vector::Text(values)), BatchValue::Null) => {
                values.push(None);
                return Ok(());
            }
            (Some(Vector::Text(values)), BatchValue::Text(v)) => {
                values.push(Some(v));
                return Ok(());
            }
            (Some(Vector::Date(values)), BatchValue::DateDays(value)) => {
                values.push_days(value);
                return Ok(());
            }
            (Some(Vector::Decimal(values)), BatchValue::Decimal(value)) => {
                values.push(Some(DecimalValue::Fixed(value)));
                return Ok(());
            }
            _ => {}
        }
        self.push_projected_exec_value(column, &value.into_cell())
    }

    pub(crate) fn empty_projection(schema: &Schema, mask: &[bool], rows: usize) -> Result<Self> {
        debug_assert!(mask.iter().all(|&selected| !selected));
        debug_assert!(rows <= BATCH_ROWS);
        let mut batch = Self::new(schema, Some(mask))?;
        batch.rows = rows;
        Ok(batch)
    }

    pub(crate) fn finish_projected_row(&mut self) {
        self.rows += 1;
    }

    pub(crate) fn rows(&self) -> usize {
        self.rows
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

    #[cfg(test)]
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

    #[cfg(test)]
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

    #[cfg(test)]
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

    #[cfg(test)]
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

#[cfg(test)]
#[derive(Clone, Copy)]
pub(crate) enum RowRef<'a> {
    Cells(&'a [Cell]),
    Batch(BatchRow<'a>),
}

#[cfg(test)]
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
    pub(crate) fn flat_fixed_slice(&self) -> Option<FixedColumnSlice<'_>> {
        match self {
            Self::Flat(v) => v.fixed_slice(),
            #[cfg(test)]
            Self::Const(_) | Self::Dict { .. } => None,
        }
    }
    pub(crate) fn flat_validity(&self) -> Option<(Option<&[u64]>, usize)> {
        match self {
            Self::Flat(v) => v.validity_slice(),
            #[cfg(test)]
            Self::Const(_) | Self::Dict { .. } => None,
        }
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
            let mut decoded: DecimalColumn = serde_json::from_slice(&encoded).unwrap();
            for row in 0..4 {
                assert_eq!(
                    column.value(row).unwrap().into_cell(),
                    decoded.value(row).unwrap().into_cell()
                );
            }
            decoded.push(Some(DecimalValue::Fixed(FixedDecimal {
                coefficient: 1,
                scale: 3,
            })));
            assert!(matches!(decoded, DecimalColumn::Legacy(_)));
            assert_eq!(
                decoded.value(4).unwrap().into_cell(),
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
            for i in 0..130 {
                let actual = decoded.get(i).unwrap().copied();
                assert_eq!(actual, (!nulls.contains(&i)).then_some(i as i64));
            }
            decoded.push(Some(42));
            assert_eq!(decoded.get(130).unwrap(), Some(&42));
            assert_eq!(decoded.is_valid(0), !nulls.contains(&0));
            assert!(decoded.is_valid(130));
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
        assert_eq!(decoded.get(1).unwrap(), values[1]);
        decoded.push(None);
        decoded.push(Some("later"));
        assert_eq!(decoded.get(5).unwrap(), None);
        assert_eq!(decoded.get(6).unwrap(), Some("later"));
    }

    #[test]
    fn compact_text_validity_handles_word_boundaries() {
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
        assert!(
            serde_json::from_str::<Vector>(r#"{"Text":{"values":["a"],"validity":[]}}"#).is_err()
        );
    }

    fn field(name: &str, kind: Kind) -> Field {
        Field {
            origin_name: None,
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

    #[test]
    fn column_result_selection_and_dates() {
        use super::column_result::{ColumnCell, ColumnChunkView};
        use super::{
            ChunkVector, DataChunk, SelectionVector, date_from_days, format_date_days, lease,
        };
        use crate::types::Cell;
        use chrono::Datelike;
        for date in [
            "0001-01-01",
            "1900-02-28",
            "1900-03-01",
            "2000-02-29",
            "2024-02-29",
            "9999-12-31",
        ] {
            let days = date
                .parse::<chrono::NaiveDate>()
                .unwrap()
                .num_days_from_ce();
            let mut buf = [0; 10];
            format_date_days(days, &mut buf);
            assert_eq!(buf, date.as_bytes());
            assert_eq!(buf, date_from_days(days).as_bytes());
        }
        let budget = lease::Budget::new(65536);
        let make = || {
            let rows = (0..5).map(|v| vec![Cell::Int(v)]).collect::<Vec<_>>();
            let b = DataBatch::from_key_rows(
                &schema(vec![field("i", Kind::Int)]),
                &[0],
                &rows,
                &false.into(),
            )
            .unwrap();
            ChunkVector::from_batch(b, budget.reserve(1024).unwrap()).unwrap()
        };
        let mut chunk = DataChunk::new(vec![make(), make()], 5, budget.clone()).unwrap();
        for (selection, expected) in [
            (
                SelectionVector::Range { start: 1, len: 4 },
                vec![1, 2, 3, 4],
            ),
            (
                SelectionVector::from_indices(&budget, &[3, 0, 3]).unwrap(),
                vec![4, 1, 4],
            ),
        ] {
            chunk.select(selection).unwrap();
            let view = ColumnChunkView::new(&chunk, 1, None);
            assert_eq!(view.row_count(), expected.len());
            assert_eq!(view.col_count(), 1);
            assert!(view.cell(1, 0).is_err());
            assert!(view.cell(0, expected.len()).is_err());
            for (i, n) in expected.iter().enumerate() {
                assert!(matches!(view.cell(0,i).unwrap(),ColumnCell::Int(x) if x==*n))
            }
            let mut out = Vec::new();
            view.write_display_timestamp("2026-12-23 01:02:03.123456", &mut out)
                .unwrap();
            assert_eq!(out, b"2026-12-23 01:02:03.123456");
            assert!(
                view.write_display_timestamp("0000-01-01 00:00:00.000000", &mut out)
                    .is_err()
            );
        }
        drop(chunk);
        assert_eq!(budget.used(), 0);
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
        let row = [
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
}
