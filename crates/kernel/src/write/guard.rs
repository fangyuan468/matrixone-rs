use super::prepare::primary_row_key;
use crate::kv::WriteTransaction;
use crate::storage::View;
use crate::storage::row_key;
use crate::types::*;
use std::sync::atomic::AtomicBool;

pub(crate) fn duplicate_database(name: &str) -> Error {
    Error::new(1007, "HY000", format!("database {name} already exists"))
}

pub(super) fn history_drop_error(error: std::io::Error) -> Error {
    if error.kind() == std::io::ErrorKind::Unsupported {
        Error::unsupported(error.to_string())
    } else {
        storage(error)
    }
}

fn protect_system_database(view: &View<'_>, database: &str) -> Result<()> {
    if view.virtual_system_database(database)? {
        return Err(Error::new(
            20101,
            "HY000",
            "internal error: do not have privilege to execute the statement",
        ));
    }
    Ok(())
}

pub(crate) fn protect_system_table(view: &View<'_>, name: &str) -> Result<()> {
    protect_system_database(view, name.split('.').next().unwrap_or_default())
}

/// Check the complete database DROP scope before any catalog or row mutation.
/// RESTORE uses the same checks before it starts staging a replacement.
pub(crate) struct DropDatabasePlan {
    pub(super) tables: Vec<String>,
    pub(super) column_ranges: Vec<(String, String)>,
    pub(super) columns: Vec<(u64, u64)>,
}

pub(crate) fn preflight_drop_database(
    tx: &WriteTransaction,
    view: &View<'_>,
    tenant: u64,
    name: &str,
    cancel: &AtomicBool,
) -> Result<DropDatabasePlan> {
    if name == "default" {
        return Err(Error::unsupported(
            "local-alpha built-in default database cannot be dropped",
        ));
    }
    protect_system_database(view, name)?;
    view.check_drop_database(tenant, name)?;
    view.database_exists(name)?;
    let tables = if view.subscription(tenant, name)?.is_some() {
        Vec::new()
    } else {
        view.tables(name)?
    };
    let mut column_ranges = Vec::new();
    let mut columns = Vec::new();
    for table in &tables {
        check_cancel(cancel)?;
        let table_name = format!("{name}.{table}");
        view.without_temporary().schema(&table_name)?;
        if let Some((column_tenant, schema)) = view.column_table(&table_name)? {
            let key = view.key(&table_name);
            column_ranges.push((format!("{key}/"), format!("{key}0")));
            columns.push((
                column_tenant,
                schema
                    .id
                    .ok_or_else(|| storage("missing relation identity"))?,
            ));
        }
    }
    column_ranges.sort_unstable();
    tx.history_check_database_drop(tenant, crate::object_ids::database_id(tx, &view.key(name))?)
        .map_err(storage)?;
    Ok(DropDatabasePlan {
        tables,
        column_ranges,
        columns,
    })
}

// Verify the original SQL and column definitions before changing either one.
pub(super) fn private_column_table(
    tx: &WriteTransaction,
    view: &View<'_>,
    table: &str,
    tenant: u64,
    schema: &Schema,
) -> Result<Option<u64>> {
    if let Some(id) = schema.id
        && tx.is_new_column_table(tenant, id)
        && view.private_new_column_table(table, tenant, schema)?
    {
        return Ok(Some(id));
    }
    Ok(None)
}

pub(crate) fn validate_column_schema(schema: &Schema) -> Result<()> {
    if schema.primary.iter().any(|&i| {
        matches!(
            schema.fields[i].kind,
            Kind::Json | Kind::Vector(_) | Kind::Vector64(_)
        )
    }) {
        return Err(Error::unsupported(
            "JSON and vector primary keys are not supported on column tables",
        ));
    }
    Ok(())
}

pub(crate) struct CloneRelation<'a> {
    pub(crate) view: &'a View<'a>,
    pub(crate) name: &'a str,
}

pub(crate) fn clone_column_data(
    source: CloneRelation<'_>,
    tx: &WriteTransaction,
    target: CloneRelation<'_>,
    target_schema: &Schema,
    tenant: u64,
    target_column: bool,
    cancel: &AtomicBool,
) -> Result<()> {
    let _source_access = source.view.column_access();
    let mut rows = Vec::new();
    source
        .view
        .for_each_row(source.name, cancel, None, None, &mut |(_, row)| {
            rows.push(row);
            Ok(true)
        })?;
    if rows.is_empty() {
        return Ok(());
    }
    let target_key = target.view.key(target.name);
    let mut indexed_rows = target_schema
        .indexes
        .iter()
        .any(|index| !index.shares_primary())
        .then(|| Vec::with_capacity(rows.len()));
    if !target_column {
        return Err(storage("missing column table layout"));
    }
    let table = target_schema
        .id
        .ok_or_else(|| storage("missing table identity"))?;
    let index = crate::storage::column_primary_index(target_schema)?;
    let primary_kinds = target_schema
        .primary
        .iter()
        .map(|&i| target_schema.fields[i].kind.clone())
        .collect::<Vec<_>>();
    let ids = crate::object_ids::reserve_column_ids_in(
        tx,
        crate::object_ids::ColumnIdKind::Row,
        rows.len() as u64,
    )?;
    for (row, row_id) in rows.into_iter().zip(ids) {
        check_cancel(cancel)?;
        let sort_key = if target_schema.primary.is_empty() {
            crate::storage::column_format::sort_key_field(&Kind::Uint64, &Cell::UInt(row_id))?
        } else {
            let values = target_schema
                .primary
                .iter()
                .map(|&i| row[i].clone())
                .collect::<Vec<_>>();
            crate::storage::column_format::sort_key(&primary_kinds, &values)?
        };
        if let Some(indexed) = indexed_rows.as_mut() {
            let key = if target_schema.primary.is_empty() {
                row_key(&target_key, i64::try_from(row_id).map_err(storage)?)
            } else {
                primary_row_key(&target_key, target_schema, &row)?
            };
            indexed.push((key, row.clone()));
        }
        tx.stage_column_row(
            tenant,
            table,
            index,
            crate::storage::column_layout::RowMutation {
                row_id,
                expected: None,
                sort_key,
                row: Some(row),
            },
        )
        .map_err(|error| Error::resource(&format!("column write set: {error}")))?;
    }
    if let Some(indexed_rows) = indexed_rows {
        for index in target_schema.secondary_indexes() {
            crate::indexes::backfill_chunks(
                tx,
                &target_key,
                target_schema,
                index,
                &indexed_rows,
                cancel,
            )?;
        }
        for index in target_schema
            .indexes
            .iter()
            .filter(|index| index.is_ivfflat())
        {
            let changes = crate::ivfflat::prepare_backfill(
                tx,
                target.view,
                target.name,
                target_schema,
                index,
                cancel,
            )?;
            crate::ivfflat::apply(tx, Some(&changes))?;
        }
    }
    Ok(())
}

/// Validate table-specific DROP protection without modifying the transaction.
pub(crate) fn preflight_drop_table(
    tx: &WriteTransaction,
    view: &View<'_>,
    name: &str,
    schema: &Schema,
    cancel: &AtomicBool,
) -> Result<bool> {
    protect_system_table(view, name)?;
    crate::foreign_keys::reject_drop(view, name)?;
    tx.history_check_drop(&view.key(name))
        .map_err(history_drop_error)?;
    let column = view.column_table(name)?;
    let history_registered = tx.history_registered(&view.key(name)).map_err(storage)?;
    if history_registered {
        crate::branch_metadata::reject_history_drop_with_branch(
            tx,
            view.tenant(),
            schema
                .id
                .ok_or_else(|| storage("missing relation identity"))?,
        )?;
    }
    check_cancel(cancel)?;
    Ok(column.is_some())
}
