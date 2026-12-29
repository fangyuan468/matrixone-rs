//! Bounded and spill-capable window evaluation for the vectorized executor.
use std::{cmp::Ordering, ops::ControlFlow, sync::atomic::AtomicBool};

use sqlparser::ast::*;

use super::{
    physical::{ChunkGather, ExecContext, PhysicalOp, SORT_HEADROOM_BYTES, sort_spill_threshold},
    spill::ExternalSortRuns,
};
use crate::{
    batch::{DataChunk, lease::Reservation},
    context::EvalContext,
    sort::{SortDirection, SortKey, compare_sort_values},
    types::*,
};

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
    direction: SortDirection,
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

pub(crate) struct WindowPlan {
    source: Schema,
    windows: Vec<Window>,
}

type RowEmit<'a> = &'a mut dyn FnMut(Row) -> Result<()>;
type RowFeed<'a> = &'a mut dyn FnMut(RowEmit<'_>) -> Result<()>;

impl WindowPlan {}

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
    Ok((rewritten, schema(fields), WindowPlan { source, windows }))
}

fn estimated_cell_bytes(cell: &Cell) -> usize {
    crate::aggregate::core::payload(cell).saturating_add(16)
}

fn estimated_row_bytes(row: &[Cell]) -> usize {
    let cells = row
        .iter()
        .map(estimated_cell_bytes)
        .fold(0usize, usize::saturating_add);
    cells.saturating_add(128)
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

fn initial_acc(kind: &WindowKind) -> Cell {
    match kind {
        WindowKind::CountStar | WindowKind::Count(_) => Cell::Int(0),
        _ => Cell::Null,
    }
}

fn keys_equal(left: &[Cell], right: &[Cell], dirs: &[SortDirection]) -> Result<bool> {
    if left.len() != right.len() {
        return Ok(false);
    }
    for ((a, b), dir) in left.iter().zip(right).zip(dirs) {
        if compare_sort_values(a, b, *dir)? != Ordering::Equal {
            return Ok(false);
        }
    }
    Ok(true)
}

fn sort_key_runs(
    rows: &mut [(Vec<Cell>, Vec<Cell>)],
    directions: &[SortDirection],
    cancel: &AtomicBool,
) -> Result<()> {
    let workers = crate::cpu_pool::effective_worker_limit();
    if workers > 1 && rows.len() >= 4096 {
        let chunk_count = workers.min(rows.len() / 2048).max(1);
        if chunk_count > 1 {
            let chunk_size = rows.len().div_ceil(chunk_count);
            let mut first_err: Option<Error> = None;
            std::thread::scope(|scope| {
                let mut handles = Vec::with_capacity(chunk_count);
                for chunk in rows.chunks_mut(chunk_size) {
                    handles
                        .push(scope.spawn(move || sort_key_runs_serial(chunk, directions, cancel)));
                }
                for handle in handles {
                    match handle.join() {
                        Ok(Ok(())) => {}
                        Ok(Err(e)) => {
                            if first_err.is_none() {
                                first_err = Some(e);
                            }
                        }
                        Err(_) => {
                            if first_err.is_none() {
                                first_err =
                                    Some(Error::new(1105, "HY000", "window sort worker panicked"));
                            }
                        }
                    }
                }
            });
            if let Some(error) = first_err {
                return Err(error);
            }
            // Merge sorted chunks in place via a final timsort pass (O(n) on k sorted runs).
            return sort_key_runs_serial(rows, directions, cancel);
        }
    }
    sort_key_runs_serial(rows, directions, cancel)
}

fn sort_key_runs_serial(
    rows: &mut [(Vec<Cell>, Vec<Cell>)],
    directions: &[SortDirection],
    cancel: &AtomicBool,
) -> Result<()> {
    let mut compare_error = None;
    let mut checks = 0u32;
    rows.sort_by(|(ka, _), (kb, _)| {
        checks = checks.wrapping_add(1);
        if checks & 1023 == 0
            && let Err(error) = check_cancel(cancel)
        {
            compare_error.get_or_insert(error);
            return Ordering::Equal;
        }
        for ((a, b), dir) in ka.iter().zip(kb).zip(directions) {
            match compare_sort_values(a, b, *dir) {
                Ok(Ordering::Equal) => {}
                Ok(ord) => return ord,
                Err(error) => {
                    compare_error.get_or_insert(error);
                    return Ordering::Equal;
                }
            }
        }
        Ordering::Equal
    });
    if let Some(error) = compare_error {
        return Err(error);
    }
    Ok(())
}

struct RankedItem<P> {
    index: usize,
    partition: P,
    order: Row,
    arg: Cell,
}

fn assign_window_values<P: Ord>(
    mut ranked: Vec<RankedItem<P>>,
    rows: &mut [Row],
    tickets: &mut Vec<Reservation>,
    budget: &crate::batch::lease::Budget,
    window: &Window,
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
    let mut push_cell = |row_idx: usize, value: Cell| -> Result<()> {
        debug_assert_eq!(rows[row_idx].len(), window.output);
        tickets.push(budget.reserve(estimated_cell_bytes(&value))?);
        rows[row_idx].push(value);
        Ok(())
    };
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
                    push_cell(item.index, Cell::Int(number))?;
                }
            }
            WindowKind::FirstValue(_) => {
                let first = ranked[p_start].arg.clone();
                for item in &ranked[p_start..p_end] {
                    push_cell(item.index, first.clone())?;
                }
            }
            WindowKind::CountStar
            | WindowKind::Count(_)
            | WindowKind::Sum { .. }
            | WindowKind::Min(_)
            | WindowKind::Max(_) => {
                let mut acc = initial_acc(&window.kind);
                if window.order.is_empty() {
                    for item in &ranked[p_start..p_end] {
                        fold_window_acc(&window.kind, &mut acc, item.arg.clone())?;
                    }
                    for item in &ranked[p_start..p_end] {
                        push_cell(item.index, acc.clone())?;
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
                            push_cell(item.index, acc.clone())?;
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

impl WindowPlan {
    pub(super) fn execute(
        &self,
        input: &PhysicalOp,
        output_schema: &Schema,
        exec: &ExecContext<'_, '_, '_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        let context = exec
            .eval_env
            .context
            .ok_or_else(|| Error::unsupported("window execution requires EvalContext"))?;
        let mut gather = ChunkGather::new(output_schema.clone(), exec.budget);
        let base_width = self.source.fields.len();
        let win_exec = exec.without_limit_stop();
        self.execute_with_feed(
            context,
            exec.budget,
            exec.cancel,
            &mut |push_row| {
                input.execute(&win_exec, &mut |chunk| {
                    check_cancel(exec.cancel)?;
                    let count = chunk.selected().len();
                    for row_idx in 0..count {
                        let physical = chunk.selected().get(row_idx)? as usize;
                        let mut row = Vec::with_capacity(base_width + self.windows.len());
                        for col in chunk.columns().iter().take(base_width) {
                            row.push(col.value(physical)?.into_cell());
                        }
                        push_row(row)?;
                    }
                    Ok(())
                })
            },
            &mut |row| gather.push_cells(&row, exec.cancel, sink),
        )?;
        gather.flush(exec.cancel, sink)
    }

    fn execute_with_feed(
        &self,
        context: EvalContext<'_>,
        budget: &crate::batch::lease::Budget,
        cancel: &AtomicBool,
        feed: RowFeed<'_>,
        emit: RowEmit<'_>,
    ) -> Result<()> {
        let eval_cache = crate::context::EvaluationCache::default();
        let eval_context = EvalContext {
            evaluation_cache: context.evaluation_cache.or(Some(&eval_cache)),
            ..context
        };
        if self.windows.len() == 1 {
            return self.execute_single(&self.windows[0], budget, cancel, eval_context, feed, emit);
        }
        self.execute_multi(budget, cancel, eval_context, feed, emit)
    }

    fn execute_single(
        &self,
        window: &Window,
        budget: &crate::batch::lease::Budget,
        cancel: &AtomicBool,
        eval_context: EvalContext<'_>,
        feed: RowFeed<'_>,
        emit: RowEmit<'_>,
    ) -> Result<()> {
        let part_len = window.partition.len();
        let order_len = window.order.len();
        let asc = SortDirection {
            ascending: true,
            nulls_first: true,
        };
        let mut directions = Vec::with_capacity(part_len + order_len + 1);
        directions.resize(part_len, asc);
        directions.extend(window.order.iter().map(|o| o.direction));
        directions.push(asc);

        let threshold = sort_spill_threshold(budget);
        let mut in_mem: Vec<(Vec<Cell>, Vec<Cell>)> = Vec::new();
        let mut tickets: Vec<Reservation> = Vec::new();
        let mut buffered_bytes = 0usize;
        let mut runs: Option<ExternalSortRuns> = None;
        let mut row_seq = 0i64;

        feed(&mut |row| {
            check_cancel(cancel)?;
            let mut keys = Vec::with_capacity(part_len + order_len + 1);
            for slot in &window.partition {
                keys.push(slot.eval_owned(&self.source, &row, eval_context)?);
            }
            for ord in &window.order {
                keys.push(ord.slot.eval_owned(&self.source, &row, eval_context)?);
            }
            keys.push(Cell::Int(row_seq));
            row_seq = row_seq.saturating_add(1);

            let bytes = estimated_row_bytes(&row).saturating_add(estimated_row_bytes(&keys));
            tickets.push(budget.reserve(bytes)?);
            buffered_bytes = buffered_bytes.saturating_add(bytes);
            in_mem.push((keys, row));

            if buffered_bytes >= threshold || budget.available() < SORT_HEADROOM_BYTES {
                sort_key_runs(&mut in_mem, &directions, cancel)?;
                let spill_runs = match runs.as_mut() {
                    Some(r) => r,
                    None => runs.insert(ExternalSortRuns::new()?),
                };
                spill_runs.write_run(std::mem::take(&mut in_mem))?;
                tickets.clear();
                buffered_bytes = 0;
            }
            Ok(())
        })?;

        let part_dirs = &directions[..part_len];
        let order_dirs = &directions[part_len..part_len + order_len];
        let mut current_part: Option<Vec<Cell>> = None;
        let mut current_order: Option<Vec<Cell>> = None;
        let mut row_num = 0i64;
        let mut first_val: Option<Cell> = None;
        let mut acc = initial_acc(&window.kind);
        let mut pending_rows: Vec<Vec<Cell>> = Vec::new();
        let mut pending_tickets: Vec<Reservation> = Vec::new();

        fn flush_pending(
            pending: &mut Vec<Vec<Cell>>,
            p_tickets: &mut Vec<Reservation>,
            val: &Cell,
            emit: &mut dyn FnMut(Row) -> Result<()>,
        ) -> Result<()> {
            for mut r in pending.drain(..) {
                r.push(val.clone());
                emit(r)?;
            }
            p_tickets.clear();
            Ok(())
        }

        let mut process_row = |keys: Vec<Cell>, mut row: Vec<Cell>| -> Result<()> {
            let (part_key, rest) = keys.split_at(part_len);
            let order_key = &rest[..order_len];
            let same_part = match current_part.as_deref() {
                Some(prev) => keys_equal(prev, part_key, part_dirs)?,
                None => false,
            };
            if !same_part {
                if !pending_rows.is_empty() {
                    flush_pending(&mut pending_rows, &mut pending_tickets, &acc, emit)?;
                }
                current_part = Some(part_key.to_vec());
                current_order = None;
                row_num = 0;
                first_val = None;
                acc = initial_acc(&window.kind);
            }
            match &window.kind {
                WindowKind::RowNumber => {
                    row_num = row_num
                        .checked_add(1)
                        .ok_or_else(|| Error::resource("ROW_NUMBER exceeds int64"))?;
                    row.push(Cell::Int(row_num));
                    emit(row)?;
                }
                WindowKind::FirstValue(slot) => {
                    let val = match &first_val {
                        Some(v) => v.clone(),
                        None => {
                            let v = slot.eval_owned(&self.source, &row, eval_context)?;
                            first_val = Some(v.clone());
                            v
                        }
                    };
                    row.push(val);
                    emit(row)?;
                }
                WindowKind::CountStar
                | WindowKind::Count(_)
                | WindowKind::Sum { .. }
                | WindowKind::Min(_)
                | WindowKind::Max(_) => {
                    let arg = match window.kind.arg_slot() {
                        Some(slot) => slot.eval_owned(&self.source, &row, eval_context)?,
                        None => Cell::Null,
                    };
                    if order_len == 0 {
                        fold_window_acc(&window.kind, &mut acc, arg)?;
                        pending_tickets.push(budget.reserve(estimated_row_bytes(&row))?);
                        pending_rows.push(row);
                    } else {
                        let same_order = match current_order.as_deref() {
                            Some(prev) => keys_equal(prev, order_key, order_dirs)?,
                            None => false,
                        };
                        if !same_order && !pending_rows.is_empty() {
                            flush_pending(&mut pending_rows, &mut pending_tickets, &acc, emit)?;
                        }
                        current_order = Some(order_key.to_vec());
                        fold_window_acc(&window.kind, &mut acc, arg)?;
                        pending_tickets.push(budget.reserve(estimated_row_bytes(&row))?);
                        pending_rows.push(row);
                    }
                }
            }
            Ok(())
        };

        if let Some(mut spill_runs) = runs {
            if !in_mem.is_empty() {
                sort_key_runs(&mut in_mem, &directions, cancel)?;
                spill_runs.write_run(std::mem::take(&mut in_mem))?;
                tickets.clear();
            }
            spill_runs.merge_with_keys(&directions, budget, cancel, process_row)?;
        } else {
            sort_key_runs(&mut in_mem, &directions, cancel)?;
            for (keys, row) in in_mem {
                process_row(keys, row)?;
            }
            tickets.clear();
        }
        if !pending_rows.is_empty() {
            flush_pending(&mut pending_rows, &mut pending_tickets, &acc, emit)?;
        }
        Ok(())
    }

    fn execute_multi(
        &self,
        budget: &crate::batch::lease::Budget,
        cancel: &AtomicBool,
        eval_context: EvalContext<'_>,
        feed: RowFeed<'_>,
        emit: RowEmit<'_>,
    ) -> Result<()> {
        let mut rows: Vec<Row> = Vec::new();
        let mut tickets: Vec<Reservation> = Vec::new();
        feed(&mut |mut row| {
            check_cancel(cancel)?;
            row.reserve(self.windows.len());
            tickets.push(budget.reserve(estimated_row_bytes(&row))?);
            rows.push(row);
            Ok(())
        })?;
        if rows.is_empty() {
            return Ok(());
        }

        let mut scratch = Cell::Null;
        for window in &self.windows {
            let mut rank_tickets: Vec<Reservation> = Vec::new();
            match window.partition.as_slice() {
                [] => {
                    let mut ranked = Vec::with_capacity(rows.len());
                    for (index, row) in rows.iter().enumerate() {
                        if index & 1023 == 0 {
                            check_cancel(cancel)?;
                        }
                        let mut order = Vec::with_capacity(window.order.len());
                        for item in &window.order {
                            order.push(item.slot.eval_owned(&self.source, row, eval_context)?);
                        }
                        let arg = match window.kind.arg_slot() {
                            Some(slot) => slot.eval_owned(&self.source, row, eval_context)?,
                            None => Cell::Null,
                        };
                        let bytes =
                            estimated_row_bytes(&order).saturating_add(estimated_cell_bytes(&arg));
                        rank_tickets.push(budget.reserve(bytes)?);
                        ranked.push(RankedItem {
                            index,
                            partition: (),
                            order,
                            arg,
                        });
                    }
                    assign_window_values(ranked, &mut rows, &mut tickets, budget, window, cancel)?;
                }
                [slot] => {
                    let mut ranked = Vec::with_capacity(rows.len());
                    for (index, row) in rows.iter().enumerate() {
                        if index & 1023 == 0 {
                            check_cancel(cancel)?;
                        }
                        let part_cell =
                            slot.eval_borrowed(&self.source, row, eval_context, &mut scratch)?;
                        let partition = crate::keys::equality_key(part_cell)?;
                        let mut order = Vec::with_capacity(window.order.len());
                        for item in &window.order {
                            order.push(item.slot.eval_owned(&self.source, row, eval_context)?);
                        }
                        let arg = match window.kind.arg_slot() {
                            Some(slot) => slot.eval_owned(&self.source, row, eval_context)?,
                            None => Cell::Null,
                        };
                        let bytes = estimated_cell_bytes(part_cell)
                            .saturating_add(estimated_row_bytes(&order))
                            .saturating_add(estimated_cell_bytes(&arg));
                        rank_tickets.push(budget.reserve(bytes)?);
                        ranked.push(RankedItem {
                            index,
                            partition,
                            order,
                            arg,
                        });
                    }
                    assign_window_values(ranked, &mut rows, &mut tickets, budget, window, cancel)?;
                }
                slots => {
                    let mut ranked = Vec::with_capacity(rows.len());
                    for (index, row) in rows.iter().enumerate() {
                        if index & 1023 == 0 {
                            check_cancel(cancel)?;
                        }
                        let mut partition = Vec::with_capacity(slots.len());
                        let mut part_bytes = 128usize;
                        for slot in slots {
                            let cell =
                                slot.eval_borrowed(&self.source, row, eval_context, &mut scratch)?;
                            part_bytes = part_bytes.saturating_add(estimated_cell_bytes(cell));
                            partition.push(crate::keys::equality_key(cell)?);
                        }
                        let mut order = Vec::with_capacity(window.order.len());
                        for item in &window.order {
                            order.push(item.slot.eval_owned(&self.source, row, eval_context)?);
                        }
                        let arg = match window.kind.arg_slot() {
                            Some(slot) => slot.eval_owned(&self.source, row, eval_context)?,
                            None => Cell::Null,
                        };
                        let bytes = part_bytes
                            .saturating_add(estimated_row_bytes(&order))
                            .saturating_add(estimated_cell_bytes(&arg));
                        rank_tickets.push(budget.reserve(bytes)?);
                        ranked.push(RankedItem {
                            index,
                            partition,
                            order,
                            arg,
                        });
                    }
                    assign_window_values(ranked, &mut rows, &mut tickets, budget, window, cancel)?;
                }
            }
        }

        for row in rows {
            emit(row)?;
        }
        Ok(())
    }
}
