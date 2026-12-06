//! Fixed-domain vector expressions.
use crate::batch::{BatchValue, DataChunk, SelectionVector, SlotId, TypedScalar, lease::Budget};
#[cfg(test)]
use crate::batch::{ChunkVector, DataBatch};
use crate::decimal::{ArithmeticInput, ArithmeticPlan};
use crate::types::check_cancel;
use crate::types::{Cell, Error, Kind, Result, bad};
use sqlparser::ast::{BinaryOperator, Expr};
use std::cmp::Ordering;
use std::sync::atomic::AtomicBool;

pub(super) struct ExprScratch {
    budget: Budget,
}
impl ExprScratch {
    pub(super) fn new(budget: &Budget) -> Self {
        Self {
            budget: budget.clone(),
        }
    }
    pub(super) fn check(&self, chunk: &DataChunk) -> Result<()> {
        if !self.budget.same_as(chunk.budget()) {
            return Err(bad("expression budget mismatch"));
        }
        Ok(())
    }
}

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
            BatchValue::Cell(Cell::Text(s)) => program.matches(s, cancel)?,
            _ => return Err(bad("fixed LIKE requires text")),
        };
        if matched {
            selected.push(u32::try_from(i).map_err(|_| bad("selection too large"))?);
        }
    }
    check_cancel(cancel)?;
    SelectionVector::from_indices(&scratch.budget, &selected)
}

pub(super) enum BoundExpr {
    Slot {
        slot: SlotId,
        kind: Kind,
    },
    Const(TypedScalar),
    Add {
        left: Box<Self>,
        right: Box<Self>,
        left_expr: Box<Expr>,
        right_expr: Box<Expr>,
        left_kind: Kind,
        right_kind: Kind,
        plan: ArithmeticPlan,
    },
    Multiply {
        left: Box<Self>,
        right: Box<Self>,
        left_expr: Box<Expr>,
        right_expr: Box<Expr>,
        left_kind: Kind,
        right_kind: Kind,
        plan: ArithmeticPlan,
    },
    Subtract {
        left: Box<Self>,
        right: Box<Self>,
        left_expr: Box<Expr>,
        right_expr: Box<Expr>,
        left_kind: Kind,
        right_kind: Kind,
        plan: ArithmeticPlan,
    },
    Year(Box<Self>),
}
impl BoundExpr {
    fn depth(&self, depth: usize) -> Result<usize> {
        if depth > 16 {
            return Err(Error::unsupported(
                "expression nesting exceeds fixed domain",
            ));
        }
        match self {
            Self::Add { left, right, .. }
            | Self::Multiply { left, right, .. }
            | Self::Subtract { left, right, .. } => {
                Ok(left.depth(depth + 1)?.max(right.depth(depth + 1)?))
            }
            Self::Year(value) => value.depth(depth + 1),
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
            (BatchValue::Int(_), kind) => kind.is_integer() && *kind != Kind::Uint64,
            (BatchValue::UInt(_), Kind::Uint64) => true,
            (BatchValue::Text(_), kind) => kind.is_text(),
            _ => false,
        };
        if !valid {
            return Err(Error::unsupported("expression value outside fixed domain"));
        }
        Ok(value.into_cell())
    }
    pub(super) fn kind(&self) -> &Kind {
        match self {
            Self::Slot { kind, .. } => kind,
            Self::Const(v) => v.kind(),
            Self::Add { plan, .. } | Self::Multiply { plan, .. } | Self::Subtract { plan, .. } => {
                plan.result()
            }
            Self::Year(_) => &Kind::Uint32,
        }
    }
    pub(super) fn row(&self, chunk: &DataChunk, physical: usize) -> Result<Cell> {
        let decimal_op = |op: &BinaryOperator,
                          left: &Self,
                          right: &Self,
                          left_expr: &Expr,
                          right_expr: &Expr,
                          left_kind: &Kind,
                          right_kind: &Kind,
                          plan: &ArithmeticPlan| {
            let a = left.row(chunk, physical)?;
            let b = right.row(chunk, physical)?;
            crate::decimal::arithmetic(
                op,
                ArithmeticInput {
                    expr: left_expr,
                    kind: left_kind,
                    value: a,
                },
                ArithmeticInput {
                    expr: right_expr,
                    kind: right_kind,
                    value: b,
                },
                plan.result(),
                true,
                Some(plan),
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
            Self::Add {
                left,
                right,
                left_expr,
                right_expr,
                left_kind,
                right_kind,
                plan,
            } => decimal_op(
                &BinaryOperator::Plus,
                left,
                right,
                left_expr,
                right_expr,
                left_kind,
                right_kind,
                plan,
            )?,
            Self::Multiply {
                left,
                right,
                left_expr,
                right_expr,
                left_kind,
                right_kind,
                plan,
            } => decimal_op(
                &BinaryOperator::Multiply,
                left,
                right,
                left_expr,
                right_expr,
                left_kind,
                right_kind,
                plan,
            )?,
            Self::Subtract {
                left,
                right,
                left_expr,
                right_expr,
                left_kind,
                right_kind,
                plan,
            } => decimal_op(
                &BinaryOperator::Minus,
                left,
                right,
                left_expr,
                right_expr,
                left_kind,
                right_kind,
                plan,
            )?,
            Self::Year(value) => crate::temporal_extract::evaluate(
                &sqlparser::ast::DateTimeField::Year,
                value.row(chunk, physical)?,
                value.kind(),
                &crate::time_zone::TimeZone::utc(),
            )?,
        };
        match &value {
            Cell::Null => {}
            Cell::Decimal(s)
                if matches!(self.kind(), Kind::Decimal(..))
                    && s.len() <= 128
                    && !s.contains(['e', 'E']) => {}
            Cell::Date(s) if *self.kind() == Kind::Date && s.len() <= 32 => {}
            Cell::Int(_) if self.kind().is_integer() && *self.kind() != Kind::Uint64 => {}
            Cell::UInt(_) if *self.kind() == Kind::Uint64 => {}
            Cell::Text(_) if self.kind().is_text() => {}
            _ => return Err(Error::unsupported("expression value outside fixed domain")),
        }
        Ok(value)
    }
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
            out.push_projected_value(0, value)?;
            out.finish_projected_row();
        }
        drop(values);
        let output = ChunkVector::from_batch(out, ticket)?;
        check_cancel(cancel)?;
        Ok(output)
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
        pattern: String,
        escape: char,
        negated: bool,
    },
    And(Box<Self>, Box<Self>),
}
impl BoundPredicate {
    pub(super) fn depth(&self, depth: usize) -> Result<usize> {
        if depth > 16 {
            return Err(Error::unsupported("predicate nesting exceeds fixed domain"));
        }
        match self {
            Self::Compare { left, right, .. } => {
                Ok(left.depth(depth + 1)?.max(right.depth(depth + 1)?))
            }
            Self::IsNull { expr, .. } | Self::Like { expr, .. } => expr.depth(depth + 1),
            Self::And(left, right) => Ok(left.depth(depth + 1)?.max(right.depth(depth + 1)?)),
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
    pub(super) fn row_with(
        &self,
        chunk: &DataChunk,
        physical: usize,
        cancel: &AtomicBool,
        patterns: &crate::like::Patterns,
    ) -> Result<Option<bool>> {
        match self {
            Self::Compare { left, op, right } => {
                let numeric = |kind: &Kind| kind.is_integer() || matches!(kind, Kind::Decimal(..));
                if !((*left.kind() == Kind::Date && *right.kind() == Kind::Date)
                    || (left.kind().is_text() && right.kind().is_text())
                    || (numeric(left.kind()) && numeric(right.kind())))
                {
                    return Err(Error::unsupported("comparison outside fixed domain"));
                }
                let a = left.row(chunk, physical)?;
                let b = right.row(chunk, physical)?;
                if a == Cell::Null || b == Cell::Null {
                    return Ok(None);
                }
                let order = crate::expr::compare(&a, &b)?;
                Ok(Some(match op {
                    BinaryOperator::Eq => order == Ordering::Equal,
                    BinaryOperator::NotEq => order != Ordering::Equal,
                    BinaryOperator::Lt => order == Ordering::Less,
                    BinaryOperator::LtEq => order != Ordering::Greater,
                    BinaryOperator::Gt => order == Ordering::Greater,
                    BinaryOperator::GtEq => order != Ordering::Less,
                    _ => return Err(Error::unsupported("comparison operator")),
                }))
            }
            Self::IsNull { expr, negated } => {
                let is_null = expr.row(chunk, physical)? == Cell::Null;
                Ok(Some(if *negated { !is_null } else { is_null }))
            }
            Self::Like {
                expr,
                pattern,
                escape,
                negated,
            } => {
                let value = expr.row(chunk, physical)?;
                match value {
                    Cell::Null => Ok(None),
                    Cell::Text(text) => {
                        let matched =
                            crate::like::matches(&text, pattern, *escape, false, cancel, patterns)?;
                        Ok(Some(if *negated { !matched } else { matched }))
                    }
                    _ => Err(bad("LIKE requires text")),
                }
            }
            Self::And(left, right) => {
                // The scalar owner evaluates every AND operand, including after FALSE.
                let a = left.row_with(chunk, physical, cancel, patterns)?;
                let b = right.row_with(chunk, physical, cancel, patterns)?;
                Ok(if a == Some(false) || b == Some(false) {
                    Some(false)
                } else if a.is_none() || b.is_none() {
                    None
                } else {
                    Some(true)
                })
            }
        }
    }
    /// Returns indices in the logical domain expected by DataChunk::select.
    pub(super) fn select(
        &self,
        chunk: &DataChunk,
        scratch: &mut ExprScratch,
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
        for i in 0..count {
            check_cancel(cancel)?;
            if self.row_with(chunk, chunk.selected().get(i)? as usize, cancel, &patterns)?
                == Some(true)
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
            right: Box::new(slot(1, kind.clone())),
            left_expr: Box::new(left_expr),
            right_expr: Box::new(right_expr),
            left_kind: kind.clone(),
            right_kind: kind,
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
                left_expr: Box::new(left_ast),
                right_expr: Box::new(right_ast),
                left_kind,
                right_kind,
                plan,
            },
            BinaryOperator::Multiply => BoundExpr::Multiply {
                left: Box::new(left),
                right: Box::new(right),
                left_expr: Box::new(left_ast),
                right_expr: Box::new(right_ast),
                left_kind,
                right_kind,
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
            autocommit: true,
            transaction_isolation: "REPEATABLE-READ",
            transaction_read_only: false,
            sql_mode: "",
            character_set_results: "utf8mb4",
            auto_increment_offset: 1,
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
            validate_in_range_constants: crate::expr::validate_in_range_constants,
            spill_budget: None,
            join_reorder_forbidden: false,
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
            left_expr: Box::new(id("a")),
            right_expr: Box::new(id("b")),
            left_kind: kinds[0].clone(),
            right_kind: kinds[1].clone(),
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
            left_expr: Box::new(id("a")),
            right_expr: Box::new(id("b")),
            left_kind: wide.clone(),
            right_kind: wide.clone(),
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
}
