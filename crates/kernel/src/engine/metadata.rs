use super::*;

pub(crate) fn authorize_query_relations(
    session: &Session,
    query: &sqlparser::ast::Query,
    view: &View<'_>,
) -> Result<()> {
    let Some(principal) = &session.principal else {
        return Ok(());
    };
    roles::check(
        view,
        principal,
        false,
        session.secondary_roles,
        &session.cancel,
    )?;
    use sqlparser::ast::{TableFactor, Visit, Visitor};
    struct RelationCollector {
        cte_names: Vec<String>,
        relations: Vec<sqlparser::ast::ObjectName>,
    }
    impl Visitor for RelationCollector {
        type Break = ();
        fn pre_visit_query(&mut self, q: &sqlparser::ast::Query) -> std::ops::ControlFlow<()> {
            if let Some(with) = &q.with {
                for cte in &with.cte_tables {
                    self.cte_names.push(cte.alias.name.value.clone());
                }
            }
            std::ops::ControlFlow::Continue(())
        }
        fn pre_visit_table_factor(&mut self, tf: &TableFactor) -> std::ops::ControlFlow<()> {
            if let TableFactor::Table {
                name, args: None, ..
            } = tf
            {
                self.relations.push(name.clone());
            }
            std::ops::ControlFlow::Continue(())
        }
    }
    let mut collector = RelationCollector {
        cte_names: Vec::new(),
        relations: Vec::new(),
    };
    let _ = query.visit(&mut collector);
    let cte_names = collector.cte_names;
    let relations = collector.relations;
    for name in relations {
        if name.0.len() == 1
            && cte_names
                .iter()
                .any(|cte| crate::schema::name_eq(cte, &name.0[0].value))
        {
            continue;
        }
        let qualified = crate::schema::table_name(&name, &session.database)?;
        view.check_system_table_visibility(&qualified)?;
        let mut select = crate::sql::empty_select();
        select.from.push(sqlparser::ast::TableWithJoins {
            relation: sqlparser::ast::TableFactor::Table {
                name,
                alias: None,
                args: None,
                with_hints: vec![],
                version: None,
                with_ordinality: false,
                partitions: vec![],
                json_path: None,
            },
            joins: vec![],
        });
        let one = crate::sql::bare_query(sqlparser::ast::SetExpr::Select(Box::new(select)));
        roles::authorize(
            view,
            principal,
            &crate::sql::Command::Select(one, 0, Default::default()),
            &session.database,
            session.secondary_roles,
            &session.cancel,
        )?;
    }
    Ok(())
}

pub(crate) fn virtual_system_rows(
    view: &View<'_>,
    name: &str,
    sequences: &Sequences,
    cancel: &AtomicBool,
) -> Result<Option<Vec<(String, crate::types::Row)>>> {
    let Some(table) = view.virtual_system_table(name)? else {
        return Ok(None);
    };
    view.check_system_table_visibility(name)?;
    Ok(Some(match table {
        crate::storage::SystemTable::User => system_catalog::users(view, cancel)?,
        crate::storage::SystemTable::Role => system_catalog::roles(view, cancel)?,
        crate::storage::SystemTable::Account => system_catalog::accounts(view, cancel)?,
        crate::storage::SystemTable::Database => relation_catalog::rows(
            view,
            relation_catalog::Relation::Databases,
            sequences,
            cancel,
        )?,
        crate::storage::SystemTable::Tables => {
            relation_catalog::rows(view, relation_catalog::Relation::Tables, sequences, cancel)?
        }
        crate::storage::SystemTable::Columns => {
            relation_catalog::rows(view, relation_catalog::Relation::Columns, sequences, cancel)?
        }
        crate::storage::SystemTable::Indexes => {
            relation_catalog::rows(view, relation_catalog::Relation::Indexes, sequences, cancel)?
        }
        crate::storage::SystemTable::UserGrant => privilege_catalog::user_grants(view, cancel)?,
        crate::storage::SystemTable::RoleGrant => privilege_catalog::role_grants(view, cancel)?,
        crate::storage::SystemTable::RolePrivs => privilege_catalog::role_privileges(view, cancel)?,
        crate::storage::SystemTable::RoleRule => role_rules::rows(view, cancel)?,
        crate::storage::SystemTable::Publications => publication::catalog_publications(view)?,
        crate::storage::SystemTable::Subscriptions => publication::catalog_subscriptions(view)?,
        crate::storage::SystemTable::Pitr => pitr_sql::catalog(view, cancel)?,
        crate::storage::SystemTable::InformationColumns => relation_catalog::rows(
            view,
            relation_catalog::Relation::InformationColumns,
            sequences,
            cancel,
        )?,
        crate::storage::SystemTable::InformationSchemata => relation_catalog::rows(
            view,
            relation_catalog::Relation::InformationSchemata,
            sequences,
            cancel,
        )?,
        crate::storage::SystemTable::InformationTables => relation_catalog::rows(
            view,
            relation_catalog::Relation::InformationTables,
            sequences,
            cancel,
        )?,
        crate::storage::SystemTable::InformationViews => relation_catalog::rows(
            view,
            relation_catalog::Relation::InformationViews,
            sequences,
            cancel,
        )?,
        crate::storage::SystemTable::Statistics => relation_catalog::rows(
            view,
            relation_catalog::Relation::Statistics,
            sequences,
            cancel,
        )?,
        crate::storage::SystemTable::Static(relation) => match relation.rows {
            crate::system_relations::RowSource::Empty => Vec::new(),
            crate::system_relations::RowSource::ForeignKeys => relation_catalog::rows(
                view,
                relation_catalog::Relation::ForeignKeys,
                sequences,
                cancel,
            )?,
            crate::system_relations::RowSource::InformationKeyColumnUsage => {
                relation_catalog::rows(
                    view,
                    relation_catalog::Relation::InformationKeyColumnUsage,
                    sequences,
                    cancel,
                )?
            }
            crate::system_relations::RowSource::InformationReferentialConstraints => {
                relation_catalog::rows(
                    view,
                    relation_catalog::Relation::InformationReferentialConstraints,
                    sequences,
                    cancel,
                )?
            }
            crate::system_relations::RowSource::InformationTableConstraints => {
                relation_catalog::rows(
                    view,
                    relation_catalog::Relation::InformationTableConstraints,
                    sequences,
                    cancel,
                )?
            }
            crate::system_relations::RowSource::Unsupported => {
                return Err(Error::unsupported(format!(
                    "system relation row source is not implemented: {}",
                    relation.qualified()
                )));
            }
        },
    }))
}

/// Resolve trusted administrators that are stored outside mo_user.
pub(crate) fn implicit_definer(view: &View<'_>) -> Result<Option<String>> {
    macro_rules! lookup {
        ($tx:expr, $tenant:expr) => {{
            let tenant = *$tenant;
            if tenant == 0 {
                if let Some(name) = $tx
                    .open_table(bootstrap::BOOTSTRAP)
                    .map_err(storage)?
                    .get("name")
                    .map_err(storage)?
                {
                    let name = std::str::from_utf8(name.value()).map_err(storage)?;
                    return Ok(Some(format!("{name}@localhost")));
                }
                Ok(Some("dump@localhost".to_owned()))
            } else {
                let prefix = tenant_key(tenant, "");
                let end = format!("\x01{tenant:016x}0");
                let admins = $tx.open_table(accounts::ADMINS).map_err(storage)?;
                let mut range = admins
                    .range(prefix.as_str()..end.as_str())
                    .map_err(storage)?;
                let Some(entry) = range.next() else {
                    return Ok(None);
                };
                let (key, _) = entry.map_err(storage)?;
                let name = key
                    .value()
                    .strip_prefix(&prefix)
                    .ok_or_else(|| storage("invalid account administrator identity"))?;
                Ok(Some(format!("{name}@localhost")))
            }
        }};
    }
    match view {
        View::Read(tx, tenant, _) => lookup!(tx, tenant),
        View::Write(tx, tenant, _) => lookup!(tx, tenant),
    }
}

pub(super) fn view_creator(
    command: &crate::sql::Command,
    view: &View<'_>,
    principal: Option<&UserSessionIdentity>,
) -> Result<crate::views::Creator> {
    let mut creator = crate::views::Creator {
        role: principal.map(|identity| identity.role_id),
        user: principal.map(|identity| identity.user_id),
        definer: None,
    };
    if creator.user.is_none() && matches!(command, crate::sql::Command::CreateView(..)) {
        creator.definer = implicit_definer(view)?;
    }
    Ok(creator)
}
