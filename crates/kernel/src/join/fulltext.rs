//! JOIN-local binding of FULLTEXT to its original table and statement snapshot.
//!
//! The MO planner binds MATCH columns to a scan and joins document identities
//! from fulltext_index_scan (pkg/sql/plan/apply_indices_fulltext.go). Matrix
//! Origin source is Apache-2.0; no Go source is copied here.
use super::*;
use crate::context::Fulltext as _;
use sqlparser::ast::{SearchModifier, Value};

pub(super) struct Statement<'a> {
    sources: &'a [Source],
    statements: Vec<Option<crate::fulltext::Statement<'a>>>,
}

struct Prepare<'a, 'b> {
    statement: &'a Statement<'b>,
    context: EvalContext<'a>,
    depth: usize,
}

impl Visitor for Prepare<'_, '_> {
    type Break = Error;
    fn pre_visit_query(&mut self, _: &Query) -> ControlFlow<Error> {
        self.depth += 1;
        ControlFlow::Continue(())
    }
    fn post_visit_query(&mut self, _: &Query) -> ControlFlow<Error> {
        self.depth -= 1;
        ControlFlow::Continue(())
    }
    fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<Error> {
        if self.depth == 1
            && let Expr::MatchAgainst {
                columns,
                match_value,
                opt_search_modifier,
            } = expr
        {
            let row = vec![Cell::Null; self.statement.sources.iter().map(|s| s.fields.len()).sum()];
            if let Err(error) = self.statement.eval(
                columns,
                match_value,
                opt_search_modifier,
                &row,
                self.context,
            ) {
                return ControlFlow::Break(error);
            }
        }
        ControlFlow::Continue(())
    }
}

impl<'a> Statement<'a> {
    pub(super) fn new(view: &'a View<'a>, sources: &'a [Source], inputs: &[Input<'_>]) -> Self {
        let statements = sources
            .iter()
            .zip(inputs)
            .map(|(source, input)| match (&source.fulltext_schema, input) {
                (Some(schema), Input::Stored(name, false)) => Some(
                    crate::fulltext::Statement::new(view, Some(name.clone()), Some(schema)),
                ),
                _ => None,
            })
            .collect();
        Self {
            sources,
            statements,
        }
    }

    // A redb write view cannot reopen ROWS from within an active scan.
    // Prepare each statement-scoped corpus before JOIN starts streaming.
    pub(super) fn prepare(&self, query: &Query, context: EvalContext<'_>) -> Result<()> {
        let mut bound = query.clone();
        if let SetExpr::Select(select) = bound.body.as_mut() {
            select.from.clear();
        }
        match bound.visit(&mut Prepare {
            statement: self,
            context,
            depth: 0,
        }) {
            ControlFlow::Continue(()) => Ok(()),
            ControlFlow::Break(error) => Err(error),
        }
    }

    pub(super) fn prepare_tree(&self, node: &Node, context: EvalContext<'_>) -> Result<()> {
        if let NodeKind::Join {
            left,
            right,
            condition,
            ..
        } = &node.kind
        {
            self.prepare_tree(left, context)?;
            self.prepare_tree(right, context)?;
            if let Some(condition) = condition {
                match condition.visit(&mut Prepare {
                    statement: self,
                    context,
                    depth: 1,
                }) {
                    ControlFlow::Continue(()) => {}
                    ControlFlow::Break(error) => return Err(error),
                }
            }
        }
        Ok(())
    }
}

impl crate::context::Fulltext for Statement<'_> {
    fn eval(
        &self,
        columns: &[Ident],
        value: &Value,
        modifier: &Option<SearchModifier>,
        row: &[Cell],
        context: EvalContext<'_>,
    ) -> Result<Cell> {
        let mut offset = 0;
        for (source, statement) in self.sources.iter().zip(&self.statements) {
            let end = offset + source.fields.len();
            let translated = columns
                .iter()
                .map(|column| {
                    let index = column
                        .value
                        .strip_prefix("__mors_join_")?
                        .parse::<usize>()
                        .ok()?;
                    (offset..end)
                        .contains(&index)
                        .then(|| Ident::new(&source.fields[index - offset].name))
                })
                .collect::<Option<Vec<_>>>();
            if let Some(translated) = translated {
                let statement = statement
                    .as_ref()
                    .ok_or_else(|| Error::unsupported(crate::fulltext::NO_INDEX))?;
                let source_row = row
                    .get(offset..end)
                    .ok_or_else(|| Error::unsupported("MATCH JOIN row shape is unavailable"))?;
                return statement.eval(&translated, value, modifier, source_row, context);
            }
            offset = end;
        }
        Err(Error::unsupported(crate::fulltext::NO_INDEX))
    }
}

// Filter evaluation treats a bare MATCH as document membership (including
// zero-score matches). A scalar comparison needs the score instead, so do
// not silently evaluate that unsupported shape as a boolean.
pub(super) fn validate_filter(expr: &Expr) -> Result<()> {
    match expr {
        Expr::Nested(inner) => validate_filter(inner),
        Expr::BinaryOp {
            left,
            op: BinaryOperator::And | BinaryOperator::Or,
            right,
        } => {
            validate_filter(left)?;
            validate_filter(right)
        }
        Expr::UnaryOp {
            op: UnaryOperator::Not,
            expr,
        } => validate_filter(expr),
        Expr::MatchAgainst { .. } => Ok(()),
        _ if crate::fulltext::contains(expr) => Err(Error::unsupported(
            "MATCH scalar expressions in JOIN filters are not implemented",
        )),
        _ => Ok(()),
    }
}

pub(super) fn validate_tree(node: &Node) -> Result<()> {
    if let NodeKind::Join {
        left,
        right,
        condition,
        ..
    } = &node.kind
    {
        validate_tree(left)?;
        validate_tree(right)?;
        if let Some(condition) = condition {
            validate_filter(condition)?;
        }
    }
    Ok(())
}

// An AND may safely contribute one necessary condition for each source; an
// OR is usable only when both branches have a necessary condition on it.
fn necessary(expr: &Expr, source: &Source, offset: usize) -> Option<Expr> {
    match crate::bind::unparenthesized(expr) {
        Expr::BinaryOp {
            left,
            op: BinaryOperator::And,
            right,
        } => necessary(left, source, offset).or_else(|| necessary(right, source, offset)),
        Expr::BinaryOp {
            left,
            op: BinaryOperator::Or,
            right,
        } => Some(Expr::BinaryOp {
            left: Box::new(necessary(left, source, offset)?),
            op: BinaryOperator::Or,
            right: Box::new(necessary(right, source, offset)?),
        }),
        Expr::MatchAgainst {
            columns,
            match_value,
            opt_search_modifier,
        } => {
            let columns = columns
                .iter()
                .map(|column| {
                    let index = column
                        .value
                        .strip_prefix("__mors_join_")?
                        .parse::<usize>()
                        .ok()?;
                    let local = index.checked_sub(offset)?;
                    Some(Ident::new(&source.fields.get(local)?.name))
                })
                .collect::<Option<Vec<_>>>()?;
            Some(Expr::MatchAgainst {
                columns,
                match_value: match_value.clone(),
                opt_search_modifier: opt_search_modifier.clone(),
            })
        }
        _ => None,
    }
}

pub(super) fn candidates(
    selection: &Expr,
    sources: &mut [Source],
    inputs: &[Input<'_>],
    view: &View<'_>,
    context: EvalContext<'_>,
    cancel: &AtomicBool,
    eligible: Option<usize>,
) -> Result<()> {
    let mut offset = 0;
    for (index, (source, input)) in sources.iter_mut().zip(inputs).enumerate() {
        if eligible.is_none_or(|eligible| eligible == index)
            && source.fulltext_candidates.is_none()
            && let (Some(schema), Input::Stored(name, false), Some(predicate)) = (
                &source.fulltext_schema,
                input,
                necessary(selection, source, offset),
            )
        {
            let context = EvalContext {
                fulltext_bloom_filter_pushdown: false,
                ..context
            };
            source.fulltext_candidates = crate::fulltext::postings::candidates(
                view, name, schema, &predicate, context, cancel,
            )?;
        }
        offset += source.fields.len();
    }
    Ok(())
}
