use serde::{Deserialize, Serialize};
use std::{
    fmt::Display,
    sync::atomic::{AtomicBool, Ordering},
};
// Logical catalog records, SQL PREPARE and user variables retain this budget.
pub const MAX_REQUEST: usize = 65_536;
pub const MAX_SQL_REQUEST: usize = 4 * 1024 * 1024;
pub const MAX_NATIVE_REQUEST: usize = 8 * 1024 * 1024;
pub const MAX_RESULT: usize = 4 * 1024 * 1024;
pub const MAX_RESPONSE: usize = 8 * 1024 * 1024;
/// Bytes `{"value":` + reply + `}` adds around one native response.
pub(crate) const RESPONSE_ENVELOPE: usize = 10;
pub(crate) const MAX_SCAN: usize = 16 * 1024 * 1024;

#[derive(Clone, Debug, Serialize)]
pub struct Error {
    pub code: u16,
    pub state: &'static str,
    pub message: String,
    #[serde(skip)]
    pub(crate) fatal: bool,
    #[serde(skip)]
    pub(crate) join_candidate_limit: bool,
    #[cfg(test)]
    #[serde(skip)]
    pub(crate) aggregate_spill_limit: bool,
}
pub type Result<T> = std::result::Result<T, Error>;
pub(crate) fn row_cell_payload(cell: &Cell) -> usize {
    match cell {
        Cell::Decimal(v)
        | Cell::Date(v)
        | Cell::DateTime(v)
        | Cell::Timestamp(v)
        | Cell::Json(v)
        | Cell::Text(v) => v.len(),
        Cell::Binary(v) => v.len(),
        _ => 0,
    }
}

pub(crate) fn cell_heap_capacity(cell: &Cell) -> usize {
    match cell {
        Cell::Decimal(v)
        | Cell::Date(v)
        | Cell::DateTime(v)
        | Cell::Timestamp(v)
        | Cell::Json(v)
        | Cell::Text(v) => v.capacity(),
        Cell::Binary(v) => v.capacity(),
        Cell::Vector(v) => v.capacity().saturating_mul(std::mem::size_of::<f32>()),
        Cell::Vector64(v) => v.capacity().saturating_mul(std::mem::size_of::<f64>()),
        _ => 0,
    }
}

pub(crate) fn row_heap_capacity(row: &Row) -> usize {
    row.capacity()
        .saturating_mul(std::mem::size_of::<Cell>())
        .saturating_add(row.iter().map(cell_heap_capacity).sum::<usize>())
}

pub(crate) fn row_decode_scratch(schema: &Schema, value: &[u8]) -> usize {
    // Deserializing an owned row allocates the cells, variable-width data,
    // and serde's unescaping buffer. Growable vectors may double capacity.
    (schema.fields.len() * 2 * std::mem::size_of::<Cell>())
        .saturating_add(value.len().saturating_mul(4))
        .saturating_add(128)
}

/// Size estimate for an owned row and its variable-width scalar payload.
pub(crate) fn row_size(row: &Row) -> usize {
    let payload: usize = row.iter().map(row_cell_payload).sum();
    std::mem::size_of::<Row>()
        .saturating_add(row.len().saturating_mul(std::mem::size_of::<Cell>()))
        .saturating_add(payload)
}

pub(crate) type RowSink<'a> = dyn FnMut(Row) -> Result<bool> + 'a;
pub(crate) type RowVisitor<'a> = dyn FnMut((String, Row)) -> Result<bool> + 'a;
impl Error {
    pub fn new(code: u16, state: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            state,
            message: message.into(),
            fatal: false,
            join_candidate_limit: false,
            #[cfg(test)]
            aggregate_spill_limit: false,
        }
    }
    pub(crate) fn duplicate_entry(message: impl Into<String>) -> Self {
        Self::new(1062, "HY000", message)
    }
    pub fn unsupported(message: impl Into<String>) -> Self {
        Self::new(1235, "0A000", message)
    }
    pub(crate) fn resource(message: &str) -> Self {
        Self::new(1037, "HY001", message)
    }
}
#[derive(Debug)]
pub(crate) struct HistoryProtectedDdl;

impl Display for HistoryProtectedDdl {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("DDL on a history-protected table is unsupported")
    }
}

impl std::error::Error for HistoryProtectedDdl {}

#[derive(Debug)]
pub(crate) struct GenerationBudgetExceeded(pub(crate) &'static str);

impl Display for GenerationBudgetExceeded {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.0)
    }
}

impl std::error::Error for GenerationBudgetExceeded {}

pub(crate) fn storage(error: impl Display + 'static) -> Error {
    if let Some(error) = (&error as &dyn std::any::Any).downcast_ref::<std::io::Error>()
        && error
            .get_ref()
            .is_some_and(|cause| cause.is::<GenerationBudgetExceeded>())
    {
        return Error::resource(&error.to_string());
    }
    if let Some(error) = (&error as &dyn std::any::Any).downcast_ref::<std::io::Error>()
        && error
            .get_ref()
            .is_some_and(|cause| cause.is::<HistoryProtectedDdl>())
    {
        return Error::unsupported(error.to_string());
    }
    Error {
        fatal: true,
        ..Error::new(1105, "HY000", format!("storage failure: {error}"))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
pub enum Cell {
    Null,
    Int(i64),
    #[serde(rename = "uint")]
    UInt(u64),
    Float(f64),
    Decimal(String),
    Date(String),
    DateTime(String),
    Timestamp(String),
    Time(i64),
    Json(String),
    Text(String),
    Binary(Vec<u8>),
    Vector(Vec<f32>),
    Vector64(Vec<f64>),
}
pub(crate) type Row = Vec<Cell>;
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub(crate) enum Kind {
    Bool,
    Int,
    Uint64,
    Int32,
    Uint32,
    Int24,
    Uint24,
    Int8,
    Uint8,
    Int16,
    Uint16,
    Float,
    Float32,
    Decimal(usize, usize),
    Date,
    DateTime(usize),
    Timestamp(usize),
    Time(usize),
    Json,
    Text,
    Binary,
    FixedBinary(usize),
    Varbinary(usize),
    Blob,
    Char(usize),
    Varchar(usize),
    Vector(usize),
    Vector64(usize),
}
impl Kind {
    pub(crate) fn is_text(&self) -> bool {
        matches!(self, Self::Text | Self::Char(_) | Self::Varchar(_))
    }

    pub(crate) fn is_binary(&self) -> bool {
        matches!(
            self,
            Self::Binary | Self::FixedBinary(_) | Self::Varbinary(_) | Self::Blob
        )
    }

    pub(crate) fn is_integer(&self) -> bool {
        matches!(
            self,
            Self::Int
                | Self::Uint64
                | Self::Int32
                | Self::Uint32
                | Self::Int24
                | Self::Uint24
                | Self::Int8
                | Self::Uint8
                | Self::Int16
                | Self::Uint16
        )
    }

    pub(crate) fn is_number(&self) -> bool {
        self.is_integer() || matches!(self, Self::Float | Self::Float32 | Self::Decimal(..))
    }

    pub(crate) fn is_bounded_integer(&self) -> bool {
        self.is_integer() && *self != Self::Int
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ColumnDefault {
    pub value: Cell,
    pub sql: String,
    pub display: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timestamp_scale: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ColumnOnUpdate {
    pub sql: String,
    pub scale: Option<usize>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct FloatDisplay {
    pub precision: usize,
    // None is MO's Scale=-1: display width without fixed-scale assignment.
    pub scale: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Field {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_name: Option<String>,
    pub kind: Kind,
    pub nullable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub float_display: Option<FloatDisplay>,
    #[serde(default)]
    pub auto_increment: bool,
    // Legacy schemas use the column position as their sidecar counter key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sequence_slot: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<ColumnDefault>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_update: Option<ColumnOnUpdate>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub comment: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ForeignKey {
    pub name: String,
    pub columns: Vec<usize>,
    pub foreign_table: String,
    pub referred_columns: Vec<String>,
    pub on_delete: String,
    pub on_update: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Schema {
    pub fields: Vec<Field>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub database_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub primary_id: Option<u64>,
    // An empty key uses a storage-only row identity. Keep the legacy null/index
    // JSON shapes for existing readers; a composite key uses an array and v65.
    #[serde(
        default,
        deserialize_with = "deserialize_primary",
        serialize_with = "serialize_primary"
    )]
    pub primary: Vec<usize>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub indexes: Vec<Index>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub foreign_keys: Vec<ForeignKey>,
    #[serde(default)]
    pub sequence: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_time: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub comment: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub view: bool,
}
#[derive(Debug, Clone, Default)]
pub(crate) struct IndexOptions {
    pub algorithm: String,
    pub comment: String,
    pub fulltext: bool,
    pub parser: String,
    pub generated: bool,
    pub lists: Option<String>,
    pub op_type: String,
    pub prefix_lengths: Vec<Option<u32>>,
}

// Struct variants cannot be decoded by readers expecting a string.
// Keep the original JSON representation of legacy physical indexes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase", deny_unknown_fields)]
pub(crate) enum IndexAlgorithm {
    #[default]
    #[serde(rename = "")]
    Default,
    Btree,
    Fulltext,
    Ivfflat,
    Primary {},
    NonNull {},
    Packed {
        sparse: bool,
        #[serde(default, skip_serializing_if = "is_false")]
        compact: bool,
    },
    FulltextRun {
        first: i64,
        last: i64,
    },
}

impl IndexAlgorithm {
    fn is_default(&self) -> bool {
        *self == Self::Default
    }

    pub(crate) fn sql_name(self) -> &'static str {
        match self {
            Self::Default | Self::Primary {} | Self::NonNull {} | Self::Packed { .. } => "",
            Self::Btree => "btree",
            Self::Fulltext | Self::FulltextRun { .. } => "fulltext",
            Self::Ivfflat => "ivfflat",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Index {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<u64>,
    pub name: String,
    pub columns: Vec<usize>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prefix_lengths: Vec<Option<u32>>,
    pub unique: bool,
    #[serde(default, skip_serializing_if = "IndexAlgorithm::is_default")]
    pub algorithm: IndexAlgorithm,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub comment: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub parser: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub generated: bool,
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub lists: u32,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub op_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ivfflat_catalog_ids: Option<[u64; 2]>,
}

fn is_zero_u32(value: &u32) -> bool {
    *value == 0
}

impl Index {
    pub(crate) fn is_fulltext(&self) -> bool {
        matches!(
            self.algorithm,
            IndexAlgorithm::Fulltext | IndexAlgorithm::FulltextRun { .. }
        )
    }

    pub(crate) fn is_ivfflat(&self) -> bool {
        self.algorithm == IndexAlgorithm::Ivfflat
    }

    pub(crate) fn is_regular(&self) -> bool {
        !self.is_fulltext() && !self.is_ivfflat()
    }

    pub(crate) fn shares_primary(&self) -> bool {
        matches!(self.algorithm, IndexAlgorithm::Primary {})
    }

    pub(crate) fn skips_nulls(&self) -> bool {
        matches!(
            self.algorithm,
            IndexAlgorithm::NonNull {} | IndexAlgorithm::Packed { sparse: true, .. }
        )
    }

    pub(crate) fn valid_key_storage(&self, schema: &Schema) -> bool {
        match self.algorithm {
            IndexAlgorithm::FulltextRun { first, last } => {
                first <= last
                    && first.abs_diff(last) < i64::MAX as u64
                    && matches!(self.parser.as_str(), "" | "default")
                    && self.columns.len() == 1
                    && schema.primary.len() == 1
                    && schema
                        .fields
                        .get(schema.primary[0])
                        .is_some_and(|f| matches!(f.kind, Kind::Int | Kind::Int32))
            }
            IndexAlgorithm::Primary {} => self.matches_primary(&schema.fields, &schema.primary),
            IndexAlgorithm::Packed { sparse, .. } => {
                (!sparse || self.unique)
                    && self.columns.len() == 1
                    && self.columns[0] < schema.fields.len()
                    && self.prefix_lengths.is_empty()
            }
            IndexAlgorithm::NonNull {} => {
                self.unique
                    && !self.columns.is_empty()
                    && self.columns.iter().all(|&i| i < schema.fields.len())
            }
            _ => true,
        }
    }

    pub(crate) fn has_secondary_entries(&self) -> bool {
        self.is_regular() && !self.shares_primary()
    }

    pub(crate) fn matches_primary(&self, fields: &[Field], primary: &[usize]) -> bool {
        self.unique
            && !primary.is_empty()
            && self.columns == primary
            && self.prefix_lengths.is_empty()
            && primary.iter().all(|&i| {
                fields.get(i).is_some_and(|f| {
                    !f.nullable
                        && (f.kind.is_integer()
                            || matches!(f.kind, Kind::Varchar(_) | Kind::Char(_)))
                })
            })
    }

    pub(crate) fn ivfflat_params(&self) -> String {
        if self.is_ivfflat() {
            format!(
                "{{\"lists\":\"{}\",\"op_type\":\"{}\"}}",
                self.lists, self.op_type
            )
        } else {
            String::new()
        }
    }
}

impl Schema {
    pub(crate) fn secondary_indexes(&self) -> impl Iterator<Item = &Index> {
        self.indexes
            .iter()
            .filter(|index| index.has_secondary_entries())
    }

    pub(crate) fn single_primary(&self) -> Option<usize> {
        match self.primary.as_slice() {
            [column] => Some(*column),
            _ => None,
        }
    }

    pub(crate) fn extended_primary_format(&self) -> bool {
        self.primary.len() > 1
            || self.primary.iter().any(|&column| {
                self.fields.get(column).is_some_and(|field| {
                    matches!(
                        field.kind,
                        Kind::Float
                            | Kind::Float32
                            | Kind::Decimal(..)
                            | Kind::Binary
                            | Kind::FixedBinary(_)
                            | Kind::Varbinary(_)
                            | Kind::Char(_)
                            | Kind::Varchar(_)
                    )
                })
            })
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum PersistedPrimary {
    One(usize),
    Many(Vec<usize>),
}

fn deserialize_primary<'de, D>(deserializer: D) -> std::result::Result<Vec<usize>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(
        match Option::<PersistedPrimary>::deserialize(deserializer)? {
            None => vec![],
            Some(PersistedPrimary::One(column)) => vec![column],
            Some(PersistedPrimary::Many(columns)) => columns,
        },
    )
}

fn serialize_primary<S>(columns: &[usize], serializer: S) -> std::result::Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    match columns {
        [] => serializer.serialize_none(),
        [column] => serializer.serialize_some(column),
        columns => columns.serialize(serializer),
    }
}

fn is_false(value: &bool) -> bool {
    !value
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ResultColumnMetadata {
    Direct,
    DirectText,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Column {
    pub name: String,
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dimension: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub length: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scale: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) metadata: Option<ResultColumnMetadata>,
    #[serde(skip)]
    pub(crate) vector64: bool,
}
impl Field {
    pub(crate) fn result_column(&self, name: String) -> Column {
        let mut column = Column::new(name, &self.kind);
        if let Some(display) = self.float_display {
            column.length = Some(display.precision);
            column.scale = display.scale;
        }
        column
    }
}

impl Column {
    pub fn has_metadata(&self) -> bool {
        self.metadata.is_some()
    }

    pub fn is_vector64(&self) -> bool {
        self.vector64
    }

    pub(crate) fn new(name: String, kind: &Kind) -> Self {
        Self {
            vector64: matches!(kind, Kind::Vector64(_)),
            name,
            kind: match kind {
                Kind::Bool => "boolean",
                Kind::Int => "int",
                Kind::Uint64 => "uint64",
                Kind::Int32 | Kind::Int24 => "int32",
                Kind::Uint32 | Kind::Uint24 => "uint32",
                Kind::Int8 => "int8",
                Kind::Uint8 => "uint8",
                Kind::Int16 => "int16",
                Kind::Uint16 => "uint16",
                Kind::Float => "float",
                Kind::Float32 => "float32",
                Kind::Decimal(..) => "decimal",
                Kind::Date => "date",
                Kind::DateTime(_) => "datetime",
                Kind::Timestamp(_) => "timestamp",
                Kind::Time(_) => "time",
                Kind::Json => "json",
                Kind::Binary | Kind::FixedBinary(_) | Kind::Varbinary(_) => "binary",
                Kind::Blob => "blob",
                Kind::Char(_) => "char",
                Kind::Varchar(_) => "varchar",
                Kind::Vector(_) | Kind::Vector64(_) => "vector",
                _ => "text",
            }
            .into(),
            dimension: match kind {
                Kind::Vector(dimension) | Kind::Vector64(dimension) => Some(*dimension),
                _ => None,
            },
            length: match kind {
                Kind::Char(length)
                | Kind::Decimal(length, _)
                | Kind::FixedBinary(length)
                | Kind::Varbinary(length) => Some(*length),
                // MO leaves the plan width at zero for both variable-size
                // types. This is independent of the payload budget.
                Kind::Text | Kind::Blob => Some(0),
                _ => None,
            },
            scale: match kind {
                Kind::Decimal(_, scale)
                | Kind::DateTime(scale)
                | Kind::Timestamp(scale)
                | Kind::Time(scale) => Some(*scale),
                _ => None,
            },
            metadata: None,
        }
    }
}
fn skip_zero(value: &u64) -> bool {
    *value == 0
}

#[derive(Debug, Default, Serialize)]
pub struct Reply {
    #[serde(skip)]
    pub(crate) timestamps_displayed: bool,
    pub columns: Vec<Column>,
    pub rows: Vec<Row>,
    pub affected: u64,
    pub insert_id: u64,
    pub in_transaction: bool,
    pub autocommit: bool,
    pub parameters: usize,
    /// A successful SET changed the connection's idle deadline (in seconds).
    #[serde(skip_serializing_if = "skip_zero")]
    pub wait_timeout: u64,
    /// Nonzero means this native frame is not the end of the statement result.
    #[serde(skip_serializing_if = "skip_zero")]
    pub cursor: u64,
    #[serde(skip)]
    pub(crate) result_schema: Option<Schema>,
}

impl Reply {
    /// Keep the next native frame in `self`. `Some` is the unsent continuation.
    /// `None` means `self` already fits in one frame.
    /// One row that cannot fit a frame is still error 1037,
    /// `serialized result exceeds 8 MiB`.
    pub fn detach_continuation(&mut self) -> Result<Option<Reply>> {
        if self.rows.is_empty() {
            let encoded = serde_json::to_vec(self).map_err(storage)?;
            if encoded.len().saturating_add(RESPONSE_ENVELOPE) <= MAX_RESPONSE {
                return Ok(None);
            }
            return Err(Error::resource("serialized result exceeds 8 MiB"));
        }
        let saved_cursor = self.cursor;
        let mut rows = std::mem::take(&mut self.rows);
        self.cursor = 1;
        let header_len = serde_json::to_vec(self).map_err(storage)?.len();
        if header_len.saturating_add(RESPONSE_ENVELOPE) > MAX_RESPONSE {
            self.rows = rows;
            self.cursor = saved_cursor;
            return Err(Error::resource("serialized result exceeds 8 MiB"));
        }
        let mut count = 0usize;
        let mut used = header_len.saturating_add(RESPONSE_ENVELOPE);
        let mut scratch = Vec::new();
        for row in &rows {
            scratch.clear();
            serde_json::to_writer(&mut scratch, row).map_err(storage)?;
            let cost = scratch.len().saturating_add(usize::from(count > 0));
            if used.saturating_add(cost) > MAX_RESPONSE {
                break;
            }
            used = used.saturating_add(cost);
            count += 1;
        }
        if count == 0 {
            self.rows = rows;
            self.cursor = saved_cursor;
            return Err(Error::resource("serialized result exceeds 8 MiB"));
        }
        if count == rows.len() {
            self.rows = rows;
            self.cursor = saved_cursor;
            if saved_cursor > 1 {
                let encoded = serde_json::to_vec(self).map_err(storage)?;
                if encoded.len().saturating_add(RESPONSE_ENVELOPE) > MAX_RESPONSE {
                    return Err(Error::resource("serialized result exceeds 8 MiB"));
                }
            }
            return Ok(None);
        }
        let rest = rows.split_off(count);
        self.cursor = 1;
        self.rows = rows;
        debug_assert!(
            serde_json::to_vec(self)
                .unwrap()
                .len()
                .saturating_add(RESPONSE_ENVELOPE)
                <= MAX_RESPONSE
        );
        Ok(Some(Reply {
            rows: rest,
            ..Default::default()
        }))
    }
}

pub(crate) fn check_cancel(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Acquire) {
        Err(Error::new(1317, "70100", "query interrupted"))
    } else {
        Ok(())
    }
}

pub(crate) fn bad(message: impl Into<String>) -> Error {
    Error::new(1064, "42000", message)
}

pub(crate) fn fulltext_missing_index() -> Error {
    Error::new(
        20105,
        "HY000",
        "not supported: MATCH() AGAINST() function cannot be replaced by FULLTEXT INDEX and full table scan with fulltext search is not supported yet.",
    )
}

#[cfg(test)]
mod frame_tests {
    use super::*;

    #[test]
    fn native_envelope_is_ten_bytes_and_rows_split_inside_one_frame() {
        let reply = Reply {
            cursor: 1,
            rows: vec![vec![Cell::Int(1)]],
            ..Default::default()
        };
        let inner = serde_json::to_vec(&reply).unwrap();
        let value = serde_json::to_value(&reply).unwrap();
        let wrapped = serde_json::to_vec(&serde_json::json!({"value": value})).unwrap();
        assert_eq!(wrapped.len(), inner.len() + RESPONSE_ENVELOPE);

        let mut huge = Reply {
            rows: vec![vec![Cell::Text("x".repeat(9_000_000))]],
            ..Default::default()
        };
        let error = huge.detach_continuation().unwrap_err();
        assert_eq!(error.code, 1037);
        assert_eq!(error.message, "serialized result exceeds 8 MiB");
        assert_eq!(huge.rows.len(), 1);

        let mut wide = Reply {
            rows: (0..12)
                .map(|id| vec![Cell::Int(id), Cell::Text("y".repeat(800_000))])
                .collect(),
            ..Default::default()
        };
        let rest = wide.detach_continuation().unwrap().expect("continuation");
        assert_eq!(wide.cursor, 1);
        assert!(!wide.rows.is_empty() && !rest.rows.is_empty());
        assert_eq!(wide.rows.len() + rest.rows.len(), 12);
        let framed =
            serde_json::to_vec(&serde_json::json!({"value": serde_json::to_value(&wide).unwrap()}))
                .unwrap();
        assert!(framed.len() <= MAX_RESPONSE);

        let mut remaining = Some(rest);
        let mut seen = wide.rows.len();
        while let Some(mut next) = remaining {
            remaining = next.detach_continuation().unwrap();
            let next_framed = serde_json::to_vec(
                &serde_json::json!({"value": serde_json::to_value(&next).unwrap()}),
            )
            .unwrap();
            assert!(next_framed.len() <= MAX_RESPONSE);
            assert_eq!(next.cursor, u64::from(remaining.is_some()));
            seen += next.rows.len();
        }
        assert_eq!(seen, 12);

        let mut small = Reply {
            rows: vec![vec![Cell::Int(1)], vec![Cell::Int(2)]],
            ..Default::default()
        };
        assert!(small.detach_continuation().unwrap().is_none());
        assert_eq!(small.cursor, 0);
        assert_eq!(small.rows.len(), 2);
    }
}
