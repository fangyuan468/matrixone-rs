//! Window definitions and binding for a single SELECT scope.
use crate::{
    context::EvalContext,
    sort::{SortDirection, SortKey},
    types::*,
};
use sqlparser::ast::*;
use std::ops::ControlFlow;

#[derive(Clone)]
pub(super) enum EvalSlot {
    Column(usize),
    Expr(Box<Expr>),
}

impl EvalSlot {
    fn resolve(source: &Schema, expr: &Expr) -> Self {
        match crate::bind::unparenthesized(expr) {
            Expr::Identifier(ident) if ident.quote_style == Some('[') => {
                let mut found = None;
                for (index, field) in source.fields.iter().enumerate() {
                    if crate::schema::name_eq(&field.name, &ident.value) {
                        if found.is_some() {
                            return Self::Expr(Box::new(expr.clone()));
                        }
                        found = Some(index);
                    }
                }
                found.map_or_else(|| Self::Expr(Box::new(expr.clone())), Self::Column)
            }
            _ => Self::Expr(Box::new(expr.clone())),
        }
    }

    pub(super) fn eval_borrowed<'a>(
        &self,
        source: &Schema,
        row: &'a [Cell],
        context: EvalContext<'_>,
        scratch: &'a mut Cell,
    ) -> Result<&'a Cell> {
        match self {
            Self::Column(index) => Ok(&row[*index]),
            Self::Expr(expr) => {
                *scratch = crate::expr::eval(expr, Some(source), row, context.for_bound_slots())?;
                Ok(scratch)
            }
        }
    }

    pub(super) fn eval_owned(
        &self,
        source: &Schema,
        row: &[Cell],
        context: EvalContext<'_>,
    ) -> Result<Cell> {
        match self {
            Self::Column(index) => Ok(row[*index].clone()),
            Self::Expr(expr) => {
                crate::expr::eval(expr, Some(source), row, context.for_bound_slots())
            }
        }
    }
}

pub(super) struct WindowOrder {
    pub(super) slot: EvalSlot,
    pub(super) direction: SortDirection,
}

#[derive(Clone)]
pub(super) enum WindowKind {
    RowNumber,
    CountStar,
    Count(EvalSlot),
    Sum { slot: EvalSlot, out_kind: Kind },
    FirstValue(EvalSlot),
    Min(EvalSlot),
    Max(EvalSlot),
}

impl WindowKind {
    pub(super) fn arg_slot(&self) -> Option<&EvalSlot> {
        match self {
            Self::RowNumber | Self::CountStar => None,
            Self::Count(slot)
            | Self::Sum { slot, .. }
            | Self::FirstValue(slot)
            | Self::Min(slot)
            | Self::Max(slot) => Some(slot),
        }
    }
}

pub(super) struct Window {
    pub(super) kind: WindowKind,
    pub(super) partition: Vec<EvalSlot>,
    pub(super) order: Vec<WindowOrder>,
    pub(super) output: usize,
}

pub(crate) struct WindowPlan {
    pub(super) source: Schema,
    pub(super) windows: Vec<Window>,
}

fn supported_window(function: &Function) -> bool {
    function.over.is_some()
        && matches!(
            function.name.to_string().to_ascii_lowercase().as_str(),
            "row_number" | "count" | "sum" | "first_value" | "min" | "max"
        )
}

pub(crate) fn contains_in_current_query(expr: &Expr) -> bool {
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
            if self.0 == 0 && matches!(expr, Expr::Function(function) if function.over.is_some()) {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        }
    }
    expr.visit(&mut Find(0)).is_break()
}

pub(in crate::execute) const WINDOW_SLOT_PREFIX: &str = "__mors_window_";

pub(in crate::execute) fn window_slot_name(idx: usize) -> String {
    format!("{WINDOW_SLOT_PREFIX}{idx}")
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
            if self.0 == 1 && matches!(expr, Expr::Function(function) if function.over.is_some()) {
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

    fn window(&self, function: &Function) -> Result<(Window, Field)> {
        if !supported_window(function) {
            return Err(Error::unsupported(
                "only ROW_NUMBER window functions are implemented",
            ));
        }
        let mut scalar = function.clone();
        scalar.over = None;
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
        if function.null_treatment.is_some() || !function.within_group.is_empty() {
            return Err(Error::unsupported(
                "window function modifier is not implemented",
            ));
        }
        let name = function.name.to_string().to_ascii_lowercase();
        let (kind, out_kind, nullable) = match name.as_str() {
            "row_number" => {
                if !crate::bind::args(&scalar)?.is_empty() {
                    return Err(Error::unsupported("ROW_NUMBER requires no arguments"));
                }
                (WindowKind::RowNumber, Kind::Int, false)
            }
            "count" => {
                let FunctionArguments::List(args) = &function.args else {
                    return Err(bad("COUNT window requires one argument"));
                };
                if args.duplicate_treatment.is_some() || !args.clauses.is_empty() {
                    return Err(Error::unsupported(
                        "window function modifier is not implemented",
                    ));
                }
                match args.args.as_slice() {
                    [FunctionArg::Unnamed(FunctionArgExpr::Wildcard)] => {
                        (WindowKind::CountStar, Kind::Int, false)
                    }
                    [FunctionArg::Unnamed(FunctionArgExpr::Expr(arg))] => {
                        if contains_in_current_query(arg) {
                            return Err(Error::unsupported(
                                "nested window functions are not implemented",
                            ));
                        }
                        crate::bind::validate_expr_in(arg, Some(self.source), self.context)?;
                        (
                            WindowKind::Count(EvalSlot::resolve(self.source, arg)),
                            Kind::Int,
                            false,
                        )
                    }
                    _ => {
                        return Err(Error::unsupported(
                            "window function modifier is not implemented",
                        ));
                    }
                }
            }
            "sum" => {
                let args = crate::bind::args(&scalar)?;
                let [arg] = args.as_slice() else {
                    return Err(bad("SUM window requires one argument"));
                };
                if contains_in_current_query(arg) {
                    return Err(Error::unsupported(
                        "nested window functions are not implemented",
                    ));
                }
                let input_kind =
                    if matches!(crate::bind::unparenthesized(arg), Expr::Value(Value::Null)) {
                        Kind::Int
                    } else {
                        crate::bind::validate_expr_in(arg, Some(self.source), self.context)?
                    };
                if !input_kind.is_number() && input_kind != Kind::Bool {
                    return Err(Error::unsupported("SUM window requires numeric argument"));
                }
                let out_kind = crate::aggregate::core::decimal_sum_result(&input_kind);
                let kind = WindowKind::Sum {
                    slot: EvalSlot::resolve(self.source, arg),
                    out_kind: out_kind.clone(),
                };
                (kind, out_kind, true)
            }
            "first_value" => {
                let args = crate::bind::args(&scalar)?;
                let [arg] = args.as_slice() else {
                    return Err(bad("FIRST_VALUE requires one argument"));
                };
                if contains_in_current_query(arg) {
                    return Err(Error::unsupported(
                        "nested window functions are not implemented",
                    ));
                }
                let out_kind = crate::bind::validate_expr_in(arg, Some(self.source), self.context)?;
                (
                    WindowKind::FirstValue(EvalSlot::resolve(self.source, arg)),
                    out_kind,
                    true,
                )
            }
            "min" | "max" => {
                let args = crate::bind::args(&scalar)?;
                let [arg] = args.as_slice() else {
                    return Err(bad("window aggregate requires one argument"));
                };
                if contains_in_current_query(arg) {
                    return Err(Error::unsupported(
                        "nested window functions are not implemented",
                    ));
                }
                let out_kind = crate::bind::validate_expr_in(arg, Some(self.source), self.context)?;
                crate::aggregate::core::scalar_key(&out_kind)?;
                let kind = if name == "min" {
                    WindowKind::Min(EvalSlot::resolve(self.source, arg))
                } else {
                    WindowKind::Max(EvalSlot::resolve(self.source, arg))
                };
                (kind, out_kind, true)
            }
            _ => unreachable!(),
        };
        for expression in &spec.partition_by {
            let kind = crate::bind::validate_expr_in(expression, Some(self.source), self.context)?;
            crate::aggregate::core::scalar_key(&kind)?;
        }
        let partition = spec
            .partition_by
            .iter()
            .map(|expr| EvalSlot::resolve(self.source, expr))
            .collect();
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
            let key = SortKey::new(item.expr.clone(), item.asc, item.nulls_first);
            order.push(WindowOrder {
                slot: EvalSlot::resolve(self.source, &key.expression),
                direction: key.direction,
            });
        }
        let field_name = window_slot_name(self.windows.len());
        let field = Field {
            origin_name: None,
            name: field_name,
            kind: out_kind,
            nullable,
            auto_increment: false,
            float_display: None,
            sequence_slot: None,
            default: None,
            on_update: None,
            comment: String::new(),
        };
        let window = Window {
            kind,
            partition,
            order,
            output: self.source.fields.len() + self.fields.len(),
        };
        Ok((window, field))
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
            Ok((window, field)) => {
                let name = field.name.clone();
                self.fields.push(field);
                self.windows.push(window);
                *expr = Expr::Identifier(crate::bind::columns::bound_ident(name));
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
) -> Result<(Query, Schema, WindowPlan)> {
    let SetExpr::Select(select) = query.body.as_ref() else {
        return Err(Error::unsupported("only SELECT is implemented"));
    };
    if let Some(selection) = &select.selection {
        if contains_in_current_query(selection) {
            return Err(Error::unsupported("ROW_NUMBER in WHERE is not implemented"));
        }
        crate::bind::validate_predicate_in(selection, source, context)?;
    }
    let source = source.cloned().unwrap_or_else(|| schema(Vec::new()));
    let mut rewritten = query.clone();
    let SetExpr::Select(select) = rewritten.body.as_mut() else {
        unreachable!()
    };
    select.selection = None;
    let mut binder = Binder {
        source: &source,
        context: context.for_bound_slots(),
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
                    expr: Expr::Identifier(crate::bind::columns::bound_ident(&field.name)),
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
    Ok((rewritten, schema(fields), WindowPlan { source, windows }))
}
