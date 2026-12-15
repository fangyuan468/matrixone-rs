//! Bounded window evaluation after filtering and before final projection.
use crate::context::EvalContext;
use crate::sort::{SortKey, compare_sort_values};
use crate::types::*;
use sqlparser::ast::*;
use std::{cmp::Ordering, ops::ControlFlow, sync::atomic::AtomicBool};

#[derive(Clone)]
enum EvalSlot {
    Column(usize),
    Expr(Box<Expr>),
}

impl EvalSlot {
    fn resolve(source: &Schema, expr: &Expr) -> Self {
        match crate::bind::unparenthesized(expr) {
            Expr::Identifier(ident) => {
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

    fn eval_borrowed<'a>(
        &self,
        source: &Schema,
        row: &'a [Cell],
        context: EvalContext<'_>,
        scratch: &'a mut Cell,
    ) -> Result<&'a Cell> {
        match self {
            Self::Column(index) => Ok(&row[*index]),
            Self::Expr(expr) => {
                *scratch = crate::expr::eval(expr, Some(source), row, context)?;
                Ok(scratch)
            }
        }
    }

    fn eval_owned(&self, source: &Schema, row: &[Cell], context: EvalContext<'_>) -> Result<Cell> {
        match self {
            Self::Column(index) => Ok(row[*index].clone()),
            Self::Expr(expr) => crate::expr::eval(expr, Some(source), row, context),
        }
    }
}

struct WindowOrder {
    slot: EvalSlot,
    direction: crate::sort::SortDirection,
}

#[derive(Clone)]
enum WindowKind {
    RowNumber,
    CountStar,
    Count(EvalSlot),
    Sum { slot: EvalSlot, out_kind: Kind },
    FirstValue(EvalSlot),
    Min(EvalSlot),
    Max(EvalSlot),
}

impl WindowKind {
    fn arg_slot(&self) -> Option<&EvalSlot> {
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

struct Window {
    kind: WindowKind,
    partition: Vec<EvalSlot>,
    order: Vec<WindowOrder>,
    output: usize,
}

pub(crate) struct Plan {
    source: Schema,
    selection: Option<Expr>,
    windows: Vec<Window>,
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
                let out_kind = crate::aggregate::decimal_sum_result(&input_kind);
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
                crate::aggregate::scalar_key(&out_kind)?;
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
            crate::aggregate::scalar_key(&kind)?;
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
        let field_name = format!("__mors_window_{}", self.windows.len());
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

fn estimated_row_bytes(row: &[Cell]) -> usize {
    let cells = row
        .iter()
        .map(|cell| crate::aggregate::payload(cell).saturating_add(16))
        .fold(0usize, usize::saturating_add);
    cells.saturating_add(128)
}

pub(crate) fn charge(bytes: &mut usize, row: &[Cell]) -> Result<()> {
    *bytes = bytes.saturating_add(estimated_row_bytes(row));
    if *bytes > MAX_RESULT {
        return Err(Error::resource("window state exceeds 4 MiB"));
    }
    Ok(())
}

struct RankedItem<P> {
    index: usize,
    partition: P,
    order: Row,
    arg: Cell,
}

fn sum_add(acc: &mut Cell, arg: Cell, out_kind: &Kind) -> Result<()> {
    if matches!(arg, Cell::Null) {
        return Ok(());
    }
    match out_kind {
        Kind::Int => {
            let add = match arg {
                Cell::Int(v) => i128::from(v),
                Cell::UInt(v) => i128::from(v),
                Cell::Float(v) => v as i128,
                _ => return Err(bad("invalid SUM window operand")),
            };
            let cur = match *acc {
                Cell::Null => 0i128,
                Cell::Int(v) => i128::from(v),
                _ => unreachable!(),
            };
            let next = cur
                .checked_add(add)
                .and_then(|v| i64::try_from(v).ok())
                .ok_or_else(|| bad("integer SUM overflow"))?;
            *acc = Cell::Int(next);
        }
        Kind::Uint64 => {
            let add = match arg {
                Cell::UInt(v) => v,
                Cell::Int(v) if v >= 0 => v as u64,
                _ => return Err(bad("invalid unsigned SUM window operand")),
            };
            let cur = match *acc {
                Cell::Null => 0u64,
                Cell::UInt(v) => v,
                _ => unreachable!(),
            };
            *acc = Cell::UInt(
                cur.checked_add(add)
                    .ok_or_else(|| bad("unsigned SUM overflow"))?,
            );
        }
        Kind::Float => {
            let add = match arg {
                Cell::Float(v) => v,
                Cell::Int(v) => v as f64,
                Cell::UInt(v) => v as f64,
                Cell::Decimal(ref s) => s.parse::<f64>().unwrap_or(f64::NAN),
                _ => return Err(bad("invalid float SUM window operand")),
            };
            let cur = match *acc {
                Cell::Null => 0.0,
                Cell::Float(v) => v,
                _ => unreachable!(),
            };
            *acc = Cell::Float(cur + add);
        }
        Kind::Decimal(p, s) => {
            let coerced = crate::decimal::coerce(arg, *p, *s)?;
            match (std::mem::replace(acc, Cell::Null), coerced) {
                (Cell::Null, val) => *acc = val,
                (Cell::Decimal(left), Cell::Decimal(right)) => {
                    *acc = crate::decimal::aggregate_add(&left, &right, *p, *s)?;
                }
                _ => return Err(bad("invalid DECIMAL SUM window operand")),
            }
        }
        _ => return Err(bad("invalid SUM window output type")),
    }
    Ok(())
}

fn push_window_cell(
    row: &mut Row,
    expected_len: usize,
    value: Cell,
    bytes: &mut usize,
) -> Result<()> {
    debug_assert_eq!(row.len(), expected_len);
    *bytes = bytes.saturating_add(crate::aggregate::payload(&value).saturating_add(16));
    if *bytes > MAX_RESULT {
        return Err(Error::resource("window state exceeds 4 MiB"));
    }
    row.push(value);
    Ok(())
}

fn assign_window_values<P: Ord>(
    mut ranked: Vec<RankedItem<P>>,
    rows: &mut [(String, Row)],
    window: &Window,
    bytes: &mut usize,
    cancel: &AtomicBool,
) -> Result<()> {
    check_cancel(cancel)?;
    let mut comparison_error = None;
    let mut checks = 0u32;
    ranked.sort_by(|a, b| {
        checks = checks.wrapping_add(1);
        if checks & 1023 == 0
            && let Err(error) = check_cancel(cancel)
        {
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
    let mut p_start = 0usize;
    while p_start < ranked.len() {
        let mut p_end = p_start + 1;
        while p_end < ranked.len() && ranked[p_end].partition == ranked[p_start].partition {
            p_end += 1;
        }
        match &window.kind {
            WindowKind::RowNumber => {
                for (offset, item) in ranked[p_start..p_end].iter().enumerate() {
                    let number = i64::try_from(offset + 1)
                        .map_err(|_| Error::resource("ROW_NUMBER exceeds int64"))?;
                    push_window_cell(
                        &mut rows[item.index].1,
                        window.output,
                        Cell::Int(number),
                        bytes,
                    )?;
                }
            }
            WindowKind::FirstValue(_) => {
                let first = ranked[p_start].arg.clone();
                for item in &ranked[p_start..p_end] {
                    push_window_cell(&mut rows[item.index].1, window.output, first.clone(), bytes)?;
                }
            }
            WindowKind::CountStar
            | WindowKind::Count(_)
            | WindowKind::Sum { .. }
            | WindowKind::Min(_)
            | WindowKind::Max(_) => {
                let mut acc = match &window.kind {
                    WindowKind::CountStar | WindowKind::Count(_) => Cell::Int(0),
                    _ => Cell::Null,
                };
                if window.order.is_empty() {
                    for item in &ranked[p_start..p_end] {
                        fold_window_acc(&window.kind, &mut acc, item.arg.clone())?;
                    }
                    for item in &ranked[p_start..p_end] {
                        push_window_cell(
                            &mut rows[item.index].1,
                            window.output,
                            acc.clone(),
                            bytes,
                        )?;
                    }
                } else {
                    let mut peer_start = p_start;
                    while peer_start < p_end {
                        let mut peer_end = peer_start + 1;
                        while peer_end < p_end && ranked[peer_end].order == ranked[peer_start].order
                        {
                            peer_end += 1;
                        }
                        for item in &ranked[peer_start..peer_end] {
                            fold_window_acc(&window.kind, &mut acc, item.arg.clone())?;
                        }
                        for item in &ranked[peer_start..peer_end] {
                            push_window_cell(
                                &mut rows[item.index].1,
                                window.output,
                                acc.clone(),
                                bytes,
                            )?;
                        }
                        peer_start = peer_end;
                    }
                }
            }
        }
        p_start = p_end;
    }
    Ok(())
}

fn fold_window_acc(kind: &WindowKind, acc: &mut Cell, arg: Cell) -> Result<()> {
    match kind {
        WindowKind::CountStar => {
            if let Cell::Int(n) = *acc {
                *acc = Cell::Int(
                    n.checked_add(1)
                        .ok_or_else(|| Error::resource("COUNT exceeds int64"))?,
                );
            }
        }
        WindowKind::Count(_) => {
            if !matches!(arg, Cell::Null)
                && let Cell::Int(n) = *acc
            {
                *acc = Cell::Int(
                    n.checked_add(1)
                        .ok_or_else(|| Error::resource("COUNT exceeds int64"))?,
                );
            }
        }
        WindowKind::Sum { out_kind, .. } => sum_add(acc, arg, out_kind)?,
        WindowKind::Min(_) => {
            if !matches!(arg, Cell::Null) {
                match *acc {
                    Cell::Null => *acc = arg,
                    ref cur if crate::expr::compare(&arg, cur)? == Ordering::Less => *acc = arg,
                    _ => {}
                }
            }
        }
        WindowKind::Max(_) => {
            if !matches!(arg, Cell::Null) {
                match *acc {
                    Cell::Null => *acc = arg,
                    ref cur if crate::expr::compare(&arg, cur)? == Ordering::Greater => *acc = arg,
                    _ => {}
                }
            }
        }
        WindowKind::RowNumber | WindowKind::FirstValue(_) => unreachable!(),
    }
    Ok(())
}

fn eval_arg(
    window: &Window,
    source: &Schema,
    row: &[Cell],
    context: EvalContext<'_>,
    bytes: &mut usize,
) -> Result<Cell> {
    let Some(slot) = window.kind.arg_slot() else {
        return Ok(Cell::Null);
    };
    let val = slot.eval_owned(source, row, context)?;
    *bytes = bytes.saturating_add(crate::aggregate::payload(&val).saturating_add(16));
    if *bytes > MAX_RESULT {
        return Err(Error::resource("window state exceeds 4 MiB"));
    }
    Ok(val)
}

fn eval_order_keys(
    source: &Schema,
    row: &[Cell],
    order: &[WindowOrder],
    context: EvalContext<'_>,
    bytes: &mut usize,
) -> Result<Row> {
    let mut keys = Vec::with_capacity(order.len());
    let mut key_bytes = 128usize;
    for item in order {
        let val = item.slot.eval_owned(source, row, context)?;
        key_bytes = key_bytes.saturating_add(crate::aggregate::payload(&val).saturating_add(16));
        keys.push(val);
    }
    *bytes = bytes.saturating_add(key_bytes);
    if *bytes > MAX_RESULT {
        return Err(Error::resource("window state exceeds 4 MiB"));
    }
    Ok(keys)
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
        if rows.is_empty() {
            return Ok(rows);
        }
        let eval_cache = crate::context::EvaluationCache::default();
        let eval_context = EvalContext {
            evaluation_cache: context.evaluation_cache.or(Some(&eval_cache)),
            ..context
        };
        let mut scratch = Cell::Null;
        for window in &self.windows {
            match window.partition.as_slice() {
                [] => {
                    let mut ranked = Vec::with_capacity(rows.len());
                    for (index, (_, row)) in rows.iter().enumerate() {
                        if index & 1023 == 0 {
                            check_cancel(cancel)?;
                        }
                        let order =
                            eval_order_keys(&self.source, row, &window.order, eval_context, bytes)?;
                        let arg = eval_arg(window, &self.source, row, eval_context, bytes)?;
                        ranked.push(RankedItem {
                            index,
                            partition: (),
                            order,
                            arg,
                        });
                    }
                    assign_window_values(ranked, &mut rows, window, bytes, cancel)?;
                }
                [slot] => {
                    let mut ranked = Vec::with_capacity(rows.len());
                    for (index, (_, row)) in rows.iter().enumerate() {
                        if index & 1023 == 0 {
                            check_cancel(cancel)?;
                        }
                        let part_cell =
                            slot.eval_borrowed(&self.source, row, eval_context, &mut scratch)?;
                        *bytes = bytes.saturating_add(
                            crate::aggregate::payload(part_cell).saturating_add(144),
                        );
                        if *bytes > MAX_RESULT {
                            return Err(Error::resource("window state exceeds 4 MiB"));
                        }
                        let partition = crate::keys::equality_key(part_cell)?;
                        let order =
                            eval_order_keys(&self.source, row, &window.order, eval_context, bytes)?;
                        let arg = eval_arg(window, &self.source, row, eval_context, bytes)?;
                        ranked.push(RankedItem {
                            index,
                            partition,
                            order,
                            arg,
                        });
                    }
                    assign_window_values(ranked, &mut rows, window, bytes, cancel)?;
                }
                slots => {
                    let mut ranked = Vec::with_capacity(rows.len());
                    for (index, (_, row)) in rows.iter().enumerate() {
                        if index & 1023 == 0 {
                            check_cancel(cancel)?;
                        }
                        let mut partition = Vec::with_capacity(slots.len());
                        let mut part_bytes = 128usize;
                        for slot in slots {
                            let cell =
                                slot.eval_borrowed(&self.source, row, eval_context, &mut scratch)?;
                            part_bytes = part_bytes
                                .saturating_add(crate::aggregate::payload(cell).saturating_add(16));
                            partition.push(crate::keys::equality_key(cell)?);
                        }
                        *bytes = bytes.saturating_add(part_bytes);
                        if *bytes > MAX_RESULT {
                            return Err(Error::resource("window state exceeds 4 MiB"));
                        }
                        let order =
                            eval_order_keys(&self.source, row, &window.order, eval_context, bytes)?;
                        let arg = eval_arg(window, &self.source, row, eval_context, bytes)?;
                        ranked.push(RankedItem {
                            index,
                            partition,
                            order,
                            arg,
                        });
                    }
                    assign_window_values(ranked, &mut rows, window, bytes, cancel)?;
                }
            }
        }
        Ok(rows)
    }
}
