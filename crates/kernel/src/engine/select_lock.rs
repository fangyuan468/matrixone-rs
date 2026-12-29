//! Keep physical row identities through row-preserving query blocks for locking reads.
use super::*;
use crate::{
    rocks::sql_writes::{BudgetKind, Charge},
    row_identity::{Identities, Trace, unsupported},
};
use sqlparser::ast::Query;

pub(crate) use crate::query::check_row_preserving_query as check_query;

struct Captured {
    reply: Reply,
    identities: Identities,
}

impl Session {
    fn capture_select_row_locks(
        &self,
        query: &Query,
        checks: &[Query],
        charge: Option<Charge>,
    ) -> Result<Option<Captured>> {
        self.with_view(|view| {
            let _access = view.column_access();
            if charge.is_none() && !crate::sql::has_derived_source(query) {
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
            let share = charge.is_some();
            let trace = charge.map_or_else(Trace::default, Trace::shared);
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
            let identities = trace.finish();
            if share && (identities.sources.len() != 1 || identities.rows.len() != reply.rows.len())
            {
                return Err(unsupported());
            }
            Ok(Some(Captured { reply, identities }))
        })
    }

    pub(super) fn try_select_row_locks(
        &mut self,
        query: &Query,
        checks: &[Query],
        share: bool,
    ) -> Result<Option<Reply>> {
        let staged = matches!(self.transaction, Some(Transaction::Staged(_)));
        let native_share = share && matches!(self.transaction, Some(Transaction::Write(_)));
        if !(staged || native_share)
            || self.remap_hint
            || crate::sql::has_snapshot_sources(query)
            || checks.iter().any(crate::sql::has_snapshot_sources)
        {
            return Ok(None);
        }
        let shared_owner = share.then(|| self.logical_lock_owner()).transpose()?;
        let capture = |session: &Self| {
            let charge = shared_owner
                .as_ref()
                .map(|logical| logical.budget.reserve(BudgetKind::Locks, 0))
                .transpose()
                .map_err(storage)?;
            match session.capture_select_row_locks(query, checks, charge) {
                Err(error) if !share && !error.fatal && !matches!(error.code, 1317 | 20101) => {
                    Ok(None)
                }
                result => result,
            }
        };
        let Some(mut next) = capture(self)? else {
            return Ok(None);
        };
        self.staged_statement_checkpoint()?;
        let logical = match &shared_owner {
            Some(owner) => Arc::clone(owner),
            None => self.logical_lock_owner()?,
        };
        let checkpoint = logical.checkpoint()?;
        if native_share {
            self.statement_logical_checkpoint.get_or_insert(checkpoint);
        }
        let row_lock = if share {
            row_locks::Lock::SharedRow
        } else {
            row_locks::Lock::Row
        };
        let result = (|| {
            loop {
                // The pre-lock result is only used to discover physical keys.
                next.reply = Reply::default();
                {
                    let keys = &next.identities.rows;
                    let bytes =
                        keys.iter()
                            .fold(row_locks::Lock::request_bytes(0), |total, key| {
                                total.saturating_add(row_locks::Lock::request_bytes(key.len()))
                            });
                    let _requests = logical
                        .budget
                        .reserve(BudgetKind::Locks, bytes)
                        .map_err(storage)?;
                    let mut requests = Vec::with_capacity(keys.len() + 1);
                    requests.push(row_locks::Lock::Intent);
                    requests.extend(keys.iter().cloned().map(row_lock));
                    logical.acquire_owned(
                        requests,
                        &self.cancel,
                        Some(&self.engine.stopped),
                        self.statement_write_timeout(),
                        native_share,
                    )?;
                }
                self.refresh_read_committed_snapshot()?;
                let Some(current) = capture(self)? else {
                    return Ok(None);
                };
                check_cancel(&self.cancel)?;
                check_cancel(&self.engine.stopped)?;
                if current.identities.sources == next.identities.sources
                    && current.identities.rows == next.identities.rows
                {
                    if share && current.identities.rows.is_empty() {
                        logical.rollback_to(checkpoint);
                    }
                    return Ok(Some(current.reply));
                }
                if share && current.identities.sources != next.identities.sources {
                    return Err(Error::new(
                        1205,
                        "HY000",
                        "table definition changed while acquiring lock; retry transaction",
                    ));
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
