use crate::bind::args;
use crate::context::{EvalContext, resolve_scope};
use crate::schema::{field_index, vector_kind};
use crate::types::*;
use sqlparser::ast::*;
use std::{any::Any, cell::RefCell, cmp::Ordering, rc::Rc};

pub(crate) fn contains_sleep(ast: &impl Visit) -> bool {
    use std::ops::ControlFlow;

    struct Sleep;
    impl Visitor for Sleep {
        type Break = ();

        fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
            match expr {
                Expr::Function(f) if f.name.to_string().eq_ignore_ascii_case("sleep") => {
                    ControlFlow::Break(())
                }
                _ => ControlFlow::Continue(()),
            }
        }
    }
    ast.visit(&mut Sleep).is_break()
}

fn sleep(value: Cell, context: EvalContext<'_>) -> Result<Cell> {
    use std::time::{Duration, Instant};

    let invalid = |message| {
        Error::new(
            20203,
            "HY000",
            format!("invalid argument sleep, bad value {message}"),
        )
    };
    let value = match value {
        Cell::Null => return Err(invalid("input contains null")),
        text @ Cell::Text(_) => crate::numeric_cast::cast(text, &Kind::Uint64)?,
        number => number,
    };
    let Cell::Float(seconds) = crate::numeric_cast::cast(value, &Kind::Float)? else {
        unreachable!("numeric cast of a SLEEP argument returns a float");
    };
    if seconds < 0.0 {
        return Err(invalid("input contains negative"));
    }
    let duration =
        Duration::try_from_secs_f64(seconds).map_err(|_| invalid("input duration out of range"))?;
    let start = Instant::now();
    loop {
        check_cancel(context.cancel)?;
        let remaining = duration.saturating_sub(start.elapsed());
        if remaining.is_zero() {
            return Ok(Cell::Int(0));
        }
        std::thread::sleep(remaining.min(Duration::from_millis(10)));
    }
}

pub(crate) fn truth(value: Cell) -> Result<Option<bool>> {
    match value {
        Cell::Null => Ok(None),
        Cell::Int(v) => Ok(Some(v != 0)),
        Cell::UInt(v) => Ok(Some(v != 0)),
        _ => Err(Error::unsupported(
            "predicate must be an integer or boolean expression",
        )),
    }
}

fn compare_epoch_temporal(temporal: &Cell, other: &Cell) -> Result<Ordering> {
    // MO compares integer/epoch-time pairs through DECIMAL64 microseconds.
    let micros = match temporal {
        Cell::DateTime(value) => crate::datetime::primary(value)?,
        Cell::Timestamp(value) => crate::timestamp::primary(value)?,
        _ => unreachable!("epoch comparison requires DATETIME or TIMESTAMP"),
    };
    let other = if matches!(other, Cell::Int(_) | Cell::UInt(_)) {
        crate::decimal::coerce(other.clone(), 18, 0)?
    } else {
        other.clone()
    };
    crate::decimal::compare(&Cell::Decimal(micros.to_string()), &other)
}

pub(crate) fn compare(a: &Cell, b: &Cell) -> Result<Ordering> {
    match (a, b) {
        (Cell::Null, Cell::Null) => Ok(Ordering::Equal),
        (Cell::Null, _) => Ok(Ordering::Less),
        (_, Cell::Null) => Ok(Ordering::Greater),
        (Cell::Int(a), Cell::Int(b)) => Ok(a.cmp(b)),
        (Cell::UInt(a), Cell::UInt(b)) => Ok(a.cmp(b)),
        (Cell::Int(a), Cell::UInt(b)) => Ok(u64::try_from(*a).map_or(Ordering::Less, |a| a.cmp(b))),
        (Cell::UInt(a), Cell::Int(b)) => {
            Ok(u64::try_from(*b).map_or(Ordering::Greater, |b| a.cmp(&b)))
        }
        (Cell::Decimal(_), Cell::Decimal(_) | Cell::Int(_)) | (Cell::Int(_), Cell::Decimal(_)) => {
            crate::decimal::compare(a, b)
        }
        (Cell::Decimal(_), Cell::UInt(_)) | (Cell::UInt(_), Cell::Decimal(_)) => {
            crate::decimal::compare(a, b)
        }
        (Cell::Float(a), Cell::Float(b)) => a
            .partial_cmp(b)
            .ok_or_else(|| bad("non-finite float comparison")),
        (Cell::Float(a), Cell::Int(b)) if b.unsigned_abs() <= (1 << 53) => a
            .partial_cmp(&(*b as f64))
            .ok_or_else(|| bad("non-finite float comparison")),
        (Cell::Int(a), Cell::Float(b)) if a.unsigned_abs() <= (1 << 53) => (*a as f64)
            .partial_cmp(b)
            .ok_or_else(|| bad("non-finite float comparison")),
        (Cell::Text(a), Cell::Text(b)) => Ok(a.cmp(b)),
        (Cell::Json(a), Cell::Json(b)) => Ok(a.cmp(b)),
        (Cell::Binary(a), Cell::Binary(b)) => Ok(a.cmp(b)),
        (Cell::Binary(a), Cell::Text(b)) => Ok(a.as_slice().cmp(b.as_bytes())),
        (Cell::Text(a), Cell::Binary(b)) => Ok(a.as_bytes().cmp(b.as_slice())),
        (Cell::Date(a), Cell::Date(b)) => Ok(a.cmp(b)),
        (Cell::DateTime(a), Cell::DateTime(b)) => Ok(a.cmp(b)),
        (Cell::Timestamp(a), Cell::Timestamp(b)) => Ok(a.cmp(b)),
        (Cell::Time(a), Cell::Time(b)) => Ok(a.cmp(b)),
        (
            Cell::DateTime(_) | Cell::Timestamp(_),
            Cell::Int(_) | Cell::UInt(_) | Cell::Decimal(_),
        ) => compare_epoch_temporal(a, b),
        (
            Cell::Int(_) | Cell::UInt(_) | Cell::Decimal(_),
            Cell::DateTime(_) | Cell::Timestamp(_),
        ) => compare_epoch_temporal(b, a).map(Ordering::reverse),
        (Cell::Vector(_) | Cell::Vector64(_), _) | (_, Cell::Vector(_) | Cell::Vector64(_)) => {
            crate::vector_ops::compare(a, b)
        }
        _ => Err(Error::unsupported(
            "comparison between different types is not implemented",
        )),
    }
}

pub(crate) fn comparison_value(
    expr: &Expr,
    other: &Expr,
    schema: Option<&Schema>,
    row: &[Cell],
    context: EvalContext<'_>,
) -> Result<Cell> {
    comparison_value_cached(expr, other, schema, row, context, &mut None)
}

fn in_range_cast(
    expr: &Expr,
    target: &Kind,
    schema: Option<&Schema>,
    row: &[Cell],
    context: EvalContext<'_>,
) -> Result<Cell> {
    let value = if matches!(target, Kind::Decimal(..)) {
        if let Some(literal) = crate::decimal::literal(expr).filter(|s| !s.contains(['e', 'E'])) {
            Cell::Decimal(literal)
        } else {
            eval(expr, schema, row, context)?
        }
    } else {
        eval(expr, schema, row, context)?
    };
    if value == Cell::Null {
        return Ok(value);
    }
    match target {
        Kind::Bool => crate::boolean::comparison(value),
        k if k.is_integer() || matches!(k, Kind::Float | Kind::Float32) => {
            crate::numeric_cast::cast(value, k)
        }
        Kind::Decimal(p, s) => {
            crate::decimal::cast(value, &Kind::Decimal(if *p == 0 { 18 } else { *p }, *s))
        }
        Kind::Date => crate::date::comparison(value),
        Kind::Time(scale) => crate::time::comparison(value, *scale),
        Kind::DateTime(scale) => crate::datetime::comparison(value, *scale),
        Kind::Timestamp(scale) => crate::timestamp::comparison(value, *scale, context.time_zone),
        Kind::Char(_) | Kind::Varchar(_) | Kind::Text if matches!(value, Cell::Text(_)) => {
            Ok(value)
        }
        _ => Err(Error::unsupported(
            "IN_RANGE conversion to this type is not implemented",
        )),
    }
}

fn in_range_constants(
    values: &[&Expr],
    target: &Kind,
    schema: Option<&Schema>,
    context: EvalContext<'_>,
) -> Result<crate::context::InRangeConstants> {
    let raw_flag = if let Some(literal) = crate::decimal::literal(values[3])
        && literal.contains('.')
        && !literal.contains(['e', 'E'])
    {
        Cell::Decimal(literal)
    } else {
        eval(values[3], schema, &[], context)?
    };
    let flag = crate::numeric_cast::cast(raw_flag, &Kind::Uint8).map_err(|mut error| {
        if error.code == 1690 {
            error.state = "HY000";
        }
        error
    })?;
    let flag = match flag {
        Cell::UInt(flag) => flag as u8,
        Cell::Int(flag) => flag as u8,
        _ => {
            return Err(Error::new(
                20301,
                "HY000",
                "invalid input: 4th argument of in_range must be unsigned tinyint literal",
            ));
        }
    };
    let low = in_range_cast(values[1], target, schema, &[], context)?;
    let high = in_range_cast(values[2], target, schema, &[], context)?;
    if low == Cell::Null || high == Cell::Null {
        return Err(Error::new(
            20301,
            "HY000",
            "invalid input: 2nd and 3rd arguments not comparable",
        ));
    }
    let order = compare(&low, &high)?;
    Ok(crate::context::InRangeConstants {
        target: target.clone(),
        low,
        high,
        flag,
        empty: order.is_gt() || (flag != 0 && order.is_eq()),
    })
}

pub(crate) fn validate_in_range_constants(
    expr: &Expr,
    values: &[&Expr],
    target: &Kind,
    schema: Option<&Schema>,
    context: EvalContext<'_>,
) -> Result<()> {
    let constants = in_range_constants(values, target, schema, context)?;
    if let Some(cache) = context.evaluation_cache {
        cache.insert_in_range(expr, schema, context, constants);
    }
    Ok(())
}

// BETWEEN compares its input against two bounds. Cache the raw value, while
// retaining the existing per-comparison coercion for dates and decimals.
fn comparison_value_cached(
    expr: &Expr,
    other: &Expr,
    schema: Option<&Schema>,
    row: &[Cell],
    context: EvalContext<'_>,
    cached: &mut Option<Cell>,
) -> Result<Cell> {
    let mut value = || -> Result<Cell> {
        if let Some(value) = cached.as_ref() {
            return Ok(value.clone());
        }
        let result = eval(expr, schema, row, context)?;
        *cached = Some(result.clone());
        Ok(result)
    };
    let other_kind = crate::bind::validate_expr_in(other, schema, context)?;
    if crate::bind::validate_expr_in(expr, schema, context)? == Kind::Json
        && (other_kind.is_text() || other_kind.is_number() || other_kind == Kind::Json)
    {
        return crate::json::comparison(value()?, &other_kind);
    }
    if matches!(other_kind, Kind::Bool) {
        return crate::boolean::comparison(value()?);
    }
    if matches!(other_kind, Kind::Uint64)
        && let Expr::Value(Value::SingleQuotedString(value) | Value::DoubleQuotedString(value)) =
            expr
    {
        return value.trim().parse::<u64>().map(Cell::UInt).map_err(|_| {
            Error::unsupported("unsigned integer text comparison is not implemented")
        });
    }
    if other_kind.is_integer()
        && let Some(number) = crate::string_functions::binary_number(expr)
    {
        return crate::numeric_cast::cast(
            number?,
            if other_kind == Kind::Uint64 {
                &Kind::Uint64
            } else {
                &Kind::Int
            },
        );
    }
    if other_kind.is_integer()
        && matches!(
            crate::bind::validate_expr_in(expr, schema, context)?,
            Kind::Text | Kind::Char(_) | Kind::Varchar(_)
        )
    {
        return crate::numeric_cast::cast(
            value()?,
            if other_kind == Kind::Uint64 {
                &Kind::Uint64
            } else {
                &Kind::Int
            },
        );
    }
    if matches!(other_kind, Kind::Date) {
        return crate::date::comparison(value()?);
    }
    if let Kind::DateTime(scale) = other_kind {
        return crate::datetime::comparison(value()?, scale);
    }
    if let Kind::Timestamp(scale) = other_kind {
        return crate::timestamp::comparison(value()?, scale, context.time_zone);
    }
    if let Kind::Time(scale) = other_kind {
        if let Some(literal) = crate::decimal::literal(expr) {
            return crate::time::comparison(Cell::Decimal(literal), scale);
        }
        return crate::time::comparison(value()?, scale);
    }
    if matches!(other_kind, Kind::Decimal(..)) {
        if let Some(value) = crate::decimal::comparison_literal(expr)? {
            return Ok(Cell::Decimal(value));
        }
        if let Expr::Value(Value::SingleQuotedString(value) | Value::DoubleQuotedString(value)) =
            expr
        {
            return Ok(Cell::Decimal(value.clone()));
        }
    }
    value()
}

fn floating_literal(expr: &Expr) -> bool {
    match expr {
        Expr::Value(Value::Number(value, _)) => value.contains(['.', 'e', 'E']),
        Expr::Nested(inner)
        | Expr::UnaryOp {
            op: UnaryOperator::Plus | UnaryOperator::Minus,
            expr: inner,
        } => floating_literal(inner),
        _ => false,
    }
}

fn compare_expr(
    left: &Expr,
    right: &Expr,
    mut a: Cell,
    mut b: Cell,
    schema: Option<&Schema>,
    context: EvalContext<'_>,
) -> Result<Ordering> {
    if schema.is_some()
        && floating_literal(right)
        && let Cell::Float(value) = &mut b
        && crate::bind::validate_expr_in(left, schema, context)? == Kind::Float32
    {
        let rounded = *value as f32;
        if !rounded.is_finite() {
            return Err(Error::unsupported("FLOAT comparison literal out of range"));
        }
        *value = f64::from(rounded);
    } else if schema.is_some()
        && floating_literal(left)
        && let Cell::Float(value) = &mut a
        && crate::bind::validate_expr_in(right, schema, context)? == Kind::Float32
    {
        let rounded = *value as f32;
        if !rounded.is_finite() {
            return Err(Error::unsupported("FLOAT comparison literal out of range"));
        }
        *value = f64::from(rounded);
    }
    compare(&a, &b)
}

pub(crate) struct CompiledDateComparison {
    left: Expr,
    right: Expr,
    op: BinaryOperator,
    column: usize,
    column_on_left: bool,
    constant: std::cell::OnceCell<Cell>,
}

impl CompiledDateComparison {
    pub(crate) fn compile(
        expr: &Expr,
        schema: Option<&Schema>,
        context: EvalContext<'_>,
    ) -> Option<Self> {
        let Expr::BinaryOp { left, op, right } = crate::bind::unparenthesized(expr) else {
            return None;
        };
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
        let date_column = |expr: &Expr| {
            let Expr::Identifier(name) = crate::bind::unparenthesized(expr) else {
                return None;
            };
            let schema = schema?;
            let index = field_index(schema, &name.value).ok()?;
            (schema.fields.get(index)?.kind == Kind::Date).then_some(index)
        };
        let (column, column_on_left, constant) = if let Some(column) = date_column(left) {
            (column, true, right)
        } else {
            let column = date_column(right)?;
            (column, false, left)
        };
        if !crate::scalar_math::constant(constant)
            || crate::bind::validate_expr_in(constant, schema, context).ok()? != Kind::Date
        {
            return None;
        }
        Some(Self {
            left: left.as_ref().clone(),
            right: right.as_ref().clone(),
            op: op.clone(),
            column,
            column_on_left,
            constant: std::cell::OnceCell::new(),
        })
    }

    fn eval_batch(
        &self,
        schema: Option<&Schema>,
        row: crate::batch::BatchRow<'_>,
        context: EvalContext<'_>,
    ) -> Result<Option<bool>> {
        let column = row.value(self.column)?;
        if self.constant.get().is_none() {
            let (constant, column_expression) = if self.column_on_left {
                (&self.right, &self.left)
            } else {
                (&self.left, &self.right)
            };
            let value = comparison_value(constant, column_expression, schema, &[], context)?;
            let _ = self.constant.set(value);
        }
        let constant = self.constant.get().unwrap();
        if column.is_null() || *constant == Cell::Null {
            return Ok(None);
        }
        let ordering = match (column, constant) {
            (crate::batch::BatchValue::Date(column), Cell::Date(constant)) => {
                column.cmp(constant.as_str())
            }
            (column, constant) => {
                let column = crate::date::comparison(column.into_cell())?;
                if column == Cell::Null {
                    return Ok(None);
                }
                compare(&column, constant)?
            }
        };
        let ordering = if self.column_on_left {
            ordering
        } else {
            ordering.reverse()
        };
        Ok(Some(match self.op {
            BinaryOperator::Eq => ordering.is_eq(),
            BinaryOperator::NotEq => !ordering.is_eq(),
            BinaryOperator::Lt => ordering.is_lt(),
            BinaryOperator::LtEq => !ordering.is_gt(),
            BinaryOperator::Gt => ordering.is_gt(),
            BinaryOperator::GtEq => !ordering.is_lt(),
            _ => unreachable!("compiled DATE comparison operator"),
        }))
    }

    pub(crate) fn eval(
        &self,
        schema: Option<&Schema>,
        row: &[Cell],
        context: EvalContext<'_>,
    ) -> Result<Cell> {
        let result = |ordering: Ordering| {
            Cell::Int(i64::from(match self.op {
                BinaryOperator::Eq => ordering.is_eq(),
                BinaryOperator::NotEq => !ordering.is_eq(),
                BinaryOperator::Lt => ordering.is_lt(),
                BinaryOperator::LtEq => !ordering.is_gt(),
                BinaryOperator::Gt => ordering.is_gt(),
                BinaryOperator::GtEq => !ordering.is_lt(),
                _ => unreachable!("compiled DATE comparison operator"),
            }))
        };
        if self.constant.get().is_none() {
            // Preserve the interpreter's first-row operand and error ordering.
            let a = comparison_value(&self.left, &self.right, schema, row, context)?;
            let b = comparison_value(&self.right, &self.left, schema, row, context)?;
            if a == Cell::Null || b == Cell::Null {
                let constant = if self.column_on_left { b } else { a };
                let _ = self.constant.set(constant);
                return Ok(Cell::Null);
            }
            let ordering = compare(&a, &b)?;
            let constant = if self.column_on_left { b } else { a };
            let _ = self.constant.set(constant);
            return Ok(result(ordering));
        }
        let column = row
            .get(self.column)
            .ok_or_else(|| bad("invalid row for column reference"))?;
        let constant = self.constant.get().unwrap();
        if *column == Cell::Null || *constant == Cell::Null {
            return Ok(Cell::Null);
        }
        let ordering = match (column, constant) {
            (Cell::Date(_), Cell::Date(_)) => compare(column, constant)?,
            _ => {
                let column = crate::date::comparison(column.clone())?;
                if column == Cell::Null {
                    return Ok(Cell::Null);
                }
                compare(&column, constant)?
            }
        };
        Ok(result(if self.column_on_left {
            ordering
        } else {
            ordering.reverse()
        }))
    }
}

pub(crate) struct CompiledFilter {
    source: Option<Expr>,
    kind: CompiledFilterKind,
}

enum CompiledFilterKind {
    And(Vec<CompiledFilter>),
    Or(Vec<CompiledFilter>),
    Date(Box<CompiledDateComparison>),
    Comparison {
        left: CompiledExpr,
        right: CompiledExpr,
        op: BinaryOperator,
    },
    Between {
        value: CompiledExpr,
        low: CompiledExpr,
        high: CompiledExpr,
        negated: bool,
    },
    InList {
        value: CompiledExpr,
        list: Vec<CompiledExpr>,
        negated: bool,
    },
    InSubquery {
        expr: Box<Expr>,
        subquery: Box<Query>,
        negated: bool,
        prepared: RefCell<Option<Option<Rc<dyn Any>>>>,
        batch_column: bool,
    },
    ExistsFilter {
        subquery: Box<Query>,
        negated: bool,
        prepared: RefCell<Option<Option<Rc<dyn Any>>>>,
    },
    Other(Expr),
}

impl CompiledFilter {
    pub(crate) fn column_prune(
        &self,
        schema: &Schema,
        context: EvalContext<'_>,
    ) -> Vec<(usize, crate::storage::column_engine_read::PruneOp)> {
        self.source.as_ref().map_or_else(Vec::new, |expr| {
            Self::column_prune_expr(expr, schema, context)
        })
    }

    /// The interpreter evaluates every AND operand, including after false or
    /// NULL. Do not prune any part if another part could raise an error.
    pub(crate) fn column_prune_expr(
        expr: &Expr,
        schema: &Schema,
        context: EvalContext<'_>,
    ) -> Vec<(usize, crate::storage::column_engine_read::PruneOp)> {
        use crate::storage::column_engine_read::{PruneOp, PrunePredicate};
        fn column(expr: &Expr, schema: &Schema, context: EvalContext<'_>) -> Option<usize> {
            match crate::bind::unparenthesized(expr) {
                Expr::Identifier(name)
                    if name.quote_style.is_some() || !name.value.starts_with('@') =>
                {
                    field_index(schema, &name.value).ok()
                }
                Expr::CompoundIdentifier(parts)
                    if (2..=3).contains(&parts.len())
                        && parts.iter().all(|part| {
                            part.quote_style.is_some() || !part.value.starts_with('@')
                        }) =>
                {
                    resolve_scope(
                        Some(schema),
                        context.scope_columns,
                        &parts[parts.len() - 2].value,
                        &parts[parts.len() - 1].value,
                    )
                    .ok()?
                    .map(|column| column.index())
                }
                _ => None,
            }
        }
        fn literal(expr: &Expr, kind: &Kind, context: EvalContext<'_>) -> Option<Cell> {
            let expr = crate::bind::unparenthesized(expr);
            fn simple(expr: &Expr) -> bool {
                match crate::bind::unparenthesized(expr) {
                    Expr::Value(_) | Expr::TypedString { .. } => true,
                    Expr::UnaryOp {
                        op: UnaryOperator::Plus | UnaryOperator::Minus,
                        expr,
                    } => simple(expr),
                    _ => false,
                }
            }
            if !simple(expr) {
                return None;
            }
            let value = if matches!(kind, Kind::Decimal(..)) {
                match crate::decimal::comparison_literal(expr).ok()? {
                    Some(value) => Cell::Decimal(value),
                    None => match expr {
                        Expr::Value(
                            Value::SingleQuotedString(v) | Value::DoubleQuotedString(v),
                        ) => Cell::Decimal(v.clone()),
                        _ => return None,
                    },
                }
            } else {
                let value = eval(expr, None, &[], context).ok()?;
                match kind {
                    Kind::Date => crate::date::comparison(value).ok()?,
                    Kind::DateTime(scale) => crate::datetime::comparison(value, *scale).ok()?,
                    Kind::Timestamp(scale) => {
                        crate::timestamp::comparison(value, *scale, context.time_zone).ok()?
                    }
                    Kind::Time(scale) if matches!(value, Cell::Text(_)) => {
                        crate::time::comparison(value, *scale).ok()?
                    }
                    _ => value,
                }
            };
            PrunePredicate::supports(kind, &value).then_some(value)
        }
        fn visit(
            expr: &Expr,
            schema: &Schema,
            context: EvalContext<'_>,
            out: &mut Vec<(usize, PruneOp)>,
        ) -> Option<()> {
            match crate::bind::unparenthesized(expr) {
                Expr::BinaryOp {
                    left,
                    op: BinaryOperator::And,
                    right,
                } => {
                    visit(left, schema, context, out)?;
                    visit(right, schema, context, out)
                }
                Expr::BinaryOp { left, op, right } => {
                    let (index, value, reverse) = if let Some(index) = column(left, schema, context)
                    {
                        (index, right.as_ref(), false)
                    } else {
                        (column(right, schema, context)?, left.as_ref(), true)
                    };
                    let kind = &schema.fields.get(index)?.kind;
                    let value = literal(value, kind, context)?;
                    let op = match (op, reverse) {
                        (BinaryOperator::Eq, _) => PruneOp::Eq(value),
                        (BinaryOperator::Lt, false) | (BinaryOperator::Gt, true) => {
                            PruneOp::Lt(value)
                        }
                        (BinaryOperator::LtEq, false) | (BinaryOperator::GtEq, true) => {
                            PruneOp::Le(value)
                        }
                        (BinaryOperator::Gt, false) | (BinaryOperator::Lt, true) => {
                            PruneOp::Gt(value)
                        }
                        (BinaryOperator::GtEq, false) | (BinaryOperator::LtEq, true) => {
                            PruneOp::Ge(value)
                        }
                        _ => return None,
                    };
                    out.push((index, op));
                    Some(())
                }
                Expr::Between {
                    expr,
                    low,
                    high,
                    negated: false,
                } => {
                    let index = column(expr, schema, context)?;
                    let kind = &schema.fields.get(index)?.kind;
                    let low = literal(low, kind, context)?;
                    let high = literal(high, kind, context)?;
                    out.push((index, PruneOp::Ge(low)));
                    out.push((index, PruneOp::Le(high)));
                    Some(())
                }
                Expr::IsNull(inner) => {
                    out.push((column(inner, schema, context)?, PruneOp::IsNull));
                    Some(())
                }
                Expr::IsNotNull(inner) => {
                    out.push((column(inner, schema, context)?, PruneOp::IsNotNull));
                    Some(())
                }
                _ => None,
            }
        }
        let mut out = Vec::new();
        if visit(expr, schema, context, &mut out).is_none() {
            out.clear();
        }
        out
    }

    /// Only the leading conjunct may prune before subsequent SQL expressions run.
    pub(crate) fn may_match_block(
        &self,
        zones: &[Option<(String, String)>],
        integers: &[Option<(i64, i64)>],
        schema: &Schema,
        context: EvalContext<'_>,
    ) -> bool {
        let date = match &self.kind {
            CompiledFilterKind::And(parts) => {
                return parts
                    .first()
                    .is_none_or(|first| first.may_match_block(zones, integers, schema, context));
            }
            CompiledFilterKind::Date(date) => date,
            CompiledFilterKind::Comparison { left, right, op } => {
                let (column, value, column_on_left) = match (left, right) {
                    (
                        CompiledExpr::Column(column),
                        CompiledExpr::Constant {
                            value: Cell::Int(value),
                            ..
                        },
                    ) => (*column, *value, true),
                    (
                        CompiledExpr::Constant {
                            value: Cell::Int(value),
                            ..
                        },
                        CompiledExpr::Column(column),
                    ) => (*column, *value, false),
                    _ => return true,
                };
                if !schema
                    .fields
                    .get(column)
                    .is_some_and(|field| field.kind.is_integer())
                {
                    return true;
                }
                let Some(Some((min, max))) = integers.get(column) else {
                    return true;
                };
                return match (op, column_on_left) {
                    (BinaryOperator::Eq, _) => *min <= value && value <= *max,
                    (BinaryOperator::NotEq, _) => *min != value || *max != value,
                    (BinaryOperator::Lt, true) | (BinaryOperator::Gt, false) => *min < value,
                    (BinaryOperator::LtEq, true) | (BinaryOperator::GtEq, false) => *min <= value,
                    (BinaryOperator::Gt, true) | (BinaryOperator::Lt, false) => *max > value,
                    (BinaryOperator::GtEq, true) | (BinaryOperator::LtEq, false) => *max >= value,
                    _ => true,
                };
            }
            _ => return true,
        };
        let Some(Some((min, max))) = zones.get(date.column) else {
            return true;
        };
        if date.constant.get().is_none() {
            let (literal, column) = if date.column_on_left {
                (&date.right, &date.left)
            } else {
                (&date.left, &date.right)
            };
            let Ok(value) = comparison_value(literal, column, Some(schema), &[], context) else {
                return true;
            };
            let _ = date.constant.set(value);
        }
        let Some(Cell::Date(value)) = date.constant.get() else {
            return true;
        };
        match (&date.op, date.column_on_left) {
            (BinaryOperator::Eq, _) => min <= value && value <= max,
            (BinaryOperator::NotEq, _) => min != value || max != value,
            (BinaryOperator::Lt, true) | (BinaryOperator::Gt, false) => min < value,
            (BinaryOperator::LtEq, true) | (BinaryOperator::GtEq, false) => min <= value,
            (BinaryOperator::Gt, true) | (BinaryOperator::Lt, false) => max > value,
            (BinaryOperator::GtEq, true) | (BinaryOperator::LtEq, false) => max >= value,
            _ => true,
        }
    }

    fn storage_columns(&self, columns: &mut [bool]) -> bool {
        match &self.kind {
            CompiledFilterKind::And(operands) | CompiledFilterKind::Or(operands) => operands
                .iter()
                .all(|operand| operand.storage_columns(columns)),
            CompiledFilterKind::Date(date) => {
                columns[date.column] = true;
                true
            }
            CompiledFilterKind::Comparison { left, right, .. } => {
                left.storage_columns(columns) && right.storage_columns(columns)
            }
            CompiledFilterKind::Between {
                value, low, high, ..
            } => {
                value.storage_columns(columns)
                    && low.storage_columns(columns)
                    && high.storage_columns(columns)
            }
            CompiledFilterKind::InList { value, list, .. } => {
                value.storage_columns(columns)
                    && list.iter().all(|item| item.storage_columns(columns))
            }
            CompiledFilterKind::InSubquery { .. }
            | CompiledFilterKind::ExistsFilter { .. }
            | CompiledFilterKind::Other(_) => false,
        }
    }

    /// A leading deterministic conjunct can reject rows before wider decoding.
    /// Unknown remains a candidate for the complete predicate and its NULL rules.
    pub(crate) fn leading_column_prefilter(
        expr: &Expr,
        schema: &Schema,
        context: EvalContext<'_>,
        output_columns: usize,
    ) -> Option<(Self, Vec<bool>)> {
        let mut conjuncts = Vec::new();
        let mut pending = vec![expr];
        while let Some(expr) = pending.pop() {
            match crate::bind::unparenthesized(expr) {
                Expr::BinaryOp {
                    left,
                    op: BinaryOperator::And,
                    right,
                } => {
                    pending.push(right);
                    pending.push(left);
                }
                expr => conjuncts.push(expr),
            }
        }
        let candidate = conjuncts.into_iter().next()?;
        let filter = Self::compile(candidate, Some(schema), context);
        let mut projection = vec![false; schema.fields.len()];
        if !filter.storage_columns(&mut projection) {
            return None;
        }
        let columns = projection.iter().filter(|&&selected| selected).count();
        (columns > 0 && columns < output_columns).then_some((filter, projection))
    }

    /// An uncorrelated IN conjunct can reject a row using only its key columns.
    /// Unknown remains a candidate for the complete predicate and its NULL rules.
    pub(crate) fn independent_in_prefilter(
        expr: &Expr,
        schema: &Schema,
        context: EvalContext<'_>,
        cache_output_columns: Option<usize>,
    ) -> Option<(Self, Vec<bool>, Option<crate::storage::ScanCacheKey>)> {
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
        let subqueries = context.subqueries?;
        let mut candidates = Vec::new();
        conjuncts(expr, &mut candidates);
        'candidate: for candidate in candidates {
            let Expr::InSubquery {
                expr: key,
                subquery,
                negated,
            } = crate::bind::unparenthesized(candidate)
            else {
                continue;
            };
            if !matches!(
                subqueries.is_correlated(subquery, context, Some(schema)),
                Ok(false)
            ) {
                continue;
            }
            let mut projection = vec![false; schema.fields.len()];
            let mut columns = Vec::new();
            let mut kinds = Vec::new();
            let mut nullable = false;
            for expr in crate::bind::row_values(key) {
                let Expr::Identifier(name) = crate::bind::unparenthesized(expr) else {
                    continue 'candidate;
                };
                let Ok(index) = field_index(schema, &name.value) else {
                    continue 'candidate;
                };
                projection[index] = true;
                columns.push(index);
                kinds.push(schema.fields[index].kind.clone());
                nullable |= schema.fields[index].nullable;
            }
            let prefilter_columns = projection.iter().filter(|&&selected| selected).count();
            let cache_key = if !*negated
                && cache_output_columns.is_some_and(|output| prefilter_columns < output)
            {
                subqueries
                    .rows(subquery, context, Some(schema), &[])
                    .ok()
                    .and_then(|rows| {
                        crate::storage::ScanCacheKey::from_rows(columns, nullable, &rows, &kinds)
                    })
            } else {
                None
            };
            return Some((
                Self::compile(candidate, Some(schema), context),
                projection,
                cache_key,
            ));
        }
        None
    }

    pub(crate) fn compile(expr: &Expr, schema: Option<&Schema>, context: EvalContext<'_>) -> Self {
        let mut result = Self::compile_inner(expr, schema, context);
        result.source = Some(expr.clone());
        result
    }

    fn compile_inner(expr: &Expr, schema: Option<&Schema>, context: EvalContext<'_>) -> Self {
        let expr = crate::bind::unparenthesized(expr);
        if let Expr::BinaryOp { left, op, right } = expr
            && matches!(op, BinaryOperator::And | BinaryOperator::Or)
        {
            let mut operands = Vec::new();
            Self::flatten(left, op, &mut operands);
            Self::flatten(right, op, &mut operands);
            let operands = operands
                .iter()
                .map(|operand| Self::compile(operand, schema, context))
                .collect();
            return Self {
                source: None,
                kind: if *op == BinaryOperator::And {
                    CompiledFilterKind::And(operands)
                } else {
                    CompiledFilterKind::Or(operands)
                },
            };
        }
        if let Some(date) = CompiledDateComparison::compile(expr, schema, context) {
            return Self {
                source: None,
                kind: CompiledFilterKind::Date(Box::new(date)),
            };
        }
        if let Expr::BinaryOp { left, op, right } = expr
            && Self::comparison_operator(op)
            && let (Ok(left_kind), Ok(right_kind)) = (
                crate::bind::validate_expr_in(left, schema, context),
                crate::bind::validate_expr_in(right, schema, context),
            )
            && Self::raw_comparable(&left_kind, &right_kind)
            && let (Some(left), Some(right)) = (
                CompiledExpr::compile(left, schema, context),
                CompiledExpr::compile(right, schema, context),
            )
        {
            return Self {
                source: None,
                kind: CompiledFilterKind::Comparison {
                    left,
                    right,
                    op: op.clone(),
                },
            };
        }
        if let Expr::Between {
            expr: value,
            low,
            high,
            negated,
        } = expr
            && let (Ok(value_kind), Ok(low_kind), Ok(high_kind)) = (
                crate::bind::validate_expr_in(value, schema, context),
                crate::bind::validate_expr_in(low, schema, context),
                crate::bind::validate_expr_in(high, schema, context),
            )
            && Self::raw_comparable(&value_kind, &low_kind)
            && Self::raw_comparable(&value_kind, &high_kind)
            && let (Some(value), Some(low), Some(high)) = (
                CompiledExpr::compile(value, schema, context),
                CompiledExpr::compile(low, schema, context),
                CompiledExpr::compile(high, schema, context),
            )
        {
            return Self {
                source: None,
                kind: CompiledFilterKind::Between {
                    value,
                    low,
                    high,
                    negated: *negated,
                },
            };
        }
        if let Expr::InList {
            expr: value,
            list,
            negated,
        } = expr
            && let Some(compiled) = Self::compile_in_list(value, list, *negated, schema, context)
        {
            return compiled;
        }
        if let Expr::InSubquery {
            expr,
            subquery,
            negated,
        } = expr
        {
            return Self {
                source: None,
                kind: CompiledFilterKind::InSubquery {
                    expr: expr.clone(),
                    subquery: subquery.clone(),
                    negated: *negated,
                    prepared: RefCell::new(None),
                    batch_column: subquery.limit.is_none()
                        && subquery.offset.is_none()
                        && subquery.fetch.is_none()
                        && subquery.limit_by.is_empty()
                        && schema.is_some_and(|schema| {
                            let column = match crate::bind::unparenthesized(expr) {
                                Expr::Identifier(name) => field_index(schema, &name.value).ok(),
                                Expr::CompoundIdentifier(parts)
                                    if (2..=3).contains(&parts.len()) =>
                                {
                                    crate::context::resolve_scope(
                                        Some(schema),
                                        context.scope_columns,
                                        &parts[parts.len() - 2].value,
                                        &parts[parts.len() - 1].value,
                                    )
                                    .ok()
                                    .flatten()
                                    .map(|column| column.index())
                                }
                                _ => None,
                            };
                            column
                                .and_then(|index| schema.fields.get(index))
                                .is_some_and(|field| field.kind.is_integer())
                        }),
                },
            };
        }
        Self {
            source: None,
            kind: CompiledFilterKind::Other(expr.clone()),
        }
    }

    /// Only an EXISTS that is itself a WHERE conjunct can become SEMI/ANTI.
    pub(crate) fn compile_where(
        expr: &Expr,
        schema: Option<&Schema>,
        context: EvalContext<'_>,
    ) -> Self {
        fn mark(filter: &mut CompiledFilter) {
            match &mut filter.kind {
                CompiledFilterKind::And(parts) => parts.iter_mut().for_each(mark),
                CompiledFilterKind::Other(Expr::Exists { subquery, negated }) => {
                    filter.kind = CompiledFilterKind::ExistsFilter {
                        subquery: subquery.clone(),
                        negated: *negated,
                        prepared: RefCell::new(None),
                    };
                }
                _ => {}
            }
        }
        let mut filter = Self::compile(expr, schema, context);
        mark(&mut filter);
        filter
    }

    fn compile_in_list(
        expr: &Expr,
        list: &[Expr],
        negated: bool,
        schema: Option<&Schema>,
        context: EvalContext<'_>,
    ) -> Option<Self> {
        if list.is_empty() {
            return None;
        }
        let [expr] = crate::bind::row_values(expr) else {
            return None;
        };
        let kind = crate::bind::validate_expr_in(expr, schema, context).ok()?;
        let value = CompiledExpr::compile(expr, schema, context)?;
        let mut compiled = Vec::with_capacity(list.len());
        for item in list {
            let [item] = crate::bind::row_values(item) else {
                return None;
            };
            let item_kind = crate::bind::validate_expr_in(item, schema, context).ok()?;
            if !Self::raw_comparable(&kind, &item_kind) {
                return None;
            }
            compiled.push(CompiledExpr::compile(item, schema, context)?);
        }
        Some(Self {
            source: None,
            kind: CompiledFilterKind::InList {
                value,
                list: compiled,
                negated,
            },
        })
    }

    fn flatten<'a>(expr: &'a Expr, operator: &BinaryOperator, output: &mut Vec<&'a Expr>) {
        let expr = crate::bind::unparenthesized(expr);
        if let Expr::BinaryOp { left, op, right } = expr
            && op == operator
        {
            Self::flatten(left, operator, output);
            Self::flatten(right, operator, output);
        } else {
            output.push(expr);
        }
    }

    fn comparison_operator(operator: &BinaryOperator) -> bool {
        matches!(
            operator,
            BinaryOperator::Eq
                | BinaryOperator::NotEq
                | BinaryOperator::Lt
                | BinaryOperator::LtEq
                | BinaryOperator::Gt
                | BinaryOperator::GtEq
        )
    }

    fn raw_comparable(left: &Kind, right: &Kind) -> bool {
        let exact_numeric = |kind: &Kind| kind.is_integer() || matches!(kind, Kind::Decimal(..));
        (exact_numeric(left) && exact_numeric(right))
            || (matches!(left, Kind::Float) && matches!(right, Kind::Float))
            || (left.is_text() && right.is_text())
            || (left == right && matches!(left, Kind::Date))
    }

    fn compare(
        left: &CompiledExpr,
        right: &CompiledExpr,
        op: &BinaryOperator,
        row: &[Cell],
        context: EvalContext<'_>,
    ) -> Result<Cell> {
        let left = left.filter_value(row, context)?;
        let right = right.filter_value(row, context)?;
        if matches!(left.as_ref(), Cell::Null) || matches!(right.as_ref(), Cell::Null) {
            return Ok(Cell::Null);
        }
        let ordering = compare(left.as_ref(), right.as_ref())?;
        Ok(Cell::Int(i64::from(match op {
            BinaryOperator::Eq => ordering.is_eq(),
            BinaryOperator::NotEq => !ordering.is_eq(),
            BinaryOperator::Lt => ordering.is_lt(),
            BinaryOperator::LtEq => !ordering.is_gt(),
            BinaryOperator::Gt => ordering.is_gt(),
            BinaryOperator::GtEq => !ordering.is_lt(),
            _ => unreachable!("compiled filter comparison operator"),
        })))
    }

    pub(crate) fn batch_support(&self) -> bool {
        match &self.kind {
            CompiledFilterKind::And(operands) | CompiledFilterKind::Or(operands) => {
                operands.iter().all(Self::batch_support)
            }
            CompiledFilterKind::Date(_) => true,
            CompiledFilterKind::Comparison { left, right, .. } => {
                left.batch_support() && right.batch_support()
            }
            CompiledFilterKind::Between {
                value, low, high, ..
            } => value.batch_support() && low.batch_support() && high.batch_support(),
            CompiledFilterKind::InList { value, list, .. } => {
                value.batch_support() && list.iter().all(CompiledExpr::batch_support)
            }
            CompiledFilterKind::Other(expr) => Self::null_column(expr).is_some(),
            CompiledFilterKind::InSubquery { .. } | CompiledFilterKind::ExistsFilter { .. } => {
                false
            }
        }
    }

    fn null_column(expr: &Expr) -> Option<(&str, bool)> {
        let (expr, negated) = match crate::bind::unparenthesized(expr) {
            Expr::IsNull(expr) => (expr, false),
            Expr::IsNotNull(expr) => (expr, true),
            _ => return None,
        };
        let Expr::Identifier(name) = crate::bind::unparenthesized(expr) else {
            return None;
        };
        if name.quote_style.is_none() && name.value.starts_with('@') {
            return None;
        }
        Some((&name.value, negated))
    }

    // WHERE conjuncts can use bounded semi/anti and scalar MARK batches.
    // OR and unsupported shapes retain their ordinary row paths.
    pub(crate) fn batch_where_support(&self) -> bool {
        match &self.kind {
            CompiledFilterKind::And(parts) => parts.iter().all(Self::batch_where_support),
            CompiledFilterKind::ExistsFilter { .. } => true,
            CompiledFilterKind::InSubquery { batch_column, .. } => *batch_column,
            _ => self.batch_support(),
        }
    }

    pub(crate) fn has_batch_subquery(&self) -> bool {
        match &self.kind {
            CompiledFilterKind::And(parts) => parts.iter().any(Self::has_batch_subquery),
            CompiledFilterKind::ExistsFilter { .. } | CompiledFilterKind::InSubquery { .. } => true,
            _ => false,
        }
    }

    fn batch_ordering(left: &CompiledValue, right: &CompiledValue) -> Result<Option<Ordering>> {
        use crate::batch::BatchValue;
        let left = left.batch_value();
        let right = right.batch_value();
        if left.is_null() || right.is_null() {
            return Ok(None);
        }
        let direct = match (left, right) {
            (BatchValue::Int(left), BatchValue::Int(right)) => Some(left.cmp(&right)),
            (BatchValue::UInt(left), BatchValue::UInt(right)) => Some(left.cmp(&right)),
            (BatchValue::Int(left), BatchValue::UInt(right)) => {
                Some(u64::try_from(left).map_or(Ordering::Less, |left| left.cmp(&right)))
            }
            (BatchValue::UInt(left), BatchValue::Int(right)) => {
                Some(u64::try_from(right).map_or(Ordering::Greater, |right| left.cmp(&right)))
            }
            (BatchValue::Float(left), BatchValue::Float(right)) => left.partial_cmp(&right),
            (BatchValue::Text(left), BatchValue::Text(right))
            | (BatchValue::Date(left), BatchValue::Date(right))
            | (BatchValue::DateTime(left), BatchValue::DateTime(right))
            | (BatchValue::Timestamp(left), BatchValue::Timestamp(right)) => Some(left.cmp(right)),
            (BatchValue::Time(left), BatchValue::Time(right)) => Some(left.cmp(&right)),
            (left, right) => match (left.fixed(), right.fixed()) {
                (Some(left), Some(right)) => crate::decimal::compare_fixed(left, right),
                _ => None,
            },
        };
        if let Some(ordering) = direct {
            return Ok(Some(ordering));
        }
        compare(&left.into_cell(), &right.into_cell()).map(Some)
    }

    fn batch_comparison(
        left: &CompiledExpr,
        right: &CompiledExpr,
        op: &BinaryOperator,
        row: crate::batch::BatchRow<'_>,
        context: EvalContext<'_>,
    ) -> Result<Option<bool>> {
        let left = left.eval_batch(row, context)?;
        let right = right.eval_batch(row, context)?;
        let Some(ordering) = Self::batch_ordering(&left, &right)? else {
            return Ok(None);
        };
        Ok(Some(match op {
            BinaryOperator::Eq => ordering.is_eq(),
            BinaryOperator::NotEq => !ordering.is_eq(),
            BinaryOperator::Lt => ordering.is_lt(),
            BinaryOperator::LtEq => !ordering.is_gt(),
            BinaryOperator::Gt => ordering.is_gt(),
            BinaryOperator::GtEq => !ordering.is_lt(),
            _ => unreachable!("compiled filter comparison operator"),
        }))
    }

    pub(crate) fn select_batch(
        &self,
        batch: &crate::batch::DataBatch,
        schema: Option<&Schema>,
        context: EvalContext<'_>,
    ) -> Result<Vec<u32>> {
        if let Some(selected) = self.select_vector_filter(batch, schema, context) {
            return Ok(selected);
        }
        if self.has_batch_subquery() {
            let values = self.eval_where_batch(batch, schema, context)?;
            return Ok(values
                .into_iter()
                .enumerate()
                .filter_map(|(index, value)| (value == Some(true)).then_some(index as u32))
                .collect());
        }
        let mut selected = Vec::with_capacity(batch.rows());
        for row in 0..batch.rows() {
            if self.eval_batch(schema, batch.row(row), context)? == Some(true) {
                selected.push(row as u32);
            }
        }
        Ok(selected)
    }

    fn select_vector_filter(
        &self,
        batch: &crate::batch::DataBatch,
        schema: Option<&Schema>,
        context: EvalContext<'_>,
    ) -> Option<Vec<u32>> {
        if let Some(selected) = self.select_signed_filter(batch) {
            return Some(selected);
        }
        if let Some(selected) = self.select_ordered_filter(batch) {
            return Some(selected);
        }
        if let CompiledFilterKind::Other(expr) = &self.kind {
            let (name, negated) = Self::null_column(expr)?;
            let column = field_index(schema?, name).ok()?;
            return batch.select_null_values(column, negated);
        }
        if let CompiledFilterKind::Date(date) = &self.kind {
            if batch.rows() == 0 {
                return Some(Vec::new());
            }
            if date.constant.get().is_none() {
                let (constant, column) = if date.column_on_left {
                    (&date.right, &date.left)
                } else {
                    (&date.left, &date.right)
                };
                let value = comparison_value(constant, column, schema, &[], context).ok()?;
                let _ = date.constant.set(value);
            }
            let Cell::Date(constant) = date.constant.get()? else {
                return None;
            };
            let constant = crate::batch::canonical_date_days(constant)?;
            return batch.select_date_days(date.column, |value| {
                let order = if date.column_on_left {
                    value.cmp(&constant)
                } else {
                    constant.cmp(&value)
                };
                match date.op {
                    BinaryOperator::Eq => order.is_eq(),
                    BinaryOperator::NotEq => !order.is_eq(),
                    BinaryOperator::Lt => order.is_lt(),
                    BinaryOperator::LtEq => !order.is_gt(),
                    BinaryOperator::Gt => order.is_gt(),
                    BinaryOperator::GtEq => !order.is_lt(),
                    _ => unreachable!("compiled DATE comparison operator"),
                }
            });
        }
        if let CompiledFilterKind::And(operands) | CompiledFilterKind::Or(operands) = &self.kind {
            let and = matches!(&self.kind, CompiledFilterKind::And(_));
            let mut mask = vec![and; batch.rows()];
            for operand in operands {
                let mut child = vec![false; batch.rows()];
                for row in operand.select_vector_filter(batch, schema, context)? {
                    child[row as usize] = true;
                }
                for (value, child) in mask.iter_mut().zip(child) {
                    if and {
                        *value &= child;
                    } else {
                        *value |= child;
                    }
                }
            }
            return Some(
                mask.into_iter()
                    .enumerate()
                    .filter_map(|(row, value)| value.then_some(row as u32))
                    .collect(),
            );
        }
        None
    }

    // Only combine pure signed column predicates and constants. Arbitrary expressions
    // retain the established per-row evaluation and its error ordering.
    fn select_signed_filter(&self, batch: &crate::batch::DataBatch) -> Option<Vec<u32>> {
        if let CompiledFilterKind::Comparison { left, right, op } = &self.kind {
            let operands = match (left, right) {
                (
                    CompiledExpr::Column(column),
                    CompiledExpr::Constant {
                        value: Cell::Int(value),
                        ..
                    },
                ) => Some((*column, *value, false)),
                (
                    CompiledExpr::Constant {
                        value: Cell::Int(value),
                        ..
                    },
                    CompiledExpr::Column(column),
                ) => Some((*column, *value, true)),
                _ => None,
            };
            if let Some((column, value, reversed)) = operands
                && let Some((values, valid)) = batch.signed_column_bits(column)
                && let Some(selected) = Self::select_signed(values, valid, value, op, reversed)
            {
                return Some(selected);
            }
        }
        if let CompiledFilterKind::Between {
            value: CompiledExpr::Column(column),
            low:
                CompiledExpr::Constant {
                    value: Cell::Int(low),
                    ..
                },
            high:
                CompiledExpr::Constant {
                    value: Cell::Int(high),
                    ..
                },
            negated,
        } = &self.kind
            && let Some((values, valid)) = batch.signed_column_bits(*column)
        {
            return Some(Self::select_signed_where(values, valid, |value| {
                (value >= *low && value <= *high) ^ *negated
            }));
        }
        if let CompiledFilterKind::InList {
            value: CompiledExpr::Column(column),
            list,
            negated,
        } = &self.kind
            && let Some((values, valid)) = batch.signed_column_bits(*column)
        {
            let mut members = Vec::with_capacity(list.len());
            let mut has_null = false;
            for item in list {
                match item {
                    CompiledExpr::Constant {
                        value: Cell::Int(value),
                        ..
                    } => members.push(*value),
                    CompiledExpr::Constant {
                        value: Cell::Null, ..
                    } => has_null = true,
                    _ => return None,
                }
            }
            return Some(Self::select_signed_where(values, valid, |value| {
                let found = members.contains(&value);
                if *negated { !found && !has_null } else { found }
            }));
        }
        if let Some(selected) = self.select_decimal_filter(batch) {
            return Some(selected);
        }
        if let CompiledFilterKind::And(operands) | CompiledFilterKind::Or(operands) = &self.kind {
            let and = matches!(&self.kind, CompiledFilterKind::And(_));
            let mut mask = vec![and; batch.rows()];
            for operand in operands {
                let selected = operand.select_signed_filter(batch)?;
                let mut child = vec![false; batch.rows()];
                for row in selected {
                    child[row as usize] = true;
                }
                for (value, child) in mask.iter_mut().zip(child) {
                    if and {
                        *value &= child;
                    } else {
                        *value |= child;
                    }
                }
            }
            return Some(
                mask.into_iter()
                    .enumerate()
                    .filter_map(|(row, value)| value.then_some(row as u32))
                    .collect(),
            );
        }
        None
    }

    fn select_ordered_filter(&self, batch: &crate::batch::DataBatch) -> Option<Vec<u32>> {
        use crate::batch::BatchValue;
        fn constant(expr: &CompiledExpr) -> Option<BatchValue<'_>> {
            let CompiledExpr::Constant { value, .. } = expr else {
                return None;
            };
            Some(BatchValue::from_cell(value))
        }
        fn order(left: BatchValue<'_>, right: BatchValue<'_>) -> Option<Ordering> {
            match (left, right) {
                (BatchValue::UInt(a), BatchValue::UInt(b)) => Some(a.cmp(&b)),
                (BatchValue::UInt(a), BatchValue::Int(b)) => {
                    Some(u64::try_from(b).map_or(Ordering::Greater, |b| a.cmp(&b)))
                }
                (BatchValue::Float(a), BatchValue::Float(b)) => a.partial_cmp(&b),
                (BatchValue::DateDays(a), BatchValue::Date(b)) => {
                    Some(a.cmp(&crate::batch::canonical_date_days(b)?))
                }
                (BatchValue::DateDays(a), BatchValue::DateDays(b)) => Some(a.cmp(&b)),
                (BatchValue::Text(a), BatchValue::Text(b)) => Some(a.cmp(b)),
                _ => None,
            }
        }
        fn test(order: Ordering, op: &BinaryOperator) -> Option<bool> {
            Some(match op {
                BinaryOperator::Eq => order.is_eq(),
                BinaryOperator::NotEq => !order.is_eq(),
                BinaryOperator::Lt => order.is_lt(),
                BinaryOperator::LtEq => !order.is_gt(),
                BinaryOperator::Gt => order.is_gt(),
                BinaryOperator::GtEq => !order.is_lt(),
                _ => return None,
            })
        }
        match &self.kind {
            CompiledFilterKind::Comparison { left, right, op } => {
                let (column, value, reversed) = match (left, right) {
                    (CompiledExpr::Column(column), right) => (*column, constant(right)?, false),
                    (left, CompiledExpr::Column(column)) => (*column, constant(left)?, true),
                    _ => return None,
                };
                if !Self::comparison_operator(op) {
                    return None;
                }
                batch.select_ordered_values(column, |item| {
                    let ord = order(item, value)?;
                    test(if reversed { ord.reverse() } else { ord }, op)
                })
            }
            CompiledFilterKind::Between {
                value: CompiledExpr::Column(column),
                low,
                high,
                negated,
            } => {
                let low = constant(low)?;
                let high = constant(high)?;
                batch.select_ordered_values(*column, |item| {
                    Some((!order(item, low)?.is_lt() && !order(item, high)?.is_gt()) ^ negated)
                })
            }
            CompiledFilterKind::InList {
                value: CompiledExpr::Column(column),
                list,
                negated,
            } => {
                let mut values = Vec::with_capacity(list.len());
                let mut has_null = false;
                for item in list {
                    let item = constant(item)?;
                    if item.is_null() {
                        has_null = true;
                    } else {
                        values.push(item);
                    }
                }
                batch.select_ordered_values(*column, |item| {
                    let mut found = false;
                    for &value in &values {
                        found |= order(item, value)?.is_eq();
                    }
                    Some(if *negated { !found && !has_null } else { found })
                })
            }
            _ => None,
        }
    }

    fn select_decimal_filter(&self, batch: &crate::batch::DataBatch) -> Option<Vec<u32>> {
        use crate::decimal::{FixedDecimal, compare_fixed};
        fn constant(expr: &CompiledExpr) -> Option<FixedDecimal> {
            let CompiledExpr::Constant { value, .. } = expr else {
                return None;
            };
            FixedDecimal::from_cell(value)
        }
        fn test(order: Ordering, op: &BinaryOperator) -> Option<bool> {
            Some(match op {
                BinaryOperator::Eq => order.is_eq(),
                BinaryOperator::NotEq => !order.is_eq(),
                BinaryOperator::Lt => order.is_lt(),
                BinaryOperator::LtEq => !order.is_gt(),
                BinaryOperator::Gt => order.is_gt(),
                BinaryOperator::GtEq => !order.is_lt(),
                _ => return None,
            })
        }
        match &self.kind {
            CompiledFilterKind::Comparison { left, right, op } => {
                let (column, value, reversed) = match (left, right) {
                    (CompiledExpr::Column(column), right) => (*column, constant(right)?, false),
                    (left, CompiledExpr::Column(column)) => (*column, constant(left)?, true),
                    _ => return None,
                };
                if !Self::comparison_operator(op) {
                    return None;
                }
                batch.select_fixed_decimal(column, |item| {
                    let order = compare_fixed(item, value)?;
                    test(if reversed { order.reverse() } else { order }, op)
                })
            }
            CompiledFilterKind::Between {
                value: CompiledExpr::Column(column),
                low,
                high,
                negated,
            } => {
                let low = constant(low)?;
                let high = constant(high)?;
                batch.select_fixed_decimal(*column, |item| {
                    Some(
                        (!compare_fixed(item, low)?.is_lt() && !compare_fixed(item, high)?.is_gt())
                            ^ negated,
                    )
                })
            }
            CompiledFilterKind::InList {
                value: CompiledExpr::Column(column),
                list,
                negated,
            } => {
                let mut values = Vec::with_capacity(list.len());
                let mut has_null = false;
                for item in list {
                    if matches!(
                        item,
                        CompiledExpr::Constant {
                            value: Cell::Null,
                            ..
                        }
                    ) {
                        has_null = true;
                    } else {
                        values.push(constant(item)?);
                    }
                }
                batch.select_fixed_decimal(*column, |item| {
                    let mut found = false;
                    for &value in &values {
                        found |= compare_fixed(item, value)?.is_eq();
                    }
                    Some(if *negated { !found && !has_null } else { found })
                })
            }
            _ => None,
        }
    }

    fn select_signed_where(
        values: &[i64],
        valid: Option<&[u64]>,
        predicate: impl Fn(i64) -> bool,
    ) -> Vec<u32> {
        let mut selected = Vec::with_capacity(values.len());
        if let Some(valid) = valid {
            for (row, &value) in values.iter().enumerate() {
                if valid[row / 64] & (1 << (row % 64)) != 0 && predicate(value) {
                    selected.push(row as u32);
                }
            }
        } else {
            for (row, &value) in values.iter().enumerate() {
                if predicate(value) {
                    selected.push(row as u32);
                }
            }
        }
        selected
    }

    fn select_signed(
        values: &[i64],
        valid: Option<&[u64]>,
        constant: i64,
        op: &BinaryOperator,
        reversed: bool,
    ) -> Option<Vec<u32>> {
        let mut selected = Vec::with_capacity(values.len());
        macro_rules! collect {
            ($operator:tt) => {{
                if let Some(valid) = valid {
                    for (index, value) in values.iter().enumerate() {
                        if valid[index / 64] & (1 << (index % 64)) != 0 && *value $operator constant {
                            selected.push(index as u32);
                        }
                    }
                } else {
                    for (index, value) in values.iter().enumerate() {
                        if *value $operator constant {
                            selected.push(index as u32);
                        }
                    }
                }
            }};
        }
        match (op, reversed) {
            (BinaryOperator::Eq, _) => collect!(==),
            (BinaryOperator::NotEq, _) => collect!(!=),
            (BinaryOperator::Lt, false) | (BinaryOperator::Gt, true) => collect!(<),
            (BinaryOperator::LtEq, false) | (BinaryOperator::GtEq, true) => collect!(<=),
            (BinaryOperator::Gt, false) | (BinaryOperator::Lt, true) => collect!(>),
            (BinaryOperator::GtEq, false) | (BinaryOperator::LtEq, true) => collect!(>=),
            _ => return None,
        }
        Some(selected)
    }

    fn eval_where_batch(
        &self,
        batch: &crate::batch::DataBatch,
        schema: Option<&Schema>,
        context: EvalContext<'_>,
    ) -> Result<Vec<Option<bool>>> {
        match &self.kind {
            CompiledFilterKind::And(parts) => {
                let mut values = vec![Some(true); batch.rows()];
                for (index, part) in parts.iter().enumerate() {
                    if batch.rows() != 0
                        && let CompiledFilterKind::ExistsFilter {
                            subquery: first,
                            negated: false,
                            prepared: first_plan,
                        } = &part.kind
                        && let Some(CompiledFilter {
                            kind:
                                CompiledFilterKind::ExistsFilter {
                                    subquery: second,
                                    negated: true,
                                    prepared: second_plan,
                                },
                            ..
                        }) = parts.get(index + 1)
                        && let (Some(executor), Some(schema)) = (context.subqueries, schema)
                    {
                        let unprepared =
                            first_plan.borrow().is_none() && second_plan.borrow().is_none();
                        if unprepared {
                            let row = (0..schema.fields.len())
                                .map(|column| batch.row(0).value(column).map(|v| v.into_cell()))
                                .collect::<Result<Row>>()?;
                            if let Some((first, second)) = executor
                                .prepare_exists_pair(first, second, context, schema, &row)?
                            {
                                *first_plan.borrow_mut() = Some(Some(first));
                                *second_plan.borrow_mut() = Some(Some(second));
                            }
                        }
                    }
                    for (value, next) in values
                        .iter_mut()
                        .zip(part.eval_where_batch(batch, schema, context)?)
                    {
                        *value = if *value == Some(false) || next == Some(false) {
                            Some(false)
                        } else if value.is_none() || next.is_none() {
                            None
                        } else {
                            Some(true)
                        };
                    }
                }
                Ok(values)
            }
            CompiledFilterKind::ExistsFilter {
                subquery,
                negated,
                prepared,
            } => {
                if batch.rows() == 0 {
                    return Ok(Vec::new());
                }
                let executor = context
                    .subqueries
                    .ok_or_else(|| Error::unsupported("subqueries are not implemented here"))?;
                if prepared.borrow().is_none() {
                    let schema = schema.ok_or_else(|| bad("missing batch schema"))?;
                    let row = (0..schema.fields.len())
                        .map(|column| batch.row(0).value(column).map(|v| v.into_cell()))
                        .collect::<Result<Row>>()?;
                    *prepared.borrow_mut() = Some(executor.prepare_exists_filter(
                        subquery,
                        context,
                        Some(schema),
                        &row,
                    )?);
                }
                let plan = prepared.borrow().as_ref().unwrap().clone();
                let Some(plan) = plan else {
                    return Err(Error::resource("batch semi join requires row fallback"));
                };
                let Some(matches) =
                    executor.probe_exists_batch(plan.as_ref(), context, schema, batch)?
                else {
                    return Err(Error::resource("batch semi join requires row fallback"));
                };
                Ok(matches
                    .into_iter()
                    .map(|matched| Some(matched ^ negated))
                    .collect())
            }
            CompiledFilterKind::InSubquery {
                expr,
                subquery,
                negated,
                prepared,
                ..
            } => {
                if batch.rows() == 0 {
                    return Ok(Vec::new());
                }
                let schema = schema.ok_or_else(|| bad("missing batch schema"))?;
                let context = EvalContext {
                    fulltext_filter: false,
                    ..context
                };
                let executor = context
                    .subqueries
                    .ok_or_else(|| Error::unsupported("subqueries are not implemented here"))?;
                if prepared.borrow().is_none() {
                    let row = (0..schema.fields.len())
                        .map(|column| batch.row(0).value(column).map(|value| value.into_cell()))
                        .collect::<Result<Row>>()?;
                    *prepared.borrow_mut() = Some(executor.prepare_batch_in_subquery(
                        subquery,
                        context,
                        Some(schema),
                        &row,
                    )?);
                }
                let plan = prepared.borrow().as_ref().unwrap().clone();
                if let Some(plan) = plan
                    && let Some(marks) = executor.probe_in_batch(
                        plan.as_ref(),
                        context,
                        Some(schema),
                        batch,
                        expr,
                        *negated,
                    )?
                {
                    return Ok(marks);
                }
                if std::env::var_os("MORS_BATCH_OPERATOR_TRACE").is_some() {
                    eprintln!("batch_mark_fallback reason=unsupported_plan");
                }
                Err(Error::resource("batch mark join requires row fallback"))
            }
            _ => (0..batch.rows())
                .map(|offset| self.eval_batch(schema, batch.row(offset), context))
                .collect(),
        }
    }

    pub(crate) fn eval_batch(
        &self,
        schema: Option<&Schema>,
        row: crate::batch::BatchRow<'_>,
        context: EvalContext<'_>,
    ) -> Result<Option<bool>> {
        match &self.kind {
            CompiledFilterKind::And(operands) | CompiledFilterKind::Or(operands) => {
                let and = matches!(&self.kind, CompiledFilterKind::And(_));
                let mut result = Some(and);
                for operand in operands {
                    let value = operand.eval_batch(schema, row, context)?;
                    result = if and {
                        if result == Some(false) || value == Some(false) {
                            Some(false)
                        } else if result.is_none() || value.is_none() {
                            None
                        } else {
                            Some(true)
                        }
                    } else if result == Some(true) || value == Some(true) {
                        Some(true)
                    } else if result.is_none() || value.is_none() {
                        None
                    } else {
                        Some(false)
                    };
                }
                Ok(result)
            }
            CompiledFilterKind::Date(date) => date.eval_batch(schema, row, context),
            CompiledFilterKind::Comparison { left, right, op } => {
                Self::batch_comparison(left, right, op, row, context)
            }
            CompiledFilterKind::Between {
                value,
                low,
                high,
                negated,
            } => {
                let value = value.eval_batch(row, context)?;
                let compare_bound = |bound: &CompiledExpr| -> Result<Option<Ordering>> {
                    let bound = bound.eval_batch(row, context)?;
                    Self::batch_ordering(&value, &bound)
                };
                let lower = compare_bound(low)?.map(|ordering| !ordering.is_lt());
                let upper = compare_bound(high)?.map(|ordering| !ordering.is_gt());
                let result = if lower == Some(false) || upper == Some(false) {
                    Some(false)
                } else if lower.is_none() || upper.is_none() {
                    None
                } else {
                    Some(true)
                };
                Ok(result.map(|result| result ^ negated))
            }
            CompiledFilterKind::InList {
                value,
                list,
                negated,
            } => {
                let value = value.eval_batch(row, context)?;
                let mut unknown = value.is_null();
                for item in list {
                    let item = item.eval_batch(row, context)?;
                    if value.is_null() || item.is_null() {
                        unknown = true;
                    } else if Self::batch_ordering(&value, &item)?.is_some_and(Ordering::is_eq) {
                        return Ok(Some(!negated));
                    }
                }
                if unknown {
                    Ok(None)
                } else {
                    Ok(Some(*negated))
                }
            }
            CompiledFilterKind::Other(expr) if Self::null_column(expr).is_some() => {
                let (name, negated) = Self::null_column(expr).unwrap();
                let index = field_index(schema.ok_or_else(|| bad("missing batch schema"))?, name)?;
                Ok(Some(row.value(index)?.is_null() != negated))
            }
            CompiledFilterKind::InSubquery { .. }
            | CompiledFilterKind::ExistsFilter { .. }
            | CompiledFilterKind::Other(_) => {
                Err(bad("non-compiled predicate cannot use a typed batch"))
            }
        }
    }

    pub(crate) fn eval_with_prefilter(
        &self,
        schema: Option<&Schema>,
        row: &[Cell],
        context: EvalContext<'_>,
    ) -> Result<Cell> {
        let CompiledFilterKind::And(operands) = &self.kind else {
            return self.eval(schema, row, context);
        };
        let Some(residual) = operands.iter().position(|operand| {
            matches!(
                operand.kind,
                CompiledFilterKind::And(_)
                    | CompiledFilterKind::Or(_)
                    | CompiledFilterKind::InSubquery { .. }
                    | CompiledFilterKind::ExistsFilter { .. }
                    | CompiledFilterKind::Other(_)
            )
        }) else {
            return self.eval(schema, row, context);
        };
        if residual == 0 {
            return self.eval(schema, row, context);
        }
        // The complete predicate still checks every candidate. A false leading
        // conjunct rejects the row regardless of the residual's NULL value.
        let mut rejected = false;
        for operand in &operands[..residual] {
            rejected |= truth(operand.eval(schema, row, context)?)? == Some(false);
        }
        if rejected {
            return Ok(Cell::Int(0));
        }
        self.eval(schema, row, context)
    }

    pub(crate) fn eval(
        &self,
        schema: Option<&Schema>,
        row: &[Cell],
        context: EvalContext<'_>,
    ) -> Result<Cell> {
        match &self.kind {
            CompiledFilterKind::And(operands) | CompiledFilterKind::Or(operands) => {
                let and = matches!(&self.kind, CompiledFilterKind::And(_));
                let mut result = Some(and);
                for operand in operands {
                    let value = truth(operand.eval(schema, row, context)?)?;
                    result = if and {
                        if result == Some(false) || value == Some(false) {
                            Some(false)
                        } else if result.is_none() || value.is_none() {
                            None
                        } else {
                            Some(true)
                        }
                    } else if result == Some(true) || value == Some(true) {
                        Some(true)
                    } else if result.is_none() || value.is_none() {
                        None
                    } else {
                        Some(false)
                    };
                }
                Ok(result
                    .map(|value| Cell::Int(i64::from(value)))
                    .unwrap_or(Cell::Null))
            }
            CompiledFilterKind::Date(date) => date.eval(schema, row, context),
            CompiledFilterKind::Comparison { left, right, op } => {
                Self::compare(left, right, op, row, context)
            }
            CompiledFilterKind::Between {
                value,
                low,
                high,
                negated,
            } => {
                let value = value.filter_value(row, context)?;
                let compare_bound = |bound: &CompiledExpr| -> Result<Option<Ordering>> {
                    let bound = bound.filter_value(row, context)?;
                    if matches!(value.as_ref(), Cell::Null) || matches!(bound.as_ref(), Cell::Null)
                    {
                        return Ok(None);
                    }
                    Ok(Some(compare(value.as_ref(), bound.as_ref())?))
                };
                let lower = compare_bound(low)?.map(|ordering| !ordering.is_lt());
                let upper = compare_bound(high)?.map(|ordering| !ordering.is_gt());
                let result = if lower == Some(false) || upper == Some(false) {
                    Some(false)
                } else if lower.is_none() || upper.is_none() {
                    None
                } else {
                    Some(true)
                };
                Ok(result
                    .map(|value| Cell::Int(i64::from(value ^ negated)))
                    .unwrap_or(Cell::Null))
            }
            CompiledFilterKind::InList {
                value,
                list,
                negated,
            } => {
                let value = value.filter_value(row, context)?;
                let mut unknown = matches!(value.as_ref(), Cell::Null);
                for item in list {
                    let item = item.filter_value(row, context)?;
                    if matches!(value.as_ref(), Cell::Null) || matches!(item.as_ref(), Cell::Null) {
                        unknown = true;
                    } else if compare(value.as_ref(), item.as_ref())?.is_eq() {
                        return Ok(Cell::Int(i64::from(!negated)));
                    }
                }
                if unknown {
                    Ok(Cell::Null)
                } else {
                    Ok(Cell::Int(i64::from(*negated)))
                }
            }
            CompiledFilterKind::InSubquery {
                expr,
                subquery,
                negated,
                prepared,
                ..
            } => {
                let context = EvalContext {
                    fulltext_filter: false,
                    ..context
                };
                let executor = context
                    .subqueries
                    .ok_or_else(|| Error::unsupported("subqueries are not implemented here"))?;
                if prepared.borrow().is_none() {
                    let plan = executor.prepare_in_subquery(subquery, context, schema, row)?;
                    *prepared.borrow_mut() = Some(plan);
                }
                let plan = prepared
                    .borrow()
                    .as_ref()
                    .expect("IN preparation state is initialized")
                    .clone();
                let values = crate::bind::row_values(expr)
                    .iter()
                    .map(|expr| eval(expr, schema, row, context))
                    .collect::<Result<Vec<_>>>()?;
                if let Some(plan) = plan {
                    executor.probe_in_subquery(
                        plan.as_ref(),
                        context,
                        schema,
                        row,
                        &values,
                        *negated,
                    )
                } else {
                    executor.in_subquery(subquery, context, schema, row, &values, *negated)
                }
            }
            CompiledFilterKind::ExistsFilter {
                subquery,
                negated,
                prepared,
            } => {
                let executor = context
                    .subqueries
                    .ok_or_else(|| Error::unsupported("subqueries are not implemented here"))?;
                if prepared.borrow().is_none() {
                    *prepared.borrow_mut() =
                        Some(executor.prepare_exists_filter(subquery, context, schema, row)?);
                }
                let plan = prepared.borrow().as_ref().unwrap().clone();
                let exists = if let Some(plan) = plan {
                    executor.probe_exists_filter(plan.as_ref(), context, schema, row)?
                } else {
                    executor.exists(subquery, context, schema, row)?
                };
                Ok(Cell::Int(i64::from(exists ^ negated)))
            }
            CompiledFilterKind::Other(expr) => eval(expr, schema, row, context),
        }
    }
}

fn eval_boolean_chain(
    expr: &Expr,
    operator: &BinaryOperator,
    schema: Option<&Schema>,
    row: &[Cell],
    context: EvalContext<'_>,
) -> Result<Cell> {
    let mut pending = vec![expr];
    let mut operands = Vec::new();
    while let Some(expr) = pending.pop() {
        let mut expr = expr;
        while let Expr::Nested(inner) = expr {
            expr = inner;
        }
        if let Expr::BinaryOp { left, op, right } = expr
            && op == operator
        {
            pending.push(right);
            pending.push(left);
        } else {
            operands.push(expr);
        }
    }
    let mut result = Some(operator == &BinaryOperator::And);
    for operand in operands {
        let value = truth(eval(operand, schema, row, context)?)?;
        result = if operator == &BinaryOperator::And {
            if result == Some(false) || value == Some(false) {
                Some(false)
            } else if result.is_none() || value.is_none() {
                None
            } else {
                Some(true)
            }
        } else if result == Some(true) || value == Some(true) {
            Some(true)
        } else if result.is_none() || value.is_none() {
            None
        } else {
            Some(false)
        };
    }
    Ok(result
        .map(|value| Cell::Int(i64::from(value)))
        .unwrap_or(Cell::Null))
}

pub(crate) enum CompiledValue {
    Cell(Cell),
    Decimal(crate::decimal::FixedDecimal),
}

impl From<Cell> for CompiledValue {
    fn from(value: Cell) -> Self {
        Self::Cell(value)
    }
}

impl CompiledValue {
    pub(crate) fn into_cell(self) -> Cell {
        match self {
            Self::Cell(value) => value,
            Self::Decimal(value) => value.into_cell(),
        }
    }

    fn fixed(&self) -> Option<crate::decimal::FixedDecimal> {
        match self {
            Self::Cell(value) => crate::decimal::FixedDecimal::from_cell(value),
            Self::Decimal(value) => Some(*value),
        }
    }

    fn batch_value(&self) -> crate::batch::BatchValue<'_> {
        match self {
            Self::Cell(value) => crate::batch::BatchValue::from_cell(value),
            Self::Decimal(value) => crate::batch::BatchValue::Decimal(*value),
        }
    }

    fn is_null(&self) -> bool {
        matches!(self, Self::Cell(Cell::Null))
    }
}

fn signed_arithmetic(op: &BinaryOperator, a: i64, b: i64) -> Result<Cell> {
    match op {
        BinaryOperator::Plus => a.checked_add(b),
        BinaryOperator::Minus => a.checked_sub(b),
        BinaryOperator::Multiply => a.checked_mul(b),
        _ => unreachable!("checked integer arithmetic"),
    }
    .map(Cell::Int)
    .ok_or_else(|| Error::new(1264, "22003", "integer overflow"))
}

/// A direct signed integer column and a bound integer literal. Only nonzero
/// remainders also enter filter plans, where evaluation can be reordered.
pub(crate) struct SignedArithmetic {
    column: usize,
    op: BinaryOperator,
    operand: i64,
}

impl SignedArithmetic {
    pub(crate) fn compile(
        expr: &Expr,
        schema: Option<&Schema>,
        context: EvalContext<'_>,
    ) -> Option<Self> {
        let Expr::BinaryOp { left, op, right } = crate::bind::unparenthesized(expr) else {
            return None;
        };
        if !matches!(
            op,
            BinaryOperator::Plus
                | BinaryOperator::Minus
                | BinaryOperator::Multiply
                | BinaryOperator::Modulo
        ) {
            return None;
        }
        let Expr::Identifier(name) = crate::bind::unparenthesized(left) else {
            return None;
        };
        let Expr::Value(Value::Number(literal, false)) = crate::bind::unparenthesized(right) else {
            return None;
        };
        let operand = literal.parse::<i64>().ok()?;
        if name.value.starts_with('@') || (*op == BinaryOperator::Modulo && operand == 0) {
            return None;
        }
        let column = field_index(schema?, &name.value).ok()?;
        if !matches!(
            schema?.fields[column].kind,
            Kind::Int | Kind::Int32 | Kind::Int24 | Kind::Int16 | Kind::Int8
        ) || crate::bind::validate_expr_in(expr, schema, context).ok()? != Kind::Int
        {
            return None;
        }
        Some(Self {
            column,
            op: op.clone(),
            operand,
        })
    }

    fn apply(&self, input: &Cell) -> Result<Cell> {
        match input {
            Cell::Null => Ok(Cell::Null),
            Cell::Int(n) if self.op == BinaryOperator::Modulo => crate::arithmetic::evaluate(
                &self.op,
                Cell::Int(*n),
                Cell::Int(self.operand),
                &Kind::Int,
                false,
            ),
            Cell::Int(n) => signed_arithmetic(&self.op, *n, self.operand),
            _ => Err(storage("non-integer value in signed column")),
        }
    }

    pub(crate) fn eval(&self, row: &[Cell]) -> Result<Cell> {
        self.apply(
            row.get(self.column)
                .ok_or_else(|| bad("invalid row for column reference"))?,
        )
    }
}

pub(crate) enum CompiledExpr {
    Remainder(SignedArithmetic),
    Column(usize),
    Constant {
        value: Cell,
        fixed: Option<crate::decimal::FixedDecimal>,
    },
    Decimal {
        left: Box<CompiledExpr>,
        right: Box<CompiledExpr>,
        op: BinaryOperator,
        left_expr: Box<Expr>,
        right_expr: Box<Expr>,
        left_kind: Kind,
        right_kind: Kind,
        plan: crate::decimal::ArithmeticPlan,
    },
}

impl CompiledExpr {
    fn storage_columns(&self, columns: &mut [bool]) -> bool {
        match self {
            Self::Remainder(plan) => {
                columns[plan.column] = true;
                true
            }
            Self::Column(index) => {
                columns[*index] = true;
                true
            }
            Self::Constant { .. } => true,
            Self::Decimal { left, right, .. } => {
                left.storage_columns(columns) && right.storage_columns(columns)
            }
        }
    }

    fn filter_value<'a>(
        &'a self,
        row: &'a [Cell],
        context: EvalContext<'_>,
    ) -> Result<std::borrow::Cow<'a, Cell>> {
        match self {
            Self::Column(index) => row
                .get(*index)
                .map(std::borrow::Cow::Borrowed)
                .ok_or_else(|| bad("invalid row for column reference")),
            Self::Constant { value, .. } => Ok(std::borrow::Cow::Borrowed(value)),
            _ => self
                .eval_value(row, context)
                .map(CompiledValue::into_cell)
                .map(std::borrow::Cow::Owned),
        }
    }

    pub(crate) fn compile(
        expr: &Expr,
        schema: Option<&Schema>,
        context: EvalContext<'_>,
    ) -> Option<Self> {
        if crate::scalar_math::constant(expr) {
            return eval(expr, schema, &[], context).ok().map(|value| {
                let fixed = crate::decimal::FixedDecimal::from_cell(&value);
                Self::Constant { value, fixed }
            });
        }
        match crate::bind::unparenthesized(expr) {
            Expr::Identifier(name) => schema
                .and_then(|schema| field_index(schema, &name.value).ok())
                .map(Self::Column),
            Expr::BinaryOp { left, op, right }
                if matches!(
                    op,
                    BinaryOperator::Plus
                        | BinaryOperator::Minus
                        | BinaryOperator::Multiply
                        | BinaryOperator::Divide
                        | BinaryOperator::MyIntegerDivide
                        | BinaryOperator::Modulo
                ) =>
            {
                if *op == BinaryOperator::Modulo
                    && let Some(plan) = SignedArithmetic::compile(expr, schema, context)
                {
                    return Some(Self::Remainder(plan));
                }
                let left_expr = left.as_ref();
                let right_expr = right.as_ref();
                let left_kind = crate::string_functions::numeric_kind(
                    left_expr,
                    &crate::bind::validate_expr_in(left_expr, schema, context).ok()?,
                )
                .ok()?;
                let right_kind = crate::string_functions::numeric_kind(
                    right_expr,
                    &crate::bind::validate_expr_in(right_expr, schema, context).ok()?,
                )
                .ok()?;
                let kind = crate::decimal::arithmetic_kind(
                    op,
                    left_expr,
                    &left_kind,
                    right_expr,
                    &right_kind,
                )
                .ok()??;
                if !matches!(kind, Kind::Decimal(..) | Kind::Int) {
                    return None;
                }
                let plan = crate::decimal::arithmetic_plan(
                    op,
                    left_expr,
                    &left_kind,
                    right_expr,
                    &right_kind,
                )
                .ok()??;
                // Match the scalar arithmetic path: direct decimal literals must
                // not be rounded through the general DOUBLE literal evaluator.
                let operand =
                    |expr: &Expr| match crate::decimal::arithmetic_literal_value(expr).ok()? {
                        Some(value) => {
                            let fixed = crate::decimal::FixedDecimal::from_cell(&value);
                            Some(Self::Constant { value, fixed })
                        }
                        None => Self::compile(expr, schema, context),
                    };
                let left = Box::new(operand(left_expr)?);
                let right = Box::new(operand(right_expr)?);
                Some(Self::Decimal {
                    left,
                    right,
                    op: op.clone(),
                    left_expr: Box::new(left_expr.clone()),
                    right_expr: Box::new(right_expr.clone()),
                    left_kind,
                    right_kind,
                    plan,
                })
            }
            _ => None,
        }
    }

    pub(crate) fn batch_support(&self) -> bool {
        match self {
            Self::Column(_) | Self::Constant { .. } | Self::Remainder(_) => true,
            Self::Decimal { left, right, .. } => left.batch_support() && right.batch_support(),
        }
    }

    pub(crate) fn eval_batch(
        &self,
        row: crate::batch::BatchRow<'_>,
        context: EvalContext<'_>,
    ) -> Result<CompiledValue> {
        match self {
            Self::Remainder(plan) => plan
                .apply(&row.value(plan.column)?.into_cell())
                .map(CompiledValue::Cell),
            Self::Column(index) => {
                let value = row.value(*index)?;
                Ok(match value {
                    crate::batch::BatchValue::Decimal(value) => CompiledValue::Decimal(value),
                    value => CompiledValue::Cell(value.into_cell()),
                })
            }
            Self::Constant { value, fixed } => {
                if matches!(value, Cell::Decimal(_)) {
                    Ok(fixed.map_or_else(
                        || CompiledValue::Cell(value.clone()),
                        CompiledValue::Decimal,
                    ))
                } else {
                    Ok(CompiledValue::Cell(value.clone()))
                }
            }
            Self::Decimal {
                left,
                right,
                op,
                left_expr,
                right_expr,
                left_kind,
                right_kind,
                plan,
            } => {
                let left_value = left.eval_batch(row, context)?;
                let right_value = right.eval_batch(row, context)?;
                if let (Some(left), Some(right)) = (left_value.fixed(), right_value.fixed())
                    && let Some(value) =
                        crate::decimal::fixed_compiled_arithmetic(op, left, right, plan)
                {
                    return Ok(CompiledValue::Decimal(value));
                }
                crate::decimal::arithmetic(
                    op,
                    crate::decimal::ArithmeticInput {
                        expr: left_expr.as_ref(),
                        kind: left_kind,
                        value: left_value.into_cell(),
                    },
                    crate::decimal::ArithmeticInput {
                        expr: right_expr.as_ref(),
                        kind: right_kind,
                        value: right_value.into_cell(),
                    },
                    plan.result(),
                    context.division_by_zero_is_error,
                    Some(plan),
                    |left, right, zero_is_error| {
                        crate::arithmetic::evaluate(
                            op,
                            crate::numeric_cast::cast(left, &Kind::Float)?,
                            crate::numeric_cast::cast(right, &Kind::Float)?,
                            &Kind::Float,
                            zero_is_error,
                        )
                    },
                )
                .map(CompiledValue::Cell)
            }
        }
    }

    pub(crate) fn eval_value(
        &self,
        row: &[Cell],
        context: EvalContext<'_>,
    ) -> Result<CompiledValue> {
        match self {
            Self::Remainder(plan) => plan.eval(row).map(CompiledValue::Cell),
            Self::Column(index) => row
                .get(*index)
                .cloned()
                .map(CompiledValue::Cell)
                .ok_or_else(|| bad("invalid row for column reference")),
            Self::Constant { value, .. } => Ok(CompiledValue::Cell(value.clone())),
            Self::Decimal {
                left,
                right,
                op,
                left_expr,
                right_expr,
                left_kind,
                right_kind,
                plan,
            } => {
                let left_value = left.eval_value(row, context)?;
                let right_value = right.eval_value(row, context)?;
                if let (Some(left), Some(right)) = (left_value.fixed(), right_value.fixed())
                    && let Some(value) =
                        crate::decimal::fixed_compiled_arithmetic(op, left, right, plan)
                {
                    return Ok(CompiledValue::Decimal(value));
                }
                crate::decimal::arithmetic(
                    op,
                    crate::decimal::ArithmeticInput {
                        expr: left_expr.as_ref(),
                        kind: left_kind,
                        value: left_value.into_cell(),
                    },
                    crate::decimal::ArithmeticInput {
                        expr: right_expr.as_ref(),
                        kind: right_kind,
                        value: right_value.into_cell(),
                    },
                    plan.result(),
                    context.division_by_zero_is_error,
                    Some(plan),
                    |left, right, zero_is_error| {
                        crate::arithmetic::evaluate(
                            op,
                            crate::numeric_cast::cast(left, &Kind::Float)?,
                            crate::numeric_cast::cast(right, &Kind::Float)?,
                            &Kind::Float,
                            zero_is_error,
                        )
                    },
                )
                .map(CompiledValue::Cell)
            }
        }
    }
}

pub(crate) fn eval(
    expr: &Expr,
    schema: Option<&Schema>,
    row: &[Cell],
    context: EvalContext<'_>,
) -> Result<Cell> {
    // Parentheses preserve the evaluation context and need no evaluator frame.
    let expr = crate::bind::unparenthesized(expr);
    let cache = context
        .evaluation_cache
        .filter(|_| !matches!(expr, Expr::Value(_)) && crate::scalar_math::constant(expr));
    if let Some(cache) = cache
        && let Some(value) = cache.constant(expr)
    {
        return Ok(value);
    }
    // String functions recurse through their arguments. Dispatch before the
    // large general evaluator so its frame does not remain live at every level.
    let result = if let Expr::Function(function) = expr
        && crate::string_functions::is_string_function(&function.name.to_string())
    {
        let context = EvalContext {
            fulltext_filter: false,
            ..context
        };
        eval_string_function(expr, function, schema, row, context)
    } else {
        eval_uncached(expr, schema, row, context)
    };
    if let (Some(cache), Ok(value)) = (cache, &result) {
        cache.insert_constant(expr, value.clone());
    }
    result
}

fn eval_string_function(
    expr: &Expr,
    function: &Function,
    schema: Option<&Schema>,
    row: &[Cell],
    context: EvalContext<'_>,
) -> Result<Cell> {
    let values = args(function)?;
    let function_name = function.name.to_string().to_ascii_lowercase();
    let name = function_name.as_str();
    let recurse = |e: &Expr| eval(e, schema, row, context);
    if crate::string_codecs::supports(name) {
        crate::bind::validate_expr_in(expr, schema, context)?;
        let kinds = values
            .iter()
            .map(|value| crate::bind::validate_expr_in(value, schema, context))
            .collect::<Result<Vec<_>>>()?;
        return crate::string_codecs::evaluate(name, &values, &kinds, context, recurse);
    }
    if name == "crc32" {
        crate::bind::validate_expr_in(expr, schema, context)?;
        return crate::string_functions::crc32(recurse(values[0])?, context.cancel);
    }
    if name == "binary" {
        crate::bind::validate_expr_in(expr, schema, context)?;
        let kind = crate::bind::validate_string_conversion(values[0], schema, context)?;
        let value = crate::string_functions::expansion_value(values[0], &recurse)?;
        return crate::string_functions::evaluate_binary(value, &kind, context.time_zone);
    }
    if crate::string_functions::is_expansion(name) {
        // User-variable assignments and LIMIT can bypass the normal binder.
        crate::bind::validate_expr_in(expr, schema, context)?;
        let kinds = values
            .iter()
            .map(|value| crate::bind::validate_expr_in(value, schema, context))
            .collect::<Result<Vec<_>>>()?;
        return crate::string_functions::evaluate_expansion(
            name,
            &values,
            &kinds,
            context.time_zone,
            recurse,
        );
    }
    crate::bind::validate_expr_in(expr, schema, context)?;
    let kinds = values
        .iter()
        .map(|value| crate::bind::validate_string_conversion(value, schema, context))
        .collect::<Result<Vec<_>>>()?;
    if matches!(
        name,
        "reg_match"
            | "not_reg_match"
            | "regexp_like"
            | "regexp_substr"
            | "regexp_instr"
            | "regexp_replace"
    ) {
        return crate::regexp::evaluate(name, &values, &kinds, context, recurse);
    }
    if matches!(name, "aes_encrypt" | "aes_decrypt") {
        return crate::aes_functions::evaluate(name, &values, &kinds, context, recurse);
    }
    crate::string_functions::evaluate(name, &values, &kinds, context.time_zone, recurse)
}

fn eval_uncached(
    expr: &Expr,
    schema: Option<&Schema>,
    row: &[Cell],
    context: EvalContext<'_>,
) -> Result<Cell> {
    // MATCH in a boolean filter denotes membership, including zero scores.
    // Scalar operators must instead evaluate their operands as scores.
    let boolean_position = matches!(expr, Expr::MatchAgainst { .. })
        || matches!(
            expr,
            Expr::UnaryOp {
                op: UnaryOperator::Not,
                ..
            }
        )
        || matches!(
            expr,
            Expr::BinaryOp {
                op: BinaryOperator::And | BinaryOperator::Or,
                ..
            }
        );
    let context = EvalContext {
        fulltext_filter: context.fulltext_filter && boolean_position,
        ..context
    };
    if let Some(value) = crate::variables::user_read(expr, context.user_variables) {
        return value;
    }
    if let Some(value) = crate::variables::block_encryption_mode(expr) {
        value?;
        return Ok(Cell::Text(context.block_encryption_mode.into()));
    }
    if let Some(value) = crate::variables::read(expr, Some(context)) {
        return value;
    }
    let recurse = |e: &Expr| eval(e, schema, row, context);
    match expr {
        Expr::Identifier(name) => {
            if let Some(index) = schema.and_then(|schema| field_index(schema, &name.value).ok()) {
                return row
                    .get(index)
                    .cloned()
                    .ok_or_else(|| bad("invalid row for column reference"));
            }
            if let Some(resolved) = crate::bind::outer_reference(expr, context.outer)? {
                return resolved.value();
            }
            let schema = schema.ok_or_else(|| bad("missing table"))?;
            Err(field_index(schema, &name.value).unwrap_err())
        }
        Expr::CompoundIdentifier(parts) => {
            if !(2..=3).contains(&parts.len()) {
                return Err(Error::unsupported("qualified column is not implemented"));
            }
            let table = &parts[parts.len() - 2].value;
            let column = &parts[parts.len() - 1].value;
            if let Some(resolved) = resolve_scope(schema, context.scope_columns, table, column)? {
                return resolved.value(row);
            }
            if let Some(resolved) = crate::bind::outer_reference(expr, context.outer)? {
                return resolved.value();
            }
            Err(Error::new(
                20301,
                "HY000",
                format!("invalid input: missing FROM-clause entry for table '{table}'"),
            ))
        }
        Expr::Value(Value::Null) => Ok(Cell::Null),
        Expr::Value(Value::Boolean(v)) => Ok(Cell::Int(i64::from(*v))),
        Expr::Value(Value::HexStringLiteral(value)) => {
            crate::string_functions::binary_literal(value).map(Cell::Binary)
        }
        Expr::Value(Value::SingleQuotedByteStringLiteral(value)) => {
            crate::string_functions::bit_literal(value).map(Cell::Binary)
        }
        Expr::IntroducedString { introducer, value } => {
            crate::string_functions::introduced_binary(introducer, value).map(Cell::Binary)
        }
        Expr::TypedString { data_type, value } => {
            if *data_type == sqlparser::ast::DataType::Binary(None) {
                return crate::string_functions::evaluate_binary(
                    Cell::Text(value.clone()),
                    &Kind::Text,
                    context.time_zone,
                );
            }
            let name = crate::temporal_conversion::typed_name(data_type).ok_or_else(|| {
                Error::unsupported("typed literal is not implemented for this type")
            })?;
            crate::temporal_conversion::unary(
                name,
                Cell::Text(value.clone()),
                &Kind::Text,
                context.time_zone,
            )
        }
        Expr::Value(Value::SingleQuotedString(v) | Value::DoubleQuotedString(v)) => {
            Ok(Cell::Text(v.clone()))
        }
        Expr::Value(Value::Number(v, _)) => {
            if v.contains(['.', 'e', 'E']) {
                let n: f64 = v.parse().map_err(|_| bad("invalid float"))?;
                if !n.is_finite() {
                    return Err(bad("non-finite float"));
                }
                Ok(Cell::Float(n))
            } else {
                if let Ok(value) = v.parse::<i64>() {
                    Ok(Cell::Int(value))
                } else {
                    v.parse::<u64>()
                        .map(Cell::UInt)
                        .map_err(|_| Error::new(1264, "22003", "integer out of range"))
                }
            }
        }
        Expr::Collate { expr, collation } => {
            crate::schema::validate_collation(collation)?;
            if !crate::bind::validate_expr_in(expr, schema, context)?.is_text() {
                return Err(Error::unsupported("COLLATE requires a text expression"));
            }
            recurse(expr)
        }
        Expr::Case {
            operand,
            conditions,
            results,
            else_result,
        } => {
            let kind = crate::bind::validate_expr_in(expr, schema, context)?;
            let mut cached = None;
            for (condition, result) in conditions.iter().zip(results) {
                let matches = if let Some(operand) = operand {
                    let left = comparison_value_cached(
                        operand,
                        condition,
                        schema,
                        row,
                        context,
                        &mut cached,
                    )?;
                    let right = comparison_value(condition, operand, schema, row, context)?;
                    let operand_bound = crate::bind::validate_expr_in(operand, schema, context)?;
                    let condition_bound =
                        crate::bind::validate_expr_in(condition, schema, context)?;
                    let operand_kind = crate::conditional::value_kind(operand, &operand_bound)?;
                    let condition_kind =
                        crate::conditional::value_kind(condition, &condition_bound)?;
                    let left = crate::conditional::comparison_value(
                        operand,
                        &operand_kind,
                        &condition_kind,
                        left,
                    )?;
                    let right = crate::conditional::comparison_value(
                        condition,
                        &condition_kind,
                        &operand_kind,
                        right,
                    )?;
                    left != Cell::Null
                        && right != Cell::Null
                        && compare_expr(operand, condition, left, right, schema, context)?.is_eq()
                } else {
                    truth(recurse(condition)?)? == Some(true)
                };
                if matches {
                    let bound = crate::bind::validate_expr_in(result, schema, context)?;
                    let input = crate::conditional::value_kind(result, &bound)?;
                    return crate::conditional::coerce(
                        result,
                        recurse(result)?,
                        &input,
                        &kind,
                        context.time_zone,
                        crate::string_cast::convert,
                    );
                }
            }
            let input = else_result
                .as_deref()
                .map(|result| {
                    let bound = crate::bind::validate_expr_in(result, schema, context)?;
                    crate::conditional::value_kind(result, &bound)
                })
                .transpose()?
                .unwrap_or(Kind::Text);
            let result = else_result
                .as_deref()
                .map(recurse)
                .transpose()?
                .unwrap_or(Cell::Null);
            crate::conditional::coerce(
                else_result.as_deref().unwrap_or(expr),
                result,
                &input,
                &kind,
                context.time_zone,
                crate::string_cast::convert,
            )
        }
        Expr::Cast {
            kind: CastKind::Cast,
            expr,
            data_type,
            format: None,
        } => {
            if let Some(target) = crate::string_cast::target(data_type, true)? {
                // SET/other scalar entry points can evaluate without an earlier
                // binder pass; apply the same argument and decimal checks here.
                let input = crate::bind::validate_string_conversion(expr, schema, context)?;
                crate::string_cast::validate(&input, target.clone())?;
                crate::string_cast::convert(
                    crate::string_functions::expansion_value(expr, &recurse)?,
                    &input,
                    &target,
                    context.time_zone,
                    true,
                )
            } else if let Some(target) = crate::decimal::target(data_type)? {
                let input = crate::bind::validate_string_conversion(expr, schema, context)?;
                let literal = crate::decimal::literal(expr).filter(|s| !s.contains(['e', 'E']));
                crate::decimal::validate_cast(&input, literal.is_some(), target.clone())?;
                let value = match literal {
                    Some(value) => Cell::Decimal(value),
                    None => recurse(expr)?,
                };
                crate::decimal::cast(value, &target)
            } else if let Some(target) = crate::numeric_cast::target(data_type) {
                if let Some(value) = crate::string_functions::binary_number(expr) {
                    return crate::numeric_cast::cast(value?, &target);
                }
                crate::numeric_cast::cast(recurse(expr)?, &target)
            } else if *data_type == DataType::Date {
                crate::date::cast(recurse(expr)?)
            } else if matches!(data_type, DataType::Bool | DataType::Boolean) {
                crate::boolean::comparison(recurse(expr)?)
            } else if let DataType::Timestamp(scale, TimezoneInfo::None) = data_type {
                crate::timestamp::cast(
                    recurse(expr)?,
                    crate::datetime::precision(*scale)?,
                    context.time_zone,
                )
            } else if let DataType::Datetime(scale) = data_type {
                let scale = crate::datetime::precision(*scale)?;
                match recurse(expr)? {
                    Cell::Timestamp(value) => crate::datetime::cast(
                        Cell::Text(crate::timestamp::display(&value, context.time_zone)?),
                        scale,
                    ),
                    value => crate::datetime::cast(value, scale),
                }
            } else if let DataType::Time(scale, TimezoneInfo::None) = data_type {
                let value = match crate::decimal::literal(expr) {
                    Some(literal) => Cell::Decimal(literal),
                    None => recurse(expr)?,
                };
                crate::time::cast(value, crate::time::precision(*scale)?)
            } else {
                let target = vector_kind(data_type)?;
                let value = recurse(expr)?;
                if let Cell::Binary(bytes) = &value
                    && let Expr::Identifier(_) | Expr::CompoundIdentifier(_) =
                        crate::bind::unparenthesized(expr)
                    && crate::bind::validate_expr_in(expr, schema, context)? == Kind::Blob
                {
                    return crate::vector::from_blob(bytes, &target);
                }
                crate::vector::cast(value, &target)
            }
        }
        Expr::IsNull(e) | Expr::IsUnknown(e) => Ok(Cell::Int(i64::from(recurse(e)? == Cell::Null))),
        Expr::IsTrue(e) | Expr::IsFalse(e) | Expr::IsNotTrue(e) | Expr::IsNotFalse(e) => {
            let value = crate::boolean::comparison(recurse(e)?)?;
            let negated = matches!(expr, Expr::IsNotTrue(_) | Expr::IsNotFalse(_));
            let require = matches!(expr, Expr::IsTrue(_) | Expr::IsNotFalse(_));
            Ok(Cell::Int(i64::from(if value == Cell::Null {
                negated
            } else {
                (value == Cell::Int(1)) == require
            })))
        }
        Expr::IsNotNull(e) | Expr::IsNotUnknown(e) => {
            Ok(Cell::Int(i64::from(recurse(e)? != Cell::Null)))
        }
        Expr::RLike {
            expr: value,
            pattern,
            negated,
            ..
        } => {
            let values = [value.as_ref(), pattern.as_ref()];
            let kinds = [
                crate::bind::validate_string_conversion(value, schema, context)?,
                crate::bind::validate_string_conversion(pattern, schema, context)?,
            ];
            let name = if *negated {
                "not_reg_match"
            } else {
                "reg_match"
            };
            crate::string_functions::validate(name, &values, &kinds)?;
            crate::regexp::evaluate(name, &values, &kinds, context, recurse)
        }
        Expr::Like {
            expr: value_expr,
            pattern,
            negated,
            escape_char,
            ..
        }
        | Expr::ILike {
            expr: value_expr,
            pattern,
            negated,
            escape_char,
            ..
        } => match (
            crate::string_functions::expansion_value(value_expr, &recurse)?,
            crate::string_functions::expansion_value(pattern, &recurse)?,
        ) {
            (Cell::Null, _) | (_, Cell::Null) => Ok(Cell::Null),
            (value, pattern_value) => Ok(Cell::Int(i64::from(
                crate::like::matches(
                    &crate::like::operand(
                        value,
                        &crate::bind::validate_expr_in(value_expr, schema, context)?,
                        context.time_zone,
                    )?,
                    &crate::like::operand(
                        pattern_value,
                        &crate::bind::validate_expr_in(pattern, schema, context)?,
                        context.time_zone,
                    )?,
                    crate::like::escape(escape_char.as_deref())?,
                    matches!(expr, Expr::ILike { .. }),
                    context.cancel,
                    context.like_patterns,
                )? ^ negated,
            ))),
        },
        Expr::Between {
            expr,
            low,
            high,
            negated,
        } => {
            let mut cached = None;
            let mut compare_bound = |bound: &Expr| -> Result<Option<Ordering>> {
                let value =
                    comparison_value_cached(expr, bound, schema, row, context, &mut cached)?;
                let bound_value = comparison_value(bound, expr, schema, row, context)?;
                if value == Cell::Null || bound_value == Cell::Null {
                    Ok(None)
                } else {
                    compare_expr(expr, bound, value, bound_value, schema, context).map(Some)
                }
            };
            let lower = compare_bound(low)?.map(|order| !order.is_lt());
            let upper = compare_bound(high)?.map(|order| !order.is_gt());
            let result = if lower == Some(false) || upper == Some(false) {
                Some(false)
            } else if lower.is_none() || upper.is_none() {
                None
            } else {
                Some(true)
            };
            Ok(result
                .map(|value| Cell::Int(i64::from(value ^ negated)))
                .unwrap_or(Cell::Null))
        }
        Expr::Subquery(query) => {
            let executor = context
                .subqueries
                .ok_or_else(|| Error::unsupported("subqueries are not implemented here"))?;
            let rows = executor.rows(query, context, schema, row)?;
            match rows.as_slice() {
                [] => Ok(Cell::Null),
                [row] if row.len() == 1 => Ok(row[0].clone()),
                [..] if rows.iter().any(|row| row.len() != 1) => Err(Error::new(
                    1241,
                    "21000",
                    "Operand should contain 1 column(s)",
                )),
                _ => Err(Error::new(
                    20101,
                    "HY000",
                    "internal error: scalar subquery returns more than 1 row",
                )),
            }
        }
        Expr::Exists { subquery, negated } => {
            let executor = context
                .subqueries
                .ok_or_else(|| Error::unsupported("subqueries are not implemented here"))?;
            Ok(Cell::Int(i64::from(
                executor.exists(subquery, context, schema, row)? ^ negated,
            )))
        }
        Expr::AnyOp {
            left,
            compare_op,
            right,
            ..
        } => {
            let Expr::Subquery(query) = crate::bind::unparenthesized(right) else {
                return Err(Error::unsupported("ANY requires a subquery"));
            };
            let executor = context
                .subqueries
                .ok_or_else(|| Error::unsupported("subqueries are not implemented here"))?;
            let value = recurse(left)?;
            executor.any_subquery(query, context, schema, row, &value, compare_op)
        }
        Expr::InSubquery {
            expr,
            subquery,
            negated,
        } => {
            let executor = context
                .subqueries
                .ok_or_else(|| Error::unsupported("subqueries are not implemented here"))?;
            let values = crate::bind::row_values(expr)
                .iter()
                .map(recurse)
                .collect::<Result<Vec<_>>>()?;
            executor.in_subquery(subquery, context, schema, row, &values, *negated)
        }
        Expr::InList {
            expr,
            list,
            negated,
        } => {
            let left = crate::bind::row_values(expr);
            let mut unknown = false;
            for item in list {
                let right = crate::bind::row_values(item);
                if left.len() != right.len() {
                    return Err(bad("IN row values have different lengths"));
                }
                let mut row_unknown = false;
                let mut equal = true;
                for (left, right) in left.iter().zip(right) {
                    let value = comparison_value(left, right, schema, row, context)?;
                    let other = comparison_value(right, left, schema, row, context)?;
                    if value == Cell::Null || other == Cell::Null {
                        row_unknown = true;
                    } else if !compare_expr(left, right, value, other, schema, context)?.is_eq() {
                        equal = false;
                    }
                }
                if equal && !row_unknown {
                    return Ok(Cell::Int(i64::from(!negated)));
                }
                unknown |= equal && row_unknown;
            }
            if unknown {
                Ok(Cell::Null)
            } else {
                Ok(Cell::Int(i64::from(*negated)))
            }
        }
        Expr::UnaryOp {
            op: UnaryOperator::Minus,
            expr: e,
        } => {
            if let Expr::Value(Value::Number(v, _)) = e.as_ref()
                && !v.contains(['.', 'e', 'E'])
            {
                return Ok(Cell::Int(
                    format!("-{v}")
                        .parse()
                        .map_err(|_| Error::new(1264, "22003", "integer out of range"))?,
                ));
            }
            let value = crate::string_functions::binary_number(e).unwrap_or_else(|| recurse(e))?;
            let value = match value {
                Cell::Text(_) => crate::numeric_cast::cast(value, &Kind::Int)?,
                other => other,
            };
            match value {
                Cell::Null => Ok(Cell::Null),
                Cell::Int(v) => v
                    .checked_neg()
                    .map(Cell::Int)
                    .ok_or_else(|| bad("integer overflow")),
                Cell::Float(v) => Ok(Cell::Float(-v)),
                Cell::Decimal(v) => {
                    let value = if let Some(positive) = v.strip_prefix('-') {
                        positive.to_string()
                    } else if v.bytes().all(|b| b == b'0' || b == b'.') {
                        v
                    } else {
                        format!("-{v}")
                    };
                    Ok(Cell::Decimal(value))
                }
                _ => Err(bad("invalid negation")),
            }
        }
        Expr::UnaryOp {
            op: UnaryOperator::Plus,
            expr: e,
        } => crate::string_functions::binary_number(e).unwrap_or_else(|| recurse(e)),
        Expr::UnaryOp {
            op: UnaryOperator::Not,
            expr: e,
        } => Ok(truth(recurse(e)?)?
            .map(|v| Cell::Int(i64::from(!v)))
            .unwrap_or(Cell::Null)),
        Expr::BinaryOp { left, op, right } => {
            if crate::temporal_interval::validate_interval_binary(left, op, right, |value| {
                crate::bind::validate_expr_in(value, schema, context)
            })?
            .is_some()
            {
                return crate::temporal_interval::evaluate_interval_binary(
                    left,
                    op,
                    right,
                    context,
                    recurse,
                    |value| crate::bind::validate_expr_in(value, schema, context),
                );
            }
            if matches!(op, BinaryOperator::And | BinaryOperator::Or) {
                return eval_boolean_chain(expr, op, schema, row, context);
            }
            if *op == BinaryOperator::Minus {
                let left_kind = crate::bind::validate_expr_in(left, schema, context)?;
                let right_kind = crate::bind::validate_expr_in(right, schema, context)?;
                if crate::temporal_interval::temporal_subtraction(&left_kind, &right_kind) {
                    return crate::temporal_interval::subtract_temporal(
                        recurse(left)?,
                        recurse(right)?,
                        &left_kind,
                        context.time_zone,
                    );
                }
            }
            if matches!(op, BinaryOperator::Arrow | BinaryOperator::LongArrow) {
                return crate::json::extract(
                    recurse(left)?,
                    recurse(right)?,
                    *op == BinaryOperator::LongArrow,
                );
            }
            if matches!(
                op,
                BinaryOperator::BitwiseAnd | BinaryOperator::BitwiseOr | BinaryOperator::BitwiseXor
            ) {
                let kind = crate::bind::validate_expr_in(expr, schema, context)?;
                if kind.is_binary() {
                    return crate::arithmetic::binary_bitwise(recurse(left)?, recurse(right)?, op);
                }
                let cast = |expr| -> Result<Cell> {
                    if let Some(number) = crate::string_functions::binary_number(expr) {
                        return crate::numeric_cast::cast(number?, &Kind::Int);
                    }
                    match crate::string_functions::expansion_value(expr, &recurse)? {
                        Cell::Decimal(value) => crate::decimal::integer(&value, false),
                        value => crate::numeric_cast::cast(value, &Kind::Int),
                    }
                };
                let a = cast(left)?;
                let b = cast(right)?;
                return Ok(match (a, b) {
                    (Cell::Int(a), Cell::Int(b)) => Cell::Int(match op {
                        BinaryOperator::BitwiseAnd => a & b,
                        BinaryOperator::BitwiseOr => a | b,
                        BinaryOperator::BitwiseXor => a ^ b,
                        _ => unreachable!(),
                    }),
                    _ => Cell::Null,
                });
            }
            let comparison = matches!(
                op,
                BinaryOperator::Eq
                    | BinaryOperator::NotEq
                    | BinaryOperator::Gt
                    | BinaryOperator::Lt
                    | BinaryOperator::GtEq
                    | BinaryOperator::LtEq
            );
            let arithmetic = matches!(
                op,
                BinaryOperator::Plus
                    | BinaryOperator::Minus
                    | BinaryOperator::Multiply
                    | BinaryOperator::Divide
                    | BinaryOperator::MyIntegerDivide
                    | BinaryOperator::Modulo
            );
            let result_kind = if arithmetic {
                Some(crate::bind::validate_expr_in(expr, schema, context)?)
            } else {
                None
            };
            let decimal_kind = if arithmetic && !result_kind.as_ref().is_some_and(Kind::is_text) {
                let l = crate::bind::validate_expr_in(left, schema, context)?;
                let r = crate::bind::validate_expr_in(right, schema, context)?;
                let l = crate::string_functions::numeric_kind(left, &l)?;
                let r = crate::string_functions::numeric_kind(right, &r)?;
                crate::decimal::arithmetic_kind(op, left, &l, right, &r)?
            } else {
                None
            };
            let operand = |value| {
                if decimal_kind.is_some() {
                    return crate::string_functions::numeric_value(value, &recurse);
                }
                if arithmetic && !result_kind.as_ref().is_some_and(Kind::is_text) {
                    crate::string_functions::binary_number(value).unwrap_or_else(|| recurse(value))
                } else {
                    recurse(value)
                }
            };
            let a = if comparison {
                comparison_value(left, right, schema, row, context)?
            } else {
                operand(left)?
            };
            let b = if comparison {
                comparison_value(right, left, schema, row, context)?
            } else {
                operand(right)?
            };

            if result_kind == Some(Kind::Uint64) {
                return crate::arithmetic::uint64_arithmetic(
                    op,
                    a,
                    b,
                    context.division_by_zero_is_error,
                );
            }
            let (a, b) = if decimal_kind
                .as_ref()
                .is_some_and(|kind| matches!(kind, Kind::Float | Kind::Float32))
            {
                (
                    crate::numeric_cast::cast(a, &Kind::Float)?,
                    crate::numeric_cast::cast(b, &Kind::Float)?,
                )
            } else {
                (a, b)
            };
            if let Some(kind) = &decimal_kind
                && !matches!(kind, Kind::Float | Kind::Float32)
            {
                return crate::decimal::arithmetic(
                    op,
                    crate::decimal::ArithmeticInput {
                        expr: left,
                        kind: &crate::string_functions::numeric_kind(
                            left,
                            &crate::bind::validate_expr_in(left, schema, context)?,
                        )?,
                        value: a,
                    },
                    crate::decimal::ArithmeticInput {
                        expr: right,
                        kind: &crate::string_functions::numeric_kind(
                            right,
                            &crate::bind::validate_expr_in(right, schema, context)?,
                        )?,
                        value: b,
                    },
                    kind,
                    context.division_by_zero_is_error,
                    None,
                    |left, right, zero_is_error| {
                        crate::arithmetic::evaluate(
                            op,
                            crate::numeric_cast::cast(left, &Kind::Float)?,
                            crate::numeric_cast::cast(right, &Kind::Float)?,
                            &Kind::Float,
                            zero_is_error,
                        )
                    },
                );
            }
            if matches!(
                op,
                BinaryOperator::Plus
                    | BinaryOperator::Minus
                    | BinaryOperator::Multiply
                    | BinaryOperator::Modulo
            ) && result_kind == Some(Kind::Decimal(38, 0))
            {
                return crate::arithmetic::decimal_integer_arithmetic(
                    op,
                    a,
                    b,
                    context.division_by_zero_is_error,
                );
            }
            if a == Cell::Null || b == Cell::Null {
                return Ok(Cell::Null);
            }
            if matches!(
                op,
                BinaryOperator::Plus
                    | BinaryOperator::Minus
                    | BinaryOperator::Multiply
                    | BinaryOperator::Divide
            ) {
                if matches!(&a, Cell::Vector(_) | Cell::Vector64(_))
                    || matches!(&b, Cell::Vector(_) | Cell::Vector64(_))
                {
                    return crate::vector_ops::arithmetic(a, b, op);
                }
                if *op == BinaryOperator::Divide {
                    return crate::arithmetic::evaluate(
                        op,
                        a,
                        b,
                        result_kind.as_ref().unwrap(),
                        context.division_by_zero_is_error,
                    );
                }
                let single_precision = matches!((&a, &b), (Cell::Float(_), Cell::Float(_)))
                    && schema.is_some()
                    && crate::bind::validate_expr_in(left, schema, context)? == Kind::Float32
                    && crate::bind::validate_expr_in(right, schema, context)? == Kind::Float32;
                let number = |v: f64| {
                    let v = if single_precision {
                        f64::from(v as f32)
                    } else {
                        v
                    };
                    if v.is_finite() {
                        Ok(Cell::Float(v))
                    } else {
                        Err(bad("float overflow"))
                    }
                };
                if result_kind == Some(Kind::Float)
                    && (matches!(a, Cell::Text(_)) || matches!(b, Cell::Text(_)))
                {
                    let (Cell::Float(a), Cell::Float(b)) = (
                        crate::numeric_cast::cast(a, &Kind::Float)?,
                        crate::numeric_cast::cast(b, &Kind::Float)?,
                    ) else {
                        unreachable!()
                    };
                    return number(match op {
                        BinaryOperator::Plus => a + b,
                        BinaryOperator::Minus => a - b,
                        _ => a * b,
                    });
                }
                return match (a, b) {
                    (
                        a @ (Cell::Text(_) | Cell::Binary(_)),
                        b @ (Cell::Text(_) | Cell::Binary(_)),
                    ) if *op == BinaryOperator::Plus
                        && result_kind.as_ref().is_some_and(Kind::is_text) =>
                    {
                        let mut a = crate::string_functions::expansion_bytes(
                            a,
                            &Kind::Text,
                            context.time_zone,
                        )?
                        .unwrap();
                        let b = crate::string_functions::expansion_bytes(
                            b,
                            &Kind::Text,
                            context.time_zone,
                        )?
                        .unwrap();
                        crate::string_functions::append_bytes(&mut a, &b)?;
                        Ok(crate::string_functions::byte_cell(a))
                    }
                    (Cell::Int(a), Cell::Int(b)) => signed_arithmetic(op, a, b),
                    (Cell::Float(a), Cell::Float(b)) => {
                        let v = match op {
                            BinaryOperator::Plus => a + b,
                            BinaryOperator::Minus => a - b,
                            _ => a * b,
                        };
                        number(v)
                    }
                    (Cell::Float(a), Cell::Int(b)) if b.unsigned_abs() <= (1 << 53) => {
                        let b = b as f64;
                        number(match op {
                            BinaryOperator::Plus => a + b,
                            BinaryOperator::Minus => a - b,
                            _ => a * b,
                        })
                    }
                    (Cell::Int(a), Cell::Float(b)) if a.unsigned_abs() <= (1 << 53) => {
                        let a = a as f64;
                        number(match op {
                            BinaryOperator::Plus => a + b,
                            BinaryOperator::Minus => a - b,
                            _ => a * b,
                        })
                    }
                    _ => Err(Error::unsupported(
                        "mixed-type arithmetic is not implemented",
                    )),
                };
            }
            if matches!(op, BinaryOperator::MyIntegerDivide | BinaryOperator::Modulo) {
                // DIV returns INT64, but two FLOAT operands still divide at
                // their original precision before truncating the quotient.
                let calculation_kind = if *op == BinaryOperator::MyIntegerDivide
                    && crate::bind::validate_expr_in(left, schema, context)? == Kind::Float32
                    && crate::bind::validate_expr_in(right, schema, context)? == Kind::Float32
                {
                    Kind::Float32
                } else {
                    result_kind.unwrap()
                };
                return crate::arithmetic::evaluate(
                    op,
                    a,
                    b,
                    &calculation_kind,
                    context.division_by_zero_is_error,
                );
            }
            let cmp = compare_expr(left, right, a, b, schema, context)?;
            Ok(Cell::Int(i64::from(match op {
                BinaryOperator::Eq => cmp.is_eq(),
                BinaryOperator::NotEq => !cmp.is_eq(),
                BinaryOperator::Lt => cmp.is_lt(),
                BinaryOperator::LtEq => !cmp.is_gt(),
                BinaryOperator::Gt => cmp.is_gt(),
                BinaryOperator::GtEq => !cmp.is_lt(),
                _ => return Err(Error::unsupported("operator is not implemented")),
            })))
        }
        round @ (Expr::Ceil { expr: value, field } | Expr::Floor { expr: value, field }) => {
            crate::scalar_math::rounding_ast(field)?;
            let kind = crate::bind::validate_expr_in(round, schema, context)?;
            crate::scalar_math::evaluate_scaled(
                if matches!(round, Expr::Ceil { .. }) {
                    "ceil"
                } else {
                    "floor"
                },
                vec![crate::string_functions::numeric_value(value, &recurse)?],
                None,
                &kind,
            )
        }
        Expr::Extract { field, expr, .. } => {
            let kind = crate::bind::validate_expr_in(expr, schema, context)?;
            crate::temporal_extract::evaluate(field, recurse(expr)?, &kind, context.time_zone)
        }
        Expr::Trim {
            expr,
            trim_where,
            trim_what,
            trim_characters,
        } => {
            let values = crate::string_functions::trim_args(
                expr,
                trim_what.as_deref(),
                trim_characters.as_deref(),
            )?;
            let kinds = values
                .iter()
                .map(|value| crate::bind::validate_string_conversion(value, schema, context))
                .collect::<Result<Vec<_>>>()?;
            crate::string_functions::validate("trim", &values, &kinds)?;
            crate::string_functions::trim(&values, *trim_where, &kinds, context.time_zone, recurse)
        }
        Expr::Substring {
            expr,
            substring_from,
            substring_for,
            ..
        } => {
            let values = crate::string_functions::substring_args(
                expr,
                substring_from.as_deref(),
                substring_for.as_deref(),
            )?;
            let kinds = values
                .iter()
                .map(|value| crate::bind::validate_string_conversion(value, schema, context))
                .collect::<Result<Vec<_>>>()?;
            crate::string_functions::validate("substring", &values, &kinds)?;
            crate::string_functions::evaluate(
                "substring",
                &values,
                &kinds,
                context.time_zone,
                recurse,
            )
        }
        Expr::MatchAgainst {
            columns,
            match_value,
            opt_search_modifier,
        } => context
            .fulltext
            .ok_or_else(crate::fulltext::missing_index)?
            .eval(columns, match_value, opt_search_modifier, row, context),
        Expr::Function(f) => {
            let values = args(f)?;
            let function_name = f.name.to_string().to_ascii_lowercase();
            if crate::temporal_interval::supports(&function_name) {
                crate::bind::validate_expr_in(expr, schema, context)?;
                return crate::temporal_interval::evaluate_function(
                    &function_name,
                    &values,
                    context,
                    recurse,
                    |value| crate::bind::validate_expr_in(value, schema, context),
                );
            }
            match function_name.as_str() {
                "sleep" => {
                    crate::bind::validate_expr_in(expr, schema, context)?;
                    sleep(recurse(values[0])?, context)
                }
                "in_range" if values.len() == 4 => {
                    crate::bind::validate_expr_in(expr, schema, context)?;
                    let constants = if let Some(prepared) = context
                        .evaluation_cache
                        .and_then(|cache| cache.in_range(expr, schema, context))
                    {
                        prepared
                    } else {
                        let kinds = values
                            .iter()
                            .map(|value| crate::bind::validate_expr_in(value, schema, context))
                            .collect::<Result<Vec<_>>>()?;
                        let target = crate::bind::in_range_target(&values, &kinds)?;
                        in_range_constants(&values, &target, schema, context)?
                    };
                    if constants.empty {
                        return Ok(Cell::Int(0));
                    }
                    let value = in_range_cast(values[0], &constants.target, schema, row, context)?;
                    if value == Cell::Null {
                        return Ok(Cell::Null);
                    }
                    let lower = compare(&value, &constants.low)?;
                    let upper = compare(&value, &constants.high)?;
                    let flag = constants.flag;
                    Ok(Cell::Int(i64::from(
                        flag <= 3
                            && (lower.is_gt() || (flag & 1 == 0 && lower.is_eq()))
                            && (upper.is_lt() || (flag & 2 == 0 && upper.is_eq())),
                    )))
                }
                "cast_range_value_unit" if values.len() == 2 => {
                    crate::bind::validate_expr_in(expr, schema, context)?;
                    let length = recurse(values[0])?;
                    let unit = recurse(values[1])?;
                    if length == Cell::Null || unit == Cell::Null {
                        return Ok(Cell::Null);
                    }
                    let length = match length {
                        Cell::Int(n) => {
                            u8::try_from(n).map_err(|_| bad("invalid PITR range value"))?
                        }
                        Cell::UInt(n) => {
                            u8::try_from(n).map_err(|_| bad("invalid PITR range value"))?
                        }
                        _ => return Err(Error::unsupported("invalid PITR range value")),
                    };
                    let Cell::Text(unit) = unit else {
                        return Err(Error::unsupported("invalid PITR range unit"));
                    };
                    let factor = match unit.as_str() {
                        "h" => 1,
                        "d" => 24,
                        "mo" => 720,
                        "y" => 8760,
                        _ => return Err(bad("invalid PITR range unit")),
                    };
                    Ok(Cell::Int(i64::from(length) * factor))
                }
                name if let Some(modifier) = crate::json::Modifier::for_function(name) => {
                    crate::bind::validate_expr_in(expr, schema, context)?;
                    let document = recurse(values[0])?;
                    let pairs = values[1..].chunks_exact(2);
                    modifier.apply(
                        name,
                        document,
                        pairs.clone().map(|pair| recurse(pair[0])),
                        pairs.map(|pair| {
                            let arg = pair[1];
                            let kind = crate::bind::validate_expr_in(arg, schema, context)?;
                            let boolean =
                                kind == Kind::Bool || crate::conditional::boolean_expr(arg);
                            Ok((recurse(arg)?, boolean))
                        }),
                        context.cancel,
                    )
                }
                "json_extract" => {
                    crate::json::extract(recurse(values[0])?, recurse(values[1])?, false)
                }
                "json_unquote" => crate::json::unquote(recurse(values[0])?),
                "json_valid" => crate::json::valid(recurse(values[0])?),
                name @ ("json_object" | "json_array") => {
                    crate::json::construct(name, &values, recurse)
                }
                "isnull" if values.len() == 1 => {
                    crate::bind::validate_expr_in(values[0], schema, context)?;
                    Ok(Cell::Int(i64::from(recurse(values[0])? == Cell::Null)))
                }
                name if crate::temporal_conversion::supports(name) => {
                    let kind = crate::bind::validate_expr_in(expr, schema, context)?;
                    if name == "utc_timestamp" {
                        let Kind::DateTime(scale) = kind else {
                            unreachable!()
                        };
                        crate::temporal_conversion::utc_timestamp(context.statement_time, scale)
                    } else if name == "date_format" {
                        crate::temporal_conversion::date_format(
                            recurse(values[0])?,
                            recurse(values[1])?,
                            context.time_zone,
                        )
                    } else if name == "from_unixtime" {
                        crate::temporal_conversion::from_unix(
                            crate::string_functions::expansion_value(values[0], &recurse)?,
                            values.get(1).map(|value| recurse(value)).transpose()?,
                            context.time_zone,
                        )
                    } else if name == "unix_timestamp" {
                        crate::temporal_conversion::unix_timestamp(
                            context.statement_time,
                            values.first().map(|value| recurse(value)).transpose()?,
                            &kind,
                            context.time_zone,
                        )
                    } else if matches!(name, "date" | "time" | "timestamp") {
                        let input = crate::bind::validate_expr_in(values[0], schema, context)?;
                        crate::temporal_conversion::unary(
                            name,
                            recurse(values[0])?,
                            &input,
                            context.time_zone,
                        )
                    } else {
                        crate::temporal_conversion::parse(
                            recurse(values[0])?,
                            recurse(values[1])?,
                            &kind,
                        )
                    }
                }
                name if crate::temporal_components::is_component(name) => {
                    // LIMIT and user-variable assignments can enter evaluation
                    // without the normal projection/predicate binding pass.
                    crate::bind::validate_expr_in(expr, schema, context)?;
                    let [value] = values.as_slice() else {
                        return Err(Error::new(
                            20203,
                            "HY000",
                            format!("invalid argument function {name}, expected 1 argument"),
                        ));
                    };
                    crate::temporal_components::evaluate(name, recurse(value)?, context.time_zone)
                }
                name if crate::scalar_math::supports(name) => {
                    let kind = crate::bind::validate_expr_in(expr, schema, context)?;
                    let scale =
                        if matches!(name, "round" | "ceil" | "ceiling" | "floor" | "truncate")
                            && values.len() == 2
                        {
                            values.get(1).copied()
                        } else {
                            None
                        };
                    let evaluated = values
                        .iter()
                        .map(|value| crate::string_functions::numeric_value(value, &recurse))
                        .collect::<Result<Vec<_>>>()?;
                    if name == "round" {
                        crate::scalar_math::evaluate_round(evaluated, scale, &kind)
                    } else if matches!(name, "ceil" | "ceiling" | "floor" | "truncate") {
                        crate::scalar_math::evaluate_scaled(name, evaluated, scale, &kind)
                    } else {
                        crate::scalar_math::evaluate(name, evaluated, &kind)
                    }
                }
                "mod" if values.len() == 2 => {
                    let kind = crate::bind::validate_expr_in(expr, schema, context)?;
                    let left_kind = crate::string_functions::numeric_kind(
                        values[0],
                        &crate::bind::validate_expr_in(values[0], schema, context)?,
                    )?;
                    let right_kind = crate::string_functions::numeric_kind(
                        values[1],
                        &crate::bind::validate_expr_in(values[1], schema, context)?,
                    )?;
                    let decimal_kind = crate::decimal::arithmetic_kind(
                        &BinaryOperator::Modulo,
                        values[0],
                        &left_kind,
                        values[1],
                        &right_kind,
                    )?;
                    let left = crate::string_functions::numeric_value(values[0], &recurse)?;
                    let right = crate::string_functions::numeric_value(values[1], &recurse)?;
                    if let Some(decimal_kind) = decimal_kind {
                        if decimal_kind == Kind::Float {
                            return crate::arithmetic::evaluate(
                                &BinaryOperator::Modulo,
                                crate::numeric_cast::cast(left, &Kind::Float)?,
                                crate::numeric_cast::cast(right, &Kind::Float)?,
                                &Kind::Float,
                                context.division_by_zero_is_error,
                            );
                        }
                        return crate::decimal::arithmetic(
                            &BinaryOperator::Modulo,
                            crate::decimal::ArithmeticInput {
                                expr: values[0],
                                kind: &left_kind,
                                value: left,
                            },
                            crate::decimal::ArithmeticInput {
                                expr: values[1],
                                kind: &right_kind,
                                value: right,
                            },
                            &decimal_kind,
                            context.division_by_zero_is_error,
                            None,
                            |left, right, zero_is_error| {
                                crate::arithmetic::evaluate(
                                    &BinaryOperator::Modulo,
                                    crate::numeric_cast::cast(left, &Kind::Float)?,
                                    crate::numeric_cast::cast(right, &Kind::Float)?,
                                    &Kind::Float,
                                    zero_is_error,
                                )
                            },
                        );
                    }
                    if kind == Kind::Decimal(38, 0) {
                        return crate::arithmetic::decimal_integer_arithmetic(
                            &BinaryOperator::Modulo,
                            left,
                            right,
                            context.division_by_zero_is_error,
                        );
                    }
                    crate::arithmetic::evaluate(
                        &BinaryOperator::Modulo,
                        left,
                        right,
                        &kind,
                        context.division_by_zero_is_error,
                    )
                }
                name @ ("if" | "iff" | "ifnull" | "nullif" | "coalesce") => {
                    let kind = crate::bind::validate_expr_in(expr, schema, context)?;
                    let (value, selected) = match name {
                        "if" | "iff" => {
                            let index = if crate::conditional::if_truth(recurse(values[0])?)? {
                                1
                            } else {
                                2
                            };
                            (recurse(values[index])?, values[index])
                        }
                        "ifnull" | "coalesce" => {
                            let mut found = Cell::Null;
                            let mut selected = values[0];
                            for value in &values {
                                selected = value;
                                found = recurse(value)?;
                                if found != Cell::Null {
                                    break;
                                }
                            }
                            (found, selected)
                        }
                        "nullif" => {
                            let mut cached = None;
                            let left = comparison_value_cached(
                                values[0],
                                values[1],
                                schema,
                                row,
                                context,
                                &mut cached,
                            )?;
                            let right =
                                comparison_value(values[1], values[0], schema, row, context)?;
                            let left_bound =
                                crate::bind::validate_expr_in(values[0], schema, context)?;
                            let right_bound =
                                crate::bind::validate_expr_in(values[1], schema, context)?;
                            let left_kind = crate::conditional::value_kind(values[0], &left_bound)?;
                            let right_kind =
                                crate::conditional::value_kind(values[1], &right_bound)?;
                            let left_comparison = crate::conditional::comparison_value(
                                values[0],
                                &left_kind,
                                &right_kind,
                                left.clone(),
                            )?;
                            let right = crate::conditional::comparison_value(
                                values[1],
                                &right_kind,
                                &left_kind,
                                right,
                            )?;
                            let value = if left != Cell::Null
                                && right != Cell::Null
                                && compare_expr(
                                    values[0],
                                    values[1],
                                    left_comparison,
                                    right,
                                    schema,
                                    context,
                                )?
                                .is_eq()
                            {
                                Cell::Null
                            } else {
                                cached.unwrap_or(Cell::Null)
                            };
                            (value, values[0])
                        }
                        _ => unreachable!(),
                    };
                    let bound = crate::bind::validate_expr_in(selected, schema, context)?;
                    let input = crate::conditional::value_kind(selected, &bound)?;
                    crate::conditional::coerce(
                        selected,
                        value,
                        &input,
                        &kind,
                        context.time_zone,
                        crate::string_cast::convert,
                    )
                }
                "version" => Ok(Cell::Text(format!(
                    "mo-rust-{}-local-alpha",
                    crate::VERSION
                ))),
                "last_insert_id" => Ok(Cell::UInt(context.last_insert_id)),
                "last_query_id" | "last_uuid" if values.len() <= 1 => {
                    let offset = match values.first().map(|value| recurse(value)).transpose()? {
                        None => -1,
                        Some(Cell::Int(value)) => value,
                        Some(Cell::UInt(value)) => {
                            i64::try_from(value).map_err(|_| bad("invalid last_query_id offset"))?
                        }
                        Some(Cell::Null) => return Ok(Cell::Null),
                        Some(_) => return Err(bad("last_query_id offset must be an integer")),
                    };
                    context
                        .query_results
                        .ok_or_else(|| Error::unsupported("last_query_id requires a live session"))?
                        .last_query_id(offset)
                }
                "last_query_id" | "last_uuid" => Err(bad("invalid function arguments")),
                "database" => Ok(Cell::Text(context.database.into())),
                "current_account_id" if values.is_empty() => {
                    let tenant = u32::try_from(context.tenant)
                        .map_err(|_| bad("current account ID exceeds uint32"))?;
                    Ok(Cell::Int(i64::from(tenant)))
                }
                "current_account_id" => Err(bad("invalid function arguments")),
                "current_role" | "current_role_name" if values.is_empty() => {
                    Ok(Cell::Text(context.current_role.into()))
                }
                "current_role" | "current_role_name" => Err(bad("invalid function arguments")),
                name @ ("mo_table_rows" | "mo_table_size") if values.len() == 2 => {
                    let database = recurse(values[0])?;
                    let table = recurse(values[1])?;
                    if database == Cell::Null || table == Cell::Null {
                        return Ok(Cell::Null);
                    }
                    let (Cell::Text(database), Cell::Text(table)) = (database, table) else {
                        return Err(bad(format!("{name} arguments must be strings")));
                    };
                    let stats = context
                        .subqueries
                        .ok_or_else(|| {
                            Error::unsupported(format!("{name} requires a live relation view"))
                        })?
                        .relation_stats(&database, &table)?;
                    if !stats.complete {
                        return Err(Error::resource("relation statistics scan is incomplete"));
                    }
                    let value = if name == "mo_table_rows" {
                        stats.rows
                    } else {
                        stats.bytes
                    };
                    Ok(Cell::Int(i64::try_from(value).map_err(|_| {
                        Error::resource("relation statistics exceed int64")
                    })?))
                }
                "mo_table_rows" | "mo_table_size" => Err(bad("invalid function arguments")),
                "subvector" => {
                    let vector = recurse(values[0])?;
                    let start = recurse(values[1])?;
                    let length = values.get(2).map(|value| recurse(value)).transpose()?;
                    if vector == Cell::Null || start == Cell::Null || length == Some(Cell::Null) {
                        return Ok(Cell::Null);
                    }
                    crate::vector::slice(
                        vector,
                        crate::vector::index(start)?,
                        length.map(crate::vector::index).transpose()?,
                    )
                }
                name @ ("abs" | "sqrt") => {
                    let kind = crate::bind::validate_expr_in(expr, schema, context)?;
                    if name == "abs" && !crate::vector_ops::is_vector(&kind) {
                        return crate::arithmetic::abs(
                            crate::string_functions::numeric_value(values[0], &recurse)?,
                            &kind,
                        );
                    }
                    if name == "sqrt" && !crate::vector_ops::is_vector(&kind) {
                        return crate::scalar_math::evaluate(
                            "sqrt",
                            vec![crate::string_functions::numeric_value(values[0], &recurse)?],
                            &kind,
                        );
                    }
                    let value = recurse(values[0])?;
                    if value == Cell::Null {
                        return Ok(Cell::Null);
                    }
                    if name == "abs" {
                        crate::vector::abs(value)
                    } else {
                        crate::vector::sqrt(value)
                    }
                }
                name @ ("l2_distance" | "l2_distance_sq") => {
                    let a = recurse(values[0])?;
                    let b = recurse(values[1])?;
                    if a == Cell::Null || b == Cell::Null {
                        return Ok(Cell::Null);
                    }
                    crate::vector::distance(a, b, name == "l2_distance_sq").map(Cell::Float)
                }
                name @ ("summation" | "l1_norm" | "l2_norm") => {
                    let value = recurse(values[0])?;
                    if value == Cell::Null {
                        return Ok(Cell::Null);
                    }
                    crate::vector_metrics::unary(name, value).map(Cell::Float)
                }
                "normalize_l2" => {
                    let value = recurse(values[0])?;
                    if value == Cell::Null {
                        return Ok(Cell::Null);
                    }
                    crate::vector_metrics::normalize(value)
                }
                name @ ("inner_product" | "cosine_similarity" | "cosine_distance") => {
                    let a = recurse(values[0])?;
                    let b = recurse(values[1])?;
                    if a == Cell::Null || b == Cell::Null {
                        return Ok(Cell::Null);
                    }
                    crate::vector_metrics::binary(name, a, b).map(Cell::Float)
                }
                "vector_dims" => {
                    let value = recurse(values[0])?;
                    if value == Cell::Null {
                        return Ok(Cell::Null);
                    }
                    crate::vector::dimensions(value).map(Cell::Int)
                }
                _ => Err(Error::unsupported("function is not implemented")),
            }
        }
        _ => Err(Error::unsupported("expression is not implemented")),
    }
}

pub(crate) fn row_count(expression: &Expr, context: EvalContext<'_>, clause: &str) -> Result<u64> {
    match eval(expression, None, &[], context)? {
        Cell::Int(value) if value >= 0 => Ok(value as u64),
        Cell::UInt(value) => Ok(value),
        Cell::Text(value) => match crate::numeric_cast::cast(Cell::Text(value), &Kind::Uint64)? {
            Cell::UInt(value) => Ok(value),
            _ => unreachable!(),
        },
        Cell::Null => Err(bad(format!("SQL syntax error: {clause} cannot be NULL"))),
        _ => Err(bad(format!(
            "SQL syntax error: {clause} must be a non-negative integer"
        ))),
    }
}

// A conservative access-path choice; the original predicate is always rechecked.
pub(crate) fn primary_key_prefix(
    selection: Option<&Expr>,
    schema: &Schema,
    context: EvalContext<'_>,
) -> Option<Vec<Cell>> {
    fn conjuncts<'a>(expr: &'a Expr, result: &mut Vec<&'a Expr>) {
        match crate::bind::unparenthesized(expr) {
            Expr::BinaryOp {
                left,
                op: BinaryOperator::And,
                right,
            } => {
                conjuncts(left, result);
                conjuncts(right, result);
            }
            expr => result.push(expr),
        }
    }

    let mut predicates = Vec::new();
    conjuncts(selection?, &mut predicates);
    let mut values = Vec::new();
    for &primary in &schema.primary {
        let mut value = None;
        for predicate in &predicates {
            let Expr::BinaryOp {
                left,
                op: BinaryOperator::Eq,
                right,
            } = predicate
            else {
                continue;
            };
            for (column, expression) in [(left, right), (right, left)] {
                let Expr::Identifier(name) = crate::bind::unparenthesized(column) else {
                    continue;
                };
                if crate::schema::name_eq(&name.value, &schema.fields[primary].name)
                    && !contains_sleep(expression)
                {
                    value = eval(expression, None, &[], context).ok().and_then(|value| {
                        crate::schema::coerce(value, &schema.fields[primary]).ok()
                    });
                    break;
                }
            }
            if value.is_some() {
                break;
            }
        }
        let Some(value) = value else {
            break;
        };
        values.push(value);
    }
    (!values.is_empty()).then_some(values)
}

pub(crate) fn primary_key(
    selection: Option<&Expr>,
    schema: &Schema,
    context: EvalContext<'_>,
) -> Option<i64> {
    let primary = schema.single_primary()?;
    // DATE comparison has different coercions than integer primary keys.
    if schema.extended_primary_format() || !schema.fields[primary].kind.is_integer() {
        return None;
    }
    let values = primary_key_prefix(selection, schema, context)?;
    match values.first()? {
        Cell::Int(id) => Some(*id),
        Cell::UInt(id) if schema.fields[primary].kind == Kind::Uint64 => {
            Some((id ^ (1 << 63)) as i64)
        }
        _ => None,
    }
}

#[cfg(test)]
mod compact_filter_tests {
    use super::*;

    #[test]
    fn signed_selection_matches_scalar_comparisons_and_nulls() {
        let values = [i64::MIN, -1, 0, 1, i64::MAX];
        let operators = [
            BinaryOperator::Eq,
            BinaryOperator::NotEq,
            BinaryOperator::Lt,
            BinaryOperator::LtEq,
            BinaryOperator::Gt,
            BinaryOperator::GtEq,
        ];
        for valid in [[true; 5], [true, false, true, false, true], [false; 5]] {
            let bits = valid
                .iter()
                .enumerate()
                .fold(0u64, |bits, (i, value)| bits | (u64::from(*value) << i));
            let words = [bits];
            let mask = (!valid.iter().all(|v| *v)).then_some(words.as_slice());
            for constant in [i64::MIN, 0, i64::MAX] {
                for op in &operators {
                    for reversed in [false, true] {
                        let expected: Vec<u32> = values
                            .iter()
                            .enumerate()
                            .filter_map(|(i, &value)| {
                                let order = if reversed {
                                    constant.cmp(&value)
                                } else {
                                    value.cmp(&constant)
                                };
                                let matches = match op {
                                    BinaryOperator::Eq => order.is_eq(),
                                    BinaryOperator::NotEq => !order.is_eq(),
                                    BinaryOperator::Lt => order.is_lt(),
                                    BinaryOperator::LtEq => !order.is_gt(),
                                    BinaryOperator::Gt => order.is_gt(),
                                    BinaryOperator::GtEq => !order.is_lt(),
                                    _ => unreachable!(),
                                };
                                (valid[i] && matches).then_some(i as u32)
                            })
                            .collect();
                        assert_eq!(
                            CompiledFilter::select_signed(&values, mask, constant, op, reversed),
                            Some(expected)
                        );
                    }
                }
            }
        }
        assert!(
            CompiledFilter::select_signed(&values, None, 0, &BinaryOperator::Plus, false).is_none()
        );
    }

    #[test]
    fn signed_batch_filter_matches_row_evaluation() {
        let schema: Schema = serde_json::from_value(serde_json::json!({
            "fields": [{"name":"v", "kind":"Int", "nullable":true}], "primary":null
        }))
        .unwrap();
        let mut batch = crate::batch::DataBatch::new_empty(&schema, None).unwrap();
        for value in [Cell::Int(-3), Cell::Null, Cell::Int(0), Cell::Int(7)] {
            batch.push_projected_value(0, &value).unwrap();
            batch.finish_projected_row();
        }
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let patterns = crate::like::Patterns::default();
        let regexps = crate::regexp::Patterns::default();
        let zone = crate::time_zone::TimeZone::utc();
        let context = EvalContext {
            database: "default",
            current_role: "moadmin",
            tenant: 0,
            last_insert_id: 0,
            autocommit: true,
            transaction_isolation: "REPEATABLE-READ",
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
            exists_only: false,
            evaluation_cache: None,
            validate_in_range_constants,
            spill_budget: None,
            join_reorder_forbidden: false,
            lock_trace: None,
        };
        for op in [
            BinaryOperator::Eq,
            BinaryOperator::NotEq,
            BinaryOperator::Lt,
            BinaryOperator::LtEq,
            BinaryOperator::Gt,
            BinaryOperator::GtEq,
        ] {
            for reversed in [false, true] {
                let column = CompiledExpr::Column(0);
                let constant = CompiledExpr::Constant {
                    value: Cell::Int(0),
                    fixed: None,
                };
                let (left, right) = if reversed {
                    (constant, column)
                } else {
                    (column, constant)
                };
                let filter = CompiledFilter {
                    source: None,
                    kind: CompiledFilterKind::Comparison {
                        left,
                        right,
                        op: op.clone(),
                    },
                };
                let expected: Vec<u32> = (0..batch.rows())
                    .filter_map(|row| {
                        (filter
                            .eval_batch(Some(&schema), batch.row(row), context)
                            .unwrap()
                            == Some(true))
                        .then_some(row as u32)
                    })
                    .collect();
                assert_eq!(
                    filter.select_batch(&batch, Some(&schema), context).unwrap(),
                    expected
                );
            }
        }
        let compare = |op, value| CompiledFilter {
            source: None,
            kind: CompiledFilterKind::Comparison {
                left: CompiledExpr::Column(0),
                right: CompiledExpr::Constant {
                    value: Cell::Int(value),
                    fixed: None,
                },
                op,
            },
        };
        let filter = CompiledFilter {
            source: None,
            kind: CompiledFilterKind::Or(vec![
                CompiledFilter {
                    source: None,
                    kind: CompiledFilterKind::And(vec![
                        compare(BinaryOperator::GtEq, -3),
                        compare(BinaryOperator::Lt, 0),
                    ]),
                },
                compare(BinaryOperator::Eq, 7),
            ]),
        };
        let expected: Vec<u32> = (0..batch.rows())
            .filter_map(|row| {
                (filter
                    .eval_batch(Some(&schema), batch.row(row), context)
                    .unwrap()
                    == Some(true))
                .then_some(row as u32)
            })
            .collect();
        assert_eq!(expected, [0, 3]);
        assert_eq!(filter.select_signed_filter(&batch), Some(expected));
        let fallback = CompiledFilter {
            source: None,
            kind: CompiledFilterKind::And(vec![
                compare(BinaryOperator::Eq, 0),
                CompiledFilter {
                    source: None,
                    kind: CompiledFilterKind::Between {
                        value: CompiledExpr::Column(0),
                        low: CompiledExpr::Column(0),
                        high: CompiledExpr::Column(0),
                        negated: false,
                    },
                },
            ]),
        };
        assert!(fallback.select_signed_filter(&batch).is_none());
        assert_eq!(
            fallback
                .select_batch(&batch, Some(&schema), context)
                .unwrap(),
            [2]
        );
        let constant = |value| CompiledExpr::Constant { value, fixed: None };
        for negated in [false, true] {
            for (low, high) in [(-3, 0), (7, -3)] {
                let filter = CompiledFilter {
                    source: None,
                    kind: CompiledFilterKind::Between {
                        value: CompiledExpr::Column(0),
                        low: constant(Cell::Int(low)),
                        high: constant(Cell::Int(high)),
                        negated,
                    },
                };
                let expected: Vec<u32> = (0..batch.rows())
                    .filter_map(|row| {
                        (filter
                            .eval_batch(Some(&schema), batch.row(row), context)
                            .unwrap()
                            == Some(true))
                        .then_some(row as u32)
                    })
                    .collect();
                assert_eq!(filter.select_signed_filter(&batch), Some(expected));
            }
            for values in [
                vec![],
                vec![Cell::Null],
                vec![Cell::Int(0), Cell::Null],
                vec![Cell::Int(-3), Cell::Int(7)],
            ] {
                let filter = CompiledFilter {
                    source: None,
                    kind: CompiledFilterKind::InList {
                        value: CompiledExpr::Column(0),
                        list: values.into_iter().map(&constant).collect(),
                        negated,
                    },
                };
                let expected: Vec<u32> = (0..batch.rows())
                    .filter_map(|row| {
                        (filter
                            .eval_batch(Some(&schema), batch.row(row), context)
                            .unwrap()
                            == Some(true))
                        .then_some(row as u32)
                    })
                    .collect();
                assert_eq!(filter.select_signed_filter(&batch), Some(expected));
            }
        }

        let mut decimal_schema = schema.clone();
        decimal_schema.fields[0].kind = Kind::Decimal(38, 2);
        let mut decimals = crate::batch::DataBatch::new_empty(&decimal_schema, None).unwrap();
        for value in [
            Cell::Decimal("-12.30".into()),
            Cell::Null,
            Cell::Decimal("0.00".into()),
            Cell::Decimal("7.10".into()),
        ] {
            decimals.push_projected_value(0, &value).unwrap();
            decimals.finish_projected_row();
        }
        let make = |value: &str| constant(Cell::Decimal(value.into()));
        let filters = vec![
            CompiledFilter {
                source: None,
                kind: CompiledFilterKind::Comparison {
                    left: CompiledExpr::Column(0),
                    right: make("-12.3"),
                    op: BinaryOperator::Eq,
                },
            },
            CompiledFilter {
                source: None,
                kind: CompiledFilterKind::Between {
                    value: CompiledExpr::Column(0),
                    low: make("-12.30"),
                    high: make("7.1"),
                    negated: false,
                },
            },
            CompiledFilter {
                source: None,
                kind: CompiledFilterKind::InList {
                    value: CompiledExpr::Column(0),
                    list: vec![make("7.10"), constant(Cell::Null)],
                    negated: true,
                },
            },
            CompiledFilter {
                source: None,
                kind: CompiledFilterKind::Or(vec![
                    CompiledFilter {
                        source: None,
                        kind: CompiledFilterKind::Comparison {
                            left: make("0.00"),
                            right: CompiledExpr::Column(0),
                            op: BinaryOperator::Gt,
                        },
                    },
                    CompiledFilter {
                        source: None,
                        kind: CompiledFilterKind::Comparison {
                            left: CompiledExpr::Column(0),
                            right: make("7.10"),
                            op: BinaryOperator::Eq,
                        },
                    },
                ]),
            },
        ];
        for filter in filters {
            let expected: Vec<_> = (0..decimals.rows())
                .filter_map(|row| {
                    (filter
                        .eval_batch(Some(&decimal_schema), decimals.row(row), context)
                        .unwrap()
                        == Some(true))
                    .then_some(row as u32)
                })
                .collect();
            assert_eq!(filter.select_signed_filter(&decimals), Some(expected));
        }
        let overflow = CompiledFilter {
            source: None,
            kind: CompiledFilterKind::Comparison {
                left: CompiledExpr::Column(0),
                right: make("0.00000000000000000000000000000000000001"),
                op: BinaryOperator::Lt,
            },
        };
        assert!(overflow.select_signed_filter(&decimals).is_none());
        let expected: Vec<_> = (0..decimals.rows())
            .filter_map(|row| {
                (overflow
                    .eval_batch(Some(&decimal_schema), decimals.row(row), context)
                    .unwrap()
                    == Some(true))
                .then_some(row as u32)
            })
            .collect();
        assert_eq!(
            overflow
                .select_batch(&decimals, Some(&decimal_schema), context)
                .unwrap(),
            expected
        );

        for (kind, values, constants) in [
            (
                Kind::Uint64,
                vec![Cell::UInt(0), Cell::Null, Cell::UInt(u64::MAX)],
                vec![Cell::Int(-1), Cell::UInt(u64::MAX)],
            ),
            (
                Kind::Float,
                vec![Cell::Float(-1.5), Cell::Null, Cell::Float(0.5)],
                vec![Cell::Float(-1.5), Cell::Float(2.0)],
            ),
            (
                Kind::Varchar(32),
                vec![
                    Cell::Text("alpha".into()),
                    Cell::Null,
                    Cell::Text("longer than twelve bytes".into()),
                ],
                vec![Cell::Text("alpha".into()), Cell::Text("z".into())],
            ),
        ] {
            let mut typed_schema = schema.clone();
            typed_schema.fields[0].kind = kind;
            let mut typed = crate::batch::DataBatch::new_empty(&typed_schema, None).unwrap();
            for value in values {
                typed.push_projected_value(0, &value).unwrap();
                typed.finish_projected_row();
            }
            let mut filters = Vec::new();
            for op in [
                BinaryOperator::Eq,
                BinaryOperator::NotEq,
                BinaryOperator::Lt,
                BinaryOperator::LtEq,
                BinaryOperator::Gt,
                BinaryOperator::GtEq,
            ] {
                for reversed in [false, true] {
                    let column = CompiledExpr::Column(0);
                    let constant = constant(constants[0].clone());
                    let (left, right) = if reversed {
                        (constant, column)
                    } else {
                        (column, constant)
                    };
                    filters.push(CompiledFilter {
                        source: None,
                        kind: CompiledFilterKind::Comparison {
                            left,
                            right,
                            op: op.clone(),
                        },
                    });
                }
            }
            filters.push(CompiledFilter {
                source: None,
                kind: CompiledFilterKind::Between {
                    value: CompiledExpr::Column(0),
                    low: constant(constants[0].clone()),
                    high: constant(constants[1].clone()),
                    negated: false,
                },
            });
            filters.push(CompiledFilter {
                source: None,
                kind: CompiledFilterKind::InList {
                    value: CompiledExpr::Column(0),
                    list: vec![constant(constants[0].clone()), constant(Cell::Null)],
                    negated: true,
                },
            });
            filters.push(CompiledFilter {
                source: None,
                kind: CompiledFilterKind::Other(Expr::IsNull(Box::new(Expr::Identifier(
                    Ident::new("v"),
                )))),
            });
            filters.push(CompiledFilter {
                source: None,
                kind: CompiledFilterKind::Other(Expr::IsNotNull(Box::new(Expr::Identifier(
                    Ident::new("v"),
                )))),
            });
            for filter in filters {
                let expected: Vec<_> = (0..typed.rows())
                    .filter_map(|row| {
                        (filter
                            .eval_batch(Some(&typed_schema), typed.row(row), context)
                            .unwrap()
                            == Some(true))
                        .then_some(row as u32)
                    })
                    .collect();
                assert_eq!(
                    filter.select_vector_filter(&typed, Some(&typed_schema), context),
                    Some(expected)
                );
            }
        }

        for op in [
            BinaryOperator::Plus,
            BinaryOperator::Minus,
            BinaryOperator::Multiply,
            BinaryOperator::Modulo,
        ] {
            let expr = Expr::BinaryOp {
                left: Box::new(Expr::Identifier(Ident::new("v"))),
                op: op.clone(),
                right: Box::new(Expr::Value(Value::Number("2".into(), false))),
            };
            let plan = SignedArithmetic::compile(&expr, Some(&schema), context).unwrap();
            for n in [
                Cell::Int(-3),
                Cell::Null,
                Cell::Int(i64::MAX),
                Cell::Int(i64::MIN),
            ] {
                let row = [n];
                let scalar = eval(&expr, Some(&schema), &row, context);
                match scalar {
                    Ok(value) => assert_eq!(plan.eval(&row).unwrap(), value),
                    Err(error) => assert_eq!(plan.eval(&row).unwrap_err().code, error.code),
                }
            }
            if op == BinaryOperator::Modulo {
                let compiled = CompiledExpr::compile(&expr, Some(&schema), context).unwrap();
                for i in 0..batch.rows() {
                    let row = [batch.row(i).value(0).unwrap().into_cell()];
                    assert_eq!(
                        compiled
                            .eval_batch(batch.row(i), context)
                            .unwrap()
                            .into_cell(),
                        plan.eval(&row).unwrap()
                    );
                }
                let mut zero = expr.clone();
                if let Expr::BinaryOp { right, .. } = &mut zero {
                    **right = Expr::Value(Value::Number("0".into(), false));
                }
                assert!(SignedArithmetic::compile(&zero, Some(&schema), context).is_none());
            }
        }
        let mut date_schema = schema.clone();
        date_schema.fields[0].kind = Kind::Date;
        let mut dates = crate::batch::DataBatch::new_empty(&date_schema, None).unwrap();
        for value in [
            Cell::Date("1998-08-10".into()),
            Cell::Null,
            Cell::Date("1998-08-11".into()),
            Cell::Date("1998-12-01".into()),
        ] {
            dates.push_projected_value(0, &value).unwrap();
            dates.finish_projected_row();
        }
        for sql in [
            "SELECT v FROM t WHERE v >= DATE '1998-12-01' - INTERVAL '112' DAY",
            "SELECT v FROM t WHERE v < DATE '1998-12-01' OR v = DATE '1998-12-01'",
        ] {
            let mut statements =
                sqlparser::parser::Parser::parse_sql(&sqlparser::dialect::MySqlDialect {}, sql)
                    .unwrap();
            let sqlparser::ast::Statement::Query(query) = statements.remove(0) else {
                panic!()
            };
            let sqlparser::ast::SetExpr::Select(select) = *query.body else {
                panic!()
            };
            let filter = CompiledFilter::compile(
                select.selection.as_ref().unwrap(),
                Some(&date_schema),
                context,
            );
            let expected: Vec<_> = (0..dates.rows())
                .filter_map(|row| {
                    (filter
                        .eval_batch(Some(&date_schema), dates.row(row), context)
                        .unwrap()
                        == Some(true))
                    .then_some(row as u32)
                })
                .collect();
            assert_eq!(
                filter.select_vector_filter(&dates, Some(&date_schema), context),
                Some(expected)
            );
        }
    }
}
