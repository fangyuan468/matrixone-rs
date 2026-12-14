//! V2 database, account and cluster replacement under one SQL writer.

use super::*;
use crate::publication_storage as pubs;

struct DatabasePlan<'a> {
    tenant: u64,
    source_tenant: u64,
    name: String,
    saved: Option<&'a v2::Database>,
    existed: bool,
    preserve_database: bool,
}

fn charge_legacy_copy(
    tx: &WriteTransaction,
    key: &str,
    schema: &crate::types::Schema,
    budget: &mut (usize, usize),
    cancel: &AtomicBool,
) -> Result<()> {
    if schema.indexes.iter().any(|index| !index.is_regular()) {
        return Err(Error::unsupported(
            "V2 multi-scope row restore with special indexes is not implemented",
        ));
    }
    let start = format!("{key}/");
    let end = format!("{key}0");
    let mut charge = |bytes: usize| -> Result<()> {
        budget.0 = budget
            .0
            .checked_add(bytes)
            .ok_or_else(|| Error::resource("restore row budget overflow"))?;
        budget.1 = budget
            .1
            .checked_add(1)
            .ok_or_else(|| Error::resource("restore row budget overflow"))?;
        if budget.0 > crate::types::MAX_SCAN || budget.1 > 100_000 {
            return Err(Error::resource(
                "restore cumulative row write budget exceeded",
            ));
        }
        Ok(())
    };
    for entry in tx
        .open_table(ROWS)
        .map_err(storage)?
        .range(start.as_str()..end.as_str())
        .map_err(storage)?
    {
        check_cancel(cancel)?;
        let (key, value) = entry.map_err(storage)?;
        charge(
            key.value()
                .len()
                .saturating_add(value.value().len())
                .saturating_add(256),
        )?;
    }
    for index in &schema.indexes {
        let start = format!("{key}/{}/", index.name);
        let end = format!("{start}\x7f");
        for entry in tx
            .open_table(crate::storage::SECONDARY_ENTRIES)
            .map_err(storage)?
            .range(start.as_str()..end.as_str())
            .map_err(storage)?
        {
            check_cancel(cancel)?;
            let (key, _) = entry.map_err(storage)?;
            charge(key.value().len().saturating_add(256))?;
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn execute(
    command: &Command,
    saved: &v2::Catalog,
    tx: &WriteTransaction,
    source_view: &View<'_>,
    context: EvalContext<'_>,
    access: &CatalogAccess,
    sequences: &Sequences,
    creator: &crate::views::Creator,
    cancel: &AtomicBool,
    staged_restore: Option<
        &mut Option<Vec<crate::storage::column_layout::bulk_load::StagedRestoreBlocks>>,
    >,
) -> Result<(Reply, Vec<(u64, String)>)> {
    let _column_access = source_view.column_access();
    if tx.column_candidate() && staged_restore.is_none() {
        return Err(Error::unsupported(
            "V2 column snapshot restore requires autocommit",
        ));
    }
    let mut targets = Vec::new();
    let mut recreate = Vec::new();
    let mut retire = Vec::new();
    let mut replace_admin = Vec::new();
    let mut accounts = Vec::new();
    let single_database = matches!(command, Command::RestoreDatabase { .. });
    match command {
        Command::RestoreDatabase {
            account, database, ..
        } => {
            if source_view.virtual_system_database(database)? {
                return Err(Error::new(
                    20101,
                    "HY000",
                    format!("internal error: can't restore db: {database}"),
                ));
            }
            let current = (access.account_name)(source_view, context.tenant)?;
            if (!account.is_empty() && *account != current)
                || (saved.header.scope != v2::Scope::Cluster
                    && saved.header.owner != context.tenant)
            {
                return Err(Error::new(
                    20101,
                    "HY000",
                    "internal error: can't restore database from other account's snapshot",
                ));
            }
            if saved.header.scope == v2::Scope::Table
                || (saved.header.scope == v2::Scope::Cluster && context.tenant != 0)
            {
                return Err(Error::unsupported(
                    "V2 snapshot cannot restore this database",
                ));
            }
            if !saved
                .accounts
                .iter()
                .any(|a| a.tenant == context.tenant && a.name == current)
            {
                return Err(Error::unsupported("V2 snapshot account identity changed"));
            }
            let db = saved
                .databases
                .iter()
                .find(|d| d.tenant == context.tenant && d.name == *database)
                .ok_or_else(|| Error::new(1049, "42000", format!("unknown database {database}")))?;
            targets.push((context.tenant, context.tenant, Some(db), None));
        }
        Command::RestoreAccount {
            account,
            to_account,
            ..
        } => {
            let cluster = saved.header.scope == v2::Scope::Cluster;
            if !(saved.header.scope == v2::Scope::Account
                || cluster && access.account_restore.is_some())
            {
                return Err(Error::unsupported(
                    "V2 account restore requires an accessible account or cluster snapshot",
                ));
            }
            if saved.header.scope == v2::Scope::Account {
                let snapshot_account = saved
                    .accounts
                    .iter()
                    .find(|a| a.tenant == saved.header.owner)
                    .map(|a| a.name.as_str())
                    .filter(|name| !name.is_empty())
                    .unwrap_or("sys");
                if snapshot_account != account.as_str() {
                    return Err(Error::new(
                        20101,
                        "HY000",
                        format!(
                            "internal error: accountName({account}) does not match snapshot.accountName({snapshot_account})"
                        ),
                    ));
                }
            }
            let source = saved
                .accounts
                .iter()
                .find(|a| (cluster || a.tenant == saved.header.owner) && a.name == *account)
                .ok_or_else(|| Error::unsupported("V2 snapshot account identity changed"))?;
            if context.tenant != 0
                && (context.tenant != source.tenant
                    || to_account.is_some()
                    || (access.account_tenant)(source_view, account)? != Some(context.tenant))
            {
                return Err(Error::unsupported("V2 cross-account restore requires sys"));
            }
            if let Some(name) = to_account {
                let target = (access.account_tenant)(source_view, name)?
                    .ok_or_else(|| Error::unsupported("V2 target account does not exist"))?;
                if target == 0 && source.tenant != 0 {
                    return Err(Error::unsupported(
                        "V2 non-sys snapshot cannot overwrite sys",
                    ));
                }
                targets.push((target, source.tenant, None, None));
            } else {
                accounts.push(source);
            }
        }
        Command::RestoreCluster { .. } => {
            if context.tenant != 0 || saved.header.scope != v2::Scope::Cluster {
                return Err(Error::unsupported(
                    "V2 cluster restore requires sys and cluster snapshot",
                ));
            }
            let historical = saved
                .accounts
                .iter()
                .map(|a| a.name.as_str())
                .collect::<BTreeSet<_>>();
            for id in source_tenants(tx, Scope::Cluster, 0)? {
                check_cancel(cancel)?;
                let name = v2::labeled_account(source_view, tx, id, access.account_name)?;
                if historical.contains(name.as_str()) {
                    continue;
                }
                let view = View::Write(tx, id, None);
                if id == 0
                    || access
                        .account_restore
                        .is_none_or(|guard| guard.active.contains_key(&id))
                    || (access.account_recovery)(tx, id, &name)?.is_none()
                    || !restorable_databases(&view)?.is_empty()
                    || !view.tables("default")?.is_empty()
                {
                    return Err(Error::unsupported(
                        "V2 cluster account topology changed with protected target",
                    ));
                }
                retire.push((name, id));
            }
            accounts.extend(&saved.accounts);
        }
        _ => return Err(storage("invalid V2 scope restore")),
    }

    let mut last_planned = 0;
    for source in accounts {
        check_cancel(cancel)?;
        let live = (access.account_tenant)(source_view, &source.name)?;
        let namespace = live.is_none()
            && source.name == format!("namespace-{}", source.tenant)
            && tx
                .open_table(crate::storage::TENANTS)
                .map_err(storage)?
                .get(source.tenant)
                .map_err(storage)?
                .is_some();
        if live == Some(source.tenant) || namespace {
            targets.push((source.tenant, source.tenant, None, None));
            continue;
        }
        if access.account_restore.is_none()
            || source.tenant == 0
            || live == Some(0)
            || source.recovery.is_none()
            || saved
                .tables
                .iter()
                .any(|t| t.tenant == source.tenant && t.database == "default")
        {
            return Err(Error::unsupported(
                "V2 snapshot cannot recreate this account",
            ));
        }
        if let Some(id) = live {
            targets.push((id, source.tenant, None, Some(source)));
        } else {
            last_planned = (access.next_account_id)(tx, last_planned)?;
            recreate.push((source, last_planned));
            targets.push((last_planned, source.tenant, None, None));
        }
    }

    // MatrixOne dropDb detaches the publications of a replaced database.
    // Only a complete cluster restore also replays its frozen publications.
    // Perform both changes under the same writer as the catalog replacement.
    let cluster = matches!(command, Command::RestoreCluster { .. });
    let mut published: BTreeMap<u64, Vec<pubs::Publication>> = BTreeMap::new();
    if tx.column_candidate() {
        for record in
            pubs::scan_publications(&tx.open_table(pubs::PUBLICATIONS).map_err(storage)?, None)?
        {
            check_cancel(cancel)?;
            published.entry(record.tenant).or_default().push(record);
        }
    }
    let mut restore_publications = Vec::new();
    if cluster {
        let identities = targets
            .iter()
            .map(|(tenant, source, _, replacement)| (*source, (*tenant, replacement.is_some())))
            .collect::<BTreeMap<_, _>>();
        let members = saved
            .accounts
            .iter()
            .map(|a| (a.name.as_str(), a.tenant))
            .collect::<BTreeMap<_, _>>();
        for account in &saved.accounts {
            let Some(records) = &account.publications else {
                if !published.is_empty() {
                    return Err(Error::unsupported(
                        "cluster snapshot lacks publication metadata",
                    ));
                }
                continue;
            };
            for record in records {
                check_cancel(cancel)?;
                let (target, replaced) = identities
                    .get(&record.tenant)
                    .copied()
                    .ok_or_else(|| storage("missing snapshot publisher"))?;
                if replaced {
                    return Err(Error::unsupported("snapshot publisher identity changed"));
                }
                if let pubs::PublicationAccounts::Named(names) = &record.accounts {
                    for name in names {
                        if !matches!(
                            members.get(name.as_str()).and_then(|id| identities.get(id)),
                            Some((_, false))
                        ) {
                            return Err(Error::unsupported(
                                "snapshot publication grantee identity changed",
                            ));
                        }
                    }
                }
                let mut restored = record.clone();
                restored.tenant = target;
                restore_publications.push(restored);
            }
        }
    }
    let mut plan = Vec::new();
    let mut row_budget = (0usize, 0usize);
    for (tenant, source_tenant, only, implicit_replacement) in targets {
        let target = View::Write(tx, tenant, None);
        if let Some(source) = implicit_replacement {
            let old = source
                .recovery
                .as_ref()
                .ok_or_else(|| Error::unsupported("V2 source account identity changed"))?;
            let current =
                (access.account_recovery)(tx, tenant, &source.name)?.ok_or_else(|| {
                    Error::unsupported("V2 target account security state cannot be restored")
                })?;
            if !target.tables("default")?.is_empty() {
                return Err(Error::unsupported(
                    "V2 same-name target account is not empty",
                ));
            }
            if current.admin == old.admin && current.verifier != old.verifier {
                if access
                    .account_restore
                    .is_none_or(|guard| guard.active.contains_key(&tenant))
                {
                    return Err(Error::unsupported(
                        "V2 restore requires disconnected target administrators",
                    ));
                }
                replace_admin.push((tenant, old));
            }
        }
        let mut names = BTreeSet::new();
        if let Some(db) = only {
            names.insert(db.name.clone());
        } else {
            names.extend(restorable_databases(&target)?);
            names.extend(
                saved
                    .databases
                    .iter()
                    .filter(|db| db.tenant == source_tenant && db.name != "default")
                    .map(|db| db.name.clone()),
            );
        }
        if let Some(records) = published.remove(&tenant) {
            for record in records {
                check_cancel(cancel)?;
                if names.contains(&record.database) && record.database != "default" {
                    if creator.role.is_some() || creator.user.is_some() {
                        return Err(Error::unsupported(
                            "detaching publications requires an administrator",
                        ));
                    }
                    let key = pubs::publication_key(tenant, &record.name);
                    tx.open_table(pubs::PUBLICATIONS)
                        .map_err(storage)?
                        .remove(key.as_str())
                        .map_err(storage)?;
                } else if cluster {
                    return Err(Error::unsupported(
                        "cluster publication outside restored databases",
                    ));
                }
            }
        }
        // Check even unaffected databases for references into the replacement set.
        for database in target.databases()? {
            check_cancel(cancel)?;
            if target.virtual_system_database(&database)? {
                continue;
            }
            if target.subscription(tenant, &database)?.is_some() {
                return Err(Error::unsupported(
                    "V2 restore with subscribed databases is not implemented",
                ));
            }
            for table in target.tables(&database)? {
                check_cancel(cancel)?;
                let schema = target
                    .without_temporary()
                    .schema(&format!("{database}.{table}"))?;
                if schema.view && tx.column_candidate() {
                    v2::FrozenView::capture(&target.without_temporary(), &database, &table)?;
                    continue;
                }
                if schema.view
                    || !schema.foreign_keys.is_empty()
                        && (!tx.column_candidate()
                            || database == "default"
                            || schema.foreign_keys.iter().any(|fk| {
                                fk.foreign_table
                                    .split_once('.')
                                    .is_none_or(|(db, _)| db != database)
                            }))
                {
                    return Err(Error::unsupported(
                        "V2 restore requires complete database dependencies",
                    ));
                }
            }
        }
        for name in names {
            check_cancel(cancel)?;
            if target.virtual_system_database(&name)? {
                return Err(Error::unsupported(
                    "V2 restore of system database is not implemented",
                ));
            }
            (access.reject_subscription_write)(&target, tenant, &name)?;
            let source = saved
                .databases
                .iter()
                .find(|db| db.tenant == source_tenant && db.name == name);
            let existed = match target.database_exists(&name) {
                Ok(()) => true,
                Err(error) if error.code == 1049 => false,
                Err(error) => return Err(error),
            };
            let preserve_database = name == "default";
            if existed {
                for table in target.tables(&name)? {
                    let qualified = format!("{name}.{table}");
                    let schema = target.without_temporary().schema(&qualified)?;
                    charge_legacy_copy(
                        tx,
                        &target.key(&qualified),
                        &schema,
                        &mut row_budget,
                        cancel,
                    )?;
                }
                let mut previously_restored = false;
                if let Some(db) = source {
                    let actual = crate::object_ids::database_id(tx, &target.key(&name))?;
                    let mut expected = [0u8; 16];
                    expected[..8].copy_from_slice(&db.id.to_be_bytes());
                    expected[8..].copy_from_slice(&actual.to_be_bytes());
                    let marker = tx
                        .open_table(RESTORED_DATABASES)
                        .map_err(storage)?
                        .get(target.key(&name).as_str())
                        .map_err(storage)?
                        .map(|v| v.value().to_vec());
                    if marker.as_ref().is_some_and(|value| value.len() != 16) {
                        return Err(storage("invalid V2 restored database identity"));
                    }
                    previously_restored = marker.as_deref() == Some(expected.as_slice());
                    let marker_for_source = marker
                        .as_ref()
                        .is_some_and(|value| value[..8] == db.id.to_be_bytes());
                    if tenant == source_tenant && actual != db.id && !previously_restored
                        || tenant != source_tenant && marker_for_source && !previously_restored
                    {
                        return Err(Error::unsupported(
                            "V2 restore target database identity changed",
                        ));
                    }
                }
                if implicit_replacement.is_some() && !previously_restored {
                    return Err(Error::unsupported(
                        "V2 same-name target database has unrelated identity",
                    ));
                }
                if (tenant == source_tenant || previously_restored) && source.is_some() {
                    for table in target.tables(&name)? {
                        if let Some(member) = saved.tables.iter().find(|t| {
                            t.tenant == source_tenant && t.database == name && t.table == table
                        }) {
                            let qualified = format!("{name}.{table}");
                            let current = target
                                .without_temporary()
                                .schema(&qualified)?
                                .id
                                .ok_or_else(|| storage("target table has no identity"))?;
                            let marker = tx
                                .open_table(RESTORED_TABLES)
                                .map_err(storage)?
                                .get(target.key(&qualified).as_str())
                                .map_err(storage)?
                                .map(|v| v.value());
                            if (tenant != source_tenant || current != member.table_id)
                                && marker != Some(current)
                            {
                                return Err(Error::unsupported(
                                    "V2 restore target table identity changed",
                                ));
                            }
                        }
                    }
                }
                if preserve_database {
                    for table in target.tables(&name)? {
                        let qualified = format!("{name}.{table}");
                        if tenant == context.tenant && source_view.temporary(&qualified)?.is_some()
                        {
                            return Err(Error::unsupported(
                                "V2 restore with temporary table shadow is not implemented",
                            ));
                        }
                        let schema = target.without_temporary().schema(&qualified)?;
                        crate::write::preflight_drop_table(
                            tx, &target, &qualified, &schema, cancel,
                        )?;
                    }
                } else {
                    (access.check_protected_database)(&target, &name)?;
                    crate::write::preflight_drop_database(tx, &target, tenant, &name, cancel)?;
                    if tenant == context.tenant {
                        for table in target.tables(&name)? {
                            if source_view.temporary(&format!("{name}.{table}"))?.is_some() {
                                return Err(Error::unsupported(
                                    "V2 restore with temporary table shadow is not implemented",
                                ));
                            }
                        }
                    }
                }
            }
            plan.push(DatabasePlan {
                tenant,
                source_tenant,
                name,
                saved: source,
                existed,
                preserve_database,
            });
        }
    }

    // Validate the entire frozen source and target before any drop, ID allocation or object write.
    let mut selected = Vec::new();
    let mut views = Vec::new();
    for db in &plan {
        if db.saved.is_none() {
            continue;
        }
        for member in saved
            .tables
            .iter()
            .filter(|t| t.tenant == db.source_tenant && t.database == db.name)
        {
            check_cancel(cancel)?;
            if let v2::RelationStorage::View(_) = &member.storage {
                if !tx.column_candidate() || creator.role.is_some() || creator.user.is_some() {
                    return Err(Error::unsupported(
                        "restoring a view requires a column administrator",
                    ));
                }
                if db.tenant == context.tenant
                    && source_view
                        .temporary(&format!("{}.{}", db.name, member.table))?
                        .is_some()
                {
                    return Err(Error::unsupported(
                        "V2 restore with temporary view shadow is not implemented",
                    ));
                }
                views.push((db.tenant, member));
                continue;
            }
            if member.schema.view
                || !member.schema.foreign_keys.is_empty() && !tx.column_candidate()
            {
                return Err(Error::unsupported(
                    "V2 restore source dependencies are not implemented",
                ));
            }
            let qualified = format!("{}.{}", member.database, member.table);
            let schema = crate::schema::create_like_schema(member.schema.clone(), &qualified)?;
            if tx.column_candidate() {
                crate::write::validate_column_schema(&schema)?;
                crate::storage::column_catalog::SchemaVersion::new(
                    1,
                    member.schema.fields.clone(),
                    member.schema.indexes.clone(),
                )
                .map_err(storage)?;
            }
            if matches!(member.storage, v2::RelationStorage::Column { .. })
                && !tx.column_candidate()
            {
                return Err(Error::unsupported(
                    "V2 column restore requires column layout",
                ));
            }
            v2::validate_restore_column(tx, member, cancel)?;
            if let v2::RelationStorage::LegacyCopy { relation } = &member.storage {
                let source = View::Write(tx, INTERNAL_TENANT, None);
                let schema = source.schema(relation)?;
                if schema.view || !schema.foreign_keys.is_empty() {
                    return Err(storage("invalid V2 frozen relation"));
                }
                if !tx.column_candidate() {
                    charge_legacy_copy(
                        tx,
                        &tenant_key(INTERNAL_TENANT, relation),
                        &schema,
                        &mut row_budget,
                        cancel,
                    )?;
                }
            }
            if db.tenant == context.tenant
                && source_view
                    .temporary(&format!("{}.{}", db.name, member.table))?
                    .is_some()
            {
                return Err(Error::unsupported(
                    "V2 restore with temporary table shadow is not implemented",
                ));
            }
            selected.push((db.tenant, member));
        }
    }
    for (name, tenant) in retire {
        check_cancel(cancel)?;
        let guard = access
            .account_restore
            .ok_or_else(|| storage("missing cluster restore admission"))?;
        (access.retire_account)(tx, &name, tenant, cancel)?;
        guard.retired.borrow_mut().push(tenant);
    }
    for (tenant, old) in replace_admin {
        check_cancel(cancel)?;
        (access.restore_admin)(tx, tenant, old)?;
    }
    for (source, tenant) in recreate {
        check_cancel(cancel)?;
        (access.recreate_account)(tx, source, tenant)?;
    }
    let mut dropped = Vec::new();
    for db in &plan {
        let target = View::Write(tx, db.tenant, None);
        let target_context = EvalContext {
            tenant: db.tenant,
            ..context
        };
        let target_creator = crate::views::Creator {
            role: if db.tenant == context.tenant {
                creator.role
            } else {
                None
            },
            user: if db.tenant == context.tenant {
                creator.user
            } else {
                None
            },
            definer: creator.definer.clone(),
        };
        if db.existed {
            if db.preserve_database {
                for table in target.tables(&db.name)? {
                    crate::write::execute(
                        (
                            Command::Drop(
                                ObjectName(vec![Ident::new(&db.name), Ident::new(table)]),
                                false,
                            ),
                            None,
                        ),
                        (tx, &target),
                        target_context,
                        cancel,
                        sequences,
                        &target_creator,
                    )?;
                }
            } else {
                crate::write::execute(
                    (Command::DropDatabase(db.name.clone(), false), None),
                    (tx, &target),
                    target_context,
                    cancel,
                    sequences,
                    &target_creator,
                )?;
            }
            if !single_database {
                dropped.push((db.tenant, db.name.clone()));
            }
        }
        if let Some(saved) = db.saved {
            if !db.preserve_database || !db.existed {
                crate::write::execute(
                    (
                        Command::CreateDatabase(db.name.clone(), false, saved.create_sql.clone()),
                        None,
                    ),
                    (tx, &target),
                    target_context,
                    cancel,
                    sequences,
                    &target_creator,
                )?;
            }
            let current = crate::object_ids::database_id(tx, &target.key(&db.name))?;
            let mut marker = [0u8; 16];
            marker[..8].copy_from_slice(&saved.id.to_be_bytes());
            marker[8..].copy_from_slice(&current.to_be_bytes());
            tx.open_table(RESTORED_DATABASES)
                .map_err(storage)?
                .insert(target.key(&db.name).as_str(), marker.as_slice())
                .map_err(storage)?;
        }
    }
    let mut staged = staged_restore;
    if tx.column_candidate() {
        staged
            .as_deref_mut()
            .expect("column restore requires autocommit")
            .get_or_insert_with(Vec::new);
        crate::storage::column_mvcc::Publisher::initialize_in(tx).map_err(storage)?;
    }
    let mut budget = RestoreBudget {
        index_bytes: row_budget.0,
        index_entries: row_budget.1,
        ..RestoreBudget::default()
    };
    // No view can depend on another view. Bind after all base tables exist.
    for (tenant, member) in selected.into_iter().chain(views) {
        let target = View::Write(tx, tenant, None);
        let qualified = format!("{}.{}", member.database, member.table);
        let owner = if tenant == context.tenant {
            creator.role
        } else {
            None
        };
        if let v2::RelationStorage::View(definition) = &member.storage {
            check_cancel(cancel)?;
            let principal = crate::views::Creator {
                role: None,
                user: None,
                definer: Some(
                    (access.implicit_definer)(&target)?
                        .ok_or_else(|| Error::unsupported("missing target view administrator"))?,
                ),
            };
            let scoped = EvalContext {
                tenant,
                database: &member.database,
                view_security_invoker: definition.invoker,
                ..context
            };
            let object = ObjectName(vec![
                Ident::new(&member.database),
                Ident::new(&member.table),
            ]);
            crate::write::execute(
                (
                    Command::CreateView(object, definition.query()?, definition.source.clone()),
                    None,
                ),
                (tx, &target),
                scoped,
                cancel,
                sequences,
                &principal,
            )?;
            let rebound = target.schema(&qualified)?;
            if !rebound.view
                || serde_json::to_vec(&rebound.fields).map_err(storage)?
                    != serde_json::to_vec(&member.schema.fields).map_err(storage)?
            {
                return Err(Error::unsupported(
                    "restored view no longer matches frozen columns",
                ));
            }
        } else if tx.column_candidate() {
            let item = stage_column_table_restore(
                tx,
                &target,
                &qualified,
                member,
                sequences,
                owner,
                cancel,
                &mut budget,
            )?;
            staged
                .as_deref_mut()
                .expect("column restore requires autocommit")
                .as_mut()
                .expect("restore publication initialized")
                .push(item);
        } else if let v2::RelationStorage::LegacyCopy { relation } = &member.storage {
            let source = View::Write(tx, INTERNAL_TENANT, None);
            clone_table_with_starts(
                &source,
                relation,
                &target,
                &qualified,
                tx,
                sequences,
                cancel,
                owner,
                Some(&member.auto_increment_next),
            )?;
        } else {
            return Err(Error::unsupported(
                "V2 column restore requires column layout",
            ));
        }
        let id = target
            .schema(&qualified)?
            .id
            .ok_or_else(|| storage("restored table has no identity"))?;
        tx.open_table(RESTORED_TABLES)
            .map_err(storage)?
            .insert(target.key(&qualified).as_str(), id)
            .map_err(storage)?;
    }
    for record in restore_publications {
        check_cancel(cancel)?;
        let target = View::Write(tx, record.tenant, None);
        target.database_exists(&record.database)?;
        if (access.account_name)(&target, record.tenant)? != record.account {
            return Err(storage("restored publication tenant mismatch"));
        }
        let key = pubs::publication_key(record.tenant, &record.name);
        let bytes = serde_json::to_vec(&record).map_err(storage)?;
        pubs::check_record_size(&bytes)?;
        if tx
            .open_table(pubs::PUBLICATIONS)
            .map_err(storage)?
            .insert(key.as_str(), bytes.as_slice())
            .map_err(storage)?
            .is_some()
        {
            return Err(storage("duplicate restored publication"));
        }
    }
    Ok((Reply::default(), dropped))
}
