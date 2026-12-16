//! Keep physical row identities through row-preserving query blocks for locking reads.
use super::*;
use crate::row_identity::{Trace, unsupported};
use sqlparser::ast::{Expr, Query, SetExpr, Visit, Visitor};
use std::{collections::BTreeSet, ops::ControlFlow};

pub(crate) fn check_query(query: &Query, root_locks: bool) -> Result<()> {
    struct RowPreserving<'a> {
        root: &'a Query,
        root_locks: bool,
    }
    impl Visitor for RowPreserving<'_> {
        type Break = ();

        fn pre_visit_query(&mut self, query: &Query) -> ControlFlow<()> {
            if !matches!(query.body.as_ref(), SetExpr::Select(select)
                if select.distinct.is_none())
                || (!query.locks.is_empty() && !(self.root_locks && std::ptr::eq(query, self.root)))
                || query.with.is_some()
                || query.fetch.is_some()
                || !query.limit_by.is_empty()
                || crate::aggregate::core::needed(query)
                || crate::series::uses(query)
            {
                return ControlFlow::Break(());
            }
            ControlFlow::Continue(())
        }

        fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
            let safe_name = |name: &sqlparser::ast::Ident| {
                let name = name.value.to_ascii_lowercase();
                !name.starts_with('@') && !name.starts_with("__mors_")
            };
            match expr {
                Expr::Identifier(name) if safe_name(name) => (),
                Expr::CompoundIdentifier(names) if names.iter().all(safe_name) => (),
                Expr::Value(_)
                | Expr::Nested(_)
                | Expr::UnaryOp { .. }
                | Expr::BinaryOp { .. }
                | Expr::IsNull(_)
                | Expr::IsNotNull(_)
                | Expr::Between { .. }
                | Expr::InList { .. } => (),
                _ => return ControlFlow::Break(()),
            }
            ControlFlow::Continue(())
        }
    }
    if query
        .visit(&mut RowPreserving {
            root: query,
            root_locks,
        })
        .is_break()
    {
        return Err(unsupported());
    }
    Ok(())
}

struct Captured {
    reply: Reply,
    sources: BTreeSet<(String, u64)>,
    rows: BTreeSet<Vec<u8>>,
}

impl Session {
    fn capture_select_row_locks(
        &self,
        query: &Query,
        checks: &[Query],
    ) -> Result<Option<Captured>> {
        self.with_view(|view| {
            let _access = view.column_access();
            if !crate::sql::has_derived_source(query) {
                let sources = crate::sql::sources(query)?;
                let [source] = sources.as_slice() else {
                    return Ok(None);
                };
                let name =
                    crate::schema::table_name(crate::sql::relation(source)?, &self.database)?;
                if crate::views::definition(&view, &name)?.is_none() {
                    return Ok(None);
                }
            }
            check_query(query, true)?;
            let trace = Trace::default();
            let reply = row_lock_sql::with_lock_context(self, |context| {
                let checks = self.rewrite_cte_checks(checks, &view)?;
                self.check_ctes(&checks, &view, context)?;
                let subqueries = subquery::Execution::for_select(self, &view, context);
                let context = EvalContext {
                    lock_trace: Some(&trace),
                    subqueries: Some(&subqueries),
                    ..context
                };
                select_source::select(self, query, &view, context, false).map(|(reply, _)| reply)
            })?;
            let (sources, rows) = trace.finish();
            Ok(Some(Captured {
                reply,
                sources,
                rows,
            }))
        })
    }

    pub(super) fn try_select_row_locks(
        &mut self,
        query: &Query,
        checks: &[Query],
    ) -> Result<Option<Reply>> {
        if !matches!(self.transaction, Some(Transaction::Staged(_)))
            || self.remap_hint
            || crate::sql::has_snapshot_sources(query)
            || checks.iter().any(crate::sql::has_snapshot_sources)
        {
            return Ok(None);
        }
        let capture = |session: &Self| match session.capture_select_row_locks(query, checks) {
            Err(error) if !error.fatal && !matches!(error.code, 1317 | 20101) => Ok(None),
            result => result,
        };
        let Some(mut next) = capture(self)? else {
            return Ok(None);
        };
        self.staged_statement_checkpoint()?;
        let logical = self.logical_lock_owner()?;
        let checkpoint = logical.checkpoint()?;
        let result = (|| {
            loop {
                let rows = std::iter::once(row_locks::Lock::Intent)
                    .chain(next.rows.iter().cloned().map(row_locks::Lock::Row))
                    .collect::<Vec<_>>();
                logical.acquire_many(
                    &rows,
                    &self.cancel,
                    Some(&self.engine.stopped),
                    self.statement_write_timeout(),
                    false,
                )?;
                self.refresh_read_committed_snapshot()?;
                let Some(current) = capture(self)? else {
                    return Ok(None);
                };
                if current.sources == next.sources && current.rows == next.rows {
                    return Ok(Some(current.reply));
                }
                logical.rollback_to(checkpoint);
                if self.statement_write_timeout().is_zero() {
                    return Err(Error::new(
                        1205,
                        "HY000",
                        "Lock wait timeout exceeded; try restarting transaction",
                    ));
                }
                next = current;
            }
        })();
        if matches!(result, Ok(Some(_))) {
            self.logical = Some(logical);
        } else {
            logical.rollback_to(checkpoint);
        }
        result
    }
}
