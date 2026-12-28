#[cfg(test)]
use crate::batch::{DataBatch, DataChunk, lease::Budget};
#[cfg(test)]
use crate::types::Cell;
use crate::types::{Field, Kind, Schema};

mod aggregate;
mod compile;
mod expression;
mod join;
mod physical;
pub(crate) mod plan;
pub(crate) mod route;
pub(crate) mod scheduler;
mod set;
#[cfg(test)]
pub(crate) mod spill;
#[cfg(not(test))]
mod spill;
mod subquery;
pub(crate) mod window;

#[cfg(test)]
pub(crate) use physical::CHUNK_ROWS as TEST_CHUNK_ROWS;
pub(crate) use physical::{PhysicalPlan, SystemTableAccess};
#[cfg(test)]
pub(crate) use physical::{
    TEST_DERIVED_EXECUTIONS, TEST_FUNCTION_ROWS, TEST_HASH_JOIN_BUILD_HOOK, TEST_SORT_RUN_HOOK,
    TEST_SPOOL_MATERIALIZATIONS,
};
#[cfg(test)]
pub(crate) use spill::{TEST_SPILL_CAP, TEST_SPILL_ROOT, spill_used_bytes};

pub(crate) struct BoundView {
    pub(crate) plan: PhysicalPlan,
    pub(crate) schema: Schema,
    pub(crate) rows: u64,
}

#[derive(Debug, PartialEq)]
enum Flow {
    Continue,
    #[cfg(test)]
    Stop,
}

pub(super) fn schema(kinds: Vec<Kind>) -> Schema {
    Schema {
        fields: kinds
            .into_iter()
            .map(|kind| Field {
                origin_name: None,
                name: "v".into(),
                kind,
                nullable: true,
                float_display: None,
                auto_increment: false,
                sequence_slot: None,
                default: None,
                on_update: None,
                comment: String::new(),
            })
            .collect(),
        id: None,
        database_id: None,
        primary_id: None,
        primary: vec![],
        indexes: vec![],
        foreign_keys: vec![],
        sequence: None,
        created_time: None,
        comment: String::new(),
        view: false,
    }
}
#[cfg(test)]
pub(crate) fn chunk(rows: &[Vec<Cell>], kinds: Vec<Kind>, budget: &Budget) -> DataChunk {
    let mut batch = DataBatch::new_empty(&schema(kinds), None).unwrap();
    for row in rows {
        for (i, value) in row.iter().enumerate() {
            batch.push_projected_value(i, value).unwrap();
        }
        batch.finish_projected_row();
    }
    DataChunk::from_batch(batch, budget.reserve(0).unwrap()).unwrap()
}

#[cfg(test)]
mod route_tests;
#[cfg(test)]
mod tests;
