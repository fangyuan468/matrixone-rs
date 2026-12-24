use super::assignment::UpdateAssignment;
use crate::kv::ReadTransaction;
use crate::kv::WriteTransaction;
use crate::rocks::sql_writes::Charge;
use crate::types::*;
use std::collections::HashMap;

pub(crate) struct ProjectedTarget {
    pub name: String,
    pub schema: Schema,
    pub start: usize,
    pub key: usize,
}

impl ProjectedTarget {
    pub(super) fn project<'a>(
        &self,
        row: &'a Row,
        output: &Schema,
        prefix: &str,
    ) -> Result<Option<(&'a str, &'a [Cell])>> {
        if row.len() != output.fields.len() {
            return Err(storage("invalid joined write projection row"));
        }
        match row.get(self.key) {
            Some(Cell::Null) => Ok(None),
            Some(Cell::Text(key)) if key.starts_with(prefix) => {
                let original = row
                    .get(self.start..self.start + self.schema.fields.len())
                    .ok_or_else(|| storage("invalid joined write projection row"))?;
                Ok(Some((key, original)))
            }
            _ => Err(storage("invalid joined write row identity")),
        }
    }
}

pub(crate) struct UpdateTarget {
    pub row: ProjectedTarget,
    pub assignments: Vec<UpdateAssignment>,
}

pub(crate) struct MaterializedDelete {
    pub targets: Vec<ProjectedTarget>,
    pub output: Schema,
    pub rows: Vec<Row>,
}

pub(crate) struct MaterializedUpdate {
    pub targets: Vec<UpdateTarget>,
    pub output: Schema,
    pub rows: Vec<Row>,
}

pub(crate) struct CloneInput {
    pub source: String,
    pub schema: Schema,
    pub auto_increment_starts: HashMap<usize, u64>,
}

pub(crate) enum WriteInput {
    Rows(Vec<Row>),
    StagedRows(Vec<Row>, Charge),
    Load(Vec<Row>),
    TextLoad(crate::load::TextInput),
    Update(Box<MaterializedUpdate>),
    Delete(Box<MaterializedDelete>),
    Clone(Box<CloneInput>),
}

#[derive(Clone, Copy)]
pub(super) enum DmlTarget<'a> {
    Native(&'a WriteTransaction),
    Staged(&'a ReadTransaction),
}

impl DmlTarget<'_> {
    pub(super) fn entries(&self) -> Result<crate::kv::Table<'_, &'static str, u8>> {
        match self {
            Self::Native(tx) => tx.open_table(crate::storage::SECONDARY_ENTRIES),
            Self::Staged(tx) => tx.open_workspace_entries(),
        }
        .map_err(storage)
    }

    pub(super) fn native(&self) -> Result<&WriteTransaction> {
        match self {
            Self::Native(tx) => Ok(tx),
            Self::Staged(_) => Err(Error::unsupported(
                "statement requires a native write transaction",
            )),
        }
    }
}
