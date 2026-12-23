//! Read-only rendering of the subset of catalog facts represented by Schema.
use crate::schema::table_name;
use crate::storage::View;
use crate::types::*;
use sqlparser::ast::{Expr, Ident, ObjectName, ShowStatementFilter, Value};

pub(crate) fn show_names(
    names: Vec<String>,
    label: String,
    filter: Option<ShowStatementFilter>,
    context: crate::context::EvalContext<'_>,
    prepare: bool,
) -> Result<Reply> {
    let schema = Schema {
        id: None,
        database_id: None,
        primary_id: None,
        fields: vec![Field {
            origin_name: None,
            name: label.clone(),
            kind: Kind::Text,
            nullable: false,
            auto_increment: false,
            sequence_slot: None,
            default: None,
            on_update: None,
            float_display: None,
            comment: String::new(),
        }],
        primary: vec![],
        indexes: vec![],
        foreign_keys: vec![],
        sequence: None,
        created_time: None,
        comment: String::new(),
        view: false,
    };
    let selection = match filter {
        None => None,
        Some(ShowStatementFilter::Like(pattern)) => Some(Expr::Like {
            negated: false,
            any: false,
            expr: Box::new(Expr::Identifier(Ident::new(&label))),
            pattern: Box::new(Expr::Value(Value::SingleQuotedString(pattern))),
            escape_char: None,
        }),
        Some(ShowStatementFilter::Where(expr)) => Some(expr),
        _ => return Err(Error::unsupported("SHOW filter is not implemented")),
    };
    if let Some(expr) = &selection {
        crate::bind::validate_predicate(expr, Some(&schema))?;
    }
    let mut rows = Vec::new();
    if !prepare {
        for name in names {
            check_cancel(context.cancel)?;
            let row = vec![Cell::Text(name)];
            if let Some(expr) = &selection
                && crate::expr::truth(crate::expr::eval(expr, Some(&schema), &row, context)?)?
                    != Some(true)
            {
                continue;
            }
            rows.push(row);
        }
    }
    Ok(Reply {
        columns: vec![Column::new(label, &Kind::Text)],
        rows,
        ..Default::default()
    })
}

fn resolve(
    view: &View<'_>,
    name: &ObjectName,
    database: &str,
) -> Result<(String, Schema, Option<crate::storage::SystemTable>)> {
    let qualified = table_name(name, database)?;
    view.check_system_table_visibility(&qualified)?;
    let system = view.virtual_system_table(&qualified)?;
    let (database, table) = qualified.split_once('.').expect("validated table name");
    view.database_exists(database)?;
    Ok((table.into(), view.schema(&qualified)?, system))
}

fn description_columns(names: &[&str]) -> Vec<Column> {
    names
        .iter()
        .map(|name| Column {
            name: (*name).into(),
            kind: if *name == "Collation" {
                "catalog_collation"
            } else {
                "catalog"
            }
            .into(),
            dimension: None,
            length: None,
            scale: None,
            metadata: None,
            vector64: false,
        })
        .collect()
}

pub(crate) fn show_index(
    view: &View<'_>,
    name: &ObjectName,
    database: &str,
    prepare: bool,
) -> Result<Reply> {
    let (table, schema, _) = resolve(view, name, database)?;
    let columns = [
        ("Table", Kind::Varchar(65535)),
        ("Non_unique", Kind::Int),
        ("Key_name", Kind::Varchar(65535)),
        ("Seq_in_index", Kind::Uint32),
        ("Column_name", Kind::Varchar(65535)),
        ("Collation", Kind::Varchar(65535)),
        ("Cardinality", Kind::Int),
        ("Sub_part", Kind::Varchar(65535)),
        ("Packed", Kind::Varchar(65535)),
        ("Null", Kind::Varchar(65535)),
        ("Index_type", Kind::Varchar(65535)),
        ("Comment", Kind::Char(0)),
        ("Index_comment", Kind::Varchar(65535)),
        ("Index_params", Kind::Varchar(65535)),
        ("Visible", Kind::Varchar(65535)),
        ("Expression", Kind::Varchar(65535)),
    ]
    .into_iter()
    .map(|(name, kind)| Column::new(name.into(), &kind))
    .collect();
    let mut rows = Vec::new();
    if !prepare {
        let mut add = |index: &str,
                       unique: bool,
                       fields: &[usize],
                       algorithm: &str,
                       comment: &str,
                       params: &str,
                       prefixes: &[Option<u32>]| {
            for (position, &field) in fields.iter().enumerate() {
                let field = &schema.fields[field];
                let text = |value: &str| Cell::Text(value.into());
                rows.push(vec![
                    text(&table),
                    Cell::Int(i64::from(!unique)),
                    text(index),
                    Cell::Int((position + 1) as i64),
                    text(&field.name),
                    text("A"),
                    Cell::Int(0),
                    prefixes
                        .get(position)
                        .copied()
                        .flatten()
                        .map_or_else(|| text("NULL"), |length| text(&length.to_string())),
                    text("NULL"),
                    text(if field.nullable { "YES" } else { "" }),
                    text(algorithm),
                    text(""),
                    text(comment),
                    text(params),
                    text("YES"),
                    text(&field.name),
                ]);
            }
        };
        for index in &schema.indexes {
            add(
                &index.name,
                index.unique,
                &index.columns,
                if index.is_fulltext() {
                    "FULLTEXT"
                } else {
                    index.algorithm.sql_name()
                },
                &index.comment,
                &index.ivfflat_params(),
                &index.prefix_lengths,
            );
        }
        if !schema.primary.is_empty() {
            add("PRIMARY", true, &schema.primary, "", "", "", &[]);
        }
    }
    Ok(Reply {
        columns,
        rows,
        ..Default::default()
    })
}

pub(crate) fn type_name(field: &Field, show_create: bool) -> String {
    let kind = &field.kind;
    let name = match (kind, show_create) {
        (Kind::Binary, _) => "binary".into(),
        (Kind::FixedBinary(n), true) => format!("binary({n})"),
        (Kind::Varbinary(n), true) => format!("varbinary({n})"),
        (Kind::Blob, true) => "blob".into(),
        (Kind::FixedBinary(n), false) => format!("BINARY({n})"),
        (Kind::Varbinary(n), false) => format!("VARBINARY({n})"),
        (Kind::Blob, false) => "BLOB(0)".into(),
        (Kind::Bool, true) => "bool".into(),
        (Kind::Bool, false) => "BOOL(0)".into(),
        (Kind::Int, true) => "bigint".into(),
        (Kind::Uint64, true) => "bigint unsigned".into(),
        (Kind::Int32 | Kind::Int24, true) => "int".into(),
        (Kind::Uint32 | Kind::Uint24, true) => "int unsigned".into(),
        (Kind::Int8, true) => "tinyint".into(),
        (Kind::Uint8, true) => "tinyint unsigned".into(),
        (Kind::Int16, true) => "smallint".into(),
        (Kind::Uint16, true) => "smallint unsigned".into(),
        (Kind::Float, true) => "double".into(),
        (Kind::Float32, true) => "float".into(),
        (Kind::Decimal(p, s), true) => format!("decimal({p},{s})"),
        (Kind::Date, true) => "date".into(),
        (Kind::Json, true) => "json".into(),
        (Kind::DateTime(0), true) => "datetime".into(),
        (Kind::DateTime(scale), true) => format!("datetime({scale})"),
        (Kind::Timestamp(0), true) => "timestamp".into(),
        (Kind::Timestamp(scale), true) => format!("timestamp({scale})"),
        (Kind::Time(0), true) => "time".into(),
        (Kind::Time(scale), true) => format!("time({scale})"),
        (Kind::Text, true) => "text".into(),
        (Kind::Char(n), true) => format!("char({n})"),
        (Kind::Varchar(n), true) => format!("varchar({n})"),
        (Kind::Vector(n), true) => format!("vecf32({n})"),
        (Kind::Vector64(n), true) => format!("vecf64({n})"),
        (Kind::Int, false) => "BIGINT(64)".into(),
        (Kind::Uint64, false) => "BIGINT UNSIGNED(64)".into(),
        (Kind::Int32, false) => "INT(32)".into(),
        (Kind::Uint32, false) => "INT UNSIGNED(32)".into(),
        (Kind::Int24, false) => "INT(24)".into(),
        (Kind::Uint24, false) => "INT UNSIGNED(24)".into(),
        (Kind::Int8, false) => "TINYINT(8)".into(),
        (Kind::Uint8, false) => "TINYINT UNSIGNED(8)".into(),
        (Kind::Int16, false) => "SMALLINT(16)".into(),
        (Kind::Uint16, false) => "SMALLINT UNSIGNED(16)".into(),
        (Kind::Float, false) => "DOUBLE(0)".into(),
        (Kind::Float32, false) => "FLOAT(0)".into(),
        (Kind::Decimal(p, s), false) => format!("DECIMAL({p},{s})"),
        (Kind::Date, false) => "DATE(0)".into(),
        (Kind::Json, false) => "JSON(0)".into(),
        (Kind::DateTime(scale), false) => format!("DATETIME({scale})"),
        (Kind::Timestamp(scale), false) => format!("TIMESTAMP({scale})"),
        (Kind::Time(scale), false) => format!("TIME({scale})"),
        (Kind::Text, false) => "TEXT(0)".into(),
        (Kind::Char(n), false) => format!("CHAR({n})"),
        (Kind::Varchar(n), false) => format!("VARCHAR({n})"),
        (Kind::Vector(n), false) => format!("VECF32({n})"),
        (Kind::Vector64(n), false) => format!("VECF64({n})"),
    };
    if let Some(display) = field.float_display {
        let base = if *kind == Kind::Float32 {
            if show_create { "float" } else { "FLOAT" }
        } else if show_create {
            "double"
        } else {
            "DOUBLE"
        };
        if show_create {
            if display.precision > 0
                && let Some(scale) = display.scale
            {
                return format!("{base}({},{scale})", display.precision);
            }
        } else if let Some(scale) = display.scale {
            return format!("{base}({},{scale})", display.precision);
        } else {
            return format!("{base}({})", display.precision);
        }
    }
    name
}

pub(crate) fn describe(
    view: &View<'_>,
    name: &ObjectName,
    database: &str,
    full: bool,
    prepare: bool,
) -> Result<Reply> {
    let (_, schema, system) = resolve(view, name, database)?;
    if let Some(system) = system {
        system.check_complete_column_support()?;
    }
    let display_names = system
        .map(|table| {
            (0..schema.fields.len())
                .map(|index| crate::system_relations::display_column_name(table, index))
                .collect::<Result<Vec<_>>>()
        })
        .transpose()?
        .unwrap_or_default();
    let mut names = vec!["Field", "Type"];
    if full {
        names.push("Collation");
    }
    names.extend(["Null", "Key", "Default", "Extra"]);
    if full {
        names.push("Privileges");
    }
    names.push("Comment");
    let rows = if prepare {
        vec![]
    } else {
        schema
            .fields
            .iter()
            .enumerate()
            .map(|(index, field)| {
                let name = display_names
                    .get(index)
                    .and_then(Clone::clone)
                    .or_else(|| field.origin_name.clone())
                    .unwrap_or_else(|| field.name.clone());
                let displayed_type = system
                    .and_then(|table| crate::system_relations::describe_type(table, field))
                    .unwrap_or_else(|| type_name(field, false));
                let mut row = vec![Cell::Text(name), Cell::Text(displayed_type)];
                if full {
                    row.push(Cell::Null);
                }
                row.extend([
                    Cell::Text(
                        if field.nullable && !field.auto_increment {
                            "YES"
                        } else {
                            "NO"
                        }
                        .into(),
                    ),
                    Cell::Text(
                        if schema.primary.contains(&index) {
                            "PRI"
                        } else if schema
                            .indexes
                            .iter()
                            .any(|i| i.unique && i.columns.as_slice() == [index])
                        {
                            "UNI"
                        } else if schema
                            .indexes
                            .iter()
                            .any(|i| i.columns.first() == Some(&index))
                        {
                            "MUL"
                        } else {
                            ""
                        }
                        .into(),
                    ),
                    field.default.as_ref().map_or(Cell::Null, |default| {
                        Cell::Text(system.map_or_else(
                            || default.display.clone(),
                            |table| crate::system_relations::default_display(table, default),
                        ))
                    }),
                    Cell::Text(if field.auto_increment {
                        "auto_increment".into()
                    } else if let Some(on_update) = &field.on_update {
                        format!("on update {}", on_update.sql)
                    } else {
                        String::new()
                    }),
                ]);
                if full {
                    row.push(Cell::Text("select,insert,update,references".into()));
                }
                row.push(Cell::Text(field.comment.clone()));
                row
            })
            .collect()
    };
    Ok(Reply {
        columns: description_columns(&names),
        rows,
        ..Default::default()
    })
}

fn comment_sql(comment: &str) -> String {
    if comment.is_empty() {
        String::new()
    } else {
        format!(
            " COMMENT '{}'",
            comment.replace('\\', "\\\\").replace('\'', "''")
        )
    }
}

pub(crate) fn create_table_sql(table: &str, schema: &Schema, temporary: bool) -> String {
    let mut definitions = schema
        .fields
        .iter()
        .map(|field| {
            let mut definition = format!("  `{}` {}", field.name, type_name(field, true));
            if field.auto_increment {
                definition.push_str(" NOT NULL AUTO_INCREMENT");
            } else {
                if !field.nullable {
                    definition.push_str(" NOT NULL");
                }
                if let Some(default) = &field.default {
                    definition.push_str(" DEFAULT ");
                    if default.sql == "current_timestamp" {
                        definition.push_str(&default.display);
                    } else {
                        definition.push_str(&default.sql);
                    }
                } else if field.nullable {
                    if matches!(field.kind, Kind::Timestamp(_)) {
                        definition.push_str(" NULL");
                    }
                    definition.push_str(" DEFAULT NULL");
                }
                if let Some(on_update) = &field.on_update {
                    definition.push_str(" ON UPDATE ");
                    definition.push_str(&on_update.sql);
                }
            }
            definition.push_str(&comment_sql(&field.comment));
            definition
        })
        .collect::<Vec<_>>();
    if !schema.primary.is_empty() {
        let columns = schema
            .primary
            .iter()
            .map(|&index| format!("`{}`", schema.fields[index].name))
            .collect::<Vec<_>>()
            .join(",");
        definitions.push(format!("  PRIMARY KEY ({columns})"));
    }
    for index in &schema.indexes {
        let columns = index
            .columns
            .iter()
            .enumerate()
            .map(|(position, &i)| {
                let mut column = format!("`{}`", schema.fields[i].name);
                if let Some(length) = index.prefix_lengths.get(position).copied().flatten() {
                    column.push_str(&format!("({length})"));
                }
                column
            })
            .collect::<Vec<_>>()
            .join(",");
        if index.is_fulltext() {
            let name = if index.generated {
                " ".to_string()
            } else {
                format!(" `{}`", index.name)
            };
            let parser = if index.parser.is_empty() {
                String::new()
            } else {
                format!(" WITH PARSER {}", index.parser)
            };
            definitions.push(format!(
                " FULLTEXT{name}({columns}){parser}{}",
                comment_sql(&index.comment)
            ));
            continue;
        }
        if index.is_ivfflat() {
            definitions.push(format!(
                "  KEY `{}` USING ivfflat ({columns}) lists = {}  op_type '{}'{}",
                index.name,
                index.lists,
                index.op_type,
                comment_sql(&index.comment)
            ));
            continue;
        }
        let using = if index.algorithm.sql_name().is_empty() {
            String::new()
        } else {
            format!(" USING {}", index.algorithm.sql_name())
        };
        definitions.push(format!(
            "  {}KEY `{}`{using} ({columns}){}",
            if index.unique { "UNIQUE " } else { "" },
            index.name,
            comment_sql(&index.comment)
        ));
    }
    for foreign_key in &schema.foreign_keys {
        let columns = foreign_key
            .columns
            .iter()
            .map(|&index| format!("`{}`", schema.fields[index].name))
            .collect::<Vec<_>>()
            .join(",");
        let referenced = foreign_key
            .referred_columns
            .iter()
            .map(|column| format!("`{column}`"))
            .collect::<Vec<_>>()
            .join(",");
        let parent = foreign_key
            .foreign_table
            .rsplit('.')
            .next()
            .unwrap_or(&foreign_key.foreign_table);
        definitions.push(format!(
            "  CONSTRAINT `{}` FOREIGN KEY ({columns}) REFERENCES `{parent}` ({referenced}) ON DELETE {} ON UPDATE {}",
            foreign_key.name, foreign_key.on_delete, foreign_key.on_update
        ));
    }
    let mut sql = format!(
        "CREATE {}TABLE `{table}` (\n{}\n)",
        if temporary { "TEMPORARY " } else { "" },
        definitions.join(",\n")
    );
    if !schema.comment.is_empty() {
        sql.push_str(" COMMENT='");
        sql.push_str(&schema.comment.replace('\\', "\\\\").replace('\'', "''"));
        sql.push('\'');
    }
    sql
}

pub(crate) fn show_create(
    view: &View<'_>,
    name: &ObjectName,
    database: &str,
    snapshot: Option<&str>,
    prepare: bool,
) -> Result<Reply> {
    let (table, schema) = if let Some(snapshot) = snapshot {
        let relation = table_name(name, database)?;
        view.check_tenant()?;
        view.check_system_table_visibility(&relation)?;
        let source = crate::snapshots::v2::lookup_relation(
            view,
            view.tenant(),
            view.tenant() == 0,
            snapshot,
            &relation,
        )?
        .ok_or_else(|| Error::unsupported("SHOW CREATE on legacy snapshots is not implemented"))?;
        (source.table, source.schema)
    } else {
        let (table, schema, system) = resolve(view, name, database)?;
        if system.is_some() {
            return Err(Error::unsupported(
                "SHOW CREATE for virtual system relations is not implemented",
            ));
        }
        (table, schema)
    };
    if schema.view {
        return Err(Error::unsupported(
            "SHOW CREATE TABLE for views is not implemented",
        ));
    }
    let rows = if prepare {
        vec![]
    } else {
        let temporary =
            snapshot.is_none() && view.temporary(&table_name(name, database)?)?.is_some();
        let ddl = create_table_sql(&table, &schema, temporary);
        vec![vec![Cell::Text(table), Cell::Text(ddl)]]
    };
    Ok(Reply {
        columns: ["Table", "Create Table"]
            .into_iter()
            .map(|name| Column::new(name.into(), &Kind::Varchar(65535)))
            .collect(),
        rows,
        ..Default::default()
    })
}
