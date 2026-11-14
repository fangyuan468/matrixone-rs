//! Bounded multi-source SELECT over the caller's transaction snapshot.
use crate::context::EvalContext;
use crate::expr::{eval, truth};
use crate::schema::table_name;
use crate::storage::View;
use crate::types::*;
use sqlparser::ast::*;
use std::{ops::ControlFlow, sync::atomic::AtomicBool};

const MAX_PAIRS: usize = 1_000_000;
const MAX_PAIR_BYTES: usize = 128 * 1024 * 1024;

struct Source {
    alias: String,
    fields: Vec<Field>,
}

struct Binder<'a> {
    sources: &'a [Source],
    aliases: &'a [String],
    alias_first: bool,
}
impl Binder<'_> {
    fn column(&self, qualifier: Option<&Ident>, column: &Ident) -> Result<Option<Ident>> {
        if qualifier.is_none()
            && self.alias_first
            && self
                .aliases
                .iter()
                .any(|a| crate::schema::name_eq(a, &column.value))
        {
            return Ok(None);
        }
        let mut matches = Vec::new();
        let mut offset = 0;
        let mut seen_source = false;
        for source in self.sources {
            if qualifier.is_none_or(|q| crate::schema::name_eq(&source.alias, &q.value)) {
                seen_source = true;
                for (i, field) in source.fields.iter().enumerate() {
                    if crate::schema::name_eq(&field.name, &column.value) {
                        matches.push(offset + i);
                    }
                }
            }
            offset += source.fields.len();
        }
        if let Some(qualifier) = qualifier
            && !seen_source
        {
            return Err(Error::new(
                20301,
                "HY000",
                format!(
                    "invalid input: missing FROM-clause entry for table '{}'",
                    qualifier.value
                ),
            ));
        }
        if matches.len() > 1 {
            return Err(Error::new(
                20301,
                "HY000",
                format!(
                    "invalid input: ambiguous column reference to '{}'",
                    column.value
                ),
            ));
        }
        if let Some(index) = matches.first() {
            return Ok(Some(Ident::new(format!("__mors_join_{index}"))));
        }
        if qualifier.is_none()
            && self
                .aliases
                .iter()
                .any(|a| crate::schema::name_eq(a, &column.value))
        {
            return Ok(None);
        }
        Err(Error::new(
            20301,
            "HY000",
            if qualifier.is_some() {
                format!("invalid input: column '{}' does not exist", column.value)
            } else {
                format!("invalid input: column {} does not exist", column.value)
            },
        ))
    }
    fn bind(&self, expr: &mut Expr) -> Result<()> {
        struct VisitColumns<'a, 'b> {
            binder: &'a Binder<'b>,
            depth: usize,
        }
        impl VisitorMut for VisitColumns<'_, '_> {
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
                let found = match expr {
                    Expr::Identifier(name)
                        if !(name.quote_style.is_none() && name.value.starts_with('@')) =>
                    {
                        self.binder.column(None, name)
                    }
                    Expr::CompoundIdentifier(parts)
                        if !parts.first().is_some_and(|p| {
                            p.quote_style.is_none() && p.value.starts_with('@')
                        }) =>
                    {
                        if !(2..=3).contains(&parts.len()) {
                            return ControlFlow::Break(Error::unsupported(
                                "qualified column is not implemented",
                            ));
                        }
                        self.binder
                            .column(Some(&parts[parts.len() - 2]), parts.last().unwrap())
                    }
                    _ => return ControlFlow::Continue(()),
                };
                match found {
                    Ok(Some(column)) => *expr = Expr::Identifier(column),
                    Ok(None) => (),
                    Err(error) => return ControlFlow::Break(error),
                }
                ControlFlow::Continue(())
            }
        }
        if let ControlFlow::Break(error) = expr.visit(&mut VisitColumns {
            binder: self,
            depth: 0,
        }) {
            return Err(error);
        }
        Ok(())
    }
}

fn schema(sources: &[Source]) -> Schema {
    let mut fields = Vec::new();
    for source in sources {
        for field in &source.fields {
            let mut field = field.clone();
            field.name = format!("__mors_join_{}", fields.len());
            fields.push(field);
        }
    }
    Schema {
        fields,
        id: None,
        database_id: None,
        primary_id: None,
        primary: vec![],
        indexes: vec![],
        sequence: None,
        view: false,
    }
}

#[derive(Clone, Copy)]
enum Mode {
    Inner,
    Left,
    Right,
    Full,
}
struct Step {
    mode: Mode,
    condition: Option<Expr>,
}

fn row_size(row: &Row) -> usize {
    let payload: usize = row
        .iter()
        .map(|cell| match cell {
            Cell::Decimal(s)
            | Cell::Date(s)
            | Cell::DateTime(s)
            | Cell::Timestamp(s)
            | Cell::Json(s)
            | Cell::Text(s) => s.len(),
            Cell::Vector(v) => v.len().saturating_mul(4),
            Cell::Vector64(v) => v.len().saturating_mul(8),
            _ => 0,
        })
        .sum();
    std::mem::size_of::<Row>()
        .saturating_add(row.len().saturating_mul(std::mem::size_of::<Cell>()))
        .saturating_add(payload)
}
fn push(rows: &mut Vec<Row>, row: Row, bytes: &mut usize) -> Result<()> {
    *bytes = bytes.saturating_add(row_size(&row));
    if *bytes > MAX_RESULT {
        return Err(Error::resource("join intermediate exceeds 4 MiB"));
    }
    rows.push(row);
    Ok(())
}
enum Input<'a> {
    Stored(String),
    Derived(&'a Query),
    Generated(Option<crate::series::Plan>),
    Applied(crate::series::Source<'a>),
}

pub(crate) type DerivedExecutor<'a> = dyn Fn(&Query, bool, usize) -> Result<(Reply, Schema)> + 'a;
pub(crate) type SystemExecutor<'a> = dyn Fn(&str) -> Result<Option<Vec<(String, Row)>>> + 'a;

fn scan(
    view: &View<'_>,
    input: &Input<'_>,
    cancel: &AtomicBool,
    depth: usize,
    execute_derived: Option<&DerivedExecutor<'_>>,
    execute_system: &SystemExecutor<'_>,
) -> Result<Vec<Row>> {
    let mut result = Vec::new();
    let mut bytes = 0;
    let rows = match input {
        Input::Stored(name) => match execute_system(name)? {
            Some(rows) => rows,
            None => view.rows(name, cancel, None)?,
        },
        Input::Derived(query) => execute_derived
            .ok_or_else(|| bad("derived source execution is unavailable"))?(
            query,
            false,
            depth + 1,
        )?
        .0
        .rows
        .into_iter()
        .map(|row| (String::new(), row))
        .collect(),
        Input::Generated(plan) => plan
            .as_ref()
            .expect("generated scan during preparation")
            .rows(cancel)?,
        Input::Applied(_) => return Err(bad("correlated source requires its left row")),
    };
    for (_, row) in rows {
        check_cancel(cancel)?;
        push(&mut result, row, &mut bytes)?;
    }
    Ok(result)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn select(
    query: &Query,
    view: &View<'_>,
    context: EvalContext<'_>,
    cancel: &AtomicBool,
    prepare: bool,
    depth: usize,
    execute_derived: Option<&DerivedExecutor<'_>>,
    execute_system: &SystemExecutor<'_>,
) -> Result<(Reply, Schema)> {
    let apply = crate::series::is_apply(query);
    let tables = crate::sql::sources(query)?;
    let bound_apply = if apply {
        let left = &tables[0];
        let left_schema =
            view.schema(&table_name(crate::sql::relation(left)?, context.database)?)?;
        let TableFactor::Table {
            name: object,
            alias,
            ..
        } = &left.relation
        else {
            unreachable!()
        };
        let alias = alias
            .as_ref()
            .map(|alias| alias.name.value.clone())
            .unwrap_or_else(|| object.0.last().unwrap().value.clone());
        let left_sources = [Source {
            alias,
            fields: left_schema.fields,
        }];
        let binder = Binder {
            sources: &left_sources,
            aliases: &[],
            alias_first: false,
        };
        let mut bound = tables[1].clone();
        let TableFactor::Table {
            args: Some(args), ..
        } = &mut bound.relation
        else {
            unreachable!()
        };
        for arg in &mut args.args {
            let FunctionArg::Unnamed(FunctionArgExpr::Expr(expr)) = arg else {
                unreachable!()
            };
            binder.bind(expr)?;
        }
        Some(bound)
    } else {
        None
    };
    let mut sources = Vec::new();
    let mut inputs = Vec::new();
    for (index, original_table) in tables.iter().enumerate() {
        let table = if apply && index == 1 {
            bound_apply.as_ref().unwrap()
        } else {
            original_table
        };
        let (alias, source_schema, input) = if apply && index == 1 {
            let series = crate::series::source(table)?.unwrap();
            let left_schema = schema(&sources);
            let (_, source_schema) = series.plan_at(context, true, Some(&left_schema), &[])?;
            let alias = series.alias.clone();
            (alias, source_schema, Input::Applied(series))
        } else if let Some(series) = crate::series::source(table)? {
            let (generated, source_schema) = series.plan(context, prepare)?;
            (series.alias, source_schema, Input::Generated(generated))
        } else if let Some((inner, alias)) = crate::sql::derived_source(table)? {
            if depth >= 8 {
                return Err(Error::resource("more than 8 nested derived tables"));
            }
            let (_, source_schema) = execute_derived
                .ok_or_else(|| bad("derived source preparation is unavailable"))?(
                inner,
                true,
                depth + 1,
            )?;
            let source_schema = crate::sql::aliased_schema(source_schema, alias)?;
            // An empty alias permits unqualified binding without exposing a synthetic qualifier.
            (
                alias.map_or_else(String::new, |alias| alias.name.value.clone()),
                source_schema,
                Input::Derived(inner),
            )
        } else {
            let name = table_name(crate::sql::relation(table)?, context.database)?;
            let source_schema = view.schema(&name)?;
            if source_schema.view {
                return Err(Error::unsupported("joining views is not implemented"));
            }
            let TableFactor::Table {
                name: object,
                alias,
                ..
            } = &table.relation
            else {
                unreachable!()
            };
            let alias = alias
                .as_ref()
                .map(|a| a.name.value.clone())
                .unwrap_or_else(|| object.0.last().unwrap().value.clone());
            (alias, source_schema, Input::Stored(name))
        };
        if !alias.is_empty()
            && sources
                .iter()
                .any(|s: &Source| crate::schema::name_eq(&s.alias, &alias))
        {
            return Err(Error::new(
                20301,
                "HY000",
                format!("invalid input: table '{alias}' specified more than once"),
            ));
        }
        sources.push(Source {
            alias,
            fields: source_schema.fields,
        });
        inputs.push(input);
    }
    let combined = schema(&sources);
    let mut rewritten = query.clone();
    let SetExpr::Select(original) = query.body.as_ref() else {
        unreachable!()
    };
    let SetExpr::Select(select) = rewritten.body.as_mut() else {
        unreachable!()
    };
    let aliases: Vec<String> = select
        .projection
        .iter()
        .filter_map(|p| match p {
            SelectItem::ExprWithAlias { alias, .. } => Some(alias.value.clone()),
            _ => None,
        })
        .collect();
    let binder = Binder {
        sources: &sources,
        aliases: &[],
        alias_first: false,
    };
    let mut projection = Vec::new();
    for item in &select.projection {
        match item {
            SelectItem::Wildcard(options) | SelectItem::QualifiedWildcard(_, options)
                if *options == WildcardAdditionalOptions::default() =>
            {
                let qualifier = match item {
                    SelectItem::QualifiedWildcard(name, _) if (1..=2).contains(&name.0.len()) => {
                        Some(name.0.last().unwrap())
                    }
                    SelectItem::QualifiedWildcard(_, _) => {
                        return Err(Error::unsupported("qualified wildcard is not implemented"));
                    }
                    _ => None,
                };
                let mut offset = 0;
                let mut found = false;
                for source in &sources {
                    if qualifier.is_none_or(|q| crate::schema::name_eq(&source.alias, &q.value)) {
                        found = true;
                        for (i, field) in source.fields.iter().enumerate() {
                            projection.push(SelectItem::ExprWithAlias {
                                expr: Expr::Identifier(Ident::new(format!(
                                    "__mors_join_{}",
                                    offset + i
                                ))),
                                alias: Ident::with_quote('`', &field.name),
                            });
                        }
                    }
                    offset += source.fields.len();
                }
                if !found {
                    return Err(Error::new(
                        20301,
                        "HY000",
                        format!(
                            "invalid input: missing FROM-clause entry for table '{}'",
                            qualifier.unwrap().value
                        ),
                    ));
                }
            }
            SelectItem::UnnamedExpr(expr) => {
                let heading = crate::bind::unparenthesized(expr);
                let label = match expr {
                    Expr::Identifier(id) => id.value.clone(),
                    Expr::CompoundIdentifier(parts) => parts.last().unwrap().value.clone(),
                    _ => crate::string_functions::label(heading)
                        .unwrap_or_else(|| heading.to_string()),
                };
                let mut expr = expr.clone();
                binder.bind(&mut expr)?;
                projection.push(SelectItem::ExprWithAlias {
                    expr,
                    alias: Ident::with_quote('`', label),
                });
            }
            SelectItem::ExprWithAlias { expr, alias } => {
                let mut expr = expr.clone();
                binder.bind(&mut expr)?;
                projection.push(SelectItem::ExprWithAlias {
                    expr,
                    alias: alias.clone(),
                });
            }
            _ => return Err(Error::unsupported("projection is not implemented")),
        }
    }
    select.projection = projection;
    if let Some(expr) = &mut select.selection {
        binder.bind(expr)?;
    }
    let alias_binder = Binder {
        sources: &sources,
        aliases: &aliases,
        alias_first: false,
    };
    if let GroupByExpr::Expressions(keys, _) = &mut select.group_by {
        for key in keys {
            alias_binder.bind(key)?;
        }
    }
    if let Some(expr) = &mut select.having {
        alias_binder.bind(expr)?;
    }
    if let Some(order) = &mut rewritten.order_by {
        let order_binder = Binder {
            sources: &sources,
            aliases: &aliases,
            alias_first: true,
        };
        for item in &mut order.exprs {
            let original = item.expr.clone();
            order_binder.bind(&mut item.expr)?;
            if matches!(original, Expr::Identifier(_) | Expr::CompoundIdentifier(_))
                && original != item.expr
            {
                // Do not let an output alias shadow a bound source field.
                item.expr = Expr::Nested(Box::new(item.expr.clone()));
            }
        }
    }
    if let Some(limit) = &mut rewritten.limit {
        binder.bind(limit)?;
    }
    let mut steps = Vec::new();
    let mut visible = 1;
    for table in &original.from {
        if visible > 1 {
            steps.push(Step {
                mode: Mode::Inner,
                condition: None,
            });
        }
        for join in &table.joins {
            visible += 1;
            let (mode, condition) = match &join.join_operator {
                JoinOperator::CrossJoin | JoinOperator::Inner(JoinConstraint::None) => {
                    (Mode::Inner, None)
                }
                JoinOperator::CrossApply if apply => (Mode::Inner, None),
                JoinOperator::Inner(JoinConstraint::On(expr)) => (Mode::Inner, Some(expr.clone())),
                JoinOperator::LeftOuter(JoinConstraint::On(expr)) => {
                    (Mode::Left, Some(expr.clone()))
                }
                JoinOperator::RightOuter(JoinConstraint::On(expr)) => {
                    (Mode::Right, Some(expr.clone()))
                }
                JoinOperator::FullOuter(JoinConstraint::On(expr)) => {
                    (Mode::Full, Some(expr.clone()))
                }
                _ => unreachable!(),
            };
            let condition = if let Some(mut expr) = condition {
                Binder {
                    sources: &sources[..visible],
                    aliases: &[],
                    alias_first: false,
                }
                .bind(&mut expr)?;
                crate::bind::validate_predicate_in(
                    &expr,
                    Some(&schema(&sources[..visible])),
                    context,
                )?;
                Some(expr)
            } else {
                None
            };
            steps.push(Step { mode, condition });
        }
        if original.from.len() > 1 {
            visible += 1;
        }
    }
    let input = || -> Result<Vec<(String, Row)>> {
        if apply {
            let left = scan(
                view,
                &inputs[0],
                cancel,
                depth,
                execute_derived,
                execute_system,
            )?;
            let Input::Applied(series) = &inputs[1] else {
                unreachable!()
            };
            let left_schema = schema(&sources[..1]);
            let mut output = Vec::new();
            let mut bytes = 0;
            let mut pairs = 0usize;
            let mut pair_bytes = 0usize;
            for left in left {
                let (generated, _) = series.plan_at(context, false, Some(&left_schema), &left)?;
                generated.unwrap().for_each(cancel, &mut |(_, right)| {
                    check_cancel(cancel)?;
                    pairs = pairs.saturating_add(1);
                    if pairs > MAX_PAIRS {
                        return Err(Error::resource("join exceeds 1000000 candidate pairs"));
                    }
                    pair_bytes = pair_bytes
                        .saturating_add(row_size(&left))
                        .saturating_add(row_size(&right));
                    if pair_bytes > MAX_PAIR_BYTES {
                        return Err(Error::resource("join candidate processing exceeds 128 MiB"));
                    }
                    let mut row = left.clone();
                    row.extend(right);
                    push(&mut output, row, &mut bytes)?;
                    Ok(true)
                })?;
            }
            return Ok(output.into_iter().map(|row| (String::new(), row)).collect());
        }
        let mut left = scan(
            view,
            &inputs[0],
            cancel,
            depth,
            execute_derived,
            execute_system,
        )?;
        let mut width = sources[0].fields.len();
        let mut pairs = 0usize;
        let mut pair_bytes = 0usize;
        for (index, step) in steps.iter().enumerate() {
            let right = scan(
                view,
                &inputs[index + 1],
                cancel,
                depth,
                execute_derived,
                execute_system,
            )?;
            let mut matched = vec![false; right.len()];
            let mut output = Vec::new();
            let mut bytes = 0;
            let current_schema = schema(&sources[..index + 2]);
            let mut pair = |l: &Row, r: &Row| -> Result<Option<Row>> {
                check_cancel(cancel)?;
                pairs = pairs.saturating_add(1);
                if pairs > MAX_PAIRS {
                    return Err(Error::resource("join exceeds 1000000 candidate pairs"));
                }
                pair_bytes = pair_bytes
                    .saturating_add(row_size(l))
                    .saturating_add(row_size(r));
                if pair_bytes > MAX_PAIR_BYTES {
                    return Err(Error::resource("join candidate processing exceeds 128 MiB"));
                }
                let mut row = l.clone();
                row.extend(r.iter().cloned());
                if let Some(condition) = &step.condition
                    && truth(eval(condition, Some(&current_schema), &row, context)?)? != Some(true)
                {
                    return Ok(None);
                }
                Ok(Some(row))
            };
            if matches!(step.mode, Mode::Right) {
                // RIGHT JOIN preserves the right source's outer-loop order.
                for r in &right {
                    let mut any = false;
                    for l in &left {
                        if let Some(row) = pair(l, r)? {
                            any = true;
                            push(&mut output, row, &mut bytes)?;
                        }
                    }
                    if !any {
                        let mut row = vec![Cell::Null; width];
                        row.extend(r.iter().cloned());
                        push(&mut output, row, &mut bytes)?;
                    }
                }
            } else {
                for l in &left {
                    let mut any = false;
                    for (i, r) in right.iter().enumerate() {
                        if let Some(row) = pair(l, r)? {
                            any = true;
                            matched[i] = true;
                            push(&mut output, row, &mut bytes)?;
                        }
                    }
                    if !any && matches!(step.mode, Mode::Left | Mode::Full) {
                        let mut row = l.clone();
                        row.extend(std::iter::repeat_n(
                            Cell::Null,
                            sources[index + 1].fields.len(),
                        ));
                        push(&mut output, row, &mut bytes)?;
                    }
                }
            }
            if matches!(step.mode, Mode::Full) {
                for (r, matched) in right.into_iter().zip(matched) {
                    if !matched {
                        check_cancel(cancel)?;
                        let mut row = vec![Cell::Null; width];
                        row.extend(r);
                        push(&mut output, row, &mut bytes)?;
                    }
                }
            }
            width += sources[index + 1].fields.len();
            left = output;
        }
        Ok(left.into_iter().map(|row| (String::new(), row)).collect())
    };
    if crate::aggregate::needed(&rewritten) {
        let labels = sources
            .iter()
            .flat_map(|source| {
                source
                    .fields
                    .iter()
                    .map(|field| format!("{}.{}", source.alias, field.name))
            })
            .collect::<Vec<_>>();
        let (grouped, output, plan) =
            crate::aggregate::plan(&rewritten, Some(&combined), context, &labels)?;
        let SetExpr::Select(select) = rewritten.body.as_ref() else {
            unreachable!()
        };
        return crate::query::json_result_metadata(
            &rewritten,
            Some(&combined),
            crate::query::select_rows(&grouped, Some(output), context, cancel, prepare, || {
                plan.execute(
                    input()?,
                    Some(&combined),
                    select.selection.as_ref(),
                    context,
                    cancel,
                )
            }),
        );
    }
    crate::query::json_result_metadata(
        &rewritten,
        Some(&combined),
        crate::query::select_rows(
            &rewritten,
            Some(combined.clone()),
            context,
            cancel,
            prepare,
            input,
        ),
    )
}
