use crate::types::{Cell, Column, Result};
use crate::{
    batch::{BatchValue, DataChunk, SlotId},
    time_zone::TimeZone,
    types::{Reply, bad},
};

#[derive(Clone, Copy)]
pub enum ColumnCell<'a> {
    Null,
    Int(i64),
    UInt(u64),
    Float(f64),
    FixedDecimal { coefficient: i128, scale: usize },
    Decimal(&'a str),
    Date(&'a str),
    DateDays(i32),
    DateTime(&'a str),
    Timestamp(&'a str),
    DateTimeMicros(i64),
    TimestampMicros(i64),
    Time(i64),
    Text(&'a str),
    Binary(&'a [u8]),
    Json(&'a str),
    Vector(&'a [f32]),
    Vector64(&'a [f64]),
}
impl<'a> From<&'a Cell> for ColumnCell<'a> {
    fn from(value: &'a Cell) -> Self {
        BatchValue::borrow_cell(value).into()
    }
}

impl<'a> From<BatchValue<'a>> for ColumnCell<'a> {
    fn from(value: BatchValue<'a>) -> Self {
        use ColumnCell as C;
        match value {
            BatchValue::Null => C::Null,
            BatchValue::Int(v) => C::Int(v),
            BatchValue::UInt(v) => C::UInt(v),
            BatchValue::Float(v) => C::Float(v),
            BatchValue::Time(v) => C::Time(v),
            BatchValue::Text(v) => C::Text(v),
            BatchValue::Date(v) => C::Date(v),
            BatchValue::DateDays(v) => C::DateDays(v),
            BatchValue::DateTime(v) => C::DateTime(v),
            BatchValue::Timestamp(v) => C::Timestamp(v),
            BatchValue::TimestampMicros(v) => C::TimestampMicros(v),
            BatchValue::DateTimeMicros(v) => C::DateTimeMicros(v),
            BatchValue::Binary(v) => C::Binary(v),
            BatchValue::Json(v) => C::Json(v),
            BatchValue::Vector(v) => C::Vector(v),
            BatchValue::Vector64(v) => C::Vector64(v),
            BatchValue::Decimal(v) => C::FixedDecimal {
                coefficient: v.coefficient,
                scale: v.scale,
            },
            BatchValue::DecimalText(v) => C::Decimal(v),
        }
    }
}

/// Selected rows and public output columns, valid only during push_chunk.
pub struct ColumnChunkView<'a> {
    chunk: &'a DataChunk,
    width: usize,
    time_zone: Option<&'a TimeZone>,
}
impl<'a> ColumnChunkView<'a> {
    pub(crate) fn new(chunk: &'a DataChunk, width: usize, time_zone: Option<&'a TimeZone>) -> Self {
        Self {
            chunk,
            width,
            time_zone,
        }
    }
    pub fn row_count(&self) -> usize {
        self.chunk.selected().len()
    }
    pub fn col_count(&self) -> usize {
        self.width
    }
    pub fn cell(&self, col: usize, row: usize) -> Result<ColumnCell<'_>> {
        if col >= self.width || row >= self.row_count() {
            return Err(bad("column result index out of bounds"));
        }
        let slot = SlotId(u16::try_from(col).map_err(|_| bad("column result slot overflow"))?);
        Ok(self.chunk.value(slot, row)?.into())
    }
    pub fn write_datetime_micros(&self, value: i64, out: &mut Vec<u8>) -> Result<()> {
        crate::timestamp::write_micros(value, None, out)
    }
    pub fn write_timestamp_micros(&self, value: i64, out: &mut Vec<u8>) -> Result<()> {
        crate::timestamp::write_micros(value, self.time_zone, out)
    }
    pub fn write_display_timestamp(&self, utc: &str, out: &mut Vec<u8>) -> Result<()> {
        crate::timestamp::write_display(utc, self.time_zone, out)
    }
}

pub enum ChunkAction {
    Consumed,
    FallbackToRows { resume_row: usize },
}
/// One execution owns a sink. Discard its contents if execution fails.
pub trait ColumnResultSink {
    /// Return false to leave the entire result on the row path.
    fn begin(&mut self, columns: &[Column]) -> bool;
    /// On fallback, commit only the prefix ending just before resume_row.
    fn push_chunk(&mut self, chunk: &ColumnChunkView<'_>) -> Result<ChunkAction>;
    /// Restore the consumed prefix in display time, excluding resume_row.
    fn drain_rows(&mut self, reply: &mut Reply) -> Result<()>;
}
