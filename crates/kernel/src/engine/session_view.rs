use super::*;

impl Session {
    pub(super) fn active_relation_rules(
        &self,
        view: &View<'_>,
    ) -> Result<Option<BTreeMap<String, sqlparser::ast::Query>>> {
        self.principal
            .as_ref()
            .filter(|_| self.remap_hint)
            .map(|principal| {
                role_rules::active(view, principal, self.secondary_roles, &self.cancel)
            })
            .transpose()
    }

    pub(super) fn rewrite_cte_checks(
        &self,
        checks: &[sqlparser::ast::Query],
        view: &View<'_>,
    ) -> Result<Vec<sqlparser::ast::Query>> {
        let mut checks = checks.to_vec();
        if !checks.is_empty()
            && let Some(rules) = self.active_relation_rules(view)?
        {
            for query in &mut checks {
                let mut statement = sqlparser::ast::Statement::Query(Box::new(query.clone()));
                crate::sql::apply_rewrites(&mut statement, &self.database, &rules)?;
                let sqlparser::ast::Statement::Query(rewritten) = statement else {
                    unreachable!("relation rewrites preserve SELECT statements");
                };
                *query = *rewritten;
            }
        }
        Ok(checks)
    }

    pub(super) fn check_ctes(
        &self,
        checks: &[sqlparser::ast::Query],
        view: &View<'_>,
        context: EvalContext<'_>,
    ) -> Result<()> {
        if !checks.is_empty() {
            let _access = view.column_access();
            let subqueries = subquery::Execution::new(self, view, context);
            let context = EvalContext {
                subqueries: Some(&subqueries),
                ..context
            };
            for query in checks {
                select_source::select(self, query, view, context, true)?;
            }
        }
        Ok(())
    }

    pub(super) fn check_read_cte_inputs(
        &self,
        ctes: &crate::sql::ReadSelectCtes,
        checks: &[sqlparser::ast::Query],
        view: &View<'_>,
        context: EvalContext<'_>,
    ) -> Result<Option<crate::execute::plan::CheckedReadSelectCtes>> {
        let subqueries = subquery::Execution::new(self, view, context);
        let context = EvalContext {
            subqueries: Some(&subqueries),
            ..context
        };
        let mut schemas = Vec::with_capacity(checks.len());
        for (check, declaration) in checks.iter().zip(&ctes.declarations) {
            let (_, schema) = select_source::select(self, check, view, context, true)?;
            let input =
                crate::sql::cte_check_input(declaration.input.clone(), declaration.alias.clone());
            schemas.push((input == *check).then_some(schema));
        }
        // Preserve the original check order and errors before attempting any
        // optional rebind for a different, parameterized shape.
        for (schema, declaration) in schemas.iter_mut().zip(&ctes.declarations) {
            if schema.is_none() {
                let query = crate::sql::cte_check_input(
                    declaration.input.clone(),
                    declaration.alias.clone(),
                );
                let Ok((_, rebound)) = select_source::select(self, &query, view, context, true)
                else {
                    return Ok(None);
                };
                *schema = Some(rebound);
            }
        }
        Ok(Some(crate::execute::plan::CheckedReadSelectCtes {
            parsed: ctes.clone(),
            schemas: schemas.into_iter().flatten().collect(),
        }))
    }

    pub(super) fn with_view<T>(&self, f: impl FnOnce(View<'_>) -> Result<T>) -> Result<T> {
        self.with_view_epoch(|view, _| f(view))
    }

    pub(super) fn with_view_epoch<T>(
        &self,
        f: impl FnOnce(View<'_>, Option<u64>) -> Result<T>,
    ) -> Result<T> {
        // DROP publishes generations under the write guard around commit.
        // Hold the read guard only until both relation snapshots are acquired.
        let versions = self
            .temporary
            .as_ref()
            .map(|_| {
                self.engine
                    .temporary_database_versions
                    .read()
                    .map_err(|_| storage("temporary database versions lock poisoned"))
            })
            .transpose()?;
        if let (Some(temporary), Some(versions)) = (&self.temporary, &versions) {
            temporary.invalidate(self.tenant, &self.temporary_versions(versions)?)?;
        }
        let temporary = self
            .temporary
            .as_ref()
            .map(temporary::Temporary::read)
            .transpose()?;
        match &self.transaction {
            Some(Transaction::Snapshot { tx, .. }) => {
                let view = View::Read(
                    tx,
                    self.tenant,
                    crate::storage::ViewLayers::temporary(temporary.as_ref()),
                );
                drop(versions);
                view.check_tenant()?;
                if let Some(principal) = &self.principal {
                    roles::check(&view, principal, false, false, &self.cancel)?;
                }
                f(view, None)
            }
            Some(Transaction::Staged(staged)) => {
                let current = staged
                    .repeatable_read_epoch
                    .map(|_| self.engine.db.begin_read().map_err(storage))
                    .transpose()?;
                let view = staged.view(self.tenant, temporary.as_ref(), current.as_ref());
                drop(versions);
                view.check_tenant()?;
                if let Some(principal) = &self.principal {
                    roles::check(&view, principal, false, false, &self.cancel)?;
                }
                f(view, None)
            }
            Some(Transaction::Write(tx)) => {
                let view = View::Write(
                    tx,
                    self.tenant,
                    crate::storage::ViewLayers::with_column_copy(
                        temporary.as_ref(),
                        &self.column_copy,
                    ),
                );
                drop(versions);
                view.check_tenant()?;
                if let Some(principal) = &self.principal {
                    roles::check(&view, principal, false, false, &self.cancel)?;
                }
                f(view, None)
            }
            None => {
                let before = self.engine.cache_epoch.load(Ordering::SeqCst);
                let tx = self.engine.db.begin_read().map_err(storage)?;
                let after = self.engine.cache_epoch.load(Ordering::SeqCst);
                drop(versions);
                let epoch = (temporary.is_none() && before == after && before.is_multiple_of(2))
                    .then_some(before);
                let view = View::Read(
                    &tx,
                    self.tenant,
                    crate::storage::ViewLayers::temporary(temporary.as_ref()),
                );
                view.check_tenant()?;
                if let Some(principal) = &self.principal {
                    roles::check(&view, principal, false, false, &self.cancel)?;
                }
                f(view, epoch)
            }
        }
    }

    pub(super) fn check_session_identity(&self) -> Result<()> {
        if matches!(
            self.transaction,
            Some(Transaction::Snapshot { .. } | Transaction::Staged(_))
        ) {
            // Data reads retain the transaction snapshot. Authentication and
            // tenant revocation still use the latest committed identity.
            let tx = self.engine.db.begin_read().map_err(storage)?;
            let view = View::Read(&tx, self.tenant, None);
            view.check_tenant()?;
            if let Some(principal) = &self.principal {
                roles::check(&view, principal, false, false, &self.cancel)?;
            }
            return Ok(());
        }
        self.with_view(|_| Ok(()))
    }

    pub(super) fn invalidate_temporary(&self) -> Result<()> {
        if let Some(temporary) = &self.temporary {
            let versions = self
                .engine
                .temporary_database_versions
                .read()
                .map_err(|_| storage("temporary database versions lock poisoned"))?;
            temporary.invalidate(self.tenant, &self.temporary_versions(&versions)?)?;
        }
        Ok(())
    }

    pub(super) fn temporary_versions(
        &self,
        committed: &BTreeMap<String, u64>,
    ) -> Result<BTreeMap<String, u64>> {
        let mut versions = committed.clone();
        // A table created after DROP/recreate in this transaction belongs to
        // the new generation. Publish it only if the durable commit succeeds.
        for (tenant, database) in &self.dropped_databases {
            temporary::record_drop(&mut versions, *tenant, database)?;
        }
        Ok(versions)
    }
}
