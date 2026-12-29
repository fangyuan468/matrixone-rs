//! Column-engine history bridge for PITR and drop-history archival.
use super::*;

pub(crate) fn is_column_history_table(tx: &WriteTransaction, table: &str, id: u64) -> Result<bool> {
    let marker = tx
        .column_get(column_catalog::layout_key(history_tenant(table)?, id))
        .map_err(storage)?;
    Ok(marker.as_deref() == Some(&[1]))
}

/// Current column row for a history key, using the caller's schema. The SQL
/// catalog may already be gone after DROP.
pub(crate) fn column_visible_history_row(
    tx: &WriteTransaction,
    table: &str,
    schema: &Schema,
    row_key: &str,
) -> Result<Option<Vec<u8>>> {
    let Some(id) = schema.id else {
        return Ok(None);
    };
    let tenant = history_tenant(table)?;
    let marker = tx
        .column_get(column_catalog::layout_key(tenant, id))
        .map_err(storage)?;
    if marker.as_deref() != Some(&[1]) {
        return Ok(None);
    }
    let index = column_primary_index(schema)?;
    let sort_key = if schema.primary.is_empty() {
        column_format::sort_key_field(
            &Kind::Uint64,
            &Cell::UInt(history_key_bits(table, row_key)?),
        )?
    } else {
        let kind = schema
            .single_primary()
            .and_then(|column| schema.fields.get(column))
            .map(|field| field.kind.clone())
            .ok_or_else(|| storage("invalid history primary"))?;
        let bits = history_key_bits(table, row_key)?;
        let cell = if kind == Kind::Uint64 {
            Cell::UInt(bits ^ (1 << 63))
        } else if kind.is_integer() {
            Cell::Int(bits as i64)
        } else {
            return Err(storage("unsupported history primary"));
        };
        column_format::sort_key_field(&kind, &cell)?
    };
    let view =
        column_mvcc::ReadView::borrow_snapshot(tx.column_read_snapshot()).map_err(storage)?;
    let Some((row_id, seq)) =
        column_layout::lookup(&view, tenant, id, index, &sort_key, 100_000, MAX_SCAN)
            .map_err(storage)?
    else {
        return Ok(None);
    };
    let Some(row) =
        column_layout::read_version_projected(&view, tenant, id, row_id, seq, MAX_SCAN, None)
            .map_err(storage)?
    else {
        return Ok(None);
    };
    Ok(Some(serde_json::to_vec(&row).map_err(storage)?))
}

/// Current column row encoded as the PITR JSON value.
pub(crate) fn column_history_value(
    tx: &ReadTransaction,
    table: &str,
    row_key: &str,
) -> Result<Option<Vec<u8>>> {
    // Layout marker `[1]` is the durable column identity for PITR baseline reads.
    let Some(bytes) = tx
        .open_table(CATALOG)
        .map_err(storage)?
        .get(table)
        .map_err(storage)?
    else {
        return Ok(None);
    };
    let schema: Schema = serde_json::from_slice(bytes.value()).map_err(storage)?;
    let Some(id) = schema.id else {
        return Ok(None);
    };
    let tenant = history_tenant(table)?;
    let marker = tx
        .column_get(column_catalog::layout_key(tenant, id))
        .map_err(storage)?;
    if marker.as_deref() != Some(&[1]) {
        return Ok(None);
    }
    let index = column_primary_index(&schema)?;
    let sort_key = if schema.primary.is_empty() {
        column_format::sort_key_field(
            &Kind::Uint64,
            &Cell::UInt(history_key_bits(table, row_key)?),
        )?
    } else {
        let kind = schema
            .single_primary()
            .and_then(|column| schema.fields.get(column))
            .map(|field| field.kind.clone())
            .ok_or_else(|| storage("invalid history primary"))?;
        let bits = history_key_bits(table, row_key)?;
        let cell = if kind == Kind::Uint64 {
            // `row_key` stores `primary_id`, which xors a uint64 with the sign bit.
            Cell::UInt(bits ^ (1 << 63))
        } else if kind.is_integer() {
            Cell::Int(bits as i64)
        } else {
            return Err(storage("unsupported history primary"));
        };
        column_format::sort_key_field(&kind, &cell)?
    };
    let view = column_mvcc::ReadView::borrow_snapshot(tx).map_err(storage)?;
    let Some((row_id, seq)) =
        column_layout::lookup(&view, tenant, id, index, &sort_key, 100_000, MAX_SCAN)
            .map_err(storage)?
    else {
        return Ok(None);
    };
    let Some(row) =
        column_layout::read_version_projected(&view, tenant, id, row_id, seq, MAX_SCAN, None)
            .map_err(storage)?
    else {
        return Ok(None);
    };
    Ok(Some(serde_json::to_vec(&row).map_err(storage)?))
}

/// Walk committed hot rows and sealed coverage. Private overlays are excluded,
/// matching the PITR snapshot that supplies historical preimages.
fn for_each_visible_column_row(
    tx: &WriteTransaction,
    table: &str,
    schema: &Schema,
    mut visit: impl FnMut(u64, u64, Row) -> Result<()>,
) -> Result<()> {
    let table_id = schema
        .id
        .ok_or_else(|| storage("missing history table identity"))?;
    let tenant = history_tenant(table)?;
    let view =
        column_mvcc::ReadView::borrow_snapshot(tx.column_read_snapshot()).map_err(storage)?;
    let cancel = AtomicBool::new(false);
    for_each_column_hot(&view, tenant, table_id, &cancel, |row_id, seq, row| {
        visit(row_id, seq, row)?;
        Ok(true)
    })?;
    let inputs = column_layout::scan_coverage(&view, tenant, table_id, 100_000, MAX_SCAN)
        .map_err(storage)?;
    if inputs.coverage.is_empty() {
        return Ok(());
    }
    let projection = vec![true; schema.fields.len()];
    let predicate_columns = vec![false; schema.fields.len()];
    let mut sealed = Vec::new();
    column_engine_read::scan_rows(
        &view,
        tenant,
        table_id,
        column_engine_read::ScanRowsRequest {
            scan: column_engine_read::ScanRequest {
                schema,
                projection: &projection,
                predicate_columns: &predicate_columns,
                inputs: &inputs,
                budget: MAX_SCAN,
                cancel: &cancel,
            },
            private: &[],
            target: None,
        },
        |_| Ok(true),
        |_| Ok(true),
        |_, identities| {
            for identity in identities {
                let Some(seq) = identity.begin_seq else {
                    return Err(storage("uncommitted column history row"));
                };
                sealed.push((identity.row_id, seq));
            }
            Ok(true)
        },
    )?;
    for (row_id, seq) in sealed {
        let Some(row) = column_layout::read_version_projected(
            &view, tenant, table_id, row_id, seq, MAX_SCAN, None,
        )
        .map_err(storage)?
        else {
            return Err(storage("missing sealed history row"));
        };
        visit(row_id, seq, row)?;
    }
    Ok(())
}

pub(crate) fn collect_column_history_keys(
    tx: &WriteTransaction,
    table: &str,
    schema: &Schema,
    keys: &mut std::collections::BTreeSet<String>,
) -> Result<()> {
    // A changed row is already in the version log and still visible in the
    // current column scan. That overlap is one identity. Only a key repeated
    // inside this scan is corrupt.
    let mut live = std::collections::BTreeSet::new();
    for_each_visible_column_row(tx, table, schema, |row_id, _, row| {
        let key = history_logical_key(table, schema, row_id, &row)?;
        if !live.insert(key.clone()) {
            return Err(storage("duplicate column history identity"));
        }
        keys.insert(key);
        if keys.len() > MAX_SCAN / 64 {
            return Err(storage("PITR restore exceeds row budget"));
        }
        Ok(())
    })
}

struct RestoredColumnWrite<'a> {
    tenant: u64,
    table_id: u64,
    index: u64,
    row_id: u64,
    expected: Option<u64>,
    sort_key: Vec<u8>,
    row: Option<Row>,
    logical_key: &'a str,
    old: Option<&'a [u8]>,
}

fn stage_restored_column_row(
    tx: &WriteTransaction,
    write: RestoredColumnWrite<'_>,
    on_row: &mut dyn FnMut() -> Result<()>,
) -> Result<()> {
    let RestoredColumnWrite {
        tenant,
        table_id,
        index,
        row_id,
        expected,
        sort_key,
        row,
        logical_key,
        old,
    } = write;
    let new_bytes = match &row {
        Some(row) => Some(serde_json::to_vec(row).map_err(storage)?),
        None => None,
    };
    tx.history_write(
        crate::rocks::history::ROW_PREFIX,
        logical_key.as_bytes(),
        old,
        new_bytes.as_deref(),
    )
    .map_err(storage)?;
    tx.stage_column_row(
        tenant,
        table_id,
        index,
        crate::rocks::ColumnRowMutation {
            row_id,
            expected,
            sort_key,
            row,
        },
    )
    .map_err(storage)?;
    on_row()
}

struct StorageColumnHistoryBridge;

impl crate::rocks::history::ColumnHistoryBridge for StorageColumnHistoryBridge {
    fn primary_row_key(&self, table: &str, schema: &Schema, row: &[Cell]) -> Result<String> {
        primary_row_key(table, schema, row)
    }

    fn is_column_history_table(&self, tx: &WriteTransaction, table: &str, id: u64) -> Result<bool> {
        is_column_history_table(tx, table, id)
    }

    fn column_visible_history_row(
        &self,
        tx: &WriteTransaction,
        table: &str,
        schema: &Schema,
        row_key: &str,
    ) -> Result<Option<Vec<u8>>> {
        column_visible_history_row(tx, table, schema, row_key)
    }

    fn column_history_value(
        &self,
        tx: &ReadTransaction,
        table: &str,
        row_key: &str,
    ) -> Result<Option<Vec<u8>>> {
        column_history_value(tx, table, row_key)
    }

    fn collect_column_history_keys(
        &self,
        tx: &WriteTransaction,
        table: &str,
        schema: &Schema,
        keys: &mut std::collections::BTreeSet<String>,
    ) -> Result<()> {
        collect_column_history_keys(tx, table, schema, keys)
    }

    fn restore_column_history(
        &self,
        tx: &WriteTransaction,
        table: &str,
        schema: &Schema,
        desired: &[(String, Option<Vec<u8>>)],
        reserve_rows: &mut dyn FnMut(u64) -> Result<std::ops::RangeInclusive<u64>>,
        on_row: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        restore_column_history(tx, table, schema, desired, reserve_rows, on_row)
    }
}

pub(crate) fn column_history_bridge() -> &'static dyn crate::rocks::history::ColumnHistoryBridge {
    static BRIDGE: StorageColumnHistoryBridge = StorageColumnHistoryBridge;
    &BRIDGE
}

/// Rewrite one history-protected column table to the restored logical rows.
pub(crate) fn restore_column_history(
    tx: &WriteTransaction,
    table: &str,
    schema: &Schema,
    desired: &[(String, Option<Vec<u8>>)],
    // Callers own row-id allocation and the per-row fault point. Naming those
    // modules here would cycle storage with object_ids and ownership.
    reserve_rows: &mut dyn FnMut(u64) -> Result<std::ops::RangeInclusive<u64>>,
    on_row: &mut dyn FnMut() -> Result<()>,
) -> Result<()> {
    let table_id = schema
        .id
        .ok_or_else(|| storage("missing history table identity"))?;
    let tenant = history_tenant(table)?;
    let index = column_primary_index(schema)?;
    let mut current: std::collections::BTreeMap<String, (u64, u64, Vec<u8>, Row)> =
        std::collections::BTreeMap::new();
    for_each_visible_column_row(tx, table, schema, |row_id, seq, row| {
        let key = history_logical_key(table, schema, row_id, &row)?;
        let sort_key = history_sort_key(schema, row_id, &row)?;
        if current.insert(key, (row_id, seq, sort_key, row)).is_some() {
            return Err(storage("duplicate column history identity"));
        }
        Ok(())
    })?;
    let mut wanted = std::collections::BTreeMap::<&str, Option<Row>>::new();
    for (key, value) in desired {
        let row = match value {
            Some(bytes) => Some(serde_json::from_slice(bytes).map_err(storage)?),
            None => None,
        };
        wanted.insert(key.as_str(), row);
    }
    // A hidden RowId is the history key. Restore it in place, including a
    // deleted head, so a later restore still sees one identity. Primary-key
    // tables allocate a fresh RowId because the key is the primary value.
    let mut pending_inserts = Vec::new();
    for (key, value) in desired {
        if current.contains_key(key) {
            continue;
        }
        let Some(bytes) = value else {
            continue;
        };
        let row: Row = serde_json::from_slice(bytes).map_err(storage)?;
        let reuse = if schema.primary.is_empty() {
            let historical = column_hidden_row_id(table, key)?;
            let expected =
                column_layout::row_head_seq(tx, tenant, table_id, historical).map_err(storage)?;
            Some((historical, expected))
        } else {
            None
        };
        pending_inserts.push((key.as_str(), row, reuse));
    }
    let inserts = pending_inserts
        .iter()
        .filter(|(_, _, reuse)| reuse.is_none())
        .count() as u64;
    let mut fresh = if inserts == 0 {
        None
    } else {
        Some(reserve_rows(inserts)?)
    }
    .into_iter()
    .flatten();
    for (key, (row_id, seq, sort_key, row)) in &current {
        match wanted.get(key.as_str()) {
            Some(Some(restored)) if restored == row => {}
            Some(Some(restored)) => {
                let sort_key = history_sort_key(schema, *row_id, restored)?;
                let old = serde_json::to_vec(row).map_err(storage)?;
                stage_restored_column_row(
                    tx,
                    RestoredColumnWrite {
                        tenant,
                        table_id,
                        index,
                        row_id: *row_id,
                        expected: Some(*seq),
                        sort_key,
                        row: Some(restored.clone()),
                        logical_key: key,
                        old: Some(&old),
                    },
                    on_row,
                )?;
            }
            Some(None) | None => {
                let old = serde_json::to_vec(row).map_err(storage)?;
                stage_restored_column_row(
                    tx,
                    RestoredColumnWrite {
                        tenant,
                        table_id,
                        index,
                        row_id: *row_id,
                        expected: Some(*seq),
                        sort_key: sort_key.clone(),
                        row: None,
                        logical_key: key,
                        old: Some(&old),
                    },
                    on_row,
                )?;
            }
        }
    }
    for (key, row, reuse) in pending_inserts {
        let (row_id, expected, sort_key) = if let Some((row_id, expected)) = reuse {
            let sort_key = column_format::sort_key_field(&Kind::Uint64, &Cell::UInt(row_id))?;
            (row_id, expected, sort_key)
        } else {
            let row_id = fresh
                .next()
                .ok_or_else(|| storage("missing row identity"))?;
            let sort_key = if schema.primary.is_empty() {
                column_format::sort_key_field(&Kind::Uint64, &Cell::UInt(row_id))?
            } else {
                history_sort_key(schema, row_id, &row)?
            };
            (row_id, None, sort_key)
        };
        stage_restored_column_row(
            tx,
            RestoredColumnWrite {
                tenant,
                table_id,
                index,
                row_id,
                expected,
                sort_key,
                row: Some(row),
                logical_key: key,
                old: None,
            },
            on_row,
        )?;
    }
    Ok(())
}

/// Record a delete preimage for every visible column row so the version log
/// retains rows that were never updated after insert.
pub(crate) fn archive_column_drop_history(
    tx: &WriteTransaction,
    table: &str,
    schema: &Schema,
) -> Result<()> {
    for_each_visible_column_row(tx, table, schema, |row_id, _, row| {
        let key = history_logical_key(table, schema, row_id, &row)?;
        let old = serde_json::to_vec(&row).map_err(storage)?;
        tx.history_write(
            crate::rocks::history::ROW_PREFIX,
            key.as_bytes(),
            Some(old.as_slice()),
            None,
        )
        .map_err(storage)?;
        Ok(())
    })
}
