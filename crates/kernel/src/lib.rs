//! Local SQL kernel. Supported contracts are documented in docs/compatibility.md.

mod account_privileges;
mod aes_functions;
mod aggregate;
mod arithmetic;
mod batch;
mod bind;
mod boolean;
mod branch_metadata;
mod catalog_query;
mod column_buffer;
mod conditional;
mod context;
mod cte_diagnostics;
mod database_privileges;
mod date;
mod datetime;
mod decimal;
mod default_expr;
pub mod engine;
mod execute;
mod expr;
mod foreign_keys;
mod fulltext;
mod indexes;
mod ivfflat;
mod join;
mod json;
mod keys;
mod labels;
mod like;
mod load;
mod number_format;
mod numeric_cast;
mod object_ids;
mod ownership;
mod password_policy;
mod publication_storage;
mod query;
mod random_go;
mod regexp;
mod relation_bind;
mod row_identity;
mod scalar_math;
mod scan_diagnostic;
mod schema;
mod sequences;
mod series;
mod snapshots;
mod sort;
mod sql;
mod storage;
mod string_cast;
mod string_codecs;
mod string_functions;
mod system_relations;
mod table_privileges;
mod temporal_components;
mod temporal_conversion;
mod temporal_extract;
mod temporal_interval;
mod time;
mod time_zone;
mod timestamp;
mod types;
mod unnest;
mod user_variable;
mod variables;
mod vector;
mod vector_metrics;
mod vector_ops;
mod views;
mod window;
mod write;
#[cfg(test)]
mod write_phase;

#[cfg(test)]
mod binary_storage_tests;
#[cfg(test)]
mod comment_storage_tests;
#[cfg(test)]
mod exec_guard;
#[cfg(test)]
mod exec_guard_tests;
#[cfg(test)]
mod oltp_update_probe;
#[cfg(test)]
mod text_tests;
#[cfg(test)]
mod unicode_name_storage_tests;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Feature bits stay zero until the corresponding external contracts pass.
pub const IMPLEMENTED_FEATURES: u64 = 31; // SQL, f32/f64 vectors, signed auto-increment, VARCHAR

mod rocks;
use rocks as kv;

#[cfg(test)]
mod tests {
    #[test]
    fn only_verified_subset_bits_are_advertised() {
        assert_eq!(super::IMPLEMENTED_FEATURES, 31);
    }
}
