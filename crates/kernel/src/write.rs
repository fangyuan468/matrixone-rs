mod alter;
mod assignment;
mod bulk_load;
mod dml;
mod execute;
mod guard;
mod input;
mod insert;
mod prepare;
mod referential;
mod stage;
#[cfg(test)]
mod state;

pub(crate) use alter::{private_primary_alter, try_drop_column_primary};
pub(crate) use assignment::{
    UpdateAssignment, index_lock_literal, update_assignments, updated_row,
    validate_projected_assignment,
};
pub(crate) use bulk_load::*;
#[cfg(test)]
pub(crate) use dml::take_staged_lineage_probes_for_test;
pub(crate) use dml::try_whole_delete;
pub(crate) use execute::{execute, execute_staged};
pub(crate) use guard::*;
pub(crate) use input::{
    CloneInput, MaterializedDelete, MaterializedUpdate, ProjectedTarget, UpdateTarget, WriteInput,
};
#[cfg(test)]
pub(crate) use insert::{INSERT_WORKSPACE, record_insert_workspace};
pub(crate) use insert::{
    insert_assignment_scratch, insert_columns, prepare_selected_insert_row,
    stage_assigned_column_rows, stage_selected_hidden_rows, validate_prepare,
};
pub(crate) use prepare::{primary_value, value_count};
pub(crate) use referential::apply_branch_delta;
pub(crate) use stage::dml_rows;
#[cfg(test)]
pub(crate) use state::{
    CANCEL_AFTER_COLUMN_CREATE, CANCEL_AFTER_GENERATION_STAGE, CANCEL_AFTER_ROWS,
    SELECTED_HIDDEN_ROW_PREPARATIONS,
};

#[cfg(test)]
#[path = "foreign_key_write_tests.rs"]
mod foreign_key_tests;
#[cfg(test)]
mod staged_tests;
#[cfg(test)]
#[path = "write_tests.rs"]
mod tests;
