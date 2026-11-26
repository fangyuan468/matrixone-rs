//! Typed column batches shared by storage scans and compiled execution.
mod packed;
use crate::decimal::FixedDecimal;
use crate::types::*;
use serde::de::{DeserializeSeed, Error as _, IgnoredAny, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};
use std::cell::RefCell;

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

#[derive(serde::Serialize, Deserialize)]
struct VectorData<T> {
    values: Vec<T>,
    validity: Vec<bool>,
}

impl<T: Default> VectorData<T> {
    fn new(capacity: usize) -> Self {
        Self {
            values: Vec::with_capacity(capacity),
            validity: Vec::with_capacity(capacity),
        }
    }

    fn push(&mut self, value: Option<T>) {
        self.validity.push(value.is_some());
        self.values.push(value.unwrap_or_default());
    }

    fn get(&self, row: usize) -> Result<Option<&T>> {
        let valid = *self
            .validity
            .get(row)
            .ok_or_else(|| bad("invalid batch row reference"))?;
        if valid {
            Ok(Some(
                self.values
                    .get(row)
                    .ok_or_else(|| bad("invalid batch column length"))?,
            ))
        } else {
            Ok(None)
        }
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
    Text(VectorData<String>),
    Binary(VectorData<RawCell>),
    Json(VectorData<RawCell>),
    Vector(VectorData<RawCell>),
    Vector64(VectorData<RawCell>),
}

impl Vector {
    fn split_off(&mut self, at: usize) -> Self {
        fn split<T>(data: &mut VectorData<T>, at: usize) -> VectorData<T> {
            VectorData {
                values: data.values.split_off(at),
                validity: data.validity.split_off(at),
            }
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
            Self::Text(v) => Self::Text(split(v, at)),
            Self::Binary(v) => Self::Binary(split(v, at)),
            Self::Json(v) => Self::Json(split(v, at)),
            Self::Vector(v) => Self::Vector(split(v, at)),
            Self::Vector64(v) => Self::Vector64(split(v, at)),
        }
    }
    fn len(&self) -> usize {
        match self {
            Self::Ignored => 0,
            Self::Int(values) => values.validity.len(),
            Self::UInt(values) => values.validity.len(),
            Self::Float(values) => values.validity.len(),
            Self::Decimal(values) => values.validity.len(),
            Self::Date(values) => values.validity.len(),
            Self::DateTime(values) => values.validity.len(),
            Self::Timestamp(values) => values.validity.len(),
            Self::Time(values) => values.validity.len(),
            Self::Text(values) => values.validity.len(),
            Self::Binary(values) => values.validity.len(),
            Self::Json(values) => values.validity.len(),
            Self::Vector(values) => values.validity.len(),
            Self::Vector64(values) => values.validity.len(),
        }
    }

    fn truncate(&mut self, length: usize) {
        fn clip<T>(values: &mut VectorData<T>, length: usize) {
            if values.validity.len() > length {
                values.values.truncate(length);
                values.validity.truncate(length);
            }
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
            Self::Text(values) => clip(values, length),
            Self::Binary(values) => clip(values, length),
            Self::Json(values) => clip(values, length),
            Self::Vector(values) => clip(values, length),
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
            kind if kind.is_text() => Self::Text(VectorData::new(capacity)),
            Kind::Json => Self::Json(VectorData::new(capacity)),
            Kind::Vector(_) => Self::Vector(VectorData::new(capacity)),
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
            (Self::Text(values), StoredValue::Text(value)) => values.push(Some(value)),
            (
                Self::Binary(values)
                | Self::Json(values)
                | Self::Vector(values)
                | Self::Vector64(values),
                StoredValue::Null,
            ) => values.push(None),
            (Self::Json(values), StoredValue::Json(v)) => {
                values.push(Some(RawCell(Some(Cell::Json(v)))))
            }
            (Self::Binary(values), StoredValue::Binary(v)) => {
                values.push(Some(RawCell(Some(Cell::Binary(v)))))
            }
            (Self::Vector(values), StoredValue::Vector(v)) => {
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
            Self::Text(values) => values
                .get(row)?
                .map_or(BatchValue::Null, |value| BatchValue::Text(value)),
            Self::Binary(values)
            | Self::Json(values)
            | Self::Vector(values)
            | Self::Vector64(values) => match values.get(row)? {
                None => BatchValue::Null,
                Some(RawCell(Some(value)))
                    if matches!(
                        (self, value),
                        (Self::Binary(_), Cell::Binary(_))
                            | (Self::Json(_), Cell::Json(_))
                            | (Self::Vector(_), Cell::Vector(_))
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
                if dates.validity.contains(&false) {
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
                if values.validity.contains(&false) {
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

    pub(crate) fn finish_projected_row(&mut self) {
        self.rows += 1;
    }

    pub(crate) fn rows(&self) -> usize {
        self.rows
    }

    pub(crate) fn signed_column(&self, column: usize) -> Option<(&[i64], &[bool])> {
        match self.columns.get(column) {
            Some(Vector::Int(data))
                if data.values.len() == self.rows && data.validity.len() == self.rows =>
            {
                Some((&data.values, &data.validity))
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
                let value = body.to_string();
                match tag {
                    b"date" => StoredValue::Date(value),
                    b"datetime" => StoredValue::DateTime(value),
                    b"timestamp" => StoredValue::Timestamp(value),
                    _ => StoredValue::Text(value),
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
        if push_tagged_value(value, column).is_err() {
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
    use crate::types::{Field, Kind, Schema};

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
        let block =
            crate::storage::column_format::encode_block(&schema, 7, &batch, 1_000_000).unwrap();
        assert_eq!(block.rows, 1);
        for (i, column) in block.columns.iter().enumerate() {
            let decoded = crate::storage::column_format::decode_column(
                &schema.fields[i].kind,
                7,
                &column.bytes,
            )
            .unwrap();
            assert_eq!(decoded, vec![row[i].clone()]);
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
