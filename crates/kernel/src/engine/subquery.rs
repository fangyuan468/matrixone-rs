//! Bounded correlated and independent subqueries in the caller's transaction view.
use super::*;
use crate::context::{ExistsFilterPair, OuterColumn, OuterScope, RelationStatistics, Subqueries};
use crate::keys::EqualityKey as Key;
use crate::types::{Cell, Row, Schema, bad};
use sqlparser::ast::{
    BinaryOperator, Expr, Function, FunctionArg, FunctionArgExpr, FunctionArgumentList,
    FunctionArguments, GroupByExpr, Ident, JoinConstraint, JoinOperator, ObjectName, Query,
    SelectItem, SetExpr, TableFactor, Value, Visit, Visitor,
};
use std::{
    any::Any,
    cell::Cell as Counter,
    cmp::Ordering,
    collections::{HashMap, HashSet},
    ops::ControlFlow,
    rc::Rc,
};

struct ExistsFilter {
    outer: Vec<Expr>,
    rows: ExistsFilterRows,
    output: Option<Expr>,
}

enum ExistsFilterRows {
    Keys(HashSet<crate::join::HashKey>),
    Groups(Box<ExistsFilterGroups>),
    NotEqual(Box<NotEqualFilter>),
    NotEqualInteger(Box<NotEqualIntegerFilter>),
}

// Missing key means no non-NULL residual value; Some(value) is the sole
// distinct value, and None means at least two distinct non-NULL values.
struct NotEqualFilter {
    rows: HashMap<crate::join::HashKey, Option<Cell>>,
    outer: Expr,
}

// Optional read-view indexes have their own statement-wide budget, separate
// from the mandatory subquery-result materialization limit.
const EXISTS_HASH_BUDGET: usize = 256 * 1024 * 1024;

struct NotEqualIntegerFilter {
    rows: HashMap<u64, Option<u64>>,
    outer: Expr,
}

// Bound metadata only; no scan, cache entry, or hash budget is published by
// speculative inspection. The expressions retain each branch's own bindings.
struct ExistsPairCandidate {
    table: (String, Option<u64>, u64),
    columns: [usize; 4], // inner key/value, outer key/value
    build: Query,
    outer_key: Expr,
    outer_value: Expr,
    inner_key: Expr,
    inner_value: Expr,
    dates: Option<(Expr, Expr)>,
}

fn integer_bits(value: &Cell) -> Option<u64> {
    match value {
        Cell::Int(value) => Some(*value as u64),
        Cell::UInt(value) => Some(*value),
        _ => None,
    }
}

fn update_integer_summary(
    rows: &mut HashMap<u64, Option<u64>>,
    key: u64,
    value: u64,
    bytes: &mut usize,
    available: usize,
) -> Result<()> {
    if let Some(previous) = rows.get_mut(&key) {
        if previous.is_some_and(|previous| previous != value) {
            *previous = None;
        }
    } else {
        // Accounts for the key, value and hash-table spare capacity.
        const ENTRY_BYTES: usize = 48;
        if bytes.saturating_add(ENTRY_BYTES) > available {
            return Err(Error::resource("semi join hash exceeds subquery budget"));
        }
        *bytes += ENTRY_BYTES;
        rows.insert(key, Some(value));
    }
    Ok(())
}

struct ExistsFilterGroups {
    rows: HashMap<crate::join::HashKey, Vec<Row>>,
    schema: Schema,
    columns: Vec<OuterColumn>,
    predicate: Expr,
}

#[cfg(test)]
type CrossScopeStageTrace = (&'static str, usize, usize, usize, String);

#[cfg(test)]
thread_local! {
    static EXISTS_FILTER_BUILDS: Counter<usize> = const { Counter::new(0) };
    static EXISTS_FILTER_TEST_BUDGET: Counter<usize> = const { Counter::new(usize::MAX) };
    static EXISTS_PAIR_TEST_DISABLED: Counter<bool> = const { Counter::new(false) };
    static EXISTS_PAIR_TEST_CANCEL: Counter<bool> = const { Counter::new(false) };
    static EXISTS_PAIR_INPUT_TRACKING: Counter<bool> = const { Counter::new(false) };
    static EXISTS_PAIR_INSPECTION_STAGE: Counter<u8> = const { Counter::new(0) };
    static EXISTS_FILTER_INPUT_ROWS: RefCell<Vec<(usize, usize)>> = const { RefCell::new(Vec::new()) };
    static IN_FILTER_BUILDS: Counter<usize> = const { Counter::new(0) };
    static BATCH_EXISTS_TRACE: Counter<(usize, usize)> = const { Counter::new((0, 0)) };
    static BATCH_MARK_TRACE: Counter<(usize, usize)> = const { Counter::new((0, 0)) };
    static SHARED_AGGREGATE_HITS: Counter<usize> = const { Counter::new(0) };
    static CANCEL_SHARED_AGGREGATE_HIT: Counter<bool> = const { Counter::new(false) };
    static FILL_SHARED_AGGREGATE_BUDGET: Counter<bool> = const { Counter::new(false) };
    static GROUPED_MULTI_TEST_BUDGET: Counter<usize> = const { Counter::new(usize::MAX) };
    static GROUPED_MULTI_TEST_CANCEL: Counter<bool> = const { Counter::new(false) };
    static GROUPED_MULTI_LIMIT_FALLBACKS: Counter<(usize, usize)> = const { Counter::new((0, 0)) };
    static CROSS_SCOPE_DISABLED: Counter<bool> = const { Counter::new(false) };
    static CROSS_SCOPE_TRACE_ENABLED: Counter<bool> = const { Counter::new(false) };
    static CROSS_SCOPE_TRACE: RefCell<Vec<(bool, String)>> = const { RefCell::new(Vec::new()) };
    static CROSS_SCOPE_MEMBERSHIP_TRACE: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    static CROSS_SCOPE_STAGE_TRACE: RefCell<Vec<CrossScopeStageTrace>> =
        const { RefCell::new(Vec::new()) };
    static CROSS_SCOPE_AUTH_PROBES: Counter<usize> = const { Counter::new(0) };
    static CROSS_SCOPE_MAX_ALTS: Counter<usize> = const { Counter::new(0) };
    static CROSS_SCOPE_HITS: Counter<usize> = const { Counter::new(0) };
    static CROSS_SCOPE_CANCEL: Counter<bool> = const { Counter::new(false) };
}

const MAX_ALTERNATIVE_SCOPES: usize = 32;
const MAX_ALTERNATIVE_SCOPE_BYTES: usize = 64 * 1024;

fn batch_column(expr: &Expr, schema: &Schema, context: EvalContext<'_>) -> Result<Option<usize>> {
    Ok(match crate::bind::unparenthesized(expr) {
        Expr::Identifier(name) => crate::schema::field_index(schema, &name.value).ok(),
        Expr::CompoundIdentifier(parts) if (2..=3).contains(&parts.len()) => {
            crate::context::resolve_scope(
                Some(schema),
                context.scope_columns,
                &parts[parts.len() - 2].value,
                &parts[parts.len() - 1].value,
            )?
            .map(|resolved| resolved.index())
        }
        _ => None,
    })
}

#[derive(Clone, Copy, PartialEq)]
enum KeyKind {
    Integer,
    Float,
    Text,
    Binary,
    Date,
    DateTime,
    Timestamp,
    Time,
}

impl KeyKind {
    fn of(value: &Cell) -> Option<Self> {
        Some(match value {
            Cell::Int(_) | Cell::UInt(_) => Self::Integer,
            Cell::Float(value) if value.is_finite() => Self::Float,
            Cell::Text(_) => Self::Text,
            Cell::Binary(_) => Self::Binary,
            Cell::Date(_) => Self::Date,
            Cell::DateTime(_) => Self::DateTime,
            Cell::Timestamp(_) => Self::Timestamp,
            Cell::Time(_) => Self::Time,
            _ => return None,
        })
    }

    fn key(self, value: &Cell) -> Option<Key> {
        match (self, value) {
            (Self::Integer, Cell::Int(value)) => Some(Key::Int(*value)),
            (Self::Integer, Cell::UInt(value)) => {
                Some(i64::try_from(*value).map_or(Key::UInt(*value), Key::Int))
            }
            (Self::Float, Cell::Float(_))
            | (Self::Text, Cell::Text(_))
            | (Self::Binary, Cell::Binary(_))
            | (Self::Date, Cell::Date(_))
            | (Self::DateTime, Cell::DateTime(_))
            | (Self::Timestamp, Cell::Timestamp(_))
            | (Self::Time, Cell::Time(_)) => crate::keys::equality_key(value).ok(),
            _ => None,
        }
    }
}

enum InIndex {
    Scalar(ScalarInIndex),
    Integer {
        buckets: HashMap<i64, usize>,
        has_null: bool,
    },
    Row(RowInIndex),
}

struct ScalarInIndex {
    // A null-only build needs no key representation and always probes UNKNOWN.
    kind: Option<KeyKind>,
    buckets: HashMap<Key, Vec<usize>>,
    has_null: bool,
}

struct RowInIndex {
    kinds: Vec<Option<KeyKind>>,
    buckets: HashMap<Vec<Key>, Vec<usize>>,
    null_rows: Vec<usize>,
}

#[derive(Clone)]
enum Membership {
    Indexed(Rc<InIndex>),
    Scan,
}

struct PreparedIn {
    rows: Rc<Vec<Row>>,
    membership: Membership,
}

enum GroupedValues {
    Rows(Vec<Row>),
    Integer {
        values: Vec<i64>,
        nulls: Vec<bool>,
    },
    Integer32 {
        values: Vec<i32>,
        nulls: Vec<bool>,
    },
    Decimal {
        values: Vec<Box<str>>,
        nulls: Vec<bool>,
    },
    Decimal64 {
        scale: usize,
        values: Vec<i64>,
        nulls: Vec<bool>,
    },
    Decimal128 {
        scale: usize,
        values: Vec<i128>,
        nulls: Vec<bool>,
    },
    Float {
        values: Vec<f64>,
        nulls: Vec<bool>,
    },
}

impl GroupedValues {
    fn compact(rows: Vec<Row>, width: usize) -> Self {
        let cells = rows.len().saturating_mul(width);
        if rows
            .iter()
            .flatten()
            .all(|cell| matches!(cell, Cell::Int(_) | Cell::Null))
        {
            let mut values = Vec::with_capacity(cells);
            let mut nulls = Vec::with_capacity(cells);
            for cell in rows.into_iter().flatten() {
                nulls.push(cell == Cell::Null);
                values.push(match cell {
                    Cell::Int(value) => value,
                    Cell::Null => 0,
                    _ => unreachable!(),
                });
            }
            if values.iter().all(|value| i32::try_from(*value).is_ok()) {
                return Self::Integer32 {
                    values: values.into_iter().map(|value| value as i32).collect(),
                    nulls,
                };
            }
            return Self::Integer { values, nulls };
        }
        if rows
            .iter()
            .flatten()
            .all(|cell| matches!(cell, Cell::Decimal(_) | Cell::Null))
        {
            let mut scale = None;
            let fixed = rows.iter().flatten().all(|cell| match cell {
                Cell::Null => true,
                Cell::Decimal(_) => {
                    crate::decimal::FixedDecimal::from_cell(cell).is_some_and(|value| {
                        if scale.is_some_and(|scale| scale != value.scale) {
                            return false;
                        }
                        scale = Some(value.scale);
                        value.into_cell() == *cell
                    })
                }
                _ => unreachable!(),
            });
            if fixed {
                let mut values = Vec::with_capacity(cells);
                let mut nulls = Vec::with_capacity(cells);
                for cell in rows.into_iter().flatten() {
                    nulls.push(cell == Cell::Null);
                    values.push(match cell {
                        Cell::Decimal(_) => {
                            crate::decimal::FixedDecimal::from_cell(&cell)
                                .unwrap()
                                .coefficient
                        }
                        Cell::Null => 0,
                        _ => unreachable!(),
                    });
                }
                let scale = scale.unwrap_or(0);
                if values.iter().all(|value| i64::try_from(*value).is_ok()) {
                    return Self::Decimal64 {
                        scale,
                        values: values.into_iter().map(|value| value as i64).collect(),
                        nulls,
                    };
                }
                return Self::Decimal128 {
                    scale,
                    values,
                    nulls,
                };
            }
            let mut values = Vec::with_capacity(cells);
            let mut nulls = Vec::with_capacity(cells);
            for cell in rows.into_iter().flatten() {
                nulls.push(cell == Cell::Null);
                values.push(match cell {
                    Cell::Decimal(value) => value.into_boxed_str(),
                    Cell::Null => Box::from(""),
                    _ => unreachable!(),
                });
            }
            return Self::Decimal { values, nulls };
        }
        if rows
            .iter()
            .flatten()
            .all(|cell| matches!(cell, Cell::Float(_) | Cell::Null))
        {
            let mut values = Vec::with_capacity(cells);
            let mut nulls = Vec::with_capacity(cells);
            for cell in rows.into_iter().flatten() {
                nulls.push(cell == Cell::Null);
                values.push(match cell {
                    Cell::Float(value) => value,
                    Cell::Null => 0.0,
                    _ => unreachable!(),
                });
            }
            return Self::Float { values, nulls };
        }
        Self::Rows(rows)
    }

    fn bytes(&self) -> usize {
        let null_bytes = |nulls: &Vec<bool>| nulls.len().div_ceil(8);
        match self {
            Self::Rows(rows) => rows
                .iter()
                .map(grouped_row_bytes)
                .fold(0usize, usize::saturating_add),
            Self::Integer { values, nulls } => values
                .len()
                .saturating_mul(std::mem::size_of::<i64>())
                .saturating_add(null_bytes(nulls)),
            Self::Integer32 { values, nulls } => values
                .len()
                .saturating_mul(std::mem::size_of::<i32>())
                .saturating_add(null_bytes(nulls)),
            Self::Decimal { values, nulls } => values
                .len()
                .saturating_mul(std::mem::size_of::<Box<str>>())
                .saturating_add(values.iter().map(|value| value.len()).sum::<usize>())
                .saturating_add(null_bytes(nulls)),
            Self::Decimal64 { values, nulls, .. } => values
                .len()
                .saturating_mul(std::mem::size_of::<i64>())
                .saturating_add(null_bytes(nulls)),
            Self::Decimal128 { values, nulls, .. } => values
                .len()
                .saturating_mul(std::mem::size_of::<i128>())
                .saturating_add(null_bytes(nulls)),
            Self::Float { values, nulls } => values
                .len()
                .saturating_mul(std::mem::size_of::<f64>())
                .saturating_add(null_bytes(nulls)),
        }
    }

    fn get(&self, index: usize) -> Cell {
        match self {
            Self::Rows(_) => unreachable!(),
            Self::Integer { values, nulls } => {
                if nulls[index] {
                    Cell::Null
                } else {
                    Cell::Int(values[index])
                }
            }
            Self::Integer32 { values, nulls } => {
                if nulls[index] {
                    Cell::Null
                } else {
                    Cell::Int(i64::from(values[index]))
                }
            }
            Self::Decimal { values, nulls } => {
                if nulls[index] {
                    Cell::Null
                } else {
                    Cell::Decimal(values[index].to_string())
                }
            }
            Self::Decimal64 {
                scale,
                values,
                nulls,
            } => {
                if nulls[index] {
                    Cell::Null
                } else {
                    crate::decimal::FixedDecimal {
                        coefficient: i128::from(values[index]),
                        scale: *scale,
                    }
                    .into_cell()
                }
            }
            Self::Decimal128 {
                scale,
                values,
                nulls,
            } => {
                if nulls[index] {
                    Cell::Null
                } else {
                    crate::decimal::FixedDecimal {
                        coefficient: values[index],
                        scale: *scale,
                    }
                    .into_cell()
                }
            }
            Self::Float { values, nulls } => {
                if nulls[index] {
                    Cell::Null
                } else {
                    Cell::Float(values[index])
                }
            }
        }
    }
}

const PACKED_KEY_ROWS: usize = 64;

struct PackedKeyBlock {
    first: Vec<i64>,
    rows: usize,
    deltas: Vec<u8>,
}

struct PackedKeys {
    blocks: Vec<PackedKeyBlock>,
    bytes: usize,
}

impl PackedKeys {
    fn new(keys: &[i64], width: usize) -> Self {
        let mut blocks = Vec::new();
        let mut bytes = 0usize;
        for chunk in keys.chunks(width * PACKED_KEY_ROWS) {
            let first = chunk[..width].to_vec();
            let mut deltas = Vec::new();
            let mut previous = first[width - 1];
            for &value in &chunk[width..] {
                let delta = i128::from(value) - i128::from(previous);
                let mut encoded = if delta < 0 {
                    ((-delta) << 1) - 1
                } else {
                    delta << 1
                } as u64;
                loop {
                    let mut byte = (encoded & 0x7f) as u8;
                    encoded >>= 7;
                    if encoded != 0 {
                        byte |= 0x80;
                    }
                    deltas.push(byte);
                    if encoded == 0 {
                        break;
                    }
                }
                previous = value;
            }
            bytes = bytes
                .saturating_add(std::mem::size_of::<PackedKeyBlock>())
                .saturating_add(first.len().saturating_mul(std::mem::size_of::<i64>()))
                .saturating_add(deltas.len());
            blocks.push(PackedKeyBlock {
                first,
                rows: chunk.len() / width,
                deltas,
            });
        }
        Self { blocks, bytes }
    }

    fn decode(block: &PackedKeyBlock, width: usize) -> Vec<i64> {
        let mut values = Vec::with_capacity(block.rows * width);
        values.extend_from_slice(&block.first);
        let mut previous = block.first[width - 1];
        let mut offset = 0;
        while offset < block.deltas.len() {
            let mut encoded = 0u64;
            let mut shift = 0;
            loop {
                let byte = block.deltas[offset];
                offset += 1;
                encoded |= u64::from(byte & 0x7f) << shift;
                if byte & 0x80 == 0 {
                    break;
                }
                shift += 7;
            }
            let delta = if encoded & 1 == 0 {
                i128::from(encoded >> 1)
            } else {
                -i128::from(encoded >> 1) - 1
            };
            let value = i64::try_from(i128::from(previous) + delta)
                .expect("packed grouped key delta exceeds i64");
            values.push(value);
            previous = value;
        }
        values
    }

    fn find(&self, width: usize, probe: &[i64]) -> Option<usize> {
        let upper = self
            .blocks
            .partition_point(|block| block.first.as_slice() <= probe);
        let index = upper.checked_sub(1)?;
        let block = &self.blocks[index];
        let keys = Self::decode(block, width);
        find_integer_group(&keys, width, probe).map(|row| index * PACKED_KEY_ROWS + row)
    }
}

enum GroupedKeys {
    I64(Vec<i64>),
    I32(Vec<i32>),
    Packed(PackedKeys),
}

impl GroupedKeys {
    fn new(keys: Vec<i64>, width: usize) -> Self {
        let packed = PackedKeys::new(&keys, width);
        let raw = if keys.iter().all(|value| i32::try_from(*value).is_ok()) {
            Self::I32(keys.into_iter().map(|value| value as i32).collect())
        } else {
            Self::I64(keys)
        };
        if packed.bytes < raw.bytes() {
            Self::Packed(packed)
        } else {
            raw
        }
    }

    fn bytes(&self) -> usize {
        match self {
            Self::I64(keys) => keys.len().saturating_mul(std::mem::size_of::<i64>()),
            Self::I32(keys) => keys.len().saturating_mul(std::mem::size_of::<i32>()),
            Self::Packed(keys) => keys.bytes,
        }
    }

    fn find(&self, width: usize, probe: &[i64]) -> Option<usize> {
        match self {
            Self::I64(keys) => find_integer_group(keys, width, probe),
            Self::I32(keys) => {
                let probe = probe
                    .iter()
                    .map(|value| i32::try_from(*value).ok())
                    .collect::<Option<Vec<_>>>()?;
                find_integer_group(keys, width, &probe)
            }
            Self::Packed(keys) => keys.find(width, probe),
        }
    }
}

enum GroupedRows {
    Integer {
        keys: GroupedKeys,
        values: GroupedValues,
    },
    IntegerExtrema(Vec<IntegerExtrema>),
    NarrowIntegerExtrema(Vec<NarrowIntegerExtrema>),
    Generic(Vec<Row>),
    Comparison {
        values: HashMap<Vec<Key>, Row>,
        domains: Vec<crate::keys::ComparisonKey>,
        _reservation: crate::join::budget::Reservation,
    },
}

struct NarrowIntegerExtrema {
    key: i32,
    min: i16,
    max: i16,
}

struct IntegerExtrema {
    key: i32,
    min: i32,
    max: i32,
}

struct Grouped {
    outer: Vec<Expr>,
    inequality: Option<Expr>,
    key_width: usize,
    value_width: usize,
    rows: GroupedRows,
    empty: Row,
}

fn grouped_cell(grouped: &Grouped, row: usize, column: usize) -> Cell {
    match &grouped.rows {
        GroupedRows::Integer { values, .. } => {
            let index = row * grouped.value_width + column - grouped.key_width;
            match values {
                GroupedValues::Rows(rows) => rows[row][column - grouped.key_width].clone(),
                _ => values.get(index),
            }
        }
        GroupedRows::IntegerExtrema(rows) => {
            let value = &rows[row];
            let offset = column - grouped.key_width;
            // Both aggregates are NULL exactly when no non-NULL input exists.
            // An inverted range therefore represents that case without a flag.
            if value.min > value.max {
                Cell::Null
            } else if offset == 0 {
                Cell::Int(i64::from(value.min))
            } else {
                Cell::Int(i64::from(value.max))
            }
        }
        GroupedRows::NarrowIntegerExtrema(rows) => {
            let value = &rows[row];
            let offset = column - grouped.key_width;
            if value.min > value.max {
                Cell::Null
            } else if offset == 0 {
                Cell::Int(i64::from(value.min))
            } else {
                Cell::Int(i64::from(value.max))
            }
        }
        GroupedRows::Generic(rows) => rows[row][column].clone(),
        GroupedRows::Comparison { .. } => unreachable!(),
    }
}

struct GroupedCache {
    exists_only: bool,
    plan: Option<Rc<Grouped>>,
    probes: usize,
}

struct Entry {
    query: Query,
    scope: Rc<ScopeKey>,
    schema: Rc<Schema>,
    correlated: bool,
    cross_scope_eligible: bool,
    rows: Option<Rc<Vec<Row>>>,
    shareable_rows: bool,
    exists: Option<bool>,
    exists_filter: Option<Option<Rc<ExistsFilter>>>,
    in_filter: Option<Option<Rc<ExistsFilter>>>,
    membership: Option<Membership>,
    grouped: Option<GroupedCache>,
}

struct ScopeKey {
    database: String,
    frames: Vec<ScopeFrame>,
    alternatives: RefCell<Vec<ScopeKey>>,
    role: String,
    tenant: u64,
    sql_mode: String,
    security_invoker: bool,
    time_zone: *const crate::time_zone::TimeZone,
    division_error: bool,
    restricted_context: bool,
    candidate_primary_in: Option<(String, Query)>,
}

struct ScopeFrame {
    object: Option<(Option<u64>, Option<u64>)>,
    fields: Option<Vec<(String, crate::types::Kind)>>,
    columns: Vec<OuterColumn>,
}

fn scope_frames<'a>(
    context: EvalContext<'a>,
    source: Option<&'a Schema>,
) -> impl Iterator<Item = (Option<&'a Schema>, &'a [OuterColumn])> {
    std::iter::once((source, context.scope_columns.unwrap_or(&[]))).chain(
        std::iter::successors(context.outer, |scope| scope.parent)
            .map(|scope| (scope.schema, scope.columns)),
    )
}

impl ScopeKey {
    fn new(context: EvalContext<'_>, source: Option<&Schema>, restricted_context: bool) -> Self {
        Self {
            database: context.database.to_owned(),
            alternatives: RefCell::new(Vec::new()),
            role: context.current_role.to_owned(),
            tenant: context.tenant,
            sql_mode: context.sql_mode.to_owned(),
            security_invoker: context.view_security_invoker,
            time_zone: context.time_zone,
            division_error: context.division_by_zero_is_error,
            restricted_context,
            candidate_primary_in: context
                .candidate_primary_in
                .map(|candidate| (candidate.table.to_owned(), candidate.query.clone())),
            frames: scope_frames(context, source)
                .map(|(schema, columns)| ScopeFrame {
                    object: schema.map(|schema| (schema.database_id, schema.id)),
                    fields: schema.map(|schema| {
                        schema
                            .fields
                            .iter()
                            .map(|field| (field.name.clone(), field.kind.clone()))
                            .collect()
                    }),
                    columns: columns.to_vec(),
                })
                .collect(),
        }
    }

    fn byte_size(&self) -> usize {
        let mut bytes = std::mem::size_of::<Self>()
            .saturating_add(self.database.capacity())
            .saturating_add(self.role.capacity())
            .saturating_add(self.sql_mode.capacity());
        let mut seen_origins = HashSet::new();
        let mut seen_filters = HashSet::new();
        for frame in &self.frames {
            bytes = bytes.saturating_add(std::mem::size_of::<ScopeFrame>());
            if let Some(fields) = &frame.fields {
                bytes = bytes.saturating_add(
                    fields.capacity() * std::mem::size_of::<(String, crate::types::Kind)>(),
                );
                for (name, _) in fields {
                    bytes = bytes.saturating_add(name.capacity());
                }
            }
            bytes =
                bytes.saturating_add(frame.columns.capacity() * std::mem::size_of::<OuterColumn>());
            for column in &frame.columns {
                bytes = bytes
                    .saturating_add(column.qualifier.as_ref().map_or(0, String::capacity))
                    .saturating_add(column.name.capacity())
                    .saturating_add(column.storage_name.capacity());
                if let Some(origin) = &column.origin
                    && seen_origins.insert(Rc::as_ptr(origin) as usize)
                {
                    bytes = bytes
                        .saturating_add(std::mem::size_of::<sqlparser::ast::TableFactor>())
                        .saturating_add(origin.to_string().len());
                }
                for filter in [&column.correlation_filter, &column.join_correlation_filter]
                    .into_iter()
                    .flatten()
                {
                    if seen_filters.insert(Rc::as_ptr(filter) as usize) {
                        bytes = bytes
                            .saturating_add(std::mem::size_of::<Query>())
                            .saturating_add(filter.to_string().len());
                    }
                }
            }
        }
        bytes
    }

    fn matches(&self, context: EvalContext<'_>, source: Option<&Schema>) -> bool {
        if self
            .candidate_primary_in
            .as_ref()
            .map(|(table, query)| (table.as_str(), query))
            != context
                .candidate_primary_in
                .map(|candidate| (candidate.table, candidate.query))
        {
            return false;
        }
        if self.restricted_context
            && (self.role != context.current_role
                || self.tenant != context.tenant
                || self.sql_mode != context.sql_mode
                || self.security_invoker != context.view_security_invoker
                || !std::ptr::eq(self.time_zone, context.time_zone)
                || self.division_error != context.division_by_zero_is_error
                || context.candidate_primary_in.is_some())
        {
            return false;
        }
        self.matches_frame(context, source)
            || self
                .alternatives
                .borrow()
                .iter()
                .any(|key| key.matches_frame(context, source))
    }

    fn matches_frame(&self, context: EvalContext<'_>, source: Option<&Schema>) -> bool {
        if self.database != context.database {
            return false;
        }
        let mut incoming = scope_frames(context, source);
        for frame in &self.frames {
            let Some((schema, columns)) = incoming.next() else {
                return false;
            };
            let same_fields = match (&frame.fields, schema) {
                (None, None) => true,
                (Some(fields), Some(schema)) => {
                    fields.len() == schema.fields.len()
                        && fields
                            .iter()
                            .zip(&schema.fields)
                            .all(|((name, kind), field)| *name == field.name && *kind == field.kind)
                }
                _ => false,
            };
            if frame.object != schema.map(|schema| (schema.database_id, schema.id))
                || !same_fields
                || frame.columns != columns
            {
                return false;
            }
        }
        incoming.next().is_none()
    }
}

struct JoinedCandidate {
    entry: Entry,
    bytes: usize,
}

fn dependencies(
    expr: &Expr,
    schema: &Schema,
    columns: &[OuterColumn],
    context: EvalContext<'_>,
) -> Result<(bool, bool)> {
    struct Find<'a> {
        schema: &'a Schema,
        columns: &'a [OuterColumn],
        context: EvalContext<'a>,
        local: bool,
        outer: bool,
        error: Option<Error>,
    }
    impl Visitor for Find<'_> {
        type Break = ();
        fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
            let local = match expr {
                Expr::Identifier(name) => {
                    crate::schema::field_index(self.schema, &name.value).is_ok()
                }
                Expr::CompoundIdentifier(parts) if (2..=3).contains(&parts.len()) => {
                    match crate::context::resolve_scope(
                        Some(self.schema),
                        Some(self.columns),
                        &parts[parts.len() - 2].value,
                        &parts[parts.len() - 1].value,
                    ) {
                        Ok(column) => column.is_some(),
                        Err(error) => {
                            self.error = Some(error);
                            return ControlFlow::Break(());
                        }
                    }
                }
                _ => false,
            };
            if local {
                self.local = true;
                return ControlFlow::Continue(());
            }
            match crate::bind::outer_reference(expr, self.context.outer) {
                Ok(Some(_)) => self.outer = true,
                Ok(None) => {}
                Err(error) => {
                    self.error = Some(error);
                    return ControlFlow::Break(());
                }
            }
            ControlFlow::Continue(())
        }
    }
    let mut find = Find {
        schema,
        columns,
        context,
        local: false,
        outer: false,
        error: None,
    };
    let _ = expr.visit(&mut find);
    if let Some(error) = find.error {
        return Err(error);
    }
    Ok((find.local, find.outer))
}

fn correlation_pair<'a>(
    left: &'a Expr,
    right: &'a Expr,
    schema: &Schema,
    columns: &[OuterColumn],
    context: EvalContext<'_>,
) -> Result<Option<(&'a Expr, &'a Expr)>> {
    let left_dependencies = dependencies(left, schema, columns, context)?;
    let right_dependencies = dependencies(right, schema, columns, context)?;
    Ok(match (left_dependencies, right_dependencies) {
        ((true, false), (false, true)) => Some((left, right)),
        ((false, true), (true, false)) => Some((right, left)),
        _ => None,
    })
}

fn append_conjunct(slot: &mut Option<Expr>, expr: Expr) {
    *slot = Some(match slot.take() {
        Some(left) => Expr::BinaryOp {
            left: Box::new(left),
            op: BinaryOperator::And,
            right: Box::new(expr),
        },
        None => expr,
    });
}

// Preserve left-to-right evaluation order and never split OR or other nodes.
fn conjuncts<'a>(expr: &'a Expr, output: &mut Vec<&'a Expr>) {
    match crate::bind::unparenthesized(expr) {
        Expr::BinaryOp {
            left,
            op: BinaryOperator::And,
            right,
        } => {
            conjuncts(left, output);
            conjuncts(right, output);
        }
        expr => output.push(expr),
    }
}

/// Metadata for a validated predicate, not by itself permission to remove a scope.
#[allow(dead_code)] // Used by the forthcoming scalar and EXISTS plans.
pub(crate) struct KeyPair {
    pub inner_slot: usize,
    pub outer_slot: usize,
    pub comparison: crate::keys::ComparisonKey,
    pub predicate: Expr,
}

#[allow(dead_code)]
pub(crate) struct BoundCorrelation {
    pub keys: Vec<KeyPair>,
    pub local_filter: Option<Expr>,
    pub residual: Option<Expr>,
    pub original: Expr,
}

enum CorrelationColumn {
    Local(usize, Kind),
    Parent(usize, Kind),
    Other,
}

fn deferred_numeric_error(error: &Error) -> bool {
    !error.fatal
        && (matches!(error.code, 1264 | 1690)
            || (error.code == 20301 && {
                let message = error.message.to_ascii_lowercase();
                message.contains("overflow") || message.contains("beyond the range")
            }))
}

fn correlation_column(
    expr: &Expr,
    schema: &Schema,
    columns: &[OuterColumn],
    parent: &OuterScope<'_>,
) -> Result<CorrelationColumn> {
    let expr = crate::bind::unparenthesized(expr);
    let local = match expr {
        Expr::Identifier(name) => {
            let mut matching = schema
                .fields
                .iter()
                .enumerate()
                .filter(|(_, field)| crate::schema::name_eq(&field.name, &name.value));
            let first = matching.next();
            if matching.next().is_some() {
                return Ok(CorrelationColumn::Other);
            }
            first.map(|(index, field)| (index, field.kind.clone()))
        }
        Expr::CompoundIdentifier(parts) if (2..=3).contains(&parts.len()) => {
            crate::context::resolve_scope(
                Some(schema),
                Some(columns),
                &parts[parts.len() - 2].value,
                &parts[parts.len() - 1].value,
            )?
            .map(|column| (column.index(), column.kind()))
        }
        _ => return Ok(CorrelationColumn::Other),
    };
    if let Some((index, kind)) = local {
        return Ok(CorrelationColumn::Local(index, kind));
    }
    match crate::bind::outer_reference(expr, Some(parent))? {
        Some(column) if column.is_in_scope(parent) => {
            Ok(CorrelationColumn::Parent(column.index(), column.kind()?))
        }
        _ => Ok(CorrelationColumn::Other),
    }
}

/// Inspect only the selection of an already validated and authorized query.
/// Consumers must still prove all remaining query clauses closed before clearing
/// any scope, and prove that moving predicates preserves evaluation order.
#[allow(dead_code)]
pub(crate) fn bound_correlation(
    selection: &Expr,
    schema: &Schema,
    columns: &[OuterColumn],
    parent: &OuterScope<'_>,
) -> Result<Option<BoundCorrelation>> {
    let mut predicates = Vec::new();
    conjuncts(selection, &mut predicates);
    let mut result = BoundCorrelation {
        keys: Vec::new(),
        local_filter: None,
        residual: None,
        original: selection.clone(),
    };
    for predicate in predicates {
        if let Expr::BinaryOp {
            left,
            op: BinaryOperator::Eq,
            right,
        } = crate::bind::unparenthesized(predicate)
        {
            let left = correlation_column(left, schema, columns, parent)?;
            let right = correlation_column(right, schema, columns, parent)?;
            let pair = match (left, right) {
                (CorrelationColumn::Local(inner, ik), CorrelationColumn::Parent(outer, ok))
                | (CorrelationColumn::Parent(outer, ok), CorrelationColumn::Local(inner, ik)) => {
                    Some((inner, ik, outer, ok))
                }
                _ => None,
            };
            if let Some((inner_slot, inner_kind, outer_slot, outer_kind)) = pair {
                let Some(comparison) = crate::keys::ComparisonKey::bind(&inner_kind, &outer_kind)
                else {
                    return Ok(None);
                };
                result.keys.push(KeyPair {
                    inner_slot,
                    outer_slot,
                    comparison,
                    predicate: predicate.clone(),
                });
                continue;
            }
        }
        struct Find<'a> {
            schema: &'a Schema,
            columns: &'a [OuterColumn],
            parent: &'a OuterScope<'a>,
            parent_used: bool,
            unsupported: bool,
            error: Option<Error>,
        }
        impl Visitor for Find<'_> {
            type Break = ();
            fn pre_visit_query(&mut self, _: &Query) -> ControlFlow<()> {
                self.unsupported = true;
                ControlFlow::Break(())
            }
            fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
                if matches!(expr, Expr::Identifier(_) | Expr::CompoundIdentifier(_)) {
                    match correlation_column(expr, self.schema, self.columns, self.parent) {
                        Ok(CorrelationColumn::Local(..)) => {}
                        Ok(CorrelationColumn::Parent(..)) => self.parent_used = true,
                        Ok(CorrelationColumn::Other) => self.unsupported = true,
                        Err(error) => self.error = Some(error),
                    }
                    if self.unsupported || self.error.is_some() {
                        return ControlFlow::Break(());
                    }
                }
                ControlFlow::Continue(())
            }
        }
        let mut find = Find {
            schema,
            columns,
            parent,
            parent_used: false,
            unsupported: false,
            error: None,
        };
        let _ = predicate.visit(&mut find);
        if let Some(error) = find.error {
            return Err(error);
        }
        if find.unsupported {
            return Ok(None);
        }
        append_conjunct(
            if find.parent_used {
                &mut result.residual
            } else {
                &mut result.local_filter
            },
            predicate.clone(),
        );
    }
    Ok((!result.keys.is_empty()).then_some(result))
}

/// Conservative closure proof for syntactic table sources and inner joins.
/// This does not prove table identity, authorization, snapshot consistency, or
/// eager evaluation safety.
#[allow(dead_code)]
pub(crate) fn correlation_build_is_closed(
    query: &Query,
    correlation: &BoundCorrelation,
    schema: &Schema,
    columns: &[OuterColumn],
    parent: &OuterScope<'_>,
) -> Result<bool> {
    if query.with.is_some()
        || query.order_by.is_some()
        || query.limit.is_some()
        || !query.limit_by.is_empty()
        || query.offset.is_some()
        || query.fetch.is_some()
        || !query.locks.is_empty()
        || query.for_clause.is_some()
        || query.settings.is_some()
        || query.format_clause.is_some()
    {
        return Ok(false);
    }
    let mut build = query.clone();
    let SetExpr::Select(select) = build.body.as_mut() else {
        return Ok(false);
    };
    if select.from.is_empty()
        || select.from.iter().any(|source| {
            !matches!(source.relation, TableFactor::Table { args: None, .. })
                || source.joins.iter().any(|join| {
                    !matches!(join.relation, TableFactor::Table { args: None, .. })
                        || !matches!(
                            join.join_operator,
                            JoinOperator::Inner(JoinConstraint::On(_)) | JoinOperator::CrossJoin
                        )
                })
        })
        || select.distinct.is_some()
        || select.top.is_some()
        || select.into.is_some()
        || !select.lateral_views.is_empty()
        || select.prewhere.is_some()
        || select.having.is_some()
        || !select.cluster_by.is_empty()
        || !select.distribute_by.is_empty()
        || !select.sort_by.is_empty()
        || !select.named_window.is_empty()
        || select.qualify.is_some()
        || select.value_table_mode.is_some()
        || select.connect_by.is_some()
        || !matches!(&select.group_by, GroupByExpr::Expressions(keys, _) if keys.is_empty())
        || select
            .projection
            .iter()
            .any(|item| matches!(item, SelectItem::QualifiedWildcard(_, _)))
    {
        return Ok(false);
    }
    if correlation.residual.is_some() || select.selection.as_ref() != Some(&correlation.original) {
        return Ok(false);
    }
    select.selection = correlation.local_filter.clone();
    struct Closed<'a> {
        schema: &'a Schema,
        columns: &'a [OuterColumn],
        parent: &'a OuterScope<'a>,
        root_seen: bool,
        closed: bool,
        error: Option<Error>,
    }
    impl Visitor for Closed<'_> {
        type Break = ();
        fn pre_visit_query(&mut self, _: &Query) -> ControlFlow<()> {
            if self.root_seen {
                self.closed = false;
                ControlFlow::Break(())
            } else {
                self.root_seen = true;
                ControlFlow::Continue(())
            }
        }
        fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
            if matches!(expr, Expr::Function(function) if function.over.is_some()) {
                self.closed = false;
                return ControlFlow::Break(());
            }
            if matches!(expr, Expr::Identifier(_) | Expr::CompoundIdentifier(_)) {
                match correlation_column(expr, self.schema, self.columns, self.parent) {
                    Ok(CorrelationColumn::Local(..)) => {}
                    Ok(_) => self.closed = false,
                    Err(error) => self.error = Some(error),
                }
                if !self.closed || self.error.is_some() {
                    return ControlFlow::Break(());
                }
            }
            ControlFlow::Continue(())
        }
    }
    // JOIN ON is bound against only this join's left and right subtrees,
    // not later comma sources that may shadow an outer alias.
    for source in &select.from {
        let qualifier = |factor: &TableFactor| match factor {
            TableFactor::Table { name, alias, .. } => alias
                .as_ref()
                .map(|alias| alias.name.value.clone())
                .or_else(|| name.0.last().map(|name| name.value.clone())),
            _ => None,
        };
        let Some(first) = qualifier(&source.relation) else {
            return Ok(false);
        };
        let mut visible = vec![first];
        for join in &source.joins {
            let Some(next) = qualifier(&join.relation) else {
                return Ok(false);
            };
            visible.push(next);
            if let JoinOperator::Inner(JoinConstraint::On(on)) = &join.join_operator {
                let mut scoped_schema = schema.clone();
                scoped_schema.fields.clear();
                let mut scoped_columns = Vec::new();
                for column in columns {
                    if column
                        .qualifier
                        .as_ref()
                        .is_some_and(|name| visible.iter().any(|v| crate::schema::name_eq(v, name)))
                    {
                        let mut column = column.clone();
                        scoped_schema
                            .fields
                            .push(schema.fields[column.index].clone());
                        column.index = scoped_columns.len();
                        scoped_columns.push(column);
                    }
                }
                let mut scoped = Closed {
                    schema: &scoped_schema,
                    columns: &scoped_columns,
                    parent,
                    root_seen: true,
                    closed: true,
                    error: None,
                };
                let _ = on.visit(&mut scoped);
                if !scoped.closed || scoped.error.is_some() {
                    return Ok(false);
                }
            }
        }
    }
    let mut visitor = Closed {
        schema,
        columns,
        parent,
        root_seen: false,
        closed: true,
        error: None,
    };
    let _ = build.visit(&mut visitor);
    if let Some(error) = visitor.error {
        return Err(error);
    }
    Ok(visitor.closed)
}

#[cfg(test)]
#[path = "subquery/correlation_tests.rs"]
mod correlation_tests;

fn correlation_filter(
    expressions: &[Expr],
    outer: Option<&OuterScope<'_>>,
    joined: bool,
) -> Result<Option<Query>> {
    let mut selected: Option<&Rc<Query>> = None;
    for expression in expressions {
        let Some(reference) = crate::bind::outer_reference(expression, outer)? else {
            return Ok(None);
        };
        let filter = if joined {
            reference.join_correlation_filter()
        } else {
            reference.correlation_filter()
        };
        let Some(filter) = filter else {
            return Ok(None);
        };
        if selected.is_some_and(|selected| !Rc::ptr_eq(selected, filter)) {
            return Ok(None);
        }
        selected = Some(filter);
    }
    let Some(selected) = selected else {
        return Ok(None);
    };
    let mut query = selected.as_ref().clone();
    let SetExpr::Select(select) = query.body.as_mut() else {
        return Err(bad("invalid correlated key filter"));
    };
    select.projection = expressions
        .iter()
        .enumerate()
        .map(|(index, expression)| SelectItem::ExprWithAlias {
            expr: expression.clone(),
            alias: Ident::new(format!("__mors_correlation_key_{index}")),
        })
        .collect();
    Ok(Some(query))
}

fn extremum(name: &str, expr: Expr) -> Expr {
    Expr::Function(Function {
        name: ObjectName(vec![Ident::new(name)]),
        uses_odbc_syntax: false,
        parameters: FunctionArguments::None,
        args: FunctionArguments::List(FunctionArgumentList {
            duplicate_treatment: None,
            args: vec![FunctionArg::Unnamed(FunctionArgExpr::Expr(expr))],
            clauses: vec![],
        }),
        filter: None,
        null_treatment: None,
        over: None,
        within_group: vec![],
    })
}

fn compare_group_rows(left: &Row, right: &Row, width: usize) -> Ordering {
    for index in 0..width {
        let ordering = crate::keys::equality_key(&left[index])
            .unwrap()
            .cmp(&crate::keys::equality_key(&right[index]).unwrap());
        if ordering.is_ne() {
            return ordering;
        }
    }
    Ordering::Equal
}

fn compare_group_probe(row: &Row, probe: &[Key]) -> Ordering {
    for (cell, key) in row.iter().zip(probe) {
        let ordering = crate::keys::equality_key(cell).unwrap().cmp(key);
        if ordering.is_ne() {
            return ordering;
        }
    }
    Ordering::Equal
}

fn compare_integer_group_rows(left: &Row, right: &Row, width: usize) -> Ordering {
    for index in 0..width {
        let (Cell::Int(left), Cell::Int(right)) = (&left[index], &right[index]) else {
            unreachable!()
        };
        let ordering = left.cmp(right);
        if ordering.is_ne() {
            return ordering;
        }
    }
    Ordering::Equal
}

fn find_integer_group<T: Ord>(keys: &[T], width: usize, probe: &[T]) -> Option<usize> {
    let mut left = 0;
    let mut right = keys.len() / width;
    while left < right {
        let middle = left + (right - left) / 2;
        let key = &keys[middle * width..(middle + 1) * width];
        match key.cmp(probe) {
            Ordering::Less => left = middle + 1,
            Ordering::Equal => return Some(middle),
            Ordering::Greater => right = middle,
        }
    }
    None
}

fn grouped_row_bytes(row: &Row) -> usize {
    std::mem::size_of::<Row>()
        .saturating_add(row.len().saturating_mul(std::mem::size_of::<Cell>()))
        .saturating_add(
            row.iter()
                .map(crate::aggregate::payload)
                .fold(0usize, usize::saturating_add),
        )
}

fn scan_cache_bytes(
    table: &str,
    key: &crate::storage::ScanCacheKey,
    rows: &crate::storage::CachedRows,
) -> usize {
    std::mem::size_of::<String>()
        .saturating_add(table.len())
        .saturating_add(key.bytes())
        .saturating_add(rows.iter().fold(0usize, |bytes, (key, value)| {
            bytes
                .saturating_add(std::mem::size_of::<(String, Vec<u8>)>())
                .saturating_add(key.len())
                .saturating_add(value.len())
        }))
}

/// Shared derived bodies per statement, mirroring the independent subquery cap.
const SHARED_DERIVED_LIMIT: usize = 32;

/// A body's materialized rows plus the schema its execution produced.
type SharedDerived = (
    Rc<Vec<Row>>,
    Schema,
    usize,
    Option<crate::cte_diagnostics::Generation>,
);

pub(super) struct Execution<'a, 'v> {
    session: &'a Session,
    view: &'a View<'v>,
    view_definition: bool,
    view_security: Option<view_query::SecurityContext<'a>>,
    select_scope: Option<(String, bool, u64)>,
    select_context: Option<EvalContext<'a>>,
    entries: RefCell<Vec<Entry>>,
    // Optional independent candidate rows may be reused by another grouped
    // EXISTS in this statement. They are evicted before required results.
    joined_candidate: RefCell<Option<JoinedCandidate>>,
    // Same-statement derived/CTE bodies that ran as independent FROM scans.
    // A CTE inlined into several derived positions deep-equals on its Query
    // AST (sqlparser derives Eq/Hash), so the first execution can be shared
    // with every later reference instead of rescanning the base tables.
    derived: RefCell<HashMap<(Query, bool), SharedDerived>>,
    depth: Counter<usize>,
    bytes: Counter<usize>,
    hash_bytes: Counter<usize>,
    alternative_scopes: Counter<usize>,
    alternative_scope_bytes: Counter<usize>,
    exists_hash_bytes: crate::context::SpillBudget,
    comparisons: Counter<usize>,
    relation_stats: RefCell<HashMap<String, crate::storage::ScanStats>>,
    scan_rows:
        RefCell<HashMap<(String, crate::storage::ScanCacheKey), Rc<crate::storage::CachedRows>>>,
}

struct Depth<'a>(&'a Counter<usize>);
impl Drop for Depth<'_> {
    fn drop(&mut self) {
        self.0.set(self.0.get() - 1);
    }
}

impl<'a, 'v> Execution<'a, 'v> {
    pub(super) fn new(session: &'a Session, view: &'a View<'v>, _context: EvalContext<'a>) -> Self {
        Self {
            session,
            view,
            view_definition: false,
            view_security: None,
            select_scope: None,
            select_context: None,
            entries: RefCell::new(Vec::new()),
            joined_candidate: RefCell::new(None),
            derived: RefCell::new(HashMap::new()),
            depth: Counter::new(0),
            bytes: Counter::new(0),
            hash_bytes: Counter::new(0),
            alternative_scopes: Counter::new(0),
            alternative_scope_bytes: Counter::new(0),
            exists_hash_bytes: Default::default(),
            comparisons: Counter::new(0),
            relation_stats: RefCell::new(HashMap::new()),
            scan_rows: RefCell::new(HashMap::new()),
        }
    }

    pub(super) fn for_select(
        session: &'a Session,
        view: &'a View<'v>,
        context: EvalContext<'a>,
    ) -> Self {
        let mut execution = Self::new(session, view, context);
        if view.is_committed_read()
            && matches!(view, View::Read(_, _, None))
            && session.temporary.is_none()
        {
            execution.select_context = Some(context);
            execution.select_scope = Some((
                context.database.to_owned(),
                context.view_security_invoker,
                context.tenant,
            ));
        }
        execution
    }

    // The complete restricted view definition is authorized before binding or execution.
    pub(super) fn for_view(
        session: &'a Session,
        view: &'a View<'v>,
        context: EvalContext<'a>,
    ) -> Self {
        Self::for_view_security(
            session,
            view,
            context,
            view_query::session_security(session),
        )
    }

    pub(super) fn for_view_security(
        session: &'a Session,
        view: &'a View<'v>,
        context: EvalContext<'a>,
        security: view_query::SecurityContext<'a>,
    ) -> Self {
        let mut execution = Self::new(session, view, context);
        execution.view_definition = true;
        execution.view_security = Some(security);
        execution
    }

    fn enter(&self) -> Result<Depth<'_>> {
        check_cancel(&self.session.cancel)?;
        if self.depth.get() >= 8 {
            return Err(Error::resource("more than 8 nested subqueries"));
        }
        self.depth.set(self.depth.get() + 1);
        Ok(Depth(&self.depth))
    }

    // Based on MatrixOne flatten_subquery.go (Apache-2.0): correlated
    // predicates are evaluated for each candidate in the same join group.
    // Only simple, non-throwing comparisons are safe to build eagerly here.
    fn build_exists_filter(
        &self,
        query: &Query,
        caller: EvalContext<'_>,
        source: Option<&Schema>,
        row: &[Cell],
        for_in: bool,
        scalar_exists: bool,
    ) -> Result<Option<ExistsFilter>> {
        self.build_exists_filter_inner(query, caller, source, row, for_in, scalar_exists, None)
    }

    #[allow(clippy::too_many_arguments)] // Inspection reuses the existing builder's binding inputs.
    fn build_exists_filter_inner(
        &self,
        query: &Query,
        caller: EvalContext<'_>,
        source: Option<&Schema>,
        row: &[Cell],
        for_in: bool,
        scalar_exists: bool,
        inspect: Option<&mut Option<ExistsPairCandidate>>,
    ) -> Result<Option<ExistsFilter>> {
        #[cfg(test)]
        if crate::exec_guard::batch_subquery_disabled() {
            return Ok(None);
        }
        let Some(source) = source else {
            return Ok(None);
        };
        if !self.view.is_committed_read()
            || caller.outer.is_some()
            || (inspect.is_none() && !self.prepare_shared(query, caller, Some(source))?.1)
            || query.with.is_some()
            || query.order_by.is_some()
            || query.limit.is_some()
            || !query.limit_by.is_empty()
            || query.offset.is_some()
            || query.fetch.is_some()
            || (for_in
                && (!query.locks.is_empty()
                    || query.for_clause.is_some()
                    || query.settings.is_some()
                    || query.format_clause.is_some()))
        {
            return Ok(None);
        }
        let SetExpr::Select(select) = query.body.as_ref() else {
            return Ok(None);
        };
        #[cfg(test)]
        if inspect.is_some() {
            EXISTS_PAIR_INSPECTION_STAGE.with(|stage| stage.set(1));
        }
        if select.from.len() != 1
            || !select.from[0].joins.is_empty()
            || !matches!(
                select.from[0].relation,
                TableFactor::Table { args: None, .. }
            )
            || select.distinct.is_some()
            || select.top.is_some()
            || select.into.is_some()
            || !select.lateral_views.is_empty()
            || select.prewhere.is_some()
            || !select.cluster_by.is_empty()
            || !select.distribute_by.is_empty()
            || !select.sort_by.is_empty()
            || !select.named_window.is_empty()
            || select.qualify.is_some()
            || select.value_table_mode.is_some()
            || select.connect_by.is_some()
            || select.having.is_some()
            || !matches!(&select.group_by, GroupByExpr::Expressions(keys, _) if keys.is_empty())
            || !select.projection.iter().all(|item| {
                matches!(
                    item,
                    SelectItem::Wildcard(_)
                        | SelectItem::QualifiedWildcard(_, _)
                        | SelectItem::UnnamedExpr(Expr::Value(_))
                        | SelectItem::UnnamedExpr(Expr::Identifier(_))
                        | SelectItem::UnnamedExpr(Expr::CompoundIdentifier(_))
                        | SelectItem::ExprWithAlias {
                            expr: Expr::Value(_)
                                | Expr::Identifier(_)
                                | Expr::CompoundIdentifier(_),
                            ..
                        }
                )
            })
        {
            return Ok(None);
        }
        let bound = crate::relation_bind::query(query, false)?;
        #[cfg(test)]
        if inspect.is_some() {
            EXISTS_PAIR_INSPECTION_STAGE.with(|stage| stage.set(2));
        }
        let SetExpr::Select(select) = bound.body.as_ref() else {
            unreachable!()
        };
        let name =
            crate::schema::table_name(crate::sql::relation(&select.from[0])?, caller.database)?;
        let local_schema = self.view.schema(&name)?;
        if local_schema.view || (for_in && self.view.temporary(&name)?.is_some()) {
            return Ok(None);
        }
        let local_columns = crate::relation_bind::scope_columns(&bound, Some(&local_schema))?;
        let correlated = Counter::new(false);
        let outer_scope = OuterScope {
            schema: Some(source),
            columns: caller.scope_columns.unwrap_or(&[]),
            row: Some(row),
            parent: None,
            correlated: &correlated,
        };
        let context = EvalContext {
            outer: Some(&outer_scope),
            scope_columns: None,
            ..caller
        };
        let local_context = EvalContext {
            scope_columns: Some(&local_columns),
            ..context
        };
        let output = if for_in {
            let [item] = select.projection.as_slice() else {
                return Ok(None);
            };
            let expr = match item {
                SelectItem::UnnamedExpr(expr) | SelectItem::ExprWithAlias { expr, .. } => expr,
                _ => return Ok(None),
            };
            if !matches!(
                crate::bind::unparenthesized(expr),
                Expr::Identifier(_) | Expr::CompoundIdentifier(_)
            ) || dependencies(expr, &local_schema, &local_columns, context)? != (true, false)
                || !crate::bind::validate_expr_in(expr, Some(&local_schema), local_context)?
                    .is_integer()
            {
                return Ok(None);
            }
            Some(expr.clone())
        } else {
            None
        };
        fn column(expr: &Expr) -> bool {
            matches!(
                crate::bind::unparenthesized(expr),
                Expr::Identifier(_) | Expr::CompoundIdentifier(_)
            )
        }
        let Some(selection) = &select.selection else {
            return Ok(None);
        };
        let mut predicates = Vec::new();
        conjuncts(selection, &mut predicates);
        let mut keys = Vec::new();
        let mut residual = None;
        let mut grouped = false;
        let mut correlated_residuals = Vec::new();
        let mut probe_predicate = None;
        let mut local_exprs = Vec::new();
        for predicate in predicates {
            let Expr::BinaryOp { left, op, right } = crate::bind::unparenthesized(predicate) else {
                return Ok(None);
            };
            if *op == BinaryOperator::Eq && column(left) && column(right) {
                let pair = correlation_pair(left, right, &local_schema, &local_columns, context)?;
                if let Some((inner, outer)) = pair {
                    let inner_kind =
                        crate::bind::validate_expr_in(inner, Some(&local_schema), local_context)?;
                    let outer_kind = crate::bind::validate_expr_in(outer, Some(source), context)?;
                    if !crate::join::hash_compatible(&inner_kind, &outer_kind)
                        // Stored floating-point values can be non-finite; eager
                        // hashing would change when comparison errors occur.
                        || matches!(inner_kind, Kind::Float | Kind::Float32)
                        // BIGINT UNSIGNED uses Cell::UInt, narrower unsigned
                        // columns use Cell::Int even when values compare equal.
                        || (inner_kind == Kind::Uint64) != (outer_kind == Kind::Uint64)
                    {
                        return Ok(None);
                    }
                    keys.push((inner.clone(), outer.clone()));
                    local_exprs.push(inner.clone());
                    append_conjunct(&mut probe_predicate, predicate.clone());
                    continue;
                }
            }
            if column(left)
                && column(right)
                && matches!(
                    op,
                    BinaryOperator::Eq
                        | BinaryOperator::NotEq
                        | BinaryOperator::Lt
                        | BinaryOperator::LtEq
                        | BinaryOperator::Gt
                        | BinaryOperator::GtEq
                )
            {
                let l = dependencies(left, &local_schema, &local_columns, context)?;
                let r = dependencies(right, &local_schema, &local_columns, context)?;
                if !matches!(l, (true, false) | (false, true))
                    || !matches!(r, (true, false) | (false, true))
                    || (l == (false, true) && r == (false, true))
                {
                    return Ok(None);
                }
                let kind = |expr: &Expr, deps| {
                    if deps == (true, false) {
                        crate::bind::validate_expr_in(expr, Some(&local_schema), local_context)
                    } else {
                        crate::bind::validate_expr_in(expr, Some(source), context)
                    }
                };
                let lk = kind(left, l)?;
                let rk = kind(right, r)?;
                if !(lk.is_integer() && rk.is_integer())
                    && !(l != r
                        && !matches!(lk, Kind::Float | Kind::Float32)
                        && crate::join::hash_compatible(&lk, &rk))
                    && !(l == (true, false)
                        && r == (true, false)
                        && lk == rk
                        && matches!(
                            lk,
                            Kind::Date | Kind::DateTime(_) | Kind::Timestamp(_) | Kind::Time(_)
                        ))
                {
                    return Ok(None);
                }
                if l == (true, false) && r == (true, false) {
                    append_conjunct(&mut residual, predicate.clone());
                } else {
                    grouped = true;
                    let (inner_expr, outer_expr) = if l == (true, false) {
                        (left.as_ref(), right.as_ref())
                    } else {
                        (right.as_ref(), left.as_ref())
                    };
                    let safe_neq = *op == BinaryOperator::NotEq
                        && ((lk.is_integer() && rk.is_integer())
                            || (lk.is_text() && rk.is_text())
                            || (lk.is_binary() && rk.is_binary())
                            || (lk == rk
                                && matches!(
                                    lk,
                                    Kind::Date
                                        | Kind::DateTime(_)
                                        | Kind::Timestamp(_)
                                        | Kind::Time(_)
                                )));
                    correlated_residuals.push((inner_expr.clone(), outer_expr.clone(), safe_neq));
                    local_exprs.push(inner_expr.clone());
                    append_conjunct(&mut probe_predicate, predicate.clone());
                }
                continue;
            }
            // Integer comparisons cannot raise an evaluation error on rows
            // which the original correlated predicate would not have visited.
            let integer_literal = |expr: &Expr| matches!(expr, Expr::Value(Value::Number(number, _)) if number.parse::<i64>().is_ok());
            let string_literal = |expr: &Expr| {
                matches!(
                    expr,
                    Expr::Value(Value::SingleQuotedString(_) | Value::DoubleQuotedString(_))
                )
            };
            let pair = if column(left) && (integer_literal(right) || string_literal(right)) {
                Some((left.as_ref(), right.as_ref()))
            } else if column(right) && (integer_literal(left) || string_literal(left)) {
                Some((right.as_ref(), left.as_ref()))
            } else {
                None
            };
            let Some((local, literal)) = pair else {
                return Ok(None);
            };
            let local_kind =
                crate::bind::validate_expr_in(local, Some(&local_schema), local_context)?;
            if !matches!(
                op,
                BinaryOperator::Eq
                    | BinaryOperator::NotEq
                    | BinaryOperator::Lt
                    | BinaryOperator::LtEq
                    | BinaryOperator::Gt
                    | BinaryOperator::GtEq
            ) || dependencies(local, &local_schema, &local_columns, context)? != (true, false)
                || !((integer_literal(literal) && local_kind.is_integer())
                    || (string_literal(literal) && local_kind.is_text()))
            {
                return Ok(None);
            }
            append_conjunct(&mut residual, predicate.clone());
        }
        if keys.is_empty() {
            return Ok(None);
        }
        let outer: Vec<Expr> = keys.iter().map(|(_, outer)| outer.clone()).collect();
        let inner: Vec<_> = keys.into_iter().map(|(inner, _)| inner).collect();
        grouped |= inner.len() > 1 || for_in;
        // Preserve the existing materialization budget for plain noninteger
        // scalar EXISTS; the expanded index targets correlated residuals and
        // WHERE filtering, whose optional cache has a separate bound.
        if scalar_exists
            && !grouped
            && !crate::bind::validate_expr_in(&inner[0], Some(&local_schema), local_context)?
                .is_integer()
        {
            return Ok(None);
        }
        let compact = (!for_in && correlated_residuals.len() == 1 && correlated_residuals[0].2)
            .then(|| {
                (
                    correlated_residuals[0].0.clone(),
                    correlated_residuals[0].1.clone(),
                )
            });
        let compact_integer = if let Some((inner_expr, outer_expr)) = &compact {
            let key_kind =
                crate::bind::validate_expr_in(&inner[0], Some(&local_schema), local_context)?;
            let inner_kind =
                crate::bind::validate_expr_in(inner_expr, Some(&local_schema), local_context)?;
            let outer_kind = crate::bind::validate_expr_in(outer_expr, Some(source), context)?;
            inner.len() == 1
                && key_kind.is_integer()
                && inner_kind.is_integer()
                && outer_kind.is_integer()
                && (inner_kind == Kind::Uint64) == (outer_kind == Kind::Uint64)
        } else {
            false
        };
        #[cfg(test)]
        if inspect.is_some() {
            EXISTS_PAIR_INSPECTION_STAGE.with(|stage| stage.set(3));
        }
        if let Some(candidate) = inspect {
            if self.view_definition
                || !compact_integer
                || for_in
                || scalar_exists
                || !query.locks.is_empty()
                || query.for_clause.is_some()
                || query.settings.is_some()
                || query.format_clause.is_some()
                || self.view.is_snapshot_relation(&name)
                || self.view.temporary(&name)?.is_some()
                || self.view.virtual_system_table(&name)?.is_some()
                || self
                    .view
                    .subscription(self.view.tenant(), name.split('.').next().unwrap_or(""))?
                    .is_some()
            {
                return Ok(None);
            }
            let Some(id) = local_schema.id else {
                return Ok(None);
            };
            #[cfg(test)]
            EXISTS_PAIR_INSPECTION_STAGE.with(|stage| stage.set(4));
            let (inner_value, outer_value) = compact.as_ref().expect("compact integer");
            let (
                Some(inner_key_index),
                Some(inner_value_index),
                Some(outer_key_index),
                Some(outer_value_index),
            ) = (
                batch_column(&inner[0], &local_schema, local_context)?,
                batch_column(inner_value, &local_schema, local_context)?,
                batch_column(&outer[0], source, caller)?,
                batch_column(outer_value, source, caller)?,
            )
            else {
                return Ok(None);
            };
            #[cfg(test)]
            EXISTS_PAIR_INSPECTION_STAGE.with(|stage| stage.set(5));
            let dates = match residual.as_ref().map(crate::bind::unparenthesized) {
                None => None,
                Some(Expr::BinaryOp {
                    left,
                    op: BinaryOperator::Gt,
                    right,
                }) if column(left)
                    && column(right)
                    && dependencies(left, &local_schema, &local_columns, context)?
                        == (true, false)
                    && dependencies(right, &local_schema, &local_columns, context)?
                        == (true, false)
                    && crate::bind::validate_expr_in(left, Some(&local_schema), local_context)?
                        == Kind::Date
                    && crate::bind::validate_expr_in(
                        right,
                        Some(&local_schema),
                        local_context,
                    )? == Kind::Date =>
                {
                    Some((left.as_ref().clone(), right.as_ref().clone()))
                }
                _ => return Ok(None),
            };
            if !self
                .execute(query, true, false, caller, Some(source), None)?
                .2
            {
                return Ok(None);
            }
            *candidate = Some(ExistsPairCandidate {
                table: (self.view.read_key(&name)?, local_schema.database_id, id),
                columns: [
                    inner_key_index,
                    inner_value_index,
                    outer_key_index,
                    outer_value_index,
                ],
                build: bound,
                outer_key: outer[0].clone(),
                outer_value: outer_value.clone(),
                inner_key: inner[0].clone(),
                inner_value: inner_value.clone(),
                dates,
            });
            return Ok(None);
        }
        let predicate = probe_predicate.expect("correlated key provides a predicate");
        if let Some(output) = &output {
            local_exprs.push(output.clone());
        }
        let mut projected = Vec::new();
        let mut projected_indexes = Vec::new();
        for expr in local_exprs {
            let Some(index) = batch_column(&expr, &local_schema, local_context)? else {
                return Ok(None);
            };
            if !projected_indexes.contains(&index) {
                projected_indexes.push(index);
                projected.push(expr);
            }
        }
        let mut group_schema = local_schema.clone();
        group_schema.fields = projected_indexes
            .iter()
            .map(|&i| local_schema.fields[i].clone())
            .collect();
        let group_columns: Vec<_> = local_columns
            .iter()
            .filter_map(|column| {
                projected_indexes
                    .iter()
                    .position(|&i| i == column.index)
                    .map(|index| {
                        let mut column = column.clone();
                        column.index = index;
                        column
                    })
            })
            .collect();
        let group_context = EvalContext {
            scope_columns: Some(&group_columns),
            ..context
        };
        let mut build = bound;
        let SetExpr::Select(select) = build.body.as_mut() else {
            unreachable!()
        };
        select.projection = if grouped {
            projected
                .iter()
                .cloned()
                .map(SelectItem::UnnamedExpr)
                .collect()
        } else {
            vec![SelectItem::UnnamedExpr(inner[0].clone())]
        };
        select.selection = residual;
        let independent = EvalContext {
            outer: None,
            scope_columns: None,
            exists_only: false,
            candidate_primary_in: None,
            ..caller
        };
        let mut key_set = HashSet::new();
        let mut groups: HashMap<crate::join::HashKey, Vec<Row>> = HashMap::new();
        let mut distinct: HashMap<crate::join::HashKey, Option<Cell>> = HashMap::new();
        let mut distinct_integer: HashMap<u64, Option<u64>> = HashMap::new();
        let mut bytes = 0usize;
        #[cfg(test)]
        let mut input_rows = 0usize;
        let available = EXISTS_HASH_BUDGET.saturating_sub(self.exists_hash_bytes.get());
        #[cfg(test)]
        let available = available.min(
            EXISTS_FILTER_TEST_BUDGET
                .with(Counter::get)
                .saturating_sub(self.exists_hash_bytes.get()),
        );
        let mut sink = |row: Row| {
            #[cfg(test)]
            {
                input_rows += 1;
            }
            check_cancel(&self.session.cancel)?;
            let values = if grouped {
                inner
                    .iter()
                    .map(|expr| {
                        crate::expr::eval(
                            expr,
                            Some(&group_schema),
                            &row,
                            EvalContext {
                                outer: None,
                                ..group_context
                            },
                        )
                    })
                    .collect::<Result<Vec<_>>>()?
            } else {
                row.clone()
            };
            if compact_integer {
                let Some(key) = integer_bits(&values[0]) else {
                    return Ok(true);
                };
                let (inner_expr, _) = compact.as_ref().expect("integer compact plan");
                let value = crate::expr::eval(
                    inner_expr,
                    Some(&group_schema),
                    &row,
                    EvalContext {
                        outer: None,
                        ..group_context
                    },
                )?;
                let Some(value) = integer_bits(&value) else {
                    return Ok(true);
                };
                update_integer_summary(&mut distinct_integer, key, value, &mut bytes, available)?;
                return Ok(true);
            }
            let indexes: Vec<_> = (0..values.len()).collect();
            if let Some(key) = crate::join::hash_key(&values, &indexes)? {
                if let Some((inner_expr, _)) = &compact {
                    let value = crate::expr::eval(
                        inner_expr,
                        Some(&group_schema),
                        &row,
                        EvalContext {
                            outer: None,
                            ..group_context
                        },
                    )?;
                    if value == Cell::Null {
                        return Ok(true);
                    }
                    if let Some(previous) = distinct.get_mut(&key) {
                        if let Some(previous_value) = previous.as_ref()
                            && crate::expr::compare(previous_value, &value)? != Ordering::Equal
                        {
                            *previous = None;
                        }
                    } else {
                        let additional = 192usize
                            .saturating_add(grouped_row_bytes(&values))
                            .saturating_add(crate::aggregate::payload(&value));
                        if bytes.saturating_add(additional) > available {
                            return Err(Error::resource("semi join hash exceeds subquery budget"));
                        }
                        bytes = bytes.saturating_add(additional);
                        distinct.insert(key, Some(value));
                    }
                } else {
                    let additional = if grouped {
                        grouped_row_bytes(&row)
                            .saturating_add(128)
                            .saturating_add(grouped_row_bytes(&values))
                    } else if !key_set.contains(&key) {
                        128usize.saturating_add(grouped_row_bytes(&values))
                    } else {
                        0
                    };
                    if bytes.saturating_add(additional) > available {
                        return Err(Error::resource("semi join hash exceeds subquery budget"));
                    }
                    bytes = bytes.saturating_add(additional);
                    if grouped {
                        groups.entry(key).or_default().push(row);
                    } else {
                        key_set.insert(key);
                    }
                }
            }
            Ok(true)
        };
        let _depth = self.enter()?;
        #[cfg(test)]
        crate::exec_guard::record_subquery_inner_scan();
        let result = if self.view_definition {
            let durable = self.view.without_temporary();
            crate::query::select_ordered(
                &build,
                &durable,
                independent,
                &self.session.cancel,
                false,
                false,
                Some(&mut sink),
            )
        } else {
            derived_query::execute(
                self.session,
                &build,
                self.view,
                independent,
                false,
                false,
                Some(&mut sink),
                0,
            )
        };
        match result {
            Ok(_) => {}
            Err(error) if error.code == 1037 => return Ok(None),
            Err(error) => return Err(error),
        }
        self.exists_hash_bytes
            .set(self.exists_hash_bytes.get().saturating_add(bytes));
        #[cfg(test)]
        if for_in {
            IN_FILTER_BUILDS.with(|count| count.set(count.get() + 1));
        } else {
            EXISTS_FILTER_BUILDS.with(|count| count.set(count.get() + 1));
            if compact_integer && EXISTS_PAIR_INPUT_TRACKING.with(Counter::get) {
                EXISTS_FILTER_INPUT_ROWS.with(|counts| {
                    counts
                        .borrow_mut()
                        .push((input_rows, distinct_integer.len()))
                });
            }
        }
        let rows = if compact_integer {
            let (_, outer) = compact.expect("integer compact plan");
            ExistsFilterRows::NotEqualInteger(Box::new(NotEqualIntegerFilter {
                rows: distinct_integer,
                outer,
            }))
        } else if let Some((_, outer)) = compact {
            ExistsFilterRows::NotEqual(Box::new(NotEqualFilter {
                rows: distinct,
                outer,
            }))
        } else if grouped {
            ExistsFilterRows::Groups(Box::new(ExistsFilterGroups {
                rows: groups,
                schema: group_schema,
                columns: group_columns,
                predicate,
            }))
        } else {
            ExistsFilterRows::Keys(key_set)
        };
        Ok(Some(ExistsFilter {
            outer,
            rows,
            output,
        }))
    }

    fn execute(
        &self,
        query: &Query,
        prepare: bool,
        exists_only: bool,
        caller: EvalContext<'_>,
        source: Option<&Schema>,
        row: Option<&[crate::types::Cell]>,
    ) -> Result<(Reply, Schema, bool)> {
        let _depth = self.enter()?;
        #[cfg(test)]
        if !prepare {
            crate::exec_guard::record_subquery_inner_scan();
            if CROSS_SCOPE_TRACE_ENABLED.with(Counter::get) {
                CROSS_SCOPE_TRACE.with(|trace| trace.borrow_mut().push((false, query.to_string())));
            }
        }
        // Parentheses can introduce a Query around the actual SELECT/UNION.
        // Remove only clause-free wrappers; clauses on either level must keep
        // their original evaluation order and validation.
        let mut query = query;
        while query.with.is_none()
            && query.order_by.is_none()
            && query.limit.is_none()
            && query.limit_by.is_empty()
            && query.offset.is_none()
            && query.fetch.is_none()
            && query.locks.is_empty()
            && query.for_clause.is_none()
            && query.settings.is_none()
            && query.format_clause.is_none()
        {
            let SetExpr::Query(inner) = query.body.as_ref() else {
                break;
            };
            query = inner;
        }
        crate::sql::validate_subquery(query)?;
        let correlated = Counter::new(false);
        let outer = OuterScope {
            schema: source,
            columns: caller.scope_columns.unwrap_or(&[]),
            row,
            parent: caller.outer,
            correlated: &correlated,
        };
        let context = EvalContext {
            subqueries: Some(self),
            outer: Some(&outer),
            scope_columns: None,
            exists_only,
            ..caller
        };
        let (reply, schema) = if self.view_definition {
            let durable = self.view.without_temporary();
            if crate::sql::has_derived_source(query) {
                derived_query::execute(
                    self.session,
                    query,
                    &durable,
                    context,
                    prepare,
                    true,
                    None,
                    0,
                )?
            } else if crate::sql::is_multi(query) {
                crate::join::select(
                    query,
                    &durable,
                    context,
                    &self.session.cancel,
                    prepare,
                    0,
                    None,
                    &|_| Ok(None),
                    None,
                )?
            } else {
                crate::query::select_ordered(
                    query,
                    &durable,
                    context,
                    &self.session.cancel,
                    prepare,
                    true,
                    None,
                )?
            }
        } else {
            derived_query::select(self.session, query, self.view, context, prepare)?
        };
        Ok((reply, schema, correlated.get()))
    }

    fn prepare_shared(
        &self,
        query: &Query,
        caller: EvalContext<'_>,
        source: Option<&Schema>,
    ) -> Result<(Rc<Schema>, bool)> {
        check_cancel(&self.session.cancel)?;
        if let Some((schema, correlated)) = self
            .entries
            .borrow()
            .iter()
            .find(|entry| &entry.query == query && entry.scope.matches(caller, source))
            .map(|entry| (entry.schema.clone(), entry.correlated))
        {
            // Correlation changes row values, not the prepared output schema.
            // Execution still rechecks the actual schema for every outer row.
            return Ok((schema, correlated));
        }
        let has_candidate =
            self.entries.borrow().iter().any(|entry| {
                entry.cross_scope_eligible && !entry.correlated && entry.query == *query
            });
        let closed = self.closed_deterministic_query(query, caller)?;
        if has_candidate && closed {
            // Prepare in an isolated cache: nested bindings must not consume the
            // statement's slots a second time merely to authorize this scope.
            let probe = Execution::new(self.session, self.view, caller);
            probe.depth.set(self.depth.get());
            let (_, schema, correlated) =
                probe.execute(query, true, false, caller, source, None)?;
            #[cfg(test)]
            CROSS_SCOPE_AUTH_PROBES.with(|count| count.set(count.get() + 1));
            let entries = self.entries.borrow();
            if let Some(entry) = entries.iter().find(|entry| {
                !correlated
                    && entry.cross_scope_eligible
                    && !entry.correlated
                    && entry.query == *query
                    && entry.scope.database == caller.database
                    && entry.schema.fields.len() == schema.fields.len()
                    && entry
                        .schema
                        .fields
                        .iter()
                        .zip(&schema.fields)
                        .all(|(a, b)| {
                            a.name == b.name
                                && a.kind == b.kind
                                && a.nullable == b.nullable
                                && a.float_display == b.float_display
                        })
            }) {
                #[cfg(test)]
                if CROSS_SCOPE_CANCEL.with(Counter::get) {
                    self.session
                        .cancel
                        .store(true, std::sync::atomic::Ordering::Release);
                }
                #[cfg(test)]
                if self.shareable_aggregate(query, caller) && entry.rows.is_some() {
                    if CANCEL_SHARED_AGGREGATE_HIT.with(Counter::get) {
                        self.session
                            .cancel
                            .store(true, std::sync::atomic::Ordering::Release);
                    }
                    if FILL_SHARED_AGGREGATE_BUDGET.with(Counter::get) {
                        self.bytes.set(MAX_RESULT);
                    }
                }
                check_cancel(&self.session.cancel)?;
                let alternative = ScopeKey::new(caller, source, true);
                let alt_bytes = alternative.byte_size();
                if self.alternative_scopes.get() < MAX_ALTERNATIVE_SCOPES
                    && self.alternative_scope_bytes.get().saturating_add(alt_bytes)
                        <= MAX_ALTERNATIVE_SCOPE_BYTES
                {
                    let next_count = self.alternative_scopes.get() + 1;
                    self.alternative_scopes.set(next_count);
                    self.alternative_scope_bytes
                        .set(self.alternative_scope_bytes.get().saturating_add(alt_bytes));
                    #[cfg(test)]
                    CROSS_SCOPE_MAX_ALTS.with(|max| max.set(max.get().max(next_count)));
                    #[cfg(test)]
                    CROSS_SCOPE_HITS.with(|hits| hits.set(hits.get() + 1));
                    #[cfg(test)]
                    if self.shareable_aggregate(query, caller) && entry.rows.is_some() {
                        SHARED_AGGREGATE_HITS.with(|hits| hits.set(hits.get() + 1));
                    }
                    entry.scope.alternatives.borrow_mut().push(alternative);
                    return Ok((entry.schema.clone(), false));
                }
            }
        }
        let (_, schema, correlated) = self.execute(query, true, false, caller, source, None)?;
        let schema = Rc::new(schema);
        let cross_scope_eligible = !correlated && closed;
        let mut entries = self.entries.borrow_mut();
        if let Some(entry) = entries
            .iter_mut()
            .find(|entry| &entry.query == query && entry.scope.matches(caller, source))
        {
            entry.schema = schema.clone();
            entry.correlated = correlated;
            entry.cross_scope_eligible = cross_scope_eligible;
            if correlated {
                entry.rows = None;
                entry.shareable_rows = false;
                entry.exists = None;
                entry.exists_filter = None;
                entry.in_filter = None;
                entry.membership = None;
            }
        } else {
            if entries.len() >= 32 {
                return Err(Error::resource("more than 32 independent subqueries"));
            }
            entries.push(Entry {
                query: query.clone(),
                scope: Rc::new(ScopeKey::new(caller, source, cross_scope_eligible)),
                schema: schema.clone(),
                correlated,
                cross_scope_eligible,
                rows: None,
                shareable_rows: false,
                exists: None,
                exists_filter: None,
                in_filter: None,
                membership: None,
                grouped: None,
            });
        }
        Ok((schema, correlated))
    }

    fn closed_deterministic_query(&self, query: &Query, caller: EvalContext<'_>) -> Result<bool> {
        #[cfg(test)]
        if CROSS_SCOPE_DISABLED.with(Counter::get) {
            return Ok(false);
        }
        let Some(base) = self.select_context else {
            return Ok(false);
        };
        if caller.database != base.database
            || caller.current_role != base.current_role
            || caller.tenant != base.tenant
            || caller.sql_mode != base.sql_mode
            || caller.view_security_invoker != base.view_security_invoker
            || caller.division_by_zero_is_error != base.division_by_zero_is_error
            || !std::ptr::eq(caller.time_zone, base.time_zone)
            || caller.candidate_primary_in.is_some()
        {
            return Ok(false);
        }
        struct Safe<'a, 'v, 'c> {
            execution: &'a Execution<'a, 'v>,
            database: &'c str,
        }
        impl Visitor for Safe<'_, '_, '_> {
            type Break = ();
            fn pre_visit_query(&mut self, query: &Query) -> ControlFlow<()> {
                let SetExpr::Select(select) = query.body.as_ref() else {
                    return ControlFlow::Break(());
                };
                if query.with.is_some()
                    || !query.locks.is_empty()
                    || query.limit.is_some()
                    || !query.limit_by.is_empty()
                    || query.offset.is_some()
                    || query.fetch.is_some()
                    || query.for_clause.is_some()
                    || query.settings.is_some()
                    || query.format_clause.is_some()
                    || select.into.is_some()
                {
                    ControlFlow::Break(())
                } else {
                    ControlFlow::Continue(())
                }
            }
            fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
                let safe = match expr {
                    Expr::Identifier(id) => id.quote_style.is_some() || !id.value.starts_with('@'),
                    Expr::CompoundIdentifier(ids) => ids
                        .iter()
                        .all(|id| id.quote_style.is_some() || !id.value.starts_with('@')),
                    Expr::Value(_)
                    | Expr::BinaryOp { .. }
                    | Expr::Nested(_)
                    | Expr::InSubquery { .. }
                    | Expr::Subquery(_)
                    | Expr::Like { .. }
                    | Expr::TypedString { .. }
                    | Expr::Interval(_)
                    | Expr::IsNull(_)
                    | Expr::IsNotNull(_) => true,
                    Expr::Function(f) => {
                        f.name.0.len() == 1
                            && ["sum", "count", "min", "max", "avg"]
                                .iter()
                                .any(|name| f.name.0[0].value.eq_ignore_ascii_case(name))
                    }
                    _ => false,
                };
                if safe {
                    ControlFlow::Continue(())
                } else {
                    ControlFlow::Break(())
                }
            }
            fn pre_visit_table_factor(&mut self, factor: &TableFactor) -> ControlFlow<()> {
                let TableFactor::Table {
                    name,
                    args: None,
                    with_hints,
                    version: None,
                    with_ordinality: false,
                    partitions,
                    json_path: None,
                    ..
                } = factor
                else {
                    return ControlFlow::Break(());
                };
                if !with_hints.is_empty() || !partitions.is_empty() {
                    return ControlFlow::Break(());
                }
                let Ok(table) = crate::schema::table_name(name, self.database) else {
                    return ControlFlow::Break(());
                };
                if self
                    .execution
                    .view
                    .temporary(&table)
                    .ok()
                    .flatten()
                    .is_some()
                    || self
                        .execution
                        .view
                        .virtual_system_table(&table)
                        .ok()
                        .flatten()
                        .is_some()
                    || !self.execution.view.schema(&table).is_ok_and(|schema| {
                        !schema.view
                            && schema.id.is_some()
                            && schema.database_id.is_some()
                            && schema.fields.iter().all(|field| {
                                !matches!(
                                    field.kind,
                                    crate::types::Kind::Float | crate::types::Kind::Float32
                                )
                            })
                    })
                {
                    return ControlFlow::Break(());
                }
                ControlFlow::Continue(())
            }
        }
        if query
            .visit(&mut Safe {
                execution: self,
                database: caller.database,
            })
            .is_break()
        {
            return Ok(false);
        }
        let probe = Execution::new(self.session, self.view, caller);
        probe.depth.set(self.depth.get());
        let context = EvalContext {
            outer: None,
            scope_columns: None,
            candidate_primary_in: None,
            ..caller
        };
        match probe.execute(query, true, false, context, None, None) {
            Ok((_, _, false)) => Ok(true),
            Err(error) if error.code == 1317 => Err(error),
            _ => Ok(false),
        }
    }

    fn charge_bytes(&self, amount: usize) -> Result<()> {
        let mut current = self.bytes.get();
        if amount > MAX_RESULT.saturating_sub(current) {
            // Candidate reuse is optional. Required results reclaim idle cache
            // entries; an active scan keeps its rows and their memory charge.
            let needed = amount - MAX_RESULT.saturating_sub(current);
            let mut released = 0usize;
            self.scan_rows.borrow_mut().retain(|(table, key), rows| {
                if released >= needed || Rc::strong_count(rows) > 1 {
                    return true;
                }
                released = released.saturating_add(scan_cache_bytes(table, key, rows));
                false
            });
            current = current.saturating_sub(released);
            if amount > MAX_RESULT.saturating_sub(current) {
                let mut candidate = self.joined_candidate.borrow_mut();
                if candidate.as_ref().is_some_and(|candidate| {
                    candidate
                        .entry
                        .rows
                        .as_ref()
                        .is_some_and(|rows| Rc::strong_count(rows) == 1)
                }) {
                    current = current.saturating_sub(candidate.take().unwrap().bytes);
                }
            }
            if amount > MAX_RESULT.saturating_sub(current) {
                let needed = amount - MAX_RESULT.saturating_sub(current);
                let mut released = 0usize;
                self.derived
                    .borrow_mut()
                    .retain(|_, (rows, _, bytes, generation)| {
                        if released >= needed || Rc::strong_count(rows) > 1 {
                            return true;
                        }
                        released = released.saturating_add(*bytes);
                        if let Some(generation) = generation {
                            crate::cte_diagnostics::record("memo_evict", || {
                                format!(
                                    "memo_generation={} producer_run={} budget_bytes={bytes}",
                                    generation.number, generation.producer.run
                                )
                            });
                        }
                        false
                    });
                current = current.saturating_sub(released);
            }
            self.bytes.set(current);
        }
        let bytes = current.saturating_add(amount);
        if bytes > MAX_RESULT {
            return Err(Error::resource(
                "subqueries exceed 4 MiB materialization budget",
            ));
        }
        self.bytes.set(bytes);
        Ok(())
    }

    fn charge_rows(&self, rows: &[Row]) -> Result<()> {
        self.charge_bytes(serde_json::to_vec(rows).map_err(storage)?.len())
    }

    fn reserve_extrema<T>(&self, rows: &mut Vec<T>) -> Result<()> {
        if rows.len() != rows.capacity() {
            return Ok(());
        }
        let size = std::mem::size_of::<T>();
        let mut additional = 1024;
        if let Err(error) = self.charge_bytes(additional * size) {
            if error.code != 1037 {
                return Err(error);
            }
            additional = MAX_RESULT.saturating_sub(self.bytes.get()) / size;
            if additional == 0 {
                return Err(error);
            }
            self.charge_bytes(additional * size)?;
        }
        let old_capacity = rows.capacity();
        rows.try_reserve_exact(additional)
            .map_err(|_| Error::resource("correlated candidate summary allocation failed"))?;
        let allocated = rows.capacity().saturating_sub(old_capacity);
        if allocated > additional {
            self.charge_bytes((allocated - additional).saturating_mul(size))?;
        }
        Ok(())
    }

    /// Share the materialized rows of an independently evaluable derived body
    /// within this statement. Charging keeps the memo inside the execution's
    /// existing materialization budget; the count cap and budget overruns
    /// leave the body unshared and later references keep streaming it.
    fn share_derived(
        &self,
        query: &Query,
        reorder_forbidden: bool,
        rows: Rc<Vec<Row>>,
        schema: &Schema,
        producer: Option<crate::cte_diagnostics::Producer>,
    ) -> Result<Option<crate::cte_diagnostics::Generation>> {
        let started = producer.map(|_| std::time::Instant::now());
        if self.derived.borrow().len() >= SHARED_DERIVED_LIMIT {
            if let Some(producer) = producer {
                crate::cte_diagnostics::record("memo_skip", || {
                    format!("producer_run={} reason=entry_limit", producer.run)
                });
            }
            return Ok(None);
        }
        let bytes = serde_json::to_vec(&*rows).map_err(storage)?.len();
        if let Err(error) = self.charge_bytes(bytes) {
            if let Some(producer) = producer {
                crate::cte_diagnostics::record("memo_skip", || {
                    format!(
                        "producer_run={} reason=budget budget_bytes={bytes}",
                        producer.run
                    )
                });
            }
            return Err(error);
        }
        let generation = crate::cte_diagnostics::generation(producer, reorder_forbidden);
        if let Some((_, _, old_bytes, old_generation)) = self.derived.borrow_mut().insert(
            (query.clone(), reorder_forbidden),
            (rows, schema.clone(), bytes, generation),
        ) {
            self.bytes.set(self.bytes.get().saturating_sub(old_bytes));
            if let Some(old) = old_generation {
                crate::cte_diagnostics::record("memo_evict", || {
                    format!(
                        "memo_generation={} producer_run={} reason=replaced",
                        old.number, old.producer.run
                    )
                });
            }
        }
        if let Some(generation) = generation {
            crate::cte_diagnostics::record("memo_install", || {
                format!(
                    "memo_generation={} producer_run={} producer_cte={} ordered={} budget_bytes={bytes} install_wall_ns={} cpu_ns=unavailable",
                    generation.number,
                    generation.producer.run,
                    crate::cte_diagnostics::declaration(generation.producer.declaration),
                    generation.ordered,
                    started.unwrap().elapsed().as_nanos()
                )
            });
        }
        Ok(generation)
    }

    fn shared_derived(
        &self,
        query: &Query,
        reorder_forbidden: bool,
    ) -> Option<crate::context::DerivedRows> {
        let derived = self.derived.borrow();
        // An order-preserving execution can serve an unconstrained consumer.
        // Never replay a reordered execution for an order-sensitive consumer.
        derived
            .get(&(query.clone(), reorder_forbidden))
            .or_else(|| {
                (!reorder_forbidden)
                    .then(|| derived.get(&(query.clone(), true)))
                    .flatten()
            })
            .map(|(rows, schema, _, generation)| (rows.clone(), schema.clone(), *generation))
    }

    #[allow(clippy::too_many_arguments)]
    fn build_grouped(
        &self,
        query: &Query,
        exists_only: bool,
        caller: EvalContext<'_>,
        source: Option<&Schema>,
        expected: &Schema,
        row: &[Cell],
        joined_filter: bool,
    ) -> Result<Option<Grouped>> {
        if crate::sql::is_multi(query) {
            return self.build_grouped_multi(query, exists_only, caller, source, expected, row);
        }
        struct Nested;
        impl Visitor for Nested {
            type Break = ();
            fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
                if matches!(
                    expr,
                    Expr::Subquery(_)
                        | Expr::Exists { .. }
                        | Expr::InSubquery { .. }
                        | Expr::AnyOp { .. }
                        | Expr::AllOp { .. }
                ) {
                    ControlFlow::Break(())
                } else {
                    ControlFlow::Continue(())
                }
            }
        }
        if query.visit(&mut Nested).is_break()
            || query.with.is_some()
            || query.order_by.is_some()
            || query.limit.is_some()
            || query.offset.is_some()
            || query.fetch.is_some()
        {
            return Ok(None);
        }
        let SetExpr::Select(select) = query.body.as_ref() else {
            return Ok(None);
        };
        if select.from.len() != 1
            || !select.from[0].joins.is_empty()
            || select.distinct.is_some()
            || select.having.is_some()
            || !matches!(&select.group_by, GroupByExpr::Expressions(keys, _) if keys.is_empty())
        {
            return Ok(None);
        }
        let TableFactor::Table { args: None, .. } = &select.from[0].relation else {
            return Ok(None);
        };
        let bound = crate::relation_bind::query(query, false)?;
        let SetExpr::Select(select) = bound.body.as_ref() else {
            unreachable!()
        };
        let Some(source) = source else {
            return Ok(None);
        };
        let local_name =
            crate::schema::table_name(crate::sql::relation(&select.from[0])?, caller.database)?;
        let local_schema = self.view.schema(&local_name)?;
        let local_columns = crate::relation_bind::scope_columns(&bound, Some(&local_schema))?;
        let correlated = Counter::new(false);
        let outer = OuterScope {
            schema: Some(source),
            columns: caller.scope_columns.unwrap_or(&[]),
            row: Some(row),
            parent: caller.outer,
            correlated: &correlated,
        };
        let context = EvalContext {
            outer: Some(&outer),
            scope_columns: None,
            ..caller
        };
        let local_context = EvalContext {
            scope_columns: Some(&local_columns),
            ..context
        };
        let mut predicates = Vec::new();
        if let Some(selection) = &select.selection {
            conjuncts(selection, &mut predicates);
        }
        let mut residual = None;
        let mut outer_expressions = Vec::new();
        let mut inner_expressions = Vec::new();
        let mut inequality = None;
        for predicate in predicates {
            let mut correlated = false;
            if let Expr::BinaryOp { left, op, right } = crate::bind::unparenthesized(predicate)
                && matches!(op, BinaryOperator::Eq | BinaryOperator::NotEq)
            {
                let left = left.as_ref();
                let right = right.as_ref();
                let pair = correlation_pair(left, right, &local_schema, &local_columns, context)?;
                if let Some((inner, outer)) = pair {
                    if matches!(op, BinaryOperator::NotEq) && (!exists_only || inequality.is_some())
                    {
                        return Ok(None);
                    }
                    let inner_kind =
                        crate::bind::validate_expr_in(inner, Some(&local_schema), local_context)?;
                    let outer_kind = crate::bind::validate_expr_in(outer, Some(source), context)?;
                    if inner_kind != outer_kind {
                        return Ok(None);
                    }
                    if matches!(op, BinaryOperator::Eq) {
                        inner_expressions.push(inner.clone());
                        outer_expressions.push(outer.clone());
                    } else {
                        inequality = Some((inner.clone(), outer.clone()));
                    }
                    correlated = true;
                }
            }
            if correlated {
                continue;
            }
            if dependencies(predicate, &local_schema, &local_columns, context)?.1 {
                return Ok(None);
            }
            append_conjunct(&mut residual, predicate.clone());
        }
        if inner_expressions.is_empty() {
            return Ok(None);
        }
        // Inequality probes also retain per-group extrema. Use an available
        // primary prefix instead of materializing that larger auxiliary cache.
        let prefix = inequality.is_some()
            && crate::expr::primary_key_prefix(
                select.selection.as_ref(),
                &local_schema,
                local_context,
            )
            .is_some();
        let candidate_filter =
            correlation_filter(&outer_expressions, context.outer, prefix && joined_filter)?;
        if prefix && (!joined_filter || candidate_filter.is_none()) {
            return Ok(None);
        }
        let leading_integer_key = prefix
            && inner_expressions.len() == 1
            && local_schema.primary.first().is_some_and(|&index| {
                let field = &local_schema.fields[index];
                field.kind.is_integer()
                    && match crate::bind::unparenthesized(&inner_expressions[0]) {
                        Expr::Identifier(name) => crate::schema::name_eq(&name.value, &field.name),
                        Expr::CompoundIdentifier(parts) => parts
                            .last()
                            .is_some_and(|name| crate::schema::name_eq(&name.value, &field.name)),
                        _ => false,
                    }
            });
        let prefix_filter = leading_integer_key
            .then(|| candidate_filter.clone())
            .flatten();
        let value = if exists_only {
            None
        } else {
            if !crate::aggregate::needed(&bound)
                || select.projection.len() != 1
                || expected.fields.len() != 1
            {
                return Ok(None);
            }
            let expression = match &select.projection[0] {
                SelectItem::UnnamedExpr(expr) | SelectItem::ExprWithAlias { expr, .. } => expr,
                _ => return Ok(None),
            };
            if dependencies(expression, &local_schema, &local_columns, context)?.1 {
                return Ok(None);
            }
            Some(expression.clone())
        };

        let mut grouped = bound.clone();
        let SetExpr::Select(grouped_select) = grouped.body.as_mut() else {
            unreachable!()
        };
        grouped_select.projection = inner_expressions
            .iter()
            .enumerate()
            .map(|(index, expr)| SelectItem::ExprWithAlias {
                expr: expr.clone(),
                alias: Ident::new(format!("__mors_correlation_{index}")),
            })
            .collect::<Vec<_>>();
        if let Some((inner, _)) = &inequality {
            for (name, alias) in [("min", "__mors_group_min"), ("max", "__mors_group_max")] {
                grouped_select.projection.push(SelectItem::ExprWithAlias {
                    expr: extremum(name, inner.clone()),
                    alias: Ident::new(alias),
                });
            }
        }
        if let Some(value) = value {
            grouped_select.projection.push(SelectItem::ExprWithAlias {
                expr: value,
                alias: Ident::new("__mors_group_value"),
            });
        }
        grouped_select.selection = residual;
        if let Some(filter) = candidate_filter {
            let keys = if inner_expressions.len() == 1 {
                inner_expressions[0].clone()
            } else {
                Expr::Tuple(inner_expressions.clone())
            };
            // The filtered outer leaf is a superset of every key that can probe
            // this cache. Reuse IN's bounded hash membership and keep the full
            // residual predicate and empty-group result on the original path.
            append_conjunct(
                &mut grouped_select.selection,
                Expr::InSubquery {
                    expr: Box::new(keys),
                    subquery: Box::new(filter),
                    negated: false,
                },
            );
        }
        grouped_select.group_by = GroupByExpr::Expressions(inner_expressions, Vec::new());
        let candidate_prefix =
            prefix_filter
                .as_ref()
                .map(|query| crate::context::CandidatePrimaryIn {
                    table: &local_name,
                    query,
                });
        let independent = EvalContext {
            outer: None,
            scope_columns: None,
            exists_only: false,
            candidate_primary_in: candidate_prefix.as_ref(),
            ..caller
        };
        let _depth = self.enter()?;
        let key_width = outer_expressions.len();
        let value_width = if exists_only {
            2 * usize::from(inequality.is_some())
        } else {
            1
        };
        // These rows feed the grouped cache and are not a client reply. Charge
        // the compacted cache below to the statement's subquery budget.
        let mut rows = Vec::new();
        let compact_extrema = joined_filter && key_width == 1 && value_width == 2;
        let mut narrow_extrema = Vec::<NarrowIntegerExtrema>::new();
        let mut wide_extrema: Option<Vec<IntegerExtrema>> = None;
        let mut transient_bytes = 0usize;
        let mut sink = |row: Row| {
            if compact_extrema {
                let [key, min, max] = row.as_slice() else {
                    return Err(bad("invalid grouped subquery row"));
                };
                if *key == Cell::Null {
                    return Ok(true);
                }
                let Cell::Int(key) = key else {
                    return Err(Error::resource("unsupported candidate summary type"));
                };
                let key = i32::try_from(*key)
                    .map_err(|_| Error::resource("candidate summary integer out of range"))?;
                let narrow = |cell: &Cell, null_bit| -> Result<(i32, u8)> {
                    match cell {
                        Cell::Int(value) => Ok((
                            i32::try_from(*value).map_err(|_| {
                                Error::resource("candidate summary integer out of range")
                            })?,
                            0,
                        )),
                        Cell::Null => Ok((0, null_bit)),
                        _ => Err(Error::resource("unsupported candidate summary type")),
                    }
                };
                let (min, min_null) = narrow(min, 1)?;
                let (max, max_null) = narrow(max, 2)?;
                let (min, max) = match (min_null, max_null) {
                    (0, 0) if min <= max => (min, max),
                    (1, 2) => (1, 0),
                    _ => return Err(Error::resource("invalid candidate summary extrema")),
                };
                let narrow_values = i16::try_from(min).ok().zip(i16::try_from(max).ok());
                if wide_extrema.is_none() && narrow_values.is_none() {
                    // Both vectors coexist while upgrading. Account for that
                    // peak before allocating, then release the old capacity.
                    let old_capacity = narrow_extrema.capacity();
                    let mut wide = Vec::new();
                    self.charge_bytes(old_capacity * std::mem::size_of::<IntegerExtrema>())?;
                    wide.try_reserve_exact(old_capacity).map_err(|_| {
                        Error::resource("correlated candidate summary allocation failed")
                    })?;
                    if wide.capacity() > old_capacity {
                        self.charge_bytes(
                            (wide.capacity() - old_capacity)
                                * std::mem::size_of::<IntegerExtrema>(),
                        )?;
                    }
                    for (index, row) in std::mem::take(&mut narrow_extrema).into_iter().enumerate()
                    {
                        if index % 1024 == 0 {
                            check_cancel(&self.session.cancel)?;
                        }
                        wide.push(IntegerExtrema {
                            key: row.key,
                            min: i32::from(row.min),
                            max: i32::from(row.max),
                        });
                    }
                    self.bytes.set(self.bytes.get().saturating_sub(
                        old_capacity * std::mem::size_of::<NarrowIntegerExtrema>(),
                    ));
                    wide_extrema = Some(wide);
                }
                if let Some(wide) = &mut wide_extrema {
                    self.reserve_extrema(wide)?;
                    wide.push(IntegerExtrema { key, min, max });
                } else {
                    let (min, max) = narrow_values.expect("wide extrema were upgraded");
                    self.reserve_extrema(&mut narrow_extrema)?;
                    narrow_extrema.push(NarrowIntegerExtrema { key, min, max });
                }
                return Ok(true);
            }
            if joined_filter {
                transient_bytes = transient_bytes.saturating_add(grouped_row_bytes(&row));
                if transient_bytes > MAX_RESULT.saturating_sub(self.bytes.get()) {
                    return Err(Error::resource(
                        "correlated candidate summary exceeds 4 MiB",
                    ));
                }
            }
            rows.push(row);
            Ok(true)
        };
        #[cfg(test)]
        crate::exec_guard::record_subquery_inner_scan();
        #[cfg(test)]
        if CROSS_SCOPE_TRACE_ENABLED.with(Counter::get) {
            CROSS_SCOPE_TRACE.with(|trace| trace.borrow_mut().push((true, query.to_string())));
        }
        let (_, grouped_schema) = derived_query::execute(
            self.session,
            &grouped,
            self.view,
            independent,
            false,
            false,
            Some(&mut sink),
            0,
        )?;
        if grouped_schema.fields.len() != key_width + value_width
            || (!exists_only && grouped_schema.fields[key_width].kind != expected.fields[0].kind)
        {
            return Err(storage("grouped subquery schema changed during execution"));
        }
        for row in &rows {
            if row.len() != key_width + value_width {
                return Err(bad("invalid grouped subquery row"));
            }
            for cell in row.iter().take(key_width) {
                crate::keys::equality_key(cell)?;
            }
        }
        let integer_keys = rows.iter().all(|row| {
            row[..key_width]
                .iter()
                .all(|cell| matches!(cell, Cell::Int(_)))
        });
        let rows = if compact_extrema {
            check_cancel(&self.session.cancel)?;
            let rows = if let Some(mut rows) = wide_extrema {
                rows.sort_unstable_by_key(|row| row.key);
                GroupedRows::IntegerExtrema(rows)
            } else {
                narrow_extrema.sort_unstable_by_key(|row| row.key);
                GroupedRows::NarrowIntegerExtrema(narrow_extrema)
            };
            check_cancel(&self.session.cancel)?;
            rows
        } else if integer_keys {
            rows.sort_by(|left, right| compare_integer_group_rows(left, right, key_width));
            let mut keys = Vec::with_capacity(rows.len().saturating_mul(key_width));
            let mut values = Vec::with_capacity(rows.len());
            for mut row in rows {
                let value = row.split_off(key_width);
                keys.extend(row.into_iter().map(|cell| {
                    let Cell::Int(value) = cell else {
                        unreachable!()
                    };
                    value
                }));
                if value_width != 0 {
                    values.push(value);
                }
            }
            let keys = GroupedKeys::new(keys, key_width);
            let values = GroupedValues::compact(values, value_width);
            let bytes = keys.bytes().saturating_add(values.bytes());
            // Packed keys and columnar values avoid String-sized enums per scalar.
            self.charge_bytes(bytes)?;
            GroupedRows::Integer { keys, values }
        } else {
            rows.sort_by(|left, right| compare_group_rows(left, right, key_width));
            self.charge_rows(&rows)?;
            GroupedRows::Generic(rows)
        };
        let empty = if exists_only {
            Vec::new()
        } else {
            let mut empty = bound;
            let SetExpr::Select(empty_select) = empty.body.as_mut() else {
                unreachable!()
            };
            empty_select.selection = Some(Expr::Value(Value::Boolean(false)));
            let (reply, schema) =
                derived_query::select(self.session, &empty, self.view, independent, false)?;
            self.charge_rows(&reply.rows)?;
            if schema.fields.len() != 1
                || schema.fields[0].kind != expected.fields[0].kind
                || reply.rows.len() != 1
                || reply.rows[0].len() != 1
            {
                return Err(storage(
                    "empty grouped subquery schema changed during execution",
                ));
            }
            reply.rows.into_iter().next().unwrap()
        };
        Ok(Some(Grouped {
            outer: outer_expressions,
            inequality: inequality.map(|(_, outer)| outer),
            key_width,
            value_width,
            rows,
            empty,
        }))
    }

    fn build_grouped_multi(
        &self,
        query: &Query,
        exists_only: bool,
        caller: EvalContext<'_>,
        source: Option<&Schema>,
        expected: &Schema,
        row: &[Cell],
    ) -> Result<Option<Grouped>> {
        if exists_only || !self.view.is_committed_read() || self.view_definition {
            return Ok(None);
        }
        let Some(source) = source else {
            return Ok(None);
        };
        let SetExpr::Select(select) = query.body.as_ref() else {
            return Ok(None);
        };
        let Some(selection) = &select.selection else {
            return Ok(None);
        };
        let [item] = select.projection.as_slice() else {
            return Ok(None);
        };
        let expression = match item {
            SelectItem::UnnamedExpr(expr) | SelectItem::ExprWithAlias { expr, .. } => expr,
            _ => return Ok(None),
        };
        fn empty_expression(
            expr: &Expr,
            allowed: &mut Vec<Expr>,
            aggregates: &mut usize,
        ) -> Option<Expr> {
            match expr {
                Expr::Nested(inner) => Some(Expr::Nested(Box::new(empty_expression(
                    inner, allowed, aggregates,
                )?))),
                Expr::Function(function) => {
                    let operation = function.name.to_string().to_ascii_lowercase();
                    if !matches!(operation.as_str(), "min" | "max" | "count")
                        || function.to_string() != format!("{}{}", function.name, function.args)
                    {
                        return None;
                    }
                    let FunctionArguments::List(args) = &function.args else {
                        return None;
                    };
                    if args.duplicate_treatment.is_some() || !args.clauses.is_empty() {
                        return None;
                    }
                    match args.args.as_slice() {
                        [FunctionArg::Unnamed(FunctionArgExpr::Wildcard)]
                            if operation == "count" => {}
                        [FunctionArg::Unnamed(FunctionArgExpr::Expr(arg))]
                            if matches!(
                                crate::bind::unparenthesized(arg),
                                Expr::Identifier(_) | Expr::CompoundIdentifier(_)
                            ) => {}
                        _ => return None,
                    }
                    *aggregates += 1;
                    allowed.push(expr.clone());
                    Some(Expr::Value(if operation == "count" {
                        Value::Number("0".into(), false)
                    } else {
                        Value::Null
                    }))
                }
                _ => None,
            }
        }
        let mut allowed = Vec::new();
        let mut aggregates = 0;
        let Some(empty_expression) = empty_expression(expression, &mut allowed, &mut aggregates)
        else {
            return Ok(None);
        };
        if aggregates == 0 {
            return Ok(None);
        }
        let mut local_schema = None::<Schema>;
        let mut columns = Vec::new();
        let mut slot_sources = Vec::new();
        let mut source_count = 0;
        for table in crate::sql::sources(query)? {
            let TableFactor::Table {
                name,
                alias,
                args: None,
                ..
            } = &table.relation
            else {
                return Ok(None);
            };
            if alias
                .as_ref()
                .is_some_and(|alias| !alias.columns.is_empty())
            {
                return Ok(None);
            }
            let qualifier = alias
                .as_ref()
                .map(|a| a.name.value.clone())
                .unwrap_or_else(|| name.0.last().unwrap().value.clone());
            let name = crate::schema::table_name(name, caller.database)?;
            let schema = self.view.schema(&name)?;
            if schema.view || self.view.virtual_system_table(&name)?.is_some() {
                return Ok(None);
            }
            let target = local_schema.get_or_insert_with(|| {
                let mut schema = schema.clone();
                schema.fields.clear();
                schema.primary.clear();
                schema.indexes.clear();
                schema
            });
            for field in schema.fields {
                let index = target.fields.len();
                columns.push(OuterColumn {
                    origin: Some(Rc::new(table.relation.clone())),
                    qualifier: Some(qualifier.clone()),
                    name: field.name.clone(),
                    storage_name: field.name.clone(),
                    index,
                    correlation_filter: None,
                    join_correlation_filter: None,
                });
                target.fields.push(field);
                slot_sources.push(source_count);
            }
            source_count += 1;
        }
        let Some(local_schema) = local_schema else {
            return Ok(None);
        };
        let correlated = Counter::new(false);
        let outer = OuterScope {
            schema: Some(source),
            columns: caller.scope_columns.unwrap_or(&[]),
            row: Some(row),
            parent: caller.outer,
            correlated: &correlated,
        };
        let Some(correlation) = bound_correlation(selection, &local_schema, &columns, &outer)?
        else {
            return Ok(None);
        };
        if !correlation_build_is_closed(query, &correlation, &local_schema, &columns, &outer)? {
            return Ok(None);
        }
        // Only build a multi-source candidate when direct inner equalities
        // connect every source. A CROSS JOIN can still qualify via WHERE.
        let mut predicates = Vec::new();
        if let Some(filter) = &correlation.local_filter {
            conjuncts(filter, &mut predicates);
        }
        for table in &select.from {
            for join in &table.joins {
                if let JoinOperator::Inner(JoinConstraint::On(on)) = &join.join_operator {
                    conjuncts(on, &mut predicates);
                }
            }
        }
        let mut connected = vec![false; source_count];
        connected[0] = true;
        let mut edges = Vec::new();
        for predicate in predicates {
            if let Expr::BinaryOp {
                left,
                op: BinaryOperator::Eq,
                right,
            } = crate::bind::unparenthesized(predicate)
                && let (
                    Ok(CorrelationColumn::Local(left, _)),
                    Ok(CorrelationColumn::Local(right, _)),
                ) = (
                    correlation_column(left, &local_schema, &columns, &outer),
                    correlation_column(right, &local_schema, &columns, &outer),
                )
            {
                edges.push((slot_sources[left], slot_sources[right]));
            }
        }
        for _ in 0..source_count {
            for &(left, right) in &edges {
                if connected[left] || connected[right] {
                    connected[left] = true;
                    connected[right] = true;
                }
            }
        }
        if connected.iter().any(|connected| !connected) {
            return Ok(None);
        }
        // Stored DECIMAL values have a fixed declared scale. Reject any
        // unexpected duplicate comparison keys during materialization below.
        if correlation.keys.iter().any(|key| {
            let kind = &local_schema.fields[key.inner_slot].kind;
            !(kind.is_integer() || matches!(kind, Kind::Decimal(..)))
        }) {
            return Ok(None);
        }
        struct Safe<'a> {
            schema: &'a Schema,
            columns: &'a [OuterColumn],
            outer: &'a OuterScope<'a>,
            allowed: &'a [Expr],
            safe: bool,
        }
        impl Safe<'_> {
            fn term(&self, expr: &Expr) -> Option<u8> {
                match crate::bind::unparenthesized(expr) {
                    Expr::Identifier(_) | Expr::CompoundIdentifier(_) => {
                        let kind =
                            match correlation_column(expr, self.schema, self.columns, self.outer)
                                .ok()?
                            {
                                CorrelationColumn::Local(_, kind)
                                | CorrelationColumn::Parent(_, kind) => kind,
                                CorrelationColumn::Other => return None,
                            };
                        if kind.is_integer() || matches!(kind, Kind::Decimal(..)) {
                            Some(1)
                        } else if kind.is_text() {
                            Some(2)
                        } else {
                            None
                        }
                    }
                    Expr::Value(Value::Number(number, _)) if number.parse::<i64>().is_ok() => {
                        Some(1)
                    }
                    Expr::Value(Value::SingleQuotedString(_)) => Some(2),
                    Expr::Value(Value::Null) => Some(0),
                    _ => None,
                }
            }
        }
        impl Visitor for Safe<'_> {
            type Break = ();
            fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
                let safe = match expr {
                    Expr::Identifier(_) | Expr::CompoundIdentifier(_) => {
                        match correlation_column(expr, self.schema, self.columns, self.outer) {
                            Ok(
                                CorrelationColumn::Local(_, kind)
                                | CorrelationColumn::Parent(_, kind),
                            ) => {
                                kind.is_integer()
                                    || matches!(kind, Kind::Decimal(..))
                                    || kind.is_text()
                            }
                            _ => false,
                        }
                    }
                    Expr::Value(
                        Value::Number(..)
                        | Value::Boolean(_)
                        | Value::Null
                        | Value::SingleQuotedString(_),
                    )
                    | Expr::Nested(_) => true,
                    Expr::Function(_) => self.allowed.contains(expr),
                    Expr::BinaryOp { left, op, right } => {
                        if self.allowed.contains(expr) || *op == BinaryOperator::And {
                            true
                        } else if matches!(
                            op,
                            BinaryOperator::Eq
                                | BinaryOperator::NotEq
                                | BinaryOperator::Lt
                                | BinaryOperator::LtEq
                                | BinaryOperator::Gt
                                | BinaryOperator::GtEq
                        ) {
                            match (self.term(left), self.term(right)) {
                                (Some(a), Some(b)) => a == 0 || b == 0 || a == b,
                                _ => false,
                            }
                        } else {
                            false
                        }
                    }
                    _ => false,
                };
                if !safe {
                    self.safe = false;
                    return ControlFlow::Break(());
                }
                ControlFlow::Continue(())
            }
        }
        let mut safe = Safe {
            schema: &local_schema,
            columns: &columns,
            outer: &outer,
            allowed: &allowed,
            safe: true,
        };
        let _ = query.visit(&mut safe);
        if !safe.safe {
            return Ok(None);
        }
        let mut inner = Vec::new();
        let mut outer_exprs = Vec::new();
        let mut domains = Vec::new();
        for key in &correlation.keys {
            let Expr::BinaryOp { left, right, .. } = crate::bind::unparenthesized(&key.predicate)
            else {
                unreachable!()
            };
            let (local, parent) = match correlation_column(left, &local_schema, &columns, &outer)? {
                CorrelationColumn::Local(..) => (left, right),
                _ => (right, left),
            };
            inner.push((**local).clone());
            outer_exprs.push((**parent).clone());
            domains.push(key.comparison.clone());
        }
        let mut build = query.clone();
        let SetExpr::Select(build_select) = build.body.as_mut() else {
            unreachable!()
        };
        build_select.selection = correlation.local_filter;
        build_select.group_by = GroupByExpr::Expressions(inner.clone(), Vec::new());
        build_select.projection = inner
            .into_iter()
            .enumerate()
            .map(|(index, expr)| SelectItem::ExprWithAlias {
                expr,
                alias: Ident::new(format!("__mors_correlation_{index}")),
            })
            .collect();
        build_select.projection.push(SelectItem::ExprWithAlias {
            expr: expression.clone(),
            alias: Ident::new("__mors_group_value"),
        });
        let budget = EXISTS_HASH_BUDGET;
        #[cfg(test)]
        let budget = budget.min(GROUPED_MULTI_TEST_BUDGET.with(Counter::get));
        let mut reservation =
            crate::join::budget::Reservation::new(self.exists_hash_bytes.clone(), budget);
        let mut fallback = false;
        let mut values = HashMap::new();
        let mut sink = |row: Row| -> Result<bool> {
            #[cfg(test)]
            if GROUPED_MULTI_TEST_CANCEL.with(Counter::get) {
                self.session
                    .cancel
                    .store(true, std::sync::atomic::Ordering::Release);
            }
            check_cancel(&self.session.cancel)?;
            let mut key = Vec::with_capacity(domains.len());
            for (domain, cell) in domains.iter().zip(&row) {
                let Some(value) = domain.encode(cell)? else {
                    return Ok(true);
                };
                key.push(value);
            }
            if row.len() != domains.len() + 1 {
                return Err(bad("invalid grouped subquery row"));
            }
            let charge = grouped_row_bytes(&row)
                .saturating_mul(2)
                .saturating_add(128);
            if reservation.reserve(charge).is_err() {
                fallback = true;
                return Err(Error::resource("grouped optimization budget exhausted"));
            }
            if values
                .insert(key, vec![row[domains.len()].clone()])
                .is_some()
            {
                fallback = true;
                return Err(Error::resource("grouped comparison domains differ"));
            }
            Ok(true)
        };
        let independent = EvalContext {
            outer: None,
            scope_columns: None,
            exists_only: false,
            candidate_primary_in: None,
            ..caller
        };
        let empty = match crate::expr::eval(&empty_expression, None, &[], independent) {
            Ok(value) => vec![value],
            Err(error) if error.code == 1317 || error.fatal => return Err(error),
            Err(_) => return Ok(None),
        };
        let _depth = self.enter()?;
        #[cfg(test)]
        crate::exec_guard::record_subquery_inner_scan();
        let result = derived_query::execute(
            self.session,
            &build,
            self.view,
            independent,
            false,
            false,
            Some(&mut sink),
            0,
        );
        let (_, schema) = match result {
            Err(error)
                if !error.fatal && (error.join_candidate_limit || error.aggregate_spill_limit) =>
            {
                check_cancel(&self.session.cancel)?;
                #[cfg(test)]
                GROUPED_MULTI_LIMIT_FALLBACKS.with(|counts| {
                    let (join, aggregate) = counts.get();
                    counts.set((
                        join + usize::from(error.join_candidate_limit),
                        aggregate + usize::from(error.aggregate_spill_limit),
                    ));
                });
                return Ok(None);
            }
            Err(error)
                if fallback
                    && error.code == 1037
                    && matches!(
                        error.message.as_str(),
                        "grouped optimization budget exhausted"
                            | "grouped comparison domains differ"
                    ) =>
            {
                check_cancel(&self.session.cancel)?;
                return Ok(None);
            }
            Err(error) if deferred_numeric_error(&error) => {
                check_cancel(&self.session.cancel)?;
                return Ok(None);
            }
            other => other?,
        };
        if schema.fields.len() != domains.len() + 1
            || expected.fields.len() != 1
            || schema.fields[domains.len()].kind != expected.fields[0].kind
        {
            return Err(storage("grouped subquery schema changed during execution"));
        }
        Ok(Some(Grouped {
            outer: outer_exprs,
            inequality: None,
            key_width: domains.len(),
            value_width: 1,
            rows: GroupedRows::Comparison {
                values,
                domains,
                _reservation: reservation,
            },
            empty,
        }))
    }

    fn lookup_grouped(
        grouped: &Grouped,
        exists_only: bool,
        caller: EvalContext<'_>,
        source: Option<&Schema>,
        row: &[Cell],
    ) -> Result<Rc<Vec<Row>>> {
        let correlated = Counter::new(false);
        let outer = OuterScope {
            schema: source,
            columns: caller.scope_columns.unwrap_or(&[]),
            row: Some(row),
            parent: caller.outer,
            correlated: &correlated,
        };
        let context = EvalContext {
            outer: Some(&outer),
            ..caller
        };
        let values = grouped
            .outer
            .iter()
            .map(|expr| crate::expr::eval(expr, source, row, context))
            .collect::<Result<Vec<_>>>()?;
        if let GroupedRows::Comparison {
            values: rows,
            domains,
            ..
        } = &grouped.rows
        {
            let mut key = Vec::with_capacity(domains.len());
            for (domain, value) in domains.iter().zip(&values) {
                let Some(value) = domain.encode(value)? else {
                    return Ok(Rc::new(vec![grouped.empty.clone()]));
                };
                key.push(value);
            }
            return Ok(Rc::new(vec![
                rows.get(&key)
                    .cloned()
                    .unwrap_or_else(|| grouped.empty.clone()),
            ]));
        }
        let found = if values.contains(&Cell::Null) {
            None
        } else {
            match &grouped.rows {
                GroupedRows::Integer { keys, .. } => {
                    if values.iter().all(|value| matches!(value, Cell::Int(_))) {
                        let probe = values
                            .iter()
                            .map(|value| {
                                let Cell::Int(value) = value else {
                                    unreachable!()
                                };
                                *value
                            })
                            .collect::<Vec<_>>();
                        keys.find(grouped.key_width, &probe)
                    } else {
                        None
                    }
                }
                GroupedRows::IntegerExtrema(rows) => {
                    let key = match values.as_slice() {
                        [Cell::Int(key)] => i32::try_from(*key).ok(),
                        [Cell::UInt(key)] => i32::try_from(*key).ok(),
                        _ => None,
                    };
                    key.and_then(|key| rows.binary_search_by_key(&key, |row| row.key).ok())
                }
                GroupedRows::NarrowIntegerExtrema(rows) => {
                    let key = match values.as_slice() {
                        [Cell::Int(key)] => i32::try_from(*key).ok(),
                        [Cell::UInt(key)] => i32::try_from(*key).ok(),
                        _ => None,
                    };
                    key.and_then(|key| rows.binary_search_by_key(&key, |row| row.key).ok())
                }
                GroupedRows::Generic(rows) => {
                    let probe = values
                        .iter()
                        .map(crate::keys::equality_key)
                        .collect::<Result<Vec<_>>>()?;
                    rows.binary_search_by(|row| compare_group_probe(row, &probe))
                        .ok()
                }
                GroupedRows::Comparison { .. } => unreachable!(),
            }
        };
        if exists_only {
            let exists = if let Some(index) = found {
                if let Some(inequality) = &grouped.inequality {
                    let expected = crate::expr::eval(inequality, source, row, context)?;
                    if expected == Cell::Null {
                        false
                    } else {
                        let min = grouped_cell(grouped, index, grouped.key_width);
                        let max = grouped_cell(grouped, index, grouped.key_width + 1);
                        if min == Cell::Null || max == Cell::Null {
                            false
                        } else {
                            crate::expr::compare(&min, &expected)?.is_ne()
                                || crate::expr::compare(&max, &expected)?.is_ne()
                        }
                    }
                } else {
                    true
                }
            } else {
                false
            };
            return Ok(Rc::new(if exists { vec![Vec::new()] } else { Vec::new() }));
        }
        Ok(Rc::new(vec![match found {
            Some(index) => vec![grouped_cell(grouped, index, grouped.key_width)],
            None => grouped.empty.clone(),
        }]))
    }

    fn grouped(
        &self,
        query: &Query,
        exists_only: bool,
        caller: EvalContext<'_>,
        source: Option<&Schema>,
        row: &[Cell],
        expected: &Schema,
    ) -> Result<Option<Rc<Vec<Row>>>> {
        #[cfg(test)]
        if crate::exec_guard::batch_subquery_disabled() {
            return Ok(None);
        }
        let retry_joined = {
            let mut entries = self.entries.borrow_mut();
            let entry = entries
                .iter_mut()
                .find(|entry| &entry.query == query && entry.scope.matches(caller, source))
                .unwrap();
            if let Some(cache) = &mut entry.grouped {
                if cache.exists_only != exists_only {
                    return Ok(None);
                }
                if let Some(grouped) = &cache.plan {
                    return Self::lookup_grouped(grouped, exists_only, caller, source, row)
                        .map(Some);
                }
                cache.probes = cache.probes.saturating_add(1);
                if !exists_only
                    || cache.probes != 128
                    || !caller
                        .scope_columns
                        .unwrap_or(&[])
                        .iter()
                        .any(|column| column.join_correlation_filter.is_some())
                {
                    return Ok(None);
                }
                true
            } else {
                false
            }
        };
        let grouped = if retry_joined {
            // Keep optional build state isolated so a budget failure cannot
            // poison the statement's ordinary per-row fallback caches.
            let temporary = Execution::new(self.session, self.view, caller);
            temporary.bytes.set(self.bytes.get());
            temporary.hash_bytes.set(self.hash_bytes.get());
            if let Some(candidate) = self.joined_candidate.borrow().as_ref() {
                temporary.entries.borrow_mut().push(Entry {
                    query: candidate.entry.query.clone(),
                    scope: candidate.entry.scope.clone(),
                    schema: candidate.entry.schema.clone(),
                    correlated: false,
                    cross_scope_eligible: false,
                    rows: candidate.entry.rows.clone(),
                    shareable_rows: false,
                    exists: None,
                    exists_filter: None,
                    in_filter: None,
                    membership: None,
                    grouped: None,
                });
            }
            let context = EvalContext {
                subqueries: Some(&temporary),
                ..caller
            };
            let built =
                temporary.build_grouped(query, exists_only, context, source, expected, row, true);
            // The only nested query introduced by build_grouped is its
            // independent candidate filter. Keep rows, not the hash table, so
            // the normal hash budget remains local to the next attempt.
            let candidate = if built.as_ref().is_ok_and(Option::is_some)
                && self.joined_candidate.borrow().is_none()
            {
                temporary.entries.borrow().iter().find_map(|entry| {
                    let rows = entry.rows.as_ref()?;
                    (!entry.correlated && entry.membership.is_some()).then(|| Entry {
                        query: entry.query.clone(),
                        scope: entry.scope.clone(),
                        schema: entry.schema.clone(),
                        correlated: false,
                        cross_scope_eligible: false,
                        rows: Some(rows.clone()),
                        shareable_rows: false,
                        exists: None,
                        exists_filter: None,
                        in_filter: None,
                        membership: None,
                        grouped: None,
                    })
                })
            } else {
                None
            };
            drop(temporary);
            match built {
                Ok(Some(grouped)) => {
                    let bytes = match &grouped.rows {
                        GroupedRows::Integer { keys, values } => {
                            keys.bytes().saturating_add(values.bytes())
                        }
                        GroupedRows::IntegerExtrema(rows) => rows
                            .capacity()
                            .saturating_mul(std::mem::size_of::<IntegerExtrema>()),
                        GroupedRows::NarrowIntegerExtrema(rows) => rows
                            .capacity()
                            .saturating_mul(std::mem::size_of::<NarrowIntegerExtrema>()),
                        GroupedRows::Generic(rows) => {
                            serde_json::to_vec(rows).map_err(storage)?.len()
                        }
                        GroupedRows::Comparison { .. } => unreachable!(),
                    };
                    self.charge_bytes(bytes)?;
                    if let Some(entry) = candidate {
                        let candidate_bytes =
                            serde_json::to_vec(entry.rows.as_ref().unwrap().as_ref())
                                .map_err(storage)?
                                .len();
                        if self.charge_bytes(candidate_bytes).is_ok() {
                            *self.joined_candidate.borrow_mut() = Some(JoinedCandidate {
                                entry,
                                bytes: candidate_bytes,
                            });
                        }
                    }
                    Some(Rc::new(grouped))
                }
                Ok(None) => None,
                Err(error) if error.code == 1037 => None,
                Err(error) => return Err(error),
            }
        } else {
            self.build_grouped(query, exists_only, caller, source, expected, row, false)?
                .map(Rc::new)
        };
        self.entries
            .borrow_mut()
            .iter_mut()
            .find(|entry| &entry.query == query && entry.scope.matches(caller, source))
            .unwrap()
            .grouped = Some(GroupedCache {
            exists_only,
            plan: grouped.clone(),
            probes: usize::from(retry_joined) * 128,
        });
        grouped
            .as_ref()
            .map(|grouped| Self::lookup_grouped(grouped, exists_only, caller, source, row))
            .transpose()
    }

    // A deliberately narrow proof: one persistent table, a local integer key,
    // and SUM over a local exact numeric column compared with an integer literal.
    // Every other expression, relation modifier and contextual filter falls back.
    fn shareable_aggregate(&self, query: &Query, caller: EvalContext<'_>) -> bool {
        let Some((database, security, tenant)) = &self.select_scope else {
            return false;
        };
        if database != caller.database
            || *security != caller.view_security_invoker
            || *tenant != caller.tenant
            || caller.candidate_primary_in.is_some()
            || query.with.is_some()
            || query.order_by.is_some()
            || query.limit.is_some()
            || !query.limit_by.is_empty()
            || query.offset.is_some()
            || query.fetch.is_some()
            || !query.locks.is_empty()
            || query.for_clause.is_some()
            || query.settings.is_some()
            || query.format_clause.is_some()
        {
            return false;
        }
        let SetExpr::Select(select) = query.body.as_ref() else {
            return false;
        };
        if select.distinct.is_some()
            || select.top.is_some()
            || select.into.is_some()
            || !select.lateral_views.is_empty()
            || select.prewhere.is_some()
            || select.selection.is_some()
            || !select.cluster_by.is_empty()
            || !select.distribute_by.is_empty()
            || !select.sort_by.is_empty()
            || !select.named_window.is_empty()
            || select.qualify.is_some()
            || select.value_table_mode.is_some()
            || select.connect_by.is_some()
            || select.from.len() != 1
            || !select.from[0].joins.is_empty()
        {
            return false;
        }
        let TableFactor::Table {
            name,
            alias: None,
            args: None,
            with_hints,
            version: None,
            with_ordinality: false,
            partitions,
            json_path: None,
        } = &select.from[0].relation
        else {
            return false;
        };
        if !with_hints.is_empty() || !partitions.is_empty() {
            return false;
        }
        let [SelectItem::UnnamedExpr(Expr::Identifier(key))] = select.projection.as_slice() else {
            return false;
        };
        if key.quote_style.is_none() && key.value.starts_with('@') {
            return false;
        }
        let GroupByExpr::Expressions(groups, modifiers) = &select.group_by else {
            return false;
        };
        if !modifiers.is_empty() || groups.as_slice() != [Expr::Identifier(key.clone())] {
            return false;
        }
        let Some(Expr::BinaryOp {
            left,
            op: BinaryOperator::Gt,
            right,
        }) = &select.having
        else {
            return false;
        };
        let Expr::Value(Value::Number(number, false)) = right.as_ref() else {
            return false;
        };
        if number.is_empty() || !number.bytes().all(|c| c.is_ascii_digit()) {
            return false;
        }
        let Expr::Function(function) = left.as_ref() else {
            return false;
        };
        if function.name.0.len() != 1
            || !function.name.0[0].value.eq_ignore_ascii_case("sum")
            || function.uses_odbc_syntax
            || !matches!(function.parameters, FunctionArguments::None)
            || function.filter.is_some()
            || function.null_treatment.is_some()
            || function.over.is_some()
            || !function.within_group.is_empty()
        {
            return false;
        }
        let FunctionArguments::List(args) = &function.args else {
            return false;
        };
        if args.duplicate_treatment.is_some() || !args.clauses.is_empty() {
            return false;
        }
        let [FunctionArg::Unnamed(FunctionArgExpr::Expr(Expr::Identifier(value)))] =
            args.args.as_slice()
        else {
            return false;
        };
        if value.quote_style.is_none() && value.value.starts_with('@') {
            return false;
        }
        let Some((schema, key_index, value_index)) = (|| {
            let table = crate::schema::table_name(name, caller.database).ok()?;
            let (database, _) = table.split_once('.')?;
            if crate::system_relations::is_virtual_database(database) {
                return None;
            }
            if self.view.temporary(&table).ok()?.is_some()
                || self.view.virtual_system_table(&table).ok()?.is_some()
            {
                return None;
            }
            let schema = self.view.schema(&table).ok()?;
            if schema.view || schema.id.is_none() || schema.database_id.is_none() {
                return None;
            }
            let key_index = crate::schema::field_index(&schema, &key.value).ok()?;
            let value_index = crate::schema::field_index(&schema, &value.value).ok()?;
            Some((schema, key_index, value_index))
        })() else {
            return false;
        };
        schema.fields[key_index].kind.is_integer()
            && (schema.fields[value_index].kind.is_integer()
                || matches!(
                    schema.fields[value_index].kind,
                    crate::types::Kind::Decimal(..)
                ))
    }

    fn materialized(
        &self,
        query: &Query,
        exists_only: bool,
        caller: EvalContext<'_>,
        source: Option<&Schema>,
        row: &[crate::types::Cell],
    ) -> Result<(Rc<Vec<Row>>, bool)> {
        let (expected, mut correlated) = self.prepare_shared(query, caller, source)?;
        if !correlated
            && let Some(rows) = self
                .entries
                .borrow()
                .iter()
                .find(|entry| &entry.query == query && entry.scope.matches(caller, source))
                .and_then(|entry| entry.rows.clone())
        {
            return Ok((rows, false));
        }
        if !correlated && !exists_only {
            let current_cross_scope = self
                .entries
                .borrow()
                .iter()
                .find(|entry| &entry.query == query && entry.scope.matches(caller, source))
                .is_some_and(|entry| entry.cross_scope_eligible);
            if current_cross_scope {
                let shared_cross = self.entries.borrow().iter().find_map(|entry| {
                    (entry.cross_scope_eligible
                        && !entry.correlated
                        && entry.query == *query
                        && entry.scope.database == caller.database
                        && entry.schema.fields.len() == expected.fields.len()
                        && entry
                            .schema
                            .fields
                            .iter()
                            .zip(&expected.fields)
                            .all(|(a, b)| {
                                a.name == b.name
                                    && a.kind == b.kind
                                    && a.nullable == b.nullable
                                    && a.float_display == b.float_display
                            }))
                    .then(|| (entry.rows.clone(), entry.membership.clone()))
                    .and_then(|(rows, membership)| rows.map(|rows| (rows, membership)))
                });
                if let Some((rows, membership)) = shared_cross {
                    let _depth = self.enter()?;
                    let mut entries = self.entries.borrow_mut();
                    let entry = entries
                        .iter_mut()
                        .find(|entry| &entry.query == query && entry.scope.matches(caller, source))
                        .unwrap();
                    entry.rows = Some(rows.clone());
                    if entry.membership.is_none() {
                        entry.membership = membership;
                    }
                    return Ok((rows, false));
                }
            }
            let shared = self.entries.borrow().iter().find_map(|entry| {
                (entry.shareable_rows
                    && entry.query == *query
                    && entry.scope.database == caller.database
                    && entry.schema.fields.len() == expected.fields.len()
                    && entry
                        .schema
                        .fields
                        .iter()
                        .zip(&expected.fields)
                        .all(|(a, b)| a.kind == b.kind))
                .then(|| entry.rows.clone())
                .flatten()
            });
            if let Some(rows) = shared
                && self.shareable_aggregate(query, caller)
            {
                #[cfg(test)]
                if CANCEL_SHARED_AGGREGATE_HIT.with(Counter::get) {
                    self.session
                        .cancel
                        .store(true, std::sync::atomic::Ordering::Release);
                }
                #[cfg(test)]
                if FILL_SHARED_AGGREGATE_BUDGET.with(Counter::get) {
                    self.bytes.set(MAX_RESULT);
                }
                let _depth = self.enter()?;
                let mut entries = self.entries.borrow_mut();
                let entry = entries
                    .iter_mut()
                    .find(|entry| &entry.query == query && entry.scope.matches(caller, source))
                    .unwrap();
                entry.rows = Some(rows.clone());
                entry.shareable_rows = true;
                #[cfg(test)]
                SHARED_AGGREGATE_HITS.with(|hits| hits.set(hits.get() + 1));
                return Ok((rows, false));
            }
        }
        if correlated
            && !self.view_definition
            && let Some(rows) = self.grouped(query, exists_only, caller, source, row, &expected)?
        {
            return Ok((rows, true));
        }
        let (reply, actual, execution_correlated) =
            self.execute(query, false, exists_only, caller, source, Some(row))?;
        correlated |= execution_correlated;
        if expected.fields.len() != actual.fields.len()
            || expected
                .fields
                .iter()
                .zip(&actual.fields)
                .any(|(a, b)| a.kind != b.kind)
        {
            return Err(Error::unsupported(
                "subquery schema changed during execution",
            ));
        }
        self.charge_rows(&reply.rows)?;
        let rows = Rc::new(reply.rows);
        let shareable = !correlated && !exists_only && self.shareable_aggregate(query, caller);
        let mut entries = self.entries.borrow_mut();
        let entry = entries
            .iter_mut()
            .find(|entry| &entry.query == query && entry.scope.matches(caller, source))
            .unwrap();
        if correlated {
            entry.correlated = true;
            entry.cross_scope_eligible = false;
            entry.scope.alternatives.borrow_mut().clear();
            entry.rows = None;
            entry.shareable_rows = false;
            entry.exists = None;
            entry.membership = None;
        } else if !exists_only {
            entry.rows = Some(rows.clone());
            entry.shareable_rows = shareable;
        }
        Ok((rows, correlated))
    }

    fn compare_row(&self) -> Result<()> {
        check_cancel(&self.session.cancel)?;
        let count = self.comparisons.get().saturating_add(1);
        if count > 1_000_000 {
            return Err(Error::resource(
                "subqueries exceed 1000000 comparison budget",
            ));
        }
        self.comparisons.set(count);
        Ok(())
    }

    // MatrixOne f964de9bf3494da9afed7e001f0b44ba23b6f8eb,
    // flatten_subquery.go flattenSubquery/insertMarkJoin (Apache-2.0): correlated predicates
    // admit only TRUE rows; IN's equality produces a nullable mark, and NOT IN
    // negates that mark. Preserve the original row for every residual check.
    fn correlated_in_plan(
        &self,
        query: &Query,
        context: EvalContext<'_>,
        source: Option<&Schema>,
        row: &[Cell],
    ) -> Result<Option<Rc<ExistsFilter>>> {
        let (_, correlated) = self.prepare_shared(query, context, source)?;
        // A write view can be used by UPDATE/DELETE while its input changes.
        // Until statement snapshot ownership is explicit, keep the old path.
        if !correlated || self.view_definition || !self.view.is_committed_read() {
            return Ok(None);
        }
        let cached = self
            .entries
            .borrow()
            .iter()
            .find(|entry| &entry.query == query && entry.scope.matches(context, source))
            .and_then(|entry| entry.in_filter.clone());
        if let Some(cached) = cached {
            return Ok(cached);
        }
        let plan = self
            .build_exists_filter(query, context, source, row, true, false)?
            .map(Rc::new);
        self.entries
            .borrow_mut()
            .iter_mut()
            .find(|entry| &entry.query == query && entry.scope.matches(context, source))
            .unwrap()
            .in_filter = Some(plan.clone());
        Ok(plan)
    }

    fn probe_correlated_in(
        &self,
        plan: &ExistsFilter,
        context: EvalContext<'_>,
        schema: Option<&Schema>,
        row: &[Cell],
        values: &[Cell],
        negated: bool,
    ) -> Result<Cell> {
        check_cancel(&self.session.cancel)?;
        let outer_values = plan
            .outer
            .iter()
            .map(|expr| crate::expr::eval(expr, schema, row, context))
            .collect::<Result<Vec<_>>>()?;
        let indexes: Vec<_> = (0..outer_values.len()).collect();
        let Some(key) = crate::join::hash_key(&outer_values, &indexes)? else {
            return Ok(Cell::Int(i64::from(negated)));
        };
        let ExistsFilterRows::Groups(groups) = &plan.rows else {
            return Err(bad("invalid correlated IN group"));
        };
        let ExistsFilterGroups {
            rows,
            schema: inner,
            columns,
            predicate,
        } = groups.as_ref();
        let output = plan
            .output
            .as_ref()
            .ok_or_else(|| bad("invalid correlated IN output"))?;
        let correlated = Counter::new(false);
        let outer = OuterScope {
            schema,
            columns: context.scope_columns.unwrap_or(&[]),
            row: Some(row),
            parent: context.outer,
            correlated: &correlated,
        };
        let local = EvalContext {
            outer: Some(&outer),
            scope_columns: Some(columns),
            ..context
        };
        let mut unknown = false;
        if let Some(candidates) = rows.get(&key) {
            for candidate in candidates {
                check_cancel(&self.session.cancel)?;
                if crate::expr::truth(crate::expr::eval(predicate, Some(inner), candidate, local)?)?
                    != Some(true)
                {
                    continue;
                }
                let result = crate::expr::eval(output, Some(inner), candidate, local)?;
                self.compare_row()?;
                match Self::compare_in_row(values, &[result])? {
                    Some(true) => return Ok(Cell::Int(i64::from(!negated))),
                    Some(false) => {}
                    None => unknown = true,
                }
            }
        }
        Ok(if unknown {
            Cell::Null
        } else {
            Cell::Int(i64::from(negated))
        })
    }

    fn compare_in_row(values: &[Cell], row: &[Cell]) -> Result<Option<bool>> {
        if values.len() != row.len() {
            return Err(bad("IN row values have different lengths"));
        }
        let mut unknown = false;
        for (value, other) in values.iter().zip(row) {
            if *value == Cell::Null || *other == Cell::Null {
                unknown = true;
            } else if !crate::expr::compare(value, other)?.is_eq() {
                return Ok(Some(false));
            }
        }
        Ok(if unknown { None } else { Some(true) })
    }

    fn scan_in(&self, rows: &[Row], values: &[Cell], negated: bool) -> Result<Cell> {
        let mut unknown = false;
        for row in rows {
            self.compare_row()?;
            if values.len() == 1 && row.len() != 1 {
                return Err(crate::bind::scalar_in_column_count());
            }
            match Self::compare_in_row(values, row)? {
                Some(true) => return Ok(Cell::Int(i64::from(!negated))),
                Some(false) => {}
                None => unknown = true,
            }
        }
        if unknown {
            Ok(Cell::Null)
        } else {
            Ok(Cell::Int(i64::from(negated)))
        }
    }

    fn membership(
        &self,
        query: &Query,
        caller: EvalContext<'_>,
        source: Option<&Schema>,
        row: &[crate::types::Cell],
    ) -> Result<(Rc<Vec<Row>>, Membership, bool)> {
        let (rows, correlated) = self.materialized(query, false, caller, source, row)?;
        let record_stage = |_rows: &Rc<Vec<Row>>, _membership: &Membership| {
            #[cfg(test)]
            if CROSS_SCOPE_TRACE_ENABLED.with(Counter::get) {
                let membership_ptr = match _membership {
                    Membership::Indexed(index) => Rc::as_ptr(index) as usize,
                    Membership::Scan => 0,
                };
                CROSS_SCOPE_STAGE_TRACE.with(|trace| {
                    trace.borrow_mut().push((
                        "membership",
                        source.map_or(0, |s| s.fields.len()),
                        Rc::as_ptr(_rows) as usize,
                        membership_ptr,
                        query.to_string(),
                    ));
                });
            }
        };
        if !correlated
            && let Some(membership) = self
                .entries
                .borrow()
                .iter()
                .find(|entry| &entry.query == query && entry.scope.matches(caller, source))
                .and_then(|entry| entry.membership.clone())
        {
            record_stage(&rows, &membership);
            return Ok((rows, membership, correlated));
        }
        if !correlated {
            let shared_membership = {
                let entries = self.entries.borrow();
                entries
                    .iter()
                    .find(|entry| &entry.query == query && entry.scope.matches(caller, source))
                    .filter(|entry| entry.cross_scope_eligible)
                    .and_then(|current| {
                        entries.iter().find_map(|other| {
                            (other.cross_scope_eligible
                                && !other.correlated
                                && other.query == *query
                                && other.scope.database == current.scope.database
                                && other.schema.fields.len() == current.schema.fields.len()
                                && other.schema.fields.iter().zip(&current.schema.fields).all(
                                    |(a, b)| {
                                        a.name == b.name
                                            && a.kind == b.kind
                                            && a.nullable == b.nullable
                                            && a.float_display == b.float_display
                                    },
                                ))
                            .then(|| other.membership.clone())
                            .flatten()
                        })
                    })
            };
            if let Some(membership) = shared_membership {
                let mut entries = self.entries.borrow_mut();
                let entry = entries
                    .iter_mut()
                    .find(|entry| &entry.query == query && entry.scope.matches(caller, source))
                    .unwrap();
                entry.membership = Some(membership.clone());
                record_stage(&rows, &membership);
                return Ok((rows, membership, correlated));
            }
        }
        let membership = self.build_membership(&rows)?;
        #[cfg(test)]
        if CROSS_SCOPE_TRACE_ENABLED.with(Counter::get) {
            CROSS_SCOPE_MEMBERSHIP_TRACE.with(|trace| trace.borrow_mut().push(query.to_string()));
        }
        if !correlated {
            let mut entries = self.entries.borrow_mut();
            let entry = entries
                .iter_mut()
                .find(|entry| &entry.query == query && entry.scope.matches(caller, source))
                .unwrap();
            entry.membership = Some(membership.clone());
        }
        record_stage(&rows, &membership);
        Ok((rows, membership, correlated))
    }

    fn probe_membership(
        &self,
        rows: &[Row],
        membership: &Membership,
        values: &[Cell],
        negated: bool,
    ) -> Result<Cell> {
        if rows.is_empty() {
            return Ok(Cell::Int(i64::from(negated)));
        }
        if let Membership::Indexed(index) = membership {
            check_cancel(&self.session.cancel)?;
            match index.as_ref() {
                InIndex::Integer { buckets, has_null } => {
                    let [value] = values else {
                        return Err(bad("IN row values have different lengths"));
                    };
                    if *value == Cell::Null {
                        return Ok(Cell::Null);
                    }
                    let key = match value {
                        Cell::Int(value) => Some(*value),
                        Cell::UInt(value) if *value > i64::MAX as u64 => {
                            return if *has_null {
                                Ok(Cell::Null)
                            } else {
                                Ok(Cell::Int(i64::from(negated)))
                            };
                        }
                        Cell::UInt(value) => Some(*value as i64),
                        _ => None,
                    };
                    if let Some(key) = key {
                        if let Some(&position) = buckets.get(&key) {
                            self.compare_row()?;
                            if crate::expr::compare(value, &rows[position][0])?.is_eq() {
                                return Ok(Cell::Int(i64::from(!negated)));
                            }
                        }
                        return if *has_null {
                            Ok(Cell::Null)
                        } else {
                            Ok(Cell::Int(i64::from(negated)))
                        };
                    }
                }
                InIndex::Scalar(index) => {
                    let [value] = values else {
                        return Err(bad("IN row values have different lengths"));
                    };
                    if *value == Cell::Null {
                        return Ok(Cell::Null);
                    }
                    let Some(kind) = index.kind else {
                        return Ok(Cell::Null);
                    };
                    if let Some(key) = kind.key(value) {
                        if let Some(bucket) = index.buckets.get(&key) {
                            for &position in bucket {
                                self.compare_row()?;
                                if crate::expr::compare(value, &rows[position][0])?.is_eq() {
                                    return Ok(Cell::Int(i64::from(!negated)));
                                }
                            }
                        }
                        return if index.has_null {
                            Ok(Cell::Null)
                        } else {
                            Ok(Cell::Int(i64::from(negated)))
                        };
                    }
                }
                InIndex::Row(index) => {
                    if values.len() != index.kinds.len() {
                        return Err(bad("IN row values have different lengths"));
                    }
                    if values.contains(&Cell::Null) {
                        return self.scan_in(rows, values, negated);
                    }
                    let key = values
                        .iter()
                        .zip(&index.kinds)
                        .map(|(value, kind)| kind.and_then(|kind| kind.key(value)))
                        .collect::<Option<Vec<_>>>();
                    if let Some(key) = key {
                        let mut unknown = false;
                        if let Some(bucket) = index.buckets.get(&key) {
                            for &position in bucket {
                                self.compare_row()?;
                                match Self::compare_in_row(values, &rows[position])? {
                                    Some(true) => {
                                        return Ok(Cell::Int(i64::from(!negated)));
                                    }
                                    Some(false) => {}
                                    None => unknown = true,
                                }
                            }
                        }
                        for &position in &index.null_rows {
                            self.compare_row()?;
                            match Self::compare_in_row(values, &rows[position])? {
                                Some(true) => return Ok(Cell::Int(i64::from(!negated))),
                                Some(false) => {}
                                None => unknown = true,
                            }
                        }
                        return if unknown {
                            Ok(Cell::Null)
                        } else {
                            Ok(Cell::Int(i64::from(negated)))
                        };
                    }
                }
            }
        }
        self.scan_in(rows, values, negated)
    }

    fn build_membership(&self, rows: &[Row]) -> Result<Membership> {
        if rows.first().is_none_or(|row| row.len() == 1) {
            self.build_scalar_membership(rows)
        } else {
            self.build_row_membership(rows)
        }
    }

    fn build_scalar_membership(&self, rows: &[Row]) -> Result<Membership> {
        let mut kind = None;
        let mut has_null = false;
        for row in rows {
            check_cancel(&self.session.cancel)?;
            let [other] = row.as_slice() else {
                return Err(crate::bind::scalar_in_column_count());
            };
            if *other == Cell::Null {
                has_null = true;
                continue;
            }
            let Some(current) = KeyKind::of(other) else {
                return Ok(Membership::Scan);
            };
            if kind.is_some_and(|kind| kind != current) {
                return Ok(Membership::Scan);
            }
            kind = Some(current);
        }
        if kind == Some(KeyKind::Integer)
            && rows.iter().all(|row| match &row[0] {
                Cell::Null | Cell::Int(_) => true,
                Cell::UInt(value) => i64::try_from(*value).is_ok(),
                _ => false,
            })
        {
            // A scalar membership probe only needs one representative for
            // each exact integer. Charge a conservative per-input upper bound,
            // including duplicates, before allocating the table.
            let bytes = self.hash_bytes.get().saturating_add(
                rows.len()
                    .saturating_mul(2 * std::mem::size_of::<(i64, usize)>()),
            );
            if bytes <= MAX_RESULT {
                let mut buckets = HashMap::new();
                for (position, row) in rows.iter().enumerate() {
                    check_cancel(&self.session.cancel)?;
                    let key = match row[0] {
                        Cell::Int(value) => value,
                        Cell::UInt(value) => value as i64,
                        Cell::Null => continue,
                        _ => unreachable!(),
                    };
                    buckets.entry(key).or_insert(position);
                }
                self.hash_bytes.set(bytes);
                return Ok(Membership::Indexed(Rc::new(InIndex::Integer {
                    buckets,
                    has_null,
                })));
            }
        }
        let mut buckets = HashMap::new();
        for (position, row) in rows.iter().enumerate() {
            check_cancel(&self.session.cancel)?;
            let other = &row[0];
            if *other == Cell::Null {
                continue;
            }
            let key = kind
                .and_then(|kind| kind.key(other))
                .ok_or_else(|| bad("invalid IN subquery hash key"))?;
            // Charge every transient key and bucket index, including duplicates.
            let bytes = self
                .hash_bytes
                .get()
                .saturating_add(std::mem::size_of::<Key>())
                .saturating_add(std::mem::size_of::<Vec<usize>>())
                .saturating_add(std::mem::size_of::<usize>())
                .saturating_add(crate::aggregate::payload(other));
            if bytes > MAX_RESULT {
                return Err(Error::resource("subquery hash build exceeds 4 MiB"));
            }
            self.hash_bytes.set(bytes);
            buckets.entry(key).or_insert_with(Vec::new).push(position);
        }
        Ok(Membership::Indexed(Rc::new(InIndex::Scalar(
            ScalarInIndex {
                kind,
                buckets,
                has_null,
            },
        ))))
    }

    fn build_row_membership(&self, rows: &[Row]) -> Result<Membership> {
        let width = rows.first().map_or(0, Vec::len);
        let mut kinds = vec![None; width];
        for row in rows {
            check_cancel(&self.session.cancel)?;
            if row.len() != width {
                return Err(bad("IN row values have different lengths"));
            }
            for (other, kind) in row.iter().zip(&mut kinds) {
                if *other == Cell::Null {
                    continue;
                }
                let Some(current) = KeyKind::of(other) else {
                    return Ok(Membership::Scan);
                };
                if kind.is_some_and(|kind| kind != current) {
                    return Ok(Membership::Scan);
                }
                *kind = Some(current);
            }
        }
        let mut buckets = HashMap::new();
        let mut null_rows = Vec::new();
        for (position, row) in rows.iter().enumerate() {
            check_cancel(&self.session.cancel)?;
            if row.contains(&Cell::Null) {
                let bytes = self
                    .hash_bytes
                    .get()
                    .saturating_add(std::mem::size_of::<usize>());
                if bytes > MAX_RESULT {
                    return Err(Error::resource("subquery hash build exceeds 4 MiB"));
                }
                self.hash_bytes.set(bytes);
                null_rows.push(position);
                continue;
            }
            let key = row
                .iter()
                .zip(&kinds)
                .map(|(other, kind)| {
                    kind.and_then(|kind| kind.key(other))
                        .ok_or_else(|| bad("invalid IN subquery hash key"))
                })
                .collect::<Result<Vec<_>>>()?;
            // Composite keys and residual NULL-row positions share the scalar budget.
            let bytes = self
                .hash_bytes
                .get()
                .saturating_add(std::mem::size_of::<Vec<Key>>())
                .saturating_add(std::mem::size_of::<Key>().saturating_mul(width))
                .saturating_add(std::mem::size_of::<Vec<usize>>())
                .saturating_add(std::mem::size_of::<usize>())
                .saturating_add(
                    row.iter()
                        .map(crate::aggregate::payload)
                        .fold(0usize, usize::saturating_add),
                );
            if bytes > MAX_RESULT {
                return Err(Error::resource("subquery hash build exceeds 4 MiB"));
            }
            self.hash_bytes.set(bytes);
            buckets.entry(key).or_insert_with(Vec::new).push(position);
        }
        Ok(Membership::Indexed(Rc::new(InIndex::Row(RowInIndex {
            kinds,
            buckets,
            null_rows,
        }))))
    }
}

impl crate::storage::StatementScanCache for Execution<'_, '_> {
    fn get(
        &self,
        table: &str,
        key: &crate::storage::ScanCacheKey,
    ) -> Option<Rc<crate::storage::CachedRows>> {
        self.scan_rows
            .borrow()
            .get(&(table.to_owned(), key.clone()))
            .cloned()
    }

    fn remaining(&self) -> usize {
        MAX_RESULT.saturating_sub(self.bytes.get())
    }

    fn insert(
        &self,
        table: &str,
        key: crate::storage::ScanCacheKey,
        rows: crate::storage::CachedRows,
    ) -> Rc<crate::storage::CachedRows> {
        let bytes = scan_cache_bytes(table, &key, &rows);
        let cache_key = (table.to_owned(), key);
        if let Some(rows) = self.scan_rows.borrow().get(&cache_key).cloned() {
            return rows;
        }
        let rows = Rc::new(rows);
        // Candidate reuse is optional. It shares the existing subquery account
        // and falls back to another storage scan when no bounded space remains.
        if bytes > MAX_RESULT.saturating_sub(self.bytes.get()) {
            return rows;
        }
        self.bytes.set(self.bytes.get().saturating_add(bytes));
        self.scan_rows.borrow_mut().insert(cache_key, rows.clone());
        rows
    }
}

impl RelationStatistics for Execution<'_, '_> {
    fn relation_stats(&self, database: &str, table: &str) -> Result<crate::storage::ScanStats> {
        let name = format!("{database}.{table}");
        // A read transaction pins this statement's snapshot. Write views must
        // rescan so joins continue to observe their own writes.
        if self.view.is_committed_read()
            && let Some(stats) = self.relation_stats.borrow().get(&name)
        {
            return Ok(*stats);
        }
        self.view.schema(&name)?;
        let stats =
            self.view
                .scan_stats(&name, &self.session.cancel, crate::storage::STATS_SCAN_ROWS)?;
        if self.view.is_committed_read() {
            self.relation_stats.borrow_mut().insert(name, stats);
        }
        Ok(stats)
    }
}

impl Subqueries for Execution<'_, '_> {
    fn is_view_definition(&self) -> bool {
        self.view_definition
    }

    fn select_view_derived(
        &self,
        query: &Query,
        context: EvalContext<'_>,
        prepare: bool,
        charge_result: bool,
        sink: Option<&mut crate::types::RowSink<'_>>,
    ) -> Result<(Reply, Schema)> {
        if !self.view_definition {
            return Err(Error::unsupported("view execution context required"));
        }
        let durable = self.view.without_temporary();
        derived_query::execute(
            self.session,
            query,
            &durable,
            context,
            prepare,
            charge_result,
            sink,
            0,
        )
    }

    fn select_view_leaf(
        &self,
        query: &Query,
        context: EvalContext<'_>,
        prepare: bool,
        charge_result: bool,
        sink: Option<&mut crate::types::RowSink<'_>>,
    ) -> Result<(Reply, Schema)> {
        let security = self
            .view_security
            .ok_or_else(|| Error::unsupported("view execution context required"))?;
        let durable = self.view.without_temporary();
        view_query::execute_view_leaf(
            self.session,
            query,
            &durable,
            context,
            prepare,
            charge_result,
            sink,
            security,
        )
    }

    fn scan_cache(&self) -> &dyn crate::storage::StatementScanCache {
        self
    }

    fn schema(
        &self,
        query: &Query,
        context: EvalContext<'_>,
        source: Option<&Schema>,
    ) -> Result<Schema> {
        self.prepare_shared(query, context, source)
            .map(|(schema, _)| (*schema).clone())
    }

    fn is_correlated(
        &self,
        query: &Query,
        context: EvalContext<'_>,
        source: Option<&Schema>,
    ) -> Result<bool> {
        self.prepare_shared(query, context, source)
            .map(|(_, correlated)| correlated)
    }

    fn rows(
        &self,
        query: &Query,
        context: EvalContext<'_>,
        source: Option<&Schema>,
        row: &[Cell],
    ) -> Result<Rc<Vec<Row>>> {
        let rows = self
            .materialized(query, false, context, source, row)
            .map(|(rows, _)| rows)?;
        #[cfg(test)]
        if CROSS_SCOPE_TRACE_ENABLED.with(Counter::get) {
            CROSS_SCOPE_STAGE_TRACE.with(|trace| {
                trace.borrow_mut().push((
                    "rows",
                    source.map_or(0, |s| s.fields.len()),
                    Rc::as_ptr(&rows) as usize,
                    0,
                    query.to_string(),
                ));
            });
        }
        Ok(rows)
    }

    fn for_each_integer_in_key(
        &self,
        query: &Query,
        context: EvalContext<'_>,
        schema: Option<&Schema>,
        emit: &mut dyn FnMut(i64) -> Result<bool>,
    ) -> Result<bool> {
        if self.prepare_shared(query, context, schema)?.1 {
            return Ok(false);
        }
        let (rows, membership, _) = self.membership(query, context, schema, &[])?;
        if rows.is_empty() {
            return Ok(true);
        }
        let Membership::Indexed(index) = membership else {
            return Ok(false);
        };
        match index.as_ref() {
            InIndex::Integer { buckets, .. } => {
                for &key in buckets.keys() {
                    check_cancel(&self.session.cancel)?;
                    if !emit(key)? {
                        break;
                    }
                }
                Ok(true)
            }
            InIndex::Scalar(index) if index.kind.is_none() => Ok(true),
            _ => Ok(false),
        }
    }

    fn any_subquery(
        &self,
        query: &Query,
        context: EvalContext<'_>,
        source: Option<&Schema>,
        row: &[Cell],
        value: &Cell,
        op: &BinaryOperator,
    ) -> Result<Cell> {
        if matches!(op, BinaryOperator::Eq) {
            return self.in_subquery(
                query,
                context,
                source,
                row,
                std::slice::from_ref(value),
                false,
            );
        }
        let (rows, _) = self.materialized(query, false, context, source, row)?;
        let mut unknown = false;
        for right in rows.iter() {
            self.compare_row()?;
            let [other] = right.as_slice() else {
                return Err(bad("ANY subquery must return one column"));
            };
            if *value == Cell::Null || *other == Cell::Null {
                unknown = true;
                continue;
            }
            let ordering = crate::expr::compare(value, other)?;
            let matched = match op {
                BinaryOperator::NotEq => ordering.is_ne(),
                BinaryOperator::Gt => ordering.is_gt(),
                BinaryOperator::Lt => ordering.is_lt(),
                BinaryOperator::GtEq => ordering.is_ge(),
                BinaryOperator::LtEq => ordering.is_le(),
                BinaryOperator::Eq => unreachable!("ANY equality uses the IN membership path"),
                _ => {
                    return Err(Error::unsupported(
                        "ANY comparison operator is not implemented",
                    ));
                }
            };
            if matched {
                return Ok(Cell::Int(1));
            }
        }
        if unknown {
            Ok(Cell::Null)
        } else {
            Ok(Cell::Int(0))
        }
    }

    fn in_subquery(
        &self,
        query: &Query,
        context: EvalContext<'_>,
        source: Option<&Schema>,
        row: &[Cell],
        values: &[Cell],
        negated: bool,
    ) -> Result<Cell> {
        if let Some(plan) = self.correlated_in_plan(query, context, source, row)? {
            return self.probe_correlated_in(&plan, context, source, row, values, negated);
        }
        let (rows, membership, _) = self.membership(query, context, source, row)?;
        self.probe_membership(&rows, &membership, values, negated)
    }

    fn prepare_in_subquery(
        &self,
        query: &Query,
        context: EvalContext<'_>,
        source: Option<&Schema>,
        row: &[Cell],
    ) -> Result<Option<Rc<dyn Any>>> {
        if let Some(plan) = self.correlated_in_plan(query, context, source, row)? {
            return Ok(Some(plan as Rc<dyn Any>));
        }
        let (rows, membership, correlated) = self.membership(query, context, source, row)?;
        Ok((!correlated).then(|| Rc::new(PreparedIn { rows, membership }) as Rc<dyn Any>))
    }

    fn prepare_batch_in_subquery(
        &self,
        query: &Query,
        context: EvalContext<'_>,
        source: Option<&Schema>,
        row: &[Cell],
    ) -> Result<Option<Rc<dyn Any>>> {
        let (_, correlated) = self.prepare_shared(query, context, source)?;
        if correlated {
            return Ok(self
                .correlated_in_plan(query, context, source, row)?
                .map(|plan| plan as Rc<dyn Any>));
        }
        let (rows, membership, correlated) = self.membership(query, context, source, row)?;
        Ok((!correlated).then(|| Rc::new(PreparedIn { rows, membership }) as Rc<dyn Any>))
    }

    fn probe_in_subquery(
        &self,
        prepared: &dyn Any,
        context: EvalContext<'_>,
        source: Option<&Schema>,
        row: &[Cell],
        values: &[Cell],
        negated: bool,
    ) -> Result<Cell> {
        if let Some(plan) = prepared.downcast_ref::<ExistsFilter>() {
            return self.probe_correlated_in(plan, context, source, row, values, negated);
        }
        let prepared = prepared
            .downcast_ref::<PreparedIn>()
            .ok_or_else(|| bad("invalid prepared IN subquery"))?;
        self.probe_membership(&prepared.rows, &prepared.membership, values, negated)
    }

    fn probe_in_batch(
        &self,
        prepared: &dyn Any,
        context: EvalContext<'_>,
        schema: Option<&Schema>,
        batch: &crate::batch::DataBatch,
        expr: &Expr,
        negated: bool,
    ) -> Result<Option<Vec<Option<bool>>>> {
        #[cfg(test)]
        if crate::exec_guard::batch_subquery_disabled() {
            return Ok(None);
        }
        let Some(schema) = schema else {
            return Ok(None);
        };
        let Some(column) = batch_column(expr, schema, context)? else {
            return Ok(None);
        };
        if !schema
            .fields
            .get(column)
            .is_some_and(|f| f.kind.is_integer())
        {
            return Ok(None);
        }
        let mut marks = Vec::with_capacity(batch.rows());
        if let Some(plan) = prepared.downcast_ref::<PreparedIn>() {
            // The integer index and null-only/empty sets have exactly the
            // scalar comparison semantics of the ordinary membership owner.
            let supported = plan.rows.is_empty()
                || matches!(&plan.membership, Membership::Indexed(index)
                    if matches!(index.as_ref(), InIndex::Integer { .. }
                        | InIndex::Scalar(ScalarInIndex { kind: None, .. })));
            if !supported {
                return Ok(None);
            }
            for offset in 0..batch.rows() {
                check_cancel(&self.session.cancel)?;
                let value = batch.row(offset).value(column)?.into_cell();
                let result =
                    self.probe_membership(&plan.rows, &plan.membership, &[value], negated)?;
                marks.push(crate::expr::truth(result)?);
            }
        } else if let Some(plan) = prepared.downcast_ref::<ExistsFilter>() {
            let ExistsFilterRows::Groups(groups) = &plan.rows else {
                return Ok(None);
            };
            let mut keys = Vec::with_capacity(plan.outer.len());
            for expr in &plan.outer {
                let Some(column) = batch_column(expr, schema, context)? else {
                    return Ok(None);
                };
                keys.push(column);
            }
            for offset in 0..batch.rows() {
                check_cancel(&self.session.cancel)?;
                let batch_row = batch.row(offset);
                let key = crate::join::batch_hash_key(batch_row, &keys)?;
                if key
                    .as_ref()
                    .is_none_or(|key| !groups.rows.contains_key(key))
                {
                    marks.push(Some(negated));
                    continue;
                }
                let value = batch_row.value(column)?.into_cell();
                let row = (0..schema.fields.len())
                    .map(|index| batch_row.value(index).map(|value| value.into_cell()))
                    .collect::<Result<Row>>()?;
                let result =
                    self.probe_correlated_in(plan, context, Some(schema), &row, &[value], negated)?;
                marks.push(crate::expr::truth(result)?);
            }
        } else {
            return Ok(None);
        }
        #[cfg(test)]
        {
            BATCH_MARK_TRACE.with(|trace| {
                let (batches, rows) = trace.get();
                trace.set((batches + 1, rows + batch.rows()));
            });
            crate::exec_guard::record_batch_mark(batch.rows());
        }
        if std::env::var_os("MORS_BATCH_OPERATOR_TRACE").is_some() {
            eprintln!(
                "batch_mark_probe rows={} true={} null={}",
                batch.rows(),
                marks.iter().filter(|mark| **mark == Some(true)).count(),
                marks.iter().filter(|mark| mark.is_none()).count()
            );
        }
        Ok(Some(marks))
    }

    fn exists(
        &self,
        query: &Query,
        context: EvalContext<'_>,
        source: Option<&Schema>,
        row: &[Cell],
    ) -> Result<bool> {
        let (_, correlated) = self.prepare_shared(query, context, source)?;
        if correlated && !self.view_definition {
            let cached = self
                .entries
                .borrow()
                .iter()
                .find(|entry| &entry.query == query && entry.scope.matches(context, source))
                .and_then(|entry| entry.exists_filter.clone());
            let plan = if let Some(cached) = cached {
                cached
            } else {
                let plan = self
                    .build_exists_filter(query, context, source, row, false, true)?
                    .map(Rc::new);
                let mut entries = self.entries.borrow_mut();
                let entry = entries
                    .iter_mut()
                    .find(|entry| &entry.query == query && entry.scope.matches(context, source))
                    .unwrap();
                entry.exists_filter = Some(plan.clone());
                plan
            };
            if let Some(plan) = plan {
                return self.probe_exists_filter(plan.as_ref(), context, source, row);
            }
        }
        if !correlated
            && let Some(exists) = self
                .entries
                .borrow()
                .iter()
                .find(|entry| &entry.query == query && entry.scope.matches(context, source))
                .and_then(|entry| {
                    entry
                        .rows
                        .as_ref()
                        .map(|rows| !rows.is_empty())
                        .or(entry.exists)
                })
        {
            return Ok(exists);
        }
        let (rows, correlated) = self.materialized(query, true, context, source, row)?;
        let exists = !rows.is_empty();
        if !correlated {
            let mut entries = self.entries.borrow_mut();
            let entry = entries
                .iter_mut()
                .find(|entry| &entry.query == query && entry.scope.matches(context, source))
                .unwrap();
            entry.exists = Some(exists);
        }
        Ok(exists)
    }

    fn prepare_exists_filter(
        &self,
        query: &Query,
        context: EvalContext<'_>,
        schema: Option<&Schema>,
        row: &[Cell],
    ) -> Result<Option<Rc<dyn Any>>> {
        Ok(self
            .build_exists_filter(query, context, schema, row, false, false)?
            .map(|plan| Rc::new(plan) as Rc<dyn Any>))
    }

    fn prepare_exists_pair(
        &self,
        first: &Query,
        second: &Query,
        caller: EvalContext<'_>,
        source: &Schema,
        row: &[Cell],
    ) -> Result<Option<ExistsFilterPair>> {
        #[cfg(test)]
        if EXISTS_PAIR_TEST_DISABLED.with(Counter::get) {
            return Ok(None);
        }
        // An unsuccessful trial must leave the original builders in charge of
        // error precedence, budget and cache publication. Cancellation is the
        // sole exception and propagates immediately.
        let attempt = || -> Result<Option<ExistsFilterPair>> {
            let original_entries = {
                let entries = self.entries.borrow();
                let cached = |query: &Query| {
                    entries.iter().any(|entry| {
                        &entry.query == query && entry.scope.matches(caller, Some(source))
                    })
                };
                let additional = usize::from(!cached(first)) + usize::from(!cached(second));
                if entries.len().saturating_add(additional) > 32 {
                    return Ok(None);
                }
                entries.len()
            };
            let mut a = None;
            let mut b = None;
            #[cfg(test)]
            EXISTS_PAIR_INSPECTION_STAGE.with(|stage| stage.set(0));
            self.build_exists_filter_inner(
                first,
                caller,
                Some(source),
                row,
                false,
                false,
                Some(&mut a),
            )?;
            #[cfg(test)]
            let a_stage = EXISTS_PAIR_INSPECTION_STAGE.with(Counter::get);
            #[cfg(test)]
            EXISTS_PAIR_INSPECTION_STAGE.with(|stage| stage.set(0));
            self.build_exists_filter_inner(
                second,
                caller,
                Some(source),
                row,
                false,
                false,
                Some(&mut b),
            )?;
            let (Some(a), Some(b)) = (a, b) else {
                #[cfg(test)]
                if EXISTS_PAIR_INPUT_TRACKING.with(Counter::get) {
                    eprintln!(
                        "pair inspection rejected at {a_stage}/{}",
                        EXISTS_PAIR_INSPECTION_STAGE.with(Counter::get)
                    );
                }
                return Ok(None);
            };
            if a.table != b.table
                || a.columns != b.columns
                || a.dates.is_some() == b.dates.is_some()
            {
                #[cfg(test)]
                if EXISTS_PAIR_INPUT_TRACKING.with(Counter::get) {
                    eprintln!(
                        "pair binding mismatch: tables={}, columns={:?}/{:?}, dates={}/{}",
                        a.table == b.table,
                        a.columns,
                        b.columns,
                        a.dates.is_some(),
                        b.dates.is_some()
                    );
                }
                return Ok(None);
            }
            let filtered = if a.dates.is_some() { &a } else { &b };
            let (left_date, right_date) = filtered.dates.as_ref().expect("one date predicate");
            let mut build = filtered.build.clone();
            let SetExpr::Select(select) = build.body.as_mut() else {
                unreachable!()
            };
            select.projection = [
                filtered.inner_key.clone(),
                filtered.inner_value.clone(),
                left_date.clone(),
                right_date.clone(),
            ]
            .into_iter()
            .map(SelectItem::UnnamedExpr)
            .collect();
            select.selection = None;
            let independent = EvalContext {
                outer: None,
                scope_columns: None,
                exists_only: false,
                candidate_primary_in: None,
                ..caller
            };
            let available = EXISTS_HASH_BUDGET.saturating_sub(self.exists_hash_bytes.get());
            #[cfg(test)]
            let available = available.min(
                EXISTS_FILTER_TEST_BUDGET
                    .with(Counter::get)
                    .saturating_sub(self.exists_hash_bytes.get()),
            );
            let mut all: HashMap<u64, Option<u64>> = HashMap::new();
            let mut late: HashMap<u64, Option<u64>> = HashMap::new();
            let mut bytes = 0usize;
            #[cfg(test)]
            let mut input_rows = 0usize;
            #[cfg(test)]
            let mut filtered_rows = 0usize;
            let mut sink = |row: Row| {
                #[cfg(test)]
                if EXISTS_PAIR_TEST_CANCEL.with(Counter::get) {
                    self.session
                        .cancel
                        .store(true, std::sync::atomic::Ordering::Release);
                }
                check_cancel(&self.session.cancel)?;
                // Legacy non-DATE cells can follow different compiled and
                // interpreted comparison paths. Leave them to the original
                // builders so their error precedence remains unchanged.
                let is_late = match (&row[2], &row[3]) {
                    (Cell::Date(left), Cell::Date(right)) => left > right,
                    (Cell::Null, Cell::Null | Cell::Date(_)) | (Cell::Date(_), Cell::Null) => false,
                    _ => {
                        return Err(Error::unsupported(
                            "legacy DATE values require original scan",
                        ));
                    }
                };
                #[cfg(test)]
                {
                    input_rows += 1;
                    filtered_rows += usize::from(is_late);
                }
                let Some(key) = integer_bits(&row[0]) else {
                    return Ok(true);
                };
                let Some(value) = integer_bits(&row[1]) else {
                    return Ok(true);
                };
                for map in std::iter::once(&mut all).chain(is_late.then_some(&mut late)) {
                    update_integer_summary(map, key, value, &mut bytes, available)?;
                }
                Ok(true)
            };
            let _depth = self.enter()?;
            derived_query::execute(
                self.session,
                &build,
                self.view,
                independent,
                false,
                false,
                Some(&mut sink),
                0,
            )?;
            drop(_depth);
            // These simple branches have no nested subqueries. Restore any
            // newly prepared entries if publication fails between branches.
            if let Err(error) = self
                .prepare_shared(first, caller, Some(source))
                .and_then(|_| self.prepare_shared(second, caller, Some(source)))
            {
                self.entries.borrow_mut().truncate(original_entries);
                return Err(error);
            }
            self.exists_hash_bytes
                .set(self.exists_hash_bytes.get().saturating_add(bytes));
            #[cfg(test)]
            {
                crate::exec_guard::record_subquery_inner_scan();
                EXISTS_FILTER_BUILDS.with(|count| count.set(count.get() + 2));
                let unfiltered = (input_rows, all.len());
                let filtered = (filtered_rows, late.len());
                if EXISTS_PAIR_INPUT_TRACKING.with(Counter::get) {
                    EXISTS_FILTER_INPUT_ROWS.with(|counts| {
                        counts.borrow_mut().extend(if a.dates.is_some() {
                            [filtered, unfiltered]
                        } else {
                            [unfiltered, filtered]
                        })
                    });
                }
            }
            let (a_rows, b_rows) = if a.dates.is_some() {
                (late, all)
            } else {
                (all, late)
            };
            let plan = |candidate: ExistsPairCandidate, rows| -> Rc<dyn Any> {
                Rc::new(ExistsFilter {
                    outer: vec![candidate.outer_key],
                    rows: ExistsFilterRows::NotEqualInteger(Box::new(NotEqualIntegerFilter {
                        rows,
                        outer: candidate.outer_value,
                    })),
                    output: None,
                })
            };
            Ok(Some((plan(a, a_rows), plan(b, b_rows))))
        };
        match attempt() {
            Err(error) if error.code == 1317 => Err(error),
            Err(error) => {
                #[cfg(test)]
                if EXISTS_PAIR_INPUT_TRACKING.with(Counter::get) {
                    eprintln!("pair attempt failed: {error:?}");
                }
                let _ = error;
                Ok(None)
            }
            result => result,
        }
    }

    fn probe_exists_filter(
        &self,
        plan: &dyn Any,
        context: EvalContext<'_>,
        schema: Option<&Schema>,
        row: &[Cell],
    ) -> Result<bool> {
        check_cancel(&self.session.cancel)?;
        let plan = plan
            .downcast_ref::<ExistsFilter>()
            .ok_or_else(|| bad("invalid semi join plan"))?;
        let values = plan
            .outer
            .iter()
            .map(|expr| crate::expr::eval(expr, schema, row, context))
            .collect::<Result<Vec<_>>>()?;
        if let ExistsFilterRows::NotEqualInteger(filter) = &plan.rows {
            let value = crate::expr::eval(&filter.outer, schema, row, context)?;
            let Some(key) = integer_bits(&values[0]) else {
                return Ok(false);
            };
            let Some(value) = integer_bits(&value) else {
                return Ok(false);
            };
            return Ok(match filter.rows.get(&key) {
                None => false,
                Some(None) => true,
                Some(Some(inner)) => *inner != value,
            });
        }
        let indexes: Vec<_> = (0..values.len()).collect();
        let Some(key) = crate::join::hash_key(&values, &indexes)? else {
            return Ok(false);
        };
        match &plan.rows {
            ExistsFilterRows::NotEqualInteger(_) => unreachable!("handled above"),
            ExistsFilterRows::Keys(keys) => Ok(keys.contains(&key)),
            ExistsFilterRows::NotEqual(filter) => {
                let value = crate::expr::eval(&filter.outer, schema, row, context)?;
                if value == Cell::Null {
                    return Ok(false);
                }
                match filter.rows.get(&key) {
                    None => Ok(false),
                    Some(None) => Ok(true),
                    Some(Some(inner)) => {
                        Ok(crate::expr::compare(inner, &value)? != Ordering::Equal)
                    }
                }
            }
            ExistsFilterRows::Groups(groups) => {
                let ExistsFilterGroups {
                    rows,
                    schema: inner,
                    columns,
                    predicate,
                } = groups.as_ref();
                let correlated = Counter::new(false);
                let outer = OuterScope {
                    schema,
                    columns: context.scope_columns.unwrap_or(&[]),
                    row: Some(row),
                    parent: context.outer,
                    correlated: &correlated,
                };
                let local = EvalContext {
                    outer: Some(&outer),
                    scope_columns: Some(columns),
                    ..context
                };
                if let Some(candidates) = rows.get(&key) {
                    for candidate in candidates {
                        check_cancel(&self.session.cancel)?;
                        if crate::expr::truth(crate::expr::eval(
                            predicate,
                            Some(inner),
                            candidate,
                            local,
                        )?)? == Some(true)
                        {
                            return Ok(true);
                        }
                    }
                }
                Ok(false)
            }
        }
    }

    fn probe_exists_batch(
        &self,
        plan: &dyn Any,
        context: EvalContext<'_>,
        schema: Option<&Schema>,
        batch: &crate::batch::DataBatch,
    ) -> Result<Option<Vec<bool>>> {
        #[cfg(test)]
        if crate::exec_guard::batch_subquery_disabled() {
            return Ok(None);
        }
        let plan = plan
            .downcast_ref::<ExistsFilter>()
            .ok_or_else(|| bad("invalid semi join plan"))?;
        let Some(schema) = schema else {
            return Ok(None);
        };
        let mut columns = Vec::with_capacity(plan.outer.len());
        for expr in &plan.outer {
            let index = batch_column(expr, schema, context)?;
            let Some(index) = index else { return Ok(None) };
            columns.push(index);
        }
        // The bounded input batch owns its columns. Hash every key directly
        // from them before evaluating any correlated residual; only matching
        // groups need a materialized outer row.
        let mut matches = vec![false; batch.rows()];
        match &plan.rows {
            ExistsFilterRows::Keys(keys) => {
                for (offset, matched) in matches.iter_mut().enumerate() {
                    check_cancel(&self.session.cancel)?;
                    *matched = crate::join::batch_hash_key(batch.row(offset), &columns)?
                        .is_some_and(|key| keys.contains(&key));
                }
            }
            ExistsFilterRows::NotEqualInteger(filter) => {
                let Some(value_column) = batch_column(&filter.outer, schema, context)? else {
                    return Ok(None);
                };
                for (offset, matched) in matches.iter_mut().enumerate() {
                    check_cancel(&self.session.cancel)?;
                    let row = batch.row(offset);
                    let key = row.value(columns[0])?.into_cell();
                    let value = row.value(value_column)?.into_cell();
                    if let (Some(key), Some(value)) = (integer_bits(&key), integer_bits(&value)) {
                        *matched = match filter.rows.get(&key) {
                            None => false,
                            Some(None) => true,
                            Some(Some(inner)) => *inner != value,
                        };
                    }
                }
            }
            ExistsFilterRows::NotEqual(filter) => {
                let Some(value_column) = batch_column(&filter.outer, schema, context)? else {
                    return Ok(None);
                };
                for (offset, matched) in matches.iter_mut().enumerate() {
                    check_cancel(&self.session.cancel)?;
                    let row = batch.row(offset);
                    let value = row.value(value_column)?.into_cell();
                    if value == Cell::Null {
                        continue;
                    }
                    if let Some(key) = crate::join::batch_hash_key(row, &columns)? {
                        *matched = match filter.rows.get(&key) {
                            None => false,
                            Some(None) => true,
                            Some(Some(inner)) => {
                                crate::expr::compare(inner, &value)? != Ordering::Equal
                            }
                        };
                    }
                }
            }
            ExistsFilterRows::Groups(groups) => {
                let candidates = (0..batch.rows())
                    .map(|offset| {
                        check_cancel(&self.session.cancel)?;
                        Ok(crate::join::batch_hash_key(batch.row(offset), &columns)?
                            .and_then(|key| groups.rows.get(&key)))
                    })
                    .collect::<Result<Vec<_>>>()?;
                for (offset, rows) in candidates.into_iter().enumerate() {
                    let Some(rows) = rows else { continue };
                    let outer_row = (0..schema.fields.len())
                        .map(|column| batch.row(offset).value(column).map(|v| v.into_cell()))
                        .collect::<Result<Row>>()?;
                    let correlated = Counter::new(false);
                    let outer = OuterScope {
                        schema: Some(schema),
                        columns: context.scope_columns.unwrap_or(&[]),
                        row: Some(&outer_row),
                        parent: context.outer,
                        correlated: &correlated,
                    };
                    let local = EvalContext {
                        outer: Some(&outer),
                        scope_columns: Some(&groups.columns),
                        ..context
                    };
                    for candidate in rows {
                        check_cancel(&self.session.cancel)?;
                        if crate::expr::truth(crate::expr::eval(
                            &groups.predicate,
                            Some(&groups.schema),
                            candidate,
                            local,
                        )?)? == Some(true)
                        {
                            matches[offset] = true;
                            break;
                        }
                    }
                }
            }
        }
        #[cfg(test)]
        {
            BATCH_EXISTS_TRACE.with(|trace| {
                let (batches, rows) = trace.get();
                trace.set((batches + 1, rows + batch.rows()));
            });
            crate::exec_guard::record_batch_exists(batch.rows());
        }
        if std::env::var_os("MORS_BATCH_OPERATOR_TRACE").is_some() {
            eprintln!(
                "batch_semi_probe rows={} matched={}",
                batch.rows(),
                matches.iter().filter(|&&v| v).count()
            );
        }
        Ok(Some(matches))
    }

    fn derived_safe_to_share(&self, query: &Query, context: EvalContext<'_>) -> Result<bool> {
        self.closed_deterministic_query(query, context)
    }

    fn derived_rows(
        &self,
        query: &Query,
        reorder_forbidden: bool,
    ) -> Result<Option<crate::context::DerivedRows>> {
        Ok(self.shared_derived(query, reorder_forbidden))
    }

    fn remember_derived(
        &self,
        query: &Query,
        reorder_forbidden: bool,
        rows: Rc<Vec<Row>>,
        schema: &Schema,
        producer: Option<crate::cte_diagnostics::Producer>,
    ) -> Result<Option<crate::cte_diagnostics::Generation>> {
        self.share_derived(query, reorder_forbidden, rows, schema, producer)
    }
}

#[cfg(test)]
mod semi_anti_tests {
    use super::*;

    #[test]
    fn w4_p1e_typed_candidates_match_legacy_sql() {
        use crate::batch::lease::Budget;
        use crate::execute::{chunk, correlation::probe};
        use std::sync::atomic::AtomicBool;

        let path = std::env::temp_dir().join(format!(
            "mors-p1e-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        let run = |session: &mut Session, sql: &str| {
            session
                .execute(sql, &[], false)
                .unwrap_or_else(|error| panic!("{sql}: {error:?}"))
        };
        for sql in [
            "CREATE TABLE p1e_outer(seq INT, k INT, v INT)",
            "CREATE TABLE p1e_inner(k INT, v INT, received DATE, committed DATE)",
            "INSERT INTO p1e_outer VALUES (1,1,10),(2,1,10),(3,1,20),(4,2,10),(5,3,10),(6,4,10),(7,NULL,10),(8,1,NULL),(9,5,10),(10,6,10),(11,7,10),(12,8,10)",
            "INSERT INTO p1e_inner VALUES (1,10,'2020-01-02','2020-01-01'),(1,20,'2020-01-01','2020-01-01'),(1,20,'2020-01-01','2020-01-01'),(2,20,'2020-01-02','2020-01-01'),(3,20,NULL,'2020-01-01'),(3,NULL,'2020-01-02','2020-01-01'),(4,10,'2020-01-02','2020-01-01'),(5,10,'2020-01-02','2020-01-01'),(5,20,'2020-01-01','2020-01-01'),(6,NULL,'2020-01-02','2020-01-01'),(7,20,NULL,'2020-01-01'),(NULL,20,'2020-01-02','2020-01-01')",
        ] {
            run(&mut session, sql);
        }
        let outer = run(&mut session, "SELECT seq,k,v FROM p1e_outer ORDER BY seq").rows;
        let inner = run(&mut session, "SELECT k,v,received,committed FROM p1e_inner").rows;
        let truth = run(&mut session, "SELECT o.seq, EXISTS(SELECT 1 FROM p1e_inner i WHERE i.k=o.k AND i.v<>o.v), NOT EXISTS(SELECT 1 FROM p1e_inner j WHERE j.k=o.k AND j.v<>o.v AND j.received>j.committed), NOT EXISTS(SELECT 1 FROM p1e_inner j WHERE j.k=o.k AND j.received>j.committed) FROM p1e_outer o ORDER BY o.seq").rows;
        // seq: duplicate, same candidate, NULL key/value/date, split residuals, empty.
        let expected = [
            (1, 1, 0),
            (1, 1, 0),
            (1, 0, 0),
            (1, 0, 0),
            (1, 1, 0),
            (0, 1, 0),
            (0, 1, 1),
            (0, 1, 0),
            (1, 1, 0),
            (0, 1, 0),
            (1, 1, 1),
            (0, 1, 1),
        ];
        assert_eq!(outer.len(), expected.len());
        assert_eq!(truth.len(), expected.len());
        let budget = Budget::new(1_000_000);
        let cancel = AtomicBool::new(false);
        let mut typed_rows = Vec::new();
        for (index, row) in outer.iter().enumerate() {
            let candidates: Vec<_> = inner
                .iter()
                .map(|candidate| {
                    let mut values = candidate.clone();
                    values.extend_from_slice(&row[1..3]);
                    values
                })
                .collect();
            let chunk = chunk(
                &candidates,
                vec![
                    Kind::Int,
                    Kind::Int,
                    Kind::Date,
                    Kind::Date,
                    Kind::Int,
                    Kind::Int,
                ],
                &budget,
            );
            let (a, b, c) = probe(&chunk, &budget, &cancel).unwrap();
            if a && b {
                typed_rows.push(vec![row[1].clone()]);
            }
            let (x, y, z) = expected[index];
            assert_eq!((a, b, c), (x != 0, y != 0, z != 0), "outer {:?}", row);
            assert_eq!(
                truth[index],
                vec![row[0].clone(), Cell::Int(x), Cell::Int(y), Cell::Int(z)]
            );
            println!(
                "p1e seq={} exists={} not_exists={} independent_not_late={}",
                index + 1,
                x,
                y,
                z
            );
        }
        let query = "SELECT o.k FROM p1e_outer o WHERE EXISTS(SELECT 1 FROM p1e_inner i WHERE i.k=o.k AND i.v<>o.v) AND NOT EXISTS(SELECT 1 FROM p1e_inner j WHERE j.k=o.k AND j.v<>o.v AND j.received>j.committed) ORDER BY o.seq";
        EXISTS_FILTER_BUILDS.with(|count| count.set(0));
        BATCH_EXISTS_TRACE.with(|trace| trace.set((0, 0)));
        let sql_rows = run(&mut session, query).rows;
        assert_eq!(typed_rows, sql_rows);
        assert_eq!(
            sql_rows,
            vec![
                vec![Cell::Int(1)],
                vec![Cell::Int(1)],
                vec![Cell::Int(3)],
                vec![Cell::Int(5)],
                vec![Cell::Int(7)]
            ]
        );
        assert_eq!(EXISTS_FILTER_BUILDS.with(Counter::get), 2);
        assert_eq!(BATCH_EXISTS_TRACE.with(Counter::get), (0, 0));
        println!("p1e legacy final=[1,1,3,5,7] builds=2 batch_exists=(0,0); typed probes=12");
        let shadow = "SELECT o.seq FROM p1e_outer o WHERE EXISTS(SELECT 1 FROM p1e_inner o WHERE o.k=4 AND o.v=10) AND o.seq=1";
        assert_eq!(run(&mut session, shadow).rows, vec![vec![Cell::Int(1)]]);
        cancel.store(true, std::sync::atomic::Ordering::Release);
        let empty = chunk(
            &[],
            vec![
                Kind::Int,
                Kind::Int,
                Kind::Date,
                Kind::Date,
                Kind::Int,
                Kind::Int,
            ],
            &budget,
        );
        assert_eq!(probe(&empty, &budget, &cancel).unwrap_err().code, 1317);
        drop(empty);
        assert_eq!(budget.used(), 0);
        drop(session);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn independent_nested_in_shares_rows_and_grouped_build_across_join_scopes() {
        let path = std::env::temp_dir().join(format!(
            "mors-shared-in-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        let run = |session: &mut Session, sql: &str| {
            session
                .execute(sql, &[], false)
                .unwrap_or_else(|e| panic!("{sql}: {e:?}"))
        };
        for sql in [
            "CREATE TABLE outer_a(k INT)",
            "CREATE TABLE outer_b(k INT)",
            "CREATE TABLE mid(k INT,x INT,k1 INT,k2 INT,qty INT)",
            "CREATE TABLE allowed(x INT)",
            "CREATE TABLE detail(k1 INT,k2 INT,qty INT)",
            "INSERT INTO outer_a VALUES(1),(2),(3)",
            "INSERT INTO outer_b VALUES(1),(2),(3)",
            "INSERT INTO mid VALUES(1,10,1,1,10),(2,10,2,2,2),(3,20,3,3,10)",
            "INSERT INTO allowed VALUES(10)",
            "INSERT INTO detail VALUES(1,1,4),(2,2,10),(3,3,1)",
        ] {
            run(&mut session, sql);
        }
        let sql = "SELECT a.k FROM outer_a a JOIN outer_b b ON a.k=b.k WHERE a.k IN (SELECT m.k FROM mid m WHERE m.x IN (SELECT x FROM allowed) AND m.qty > (SELECT 0.5*SUM(d.qty) FROM detail d WHERE d.k1=m.k1 AND d.k2=m.k2)) ORDER BY a.k";
        let execute = |session: &mut Session, disabled| {
            CROSS_SCOPE_DISABLED.with(|v| v.set(disabled));
            CROSS_SCOPE_TRACE.with(|trace| trace.borrow_mut().clear());
            CROSS_SCOPE_MEMBERSHIP_TRACE.with(|trace| trace.borrow_mut().clear());
            CROSS_SCOPE_STAGE_TRACE.with(|trace| trace.borrow_mut().clear());
            CROSS_SCOPE_AUTH_PROBES.with(|count| count.set(0));
            CROSS_SCOPE_TRACE_ENABLED.with(|v| v.set(true));
            let rows = run(session, sql).rows;
            CROSS_SCOPE_TRACE_ENABLED.with(|v| v.set(false));
            let trace = CROSS_SCOPE_TRACE.with(|trace| trace.borrow().clone());
            let mid = trace
                .iter()
                .filter(|(grouped, query)| {
                    !grouped
                        && query
                            .to_ascii_lowercase()
                            .starts_with("select m.k from mid as m")
                })
                .count();
            let detail = trace
                .iter()
                .filter(|(grouped, query)| {
                    *grouped && query.to_ascii_lowercase().contains("from detail as d")
                })
                .count();
            let membership = CROSS_SCOPE_MEMBERSHIP_TRACE.with(|trace| {
                trace
                    .borrow()
                    .iter()
                    .filter(|query| {
                        query
                            .to_ascii_lowercase()
                            .starts_with("select m.k from mid as m")
                    })
                    .count()
            });
            let stages: Vec<(&'static str, usize, usize, usize)> =
                CROSS_SCOPE_STAGE_TRACE.with(|trace| {
                    trace
                        .borrow()
                        .iter()
                        .filter(|(_, _, _, _, query)| {
                            query
                                .to_ascii_lowercase()
                                .starts_with("select m.k from mid as m")
                        })
                        .map(|(stage, width, rows_ptr, mem_ptr, _)| {
                            (*stage, *width, *rows_ptr, *mem_ptr)
                        })
                        .collect()
                });
            let auth_probes = CROSS_SCOPE_AUTH_PROBES.with(Counter::get);
            (rows, mid, detail, membership, stages, auth_probes)
        };
        let baseline = execute(&mut session, true);
        let shared = execute(&mut session, false);
        CROSS_SCOPE_DISABLED.with(|v| v.set(false));
        assert_eq!(baseline.0, vec![vec![Cell::Int(1)]]);
        assert_eq!(shared.0, baseline.0);
        assert!(baseline.1 >= 2 && baseline.2 >= 2, "baseline: {baseline:?}");
        assert_eq!((shared.1, shared.2), (1, 1), "shared: {shared:?}");
        assert_eq!(shared.3, 1, "shared membership: {shared:?}");
        assert_eq!((baseline.1, baseline.2), (2, 2));
        assert!(
            shared.5 >= 1,
            "expected cross-scope re-auth probe: {shared:?}"
        );
        let prewarm: Vec<_> = shared
            .4
            .iter()
            .filter(|(stage, width, _, _)| *stage == "rows" && *width == 2)
            .collect();
        let leaf_filter: Vec<_> = shared
            .4
            .iter()
            .filter(|(stage, width, _, _)| *stage == "membership" && *width == 1)
            .collect();
        let post_where: Vec<_> = shared
            .4
            .iter()
            .filter(|(stage, width, _, _)| *stage == "membership" && *width == 2)
            .collect();
        assert!(
            !prewarm.is_empty() && !leaf_filter.is_empty() && !post_where.is_empty(),
            "expected prewarm, leaf filter, and post-JOIN WHERE hits: {:?}",
            shared.4
        );
        let rows_ptr = prewarm[0].2;
        assert_ne!(rows_ptr, 0);
        assert!(
            leaf_filter.iter().all(|entry| entry.2 == rows_ptr)
                && post_where.iter().all(|entry| entry.2 == rows_ptr),
            "all three stages must share the same materialized rows Rc: {:?}",
            shared.4
        );
        let mem_ptr = leaf_filter[0].3;
        assert_ne!(mem_ptr, 0);
        assert!(
            leaf_filter.iter().all(|entry| entry.3 == mem_ptr)
                && post_where.iter().all(|entry| entry.3 == mem_ptr),
            "leaf and post-JOIN WHERE must share the same membership index Rc: {:?}",
            shared.4
        );
        println!(
            "nested IN baseline={:?}, shared={:?}",
            (baseline.1, baseline.2),
            (shared.1, shared.2)
        );
        CROSS_SCOPE_CANCEL.with(|cancel| cancel.set(true));
        assert_eq!(session.execute(sql, &[], false).unwrap_err().code, 1317);
        CROSS_SCOPE_CANCEL.with(|cancel| cancel.set(false));
        session
            .cancel
            .store(false, std::sync::atomic::Ordering::Release);

        run(&mut session, "INSERT INTO mid VALUES(NULL,10,9,9,1)");
        assert_eq!(run(&mut session, "SELECT a.k,a.k IN (SELECT k FROM mid WHERE x=10),a.k NOT IN (SELECT k FROM mid WHERE x=10) FROM outer_a a JOIN outer_b b ON a.k=b.k ORDER BY a.k").rows,
            vec![vec![Cell::Int(1),Cell::Int(1),Cell::Int(0)], vec![Cell::Int(2),Cell::Int(1),Cell::Int(0)], vec![Cell::Int(3),Cell::Null,Cell::Null]]);
        assert_eq!(run(&mut session, "SELECT a.k FROM outer_a a JOIN outer_b b ON a.k=b.k WHERE a.k NOT IN (SELECT k FROM mid WHERE x=99) ORDER BY a.k").rows,
            vec![vec![Cell::Int(1)],vec![Cell::Int(2)],vec![Cell::Int(3)]]);
        run(&mut session, "DELETE FROM mid WHERE k IS NULL");

        run(&mut session, "SET @pick=10");
        CROSS_SCOPE_HITS.with(|hits| hits.set(0));
        assert_eq!(run(&mut session, "SELECT a.k FROM outer_a a JOIN outer_b b ON a.k=b.k WHERE a.k IN (SELECT m.k FROM mid m WHERE m.x=@pick) ORDER BY a.k").rows, vec![vec![Cell::Int(1)], vec![Cell::Int(2)]]);
        assert_eq!(CROSS_SCOPE_HITS.with(Counter::get), 0);

        CROSS_SCOPE_HITS.with(|hits| hits.set(0));
        assert_eq!(run(&mut session, "SELECT a.k FROM outer_a a JOIN outer_b b ON a.k=b.k WHERE a.k IN (SELECT m.k FROM mid m WHERE m.k=a.k AND m.x=10) ORDER BY a.k").rows, vec![vec![Cell::Int(1)], vec![Cell::Int(2)]]);
        assert_eq!(CROSS_SCOPE_HITS.with(Counter::get), 0);

        run(&mut session, "BEGIN");
        run(&mut session, "INSERT INTO mid VALUES(4,10,4,4,10)");
        run(&mut session, "INSERT INTO outer_a VALUES(4)");
        run(&mut session, "INSERT INTO outer_b VALUES(4)");
        CROSS_SCOPE_HITS.with(|hits| hits.set(0));
        assert_eq!(run(&mut session, "SELECT a.k FROM outer_a a JOIN outer_b b ON a.k=b.k WHERE a.k IN (SELECT k FROM mid WHERE x=10) ORDER BY a.k").rows, vec![vec![Cell::Int(1)], vec![Cell::Int(2)], vec![Cell::Int(4)]]);
        assert_eq!(CROSS_SCOPE_HITS.with(Counter::get), 0);
        run(&mut session, "ROLLBACK");

        let constants = (1..=31)
            .map(|n| format!(",(SELECT {n})"))
            .collect::<String>();
        let bounded = format!(
            "SELECT a.k{constants} FROM outer_a a JOIN outer_b b ON a.k=b.k WHERE a.k IN (SELECT k FROM mid)"
        );
        assert_eq!(run(&mut session, &bounded).rows.len(), 3);
        let bounded_aggregate = format!(
            "SELECT a.k{constants} FROM outer_a a JOIN outer_b b ON a.k=b.k WHERE a.k IN (SELECT k FROM mid GROUP BY k HAVING SUM(qty)>0)"
        );
        assert_eq!(run(&mut session, &bounded_aggregate).rows.len(), 3);

        // 35 distinct alias scopes across UNION ALL + derived tables must stay
        // bounded by MAX_ALTERNATIVE_SCOPES while still sharing the materialized
        // rows and membership index (build count = 1, membership = 1).
        let build_many_scopes = |branch_count: usize, derived_per_branch: usize| {
            let mut branches = Vec::new();
            let mut idx = 0usize;
            for _ in 0..branch_count {
                let mut derived = Vec::new();
                for j in 0..derived_per_branch {
                    idx += 1;
                    let sub = format!(
                        "(SELECT k FROM outer_a AS t{idx} WHERE k IN (SELECT k FROM mid)) AS d{idx}"
                    );
                    if j == 0 {
                        derived.push(sub);
                    } else {
                        derived.push(format!("JOIN {sub} ON d{}.k=d{idx}.k", idx - 1));
                    }
                }
                branches.push(format!("SELECT d{idx}.k FROM {}", derived.join(" ")));
            }
            branches.join(" UNION ALL ")
        };
        // Balanced binary UNION ALL of 35 simple table aliases (depth 6 <= 8,
        // ~300 B/scope, well under 64 KiB) exercises the 32-item
        // MAX_ALTERNATIVE_SCOPES count cap; overflow scopes fall back cleanly
        // to bounded entries and still share rows and membership (1, 1).
        fn balanced_union(branches: &[String]) -> String {
            if branches.len() == 1 {
                branches[0].clone()
            } else {
                let mid = branches.len() / 2;
                format!(
                    "({}) UNION ALL ({})",
                    balanced_union(&branches[..mid]),
                    balanced_union(&branches[mid..])
                )
            }
        }
        let simple_branches: Vec<String> = (1..=25)
            .map(|i| format!("SELECT k FROM outer_a AS s{i} WHERE k IN (SELECT k FROM mid)"))
            .collect();
        let many_simple = balanced_union(&simple_branches);
        CROSS_SCOPE_MAX_ALTS.with(|m| m.set(0));
        CROSS_SCOPE_TRACE.with(|trace| trace.borrow_mut().clear());
        CROSS_SCOPE_MEMBERSHIP_TRACE.with(|trace| trace.borrow_mut().clear());
        CROSS_SCOPE_TRACE_ENABLED.with(|v| v.set(true));
        let simple_rows = run(&mut session, &many_simple).rows;
        CROSS_SCOPE_TRACE_ENABLED.with(|v| v.set(false));
        assert_eq!(simple_rows.len(), 25 * 3);
        let simple_alts = CROSS_SCOPE_MAX_ALTS.with(Counter::get);
        assert!(simple_alts > 0 && simple_alts <= MAX_ALTERNATIVE_SCOPES);
        let simple_builds = CROSS_SCOPE_TRACE.with(|trace| {
            trace
                .borrow()
                .iter()
                .filter(|(grouped, query)| {
                    !grouped && query.to_ascii_lowercase().starts_with("select k from mid")
                })
                .count()
        });
        let simple_memberships = CROSS_SCOPE_MEMBERSHIP_TRACE.with(|trace| {
            trace
                .borrow()
                .iter()
                .filter(|query| query.to_ascii_lowercase().starts_with("select k from mid"))
                .count()
        });
        assert_eq!(simple_builds, 1);
        assert_eq!(simple_memberships, 1);

        // 20 derived tables (~40 scopes) hit the 64 KiB scope byte cap before
        // reaching 32 alternatives, fall back cleanly, and still build once.
        let many_scopes_fit = build_many_scopes(5, 4);
        CROSS_SCOPE_MAX_ALTS.with(|m| m.set(0));
        CROSS_SCOPE_TRACE.with(|trace| trace.borrow_mut().clear());
        CROSS_SCOPE_MEMBERSHIP_TRACE.with(|trace| trace.borrow_mut().clear());
        CROSS_SCOPE_TRACE_ENABLED.with(|v| v.set(true));
        let many_rows = run(&mut session, &many_scopes_fit).rows;
        CROSS_SCOPE_TRACE_ENABLED.with(|v| v.set(false));
        assert_eq!(many_rows.len(), 15);
        let fit_alts = CROSS_SCOPE_MAX_ALTS.with(Counter::get);
        assert!(fit_alts > 0 && fit_alts <= MAX_ALTERNATIVE_SCOPES);
        let many_mid_builds = CROSS_SCOPE_TRACE.with(|trace| {
            trace
                .borrow()
                .iter()
                .filter(|(grouped, query)| {
                    !grouped && query.to_ascii_lowercase().starts_with("select k from mid")
                })
                .count()
        });
        let many_memberships = CROSS_SCOPE_MEMBERSHIP_TRACE.with(|trace| {
            trace
                .borrow()
                .iter()
                .filter(|query| query.to_ascii_lowercase().starts_with("select k from mid"))
                .count()
        });
        assert_eq!(many_mid_builds, 1);
        assert_eq!(many_memberships, 1);

        // 35 derived tables (~70 scopes) exceed the bounded entry cap and fail
        // closed with 1037 without letting alternative scopes grow past 32.
        let many_scopes_over = build_many_scopes(5, 7);
        CROSS_SCOPE_MAX_ALTS.with(|m| m.set(0));
        let over_err = session.execute(&many_scopes_over, &[], false).unwrap_err();
        assert_eq!(over_err.code, 1037);
        assert!(CROSS_SCOPE_MAX_ALTS.with(Counter::get) <= MAX_ALTERNATIVE_SCOPES);

        // A derived-table scope whose cached origin AST exceeds the 64 KiB
        // alternative-scope byte budget skips `alternatives` while still
        // sharing materialized rows and the membership index (1 build, 1 index).
        let big_lit = "a".repeat(96 * 1024);
        let big_scope_sql = format!(
            "SELECT d1.k FROM (SELECT k FROM outer_a AS b1) AS d1 WHERE d1.k IN (SELECT k FROM mid) \
             UNION ALL \
             SELECT d2.k FROM (SELECT k FROM outer_a AS b2 WHERE '{big_lit}'<>'') AS d2 WHERE d2.k IN (SELECT k FROM mid)"
        );
        CROSS_SCOPE_MAX_ALTS.with(|m| m.set(0));
        CROSS_SCOPE_TRACE.with(|trace| trace.borrow_mut().clear());
        CROSS_SCOPE_MEMBERSHIP_TRACE.with(|trace| trace.borrow_mut().clear());
        CROSS_SCOPE_TRACE_ENABLED.with(|v| v.set(true));
        let big_rows = run(&mut session, &big_scope_sql).rows;
        CROSS_SCOPE_TRACE_ENABLED.with(|v| v.set(false));
        assert_eq!(big_rows.len(), 6);
        assert_eq!(CROSS_SCOPE_MAX_ALTS.with(Counter::get), 0);
        let big_builds = CROSS_SCOPE_TRACE.with(|trace| {
            trace
                .borrow()
                .iter()
                .filter(|(grouped, query)| {
                    !grouped && query.to_ascii_lowercase().starts_with("select k from mid")
                })
                .count()
        });
        let big_memberships = CROSS_SCOPE_MEMBERSHIP_TRACE.with(|trace| {
            trace
                .borrow()
                .iter()
                .filter(|query| query.to_ascii_lowercase().starts_with("select k from mid"))
                .count()
        });
        assert_eq!(big_builds, 1);
        assert_eq!(big_memberships, 1);
        drop(session);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn independent_aggregate_reuses_rows_only_within_select() {
        use crate::exec_guard::{reset_stats, snapshot_stats};
        use std::sync::atomic::Ordering;

        let path = std::env::temp_dir().join(format!(
            "mors-independent-aggregate-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        let run = |session: &mut Session, sql: &str| {
            session
                .execute(sql, &[], false)
                .unwrap_or_else(|e| panic!("{sql}: {e:?}"))
        };
        for sql in [
            "CREATE TABLE a(k INT, v INT)",
            "CREATE TABLE b(k INT)",
            "CREATE TABLE r(k INT, v DECIMAL(10,2))",
            "CREATE TABLE rf(k INT, v DOUBLE)",
            "CREATE TABLE scope_numbers(v INT)",
            "CREATE TABLE scope_text(v VARCHAR(20))",
            "INSERT INTO a VALUES (1,100),(1,100),(2,100),(3,100),(NULL,100)",
            "INSERT INTO b VALUES (1),(2),(3)",
            "INSERT INTO r VALUES (1,2),(1,3),(2,NULL),(3,1),(NULL,10)",
            "INSERT INTO rf VALUES (1,5),(2,3)",
            "INSERT INTO scope_numbers VALUES (7)",
            "INSERT INTO scope_text VALUES ('seven')",
        ] {
            run(&mut session, sql);
        }
        let sql = "SELECT a.k FROM a JOIN b ON a.k=b.k WHERE a.k IN (SELECT k FROM r GROUP BY k HAVING SUM(v)>4) ORDER BY a.k";
        reset_stats();
        SHARED_AGGREGATE_HITS.with(|hits| hits.set(0));
        assert_eq!(
            run(&mut session, sql).rows,
            vec![vec![Cell::Int(1)], vec![Cell::Int(1)]]
        );
        assert_eq!(snapshot_stats().subquery_inner_scans, 1);
        assert!(SHARED_AGGREGATE_HITS.with(Counter::get) > 0);
        SHARED_AGGREGATE_HITS.with(|hits| hits.set(0));
        CANCEL_SHARED_AGGREGATE_HIT.with(|cancel| cancel.set(true));
        assert_eq!(session.execute(sql, &[], false).unwrap_err().code, 1317);
        CANCEL_SHARED_AGGREGATE_HIT.with(|cancel| cancel.set(false));
        session.cancel.store(false, Ordering::Release);
        assert_eq!(SHARED_AGGREGATE_HITS.with(Counter::get), 0);
        FILL_SHARED_AGGREGATE_BUDGET.with(|fill| fill.set(true));
        assert_eq!(
            run(&mut session, sql).rows,
            vec![vec![Cell::Int(1)], vec![Cell::Int(1)]]
        );
        FILL_SHARED_AGGREGATE_BUDGET.with(|fill| fill.set(false));
        assert!(SHARED_AGGREGATE_HITS.with(Counter::get) > 0);
        SHARED_AGGREGATE_HITS.with(|hits| hits.set(0));
        assert_eq!(
            run(&mut session, "SELECT (SELECT x.v) FROM scope_numbers x UNION ALL SELECT (SELECT x.v) FROM scope_text x").rows,
            vec![vec![Cell::Text("7".into())], vec![Cell::Text("seven".into())]]
        );
        assert_eq!(SHARED_AGGREGATE_HITS.with(Counter::get), 0);
        assert_eq!(
            run(&mut session, "SELECT a.k FROM a JOIN b ON a.k=b.k WHERE a.k IN (SELECT k FROM rf GROUP BY k HAVING SUM(v)>4) ORDER BY a.k").rows,
            vec![vec![Cell::Int(1)], vec![Cell::Int(1)]]
        );
        assert_eq!(SHARED_AGGREGATE_HITS.with(Counter::get), 0);
        assert_eq!(
            run(
                &mut session,
                "SELECT k IN (SELECT k FROM r GROUP BY k HAVING SUM(v)>4) FROM a WHERE k=2"
            )
            .rows,
            vec![vec![Cell::Null]]
        );

        run(&mut session, "INSERT INTO r VALUES(3,5)");
        assert_eq!(
            run(&mut session, sql).rows,
            vec![vec![Cell::Int(1)], vec![Cell::Int(1)], vec![Cell::Int(3)]]
        );
        assert_eq!(
            run(&mut session, "SELECT a.k FROM a WHERE EXISTS (SELECT 1 FROM r WHERE r.k=a.k AND r.v>4) ORDER BY a.k").rows,
            vec![vec![Cell::Int(3)]]
        );
        session.cancel.store(true, Ordering::Release);
        assert_eq!(session.execute(sql, &[], false).unwrap_err().code, 1317);
        session.cancel.store(false, Ordering::Release);

        let terms = (0..33)
            .map(|n| format!("(SELECT {n})"))
            .collect::<Vec<_>>()
            .join(",");
        assert_eq!(
            session
                .execute(&format!("SELECT {terms}"), &[], false)
                .unwrap_err()
                .code,
            1037
        );

        SHARED_AGGREGATE_HITS.with(|hits| hits.set(0));
        run(
            &mut session,
            "UPDATE a SET v=101 WHERE k IN (SELECT k FROM r GROUP BY k HAVING SUM(v)>4)",
        );
        assert_eq!(SHARED_AGGREGATE_HITS.with(Counter::get), 0);

        run(
            &mut session,
            "CREATE TEMPORARY TABLE r(k INT, v DECIMAL(10,2))",
        );
        run(&mut session, "INSERT INTO r VALUES(2,7)");
        SHARED_AGGREGATE_HITS.with(|hits| hits.set(0));
        assert_eq!(run(&mut session, sql).rows, vec![vec![Cell::Int(2)]]);
        assert_eq!(SHARED_AGGREGATE_HITS.with(Counter::get), 0);
        run(
            &mut session,
            "UPDATE a SET k=3 WHERE k IN (SELECT k FROM r GROUP BY k HAVING SUM(v)>4)",
        );
        assert_eq!(SHARED_AGGREGATE_HITS.with(Counter::get), 0);
        drop(session);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn compact_semi_anti_cold_column_scan_and_scalar_equivalence() {
        let _legacy = crate::execute::route::with_legacy_mode();
        use crate::exec_guard::{ExecutionKnobs, reset_stats, snapshot_stats, with_knobs};
        use crate::kv::{Database, ReadableDatabase};
        use crate::storage::{
            DATABASE_FILE, column_catalog, column_layout, column_mvcc::CommitOutcome,
        };
        use std::time::Instant;

        let path = std::env::temp_dir().join(format!(
            "mors-semi-cold-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let engine = Engine::open_column_candidate(&path).unwrap();
        let mut session = engine.session();
        let run = |session: &mut Session, sql: &str| {
            session
                .execute(sql, &[], false)
                .unwrap_or_else(|e| panic!("{sql}: {e:?}"))
        };
        for sql in [
            "CREATE TABLE sc_outer(id INT PRIMARY KEY, k INT, k2 INT, v INT)",
            "CREATE TABLE sc_dim(id INT PRIMARY KEY)",
            "CREATE TABLE sc_inner(id INT PRIMARY KEY, k INT, k2 INT, v INT, flag INT, wide VARCHAR(200))",
            "INSERT INTO sc_outer VALUES (1,1,1,1),(2,2,2,2),(3,101,1,8),(4,102,1,8),(5,103,1,NULL),(6,NULL,1,1),(7,104,1,8),(8,105,1,8)",
            "INSERT INTO sc_dim VALUES (1),(2),(3),(4),(5),(6),(7),(8)",
        ] {
            run(&mut session, sql);
        }
        for start in (0..50_000).step_by(250) {
            let rows = (start..start + 250)
                .map(|i| format!("({i},{},{},{},1,'unused')", i % 100, i % 100, i % 3))
                .collect::<Vec<_>>()
                .join(",");
            run(&mut session, &format!("INSERT INTO sc_inner VALUES {rows}"));
        }
        run(
            &mut session,
            "INSERT INTO sc_inner VALUES (50001,101,1,8,1,'a'),(50002,101,1,8,1,'a'),(50003,102,1,7,1,'a'),(50004,103,1,7,1,'a'),(50005,104,1,NULL,1,'a'),(50006,105,1,7,1,'a'),(50007,105,1,9,1,'a'),(50008,105,1,9,2,'a'),(50009,NULL,1,7,1,'a')",
        );
        // Seal without the background maintenance worker competing for the
        // write reservation: a busy writer also makes try_auto_seal return None.
        drop(session);
        drop(engine);
        let db = Database::builder().open(path.join(DATABASE_FILE)).unwrap();
        db.enable_column_candidate();
        let snapshot = db.begin_read().unwrap();
        let view = View::Read(&snapshot, 0, None);
        let _access = view.column_access();
        let table = view.schema("default.sc_inner").unwrap();
        drop(_access);
        drop(snapshot);
        loop {
            match column_layout::try_auto_seal_table(
                &db,
                0,
                table.id.unwrap(),
                &table.primary,
                256,
                1,
                column_layout::SealBudget {
                    max_rows: 1024,
                    max_bytes: 1024 * 1024,
                    max_blocks: 1024,
                },
            )
            .unwrap()
            {
                Some(CommitOutcome::Committed(_)) => {}
                None => break,
                Some(CommitOutcome::Rejected(error) | CommitOutcome::Unknown(error)) => {
                    panic!("seal failed: {error}")
                }
            }
        }
        let snapshot = db.begin_read().unwrap();
        let catalog = column_catalog::catalog_snapshot(&snapshot, 0, table.id.unwrap()).unwrap();
        let blocks = catalog.block_count;
        let mut pages = catalog.block_pages();
        let mut cold_rows = 0u64;
        loop {
            let page = pages.next_page(512).unwrap();
            if page.is_empty() {
                break;
            }
            cold_rows += page.iter().map(|block| u64::from(block.rows)).sum::<u64>();
        }
        assert!(cold_rows >= 50_000, "only {cold_rows} rows in cold blocks");
        drop(snapshot);
        drop(db);
        let engine = Engine::open_column_candidate(&path).unwrap();
        let mut session = engine.session();
        let sql = "SELECT o.id FROM sc_outer o JOIN sc_dim d ON d.id=o.id WHERE EXISTS(SELECT 1 FROM sc_inner i WHERE i.k=o.k AND i.k2=o.k2 AND i.v<>o.v AND i.flag=1) AND NOT EXISTS(SELECT 1 FROM sc_inner j WHERE j.k=o.k AND j.k2=o.k2 AND j.v<>o.v AND j.flag=2) ORDER BY o.id";
        reset_stats();
        let start = Instant::now();
        let optimized = run(&mut session, sql).rows;
        let optimized_time = start.elapsed();
        let stats = snapshot_stats();
        assert_eq!(
            optimized,
            vec![vec![Cell::Int(1)], vec![Cell::Int(2)], vec![Cell::Int(4)]]
        );
        assert_eq!(stats.subquery_inner_scans, 2, "{stats:?}");
        let start = Instant::now();
        let scalar = {
            let _guard = with_knobs(ExecutionKnobs {
                disable_batch_subquery: true,
                ..Default::default()
            });
            run(&mut session, sql).rows
        };
        let scalar_time = start.elapsed();
        assert_eq!(optimized, scalar);
        let integer_sql = sql
            .replace(" AND i.k2=o.k2", "")
            .replace(" AND j.k2=o.k2", "");
        reset_stats();
        assert_eq!(run(&mut session, &integer_sql).rows, optimized);
        assert_eq!(snapshot_stats().subquery_inner_scans, 2);
        println!(
            "rows=50009 cold_rows={cold_rows} blocks={blocks} scans={} optimized={optimized_time:?} scalar={scalar_time:?}",
            stats.subquery_inner_scans
        );
        run(&mut session, "BEGIN");
        run(
            &mut session,
            "INSERT INTO sc_inner VALUES(50010,102,1,9,2,'b')",
        );
        EXISTS_FILTER_BUILDS.with(|count| count.set(0));
        reset_stats();
        assert_eq!(
            run(&mut session, sql).rows,
            vec![vec![Cell::Int(1)], vec![Cell::Int(2)]]
        );
        assert_eq!(EXISTS_FILTER_BUILDS.with(Counter::get), 0);
        run(&mut session, "ROLLBACK");
        assert_eq!(run(&mut session, sql).rows, optimized);
        drop(session);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn compact_text_keys_nulls_and_general_residual_match_scalar() {
        use crate::exec_guard::{ExecutionKnobs, reset_stats, snapshot_stats, with_knobs};
        let path = std::env::temp_dir().join(format!(
            "mors-semi-text-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        let run = |session: &mut Session, sql: &str| {
            session
                .execute(sql, &[], false)
                .unwrap_or_else(|e| panic!("{sql}: {e:?}"))
        };
        for sql in [
            "CREATE TABLE st_outer(id INT, k VARCHAR(8), v VARCHAR(8), n INT)",
            "CREATE TABLE st_dim(id INT)",
            "CREATE TABLE st_inner(k VARCHAR(8), v VARCHAR(8), flag VARCHAR(8), n INT, payload VARCHAR(200))",
            "INSERT INTO st_outer VALUES(1,'a','x',5),(2,'a','y',5),(3,'b','z',5),(4,'c','z',5),(5,NULL,'z',5),(6,'a',NULL,5),(7,'d','z',5)",
            "INSERT INTO st_dim VALUES(1),(2),(3),(4),(5),(6)",
            "INSERT INTO st_inner VALUES('a','x','yes',6,'wide'),('a','x','yes',7,'wide'),('b','x','yes',6,'wide'),('c',NULL,'yes',7,'wide'),('d','x','no',7,'wide'),(NULL,'y','yes',6,'wide')",
        ] {
            run(&mut session, sql);
        }
        for (sql, expected) in [
            (
                "SELECT o.id FROM st_outer o WHERE EXISTS(SELECT 1 FROM st_inner i WHERE i.k=o.k AND i.v<>o.v AND i.flag='yes') ORDER BY o.id",
                vec![2, 3],
            ),
            (
                "SELECT o.id FROM st_outer o LEFT JOIN st_dim d ON o.id=d.id WHERE NOT EXISTS(SELECT 1 FROM st_inner i WHERE i.k=o.k AND i.v<>o.v AND i.flag='yes') ORDER BY o.id",
                vec![1, 4, 5, 6, 7],
            ),
            (
                "SELECT o.id FROM st_outer o WHERE EXISTS(SELECT 1 FROM st_inner i WHERE i.k=o.k AND i.v<>o.v AND i.n>o.n AND i.flag='yes') ORDER BY o.id",
                vec![2, 3],
            ),
        ] {
            reset_stats();
            let optimized = run(&mut session, sql).rows;
            assert_eq!(
                optimized,
                expected
                    .into_iter()
                    .map(|i| vec![Cell::Int(i)])
                    .collect::<Vec<_>>()
            );
            assert_eq!(snapshot_stats().subquery_inner_scans, 1, "{sql}");
            let scalar = {
                let _guard = with_knobs(ExecutionKnobs {
                    disable_batch_subquery: true,
                    ..Default::default()
                });
                run(&mut session, sql).rows
            };
            assert_eq!(optimized, scalar, "{sql}");
        }
        run(&mut session, "CREATE TABLE st_float_outer(k INT, v DOUBLE)");
        run(&mut session, "CREATE TABLE st_float_inner(k INT, v DOUBLE)");
        run(
            &mut session,
            "INSERT INTO st_float_outer VALUES(1,1.5),(2,2.5)",
        );
        run(
            &mut session,
            "INSERT INTO st_float_inner VALUES(1,2.5),(2,2.5)",
        );
        EXISTS_FILTER_BUILDS.with(|count| count.set(0));
        assert_eq!(run(&mut session, "SELECT o.k FROM st_float_outer o WHERE EXISTS(SELECT 1 FROM st_float_inner i WHERE i.k=o.k AND i.v<>o.v) ORDER BY o.k").rows, vec![vec![Cell::Int(1)]]);
        assert_eq!(EXISTS_FILTER_BUILDS.with(Counter::get), 0);
        for sql in [
            "CREATE TABLE st_unsigned_outer(seq INT, k BIGINT UNSIGNED, v BIGINT UNSIGNED)",
            "CREATE TABLE st_unsigned_inner(k BIGINT UNSIGNED, v BIGINT UNSIGNED)",
            "INSERT INTO st_unsigned_outer VALUES(1,18446744073709551615,18446744073709551615),(2,18446744073709551615,2),(3,18446744073709551615,NULL),(4,NULL,2),(5,5,7),(6,5,8)",
            "INSERT INTO st_unsigned_inner VALUES(18446744073709551615,18446744073709551615),(18446744073709551615,1),(5,7),(5,7)",
            "CREATE TABLE st_signed_outer(seq INT, k INT, v INT)",
            "CREATE TABLE st_signed_inner(k INT, v INT)",
            "INSERT INTO st_signed_outer VALUES(1,-1,-1),(2,-1,-2),(3,NULL,-2)",
            "INSERT INTO st_signed_inner VALUES(-1,-1),(-1,0)",
        ] {
            run(&mut session, sql);
        }
        for (sql, expected) in [
            (
                "SELECT o.seq FROM st_unsigned_outer o WHERE EXISTS(SELECT 1 FROM st_unsigned_inner i WHERE i.k=o.k AND i.v<>o.v) ORDER BY o.seq",
                vec![1, 2, 6],
            ),
            (
                "SELECT o.seq FROM st_signed_outer o WHERE EXISTS(SELECT 1 FROM st_signed_inner i WHERE i.k=o.k AND i.v<>o.v) ORDER BY o.seq",
                vec![1, 2],
            ),
        ] {
            EXISTS_FILTER_BUILDS.with(|count| count.set(0));
            let actual = run(&mut session, sql).rows;
            assert_eq!(
                actual,
                expected
                    .into_iter()
                    .map(|n| vec![Cell::Int(n)])
                    .collect::<Vec<_>>()
            );
            assert_eq!(EXISTS_FILTER_BUILDS.with(Counter::get), 1);
            let scalar = {
                let _guard = with_knobs(ExecutionKnobs {
                    disable_batch_subquery: true,
                    ..Default::default()
                });
                run(&mut session, sql).rows
            };
            assert_eq!(actual, scalar);
        }
        drop(session);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn grouped_batch_mark_preserves_nullable_and_correlated_membership() {
        let path = std::env::temp_dir().join(format!(
            "mors-batch-mark-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        let run = |session: &mut Session, sql: &str| {
            session
                .execute(sql, &[], false)
                .unwrap_or_else(|error| panic!("{sql}: {error:?}"))
        };
        for sql in [
            "CREATE TABLE bm_outer(seq INT, k INT, x INT, a INT, b INT)",
            "CREATE TABLE bm_inner(k INT, x INT, a INT, b INT)",
            "INSERT INTO bm_outer VALUES (1,1,10,5,5),(2,1,11,5,5),(3,1,99,5,5),(4,2,NULL,5,5),(5,3,NULL,5,5),(6,NULL,10,5,5),(7,4,10,5,5)",
            "INSERT INTO bm_inner VALUES (1,10,6,4),(1,10,6,4),(1,NULL,6,4),(1,11,6,6),(1,11,4,4),(2,7,6,4),(4,10,6,4),(NULL,10,6,4)",
            "CREATE TABLE bm_values(x INT)",
            "CREATE TABLE bm_join(seq INT)",
            "INSERT INTO bm_join VALUES(1),(2),(3),(4),(5),(6),(7)",
            "CREATE TABLE bm_wide(seq INT, k INT, x INT, a INT, b INT)",
            "INSERT INTO bm_wide SELECT seq,k,x,a,b FROM bm_outer",
            "INSERT INTO bm_wide SELECT result,100,100,5,5 FROM generate_series(101,200) g",
        ] {
            run(&mut session, sql);
        }
        let check = |session: &mut Session, sql: &str, expected: &[i64], batch: bool| {
            BATCH_MARK_TRACE.with(|trace| trace.set((0, 0)));
            let rows = run(session, sql).rows;
            assert_eq!(rows.len(), expected.len(), "{sql}: {rows:?}");
            for value in expected {
                assert!(
                    rows.contains(&vec![Cell::Int(*value), Cell::Int(1)]),
                    "{sql}: {rows:?}"
                );
            }
            let trace = BATCH_MARK_TRACE.with(Counter::get);
            assert_eq!(trace.0 > 0, batch, "{sql}: {trace:?}");
            println!("batch mark {trace:?}: {sql}");
        };
        let not_in = "SELECT o.seq,COUNT(*) FROM bm_outer o WHERE o.x NOT IN (SELECT v.x FROM bm_values v) GROUP BY o.seq";
        let in_sql = "SELECT o.seq,COUNT(*) FROM bm_outer o WHERE o.x IN (SELECT v.x FROM bm_values v) GROUP BY o.seq";
        check(&mut session, not_in, &[1, 2, 3, 4, 5, 6, 7], true); // NULL NOT IN empty is TRUE
        check(&mut session, in_sql, &[], true);
        run(&mut session, "INSERT INTO bm_values VALUES(10),(10),(NULL)");
        check(&mut session, not_in, &[], true);
        check(&mut session, in_sql, &[1, 6, 7], true);
        run(&mut session, "DELETE FROM bm_values WHERE x IS NULL");
        check(&mut session, not_in, &[2, 3], true);
        let corr_in = "SELECT o.seq,COUNT(*) FROM bm_outer o WHERE o.x IN (SELECT i.x FROM bm_inner i WHERE i.k=o.k AND i.a>o.a AND i.b<o.b) GROUP BY o.seq";
        let corr_not_in = "SELECT o.seq,COUNT(*) FROM bm_outer o WHERE o.x NOT IN (SELECT i.x FROM bm_inner i WHERE i.k=o.k AND i.a>o.a AND i.b<o.b) GROUP BY o.seq";
        check(&mut session, corr_in, &[1, 7], true);
        check(&mut session, corr_not_in, &[5, 6], true);
        let joined = "SELECT o.seq,COUNT(*) FROM bm_wide o JOIN bm_join j ON o.seq=j.seq WHERE o.x NOT IN (SELECT i.x FROM bm_inner i WHERE i.k=o.k AND i.a>o.a AND i.b<o.b) GROUP BY o.seq";
        check(&mut session, joined, &[5, 6], true);
        let composite = "SELECT o.seq,COUNT(*) FROM bm_outer o WHERE o.x IN (SELECT i.x FROM bm_inner i WHERE i.k=o.k AND i.a=o.a) GROUP BY o.seq";
        check(&mut session, composite, &[], true);
        // Expressions and OR remain on the existing row path.
        let unsupported = "SELECT o.seq,COUNT(*) FROM bm_outer o WHERE o.x+0 NOT IN (SELECT v.x FROM bm_values v) GROUP BY o.seq";
        check(&mut session, unsupported, &[2, 3], false);
        run(
            &mut session,
            "CREATE TABLE bm_unsigned(seq INT, x BIGINT UNSIGNED)",
        );
        run(
            &mut session,
            "INSERT INTO bm_unsigned VALUES(1,18446744073709551615),(2,10),(3,NULL)",
        );
        let unsigned = "SELECT o.seq,COUNT(*) FROM bm_unsigned o WHERE o.x NOT IN (SELECT v.x FROM bm_values v) GROUP BY o.seq";
        check(&mut session, unsigned, &[1], true);
        let limit = "SELECT o.seq,COUNT(*) FROM bm_outer o WHERE o.x NOT IN (SELECT i.x FROM bm_inner i WHERE i.k=o.k LIMIT 1) GROUP BY o.seq";
        check(&mut session, limit, &[2, 3, 5, 6], false);
        drop(session);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn paired_semi_anti_shares_scan_and_preserves_fallback() {
        use crate::exec_guard::{ExecutionKnobs, reset_stats, snapshot_stats, with_knobs};
        let path = std::env::temp_dir().join(format!(
            "mors-paired-semi-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        let run = |session: &mut Session, sql: &str| {
            session
                .execute(sql, &[], false)
                .unwrap_or_else(|error| panic!("{sql}: {error:?}"))
        };
        for sql in [
            "CREATE TABLE ps_outer(seq INT, k INT, v INT)",
            "CREATE TABLE ps_empty(seq INT, k INT, v INT)",
            "CREATE TABLE ps_inner(k INT, v INT, received DATE, committed DATE)",
            "CREATE TABLE ps_other(k INT, v INT, received DATE, committed DATE)",
            "INSERT INTO ps_outer VALUES (1,1,10),(2,1,10),(3,1,20),(4,2,10),(5,3,10),(6,4,10),(7,NULL,10),(8,1,NULL)",
            "INSERT INTO ps_inner VALUES (1,10,'2020-01-02','2020-01-01'),(1,20,'2020-01-01','2020-01-01'),(1,20,'2020-01-01','2020-01-01'),(2,20,'2020-01-02','2020-01-01'),(3,20,NULL,'2020-01-01'),(3,NULL,'2020-01-02','2020-01-01'),(4,10,'2020-01-02','2020-01-01'),(NULL,20,'2020-01-02','2020-01-01')",
            "INSERT INTO ps_other SELECT * FROM ps_inner",
        ] {
            run(&mut session, sql);
        }
        let sql = "SELECT o.k,COUNT(*) FROM ps_outer o WHERE EXISTS(SELECT 1 FROM ps_inner i WHERE i.k=o.k AND i.v<>o.v) AND NOT EXISTS(SELECT 1 FROM ps_inner j WHERE j.k=o.k AND j.v<>o.v AND j.received>j.committed) GROUP BY o.k";
        reset_stats();
        EXISTS_FILTER_BUILDS.with(|n| n.set(0));
        EXISTS_PAIR_INPUT_TRACKING.with(|n| n.set(true));
        EXISTS_FILTER_INPUT_ROWS.with(|counts| counts.borrow_mut().clear());
        let canonical = |mut rows: Vec<Row>| {
            rows.sort_by_key(|row| format!("{row:?}"));
            rows
        };
        let shared = canonical(run(&mut session, sql).rows);
        assert_eq!(shared.len(), 2);
        assert!(shared.contains(&vec![Cell::Int(1), Cell::Int(2)]));
        assert!(shared.contains(&vec![Cell::Int(3), Cell::Int(1)]));
        assert_eq!(snapshot_stats().subquery_inner_scans, 1);
        assert_eq!(EXISTS_FILTER_BUILDS.with(Counter::get), 2);
        let pair_counts = EXISTS_FILTER_INPUT_ROWS.with(|counts| counts.borrow().clone());
        assert_eq!(pair_counts, vec![(8, 4), (5, 3)]);
        EXISTS_PAIR_TEST_DISABLED.with(|n| n.set(true));
        reset_stats();
        EXISTS_FILTER_INPUT_ROWS.with(|counts| counts.borrow_mut().clear());
        let independent = canonical(run(&mut session, sql).rows);
        assert_eq!(snapshot_stats().subquery_inner_scans, 2);
        assert_eq!(
            EXISTS_FILTER_INPUT_ROWS.with(|counts| counts.borrow().clone()),
            pair_counts
        );
        EXISTS_PAIR_INPUT_TRACKING.with(|n| n.set(false));
        EXISTS_PAIR_TEST_DISABLED.with(|n| n.set(false));
        assert_eq!(shared, independent);
        reset_stats();
        assert_eq!(canonical(run(&mut session, sql).rows), shared);
        assert_eq!(snapshot_stats().subquery_inner_scans, 1);
        let guard = with_knobs(ExecutionKnobs {
            disable_batch_subquery: true,
            ..Default::default()
        });
        let fallback = canonical(run(&mut session, sql).rows);
        drop(guard);
        assert_eq!(shared, fallback);
        // The two maps exceed this budget even though the first fits alone.
        EXISTS_FILTER_TEST_BUDGET.with(|n| n.set(4 * 48));
        EXISTS_FILTER_BUILDS.with(|n| n.set(0));
        assert_eq!(canonical(run(&mut session, sql).rows), shared);
        assert_eq!(EXISTS_FILTER_BUILDS.with(Counter::get), 1);
        EXISTS_FILTER_TEST_BUDGET.with(|n| n.set(usize::MAX));
        reset_stats();
        assert!(
            run(&mut session, &sql.replace("ps_outer", "ps_empty"))
                .rows
                .is_empty()
        );
        assert_eq!(snapshot_stats().subquery_inner_scans, 0);
        reset_stats();
        let different_table = sql.replace("FROM ps_inner j", "FROM ps_other j");
        assert_eq!(canonical(run(&mut session, &different_table).rows), shared);
        assert_eq!(snapshot_stats().subquery_inner_scans, 2);
        reset_stats();
        let different_binding = sql.replace("j.v<>o.v", "j.v<>o.k");
        run(&mut session, &different_binding);
        assert_eq!(snapshot_stats().subquery_inner_scans, 2);
        EXISTS_FILTER_BUILDS.with(|n| n.set(0));
        EXISTS_PAIR_TEST_CANCEL.with(|n| n.set(true));
        let error = session.execute(sql, &[], false).unwrap_err();
        EXISTS_PAIR_TEST_CANCEL.with(|n| n.set(false));
        session
            .cancel
            .store(false, std::sync::atomic::Ordering::Release);
        assert_eq!(error.code, 1317);
        assert_eq!(EXISTS_FILTER_BUILDS.with(Counter::get), 0);
        drop(session);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn multi_source_grouped_scalar_build_and_fallback() {
        use crate::exec_guard::{ExecutionKnobs, reset_stats, snapshot_stats, with_knobs};
        let path = std::env::temp_dir().join(format!(
            "mors-multi-grouped-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        let run = |session: &mut Session, sql: &str| {
            session
                .execute(sql, &[], false)
                .unwrap_or_else(|error| panic!("{sql}: {error:?}"))
        };
        for sql in [
            "CREATE TABLE mg_outer(id INT,k DECIMAL(10,2))",
            "INSERT INTO mg_outer SELECT result,1 FROM generate_series(1,200,1) g",
            "INSERT INTO mg_outer VALUES(201,99),(202,NULL)",
            "CREATE TABLE mg_a(k INT,b INT,v INT)",
            "INSERT INTO mg_a VALUES(1,1,20),(1,2,10),(1,3,5)",
            "CREATE TABLE mg_b(id INT,c INT)",
            "INSERT INTO mg_b VALUES(1,1),(2,1),(3,2)",
            "CREATE TABLE mg_c(id INT,d INT)",
            "INSERT INTO mg_c VALUES(1,1),(2,2)",
            "CREATE TABLE mg_d(id INT,enabled INT,label VARCHAR(20))",
            "INSERT INTO mg_d VALUES(1,1,'allowed'),(2,0,'other')",
            "CREATE TABLE mg_decimal(k DECIMAL(10,2),b INT,v INT)",
            "INSERT INTO mg_decimal VALUES(1.00,1,20),(1.00,2,10)",
            "CREATE TABLE mg_big(id INT,k BIGINT)",
            "INSERT INTO mg_big VALUES(1,1),(2,99),(3,NULL)",
            "CREATE TABLE mg_overflow(k INT,b INT,v BIGINT)",
            "INSERT INTO mg_overflow VALUES(1,1,10),(2,1,9223372036854775807),(2,1,1)",
        ] {
            run(&mut session, sql);
        }
        let from = "mg_a a JOIN mg_b b ON a.b=b.id JOIN mg_c c ON b.c=c.id JOIN mg_d d ON c.d=d.id";
        for limit in [10, 200] {
            let sql = format!(
                "SELECT o.id,(SELECT MIN(a.v) FROM {from} WHERE d.enabled=1 AND d.label='allowed' AND a.k=o.k) FROM mg_outer o WHERE o.id<={limit} ORDER BY o.id"
            );
            reset_stats();
            let actual = run(&mut session, &sql).rows;
            assert_eq!(
                snapshot_stats().subquery_inner_scans,
                1,
                "outer rows: {limit}"
            );
            let guard = with_knobs(ExecutionKnobs {
                disable_batch_subquery: true,
                ..Default::default()
            });
            let fallback = run(&mut session, &sql).rows;
            drop(guard);
            assert_eq!(actual, fallback);
            assert_eq!(actual.len(), limit as usize);
            assert!(actual.iter().all(|row| row[1] == Cell::Int(10)));
        }
        for (from, limit) in [
            ("mg_a a,mg_b b,mg_c c,mg_d d", 10),
            ("mg_a a,mg_b b,mg_c c,mg_d d", 200),
            (
                "mg_a a CROSS JOIN mg_b b CROSS JOIN mg_c c CROSS JOIN mg_d d",
                10,
            ),
            (
                "mg_a a CROSS JOIN mg_b b CROSS JOIN mg_c c CROSS JOIN mg_d d",
                200,
            ),
        ] {
            let sql = format!(
                "SELECT o.id,(SELECT MIN(a.v) FROM {from} WHERE a.b=b.id AND b.c=c.id AND c.d=d.id AND d.enabled=1 AND a.k=o.k) FROM mg_outer o WHERE o.id<={limit} ORDER BY o.id"
            );
            reset_stats();
            let actual = run(&mut session, &sql).rows;
            assert_eq!(snapshot_stats().subquery_inner_scans, 1);
            assert_eq!(actual.len(), limit);
            assert!(actual.iter().all(|row| row[1] == Cell::Int(10)));
        }
        for aggregate in ["COUNT(a.v)", "SUM(a.v)", "AVG(a.v)", "0.5*SUM(a.v)"] {
            let sql = format!(
                "SELECT o.id,(SELECT {aggregate} FROM {from} WHERE d.enabled=1 AND a.k=o.k) FROM mg_outer o WHERE o.id>=200 ORDER BY o.id"
            );
            reset_stats();
            let actual = run(&mut session, &sql).rows;
            if aggregate == "COUNT(a.v)" {
                assert_eq!(snapshot_stats().subquery_inner_scans, 1, "{aggregate}");
            }
            let guard = with_knobs(ExecutionKnobs {
                disable_batch_subquery: true,
                ..Default::default()
            });
            let fallback = run(&mut session, &sql).rows;
            drop(guard);
            assert_eq!(actual, fallback, "{aggregate}");
            if aggregate == "COUNT(a.v)" {
                assert_eq!(actual[1][1], Cell::Int(0));
                assert_eq!(actual[2][1], Cell::Int(0));
            } else {
                assert_eq!(actual[1][1], Cell::Null);
                assert_eq!(actual[2][1], Cell::Null);
            }
        }
        let decimal = "SELECT o.id,(SELECT MIN(a.v) FROM mg_decimal a JOIN mg_b b ON a.b=b.id WHERE a.k=o.k) FROM mg_big o ORDER BY o.id";
        reset_stats();
        assert_eq!(
            run(&mut session, decimal).rows,
            vec![
                vec![Cell::Int(1), Cell::Int(10)],
                vec![Cell::Int(2), Cell::Null],
                vec![Cell::Int(3), Cell::Null],
            ]
        );
        assert_eq!(snapshot_stats().subquery_inner_scans, 1);
        let overflow = "SELECT (SELECT SUM(a.v) FROM mg_overflow a JOIN mg_b b ON a.b=b.id WHERE a.k=o.k) FROM mg_big o WHERE o.id=1";
        assert_eq!(run(&mut session, overflow).rows, vec![vec![Cell::Int(10)]]);
        let count = format!(
            "SELECT o.id,(SELECT COUNT(*) FROM {from} WHERE d.enabled=1 AND a.k=o.k) FROM mg_outer o WHERE o.id>=200 ORDER BY o.id"
        );
        reset_stats();
        assert_eq!(
            run(&mut session, &count).rows,
            vec![
                vec![Cell::Int(200), Cell::Int(2)],
                vec![Cell::Int(201), Cell::Int(0)],
                vec![Cell::Int(202), Cell::Int(0)],
            ]
        );
        assert_eq!(snapshot_stats().subquery_inner_scans, 1);
        GROUPED_MULTI_TEST_BUDGET.with(|limit| limit.set(0));
        let fallback = run(&mut session, &count).rows;
        GROUPED_MULTI_TEST_BUDGET.with(|limit| limit.set(usize::MAX));
        assert_eq!(
            fallback,
            vec![
                vec![Cell::Int(200), Cell::Int(2)],
                vec![Cell::Int(201), Cell::Int(0)],
                vec![Cell::Int(202), Cell::Int(0)],
            ]
        );
        GROUPED_MULTI_TEST_CANCEL.with(|cancel| cancel.set(true));
        assert_eq!(session.execute(&count, &[], false).unwrap_err().code, 1317);
        GROUPED_MULTI_TEST_CANCEL.with(|cancel| cancel.set(false));
        session
            .cancel
            .store(false, std::sync::atomic::Ordering::Release);
        for sql in [
            "CREATE TABLE mg_limit_a(k INT)",
            "INSERT INTO mg_limit_a VALUES(1)",
            "INSERT INTO mg_limit_a SELECT 2 FROM generate_series(1,1001,1) g",
            "CREATE TABLE mg_limit_b(k BIGINT UNSIGNED)",
            "INSERT INTO mg_limit_b VALUES(1)",
            "INSERT INTO mg_limit_b SELECT 2 FROM generate_series(1,1001,1) g",
        ] {
            run(&mut session, sql);
        }
        let limit_sql = "SELECT (SELECT COUNT(*) FROM mg_limit_a a JOIN mg_limit_b b ON a.k=b.k WHERE a.k=o.k) FROM mg_big o WHERE o.id<=2 ORDER BY o.id";
        reset_stats();
        GROUPED_MULTI_LIMIT_FALLBACKS.with(|counts| counts.set((0, 0)));
        assert_eq!(
            run(&mut session, limit_sql).rows,
            vec![vec![Cell::Int(1)], vec![Cell::Int(0)]]
        );
        assert!(
            snapshot_stats().subquery_inner_scans >= 2,
            "candidate must build and then fall back: {:?}",
            snapshot_stats()
        );
        assert_eq!(GROUPED_MULTI_LIMIT_FALLBACKS.with(Counter::get), (1, 0));
        drop(session);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn multi_source_grouped_spill_budget_falls_back() {
        use crate::exec_guard::{reset_stats, snapshot_stats};
        let path = std::env::temp_dir().join(format!(
            "mors-multi-grouped-spill-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        let run = |session: &mut Session, sql: &str| {
            session
                .execute(sql, &[], false)
                .unwrap_or_else(|error| panic!("{sql}: {error:?}"))
        };
        run(&mut session, "CREATE TABLE spill_outer(k INT)");
        run(&mut session, "INSERT INTO spill_outer VALUES(1)");
        run(&mut session, "CREATE TABLE spill_a(k INT, v VARCHAR(9000))");
        run(&mut session, "CREATE TABLE spill_b(k INT)");
        let value = "x".repeat(8192);
        run(
            &mut session,
            &format!("INSERT INTO spill_a SELECT result,'{value}' FROM generate_series(1,700,1) g"),
        );
        run(
            &mut session,
            "INSERT INTO spill_b SELECT result FROM generate_series(1,700,1) g",
        );
        crate::aggregate::external::TEST_SPILL_LIMIT.with(|limit| limit.set(8192));
        GROUPED_MULTI_LIMIT_FALLBACKS.with(|counts| counts.set((0, 0)));
        reset_stats();
        let rows = run(&mut session, "SELECT (SELECT MIN(a.v) FROM spill_a a JOIN spill_b b ON a.k=b.k WHERE a.k=o.k) FROM spill_outer o").rows;
        crate::aggregate::external::TEST_SPILL_LIMIT.with(|limit| limit.set(usize::MAX));
        assert_eq!(rows, vec![vec![Cell::Text(value)]]);
        assert_eq!(GROUPED_MULTI_LIMIT_FALLBACKS.with(Counter::get), (0, 1));
        assert!(snapshot_stats().subquery_inner_scans >= 2);
        drop(session);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn grouped_batch_semi_anti_and_row_fallback() {
        let path = std::env::temp_dir().join(format!(
            "mors-batch-semi-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        let run = |session: &mut Session, sql: &str| {
            session
                .execute(sql, &[], false)
                .unwrap_or_else(|error| panic!("{sql}: {error:?}"))
        };
        for sql in [
            "CREATE TABLE bs_outer(seq INT, k INT, v INT)",
            "CREATE TABLE bs_inner(k INT, v INT)",
            "INSERT INTO bs_outer VALUES(1,1,10),(2,1,20),(3,1,NULL),(4,2,10),(5,NULL,10),(6,3,1)",
            "INSERT INTO bs_inner VALUES(1,10),(1,10),(1,30),(2,NULL),(NULL,10)",
        ] {
            run(&mut session, sql);
        }
        let cases = [
            (
                "SELECT o.k,COUNT(*) FROM bs_outer o WHERE EXISTS(SELECT 1 FROM bs_inner i WHERE i.k=o.k) GROUP BY o.k",
                vec![
                    vec![Cell::Int(1), Cell::Int(3)],
                    vec![Cell::Int(2), Cell::Int(1)],
                ],
            ),
            (
                "SELECT o.k,COUNT(*) FROM bs_outer o WHERE NOT EXISTS(SELECT 1 FROM bs_inner i WHERE i.k=o.k) GROUP BY o.k",
                vec![
                    vec![Cell::Null, Cell::Int(1)],
                    vec![Cell::Int(3), Cell::Int(1)],
                ],
            ),
            (
                "SELECT o.k,COUNT(*) FROM bs_outer o WHERE EXISTS(SELECT 1 FROM bs_inner i WHERE i.k=o.k AND i.v<>o.v) GROUP BY o.k",
                vec![vec![Cell::Int(1), Cell::Int(2)]],
            ),
            (
                "SELECT o.k,COUNT(*) FROM bs_outer o WHERE EXISTS(SELECT 1 FROM bs_inner i WHERE i.k=o.k AND i.v=o.v) GROUP BY o.k",
                vec![vec![Cell::Int(1), Cell::Int(1)]],
            ),
            (
                "SELECT o.k,COUNT(*) FROM bs_outer o WHERE NOT EXISTS(SELECT 1 FROM bs_inner i WHERE i.k=o.k AND i.v=o.v) GROUP BY o.k",
                vec![
                    vec![Cell::Int(1), Cell::Int(2)],
                    vec![Cell::Int(2), Cell::Int(1)],
                    vec![Cell::Null, Cell::Int(1)],
                    vec![Cell::Int(3), Cell::Int(1)],
                ],
            ),
        ];
        for (sql, expected) in cases {
            BATCH_EXISTS_TRACE.with(|trace| trace.set((0, 0)));
            let actual = run(&mut session, sql).rows;
            assert_eq!(actual.len(), expected.len(), "{sql}: {actual:?}");
            for row in &expected {
                assert!(actual.contains(row), "{sql}: {actual:?}");
            }
            let trace = BATCH_EXISTS_TRACE.with(Counter::get);
            assert!(
                trace.0 > 0 && trace.1 >= 6,
                "batch semi probe absent: {sql}: {trace:?}"
            );
            println!("batch exists probe {trace:?}: {sql}");
            EXISTS_FILTER_TEST_BUDGET.with(|budget| budget.set(0));
            BATCH_EXISTS_TRACE.with(|trace| trace.set((0, 0)));
            let fallback = run(&mut session, sql).rows;
            EXISTS_FILTER_TEST_BUDGET.with(|budget| budget.set(usize::MAX));
            assert_eq!(fallback.len(), expected.len(), "{sql}: {fallback:?}");
            for row in &expected {
                assert!(fallback.contains(row), "{sql}: {fallback:?}");
            }
            assert_eq!(BATCH_EXISTS_TRACE.with(Counter::get), (0, 0));
        }
        // NOT IN remains a nullable MARK operation and must not use EXISTS.
        BATCH_EXISTS_TRACE.with(|trace| trace.set((0, 0)));
        assert!(run(&mut session, "SELECT o.k,COUNT(*) FROM bs_outer o WHERE o.k NOT IN (SELECT i.k FROM bs_inner i) GROUP BY o.k").rows.is_empty());
        assert_eq!(BATCH_EXISTS_TRACE.with(Counter::get), (0, 0));
        drop(session);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn correlated_in_builds_once_with_nullable_mark_and_same_row_residuals() {
        let path = std::env::temp_dir().join(format!(
            "mors-corr-in-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        let run = |session: &mut Session, sql: &str| {
            session
                .execute(sql, &[], false)
                .unwrap_or_else(|error| panic!("{sql}: {error:?}"))
        };
        for sql in [
            "CREATE TABLE ci_outer(seq INT, k INT, x INT, a INT, b INT)",
            "CREATE TABLE ci_inner(k INT, x INT, a INT, b INT)",
            "INSERT INTO ci_outer VALUES (1,1,10,5,5),(2,1,11,5,5),(3,1,99,5,5),(4,2,NULL,5,5),(5,3,NULL,5,5),(6,NULL,10,5,5),(7,4,10,5,5)",
            "INSERT INTO ci_inner VALUES (1,10,6,4),(1,10,6,4),(1,NULL,6,4),(1,11,6,6),(1,11,4,4),(2,7,6,4),(4,10,6,4),(NULL,10,6,4)",
        ] {
            run(&mut session, sql);
        }
        let query = "SELECT o.seq, o.x IN (SELECT i.x FROM ci_inner i WHERE i.k=o.k AND i.a>o.a AND i.b<o.b), o.x NOT IN (SELECT i.x FROM ci_inner i WHERE i.k=o.k AND i.a>o.a AND i.b<o.b) FROM ci_outer o ORDER BY o.seq";
        let expected = vec![
            vec![Cell::Int(1), Cell::Int(1), Cell::Int(0)],
            vec![Cell::Int(2), Cell::Null, Cell::Null],
            vec![Cell::Int(3), Cell::Null, Cell::Null],
            vec![Cell::Int(4), Cell::Null, Cell::Null],
            vec![Cell::Int(5), Cell::Int(0), Cell::Int(1)],
            vec![Cell::Int(6), Cell::Int(0), Cell::Int(1)],
            vec![Cell::Int(7), Cell::Int(1), Cell::Int(0)],
        ];
        IN_FILTER_BUILDS.with(|n| n.set(0));
        assert_eq!(run(&mut session, query).rows, expected);
        assert_eq!(IN_FILTER_BUILDS.with(Counter::get), 1);
        println!("correlated IN/NOT IN: seven outer rows, one group build");
        let filtered = "SELECT o.seq FROM ci_outer o WHERE o.x IN (SELECT i.x FROM ci_inner i WHERE i.k=o.k AND i.a>o.a AND i.b<o.b) ORDER BY o.seq";
        IN_FILTER_BUILDS.with(|n| n.set(0));
        assert_eq!(
            run(&mut session, filtered).rows,
            vec![vec![Cell::Int(1)], vec![Cell::Int(7)]]
        );
        assert_eq!(IN_FILTER_BUILDS.with(Counter::get), 1);
        EXISTS_FILTER_TEST_BUDGET.with(|n| n.set(0));
        IN_FILTER_BUILDS.with(|n| n.set(0));
        assert_eq!(run(&mut session, query).rows, expected);
        assert_eq!(IN_FILTER_BUILDS.with(Counter::get), 0);
        EXISTS_FILTER_TEST_BUDGET.with(|n| n.set(usize::MAX));
        run(&mut session, "BEGIN");
        run(&mut session, "INSERT INTO ci_inner VALUES(1,11,6,4)");
        IN_FILTER_BUILDS.with(|n| n.set(0));
        assert_eq!(
            run(&mut session, query).rows[1],
            vec![Cell::Int(2), Cell::Int(1), Cell::Int(0)]
        );
        assert_eq!(IN_FILTER_BUILDS.with(Counter::get), 0);
        run(&mut session, "ROLLBACK");
        assert_eq!(run(&mut session, query).rows, expected);
        run(
            &mut session,
            "CREATE VIEW ci_view AS SELECT k,x,a,b FROM ci_inner",
        );
        IN_FILTER_BUILDS.with(|n| n.set(0));
        assert_eq!(run(&mut session, "SELECT o.seq FROM ci_outer o WHERE o.x IN (SELECT i.x FROM ci_view i WHERE i.k=o.k AND i.a>o.a AND i.b<o.b) ORDER BY o.seq").rows, vec![vec![Cell::Int(1)], vec![Cell::Int(7)]]);
        assert_eq!(IN_FILTER_BUILDS.with(Counter::get), 0);
        IN_FILTER_BUILDS.with(|n| n.set(0));
        assert!(run(&mut session, "SELECT o.seq FROM ci_outer o WHERE o.x IN (SELECT i.x FROM ci_inner i WHERE i.k=o.k LIMIT 0)").rows.is_empty());
        assert_eq!(IN_FILTER_BUILDS.with(Counter::get), 0);
        IN_FILTER_BUILDS.with(|n| n.set(0));
        assert_eq!(run(&mut session, "SELECT o.seq FROM ci_outer o WHERE o.x IN (SELECT o.x FROM ci_inner o WHERE o.k=o.k) ORDER BY o.seq").rows, vec![vec![Cell::Int(1)],vec![Cell::Int(2)],vec![Cell::Int(6)],vec![Cell::Int(7)]]);
        assert_eq!(IN_FILTER_BUILDS.with(Counter::get), 0);
        run(&mut session, "INSERT INTO ci_inner VALUES(1,99,5,2)");
        let composite = "SELECT o.seq FROM ci_outer o WHERE o.x IN (SELECT i.x FROM ci_inner i WHERE i.k=o.k AND i.a=o.a) ORDER BY o.seq";
        IN_FILTER_BUILDS.with(|n| n.set(0));
        assert_eq!(run(&mut session, composite).rows, vec![vec![Cell::Int(3)]]);
        assert_eq!(IN_FILTER_BUILDS.with(Counter::get), 1);
        drop(session);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }

    // Run explicitly with MO_Q21_FILE pointing at the unmodified upstream SQL.
    #[test]
    #[ignore = "requires the fixed MO Q21 source file"]
    fn official_q21_executes_both_correlated_groups() {
        let path = std::env::temp_dir().join(format!(
            "mors-q21-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        let run = |session: &mut Session, sql: &str| {
            session
                .execute(sql, &[], false)
                .unwrap_or_else(|error| panic!("{sql}: {error:?}"))
        };
        for sql in [
            "CREATE DATABASE tpch",
            "USE tpch",
            "CREATE TABLE supplier(s_suppkey INT, s_name VARCHAR(50), s_nationkey INT)",
            "CREATE TABLE nation(n_nationkey INT, n_name VARCHAR(50))",
            "CREATE TABLE orders(o_orderkey INT, o_orderstatus VARCHAR(1))",
            "CREATE TABLE lineitem(l_orderkey INT, l_suppkey INT, l_receiptdate DATE, l_commitdate DATE)",
            "INSERT INTO supplier VALUES(1,'Supplier A',1),(2,'Supplier B',1)",
            "INSERT INTO nation VALUES(1,'BRAZIL')",
            "INSERT INTO orders VALUES(1,'F')",
            "INSERT INTO lineitem VALUES(1,1,'2020-01-02','2020-01-01'),(1,2,'2020-01-01','2020-01-02')",
        ] {
            run(&mut session, sql);
        }
        let file =
            std::env::var_os("MO_Q21_FILE").expect("set MO_Q21_FILE to the fixed upstream q21.sql");
        let sql = std::fs::read_to_string(file).unwrap();
        let (use_database, query) = sql.split_once(';').expect("Q21 starts with USE");
        run(&mut session, use_database);
        EXISTS_FILTER_BUILDS.with(|count| count.set(0));
        BATCH_EXISTS_TRACE.with(|trace| trace.set((0, 0)));
        assert_eq!(
            run(&mut session, query).rows,
            vec![vec![Cell::Text("Supplier A".into()), Cell::Int(1)]]
        );
        let builds = EXISTS_FILTER_BUILDS.with(Counter::get);
        assert_eq!(builds, 2);
        let trace = BATCH_EXISTS_TRACE.with(Counter::get);
        assert_eq!(trace, (2, 2));
        println!("original Q21: rows=1, exists_filter_builds={builds}, batch_exists={trace:?}");
        drop(session);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn where_exists_builds_once_and_preserves_results() {
        let path = std::env::temp_dir().join(format!(
            "mors-semi-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        let run = |session: &mut Session, sql: &str| {
            session
                .execute(sql, &[], false)
                .unwrap_or_else(|error| panic!("{sql}: {error:?}"))
        };
        for sql in [
            "CREATE TABLE semi_outer(seq INT, k INT)",
            "CREATE TABLE semi_inner(k INT, flag INT)",
            "INSERT INTO semi_outer VALUES(1,1),(2,1),(3,2),(4,3),(5,NULL)",
            "INSERT INTO semi_inner VALUES(1,1),(1,1),(2,0),(NULL,1)",
        ] {
            run(&mut session, sql);
        }
        let check = |session: &mut Session, sql: &str, expected: Vec<Row>, builds| {
            EXISTS_FILTER_BUILDS.with(|count| count.set(0));
            assert_eq!(run(session, sql).rows, expected, "{sql}");
            let count = EXISTS_FILTER_BUILDS.with(Counter::get);
            assert_eq!(count, builds, "{sql}");
            println!("{sql}: builds={count}");
        };
        check(
            &mut session,
            "SELECT o.seq FROM semi_outer o WHERE o.seq>0 AND EXISTS(SELECT 1 FROM semi_inner i WHERE i.k=o.k AND i.flag=1) ORDER BY o.seq",
            vec![vec![Cell::Int(1)], vec![Cell::Int(2)]],
            1,
        );
        check(
            &mut session,
            "SELECT o.seq FROM semi_outer o WHERE NOT EXISTS(SELECT 1 FROM semi_inner i WHERE i.k=o.k AND i.flag=1) ORDER BY o.seq",
            vec![vec![Cell::Int(3)], vec![Cell::Int(4)], vec![Cell::Int(5)]],
            1,
        );
        check(
            &mut session,
            "SELECT o.seq FROM semi_outer o WHERE EXISTS(SELECT * FROM semi_inner i WHERE o.k=i.k AND i.flag=1) ORDER BY o.seq",
            vec![vec![Cell::Int(1)], vec![Cell::Int(2)]],
            1,
        );
        check(
            &mut session,
            "SELECT o.seq FROM semi_outer o WHERE o.seq=1 OR EXISTS(SELECT 1 FROM semi_inner i WHERE i.k=o.k AND i.flag=1) ORDER BY o.seq",
            vec![vec![Cell::Int(1)], vec![Cell::Int(2)]],
            1,
        );
        check(
            &mut session,
            "SELECT o.seq FROM semi_outer o WHERE EXISTS(SELECT 1 FROM semi_inner i WHERE i.k=o.k AND i.flag=1 LIMIT 1) ORDER BY o.seq",
            vec![vec![Cell::Int(1)], vec![Cell::Int(2)]],
            0,
        );
        run(&mut session, "CREATE TABLE semi_extra(seq INT)");
        run(&mut session, "INSERT INTO semi_extra VALUES(1),(2)");
        check(
            &mut session,
            "SELECT o.seq FROM semi_outer o JOIN semi_extra e ON e.seq=o.seq WHERE EXISTS(SELECT 1 FROM semi_inner i WHERE i.k=o.k AND i.flag=1) ORDER BY o.seq",
            vec![vec![Cell::Int(1)], vec![Cell::Int(2)]],
            1,
        );
        for sql in [
            "CREATE TABLE group_outer(seq INT, k INT, v INT)",
            "CREATE TABLE group_inner(k INT, v INT, received DATE, committed DATE)",
            "INSERT INTO group_outer VALUES(1,1,10),(2,1,20),(3,1,NULL),(4,2,10),(5,NULL,10)",
            "INSERT INTO group_inner VALUES(1,10,'2020-01-02','2020-01-01'),(1,10,'2020-01-02','2020-01-01'),(1,20,'2020-01-01','2020-01-02'),(2,NULL,'2020-01-02','2020-01-01'),(NULL,20,'2020-01-02','2020-01-01')",
        ] {
            run(&mut session, sql);
        }
        check(
            &mut session,
            "SELECT o.seq FROM group_outer o WHERE EXISTS(SELECT 1 FROM group_inner i WHERE i.k=o.k AND i.v<>o.v AND i.received>i.committed) ORDER BY o.seq",
            vec![vec![Cell::Int(2)]],
            1,
        );
        check(
            &mut session,
            "SELECT o.seq FROM group_outer o WHERE NOT EXISTS(SELECT 1 FROM group_inner i WHERE i.k=o.k AND i.v<>o.v AND i.received>i.committed) ORDER BY o.seq",
            vec![
                vec![Cell::Int(1)],
                vec![Cell::Int(3)],
                vec![Cell::Int(4)],
                vec![Cell::Int(5)],
            ],
            1,
        );
        check(
            &mut session,
            "SELECT o.seq FROM group_outer o WHERE EXISTS(SELECT 1 FROM group_inner i WHERE i.k=o.k AND i.v=o.v) ORDER BY o.seq",
            vec![vec![Cell::Int(1)], vec![Cell::Int(2)]],
            1,
        );
        check(
            &mut session,
            "SELECT o.k, COUNT(*) FROM group_outer o JOIN semi_extra e ON e.seq=o.seq WHERE EXISTS(SELECT 1 FROM group_inner i WHERE i.k=o.k AND i.v<>o.v) AND NOT EXISTS(SELECT 1 FROM group_inner j WHERE j.k=o.k AND j.v<>o.v AND j.received>j.committed) GROUP BY o.k",
            vec![vec![Cell::Int(1), Cell::Int(1)]],
            2,
        );
        run(&mut session, "DELETE FROM group_inner");
        check(
            &mut session,
            "SELECT o.seq FROM group_outer o WHERE NOT EXISTS(SELECT 1 FROM group_inner i WHERE i.k=o.k AND i.v<>o.v) ORDER BY o.seq",
            (1..=5).map(|n| vec![Cell::Int(n)]).collect(),
            1,
        );
        check(
            &mut session,
            "SELECT o.seq FROM semi_outer o WHERE o.k NOT IN (SELECT i.k FROM semi_inner i WHERE i.flag=1) ORDER BY o.seq",
            vec![],
            0,
        );
        for sql in [
            "CREATE TABLE semi_unsigned_outer(k INT UNSIGNED)",
            "CREATE TABLE semi_unsigned_inner(k BIGINT UNSIGNED)",
            "INSERT INTO semi_unsigned_outer VALUES(1),(2)",
            "INSERT INTO semi_unsigned_inner VALUES(1)",
        ] {
            run(&mut session, sql);
        }
        check(
            &mut session,
            "SELECT o.k FROM semi_unsigned_outer o WHERE EXISTS(SELECT 1 FROM semi_unsigned_inner i WHERE i.k=o.k)",
            vec![vec![Cell::Int(1)]],
            0,
        );
        EXISTS_FILTER_TEST_BUDGET.with(|budget| budget.set(0));
        check(
            &mut session,
            "SELECT o.seq FROM semi_outer o WHERE EXISTS(SELECT 1 FROM semi_inner i WHERE i.k=o.k AND i.flag=1) ORDER BY o.seq",
            vec![vec![Cell::Int(1)], vec![Cell::Int(2)]],
            0,
        );
        EXISTS_FILTER_TEST_BUDGET.with(|budget| budget.set(usize::MAX));
        run(&mut session, "DELETE FROM semi_inner WHERE k IS NOT NULL");
        check(
            &mut session,
            "SELECT o.seq FROM semi_outer o WHERE NOT EXISTS(SELECT 1 FROM semi_inner i WHERE i.k=o.k) ORDER BY o.seq",
            (1..=5).map(|n| vec![Cell::Int(n)]).collect(),
            1,
        );
        drop(session);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }
}
