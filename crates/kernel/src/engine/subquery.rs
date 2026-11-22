//! Bounded correlated and independent subqueries in the caller's transaction view.
use super::*;
use crate::aggregate::Key;
use crate::context::{OuterColumn, OuterScope, RelationStatistics, Subqueries};
use crate::types::{Cell, Row, Schema, bad};
use sqlparser::ast::{
    BinaryOperator, Expr, Function, FunctionArg, FunctionArgExpr, FunctionArgumentList,
    FunctionArguments, GroupByExpr, Ident, ObjectName, Query, SelectItem, SetExpr, TableFactor,
    Value, Visit, Visitor,
};
use std::{
    any::Any, cell::Cell as Counter, cmp::Ordering, collections::HashMap, ops::ControlFlow, rc::Rc,
};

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
            | (Self::Time, Cell::Time(_)) => crate::aggregate::key(value).ok(),
            _ => None,
        }
    }
}

enum InIndex {
    Scalar(ScalarInIndex),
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
    Generic(Vec<Row>),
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
        GroupedRows::Generic(rows) => rows[row][column].clone(),
    }
}

struct GroupedCache {
    exists_only: bool,
    plan: Option<Rc<Grouped>>,
}

struct Entry {
    query: Query,
    schema: Rc<Schema>,
    correlated: bool,
    rows: Option<Rc<Vec<Row>>>,
    exists: Option<bool>,
    membership: Option<Membership>,
    grouped: Option<GroupedCache>,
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

fn correlation_filter(
    expressions: &[Expr],
    outer: Option<&OuterScope<'_>>,
) -> Result<Option<Query>> {
    let mut selected: Option<&Rc<Query>> = None;
    for expression in expressions {
        let Some(reference) = crate::bind::outer_reference(expression, outer)? else {
            return Ok(None);
        };
        let Some(filter) = reference.correlation_filter() else {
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
        let ordering = crate::aggregate::key(&left[index])
            .unwrap()
            .cmp(&crate::aggregate::key(&right[index]).unwrap());
        if ordering.is_ne() {
            return ordering;
        }
    }
    Ordering::Equal
}

fn compare_group_probe(row: &Row, probe: &[Key]) -> Ordering {
    for (cell, key) in row.iter().zip(probe) {
        let ordering = crate::aggregate::key(cell).unwrap().cmp(key);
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

pub(super) struct Execution<'a, 'v> {
    session: &'a Session,
    view: &'a View<'v>,
    entries: RefCell<Vec<Entry>>,
    depth: Counter<usize>,
    bytes: Counter<usize>,
    hash_bytes: Counter<usize>,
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
            entries: RefCell::new(Vec::new()),
            depth: Counter::new(0),
            bytes: Counter::new(0),
            hash_bytes: Counter::new(0),
            comparisons: Counter::new(0),
            relation_stats: RefCell::new(HashMap::new()),
            scan_rows: RefCell::new(HashMap::new()),
        }
    }

    fn enter(&self) -> Result<Depth<'_>> {
        check_cancel(&self.session.cancel)?;
        if self.depth.get() >= 8 {
            return Err(Error::resource("more than 8 nested subqueries"));
        }
        self.depth.set(self.depth.get() + 1);
        Ok(Depth(&self.depth))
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
        let (reply, schema) =
            derived_query::select(self.session, query, self.view, context, prepare)?;
        Ok((reply, schema, correlated.get()))
    }

    fn prepare_shared(
        &self,
        query: &Query,
        caller: EvalContext<'_>,
        source: Option<&Schema>,
    ) -> Result<(Rc<Schema>, bool)> {
        if let Some((schema, correlated)) = self
            .entries
            .borrow()
            .iter()
            .find(|entry| &entry.query == query)
            .map(|entry| (entry.schema.clone(), entry.correlated))
        {
            // Correlation changes row values, not the prepared output schema.
            // Execution still rechecks the actual schema for every outer row.
            return Ok((schema, correlated));
        }
        let (_, schema, correlated) = self.execute(query, true, false, caller, source, None)?;
        let schema = Rc::new(schema);
        let mut entries = self.entries.borrow_mut();
        if let Some(entry) = entries.iter_mut().find(|entry| &entry.query == query) {
            entry.schema = schema.clone();
            entry.correlated = correlated;
            if correlated {
                entry.rows = None;
                entry.exists = None;
                entry.membership = None;
            }
        } else {
            if entries.len() >= 32 {
                return Err(Error::resource("more than 32 independent subqueries"));
            }
            entries.push(Entry {
                query: query.clone(),
                schema: schema.clone(),
                correlated,
                rows: None,
                exists: None,
                membership: None,
                grouped: None,
            });
        }
        Ok((schema, correlated))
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

    fn build_grouped(
        &self,
        query: &Query,
        exists_only: bool,
        caller: EvalContext<'_>,
        source: Option<&Schema>,
        expected: &Schema,
        row: &[Cell],
    ) -> Result<Option<Grouped>> {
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
        let local_schema = self.view.schema(&crate::schema::table_name(
            crate::sql::relation(&select.from[0])?,
            caller.database,
        )?)?;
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
                let left_dependencies = dependencies(left, &local_schema, &local_columns, context)?;
                let right_dependencies =
                    dependencies(right, &local_schema, &local_columns, context)?;
                let pair = match (left_dependencies, right_dependencies) {
                    ((false, true), (true, false)) => Some((right, left)),
                    ((true, false), (false, true)) => Some((left, right)),
                    _ => None,
                };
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
        if inequality.is_some()
            && crate::expr::primary_key_prefix(
                select.selection.as_ref(),
                &local_schema,
                local_context,
            )
            .is_some()
        {
            return Ok(None);
        }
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
        if let Some(filter) = correlation_filter(&outer_expressions, context.outer)? {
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
        let independent = EvalContext {
            outer: None,
            scope_columns: None,
            exists_only: false,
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
        let mut sink = |row: Row| {
            rows.push(row);
            Ok(true)
        };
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
                crate::aggregate::key(cell)?;
            }
        }
        let integer_keys = rows.iter().all(|row| {
            row[..key_width]
                .iter()
                .all(|cell| matches!(cell, Cell::Int(_)))
        });
        let rows = if integer_keys {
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
                GroupedRows::Generic(rows) => {
                    let probe = values
                        .iter()
                        .map(crate::aggregate::key)
                        .collect::<Result<Vec<_>>>()?;
                    rows.binary_search_by(|row| compare_group_probe(row, &probe))
                        .ok()
                }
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
        {
            let entries = self.entries.borrow();
            let entry = entries.iter().find(|entry| &entry.query == query).unwrap();
            if let Some(cache) = &entry.grouped {
                if cache.exists_only != exists_only {
                    return Ok(None);
                }
                return cache
                    .plan
                    .as_ref()
                    .map(|grouped| Self::lookup_grouped(grouped, exists_only, caller, source, row))
                    .transpose();
            }
        }
        let grouped = self
            .build_grouped(query, exists_only, caller, source, expected, row)?
            .map(Rc::new);
        self.entries
            .borrow_mut()
            .iter_mut()
            .find(|entry| &entry.query == query)
            .unwrap()
            .grouped = Some(GroupedCache {
            exists_only,
            plan: grouped.clone(),
        });
        grouped
            .as_ref()
            .map(|grouped| Self::lookup_grouped(grouped, exists_only, caller, source, row))
            .transpose()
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
                .find(|entry| &entry.query == query)
                .and_then(|entry| entry.rows.clone())
        {
            return Ok((rows, false));
        }
        if correlated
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
            return Err(storage("subquery schema changed during execution"));
        }
        self.charge_rows(&reply.rows)?;
        let rows = Rc::new(reply.rows);
        let mut entries = self.entries.borrow_mut();
        let entry = entries
            .iter_mut()
            .find(|entry| &entry.query == query)
            .unwrap();
        if correlated {
            entry.correlated = true;
            entry.rows = None;
            entry.exists = None;
            entry.membership = None;
        } else if !exists_only {
            entry.rows = Some(rows.clone());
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
        if !correlated
            && let Some(membership) = self
                .entries
                .borrow()
                .iter()
                .find(|entry| &entry.query == query)
                .and_then(|entry| entry.membership.clone())
        {
            return Ok((rows, membership, correlated));
        }
        let membership = self.build_membership(&rows)?;
        if !correlated {
            let mut entries = self.entries.borrow_mut();
            let entry = entries
                .iter_mut()
                .find(|entry| &entry.query == query)
                .unwrap();
            entry.membership = Some(membership.clone());
        }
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
        if matches!(self.view, View::Read(..))
            && let Some(stats) = self.relation_stats.borrow().get(&name)
        {
            return Ok(*stats);
        }
        self.view.schema(&name)?;
        let stats =
            self.view
                .scan_stats(&name, &self.session.cancel, crate::storage::STATS_SCAN_ROWS)?;
        if matches!(self.view, View::Read(..)) {
            self.relation_stats.borrow_mut().insert(name, stats);
        }
        Ok(stats)
    }
}

impl Subqueries for Execution<'_, '_> {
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
        self.materialized(query, false, context, source, row)
            .map(|(rows, _)| rows)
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
        let (rows, membership, correlated) = self.membership(query, context, source, row)?;
        Ok((!correlated).then(|| Rc::new(PreparedIn { rows, membership }) as Rc<dyn Any>))
    }

    fn probe_in_subquery(
        &self,
        prepared: &dyn Any,
        values: &[Cell],
        negated: bool,
    ) -> Result<Cell> {
        let prepared = prepared
            .downcast_ref::<PreparedIn>()
            .ok_or_else(|| bad("invalid prepared IN subquery"))?;
        self.probe_membership(&prepared.rows, &prepared.membership, values, negated)
    }

    fn exists(
        &self,
        query: &Query,
        context: EvalContext<'_>,
        source: Option<&Schema>,
        row: &[Cell],
    ) -> Result<bool> {
        let (_, correlated) = self.prepare_shared(query, context, source)?;
        if !correlated
            && let Some(exists) = self
                .entries
                .borrow()
                .iter()
                .find(|entry| &entry.query == query)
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
                .find(|entry| &entry.query == query)
                .unwrap();
            entry.exists = Some(exists);
        }
        Ok(exists)
    }
}
