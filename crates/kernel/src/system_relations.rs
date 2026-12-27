//! MO system relation names, schemas and display-only catalog overrides.
//!
//! Dynamic rows remain owned by engine/system_catalog and engine/relation_catalog.
//! Static DDL is bound through the regular schema binder; it is never persisted.
use crate::types::*;
use sqlparser::{
    ast::{Statement, TableConstraint},
    dialect::MySqlDialect,
    parser::Parser,
};

pub(crate) const MYSQL_DATABASE: &str = "mysql";
const MO_CATALOG: &str = "mo_catalog";
const INFORMATION_SCHEMA: &str = "information_schema";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum RowSource {
    Empty,
    ForeignKeys,
    InformationKeyColumnUsage,
    InformationReferentialConstraints,
    InformationTableConstraints,
    Unsupported,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct SystemRelation {
    pub(crate) database: &'static str,
    pub(crate) name: &'static str,
    ddl: &'static str,
    pub(crate) view: bool,
    pub(crate) rows: RowSource,
    zero_width: bool,
}

impl SystemRelation {
    pub(crate) fn qualified(&self) -> String {
        format!("{}.{}", self.database, self.name)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum SystemTable {
    User,
    Role,
    Account,
    Database,
    Tables,
    Columns,
    Indexes,
    UserGrant,
    RoleGrant,
    RolePrivs,
    RoleRule,
    Publications,
    Subscriptions,
    Pitr,
    InformationColumns,
    InformationSchemata,
    InformationTables,
    InformationViews,
    Statistics,
    Static(&'static SystemRelation),
}

impl SystemTable {
    pub(crate) const INFORMATION_TABLES_SEQUENCE_SLOT: usize = 13;

    pub(crate) fn snapshot_metadata(self) -> bool {
        matches!(
            self,
            Self::Database
                | Self::InformationSchemata
                | Self::InformationTables
                | Self::InformationViews
        )
    }

    pub(crate) fn snapshot_metadata_column(self, slot: usize) -> bool {
        self.snapshot_metadata()
            && !(self == Self::InformationTables && slot == Self::INFORMATION_TABLES_SEQUENCE_SLOT)
    }

    pub(crate) fn check_complete_column_support(self) -> Result<()> {
        if matches!(
            self,
            Self::User | Self::Role | Self::Account | Self::Columns
        ) {
            return Err(Error::unsupported(
                "complete system table columns are not implemented",
            ));
        }
        Ok(())
    }

    pub(crate) fn database(self) -> &'static str {
        match self {
            Self::User
            | Self::Role
            | Self::Account
            | Self::Database
            | Self::Tables
            | Self::Columns
            | Self::Indexes
            | Self::UserGrant
            | Self::RoleGrant
            | Self::RolePrivs
            | Self::RoleRule
            | Self::Publications
            | Self::Subscriptions => MO_CATALOG,
            Self::Pitr => MO_CATALOG,
            Self::InformationColumns
            | Self::InformationSchemata
            | Self::InformationTables
            | Self::InformationViews
            | Self::Statistics => INFORMATION_SCHEMA,
            Self::Static(relation) => relation.database,
        }
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::User => "mo_user",
            Self::Role => "mo_role",
            Self::Account => "mo_account",
            Self::Database => "mo_database",
            Self::Tables => "mo_tables",
            Self::Columns => "mo_columns",
            Self::Indexes => "mo_indexes",
            Self::UserGrant => "mo_user_grant",
            Self::RoleGrant => "mo_role_grant",
            Self::RolePrivs => "mo_role_privs",
            Self::RoleRule => "mo_role_rule",
            Self::Publications => "mo_pubs",
            Self::Subscriptions => "mo_subs",
            Self::Pitr => "mo_pitr",
            Self::InformationColumns => "columns",
            Self::InformationSchemata => "schemata",
            Self::InformationTables => "tables",
            Self::InformationViews => "views",
            Self::Statistics => "statistics",
            Self::Static(relation) => relation.name,
        }
    }

    pub(crate) fn qualified(self) -> String {
        match self {
            Self::Static(relation) => relation.qualified(),
            _ => format!("{}.{}", self.database(), self.name()),
        }
    }

    pub(crate) fn view(self) -> bool {
        match self {
            Self::InformationColumns
            | Self::InformationSchemata
            | Self::InformationTables
            | Self::InformationViews
            | Self::Statistics => true,
            Self::Static(relation) => relation.view,
            _ => false,
        }
    }

    fn zero_width(self) -> bool {
        match self {
            Self::Database
            | Self::Tables
            | Self::Columns
            | Self::InformationColumns
            | Self::InformationSchemata
            | Self::InformationTables
            | Self::InformationViews
            | Self::Statistics => true,
            Self::Static(relation) => relation.zero_width,
            _ => false,
        }
    }

    pub(crate) fn schema(self) -> Result<Schema> {
        match self {
            Self::Static(relation) => relation_schema(relation),
            Self::Pitr => Ok(basic_schema(vec![
                field("pitr_id", Kind::Varchar(36), true),
                field("pitr_name", Kind::Varchar(5000), true),
                field("create_account", Kind::Uint64, true),
                field("create_time", Kind::Int, true),
                field("modified_time", Kind::Int, true),
                field("level", Kind::Varchar(10), true),
                field("account_id", Kind::Uint64, true),
                field("account_name", Kind::Varchar(300), true),
                field("database_name", Kind::Varchar(5000), true),
                field("table_name", Kind::Varchar(5000), true),
                field("obj_id", Kind::Uint64, true),
                field("pitr_length", Kind::Uint8, true),
                field("pitr_unit", Kind::Varchar(10), true),
                field("pitr_status", Kind::Uint8, true),
                field("pitr_status_changed_time", Kind::Int, true),
                field("kind", Kind::Varchar(32), true),
            ])),
            Self::User => Ok(basic_schema(vec![
                field("user_id", Kind::Int, true),
                field("user_name", Kind::Varchar(300), true),
                field("status", Kind::Varchar(8), true),
                field("login_attempts", Kind::Int, true),
                field("user_host", Kind::Varchar(100), true),
                field("default_role", Kind::Int, true),
            ])),
            Self::Role => Ok(basic_schema(vec![
                field("role_id", Kind::Int, true),
                field("role_name", Kind::Varchar(300), true),
            ])),
            Self::Account => Ok(basic_schema(vec![
                field("account_id", Kind::Int, true),
                field("account_name", Kind::Varchar(300), true),
                field("status", Kind::Varchar(300), true),
                field("created_time", Kind::Timestamp(0), true),
                field("comments", Kind::Varchar(256), true),
            ])),
            Self::Database => {
                let mut schema = basic_schema(vec![
                    field("dat_id", Kind::Uint64, true),
                    field("datname", Kind::Varchar(5000), true),
                    field("dat_catalog_name", Kind::Varchar(5000), true),
                    field("dat_createsql", Kind::Varchar(5000), true),
                    field("owner", Kind::Uint32, true),
                    field("creator", Kind::Uint32, true),
                    field("created_time", Kind::Timestamp(0), true),
                    field("account_id", Kind::Uint32, true),
                    field("dat_type", Kind::Varchar(32), true),
                ]);
                schema.primary = vec![7, 1];
                schema.primary_id = Some(1001);
                Ok(schema)
            }
            Self::Tables => {
                let mut schema = basic_schema(vec![
                    field("rel_id", Kind::Uint64, true),
                    field("relname", Kind::Varchar(5000), true),
                    field("reldatabase", Kind::Varchar(5000), true),
                    field("reldatabase_id", Kind::Uint64, true),
                    field("relpersistence", Kind::Varchar(5000), true),
                    field("relkind", Kind::Varchar(5000), true),
                    field("rel_comment", Kind::Varchar(5000), true),
                    field("rel_createsql", Kind::Text, true),
                    field("created_time", Kind::Timestamp(0), true),
                    field("creator", Kind::Uint32, true),
                    field("owner", Kind::Uint32, true),
                    field("account_id", Kind::Uint32, true),
                    field("partitioned", Kind::Int8, true),
                    field("partition_info", Kind::Blob, true),
                    field("viewdef", Kind::Varchar(5000), true),
                    field("constraint", Kind::Varchar(5000), true),
                    field("rel_version", Kind::Uint32, true),
                    field("catalog_version", Kind::Uint32, true),
                    field("rel_logical_id", Kind::Uint64, true),
                ]);
                // MO's catalog attributes stay nullable even though the hidden
                // composite key is formed from these logical columns.
                schema.primary = vec![11, 2, 1];
                schema.primary_id = Some(1002);
                schema.indexes.push(Index {
                    id: Some(1003),
                    name: "idx_rel_logical_id".into(),
                    columns: vec![18],
                    prefix_lengths: Vec::new(),
                    unique: true,
                    algorithm: Default::default(),
                    comment: String::new(),
                    parser: String::new(),
                    generated: false,
                    lists: 0,
                    op_type: String::new(),
                    ivfflat_catalog_ids: None,
                });
                Ok(schema)
            }
            Self::Columns => {
                let mut schema = basic_schema(vec![
                    field("account_id", Kind::Uint32, true),
                    field("att_database_id", Kind::Uint64, true),
                    field("att_database", Kind::Varchar(256), true),
                    field("att_relname_id", Kind::Uint64, true),
                    field("att_relname", Kind::Varchar(256), true),
                    field("attname", Kind::Varchar(256), true),
                    field("attnum", Kind::Int32, true),
                    field("attnotnull", Kind::Int8, true),
                    field("att_is_hidden", Kind::Int8, true),
                ]);
                schema.primary = vec![0, 2, 4, 5];
                schema.primary_id = Some(1004);
                Ok(schema)
            }
            Self::Indexes => {
                let mut schema = basic_schema(vec![
                    field("id", Kind::Uint64, false),
                    field("table_id", Kind::Uint64, false),
                    field("database_id", Kind::Uint64, false),
                    field("name", Kind::Varchar(64), false),
                    field("type", Kind::Varchar(11), false),
                    field("algo", Kind::Varchar(11), true),
                    field("algo_table_type", Kind::Varchar(11), true),
                    field("algo_params", Kind::Varchar(2048), true),
                    field("is_visible", Kind::Int8, false),
                    field("hidden", Kind::Int8, false),
                    field("comment", Kind::Varchar(2048), false),
                    field("column_name", Kind::Varchar(256), false),
                    field("ordinal_position", Kind::Uint32, false),
                    field("options", Kind::Text, true),
                    field("index_table_name", Kind::Varchar(5000), true),
                ]);
                schema.primary = vec![0, 11];
                schema.primary_id = Some(1005);
                Ok(schema)
            }
            Self::UserGrant => Ok(basic_schema(vec![
                field("role_id", Kind::Int, true),
                field("user_id", Kind::Int, true),
                field("granted_time", Kind::Timestamp(0), true),
                field("with_grant_option", Kind::Bool, true),
            ])),
            Self::RoleGrant => Ok(basic_schema(vec![
                field("granted_id", Kind::Int, true),
                field("grantee_id", Kind::Int, true),
                field("operation_role_id", Kind::Int, true),
                field("operation_user_id", Kind::Int, true),
                field("granted_time", Kind::Timestamp(0), true),
                field("with_grant_option", Kind::Bool, true),
            ])),
            Self::RolePrivs => Ok(basic_schema(vec![
                field("role_id", Kind::Int, true),
                field("role_name", Kind::Varchar(100), true),
                field("obj_type", Kind::Varchar(16), true),
                field("obj_id", Kind::Uint64, true),
                field("privilege_id", Kind::Int32, true),
                field("privilege_name", Kind::Varchar(100), true),
                field("privilege_level", Kind::Varchar(100), true),
                field("operation_user_id", Kind::Uint32, true),
                field("granted_time", Kind::Timestamp(0), true),
                field("with_grant_option", Kind::Bool, true),
            ])),
            Self::RoleRule => {
                let mut schema = basic_schema(vec![
                    field("role_id", Kind::Int, true),
                    field("rule_name", Kind::Varchar(200), true),
                    field("rule", Kind::Text, true),
                ]);
                schema.primary = vec![0, 1];
                schema.primary_id = Some(1006);
                Ok(schema)
            }
            Self::Publications => {
                let mut schema = basic_schema(vec![
                    field("account_id", Kind::Int, false),
                    field("account_name", Kind::Varchar(300), true),
                    field("pub_name", Kind::Varchar(64), true),
                    field("database_name", Kind::Varchar(5000), true),
                    field("database_id", Kind::Uint64, true),
                    field("all_table", Kind::Bool, true),
                    field("table_list", Kind::Text, true),
                    field("account_list", Kind::Text, true),
                    field("created_time", Kind::Timestamp(0), true),
                    field("update_time", Kind::Timestamp(0), true),
                    field("owner", Kind::Uint32, true),
                    field("creator", Kind::Uint32, true),
                    field("comment", Kind::Text, true),
                ]);
                schema.primary = vec![0, 2];
                schema.primary_id = Some(1007);
                Ok(schema)
            }
            Self::Subscriptions => {
                let mut schema = basic_schema(vec![
                    field("sub_account_id", Kind::Int, false),
                    field("sub_account_name", Kind::Varchar(300), false),
                    field("sub_name", Kind::Varchar(5000), true),
                    field("sub_time", Kind::Timestamp(0), true),
                    field("pub_account_id", Kind::Int, false),
                    field("pub_account_name", Kind::Varchar(300), false),
                    field("pub_name", Kind::Varchar(64), false),
                    field("pub_database", Kind::Varchar(5000), false),
                    field("pub_tables", Kind::Text, false),
                    field("pub_time", Kind::Timestamp(0), true),
                    field("pub_comment", Kind::Text, true),
                    field("status", Kind::Int8, false),
                ]);
                schema.primary = vec![5, 6, 0];
                schema.primary_id = Some(1008);
                Ok(schema)
            }
            Self::InformationSchemata => Ok(view_schema(vec![
                field("catalog_name", Kind::Varchar(3), false),
                field("schema_name", Kind::Varchar(5000), true),
                field("default_character_set_name", Kind::Varchar(7), false),
                field("default_collation_name", Kind::Varchar(18), false),
                field("sql_path", Kind::Char(0), true),
                field("default_encryption", Kind::Varchar(3), false),
            ])),
            Self::InformationTables => {
                let before_sequence: [_; Self::INFORMATION_TABLES_SEQUENCE_SLOT] = [
                    field("table_catalog", Kind::Varchar(3), false),
                    field("table_schema", Kind::Varchar(5000), true),
                    field("table_name", Kind::Varchar(5000), true),
                    field("table_type", Kind::Varchar(14), true),
                    field("engine", Kind::Varchar(3), true),
                    field("version", Kind::Int, true),
                    field("row_format", Kind::Varchar(10), false),
                    field("table_rows", Kind::Int, true),
                    field("avg_row_length", Kind::Int, true),
                    field("data_length", Kind::Int, true),
                    field("max_data_length", Kind::Int, true),
                    field("index_length", Kind::Int, true),
                    field("data_free", Kind::Int, true),
                ];
                let fields = before_sequence
                    .into_iter()
                    .chain([
                        field("auto_increment", Kind::Uint64, true),
                        field("create_time", Kind::Timestamp(0), true),
                        field("update_time", Kind::Timestamp(0), true),
                        field("check_time", Kind::Timestamp(0), true),
                        field("table_collation", Kind::Varchar(18), false),
                        field("checksum", Kind::Int, true),
                        field("create_options", Kind::Varchar(256), true),
                        field("table_comment", Kind::Text, true),
                    ])
                    .collect();
                Ok(view_schema(fields))
            }
            Self::InformationViews => Ok(view_schema(vec![
                field("table_catalog", Kind::Varchar(3), false),
                field("table_schema", Kind::Varchar(5000), true),
                field("table_name", Kind::Varchar(5000), true),
                field("view_definition", Kind::Text, true),
                field("check_option", Kind::Varchar(4), false),
                field("is_updatable", Kind::Varchar(3), false),
                field("definer", Kind::Varchar(288), true),
                field("security_type", Kind::Varchar(7), false),
                field("character_set_client", Kind::Varchar(7), false),
                field("collation_connection", Kind::Varchar(18), false),
            ])),
            Self::InformationColumns => Ok(view_schema(vec![
                field("table_catalog", Kind::Varchar(3), false),
                field("table_schema", Kind::Varchar(256), true),
                field("table_name", Kind::Varchar(256), true),
                field("column_name", Kind::Varchar(256), true),
                field("ordinal_position", Kind::Int32, true),
                field("column_default", Kind::Varchar(65535), true),
                field("is_nullable", Kind::Varchar(3), true),
                field("data_type", Kind::Varchar(65535), true),
                field("character_maximum_length", Kind::Int, true),
                field("character_octet_length", Kind::Int, true),
                field("numeric_precision", Kind::Int, true),
                field("numeric_scale", Kind::Int, true),
                field("datetime_precision", Kind::Int, true),
                field("character_set_name", Kind::Varchar(4), true),
                field("collation_name", Kind::Varchar(8), true),
                field("column_type", Kind::Varchar(65535), true),
                field("column_key", Kind::Varchar(3), true),
                field("extra", Kind::Varchar(24), true),
                field("privileges", Kind::Varchar(31), false),
                field("column_comment", Kind::Varchar(2048), true),
                field("generation_expression", Kind::Varchar(500), true),
                field("srs_id", Kind::Int, true),
            ])),
            Self::Statistics => Ok(view_schema(vec![
                field("table_catalog", Kind::Varchar(64), true),
                field("table_schema", Kind::Varchar(5000), true),
                field("table_name", Kind::Varchar(5000), true),
                field("non_unique", Kind::Int, true),
                field("index_schema", Kind::Varchar(5000), true),
                field("index_name", Kind::Varchar(64), true),
                field("seq_in_index", Kind::Uint32, true),
                field("column_name", Kind::Varchar(256), true),
                field("collation", Kind::Varchar(1), true),
                field("cardinality", Kind::Int, true),
                field("sub_part", Kind::Int, true),
                field("packed", Kind::Varchar(10), true),
                field("nullable", Kind::Varchar(3), true),
                field("index_type", Kind::Varchar(11), true),
                field("comment", Kind::Varchar(2048), true),
                field("index_comment", Kind::Varchar(2048), true),
                field("is_visible", Kind::Varchar(3), true),
                field("expression", Kind::Text, true),
            ])),
        }
    }
}

fn field(name: &str, kind: Kind, nullable: bool) -> Field {
    Field {
        origin_name: None,
        name: name.into(),
        kind,
        nullable,
        auto_increment: false,
        sequence_slot: None,
        default: None,
        on_update: None,
        float_display: None,
        comment: String::new(),
    }
}

fn basic_schema(fields: Vec<Field>) -> Schema {
    Schema {
        fields,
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

fn view_schema(fields: Vec<Field>) -> Schema {
    Schema {
        view: true,
        ..basic_schema(fields)
    }
}

fn relation_schema(relation: &'static SystemRelation) -> Result<Schema> {
    let statements = Parser::parse_sql(&MySqlDialect {}, relation.ddl)
        .map_err(|error| Error::unsupported(format!("invalid system relation DDL: {error}")))?;
    let [Statement::CreateTable(create)] = statements.as_slice() else {
        return Err(Error::unsupported("invalid system relation DDL"));
    };
    let index_options = create
        .constraints
        .iter()
        .filter(|constraint| {
            matches!(
                constraint,
                TableConstraint::Unique { .. }
                    | TableConstraint::Index { .. }
                    | TableConstraint::FulltextOrSpatial { .. }
            )
        })
        .map(|_| IndexOptions::default())
        .collect::<Vec<_>>();
    let mut schema = crate::schema::schema(create, true, &index_options)?;
    schema.view = relation.view;
    // Virtual catalog IDs are used only while projecting index metadata. They
    // are deliberately outside MO's reserved user-visible relation ID range.
    let ordinal = RELATIONS
        .iter()
        .position(|candidate| std::ptr::eq(candidate, relation))
        .ok_or_else(|| Error::unsupported("unregistered system relation"))?
        as u64;
    let base = 10_000 + ordinal * 100;
    schema.id = Some(base);
    schema.database_id = Some(match relation.database {
        MO_CATALOG => 1,
        INFORMATION_SCHEMA => 2,
        MYSQL_DATABASE => 3,
        _ => return Err(Error::unsupported("invalid system relation database")),
    });
    if !schema.primary.is_empty() {
        schema.primary_id = Some(base + 50);
    }
    for (offset, index) in schema.indexes.iter_mut().enumerate() {
        index.id = Some(base + 51 + offset as u64);
    }
    Ok(schema)
}

pub(crate) fn lookup(qualified: &str) -> Option<SystemTable> {
    let dynamic = match qualified {
        "mo_catalog.mo_user" => SystemTable::User,
        "mo_catalog.mo_role" => SystemTable::Role,
        "mo_catalog.mo_account" => SystemTable::Account,
        "mo_catalog.mo_database" => SystemTable::Database,
        "mo_catalog.mo_tables" => SystemTable::Tables,
        "mo_catalog.mo_columns" => SystemTable::Columns,
        "mo_catalog.mo_indexes" => SystemTable::Indexes,
        "mo_catalog.mo_user_grant" => SystemTable::UserGrant,
        "mo_catalog.mo_role_grant" => SystemTable::RoleGrant,
        "mo_catalog.mo_role_privs" => SystemTable::RolePrivs,
        "mo_catalog.mo_role_rule" => SystemTable::RoleRule,
        "mo_catalog.mo_pubs" => SystemTable::Publications,
        "mo_catalog.mo_subs" => SystemTable::Subscriptions,
        "mo_catalog.mo_pitr" => SystemTable::Pitr,
        "information_schema.columns" => SystemTable::InformationColumns,
        "information_schema.schemata" => SystemTable::InformationSchemata,
        "information_schema.tables" => SystemTable::InformationTables,
        "information_schema.views" => SystemTable::InformationViews,
        "information_schema.statistics" => SystemTable::Statistics,
        _ => {
            return RELATIONS
                .iter()
                .find(|relation| relation.qualified() == qualified)
                .map(SystemTable::Static);
        }
    };
    Some(dynamic)
}

pub(crate) fn is_virtual_database(name: &str) -> bool {
    matches!(name, MO_CATALOG | INFORMATION_SCHEMA | MYSQL_DATABASE)
}

pub(crate) fn table_names(database: &str) -> Option<Vec<String>> {
    let names: Vec<String> = match database {
        MO_CATALOG => MO_CATALOG_TABLES
            .iter()
            .map(|name| (*name).into())
            .collect(),
        INFORMATION_SCHEMA => INFORMATION_SCHEMA_TABLES
            .iter()
            .map(|name| (*name).into())
            .collect(),
        MYSQL_DATABASE => RELATIONS
            .iter()
            .filter(|relation| relation.database == MYSQL_DATABASE)
            .map(|relation| relation.name.into())
            .collect(),
        _ => return None,
    };
    Some(names)
}

pub(crate) fn known_relations(database: &str) -> Vec<SystemTable> {
    match database {
        MO_CATALOG => MO_CATALOG_TABLES
            .iter()
            .filter_map(|name| lookup(&format!("{MO_CATALOG}.{name}")))
            .collect(),
        INFORMATION_SCHEMA => INFORMATION_SCHEMA_TABLES
            .iter()
            .filter_map(|name| lookup(&format!("{INFORMATION_SCHEMA}.{name}")))
            .collect(),
        MYSQL_DATABASE => RELATIONS
            .iter()
            .filter(|relation| relation.database == MYSQL_DATABASE)
            .map(SystemTable::Static)
            .collect(),
        _ => vec![],
    }
}

pub(crate) fn display_column_name(table: SystemTable, index: usize) -> Result<Option<String>> {
    let SystemTable::Static(relation) = table else {
        return Ok(None);
    };
    let statements = Parser::parse_sql(&MySqlDialect {}, relation.ddl)
        .map_err(|error| Error::unsupported(format!("invalid system relation DDL: {error}")))?;
    let [Statement::CreateTable(create)] = statements.as_slice() else {
        return Err(Error::unsupported("invalid system relation DDL"));
    };
    Ok(create
        .columns
        .get(index)
        .map(|column| column.name.value.clone()))
}

pub(crate) fn describe_type(table: SystemTable, field: &Field) -> Option<String> {
    if table.qualified() == "mo_catalog.mo_data_key" && field.name == "key_id" {
        return Some("UUID(0)".into());
    }
    if table.zero_width() {
        let name = match field.kind {
            Kind::Int => "BIGINT(0)",
            Kind::Uint64 => "BIGINT UNSIGNED(0)",
            Kind::Int32 | Kind::Int24 => "INT(0)",
            Kind::Uint32 | Kind::Uint24 => "INT UNSIGNED(0)",
            Kind::Int8 => "TINYINT(0)",
            Kind::Uint8 => "TINYINT UNSIGNED(0)",
            Kind::Int16 => "SMALLINT(0)",
            Kind::Uint16 if table.qualified() == "information_schema.partitions" => {
                return None;
            }
            Kind::Uint16 => "SMALLINT UNSIGNED(0)",
            _ => return partition_type(table, field),
        };
        return Some(name.into());
    }
    partition_type(table, field)
}

fn partition_type(table: SystemTable, field: &Field) -> Option<String> {
    if table.qualified() != "information_schema.partitions" {
        return None;
    }
    matches!(
        field.name.as_str(),
        "subpartition_name"
            | "subpartition_ordinal_position"
            | "subpartition_method"
            | "subpartition_expression"
            | "update_time"
            | "check_time"
            | "checksum"
            | "tablespace_name"
    )
    .then(|| "TEXT(4)".into())
}

pub(crate) fn information_type(table: SystemTable, field: &Field) -> Option<String> {
    if table.zero_width()
        || (table.qualified() == "mo_catalog.mo_data_key" && field.name == "key_id")
    {
        return describe_type(table, field);
    }
    None
}

pub(crate) fn information_column_key(table: SystemTable, schema: &Schema, column: usize) -> String {
    // MO exposes the hidden catalog constraint through SHOW COLUMNS, while its
    // mo_columns projection leaves these visible attributes unconstrained.
    if table == SystemTable::Tables {
        return String::new();
    }
    if schema.primary.contains(&column) {
        "PRI".into()
    } else if schema
        .indexes
        .iter()
        .any(|index| index.unique && index.columns.contains(&column))
    {
        "UNI".into()
    } else {
        String::new()
    }
}

pub(crate) fn default_display(table: SystemTable, default: &ColumnDefault) -> String {
    if default.sql == "current_timestamp" {
        if table.database() == MYSQL_DATABASE {
            "CURRENT_TIMESTAMP()".into()
        } else {
            "current_timestamp()".into()
        }
    } else {
        default.display.clone()
    }
}

macro_rules! relation {
    ($database:expr, $name:expr, $ddl:expr, $view:expr, $rows:expr) => {
        SystemRelation {
            database: $database,
            name: $name,
            ddl: $ddl,
            view: $view,
            rows: $rows,
            zero_width: false,
        }
    };
    ($database:expr, $name:expr, $ddl:expr, $view:expr, $rows:expr, zero_width) => {
        SystemRelation {
            database: $database,
            name: $name,
            ddl: $ddl,
            view: $view,
            rows: $rows,
            zero_width: true,
        }
    };
}

const EMPTY: RowSource = RowSource::Empty;
const UNSUPPORTED: RowSource = RowSource::Unsupported;

static RELATIONS: &[SystemRelation] = &[
    relation!(
        MYSQL_DATABASE,
        "user",
        r#"CREATE TABLE mysql.user (
        Host char(255) NOT NULL DEFAULT '', User char(32) NOT NULL DEFAULT '',
        Select_priv varchar(10) NOT NULL DEFAULT 'N', Insert_priv varchar(10) NOT NULL DEFAULT 'N',
        Update_priv varchar(10) NOT NULL DEFAULT 'N', Delete_priv varchar(10) NOT NULL DEFAULT 'N',
        Create_priv varchar(10) NOT NULL DEFAULT 'N', Drop_priv varchar(10) NOT NULL DEFAULT 'N',
        Reload_priv varchar(10) NOT NULL DEFAULT 'N', Shutdown_priv varchar(10) NOT NULL DEFAULT 'N',
        Process_priv varchar(10) NOT NULL DEFAULT 'N', File_priv varchar(10) NOT NULL DEFAULT 'N',
        Grant_priv varchar(10) NOT NULL DEFAULT 'N', References_priv varchar(10) NOT NULL DEFAULT 'N',
        Index_priv varchar(10) NOT NULL DEFAULT 'N', Alter_priv varchar(10) NOT NULL DEFAULT 'N',
        Show_db_priv varchar(10) NOT NULL DEFAULT 'N', Super_priv varchar(10) NOT NULL DEFAULT 'N',
        Create_tmp_table_priv varchar(10) NOT NULL DEFAULT 'N', Lock_tables_priv varchar(10) NOT NULL DEFAULT 'N',
        Execute_priv varchar(10) NOT NULL DEFAULT 'N', Repl_slave_priv varchar(10) NOT NULL DEFAULT 'N',
        Repl_client_priv varchar(10) NOT NULL DEFAULT 'N', Create_view_priv varchar(10) NOT NULL DEFAULT 'N',
        Show_view_priv varchar(10) NOT NULL DEFAULT 'N', Create_routine_priv varchar(10) NOT NULL DEFAULT 'N',
        Alter_routine_priv varchar(10) NOT NULL DEFAULT 'N', Create_user_priv varchar(10) NOT NULL DEFAULT 'N',
        Event_priv varchar(10) NOT NULL DEFAULT 'N', Trigger_priv varchar(10) NOT NULL DEFAULT 'N',
        Create_tablespace_priv varchar(10) NOT NULL DEFAULT 'N', ssl_type varchar(10) NOT NULL DEFAULT '',
        ssl_cipher blob NOT NULL, x509_issuer blob NOT NULL, x509_subject blob NOT NULL,
        max_questions int unsigned NOT NULL DEFAULT 0, max_updates int unsigned NOT NULL DEFAULT 0,
        max_connections int unsigned NOT NULL DEFAULT 0, max_user_connections int unsigned NOT NULL DEFAULT 0,
        plugin char(64) NOT NULL DEFAULT 'caching_sha2_password', authentication_string text,
        password_expired varchar(10) NOT NULL DEFAULT 'N', password_last_changed timestamp NULL DEFAULT NULL,
        password_lifetime smallint unsigned DEFAULT NULL, account_locked varchar(10) NOT NULL DEFAULT 'N',
        Create_role_priv varchar(10) NOT NULL DEFAULT 'N', Drop_role_priv varchar(10) NOT NULL DEFAULT 'N',
        Password_reuse_history smallint unsigned DEFAULT NULL, Password_reuse_time smallint unsigned DEFAULT NULL,
        Password_require_current varchar(10) DEFAULT NULL, User_attributes json,
        PRIMARY KEY (Host,User))"#,
        false,
        EMPTY
    ),
    relation!(
        MYSQL_DATABASE,
        "db",
        r#"CREATE TABLE mysql.db (
        Host char(255) NOT NULL DEFAULT '', Db char(64) NOT NULL DEFAULT '', User char(32) NOT NULL DEFAULT '',
        Select_priv varchar(10) NOT NULL DEFAULT 'N', Insert_priv varchar(10) NOT NULL DEFAULT 'N',
        Update_priv varchar(10) NOT NULL DEFAULT 'N', Delete_priv varchar(10) NOT NULL DEFAULT 'N',
        Create_priv varchar(10) NOT NULL DEFAULT 'N', Drop_priv varchar(10) NOT NULL DEFAULT 'N',
        Grant_priv varchar(10) NOT NULL DEFAULT 'N', References_priv varchar(10) NOT NULL DEFAULT 'N',
        Index_priv varchar(10) NOT NULL DEFAULT 'N', Alter_priv varchar(10) NOT NULL DEFAULT 'N',
        Create_tmp_table_priv varchar(10) NOT NULL DEFAULT 'N', Lock_tables_priv varchar(10) NOT NULL DEFAULT 'N',
        Create_view_priv varchar(10) NOT NULL DEFAULT 'N', Show_view_priv varchar(10) NOT NULL DEFAULT 'N',
        Create_routine_priv varchar(10) NOT NULL DEFAULT 'N', Alter_routine_priv varchar(10) NOT NULL DEFAULT 'N',
        Execute_priv varchar(10) NOT NULL DEFAULT 'N', Event_priv varchar(10) NOT NULL DEFAULT 'N',
        Trigger_priv varchar(10) NOT NULL DEFAULT 'N', PRIMARY KEY (Host,Db,User), KEY User (User))"#,
        false,
        EMPTY
    ),
    relation!(
        MYSQL_DATABASE,
        "procs_priv",
        r#"CREATE TABLE mysql.procs_priv (
        Host char(255) NOT NULL DEFAULT '', Db char(64) NOT NULL DEFAULT '', User char(32) NOT NULL DEFAULT '',
        Routine_name char(64) NOT NULL DEFAULT '', Routine_type varchar(10) NOT NULL,
        Grantor varchar(288) NOT NULL DEFAULT '', Proc_priv varchar(10) NOT NULL DEFAULT '',
        Timestamp timestamp NOT NULL DEFAULT CURRENT_TIMESTAMP,
        PRIMARY KEY (Host,Db,User,Routine_name,Routine_type), KEY Grantor (Grantor))"#,
        false,
        EMPTY
    ),
    relation!(
        MYSQL_DATABASE,
        "columns_priv",
        r#"CREATE TABLE mysql.columns_priv (
        Host char(255) NOT NULL DEFAULT '', Db char(64) NOT NULL DEFAULT '', User char(32) NOT NULL DEFAULT '',
        Table_name char(64) NOT NULL DEFAULT '', Column_name char(64) NOT NULL DEFAULT '',
        Timestamp timestamp NOT NULL DEFAULT CURRENT_TIMESTAMP, Column_priv varchar(10) NOT NULL DEFAULT '',
        PRIMARY KEY (Host,Db,User,Table_name,Column_name))"#,
        false,
        EMPTY
    ),
    relation!(
        MYSQL_DATABASE,
        "tables_priv",
        r#"CREATE TABLE mysql.tables_priv (
        Host char(255) NOT NULL DEFAULT '', Db char(64) NOT NULL DEFAULT '', User char(32) NOT NULL DEFAULT '',
        Table_name char(64) NOT NULL DEFAULT '', Grantor varchar(288) NOT NULL DEFAULT '',
        Timestamp timestamp NOT NULL DEFAULT CURRENT_TIMESTAMP, Table_priv varchar(10) NOT NULL DEFAULT '',
        Column_priv varchar(10) NOT NULL DEFAULT '', PRIMARY KEY (Host,Db,User,Table_name), KEY Grantor (Grantor))"#,
        false,
        EMPTY
    ),
    relation!(
        MYSQL_DATABASE,
        "role_edges",
        r#"CREATE TABLE mysql.role_edges (
        FROM_HOST char(255) NOT NULL DEFAULT '', FROM_USER char(32) NOT NULL DEFAULT '',
        TO_HOST char(255) NOT NULL DEFAULT '', TO_USER char(32) NOT NULL DEFAULT '',
        WITH_ADMIN_OPTION varchar(1) NOT NULL DEFAULT 'N',
        PRIMARY KEY (FROM_HOST,FROM_USER,TO_HOST,TO_USER))"#,
        false,
        EMPTY
    ),
    relation!(
        INFORMATION_SCHEMA,
        "key_column_usage",
        r#"CREATE TABLE information_schema.KEY_COLUMN_USAGE (
        CONSTRAINT_CATALOG varchar(64), CONSTRAINT_SCHEMA varchar(64), CONSTRAINT_NAME varchar(64),
        TABLE_CATALOG varchar(64), TABLE_SCHEMA varchar(64), TABLE_NAME varchar(64), COLUMN_NAME varchar(64),
        ORDINAL_POSITION int unsigned, POSITION_IN_UNIQUE_CONSTRAINT int unsigned,
        REFERENCED_TABLE_SCHEMA varchar(64), REFERENCED_TABLE_NAME varchar(64), REFERENCED_COLUMN_NAME varchar(64))"#,
        false,
        RowSource::InformationKeyColumnUsage
    ),
    relation!(
        INFORMATION_SCHEMA,
        "profiling",
        r#"CREATE TABLE information_schema.PROFILING (
        QUERY_ID int NOT NULL DEFAULT 0, SEQ int NOT NULL DEFAULT 0, STATE varchar(30) NOT NULL DEFAULT '',
        DURATION decimal(9,6) NOT NULL DEFAULT 0.000000, CPU_USER decimal(9,6) DEFAULT NULL,
        CPU_SYSTEM decimal(9,6) DEFAULT NULL, CONTEXT_VOLUNTARY int DEFAULT NULL,
        CONTEXT_INVOLUNTARY int DEFAULT NULL, BLOCK_OPS_IN int DEFAULT NULL, BLOCK_OPS_OUT int DEFAULT NULL,
        MESSAGES_SENT int DEFAULT NULL, MESSAGES_RECEIVED int DEFAULT NULL, PAGE_FAULTS_MAJOR int DEFAULT NULL,
        PAGE_FAULTS_MINOR int DEFAULT NULL, SWAPS int DEFAULT NULL, SOURCE_FUNCTION varchar(30) DEFAULT NULL,
        SOURCE_FILE varchar(20) DEFAULT NULL, SOURCE_LINE int DEFAULT NULL)"#,
        false,
        EMPTY
    ),
    relation!(
        INFORMATION_SCHEMA,
        "processlist",
        r#"CREATE TABLE information_schema.PROCESSLIST (
        node_id varchar(65535), conn_id int unsigned, session_id varchar(65535), account varchar(65535),
        user varchar(65535), host varchar(65535), db varchar(65535), session_start varchar(65535),
        command varchar(65535), info varchar(65535), txn_id varchar(65535), statement_id varchar(65535),
        statement_type varchar(65535), query_type varchar(65535), sql_source_type varchar(65535),
        query_start varchar(65535), client_host varchar(65535), role varchar(65535), proxy_host varchar(65535))"#,
        true,
        UNSUPPORTED
    ),
    relation!(
        INFORMATION_SCHEMA,
        "user_privileges",
        r#"CREATE TABLE information_schema.USER_PRIVILEGES (
        GRANTEE varchar(292) NOT NULL DEFAULT '', TABLE_CATALOG varchar(512) NOT NULL DEFAULT '',
        PRIVILEGE_TYPE varchar(64) NOT NULL DEFAULT '', IS_GRANTABLE varchar(3) NOT NULL DEFAULT '')"#,
        false,
        EMPTY
    ),
    relation!(
        INFORMATION_SCHEMA,
        "character_sets",
        r#"CREATE TABLE information_schema.CHARACTER_SETS (
        CHARACTER_SET_NAME varchar(64), DEFAULT_COLLATE_NAME varchar(64), DESCRIPTION varchar(2048), MAXLEN int unsigned)"#,
        false,
        EMPTY
    ),
    relation!(
        INFORMATION_SCHEMA,
        "triggers",
        r#"CREATE TABLE information_schema.TRIGGERS (
        TRIGGER_CATALOG varchar(64), TRIGGER_SCHEMA varchar(64), TRIGGER_NAME varchar(64), EVENT_MANIPULATION varchar(10),
        EVENT_OBJECT_CATALOG varchar(64), EVENT_OBJECT_SCHEMA varchar(64), EVENT_OBJECT_TABLE varchar(64),
        ACTION_ORDER int unsigned, ACTION_CONDITION binary(0), ACTION_STATEMENT longtext, ACTION_ORIENTATION varchar(3),
        ACTION_TIMING varchar(10), ACTION_REFERENCE_OLD_TABLE binary(0), ACTION_REFERENCE_NEW_TABLE binary(0),
        ACTION_REFERENCE_OLD_ROW varchar(3), ACTION_REFERENCE_NEW_ROW varchar(3), CREATED timestamp(2),
        SQL_MODE varchar(10), DEFINER varchar(288), CHARACTER_SET_CLIENT varchar(64),
        COLLATION_CONNECTION varchar(64), DATABASE_COLLATION varchar(64))"#,
        false,
        EMPTY
    ),
    relation!(
        INFORMATION_SCHEMA,
        "partitions",
        r#"CREATE TABLE information_schema.PARTITIONS (
        table_catalog varchar(3) NOT NULL, table_schema varchar(5000), table_name varchar(5000),
        partition_name varchar(64), subpartition_name text, partition_ordinal_position smallint unsigned,
        subpartition_ordinal_position text, partition_method varchar(13), subpartition_method text,
        partition_expression varchar(2048), subpartition_expression text, partition_description text,
        table_rows bigint, avg_row_length bigint NOT NULL, data_length bigint, max_data_length bigint NOT NULL,
        index_length bigint NOT NULL, data_free bigint NOT NULL, create_time timestamp,
        update_time text, check_time text, checksum text, partition_comment varchar(2048) NOT NULL,
        nodegroup varchar(7) NOT NULL, tablespace_name text)"#,
        true,
        EMPTY,
        zero_width
    ),
    relation!(
        INFORMATION_SCHEMA,
        "referential_constraints",
        r#"CREATE TABLE information_schema.REFERENTIAL_CONSTRAINTS (
        CONSTRAINT_CATALOG varchar(64), CONSTRAINT_SCHEMA varchar(64), CONSTRAINT_NAME varchar(64),
        UNIQUE_CONSTRAINT_CATALOG varchar(64), UNIQUE_CONSTRAINT_SCHEMA varchar(64), UNIQUE_CONSTRAINT_NAME varchar(64),
        MATCH_OPTION varchar(64), UPDATE_RULE varchar(64), DELETE_RULE varchar(64), TABLE_NAME varchar(64),
        REFERENCED_TABLE_NAME varchar(64))"#,
        true,
        RowSource::InformationReferentialConstraints
    ),
    relation!(
        INFORMATION_SCHEMA,
        "engines",
        r#"CREATE TABLE information_schema.ENGINES (
        ENGINE varchar(64), SUPPORT varchar(8), COMMENT varchar(160), TRANSACTIONS varchar(3), XA varchar(3), SAVEPOINTS varchar(3))"#,
        false,
        EMPTY
    ),
    relation!(
        INFORMATION_SCHEMA,
        "routines",
        r#"CREATE TABLE information_schema.ROUTINES (
        SPECIFIC_NAME varchar(64), ROUTINE_CATALOG varchar(64), ROUTINE_SCHEMA varchar(64), ROUTINE_NAME varchar(64),
        ROUTINE_TYPE varchar(10), DATA_TYPE longtext, CHARACTER_MAXIMUM_LENGTH bigint, CHARACTER_OCTET_LENGTH bigint,
        NUMERIC_PRECISION int unsigned, NUMERIC_SCALE int unsigned, DATETIME_PRECISION int unsigned,
        CHARACTER_SET_NAME varchar(64), COLLATION_NAME varchar(64), DTD_IDENTIFIER longtext, ROUTINE_BODY varchar(3),
        ROUTINE_DEFINITION longtext, EXTERNAL_NAME binary(0), EXTERNAL_LANGUAGE varchar(64), PARAMETER_STYLE varchar(3),
        IS_DETERMINISTIC varchar(3), SQL_DATA_ACCESS varchar(10), SQL_PATH varchar(1000), SECURITY_TYPE varchar(10),
        CREATED timestamp, LAST_ALTERED timestamp, SQL_MODE varchar(1000), ROUTINE_COMMENT text, DEFINER varchar(288),
        CHARACTER_SET_CLIENT varchar(64), COLLATION_CONNECTION varchar(64), DATABASE_COLLATION varchar(64))"#,
        false,
        EMPTY
    ),
    relation!(
        INFORMATION_SCHEMA,
        "parameters",
        r#"CREATE TABLE information_schema.PARAMETERS (
        SPECIFIC_CATALOG varchar(64), SPECIFIC_SCHEMA varchar(64), SPECIFIC_NAME varchar(64), ORDINAL_POSITION bigint unsigned,
        PARAMETER_MODE varchar(5), PARAMETER_NAME varchar(64), DATA_TYPE longtext, CHARACTER_MAXIMUM_LENGTH bigint,
        CHARACTER_OCTET_LENGTH bigint, NUMERIC_PRECISION int unsigned, NUMERIC_SCALE bigint,
        DATETIME_PRECISION int unsigned, CHARACTER_SET_NAME varchar(64), COLLATION_NAME varchar(64),
        DTD_IDENTIFIER mediumtext, ROUTINE_TYPE varchar(64))"#,
        false,
        EMPTY
    ),
    relation!(
        INFORMATION_SCHEMA,
        "keywords",
        "CREATE TABLE information_schema.KEYWORDS (WORD varchar(64), RESERVED int unsigned)",
        false,
        UNSUPPORTED
    ),
    relation!(
        INFORMATION_SCHEMA,
        "schema_privileges",
        r#"CREATE TABLE information_schema.SCHEMA_PRIVILEGES (
        GRANTEE varchar(292) NOT NULL DEFAULT '', TABLE_CATALOG varchar(512) NOT NULL DEFAULT '',
        TABLE_SCHEMA varchar(64) NOT NULL DEFAULT '', PRIVILEGE_TYPE varchar(64) NOT NULL DEFAULT '', IS_GRANTABLE varchar(3) NOT NULL DEFAULT '')"#,
        false,
        EMPTY
    ),
    relation!(
        INFORMATION_SCHEMA,
        "table_privileges",
        r#"CREATE TABLE information_schema.TABLE_PRIVILEGES (
        GRANTEE varchar(292) NOT NULL DEFAULT '', TABLE_CATALOG varchar(512) NOT NULL DEFAULT '', TABLE_SCHEMA varchar(64) NOT NULL DEFAULT '',
        TABLE_NAME varchar(64) NOT NULL DEFAULT '', PRIVILEGE_TYPE varchar(64) NOT NULL DEFAULT '', IS_GRANTABLE varchar(3) NOT NULL DEFAULT '')"#,
        false,
        EMPTY
    ),
    relation!(
        INFORMATION_SCHEMA,
        "column_privileges",
        r#"CREATE TABLE information_schema.COLUMN_PRIVILEGES (
        GRANTEE varchar(292) NOT NULL DEFAULT '', TABLE_CATALOG varchar(512) NOT NULL DEFAULT '', TABLE_SCHEMA varchar(64) NOT NULL DEFAULT '',
        TABLE_NAME varchar(64) NOT NULL DEFAULT '', COLUMN_NAME varchar(64) NOT NULL DEFAULT '', PRIVILEGE_TYPE varchar(64) NOT NULL DEFAULT '',
        IS_GRANTABLE varchar(3) NOT NULL DEFAULT '')"#,
        false,
        EMPTY
    ),
    relation!(
        INFORMATION_SCHEMA,
        "collations",
        r#"CREATE TABLE information_schema.COLLATIONS (
        COLLATION_NAME varchar(64) NOT NULL, CHARACTER_SET_NAME varchar(64) NOT NULL, ID bigint unsigned NOT NULL DEFAULT 0,
        IS_DEFAULT varchar(3) NOT NULL DEFAULT '', IS_COMPILED varchar(3) NOT NULL DEFAULT '', SORTLEN int unsigned NOT NULL,
        PAD_ATTRIBUTE varchar(10) NOT NULL)"#,
        false,
        EMPTY
    ),
    relation!(
        INFORMATION_SCHEMA,
        "table_constraints",
        r#"CREATE TABLE information_schema.TABLE_CONSTRAINTS (
        CONSTRAINT_CATALOG varchar(64), CONSTRAINT_SCHEMA varchar(64), CONSTRAINT_NAME varchar(64),
        TABLE_SCHEMA varchar(64), TABLE_NAME varchar(64), CONSTRAINT_TYPE varchar(64), ENFORCED varchar(3))"#,
        true,
        RowSource::InformationTableConstraints
    ),
    relation!(
        INFORMATION_SCHEMA,
        "events",
        r#"CREATE TABLE information_schema.EVENTS (
        EVENT_CATALOG varchar(64), EVENT_SCHEMA varchar(64), EVENT_NAME varchar(64) NOT NULL, DEFINER varchar(288) NOT NULL,
        TIME_ZONE varchar(64) NOT NULL, EVENT_BODY varchar(3) NOT NULL DEFAULT '', EVENT_DEFINITION longtext NOT NULL,
        EVENT_TYPE varchar(9) NOT NULL DEFAULT '', EXECUTE_AT datetime, INTERVAL_VALUE varchar(256), INTERVAL_FIELD varchar(64),
        SQL_MODE varchar(64) NOT NULL, STARTS datetime, ENDS datetime, STATUS varchar(21) NOT NULL DEFAULT '',
        ON_COMPLETION varchar(12) NOT NULL DEFAULT '', CREATED timestamp NOT NULL, LAST_ALTERED timestamp NOT NULL,
        LAST_EXECUTED datetime, EVENT_COMMENT varchar(2048) NOT NULL, ORIGINATOR int unsigned NOT NULL,
        CHARACTER_SET_CLIENT varchar(64) NOT NULL, COLLATION_CONNECTION varchar(64) NOT NULL, DATABASE_COLLATION varchar(64) NOT NULL)"#,
        false,
        EMPTY
    ),
    relation!(
        INFORMATION_SCHEMA,
        "files",
        r#"CREATE TABLE information_schema.FILES (
        FILE_ID bigint NOT NULL, FILE_NAME text NOT NULL, FILE_TYPE varchar(256), TABLESPACE_NAME varchar(268) NOT NULL,
        TABLE_CATALOG char(0) NOT NULL, TABLE_SCHEMA binary(0), TABLE_NAME binary(0), LOGFILE_GROUP_NAME varchar(256),
        LOGFILE_GROUP_NUMBER bigint, ENGINE varchar(64) NOT NULL, FULLTEXT_KEYS binary(0), DELETED_ROWS binary(0),
        UPDATE_COUNT binary(0), FREE_EXTENTS bigint, TOTAL_EXTENTS bigint, EXTENT_SIZE bigint, INITIAL_SIZE bigint,
        MAXIMUM_SIZE bigint, AUTOEXTEND_SIZE bigint, CREATION_TIME binary(0), LAST_UPDATE_TIME binary(0),
        LAST_ACCESS_TIME binary(0), RECOVER_TIME binary(0), TRANSACTION_COUNTER binary(0), VERSION bigint,
        ROW_FORMAT varchar(256), TABLE_ROWS binary(0), AVG_ROW_LENGTH binary(0), DATA_LENGTH binary(0),
        MAX_DATA_LENGTH binary(0), INDEX_LENGTH binary(0), DATA_FREE bigint, CREATE_TIME binary(0),
        UPDATE_TIME binary(0), CHECK_TIME binary(0), CHECKSUM binary(0), STATUS varchar(256), EXTRA varchar(256))"#,
        false,
        EMPTY
    ),
    relation!(
        MO_CATALOG,
        "mo_data_key",
        r#"CREATE TABLE mo_catalog.mo_data_key (
        account_id bigint unsigned, key_id varchar(36), encrypted_key varchar(128),
        create_time timestamp NOT NULL DEFAULT current_timestamp, update_time timestamp NOT NULL DEFAULT current_timestamp,
        PRIMARY KEY(account_id,key_id))"#,
        false,
        EMPTY
    ),
    relation!(
        MO_CATALOG,
        "mo_foreign_keys",
        r#"CREATE TABLE mo_catalog.mo_foreign_keys (
        constraint_name varchar(5000) NOT NULL, constraint_id bigint unsigned NOT NULL DEFAULT 0,
        db_name varchar(5000) NOT NULL, db_id bigint unsigned NOT NULL DEFAULT 0,
        table_name varchar(5000) NOT NULL, table_id bigint unsigned NOT NULL DEFAULT 0,
        column_name varchar(256) NOT NULL, column_id bigint unsigned NOT NULL DEFAULT 0,
        refer_db_name varchar(5000) NOT NULL, refer_db_id bigint unsigned NOT NULL DEFAULT 0,
        refer_table_name varchar(5000) NOT NULL, refer_table_id bigint unsigned NOT NULL DEFAULT 0,
        refer_column_name varchar(256) NOT NULL, refer_column_id bigint unsigned NOT NULL DEFAULT 0,
        on_delete varchar(128) NOT NULL, on_update varchar(128) NOT NULL,
        PRIMARY KEY(constraint_name,constraint_id,db_name,db_id,table_name,table_id,column_name,column_id,
            refer_db_name,refer_db_id,refer_table_name,refer_table_id,refer_column_name,refer_column_id))"#,
        false,
        RowSource::ForeignKeys
    ),
    relation!(
        MO_CATALOG,
        "mo_stages",
        r#"CREATE TABLE mo_catalog.mo_stages (
        stage_id int unsigned auto_increment, stage_name varchar(64), url text, stage_credentials text,
        stage_status varchar(64), created_time timestamp, comment text, PRIMARY KEY(stage_id), UNIQUE KEY(stage_name))"#,
        false,
        EMPTY
    ),
    relation!(
        MO_CATALOG,
        "mo_table_partitions",
        r#"CREATE TABLE mo_catalog.mo_table_partitions (
        table_id bigint unsigned NOT NULL, database_id bigint unsigned NOT NULL, number smallint unsigned NOT NULL,
        name varchar(64) NOT NULL, partition_type varchar(50) NOT NULL, partition_expression varchar(2048),
        description_utf8 text, comment varchar(2048) NOT NULL, options text, partition_table_name varchar(1024) NOT NULL,
        PRIMARY KEY(table_id,name))"#,
        false,
        EMPTY
    ),
];

pub(crate) const MO_CATALOG_TABLES: &[&str] = &[
    "mo_account",
    "mo_branch_metadata",
    "mo_ccpr_dbs",
    "mo_ccpr_log",
    "mo_ccpr_tables",
    "mo_cdc_task",
    "mo_cdc_watermark",
    "mo_columns",
    "mo_data_key",
    "mo_database",
    "mo_feature_limit",
    "mo_feature_registry",
    "mo_foreign_keys",
    "mo_index_update",
    "mo_indexes",
    "mo_iscp_log",
    "mo_merge_settings",
    "mo_mysql_compatibility_mode",
    "mo_partition_metadata",
    "mo_partition_tables",
    "mo_pitr",
    "mo_pubs",
    "mo_role",
    "mo_role_grant",
    "mo_role_privs",
    "mo_role_rule",
    "mo_shards",
    "mo_shards_metadata",
    "mo_snapshots",
    "mo_stages",
    "mo_stored_procedure",
    "mo_subs",
    "mo_table_partitions",
    "mo_table_stats_alpha",
    "mo_tables",
    "mo_upgrade",
    "mo_upgrade_tenant",
    "mo_user",
    "mo_user_defined_function",
    "mo_user_grant",
    "mo_version",
];

const INFORMATION_SCHEMA_TABLES: &[&str] = &[
    "character_sets",
    "collations",
    "column_privileges",
    "columns",
    "engines",
    "events",
    "files",
    "key_column_usage",
    "keywords",
    "parameters",
    "partitions",
    "processlist",
    "profiling",
    "referential_constraints",
    "routines",
    "schema_privileges",
    "schemata",
    "statistics",
    "table_constraints",
    "table_privileges",
    "tables",
    "triggers",
    "user_privileges",
    "views",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_has_pinned_mo_shape_and_bindable_schemas() {
        assert_eq!(MO_CATALOG_TABLES.len(), 41);
        assert_eq!(INFORMATION_SCHEMA_TABLES.len(), 24);
        assert_eq!(table_names(MYSQL_DATABASE).unwrap().len(), 6);
        let mut relation_ids = std::collections::BTreeSet::new();
        for relation in RELATIONS {
            let schema = relation_schema(relation)
                .unwrap_or_else(|error| panic!("{}: {error:?}", relation.qualified()));
            assert!(relation_ids.insert(schema.id.unwrap()));
            assert_eq!(
                schema.fields.len(),
                Parser::parse_sql(&MySqlDialect {}, relation.ddl)
                    .map(|statements| match &statements[0] {
                        Statement::CreateTable(create) => create.columns.len(),
                        _ => 0,
                    })
                    .unwrap()
            );
            assert_eq!(schema.view, relation.view);
        }
    }
}
