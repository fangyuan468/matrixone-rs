//! Execution-only arrays and calendars. Materialization belongs at row boundaries.
use super::{BatchValue, StringColumn, VectorData, is_valid, push_validity};
use crate::timestamp::{calendar_bytes, calendar_micros};
use crate::types::{Result, bad};

pub(super) struct ArrayColumn<T> {
    pub(super) elements: Vec<T>,
    pub(super) ends: Option<Vec<usize>>,
    pub(super) validity: Option<Vec<u64>>,
    pub(super) rows: usize,
    stride: usize,
}

impl<T: Copy> ArrayColumn<T> {
    pub(super) fn new(stride: usize) -> Self {
        Self {
            elements: Vec::new(),
            ends: None,
            validity: None,
            rows: 0,
            stride,
        }
    }

    pub(super) fn push(&mut self, value: Option<&[T]>) {
        let present = value.is_some();
        let slice = value.unwrap_or_default();
        self.append(slice.iter().copied(), present);
    }

    pub(super) fn append(&mut self, values: impl ExactSizeIterator<Item = T>, present: bool) {
        push_validity(&mut self.validity, self.rows, present);
        // Every preceding row occupied exactly stride elements until now.
        if self.ends.is_none() && values.len() != self.stride {
            let mut ends = Vec::with_capacity(self.rows + 1);
            ends.extend((1..=self.rows).map(|i| i * self.stride));
            self.ends = Some(ends);
        }
        self.elements.extend(values);
        if let Some(ends) = &mut self.ends {
            ends.push(self.elements.len());
        }
        self.rows += 1;
    }

    pub(super) fn get(&self, row: usize) -> Result<Option<&[T]>> {
        if row >= self.rows {
            return Err(bad("invalid batch row reference"));
        }
        if !is_valid(self.validity.as_deref(), row) {
            return Ok(None);
        }
        let (start, end) = if let Some(ends) = &self.ends {
            (if row == 0 { 0 } else { ends[row - 1] }, ends[row])
        } else {
            (row * self.stride, (row + 1) * self.stride)
        };
        Ok(Some(&self.elements[start..end]))
    }
}

pub(super) enum CalendarColumn {
    Micros(VectorData<i64>),
    Text(StringColumn),
}

fn append_micros(text: &mut StringColumn, value: i64) {
    let bytes = calendar_bytes(value);
    text.push(Some(std::str::from_utf8(&bytes).expect("calendar ASCII")));
}

impl CalendarColumn {
    pub(super) fn new(capacity: usize) -> Self {
        Self::Micros(VectorData::new(capacity))
    }

    pub(super) fn len(&self) -> usize {
        match self {
            Self::Micros(v) => v.values.len(),
            Self::Text(v) => v.len(),
        }
    }

    pub(super) fn push_micros(&mut self, value: i64) {
        match self {
            Self::Micros(v) => v.push(Some(value)),
            Self::Text(v) => append_micros(v, value),
        }
    }

    pub(super) fn push(&mut self, value: Option<&str>) {
        let v = match self {
            Self::Micros(v) => v,
            Self::Text(v) => return v.push(value),
        };
        let Some(s) = value else {
            v.push(None);
            return;
        };
        if let Some(micros) = calendar_micros(s) {
            v.push(Some(micros));
            return;
        }
        let mut text = StringColumn::new(v.values.len() + 1);
        for (row, &micros) in v.values.iter().enumerate() {
            if is_valid(v.validity.as_deref(), row) {
                append_micros(&mut text, micros);
            } else {
                text.push(None);
            }
        }
        text.push(value);
        *self = Self::Text(text);
    }

    pub(super) fn value(&self, row: usize, timestamp: bool) -> Result<BatchValue<'_>> {
        Ok(match self {
            Self::Micros(v) => v.get(row)?.map_or(BatchValue::Null, |&micros| {
                if timestamp {
                    BatchValue::TimestampMicros(micros)
                } else {
                    BatchValue::DateTimeMicros(micros)
                }
            }),
            Self::Text(v) => v.get(row)?.map_or(BatchValue::Null, |text| {
                if timestamp {
                    BatchValue::Timestamp(text)
                } else {
                    BatchValue::DateTime(text)
                }
            }),
        })
    }
}
