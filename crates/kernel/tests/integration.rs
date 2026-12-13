//! One integration-test crate so Cargo links mors-kernel and RocksDB once.
//! The former top-level test crates are modules of this binary.
//!
//! This file is the crate root, so a plain `mod name;` looks beside it.
//! `#[path]` keeps each test under `integration/` without another module layer.

#[path = "integration/account_all.rs"]
mod account_all;
#[path = "integration/account_directory.rs"]
mod account_directory;
#[path = "integration/account_drop.rs"]
mod account_drop;
#[path = "integration/account_management_grants.rs"]
mod account_management_grants;
#[path = "integration/account_management_options.rs"]
mod account_management_options;
#[path = "integration/aggregate.rs"]
mod aggregate;
#[path = "integration/alter_column_reshape.rs"]
mod alter_column_reshape;
#[path = "integration/alter_modify_column.rs"]
mod alter_modify_column;
#[path = "integration/alter_multi_operation.rs"]
mod alter_multi_operation;
#[path = "integration/alter_role.rs"]
mod alter_role;
#[path = "integration/auto_increment_create_start.rs"]
mod auto_increment_create_start;
#[path = "integration/auto_increment_exhaustion.rs"]
mod auto_increment_exhaustion;
#[path = "integration/auto_increment_offset.rs"]
mod auto_increment_offset;
#[path = "integration/auto_increment_update.rs"]
mod auto_increment_update;
#[path = "integration/autocommit.rs"]
mod autocommit;
#[path = "integration/automatic_timestamp_columns.rs"]
mod automatic_timestamp_columns;
#[path = "integration/batch_plane.rs"]
mod batch_plane;
#[path = "integration/batch_roles.rs"]
mod batch_roles;
#[path = "integration/batch_users.rs"]
mod batch_users;
#[path = "integration/between.rs"]
mod between;
#[path = "integration/binary_columns.rs"]
mod binary_columns;
#[path = "integration/boolean_columns.rs"]
mod boolean_columns;
#[path = "integration/bootstrap.rs"]
mod bootstrap;
#[path = "integration/catalog_queries.rs"]
mod catalog_queries;
#[path = "integration/char_columns.rs"]
mod char_columns;
#[path = "integration/charset_collation.rs"]
mod charset_collation;
#[path = "integration/column_defaults.rs"]
mod column_defaults;
#[path = "integration/column_parity.rs"]
mod column_parity;
#[path = "integration/common/mod.rs"]
mod common;
#[path = "integration/composite_primary_key.rs"]
mod composite_primary_key;
#[path = "integration/conditional.rs"]
mod conditional;
#[path = "integration/control_barriers.rs"]
mod control_barriers;
#[path = "integration/create_index.rs"]
mod create_index;
#[path = "integration/create_table_clone.rs"]
mod create_table_clone;
#[path = "integration/create_table_grant_option.rs"]
mod create_table_grant_option;
#[path = "integration/create_table_like.rs"]
mod create_table_like;
#[path = "integration/data_branch_create.rs"]
mod data_branch_create;
#[path = "integration/data_branch_merge.rs"]
mod data_branch_merge;
#[path = "integration/database_all.rs"]
mod database_all;
#[path = "integration/database_grants.rs"]
mod database_grants;
#[path = "integration/date_columns.rs"]
mod date_columns;
#[path = "integration/datetime_columns.rs"]
mod datetime_columns;
#[path = "integration/decimal_columns.rs"]
mod decimal_columns;
#[path = "integration/decimal_views.rs"]
mod decimal_views;
#[path = "integration/derived_tables.rs"]
mod derived_tables;
#[path = "integration/display_grants.rs"]
mod display_grants;
#[path = "integration/drop_index.rs"]
mod drop_index;
#[path = "integration/drop_privileges.rs"]
mod drop_privileges;
#[path = "integration/dual.rs"]
mod dual;
#[path = "integration/explicit_ddl.rs"]
mod explicit_ddl;
#[path = "integration/expression_labels.rs"]
mod expression_labels;
#[path = "integration/extended_grant_options.rs"]
mod extended_grant_options;
#[path = "integration/foreign_keys.rs"]
mod foreign_keys;
#[path = "integration/format_math.rs"]
mod format_math;
#[path = "integration/fulltext.rs"]
mod fulltext;
#[path = "integration/generate_series.rs"]
mod generate_series;
#[path = "integration/hyphen_identifiers.rs"]
mod hyphen_identifiers;
#[path = "integration/in_list.rs"]
mod in_list;
#[path = "integration/in_range.rs"]
mod in_range;
#[path = "integration/index_options.rs"]
mod index_options;
#[path = "integration/insert_function.rs"]
mod insert_function;
#[path = "integration/insert_ignore.rs"]
mod insert_ignore;
#[path = "integration/insert_numeric_literals.rs"]
mod insert_numeric_literals;
#[path = "integration/insert_select.rs"]
mod insert_select;
#[path = "integration/integer_32.rs"]
mod integer_32;
#[path = "integration/ivfflat.rs"]
mod ivfflat;
#[path = "integration/joins.rs"]
mod joins;
#[path = "integration/json_arrow.rs"]
mod json_arrow;
#[path = "integration/large_cleanup.rs"]
mod large_cleanup;
#[path = "integration/like.rs"]
mod like;
#[path = "integration/limit.rs"]
mod limit;
#[path = "integration/load_parquet.rs"]
mod load_parquet;
#[path = "integration/load_text.rs"]
mod load_text;
#[path = "integration/local_sql.rs"]
mod local_sql;
#[path = "integration/manage_grants.rs"]
mod manage_grants;
#[path = "integration/mixed_account_grants.rs"]
mod mixed_account_grants;
#[path = "integration/multi_table_delete.rs"]
mod multi_table_delete;
#[path = "integration/multi_table_update.rs"]
mod multi_table_update;
#[path = "integration/named_snapshot_reads.rs"]
mod named_snapshot_reads;
#[path = "integration/narrow_integers.rs"]
mod narrow_integers;
#[path = "integration/numeric_cast.rs"]
mod numeric_cast;
#[path = "integration/oct_unknown.rs"]
mod oct_unknown;
#[path = "integration/on_duplicate_key.rs"]
mod on_duplicate_key;
#[path = "integration/order_by_nulls.rs"]
mod order_by_nulls;
#[path = "integration/ownership.rs"]
mod ownership;
#[path = "integration/ownership_grants.rs"]
mod ownership_grants;
#[path = "integration/password_reuse.rs"]
mod password_reuse;
#[path = "integration/predicate_subqueries.rs"]
mod predicate_subqueries;
#[path = "integration/primary_key_update.rs"]
mod primary_key_update;
#[path = "integration/privilege_cache.rs"]
mod privilege_cache;
#[path = "integration/privilege_catalog.rs"]
mod privilege_catalog;
#[path = "integration/protected_databases.rs"]
mod protected_databases;
#[path = "integration/publication_subscription.rs"]
mod publication_subscription;
#[path = "integration/query_results.rs"]
mod query_results;
#[path = "integration/quoted_roles.rs"]
mod quoted_roles;
#[path = "integration/relation_binding.rs"]
mod relation_binding;
#[path = "integration/relation_catalog.rs"]
mod relation_catalog;
#[path = "integration/relation_snapshots.rs"]
mod relation_snapshots;
#[path = "integration/replace_dependencies.rs"]
mod replace_dependencies;
#[path = "integration/revoke_if_exists.rs"]
mod revoke_if_exists;
#[path = "integration/rocksdb_late_commit.rs"]
mod rocksdb_late_commit;
#[path = "integration/role_grant_option.rs"]
mod role_grant_option;
#[path = "integration/role_inheritance.rs"]
mod role_inheritance;
#[path = "integration/role_login.rs"]
mod role_login;
#[path = "integration/role_membership.rs"]
mod role_membership;
#[path = "integration/role_rules.rs"]
mod role_rules;
#[path = "integration/row_locking.rs"]
mod row_locking;
#[path = "integration/s3b_fault_matrix.rs"]
mod s3b_fault_matrix;
#[path = "integration/scalar_division.rs"]
mod scalar_division;
#[path = "integration/scalar_float.rs"]
mod scalar_float;
#[path = "integration/secondary_indexes.rs"]
mod secondary_indexes;
#[path = "integration/select_cte.rs"]
mod select_cte;
#[path = "integration/select_distinct.rs"]
mod select_distinct;
#[path = "integration/select_for_update.rs"]
mod select_for_update;
#[path = "integration/sequence_column_positions.rs"]
mod sequence_column_positions;
#[path = "integration/session_idle_timeout.rs"]
mod session_idle_timeout;
#[path = "integration/session_roles.rs"]
mod session_roles;
#[path = "integration/session_sql_mode.rs"]
mod session_sql_mode;
#[path = "integration/show_catalog_filter.rs"]
mod show_catalog_filter;
#[path = "integration/show_index.rs"]
mod show_index;
#[path = "integration/split_count.rs"]
mod split_count;
#[path = "integration/sql_prepare.rs"]
mod sql_prepare;
#[path = "integration/string_aes.rs"]
mod string_aes;
#[path = "integration/string_assignments.rs"]
mod string_assignments;
#[path = "integration/string_byte_codecs.rs"]
mod string_byte_codecs;
#[path = "integration/string_codecs.rs"]
mod string_codecs;
#[path = "integration/string_composition.rs"]
mod string_composition;
#[path = "integration/string_conv.rs"]
mod string_conv;
#[path = "integration/string_crc32.rs"]
mod string_crc32;
#[path = "integration/string_digests.rs"]
mod string_digests;
#[path = "integration/string_dml_binding.rs"]
mod string_dml_binding;
#[path = "integration/string_editing.rs"]
mod string_editing;
#[path = "integration/string_encode_decode.rs"]
mod string_encode_decode;
#[path = "integration/string_functions.rs"]
mod string_functions;
#[path = "integration/string_numeric_dependencies.rs"]
mod string_numeric_dependencies;
#[path = "integration/string_position.rs"]
mod string_position;
#[path = "integration/string_regexp.rs"]
mod string_regexp;
#[path = "integration/string_search.rs"]
mod string_search;
#[path = "integration/string_sets.rs"]
mod string_sets;
#[path = "integration/string_slices.rs"]
mod string_slices;
#[path = "integration/string_soundex.rs"]
mod string_soundex;
#[path = "integration/string_uuid_codecs.rs"]
mod string_uuid_codecs;
#[path = "integration/system_relations.rs"]
mod system_relations;
#[path = "integration/system_roles.rs"]
mod system_roles;
#[path = "integration/table_all.rs"]
mod table_all;
#[path = "integration/table_grant_options.rs"]
mod table_grant_options;
#[path = "integration/table_grants.rs"]
mod table_grants;
#[path = "integration/temporal_components.rs"]
mod temporal_components;
#[path = "integration/temporary_tables.rs"]
mod temporary_tables;
#[path = "integration/tenant_namespaces.rs"]
mod tenant_namespaces;
#[path = "integration/time_columns.rs"]
mod time_columns;
#[path = "integration/timestamp_columns.rs"]
mod timestamp_columns;
#[path = "integration/transaction_isolation.rs"]
mod transaction_isolation;
#[path = "integration/transaction_snapshots.rs"]
mod transaction_snapshots;
#[path = "integration/truncate.rs"]
mod truncate;
#[path = "integration/unicode_identifiers.rs"]
mod unicode_identifiers;
#[path = "integration/unnest.rs"]
mod unnest;
#[path = "integration/unsigned_bigint.rs"]
mod unsigned_bigint;
#[path = "integration/update_order_by.rs"]
mod update_order_by;
#[path = "integration/user_ddl_boundaries.rs"]
mod user_ddl_boundaries;
#[path = "integration/user_identifiers.rs"]
mod user_identifiers;
#[path = "integration/user_locks.rs"]
mod user_locks;
#[path = "integration/user_variables.rs"]
mod user_variables;
#[path = "integration/varchar.rs"]
mod varchar;
#[path = "integration/vector_literal.rs"]
mod vector_literal;
#[path = "integration/vector_metrics.rs"]
mod vector_metrics;
#[path = "integration/vector_ops.rs"]
mod vector_ops;
#[path = "integration/vector_slice.rs"]
mod vector_slice;
#[path = "integration/vector_unary.rs"]
mod vector_unary;
#[path = "integration/view_cte_binding.rs"]
mod view_cte_binding;
#[path = "integration/view_ddl_grants.rs"]
mod view_ddl_grants;
#[path = "integration/view_grant_options.rs"]
mod view_grant_options;
#[path = "integration/view_having.rs"]
mod view_having;
#[path = "integration/view_ownership.rs"]
mod view_ownership;
#[path = "integration/view_projected_headings.rs"]
mod view_projected_headings;
#[path = "integration/w3a_acceptance.rs"]
mod w3a_acceptance;
#[path = "integration/window.rs"]
mod window;
