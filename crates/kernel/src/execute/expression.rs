//! Fixed-domain vector expressions.
#[cfg(test)]
use crate::batch::ChunkVector;
use crate::batch::{
    BatchValue, DataBatch, DataChunk, FixedColumnSlice, SelectionVector, SlotId, TypedScalar,
    canonical_date_days, lease::Budget,
};
use crate::decimal::{ArithmeticPlan, FixedDecimal};
use crate::types::check_cancel;
use crate::types::{Cell, Error, Kind, Result, Schema, bad};
use crate::vector::VectorView;
use sqlparser::ast::{BinaryOperator, Expr, Value};
use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::HashSet;
use std::hash::{Hash, Hasher};
use std::sync::atomic::AtomicBool;

#[derive(Clone, PartialEq, Eq)]
pub(super) enum KeyAtom {
    Null,
    Int(i128),
    Float(u64),
    Text(String),
    Json(String),
    Binary(Vec<u8>),
    Vector(Vec<u64>),
    Decimal(i128, usize),
    WideDecimal(String),
    DateDays(i32),
    Date(String),
    DateTime(String),
    Timestamp(String),
    DateTimeMicros(i64),
    TimestampMicros(i64),
    Time(i64),
}

impl KeyAtom {
    pub(super) fn size_bytes(&self) -> usize {
        size_of::<Self>()
            + match self {
                Self::Text(s)
                | Self::Json(s)
                | Self::WideDecimal(s)
                | Self::Date(s)
                | Self::DateTime(s)
                | Self::Timestamp(s) => s.len(),
                Self::Binary(b) => b.len(),
                Self::Vector(v) => v.capacity() * size_of::<u64>(),
                _ => 0,
            }
    }
}

impl Hash for KeyAtom {
    fn hash<H: Hasher>(&self, state: &mut H) {
        KeyRef::from_atom(self).hash(state);
    }
}

pub(super) enum KeyRef<'a> {
    Null,
    Int(i128),
    Float(u64),
    Text(&'a str),
    Json(Cow<'a, str>),
    Binary(&'a [u8]),
    Vector(VectorView<'a>),
    Decimal(i128, usize),
    WideDecimal(&'a str),
    DateDays(i32),
    Date(Cow<'a, str>),
    DateTime(&'a str),
    Timestamp(&'a str),
    DateTimeMicros(i64),
    TimestampMicros(i64),
    Time(i64),
}

impl Hash for KeyRef<'_> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        match self {
            Self::Null => 0u8.hash(state),
            Self::Int(v) => {
                1u8.hash(state);
                v.hash(state);
            }
            Self::Float(bits) => {
                2u8.hash(state);
                bits.hash(state);
            }
            Self::Text(s) => {
                3u8.hash(state);
                (*s).hash(state);
            }
            Self::Binary(b) => {
                7u8.hash(state);
                (*b).hash(state);
            }
            Self::Decimal(c, s) => {
                4u8.hash(state);
                c.hash(state);
                s.hash(state);
            }
            Self::WideDecimal(s) => {
                5u8.hash(state);
                (*s).hash(state);
            }
            Self::DateDays(days) => {
                12u8.hash(state);
                days.hash(state);
            }
            Self::Date(s) => {
                6u8.hash(state);
                s.as_ref().hash(state);
            }
            Self::DateTime(s) => {
                8u8.hash(state);
                (*s).hash(state);
            }
            Self::Timestamp(s) => {
                9u8.hash(state);
                (*s).hash(state);
            }
            Self::DateTimeMicros(t) => {
                13u8.hash(state);
                t.hash(state);
            }
            Self::TimestampMicros(t) => {
                14u8.hash(state);
                t.hash(state);
            }
            Self::Time(t) => {
                10u8.hash(state);
                t.hash(state);
            }
            Self::Vector(v) => {
                15u8.hash(state);
                v.len().hash(state);
                for bits in v.canonical_bits() {
                    bits.hash(state);
                }
            }
            Self::Json(s) => {
                11u8.hash(state);
                s.as_ref().hash(state);
            }
        }
    }
}

fn normalize_fixed_decimal(mut d: FixedDecimal) -> (i128, usize) {
    while d.scale > 0 && d.coefficient % 10 == 0 {
        d.coefficient /= 10;
        d.scale -= 1;
    }
    if d.coefficient == 0 {
        d.scale = 0;
    }
    (d.coefficient, d.scale)
}

impl<'a> KeyRef<'a> {
    pub(super) fn from_cell(cell: &'a Cell) -> Result<Self> {
        Self::from_batch_value(BatchValue::from_cell(cell))
    }

    pub(super) fn from_batch_value(value: BatchValue<'a>) -> Result<Self> {
        Ok(match value {
            BatchValue::Null => Self::Null,
            BatchValue::Int(v) => Self::Int(i128::from(v)),
            BatchValue::UInt(v) => Self::Int(i128::from(v)),
            BatchValue::Float(v) => Self::Float(if v == 0.0 { 0u64 } else { v.to_bits() }),
            BatchValue::Text(s) => Self::Text(s),
            BatchValue::Decimal(d) => {
                let (c, s) = normalize_fixed_decimal(d);
                Self::Decimal(c, s)
            }
            BatchValue::DecimalText(s) => {
                if let Some(d) = FixedDecimal::parse(s) {
                    let (c, sc) = normalize_fixed_decimal(d);
                    Self::Decimal(c, sc)
                } else {
                    Self::WideDecimal(s)
                }
            }
            BatchValue::Date(s) => match canonical_date_days(s) {
                Some(days) => Self::DateDays(days),
                None => Self::Date(Cow::Borrowed(s)),
            },
            BatchValue::DateDays(days) => Self::DateDays(days),
            BatchValue::DateTime(s) => {
                crate::timestamp::calendar_micros(s).map_or(Self::DateTime(s), Self::DateTimeMicros)
            }
            BatchValue::Timestamp(s) => crate::timestamp::calendar_micros(s)
                .map_or(Self::Timestamp(s), Self::TimestampMicros),
            BatchValue::DateTimeMicros(t) => Self::DateTimeMicros(t),
            BatchValue::TimestampMicros(t) => Self::TimestampMicros(t),
            BatchValue::Binary(b) => Self::Binary(b),
            BatchValue::Vector(v) => Self::Vector(VectorView::Single(v).validated(true)?),
            BatchValue::Vector64(v) => Self::Vector(VectorView::Double(v).validated(true)?),
            BatchValue::Json(_) => {
                return Err(Error::unsupported("unsupported key atom type"));
            }
            BatchValue::Time(t) => Self::Time(t),
        })
    }

    pub(super) fn matches(&self, atom: &KeyAtom) -> bool {
        match (self, atom) {
            (Self::Null, KeyAtom::Null) => true,
            (Self::Int(a), KeyAtom::Int(b)) => a == b,
            (Self::Float(a), KeyAtom::Float(b)) => a == b,
            (Self::Text(a), KeyAtom::Text(b)) => *a == b.as_str(),
            (Self::Json(a), KeyAtom::Json(b)) => a.as_ref() == b.as_str(),
            (Self::Binary(a), KeyAtom::Binary(b)) => *a == b.as_slice(),
            (Self::Vector(a), KeyAtom::Vector(b)) => a.canonical_bits().eq(b.iter().copied()),
            (Self::Decimal(c1, s1), KeyAtom::Decimal(c2, s2)) => c1 == c2 && s1 == s2,
            (Self::WideDecimal(a), KeyAtom::WideDecimal(b)) => *a == b.as_str(),
            (Self::DateDays(a), KeyAtom::DateDays(b)) => a == b,
            (Self::Date(a), KeyAtom::Date(b)) => a.as_ref() == b.as_str(),
            (Self::DateTime(a), KeyAtom::DateTime(b)) => *a == b.as_str(),
            (Self::Timestamp(a), KeyAtom::Timestamp(b)) => *a == b.as_str(),
            (Self::Time(a), KeyAtom::Time(b))
            | (Self::DateTimeMicros(a), KeyAtom::DateTimeMicros(b))
            | (Self::TimestampMicros(a), KeyAtom::TimestampMicros(b)) => a == b,
            _ => false,
        }
    }

    pub(super) fn from_atom(atom: &'a KeyAtom) -> Self {
        match atom {
            KeyAtom::Null => Self::Null,
            KeyAtom::Int(v) => Self::Int(*v),
            KeyAtom::Float(b) => Self::Float(*b),
            KeyAtom::Text(s) => Self::Text(s.as_str()),
            KeyAtom::Json(s) => Self::Json(Cow::Borrowed(s.as_str())),
            KeyAtom::Binary(b) => Self::Binary(b.as_slice()),
            KeyAtom::Vector(b) => Self::Vector(VectorView::Key(b)),
            KeyAtom::Decimal(c, sc) => Self::Decimal(*c, *sc),
            KeyAtom::WideDecimal(s) => Self::WideDecimal(s.as_str()),
            KeyAtom::DateDays(days) => Self::DateDays(*days),
            KeyAtom::Date(s) => Self::Date(Cow::Borrowed(s.as_str())),
            KeyAtom::DateTime(s) => Self::DateTime(s.as_str()),
            KeyAtom::Timestamp(s) => Self::Timestamp(s.as_str()),
            KeyAtom::Time(t) => Self::Time(*t),
            KeyAtom::DateTimeMicros(t) => Self::DateTimeMicros(*t),
            KeyAtom::TimestampMicros(t) => Self::TimestampMicros(*t),
        }
    }

    pub(super) fn to_atom(&self) -> KeyAtom {
        match self {
            Self::Null => KeyAtom::Null,
            Self::Int(v) => KeyAtom::Int(*v),
            Self::Float(b) => KeyAtom::Float(*b),
            Self::Text(s) => KeyAtom::Text((*s).to_owned()),
            Self::Json(s) => KeyAtom::Json(s.as_ref().to_owned()),
            Self::Binary(b) => KeyAtom::Binary((*b).to_vec()),
            Self::Vector(v) => KeyAtom::Vector(v.canonical_bits().collect()),
            Self::Decimal(c, s) => KeyAtom::Decimal(*c, *s),
            Self::WideDecimal(s) => KeyAtom::WideDecimal((*s).to_owned()),
            Self::DateDays(days) => KeyAtom::DateDays(*days),
            Self::Date(s) => KeyAtom::Date(s.as_ref().to_owned()),
            Self::DateTime(s) => KeyAtom::DateTime((*s).to_owned()),
            Self::Timestamp(s) => KeyAtom::Timestamp((*s).to_owned()),
            Self::Time(t) => KeyAtom::Time(*t),
            Self::DateTimeMicros(t) => KeyAtom::DateTimeMicros(*t),
            Self::TimestampMicros(t) => KeyAtom::TimestampMicros(*t),
        }
    }
}

pub(super) fn canonical_atom(cell: &Cell) -> Result<KeyAtom> {
    Ok(KeyRef::from_cell(cell)?.to_atom())
}

pub(super) struct ExprScratch {
    budget: Budget,
    division_by_zero_is_error: bool,
}
impl ExprScratch {
    pub(super) fn new(budget: &Budget) -> Self {
        Self {
            budget: budget.clone(),
            division_by_zero_is_error: true,
        }
    }
    pub(super) fn with_division_by_zero(mut self, enabled: bool) -> Self {
        self.division_by_zero_is_error = enabled;
        self
    }
    pub(super) fn check(&self, chunk: &DataChunk) -> Result<()> {
        if !self.budget.same_as(chunk.budget()) {
            return Err(bad("expression budget mismatch"));
        }
        Ok(())
    }
}

#[cfg(test)]
pub(super) fn select_fixed_like(
    chunk: &DataChunk,
    slot: SlotId,
    program: &mut crate::like::LikeProgram<'_>,
    scratch: &ExprScratch,
    cancel: &AtomicBool,
) -> Result<SelectionVector> {
    scratch.check(chunk)?;
    check_cancel(cancel)?;
    let count = chunk.selected().len();
    let bytes = count
        .checked_mul(std::mem::size_of::<u32>())
        .ok_or_else(|| Error::resource("LIKE selection overflow"))?;
    let _ticket = scratch.budget.reserve(bytes)?;
    let mut selected = Vec::with_capacity(count);
    for i in 0..count {
        check_cancel(cancel)?;
        let value = chunk.value(slot, i)?;
        let matched = match value {
            BatchValue::Null => false,
            BatchValue::Text(s) => program.matches(s, cancel)?,
            _ => return Err(bad("fixed LIKE requires text")),
        };
        if matched {
            selected.push(u32::try_from(i).map_err(|_| bad("selection too large"))?);
        }
    }
    check_cancel(cancel)?;
    SelectionVector::from_indices(&scratch.budget, &selected)
}

pub(super) enum BatchFilter {
    Exists,
    Mark,
}

pub(super) trait SubqueryResults {
    fn batch_filter(&self, index: usize, args: &[BoundExpr]) -> Option<BatchFilter>;
    fn probe(&self, index: usize, hashed: bool, args: &[Cell]) -> Result<Cell>;
}

#[derive(Clone, Copy)]
pub(super) struct EvalEnv<'a> {
    pub(super) division_by_zero_is_error: bool,
    pub(super) subqueries: Option<&'a dyn SubqueryResults>,
    pub(super) context: Option<crate::context::EvalContext<'a>>,
    pub(super) view: Option<&'a crate::storage::View<'a>>,
    pub(super) fulltext: Option<&'a crate::fulltext::ScoreCache>,
}

impl Default for EvalEnv<'_> {
    fn default() -> Self {
        Self {
            division_by_zero_is_error: true,
            subqueries: None,
            context: None,
            view: None,
            fulltext: None,
        }
    }
}

pub(super) enum FastRowValue {
    Null,
    Int(i64),
    UInt(u64),
    Float(f64),
    Decimal(FixedDecimal),
    Cell(Cell),
}

impl FastRowValue {
    pub(super) fn into_cell(self) -> Cell {
        match self {
            Self::Null => Cell::Null,
            Self::Int(v) => Cell::Int(v),
            Self::UInt(v) => Cell::UInt(v),
            Self::Float(v) => Cell::Float(v),
            Self::Decimal(d) => d.into_cell(),
            Self::Cell(c) => c,
        }
    }

    pub(super) fn as_batch_value(&self) -> BatchValue<'_> {
        match self {
            Self::Null => BatchValue::Null,
            Self::Int(v) => BatchValue::Int(*v),
            Self::UInt(v) => BatchValue::UInt(*v),
            Self::Float(v) => BatchValue::Float(*v),
            Self::Decimal(d) => BatchValue::Decimal(*d),
            Self::Cell(c) => BatchValue::borrow_cell(c),
        }
    }

    fn as_fixed_decimal(&self) -> Option<FixedDecimal> {
        match self {
            Self::Decimal(d) => Some(*d),
            Self::Int(v) => Some(FixedDecimal {
                coefficient: i128::from(*v),
                scale: 0,
            }),
            Self::UInt(v) => Some(FixedDecimal {
                coefficient: i128::from(*v),
                scale: 0,
            }),
            Self::Cell(c) => FixedDecimal::from_cell(c),
            _ => None,
        }
    }
}

const MAX_BOUND_EXPR_DEPTH: usize = 128;

// Isolate control and migrated expressions from other concurrently running tests.
#[cfg(test)]
thread_local! {
    static TEST_NATIVE_FUNC_EVALS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static TEST_SCALAR_FALLBACK_EVALS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    pub(crate) static TEST_VECTOR_ARITHMETIC_ROWS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    pub(crate) static TEST_VECTOR_METRIC_ROWS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn reset_expr_eval_counters() {
    TEST_NATIVE_FUNC_EVALS.set(0);
    TEST_SCALAR_FALLBACK_EVALS.set(0);
    TEST_VECTOR_METRIC_ROWS.set(0);
    TEST_VECTOR_ARITHMETIC_ROWS.set(0);
}

#[cfg(test)]
pub(crate) fn expr_eval_counters() -> (u64, u64) {
    (
        TEST_NATIVE_FUNC_EVALS.get(),
        TEST_SCALAR_FALLBACK_EVALS.get(),
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum NativeScalarFunc {
    VectorMetric {
        metric: crate::vector_metrics::Metric,
        wide: bool,
    },
    Coalesce,
    NullIf,
    Lower,
    Upper,
    OctetLength,
    CharLength,
    Abs,
    Ltrim,
    Rtrim,
    Trim,
    Reverse,
    Concat,
    ConcatWs,
    Replace,
    Floor,
    Ceil,
    Sign,
    Sqrt,
    Empty,
    Ascii,
    Digest(&'static str),
    StartsWith,
    EndsWith,
    Strcmp,
}

pub(super) enum FallbackSource {
    ChunkSlot(SlotId),
    Expression(Box<BoundExpr>),
}

pub(super) struct ScalarFallbackExpr {
    pub(super) expr: Expr,
    pub(super) sources: Vec<FallbackSource>,
    pub(super) schema: Schema,
    pub(super) kind: Kind,
}

pub(super) struct MatchAgainstExpr {
    pub(super) table_name: String,
    pub(super) table_schema: Schema,
    pub(super) col_names: Vec<sqlparser::ast::Ident>,
    pub(super) slot_map: Vec<(usize, SlotId)>,
    pub(super) match_value: sqlparser::ast::Value,
    pub(super) modifier: Option<sqlparser::ast::SearchModifier>,
    pub(super) as_filter: bool,
}

pub(super) enum BoundExpr {
    Slot {
        slot: SlotId,
        kind: Kind,
    },
    Const(TypedScalar),
    Subquery {
        index: usize,
        kind: Kind,
        args: Vec<Self>,
        hashed: bool,
    },
    Add {
        left: Box<Self>,
        right: Box<Self>,
        plan: ArithmeticPlan,
    },
    Multiply {
        left: Box<Self>,
        right: Box<Self>,
        plan: ArithmeticPlan,
    },
    Subtract {
        left: Box<Self>,
        right: Box<Self>,
        plan: ArithmeticPlan,
    },
    Divide {
        left: Box<Self>,
        right: Box<Self>,
        plan: ArithmeticPlan,
    },
    ScalarBinary {
        op: BinaryOperator,
        left: Box<Self>,
        right: Box<Self>,
        kind: Kind,
    },
    Year(Box<Self>),
    Substring {
        expr: Box<Self>,
        from: Box<Self>,
        len: Option<Box<Self>>,
        kind: Kind,
    },
    Case {
        branches: Vec<(BoundPredicate, Self)>,
        else_branch: Box<Self>,
        kind: Kind,
    },
    ScalarFunc {
        func: NativeScalarFunc,
        args: Vec<Self>,
        kind: Kind,
    },
    ScalarFallback(Box<ScalarFallbackExpr>),
    PredicateValue {
        predicate: Box<BoundPredicate>,
        kind: Kind,
    },
    MatchAgainst(Box<MatchAgainstExpr>),
}
impl BoundExpr {
    fn depth(&self, depth: usize) -> Result<usize> {
        if depth > MAX_BOUND_EXPR_DEPTH {
            return Err(Error::unsupported(
                "expression nesting exceeds fixed domain",
            ));
        }
        match self {
            Self::Add { left, right, .. }
            | Self::Multiply { left, right, .. }
            | Self::Subtract { left, right, .. }
            | Self::Divide { left, right, .. }
            | Self::ScalarBinary { left, right, .. } => {
                Ok(left.depth(depth + 1)?.max(right.depth(depth + 1)?))
            }
            Self::Subquery { args, .. } | Self::ScalarFunc { args, .. } => args
                .iter()
                .try_fold(depth, |maximum, arg| Ok(maximum.max(arg.depth(depth + 1)?))),
            Self::Year(value) => value.depth(depth + 1),
            Self::Substring {
                expr, from, len, ..
            } => {
                let mut d = expr.depth(depth + 1)?.max(from.depth(depth + 1)?);
                if let Some(len) = len {
                    d = d.max(len.depth(depth + 1)?);
                }
                Ok(d)
            }
            Self::Case {
                branches,
                else_branch,
                ..
            } => {
                let mut d = else_branch.depth(depth + 1)?;
                for (cond, res) in branches {
                    d = d.max(cond.depth(depth + 1)?).max(res.depth(depth + 1)?);
                }
                Ok(d)
            }
            _ => Ok(depth),
        }
    }
    fn bounded(value: BatchValue<'_>, kind: &Kind) -> Result<Cell> {
        let valid = match (value, kind) {
            (BatchValue::Null, _) => true,
            (BatchValue::Decimal(v), Kind::Decimal(..)) => {
                v.formatted_len().is_some_and(|n| n <= 128)
            }
            (BatchValue::DecimalText(s), Kind::Decimal(..)) => {
                s.len() <= 128 && !s.contains(['e', 'E'])
            }
            (BatchValue::Date(s), Kind::Date) => s.len() <= 32,
            (BatchValue::DateDays(_), Kind::Date) => true,
            (BatchValue::DateTime(_) | BatchValue::DateTimeMicros(_), Kind::DateTime(_)) => true,
            (BatchValue::Timestamp(_) | BatchValue::TimestampMicros(_), Kind::Timestamp(_)) => true,
            (BatchValue::Time(_), Kind::Time(_)) => true,
            (BatchValue::Int(_), kind) => {
                *kind == Kind::Bool || (kind.is_integer() && *kind != Kind::Uint64)
            }
            (BatchValue::UInt(_), Kind::Uint64) => true,
            (BatchValue::Float(_), Kind::Float | Kind::Float32) => true,
            (BatchValue::Text(_) | BatchValue::Binary(_), kind) => {
                kind.is_text() || kind.is_binary()
            }
            (BatchValue::Json(_), Kind::Json)
            | (BatchValue::Vector(_), Kind::Vector(_))
            | (BatchValue::Vector64(_), Kind::Vector64(_)) => true,
            _ => false,
        };
        if !valid {
            return Err(Error::unsupported("expression value outside fixed domain"));
        }
        Ok(value.into_cell())
    }
    fn bounded_fast(value: BatchValue<'_>, kind: &Kind) -> Result<FastRowValue> {
        match (value, kind) {
            (BatchValue::Null, _) => Ok(FastRowValue::Null),
            (BatchValue::Decimal(v), Kind::Decimal(..))
                if v.formatted_len().is_some_and(|n| n <= 128) =>
            {
                Ok(FastRowValue::Decimal(v))
            }
            (BatchValue::DecimalText(s), Kind::Decimal(..))
                if s.len() <= 128 && !s.contains(['e', 'E']) =>
            {
                if let Some(d) = FixedDecimal::parse(s) {
                    Ok(FastRowValue::Decimal(d))
                } else {
                    Ok(FastRowValue::Cell(Cell::Decimal(s.to_owned())))
                }
            }
            (BatchValue::Int(v), kind) if kind.is_integer() && *kind != Kind::Uint64 => {
                Ok(FastRowValue::Int(v))
            }
            (BatchValue::UInt(v), Kind::Uint64) => Ok(FastRowValue::UInt(v)),
            (BatchValue::Float(v), Kind::Float | Kind::Float32) => Ok(FastRowValue::Float(v)),
            (other, _) => Self::bounded(other, kind).map(FastRowValue::Cell),
        }
    }
    pub(super) fn can_remap_slots(&self, map: &[SlotId]) -> bool {
        match self {
            Self::Slot { slot, .. } => (slot.0 as usize) < map.len(),
            Self::Const(_) => true,
            Self::Add { left, right, .. }
            | Self::Subtract { left, right, .. }
            | Self::Multiply { left, right, .. }
            | Self::Divide { left, right, .. }
            | Self::ScalarBinary { left, right, .. } => {
                left.can_remap_slots(map) && right.can_remap_slots(map)
            }
            Self::Year(inner) => inner.can_remap_slots(map),
            Self::Substring {
                expr, from, len, ..
            } => {
                expr.can_remap_slots(map)
                    && from.can_remap_slots(map)
                    && len.as_ref().is_none_or(|l| l.can_remap_slots(map))
            }
            Self::ScalarFunc { args, .. } => args.iter().all(|arg| arg.can_remap_slots(map)),
            _ => false,
        }
    }

    pub(super) fn remap_slots_in_place(&mut self, map: &[SlotId]) {
        match self {
            Self::Slot { slot, .. } => {
                *slot = map[slot.0 as usize];
            }
            Self::Const(_) => {}
            Self::Add { left, right, .. }
            | Self::Subtract { left, right, .. }
            | Self::Multiply { left, right, .. }
            | Self::Divide { left, right, .. }
            | Self::ScalarBinary { left, right, .. } => {
                left.remap_slots_in_place(map);
                right.remap_slots_in_place(map);
            }
            Self::Year(inner) => inner.remap_slots_in_place(map),
            Self::Substring {
                expr, from, len, ..
            } => {
                expr.remap_slots_in_place(map);
                from.remap_slots_in_place(map);
                if let Some(l) = len {
                    l.remap_slots_in_place(map);
                }
            }
            Self::ScalarFunc { args, .. } => {
                for arg in args {
                    arg.remap_slots_in_place(map);
                }
            }
            _ => {}
        }
    }

    /// Returns `true` when this expression cannot raise a runtime SQL error
    /// (such as division by zero, numeric overflow, or domain error) and has
    /// no side effects or subquery dependencies, making it safe to evaluate on
    /// rows that might otherwise be eliminated by an enclosing join.
    pub(super) fn is_infallible_for_pushdown(&self) -> bool {
        match self {
            Self::Slot { .. } | Self::Const(_) => true,
            Self::Year(inner) => inner.is_infallible_for_pushdown(),
            Self::Substring {
                expr, from, len, ..
            } => {
                expr.is_infallible_for_pushdown()
                    && from.is_infallible_for_pushdown()
                    && len.as_ref().is_none_or(|l| l.is_infallible_for_pushdown())
            }
            Self::ScalarFunc { func, args, .. } => {
                let func_infallible = matches!(
                    func,
                    NativeScalarFunc::Coalesce
                        | NativeScalarFunc::NullIf
                        | NativeScalarFunc::Lower
                        | NativeScalarFunc::Upper
                        | NativeScalarFunc::OctetLength
                        | NativeScalarFunc::CharLength
                        | NativeScalarFunc::Ltrim
                        | NativeScalarFunc::Rtrim
                        | NativeScalarFunc::Trim
                        | NativeScalarFunc::Reverse
                        | NativeScalarFunc::Concat
                        | NativeScalarFunc::ConcatWs
                        | NativeScalarFunc::Replace
                        | NativeScalarFunc::Sign
                        | NativeScalarFunc::Empty
                        | NativeScalarFunc::Ascii
                        | NativeScalarFunc::StartsWith
                        | NativeScalarFunc::EndsWith
                        | NativeScalarFunc::Strcmp
                );
                func_infallible && args.iter().all(Self::is_infallible_for_pushdown)
            }
            // Arithmetic (Add/Subtract/Multiply/Divide/ScalarBinary), Abs/Sqrt/Floor/Ceil,
            // Case, Subquery, ScalarFallback, MatchAgainst may overflow, divide by zero,
            // or trigger domain/runtime errors on unmatched join rows.
            _ => false,
        }
    }

    pub(super) fn references_any_slot(&self) -> bool {
        match self {
            Self::Slot { .. } => true,
            Self::Const(_) => false,
            Self::Add { left, right, .. }
            | Self::Subtract { left, right, .. }
            | Self::Multiply { left, right, .. }
            | Self::Divide { left, right, .. }
            | Self::ScalarBinary { left, right, .. } => {
                left.references_any_slot() || right.references_any_slot()
            }
            Self::Year(inner) => inner.references_any_slot(),
            Self::Substring {
                expr, from, len, ..
            } => {
                expr.references_any_slot()
                    || from.references_any_slot()
                    || len.as_ref().is_some_and(|l| l.references_any_slot())
            }
            Self::ScalarFunc { args, .. } => args.iter().any(Self::references_any_slot),
            Self::Subquery { args, .. } => args.iter().any(Self::references_any_slot),
            Self::Case {
                branches,
                else_branch,
                ..
            } => {
                branches
                    .iter()
                    .any(|(p, e)| p.references_any_slot() || e.references_any_slot())
                    || else_branch.references_any_slot()
            }
            Self::PredicateValue { predicate, .. } => predicate.references_any_slot(),
            Self::ScalarFallback(_) | Self::MatchAgainst(_) => true,
        }
    }

    pub(super) fn can_remap_optional_slots(&self, map: &[Option<SlotId>]) -> bool {
        match self {
            Self::Slot { slot, .. } => map.get(slot.0 as usize).copied().flatten().is_some(),
            Self::Const(_) => true,
            Self::Add { left, right, .. }
            | Self::Subtract { left, right, .. }
            | Self::Multiply { left, right, .. }
            | Self::Divide { left, right, .. }
            | Self::ScalarBinary { left, right, .. } => {
                left.can_remap_optional_slots(map) && right.can_remap_optional_slots(map)
            }
            Self::Year(inner) => inner.can_remap_optional_slots(map),
            Self::Substring {
                expr, from, len, ..
            } => {
                expr.can_remap_optional_slots(map)
                    && from.can_remap_optional_slots(map)
                    && len.as_ref().is_none_or(|l| l.can_remap_optional_slots(map))
            }
            Self::ScalarFunc { args, .. } => {
                args.iter().all(|arg| arg.can_remap_optional_slots(map))
            }
            _ => false,
        }
    }

    pub(super) fn remap_optional_slots_in_place(&mut self, map: &[Option<SlotId>]) {
        match self {
            Self::Slot { slot, .. } => {
                *slot = map[slot.0 as usize].expect("verified optional slot");
            }
            Self::Const(_) => {}
            Self::Add { left, right, .. }
            | Self::Subtract { left, right, .. }
            | Self::Multiply { left, right, .. }
            | Self::Divide { left, right, .. }
            | Self::ScalarBinary { left, right, .. } => {
                left.remap_optional_slots_in_place(map);
                right.remap_optional_slots_in_place(map);
            }
            Self::Year(inner) => inner.remap_optional_slots_in_place(map),
            Self::Substring {
                expr, from, len, ..
            } => {
                expr.remap_optional_slots_in_place(map);
                from.remap_optional_slots_in_place(map);
                if let Some(l) = len {
                    l.remap_optional_slots_in_place(map);
                }
            }
            Self::ScalarFunc { args, .. } => {
                for arg in args {
                    arg.remap_optional_slots_in_place(map);
                }
            }
            _ => {}
        }
    }

    pub(super) fn kind(&self) -> &Kind {
        match self {
            Self::Slot { kind, .. }
            | Self::Subquery { kind, .. }
            | Self::ScalarBinary { kind, .. }
            | Self::Substring { kind, .. }
            | Self::Case { kind, .. }
            | Self::ScalarFunc { kind, .. } => kind,
            Self::ScalarFallback(fb) => &fb.kind,
            Self::PredicateValue { kind, .. } => kind,
            Self::MatchAgainst(m) if m.as_filter => &Kind::Int,
            Self::MatchAgainst(_) => &crate::fulltext::SCORE_KIND,
            Self::Const(v) => v.kind(),
            Self::Add { plan, .. }
            | Self::Multiply { plan, .. }
            | Self::Subtract { plan, .. }
            | Self::Divide { plan, .. } => plan.result(),
            Self::Year(_) => &Kind::Uint32,
        }
    }
    pub(super) fn row(&self, chunk: &DataChunk, physical: usize) -> Result<Cell> {
        self.row_with_env(
            chunk,
            physical,
            &EvalEnv::default(),
            &AtomicBool::new(false),
            &crate::like::Patterns::default(),
        )
    }
    pub(super) fn fast_row_with_env(
        &self,
        chunk: &DataChunk,
        physical: usize,
        env: &EvalEnv<'_>,
        cancel: &AtomicBool,
        patterns: &crate::like::Patterns,
    ) -> Result<FastRowValue> {
        let fast_decimal_op = |op: &BinaryOperator,
                               left: &Self,
                               right: &Self,
                               plan: &ArithmeticPlan|
         -> Result<FastRowValue> {
            let a = left.fast_row_with_env(chunk, physical, env, cancel, patterns)?;
            let b = right.fast_row_with_env(chunk, physical, env, cancel, patterns)?;
            if matches!(a, FastRowValue::Null) || matches!(b, FastRowValue::Null) {
                return Ok(FastRowValue::Null);
            }
            if let (Some(ld), Some(rd)) = (a.as_fixed_decimal(), b.as_fixed_decimal())
                && let Some(out) = crate::decimal::fixed_compiled_arithmetic(op, ld, rd, plan)
                && ((out.scale <= 38
                    && out.coefficient.unsigned_abs()
                        <= 99_999_999_999_999_999_999_999_999_999_999_999_999u128)
                    || out.formatted_len().is_some_and(|n| n <= 128))
            {
                return Ok(FastRowValue::Decimal(out));
            }
            crate::decimal::arithmetic_with_plan(
                op,
                a.into_cell(),
                b.into_cell(),
                plan,
                env.division_by_zero_is_error,
                |_, _, _| Err(Error::unsupported("floating arithmetic")),
            )
            .map(|cell| match cell {
                Cell::Null => FastRowValue::Null,
                other => FastRowValue::Cell(other),
            })
        };
        match self {
            Self::Slot { slot, kind } => Self::bounded_fast(
                chunk
                    .columns()
                    .get(slot.0 as usize)
                    .ok_or_else(|| bad("invalid slot"))?
                    .value(physical)?,
                kind,
            ),
            Self::Const(v) => Self::bounded_fast(v.batch_value(), v.kind()),
            Self::Add { left, right, plan } => {
                fast_decimal_op(&BinaryOperator::Plus, left, right, plan)
            }
            Self::Multiply { left, right, plan } => {
                fast_decimal_op(&BinaryOperator::Multiply, left, right, plan)
            }
            Self::Subtract { left, right, plan } => {
                fast_decimal_op(&BinaryOperator::Minus, left, right, plan)
            }
            _ => match self.row_with_env(chunk, physical, env, cancel, patterns)? {
                Cell::Null => Ok(FastRowValue::Null),
                cell => Ok(FastRowValue::Cell(cell)),
            },
        }
    }
    pub(super) fn row_with_env(
        &self,
        chunk: &DataChunk,
        physical: usize,
        env: &EvalEnv<'_>,
        cancel: &AtomicBool,
        patterns: &crate::like::Patterns,
    ) -> Result<Cell> {
        let decimal_op = |op: &BinaryOperator, left: &Self, right: &Self, plan: &ArithmeticPlan| {
            let a = left.row_with_env(chunk, physical, env, cancel, patterns)?;
            let b = right.row_with_env(chunk, physical, env, cancel, patterns)?;
            crate::decimal::arithmetic_with_plan(
                op,
                a,
                b,
                plan,
                env.division_by_zero_is_error,
                |_, _, _| Err(Error::unsupported("floating arithmetic")),
            )
        };
        let value = match self {
            Self::Slot { slot, kind } => Self::bounded(
                chunk
                    .columns()
                    .get(slot.0 as usize)
                    .ok_or_else(|| bad("invalid slot"))?
                    .value(physical)?,
                kind,
            )?,
            Self::Const(v) => Self::bounded(v.batch_value(), v.kind())?,
            Self::Subquery {
                index,
                args,
                hashed,
                ..
            } => {
                let values = args
                    .iter()
                    .map(|arg| arg.row_with_env(chunk, physical, env, cancel, patterns))
                    .collect::<Result<Vec<_>>>()?;
                env.subqueries
                    .ok_or_else(|| bad("missing subquery execution"))?
                    .probe(*index, *hashed, &values)?
            }
            Self::Add { left, right, plan } => {
                decimal_op(&BinaryOperator::Plus, left, right, plan)?
            }
            Self::Multiply { left, right, plan } => {
                decimal_op(&BinaryOperator::Multiply, left, right, plan)?
            }
            Self::Subtract { left, right, plan } => {
                decimal_op(&BinaryOperator::Minus, left, right, plan)?
            }
            Self::Divide { left, right, plan } => {
                decimal_op(&BinaryOperator::Divide, left, right, plan)?
            }
            Self::ScalarBinary {
                op,
                left,
                right,
                kind,
            } if crate::vector_ops::is_vector(kind) => {
                Self::vector_arithmetic_at(op, left, right, chunk, physical)?
            }
            Self::ScalarBinary {
                op,
                left,
                right,
                kind,
            } => {
                let a = left.row_with_env(chunk, physical, env, cancel, patterns)?;
                let b = right.row_with_env(chunk, physical, env, cancel, patterns)?;
                if a == Cell::Null || b == Cell::Null {
                    Cell::Null
                } else if *op == BinaryOperator::Divide {
                    crate::arithmetic::evaluate(op, a, b, kind, env.division_by_zero_is_error)?
                } else {
                    match (a, b) {
                        (Cell::Int(x), Cell::Int(y)) => match op {
                            BinaryOperator::Plus => x.checked_add(y),
                            BinaryOperator::Minus => x.checked_sub(y),
                            BinaryOperator::Multiply => x.checked_mul(y),
                            _ => None,
                        }
                        .map(Cell::Int)
                        .ok_or_else(|| Error::new(1264, "22003", "integer overflow"))?,
                        (Cell::Float(x), Cell::Float(y)) => {
                            let res = match op {
                                BinaryOperator::Plus => x + y,
                                BinaryOperator::Minus => x - y,
                                BinaryOperator::Multiply => x * y,
                                _ => return Err(Error::unsupported("unsupported binary op")),
                            };
                            if res.is_finite() {
                                Cell::Float(res)
                            } else {
                                return Err(bad("float overflow"));
                            }
                        }
                        (Cell::Float(x), Cell::Int(y)) | (Cell::Int(y), Cell::Float(x))
                            if y.unsigned_abs() <= (1 << 53) =>
                        {
                            let (lhs, rhs) = if matches!(left.kind(), Kind::Float | Kind::Float32) {
                                (x, y as f64)
                            } else {
                                (y as f64, x)
                            };
                            let res = match op {
                                BinaryOperator::Plus => lhs + rhs,
                                BinaryOperator::Minus => lhs - rhs,
                                BinaryOperator::Multiply => lhs * rhs,
                                _ => return Err(Error::unsupported("unsupported binary op")),
                            };
                            if res.is_finite() {
                                Cell::Float(res)
                            } else {
                                return Err(bad("float overflow"));
                            }
                        }
                        _ => {
                            return Err(Error::unsupported(
                                "expression value outside fixed domain",
                            ));
                        }
                    }
                }
            }
            Self::Year(value) => crate::temporal_extract::evaluate(
                &sqlparser::ast::DateTimeField::Year,
                value.row_with_env(chunk, physical, env, cancel, patterns)?,
                value.kind(),
                &crate::time_zone::TimeZone::utc(),
            )?,
            Self::Substring {
                expr, from, len, ..
            } => {
                let s = expr.row_with_env(chunk, physical, env, cancel, patterns)?;
                let f = from.row_with_env(chunk, physical, env, cancel, patterns)?;
                let l = len
                    .as_ref()
                    .map(|l| l.row_with_env(chunk, physical, env, cancel, patterns))
                    .transpose()?;
                crate::string_functions::slice_substring(s, f, l)?
            }
            Self::Case {
                branches,
                else_branch,
                kind,
            } => {
                let mut selected: Option<(&Self, Cell)> = None;
                for (cond, res) in branches {
                    if cond.row_with_env(chunk, physical, env, cancel, patterns)? == Some(true) {
                        let raw = res.row_with_env(chunk, physical, env, cancel, patterns)?;
                        selected = Some((res, raw));
                        break;
                    }
                }
                let (branch_expr, raw) = match selected {
                    Some(pair) => pair,
                    None => (
                        else_branch.as_ref(),
                        else_branch.row_with_env(chunk, physical, env, cancel, patterns)?,
                    ),
                };
                if raw == Cell::Null || branch_expr.kind() == kind {
                    raw
                } else {
                    let utc = crate::time_zone::TimeZone::utc();
                    crate::conditional::coerce(
                        &Expr::Value(Value::Null),
                        raw,
                        branch_expr.kind(),
                        kind,
                        env.context.map_or(&utc, |context| context.time_zone),
                        crate::string_cast::convert,
                    )?
                }
            }
            Self::ScalarFunc { func, args, kind } => Self::eval_native_scalar_func(
                *func, args, kind, chunk, physical, env, cancel, patterns,
            )?,
            Self::ScalarFallback(fb) => {
                #[cfg(test)]
                TEST_SCALAR_FALLBACK_EVALS.set(TEST_SCALAR_FALLBACK_EVALS.get() + 1);
                let ctx = env
                    .context
                    .ok_or_else(|| Error::unsupported("scalar fallback requires EvalContext"))?;
                let mut row = Vec::with_capacity(fb.sources.len());
                for (idx, src) in fb.sources.iter().enumerate() {
                    let cell = match src {
                        FallbackSource::ChunkSlot(slot) => Self::bounded(
                            chunk
                                .columns()
                                .get(slot.0 as usize)
                                .ok_or_else(|| bad("invalid slot"))?
                                .value(physical)?,
                            &fb.schema.fields[idx].kind,
                        )?,
                        FallbackSource::Expression(expr) => {
                            expr.row_with_env(chunk, physical, env, cancel, patterns)?
                        }
                    };
                    row.push(cell);
                }
                return crate::expr::eval(&fb.expr, Some(&fb.schema), &row, ctx.for_bound_slots());
            }
            Self::PredicateValue { predicate, .. } => {
                return Ok(
                    match predicate.row_with_env(chunk, physical, env, cancel, patterns)? {
                        Some(true) => Cell::Int(1),
                        Some(false) => Cell::Int(0),
                        None => Cell::Null,
                    },
                );
            }
            Self::MatchAgainst(m) => {
                let MatchAgainstExpr {
                    table_name,
                    table_schema,
                    col_names,
                    slot_map,
                    match_value,
                    modifier,
                    as_filter,
                } = m.as_ref();
                let ctx = env
                    .context
                    .ok_or_else(|| Error::unsupported("MATCH requires EvalContext"))?;
                let view = env
                    .view
                    .ok_or_else(|| Error::unsupported("MATCH requires storage View"))?;
                let mut row = vec![Cell::Null; table_schema.fields.len()];
                for &(tbl_col, slot) in slot_map {
                    let val = chunk
                        .columns()
                        .get(slot.0 as usize)
                        .ok_or_else(|| bad("invalid slot"))?
                        .value(physical)?;
                    row[tbl_col] = Self::bounded(val, &table_schema.fields[tbl_col].kind)?;
                }
                let cache = env
                    .fulltext
                    .ok_or_else(|| bad("MATCH requires a score cache"))?;
                return cache.eval(
                    view,
                    table_name,
                    table_schema,
                    col_names,
                    match_value,
                    modifier,
                    &row,
                    *as_filter,
                    ctx,
                );
            }
        };
        match &value {
            Cell::Null => {}
            Cell::Decimal(s)
                if matches!(self.kind(), Kind::Decimal(..))
                    && s.len() <= 128
                    && !s.contains(['e', 'E']) => {}
            Cell::Date(s) if *self.kind() == Kind::Date && s.len() <= 32 => {}
            Cell::DateTime(_) if matches!(self.kind(), Kind::DateTime(_)) => {}
            Cell::Timestamp(_) if matches!(self.kind(), Kind::Timestamp(_)) => {}
            Cell::Time(_) if matches!(self.kind(), Kind::Time(_)) => {}
            Cell::Int(_)
                if *self.kind() == Kind::Bool
                    || (self.kind().is_integer() && *self.kind() != Kind::Uint64) => {}
            Cell::UInt(_) if *self.kind() == Kind::Uint64 => {}
            Cell::Float(_) if matches!(self.kind(), Kind::Float | Kind::Float32) => {}
            Cell::Text(_) if self.kind().is_text() || self.kind().is_binary() => {}
            Cell::Json(_) if *self.kind() == Kind::Json => {}
            Cell::Binary(_) if self.kind().is_binary() || self.kind().is_text() => {}
            Cell::Vector(_) if matches!(self.kind(), Kind::Vector(_)) => {}
            Cell::Vector64(_) if matches!(self.kind(), Kind::Vector64(_)) => {}
            _ => return Err(Error::unsupported("expression value outside fixed domain")),
        }
        Ok(value)
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn eval_native_scalar_func(
        func: NativeScalarFunc,
        args: &[BoundExpr],
        kind: &Kind,
        chunk: &DataChunk,
        physical: usize,
        env: &EvalEnv<'_>,
        cancel: &AtomicBool,
        patterns: &crate::like::Patterns,
    ) -> Result<Cell> {
        #[cfg(test)]
        TEST_NATIVE_FUNC_EVALS.set(TEST_NATIVE_FUNC_EVALS.get() + 1);
        match func {
            NativeScalarFunc::VectorMetric { metric, wide } => {
                Self::metric_at(metric, wide, args, chunk, physical)
            }
            NativeScalarFunc::Coalesce => {
                for arg in args {
                    let val = arg.row_with_env(chunk, physical, env, cancel, patterns)?;
                    if val != Cell::Null {
                        return if arg.kind() == kind {
                            Ok(val)
                        } else {
                            let utc = crate::time_zone::TimeZone::utc();
                            crate::conditional::coerce(
                                &Expr::Value(Value::Null),
                                val,
                                arg.kind(),
                                kind,
                                env.context.map_or(&utc, |context| context.time_zone),
                                crate::string_cast::convert,
                            )
                        };
                    }
                }
                Ok(Cell::Null)
            }
            NativeScalarFunc::NullIf => {
                let left = args[0].row_with_env(chunk, physical, env, cancel, patterns)?;
                if left == Cell::Null {
                    return Ok(Cell::Null);
                }
                let right = args[1].row_with_env(chunk, physical, env, cancel, patterns)?;
                if right != Cell::Null && crate::expr::compare(&left, &right)? == Ordering::Equal {
                    Ok(Cell::Null)
                } else {
                    Ok(left)
                }
            }
            NativeScalarFunc::Concat => {
                let mut out = String::new();
                for arg in args {
                    match arg.row_with_env(chunk, physical, env, cancel, patterns)? {
                        Cell::Null => return Ok(Cell::Null),
                        Cell::Text(s) => crate::string_functions::append(&mut out, &s)?,
                        _ => return Err(bad("CONCAT requires text")),
                    }
                }
                Ok(Cell::Text(out))
            }
            NativeScalarFunc::ConcatWs => {
                let sep = match args[0].row_with_env(chunk, physical, env, cancel, patterns)? {
                    Cell::Null => return Ok(Cell::Null),
                    Cell::Text(s) => s,
                    _ => return Err(bad("CONCAT_WS requires text")),
                };
                let mut out = String::new();
                let mut first = true;
                for arg in &args[1..] {
                    match arg.row_with_env(chunk, physical, env, cancel, patterns)? {
                        Cell::Null => continue,
                        Cell::Text(s) => {
                            if !first {
                                crate::string_functions::append(&mut out, &sep)?;
                            }
                            crate::string_functions::append(&mut out, &s)?;
                            first = false;
                        }
                        _ => return Err(bad("CONCAT_WS requires text")),
                    }
                }
                Ok(Cell::Text(out))
            }
            NativeScalarFunc::Replace => {
                let target = match args[0].row_with_env(chunk, physical, env, cancel, patterns)? {
                    Cell::Null => return Ok(Cell::Null),
                    Cell::Text(s) => s,
                    _ => return Err(bad("REPLACE requires text")),
                };
                let from = match args[1].row_with_env(chunk, physical, env, cancel, patterns)? {
                    Cell::Null => return Ok(Cell::Null),
                    Cell::Text(s) => s,
                    _ => return Err(bad("REPLACE requires text")),
                };
                let to = match args[2].row_with_env(chunk, physical, env, cancel, patterns)? {
                    Cell::Null => return Ok(Cell::Null),
                    Cell::Text(s) => s,
                    _ => return Err(bad("REPLACE requires text")),
                };
                if from.is_empty() {
                    return Ok(Cell::Text(target));
                }
                let mut out = String::new();
                let mut rest = target.as_str();
                while let Some(pos) = rest.find(&from) {
                    crate::string_functions::append(&mut out, &rest[..pos])?;
                    crate::string_functions::append(&mut out, &to)?;
                    rest = &rest[pos + from.len()..];
                }
                crate::string_functions::append(&mut out, rest)?;
                Ok(Cell::Text(out))
            }
            NativeScalarFunc::StartsWith => {
                let s = match args[0].row_with_env(chunk, physical, env, cancel, patterns)? {
                    Cell::Null => return Ok(Cell::Null),
                    Cell::Text(s) => s,
                    _ => return Err(bad("STARTSWITH requires text")),
                };
                let prefix = match args[1].row_with_env(chunk, physical, env, cancel, patterns)? {
                    Cell::Null => return Ok(Cell::Null),
                    Cell::Text(s) => s,
                    _ => return Err(bad("STARTSWITH requires text")),
                };
                Ok(Cell::Int(i64::from(s.starts_with(&prefix))))
            }
            NativeScalarFunc::EndsWith => {
                let s = match args[0].row_with_env(chunk, physical, env, cancel, patterns)? {
                    Cell::Null => return Ok(Cell::Null),
                    Cell::Text(s) => s,
                    _ => return Err(bad("ENDSWITH requires text")),
                };
                let suffix = match args[1].row_with_env(chunk, physical, env, cancel, patterns)? {
                    Cell::Null => return Ok(Cell::Null),
                    Cell::Text(s) => s,
                    _ => return Err(bad("ENDSWITH requires text")),
                };
                Ok(Cell::Int(i64::from(s.ends_with(&suffix))))
            }
            NativeScalarFunc::Strcmp => {
                let a = match args[0].row_with_env(chunk, physical, env, cancel, patterns)? {
                    Cell::Null => return Ok(Cell::Null),
                    Cell::Text(s) => s,
                    _ => return Err(bad("STRCMP requires text")),
                };
                let b = match args[1].row_with_env(chunk, physical, env, cancel, patterns)? {
                    Cell::Null => return Ok(Cell::Null),
                    Cell::Text(s) => s,
                    _ => return Err(bad("STRCMP requires text")),
                };
                let ord = match a.as_bytes().cmp(b.as_bytes()) {
                    Ordering::Less => -1,
                    Ordering::Equal => 0,
                    Ordering::Greater => 1,
                };
                Ok(Cell::Int(ord))
            }
            unary => {
                let val = args[0].row_with_env(chunk, physical, env, cancel, patterns)?;
                Self::apply_native_unary(unary, val, kind)
            }
        }
    }

    fn vector_argument<'a>(
        &'a self,
        chunk: &'a DataChunk,
        physical: usize,
    ) -> Result<BatchValue<'a>> {
        match self {
            Self::Slot { slot, .. } => chunk
                .columns()
                .get(slot.0 as usize)
                .ok_or_else(|| bad("invalid vector slot"))?
                .value(physical),
            Self::Const(s) => Ok(s.batch_value()),
            _ => Err(bad("invalid vector input")),
        }
    }

    fn vector_arithmetic_at(
        op: &BinaryOperator,
        left: &Self,
        right: &Self,
        chunk: &DataChunk,
        physical: usize,
    ) -> Result<Cell> {
        #[cfg(test)]
        TEST_VECTOR_ARITHMETIC_ROWS.set(TEST_VECTOR_ARITHMETIC_ROWS.get() + 1);
        crate::vector_ops::arithmetic(
            left.vector_argument(chunk, physical)?,
            right.vector_argument(chunk, physical)?,
            op,
        )
    }

    fn metric_at(
        metric: crate::vector_metrics::Metric,
        wide: bool,
        args: &[Self],
        chunk: &DataChunk,
        physical: usize,
    ) -> Result<Cell> {
        fn view(v: BatchValue<'_>, wide: bool) -> Result<VectorView<'_>> {
            match v {
                BatchValue::Vector(v) => VectorView::Single(v),
                BatchValue::Vector64(v) => VectorView::Double(v),
                _ => return Err(bad("invalid vector metric type")),
            }
            .validated(wide)
        }
        let left = args[0].vector_argument(chunk, physical)?;
        let right = args
            .get(1)
            .map(|arg| arg.vector_argument(chunk, physical))
            .transpose()?;
        if left.is_null() || right.is_some_and(BatchValue::is_null) {
            return Ok(Cell::Null);
        }
        metric.evaluate(
            view(left, wide)?,
            right.map(|v| view(v, wide)).transpose()?,
            wide,
        )
    }

    #[inline(never)]
    fn apply_native_unary(func: NativeScalarFunc, val: Cell, kind: &Kind) -> Result<Cell> {
        if val == Cell::Null {
            return Ok(Cell::Null);
        }
        match (func, val) {
            (NativeScalarFunc::Digest(name), Cell::Text(s)) => {
                crate::string_functions::digest(name, s.as_bytes(), 0)
            }
            (NativeScalarFunc::Lower, Cell::Text(s)) => {
                Ok(Cell::Text(crate::string_functions::map_case(&s, false)?))
            }
            (NativeScalarFunc::Upper, Cell::Text(s)) => {
                Ok(Cell::Text(crate::string_functions::map_case(&s, true)?))
            }
            (NativeScalarFunc::OctetLength, Cell::Text(s)) => {
                Ok(Cell::Int(i64::try_from(s.len()).map_err(|_| {
                    Error::new(1690, "22003", "BIGINT value is out of range")
                })?))
            }
            (NativeScalarFunc::CharLength, Cell::Text(s)) => {
                let count = s.chars().count();
                if *kind == Kind::Uint64 {
                    Ok(Cell::UInt(u64::try_from(count).map_err(|_| {
                        Error::new(1690, "22003", "BIGINT value is out of range")
                    })?))
                } else {
                    Ok(Cell::Int(i64::try_from(count).map_err(|_| {
                        Error::new(1690, "22003", "BIGINT value is out of range")
                    })?))
                }
            }
            (NativeScalarFunc::Abs, Cell::Int(v)) => {
                Ok(Cell::Int(v.checked_abs().ok_or_else(|| {
                    Error::new(1690, "22003", "BIGINT value is out of range")
                })?))
            }
            (NativeScalarFunc::Abs, Cell::Float(v)) => Ok(Cell::Float(v.abs())),
            (NativeScalarFunc::Ltrim, Cell::Text(s)) => {
                Ok(Cell::Text(s.trim_start_matches(' ').to_owned()))
            }
            (NativeScalarFunc::Rtrim, Cell::Text(s)) => {
                Ok(Cell::Text(s.trim_end_matches(' ').to_owned()))
            }
            (NativeScalarFunc::Trim, Cell::Text(s)) => {
                Ok(Cell::Text(s.trim_matches(' ').to_owned()))
            }
            (NativeScalarFunc::Reverse, Cell::Text(s)) => Ok(Cell::Text(s.chars().rev().collect())),
            (NativeScalarFunc::Empty, Cell::Text(s)) => Ok(Cell::Int(i64::from(s.is_empty()))),
            (NativeScalarFunc::Ascii, Cell::Text(s)) => Ok(Cell::Int(i64::from(
                s.as_bytes().first().copied().unwrap_or(0),
            ))),
            (NativeScalarFunc::Sign, Cell::Int(v)) => {
                let s = v.signum();
                Ok(if *kind == Kind::Float {
                    Cell::Float(s as f64)
                } else {
                    Cell::Int(s)
                })
            }
            (NativeScalarFunc::Sign, Cell::Float(v)) => {
                let s = if v > 0.0 {
                    1
                } else if v < 0.0 {
                    -1
                } else {
                    0
                };
                Ok(if *kind == Kind::Float {
                    Cell::Float(s as f64)
                } else {
                    Cell::Int(s)
                })
            }
            (NativeScalarFunc::Sqrt, Cell::Int(v)) => Ok(if v < 0 {
                Cell::Null
            } else {
                Cell::Float((v as f64).sqrt())
            }),
            (NativeScalarFunc::Sqrt, Cell::Float(v)) => Ok(if v < 0.0 {
                Cell::Null
            } else {
                Cell::Float(v.sqrt())
            }),
            (NativeScalarFunc::Floor | NativeScalarFunc::Ceil, Cell::Int(v)) => {
                Ok(if *kind == Kind::Float {
                    Cell::Float(v as f64)
                } else {
                    Cell::Int(v)
                })
            }
            (NativeScalarFunc::Floor | NativeScalarFunc::Ceil, Cell::Float(v)) => {
                let mapped = if matches!(func, NativeScalarFunc::Floor) {
                    v.floor()
                } else {
                    v.ceil()
                };
                Ok(if *kind == Kind::Int {
                    Cell::Int(mapped as i64)
                } else {
                    Cell::Float(mapped)
                })
            }
            _ => Err(bad("scalar function argument type mismatch")),
        }
    }
}

pub(super) struct BatchEvalCtx<'a> {
    pub(super) chunk: &'a DataChunk,
    pub(super) env: &'a EvalEnv<'a>,
    pub(super) cancel: &'a AtomicBool,
    pub(super) patterns: &'a crate::like::Patterns,
}

impl BoundExpr {
    /// Evaluate this expression for logical rows `[start, end)` directly into
    /// `batch` column `col_idx`, using column-wise unboxed loops where possible.
    pub(super) fn eval_range_into_batch_col(
        &self,
        ctx: &BatchEvalCtx<'_>,
        range: std::ops::Range<usize>,
        col_idx: usize,
        batch: &mut DataBatch,
    ) -> Result<()> {
        let BatchEvalCtx {
            chunk,
            env,
            cancel,
            patterns,
        } = *ctx;
        let std::ops::Range { start, end } = range;
        let sel = chunk.selected();
        match self {
            Self::Slot { slot, kind } => {
                let col = chunk
                    .columns()
                    .get(slot.0 as usize)
                    .ok_or_else(|| bad("invalid slot"))?;
                for row in start..end {
                    check_cancel(cancel)?;
                    let physical = sel.get(row)? as usize;
                    let val = col.value(physical)?;
                    match val {
                        BatchValue::Null => {
                            batch.push_projected_fixed(col_idx, BatchValue::Null)?
                        }
                        BatchValue::Int(v)
                            if *kind == Kind::Bool
                                || (kind.is_integer() && *kind != Kind::Uint64) =>
                        {
                            batch.push_projected_int(col_idx, Some(v))?;
                        }
                        BatchValue::UInt(v) if *kind == Kind::Uint64 => {
                            batch.push_projected_uint(col_idx, Some(v))?;
                        }
                        BatchValue::Float(v) if matches!(kind, Kind::Float | Kind::Float32) => {
                            batch.push_projected_float(col_idx, Some(v))?;
                        }
                        BatchValue::Text(s) if kind.is_text() => {
                            batch.push_projected_text(col_idx, Some(s))?;
                        }
                        BatchValue::DateTimeMicros(_) if matches!(kind, Kind::DateTime(_)) => {
                            batch.push_projected_fixed(col_idx, val)?
                        }
                        BatchValue::TimestampMicros(_) if matches!(kind, Kind::Timestamp(_)) => {
                            batch.push_projected_fixed(col_idx, val)?
                        }
                        BatchValue::Binary(_) if kind.is_binary() => {
                            batch.push_projected_fixed(col_idx, val)?
                        }
                        BatchValue::Json(_) if *kind == Kind::Json => {
                            batch.push_projected_fixed(col_idx, val)?
                        }
                        BatchValue::Vector(_) if matches!(kind, Kind::Vector(_)) => {
                            batch.push_projected_fixed(col_idx, val)?
                        }
                        BatchValue::Vector64(_) if matches!(kind, Kind::Vector64(_)) => {
                            batch.push_projected_fixed(col_idx, val)?
                        }
                        BatchValue::DateDays(d) if *kind == Kind::Date => {
                            batch.push_projected_fixed(col_idx, BatchValue::DateDays(d))?;
                        }
                        BatchValue::Decimal(d)
                            if matches!(kind, Kind::Decimal(..))
                                && d.formatted_len().is_some_and(|n| n <= 128) =>
                        {
                            batch.push_projected_fixed(col_idx, BatchValue::Decimal(d))?;
                        }
                        other => {
                            let cell = Self::bounded(other, kind)?;
                            batch.push_projected_exec_value(col_idx, &cell)?;
                        }
                    }
                }
                return Ok(());
            }
            Self::Const(scalar) => {
                let value = scalar.value();
                for _ in start..end {
                    check_cancel(cancel)?;
                    batch.push_projected_exec_value(col_idx, value)?;
                }
                return Ok(());
            }
            Self::ScalarBinary {
                op,
                left,
                right,
                kind,
            } if crate::vector_ops::is_vector(kind) => {
                for row in start..end {
                    check_cancel(cancel)?;
                    let result =
                        Self::vector_arithmetic_at(op, left, right, chunk, sel.get(row)? as usize)?;
                    batch.push_projected_exec_value(col_idx, &result)?;
                }
                return Ok(());
            }
            Self::ScalarFunc { func, args, kind } => {
                if let NativeScalarFunc::VectorMetric { metric, wide } = *func {
                    for row in start..end {
                        check_cancel(cancel)?;
                        let result =
                            Self::metric_at(metric, wide, args, chunk, sel.get(row)? as usize)?;
                        batch.push_projected_value(col_idx, &result)?;
                        #[cfg(test)]
                        {
                            TEST_NATIVE_FUNC_EVALS.set(TEST_NATIVE_FUNC_EVALS.get() + 1);
                            TEST_VECTOR_METRIC_ROWS.set(TEST_VECTOR_METRIC_ROWS.get() + 1);
                        }
                    }
                    return Ok(());
                }
                if let [Self::Slot { slot, .. }] = args.as_slice()
                    && let Some(col) = chunk.columns().get(slot.0 as usize)
                {
                    match func {
                        NativeScalarFunc::Digest(name) => {
                            for row in start..end {
                                check_cancel(cancel)?;
                                let result = match col.value(sel.get(row)? as usize)? {
                                    BatchValue::Null => Cell::Null,
                                    BatchValue::Text(s) => {
                                        crate::string_functions::digest(name, s.as_bytes(), 0)?
                                    }
                                    _ => return Err(bad("digest requires text")),
                                };
                                batch.push_projected_value(col_idx, &result)?;
                                #[cfg(test)]
                                TEST_NATIVE_FUNC_EVALS.set(TEST_NATIVE_FUNC_EVALS.get() + 1);
                            }
                            return Ok(());
                        }
                        NativeScalarFunc::Abs => {
                            if let Some(FixedColumnSlice::Int(vals, validity, base)) =
                                col.flat_fixed_slice()
                            {
                                #[cfg(test)]
                                TEST_NATIVE_FUNC_EVALS
                                    .set(TEST_NATIVE_FUNC_EVALS.get() + (end - start) as u64);
                                for row in start..end {
                                    check_cancel(cancel)?;
                                    let phys = sel.get(row)? as usize;
                                    let valid = validity.is_none_or(|bits| {
                                        let bit = base + phys;
                                        bits[bit / 64] & (1 << (bit % 64)) != 0
                                    });
                                    if !valid {
                                        batch.push_projected_int(col_idx, None)?;
                                    } else {
                                        let v = vals[phys].checked_abs().ok_or_else(|| {
                                            Error::new(
                                                1690,
                                                "22003",
                                                "BIGINT value is out of range",
                                            )
                                        })?;
                                        batch.push_projected_int(col_idx, Some(v))?;
                                    }
                                }
                                return Ok(());
                            }
                            if let Some(FixedColumnSlice::Float(vals, validity, base)) =
                                col.flat_fixed_slice()
                            {
                                #[cfg(test)]
                                TEST_NATIVE_FUNC_EVALS
                                    .set(TEST_NATIVE_FUNC_EVALS.get() + (end - start) as u64);
                                for row in start..end {
                                    check_cancel(cancel)?;
                                    let phys = sel.get(row)? as usize;
                                    let valid = validity.is_none_or(|bits| {
                                        let bit = base + phys;
                                        bits[bit / 64] & (1 << (bit % 64)) != 0
                                    });
                                    if !valid {
                                        batch.push_projected_float(col_idx, None)?;
                                    } else {
                                        batch.push_projected_float(
                                            col_idx,
                                            Some(vals[phys].abs()),
                                        )?;
                                    }
                                }
                                return Ok(());
                            }
                        }
                        NativeScalarFunc::OctetLength => {
                            #[cfg(test)]
                            TEST_NATIVE_FUNC_EVALS
                                .set(TEST_NATIVE_FUNC_EVALS.get() + (end - start) as u64);
                            for row in start..end {
                                check_cancel(cancel)?;
                                let phys = sel.get(row)? as usize;
                                let text = match col.value(phys)? {
                                    BatchValue::Null => {
                                        batch.push_projected_int(col_idx, None)?;
                                        continue;
                                    }
                                    BatchValue::Text(s) => s,
                                    _ => return Err(bad("LENGTH requires text")),
                                };
                                let len = i64::try_from(text.len()).map_err(|_| {
                                    Error::new(1690, "22003", "BIGINT value is out of range")
                                })?;
                                batch.push_projected_int(col_idx, Some(len))?;
                            }
                            return Ok(());
                        }
                        NativeScalarFunc::CharLength => {
                            #[cfg(test)]
                            TEST_NATIVE_FUNC_EVALS
                                .set(TEST_NATIVE_FUNC_EVALS.get() + (end - start) as u64);
                            let is_u64 = *kind == Kind::Uint64;
                            for row in start..end {
                                check_cancel(cancel)?;
                                let phys = sel.get(row)? as usize;
                                let text = match col.value(phys)? {
                                    BatchValue::Null => {
                                        if is_u64 {
                                            batch.push_projected_uint(col_idx, None)?;
                                        } else {
                                            batch.push_projected_int(col_idx, None)?;
                                        }
                                        continue;
                                    }
                                    BatchValue::Text(s) => s,
                                    _ => return Err(bad("CHAR_LENGTH requires text")),
                                };
                                let count = text.chars().count();
                                if is_u64 {
                                    let v = u64::try_from(count).map_err(|_| {
                                        Error::new(1690, "22003", "BIGINT value is out of range")
                                    })?;
                                    batch.push_projected_uint(col_idx, Some(v))?;
                                } else {
                                    let v = i64::try_from(count).map_err(|_| {
                                        Error::new(1690, "22003", "BIGINT value is out of range")
                                    })?;
                                    batch.push_projected_int(col_idx, Some(v))?;
                                }
                            }
                            return Ok(());
                        }
                        NativeScalarFunc::Lower | NativeScalarFunc::Upper => {
                            #[cfg(test)]
                            TEST_NATIVE_FUNC_EVALS
                                .set(TEST_NATIVE_FUNC_EVALS.get() + (end - start) as u64);
                            let to_upper = matches!(func, NativeScalarFunc::Upper);
                            for row in start..end {
                                check_cancel(cancel)?;
                                let phys = sel.get(row)? as usize;
                                let text = match col.value(phys)? {
                                    BatchValue::Null => {
                                        batch.push_projected_text(col_idx, None)?;
                                        continue;
                                    }
                                    BatchValue::Text(s) => s,
                                    _ => {
                                        return Err(bad(if to_upper {
                                            "UPPER requires text"
                                        } else {
                                            "LOWER requires text"
                                        }));
                                    }
                                };
                                let mapped = crate::string_functions::map_case(text, to_upper)?;
                                batch.push_projected_text(col_idx, Some(&mapped))?;
                            }
                            return Ok(());
                        }
                        NativeScalarFunc::Ltrim
                        | NativeScalarFunc::Rtrim
                        | NativeScalarFunc::Trim
                        | NativeScalarFunc::Reverse => {
                            #[cfg(test)]
                            TEST_NATIVE_FUNC_EVALS
                                .set(TEST_NATIVE_FUNC_EVALS.get() + (end - start) as u64);
                            for row in start..end {
                                check_cancel(cancel)?;
                                let phys = sel.get(row)? as usize;
                                let text = match col.value(phys)? {
                                    BatchValue::Null => {
                                        batch.push_projected_text(col_idx, None)?;
                                        continue;
                                    }
                                    BatchValue::Text(s) => s,
                                    _ => return Err(bad("string function requires text")),
                                };
                                match func {
                                    NativeScalarFunc::Ltrim => {
                                        batch.push_projected_text(
                                            col_idx,
                                            Some(text.trim_start_matches(' ')),
                                        )?;
                                    }
                                    NativeScalarFunc::Rtrim => {
                                        batch.push_projected_text(
                                            col_idx,
                                            Some(text.trim_end_matches(' ')),
                                        )?;
                                    }
                                    NativeScalarFunc::Trim => {
                                        batch.push_projected_text(
                                            col_idx,
                                            Some(text.trim_matches(' ')),
                                        )?;
                                    }
                                    NativeScalarFunc::Reverse => {
                                        let rev: String = text.chars().rev().collect();
                                        batch.push_projected_text(col_idx, Some(&rev))?;
                                    }
                                    _ => unreachable!(),
                                }
                            }
                            return Ok(());
                        }
                        NativeScalarFunc::Floor | NativeScalarFunc::Ceil => {
                            let is_floor = matches!(func, NativeScalarFunc::Floor);
                            if *kind == Kind::Float
                                && let Some(FixedColumnSlice::Float(vals, validity, base)) =
                                    col.flat_fixed_slice()
                            {
                                #[cfg(test)]
                                TEST_NATIVE_FUNC_EVALS
                                    .set(TEST_NATIVE_FUNC_EVALS.get() + (end - start) as u64);
                                for row in start..end {
                                    check_cancel(cancel)?;
                                    let phys = sel.get(row)? as usize;
                                    let valid = validity.is_none_or(|bits| {
                                        let bit = base + phys;
                                        bits[bit / 64] & (1 << (bit % 64)) != 0
                                    });
                                    if !valid {
                                        batch.push_projected_float(col_idx, None)?;
                                    } else {
                                        let v = if is_floor {
                                            vals[phys].floor()
                                        } else {
                                            vals[phys].ceil()
                                        };
                                        batch.push_projected_float(col_idx, Some(v))?;
                                    }
                                }
                                return Ok(());
                            }
                            if *kind == Kind::Int
                                && let Some(FixedColumnSlice::Int(vals, validity, base)) =
                                    col.flat_fixed_slice()
                            {
                                #[cfg(test)]
                                TEST_NATIVE_FUNC_EVALS
                                    .set(TEST_NATIVE_FUNC_EVALS.get() + (end - start) as u64);
                                for row in start..end {
                                    check_cancel(cancel)?;
                                    let phys = sel.get(row)? as usize;
                                    let valid = validity.is_none_or(|bits| {
                                        let bit = base + phys;
                                        bits[bit / 64] & (1 << (bit % 64)) != 0
                                    });
                                    if !valid {
                                        batch.push_projected_int(col_idx, None)?;
                                    } else {
                                        batch.push_projected_int(col_idx, Some(vals[phys]))?;
                                    }
                                }
                                return Ok(());
                            }
                        }
                        NativeScalarFunc::Sign => {
                            if *kind == Kind::Int
                                && let Some(FixedColumnSlice::Int(vals, validity, base)) =
                                    col.flat_fixed_slice()
                            {
                                #[cfg(test)]
                                TEST_NATIVE_FUNC_EVALS
                                    .set(TEST_NATIVE_FUNC_EVALS.get() + (end - start) as u64);
                                for row in start..end {
                                    check_cancel(cancel)?;
                                    let phys = sel.get(row)? as usize;
                                    let valid = validity.is_none_or(|bits| {
                                        let bit = base + phys;
                                        bits[bit / 64] & (1 << (bit % 64)) != 0
                                    });
                                    if !valid {
                                        batch.push_projected_int(col_idx, None)?;
                                    } else {
                                        let v = vals[phys];
                                        let s = if v > 0 {
                                            1
                                        } else if v < 0 {
                                            -1
                                        } else {
                                            0
                                        };
                                        batch.push_projected_int(col_idx, Some(s))?;
                                    }
                                }
                                return Ok(());
                            }
                            if *kind == Kind::Int
                                && let Some(FixedColumnSlice::Float(vals, validity, base)) =
                                    col.flat_fixed_slice()
                            {
                                #[cfg(test)]
                                TEST_NATIVE_FUNC_EVALS
                                    .set(TEST_NATIVE_FUNC_EVALS.get() + (end - start) as u64);
                                for row in start..end {
                                    check_cancel(cancel)?;
                                    let phys = sel.get(row)? as usize;
                                    let valid = validity.is_none_or(|bits| {
                                        let bit = base + phys;
                                        bits[bit / 64] & (1 << (bit % 64)) != 0
                                    });
                                    if !valid {
                                        batch.push_projected_int(col_idx, None)?;
                                    } else {
                                        let v = vals[phys];
                                        let s = if v > 0.0 {
                                            1
                                        } else if v < 0.0 {
                                            -1
                                        } else {
                                            0
                                        };
                                        batch.push_projected_int(col_idx, Some(s))?;
                                    }
                                }
                                return Ok(());
                            }
                        }
                        NativeScalarFunc::Sqrt => {
                            if *kind == Kind::Float
                                && let Some(FixedColumnSlice::Float(vals, validity, base)) =
                                    col.flat_fixed_slice()
                            {
                                #[cfg(test)]
                                TEST_NATIVE_FUNC_EVALS
                                    .set(TEST_NATIVE_FUNC_EVALS.get() + (end - start) as u64);
                                for row in start..end {
                                    check_cancel(cancel)?;
                                    let phys = sel.get(row)? as usize;
                                    let valid = validity.is_none_or(|bits| {
                                        let bit = base + phys;
                                        bits[bit / 64] & (1 << (bit % 64)) != 0
                                    });
                                    if !valid || vals[phys] < 0.0 {
                                        batch.push_projected_float(col_idx, None)?;
                                    } else {
                                        batch.push_projected_float(
                                            col_idx,
                                            Some(vals[phys].sqrt()),
                                        )?;
                                    }
                                }
                                return Ok(());
                            }
                            if *kind == Kind::Float
                                && let Some(FixedColumnSlice::Int(vals, validity, base)) =
                                    col.flat_fixed_slice()
                            {
                                #[cfg(test)]
                                TEST_NATIVE_FUNC_EVALS
                                    .set(TEST_NATIVE_FUNC_EVALS.get() + (end - start) as u64);
                                for row in start..end {
                                    check_cancel(cancel)?;
                                    let phys = sel.get(row)? as usize;
                                    let valid = validity.is_none_or(|bits| {
                                        let bit = base + phys;
                                        bits[bit / 64] & (1 << (bit % 64)) != 0
                                    });
                                    if !valid || vals[phys] < 0 {
                                        batch.push_projected_float(col_idx, None)?;
                                    } else {
                                        batch.push_projected_float(
                                            col_idx,
                                            Some((vals[phys] as f64).sqrt()),
                                        )?;
                                    }
                                }
                                return Ok(());
                            }
                        }
                        NativeScalarFunc::Empty => {
                            #[cfg(test)]
                            TEST_NATIVE_FUNC_EVALS
                                .set(TEST_NATIVE_FUNC_EVALS.get() + (end - start) as u64);
                            for row in start..end {
                                check_cancel(cancel)?;
                                let phys = sel.get(row)? as usize;
                                let val = match col.value(phys)? {
                                    BatchValue::Null => Cell::Null,
                                    BatchValue::Text(s) => Cell::Int(i64::from(s.is_empty())),
                                    _ => return Err(bad("EMPTY requires text")),
                                };
                                batch.push_projected_exec_value(col_idx, &val)?;
                            }
                            return Ok(());
                        }
                        NativeScalarFunc::Ascii => {
                            #[cfg(test)]
                            TEST_NATIVE_FUNC_EVALS
                                .set(TEST_NATIVE_FUNC_EVALS.get() + (end - start) as u64);
                            for row in start..end {
                                check_cancel(cancel)?;
                                let phys = sel.get(row)? as usize;
                                let val = match col.value(phys)? {
                                    BatchValue::Null => Cell::Null,
                                    BatchValue::Text(s) => Cell::Int(i64::from(
                                        s.as_bytes().first().copied().unwrap_or(0),
                                    )),
                                    _ => return Err(bad("ASCII requires text")),
                                };
                                batch.push_projected_exec_value(col_idx, &val)?;
                            }
                            return Ok(());
                        }
                        NativeScalarFunc::VectorMetric { .. }
                        | NativeScalarFunc::Coalesce
                        | NativeScalarFunc::NullIf
                        | NativeScalarFunc::Concat
                        | NativeScalarFunc::ConcatWs
                        | NativeScalarFunc::Replace
                        | NativeScalarFunc::StartsWith
                        | NativeScalarFunc::EndsWith
                        | NativeScalarFunc::Strcmp => {}
                    }
                } else if matches!(func, NativeScalarFunc::Coalesce)
                    && let [Self::Slot { slot, .. }, Self::Const(fallback)] = args.as_slice()
                    && let Some(col) = chunk.columns().get(slot.0 as usize)
                {
                    if let (
                        Some(FixedColumnSlice::Int(vals, validity, base)),
                        Cell::Int(default_val),
                    ) = (col.flat_fixed_slice(), fallback.value())
                    {
                        #[cfg(test)]
                        TEST_NATIVE_FUNC_EVALS
                            .set(TEST_NATIVE_FUNC_EVALS.get() + (end - start) as u64);
                        let dv = *default_val;
                        for row in start..end {
                            check_cancel(cancel)?;
                            let phys = sel.get(row)? as usize;
                            let valid = validity.is_none_or(|bits| {
                                let bit = base + phys;
                                bits[bit / 64] & (1 << (bit % 64)) != 0
                            });
                            batch.push_projected_int(
                                col_idx,
                                Some(if valid { vals[phys] } else { dv }),
                            )?;
                        }
                        return Ok(());
                    }
                    if kind.is_text()
                        && let Cell::Text(default_text) = fallback.value()
                    {
                        #[cfg(test)]
                        TEST_NATIVE_FUNC_EVALS
                            .set(TEST_NATIVE_FUNC_EVALS.get() + (end - start) as u64);
                        for row in start..end {
                            check_cancel(cancel)?;
                            let phys = sel.get(row)? as usize;
                            let out = match col.value(phys)? {
                                BatchValue::Null => default_text.as_str(),
                                BatchValue::Text(s) => s,
                                _ => return Err(bad("COALESCE text mismatch")),
                            };
                            batch.push_projected_text(col_idx, Some(out))?;
                        }
                        return Ok(());
                    }
                }
            }
            Self::Add { left, right, plan }
            | Self::Subtract { left, right, plan }
            | Self::Multiply { left, right, plan }
                if *plan.result() == Kind::Int
                    && left.kind().is_integer()
                    && *left.kind() != Kind::Uint64
                    && right.kind().is_integer()
                    && *right.kind() != Kind::Uint64 =>
            {
                if let (Self::Slot { slot: lslot, .. }, Self::Const(rscalar)) =
                    (left.as_ref(), right.as_ref())
                    && let Cell::Int(rv) = rscalar.value()
                    && let Some(col) = chunk.columns().get(lslot.0 as usize)
                    && let Some(FixedColumnSlice::Int(vals, validity, base)) =
                        col.flat_fixed_slice()
                {
                    let is_add = matches!(self, Self::Add { .. });
                    let is_sub = matches!(self, Self::Subtract { .. });
                    let rv = *rv;
                    for row in start..end {
                        check_cancel(cancel)?;
                        let phys = sel.get(row)? as usize;
                        let valid = validity.is_none_or(|bits| {
                            let bit = base + phys;
                            bits[bit / 64] & (1 << (bit % 64)) != 0
                        });
                        if !valid {
                            batch.push_projected_int(col_idx, None)?;
                        } else {
                            let res = if is_add {
                                vals[phys].checked_add(rv)
                            } else if is_sub {
                                vals[phys].checked_sub(rv)
                            } else {
                                vals[phys].checked_mul(rv)
                            };
                            let v = res.ok_or_else(|| {
                                Error::new(1690, "22003", "BIGINT value is out of range")
                            })?;
                            batch.push_projected_int(col_idx, Some(v))?;
                        }
                    }
                    return Ok(());
                }
                if let (Self::Slot { slot: lslot, .. }, Self::Slot { slot: rslot, .. }) =
                    (left.as_ref(), right.as_ref())
                    && let (Some(lcol), Some(rcol)) = (
                        chunk.columns().get(lslot.0 as usize),
                        chunk.columns().get(rslot.0 as usize),
                    )
                    && let (
                        Some(FixedColumnSlice::Int(lvals, lval, lbase)),
                        Some(FixedColumnSlice::Int(rvals, rval, rbase)),
                    ) = (lcol.flat_fixed_slice(), rcol.flat_fixed_slice())
                {
                    let is_add = matches!(self, Self::Add { .. });
                    let is_sub = matches!(self, Self::Subtract { .. });
                    for row in start..end {
                        check_cancel(cancel)?;
                        let phys = sel.get(row)? as usize;
                        let lv_ok = lval.is_none_or(|bits| {
                            let bit = lbase + phys;
                            bits[bit / 64] & (1 << (bit % 64)) != 0
                        });
                        let rv_ok = rval.is_none_or(|bits| {
                            let bit = rbase + phys;
                            bits[bit / 64] & (1 << (bit % 64)) != 0
                        });
                        if !lv_ok || !rv_ok {
                            batch.push_projected_int(col_idx, None)?;
                        } else {
                            let res = if is_add {
                                lvals[phys].checked_add(rvals[phys])
                            } else if is_sub {
                                lvals[phys].checked_sub(rvals[phys])
                            } else {
                                lvals[phys].checked_mul(rvals[phys])
                            };
                            let v = res.ok_or_else(|| {
                                Error::new(1690, "22003", "BIGINT value is out of range")
                            })?;
                            batch.push_projected_int(col_idx, Some(v))?;
                        }
                    }
                    return Ok(());
                }
            }
            Self::Add { left, right, plan }
            | Self::Subtract { left, right, plan }
            | Self::Multiply { left, right, plan }
                if *plan.result() == Kind::Float
                    && *left.kind() == Kind::Float
                    && *right.kind() == Kind::Float =>
            {
                let is_add = matches!(self, Self::Add { .. });
                let is_sub = matches!(self, Self::Subtract { .. });
                if let (Self::Slot { slot: lslot, .. }, Self::Slot { slot: rslot, .. }) =
                    (left.as_ref(), right.as_ref())
                    && let (Some(lcol), Some(rcol)) = (
                        chunk.columns().get(lslot.0 as usize),
                        chunk.columns().get(rslot.0 as usize),
                    )
                    && let (
                        Some(FixedColumnSlice::Float(lvals, lval, lbase)),
                        Some(FixedColumnSlice::Float(rvals, rval, rbase)),
                    ) = (lcol.flat_fixed_slice(), rcol.flat_fixed_slice())
                {
                    for row in start..end {
                        check_cancel(cancel)?;
                        let phys = sel.get(row)? as usize;
                        let lv_ok = lval.is_none_or(|bits| {
                            let bit = lbase + phys;
                            bits[bit / 64] & (1 << (bit % 64)) != 0
                        });
                        let rv_ok = rval.is_none_or(|bits| {
                            let bit = rbase + phys;
                            bits[bit / 64] & (1 << (bit % 64)) != 0
                        });
                        if !lv_ok || !rv_ok {
                            batch.push_projected_float(col_idx, None)?;
                        } else {
                            let v = if is_add {
                                lvals[phys] + rvals[phys]
                            } else if is_sub {
                                lvals[phys] - rvals[phys]
                            } else {
                                lvals[phys] * rvals[phys]
                            };
                            if !v.is_finite() {
                                return Err(Error::new(
                                    1690,
                                    "22003",
                                    "DOUBLE value is out of range",
                                ));
                            }
                            batch.push_projected_float(col_idx, Some(v))?;
                        }
                    }
                    return Ok(());
                }
            }
            _ => {}
        }
        for row in start..end {
            check_cancel(cancel)?;
            let physical = sel.get(row)? as usize;
            let cell = self.row_with_env(chunk, physical, env, cancel, patterns)?;
            batch.push_projected_exec_value(col_idx, &cell)?;
        }
        Ok(())
    }
}

impl BoundExpr {
    /// Output uses the input physical row domain. Only selected positions are evaluated.
    #[cfg(test)]
    pub(super) fn eval(
        &self,
        chunk: &DataChunk,
        scratch: &mut ExprScratch,
        cancel: &AtomicBool,
    ) -> Result<ChunkVector> {
        check_cancel(cancel)?;
        scratch.check(chunk)?;
        let len = chunk.physical_len() as usize;
        let temporary = self
            .depth(1)?
            .checked_mul(16384)
            .ok_or_else(|| Error::resource("expression budget overflow"))?;
        let bytes = len
            .checked_mul(512)
            .and_then(|n| n.checked_add(temporary))
            .ok_or_else(|| Error::resource("expression budget overflow"))?;
        let ticket = scratch.budget.reserve(bytes)?;
        let mut values = vec![Cell::Null; len];
        for i in 0..chunk.selected().len() {
            check_cancel(cancel)?;
            let row = chunk.selected().get(i)? as usize;
            values[row] = self.row(chunk, row)?;
        }
        let mut out = DataBatch::new_empty(&super::schema(vec![self.kind().clone()]), None)?;
        for value in &values {
            check_cancel(cancel)?;
            out.push_projected_exec_value(0, value)?;
            out.finish_projected_row();
        }
        drop(values);
        let output = ChunkVector::from_batch(out, ticket)?;
        check_cancel(cancel)?;
        Ok(output)
    }
}

pub(super) enum LikeMatcher {
    AnyNonNull,
    Exact(String),
    Prefix(String),
    Suffix(String),
    Contains(Vec<u8>),
    Segments {
        prefix: Option<Vec<u8>>,
        mids: Vec<Vec<u8>>,
        suffix: Option<Vec<u8>>,
    },
    Program {
        pattern: String,
        escape: char,
    },
}

impl LikeMatcher {
    pub(super) fn compile(pattern: String, escape: char) -> Self {
        if !pattern.contains(['_', escape]) {
            if !pattern.contains('%') {
                return Self::Exact(pattern);
            }
            let parts: Vec<&str> = pattern.split('%').collect();
            if parts.iter().all(|p| p.is_empty()) {
                return Self::AnyNonNull;
            }
            if parts.len() == 2 && !parts[0].is_empty() && parts[1].is_empty() {
                return Self::Prefix(parts[0].to_owned());
            }
            if parts.len() == 2 && parts[0].is_empty() && !parts[1].is_empty() {
                return Self::Suffix(parts[1].to_owned());
            }
            if parts.len() == 3
                && parts[0].is_empty()
                && parts[2].is_empty()
                && !parts[1].is_empty()
            {
                return Self::Contains(parts[1].as_bytes().to_vec());
            }
            let prefix = (!parts[0].is_empty()).then(|| parts[0].as_bytes().to_vec());
            let suffix = parts
                .last()
                .filter(|s| !s.is_empty())
                .map(|s| s.as_bytes().to_vec());
            let mid_end = parts.len().saturating_sub(1);
            let mids = parts[1..mid_end]
                .iter()
                .filter(|s| !s.is_empty())
                .map(|s| s.as_bytes().to_vec())
                .collect();
            return Self::Segments {
                prefix,
                mids,
                suffix,
            };
        }
        Self::Program { pattern, escape }
    }

    fn matches(
        &self,
        text: &str,
        cancel: &AtomicBool,
        patterns: &crate::like::Patterns,
    ) -> Result<bool> {
        match self {
            Self::AnyNonNull => Ok(true),
            Self::Exact(lit) => Ok(text == lit),
            Self::Prefix(p) => Ok(text.starts_with(p)),
            Self::Suffix(s) => Ok(text.ends_with(s)),
            Self::Contains(sub) => Ok(memchr::memmem::find(text.as_bytes(), sub).is_some()),
            Self::Segments {
                prefix,
                mids,
                suffix,
            } => {
                let bytes = text.as_bytes();
                let mut start = 0usize;
                if let Some(p) = prefix {
                    if !bytes.starts_with(p) {
                        return Ok(false);
                    }
                    start = p.len();
                }
                let mut end = bytes.len();
                if let Some(s) = suffix {
                    if bytes[start..].len() < s.len() || !bytes[start..].ends_with(s) {
                        return Ok(false);
                    }
                    end -= s.len();
                }
                for mid in mids {
                    let Some(found) = memchr::memmem::find(&bytes[start..end], mid) else {
                        return Ok(false);
                    };
                    start += found + mid.len();
                }
                Ok(true)
            }
            Self::Program { pattern, escape } => {
                crate::like::matches(text, pattern, *escape, false, cancel, patterns)
            }
        }
    }
}

pub(super) enum BoundPredicate {
    Compare {
        left: Box<BoundExpr>,
        op: BinaryOperator,
        right: Box<BoundExpr>,
    },
    IsNull {
        expr: Box<BoundExpr>,
        negated: bool,
    },
    Like {
        expr: Box<BoundExpr>,
        matcher: LikeMatcher,
        negated: bool,
    },
    Between {
        expr: Box<BoundExpr>,
        low: Box<BoundExpr>,
        high: Box<BoundExpr>,
        negated: bool,
    },
    InList {
        expr: Box<BoundExpr>,
        list: Vec<BoundExpr>,
        const_atoms: Option<HashSet<KeyAtom>>,
        has_null_const: bool,
        negated: bool,
    },
    Not(Box<Self>),
    And(Box<Self>, Box<Self>),
    Or(Box<Self>, Box<Self>),
    Expr(Box<BoundExpr>),
}
/// FLOAT/FLOAT32 compared with a numeric literal uses that float type's
/// rounding. `0.1` and `0.10000000001` both match a FLOAT32 0.1. A FLOAT
/// literal such as a bound parameter is narrowed to FLOAT32 the same way.
/// An integer literal stays exact, so 16777217 does not match stored 16777216.
/// A FLOAT column is not narrowed: `x = d` keeps double precision.
fn align_float_compare(cell: &mut Cell, kind: &Kind, other: &Kind, literal: bool) -> Result<()> {
    if *cell == Cell::Null {
        return Ok(());
    }
    if matches!(kind, Kind::Decimal(..)) && matches!(other, Kind::Float | Kind::Float32) {
        let taken = std::mem::replace(cell, Cell::Null);
        *cell = crate::numeric_cast::cast(taken, other)?;
        return Ok(());
    }
    if literal && *kind == Kind::Float && *other == Kind::Float32 {
        let Cell::Float(value) = cell else {
            return Ok(());
        };
        let rounded = *value as f32;
        if !rounded.is_finite() {
            return Err(Error::unsupported("FLOAT comparison literal out of range"));
        }
        *value = f64::from(rounded);
    }
    Ok(())
}

pub(super) fn calendar_text_comparison(text: &Kind, calendar: &Kind) -> bool {
    text.is_text()
        && matches!(
            calendar,
            Kind::Date | Kind::DateTime(_) | Kind::Timestamp(_)
        )
}

fn predicate_order(
    mut left: Cell,
    mut right: Cell,
    left_expr: &BoundExpr,
    right_expr: &BoundExpr,
    env: &EvalEnv<'_>,
) -> Result<Option<Ordering>> {
    align_float_compare(
        &mut left,
        left_expr.kind(),
        right_expr.kind(),
        matches!(left_expr, BoundExpr::Const(_)),
    )?;
    align_float_compare(
        &mut right,
        right_expr.kind(),
        left_expr.kind(),
        matches!(right_expr, BoundExpr::Const(_)),
    )?;
    calendar_order(left, right, left_expr.kind(), right_expr.kind(), env)
}

fn calendar_order(
    mut left: Cell,
    mut right: Cell,
    left_kind: &Kind,
    right_kind: &Kind,
    env: &EvalEnv<'_>,
) -> Result<Option<Ordering>> {
    let align = |cell: &mut Cell, kind: &Kind, other: &Kind| -> Result<()> {
        if calendar_text_comparison(kind, other) && matches!(cell, Cell::Text(_)) {
            let value = std::mem::replace(cell, Cell::Null);
            *cell = match other {
                Kind::Date => crate::date::comparison(value)?,
                Kind::DateTime(scale) => crate::datetime::comparison(value, *scale)?,
                Kind::Timestamp(scale) => {
                    let utc = crate::time_zone::TimeZone::utc();
                    let zone = env.context.map_or(&utc, |context| context.time_zone);
                    crate::timestamp::comparison(value, *scale, zone)?
                }
                _ => unreachable!("calendar comparison target"),
            };
        }
        Ok(())
    };
    align(&mut left, left_kind, right_kind)?;
    align(&mut right, right_kind, left_kind)?;
    if left == Cell::Null || right == Cell::Null {
        return Ok(None);
    }
    crate::expr::compare(&left, &right).map(Some)
}

impl BoundPredicate {
    pub(super) fn uses_calendar_text(&self) -> bool {
        let mixed = |left: &BoundExpr, right: &BoundExpr| {
            calendar_text_comparison(left.kind(), right.kind())
                || calendar_text_comparison(right.kind(), left.kind())
        };
        match self {
            Self::Compare { left, right, .. } => mixed(left, right),
            Self::Between {
                expr, low, high, ..
            } => mixed(expr, low) || mixed(expr, high),
            Self::InList { expr, list, .. } => list.iter().any(|item| mixed(expr, item)),
            _ => false,
        }
    }

    pub(super) fn like(expr: Box<BoundExpr>, pattern: String, escape: char, negated: bool) -> Self {
        Self::Like {
            expr,
            matcher: LikeMatcher::compile(pattern, escape),
            negated,
        }
    }

    pub(super) fn depth(&self, depth: usize) -> Result<usize> {
        if depth > MAX_BOUND_EXPR_DEPTH {
            return Err(Error::unsupported("predicate nesting exceeds fixed domain"));
        }
        match self {
            Self::Compare { left, right, .. } => {
                Ok(left.depth(depth + 1)?.max(right.depth(depth + 1)?))
            }
            Self::IsNull { expr, .. } | Self::Like { expr, .. } => expr.depth(depth + 1),
            Self::Between {
                expr, low, high, ..
            } => Ok(expr
                .depth(depth + 1)?
                .max(low.depth(depth + 1)?)
                .max(high.depth(depth + 1)?)),
            Self::InList { expr, list, .. } => {
                let mut d = expr.depth(depth + 1)?;
                for item in list {
                    d = d.max(item.depth(depth + 1)?);
                }
                Ok(d)
            }
            Self::Not(inner) => inner.depth(depth + 1),
            Self::And(left, right) | Self::Or(left, right) => {
                Ok(left.depth(depth + 1)?.max(right.depth(depth + 1)?))
            }
            Self::Expr(expr) => expr.depth(depth + 1),
        }
    }
    #[cfg(test)]
    pub(super) fn row(&self, chunk: &DataChunk, physical: usize) -> Result<Option<bool>> {
        self.row_with(
            chunk,
            physical,
            &AtomicBool::new(false),
            &crate::like::Patterns::default(),
        )
    }
    #[cfg(test)]
    pub(super) fn row_with(
        &self,
        chunk: &DataChunk,
        physical: usize,
        cancel: &AtomicBool,
        patterns: &crate::like::Patterns,
    ) -> Result<Option<bool>> {
        self.row_with_env(chunk, physical, &EvalEnv::default(), cancel, patterns)
    }
    pub(super) fn row_with_env(
        &self,
        chunk: &DataChunk,
        physical: usize,
        env: &EvalEnv<'_>,
        cancel: &AtomicBool,
        patterns: &crate::like::Patterns,
    ) -> Result<Option<bool>> {
        match self {
            Self::Compare { left, op, right } => {
                let a = left.row_with_env(chunk, physical, env, cancel, patterns)?;
                let b = right.row_with_env(chunk, physical, env, cancel, patterns)?;
                predicate_order(a, b, left, right, env)?
                    .map(|order| crate::expr::comparison_matches(order, op))
                    .transpose()
            }
            Self::IsNull { expr, negated } => {
                let is_null =
                    expr.row_with_env(chunk, physical, env, cancel, patterns)? == Cell::Null;
                Ok(Some(if *negated { !is_null } else { is_null }))
            }
            Self::Like {
                expr,
                matcher,
                negated,
            } => {
                let value = expr.row_with_env(chunk, physical, env, cancel, patterns)?;
                match value {
                    Cell::Null => Ok(None),
                    Cell::Text(text) => {
                        let matched = matcher.matches(&text, cancel, patterns)?;
                        Ok(Some(if *negated { !matched } else { matched }))
                    }
                    _ => Err(bad("LIKE requires text")),
                }
            }
            Self::Between {
                expr,
                low,
                high,
                negated,
            } => {
                let mut v = expr.row_with_env(chunk, physical, env, cancel, patterns)?;
                let mut lo = low.row_with_env(chunk, physical, env, cancel, patterns)?;
                let mut hi = high.row_with_env(chunk, physical, env, cancel, patterns)?;
                align_float_compare(
                    &mut lo,
                    low.kind(),
                    expr.kind(),
                    matches!(low.as_ref(), BoundExpr::Const(_)),
                )?;
                align_float_compare(
                    &mut hi,
                    high.kind(),
                    expr.kind(),
                    matches!(high.as_ref(), BoundExpr::Const(_)),
                )?;
                align_float_compare(
                    &mut v,
                    expr.kind(),
                    low.kind(),
                    matches!(expr.as_ref(), BoundExpr::Const(_)),
                )?;
                let ge = calendar_order(v.clone(), lo, expr.kind(), low.kind(), env)?
                    .map(Ordering::is_ge);
                let le = calendar_order(v, hi, expr.kind(), high.kind(), env)?.map(Ordering::is_le);
                let inside = match (ge, le) {
                    (Some(false), _) | (_, Some(false)) => Some(false),
                    (Some(true), Some(true)) => Some(true),
                    _ => None,
                };
                Ok(inside.map(|b| if *negated { !b } else { b }))
            }
            Self::InList {
                expr,
                list,
                const_atoms,
                has_null_const,
                negated,
            } => {
                if const_atoms.as_ref().is_some_and(HashSet::is_empty) && !has_null_const {
                    return Ok(Some(*negated));
                }
                if const_atoms.is_none() && list.is_empty() && !has_null_const {
                    return Ok(Some(*negated));
                }
                let v = expr.row_with_env(chunk, physical, env, cancel, patterns)?;
                if v == Cell::Null && !self.uses_calendar_text() {
                    return Ok(None);
                }
                if let Some(set) = const_atoms {
                    if v == Cell::Null {
                        return Ok(None);
                    }
                    let matched = set.contains(&canonical_atom(&v)?);
                    return Ok(if matched {
                        Some(!negated)
                    } else if *has_null_const {
                        None
                    } else {
                        Some(*negated)
                    });
                }
                let mut saw_null = *has_null_const;
                for item in list {
                    let item_val = item.row_with_env(chunk, physical, env, cancel, patterns)?;
                    match predicate_order(v.clone(), item_val, expr, item, env)? {
                        Some(Ordering::Equal) => return Ok(Some(!negated)),
                        None => saw_null = true,
                        _ => {}
                    }
                }
                Ok(if saw_null { None } else { Some(*negated) })
            }
            Self::Not(inner) => Ok(inner
                .row_with_env(chunk, physical, env, cancel, patterns)?
                .map(|b| !b)),
            Self::And(left, right) => {
                // The scalar owner evaluates every AND operand, including after FALSE.
                let a = left.row_with_env(chunk, physical, env, cancel, patterns)?;
                let b = right.row_with_env(chunk, physical, env, cancel, patterns)?;
                Ok(if a == Some(false) || b == Some(false) {
                    Some(false)
                } else if a.is_none() || b.is_none() {
                    None
                } else {
                    Some(true)
                })
            }
            Self::Or(left, right) => {
                let a = left.row_with_env(chunk, physical, env, cancel, patterns)?;
                let b = right.row_with_env(chunk, physical, env, cancel, patterns)?;
                Ok(if a == Some(true) || b == Some(true) {
                    Some(true)
                } else if a.is_none() || b.is_none() {
                    None
                } else {
                    Some(false)
                })
            }
            Self::Expr(expr) => {
                let cell = expr.row_with_env(chunk, physical, env, cancel, patterns)?;
                crate::expr::truth(cell)
            }
        }
    }
    /// Returns indices in the logical domain expected by DataChunk::select.
    #[cfg(test)]
    pub(super) fn select(
        &self,
        chunk: &DataChunk,
        scratch: &mut ExprScratch,
        cancel: &AtomicBool,
    ) -> Result<SelectionVector> {
        self.select_with_env(
            chunk,
            scratch,
            &EvalEnv {
                division_by_zero_is_error: scratch.division_by_zero_is_error,
                subqueries: None,
                context: None,
                view: None,
                fulltext: None,
            },
            cancel,
        )
    }
    pub(super) fn try_remap_slots(&mut self, map: &[SlotId]) -> bool {
        if !self.can_remap_slots(map) {
            return false;
        }
        self.remap_slots_in_place(map);
        true
    }

    pub(super) fn is_infallible_for_pushdown(&self) -> bool {
        match self {
            Self::IsNull { expr, .. } => expr.is_infallible_for_pushdown(),
            Self::Compare { left, right, .. } => {
                left.is_infallible_for_pushdown() && right.is_infallible_for_pushdown()
            }
            Self::Not(inner) => inner.is_infallible_for_pushdown(),
            Self::And(left, right) | Self::Or(left, right) => {
                left.is_infallible_for_pushdown() && right.is_infallible_for_pushdown()
            }
            _ => false,
        }
    }

    pub(super) fn references_any_slot(&self) -> bool {
        match self {
            Self::IsNull { expr, .. } => expr.references_any_slot(),
            Self::Compare { left, right, .. } => {
                left.references_any_slot() || right.references_any_slot()
            }
            Self::Not(inner) => inner.references_any_slot(),
            Self::And(left, right) | Self::Or(left, right) => {
                left.references_any_slot() || right.references_any_slot()
            }
            Self::Expr(expr) => expr.references_any_slot(),
            _ => true,
        }
    }

    pub(super) fn try_remap_optional_slots(&mut self, map: &[Option<SlotId>]) -> bool {
        if !self.can_remap_optional_slots(map) {
            return false;
        }
        self.remap_optional_slots_in_place(map);
        true
    }

    fn can_remap_optional_slots(&self, map: &[Option<SlotId>]) -> bool {
        match self {
            Self::IsNull { expr, .. } => expr.can_remap_optional_slots(map),
            Self::Compare { left, right, .. } => {
                left.can_remap_optional_slots(map) && right.can_remap_optional_slots(map)
            }
            Self::Not(inner) => inner.can_remap_optional_slots(map),
            Self::And(left, right) | Self::Or(left, right) => {
                left.can_remap_optional_slots(map) && right.can_remap_optional_slots(map)
            }
            _ => false,
        }
    }

    fn remap_optional_slots_in_place(&mut self, map: &[Option<SlotId>]) {
        match self {
            Self::IsNull { expr, .. } => expr.remap_optional_slots_in_place(map),
            Self::Compare { left, right, .. } => {
                left.remap_optional_slots_in_place(map);
                right.remap_optional_slots_in_place(map);
            }
            Self::Not(inner) => inner.remap_optional_slots_in_place(map),
            Self::And(left, right) | Self::Or(left, right) => {
                left.remap_optional_slots_in_place(map);
                right.remap_optional_slots_in_place(map);
            }
            _ => {}
        }
    }

    fn can_remap_slots(&self, map: &[SlotId]) -> bool {
        match self {
            Self::IsNull { expr, .. } => expr.can_remap_slots(map),
            Self::Compare { left, right, .. } => {
                left.can_remap_slots(map) && right.can_remap_slots(map)
            }
            Self::Not(inner) => inner.can_remap_slots(map),
            Self::And(left, right) | Self::Or(left, right) => {
                left.can_remap_slots(map) && right.can_remap_slots(map)
            }
            _ => false,
        }
    }

    fn remap_slots_in_place(&mut self, map: &[SlotId]) {
        match self {
            Self::IsNull { expr, .. } => expr.remap_slots_in_place(map),
            Self::Compare { left, right, .. } => {
                left.remap_slots_in_place(map);
                right.remap_slots_in_place(map);
            }
            Self::Not(inner) => inner.remap_slots_in_place(map),
            Self::And(left, right) | Self::Or(left, right) => {
                left.remap_slots_in_place(map);
                right.remap_slots_in_place(map);
            }
            _ => {}
        }
    }

    fn supports_infallible_fast_select(&self, chunk: &DataChunk) -> bool {
        match self {
            Self::IsNull { expr, .. } => {
                matches!(expr.as_ref(), BoundExpr::Slot { slot, .. } if chunk.columns().get(slot.0 as usize).and_then(|c| c.flat_validity()).is_some())
            }
            Self::Compare { left, op, right } => {
                Self::fast_compare_spec(left, op, right, chunk).is_some()
                    || Self::fast_col_compare_spec(left, op, right, chunk).is_some()
            }
            Self::And(left, right) => {
                left.supports_infallible_fast_select(chunk)
                    && right.supports_infallible_fast_select(chunk)
            }
            _ => false,
        }
    }

    fn fast_col_compare_spec(
        left: &BoundExpr,
        op: &BinaryOperator,
        right: &BoundExpr,
        chunk: &DataChunk,
    ) -> Option<(usize, usize, BinaryOperator)> {
        if !matches!(
            op,
            BinaryOperator::Eq
                | BinaryOperator::NotEq
                | BinaryOperator::Lt
                | BinaryOperator::LtEq
                | BinaryOperator::Gt
                | BinaryOperator::GtEq
        ) {
            return None;
        }
        let (
            BoundExpr::Slot {
                slot: lslot,
                kind: lkind,
            },
            BoundExpr::Slot {
                slot: rslot,
                kind: rkind,
            },
        ) = (left, right)
        else {
            return None;
        };
        let lslice = chunk.columns().get(lslot.0 as usize)?.flat_fixed_slice()?;
        let rslice = chunk.columns().get(rslot.0 as usize)?.flat_fixed_slice()?;
        let compatible = match (lslice, rslice, lkind, rkind) {
            (FixedColumnSlice::Int(..), FixedColumnSlice::Int(..), lk, rk)
                if lk.is_integer()
                    && *lk != Kind::Uint64
                    && rk.is_integer()
                    && *rk != Kind::Uint64 =>
            {
                true
            }
            (
                FixedColumnSlice::UInt(..),
                FixedColumnSlice::UInt(..),
                Kind::Uint64,
                Kind::Uint64,
            ) => true,
            (
                FixedColumnSlice::Float(..),
                FixedColumnSlice::Float(..),
                Kind::Float,
                Kind::Float,
            ) => true,
            (
                FixedColumnSlice::DateDays(..),
                FixedColumnSlice::DateDays(..),
                Kind::Date,
                Kind::Date,
            ) => true,
            _ => false,
        };
        compatible.then_some((lslot.0 as usize, rslot.0 as usize, op.clone()))
    }

    fn flip_cmp_op(op: &BinaryOperator) -> Option<BinaryOperator> {
        Some(match op {
            BinaryOperator::Eq => BinaryOperator::Eq,
            BinaryOperator::NotEq => BinaryOperator::NotEq,
            BinaryOperator::Lt => BinaryOperator::Gt,
            BinaryOperator::LtEq => BinaryOperator::GtEq,
            BinaryOperator::Gt => BinaryOperator::Lt,
            BinaryOperator::GtEq => BinaryOperator::LtEq,
            _ => return None,
        })
    }

    fn fast_compare_spec<'a>(
        left: &'a BoundExpr,
        op: &BinaryOperator,
        right: &'a BoundExpr,
        chunk: &'a DataChunk,
    ) -> Option<(usize, BinaryOperator, &'a Kind, &'a TypedScalar)> {
        if !matches!(
            op,
            BinaryOperator::Eq
                | BinaryOperator::NotEq
                | BinaryOperator::Lt
                | BinaryOperator::LtEq
                | BinaryOperator::Gt
                | BinaryOperator::GtEq
        ) {
            return None;
        }
        let (slot_idx, slot_kind, cmp_op, scalar) = match (left, right) {
            (BoundExpr::Slot { slot, kind }, BoundExpr::Const(scalar)) => {
                (slot.0 as usize, kind, op.clone(), scalar)
            }
            (BoundExpr::Const(scalar), BoundExpr::Slot { slot, kind }) => {
                (slot.0 as usize, kind, Self::flip_cmp_op(op)?, scalar)
            }
            _ => return None,
        };
        let col = chunk.columns().get(slot_idx)?;
        let slice = col.flat_fixed_slice()?;
        let compatible = match (slice, slot_kind, scalar.kind(), scalar.value()) {
            (_, _, _, Cell::Null) => true,
            (FixedColumnSlice::Int(..), lk, rk, Cell::Int(_))
                if lk.is_integer()
                    && *lk != Kind::Uint64
                    && rk.is_integer()
                    && *rk != Kind::Uint64 =>
            {
                true
            }
            (FixedColumnSlice::UInt(..), Kind::Uint64, Kind::Uint64, Cell::UInt(_)) => true,
            (FixedColumnSlice::Float(..), Kind::Float, Kind::Float, Cell::Float(v))
                if !v.is_nan() =>
            {
                true
            }
            (FixedColumnSlice::DateDays(..), Kind::Date, Kind::Date, Cell::Date(s))
                if crate::batch::canonical_date_days(s).is_some() =>
            {
                true
            }
            (
                FixedColumnSlice::Decimal64(_, col_scale, _, _),
                Kind::Decimal(..),
                Kind::Decimal(..),
                Cell::Decimal(s),
            ) => crate::decimal::FixedDecimal::parse(s)
                .is_some_and(|d| d.scale == col_scale && i64::try_from(d.coefficient).is_ok()),
            (
                FixedColumnSlice::Decimal128(_, col_scale, _, _),
                Kind::Decimal(..),
                Kind::Decimal(..),
                Cell::Decimal(s),
            ) => crate::decimal::FixedDecimal::parse(s).is_some_and(|d| d.scale == col_scale),
            _ => false,
        };
        compatible.then_some((slot_idx, cmp_op, slot_kind, scalar))
    }

    fn eval_fast_over_indices(
        &self,
        chunk: &DataChunk,
        indices: &[u32],
        cancel: &AtomicBool,
        out: &mut Vec<u32>,
    ) -> Result<bool> {
        #[inline]
        fn bit_valid(bits: Option<&[u64]>, idx: usize) -> bool {
            bits.is_none_or(|b| (b[idx / 64] & (1u64 << (idx % 64))) != 0)
        }
        #[inline]
        fn cmp_ord<T: PartialOrd>(a: T, b: T, op: &BinaryOperator) -> bool {
            match op {
                BinaryOperator::Eq => a == b,
                BinaryOperator::NotEq => a != b,
                BinaryOperator::Lt => a < b,
                BinaryOperator::LtEq => a <= b,
                BinaryOperator::Gt => a > b,
                BinaryOperator::GtEq => a >= b,
                _ => false,
            }
        }
        match self {
            Self::IsNull { expr, negated } => {
                let BoundExpr::Slot { slot, .. } = expr.as_ref() else {
                    return Ok(false);
                };
                let Some((bits, start)) = chunk
                    .columns()
                    .get(slot.0 as usize)
                    .and_then(|c| c.flat_validity())
                else {
                    return Ok(false);
                };
                if bits.is_none() {
                    if *negated {
                        out.extend_from_slice(indices);
                    }
                    return Ok(true);
                }
                for (step, &logical) in indices.iter().enumerate() {
                    if (step & 63) == 0 {
                        check_cancel(cancel)?;
                    }
                    let physical = chunk.selected().get(logical as usize)? as usize;
                    let valid = bit_valid(bits, start + physical);
                    if valid == *negated {
                        out.push(logical);
                    }
                }
                Ok(true)
            }
            Self::Compare { left, op, right } => {
                if let Some((lidx, ridx, cmp_op)) =
                    Self::fast_col_compare_spec(left, op, right, chunk)
                {
                    let Some(lslice) = chunk.columns()[lidx].flat_fixed_slice() else {
                        return Ok(false);
                    };
                    let Some(rslice) = chunk.columns()[ridx].flat_fixed_slice() else {
                        return Ok(false);
                    };
                    match (lslice, rslice) {
                        (
                            FixedColumnSlice::Int(lvals, lbits, lstart),
                            FixedColumnSlice::Int(rvals, rbits, rstart),
                        ) => {
                            for (step, &logical) in indices.iter().enumerate() {
                                if (step & 63) == 0 {
                                    check_cancel(cancel)?;
                                }
                                let physical = chunk.selected().get(logical as usize)? as usize;
                                if bit_valid(lbits, lstart + physical)
                                    && bit_valid(rbits, rstart + physical)
                                    && cmp_ord(lvals[physical], rvals[physical], &cmp_op)
                                {
                                    out.push(logical);
                                }
                            }
                            return Ok(true);
                        }
                        (
                            FixedColumnSlice::UInt(lvals, lbits, lstart),
                            FixedColumnSlice::UInt(rvals, rbits, rstart),
                        ) => {
                            for (step, &logical) in indices.iter().enumerate() {
                                if (step & 63) == 0 {
                                    check_cancel(cancel)?;
                                }
                                let physical = chunk.selected().get(logical as usize)? as usize;
                                if bit_valid(lbits, lstart + physical)
                                    && bit_valid(rbits, rstart + physical)
                                    && cmp_ord(lvals[physical], rvals[physical], &cmp_op)
                                {
                                    out.push(logical);
                                }
                            }
                            return Ok(true);
                        }
                        (
                            FixedColumnSlice::Float(lvals, lbits, lstart),
                            FixedColumnSlice::Float(rvals, rbits, rstart),
                        ) => {
                            for (step, &logical) in indices.iter().enumerate() {
                                if (step & 63) == 0 {
                                    check_cancel(cancel)?;
                                }
                                let physical = chunk.selected().get(logical as usize)? as usize;
                                if bit_valid(lbits, lstart + physical)
                                    && bit_valid(rbits, rstart + physical)
                                    && !lvals[physical].is_nan()
                                    && !rvals[physical].is_nan()
                                    && cmp_ord(lvals[physical], rvals[physical], &cmp_op)
                                {
                                    out.push(logical);
                                }
                            }
                            return Ok(true);
                        }
                        (
                            FixedColumnSlice::DateDays(lvals, lbits, lstart),
                            FixedColumnSlice::DateDays(rvals, rbits, rstart),
                        ) => {
                            for (step, &logical) in indices.iter().enumerate() {
                                if (step & 63) == 0 {
                                    check_cancel(cancel)?;
                                }
                                let physical = chunk.selected().get(logical as usize)? as usize;
                                if bit_valid(lbits, lstart + physical)
                                    && bit_valid(rbits, rstart + physical)
                                    && cmp_ord(lvals[physical], rvals[physical], &cmp_op)
                                {
                                    out.push(logical);
                                }
                            }
                            return Ok(true);
                        }
                        _ => return Ok(false),
                    }
                }
                let Some((slot_idx, cmp_op, _, scalar)) =
                    Self::fast_compare_spec(left, op, right, chunk)
                else {
                    return Ok(false);
                };
                if *scalar.value() == Cell::Null {
                    return Ok(true);
                }
                let Some(slice) = chunk.columns()[slot_idx].flat_fixed_slice() else {
                    return Ok(false);
                };
                match (slice, scalar.value()) {
                    (FixedColumnSlice::Int(vals, bits, start), Cell::Int(rhs)) => {
                        let rhs = *rhs;
                        for (step, &logical) in indices.iter().enumerate() {
                            if (step & 63) == 0 {
                                check_cancel(cancel)?;
                            }
                            let physical = chunk.selected().get(logical as usize)? as usize;
                            if bit_valid(bits, start + physical)
                                && cmp_ord(vals[physical], rhs, &cmp_op)
                            {
                                out.push(logical);
                            }
                        }
                        Ok(true)
                    }
                    (FixedColumnSlice::UInt(vals, bits, start), Cell::UInt(rhs)) => {
                        let rhs = *rhs;
                        for (step, &logical) in indices.iter().enumerate() {
                            if (step & 63) == 0 {
                                check_cancel(cancel)?;
                            }
                            let physical = chunk.selected().get(logical as usize)? as usize;
                            if bit_valid(bits, start + physical)
                                && cmp_ord(vals[physical], rhs, &cmp_op)
                            {
                                out.push(logical);
                            }
                        }
                        Ok(true)
                    }
                    (FixedColumnSlice::Float(vals, bits, start), Cell::Float(rhs)) => {
                        let rhs = *rhs;
                        for (step, &logical) in indices.iter().enumerate() {
                            if (step & 63) == 0 {
                                check_cancel(cancel)?;
                            }
                            let physical = chunk.selected().get(logical as usize)? as usize;
                            if bit_valid(bits, start + physical)
                                && cmp_ord(vals[physical], rhs, &cmp_op)
                            {
                                out.push(logical);
                            }
                        }
                        Ok(true)
                    }
                    (FixedColumnSlice::DateDays(vals, bits, start), Cell::Date(s)) => {
                        let Some(rhs) = crate::batch::canonical_date_days(s) else {
                            return Ok(false);
                        };
                        for (step, &logical) in indices.iter().enumerate() {
                            if (step & 63) == 0 {
                                check_cancel(cancel)?;
                            }
                            let physical = chunk.selected().get(logical as usize)? as usize;
                            if bit_valid(bits, start + physical)
                                && cmp_ord(vals[physical], rhs, &cmp_op)
                            {
                                out.push(logical);
                            }
                        }
                        Ok(true)
                    }
                    (FixedColumnSlice::Decimal64(vals, _, bits, start), Cell::Decimal(s)) => {
                        let Some(rhs) = crate::decimal::FixedDecimal::parse(s)
                            .and_then(|d| i64::try_from(d.coefficient).ok())
                        else {
                            return Ok(false);
                        };
                        for (step, &logical) in indices.iter().enumerate() {
                            if (step & 63) == 0 {
                                check_cancel(cancel)?;
                            }
                            let physical = chunk.selected().get(logical as usize)? as usize;
                            if bit_valid(bits, start + physical)
                                && cmp_ord(vals[physical], rhs, &cmp_op)
                            {
                                out.push(logical);
                            }
                        }
                        Ok(true)
                    }
                    (FixedColumnSlice::Decimal128(vals, _, bits, start), Cell::Decimal(s)) => {
                        let Some(rhs) =
                            crate::decimal::FixedDecimal::parse(s).map(|d| d.coefficient)
                        else {
                            return Ok(false);
                        };
                        for (step, &logical) in indices.iter().enumerate() {
                            if (step & 63) == 0 {
                                check_cancel(cancel)?;
                            }
                            let physical = chunk.selected().get(logical as usize)? as usize;
                            if bit_valid(bits, start + physical)
                                && cmp_ord(vals[physical], rhs, &cmp_op)
                            {
                                out.push(logical);
                            }
                        }
                        Ok(true)
                    }
                    _ => Ok(false),
                }
            }
            Self::And(left, right) if right.supports_infallible_fast_select(chunk) => {
                if !left.supports_infallible_fast_select(chunk) {
                    return Ok(false);
                }
                let mut mid = Vec::with_capacity(indices.len());
                if !left.eval_fast_over_indices(chunk, indices, cancel, &mut mid)? {
                    return Ok(false);
                }
                if mid.is_empty() {
                    return Ok(true);
                }
                right.eval_fast_over_indices(chunk, &mid, cancel, out)
            }
            _ => Ok(false),
        }
    }

    pub(super) fn select_with_env(
        &self,
        chunk: &DataChunk,
        scratch: &mut ExprScratch,
        env: &EvalEnv<'_>,
        cancel: &AtomicBool,
    ) -> Result<SelectionVector> {
        check_cancel(cancel)?;
        scratch.check(chunk)?;
        let count = chunk.selected().len();
        let temporary = self
            .depth(1)?
            .checked_mul(16384)
            .ok_or_else(|| Error::resource("predicate budget overflow"))?;
        let bytes = count
            .checked_mul(4)
            .and_then(|n| n.checked_add(temporary))
            .ok_or_else(|| Error::resource("predicate budget overflow"))?;
        let _scratch = scratch.budget.reserve(bytes)?;
        let patterns = crate::like::Patterns::default();
        let mut rows = Vec::with_capacity(count);
        if count != 0 {
            if self.supports_infallible_fast_select(chunk) {
                let all: Vec<u32> = (0..count)
                    .map(|i| u32::try_from(i).map_err(|_| bad("selection too large")))
                    .collect::<Result<_>>()?;
                if self.eval_fast_over_indices(chunk, &all, cancel, &mut rows)? {
                    return SelectionVector::from_indices(&scratch.budget, &rows);
                }
                rows.clear();
            } else if let Self::And(left, right) = self
                && right.supports_infallible_fast_select(chunk)
            {
                let mut left_rows = Vec::with_capacity(count);
                for i in 0..count {
                    check_cancel(cancel)?;
                    if left.row_with_env(
                        chunk,
                        chunk.selected().get(i)? as usize,
                        env,
                        cancel,
                        &patterns,
                    )? == Some(true)
                    {
                        left_rows.push(u32::try_from(i).map_err(|_| bad("selection too large"))?);
                    }
                }
                if left_rows.is_empty() {
                    return SelectionVector::from_indices(&scratch.budget, &rows);
                }
                if right.eval_fast_over_indices(chunk, &left_rows, cancel, &mut rows)? {
                    return SelectionVector::from_indices(&scratch.budget, &rows);
                }
                rows.clear();
            }
        }
        #[cfg(test)]
        let batch_enabled = !crate::exec_guard::batch_subquery_disabled();
        #[cfg(not(test))]
        let batch_enabled = true;
        if batch_enabled
            && count != 0
            && let Self::Expr(expr) = self
            && let BoundExpr::Subquery {
                index,
                args,
                hashed,
                ..
            } = expr.as_ref()
            && let Some(runtime) = env.subqueries
            && let Some(mode) = runtime.batch_filter(*index, args)
        {
            let mut values = Vec::with_capacity(args.len());
            for i in 0..count {
                check_cancel(cancel)?;
                let physical = chunk.selected().get(i)? as usize;
                values.clear();
                for arg in args {
                    values.push(arg.row_with_env(chunk, physical, env, cancel, &patterns)?);
                }
                if crate::expr::truth(runtime.probe(*index, *hashed, &values)?)? == Some(true) {
                    rows.push(u32::try_from(i).map_err(|_| bad("selection too large"))?);
                }
            }
            #[cfg(test)]
            match mode {
                BatchFilter::Exists => crate::exec_guard::record_batch_exists(count),
                BatchFilter::Mark => crate::exec_guard::record_batch_mark(count),
            }
            #[cfg(not(test))]
            let _ = mode;
            return SelectionVector::from_indices(&scratch.budget, &rows);
        }
        for i in 0..count {
            check_cancel(cancel)?;
            if self.row_with_env(
                chunk,
                chunk.selected().get(i)? as usize,
                env,
                cancel,
                &patterns,
            )? == Some(true)
            {
                rows.push(u32::try_from(i).map_err(|_| bad("selection too large"))?);
            }
        }
        SelectionVector::from_indices(&scratch.budget, &rows)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::execute::chunk;
    use sqlparser::ast::Ident;

    fn slot(i: u16, kind: Kind) -> BoundExpr {
        BoundExpr::Slot {
            slot: SlotId(i),
            kind,
        }
    }
    fn constant(kind: Kind, value: Cell) -> BoundExpr {
        BoundExpr::Const(TypedScalar::new(kind, value).unwrap())
    }
    fn cmp(left: BoundExpr, op: BinaryOperator, right: BoundExpr) -> BoundPredicate {
        BoundPredicate::Compare {
            left: Box::new(left),
            op,
            right: Box::new(right),
        }
    }
    fn multiply() -> BoundExpr {
        let kind = Kind::Decimal(10, 2);
        let left_expr = Expr::Identifier(Ident::new("a"));
        let right_expr = Expr::Identifier(Ident::new("b"));
        let plan = crate::decimal::arithmetic_plan(
            &BinaryOperator::Multiply,
            &left_expr,
            &kind,
            &right_expr,
            &kind,
        )
        .unwrap()
        .unwrap();
        BoundExpr::Multiply {
            left: Box::new(slot(0, kind.clone())),
            right: Box::new(slot(1, kind)),
            plan,
        }
    }
    fn d(s: &str) -> Cell {
        Cell::Decimal(s.into())
    }
    fn binary(
        left: BoundExpr,
        left_ast: Expr,
        op: BinaryOperator,
        right: BoundExpr,
        right_ast: Expr,
    ) -> BoundExpr {
        let left_kind = left.kind().clone();
        let right_kind = right.kind().clone();
        let plan =
            crate::decimal::arithmetic_plan(&op, &left_ast, &left_kind, &right_ast, &right_kind)
                .unwrap()
                .unwrap();
        match op {
            BinaryOperator::Minus => BoundExpr::Subtract {
                left: Box::new(left),
                right: Box::new(right),
                plan,
            },
            BinaryOperator::Multiply => BoundExpr::Multiply {
                left: Box::new(left),
                right: Box::new(right),
                plan,
            },
            _ => unreachable!(),
        }
    }

    #[test]
    fn w4_p1c2_year_and_exact_q9_expression_selection() {
        let budget = Budget::new(2_000_000);
        let k = Kind::Decimal(15, 2);
        let ident = |s: &str| Expr::Identifier(Ident::new(s));
        let one_ast = Expr::Value(sqlparser::ast::Value::Number("1".into(), false));
        let discount_ast = ident("discount");
        let difference = binary(
            constant(Kind::Int, Cell::Int(1)),
            one_ast,
            BinaryOperator::Minus,
            slot(2, k.clone()),
            discount_ast,
        );
        let revenue = binary(
            slot(1, k.clone()),
            ident("price"),
            BinaryOperator::Multiply,
            difference,
            ident("discounted"),
        );
        let cost = binary(
            slot(3, k.clone()),
            ident("cost"),
            BinaryOperator::Multiply,
            slot(4, k.clone()),
            ident("quantity"),
        );
        let profit = binary(
            revenue,
            ident("revenue"),
            BinaryOperator::Minus,
            cost,
            ident("cost_total"),
        );
        let rows = [
            vec![
                Cell::Date("1995-03-11".into()),
                d("100.00"),
                d("0.05"),
                d("12.34"),
                d("2.00"),
            ],
            vec![Cell::Null, Cell::Null, d("0.05"), d("12.34"), d("2.00")],
            vec![
                Cell::Date("bad date".into()),
                d("1.00"),
                d("0.00"),
                d("0.00"),
                d("0.00"),
            ],
            vec![
                Cell::Date("1994-01-01".into()),
                d(&format!("0.{}", "0".repeat(200))),
                d("0.00"),
                d("0.00"),
                d("0.00"),
            ],
        ];
        let mut c = chunk(
            &rows,
            vec![Kind::Date, k.clone(), k.clone(), k.clone(), k],
            &budget,
        );
        c.select(SelectionVector::from_indices(&budget, &[0, 1]).unwrap())
            .unwrap();
        let year = BoundExpr::Year(Box::new(slot(0, Kind::Date)));
        assert_eq!(year.kind(), &Kind::Uint32);
        let cancel = AtomicBool::new(false);
        let years = year
            .eval(&c, &mut ExprScratch::new(&budget), &cancel)
            .unwrap();
        assert_eq!(years.value(0).unwrap().into_cell(), Cell::Int(1995));
        assert_eq!(years.value(1).unwrap().into_cell(), Cell::Null);
        let amounts = profit
            .eval(&c, &mut ExprScratch::new(&budget), &cancel)
            .unwrap();
        assert_eq!(profit.kind(), &Kind::Decimal(38, 4));
        assert_eq!(amounts.value(0).unwrap().into_cell(), d("70.3200"));
        assert_eq!(amounts.value(1).unwrap().into_cell(), Cell::Null);
        assert_eq!(amounts.value(2).unwrap().into_cell(), Cell::Null);
        assert_eq!(year.row(&c, 2).unwrap_err().code, 20101);
        assert_eq!(profit.row(&c, 3).unwrap_err().code, 1235);
        drop(amounts);
        drop(years);
        drop(c);
        assert_eq!(budget.used(), 0);
    }

    #[test]
    fn w4_p1c2_expression_rejects_cancelled_input() {
        let budget = Budget::new(100_000);
        let input = chunk(
            &[vec![Cell::Date("1995-03-11".into())]],
            vec![Kind::Date],
            &budget,
        );
        let year = BoundExpr::Year(Box::new(slot(0, Kind::Date)));
        let cancel = AtomicBool::new(true);
        let before = budget.used();
        let error = year
            .eval(&input, &mut ExprScratch::new(&budget), &cancel)
            .err()
            .expect("cancelled expression returned a vector");
        assert_eq!(error.code, 1317);
        assert_eq!(budget.used(), before);
    }

    #[test]
    fn w4_p1c2_like_defers_literal_budget_until_a_nonnull_row() {
        let budget = Budget::new(100_000);
        let mut input = chunk(&[vec![Cell::Null]], vec![Kind::Text], &budget);
        let _remaining = budget.reserve(100_000 - budget.used() - 4).unwrap();
        let mut program = crate::like::LikeProgram::compile("%pink%", '\\', &budget).unwrap();
        let cancel = AtomicBool::new(false);
        let scratch = ExprScratch::new(&budget);
        for _ in 0..2 {
            let before = budget.used();
            assert_eq!(
                select_fixed_like(&input, SlotId(0), &mut program, &scratch, &cancel)
                    .unwrap()
                    .len(),
                0
            );
            assert_eq!(budget.used(), before);
            input
                .select(SelectionVector::Range { start: 0, len: 0 })
                .unwrap();
        }
    }

    #[test]
    fn w4_p1c2_like_selection_null_empty_and_compiled_once() {
        use std::sync::atomic::Ordering as AtomicOrdering;
        let budget = Budget::new(2_000_000);
        let rows = [
            vec![Cell::Text("pink rose".into())],
            vec![Cell::Null],
            vec![Cell::Text("PINK".into())],
            vec![Cell::Text("pink".into())],
        ];
        let mut input = chunk(&rows, vec![Kind::Text], &budget);
        input
            .select(SelectionVector::from_indices(&budget, &[3, 1, 0, 2, 3]).unwrap())
            .unwrap();
        let cancel = AtomicBool::new(false);
        let mut program = crate::like::LikeProgram::compile("%pink%", '\\', &budget).unwrap();
        let before = budget.used();
        for _ in 0..2 {
            let selected = select_fixed_like(
                &input,
                SlotId(0),
                &mut program,
                &ExprScratch::new(&budget),
                &cancel,
            )
            .unwrap();
            assert_eq!(
                (0..selected.len())
                    .map(|i| selected.get(i).unwrap())
                    .collect::<Vec<_>>(),
                [0, 2, 4]
            );
            drop(selected);
            assert_eq!(budget.used(), before + "%pink%".len());
        }
        input
            .select(SelectionVector::Range { start: 0, len: 0 })
            .unwrap();
        assert_eq!(
            select_fixed_like(
                &input,
                SlotId(0),
                &mut program,
                &ExprScratch::new(&budget),
                &cancel
            )
            .unwrap()
            .len(),
            0
        );
        cancel.store(true, AtomicOrdering::SeqCst);
        assert_eq!(
            select_fixed_like(
                &input,
                SlotId(0),
                &mut program,
                &ExprScratch::new(&budget),
                &cancel
            )
            .err()
            .unwrap()
            .code,
            1317
        );
        drop(program);
        drop(input);
        assert_eq!(budget.used(), 0);
    }
    #[test]
    fn w4_p1b2_expression_multiply_selection_and_budget() {
        let budget = Budget::new(1_000_000);
        let kind = Kind::Decimal(10, 2);
        let mut c = chunk(
            &[
                vec![d("1.25"), d("2.00")],
                vec![Cell::Null, d("3.00")],
                vec![d("-4.00"), d("0.50")],
            ],
            vec![kind.clone(), kind],
            &budget,
        );
        c.select(SelectionVector::from_indices(&budget, &[2, 0, 2, 1]).unwrap())
            .unwrap();
        let mut scratch = ExprScratch::new(&budget);
        let expr = multiply();
        let cancel = AtomicBool::new(false);
        let out = expr.eval(&c, &mut scratch, &cancel).unwrap();
        for (logical, expected) in [d("-2.0000"), d("2.5000"), d("-2.0000"), Cell::Null]
            .iter()
            .enumerate()
        {
            let physical = c.selected().get(logical).unwrap() as usize;
            assert_eq!(&out.value(physical).unwrap().into_cell(), expected);
        }
        drop(out);
        let other = Budget::new(10);
        assert!(
            expr.eval(&c, &mut ExprScratch::new(&other), &cancel)
                .is_err()
        );
        drop(c);
        assert_eq!(budget.used(), 0);
    }
    #[test]
    fn w4_p1b2_predicate_sparse_unknown_and_date_boundary() {
        let budget = Budget::new(1_000_000);
        let date = |s: &str| Cell::Date(s.into());
        let mut c = chunk(
            &[
                vec![date("1994-01-01"), d("0.06")],
                vec![date("1995-01-01"), d("0.06")],
                vec![Cell::Null, d("0.06")],
                vec![date("1994-12-31"), d("0.08")],
            ],
            vec![Kind::Date, Kind::Decimal(10, 2)],
            &budget,
        );
        c.select(SelectionVector::from_indices(&budget, &[3, 0, 2, 0, 1]).unwrap())
            .unwrap();
        let predicate = BoundPredicate::And(
            Box::new(cmp(
                slot(0, Kind::Date),
                BinaryOperator::Lt,
                constant(Kind::Date, date("1995-01-01")),
            )),
            Box::new(cmp(
                slot(1, Kind::Decimal(10, 2)),
                BinaryOperator::LtEq,
                constant(Kind::Decimal(10, 2), d("0.07")),
            )),
        );
        let selected = predicate
            .select(&c, &mut ExprScratch::new(&budget), &AtomicBool::new(false))
            .unwrap();
        assert_eq!(
            (0..selected.len())
                .map(|i| selected.get(i).unwrap())
                .collect::<Vec<_>>(),
            vec![1, 3]
        );
        c.select(selected).unwrap();
        assert_eq!(
            c.value(SlotId(0), 0).unwrap().into_cell(),
            date("1994-01-01")
        );
        assert_eq!(
            c.value(SlotId(0), 1).unwrap().into_cell(),
            date("1994-01-01")
        );
    }
    #[test]
    fn w4_p1b2_and_evaluates_failing_later_operand() {
        let budget = Budget::new(100_000);
        let c = chunk(&[vec![d("1")]], vec![Kind::Decimal(10, 0)], &budget);
        let false_pred = cmp(
            slot(0, Kind::Decimal(10, 0)),
            BinaryOperator::Lt,
            constant(Kind::Decimal(10, 0), d("0")),
        );
        let failing = cmp(
            slot(1, Kind::Decimal(10, 0)),
            BinaryOperator::Eq,
            constant(Kind::Decimal(10, 0), d("0")),
        );
        assert!(
            BoundPredicate::And(Box::new(false_pred), Box::new(failing))
                .select(&c, &mut ExprScratch::new(&budget), &AtomicBool::new(false))
                .is_err()
        );
    }

    #[test]
    fn w4_p1b3_decimal_integer_comparison_matches_scalar_order() {
        let budget = Budget::new(1_000_000);
        let kind = Kind::Decimal(20, 2);
        let rows = [
            vec![d("23.99")],
            vec![d("24.00")],
            vec![d("24.01")],
            vec![d("-1.00")],
            vec![Cell::Null],
        ];
        let c = chunk(&rows, vec![kind.clone()], &budget);
        for op in [BinaryOperator::Lt, BinaryOperator::Eq, BinaryOperator::Gt] {
            let pred = cmp(
                slot(0, kind.clone()),
                op.clone(),
                constant(Kind::Int, Cell::Int(24)),
            );
            let selected = pred
                .select(&c, &mut ExprScratch::new(&budget), &AtomicBool::new(false))
                .unwrap();
            let expected: Vec<u32> = rows
                .iter()
                .enumerate()
                .filter_map(|(i, row)| {
                    if row[0] == Cell::Null {
                        return None;
                    }
                    let order = crate::expr::compare(&row[0], &Cell::Int(24)).unwrap();
                    let matches = match op {
                        BinaryOperator::Lt => order == Ordering::Less,
                        BinaryOperator::Eq => order == Ordering::Equal,
                        BinaryOperator::Gt => order == Ordering::Greater,
                        _ => unreachable!(),
                    };
                    matches.then_some(i as u32)
                })
                .collect();
            assert_eq!(
                (0..selected.len())
                    .map(|i| selected.get(i).unwrap())
                    .collect::<Vec<_>>(),
                expected
            );
        }
    }
}

#[cfg(test)]
mod differential_tests {
    use super::*;
    use crate::execute::{chunk, schema};
    use sqlparser::ast::Ident;
    use std::sync::atomic::AtomicBool;

    #[test]
    fn w4_p1b2_scalar_date_multiply_and_lazy_differential() {
        let cancel = AtomicBool::new(false);
        let patterns = crate::like::Patterns::default();
        let regexps = crate::regexp::Patterns::default();
        let zone = crate::time_zone::TimeZone::utc();
        let context = crate::context::EvalContext {
            database: "default",
            current_role: "moadmin",
            tenant: 0,
            last_insert_id: 0,
            published_read_sequence: None,
            autocommit: true,
            transaction_isolation: "REPEATABLE-READ",
            global_transaction_isolation: "REPEATABLE-READ",
            transaction_read_only: false,
            sql_mode: "",
            character_set_results: "utf8mb4",
            auto_increment_offset: 1,
            max_allowed_packet: crate::types::MAX_SQL_REQUEST as u64,
            wait_timeout: crate::variables::DEFAULT_IDLE_TIMEOUT,
            interactive_timeout: crate::variables::DEFAULT_IDLE_TIMEOUT,
            lock_wait_timeout: 1,
            privilege_cache_enabled: false,
            privilege_cache_global: false,
            remap_hint: false,
            protected_databases: "",
            protected_databases_global: "",
            query_results: None,
            view_security_invoker: false,
            time_zone: &zone,
            block_encryption_mode: "",
            fulltext_relevancy_algorithm: "",
            fulltext_bloom_filter_pushdown: false,
            ivf_probe_limit: 0,
            ivf_preload_entries: false,
            fulltext: None,
            fulltext_filter: false,
            user_variables: None,
            statement_time: std::time::SystemTime::UNIX_EPOCH,
            password_policy: Default::default(),
            division_by_zero_is_error: false,
            cancel: &cancel,
            like_patterns: &patterns,
            regexp_patterns: &regexps,
            subqueries: None,
            candidate_primary_in: None,
            outer: None,
            scope_columns: None,

            evaluation_cache: None,
            validate_in_range_constants: crate::expr::validate_in_range_constants,
            spill_budget: None,
            bound_slots_only: false,
            join_reorder_forbidden: false,
            binding_only: false,
            group_bindings: None,
            lock_trace: None,
        };
        let budget = Budget::new(1_000_000);
        let kinds = vec![
            Kind::Decimal(10, 2),
            Kind::Decimal(10, 2),
            Kind::Date,
            Kind::Date,
        ];
        let mut schema = schema(kinds.clone());
        for (field, name) in schema.fields.iter_mut().zip(["a", "b", "day", "boundary"]) {
            field.name = name.into();
        }
        let id = |s: &str| Expr::Identifier(Ident::new(s));
        let binary = |a: Expr, op, b: Expr| Expr::BinaryOp {
            left: Box::new(a),
            op,
            right: Box::new(b),
        };
        let multiply = binary(id("a"), BinaryOperator::Multiply, id("b"));
        let date = binary(id("day"), BinaryOperator::Lt, id("boundary"));
        let plan = crate::decimal::arithmetic_plan(
            &BinaryOperator::Multiply,
            &id("a"),
            &kinds[0],
            &id("b"),
            &kinds[1],
        )
        .unwrap()
        .unwrap();
        let bound = BoundExpr::Multiply {
            left: Box::new(BoundExpr::Slot {
                slot: SlotId(0),
                kind: kinds[0].clone(),
            }),
            right: Box::new(BoundExpr::Slot {
                slot: SlotId(1),
                kind: kinds[1].clone(),
            }),
            plan,
        };
        let pred = BoundPredicate::Compare {
            left: Box::new(BoundExpr::Slot {
                slot: SlotId(2),
                kind: Kind::Date,
            }),
            op: BinaryOperator::Lt,
            right: Box::new(BoundExpr::Slot {
                slot: SlotId(3),
                kind: Kind::Date,
            }),
        };
        for day in ["0000-01-01", "1994-12-31", "1995-01-01", "9999-12-31"] {
            let row = vec![
                Cell::Decimal("-123.45".into()),
                Cell::Decimal("0.06".into()),
                Cell::Date(day.into()),
                Cell::Date("1995-01-01".into()),
            ];
            let c = chunk(std::slice::from_ref(&row), kinds.clone(), &budget);
            let actual = bound
                .eval(&c, &mut ExprScratch::new(&budget), &AtomicBool::new(false))
                .unwrap()
                .value(0)
                .unwrap()
                .into_cell();
            assert_eq!(
                actual,
                crate::expr::eval(&multiply, Some(&schema), &row, context).unwrap()
            );
            let result = pred.row(&c, 0).unwrap();
            assert_eq!(
                result,
                crate::expr::truth(crate::expr::eval(&date, Some(&schema), &row, context).unwrap())
                    .unwrap()
            );
        }
        // Compare with the SQL evaluator, including its DECIMAL literal coercion.
        let quantity = binary(
            id("a"),
            BinaryOperator::Lt,
            Expr::Value(sqlparser::ast::Value::Number("24".into(), false)),
        );
        let quantity_pred = BoundPredicate::Compare {
            left: Box::new(BoundExpr::Slot {
                slot: SlotId(0),
                kind: kinds[0].clone(),
            }),
            op: BinaryOperator::Lt,
            right: Box::new(BoundExpr::Const(
                TypedScalar::new(Kind::Int, Cell::Int(24)).unwrap(),
            )),
        };
        for value in ["-0.01", "23.99", "24.00", "24.01"] {
            let row = vec![
                Cell::Decimal(value.into()),
                Cell::Null,
                Cell::Null,
                Cell::Null,
            ];
            let c = chunk(std::slice::from_ref(&row), kinds.clone(), &budget);
            assert_eq!(
                quantity_pred.row(&c, 0).unwrap(),
                crate::expr::truth(
                    crate::expr::eval(&quantity, Some(&schema), &row, context).unwrap()
                )
                .unwrap()
            );
        }
        // An AND false left operand does not suppress an error in the scalar owner.
        let invalid = binary(id("day"), BinaryOperator::Lt, id("missing"));
        let both = binary(date, BinaryOperator::And, invalid);
        let row = vec![
            Cell::Null,
            Cell::Null,
            Cell::Date("1995-01-01".into()),
            Cell::Date("1995-01-01".into()),
        ];
        assert!(crate::expr::eval(&both, Some(&schema), &row, context).is_err());
        let wide = Kind::Decimal(38, 0);
        let mut wide_schema = schema.clone();
        wide_schema.fields[0].kind = wide.clone();
        wide_schema.fields[1].kind = wide.clone();
        let plan = crate::decimal::arithmetic_plan(
            &BinaryOperator::Multiply,
            &id("a"),
            &wide,
            &id("b"),
            &wide,
        )
        .unwrap()
        .unwrap();
        let bound = BoundExpr::Multiply {
            left: Box::new(BoundExpr::Slot {
                slot: SlotId(0),
                kind: wide.clone(),
            }),
            right: Box::new(BoundExpr::Slot {
                slot: SlotId(1),
                kind: wide.clone(),
            }),
            plan,
        };
        let row = vec![
            Cell::Decimal("9".repeat(38)),
            Cell::Decimal("2".into()),
            Cell::Null,
            Cell::Null,
        ];
        let c = chunk(
            std::slice::from_ref(&row),
            vec![wide.clone(), wide, Kind::Date, Kind::Date],
            &budget,
        );
        let actual = match bound.eval(&c, &mut ExprScratch::new(&budget), &AtomicBool::new(false)) {
            Ok(_) => panic!("expected overflow"),
            Err(err) => err,
        };
        let expected = crate::expr::eval(&multiply, Some(&wide_schema), &row, context).unwrap_err();
        assert_eq!((actual.code, actual.state), (expected.code, expected.state));
    }
}

#[cfg(test)]
mod domain_tests {
    use super::*;
    use crate::execute::chunk;

    #[test]
    fn w4_p1b2_dictionary_repetition_and_domain_rejection() {
        let budget = Budget::new(1_000_000);
        let source = chunk(
            &[
                vec![Cell::Decimal("1.00".into())],
                vec![Cell::Null],
                vec![Cell::Decimal("3.00".into())],
            ],
            vec![Kind::Decimal(10, 2)],
            &budget,
        );
        let ChunkVector::Flat(child) = &source.columns()[0] else {
            panic!()
        };
        let dictionary = ChunkVector::Dict {
            child: child.clone(),
            indices: SelectionVector::from_indices(&budget, &[2, 1, 0, 2]).unwrap(),
        };
        let mut c = DataChunk::new(vec![dictionary], 4, budget.clone()).unwrap();
        c.select(SelectionVector::from_indices(&budget, &[3, 1, 0, 3]).unwrap())
            .unwrap();
        let value = BoundExpr::Slot {
            slot: SlotId(0),
            kind: Kind::Decimal(10, 2),
        };
        let cancel = AtomicBool::new(false);
        let output = value
            .eval(&c, &mut ExprScratch::new(&budget), &cancel)
            .unwrap();
        for (i, expected) in [Some("3.00"), None, Some("3.00"), Some("3.00")]
            .into_iter()
            .enumerate()
        {
            let actual = output
                .value(c.selected().get(i).unwrap() as usize)
                .unwrap()
                .into_cell();
            assert_eq!(
                actual,
                expected.map_or(Cell::Null, |s| Cell::Decimal(s.into()))
            );
        }
        let unsupported = BoundExpr::Const(
            TypedScalar::new(Kind::Decimal(65, 0), Cell::Decimal("1e999".into())).unwrap(),
        );
        assert!(
            unsupported
                .eval(&c, &mut ExprScratch::new(&budget), &cancel)
                .is_err()
        );
        drop(output);
        drop(c);
        drop(source);
        assert_eq!(budget.used(), 0);
    }
}

#[cfg(test)]
mod r1_regression_tests {
    use super::*;

    #[test]
    fn w4_p1b2_r1_expr_rejects_oversized_fixed_before_format() {
        let scalar = TypedScalar::new(
            Kind::Decimal(10, 2),
            Cell::Decimal(format!("0.{}", "0".repeat(100_000))),
        )
        .unwrap();
        let value = BatchValue::from_cell(scalar.value());
        assert!(matches!(value, BatchValue::Decimal(v) if v.scale == 100_000));
        let error = BoundExpr::bounded(value, scalar.kind()).unwrap_err();
        assert_eq!((error.code, error.state), (1235, "0A000"));
    }

    #[test]
    fn w4_p1b2_r1_fixed_output_length_and_boundaries() {
        use crate::decimal::FixedDecimal;
        for input in [
            "0",
            "-0",
            "00012.30",
            "-12.30",
            "0.00001",
            "-0.00001",
            "12345678901234567890123456789012345678",
        ] {
            let fixed = FixedDecimal::parse(input).unwrap();
            let length = fixed.formatted_len().unwrap();
            let Cell::Decimal(output) = fixed.into_cell() else {
                panic!()
            };
            assert_eq!(length, output.len());
            assert_eq!(
                BoundExpr::bounded(BatchValue::Decimal(fixed), &Kind::Decimal(38, 5)).unwrap(),
                Cell::Decimal(output)
            );
        }
        for (coefficient, scale, accepted) in [
            (0, 126, true),
            (0, 127, false),
            (-1, 125, true),
            (-1, 126, false),
            (0, usize::MAX, false),
        ] {
            let fixed = FixedDecimal { coefficient, scale };
            assert_eq!(
                BoundExpr::bounded(BatchValue::Decimal(fixed), &Kind::Decimal(38, 5)).is_ok(),
                accepted
            );
        }
        assert_eq!(
            BoundExpr::bounded(BatchValue::Null, &Kind::Decimal(10, 2)).unwrap(),
            Cell::Null
        );
        let wide = "9".repeat(65);
        assert_eq!(
            BoundExpr::bounded(BatchValue::DecimalText(&wide), &Kind::Decimal(65, 0)).unwrap(),
            Cell::Decimal(wide)
        );
        assert!(
            BoundExpr::bounded(
                BatchValue::DecimalText(&"9".repeat(129)),
                &Kind::Decimal(65, 0)
            )
            .is_err()
        );
    }

    #[test]
    fn vectorized_fast_select_matches_row_eval_across_types_and_nulls() {
        let slot = |i: u16, kind: Kind| BoundExpr::Slot {
            slot: SlotId(i),
            kind,
        };
        let constant =
            |kind: Kind, value: Cell| BoundExpr::Const(TypedScalar::new(kind, value).unwrap());
        let cmp = |left: BoundExpr, op: BinaryOperator, right: BoundExpr| BoundPredicate::Compare {
            left: Box::new(left),
            op,
            right: Box::new(right),
        };
        let budget = Budget::new(4 * 1024 * 1024);
        let cancel = AtomicBool::new(false);
        let rows_data = vec![
            vec![
                Cell::Int(10),
                Cell::Date("2026-01-01".into()),
                Cell::Decimal("1.50".into()),
            ],
            vec![Cell::Null, Cell::Null, Cell::Null],
            vec![
                Cell::Int(20),
                Cell::Date("2026-06-15".into()),
                Cell::Decimal("2.50".into()),
            ],
            vec![
                Cell::Int(30),
                Cell::Date("2026-12-31".into()),
                Cell::Decimal("3.50".into()),
            ],
        ];
        let input = crate::execute::chunk(
            &rows_data,
            vec![Kind::Int, Kind::Date, Kind::Decimal(10, 2)],
            &budget,
        );
        let predicates = vec![
            BoundPredicate::IsNull {
                expr: Box::new(slot(0, Kind::Int)),
                negated: false,
            },
            BoundPredicate::IsNull {
                expr: Box::new(slot(0, Kind::Int)),
                negated: true,
            },
            cmp(
                slot(0, Kind::Int),
                BinaryOperator::GtEq,
                constant(Kind::Int, Cell::Int(20)),
            ),
            cmp(
                constant(Kind::Date, Cell::Date("2026-06-15".into())),
                BinaryOperator::LtEq,
                slot(1, Kind::Date),
            ),
            cmp(
                slot(2, Kind::Decimal(10, 2)),
                BinaryOperator::Eq,
                constant(Kind::Decimal(10, 2), Cell::Decimal("2.50".into())),
            ),
            BoundPredicate::And(
                Box::new(cmp(
                    slot(0, Kind::Int),
                    BinaryOperator::Gt,
                    constant(Kind::Int, Cell::Int(10)),
                )),
                Box::new(cmp(
                    slot(2, Kind::Decimal(10, 2)),
                    BinaryOperator::Lt,
                    constant(Kind::Decimal(10, 2), Cell::Decimal("3.50".into())),
                )),
            ),
            cmp(
                slot(0, Kind::Int),
                BinaryOperator::Eq,
                constant(Kind::Int, Cell::Null),
            ),
        ];
        let mut scratch = ExprScratch::new(&budget);
        let env = EvalEnv {
            division_by_zero_is_error: true,
            subqueries: None,
            context: None,
            view: None,
            fulltext: None,
        };
        let patterns = crate::like::Patterns::default();
        for pred in predicates {
            assert!(pred.supports_infallible_fast_select(&input));
            let fast = pred.select(&input, &mut scratch, &cancel).unwrap();
            let mut expected = Vec::new();
            for i in 0..input.selected().len() {
                let physical = input.selected().get(i).unwrap() as usize;
                if pred
                    .row_with_env(&input, physical, &env, &cancel, &patterns)
                    .unwrap()
                    == Some(true)
                {
                    expected.push(i as u32);
                }
            }
            let got: Vec<u32> = (0..fast.len()).map(|i| fast.get(i).unwrap()).collect();
            assert_eq!(got, expected);
        }
    }
}
