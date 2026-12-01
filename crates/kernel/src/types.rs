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
pub(crate) const MAX_SCAN: usize = 16 * 1024 * 1024;

#[derive(Debug, Serialize)]
pub struct Error {
    pub code: u16,
    pub state: &'static str,
    pub message: String,
    #[serde(skip)]
    pub(crate) fatal: bool,
    #[serde(skip)]
    pub(crate) no_batch_retry: bool,
    #[serde(skip)]
    pub(crate) join_candidate_limit: bool,
    #[serde(skip)]
    pub(crate) aggregate_spill_limit: bool,
}
pub type Result<T> = std::result::Result<T, Error>;
pub(crate) type RowSink<'a> = dyn FnMut(Row) -> Result<bool> + 'a;
pub(crate) type RowVisitor<'a> = dyn FnMut((String, Row)) -> Result<bool> + 'a;
impl Error {
    pub fn new(code: u16, state: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            state,
            message: message.into(),
            fatal: false,
            no_batch_retry: false,
            join_candidate_limit: false,
            aggregate_spill_limit: false,
        }
    }
    pub fn unsupported(message: impl Into<String>) -> Self {
        Self::new(1235, "0A000", message)
    }
    pub(crate) fn resource(message: &str) -> Self {
        Self::new(1037, "HY001", message)
    }
    pub(crate) fn join_candidate_limit(message: &str) -> Self {
        Self {
            join_candidate_limit: true,
            ..Self::resource(message)
        }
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Index {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<u64>,
    pub name: String,
    pub columns: Vec<usize>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prefix_lengths: Vec<Option<u32>>,
    pub unique: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub algorithm: String,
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
        self.algorithm == "fulltext"
    }

    pub(crate) fn is_ivfflat(&self) -> bool {
        self.algorithm == "ivfflat"
    }

    pub(crate) fn is_regular(&self) -> bool {
        !self.is_fulltext() && !self.is_ivfflat()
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
pub struct Column {
    pub name: String,
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dimension: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub length: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scale: Option<usize>,
}
impl Field {
    pub(crate) fn requires_automatic_timestamp_v68(&self) -> bool {
        self.on_update.is_some()
            || self.default.as_ref().is_some_and(|default| {
                default.timestamp_scale.is_some()
                    || (default.sql == "current_timestamp"
                        && matches!(self.kind, Kind::DateTime(_)))
            })
    }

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
    pub(crate) fn new(name: String, kind: &Kind) -> Self {
        Self {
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
                Kind::Blob => Some(67_108_864),
                // MO's TEXT plan width is zero; the gateway applies its
                // common three-byte character multiplier to that width.
                Kind::Text => Some(0),
                _ => None,
            },
            scale: match kind {
                Kind::Decimal(_, scale)
                | Kind::DateTime(scale)
                | Kind::Timestamp(scale)
                | Kind::Time(scale) => Some(*scale),
                _ => None,
            },
        }
    }
}
#[derive(Debug, Default, Serialize)]
pub struct Reply {
    pub columns: Vec<Column>,
    pub rows: Vec<Row>,
    pub affected: u64,
    pub insert_id: u64,
    pub in_transaction: bool,
    pub autocommit: bool,
    pub parameters: usize,
    #[serde(skip)]
    pub(crate) result_schema: Option<Schema>,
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
