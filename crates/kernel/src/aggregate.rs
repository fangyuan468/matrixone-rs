//! Bounded grouping on the caller's rows; scalar projection/order stays in query.
use crate::bind::validate_expr_in;
use crate::context::EvalContext;
use crate::expr::{compare, eval, truth};
use crate::types::*;
use sqlparser::ast::*;
use std::{
    collections::{BTreeMap, BTreeSet, btree_map::Entry},
    ops::ControlFlow,
    sync::atomic::AtomicBool,
};

fn aggregate(expr: &Expr) -> bool {
    matches!(expr, Expr::Function(f) if matches!(f.name.to_string().to_ascii_lowercase().as_str(), "count" | "min" | "max" | "sum" | "avg"))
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
                *name = Ident::new(name.value.to_ascii_lowercase());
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
}
struct Aggregate {
    expression: Expr,
    argument: Option<Expr>,
    argument_kind: Option<Kind>,
    constant: Option<Cell>,
    operation: Operation,
    distinct: bool,
}

fn null_literal(expr: &Expr) -> bool {
    match expr {
        Expr::Value(Value::Null) => true,
        Expr::Nested(inner) => null_literal(inner),
        _ => false,
    }
}

fn aggregate_label(expr: &Expr) -> Option<String> {
    if !aggregate(expr) {
        return None;
    }
    let Expr::Function(function) = expr else {
        unreachable!()
    };
    let FunctionArguments::List(args) = &function.args else {
        return None;
    };
    let [FunctionArg::Unnamed(FunctionArgExpr::Expr(argument))] = args.args.as_slice() else {
        return None;
    };
    if args.duplicate_treatment == Some(DuplicateTreatment::All) {
        return None;
    }
    let distinct = args.duplicate_treatment == Some(DuplicateTreatment::Distinct);
    if !distinct && !null_literal(argument) {
        return None;
    }
    let argument = if null_literal(argument) {
        "null".into()
    } else {
        argument.to_string()
    };
    Some(format!(
        "{}({}{})",
        function.name,
        if distinct { "distinct " } else { "" },
        argument
    ))
}

// The current scalar binder represents these boolean expressions as integers.
fn boolean_expression(expr: &Expr) -> bool {
    match expr {
        Expr::Nested(inner) => boolean_expression(inner),
        Expr::Value(Value::Boolean(_))
        | Expr::IsNull(_)
        | Expr::IsNotNull(_)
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
    depth: usize,
}
impl Binder<'_, '_> {
    fn field(&mut self, kind: Kind) -> Expr {
        let name = format!("__mors_group_{}", self.fields.len());
        self.fields.push(Field {
            name: name.clone(),
            kind,
            nullable: true,
            auto_increment: false,
            sequence_slot: None,
            default: None,
        });
        Expr::Identifier(Ident::new(name))
    }
    fn bind(&mut self, expr: &mut Expr) -> Result<()> {
        if let ControlFlow::Break(error) = expr.visit(self) {
            return Err(error);
        }
        Ok(())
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
        if let Some(index) = self
            .plan
            .groups
            .iter()
            .position(|key| normalized(key) == normalized(expr))
        {
            *expr = Expr::Identifier(Ident::new(&self.fields[index].name));
            return ControlFlow::Continue(());
        }
        if !aggregate(expr) {
            if matches!(expr, Expr::Identifier(_) | Expr::CompoundIdentifier(_)) {
                return ControlFlow::Break(Error::new(
                    1055,
                    "42000",
                    "column must appear in GROUP BY or an aggregate",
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
            if !args.clauses.is_empty() || f.to_string() != format!("{}{}", f.name, f.args) {
                return Err(Error::unsupported("aggregate modifier is not implemented"));
            }
            let operation = match f.name.to_string().to_ascii_lowercase().as_str() {
                "count" => Operation::Count,
                "min" => Operation::Min,
                "max" => Operation::Max,
                "sum" => Operation::Sum,
                "avg" => Operation::Avg,
                _ => unreachable!(),
            };
            let distinct = args.duplicate_treatment == Some(DuplicateTreatment::Distinct);
            let argument = match args.args.as_slice() {
                [FunctionArg::Unnamed(FunctionArgExpr::Wildcard)]
                    if matches!(operation, Operation::Count)
                        && args.duplicate_treatment.is_none() =>
                {
                    None
                }
                [FunctionArg::Unnamed(FunctionArgExpr::Expr(expr))] => Some(expr.clone()),
                _ => {
                    return Err(Error::unsupported(
                        "aggregate requires one expression, or COUNT(*)",
                    ));
                }
            };
            let mut kind = argument
                .as_ref()
                .map(|a| validate_expr_in(a, self.source, self.context))
                .transpose()?;
            let mut constant = None;
            if matches!(operation, Operation::Sum | Operation::Avg) {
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
            if distinct || !matches!(operation, Operation::Count) {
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
                if matches!(operation, Operation::Count) {
                    Kind::Int
                } else if matches!(operation, Operation::Sum | Operation::Avg) {
                    numeric_result(operation, kind.as_ref().unwrap())
                } else {
                    kind.unwrap()
                },
            ))
        })();
        match result {
            Ok((argument, operation, distinct, argument_kind, constant, kind)) => {
                self.plan.aggregates.push(Aggregate {
                    expression: expr.clone(),
                    argument,
                    argument_kind,
                    constant,
                    operation,
                    distinct: distinct && !matches!(operation, Operation::Min | Operation::Max),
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
) -> Result<(Query, Schema, Plan)> {
    let SetExpr::Select(select) = query.body.as_ref() else {
        unreachable!()
    };
    if let Some(selection) = &select.selection {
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
                        .any(|f| f.name.eq_ignore_ascii_case(&name.value))
                }) =>
            {
                select
                    .projection
                    .iter()
                    .find_map(|p| match p {
                        SelectItem::ExprWithAlias { expr, alias }
                            if alias.value.eq_ignore_ascii_case(&name.value) =>
                        {
                            Some(expr.clone())
                        }
                        _ => None,
                    })
                    .unwrap_or_else(|| key.clone())
            }
            _ => key.clone(),
        };
        let kind = validate_expr_in(&resolved, source, context)?;
        scalar_key(&kind)?;
        binder.field(kind);
        binder.plan.groups.push(resolved);
    }
    let mut rewritten = query.clone();
    let SetExpr::Select(select) = rewritten.body.as_mut() else {
        unreachable!()
    };
    for projection in &mut select.projection {
        let (expr, alias) = match projection {
            SelectItem::UnnamedExpr(expr) => {
                let label = match expr {
                    Expr::Identifier(name) => name.value.clone(),
                    _ => aggregate_label(expr).unwrap_or_else(|| expr.to_string()),
                };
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
        binder.bind(having)?;
    }
    if let Some(order) = &mut rewritten.order_by {
        for item in &mut order.exprs {
            if let Expr::Value(Value::Number(n, _)) = &item.expr
                && n.bytes().all(|c| c.is_ascii_digit())
            {
                let index = n
                    .parse::<usize>()
                    .ok()
                    .and_then(|n| n.checked_sub(1))
                    .ok_or_else(|| bad("invalid ORDER BY position"))?;
                let Some(SelectItem::ExprWithAlias { expr, .. }) = select.projection.get(index)
                else {
                    return Err(bad("invalid ORDER BY position"));
                };
                item.expr = expr.clone();
                continue;
            }
            if let Expr::Identifier(name) = &item.expr
                && select.projection.iter().any(|p| matches!(p, SelectItem::ExprWithAlias { alias, .. } if alias.value.eq_ignore_ascii_case(&name.value))) {
                continue;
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
        primary: None,
        indexes: Vec::new(),
        sequence: None,
        view: false,
    };
    Ok((rewritten, schema, binder.plan))
}

// A typed equality key avoids string conversion collisions and groups both zeros.
// Input expression kinds are fixed by binding; mixed numeric coercion is not added here.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Key {
    Null,
    Int(i64),
    UInt(u64),
    Float(u64),
    Decimal(String),
    Date(String),
    DateTime(String),
    Timestamp(String),
    Time(i64),
    Text(String),
}
pub(crate) fn key(value: &Cell) -> Result<Key> {
    Ok(match value {
        Cell::Null => Key::Null,
        Cell::Int(v) => Key::Int(*v),
        Cell::UInt(v) => Key::UInt(*v),
        Cell::Float(v) if v.is_finite() => Key::Float(if *v == 0.0 { 0 } else { v.to_bits() }),
        Cell::Decimal(v) => Key::Decimal(v.clone()),
        Cell::Date(v) => Key::Date(v.clone()),
        Cell::DateTime(v) => Key::DateTime(v.clone()),
        Cell::Timestamp(v) => Key::Timestamp(v.clone()),
        Cell::Time(v) => Key::Time(*v),
        Cell::Text(v) => Key::Text(v.clone()),
        _ => return Err(Error::unsupported("aggregate key must be a finite scalar")),
    })
}
pub(crate) fn payload(value: &Cell) -> usize {
    match value {
        Cell::Text(v)
        | Cell::Decimal(v)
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

fn numeric_add(kind: &Kind, slot: &Cell, value: &Cell) -> Result<Cell> {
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

struct Group {
    keys: Row,
    values: Row,
    counts: Vec<i64>,
    seen: Vec<BTreeSet<Key>>,
}
impl Plan {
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
        })
    }
    pub(crate) fn execute(
        &self,
        input: Vec<(String, Row)>,
        source: Option<&Schema>,
        selection: Option<&Expr>,
        context: EvalContext<'_>,
        cancel: &AtomicBool,
    ) -> Result<Vec<(String, Row)>> {
        let mut groups = BTreeMap::<Vec<Key>, Group>::new();
        let mut bytes = 0;
        if self.groups.is_empty() {
            groups.insert(Vec::new(), self.group(Vec::new(), &mut bytes)?);
        }
        for (_, row) in input {
            check_cancel(cancel)?;
            if let Some(selection) = selection
                && truth(eval(selection, source, &row, context)?)? != Some(true)
            {
                continue;
            }
            let values = self
                .groups
                .iter()
                .map(|e| eval(e, source, &row, context))
                .collect::<Result<Row>>()?;
            let keys = values.iter().map(key).collect::<Result<Vec<_>>>()?;
            let group = match groups.entry(keys) {
                Entry::Vacant(entry) => entry.insert(self.group(values, &mut bytes)?),
                Entry::Occupied(entry) => entry.into_mut(),
            };
            for (index, aggregate) in self.aggregates.iter().enumerate() {
                let value = if let Some(value) = &aggregate.constant {
                    value.clone()
                } else {
                    aggregate
                        .argument
                        .as_ref()
                        .map(|a| eval(a, source, &row, context))
                        .transpose()?
                        .unwrap_or(Cell::Int(1))
                };
                if value == Cell::Null {
                    continue;
                }
                if aggregate.distinct {
                    let key = key(&value)?;
                    if group.seen[index].contains(&key) {
                        continue;
                    }
                    charge(&mut bytes, 128 + payload(&value))?;
                    group.seen[index].insert(key);
                }
                let slot = &mut group.values[index];
                match aggregate.operation {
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
                            charge(&mut bytes, payload(&value).saturating_sub(payload(slot)))?;
                            *slot = value;
                        }
                    }
                    Operation::Sum | Operation::Avg => {
                        let kind = aggregate.argument_kind.as_ref().unwrap();
                        let next = numeric_add(kind, slot, &value)?;
                        charge(&mut bytes, payload(&next).saturating_sub(payload(slot)))?;
                        *slot = next;
                        if matches!(aggregate.operation, Operation::Avg) {
                            group.counts[index] = group.counts[index]
                                .checked_add(1)
                                .ok_or_else(|| bad("AVG count overflow"))?;
                        }
                    }
                }
            }
        }
        groups
            .into_values()
            .map(|mut group| {
                check_cancel(cancel)?;
                for (index, aggregate) in self.aggregates.iter().enumerate() {
                    if matches!(aggregate.operation, Operation::Avg) {
                        group.values[index] = finish_avg(
                            aggregate.argument_kind.as_ref().unwrap(),
                            &group.values[index],
                            group.counts[index],
                        )?;
                    }
                }
                group.keys.append(&mut group.values);
                Ok((String::new(), group.keys))
            })
            .collect()
    }
}
