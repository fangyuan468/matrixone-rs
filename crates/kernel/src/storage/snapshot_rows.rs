//! Read-only row delivery for relations bound to one named snapshot.
use super::{
    RowVisitor, ScanPrefilter, View, column_engine_read as read, column_format, column_layout,
    column_mvcc,
};
use crate::batch::{BATCH_BYTES, BATCH_ROWS, DataBatch};
use crate::types::{Cell, MAX_SCAN, Result, Row, Schema, check_cancel, storage};
use std::sync::atomic::AtomicBool;

pub(crate) struct SnapshotRelation {
    pub(crate) schema: Schema,
    pub(crate) source: SnapshotRows,
}

pub(crate) enum SnapshotRows {
    Copy {
        tenant: u64,
        name: String,
    },
    Column {
        tenant: u64,
        table: u64,
        snapshot: u64,
        staged: bool,
    },
}

impl View<'_> {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn scan_snapshot_rows(
        &self,
        name: &str,
        relation: &SnapshotRelation,
        cancel: &AtomicBool,
        primary_prefix: &[Cell],
        projection: Option<&[bool]>,
        mut prefilter: Option<ScanPrefilter<'_>>,
        emit: &mut RowVisitor<'_>,
    ) -> Result<()> {
        let schema = &relation.schema;
        let primary = schema
            .primary
            .get(..primary_prefix.len())
            .ok_or_else(|| storage("historical primary key width mismatch"))?;
        let kinds = primary
            .iter()
            .map(|&column| schema.fields[column].kind.clone())
            .collect::<Vec<_>>();
        let prefix = (!primary.is_empty())
            .then(|| column_format::sort_key(&kinds, primary_prefix))
            .transpose()?;
        let width = schema.fields.len();
        let mut columns = (0..width)
            .map(|column| {
                projection.is_none_or(|mask| mask.get(column).copied().unwrap_or(true))
                    || prefilter.as_ref().is_some_and(|filter| {
                        filter.projection.get(column).copied().unwrap_or(true)
                    })
            })
            .collect::<Vec<_>>();
        for &column in primary {
            columns[column] = true;
        }
        let mut deliver = |key, mut row: Row| {
            check_cancel(cancel)?;
            if let Some(prefix) = &prefix {
                let values = primary
                    .iter()
                    .map(|&column| row.get(column).cloned().unwrap_or(Cell::Null))
                    .collect::<Vec<_>>();
                if column_format::sort_key(&kinds, &values)? != *prefix {
                    return Ok(true);
                }
            }
            if let Some(filter) = prefilter.as_mut()
                && !(filter.filter)(&row)?
            {
                return Ok(true);
            }
            if let Some(projection) = projection {
                for (column, value) in row.iter_mut().enumerate() {
                    if !projection.get(column).copied().unwrap_or(true) {
                        *value = Cell::Null;
                    }
                }
            }
            let more = emit((key, row))?;
            check_cancel(cancel)?;
            Ok(more)
        };
        let (tenant, table, snapshot, staged) = match &relation.source {
            SnapshotRows::Copy { tenant, name } => {
                return self.with_tenant(*tenant).for_each_row(
                    name,
                    cancel,
                    None,
                    None,
                    Some(&columns),
                    &mut |(key, row)| deliver(key, row),
                );
            }
            SnapshotRows::Column {
                tenant,
                table,
                snapshot,
                staged,
            } => (*tenant, *table, *snapshot, *staged),
        };
        let predicate_columns = vec![false; width];
        let request = read::ScanRowsRequest {
            scan: read::ScanRequest {
                schema,
                projection: &columns,
                predicate_columns: &predicate_columns,
                inputs: &column_layout::ScanInputs::default(),
                budget: MAX_SCAN,
                cancel,
            },
            private: &[],
            target: None,
        };
        let deliver = std::cell::RefCell::new(deliver);
        let deliver_row = |row, identity: read::RowIdentity| {
            (deliver.borrow_mut())(format!("{name}/{:016x}", identity.row_id), row)
        };
        let emit_batch = |batch: DataBatch, identities: &[read::RowIdentity]| {
            for (index, identity) in identities.iter().enumerate() {
                let row = batch.row(index);
                let row = (0..width)
                    .map(|column| Ok(row.value(column)?.into_cell()))
                    .collect::<Result<Row>>()?;
                if !deliver_row(row, *identity)? {
                    return Ok(false);
                }
            }
            Ok(true)
        };
        let mut emit_wide = deliver_row;
        if staged {
            let Self::Write(tx, _, _) = self else {
                return Err(storage("staged snapshot requires a write view"));
            };
            read::scan_staged_named_rows_bounded(
                tx,
                tenant,
                table,
                snapshot,
                request,
                None,
                emit_batch,
                BATCH_BYTES,
                &mut emit_wide,
            )?;
            return Ok(());
        }
        let tx = match self {
            Self::Read(tx, _, _) => *tx,
            Self::Write(tx, _, _) => tx.column_read_snapshot(),
        };
        let view = column_mvcc::ReadView::borrow_snapshot(tx).map_err(storage)?;
        read::scan_rows_bounded_at(
            &view,
            tenant,
            table,
            snapshot,
            request,
            None,
            |_| Ok(true),
            |_| Ok(true),
            emit_batch,
            BATCH_BYTES,
            &mut emit_wide,
        )?;
        Ok(())
    }

    pub(super) fn snapshot_batches(
        &self,
        name: &str,
        schema: &Schema,
        cancel: &AtomicBool,
        projection: Option<&[bool]>,
        prefilter: Option<ScanPrefilter<'_>>,
        emit: &mut dyn FnMut(DataBatch) -> Result<bool>,
    ) -> Result<()> {
        let relation = self
            .snapshot_relation(name)
            .ok_or_else(|| storage("missing historical binding"))?;
        let mut batch = DataBatch::new(schema, projection)?;
        let mut bytes = 0usize;
        let mut accepting = true;
        self.scan_snapshot_rows(
            name,
            relation,
            cancel,
            &[],
            projection,
            prefilter,
            &mut |(_, row)| {
                bytes = bytes.saturating_add(serde_json::to_vec(&row).map_err(storage)?.len());
                for column in 0..schema.fields.len() {
                    if projection.is_none_or(|mask| mask.get(column).copied().unwrap_or(true)) {
                        batch
                            .push_projected_value(column, row.get(column).unwrap_or(&Cell::Null))?;
                    }
                }
                batch.finish_projected_row();
                if batch.rows() >= BATCH_ROWS || bytes >= BATCH_BYTES {
                    let full = std::mem::replace(&mut batch, DataBatch::new(schema, projection)?);
                    accepting = emit(full)?;
                    bytes = 0;
                }
                Ok(accepting)
            },
        )?;
        if accepting && batch.rows() > 0 {
            check_cancel(cancel)?;
            emit(batch)?;
            check_cancel(cancel)?;
        }
        Ok(())
    }
}
