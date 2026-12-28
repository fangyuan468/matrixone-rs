use super::alter::alter;
use super::assignment::{
    assignment, bind_timestamp_default, coerce_in_session, creation_time, default_assignment,
    update_assignments, updated_row,
};
use super::dml::{apply_target_writes, execute_joined_delete, execute_multi_update};
use super::guard::{
    CloneRelation, DropDatabasePlan, clone_column_data, duplicate_database, history_drop_error,
    preflight_drop_database, preflight_drop_table, private_column_table, protect_system_table,
    validate_column_schema,
};
use super::input::{DmlTarget, WriteInput};
#[cfg(test)]
use super::insert::record_insert_workspace;
use super::insert::{
    DuplicateAction, DuplicateState, DuplicateTarget, dml_schema, duplicate_assignments,
    encode_insert_row, hash_set_workspace, insert_assignments, insert_row_key_scratch,
    prepare_selected_insert_row, selected_row_scratch,
};
use super::prepare::{delete_order, duplicate_primary, primary_row_key, value_count};
use super::referential::{ReferentialOperation, ReferentialRoot};
use super::stage::{dml_rows, replace_column_table, stage_column_insert, staged_replace};
#[cfg(test)]
use super::state::{CANCEL_AFTER_COLUMN_CREATE, CANCEL_AFTER_GENERATION_STAGE};
use crate::context::EvalContext;
use crate::expr::eval;
use crate::expr::truth;
use crate::kv::ReadTransaction;
use crate::kv::ReadableTable;
use crate::kv::WriteTransaction;
use crate::schema::schema;
use crate::schema::table_name;
use crate::sql::Command;
use crate::storage::CATALOG;
use crate::storage::DATABASES;
use crate::storage::View;
use crate::storage::row_key;
use crate::types::*;
use sqlparser::ast::*;
use std::collections::BTreeMap;
use std::collections::HashMap;
use std::collections::HashSet;
use std::sync::atomic::AtomicBool;

pub(crate) fn execute(
    (command, selected_rows): (Command, Option<WriteInput>),
    (tx, source_view): (&WriteTransaction, &View<'_>),
    context: EvalContext<'_>,
    cancel: &AtomicBool,
    sequences: &crate::sequences::Sequences,
    creator: &crate::views::Creator,
) -> Result<Reply> {
    execute_with_columns(
        (command, selected_rows),
        (DmlTarget::Native(tx), source_view),
        context,
        cancel,
        sequences,
        creator,
    )
}

pub(crate) fn execute_staged(
    (command, selected_rows): (Command, Option<WriteInput>),
    snapshot: &ReadTransaction,
    view: &View<'_>,
    context: EvalContext<'_>,
    cancel: &AtomicBool,
    sequences: &crate::sequences::Sequences,
    creator: &crate::views::Creator,
) -> Result<Reply> {
    let writes = snapshot
        .sql_writes()
        .ok_or_else(|| storage("missing SQL workspace"))?;
    if !matches!(view, View::Read(tx, _, _) if std::ptr::eq(*tx, snapshot)) {
        return Err(storage("staged DML snapshot does not match view"));
    }
    let checkpoint = writes.checkpoint();
    let result = execute_with_columns(
        (command, selected_rows),
        (DmlTarget::Staged(snapshot), view),
        context,
        cancel,
        sequences,
        creator,
    );
    if result.is_err() {
        writes.rollback_to(checkpoint);
    }
    result
}

fn execute_with_columns(
    (command, selected_rows): (Command, Option<WriteInput>),
    (target, source_view): (DmlTarget<'_>, &View<'_>),
    context: EvalContext<'_>,
    cancel: &AtomicBool,
    sequences: &crate::sequences::Sequences,
    creator: &crate::views::Creator,
) -> Result<Reply> {
    let database = context.database;
    let role = creator.role;
    let view = match target {
        DmlTarget::Native(tx) => View::Write(tx, context.tenant, None),
        DmlTarget::Staged(tx) => match source_view {
            View::Read(_, tenant, temporary) => View::Read(tx, *tenant, *temporary),
            _ => return Err(storage("staged DML requires a read view")),
        },
    };
    let _ddl_column_access = matches!(
        command,
        Command::Create(..)
            | Command::Truncate(..)
            | Command::Drop(..)
            | Command::DropDatabase(..)
            | Command::Alter(..)
            | Command::CreateIndex(..)
            | Command::DropIndex(..)
    )
    .then(|| view.column_access())
    .flatten();
    if matches!(&command, Command::Delete(delete, _) if crate::sql::projected_delete(delete)) {
        let Some(WriteInput::Delete(input)) = selected_rows else {
            return Err(storage("missing materialized DELETE projection"));
        };
        return execute_joined_delete(*input, target.native()?, &view, cancel);
    }
    if crate::sql::projected_update(&command) {
        let tx = target.native()?;
        let Some(WriteInput::Update(update)) = selected_rows else {
            return Err(storage("missing materialized UPDATE projection"));
        };
        return execute_multi_update(*update, tx, context, cancel, sequences);
    }
    let selected_rows = match selected_rows {
        Some(WriteInput::TextLoad(input)) => {
            let tx = target.native()?;
            let Command::Insert(insert, parameters) = &command else {
                return Err(storage("unexpected text LOAD write command"));
            };
            let mut reply = Reply::default();
            let mut batches = 0usize;
            crate::load::stream_text(&input, cancel, |rows| {
                batches += 1;
                let batch = execute_with_columns(
                    (
                        Command::Insert(insert.clone(), *parameters),
                        Some(WriteInput::Load(rows)),
                    ),
                    (target, source_view),
                    context,
                    cancel,
                    sequences,
                    creator,
                )?;
                reply.affected = reply.affected.saturating_add(batch.affected);
                if batch.insert_id != 0 {
                    reply.insert_id = batch.insert_id;
                }
                Ok(())
            })?;
            if batches == 0 {
                return execute(
                    (command, Some(WriteInput::Load(Vec::new()))),
                    (tx, source_view),
                    context,
                    cancel,
                    sequences,
                    creator,
                );
            }
            #[cfg(test)]
            {
                CANCEL_AFTER_GENERATION_STAGE.with(|armed| {
                    if armed.replace(false) {
                        cancel.store(true, std::sync::atomic::Ordering::Release);
                    }
                });
                check_cancel(cancel)?;
            }
            return Ok(reply);
        }
        selected_rows => selected_rows,
    };
    let mut clone_input = None;
    let mut load_input = false;
    let mut selected_charge = None;
    let selected_rows = match selected_rows {
        Some(WriteInput::StagedRows(rows, charge)) => {
            selected_charge = Some(charge);
            Some(rows)
        }
        Some(WriteInput::Rows(rows)) => Some(rows),
        Some(WriteInput::Load(rows)) => {
            load_input = true;
            Some(rows)
        }
        Some(WriteInput::Clone(input)) => {
            clone_input = Some(*input);
            None
        }
        None => None,
        Some(WriteInput::TextLoad(_)) => {
            return Err(storage("text LOAD input bypassed streaming dispatch"));
        }
        Some(WriteInput::Update(_) | WriteInput::Delete(_)) => {
            return Err(storage("unexpected multi-table UPDATE write input"));
        }
    };
    if !matches!(
        &command,
        Command::Insert(..) | Command::Update(..) | Command::Delete(..)
    ) {
        let tx = target.native()?;
        return match command {
            Command::CreateDataBranch { .. }
            | Command::MergeDataBranch { .. }
            | Command::DiffDataBranch { .. }
            | Command::CreateSnapshot { .. }
            | Command::DropSnapshot { .. }
            | Command::RestoreAccount { .. }
            | Command::RestoreDatabase { .. }
            | Command::RestoreTable { .. }
            | Command::RestoreCluster { .. } => Err(storage(
                "snapshot command bypassed persistent write dispatch",
            )),
            Command::DropDatabase(name, if_exists) => {
                let DropDatabasePlan {
                    tables,
                    column_ranges,
                    columns,
                } = match preflight_drop_database(tx, &view, context.tenant, &name, cancel) {
                    Ok(plan) => plan,
                    Err(error) if error.code == 1049 && if_exists => return Ok(Reply::default()),
                    Err(error) if error.code == 1049 => {
                        return Err(Error::new(
                            1008,
                            "HY000",
                            format!("Can't drop database '{name}'; database doesn't exist"),
                        ));
                    }
                    Err(error) => return Err(error),
                };
                let start = view.key(&format!("{name}."));
                let end = view.key(&format!("{name}/"));
                check_cancel(cancel)?;
                if !columns.is_empty() {
                    tx.discard_column_pending_for(&columns).map_err(storage)?;
                }
                for (tenant, table) in columns {
                    crate::storage::column_catalog::detach(tx, tenant, table).map_err(storage)?;
                    if tx.is_new_column_table(tenant, table) {
                        tx.drop_new_column_table(tenant, table).map_err(storage)?;
                    } else {
                        tx.retire_column_table(tenant, table).map_err(storage)?;
                    }
                }
                // Once mutation starts, finish without cancellation; storage failures
                // discard the whole write transaction at the session boundary.
                let _ = column_ranges;
                crate::indexes::cleanup_range(tx, &start, &end)?;
                #[cfg(test)]
                crate::ownership::checkpoint("cleanup_rows_removed")?;
                #[cfg(test)]
                crate::ownership::checkpoint("cleanup_indexes_removed")?;
                let mut catalog = tx.open_table(CATALOG).map_err(storage)?;
                for table in tables {
                    catalog
                        .remove(view.key(&format!("{name}.{table}")).as_str())
                        .map_err(storage)?;
                }
                drop(catalog);
                let database_key = view.key(&name);
                tx.open_table(DATABASES)
                    .map_err(storage)?
                    .remove(database_key.as_str())
                    .map_err(storage)?;
                crate::object_ids::remove_database(tx, &database_key)?;
                crate::publication_storage::remove_subscription(tx, context.tenant, &name)?;
                // Once DDL mutation starts, finish related metadata cleanup before
                // observing cancellation; otherwise an explicit transaction could
                // retain grants for a deleted and subsequently recreated object.
                let finish_cleanup = AtomicBool::new(false);
                crate::ownership::remove_database(tx, context.tenant, &name, &finish_cleanup)?;
                crate::database_privileges::remove_database(tx, context.tenant, &name)?;
                crate::table_privileges::remove_database(
                    tx,
                    context.tenant,
                    &name,
                    &finish_cleanup,
                )?;
                crate::views::remove_database(tx, context.tenant, &name)?;
                #[cfg(test)]
                crate::ownership::checkpoint("database_grants_removed")?;
                Ok(Reply::default())
            }
            Command::CreateDatabase(name, if_not_exists, source) => {
                if view.contains_database(&name)? {
                    return if if_not_exists {
                        Ok(Reply::default())
                    } else {
                        Err(duplicate_database(&name))
                    };
                }
                let key = view.key(&name);
                let id = crate::object_ids::create_database(tx, &key)?;
                if let Some(source) = source {
                    crate::object_ids::record_database_sql(tx, id, &source)?;
                }
                crate::ownership::record(tx, context.tenant, &name, role)?;
                Ok(Reply {
                    affected: 1,
                    ..Default::default()
                })
            }
            Command::Create(
                mut create,
                extracted_index_options,
                inferred_schema,
                wide_auto_increment_start,
                _,
            ) => {
                let name = table_name(&create.name, database)?;
                protect_system_table(&view, &name)?;
                view.database_exists(name.split('.').next().unwrap())?;
                let catalog = tx.open_table(CATALOG).map_err(storage)?;
                let key = view.key(&name);
                if catalog.get(key.as_str()).map_err(storage)?.is_some() {
                    if create.if_not_exists {
                        return Ok(Reply::default());
                    }
                    return Err(Error::new(
                        1050,
                        "42S01",
                        format!("table {} already exists", name.rsplit('.').next().unwrap()),
                    ));
                }
                let mut schema = match inferred_schema {
                    Some(schema) => schema,
                    None => {
                        let mut schema = schema(&create, true, &extracted_index_options)?;
                        crate::default_expr::bind_schema(&create, &mut schema)?;
                        schema
                    }
                };
                match &create.comment {
                    Some(CommentDef::WithEq(comment) | CommentDef::WithoutEq(comment)) => {
                        schema.comment.clone_from(comment);
                    }
                    Some(CommentDef::AfterColumnDefsWithoutEq(_)) => {
                        return Err(Error::unsupported(
                            "table comment placement is not implemented",
                        ));
                    }
                    None if create.query.is_some() => schema.comment.clear(),
                    None => {}
                }
                schema.created_time = Some(creation_time(context)?);
                for field in &mut schema.fields {
                    bind_timestamp_default(field, context)?;
                }
                if schema.fields.iter().any(|f| f.auto_increment) {
                    let option = wide_auto_increment_start
                        .or_else(|| create.auto_increment_offset.map(u64::from));
                    let start = match option {
                        Some(start) if start != 0 => start,
                        _ => context.auto_increment_offset,
                    };
                    if let Some(input) = clone_input.as_ref() {
                        sequences.create_cloned(
                            tx,
                            &mut schema,
                            start,
                            &input.auto_increment_starts,
                        )?;
                    } else {
                        sequences.create(tx, &mut schema, start)?;
                    }
                }
                crate::object_ids::initialize_schema(
                    tx,
                    &view.key(name.split('.').next().unwrap()),
                    &mut schema,
                )?;
                drop(catalog);
                if clone_input
                    .as_ref()
                    .is_some_and(|input| !input.schema.foreign_keys.is_empty())
                {
                    return Err(Error::unsupported(
                        "CREATE TABLE CLONE with foreign keys is not implemented",
                    ));
                }
                if create.clone.is_none() {
                    crate::foreign_keys::bind_create(&mut schema, &create, &view, database)?;
                }
                let data = serde_json::to_vec(&schema).map_err(storage)?;
                // CLONE copies raw rows below, bypassing ordinary posting writes.
                // Its indexes remain scan-only until they are explicitly rebuilt.
                if !create.temporary
                    && clone_input.is_none()
                    && schema
                        .indexes
                        .iter()
                        .any(|index| index.is_fulltext() && index.parser == "json_value")
                {
                    crate::fulltext::postings::initialize(tx)?;
                    for index in schema
                        .indexes
                        .iter()
                        .filter(|index| index.is_fulltext() && index.parser == "json_value")
                    {
                        let postings =
                            crate::fulltext::postings::backfill(&key, index, &[], cancel)?;
                        crate::fulltext::postings::apply(tx, Some(&postings))?;
                    }
                }
                validate_column_schema(&schema)?;
                let id = schema.id.ok_or_else(|| storage("missing table identity"))?;
                let column_schema = crate::storage::column_catalog::SchemaVersion::new(
                    1,
                    schema.fields.clone(),
                    schema.indexes.clone(),
                )
                .map_err(storage)?;
                crate::storage::column_mvcc::Publisher::initialize_in(tx).map_err(storage)?;
                crate::object_ids::reserve_column_ids_in(
                    tx,
                    crate::object_ids::ColumnIdKind::Row,
                    1,
                )?;
                crate::storage::column_catalog::create(tx, context.tenant, id, &column_schema)
                    .map_err(storage)?;
                crate::storage::column_catalog::activate_new_table(tx, context.tenant, id)
                    .map_err(storage)?;
                let mut catalog = tx.open_table(CATALOG).map_err(storage)?;
                catalog
                    .insert(key.as_str(), data.as_slice())
                    .map_err(storage)?;
                drop(catalog);
                #[cfg(test)]
                if !schema.indexes.is_empty() {
                    crate::ownership::checkpoint("index_catalog_written")?;
                }
                #[cfg(test)]
                if schema.fields.iter().any(|field| !field.comment.is_empty()) {
                    crate::ownership::checkpoint("column_comment_catalog_written")?;
                }
                #[cfg(test)]
                if !schema.comment.is_empty() {
                    crate::ownership::checkpoint("table_comment_catalog_written")?;
                }
                crate::ownership::record(tx, context.tenant, &name, role)?;
                tx.record_new_column_table(
                    context.tenant,
                    schema.id.ok_or_else(|| storage("missing table identity"))?,
                );
                #[cfg(test)]
                if CANCEL_AFTER_COLUMN_CREATE.with(|armed| armed.replace(false)) {
                    cancel.store(true, std::sync::atomic::Ordering::Release);
                    check_cancel(cancel)?;
                }
                if let Some(input) = clone_input {
                    // Catalog mutation has started. Finish the complete raw copy so a
                    // recoverable cancellation cannot expose a partially cloned table.
                    let finish = AtomicBool::new(false);
                    clone_column_data(
                        CloneRelation {
                            view: source_view,
                            name: &input.source,
                        },
                        tx,
                        CloneRelation {
                            view: &view,
                            name: &name,
                        },
                        &schema,
                        context.tenant,
                        true,
                        &finish,
                    )?;
                    #[cfg(test)]
                    crate::ownership::checkpoint("clone_data_written")?;
                }
                if let Some(query) = create.query.take() {
                    let insert = Insert {
                        or: None,
                        ignore: false,
                        into: true,
                        table_name: create.name.clone(),
                        table_alias: None,
                        columns: Vec::new(),
                        overwrite: false,
                        source: Some(query),
                        partitioned: None,
                        after_columns: Vec::new(),
                        table: false,
                        on: None,
                        returning: None,
                        replace_into: false,
                        priority: None,
                        insert_alias: None,
                    };
                    // The catalog mutation has started. Finish the bounded insert
                    // just as other multi-step DDL finishes its related cleanup.
                    let finish = AtomicBool::new(false);
                    execute(
                        (
                            Command::Insert(insert, 0),
                            selected_rows.map(WriteInput::Rows),
                        ),
                        (tx, source_view),
                        context,
                        &finish,
                        sequences,
                        creator,
                    )?;
                }
                Ok(Reply::default())
            }
            Command::CreateIndex(object, name, columns, unique, options) => {
                let table = table_name(&object, database)?;
                protect_system_table(&view, &table)?;
                view.database_exists(table.split('.').next().unwrap())?;
                let mut schema = view.schema(&table)?;
                if schema.view {
                    return Err(Error::new(
                        20101,
                        "HY000",
                        "internal error: primary key cannot be empty for secondary index",
                    ));
                }
                if schema.indexes.len() >= 16 {
                    return Err(Error::unsupported(
                        "at most 16 secondary indexes are implemented",
                    ));
                }
                if schema.indexes.iter().any(|index| index.name == name)
                    || (name == "primary" && !schema.primary.is_empty())
                {
                    return Err(Error::new(
                        1061,
                        "42000",
                        format!("duplicate key name '{name}'"),
                    ));
                }
                let mut indexes = crate::schema::index_definitions(
                    &schema.fields,
                    &schema.primary,
                    vec![(Some(name.clone()), columns, unique, options)],
                )?;
                let index = indexes.pop().expect("one index definition");
                crate::schema::check_fulltext_columns(&schema.indexes, &index)?;
                if crate::schema::duplicate_ivfflat(&schema.indexes, &index) {
                    return Err(Error::unsupported(
                        "Multiple IVFFLAT indexes are not allowed to use the same column",
                    ));
                }
                let private_table =
                    private_column_table(tx, &view, &table, context.tenant, &schema)?;
                if private_table.is_some() && index.is_fulltext() {
                    return Err(Error::unsupported(
                        "fulltext index creation on a private table requires autocommit",
                    ));
                }
                let index_name = index.name.clone();
                schema.indexes.push(index);
                schema.indexes.sort_by_key(|index| !index.unique);
                crate::object_ids::initialize_schema(
                    tx,
                    &view.key(table.split('.').next().unwrap()),
                    &mut schema,
                )?;
                let position = schema
                    .indexes
                    .iter()
                    .position(|index| index.name == index_name)
                    .ok_or_else(|| storage("new index definition is missing"))?;
                let index = &schema.indexes[position];
                if crate::fulltext::json::needs_validation(&schema, index) {
                    view.for_each_row(&table, cancel, None, None, &mut |(_, row)| {
                        crate::fulltext::json::validate_document(index, &row, cancel)?;
                        Ok(true)
                    })?;
                }
                let posting_changes = if crate::fulltext::postings::eligible(index)
                    && view.temporary(&table)?.is_none()
                {
                    if let Some((algorithm, changes)) = crate::fulltext::postings::backfill_run(
                        &view, &table, &schema, index, cancel,
                    )? {
                        schema.indexes[position].algorithm = algorithm;
                        Some(changes)
                    } else {
                        let rows = view.rows(&table, cancel, None)?;
                        Some(crate::fulltext::postings::backfill(
                            &view.key(&table),
                            index,
                            &rows,
                            cancel,
                        )?)
                    }
                } else {
                    None
                };
                let index = &schema.indexes[position];
                let changes = if index.is_fulltext() {
                    None
                } else if index.is_ivfflat() {
                    if view.temporary(&table)?.is_some() {
                        return Err(Error::unsupported(
                            "IVFFLAT indexes on temporary tables are not implemented",
                        ));
                    }
                    Some(crate::indexes::Changes::ivfflat(
                        crate::ivfflat::prepare_backfill(
                            tx, &view, &table, &schema, index, cancel,
                        )?,
                    ))
                } else {
                    let rows = if index.shares_primary() {
                        Vec::new()
                    } else {
                        view.rows(&table, cancel, None)?
                    };
                    crate::indexes::prepare_backfill(
                        tx,
                        &view.key(&table),
                        &schema,
                        index,
                        rows,
                        cancel,
                    )?
                };
                let data = serde_json::to_vec(&schema).map_err(storage)?;
                check_cancel(cancel)?;
                // From here, storage errors are fatal and the complete write transaction is discarded.
                crate::indexes::initialize(tx)?;
                if posting_changes.is_some() {
                    crate::fulltext::postings::initialize(tx)?;
                }
                if index.is_ivfflat() {
                    crate::ivfflat::initialize(tx)?;
                }
                if let Some(id) = private_table {
                    crate::storage::column_catalog::set_private_indexes(
                        tx,
                        context.tenant,
                        id,
                        &schema.indexes,
                    )
                    .map_err(storage)?;
                }
                crate::indexes::apply(tx, changes)?;
                crate::fulltext::postings::apply(tx, posting_changes.as_ref())?;
                #[cfg(test)]
                crate::ownership::checkpoint("index_backfill_entries_written")?;
                tx.open_table(CATALOG)
                    .map_err(storage)?
                    .insert(view.key(&table).as_str(), data.as_slice())
                    .map_err(storage)?;
                #[cfg(test)]
                crate::ownership::checkpoint("index_backfill_catalog_written")?;
                Ok(Reply::default())
            }
            Command::DropIndex(object, name, if_exists) => {
                let table = table_name(&object, database)?;
                protect_system_table(&view, &table)?;
                view.database_exists(table.split('.').next().unwrap())?;
                let mut schema = view.schema(&table)?;
                let Some(position) = schema.indexes.iter().position(|index| index.name == name)
                else {
                    return if if_exists {
                        Ok(Reply::default())
                    } else {
                        Err(Error::new(
                            20101,
                            "HY000",
                            format!("internal error: not found index: {name}"),
                        ))
                    };
                };
                let private_table =
                    private_column_table(tx, &view, &table, context.tenant, &schema)?;
                let index = schema.indexes.remove(position);
                if private_table.is_some() && !index.is_regular() {
                    return Err(Error::unsupported(
                        "dropping a special index on a private table requires autocommit",
                    ));
                }
                crate::foreign_keys::validate_dependencies(&view, &table, &schema)?;
                let data = serde_json::to_vec(&schema).map_err(storage)?;
                check_cancel(cancel)?;
                // Once mutation starts, storage errors discard the complete transaction.
                if let Some(id) = private_table {
                    crate::storage::column_catalog::set_private_indexes(
                        tx,
                        context.tenant,
                        id,
                        &schema.indexes,
                    )
                    .map_err(storage)?;
                }
                crate::indexes::cleanup_index(tx, &view.key(&table), &index)?;
                #[cfg(test)]
                crate::ownership::checkpoint("index_drop_entries_written")?;
                tx.open_table(CATALOG)
                    .map_err(storage)?
                    .insert(view.key(&table).as_str(), data.as_slice())
                    .map_err(storage)?;
                #[cfg(test)]
                crate::ownership::checkpoint("index_drop_catalog_written")?;
                Ok(Reply::default())
            }
            Command::Alter(object, operations) => {
                alter(tx, context, &object, operations, cancel, sequences)
            }
            Command::CreateView(object, query, source) => {
                crate::relation_bind::validate_view_aliases(&query)?;
                let name = table_name(&object, database)?;
                protect_system_table(&view, &name)?;
                view.database_exists(name.split('.').next().unwrap())?;
                let key = view.key(&name);
                if tx
                    .open_table(CATALOG)
                    .map_err(storage)?
                    .get(key.as_str())
                    .map_err(storage)?
                    .is_some()
                {
                    return Err(Error::new(
                        1050,
                        "42S01",
                        format!("table {} already exists", name.rsplit('.').next().unwrap()),
                    ));
                }
                let expanded_relations = crate::sql::is_multi(&query)
                    || crate::bind::has_subquery(&query)
                    || crate::sql::has_derived(&query);
                let query = if expanded_relations {
                    query
                } else {
                    crate::relation_bind::query(&query, true)?
                };
                crate::views::validate_dependencies(&query, &view, database, &name, cancel)?;
                let mut bound = expanded_relations || crate::aggregate::core::needed(&query);
                let mut schema = if bound {
                    crate::views::bound_schema(
                        &query,
                        &view,
                        context,
                        cancel,
                        crate::execute::route::Route::bind_query,
                    )?
                } else {
                    crate::views::ensure_legacy_readable(&query)?;
                    let (legacy_schema, needs_binding) = crate::views::schema_for_create(
                        &query,
                        &view,
                        context,
                        cancel,
                        crate::execute::route::Route::bind_query,
                    )?;
                    if needs_binding {
                        bound = true;
                        crate::views::bound_schema(
                            &query,
                            &view,
                            context,
                            cancel,
                            crate::execute::route::Route::bind_query,
                        )?
                    } else {
                        legacy_schema
                    }
                };
                if bound
                    && !matches!(crate::sql::compile_stored(&query.to_string(), false),
                    Ok(crate::sql::Command::Select(ref parsed, 0)) if parsed == &query)
                {
                    return Err(Error::unsupported("view definition cannot be rebound"));
                }
                schema.created_time = Some(creation_time(context)?);
                crate::object_ids::initialize_schema(
                    tx,
                    &view.key(name.split('.').next().unwrap()),
                    &mut schema,
                )?;
                let data = serde_json::to_vec(&schema).map_err(storage)?;
                if source.is_empty() {
                    return Err(storage("missing original CREATE VIEW source"));
                }
                let definition = crate::views::Definition {
                    sql: query.to_string(),
                    database: database.to_owned(),
                    role: creator.role,
                    invoker: context.view_security_invoker,
                    source: Some(source),
                    creator: creator.user,
                    definer: creator.definer.clone(),
                    bound,
                };
                check_cancel(cancel)?;
                crate::indexes::initialize(tx)?;
                tx.open_table(CATALOG)
                    .map_err(storage)?
                    .insert(key.as_str(), data.as_slice())
                    .map_err(storage)?;
                #[cfg(test)]
                crate::ownership::checkpoint("view_catalog_written")?;
                crate::views::insert(tx, context.tenant, &name, &definition)?;
                #[cfg(test)]
                crate::ownership::checkpoint("view_definition_written")?;
                crate::ownership::record(tx, context.tenant, &name, role)?;
                Ok(Reply::default())
            }
            Command::DropView(object, if_exists) => {
                let name = table_name(&object, database)?;
                protect_system_table(&view, &name)?;
                match view.schema(&name) {
                    Ok(schema) if schema.view => (),
                    Ok(_) => return Err(Error::new(1347, "HY000", "object is not a view")),
                    Err(error) if if_exists && error.code == 1146 => return Ok(Reply::default()),
                    Err(error) => return Err(error),
                }
                if crate::views::definition(&view, &name)?.is_none() {
                    return Err(storage("missing view definition"));
                }
                tx.history_check_drop(&view.key(&name))
                    .map_err(history_drop_error)?;
                check_cancel(cancel)?;
                tx.open_table(CATALOG)
                    .map_err(storage)?
                    .remove(view.key(&name).as_str())
                    .map_err(storage)?;
                crate::views::remove_object(tx, context.tenant, &name)?;
                crate::ownership::remove_table(tx, context.tenant, &name, &AtomicBool::new(false))?;
                #[cfg(test)]
                crate::ownership::checkpoint("view_grants_removed")?;
                Ok(Reply::default())
            }
            Command::Drop(name, if_exists) => {
                let name = table_name(&name, database)?;
                protect_system_table(&view, &name)?;
                let drop_table = || -> Result<Reply> {
                    let schema = match view.schema(&name) {
                        Ok(schema) if schema.view && if_exists => return Ok(Reply::default()),
                        Ok(schema) if schema.view => {
                            return Err(Error::new(1146, "42S02", format!("no such table {name}")));
                        }
                        Ok(schema) => schema,
                        Err(e) if if_exists && e.code == 1146 => return Ok(Reply::default()),
                        Err(e) => return Err(e),
                    };
                    let column_table = preflight_drop_table(tx, &view, &name, &schema, cancel)?;
                    if column_table {
                        let table = schema
                            .id
                            .ok_or_else(|| storage("missing relation identity"))?;
                        let private =
                            private_column_table(tx, &view, &name, context.tenant, &schema)?;
                        let physical = view.key(&name);
                        if tx.history_registered(&physical).map_err(storage)? {
                            crate::storage::archive_column_drop_history(tx, &physical, &schema)?;
                        }
                        crate::storage::column_catalog::detach(tx, context.tenant, table)
                            .map_err(storage)?;
                        if let Some(id) = private {
                            tx.drop_new_column_table(context.tenant, id)
                                .map_err(storage)?;
                        } else {
                            tx.discard_column_pending_if_only(context.tenant, table)
                                .map_err(storage)?;
                            tx.retire_column_table(context.tenant, table)
                                .map_err(storage)?;
                        }
                    }
                    let start = format!("{}/", view.key(&name));
                    let end = format!("{}0", view.key(&name));
                    let _ = column_table;
                    // Column drops detach the layout above instead of scanning
                    // rows. The fault point stays here so a failed cleanup
                    // still rolls the catalog change back with the transaction.
                    #[cfg(test)]
                    crate::ownership::checkpoint("cleanup_rows_removed")?;
                    crate::indexes::cleanup_range(tx, &start, &end)?;
                    #[cfg(test)]
                    crate::ownership::checkpoint("cleanup_indexes_removed")?;
                    let archived = {
                        let db = name
                            .split_once('.')
                            .ok_or_else(|| storage("invalid relation name"))?
                            .0;
                        let db_id = crate::object_ids::database_id(tx, &view.key(db))?;
                        tx.history_drop_catalog(&view.key(&name), db_id)
                            .map_err(history_drop_error)?
                    };
                    if !archived {
                        tx.open_table(CATALOG)
                            .map_err(storage)?
                            .remove(view.key(&name).as_str())
                            .map_err(storage)?;
                    }
                    let finish_cleanup = AtomicBool::new(false);
                    crate::ownership::remove_table(tx, context.tenant, &name, &finish_cleanup)?;
                    crate::table_privileges::remove_table(
                        tx,
                        context.tenant,
                        &name,
                        &finish_cleanup,
                    )?;
                    #[cfg(test)]
                    crate::ownership::checkpoint("table_grants_removed")?;
                    Ok(Reply::default())
                };
                tx.history_drop_statement(&view.key(&name), drop_table)
            }
            Command::DropMany(names, if_exists) => {
                let mut tables = Vec::with_capacity(names.len());
                for object in names {
                    let name = table_name(&object, database)?;
                    protect_system_table(&view, &name)?;
                    match view.schema(&name) {
                        Ok(schema) if schema.view && !if_exists => {
                            return Err(Error::new(1146, "42S02", format!("no such table {name}")));
                        }
                        Ok(schema) if schema.view => {
                            tables.push(object);
                            continue;
                        }
                        Ok(_) => (),
                        Err(error) if if_exists && error.code == 1146 => {
                            tables.push(object);
                            continue;
                        }
                        Err(error) => return Err(error),
                    }
                    {
                        tx.history_check_drop(&view.key(&name))
                            .map_err(history_drop_error)?;
                        if tx.history_registered(&view.key(&name)).map_err(storage)? {
                            return Err(Error::unsupported(
                                "multiple DROP involving a history-protected table is not implemented",
                            ));
                        }
                    }
                    tables.push(object);
                }
                check_cancel(cancel)?;
                // As with single-table range cleanup, cancellation after the first
                // mutation must not strand a later table in an explicit transaction.
                let cleanup_cancel = AtomicBool::new(false);
                let cleanup_context = EvalContext {
                    cancel: &cleanup_cancel,
                    ..context
                };
                for object in tables {
                    execute(
                        (Command::Drop(object, if_exists), None),
                        (tx, source_view),
                        cleanup_context,
                        &cleanup_cancel,
                        sequences,
                        creator,
                    )?;
                }
                Ok(Reply::default())
            }
            Command::Truncate(name) => {
                let name = table_name(&name, database)?;
                protect_system_table(&view, &name)?;
                let mut schema = view.schema(&name)?;
                if schema.view {
                    return Err(Error::unsupported("TRUNCATE VIEW is not implemented"));
                }
                if !schema.foreign_keys.is_empty() {
                    return Err(Error::unsupported(
                        "TRUNCATE a table with foreign keys is not implemented",
                    ));
                }
                crate::foreign_keys::reject_drop(&view, &name)?;
                if view.column_table(&name)?.is_some() {
                    tx.history_check_drop(&view.key(&name))
                        .map_err(history_drop_error)?;
                    if tx.history_registered(&view.key(&name)).map_err(storage)? {
                        return Err(Error::unsupported(
                            "TRUNCATE of a history-protected column table is not implemented",
                        ));
                    }
                    let old = schema.id.ok_or_else(|| storage("missing table identity"))?;
                    let private = private_column_table(tx, &view, &name, context.tenant, &schema)?;
                    let start = format!("{}/", view.key(&name));
                    let end = format!("{}0", view.key(&name));
                    crate::indexes::cleanup_range_preserving_ivfflat_centroids(tx, &start, &end)?;
                    #[cfg(test)]
                    crate::ownership::checkpoint("cleanup_indexes_removed")?;
                    if schema.sequence.is_some() {
                        sequences.create(tx, &mut schema, 1)?;
                        #[cfg(test)]
                        crate::ownership::checkpoint("truncate_sequence")?;
                    }
                    #[cfg(test)]
                    crate::ownership::checkpoint("cleanup_rows_removed")?;
                    replace_column_table(
                        tx,
                        &view,
                        &name,
                        context.tenant,
                        &mut schema,
                        old,
                        private,
                    )?;
                    #[cfg(test)]
                    crate::ownership::checkpoint("truncate_rows")?;
                    return Ok(Reply::default());
                }
                let start = format!("{}/", view.key(&name));
                let end = format!("{}0", view.key(&name));
                check_cancel(cancel)?;
                if schema.sequence.is_some() {
                    // The durable sidecar object can be orphaned on rollback; its ID is never reused.
                    sequences.create(tx, &mut schema, 1)?;
                    #[cfg(test)]
                    crate::ownership::checkpoint("truncate_sequence")?;
                    let data = serde_json::to_vec(&schema).map_err(storage)?;
                    tx.open_table(CATALOG)
                        .map_err(storage)?
                        .insert(view.key(&name).as_str(), data.as_slice())
                        .map_err(storage)?;
                }
                #[cfg(test)]
                crate::ownership::checkpoint("cleanup_rows_removed")?;
                crate::indexes::cleanup_range_preserving_ivfflat_centroids(tx, &start, &end)?;
                #[cfg(test)]
                crate::ownership::checkpoint("cleanup_indexes_removed")?;
                #[cfg(test)]
                crate::ownership::checkpoint("truncate_rows")?;
                Ok(Reply::default())
            }
            _ => Err(Error::unsupported("write statement is not implemented")),
        };
    }
    {
        let command = crate::relation_bind::write(command)?;
        let (name, schema, selection, scope_columns) = dml_schema(&command, &view, context)?;
        let context = EvalContext {
            scope_columns: Some(&scope_columns),
            ..context
        };
        if let Some(selection) = selection {
            crate::bind::validate_predicate_in(selection, Some(&schema), context)?;
        }
        let mut changes: Vec<(String, Option<Vec<u8>>)> = Vec::new();
        let mut column_original = HashMap::new();
        let mut update_lineage = HashMap::new();
        let mut changed_bytes = 0;
        let mut encoded_charge = selected_charge
            .as_ref()
            .map(|charge| charge.reserve(0).map_err(storage))
            .transpose()?;
        let mut insert_id = 0;
        let mut fresh_hidden_ids = None;
        let mut matched_update = None;
        match &command {
            Command::Insert(insert, _) => {
                // The target layout belongs to this statement's view. Only
                // candidate rows and their conflicts change during the batch.
                let column_table = view.column_table(&name)?;
                if column_table.is_some()
                    && (!matches!(&insert.on, None | Some(OnInsert::DuplicateKeyUpdate(_)))
                        || insert.overwrite
                        || insert.or.is_some()
                        || (!load_input
                            && !insert.source.as_ref().is_some_and(|source| {
                                matches!(source.body.as_ref(), SetExpr::Values(_))
                                    || (matches!(source.body.as_ref(), SetExpr::Select(_))
                                        && selected_rows.is_some())
                            })))
                {
                    return Err(Error::unsupported(
                        "column candidate does not support this INSERT form",
                    ));
                }
                let indices = insert_assignments(insert, &schema, context)?;
                let conflict_assignments = duplicate_assignments(insert, &schema, context)?;
                let selected = indices.iter().copied().collect::<HashSet<_>>();
                let batch_rows = match insert.source.as_ref().unwrap().body.as_ref() {
                    SetExpr::Values(values) => values.rows.len(),
                    SetExpr::Select(_) => selected_rows.as_ref().map_or(0, Vec::len),
                    _ => return Err(storage("invalid INSERT source")),
                };
                fresh_hidden_ids =
                    if schema.primary.is_empty() && column_table.is_some() && batch_rows != 0 {
                        Some(crate::object_ids::reserve_column_ids_in(
                            target.native()?,
                            crate::object_ids::ColumnIdKind::Row,
                            batch_rows as u64,
                        )?)
                    } else {
                        None
                    };
                let mut column_hidden = fresh_hidden_ids.clone();
                let mut rows = Vec::new();
                let mut input_bytes = 0;
                let bounded_input = load_input
                    || !insert
                        .source
                        .as_ref()
                        .is_some_and(|source| matches!(source.body.as_ref(), SetExpr::Select(_)));
                enum InputRow<'a> {
                    Values(&'a [Expr]),
                    Selected(Row),
                }
                let input_rows: Box<dyn Iterator<Item = InputRow<'_>> + '_> =
                    if let Some(charge) = selected_charge.as_mut() {
                        rows = selected_rows
                            .ok_or_else(|| storage("missing staged INSERT SELECT rows"))?;
                        for (row_index, row) in rows.iter_mut().enumerate() {
                            check_cancel(cancel)?;
                            let before = row_heap_capacity(row);
                            let scratch = charge
                                .reserve(selected_row_scratch(
                                    row,
                                    &indices,
                                    &selected,
                                    &schema,
                                    insert.columns.is_empty(),
                                ))
                                .map_err(storage)?;
                            *row = prepare_selected_insert_row(
                                std::mem::take(row),
                                &indices,
                                &selected,
                                &schema,
                                context,
                                row_index,
                                insert.columns.is_empty(),
                            )?;
                            charge
                                .replace(before, row_heap_capacity(row), scratch)
                                .map_err(storage)?;
                            #[cfg(test)]
                            record_insert_workspace(1, charge);
                        }
                        Box::new(std::iter::empty())
                    } else {
                        match insert.source.as_ref().unwrap().body.as_ref() {
                            SetExpr::Values(values) => Box::new(
                                values
                                    .rows
                                    .iter()
                                    .map(|row| InputRow::Values(row.as_slice())),
                            ),
                            SetExpr::Select(_) => Box::new(
                                selected_rows
                                    .ok_or_else(|| {
                                        storage("missing materialized INSERT SELECT source")
                                    })?
                                    .into_iter()
                                    .map(InputRow::Selected),
                            ),
                            _ => return Err(storage("invalid INSERT source")),
                        }
                    };
                for (row_index, values) in input_rows.enumerate() {
                    check_cancel(cancel)?;
                    let row = match values {
                        InputRow::Selected(values) => prepare_selected_insert_row(
                            values,
                            &indices,
                            &selected,
                            &schema,
                            context,
                            row_index,
                            insert.columns.is_empty(),
                        )?,
                        InputRow::Values(values) => {
                            let count = values.len();
                            if count != indices.len() && !(count == 0 && insert.columns.is_empty())
                            {
                                return Err(value_count(row_index + 1));
                            }
                            let mut row = vec![Cell::Null; schema.fields.len()];
                            for (index, field) in schema.fields.iter().enumerate() {
                                if count == 0 || !selected.contains(&index) {
                                    row[index] = default_assignment(field, context)?;
                                }
                            }
                            for (expr, index) in values.iter().zip(&indices) {
                                row[*index] =
                                    assignment(expr, &schema.fields[*index], None, &[], context)?;
                            }
                            row.into_iter()
                                .zip(&schema.fields)
                                .map(|(v, f)| {
                                    if f.auto_increment && matches!(v, Cell::Null) {
                                        Ok(v)
                                    } else {
                                        coerce_in_session(v, f, context)
                                    }
                                })
                                .collect::<Result<Row>>()?
                        }
                    };
                    if bounded_input {
                        input_bytes += serde_json::to_vec(&row).map_err(storage)?.len();
                        if input_bytes > MAX_SCAN {
                            return Err(Error::resource("write set exceeds 16 MiB"));
                        }
                    }
                    rows.push(row);
                }
                check_cancel(cancel)?;
                let sequence_workspace = selected_charge
                    .as_ref()
                    .filter(|_| schema.sequence.is_some())
                    .map(|charge| {
                        charge
                            .reserve(hash_set_workspace::<u64>(rows.len()))
                            .map_err(storage)
                    })
                    .transpose()?;
                insert_id = sequences.fill(
                    &schema,
                    &mut rows,
                    !crate::variables::sql_mode_enabled(context.sql_mode, "NO_AUTO_VALUE_ON_ZERO"),
                )?;
                drop(sequence_workspace);
                if insert.replace_into
                    && (matches!(target, DmlTarget::Staged(_))
                        || (column_table.is_some() && !schema.primary.is_empty()))
                {
                    let (replacement_changes, originals, affected) =
                        staged_replace(&view, &name, &schema, rows, context, cancel)?;
                    changes = replacement_changes;
                    column_original = originals;
                    matched_update = Some(affected);
                } else if insert.ignore
                    || matches!(&insert.on, Some(OnInsert::DuplicateKeyUpdate(_)))
                {
                    fresh_hidden_ids = None;
                    let table_key = view.key(&name);
                    let duplicate_target = DuplicateTarget {
                        column: column_table.as_ref(),
                        view: &view,
                        tx: target,
                        name: &name,
                        table: &table_key,
                        schema: &schema,
                        cancel,
                    };
                    let mut state = DuplicateState::default();
                    let mut affected = 0;
                    for row in rows {
                        check_cancel(cancel)?;
                        let key = if schema.primary.is_empty() {
                            let id =
                                column_hidden.as_mut().and_then(Iterator::next).ok_or_else(
                                    || Error::resource("hidden row identity exhausted"),
                                )? as i64;
                            row_key(&table_key, id)
                        } else {
                            primary_row_key(&table_key, &schema, &row)?
                        };
                        let action = if insert.ignore {
                            DuplicateAction::Ignore
                        } else {
                            DuplicateAction::Update {
                                assignments: &conflict_assignments,
                                context: &context,
                            }
                        };
                        affected += state.apply(&duplicate_target, (key, row), action)?;
                    }
                    sequences.advance_update(&schema, &state.sequence_values)?;
                    column_original = state.originals;
                    for (key, row) in state.rows {
                        let bytes = serde_json::to_vec(&row).map_err(storage)?;
                        if bounded_input {
                            changed_bytes += bytes.len();
                            if changed_bytes > MAX_SCAN {
                                return Err(Error::resource("write set exceeds 16 MiB"));
                            }
                        }
                        changes.push((key, Some(bytes)));
                    }
                    matched_update = Some(affected);
                } else if !bounded_input
                    && !insert.replace_into
                    && let Some(ids) = column_hidden.as_mut()
                    && schema.indexes.is_empty()
                    && schema.foreign_keys.is_empty()
                    && schema.sequence.is_none()
                    && schema.fields.iter().all(|field| {
                        !field.auto_increment
                            && field.sequence_slot.is_none()
                            && (field.kind.is_integer() || field.kind.is_text())
                    })
                    && let Some((tenant, stored)) = column_table.as_ref()
                    && crate::foreign_keys::dependents(&view, &name)?.is_empty()
                {
                    // The source is fully bound and converted. A fresh range
                    // makes every row distinct without encoding SQL row keys,
                    // sorting them and decoding the same rows from JSON.
                    let tx = target.native()?;
                    let table = stored.id.ok_or_else(|| storage("missing table identity"))?;
                    let index = crate::storage::column_primary_index(stored)?;
                    let affected = rows.len() as u64;
                    if ids.is_empty()
                        || *ids.start() == 0
                        || ids.end() - ids.start() + 1 != affected
                    {
                        return Err(storage("invalid reserved hidden row range"));
                    }
                    let table_key = view.key(&name);
                    for (row_id, row) in ids.zip(rows) {
                        check_cancel(cancel)?;
                        let key = crate::storage::row_key(&table_key, row_id as i64);
                        let bytes = serde_json::to_vec(&row).map_err(storage)?;
                        tx.history_write(
                            crate::rocks::history::ROW_PREFIX,
                            key.as_bytes(),
                            None,
                            Some(bytes.as_slice()),
                        )
                        .map_err(storage)?;
                        let sort_key = crate::storage::column_format::sort_key_field(
                            &Kind::Uint64,
                            &Cell::UInt(row_id),
                        )?;
                        stage_column_insert(tx, *tenant, table, index, row_id, sort_key, row)?;
                    }
                    return Ok(Reply {
                        affected,
                        insert_id,
                        ..Default::default()
                    });
                } else {
                    let table_key = view.key(&name);
                    let integer_primary = schema
                        .single_primary()
                        .filter(|&column| schema.fields[column].kind.is_integer());
                    let mut integers = HashSet::new();
                    let mut keys = HashSet::new();
                    let mut dedup = if let Some(charge) = &mut encoded_charge {
                        let count = rows.len();
                        charge.reserve_vec(&mut changes, count).map_err(storage)?;
                        let dedup_size = if integer_primary.is_some() {
                            hash_set_workspace::<i64>(count)
                        } else {
                            hash_set_workspace::<String>(count)
                        };
                        let dedup = charge.reserve(dedup_size).map_err(storage)?;
                        if integer_primary.is_some() {
                            integers.try_reserve(count).map_err(storage)?;
                        } else {
                            keys.try_reserve(count).map_err(storage)?;
                        }
                        Some(dedup)
                    } else {
                        None
                    };
                    for row in rows {
                        check_cancel(cancel)?;
                        let scratch = encoded_charge
                            .as_ref()
                            .map(|charge| {
                                charge
                                    .reserve(insert_row_key_scratch(&table_key, &schema, &row))
                                    .map_err(storage)
                            })
                            .transpose()?;
                        let (key, unique) = if let Some(column) = integer_primary {
                            let id =
                                crate::storage::primary_id(&row[column], &schema.fields[column])?;
                            (row_key(&table_key, id), integers.insert(id))
                        } else if schema.primary.is_empty() {
                            let id =
                                column_hidden.as_mut().and_then(Iterator::next).ok_or_else(
                                    || Error::resource("hidden row identity exhausted"),
                                )? as i64;
                            let key = row_key(&table_key, id);
                            let unique = keys.insert(key.clone());
                            (key, unique)
                        } else {
                            let key = primary_row_key(&table_key, &schema, &row)?;
                            if let Some(dedup) = dedup.as_mut() {
                                dedup.grow(key.len()).map_err(storage)?;
                            }
                            let unique = keys.insert(key.clone());
                            (key, unique)
                        };
                        if !unique {
                            if schema.primary.is_empty() {
                                return Err(Error::duplicate_entry("duplicate primary key"));
                            }
                            return Err(duplicate_primary(&schema, &row)?);
                        }
                        let bytes = if let Some(charge) = encoded_charge.as_mut() {
                            charge.grow(key.capacity()).map_err(storage)?;
                            drop(scratch);
                            encode_insert_row(&row, charge)?
                        } else {
                            serde_json::to_vec(&row).map_err(storage)?
                        };
                        if let Some(charge) = selected_charge.as_mut() {
                            let bytes = row_heap_capacity(&row);
                            drop(row);
                            charge.release(bytes);
                            #[cfg(test)]
                            record_insert_workspace(2, charge);
                        }
                        if bounded_input {
                            changed_bytes += bytes.len();
                            if changed_bytes > MAX_SCAN {
                                return Err(Error::resource("write set exceeds 16 MiB"));
                            }
                        }
                        changes.push((key, Some(bytes)));
                    }
                    drop((integers, keys, dedup));
                    drop(selected_charge.take());
                }
            }
            Command::Update(statement, limit, _, _) => {
                let Statement::Update { assignments, .. } = statement.as_ref() else {
                    unreachable!()
                };
                let assignments = update_assignments(assignments, &schema, context, true)?;
                let limit = limit.as_ref().map_or(Ok(u64::MAX), |limit| {
                    crate::expr::row_count(
                        limit,
                        EvalContext {
                            subqueries: None,
                            ..context
                        },
                        "LIMIT",
                    )
                })?;
                let auto_columns = assignments
                    .iter()
                    .filter(|(index, _)| schema.fields[*index].auto_increment)
                    .map(|(index, _)| *index)
                    .collect::<HashSet<_>>();
                let mut sequence_values = HashMap::new();
                let mut matched = 0u64;
                let mut staged = Vec::new();
                let mut old_keys = HashSet::new();
                let rows = dml_rows(&view, &name, &schema, selection, context, cancel)?;
                // The statement holds one write view until all changes have
                // been validated. Resolve the target layout once for this view.
                let column = view.column_table(&name)?.is_some();
                let table_key = view.key(&name);
                for (key, row) in rows {
                    if matched == limit {
                        break;
                    }
                    check_cancel(cancel)?;
                    if let Some(e) = selection
                        && truth(eval(e, Some(&schema), &row, context)?)? != Some(true)
                    {
                        continue;
                    }
                    matched += 1;
                    let new = updated_row(&row, &assignments, &schema, context)?;
                    if !auto_columns.is_empty() {
                        crate::sequences::Sequences::record_update(
                            &schema,
                            &new,
                            &auto_columns,
                            &mut sequence_values,
                        )?;
                    }
                    if new != row {
                        if column {
                            column_original.insert(key.clone(), row);
                        }
                        let bytes = serde_json::to_vec(&new).map_err(storage)?;
                        changed_bytes += bytes.len();
                        if changed_bytes > MAX_SCAN {
                            return Err(Error::resource("write set exceeds 16 MiB"));
                        }
                        old_keys.insert(key.clone());
                        staged.push((key, bytes, new));
                    }
                }
                sequences.advance_update(&schema, &sequence_values)?;
                let mut new_keys = HashSet::new();
                let mut replacements = BTreeMap::new();
                for key in &old_keys {
                    replacements.insert(key.clone(), None);
                }
                for (old_key, bytes, row) in staged {
                    check_cancel(cancel)?;
                    let key = if schema.primary.is_empty() {
                        old_key.clone()
                    } else {
                        primary_row_key(&table_key, &schema, &row)?
                    };
                    if !new_keys.insert(key.clone()) {
                        return Err(duplicate_primary(&schema, &row)?);
                    }
                    update_lineage.insert(old_key, key.clone());
                    replacements.insert(key, Some(bytes));
                }
                changes.extend(replacements);
                matched_update = Some(matched);
            }
            Command::Delete(delete, _) => {
                let limit_context = EvalContext {
                    subqueries: None,
                    ..context
                };
                let limit = if let Some(limit) = &delete.limit {
                    crate::bind::validate_expr_in(limit, None, limit_context)?;
                    crate::expr::row_count(limit, limit_context, "LIMIT")?
                } else {
                    u64::MAX
                };
                let orders = delete_order(&delete.order_by, &schema, context)?;
                if limit != 0 {
                    let column = view.column_table(&name)?.is_some();
                    let mut mark = |key, row| {
                        if column {
                            column_original.insert(key, row);
                        }
                    };
                    let mut sort = (!orders.is_empty()).then(|| {
                        crate::sort::RowOrder::new(
                            orders.iter().map(|order| order.direction).collect(),
                            usize::try_from(limit).unwrap_or(usize::MAX),
                            context.spill_budget.cloned().unwrap_or_default(),
                        )
                    });
                    let mut sort_bytes = 0usize;
                    let mut sequence = 0u64;
                    // Nested predicates need a closed scan on a write view, and
                    // secondary lookups validate the complete candidate set.
                    // Even without LIMIT, retain only matches. Mutations
                    // are applied after the scan completes successfully.
                    let stream = column
                        && orders.is_empty()
                        && !selection.is_some_and(|e| {
                            crate::bind::has_subquery(e) || crate::fulltext::contains(e)
                        })
                        && crate::expr::secondary_lookup(selection, &schema, context).is_none();
                    let mut select_row = |(key, row): (String, Row)| -> Result<bool> {
                        check_cancel(cancel)?;
                        let ordinal = sequence;
                        sequence += 1;
                        if !stream
                            && let Some(e) = selection
                            && truth(eval(e, Some(&schema), &row, context)?)? != Some(true)
                        {
                            return Ok(true);
                        }
                        if let Some(sort) = &mut sort {
                            let keys = orders
                                .iter()
                                .map(|order| eval(&order.expression, Some(&schema), &row, context))
                                .collect::<Result<Row>>()?;
                            let mut row = row;
                            row.push(Cell::Text(key));
                            sort_bytes = sort_bytes
                                .saturating_add(crate::aggregate::external::pair_len(&keys, &row));
                            if sort_bytes > MAX_SCAN {
                                return Err(Error::resource(
                                    "ordered DELETE exceeds 16 MiB selection budget",
                                ));
                            }
                            sort.push(row, keys, ordinal, cancel)?;
                        } else {
                            changes.push((key.clone(), None));
                            mark(key, row);
                            return Ok((changes.len() as u64) < limit);
                        }
                        Ok(true)
                    };
                    if stream {
                        let filter = selection.map(|e| {
                            crate::expr::CompiledFilter::compile(e, Some(&schema), context)
                        });
                        let mut matches = |row: &[Cell]| {
                            let Some(filter) = &filter else {
                                return Ok(true);
                            };
                            Ok(truth(filter.eval(Some(&schema), row, context)?)? == Some(true))
                        };
                        view.scan_rows(
                            &name,
                            cancel,
                            crate::storage::RowScan {
                                point: crate::expr::primary_key(selection, &schema, context),
                                ..Default::default()
                            },
                            filter.as_ref().map(|_| crate::storage::ScanPrefilter {
                                projection: &[],
                                filter: &mut matches,
                            }),
                            &mut select_row,
                        )?;
                    } else {
                        for row in dml_rows(&view, &name, &schema, selection, context, cancel)? {
                            if !select_row(row)? {
                                break;
                            }
                        }
                    }
                    if let Some(sort) = sort {
                        for mut row in sort.into_rows(cancel)? {
                            check_cancel(cancel)?;
                            let Some(Cell::Text(key)) = row.pop() else {
                                return Err(storage("missing ordered DELETE row key"));
                            };
                            changes.push((key.clone(), None));
                            mark(key, row);
                        }
                    }
                }
            }
            _ => unreachable!(),
        }
        if changed_bytes > MAX_SCAN {
            return Err(Error::resource("write set exceeds 16 MiB"));
        }
        let affected = matched_update.unwrap_or(changes.len() as u64);
        let operation = match &command {
            Command::Insert(_, _) => ReferentialOperation::Insert,
            Command::Update(..) => ReferentialOperation::Update,
            Command::Delete(_, _) => ReferentialOperation::Delete,
            _ => unreachable!(),
        };
        let referential_affected = apply_target_writes(
            target,
            &view,
            vec![ReferentialRoot {
                name,
                schema,
                changes,
                operation,
                fresh_hidden_ids,
                lineage: update_lineage,
                column_original,
            }],
            encoded_charge,
            cancel,
        )?;
        let affected = if operation == ReferentialOperation::Delete {
            referential_affected
        } else {
            affected
        };
        Ok(Reply {
            affected,
            insert_id,
            ..Default::default()
        })
    }
}
