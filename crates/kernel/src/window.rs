//! Bounded ROW_NUMBER evaluation after filtering and before final projection.
use crate::context::EvalContext;
use crate::sort::{SortKey, compare_sort_values};
use crate::types::*;
use sqlparser::ast::*;
use std::{cmp::Ordering, ops::ControlFlow, sync::atomic::AtomicBool};

struct Window {
    partition: Vec<Expr>,
    order: Vec<SortKey>,
    output: usize,
}

pub(crate) struct Plan {
    source: Schema,
    selection: Option<Expr>,
    windows: Vec<Window>,
}

fn row_number(function: &Function) -> bool {
    function.over.is_some() && function.name.to_string().eq_ignore_ascii_case("row_number")
}

fn contains_in_current_query(expr: &Expr) -> bool {
    struct Find(usize);
    impl Visitor for Find {
        type Break = ();
        fn pre_visit_query(&mut self, _: &Query) -> ControlFlow<()> {
            self.0 += 1;
            ControlFlow::Continue(())
        }
        fn post_visit_query(&mut self, _: &Query) -> ControlFlow<()> {
            self.0 -= 1;
            ControlFlow::Continue(())
        }
        fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
            if self.0 == 0 && matches!(expr, Expr::Function(function) if row_number(function)) {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        }
    }
    expr.visit(&mut Find(0)).is_break()
}

pub(crate) fn needed(query: &Query) -> bool {
    struct Find(usize);
    impl Visitor for Find {
        type Break = ();
        fn pre_visit_query(&mut self, _: &Query) -> ControlFlow<()> {
            self.0 += 1;
            ControlFlow::Continue(())
        }
        fn post_visit_query(&mut self, _: &Query) -> ControlFlow<()> {
            self.0 -= 1;
            ControlFlow::Continue(())
        }
        fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
            if self.0 == 1 && matches!(expr, Expr::Function(function) if row_number(function)) {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        }
    }
    query.visit(&mut Find(0)).is_break()
}

fn schema(fields: Vec<Field>) -> Schema {
    Schema {
        fields,
        id: None,
        database_id: None,
        primary_id: None,
        primary: vec![],
        indexes: vec![],
        foreign_keys: vec![],
        sequence: None,
        created_time: None,
        comment: String::new(),
        view: false,
    }
}

struct Binder<'a, 'c> {
    source: &'a Schema,
    context: EvalContext<'c>,
    fields: Vec<Field>,
    windows: Vec<Window>,
    depth: usize,
    changed: bool,
}

impl Binder<'_, '_> {
    fn bind(&mut self, expr: &mut Expr) -> Result<()> {
        self.changed = false;
        if let ControlFlow::Break(error) = expr.visit(self) {
            return Err(error);
        }
        Ok(())
    }

    fn window(&self, function: &Function) -> Result<Window> {
        if !row_number(function) {
            return Err(Error::unsupported(
                "only ROW_NUMBER window functions are implemented",
            ));
        }
        let mut scalar = function.clone();
        scalar.over = None;
        if !crate::bind::args(&scalar)?.is_empty() {
            return Err(Error::unsupported("ROW_NUMBER requires no arguments"));
        }
        let Some(WindowType::WindowSpec(spec)) = &function.over else {
            return Err(Error::unsupported("named windows are not implemented"));
        };
        if spec.window_name.is_some() {
            return Err(Error::unsupported("named windows are not implemented"));
        }
        if spec.window_frame.is_some() {
            return Err(Error::unsupported(
                "ROW_NUMBER window frames are not implemented",
            ));
        }
        for expression in &spec.partition_by {
            let kind = crate::bind::validate_expr_in(expression, Some(self.source), self.context)?;
            crate::aggregate::scalar_key(&kind)?;
        }
        let mut order = Vec::with_capacity(spec.order_by.len());
        for item in &spec.order_by {
            if item.with_fill.is_some() {
                return Err(Error::unsupported(
                    "window ORDER BY WITH FILL is not implemented",
                ));
            }
            if crate::bind::validate_expr_in(&item.expr, Some(self.source), self.context)?
                == Kind::Json
            {
                return Err(Error::unsupported("JSON ordering is not implemented"));
            }
            order.push(SortKey::new(item.expr.clone(), item.asc, item.nulls_first));
        }
        Ok(Window {
            partition: spec.partition_by.clone(),
            order,
            output: self.source.fields.len() + self.fields.len(),
        })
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
        let Expr::Function(function) = expr else {
            return ControlFlow::Continue(());
        };
        if function.over.is_none() {
            return ControlFlow::Continue(());
        }
        match self.window(function) {
            Ok(window) => {
                let name = format!("__mors_window_{}", self.windows.len());
                self.fields.push(Field {
                    name: name.clone(),
                    kind: Kind::Int,
                    nullable: false,
                    auto_increment: false,
                    float_display: None,
                    sequence_slot: None,
                    default: None,
                    on_update: None,
                    comment: String::new(),
                });
                self.windows.push(window);
                *expr = Expr::Identifier(Ident::new(name));
                self.changed = true;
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
        return Err(Error::unsupported("only SELECT is implemented"));
    };
    if let Some(selection) = &select.selection {
        if contains_in_current_query(selection) {
            return Err(Error::unsupported("ROW_NUMBER in WHERE is not implemented"));
        }
        crate::bind::validate_predicate_in(selection, source, context)?;
    }
    let selection = select.selection.clone();
    let source = source.cloned().unwrap_or_else(|| schema(Vec::new()));
    let mut rewritten = query.clone();
    let SetExpr::Select(select) = rewritten.body.as_mut() else {
        unreachable!()
    };
    select.selection = None;
    let mut binder = Binder {
        source: &source,
        context,
        fields: Vec::new(),
        windows: Vec::new(),
        depth: 0,
        changed: false,
    };
    let mut projection = Vec::new();
    for item in std::mem::take(&mut select.projection) {
        match item {
            SelectItem::Wildcard(options) if options == WildcardAdditionalOptions::default() => {
                projection.extend(source.fields.iter().map(|field| SelectItem::ExprWithAlias {
                    expr: Expr::Identifier(Ident::new(&field.name)),
                    alias: Ident::new(&field.name),
                }));
            }
            SelectItem::UnnamedExpr(mut expr) => {
                let heading = crate::labels::expression(crate::bind::unparenthesized(&expr));
                binder.bind(&mut expr)?;
                if binder.changed {
                    projection.push(SelectItem::ExprWithAlias {
                        expr,
                        alias: Ident::with_quote('`', heading),
                    });
                } else {
                    projection.push(SelectItem::UnnamedExpr(expr));
                }
            }
            SelectItem::ExprWithAlias { mut expr, alias } => {
                binder.bind(&mut expr)?;
                projection.push(SelectItem::ExprWithAlias { expr, alias });
            }
            other => projection.push(other),
        }
    }
    select.projection = projection;
    if let Some(order) = &mut rewritten.order_by {
        for item in &mut order.exprs {
            binder.bind(&mut item.expr)?;
        }
    }
    if binder.windows.is_empty() {
        return Err(Error::unsupported(
            "ROW_NUMBER is only implemented in SELECT and ORDER BY",
        ));
    }
    let Binder {
        fields: window_fields,
        windows,
        ..
    } = binder;
    let mut fields = source.fields.clone();
    fields.extend(window_fields);
    Ok((
        rewritten,
        schema(fields),
        Plan {
            source,
            selection,
            windows,
        },
    ))
}

pub(crate) fn charge(bytes: &mut usize, row: &[Cell]) -> Result<()> {
    *bytes = bytes.saturating_add(
        serde_json::to_vec(row)
            .map_err(storage)?
            .len()
            .saturating_add(128),
    );
    if *bytes > MAX_RESULT {
        return Err(Error::resource("window state exceeds 4 MiB"));
    }
    Ok(())
}

impl Plan {
    pub(crate) fn selection(&self) -> Option<&Expr> {
        self.selection.as_ref()
    }

    pub(crate) fn source(&self) -> &Schema {
        &self.source
    }

    pub(crate) fn execute(
        &self,
        mut rows: Vec<(String, Row)>,
        bytes: &mut usize,
        context: EvalContext<'_>,
        cancel: &AtomicBool,
    ) -> Result<Vec<(String, Row)>> {
        for window in &self.windows {
            struct Ranked {
                index: usize,
                partition: Vec<crate::keys::EqualityKey>,
                order: Row,
            }
            let mut ranked = Vec::with_capacity(rows.len());
            for (index, (_, row)) in rows.iter().enumerate() {
                check_cancel(cancel)?;
                let partition_values = window
                    .partition
                    .iter()
                    .map(|expr| crate::expr::eval(expr, Some(&self.source), row, context))
                    .collect::<Result<Row>>()?;
                charge(bytes, &partition_values)?;
                let partition = partition_values
                    .iter()
                    .map(crate::keys::equality_key)
                    .collect::<Result<Vec<_>>>()?;
                let order = window
                    .order
                    .iter()
                    .map(|key| crate::expr::eval(&key.expression, Some(&self.source), row, context))
                    .collect::<Result<Row>>()?;
                charge(bytes, &order)?;
                ranked.push(Ranked {
                    index,
                    partition,
                    order,
                });
            }
            let mut comparison_error = None;
            ranked.sort_by(|a, b| {
                if let Err(error) = check_cancel(cancel) {
                    comparison_error.get_or_insert(error);
                    return Ordering::Equal;
                }
                match a.partition.cmp(&b.partition) {
                    Ordering::Equal => {}
                    ordering => return ordering,
                }
                for (index, key) in window.order.iter().enumerate() {
                    match compare_sort_values(&a.order[index], &b.order[index], key.direction) {
                        Ok(Ordering::Equal) => {}
                        Ok(ordering) => return ordering,
                        Err(error) => {
                            comparison_error.get_or_insert(error);
                            return Ordering::Equal;
                        }
                    }
                }
                a.index.cmp(&b.index)
            });
            if let Some(error) = comparison_error {
                return Err(error);
            }
            check_cancel(cancel)?;
            let mut number = 0i64;
            let mut previous: Option<Vec<crate::keys::EqualityKey>> = None;
            for item in ranked {
                if previous.as_deref() != Some(item.partition.as_slice()) {
                    number = 0;
                }
                number = number
                    .checked_add(1)
                    .ok_or_else(|| Error::resource("ROW_NUMBER exceeds int64"))?;
                let row = &mut rows[item.index].1;
                debug_assert_eq!(row.len(), window.output);
                row.push(Cell::Int(number));
                charge(bytes, &[Cell::Int(number)])?;
                previous = Some(item.partition);
            }
        }
        Ok(rows)
    }
}
