//! Bounded grouping on the caller's rows; scalar projection/order stays in query.
#[cfg(test)]
mod batch_tests;
mod bitwise;
pub(crate) mod external;
mod median;
mod statistics;

use crate::bind::validate_expr_in;
use crate::context::EvalContext;
use crate::expr::{compare, eval, truth};
use crate::keys::{EqualityKey as Key, equality_key as key};
use crate::types::*;
use bitwise::Bitwise;
use median::Median;
use sqlparser::ast::*;
use statistics::{Moments, Statistic};
use std::{
    collections::{BTreeSet, HashMap},
    hash::{BuildHasher, Hash, Hasher},
    ops::ControlFlow,
    sync::atomic::AtomicBool,
};

fn aggregate(expr: &Expr) -> bool {
    matches!(expr, Expr::Function(f) if f.over.is_none() && Operation::named(&f.name.to_string().to_ascii_lowercase()).is_some())
}

fn requires_group_binding(name: &str) -> bool {
    matches!(
        Operation::named(name),
        Some(Operation::Statistic(_) | Operation::Median | Operation::Bitwise(_))
    )
}

pub(crate) fn requires_group_plan(ast: &impl Visit) -> bool {
    struct Find;
    impl Visitor for Find {
        type Break = ();
        fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
            if matches!(expr, Expr::Function(f) if requires_group_binding(&f.name.to_string().to_ascii_lowercase()))
            {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        }
    }
    ast.visit(&mut Find).is_break()
}

fn find_aggregate(expr: &Expr) -> Option<String> {
    struct Find(usize);
    impl Visitor for Find {
        type Break = String;
        fn pre_visit_query(&mut self, _: &Query) -> ControlFlow<String> {
            self.0 += 1;
            ControlFlow::Continue(())
        }
        fn post_visit_query(&mut self, _: &Query) -> ControlFlow<String> {
            self.0 -= 1;
            ControlFlow::Continue(())
        }
        fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<String> {
            if self.0 == 0
                && let Expr::Function(function) = expr
                && aggregate(expr)
            {
                return ControlFlow::Break(function.name.to_string().to_ascii_lowercase());
            }
            ControlFlow::Continue(())
        }
    }
    match expr.visit(&mut Find(0)) {
        ControlFlow::Break(name) => Some(name),
        ControlFlow::Continue(()) => None,
    }
}

fn contains_aggregate(expr: &Expr) -> bool {
    find_aggregate(expr).is_some()
}

fn reject_where_aggregate(expr: &Expr) -> Result<()> {
    if let Some(name) = find_aggregate(expr) {
        let (code, state) = if requires_group_binding(&name) {
            (1149, "42000")
        } else {
            (20302, "HY000")
        };
        return Err(Error::new(
            code,
            state,
            format!("SQL syntax error: aggregate function {name} not allowed in WHERE clause"),
        ));
    }
    Ok(())
}

pub(crate) fn normalized(expr: &Expr) -> Expr {
    struct Normalize;
    impl VisitorMut for Normalize {
        type Break = ();
        fn pre_visit_expr(&mut self, expr: &mut Expr) -> ControlFlow<()> {
            while let Expr::Nested(inner) = expr {
                *expr = *inner.clone();
            }
            if let Expr::Identifier(name) = expr {
                *name = Ident::new(crate::schema::fold_name(&name.value));
            }
            ControlFlow::Continue(())
        }
    }
    let mut expr = expr.clone();
    let _ = VisitMut::visit(&mut expr, &mut Normalize);
    expr
}

pub(crate) fn needed(query: &Query) -> bool {
    struct Find {
        found: bool,
        depth: usize,
    }
    impl Visitor for Find {
        type Break = ();
        fn pre_visit_query(&mut self, _: &Query) -> ControlFlow<()> {
            self.depth += 1;
            ControlFlow::Continue(())
        }
        fn post_visit_query(&mut self, _: &Query) -> ControlFlow<()> {
            self.depth -= 1;
            ControlFlow::Continue(())
        }
        fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
            if self.depth == 1 {
                self.found |= aggregate(expr);
            }
            ControlFlow::Continue(())
        }
    }
    let mut find = Find {
        found: false,
        depth: 0,
    };
    let _ = query.visit(&mut find);
    let SetExpr::Select(select) = query.body.as_ref() else {
        return false;
    };
    find.found
        || select.having.is_some()
        || !matches!(&select.group_by, GroupByExpr::Expressions(keys, _) if keys.is_empty())
}

#[derive(Clone, Copy)]
enum Operation {
    Count,
    Min,
    Max,
    Sum,
    Avg,
    Concat,
    Any,
    Statistic(Statistic),
    Median,
    Bitwise(Bitwise),
}

impl Operation {
    fn named(name: &str) -> Option<Self> {
        Some(match name {
            "count" => Self::Count,
            "min" => Self::Min,
            "max" => Self::Max,
            "sum" => Self::Sum,
            "avg" => Self::Avg,
            "median" => Self::Median,
            "group_concat" => Self::Concat,
            "any_value" => Self::Any,
            "bit_and" => Self::Bitwise(Bitwise::And),
            "bit_or" => Self::Bitwise(Bitwise::Or),
            "bit_xor" => Self::Bitwise(Bitwise::Xor),
            _ => Self::Statistic(Statistic::named(name)?),
        })
    }
}

struct Aggregate {
    expression: Expr,
    argument: Option<Expr>,
    compiled: Option<crate::expr::CompiledExpr>,
    argument_kind: Option<Kind>,
    constant: Option<Cell>,
    operation: Operation,
    distinct: bool,
    concat: Vec<(Expr, Kind, Option<Cell>)>,
    separator: String,
}

fn null_literal(expr: &Expr) -> bool {
    match expr {
        Expr::Value(Value::Null) => true,
        Expr::Nested(inner) => null_literal(inner),
        _ => false,
    }
}

// The current scalar binder represents these boolean expressions as integers.
fn boolean_expression(expr: &Expr) -> bool {
    match expr {
        Expr::Nested(inner) => boolean_expression(inner),
        Expr::Value(Value::Boolean(_))
        | Expr::IsNull(_)
        | Expr::IsNotNull(_)
        | Expr::IsUnknown(_)
        | Expr::IsNotUnknown(_)
        | Expr::InList { .. }
        | Expr::UnaryOp {
            op: UnaryOperator::Not,
            ..
        } => true,
        Expr::BinaryOp { op, .. } => matches!(
            op,
            BinaryOperator::Eq
                | BinaryOperator::NotEq
                | BinaryOperator::Gt
                | BinaryOperator::Lt
                | BinaryOperator::GtEq
                | BinaryOperator::LtEq
                | BinaryOperator::And
                | BinaryOperator::Or
        ),
        _ => false,
    }
}

fn decimal_literal(expr: &Expr) -> Result<Option<(Kind, Cell)>> {
    let Some(value) = crate::decimal::literal(expr) else {
        return Ok(None);
    };
    if !value.contains('.') || value.contains(['e', 'E']) {
        return Ok(None);
    }
    let scale = value.split_once('.').unwrap().1.len();
    let precision = value.bytes().filter(u8::is_ascii_digit).count();
    if precision == 0 || precision > 65 || scale > precision {
        return Err(Error::unsupported(
            "DECIMAL aggregate literal precision is not implemented",
        ));
    }
    Ok(Some((
        Kind::Decimal(precision, scale),
        crate::decimal::coerce(Cell::Decimal(value), precision, scale)?,
    )))
}

fn numeric_result(operation: Operation, kind: &Kind) -> Kind {
    match kind {
        Kind::Decimal(precision, scale) => {
            let precision = if *precision <= 38 { 38 } else { 65 };
            let scale = if matches!(operation, Operation::Avg) {
                (*scale).max(12).min(scale + 6)
            } else {
                *scale
            };
            Kind::Decimal(precision, scale)
        }
        _ if matches!(operation, Operation::Avg) => Kind::Float,
        Kind::Uint8 | Kind::Uint16 | Kind::Uint24 | Kind::Uint32 | Kind::Uint64 => Kind::Uint64,
        Kind::Float | Kind::Float32 => Kind::Float,
        _ => Kind::Int,
    }
}

pub(crate) fn decimal_sum_result(kind: &Kind) -> Kind {
    numeric_result(Operation::Sum, kind)
}

pub(crate) fn decimal_avg_result(kind: &Kind) -> Kind {
    numeric_result(Operation::Avg, kind)
}

pub(crate) struct Plan {
    groups: Vec<Expr>,
    aggregates: Vec<Aggregate>,
}

pub(crate) fn scalar_key(kind: &Kind) -> Result<()> {
    if *kind == Kind::Json {
        return Err(Error::unsupported(
            "JSON grouping, DISTINCT and extrema are not implemented",
        ));
    }
    if matches!(kind, Kind::Vector(_) | Kind::Vector64(_)) {
        return Err(Error::unsupported(
            "vector grouping, DISTINCT and extrema are not implemented",
        ));
    }
    Ok(())
}

struct Binder<'a, 'c> {
    plan: Plan,
    source: Option<&'a Schema>,
    fields: Vec<Field>,
    context: EvalContext<'c>,
    column_labels: &'a [String],
    depth: usize,
}
impl Binder<'_, '_> {
    fn field(&mut self, kind: Kind) -> Expr {
        let name = format!("__mors_group_{}", self.fields.len());
        self.fields.push(Field {
            origin_name: None,
            name: name.clone(),
            kind,
            nullable: true,
            auto_increment: false,
            sequence_slot: None,
            default: None,
            on_update: None,
            float_display: None,
            comment: String::new(),
        });
        Expr::Identifier(Ident::new(name))
    }
    fn bind(&mut self, expr: &mut Expr) -> Result<()> {
        if let ControlFlow::Break(error) = expr.visit(self) {
            return Err(error);
        }
        Ok(())
    }

    fn current_column(&self, expr: &Expr) -> Result<Option<Ident>> {
        let Expr::CompoundIdentifier(parts) = expr else {
            return Ok(None);
        };
        if !(2..=3).contains(&parts.len()) {
            return Ok(None);
        }
        Ok(crate::context::resolve_scope(
            self.source,
            self.context.scope_columns,
            &parts[parts.len() - 2].value,
            &parts[parts.len() - 1].value,
        )?
        .map(|column| Ident::new(column.name())))
    }
}
impl VisitorMut for Binder<'_, '_> {
    type Break = Error;
    fn pre_visit_query(&mut self, _: &mut Query) -> ControlFlow<Error> {
        self.depth += 1;
        ControlFlow::Continue(())
    }
    fn post_visit_query(&mut self, _: &mut Query) -> ControlFlow<Error> {
        self.depth -= 1;
        ControlFlow::Continue(())
    }
    fn pre_visit_expr(&mut self, expr: &mut Expr) -> ControlFlow<Error> {
        if self.depth != 0 {
            return ControlFlow::Continue(());
        }
        match self.current_column(expr) {
            Ok(Some(column)) => *expr = Expr::Identifier(column),
            Ok(None) => {}
            Err(error) => return ControlFlow::Break(error),
        }
        if let Some(index) = self
            .plan
            .groups
            .iter()
            .position(|key| normalized(key) == normalized(expr))
        {
            *expr = Expr::Identifier(Ident::new(&self.fields[index].name));
            return ControlFlow::Continue(());
        }
        if let Expr::Function(function) = expr {
            crate::temporal_interval::normalize_unit_argument(function);
        }
        if !aggregate(expr) {
            if matches!(expr, Expr::Identifier(_) | Expr::CompoundIdentifier(_)) {
                let label = if let Expr::Identifier(name) = expr {
                    self.source
                        .and_then(|s| crate::schema::field_index(s, &name.value).ok())
                        .and_then(|index| self.column_labels.get(index))
                        .cloned()
                        .unwrap_or_else(|| expr.to_string())
                } else {
                    expr.to_string()
                };
                return ControlFlow::Break(Error::new(
                    20302,
                    "HY000",
                    format!(
                        "SQL syntax error: column {label:?} must appear in the GROUP BY clause or be used in an aggregate function"
                    ),
                ));
            }
            return ControlFlow::Continue(());
        }
        if let Some(index) = self
            .plan
            .aggregates
            .iter()
            .position(|a| a.expression == *expr)
        {
            *expr = Expr::Identifier(Ident::new(
                &self.fields[self.plan.groups.len() + index].name,
            ));
            return ControlFlow::Continue(());
        }
        let Expr::Function(f) = expr else {
            unreachable!()
        };
        let result = (|| {
            let FunctionArguments::List(args) = &f.args else {
                return Err(bad("aggregate requires one argument"));
            };
            if f.to_string() != format!("{}{}", f.name, f.args) {
                return Err(Error::unsupported("aggregate modifier is not implemented"));
            }
            let name = f.name.to_string().to_ascii_lowercase();
            let operation = Operation::named(&name).unwrap();
            let distinct = args.duplicate_treatment == Some(DuplicateTreatment::Distinct)
                && !matches!(operation, Operation::Any);
            let mut separator = ",".to_owned();
            if matches!(operation, Operation::Concat) {
                match args.clauses.as_slice() {
                    [] => {}
                    [FunctionArgumentClause::Separator(Value::SingleQuotedString(value))] => {
                        separator = value.clone()
                    }
                    _ => {
                        return Err(Error::unsupported(
                            "GROUP_CONCAT modifier is not implemented",
                        ));
                    }
                }
                if args.args.is_empty() {
                    return Err(bad("GROUP_CONCAT requires at least one argument"));
                }
                let mut concat = Vec::new();
                for arg in &args.args {
                    let FunctionArg::Unnamed(FunctionArgExpr::Expr(expr)) = arg else {
                        return Err(bad("GROUP_CONCAT requires expressions"));
                    };
                    let mut kind = validate_expr_in(expr, self.source, self.context)?;
                    scalar_key(&kind)?;
                    let constant = if let Some((decimal_kind, value)) = decimal_literal(expr)? {
                        kind = decimal_kind;
                        Some(value)
                    } else {
                        None
                    };
                    concat.push((expr.clone(), kind, constant));
                }
                return Ok((
                    None,
                    operation,
                    distinct,
                    None,
                    None,
                    Kind::Text,
                    concat,
                    separator,
                ));
            }
            if !args.clauses.is_empty() {
                return Err(Error::unsupported("aggregate modifier is not implemented"));
            }
            let argument = match args.args.as_slice() {
                [FunctionArg::Unnamed(FunctionArgExpr::Wildcard)]
                    if matches!(operation, Operation::Count)
                        && args.duplicate_treatment.is_none() =>
                {
                    None
                }
                [FunctionArg::Unnamed(FunctionArgExpr::Expr(expr))] => Some(expr.clone()),
                _ if matches!(operation, Operation::Bitwise(_)) => {
                    return Err(bad("bitwise aggregate requires one expression"));
                }
                _ if matches!(operation, Operation::Statistic(_) | Operation::Median) => {
                    return Err(bad("statistical aggregate requires one expression"));
                }
                _ => {
                    return Err(Error::unsupported(
                        "aggregate requires one expression, or COUNT(*)",
                    ));
                }
            };
            if let Some(name) = argument.as_ref().and_then(find_aggregate)
                && (matches!(
                    operation,
                    Operation::Statistic(_) | Operation::Median | Operation::Bitwise(_)
                ) || requires_group_binding(&name))
            {
                return Err(Error::new(
                    1149,
                    "42000",
                    format!("SQL syntax error: aggregate function {name} calls cannot be nested"),
                ));
            }
            let mut kind = argument
                .as_ref()
                .map(|a| validate_expr_in(a, self.source, self.context))
                .transpose()?;
            let mut constant = None;
            if matches!(
                operation,
                Operation::Min | Operation::Max | Operation::Bitwise(_)
            ) && argument.as_ref().is_some_and(null_literal)
            {
                // MO binds an untyped NULL to the first supported input type.
                kind = Some(Kind::Uint8);
            }
            if matches!(
                operation,
                Operation::Sum | Operation::Avg | Operation::Median | Operation::Statistic(_)
            ) {
                let arg = argument
                    .as_ref()
                    .ok_or_else(|| bad("invalid aggregate argument"))?;
                if null_literal(arg) {
                    // MO's any/null argument is cast for aggregate overload selection.
                    kind = Some(Kind::Int);
                } else if let Some((decimal_kind, value)) = decimal_literal(arg)? {
                    kind = Some(decimal_kind);
                    constant = Some(value);
                } else if boolean_expression(arg) || !kind.as_ref().unwrap().is_number() {
                    let type_name = if boolean_expression(arg) {
                        "BOOL"
                    } else if matches!(operation, Operation::Median)
                        && matches!(crate::bind::unparenthesized(arg), Expr::Value(Value::SingleQuotedString(s) | Value::DoubleQuotedString(s)) if s.is_empty())
                    {
                        "CHAR"
                    } else {
                        crate::vector_ops::type_name(kind.as_ref().unwrap(), arg)
                    };
                    return Err(Error::new(
                        20203,
                        "HY000",
                        format!(
                            "invalid argument aggregate function {}, bad value [{type_name}]",
                            f.name.to_string().to_ascii_lowercase()
                        ),
                    ));
                }
            }
            if matches!(operation, Operation::Statistic(_))
                && matches!(kind, Some(Kind::Decimal(39.., _)))
            {
                return Err(Error::unsupported(
                    "statistical aggregates with DECIMAL256 are not implemented",
                ));
            }
            if matches!(operation, Operation::Any) {
                if matches!(
                    kind.as_ref().unwrap(),
                    Kind::Vector(_) | Kind::Vector64(_) | Kind::Decimal(39.., _)
                ) {
                    return Err(Error::unsupported(
                        "ANY_VALUE input type is not implemented",
                    ));
                }
                let argument = argument.as_ref().unwrap();
                if boolean_expression(argument) {
                    kind = Some(Kind::Bool);
                } else if let Some(decimal_kind) = crate::decimal::arithmetic_literal(argument)? {
                    kind = Some(decimal_kind);
                    constant = Some(crate::decimal::arithmetic_literal_value(argument)?.unwrap());
                }
            }
            let bitwise_kind = if let Operation::Bitwise(op) = operation {
                Some(op.bind(
                    &name,
                    argument.as_ref().unwrap(),
                    kind.as_ref().unwrap(),
                    args.duplicate_treatment,
                )?)
            } else {
                None
            };
            if distinct || !matches!(operation, Operation::Count | Operation::Any) {
                scalar_key(
                    kind.as_ref()
                        .ok_or_else(|| bad("invalid aggregate argument"))?,
                )?;
            }
            Ok((
                argument,
                operation,
                distinct,
                kind.clone(),
                constant,
                if let Some(result) = bitwise_kind {
                    result
                } else if matches!(operation, Operation::Count) {
                    Kind::Int
                } else if matches!(operation, Operation::Sum | Operation::Avg) {
                    numeric_result(operation, kind.as_ref().unwrap())
                } else if matches!(operation, Operation::Median) {
                    median::result_kind(kind.as_ref().unwrap())?
                } else if matches!(operation, Operation::Statistic(_)) {
                    decimal_avg_result(kind.as_ref().unwrap())
                } else {
                    kind.unwrap()
                },
                Vec::new(),
                separator,
            ))
        })();
        match result {
            Ok((
                argument,
                operation,
                distinct,
                argument_kind,
                constant,
                kind,
                concat,
                separator,
            )) => {
                let compiled = if constant.is_none() {
                    argument.as_ref().and_then(|argument| {
                        crate::expr::CompiledExpr::compile(argument, self.source, self.context)
                    })
                } else {
                    None
                };
                self.plan.aggregates.push(Aggregate {
                    expression: expr.clone(),
                    concat,
                    separator,
                    argument,
                    compiled,
                    argument_kind,
                    constant,
                    operation,
                    distinct: distinct
                        && !matches!(operation, Operation::Min | Operation::Max | Operation::Any),
                });
                *expr = self.field(kind);
                ControlFlow::Continue(())
            }
            Err(error) => ControlFlow::Break(error),
        }
    }
}

pub(crate) fn plan(
    query: &Query,
    source: Option<&Schema>,
    context: EvalContext<'_>,
    column_labels: &[String],
) -> Result<(Query, Schema, Plan)> {
    let SetExpr::Select(select) = query.body.as_ref() else {
        unreachable!()
    };
    if let Some(selection) = &select.selection {
        // MO's WhereBinder rejects an aggregate before binding its arguments or
        // descending into a separate subquery's WHERE clause.
        reject_where_aggregate(selection)?;
        crate::bind::validate_predicate_in(selection, source, context)?;
    }
    let GroupByExpr::Expressions(keys, modifiers) = &select.group_by else {
        return Err(Error::unsupported("GROUP BY ALL is not implemented"));
    };
    if !modifiers.is_empty() {
        return Err(Error::unsupported("grouping sets are not implemented"));
    }
    let mut binder = Binder {
        plan: Plan {
            groups: Vec::new(),
            aggregates: Vec::new(),
        },
        source,
        fields: Vec::new(),
        context,
        column_labels,
        depth: 0,
    };
    for key in keys {
        // Ordinals and aliases must be resolved before any input is consumed.
        let resolved = match key {
            Expr::Value(Value::Number(n, _)) => {
                let index = n
                    .parse::<usize>()
                    .ok()
                    .and_then(|n| n.checked_sub(1))
                    .ok_or_else(|| bad("invalid GROUP BY position"))?;
                match select.projection.get(index) {
                    Some(
                        SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. },
                    ) => e.clone(),
                    _ => return Err(bad("invalid GROUP BY position")),
                }
            }
            Expr::Identifier(name)
                if !source.is_some_and(|s| {
                    s.fields
                        .iter()
                        .any(|f| crate::schema::name_eq(&f.name, &name.value))
                }) =>
            {
                select
                    .projection
                    .iter()
                    .find_map(|p| match p {
                        SelectItem::ExprWithAlias { expr, alias }
                            if crate::schema::name_eq(&alias.value, &name.value) =>
                        {
                            Some(expr.clone())
                        }
                        _ => None,
                    })
                    .unwrap_or_else(|| key.clone())
            }
            _ => key.clone(),
        };
        if contains_aggregate(&resolved) {
            return Err(Error::new(
                20301,
                "HY000",
                "invalid input: GROUP BY clause cannot contain aggregate functions",
            ));
        }
        let kind = validate_expr_in(&resolved, source, context)?;
        scalar_key(&kind)?;
        binder.field(kind);
        binder.plan.groups.push(resolved);
    }
    let original_projection = select.projection.clone();
    let mut rewritten = query.clone();
    let SetExpr::Select(select) = rewritten.body.as_mut() else {
        unreachable!()
    };
    for projection in &mut select.projection {
        let (expr, alias) = match projection {
            SelectItem::UnnamedExpr(expr) => {
                let heading = crate::bind::unparenthesized(expr);
                let label = crate::labels::expression(heading);
                (expr.clone(), Ident::with_quote('`', label))
            }
            SelectItem::ExprWithAlias { expr, alias } => (expr.clone(), alias.clone()),
            _ => {
                return Err(Error::unsupported(
                    "wildcard aggregate projection is not implemented",
                ));
            }
        };
        let mut bound = expr;
        binder.bind(&mut bound)?;
        *projection = SelectItem::ExprWithAlias { expr: bound, alias };
    }
    select.selection = select.having.take();
    if let Some(having) = &mut select.selection {
        *having = crate::bind::expand_select_aliases(
            having,
            &original_projection,
            source,
            crate::bind::SelectAliasMode::AfterColumns,
        );
        binder.bind(having)?;
    }
    if let Some(order) = &mut rewritten.order_by {
        for item in &mut order.exprs {
            if let Some(index) = crate::bind::order_position(&item.expr, original_projection.len())?
            {
                let Some(SelectItem::UnnamedExpr(expr) | SelectItem::ExprWithAlias { expr, .. }) =
                    original_projection.get(index)
                else {
                    return Err(bad("invalid ORDER BY position"));
                };
                item.expr = expr.clone();
            } else {
                let projected = if let Expr::Identifier(name) = &item.expr {
                    crate::bind::resolve_order_identifier(&original_projection, name)?
                } else {
                    None
                };
                item.expr = projected.unwrap_or_else(|| {
                    crate::bind::expand_select_aliases(
                        &item.expr,
                        &original_projection,
                        source,
                        crate::bind::SelectAliasMode::BeforeColumns,
                    )
                });
            }
            binder.bind(&mut item.expr)?;
        }
    }
    if binder.plan.groups.is_empty() && binder.plan.aggregates.is_empty() {
        return Err(Error::unsupported(
            "HAVING without grouping or an aggregate is not implemented",
        ));
    }
    select.group_by = GroupByExpr::Expressions(Vec::new(), Vec::new());
    select.from.clear();
    let schema = Schema {
        fields: binder.fields,
        id: None,
        database_id: None,
        primary_id: None,
        primary: vec![],
        indexes: Vec::new(),
        foreign_keys: Vec::new(),
        sequence: None,
        created_time: None,
        comment: String::new(),
        view: false,
    };
    Ok((rewritten, schema, binder.plan))
}

pub(crate) fn payload(value: &Cell) -> usize {
    match value {
        Cell::Binary(value) => value.len(),
        Cell::Text(v)
        | Cell::Decimal(v)
        | Cell::Json(v)
        | Cell::Date(v)
        | Cell::DateTime(v)
        | Cell::Timestamp(v) => v.len(),
        _ => 0,
    }
}
fn charge(bytes: &mut usize, amount: usize) -> Result<()> {
    *bytes = bytes.saturating_add(amount);
    if *bytes > MAX_RESULT {
        return Err(Error::resource("group/DISTINCT state exceeds 4 MiB"));
    }
    Ok(())
}

pub(crate) fn numeric_add(kind: &Kind, slot: &Cell, value: &Cell) -> Result<Cell> {
    let overflow = || Error::new(1264, "22003", "numeric aggregate overflow");
    match kind {
        Kind::Int | Kind::Int8 | Kind::Int16 | Kind::Int24 | Kind::Int32 => {
            let current = match slot {
                Cell::Null => 0,
                Cell::Int(v) => *v,
                _ => return Err(bad("invalid signed aggregate state")),
            };
            let Cell::Int(value) = value else {
                return Err(bad("invalid signed aggregate input"));
            };
            Ok(Cell::Int(current.checked_add(*value).ok_or_else(overflow)?))
        }
        Kind::Uint8 | Kind::Uint16 | Kind::Uint24 | Kind::Uint32 | Kind::Uint64 => {
            let current = match slot {
                Cell::Null => 0,
                Cell::UInt(v) => *v,
                _ => return Err(bad("invalid unsigned aggregate state")),
            };
            let value = match value {
                Cell::UInt(value) => *value,
                Cell::Int(value) => {
                    u64::try_from(*value).map_err(|_| bad("invalid unsigned aggregate input"))?
                }
                _ => return Err(bad("invalid unsigned aggregate input")),
            };
            Ok(Cell::UInt(current.checked_add(value).ok_or_else(overflow)?))
        }
        Kind::Float | Kind::Float32 => {
            let current = match slot {
                Cell::Null => 0.0,
                Cell::Float(v) => *v,
                _ => return Err(bad("invalid floating aggregate state")),
            };
            let Cell::Float(value) = value else {
                return Err(bad("invalid floating aggregate input"));
            };
            let sum = current + value;
            if !sum.is_finite() {
                return Err(overflow());
            }
            Ok(Cell::Float(sum))
        }
        Kind::Decimal(precision, scale) => {
            let current = match slot {
                Cell::Null => "0",
                Cell::Decimal(v) => v,
                _ => return Err(bad("invalid DECIMAL aggregate state")),
            };
            let Cell::Decimal(value) = value else {
                return Err(bad("invalid DECIMAL aggregate input"));
            };
            crate::decimal::aggregate_add(
                current,
                value,
                if *precision <= 38 { 38 } else { 65 },
                *scale,
            )
        }
        _ => Err(bad("invalid numeric aggregate kind")),
    }
}

pub(crate) fn finish_avg_cell(kind: &Kind, value: &Cell, count: i64) -> Result<Cell> {
    finish_avg(kind, value, count)
}

fn finish_avg(kind: &Kind, value: &Cell, count: i64) -> Result<Cell> {
    if count == 0 {
        return Ok(Cell::Null);
    }
    Ok(match value {
        Cell::Int(v) => Cell::Float(*v as f64 / count as f64),
        Cell::UInt(v) => Cell::Float(*v as f64 / count as f64),
        Cell::Float(v) => Cell::Float(*v / count as f64),
        Cell::Decimal(v) => {
            let Kind::Decimal(precision, scale) = numeric_result(Operation::Avg, kind) else {
                unreachable!()
            };
            crate::decimal::aggregate_avg(v, count, precision, scale)?
        }
        _ => return Err(bad("invalid AVG state")),
    })
}

enum PartialPrefix {
    Signed {
        sum: i128,
        minimum: i128,
        maximum: i128,
    },
    Decimal(crate::decimal::DecimalPrefix),
}

impl PartialPrefix {
    fn new(kind: &Kind, value: &crate::expr::CompiledValue) -> Result<Self> {
        use crate::expr::CompiledValue;
        match (kind, value) {
            (
                Kind::Int | Kind::Int8 | Kind::Int16 | Kind::Int24 | Kind::Int32,
                CompiledValue::Cell(Cell::Int(value)),
            ) => {
                let value = i128::from(*value);
                Ok(Self::Signed {
                    sum: value,
                    minimum: value,
                    maximum: value,
                })
            }
            (Kind::Decimal(_, scale), CompiledValue::Decimal(value)) => Ok(Self::Decimal(
                crate::decimal::DecimalPrefix::new_fixed(*value, *scale)?,
            )),
            (Kind::Decimal(_, scale), CompiledValue::Cell(Cell::Decimal(value))) => Ok(
                Self::Decimal(crate::decimal::DecimalPrefix::new(value, *scale)?),
            ),
            _ => Err(bad("invalid partial aggregate input")),
        }
    }

    fn add(&mut self, value: &crate::expr::CompiledValue) -> Result<()> {
        use crate::expr::CompiledValue;
        match (self, value) {
            (
                Self::Signed {
                    sum,
                    minimum,
                    maximum,
                },
                CompiledValue::Cell(Cell::Int(value)),
            ) => {
                *sum = sum
                    .checked_add(i128::from(*value))
                    .ok_or_else(|| Error::new(1264, "22003", "numeric aggregate overflow"))?;
                *minimum = (*minimum).min(*sum);
                *maximum = (*maximum).max(*sum);
                Ok(())
            }
            (Self::Decimal(prefix), CompiledValue::Decimal(value)) => prefix.add_fixed(*value),
            (Self::Decimal(prefix), CompiledValue::Cell(Cell::Decimal(value))) => prefix.add(value),
            _ => Err(bad("invalid partial aggregate input")),
        }
    }

    fn cells(&self) -> (Cell, Cell, Cell) {
        match self {
            Self::Signed {
                sum,
                minimum,
                maximum,
            } => (
                Cell::Decimal(sum.to_string()),
                Cell::Decimal(minimum.to_string()),
                Cell::Decimal(maximum.to_string()),
            ),
            Self::Decimal(prefix) => prefix.cells(),
        }
    }

    fn payload(&self) -> usize {
        match self {
            Self::Signed { .. } => 0,
            Self::Decimal(prefix) => prefix.payload(),
        }
    }
}

fn signed_partial_state(value: &Cell) -> Result<i128> {
    match value {
        Cell::Int(value) => Ok(i128::from(*value)),
        Cell::Decimal(value) => value
            .parse()
            .map_err(|_| bad("invalid signed external aggregate state")),
        _ => Err(bad("invalid signed external aggregate state")),
    }
}

fn merge_signed_partial(base: &Cell, sum: &Cell, minimum: &Cell, maximum: &Cell) -> Result<Cell> {
    let base = if *base == Cell::Null {
        0
    } else {
        signed_partial_state(base)?
    };
    let sum = signed_partial_state(sum)?;
    let minimum = signed_partial_state(minimum)?;
    let maximum = signed_partial_state(maximum)?;
    if minimum > maximum {
        return Err(bad("invalid signed external aggregate prefix"));
    }
    let overflow = || Error::new(1264, "22003", "numeric aggregate overflow");
    let lower = base.checked_add(minimum).ok_or_else(overflow)?;
    let upper = base.checked_add(maximum).ok_or_else(overflow)?;
    let result = base.checked_add(sum).ok_or_else(overflow)?;
    if [lower, upper, result]
        .into_iter()
        .any(|value| value < i128::from(i64::MIN) || value > i128::from(i64::MAX))
    {
        return Err(overflow());
    }
    Ok(Cell::Int(result as i64))
}

fn decimal_partial_state(value: &Cell) -> Result<&str> {
    match value {
        Cell::Decimal(value) => Ok(value),
        _ => Err(bad("invalid DECIMAL external aggregate state")),
    }
}

struct Group {
    keys: Row,
    values: Row,
    counts: Vec<i64>,
    seen: Vec<BTreeSet<Vec<Key>>>,
    prefixes: Option<Vec<Option<PartialPrefix>>>,
    moments: Option<Vec<Moments>>,
    medians: Vec<Median>,
}

// Independent block states and the accumulated state each have explicit
// limits. The deliberately conservative charge covers vector/hash capacities,
// keys, counts and the normal Group state needed when producing results.
pub(crate) struct ParallelCountGroups {
    groups: Vec<(Row, Vec<i64>)>,
    indices: HashMap<Vec<Key>, usize>,
    used: usize,
    limit: usize,
    counts: usize,
}

impl ParallelCountGroups {
    pub(crate) fn new(counts: usize, limit: usize) -> Self {
        Self {
            groups: Vec::new(),
            indices: HashMap::new(),
            used: 0,
            limit,
            counts,
        }
    }

    fn add(&mut self, keys: Row, counts: &[i64]) -> Result<()> {
        let index_key = keys.iter().map(key).collect::<Result<Vec<_>>>()?;
        let id = if let Some(&id) = self.indices.get(&index_key) {
            id
        } else {
            let charge = 1024usize.saturating_add(self.counts.saturating_mul(512));
            self.used = self.used.saturating_add(charge);
            if self.used > self.limit {
                return Err(Error::resource("parallel group budget exceeded"));
            }
            let id = self.groups.len();
            self.indices.insert(index_key, id);
            self.groups.push((keys, vec![0; self.counts]));
            id
        };
        for (value, add) in self.groups[id].1.iter_mut().zip(counts) {
            *value = value
                .checked_add(*add)
                .ok_or_else(|| bad("COUNT overflow"))?;
        }
        Ok(())
    }

    pub(crate) fn add_row(
        &mut self,
        row: crate::batch::RowRef<'_>,
        groups: &[usize],
        columns: &[Option<usize>],
    ) -> Result<()> {
        let keys = groups
            .iter()
            .map(|&column| row.value(column).map(|value| value.into_cell()))
            .collect::<Result<Row>>()?;
        // Admission only accepts integer columns. Reject unexpected stored types
        // and retry through the ordinary path instead of changing equality.
        if keys
            .iter()
            .any(|value| !matches!(value, Cell::Null | Cell::Int(_) | Cell::UInt(_)))
        {
            return Err(Error::resource("unsupported parallel group key"));
        }
        let counts = columns
            .iter()
            .map(|column| match column {
                None => Ok(1),
                Some(column) => Ok(i64::from(!matches!(
                    row.value(*column)?,
                    crate::batch::BatchValue::Null
                ))),
            })
            .collect::<Result<Vec<_>>>()?;
        self.add(keys, &counts)
    }

    pub(crate) fn merge(&mut self, other: Self) -> Result<()> {
        for (keys, counts) in other.groups {
            self.add(keys, &counts)?;
        }
        Ok(())
    }
}

// Block-local prefix states use the same reducer as external aggregation.
pub(crate) struct ParallelAggregates {
    groups: Vec<Group>,
    indices: HashMap<Vec<Key>, usize>,
    borrowed_indices: HashMap<u64, Vec<usize>>,
    hash_state: std::collections::hash_map::RandomState,
    used: usize,
    limit: usize,
}

fn parallel_key_hash(
    row: crate::batch::RowRef<'_>,
    columns: &[usize],
    state: &std::collections::hash_map::RandomState,
) -> Result<u64> {
    fn hash_value(value: crate::batch::BatchValue<'_>, hasher: &mut impl Hasher) -> Result<()> {
        use crate::batch::BatchValue;
        match value {
            BatchValue::Null => 0u8.hash(hasher),
            BatchValue::Int(v) => {
                1u8.hash(hasher);
                v.hash(hasher);
            }
            BatchValue::UInt(v) => {
                2u8.hash(hasher);
                v.hash(hasher);
            }
            BatchValue::Text(v) => {
                3u8.hash(hasher);
                v.hash(hasher);
            }
            BatchValue::Date(v) => {
                4u8.hash(hasher);
                if let Some(days) = crate::batch::canonical_date_days(v) {
                    0u8.hash(hasher);
                    days.hash(hasher);
                } else {
                    1u8.hash(hasher);
                    v.hash(hasher);
                }
            }
            BatchValue::DateDays(days) => {
                4u8.hash(hasher);
                0u8.hash(hasher);
                days.hash(hasher);
            }
            BatchValue::Cell(
                cell @ (Cell::Null | Cell::Int(_) | Cell::UInt(_) | Cell::Text(_) | Cell::Date(_)),
            ) => {
                hash_value(BatchValue::from_cell(cell), hasher)?;
            }
            _ => return Err(Error::resource("unsupported parallel group key")),
        }
        Ok(())
    }
    let mut hasher = state.build_hasher();
    for &column in columns {
        hash_value(row.value(column)?, &mut hasher)?;
    }
    Ok(hasher.finish())
}

pub(crate) struct ParallelAggregateInput {
    pub groups: Vec<usize>,
    pub columns: Vec<Option<usize>>,
    pub projection: Vec<usize>,
    integers: Vec<Option<ParallelIntegerExpr>>,
    mixed: Vec<Option<ParallelMixedExpr>>,
}

pub(crate) fn parallel_has_variable(expr: &Expr) -> bool {
    struct Variables;
    impl Visitor for Variables {
        type Break = ();
        fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
            if matches!(expr, Expr::Identifier(name) if name.quote_style.is_none() && name.value.starts_with('@'))
            {
                return ControlFlow::Break(());
            }
            ControlFlow::Continue(())
        }
    }
    expr.visit(&mut Variables).is_break()
}

enum ParallelIntegerExpr {
    Column(usize),
    Constant(i64),
    Binary(Box<Self>, BinaryOperator, Box<Self>),
}

impl ParallelIntegerExpr {
    fn compile(
        expr: &Expr,
        schema: &Schema,
        context: EvalContext<'_>,
        projection: &mut Vec<usize>,
    ) -> Option<Self> {
        if crate::scalar_math::constant(expr) {
            return match eval(expr, None, &[], context).ok()? {
                Cell::Int(value) => Some(Self::Constant(value)),
                _ => None,
            };
        }
        match crate::bind::unparenthesized(expr) {
            Expr::Identifier(name) => {
                let column = crate::schema::field_index(schema, &name.value).ok()?;
                if !matches!(
                    schema.fields[column].kind,
                    Kind::Int | Kind::Int8 | Kind::Int16 | Kind::Int24 | Kind::Int32
                ) {
                    return None;
                }
                projection.push(column);
                Some(Self::Column(column))
            }
            Expr::Value(Value::Number(number, _)) => number.parse().ok().map(Self::Constant),
            Expr::BinaryOp { left, op, right }
                if matches!(
                    op,
                    BinaryOperator::Plus | BinaryOperator::Minus | BinaryOperator::Multiply
                ) =>
            {
                Some(Self::Binary(
                    Box::new(Self::compile(left, schema, context, projection)?),
                    op.clone(),
                    Box::new(Self::compile(right, schema, context, projection)?),
                ))
            }
            _ => None,
        }
    }

    fn eval(&self, row: crate::batch::RowRef<'_>) -> Option<Option<i64>> {
        match self {
            Self::Column(column) => match row.value(*column).ok()? {
                crate::batch::BatchValue::Null => Some(None),
                crate::batch::BatchValue::Int(value) => Some(Some(value)),
                _ => None,
            },
            Self::Constant(value) => Some(Some(*value)),
            Self::Binary(left, op, right) => {
                let left = left.eval(row)?;
                let right = right.eval(row)?;
                match (left, right) {
                    (Some(left), Some(right)) => match op {
                        BinaryOperator::Plus => left.checked_add(right),
                        BinaryOperator::Minus => left.checked_sub(right),
                        BinaryOperator::Multiply => left.checked_mul(right),
                        _ => unreachable!(),
                    }
                    .map(Some),
                    _ => Some(None),
                }
            }
        }
    }
}

enum ParallelMixedExpr {
    Integer(ParallelIntegerExpr),
    Fixed(crate::expr::CompiledExpr),
    Decimal {
        left: Box<Self>,
        right: Box<Self>,
        op: BinaryOperator,
        plan: crate::decimal::ArithmeticPlan,
    },
}

impl ParallelMixedExpr {
    fn compile(
        expr: &Expr,
        schema: &Schema,
        context: EvalContext<'_>,
        projection: &mut Vec<usize>,
    ) -> Option<Self> {
        fn integer_tree(expr: &Expr) -> bool {
            match expr {
                Expr::Nested(inner) => integer_tree(inner),
                Expr::Value(Value::Number(value, _)) => !value.contains(['.', 'e', 'E']),
                Expr::UnaryOp {
                    op: UnaryOperator::Plus | UnaryOperator::Minus,
                    expr,
                } => integer_tree(expr),
                Expr::BinaryOp {
                    left,
                    op: BinaryOperator::Plus | BinaryOperator::Minus | BinaryOperator::Multiply,
                    right,
                } => integer_tree(left) && integer_tree(right),
                _ => false,
            }
        }
        struct InvalidInteger<'a>(EvalContext<'a>);
        impl Visitor for InvalidInteger<'_> {
            type Break = ();
            fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
                if !matches!(expr, Expr::Value(_))
                    && integer_tree(expr)
                    && !matches!(eval(expr, None, &[], self.0), Ok(Cell::Int(_)))
                {
                    return ControlFlow::Break(());
                }
                ControlFlow::Continue(())
            }
        }
        if expr.visit(&mut InvalidInteger(context)).is_break() {
            return None;
        }
        if let Some(integer) = ParallelIntegerExpr::compile(expr, schema, context, projection) {
            return Some(Self::Integer(integer));
        }
        if let Some(compiled) = crate::expr::CompiledExpr::compile(expr, Some(schema), context)
            && parallel_fixed_columns(&compiled, schema, projection)
        {
            return Some(Self::Fixed(compiled));
        }
        let Expr::BinaryOp { left, op, right } = crate::bind::unparenthesized(expr) else {
            return None;
        };
        if !matches!(
            op,
            BinaryOperator::Plus | BinaryOperator::Minus | BinaryOperator::Multiply
        ) {
            return None;
        }
        let left_kind = crate::string_functions::numeric_kind(
            left,
            &validate_expr_in(left, Some(schema), context).ok()?,
        )
        .ok()?;
        let right_kind = crate::string_functions::numeric_kind(
            right,
            &validate_expr_in(right, Some(schema), context).ok()?,
        )
        .ok()?;
        let plan =
            crate::decimal::arithmetic_plan(op, left, &left_kind, right, &right_kind).ok()??;
        if !matches!(plan.result(), Kind::Decimal(1..=38, _)) {
            return None;
        }
        let operand = |expr: &Expr, projection: &mut Vec<usize>| {
            if let Some(value) = crate::decimal::arithmetic_literal_value(expr).ok()? {
                let fixed = crate::decimal::FixedDecimal::from_cell(&value);
                return Some(Self::Fixed(crate::expr::CompiledExpr::Constant {
                    value,
                    fixed,
                }));
            }
            Self::compile(expr, schema, context, projection)
        };
        Some(Self::Decimal {
            left: Box::new(operand(left, projection)?),
            right: Box::new(operand(right, projection)?),
            op: op.clone(),
            plan,
        })
    }

    fn eval(&self, row: crate::batch::RowRef<'_>) -> Option<Option<crate::decimal::FixedDecimal>> {
        match self {
            Self::Integer(expr) => {
                Some(expr.eval(row)?.map(|value| crate::decimal::FixedDecimal {
                    coefficient: i128::from(value),
                    scale: 0,
                }))
            }
            Self::Fixed(expr) => parallel_fixed_value(expr, row),
            Self::Decimal {
                left,
                right,
                op,
                plan,
            } => {
                let left = left.eval(row)?;
                let right = right.eval(row)?;
                match (left, right) {
                    (Some(left), Some(right)) => {
                        crate::decimal::fixed_compiled_arithmetic(op, left, right, plan).map(Some)
                    }
                    _ => Some(None),
                }
            }
        }
    }
}

// Only admit expressions for which every operation uses the same fixed
// arithmetic plan as the ordinary evaluator. A failed fixed operation is
// replayed by the sequential owner, which reports any semantic error.
fn parallel_fixed_columns(
    expr: &crate::expr::CompiledExpr,
    schema: &Schema,
    projection: &mut Vec<usize>,
) -> bool {
    use crate::expr::CompiledExpr;
    match expr {
        CompiledExpr::Column(index) => {
            let Some(field) = schema.fields.get(*index) else {
                return false;
            };
            if !field.kind.is_integer() && !matches!(field.kind, Kind::Decimal(1..=38, _)) {
                return false;
            }
            projection.push(*index);
            true
        }
        CompiledExpr::Remainder(_) => false,
        CompiledExpr::Constant { value, fixed } => matches!(value, Cell::Null) || fixed.is_some(),
        CompiledExpr::Decimal {
            left,
            right,
            op,
            plan,
            ..
        } => {
            matches!(
                op,
                BinaryOperator::Plus | BinaryOperator::Minus | BinaryOperator::Multiply
            ) && matches!(plan.result(), Kind::Decimal(1..=38, _))
                && parallel_fixed_columns(left, schema, projection)
                && parallel_fixed_columns(right, schema, projection)
        }
    }
}

fn parallel_fixed_value(
    expr: &crate::expr::CompiledExpr,
    row: crate::batch::RowRef<'_>,
) -> Option<Option<crate::decimal::FixedDecimal>> {
    use crate::expr::CompiledExpr;
    match expr {
        CompiledExpr::Column(index) => {
            let value = row.value(*index).ok()?;
            if value.is_null() {
                Some(None)
            } else {
                value.fixed().map(Some)
            }
        }
        CompiledExpr::Constant {
            value: Cell::Null, ..
        } => Some(None),
        CompiledExpr::Remainder(_) => None,
        CompiledExpr::Constant { fixed, .. } => fixed.map(Some),
        CompiledExpr::Decimal {
            left,
            right,
            op,
            plan,
            ..
        } => {
            // Evaluate both operands even if one is NULL, matching eval_batch.
            let left = parallel_fixed_value(left, row)?;
            let right = parallel_fixed_value(right, row)?;
            match (left, right) {
                (Some(left), Some(right)) => {
                    crate::decimal::fixed_compiled_arithmetic(op, left, right, plan).map(Some)
                }
                _ => Some(None),
            }
        }
    }
}

fn parallel_group_charge(keys: &[Cell], aggregates: usize) -> usize {
    1024usize
        .saturating_add(aggregates.saturating_mul(512))
        .saturating_add(keys.len().saturating_mul(256))
        // Two retained copies plus temporary keys and records during merge.
        .saturating_add(
            keys.iter()
                .fold(0usize, |total, value| total.saturating_add(payload(value)))
                .saturating_mul(4),
        )
}

impl ParallelAggregates {
    pub(crate) fn new(limit: usize) -> Self {
        Self {
            groups: Vec::new(),
            indices: HashMap::new(),
            borrowed_indices: HashMap::new(),
            hash_state: std::collections::hash_map::RandomState::new(),
            used: 0,
            limit,
        }
    }

    pub(crate) fn add_row(
        &mut self,
        plan: &Plan,
        input: &ParallelAggregateInput,
        row: crate::batch::RowRef<'_>,
    ) -> Result<()> {
        let hash = parallel_key_hash(row, &input.groups, &self.hash_state)?;
        let mut existing = None;
        if let Some(candidates) = self.borrowed_indices.get(&hash) {
            for &id in candidates {
                let mut equal = true;
                for (&column, key) in input.groups.iter().zip(&self.groups[id].keys) {
                    if !row.equals_cell(column, Some(key))? {
                        equal = false;
                        break;
                    }
                }
                if equal {
                    existing = Some(id);
                    break;
                }
            }
        }
        let id = if let Some(id) = existing {
            id
        } else {
            // Reserve the worst-case new group before materializing either key copy.
            let mut key_payload = 0usize;
            for &column in &input.groups {
                use crate::batch::BatchValue;
                let size = match row.value(column)? {
                    BatchValue::Null | BatchValue::Int(_) | BatchValue::UInt(_) => 0,
                    BatchValue::Text(value) | BatchValue::Date(value) => value.len(),
                    BatchValue::DateDays(_) => 10,
                    BatchValue::Cell(
                        value @ (Cell::Null
                        | Cell::Int(_)
                        | Cell::UInt(_)
                        | Cell::Text(_)
                        | Cell::Date(_)),
                    ) => payload(value),
                    _ => return Err(Error::resource("unsupported parallel group key")),
                };
                key_payload = key_payload.saturating_add(size);
            }
            let reserve = 1024usize
                .saturating_add(plan.aggregates.len().saturating_mul(512))
                .saturating_add(input.groups.len().saturating_mul(256))
                .saturating_add(key_payload.saturating_mul(4));
            if self.used.saturating_add(reserve) > self.limit {
                return Err(Error::resource("parallel aggregate budget exceeded"));
            }
            let keys = input
                .groups
                .iter()
                .map(|&i| row.value(i).map(|v| v.into_cell()))
                .collect::<Result<Row>>()?;
            if keys.iter().any(|v| {
                !matches!(
                    v,
                    Cell::Null | Cell::Int(_) | Cell::UInt(_) | Cell::Text(_) | Cell::Date(_)
                )
            }) {
                return Err(Error::resource("unsupported parallel group key"));
            }
            let index_key = keys
                .iter()
                .map(|value| match value {
                    Cell::Date(text) => match crate::batch::canonical_date_days(text) {
                        Some(days) => Ok(Key::DateDays(days)),
                        None => key(value),
                    },
                    _ => key(value),
                })
                .collect::<Result<Vec<_>>>()?;
            self.used = self
                .used
                .saturating_add(parallel_group_charge(&keys, plan.aggregates.len()));
            if self.used > self.limit {
                return Err(Error::resource("parallel aggregate budget exceeded"));
            }
            let id = self.groups.len();
            let mut bytes = 0;
            self.groups.push(plan.group_partial(keys, &mut bytes)?);
            self.indices.insert(index_key, id);
            self.borrowed_indices.entry(hash).or_default().push(id);
            id
        };
        let group = &mut self.groups[id];
        let mut bytes = 0;
        for (index, column) in input.columns.iter().enumerate() {
            let value = if let Some(column) = column {
                let value = row.value(*column)?;
                match value {
                    crate::batch::BatchValue::Decimal(value) => {
                        crate::expr::CompiledValue::Decimal(value)
                    }
                    value => value.into_cell().into(),
                }
            } else if plan.aggregates[index].argument.is_none() {
                Cell::Int(1).into()
            } else if let Some(expr) = &input.integers[index] {
                match expr.eval(row).ok_or_else(|| {
                    Error::resource("parallel integer requires sequential evaluation")
                })? {
                    Some(value) => Cell::Int(value).into(),
                    None => Cell::Null.into(),
                }
            } else if let Some(expr) = &input.mixed[index] {
                match expr.eval(row).ok_or_else(|| {
                    Error::resource("parallel decimal requires sequential evaluation")
                })? {
                    Some(value) => crate::expr::CompiledValue::Decimal(value),
                    None => Cell::Null.into(),
                }
            } else {
                let Some(expr) = &plan.aggregates[index].compiled else {
                    return Err(Error::resource("unsupported parallel expression"));
                };
                match parallel_fixed_value(expr, row).ok_or_else(|| {
                    Error::resource("parallel decimal requires sequential evaluation")
                })? {
                    Some(value) => crate::expr::CompiledValue::Decimal(value),
                    None => Cell::Null.into(),
                }
            };
            plan.add_value(group, index, value, &mut bytes)?;
        }
        self.used = self.used.saturating_add(bytes);
        if self.used > self.limit {
            return Err(Error::resource("parallel aggregate budget exceeded"));
        }
        Ok(())
    }

    pub(crate) fn validate_partial(
        &self,
        plan: &Plan,
        mut checkpoint: impl FnMut() -> Result<()>,
    ) -> Result<()> {
        for group in &self.groups {
            checkpoint()?;
            if let Some(prefixes) = &group.prefixes {
                for (index, prefix) in prefixes.iter().enumerate() {
                    let Some(prefix) = prefix else {
                        continue;
                    };
                    let (sum, minimum, maximum) = prefix.cells();
                    match prefix {
                        PartialPrefix::Signed { .. } => {
                            merge_signed_partial(&Cell::Null, &sum, &minimum, &maximum)?;
                        }
                        PartialPrefix::Decimal(_) => {
                            let Kind::Decimal(precision, scale) =
                                plan.aggregates[index].argument_kind.as_ref().unwrap()
                            else {
                                unreachable!()
                            };
                            crate::decimal::aggregate_merge(
                                "0",
                                decimal_partial_state(&sum)?,
                                decimal_partial_state(&minimum)?,
                                decimal_partial_state(&maximum)?,
                                if *precision <= 38 { 38 } else { 65 },
                                *scale,
                            )?;
                        }
                    }
                }
            }
        }
        Ok(())
    }

    pub(crate) fn merge(&mut self, plan: &Plan, other: Self) -> Result<()> {
        let mut keys_by_id: Vec<_> = (0..other.groups.len()).map(|_| None).collect();
        for (keys, id) in other.indices {
            keys_by_id[id] = Some(keys);
        }
        for (group, keys) in other.groups.into_iter().zip(keys_by_id) {
            let record = plan.parallel_record(group, keys.expect("indexed parallel group"))?;
            let id = if let Some(&id) = self.indices.get(&record.keys) {
                id
            } else {
                self.used = self
                    .used
                    .saturating_add(parallel_group_charge(&record.values, plan.aggregates.len()));
                if self.used > self.limit {
                    return Err(Error::resource("parallel aggregate budget exceeded"));
                }
                let id = self.groups.len();
                let mut bytes = 0;
                let mut group = plan.group(record.values, &mut bytes)?;
                bytes = 0;
                plan.merge_partial(&mut group, &record.row, &mut bytes)?;
                self.used = self.used.saturating_add(bytes);
                if self.used > self.limit {
                    return Err(Error::resource("parallel aggregate budget exceeded"));
                }
                self.groups.push(group);
                let columns: Vec<_> = (0..self.groups[id].keys.len()).collect();
                let hash = parallel_key_hash(
                    crate::batch::RowRef::Cells(&self.groups[id].keys),
                    &columns,
                    &self.hash_state,
                )?;
                self.borrowed_indices.entry(hash).or_default().push(id);
                self.indices.insert(record.keys, id);
                continue;
            };
            // The global state contains ordinary accumulators; the partial row
            // carries the prefix bounds needed to detect intermediate overflow.
            let old_payload = self.groups[id].values.iter().map(payload).sum::<usize>();
            let mut bytes = 0;
            plan.merge_partial(&mut self.groups[id], &record.row, &mut bytes)?;
            let new_payload = self.groups[id].values.iter().map(payload).sum::<usize>();
            self.used = self
                .used
                .saturating_sub(old_payload)
                .saturating_add(new_payload);
            if self.used > self.limit {
                return Err(Error::resource("parallel aggregate budget exceeded"));
            }
        }
        Ok(())
    }
}

pub(crate) struct CountGroupReducer<'a> {
    pub groups: &'a [usize],
    pub columns: &'a [Option<usize>],
}

impl crate::storage::ParallelBlockReducer for CountGroupReducer<'_> {
    type State = ParallelCountGroups;
    fn new_state(&self, budget: usize) -> Self::State {
        ParallelCountGroups::new(self.columns.len(), budget)
    }
    fn add_row(&self, state: &mut Self::State, row: crate::batch::RowRef<'_>) -> Result<()> {
        state.add_row(row, self.groups, self.columns)
    }
    fn validate(&self, _: &Self::State, _: &mut dyn FnMut() -> Result<()>) -> Result<()> {
        Ok(())
    }
    fn merge(&self, state: &mut Self::State, partial: Self::State) -> Result<()> {
        state.merge(partial)
    }
}

pub(crate) struct AggregateReducer<'a> {
    pub plan: &'a Plan,
    pub input: &'a ParallelAggregateInput,
}

impl crate::storage::ParallelBlockReducer for AggregateReducer<'_> {
    type State = ParallelAggregates;
    fn new_state(&self, budget: usize) -> Self::State {
        ParallelAggregates::new(budget)
    }
    fn add_row(&self, state: &mut Self::State, row: crate::batch::RowRef<'_>) -> Result<()> {
        state.add_row(self.plan, self.input, row)
    }
    fn validate(
        &self,
        state: &Self::State,
        checkpoint: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        state.validate_partial(self.plan, checkpoint)
    }
    fn merge(&self, state: &mut Self::State, partial: Self::State) -> Result<()> {
        state.merge(self.plan, partial)
    }
}

type AggregateRowVisitor<'a> = dyn FnMut(crate::batch::RowRef<'_>) -> Result<bool> + 'a;
type AggregateBatchVisitor<'a> = dyn FnMut(&crate::batch::DataBatch, &[u32]) -> Result<bool> + 'a;

pub(crate) enum GroupInput<'a> {
    Batch(&'a crate::batch::DataBatch, &'a [u32]),
    Row(&'a [Cell]),
}

fn compact_group_hash(
    row: crate::batch::BatchRow<'_>,
    columns: &[usize],
    state: &std::collections::hash_map::RandomState,
) -> Result<Option<u64>> {
    let mut hasher = state.build_hasher();
    for &column in columns {
        match row.value(column)? {
            crate::batch::BatchValue::Null => 0u8.hash(&mut hasher),
            crate::batch::BatchValue::Int(v) => {
                1u8.hash(&mut hasher);
                v.hash(&mut hasher);
            }
            crate::batch::BatchValue::UInt(v) => {
                2u8.hash(&mut hasher);
                v.hash(&mut hasher);
            }
            crate::batch::BatchValue::Time(v) => {
                3u8.hash(&mut hasher);
                v.hash(&mut hasher);
            }
            crate::batch::BatchValue::Text(v) => {
                4u8.hash(&mut hasher);
                v.hash(&mut hasher);
            }
            _ => return Ok(None),
        }
    }
    Ok(Some(hasher.finish()))
}

fn compact_group_match(
    row: crate::batch::BatchRow<'_>,
    columns: &[usize],
    candidates: &[usize],
    groups: &[Group],
) -> Result<Option<usize>> {
    for &id in candidates {
        let mut equal = true;
        for (&column, key) in columns.iter().zip(&groups[id].keys) {
            if !row.value(column)?.equals_cell(key)? {
                equal = false;
                break;
            }
        }
        if equal {
            return Ok(Some(id));
        }
    }
    Ok(None)
}

fn add_count_star_batch(
    groups: &mut [Group],
    ids: &mut [usize],
    cancel: &AtomicBool,
) -> Result<()> {
    ids.sort_unstable();
    let mut start = 0;
    while start < ids.len() {
        check_cancel(cancel)?;
        let id = ids[start];
        let mut end = start + 1;
        while end < ids.len() && ids[end] == id {
            end += 1;
        }
        let count = i64::try_from(end - start).map_err(|_| bad("COUNT overflow"))?;
        for value in &mut groups[id].values {
            let Cell::Int(value) = value else {
                unreachable!("COUNT state")
            };
            *value = value
                .checked_add(count)
                .ok_or_else(|| bad("COUNT overflow"))?;
        }
        start = end;
    }
    Ok(())
}

#[cfg(test)]
mod compact_group_tests {
    use super::*;

    #[test]
    fn compact_group_hash_compares_collision_candidates_and_nulls() {
        let schema: Schema = serde_json::from_value(serde_json::json!({
            "fields": [
                {"name":"s", "kind":"Text", "nullable":true},
                {"name":"i", "kind":"Int", "nullable":true}
            ], "primary":null
        }))
        .unwrap();
        let mut batch = crate::batch::DataBatch::new_empty(&schema, None).unwrap();
        for row in [
            vec![
                Cell::Text("long value with unicode 中文".into()),
                Cell::Int(1),
            ],
            vec![
                Cell::Text("long value with unicode 中文".into()),
                Cell::Int(1),
            ],
            vec![Cell::Null, Cell::Int(1)],
        ] {
            for (column, value) in row.iter().enumerate() {
                batch.push_projected_value(column, value).unwrap();
            }
            batch.finish_projected_row();
        }
        let make_group = |keys| Group {
            keys,
            values: Vec::new(),
            counts: Vec::new(),
            seen: Vec::new(),
            prefixes: None,
            moments: None,
            medians: Vec::new(),
        };
        let groups = vec![
            make_group(vec![Cell::Text("different".into()), Cell::Int(1)]),
            make_group(vec![
                Cell::Text("long value with unicode 中文".into()),
                Cell::Int(1),
            ]),
            make_group(vec![Cell::Null, Cell::Int(1)]),
        ];
        let columns = [0, 1];
        let state = std::collections::hash_map::RandomState::new();
        assert_eq!(
            compact_group_hash(batch.row(0), &columns, &state).unwrap(),
            compact_group_hash(batch.row(1), &columns, &state).unwrap()
        );
        assert_eq!(
            compact_group_match(batch.row(0), &columns, &[0, 1, 2], &groups).unwrap(),
            Some(1)
        );
        assert_eq!(
            compact_group_match(batch.row(2), &columns, &[0, 1, 2], &groups).unwrap(),
            Some(2)
        );
        assert_eq!(
            compact_group_match(batch.row(0), &columns, &[0, 2], &groups).unwrap(),
            None
        );
    }

    #[test]
    fn count_star_batch_uses_selected_group_lengths_and_checks_overflow() {
        let make_group = |count| Group {
            keys: Vec::new(),
            values: vec![Cell::Int(count), Cell::Int(count)],
            counts: Vec::new(),
            seen: Vec::new(),
            prefixes: None,
            moments: None,
            medians: Vec::new(),
        };
        let cancel = AtomicBool::new(false);
        let mut groups = vec![make_group(2), make_group(4)];
        add_count_star_batch(&mut groups, &mut [1, 0, 1, 1], &cancel).unwrap();
        assert_eq!(groups[0].values, [Cell::Int(3), Cell::Int(3)]);
        assert_eq!(groups[1].values, [Cell::Int(7), Cell::Int(7)]);
        groups[0].values[0] = Cell::Int(i64::MAX);
        assert!(add_count_star_batch(&mut groups, &mut [0], &cancel).is_err());
    }
}

#[cfg(test)]
thread_local! {
    pub(crate) static GROUP_BATCH_TRACE: std::cell::Cell<(usize, usize)> = const { std::cell::Cell::new((0, 0)) };
    pub(crate) static FIXED_DECIMAL_BATCH_TRACE: std::cell::Cell<(usize, usize)> = const { std::cell::Cell::new((0, 0)) };
    pub(crate) static GROUP_BATCH_FALLBACK_TRACE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn eval_input(
    row: crate::batch::RowRef<'_>,
    expr: &Expr,
    source: Option<&Schema>,
    context: EvalContext<'_>,
) -> Result<Cell> {
    match row {
        crate::batch::RowRef::Cells(row) => eval(expr, source, row, context),
        crate::batch::RowRef::Batch(_) => {
            let Expr::Identifier(name) = crate::bind::unparenthesized(expr) else {
                return Err(bad("batch aggregate requires a compiled expression"));
            };
            let index = source
                .and_then(|schema| crate::schema::field_index(schema, &name.value).ok())
                .ok_or_else(|| bad("invalid batch aggregate column"))?;
            Ok(row.value(index)?.into_cell())
        }
    }
}

impl Plan {
    // The accumulator uses checked arithmetic. Signed and decimal sums can
    // overflow at an intermediate step depending on row order, even if their
    // mathematical final sum fits. Floating sums are order-sensitive too.
    pub(crate) fn join_direction_reorderable(&self) -> bool {
        fn stable_input(expr: &Expr) -> bool {
            match expr {
                Expr::Identifier(_) | Expr::Value(_) => true,
                Expr::Nested(inner) | Expr::Cast { expr: inner, .. } => stable_input(inner),
                _ => false,
            }
        }
        self.groups.iter().all(stable_input)
            && self.aggregates.iter().all(|aggregate| {
                aggregate.argument.as_ref().is_none_or(stable_input)
                    && match aggregate.operation {
                        Operation::Count => true,
                        Operation::Min | Operation::Max => matches!(
                            aggregate.argument_kind,
                            Some(
                                Kind::Int
                                    | Kind::Int8
                                    | Kind::Int16
                                    | Kind::Int24
                                    | Kind::Int32
                                    | Kind::Uint8
                                    | Kind::Uint16
                                    | Kind::Uint24
                                    | Kind::Uint32
                                    | Kind::Uint64
                                    | Kind::Date
                            )
                        ),
                        Operation::Sum => matches!(
                            aggregate.argument_kind,
                            Some(
                                Kind::Uint8
                                    | Kind::Uint16
                                    | Kind::Uint24
                                    | Kind::Uint32
                                    | Kind::Uint64
                            )
                        ),
                        Operation::Avg
                        | Operation::Concat
                        | Operation::Any
                        | Operation::Bitwise(_)
                        | Operation::Median
                        | Operation::Statistic(_) => false,
                    }
            })
    }
    fn group(&self, keys: Row, bytes: &mut usize) -> Result<Group> {
        // Charge tree nodes and cell/set headers conservatively, plus text payloads.
        charge(
            bytes,
            256 + keys.len() * 128
                + self.aggregates.len() * 256
                + keys.iter().map(payload).sum::<usize>() * 2,
        )?;
        Ok(Group {
            keys,
            values: self
                .aggregates
                .iter()
                .map(|a| {
                    if matches!(a.operation, Operation::Count) {
                        Cell::Int(0)
                    } else {
                        Cell::Null
                    }
                })
                .collect(),
            counts: vec![0; self.aggregates.len()],
            seen: self.aggregates.iter().map(|_| BTreeSet::new()).collect(),
            prefixes: None,
            medians: if self
                .aggregates
                .iter()
                .any(|a| matches!(a.operation, Operation::Median))
            {
                self.aggregates
                    .iter()
                    .map(|a| Median::new(a.argument_kind.as_ref()))
                    .collect()
            } else {
                Vec::new()
            },
            moments: self
                .aggregates
                .iter()
                .any(|a| matches!(a.operation, Operation::Statistic(_)))
                .then(|| vec![Moments::default(); self.aggregates.len()]),
        })
    }
    fn group_partial(&self, keys: Row, bytes: &mut usize) -> Result<Group> {
        let mut group = self.group(keys, bytes)?;
        group.prefixes = Some(
            std::iter::repeat_with(|| None)
                .take(self.aggregates.len())
                .collect(),
        );
        Ok(group)
    }
    pub(crate) fn parallel_aggregate_input(
        &self,
        schema: &Schema,
        allow_count_only: bool,
        context: EvalContext<'_>,
    ) -> Option<ParallelAggregateInput> {
        if self.groups.len() > 8 || self.aggregates.is_empty() || self.aggregates.len() > 64 {
            return None;
        }
        if self.groups.iter().any(parallel_has_variable)
            || self.aggregates.iter().any(|aggregate| {
                aggregate
                    .argument
                    .as_ref()
                    .is_some_and(parallel_has_variable)
            })
        {
            return None;
        }
        let groups = self
            .groups
            .iter()
            .map(|expr| {
                let Expr::Identifier(name) = crate::bind::unparenthesized(expr) else {
                    return None;
                };
                let column = crate::schema::field_index(schema, &name.value).ok()?;
                let kind = &schema.fields[column].kind;
                (kind.is_integer() || kind.is_text() || matches!(kind, Kind::Date))
                    .then_some(column)
            })
            .collect::<Option<Vec<_>>>()?;
        let mut projection = groups.clone();
        let mut integers = Vec::with_capacity(self.aggregates.len());
        let mut mixed = Vec::with_capacity(self.aggregates.len());
        let columns = self
            .aggregates
            .iter()
            .map(|a| {
                integers.push(None);
                mixed.push(None);
                if a.distinct || a.constant.is_some() {
                    return None;
                }
                match a.operation {
                    Operation::Count if a.argument.is_none() => Some(None),
                    Operation::Count
                    | Operation::Sum
                    | Operation::Avg
                    | Operation::Min
                    | Operation::Max => {
                        if !matches!(a.operation, Operation::Count)
                            && !matches!(
                                a.argument_kind,
                                Some(
                                    Kind::Int
                                        | Kind::Int8
                                        | Kind::Int16
                                        | Kind::Int24
                                        | Kind::Int32
                                        | Kind::Decimal(1..=38, _)
                                )
                            )
                        {
                            return None;
                        }
                        match &a.compiled {
                            Some(crate::expr::CompiledExpr::Column(i)) => {
                                projection.push(*i);
                                Some(Some(*i))
                            }
                            Some(expr @ crate::expr::CompiledExpr::Decimal { .. })
                                if parallel_fixed_columns(expr, schema, &mut projection) =>
                            {
                                Some(None)
                            }
                            None if matches!(
                                a.argument_kind,
                                Some(
                                    Kind::Int
                                        | Kind::Int8
                                        | Kind::Int16
                                        | Kind::Int24
                                        | Kind::Int32
                                )
                            ) =>
                            {
                                let expr = ParallelIntegerExpr::compile(
                                    a.argument.as_ref()?,
                                    schema,
                                    context,
                                    &mut projection,
                                )?;
                                *integers.last_mut()? = Some(expr);
                                Some(None)
                            }
                            None if matches!(a.argument_kind, Some(Kind::Decimal(1..=38, _))) => {
                                let expr = ParallelMixedExpr::compile(
                                    a.argument.as_ref()?,
                                    schema,
                                    context,
                                    &mut projection,
                                )?;
                                *mixed.last_mut()? = Some(expr);
                                Some(None)
                            }
                            _ => None,
                        }
                    }
                    _ => None,
                }
            })
            .collect::<Option<Vec<_>>>()?;
        // Leave the existing optimized COUNT-only paths untouched.
        if !allow_count_only
            && self.count_columns().is_some()
            && self
                .aggregates
                .iter()
                .all(|a| matches!(a.operation, Operation::Count))
            && (groups.is_empty()
                || (groups.len() <= 2
                    && groups
                        .iter()
                        .all(|&column| schema.fields[column].kind.is_integer())))
        {
            return None;
        }
        Some(ParallelAggregateInput {
            groups,
            columns,
            projection,
            integers,
            mixed,
        })
    }

    fn parallel_record(&self, group: Group, keys: Vec<Key>) -> Result<external::Record> {
        let Group {
            keys: values,
            values: mut row,
            counts,
            prefixes,
            ..
        } = group;
        let width = row.len();
        let mut minimums = vec![Cell::Null; width];
        let mut maximums = vec![Cell::Null; width];
        if let Some(prefixes) = prefixes {
            for (index, prefix) in prefixes.into_iter().enumerate() {
                if let Some(prefix) = prefix {
                    let (sum, minimum, maximum) = prefix.cells();
                    row[index] = sum;
                    minimums[index] = minimum;
                    maximums[index] = maximum;
                }
            }
        } else {
            for (index, aggregate) in self.aggregates.iter().enumerate() {
                if matches!(aggregate.operation, Operation::Sum | Operation::Avg)
                    && row[index] != Cell::Null
                {
                    minimums[index] = row[index].clone();
                    maximums[index] = row[index].clone();
                }
            }
        }
        row.extend(counts.into_iter().map(Cell::Int));
        row.extend(minimums);
        row.extend(maximums);
        Ok(external::Record {
            keys,
            values,
            row,
            sequence: 0,
        })
    }

    pub(crate) fn finish_parallel_aggregates(
        &self,
        mut state: ParallelAggregates,
        cancel: &AtomicBool,
    ) -> Result<Vec<(String, Row)>> {
        if state.groups.is_empty() && self.groups.is_empty() {
            state.groups.push(self.group(Vec::new(), &mut 0)?);
        }
        state
            .groups
            .into_iter()
            .map(|group| {
                check_cancel(cancel)?;
                self.finish_group(group)
            })
            .collect()
    }

    // Only a direct table scan can rely on the stored NOT NULL constraint.
    // Leave the output expression intact so the original COUNT label survives.
    pub(crate) fn bind_scan_counts(
        &mut self,
        schema: &Schema,
        labels: &[String],
        analysis: Option<&mut String>,
    ) -> Result<()> {
        let Some(columns) = self.parallel_count_columns() else {
            return if analysis.is_some() {
                Err(Error::unsupported("expected direct COUNT scan"))
            } else {
                Ok(())
            };
        };
        for (aggregate, column) in self.aggregates.iter_mut().zip(&columns) {
            if column.is_some_and(|index| !schema.fields[index].nullable) {
                aggregate.argument = None;
                aggregate.compiled = None;
                aggregate.argument_kind = None;
            }
        }
        if let Some(description) = analysis {
            let [column] = columns.as_slice() else {
                return Err(Error::unsupported("expected a single COUNT"));
            };
            let func = if self.aggregates[0].argument.is_none() {
                "starcount"
            } else {
                "count"
            };
            let arg = column.map_or("1", |index| labels[index].as_str());
            *description = format!("{func}({arg})");
        }
        Ok(())
    }

    pub(crate) fn parallel_count_columns(&self) -> Option<Vec<Option<usize>>> {
        if !self.groups.is_empty() {
            return None;
        }
        self.count_columns()
    }

    fn count_columns(&self) -> Option<Vec<Option<usize>>> {
        if self.aggregates.is_empty() || self.aggregates.len() > 64 {
            return None;
        }
        self.aggregates
            .iter()
            .map(|a| {
                if !matches!(a.operation, Operation::Count) || a.distinct || a.constant.is_some() {
                    return None;
                }
                if a.argument.is_none() {
                    return Some(None);
                }
                if a.argument.as_ref().is_some_and(parallel_has_variable) {
                    return None;
                }
                match a.compiled {
                    Some(crate::expr::CompiledExpr::Column(column)) => Some(Some(column)),
                    _ => None,
                }
            })
            .collect()
    }

    pub(crate) fn parallel_group_counts(
        &self,
        schema: &Schema,
    ) -> Option<(Vec<usize>, Vec<Option<usize>>)> {
        if self.groups.is_empty() || self.groups.len() > 2 {
            return None;
        }
        let groups = self
            .groups
            .iter()
            .map(|expr| {
                if parallel_has_variable(expr) {
                    return None;
                }
                let Expr::Identifier(name) = crate::bind::unparenthesized(expr) else {
                    return None;
                };
                let column = crate::schema::field_index(schema, &name.value).ok()?;
                schema.fields[column].kind.is_integer().then_some(column)
            })
            .collect::<Option<Vec<_>>>()?;
        Some((groups, self.count_columns()?))
    }

    pub(crate) fn finish_parallel_groups(
        &self,
        state: ParallelCountGroups,
    ) -> Result<Vec<(String, Row)>> {
        let mut bytes = 0;
        state
            .groups
            .into_iter()
            .map(|(keys, counts)| {
                let mut group = self.group(keys, &mut bytes)?;
                group.values = counts.into_iter().map(Cell::Int).collect();
                self.finish_group(group)
            })
            .collect()
    }

    pub(crate) fn finish_parallel_counts(&self, counts: Vec<i64>) -> Result<Vec<(String, Row)>> {
        let mut bytes = 0;
        let mut group = self.group(Vec::new(), &mut bytes)?;
        group.values = counts.into_iter().map(Cell::Int).collect();
        Ok(vec![self.finish_group(group)?])
    }

    pub(crate) fn vector_batch_support(&self) -> bool {
        !self.aggregates.is_empty()
            && self.aggregates.iter().all(|a| {
                !a.distinct
                    && match a.operation {
                        Operation::Count => {
                            a.argument.is_none()
                                || a.constant.is_some()
                                || matches!(a.compiled, Some(crate::expr::CompiledExpr::Column(_)))
                        }
                        Operation::Min | Operation::Max | Operation::Sum | Operation::Avg => {
                            matches!(
                                a.argument_kind,
                                Some(
                                    Kind::Decimal(1..=38, _)
                                        | Kind::Int
                                        | Kind::Int8
                                        | Kind::Int16
                                        | Kind::Int24
                                        | Kind::Int32
                                        | Kind::Uint8
                                        | Kind::Uint16
                                        | Kind::Uint24
                                        | Kind::Uint32
                                        | Kind::Uint64
                                        | Kind::Float
                                        | Kind::Float32
                                )
                            ) && (a.constant.is_some() || a.compiled.is_some())
                        }
                        _ => false,
                    }
            })
    }

    // Speculatively accumulate a whole selected batch without materializing
    // numeric cells. If any operation needs the wide evaluator, replay the
    // original rows in order so its precision and error behavior remains owner.
    fn add_vector_batch(
        &self,
        groups: &mut [Group],
        batch: &crate::batch::DataBatch,
        rows: (&[u32], &[usize]),
        context: EvalContext<'_>,
        cancel: &AtomicBool,
        bytes: &mut usize,
    ) -> Result<bool> {
        use crate::batch::BatchValue;
        use crate::decimal::{FixedDecimal, compare_fixed};
        #[derive(Clone, Copy)]
        enum State {
            Count(i64),
            Empty,
            Signed(i64),
            Unsigned(u64),
            Float(f64),
            Decimal(FixedDecimal),
        }
        fn decimal_size(value: FixedDecimal, powers: &[u128; 39]) -> (usize, usize) {
            let digits = powers
                .partition_point(|&power| power <= value.coefficient.unsigned_abs())
                .max(1);
            let size = usize::from(value.coefficient < 0)
                + if value.scale == 0 {
                    digits
                } else if digits <= value.scale {
                    value.scale + 2
                } else {
                    digits + 1
                };
            (size, digits)
        }
        let mut powers = [1u128; 39];
        for index in 1..powers.len() {
            powers[index] = powers[index - 1] * 10;
        }
        let n = self.aggregates.len();
        let Some(scratch) = groups
            .len()
            .checked_mul(n)
            .and_then(|n| n.checked_mul(std::mem::size_of::<(State, i64, usize, usize)>()))
        else {
            return Ok(false);
        };
        if bytes.saturating_add(scratch) > MAX_RESULT {
            return Ok(false);
        }
        if !self.vector_batch_support() {
            return Ok(false);
        }
        let mut states = Vec::with_capacity(groups.len() * n);
        for group in groups.iter() {
            for (i, aggregate) in self.aggregates.iter().enumerate() {
                let state = match (&aggregate.operation, &group.values[i]) {
                    (Operation::Count, Cell::Int(v)) => State::Count(*v),
                    (
                        Operation::Min | Operation::Max | Operation::Sum | Operation::Avg,
                        Cell::Null,
                    ) => State::Empty,
                    (
                        Operation::Min | Operation::Max | Operation::Sum | Operation::Avg,
                        Cell::Decimal(v),
                    ) => {
                        let Some(value) = FixedDecimal::parse(v) else {
                            return Ok(false);
                        };
                        State::Decimal(value)
                    }
                    (
                        Operation::Min | Operation::Max | Operation::Sum | Operation::Avg,
                        Cell::Int(v),
                    ) => State::Signed(*v),
                    (
                        Operation::Min | Operation::Max | Operation::Sum | Operation::Avg,
                        Cell::UInt(v),
                    ) => State::Unsigned(*v),
                    (
                        Operation::Min | Operation::Max | Operation::Sum | Operation::Avg,
                        Cell::Float(v),
                    ) => State::Float(*v),
                    _ => return Ok(false),
                };
                let (size, digits) = match state {
                    State::Decimal(value) => decimal_size(value, &powers),
                    _ => (0, 0),
                };
                states.push((state, group.counts[i], size, digits));
            }
        }
        let mut next_bytes = *bytes;
        for (&offset, &id) in rows.0.iter().zip(rows.1) {
            check_cancel(cancel)?;
            let row = batch.row(offset as usize);
            for (index, aggregate) in self.aggregates.iter().enumerate() {
                let (state, count, size, digits) = &mut states[id * n + index];
                if matches!(aggregate.operation, Operation::Count)
                    && aggregate.argument.is_none()
                    && aggregate.constant.is_none()
                {
                    let State::Count(value) = state else {
                        unreachable!()
                    };
                    let Some(next) = value.checked_add(1) else {
                        return Ok(false);
                    };
                    *value = next;
                    continue;
                }
                let evaluated;
                let value = if let Some(value) = &aggregate.constant {
                    BatchValue::from_cell(value)
                } else if let Some(crate::expr::CompiledExpr::Column(column)) = &aggregate.compiled
                {
                    match row.value(*column) {
                        Ok(value) => value,
                        Err(_) => return Ok(false),
                    }
                } else if let Some(compiled) = &aggregate.compiled {
                    evaluated = match compiled.eval_batch(row, context) {
                        Ok(value) => value,
                        Err(_) => return Ok(false),
                    };
                    match &evaluated {
                        crate::expr::CompiledValue::Decimal(value) => BatchValue::Decimal(*value),
                        crate::expr::CompiledValue::Cell(
                            value @ (Cell::Null | Cell::Int(_) | Cell::UInt(_) | Cell::Float(_)),
                        ) => BatchValue::from_cell(value),
                        _ => {
                            #[cfg(test)]
                            FIXED_DECIMAL_BATCH_TRACE.with(|trace| {
                                let (ok, fallback) = trace.get();
                                trace.set((ok, fallback + 1));
                            });
                            return Ok(false);
                        }
                    }
                } else {
                    return Ok(false);
                };
                if value.is_null() {
                    continue;
                }
                if matches!(aggregate.operation, Operation::Count) {
                    let State::Count(value) = state else {
                        unreachable!()
                    };
                    let Some(next) = value.checked_add(1) else {
                        return Ok(false);
                    };
                    *value = next;
                    continue;
                }
                let old = *state;
                let unsigned_sum = matches!(aggregate.operation, Operation::Sum | Operation::Avg)
                    && matches!(
                        aggregate.argument_kind,
                        Some(
                            Kind::Uint8 | Kind::Uint16 | Kind::Uint24 | Kind::Uint32 | Kind::Uint64
                        )
                    );
                let value = if unsigned_sum {
                    match value {
                        BatchValue::Int(v) => match u64::try_from(v) {
                            Ok(v) => BatchValue::UInt(v),
                            Err(_) => return Ok(false),
                        },
                        value => value,
                    }
                } else {
                    value
                };
                let next = match (aggregate.operation, old, value) {
                    (
                        Operation::Min | Operation::Max | Operation::Sum | Operation::Avg,
                        State::Empty,
                        BatchValue::Int(v),
                    ) => State::Signed(v),
                    (
                        Operation::Min | Operation::Max | Operation::Sum | Operation::Avg,
                        State::Empty,
                        BatchValue::UInt(v),
                    ) => State::Unsigned(v),
                    (Operation::Min | Operation::Max, State::Empty, BatchValue::Float(v))
                        if v.is_finite() =>
                    {
                        State::Float(v)
                    }
                    (Operation::Sum | Operation::Avg, State::Empty, BatchValue::Float(v))
                        if v.is_finite() =>
                    {
                        State::Float(0.0 + v)
                    }
                    (Operation::Min | Operation::Max, State::Empty, BatchValue::Decimal(v)) => {
                        State::Decimal(v)
                    }
                    (Operation::Min, State::Signed(a), BatchValue::Int(b)) => {
                        State::Signed(a.min(b))
                    }
                    (Operation::Max, State::Signed(a), BatchValue::Int(b)) => {
                        State::Signed(a.max(b))
                    }
                    (Operation::Sum | Operation::Avg, State::Signed(a), BatchValue::Int(b)) => {
                        let Some(v) = a.checked_add(b) else {
                            return Ok(false);
                        };
                        State::Signed(v)
                    }
                    (Operation::Min, State::Unsigned(a), BatchValue::UInt(b)) => {
                        State::Unsigned(a.min(b))
                    }
                    (Operation::Max, State::Unsigned(a), BatchValue::UInt(b)) => {
                        State::Unsigned(a.max(b))
                    }
                    (Operation::Sum | Operation::Avg, State::Unsigned(a), BatchValue::UInt(b)) => {
                        let Some(v) = a.checked_add(b) else {
                            return Ok(false);
                        };
                        State::Unsigned(v)
                    }
                    (Operation::Min, State::Float(a), BatchValue::Float(b))
                        if a.is_finite() && b.is_finite() =>
                    {
                        State::Float(if b < a { b } else { a })
                    }
                    (Operation::Max, State::Float(a), BatchValue::Float(b))
                        if a.is_finite() && b.is_finite() =>
                    {
                        State::Float(if b > a { b } else { a })
                    }
                    (Operation::Sum | Operation::Avg, State::Float(a), BatchValue::Float(b))
                        if (a + b).is_finite() =>
                    {
                        State::Float(a + b)
                    }
                    (
                        Operation::Min | Operation::Max,
                        State::Decimal(a),
                        BatchValue::Decimal(b),
                    ) => {
                        let Some(order) = compare_fixed(b, a) else {
                            return Ok(false);
                        };
                        State::Decimal(
                            if (matches!(aggregate.operation, Operation::Min) && order.is_lt())
                                || (matches!(aggregate.operation, Operation::Max) && order.is_gt())
                            {
                                b
                            } else {
                                a
                            },
                        )
                    }
                    (
                        Operation::Sum | Operation::Avg,
                        old @ (State::Empty | State::Decimal(_)),
                        BatchValue::Decimal(value),
                    ) => {
                        let Some(Kind::Decimal(_, scale)) = aggregate.argument_kind else {
                            return Ok(false);
                        };
                        let previous = match old {
                            State::Decimal(v) if v.scale == scale => v.coefficient,
                            State::Empty => 0,
                            _ => return Ok(false),
                        };
                        if value.scale != scale {
                            return Ok(false);
                        }
                        let Some(coefficient) = previous.checked_add(value.coefficient) else {
                            return Ok(false);
                        };
                        if coefficient.unsigned_abs() >= 10u128.pow(38) {
                            return Ok(false);
                        }
                        State::Decimal(FixedDecimal { coefficient, scale })
                    }
                    _ => return Ok(false),
                };
                let old_size = *size;
                let (new_size, new_digits) = match (old, next) {
                    (State::Decimal(previous), State::Decimal(value))
                        if previous.scale == value.scale
                            && (previous.coefficient < 0) == (value.coefficient < 0)
                            && (*digits == 1
                                || value.coefficient.unsigned_abs() >= powers[*digits - 1])
                            && (*digits == powers.len()
                                || value.coefficient.unsigned_abs() < powers[*digits]) =>
                    {
                        (*size, *digits)
                    }
                    (_, State::Decimal(value)) => decimal_size(value, &powers),
                    _ => (0, 0),
                };
                if charge(&mut next_bytes, new_size.saturating_sub(old_size)).is_err() {
                    return Ok(false);
                }
                *state = next;
                *size = new_size;
                *digits = new_digits;
                if matches!(aggregate.operation, Operation::Avg) {
                    let Some(next) = count.checked_add(1) else {
                        return Ok(false);
                    };
                    *count = next;
                }
            }
        }
        for (id, group) in groups.iter_mut().enumerate() {
            for index in 0..n {
                let (state, count, _, _) = states[id * n + index];
                group.values[index] = match state {
                    State::Count(v) | State::Signed(v) => Cell::Int(v),
                    State::Unsigned(v) => Cell::UInt(v),
                    State::Float(v) => Cell::Float(v),
                    State::Empty => Cell::Null,
                    State::Decimal(v) => v.into_cell(),
                };
                group.counts[index] = count;
            }
        }
        *bytes = next_bytes;
        #[cfg(test)]
        FIXED_DECIMAL_BATCH_TRACE.with(|trace| {
            let (ok, fallback) = trace.get();
            trace.set((ok + 1, fallback));
        });
        Ok(true)
    }

    fn add_row(
        &self,
        group: &mut Group,
        row: crate::batch::RowRef<'_>,
        source: Option<&Schema>,
        context: EvalContext<'_>,
        bytes: &mut usize,
    ) -> Result<()> {
        for (index, aggregate) in self.aggregates.iter().enumerate() {
            if matches!(aggregate.operation, Operation::Concat) {
                let values = aggregate
                    .concat
                    .iter()
                    .map(|(expr, _, constant)| {
                        constant
                            .clone()
                            .map_or_else(|| eval_input(row, expr, source, context), Ok)
                    })
                    .collect::<Result<Row>>()?;
                if values.contains(&Cell::Null) {
                    continue;
                }
                if aggregate.distinct {
                    let keys = values.iter().map(key).collect::<Result<Vec<_>>>()?;
                    if group.seen[index].contains(&keys) {
                        continue;
                    }
                    charge(
                        bytes,
                        128 + values.iter().map(|v| 64 + payload(v)).sum::<usize>(),
                    )?;
                    group.seen[index].insert(keys);
                }
                let mut unit = Vec::new();
                for (value, (_, kind, _)) in values.into_iter().zip(&aggregate.concat) {
                    let text =
                        crate::string_functions::expansion_bytes(value, kind, context.time_zone)?
                            .unwrap();
                    crate::string_functions::append_bytes(&mut unit, &text)?;
                }
                if unit.len() > u16::MAX as usize {
                    return Err(bad("GROUP_CONCAT row exceeds 65535 bytes"));
                }
                let slot = &mut group.values[index];
                let additional = unit.len()
                    + if *slot == Cell::Null {
                        0
                    } else {
                        aggregate.separator.len()
                    };
                charge(bytes, additional)?;
                let mut result = match std::mem::replace(slot, Cell::Null) {
                    Cell::Null => Vec::new(),
                    Cell::Text(value) => value.into_bytes(),
                    Cell::Binary(value) => value,
                    _ => unreachable!(),
                };
                if group.counts[index] != 0 {
                    crate::string_functions::append_bytes(
                        &mut result,
                        aggregate.separator.as_bytes(),
                    )?;
                }
                crate::string_functions::append_bytes(&mut result, &unit)?;
                *slot = crate::string_functions::byte_cell(result);
                group.counts[index] = 1;
                continue;
            }
            let value = if let Some(value) = &aggregate.constant {
                value.clone().into()
            } else if let Some(compiled) = &aggregate.compiled {
                match row {
                    crate::batch::RowRef::Cells(row) => compiled.eval_value(row, context)?,
                    crate::batch::RowRef::Batch(row) => compiled.eval_batch(row, context)?,
                }
            } else {
                aggregate
                    .argument
                    .as_ref()
                    .map(|a| eval_input(row, a, source, context))
                    .transpose()?
                    .unwrap_or(Cell::Int(1))
                    .into()
            };
            self.add_value(group, index, value, bytes)?;
        }
        Ok(())
    }

    fn add_value(
        &self,
        group: &mut Group,
        index: usize,
        value: crate::expr::CompiledValue,
        bytes: &mut usize,
    ) -> Result<()> {
        let aggregate = &self.aggregates[index];
        if matches!(&value, crate::expr::CompiledValue::Cell(Cell::Null)) {
            return Ok(());
        }
        if !aggregate.distinct
            && let Some(prefixes) = &mut group.prefixes
            && matches!(aggregate.operation, Operation::Sum | Operation::Avg)
        {
            let kind = aggregate.argument_kind.as_ref().unwrap();
            if matches!(
                kind,
                Kind::Int
                    | Kind::Int8
                    | Kind::Int16
                    | Kind::Int24
                    | Kind::Int32
                    | Kind::Decimal(..)
            ) {
                let previous = prefixes[index].as_ref().map_or(0, PartialPrefix::payload);
                if let Some(prefix) = &mut prefixes[index] {
                    prefix.add(&value)?;
                } else {
                    prefixes[index] = Some(PartialPrefix::new(kind, &value)?);
                }
                charge(
                    bytes,
                    prefixes[index]
                        .as_ref()
                        .map_or(0, PartialPrefix::payload)
                        .saturating_sub(previous),
                )?;
                if matches!(aggregate.operation, Operation::Avg) {
                    group.counts[index] = group.counts[index]
                        .checked_add(1)
                        .ok_or_else(|| bad("AVG count overflow"))?;
                }
                return Ok(());
            }
        }
        let value = value.into_cell();
        if aggregate.distinct {
            let key = vec![key(&value)?];
            if group.seen[index].contains(&key) {
                return Ok(());
            }
            charge(bytes, 128 + payload(&value))?;
            group.seen[index].insert(key);
        }
        let slot = &mut group.values[index];
        match aggregate.operation {
            Operation::Concat => unreachable!(),
            Operation::Bitwise(op) => op.add(slot, value, bytes)?,
            Operation::Median => group.medians[index].add(value, bytes)?,
            Operation::Statistic(_) => group.moments.as_mut().unwrap()[index].add(value)?,
            Operation::Any => {
                if *slot == Cell::Null {
                    charge(bytes, payload(&value))?;
                    *slot = value;
                }
            }
            Operation::Count => {
                let Cell::Int(count) = slot else {
                    unreachable!()
                };
                *count = count.checked_add(1).ok_or_else(|| bad("COUNT overflow"))?;
            }
            Operation::Min | Operation::Max => {
                if *slot == Cell::Null
                    || match aggregate.operation {
                        Operation::Min => compare(&value, slot)?.is_lt(),
                        Operation::Max => compare(&value, slot)?.is_gt(),
                        _ => unreachable!(),
                    }
                {
                    charge(bytes, payload(&value).saturating_sub(payload(slot)))?;
                    *slot = value;
                }
            }
            Operation::Sum | Operation::Avg => {
                let kind = aggregate.argument_kind.as_ref().unwrap();
                let next = numeric_add(kind, slot, &value)?;
                charge(bytes, payload(&next).saturating_sub(payload(slot)))?;
                *slot = next;
                if matches!(aggregate.operation, Operation::Avg) {
                    group.counts[index] = group.counts[index]
                        .checked_add(1)
                        .ok_or_else(|| bad("AVG count overflow"))?;
                }
            }
        }
        Ok(())
    }

    fn add_external_row(
        &self,
        group: &mut Group,
        row: &Row,
        arguments: &[Option<usize>],
        bytes: &mut usize,
    ) -> Result<()> {
        for (index, aggregate) in self.aggregates.iter().enumerate() {
            let value = if let Some(value) = &aggregate.constant {
                value.clone().into()
            } else if let Some(argument) = arguments[index] {
                row[argument].clone().into()
            } else {
                Cell::Int(1).into()
            };
            self.add_value(group, index, value, bytes)?;
        }
        Ok(())
    }

    fn finish_group(&self, mut group: Group) -> Result<(String, Row)> {
        if let Some(prefixes) = group.prefixes.take() {
            for (index, prefix) in prefixes.into_iter().enumerate() {
                let Some(prefix) = prefix else {
                    continue;
                };
                let (sum, minimum, maximum) = prefix.cells();
                group.values[index] = match prefix {
                    PartialPrefix::Signed { .. } => {
                        merge_signed_partial(&Cell::Null, &sum, &minimum, &maximum)?
                    }
                    PartialPrefix::Decimal(_) => {
                        let Kind::Decimal(precision, scale) =
                            self.aggregates[index].argument_kind.as_ref().unwrap()
                        else {
                            unreachable!()
                        };
                        crate::decimal::aggregate_merge(
                            "0",
                            decimal_partial_state(&sum)?,
                            decimal_partial_state(&minimum)?,
                            decimal_partial_state(&maximum)?,
                            if *precision <= 38 { 38 } else { 65 },
                            *scale,
                        )?
                    }
                };
            }
        }
        for (index, aggregate) in self.aggregates.iter().enumerate() {
            if matches!(aggregate.operation, Operation::Avg) {
                group.values[index] = finish_avg(
                    aggregate.argument_kind.as_ref().unwrap(),
                    &group.values[index],
                    group.counts[index],
                )?;
            } else if matches!(aggregate.operation, Operation::Median) {
                group.values[index] = group.medians[index].finish()?;
            } else if let Operation::Statistic(statistic) = aggregate.operation {
                group.values[index] = group.moments.as_ref().unwrap()[index]
                    .finish(statistic, aggregate.argument_kind.as_ref().unwrap())?;
            }
        }
        group.keys.append(&mut group.values);
        Ok((String::new(), group.keys))
    }

    pub(crate) fn groups_follow_primary(&self, schema: &Schema) -> bool {
        !self.groups.is_empty()
            && self.groups.len() <= schema.primary.len()
            && self
                .groups
                .iter()
                .zip(&schema.primary)
                .all(
                    |(expr, &primary)| match crate::bind::unparenthesized(expr) {
                        Expr::Identifier(name) => {
                            crate::schema::name_eq(&name.value, &schema.fields[primary].name)
                        }
                        _ => false,
                    },
                )
    }

    fn spill_partial(
        &self,
        sorted: &mut external::ExternalSort,
        groups: &mut Vec<Group>,
        first: &mut Vec<u64>,
        indices: &mut HashMap<Vec<Key>, usize>,
        bytes: &mut usize,
        cancel: &AtomicBool,
    ) -> Result<()> {
        for (group, sequence) in std::mem::take(groups)
            .into_iter()
            .zip(std::mem::take(first))
        {
            let Group {
                keys: values,
                values: mut state,
                counts,
                prefixes,
                ..
            } = group;
            let keys = values.iter().map(key).collect::<Result<Vec<_>>>()?;
            let width = state.len();
            let mut minimums = vec![Cell::Null; width];
            let mut maximums = vec![Cell::Null; width];
            if let Some(prefixes) = prefixes {
                for (index, prefix) in prefixes.into_iter().enumerate() {
                    if let Some(prefix) = prefix {
                        let (sum, minimum, maximum) = prefix.cells();
                        state[index] = sum;
                        minimums[index] = minimum;
                        maximums[index] = maximum;
                    }
                }
            }
            state.extend(counts.into_iter().map(Cell::Int));
            state.extend(minimums);
            state.extend(maximums);
            sorted.push_with(
                external::Record {
                    keys,
                    values,
                    row: state,
                    sequence,
                },
                cancel,
                Some(&|left, right| self.merge_partial_records(left, right)),
            )?;
        }
        indices.clear();
        *bytes = 0;
        Ok(())
    }

    fn merge_partial(&self, group: &mut Group, row: &Row, bytes: &mut usize) -> Result<()> {
        let width = self.aggregates.len();
        if row.len() != width.saturating_mul(4) {
            return Err(bad("invalid external aggregate state"));
        }
        let (values, tail) = row.split_at(width);
        let (counts, tail) = tail.split_at(width);
        let (minimums, maximums) = tail.split_at(width);
        for (index, aggregate) in self.aggregates.iter().enumerate() {
            let count = match counts[index] {
                Cell::Int(count) if count >= 0 => count,
                _ => return Err(bad("invalid external aggregate count")),
            };
            match aggregate.operation {
                Operation::Count => {
                    let value = match values[index] {
                        Cell::Int(value) if value >= 0 => value,
                        _ => return Err(bad("invalid external COUNT state")),
                    };
                    let slot = &mut group.values[index];
                    let Cell::Int(current) = slot else {
                        return Err(bad("invalid external COUNT accumulator"));
                    };
                    *current = current
                        .checked_add(value)
                        .ok_or_else(|| bad("COUNT overflow"))?;
                }
                Operation::Sum | Operation::Avg => {
                    if values[index] != Cell::Null {
                        let kind = aggregate.argument_kind.as_ref().unwrap();
                        let next = match kind {
                            Kind::Int | Kind::Int8 | Kind::Int16 | Kind::Int24 | Kind::Int32 => {
                                merge_signed_partial(
                                    &group.values[index],
                                    &values[index],
                                    &minimums[index],
                                    &maximums[index],
                                )?
                            }
                            Kind::Decimal(precision, scale) => {
                                let base = match &group.values[index] {
                                    Cell::Null => "0",
                                    Cell::Decimal(value) => value,
                                    _ => return Err(bad("invalid DECIMAL aggregate state")),
                                };
                                crate::decimal::aggregate_merge(
                                    base,
                                    decimal_partial_state(&values[index])?,
                                    decimal_partial_state(&minimums[index])?,
                                    decimal_partial_state(&maximums[index])?,
                                    if *precision <= 38 { 38 } else { 65 },
                                    *scale,
                                )?
                            }
                            _ => numeric_add(kind, &group.values[index], &values[index])?,
                        };
                        charge(
                            bytes,
                            payload(&next).saturating_sub(payload(&group.values[index])),
                        )?;
                        group.values[index] = next;
                    }
                    if matches!(aggregate.operation, Operation::Avg) {
                        group.counts[index] = group.counts[index]
                            .checked_add(count)
                            .ok_or_else(|| bad("AVG count overflow"))?;
                    }
                }
                Operation::Min | Operation::Max => {
                    self.add_value(group, index, values[index].clone().into(), bytes)?;
                }
                _ => unreachable!(),
            }
        }
        Ok(())
    }

    fn merge_fixed_partial_records(
        &self,
        left: &external::Record,
        right: &external::Record,
    ) -> Result<Option<Row>> {
        let width = self.aggregates.len();
        if left.row.len() != width.saturating_mul(4) || right.row.len() != width.saturating_mul(4) {
            return Err(bad("invalid external aggregate state"));
        }
        let mut row = left.row.clone();
        for (index, aggregate) in self.aggregates.iter().enumerate() {
            let right_count = match right.row[width + index] {
                Cell::Int(count) if count >= 0 => count,
                _ => return Err(bad("invalid external aggregate count")),
            };
            match aggregate.operation {
                Operation::Count => {
                    let (Cell::Int(left), Cell::Int(right)) = (&row[index], &right.row[index])
                    else {
                        return Err(bad("invalid external COUNT state"));
                    };
                    if *left < 0 || *right < 0 {
                        return Err(bad("invalid external COUNT state"));
                    }
                    row[index] = Cell::Int(
                        left.checked_add(*right)
                            .ok_or_else(|| bad("COUNT overflow"))?,
                    );
                }
                Operation::Sum | Operation::Avg => {
                    match row[width + index] {
                        Cell::Int(count) if count >= 0 => {
                            if matches!(aggregate.operation, Operation::Avg) {
                                row[width + index] = Cell::Int(
                                    count
                                        .checked_add(right_count)
                                        .ok_or_else(|| bad("AVG count overflow"))?,
                                );
                            }
                        }
                        _ => return Err(bad("invalid external aggregate count")),
                    }
                    let kind = aggregate.argument_kind.as_ref().unwrap();
                    if right.row[index] == Cell::Null {
                        continue;
                    }
                    if row[index] == Cell::Null {
                        row[index] = match kind {
                            Kind::Int | Kind::Int8 | Kind::Int16 | Kind::Int24 | Kind::Int32 => {
                                merge_signed_partial(
                                    &Cell::Null,
                                    &right.row[index],
                                    &right.row[width * 2 + index],
                                    &right.row[width * 3 + index],
                                )?
                            }
                            Kind::Decimal(precision, scale) => crate::decimal::aggregate_merge(
                                "0",
                                decimal_partial_state(&right.row[index])?,
                                decimal_partial_state(&right.row[width * 2 + index])?,
                                decimal_partial_state(&right.row[width * 3 + index])?,
                                if *precision <= 38 { 38 } else { 65 },
                                *scale,
                            )?,
                            _ if kind.is_integer() => {
                                numeric_add(kind, &Cell::Null, &right.row[index])?
                            }
                            _ => return Ok(None),
                        };
                        row[width * 2 + index] = right.row[width * 2 + index].clone();
                        row[width * 3 + index] = right.row[width * 3 + index].clone();
                        continue;
                    }
                    if right.row[index] == Cell::Null {
                        continue;
                    }
                    match kind {
                        Kind::Int | Kind::Int8 | Kind::Int16 | Kind::Int24 | Kind::Int32 => {
                            let left_sum = signed_partial_state(&row[index])?;
                            let left_minimum = signed_partial_state(&row[width * 2 + index])?;
                            let left_maximum = signed_partial_state(&row[width * 3 + index])?;
                            let right_sum = signed_partial_state(&right.row[index])?;
                            let right_minimum =
                                signed_partial_state(&right.row[width * 2 + index])?;
                            let right_maximum =
                                signed_partial_state(&right.row[width * 3 + index])?;
                            if left_minimum > left_maximum || right_minimum > right_maximum {
                                return Err(bad("invalid signed external aggregate prefix"));
                            }
                            let overflow =
                                || Error::new(1264, "22003", "numeric aggregate overflow");
                            let fits = |value: i128| {
                                value >= i128::from(i64::MIN) && value <= i128::from(i64::MAX)
                            };
                            if ![left_sum, left_minimum, left_maximum].into_iter().all(fits) {
                                return Err(overflow());
                            }
                            let lower = left_sum.checked_add(right_minimum).ok_or_else(overflow)?;
                            let upper = left_sum.checked_add(right_maximum).ok_or_else(overflow)?;
                            let result = left_sum.checked_add(right_sum).ok_or_else(overflow)?;
                            if ![lower, upper, result].into_iter().all(fits) {
                                return Err(overflow());
                            }
                            row[index] = Cell::Int(result as i64);
                            row[width * 2 + index] =
                                Cell::Decimal(left_minimum.min(lower).to_string());
                            row[width * 3 + index] =
                                Cell::Decimal(left_maximum.max(upper).to_string());
                        }
                        Kind::Decimal(precision, scale) => {
                            let Some((sum, minimum, maximum)) =
                                crate::decimal::aggregate_partial_merge(
                                    (
                                        decimal_partial_state(&row[index])?,
                                        decimal_partial_state(&row[width * 2 + index])?,
                                        decimal_partial_state(&row[width * 3 + index])?,
                                    ),
                                    (
                                        decimal_partial_state(&right.row[index])?,
                                        decimal_partial_state(&right.row[width * 2 + index])?,
                                        decimal_partial_state(&right.row[width * 3 + index])?,
                                    ),
                                    if *precision <= 38 { 38 } else { 65 },
                                    *scale,
                                )?
                            else {
                                return Ok(None);
                            };
                            row[index] = sum;
                            row[width * 2 + index] = minimum;
                            row[width * 3 + index] = maximum;
                        }
                        _ if kind.is_integer() => {
                            row[index] = numeric_add(kind, &row[index], &right.row[index])?;
                        }
                        _ => return Ok(None),
                    }
                }
                _ => return Ok(None),
            }
        }
        Ok(Some(row))
    }

    fn merge_partial_records(
        &self,
        left: external::Record,
        right: external::Record,
    ) -> Result<external::Record> {
        if left.keys != right.keys {
            return Err(bad("external aggregate reducer received different groups"));
        }
        if let Some(row) = self.merge_fixed_partial_records(&left, &right)? {
            return Ok(external::Record {
                keys: left.keys,
                values: left.values,
                row,
                sequence: left.sequence.min(right.sequence),
            });
        }
        self.merge_wide_partial_records(left, right)
    }

    fn merge_wide_partial_records(
        &self,
        mut left: external::Record,
        right: external::Record,
    ) -> Result<external::Record> {
        if left.keys != right.keys {
            return Err(bad("external aggregate reducer received different groups"));
        }
        let mut bytes = 0;
        let mut group = self.group(std::mem::take(&mut left.values), &mut bytes)?;
        self.merge_partial(&mut group, &left.row, &mut bytes)?;
        self.merge_partial(&mut group, &right.row, &mut bytes)?;
        let width = self.aggregates.len();
        let mut minimums = vec![Cell::Null; width];
        let mut maximums = vec![Cell::Null; width];
        for (index, aggregate) in self.aggregates.iter().enumerate() {
            if !matches!(aggregate.operation, Operation::Sum | Operation::Avg) {
                continue;
            }
            let kind = aggregate.argument_kind.as_ref().unwrap();
            if left.row[index] == Cell::Null || right.row[index] == Cell::Null {
                let source = if left.row[index] == Cell::Null {
                    &right
                } else {
                    &left
                };
                minimums[index] = source.row[width * 2 + index].clone();
                maximums[index] = source.row[width * 3 + index].clone();
                continue;
            }
            match kind {
                Kind::Int | Kind::Int8 | Kind::Int16 | Kind::Int24 | Kind::Int32 => {
                    let base = signed_partial_state(&left.row[index])?;
                    let left_minimum = signed_partial_state(&left.row[width * 2 + index])?;
                    let left_maximum = signed_partial_state(&left.row[width * 3 + index])?;
                    let right_minimum = signed_partial_state(&right.row[width * 2 + index])?;
                    let right_maximum = signed_partial_state(&right.row[width * 3 + index])?;
                    let overflow = || Error::new(1264, "22003", "numeric aggregate overflow");
                    minimums[index] = Cell::Decimal(
                        left_minimum
                            .min(base.checked_add(right_minimum).ok_or_else(overflow)?)
                            .to_string(),
                    );
                    maximums[index] = Cell::Decimal(
                        left_maximum
                            .max(base.checked_add(right_maximum).ok_or_else(overflow)?)
                            .to_string(),
                    );
                }
                Kind::Decimal(precision, scale) => {
                    let combine = |value: &Cell| {
                        crate::decimal::aggregate_merge(
                            decimal_partial_state(&left.row[index])?,
                            decimal_partial_state(value)?,
                            decimal_partial_state(value)?,
                            decimal_partial_state(value)?,
                            if *precision <= 38 { 38 } else { 65 },
                            *scale,
                        )
                    };
                    let right_minimum = combine(&right.row[width * 2 + index])?;
                    let right_maximum = combine(&right.row[width * 3 + index])?;
                    let left_minimum = &left.row[width * 2 + index];
                    let left_maximum = &left.row[width * 3 + index];
                    minimums[index] = if crate::expr::compare(left_minimum, &right_minimum)?.is_gt()
                    {
                        right_minimum
                    } else {
                        left_minimum.clone()
                    };
                    maximums[index] = if crate::expr::compare(left_maximum, &right_maximum)?.is_lt()
                    {
                        right_maximum
                    } else {
                        left_maximum.clone()
                    };
                }
                _ if kind.is_integer() => {}
                _ => return Err(bad("invalid external aggregate reducer input")),
            }
        }
        let external::Record { keys, sequence, .. } = left;
        let sequence = sequence.min(right.sequence);
        let mut row = group.values;
        row.extend(group.counts.into_iter().map(Cell::Int));
        row.extend(minimums);
        row.extend(maximums);
        Ok(external::Record {
            keys,
            values: group.keys,
            row,
            sequence,
        })
    }

    fn execute_partial<F>(
        &self,
        input: F,
        source: Option<&Schema>,
        selection: Option<&Expr>,
        context: EvalContext<'_>,
        cancel: &AtomicBool,
    ) -> Result<Vec<(String, Row)>>
    where
        F: FnOnce(&mut RowVisitor<'_>) -> Result<()>,
    {
        self.execute_partial_ref(
            |emit| input(&mut |(_, row)| emit(crate::batch::RowRef::Cells(&row))),
            source,
            selection,
            context,
            cancel,
        )
    }

    fn execute_partial_ref<F>(
        &self,
        input: F,
        source: Option<&Schema>,
        selection: Option<&Expr>,
        context: EvalContext<'_>,
        cancel: &AtomicBool,
    ) -> Result<Vec<(String, Row)>>
    where
        F: FnOnce(&mut AggregateRowVisitor<'_>) -> Result<()>,
    {
        let spill = context.spill_budget.cloned().unwrap_or_default();
        let mut sorted = external::ExternalSort::new(external::SortOrder::Groups, spill.clone());
        let mut groups = Vec::<Group>::new();
        let mut indices = HashMap::<Vec<Key>, usize>::new();
        let mut first = Vec::<u64>::new();
        let mut bytes = 0;
        let mut sequence = 0u64;
        let group_columns =
            self.groups
                .iter()
                .map(|expr| match crate::bind::unparenthesized(expr) {
                    Expr::Identifier(name) => source
                        .and_then(|schema| crate::schema::field_index(schema, &name.value).ok()),
                    _ => None,
                })
                .collect::<Vec<_>>();
        let compiled_selection = selection
            .map(|selection| crate::expr::CompiledFilter::compile(selection, source, context));
        input(&mut |row| {
            check_cancel(cancel)?;
            if selection.is_some() {
                let predicate = EvalContext {
                    fulltext_filter: true,
                    ..context
                };
                let selected = match row {
                    crate::batch::RowRef::Cells(row) => truth(
                        compiled_selection
                            .as_ref()
                            .unwrap()
                            .eval_with_prefilter(source, row, predicate)?,
                    )?,
                    crate::batch::RowRef::Batch(row) => compiled_selection
                        .as_ref()
                        .unwrap()
                        .eval_batch(source, row, predicate)?,
                };
                if selected != Some(true) {
                    return Ok(true);
                }
            }
            if indices.is_empty() && groups.len() > 16 {
                for (index, group) in groups.iter().enumerate() {
                    let keys = group.keys.iter().map(key).collect::<Result<Vec<_>>>()?;
                    indices.insert(keys, index);
                }
            }
            let mut direct = None;
            if indices.is_empty() && group_columns.iter().all(Option::is_some) {
                for (index, group) in groups.iter().enumerate() {
                    let mut same = true;
                    for (position, column) in group_columns.iter().enumerate() {
                        if !row.equals_cell(column.unwrap(), group.keys.get(position))? {
                            same = false;
                            break;
                        }
                    }
                    if same {
                        direct = Some(index);
                        break;
                    }
                }
            }
            let (values, keys) = if direct.is_none() {
                let values = self
                    .groups
                    .iter()
                    .map(|expr| eval_input(row, expr, source, context))
                    .collect::<Result<Row>>()?;
                let keys = values.iter().map(key).collect::<Result<Vec<_>>>()?;
                (values, keys)
            } else {
                (Vec::new(), Vec::new())
            };
            loop {
                if let Some(index) = direct.or_else(|| indices.get(&keys).copied()) {
                    self.add_row(&mut groups[index], row, source, context, &mut bytes)?;
                    break;
                }
                let previous = bytes;
                let group = match self.group_partial(values.clone(), &mut bytes) {
                    Ok(group) => group,
                    Err(error) if error.code == 1037 && !groups.is_empty() => {
                        bytes = previous;
                        self.spill_partial(
                            &mut sorted,
                            &mut groups,
                            &mut first,
                            &mut indices,
                            &mut bytes,
                            cancel,
                        )?;
                        continue;
                    }
                    Err(error) => {
                        bytes = previous;
                        return Err(error);
                    }
                };
                let index = groups.len();
                groups.push(group);
                match self.add_row(&mut groups[index], row, source, context, &mut bytes) {
                    Ok(()) => {
                        if !indices.is_empty() {
                            indices.insert(keys.clone(), index);
                        }
                        first.push(sequence);
                        break;
                    }
                    Err(error) if error.code == 1037 => {
                        groups.pop();
                        bytes = previous;
                        if groups.is_empty() {
                            return Err(error);
                        }
                        self.spill_partial(
                            &mut sorted,
                            &mut groups,
                            &mut first,
                            &mut indices,
                            &mut bytes,
                            cancel,
                        )?;
                    }
                    Err(error) => return Err(error),
                }
            }
            sequence = sequence
                .checked_add(1)
                .ok_or_else(|| Error::resource("external aggregate sequence exhausted"))?;
            Ok(true)
        })?;
        self.spill_partial(
            &mut sorted,
            &mut groups,
            &mut first,
            &mut indices,
            &mut bytes,
            cancel,
        )?;

        let mut output = external::ExternalSort::new(external::SortOrder::Sequence, spill);
        let mut current = Option::<(Vec<Key>, Group, u64)>::None;
        sorted.for_each(cancel, &mut |record| {
            let external::Record {
                keys,
                values,
                row,
                sequence,
            } = record;
            let same = current
                .as_ref()
                .is_some_and(|(current, _, _)| current == &keys);
            if !same {
                if let Some((_, group, first)) = current.take() {
                    let (_, values) = self.finish_group(group)?;
                    output.push(
                        external::Record {
                            keys: Vec::new(),
                            values,
                            row: Vec::new(),
                            sequence: first,
                        },
                        cancel,
                    )?;
                    bytes = 0;
                }
                current = Some((keys, self.group(values, &mut bytes)?, sequence));
            }
            self.merge_partial(&mut current.as_mut().unwrap().1, &row, &mut bytes)?;
            Ok(true)
        })?;
        if let Some((_, group, first)) = current {
            let (_, values) = self.finish_group(group)?;
            output.push(
                external::Record {
                    keys: Vec::new(),
                    values,
                    row: Vec::new(),
                    sequence: first,
                },
                cancel,
            )?;
        }

        let mut rows = Vec::new();
        output.for_each(cancel, &mut |record| {
            rows.push((String::new(), record.values));
            Ok(true)
        })?;
        Ok(rows)
    }

    fn execute_external<F>(
        &self,
        input: F,
        source: Option<&Schema>,
        selection: Option<&Expr>,
        context: EvalContext<'_>,
        cancel: &AtomicBool,
    ) -> Result<Vec<(String, Row)>>
    where
        F: FnOnce(&mut RowVisitor<'_>) -> Result<()>,
    {
        if self.aggregates.iter().all(|aggregate| {
            !aggregate.distinct
                && match aggregate.operation {
                    Operation::Count => true,
                    Operation::Sum | Operation::Avg => aggregate
                        .argument_kind
                        .as_ref()
                        .is_some_and(|kind| kind.is_integer() || matches!(kind, Kind::Decimal(..))),
                    _ => false,
                }
        }) {
            return self.execute_partial(input, source, selection, context, cancel);
        }
        let compiled_selection = selection
            .map(|selection| crate::expr::CompiledFilter::compile(selection, source, context));
        let spill = context.spill_budget.cloned().unwrap_or_default();
        let compact = self
            .aggregates
            .iter()
            .all(|aggregate| !matches!(aggregate.operation, Operation::Concat));
        let mut compact_arguments = Vec::new();
        let compact_slots = self
            .aggregates
            .iter()
            .map(|aggregate| {
                if aggregate.constant.is_some() {
                    return None;
                }
                let argument = aggregate.argument.as_ref()?;
                let column = crate::bind::unparenthesized(argument);
                let existing = matches!(column, Expr::Identifier(_) | Expr::CompoundIdentifier(_))
                    .then(|| {
                        compact_arguments
                            .iter()
                            .position(|previous| crate::bind::unparenthesized(previous) == column)
                    })
                    .flatten();
                Some(existing.unwrap_or_else(|| {
                    compact_arguments.push(argument.clone());
                    compact_arguments.len() - 1
                }))
            })
            .collect::<Vec<Option<usize>>>();
        let mut sorted = external::ExternalSort::new(external::SortOrder::Groups, spill.clone());
        let mut sequence = 0u64;
        input(&mut |(_, row)| {
            check_cancel(cancel)?;
            if selection.is_some() {
                let predicate = EvalContext {
                    fulltext_filter: true,
                    ..context
                };
                let value = compiled_selection
                    .as_ref()
                    .unwrap()
                    .eval_with_prefilter(source, &row, predicate)?;
                if truth(value)? != Some(true) {
                    return Ok(true);
                }
            }
            let values = self
                .groups
                .iter()
                .map(|expr| eval(expr, source, &row, context))
                .collect::<Result<Row>>()?;
            let keys = values.iter().map(key).collect::<Result<Vec<_>>>()?;
            let row = if compact {
                compact_arguments
                    .iter()
                    .map(|argument| eval(argument, source, &row, context))
                    .collect::<Result<Row>>()?
            } else {
                row
            };
            sorted.push(
                external::Record {
                    keys,
                    values,
                    row,
                    sequence,
                },
                cancel,
            )?;
            sequence = sequence
                .checked_add(1)
                .ok_or_else(|| Error::resource("external aggregate sequence exhausted"))?;
            Ok(true)
        })?;

        let mut output = external::ExternalSort::new(external::SortOrder::Sequence, spill);
        let mut current = Option::<(Vec<Key>, Group, u64)>::None;
        let mut bytes = 0;
        sorted.for_each(cancel, &mut |record| {
            let external::Record {
                keys,
                values,
                row,
                sequence,
            } = record;
            let same = current
                .as_ref()
                .is_some_and(|(current, _, _)| current == &keys);
            if !same {
                if let Some((_, group, first)) = current.take() {
                    let (_, values) = self.finish_group(group)?;
                    output.push(
                        external::Record {
                            keys: Vec::new(),
                            values,
                            row: Vec::new(),
                            sequence: first,
                        },
                        cancel,
                    )?;
                    bytes = 0;
                }
                current = Some((keys, self.group(values, &mut bytes)?, sequence));
            }
            let group = &mut current.as_mut().unwrap().1;
            if compact {
                self.add_external_row(group, &row, &compact_slots, &mut bytes)?;
            } else {
                self.add_row(
                    group,
                    crate::batch::RowRef::Cells(&row),
                    source,
                    context,
                    &mut bytes,
                )?;
            }
            Ok(true)
        })?;
        if let Some((_, group, first)) = current {
            let (_, values) = self.finish_group(group)?;
            output.push(
                external::Record {
                    keys: Vec::new(),
                    values,
                    row: Vec::new(),
                    sequence: first,
                },
                cancel,
            )?;
        }

        let mut rows = Vec::new();
        output.for_each(cancel, &mut |record| {
            rows.push((String::new(), record.values));
            Ok(true)
        })?;
        Ok(rows)
    }

    pub(crate) fn execute_with<F>(
        &self,
        input: F,
        source: Option<&Schema>,
        selection: Option<&Expr>,
        context: EvalContext<'_>,
        cancel: &AtomicBool,
    ) -> Result<Vec<(String, Row)>>
    where
        F: FnOnce(&mut RowVisitor<'_>) -> Result<()>,
    {
        if !self.groups.is_empty() {
            return self.execute_external(input, source, selection, context, cancel);
        }
        let mut rows = Vec::new();
        self.for_each_with(
            input,
            source,
            selection,
            context,
            cancel,
            false,
            &mut |row| {
                rows.push(row);
                Ok(true)
            },
        )?;
        Ok(rows)
    }

    pub(crate) fn batch_support(&self, source: &Schema) -> bool {
        let direct_groups = self.groups.iter().all(|expr| {
            matches!(crate::bind::unparenthesized(expr), Expr::Identifier(name)
                if crate::schema::field_index(source, &name.value).is_ok())
        });
        direct_groups
            && self.aggregates.iter().all(|aggregate| {
                !matches!(aggregate.operation, Operation::Concat)
                    && (aggregate.argument.is_none()
                        || aggregate.constant.is_some()
                        || aggregate
                            .compiled
                            .as_ref()
                            .is_some_and(crate::expr::CompiledExpr::batch_support))
            })
    }

    pub(crate) fn has_groups(&self) -> bool {
        !self.groups.is_empty()
    }

    // MO group/exec2.go inserts vector keys to obtain group IDs before
    // BatchFill. Use the existing equality and aggregate states; if their
    // budget is exhausted the caller can retry through the external owner.
    pub(crate) fn execute_group_batches<F>(
        &self,
        input: F,
        source: &Schema,
        context: EvalContext<'_>,
        cancel: &AtomicBool,
    ) -> Result<Vec<(String, Row)>>
    where
        F: FnOnce(&mut AggregateBatchVisitor<'_>) -> Result<()>,
    {
        self.execute_group_inputs(
            |consume| input(&mut |batch, selection| consume(GroupInput::Batch(batch, selection))),
            source,
            context,
            cancel,
        )
    }

    pub(crate) fn execute_group_inputs<F>(
        &self,
        input: F,
        source: &Schema,
        context: EvalContext<'_>,
        cancel: &AtomicBool,
    ) -> Result<Vec<(String, Row)>>
    where
        F: FnOnce(&mut dyn FnMut(GroupInput<'_>) -> Result<bool>) -> Result<()>,
    {
        let columns = self
            .groups
            .iter()
            .map(|expr| {
                let Expr::Identifier(name) = crate::bind::unparenthesized(expr) else {
                    return Err(bad("batch group requires direct columns"));
                };
                crate::schema::field_index(source, &name.value)
            })
            .collect::<Result<Vec<_>>>()?;
        let mut groups = Vec::<Group>::new();
        let mut indices = HashMap::<Vec<Key>, usize>::new();
        let mut compact_indices = HashMap::<u64, Vec<usize>>::new();
        let compact_hash_state = std::collections::hash_map::RandomState::new();
        let mut bytes = 0;
        let mut batches = 0usize;
        let mut rows = 0usize;
        if columns.is_empty() {
            groups.push(self.group(Vec::new(), &mut bytes)?);
            indices.insert(Vec::new(), 0);
        }
        let count_star_only = !self.aggregates.is_empty()
            && self.aggregates.iter().all(|aggregate| {
                matches!(aggregate.operation, Operation::Count)
                    && !aggregate.distinct
                    && aggregate.argument.is_none()
                    && aggregate.compiled.is_none()
                    && aggregate.constant.is_none()
            });
        input(&mut |input| {
            check_cancel(cancel)?;
            let (batch, selection) = match input {
                GroupInput::Batch(batch, selection) => (batch, selection),
                GroupInput::Row(row) => {
                    let values = columns
                        .iter()
                        .map(|&column| row[column].clone())
                        .collect::<Row>();
                    let keys = values.iter().map(key).collect::<Result<Vec<_>>>()?;
                    let id = if let Some(&id) = indices.get(&keys) {
                        id
                    } else {
                        let id = groups.len();
                        groups.push(self.group(values, &mut bytes)?);
                        indices.insert(keys, id);
                        id
                    };
                    self.add_row(
                        &mut groups[id],
                        crate::batch::RowRef::Cells(row),
                        Some(source),
                        context,
                        &mut bytes,
                    )?;
                    rows += 1;
                    return Ok(true);
                }
            };
            if columns.is_empty()
                && self
                    .aggregates
                    .iter()
                    .all(|a| matches!(a.operation, Operation::Count) && !a.distinct)
            {
                let counts = self
                    .aggregates
                    .iter()
                    .map(|aggregate| {
                        if let Some(value) = &aggregate.constant {
                            Some(if *value == Cell::Null {
                                0
                            } else {
                                selection.len()
                            })
                        } else if aggregate.argument.is_none() {
                            Some(selection.len())
                        } else if let Some(crate::expr::CompiledExpr::Column(index)) =
                            &aggregate.compiled
                        {
                            batch.count_valid(*index, selection)
                        } else {
                            None
                        }
                    })
                    .collect::<Option<Vec<_>>>();
                if let Some(counts) = counts {
                    for (value, count) in groups[0].values.iter_mut().zip(counts) {
                        let Cell::Int(value) = value else {
                            unreachable!("COUNT state")
                        };
                        *value = value
                            .checked_add(i64::try_from(count).map_err(|_| bad("COUNT overflow"))?)
                            .ok_or_else(|| bad("COUNT overflow"))?;
                    }
                    batches += 1;
                    rows += selection.len();
                    return Ok(true);
                }
            }
            if count_star_only && columns.is_empty() {
                let count = i64::try_from(selection.len()).map_err(|_| bad("COUNT overflow"))?;
                for value in &mut groups[0].values {
                    let Cell::Int(value) = value else {
                        unreachable!("COUNT state")
                    };
                    *value = value
                        .checked_add(count)
                        .ok_or_else(|| bad("COUNT overflow"))?;
                }
                batches += 1;
                rows += selection.len();
                return Ok(true);
            }
            let id_bytes = selection.len().saturating_mul(std::mem::size_of::<usize>());
            charge(&mut bytes, id_bytes)?;
            let mut ids = Vec::with_capacity(selection.len());
            for &offset in selection {
                check_cancel(cancel)?;
                let row = batch.row(offset as usize);
                let hash = if columns.len() <= 2 {
                    compact_group_hash(row, &columns, &compact_hash_state)?
                } else {
                    None
                };
                let existing = match hash.and_then(|hash| compact_indices.get(&hash)) {
                    Some(candidates) => compact_group_match(row, &columns, candidates, &groups)?,
                    None => None,
                };
                let id = if let Some(id) = existing {
                    id
                } else {
                    let values = columns
                        .iter()
                        .map(|&column| row.value(column).map(|v| v.into_cell()))
                        .collect::<Result<Row>>()?;
                    let keys = values.iter().map(key).collect::<Result<Vec<_>>>()?;
                    if let Some(&id) = indices.get(&keys) {
                        id
                    } else {
                        if hash.is_some() {
                            charge(&mut bytes, 64)?;
                        }
                        let id = groups.len();
                        groups.push(self.group(values, &mut bytes)?);
                        indices.insert(keys, id);
                        if let Some(hash) = hash {
                            compact_indices.entry(hash).or_default().push(id);
                        }
                        id
                    }
                };
                ids.push(id);
            }
            if count_star_only {
                add_count_star_batch(&mut groups, &mut ids, cancel)?;
            } else if !self.add_vector_batch(
                &mut groups,
                batch,
                (selection, &ids),
                context,
                cancel,
                &mut bytes,
            )? {
                for (&offset, &id) in selection.iter().zip(&ids) {
                    check_cancel(cancel)?;
                    self.add_row(
                        &mut groups[id],
                        crate::batch::RowRef::Batch(batch.row(offset as usize)),
                        Some(source),
                        context,
                        &mut bytes,
                    )?;
                }
            }
            bytes -= id_bytes;
            batches += 1;
            rows += selection.len();
            Ok(true)
        })?;
        if std::env::var_os("MORS_BATCH_OPERATOR_TRACE").is_some() {
            eprintln!(
                "batch_group batches={batches} rows={rows} groups={}",
                groups.len()
            );
        }
        #[cfg(test)]
        {
            GROUP_BATCH_TRACE.with(|trace| trace.set((batches, rows)));
            crate::exec_guard::record_batch_agg_batches(batches);
        }
        groups
            .into_iter()
            .map(|group| {
                check_cancel(cancel)?;
                self.finish_group(group)
            })
            .collect()
    }

    pub(crate) fn execute_batch_with<F>(
        &self,
        input: F,
        source: Option<&Schema>,
        context: EvalContext<'_>,
        cancel: &AtomicBool,
    ) -> Result<Vec<(String, Row)>>
    where
        F: FnOnce(&mut AggregateRowVisitor<'_>) -> Result<()>,
    {
        if !self.groups.is_empty() {
            return self.execute_partial_ref(input, source, None, context, cancel);
        }
        let mut rows = Vec::new();
        self.for_each_ref(input, source, None, context, cancel, false, &mut |row| {
            rows.push(row);
            Ok(true)
        })?;
        Ok(rows)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn for_each_with<F>(
        &self,
        input: F,
        source: Option<&Schema>,
        selection: Option<&Expr>,
        context: EvalContext<'_>,
        cancel: &AtomicBool,
        ordered: bool,
        emit: &mut RowVisitor<'_>,
    ) -> Result<()>
    where
        F: FnOnce(&mut RowVisitor<'_>) -> Result<()>,
    {
        self.for_each_ref(
            |input_ref| input(&mut |(_, row)| input_ref(crate::batch::RowRef::Cells(&row))),
            source,
            selection,
            context,
            cancel,
            ordered,
            emit,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn for_each_ref<F>(
        &self,
        input: F,
        source: Option<&Schema>,
        selection: Option<&Expr>,
        context: EvalContext<'_>,
        cancel: &AtomicBool,
        ordered: bool,
        emit: &mut RowVisitor<'_>,
    ) -> Result<()>
    where
        F: FnOnce(&mut AggregateRowVisitor<'_>) -> Result<()>,
    {
        let mut groups = Vec::<Group>::new();
        let mut indices = HashMap::<Vec<Key>, usize>::new();
        let mut current = Option::<(Vec<Key>, Group)>::None;
        let mut bytes = 0;
        let mut accepting = true;
        if self.groups.is_empty() {
            indices.insert(Vec::new(), 0);
            groups.push(self.group_partial(Vec::new(), &mut bytes)?);
        }
        let compiled_selection = selection
            .map(|selection| crate::expr::CompiledFilter::compile(selection, source, context));
        input(&mut |row| {
            if !accepting {
                return Ok(false);
            }
            check_cancel(cancel)?;
            if selection.is_some() {
                let predicate = EvalContext {
                    fulltext_filter: true,
                    ..context
                };
                let selected = match row {
                    crate::batch::RowRef::Cells(row) => truth(
                        compiled_selection
                            .as_ref()
                            .unwrap()
                            .eval_with_prefilter(source, row, predicate)?,
                    )?,
                    crate::batch::RowRef::Batch(row) => compiled_selection
                        .as_ref()
                        .unwrap()
                        .eval_batch(source, row, predicate)?,
                };
                if selected != Some(true) {
                    return Ok(true);
                }
            }
            let values = self
                .groups
                .iter()
                .map(|expr| eval_input(row, expr, source, context))
                .collect::<Result<Row>>()?;
            let keys = values.iter().map(key).collect::<Result<Vec<_>>>()?;
            if ordered {
                let same = current
                    .as_ref()
                    .is_some_and(|(current, _)| *current == keys);
                if !same {
                    if let Some((_, group)) = current.take() {
                        check_cancel(cancel)?;
                        if !emit(self.finish_group(group)?)? {
                            accepting = false;
                            return Ok(false);
                        }
                        bytes = 0;
                    }
                    current = Some((keys, self.group(values, &mut bytes)?));
                }
                let group = &mut current.as_mut().unwrap().1;
                self.add_row(group, row, source, context, &mut bytes)?;
                return Ok(true);
            }
            let index = if let Some(index) = indices.get(&keys) {
                *index
            } else {
                let index = groups.len();
                groups.push(self.group(values, &mut bytes)?);
                indices.insert(keys, index);
                index
            };
            self.add_row(&mut groups[index], row, source, context, &mut bytes)?;
            Ok(true)
        })?;
        if !accepting {
            return Ok(());
        }
        if let Some((_, group)) = current {
            check_cancel(cancel)?;
            emit(self.finish_group(group)?)?;
            return Ok(());
        }
        for group in groups {
            check_cancel(cancel)?;
            if !emit(self.finish_group(group)?)? {
                break;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(kind: Kind) -> Plan {
        Plan {
            groups: vec![],
            aggregates: vec![Aggregate {
                expression: Expr::Value(Value::Null),
                argument: None,
                compiled: None,
                argument_kind: Some(kind),
                constant: None,
                operation: Operation::Sum,
                distinct: false,
                concat: vec![],
                separator: String::new(),
            }],
        }
    }

    fn record(sum: i128, minimum: i128, maximum: i128) -> external::Record {
        external::Record {
            keys: vec![Key::Int(1)],
            values: vec![Cell::Int(1)],
            row: vec![
                Cell::Decimal(sum.to_string()),
                Cell::Int(0),
                Cell::Decimal(minimum.to_string()),
                Cell::Decimal(maximum.to_string()),
            ],
            sequence: 0,
        }
    }

    #[test]
    fn parallel_text_key_budget_charges_both_worker_and_merge() {
        let mut plan = plan(Kind::Int);
        plan.aggregates[0].operation = Operation::Count;
        let input = ParallelAggregateInput {
            groups: (0..8).collect(),
            columns: vec![None],
            projection: (0..8).collect(),
            integers: vec![None],
            mixed: vec![None],
        };
        let row = vec![Cell::Text("x".repeat(10 * 1024)); 8];
        let cost = parallel_group_charge(&row, 1);
        let mut too_small = ParallelAggregates::new(cost - 1);
        assert_eq!(
            too_small
                .add_row(&plan, &input, crate::batch::RowRef::Cells(&row))
                .unwrap_err()
                .code,
            1037
        );
        let mut partial = ParallelAggregates::new(cost * 13 / 10);
        partial
            .add_row(&plan, &input, crate::batch::RowRef::Cells(&row))
            .unwrap();
        assert_eq!(partial.groups.len(), 1);
        partial
            .add_row(&plan, &input, crate::batch::RowRef::Cells(&row))
            .unwrap();
        let mut final_state = ParallelAggregates::new(cost - 1);
        assert_eq!(final_state.merge(&plan, partial).unwrap_err().code, 1037);
    }

    #[test]
    fn wide_keys_are_rejected_before_materialization() {
        let mut plan = plan(Kind::Int);
        plan.aggregates[0].operation = Operation::Count;
        let input = ParallelAggregateInput {
            groups: (0..8).collect(),
            columns: vec![None],
            projection: (0..8).collect(),
            integers: vec![None],
            mixed: vec![None],
        };
        let row = vec![Cell::Text("x".repeat(40 * 1024)); 8];
        let mut state = ParallelAggregates::new(512 * 1024);
        assert_eq!(
            state
                .add_row(&plan, &input, crate::batch::RowRef::Cells(&row))
                .unwrap_err()
                .code,
            1037
        );
        assert!(state.groups.is_empty());
        assert_eq!(state.used, 0);
    }

    #[test]
    fn repeated_decimal_merges_replace_payload_charge() {
        let plan = plan(Kind::Decimal(38, 0));
        let input = ParallelAggregateInput {
            groups: vec![0],
            columns: vec![Some(1)],
            projection: vec![0, 1],
            integers: vec![None],
            mixed: vec![None],
        };
        let row = [Cell::Int(1), Cell::Decimal("0".into())];
        let mut total = ParallelAggregates::new(parallel_group_charge(&row[..1], 1) + 4);
        let mut first_used = 0;
        for i in 0..100 {
            let mut partial = ParallelAggregates::new(10000);
            partial
                .add_row(&plan, &input, crate::batch::RowRef::Cells(&row))
                .unwrap();
            total.merge(&plan, partial).unwrap();
            if i == 0 {
                first_used = total.used;
            }
            assert_eq!(total.used, first_used);
        }
    }

    #[test]
    fn parallel_merge_moves_local_keys_and_retains_global_keys() {
        let plan = plan(Kind::Int);
        let input = ParallelAggregateInput {
            groups: vec![0],
            columns: vec![Some(1)],
            projection: vec![0, 1],
            integers: vec![None],
            mixed: vec![None],
        };
        let row = [Cell::Text("x".repeat(30 * 1024)), Cell::Int(1)];
        let partial = || {
            let mut state = ParallelAggregates::new(1_000_000);
            state
                .add_row(&plan, &input, crate::batch::RowRef::Cells(&row))
                .unwrap();
            state
        };
        let local = partial();
        let local_ptr = match &local.indices.keys().next().unwrap()[0] {
            Key::Text(value) => value.as_ptr(),
            _ => unreachable!(),
        };
        let mut global = ParallelAggregates::new(1_000_000);
        global.merge(&plan, local).unwrap();
        let global_ptr = match &global.indices.keys().next().unwrap()[0] {
            Key::Text(value) => value.as_ptr(),
            _ => unreachable!(),
        };
        let representative_ptr = match &global.groups[0].keys[0] {
            Cell::Text(value) => value.as_ptr(),
            _ => unreachable!(),
        };
        assert_eq!(global_ptr, local_ptr);
        global.merge(&plan, partial()).unwrap();
        assert!(
            matches!(&global.indices.keys().next().unwrap()[0], Key::Text(value) if value.as_ptr() == global_ptr)
        );
        assert!(
            matches!(&global.groups[0].keys[0], Cell::Text(value) if value.as_ptr() == representative_ptr)
        );
        assert_eq!(global.groups[0].values[0], Cell::Int(2));
    }

    #[test]
    fn parallel_date_keys_preserve_canonical_and_legacy_equality() {
        use crate::batch::{BatchValue, RowRef, canonical_date_days};
        let state = std::collections::hash_map::RandomState::new();
        let canonical = Cell::Date("1994-01-01".into());
        let legacy = Cell::Date("1994-1-1".into());
        let days = canonical_date_days("1994-01-01").unwrap();
        assert!(BatchValue::DateDays(days).equals_cell(&canonical).unwrap());
        assert!(!BatchValue::DateDays(days).equals_cell(&legacy).unwrap());
        assert!(BatchValue::Date("1994-1-1").equals_cell(&legacy).unwrap());
        assert_ne!(
            parallel_key_hash(
                RowRef::Cells(std::slice::from_ref(&canonical)),
                &[0],
                &state
            )
            .unwrap(),
            parallel_key_hash(RowRef::Cells(std::slice::from_ref(&legacy)), &[0], &state).unwrap()
        );
        let plan = plan(Kind::Int);
        let input = ParallelAggregateInput {
            groups: vec![0],
            columns: vec![Some(1)],
            projection: vec![0, 1],
            integers: vec![None],
            mixed: vec![None],
        };
        let mut global = ParallelAggregates::new(1_000_000);
        for date in [&canonical, &legacy, &canonical, &legacy] {
            let mut local = ParallelAggregates::new(1_000_000);
            let row = [date.clone(), Cell::Int(1)];
            local.add_row(&plan, &input, RowRef::Cells(&row)).unwrap();
            let index = &local.indices.keys().next().unwrap()[0];
            if date == &canonical {
                assert!(matches!(index, Key::DateDays(value) if *value == days));
            } else {
                assert!(matches!(index, Key::Date(value) if value == "1994-1-1"));
            }
            global.merge(&plan, local).unwrap();
        }
        assert_eq!(global.groups.len(), 2);
        assert_eq!(global.indices.get(&vec![Key::DateDays(days)]), Some(&0));
        assert_eq!(
            global.indices.get(&vec![Key::Date("1994-1-1".into())]),
            Some(&1)
        );
        assert_eq!(global.groups[0].values[0], Cell::Int(2));
        assert_eq!(global.groups[1].values[0], Cell::Int(2));
    }

    #[test]
    fn fixed_merge_reuses_wide_left_keys_and_values() {
        let plan = plan(Kind::Int);
        let mut left = record(1, 1, 1);
        left.keys = vec![Key::Text("x".repeat(30 * 1024)); 8];
        left.values = vec![Cell::Text("x".repeat(30 * 1024)); 8];
        let key_ptr = match &left.keys[0] {
            Key::Text(value) => value.as_ptr(),
            _ => unreachable!(),
        };
        let value_ptr = match &left.values[0] {
            Cell::Text(value) => value.as_ptr(),
            _ => unreachable!(),
        };
        let mut right = record(1, 1, 1);
        right.keys = left.keys.clone();
        right.values = left.values.clone();
        let merged = plan.merge_partial_records(left, right).unwrap();
        assert!(matches!(&merged.keys[0], Key::Text(value) if value.as_ptr() == key_ptr));
        assert!(matches!(&merged.values[0], Cell::Text(value) if value.as_ptr() == value_ptr));
        assert_eq!(merged.row[0], Cell::Int(2));
    }

    #[test]
    fn parallel_local_overflow_requires_sequential_retry() {
        for (kind, maximum, one) in [
            (Kind::Int, Cell::Int(i64::MAX), Cell::Int(1)),
            (
                Kind::Decimal(38, 0),
                Cell::Decimal("9".repeat(38)),
                Cell::Decimal("1".into()),
            ),
        ] {
            let expected = numeric_add(&kind, &maximum, &one).unwrap_err();
            let plan = plan(kind);
            let mut bytes = 0;
            let mut group = plan.group_partial(Vec::new(), &mut bytes).unwrap();
            plan.add_value(&mut group, 0, maximum.into(), &mut bytes)
                .unwrap();
            plan.add_value(&mut group, 0, one.into(), &mut bytes)
                .unwrap();
            let mut state = ParallelAggregates::new(MAX_RESULT / 4);
            state.groups.push(group);
            let actual = state.validate_partial(&plan, || Ok(())).unwrap_err();
            assert_eq!((actual.code, actual.state), (expected.code, expected.state));
        }
    }

    #[test]
    fn reduced_partial_states_preserve_prefix_overflow() {
        let maximum = i128::from(i64::MAX);
        let integer = plan(Kind::Int);
        assert_eq!(
            integer
                .merge_partial_records(record(maximum, maximum, maximum), record(1, 1, 1),)
                .map(|_| ())
                .unwrap_err()
                .code,
            1264
        );
        let combined = integer
            .merge_partial_records(record(maximum, maximum, maximum), record(-1, -1, -1))
            .unwrap();
        let combined = integer
            .merge_partial_records(combined, record(1, 1, 1))
            .unwrap();
        assert_eq!(combined.row[0], Cell::Int(i64::MAX));

        let maximum = "9".repeat(38);
        let decimal = plan(Kind::Decimal(38, 0));
        let signed = |value: &str| value.parse::<i128>().unwrap();
        assert!(
            decimal
                .merge_partial_records(
                    record(signed(&maximum), signed(&maximum), signed(&maximum)),
                    record(1, 1, 1),
                )
                .is_err()
        );
        let combined = decimal
            .merge_partial_records(
                record(signed(&maximum), signed(&maximum), signed(&maximum)),
                record(-1, -1, -1),
            )
            .unwrap();
        let combined = decimal
            .merge_partial_records(combined, record(1, 1, 1))
            .unwrap();
        assert_eq!(combined.row[0], Cell::Decimal(maximum));
    }

    #[test]
    fn reduced_partial_states_allow_a_wide_right_segment_with_a_valid_base() {
        let maximum = i128::from(i64::MAX);
        let integer = plan(Kind::Int);
        let combined = integer
            .merge_partial_records(
                record(-maximum, -maximum, 0),
                record(maximum + 1, 0, maximum + 1),
            )
            .unwrap();
        assert_eq!(combined.row[0], Cell::Int(1));
        assert_eq!(combined.row[2], Cell::Decimal((-maximum).to_string()));
        assert_eq!(combined.row[3], Cell::Decimal("1".into()));

        let maximum = "9".repeat(38);
        let decimal = plan(Kind::Decimal(38, 0));
        let signed = |value: &str| value.parse::<i128>().unwrap();
        let maximum = signed(&maximum);
        let combined = decimal
            .merge_partial_records(
                record(-maximum, -maximum, 0),
                record(maximum + 1, 0, maximum + 1),
            )
            .unwrap();
        assert_eq!(combined.row[0], Cell::Decimal("1".into()));
        assert_eq!(combined.row[2], Cell::Decimal((-maximum).to_string()));
        assert_eq!(combined.row[3], Cell::Decimal("1".into()));
    }

    #[test]
    fn reduced_partial_states_preserve_null_and_unsigned_sums() {
        let empty = || external::Record {
            keys: vec![Key::Int(1)],
            values: vec![Cell::Int(1)],
            row: vec![Cell::Null, Cell::Int(0), Cell::Null, Cell::Null],
            sequence: 0,
        };
        let integer = plan(Kind::Int);
        let combined = integer
            .merge_partial_records(empty(), record(3, 3, 3))
            .unwrap();
        assert_eq!(combined.row[0], Cell::Int(3));
        assert_eq!(combined.row[2], Cell::Decimal("3".into()));
        assert_eq!(combined.row[3], Cell::Decimal("3".into()));
        let combined = integer.merge_partial_records(empty(), combined).unwrap();
        assert_eq!(combined.row[0], Cell::Int(3));

        let unsigned = plan(Kind::Uint64);
        let value = |value| external::Record {
            keys: vec![Key::Int(1)],
            values: vec![Cell::Int(1)],
            row: vec![Cell::UInt(value), Cell::Int(0), Cell::Null, Cell::Null],
            sequence: 0,
        };
        let combined = unsigned.merge_partial_records(value(3), value(4)).unwrap();
        assert_eq!(combined.row[0], Cell::UInt(7));
        assert_eq!(combined.row[2], Cell::Null);
        assert_eq!(combined.row[3], Cell::Null);
    }

    #[test]
    fn reduced_partial_extrema_preserve_null_and_group_identity() {
        for operation in [Operation::Min, Operation::Max] {
            let mut extrema = plan(Kind::Int);
            extrema.aggregates[0].operation = operation;
            let value = |cell| external::Record {
                keys: vec![Key::Int(1)],
                values: vec![Cell::Int(1)],
                row: vec![cell, Cell::Int(0), Cell::Null, Cell::Null],
                sequence: 1,
            };
            let combined = extrema
                .merge_partial_records(value(Cell::Null), value(Cell::Int(4)))
                .unwrap();
            let combined = extrema
                .merge_partial_records(combined, value(Cell::Int(2)))
                .unwrap();
            let combined = extrema
                .merge_partial_records(combined, value(Cell::Null))
                .unwrap();
            let expected = if matches!(operation, Operation::Min) {
                2
            } else {
                4
            };
            assert_eq!(combined.row[0], Cell::Int(expected));
            assert_eq!(combined.values, vec![Cell::Int(1)]);
            assert!(
                extrema
                    .merge_partial_records(
                        value(Cell::Int(1)),
                        external::Record {
                            keys: vec![Key::Int(2)],
                            ..value(Cell::Int(2))
                        },
                    )
                    .is_err()
            );
        }
    }

    #[test]
    fn reduced_partial_mixed_aggregates_merge_two_key_groups() {
        let mut mixed = plan(Kind::Int);
        mixed.aggregates.clear();
        for operation in [
            Operation::Count,
            Operation::Sum,
            Operation::Avg,
            Operation::Min,
            Operation::Max,
        ] {
            let mut aggregate = plan(Kind::Int).aggregates.pop().unwrap();
            aggregate.operation = operation;
            mixed.aggregates.push(aggregate);
        }
        let record = |sum: i64, low: i64, high: i64| external::Record {
            keys: vec![Key::Int(1), Key::Null],
            values: vec![Cell::Int(1), Cell::Null],
            row: vec![
                Cell::Int(2),
                Cell::Decimal(sum.to_string()),
                Cell::Decimal(sum.to_string()),
                Cell::Int(low),
                Cell::Int(high),
                Cell::Int(0),
                Cell::Int(0),
                Cell::Int(2),
                Cell::Int(0),
                Cell::Int(0),
                Cell::Null,
                Cell::Decimal(low.to_string()),
                Cell::Decimal(low.to_string()),
                Cell::Null,
                Cell::Null,
                Cell::Null,
                Cell::Decimal(sum.to_string()),
                Cell::Decimal(sum.to_string()),
                Cell::Null,
                Cell::Null,
            ],
            sequence: 0,
        };
        let merged = mixed
            .merge_partial_records(record(5, 2, 3), record(9, 4, 5))
            .unwrap();
        assert_eq!(merged.values, vec![Cell::Int(1), Cell::Null]);
        assert_eq!(merged.row[0], Cell::Int(4));
        assert_eq!(merged.row[1], Cell::Int(14));
        assert_eq!(merged.row[2], Cell::Int(14));
        assert_eq!(merged.row[7], Cell::Int(4));
        assert_eq!(merged.row[3], Cell::Int(2));
        assert_eq!(merged.row[4], Cell::Int(5));
    }
}
