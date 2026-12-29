use crate::types::*;
use sqlparser::ast::*;
use sqlparser::keywords::Keyword;
use sqlparser::tokenizer::{Token, Word};
use std::collections::HashSet;

// sqlparser 0.53 represents MATCH columns as Ident rather than ObjectName.
// The marker survives the existing SQL shape round-trip; public input using it
// directly in MATCH is rejected before normalization.
const FULLTEXT_QUALIFIED_COLUMN: &str = "__mors_fulltext_qualified_v1:";

pub(crate) fn fulltext_qualified_column(qualifier: &str, column: &str) -> Ident {
    Ident::with_quote(
        '`',
        format!(
            "{FULLTEXT_QUALIFIED_COLUMN}{}",
            serde_json::to_string(&(qualifier, column)).expect("identifier serialization")
        ),
    )
}

pub(crate) fn fulltext_column_parts(column: &Ident) -> Option<(String, String)> {
    (column.quote_style == Some('`')).then_some(())?;
    serde_json::from_str(column.value.strip_prefix(FULLTEXT_QUALIFIED_COLUMN)?).ok()
}

pub(crate) fn fulltext_internal_column_name(name: &str) -> bool {
    name.starts_with(FULLTEXT_QUALIFIED_COLUMN)
}

pub(crate) fn relation_error(name: &str, error: Error) -> Error {
    match error.code {
        1049 => {
            let database = name.split_once('.').map_or("", |(database, _)| database);
            Error::new(
                error.code,
                error.state,
                format!("Unknown database {database}"),
            )
        }
        1146 => {
            let table = name.rsplit_once('.').map_or(name, |(_, table)| table);
            Error::new(
                error.code,
                error.state,
                format!("SQL parser error: table \"{table}\" does not exist"),
            )
        }
        _ => error,
    }
}

pub(crate) fn ident(name: &str) -> Result<String> {
    if name.is_empty()
        || name.chars().count() > 64
        || !name.chars().all(|c| {
            use unicode_general_category::{GeneralCategory::*, get_general_category};
            c == '_'
                || c == '-'
                || matches!(
                    get_general_category(c),
                    UppercaseLetter
                        | LowercaseLetter
                        | TitlecaseLetter
                        | ModifierLetter
                        | OtherLetter
                        | NonspacingMark
                        | SpacingMark
                        | EnclosingMark
                        | DecimalNumber
                        | LetterNumber
                        | OtherNumber
                )
        })
    {
        return Err(Error::unsupported(
            "identifiers must contain 1..64 Unicode letters, numbers, marks, underscores or hyphens",
        ));
    }
    Ok(fold_name(name))
}

pub(crate) fn column_ident(name: &Ident) -> Result<String> {
    if name.quote_style.is_none() {
        return ident(&name.value);
    }
    if name.value.is_empty() || name.value.chars().count() > 64 || name.value.contains('\0') {
        return Err(Error::unsupported(
            "quoted column identifiers must contain 1..64 characters",
        ));
    }
    Ok(fold_name(&name.value))
}

// Go strings.ToLower uses simple, context-free mappings. Keep directory keys
// stable with the same pinned Unicode 15 data already used for user names.
fn lower_name_char(c: char) -> char {
    char::from_u32(unicode_case_mapping::to_lowercase(c)[0])
        .filter(|mapped| *mapped != '\0')
        .unwrap_or(c)
}

pub(crate) fn fold_name(name: &str) -> String {
    name.chars().map(lower_name_char).collect()
}

pub(crate) fn name_eq(left: &str, right: &str) -> bool {
    if left.is_ascii() && right.is_ascii() {
        return left.eq_ignore_ascii_case(right);
    }
    left.chars()
        .map(lower_name_char)
        .eq(right.chars().map(lower_name_char))
}

// Text storage is UTF-8 and comparison is bytewise. The pinned MO charset
// cases use these two collations with that same behavior; other declarations
// stay explicit errors until their semantics are implemented.
fn validate_charset_name(name: &str) -> Result<()> {
    if name.eq_ignore_ascii_case("utf8mb4") || name.eq_ignore_ascii_case("utf8") {
        Ok(())
    } else {
        Err(Error::unsupported(format!(
            "character set {name} is not implemented"
        )))
    }
}

fn validate_collation_name(name: &str) -> Result<()> {
    if matches!(
        name.to_ascii_lowercase().as_str(),
        "utf8mb4_bin" | "utf8mb4_general_ci"
    ) {
        Ok(())
    } else {
        Err(Error::unsupported(format!(
            "collation {name} is not implemented"
        )))
    }
}

pub(crate) fn validate_collation(name: &ObjectName) -> Result<()> {
    if name.0.len() != 1 {
        return Err(Error::unsupported("qualified collation is not implemented"));
    }
    validate_collation_name(&name.0[0].value)
}

pub(crate) const SNAPSHOT_RELATION_PREFIX: &str = "\u{1}";

pub(crate) fn table_name(name: &ObjectName, database: &str) -> Result<String> {
    // Only the statement binder can generate a location-free identifier in
    // this namespace. Identifiers parsed from SQL have source locations.
    if let [binding, table] = name.0.as_slice()
        && binding.span == sqlparser::tokenizer::Span::empty()
        && binding.value.starts_with(SNAPSHOT_RELATION_PREFIX)
    {
        return Ok(format!("{}.{}", binding.value, ident(&table.value)?));
    }
    let parts = name
        .0
        .iter()
        .map(|i| ident(&i.value))
        .collect::<Result<Vec<_>>>()?;
    match parts.as_slice() {
        [_] if database.is_empty() => Err(Error::new(1046, "3D000", "No database selected")),
        [table] => Ok(format!("{database}.{table}")),
        [db, table] => Ok(format!("{db}.{table}")),
        _ => Err(Error::unsupported("expected database.table or table")),
    }
}
// Shared by column definitions and CAST; unsupported types stay explicit errors.
pub(crate) fn vector_kind(data_type: &DataType) -> Result<Kind> {
    if let DataType::Custom(name, sizes) = data_type
        && name.0.len() == 1
        && sizes.len() == 1
    {
        let name = name.0[0].value.to_ascii_lowercase();
        if name == "vecf32" || name == "vecf64" {
            let size = sizes[0]
                .parse::<usize>()
                .map_err(|_| bad("invalid vector dimension"))?;
            if !(1..=65535).contains(&size) {
                let reason = if size == 0 {
                    "typeLen cannot be less than 1"
                } else {
                    "typeLen is over the MaxVectorLen : 65535"
                };
                return Err(Error::new(
                    1690,
                    "22001",
                    format!("data out of range: data type {name},  {reason}"),
                ));
            }
            if size > crate::vector::MAX_DIMENSION {
                return Err(Error::unsupported("vector dimension must be 1..4096"));
            }
            return Ok(if name == "vecf32" {
                Kind::Vector(size)
            } else {
                Kind::Vector64(size)
            });
        }
    }
    Err(Error::unsupported(format!(
        "type {data_type} is not implemented"
    )))
}
fn float_declaration(data_type: &DataType) -> Result<Option<(Kind, Option<FloatDisplay>)>> {
    let (name, precision, scale) = match data_type {
        DataType::Double | DataType::DoublePrecision | DataType::Real => {
            return Ok(Some((Kind::Float, None)));
        }
        DataType::Float(None) => return Ok(Some((Kind::Float32, None))),
        DataType::Float(Some(precision)) => ("float", *precision, None),
        DataType::Custom(name, sizes)
            if name.0.len() == 1
                && name.0[0].quote_style.is_none()
                && matches!(
                    name.0[0].value.to_ascii_lowercase().as_str(),
                    "float" | "double" | "real"
                )
                && (1..=2).contains(&sizes.len()) =>
        {
            let precision = sizes[0]
                .parse::<u64>()
                .map_err(|_| bad("invalid floating display width"))?;
            let scale = sizes
                .get(1)
                .map(|value| {
                    value
                        .parse::<u64>()
                        .map_err(|_| bad("invalid floating display scale"))
                })
                .transpose()?;
            (
                if name.0[0].value.eq_ignore_ascii_case("float") {
                    "float"
                } else {
                    "double"
                },
                precision,
                scale,
            )
        }
        _ => return Ok(None),
    };
    if precision > 255 {
        return Err(bad(format!(
            "Display width for {name} out of range (max = 255)"
        )));
    }
    if scale.is_some_and(|scale| scale > 30) {
        return Err(bad(format!(
            "Display scale for {name} out of range (max = 30)"
        )));
    }
    if scale.is_some_and(|scale| scale > precision) {
        return Err(bad(
            "For float(M,D), double(M,D) or decimal(M,D), M must be >= D (column 'a'))",
        ));
    }
    let kind = if name == "float" && precision < 24 {
        Kind::Float32
    } else {
        Kind::Float
    };
    let display = (precision != 0 || scale.is_some()).then_some(FloatDisplay {
        precision: precision as usize,
        scale: scale.map(|scale| scale as usize),
    });
    Ok(Some((kind, display)))
}

fn apply_index_algorithm(options: &mut IndexOptions, algorithm: &str) -> Result<()> {
    if algorithm.eq_ignore_ascii_case("btree") {
        options.algorithm = "btree".into();
    } else if algorithm.eq_ignore_ascii_case("ivfflat") {
        options.algorithm = "ivfflat".into();
    } else {
        return Err(Error::unsupported(format!(
            "index algorithm {algorithm} is not implemented"
        )));
    }
    Ok(())
}

pub(crate) const IVFFLAT_OP_TYPES: [&str; 5] = [
    "vector_l2_ops",
    "vector_l2sq_ops",
    "vector_ip_ops",
    "vector_cosine_ops",
    "vector_l1_ops",
];

pub(crate) fn bind_index_options(
    algorithm: Option<&str>,
    native: &[IndexOption],
    extracted: Option<&IndexOptions>,
) -> Result<IndexOptions> {
    let mut options = extracted.cloned().unwrap_or_default();
    if options.fulltext || !options.parser.is_empty() {
        return Err(Error::unsupported(
            "FULLTEXT options require a FULLTEXT index",
        ));
    }
    if !options.algorithm.is_empty() {
        let extracted_algorithm = options.algorithm.clone();
        apply_index_algorithm(&mut options, &extracted_algorithm)?;
    }
    if let Some(algorithm) = algorithm {
        apply_index_algorithm(&mut options, algorithm)?;
    }
    for option in native {
        match option {
            IndexOption::Using(algorithm) => {
                apply_index_algorithm(&mut options, &algorithm.to_string())?;
            }
            IndexOption::Comment(comment) => options.comment.clone_from(comment),
        }
    }
    if options.comment.chars().count() > 2048 {
        return Err(Error::new(
            20301,
            "HY000",
            "invalid input: comment for index is too long",
        ));
    }
    if options.algorithm == "ivfflat" {
        let lists = options.lists.as_deref().unwrap_or("1");
        let lists = lists.parse::<u32>().ok().filter(|lists| *lists > 0);
        let Some(lists) = lists else {
            return Err(Error::new(
                20301,
                "HY000",
                "invalid input: lists must be an integer greater than 0",
            ));
        };
        options.lists = Some(lists.to_string());
        if options.op_type.is_empty() {
            options.op_type = "vector_l2_ops".into();
        } else {
            options.op_type = options.op_type.to_ascii_lowercase();
        }
        if !IVFFLAT_OP_TYPES.contains(&options.op_type.as_str()) {
            return Err(Error::new(
                20101,
                "HY000",
                format!("internal error: invalid op_type: '{}'", options.op_type),
            ));
        }
    } else if options.lists.is_some() || !options.op_type.is_empty() {
        return Err(Error::unsupported(
            "IVFFLAT options require an IVFFLAT index",
        ));
    }
    Ok(options)
}

pub(crate) fn bind_fulltext_options(extracted: &IndexOptions) -> Result<IndexOptions> {
    if !extracted.fulltext
        || !extracted.algorithm.is_empty()
        || extracted.lists.is_some()
        || !extracted.op_type.is_empty()
        || !extracted.prefix_lengths.is_empty()
    {
        return Err(Error::unsupported(
            "FULLTEXT index options are not implemented",
        ));
    }
    let mut options = extracted.clone();
    options.algorithm = "fulltext".into();
    options.parser = options.parser.to_ascii_lowercase();
    if !matches!(
        options.parser.as_str(),
        "" | "default" | "ngram" | "json" | "json_value"
    ) {
        return Err(Error::unsupported(format!(
            "Fulltext parser {} not supported",
            options.parser
        )));
    }
    if options.comment.chars().count() > 2048 {
        return Err(Error::new(
            20301,
            "HY000",
            "invalid input: comment for index is too long",
        ));
    }
    Ok(options)
}

fn column_charset_pair(option: &ColumnOption) -> Option<(&Word, &Word)> {
    let ColumnOption::DialectSpecific(tokens) = option else {
        return None;
    };
    match tokens.as_slice() {
        [
            Token::Word(character),
            Token::Word(set),
            Token::Word(charset),
            Token::Word(collate),
            Token::Word(collation),
        ] if character.keyword == Keyword::CHARACTER
            && set.keyword == Keyword::SET
            && collate.keyword == Keyword::COLLATE =>
        {
            Some((charset, collation))
        }
        _ => None,
    }
}

pub(crate) fn schema(
    create: &CreateTable,
    validate_default_values: bool,
    extracted_index_options: &[IndexOptions],
) -> Result<Schema> {
    if let Some(name) = &create.default_charset {
        validate_charset_name(name)?;
    }
    // MO accepts the legacy binary declaration on tables without changing
    // text encoding or comparison. Expression COLLATE binds independently.
    if let Some(name) = &create.collation
        && !name.eq_ignore_ascii_case("utf8_bin")
    {
        validate_collation_name(name)?;
    }
    if (create.columns.is_empty()
        && create.query.is_none()
        && create.like.is_none()
        && create.clone.is_none())
        || create.columns.len() > 64
    {
        return Err(Error::unsupported("table requires 1..64 columns"));
    }
    let mut fields = Vec::new();
    let mut primary = Vec::new();
    let mut names = HashSet::new();
    let mut index_specs = Vec::new();
    let mut extracted_index = 0;
    for (index, column) in create.columns.iter().enumerate() {
        let name = column_ident(&column.name)?;
        if !names.insert(name.clone()) {
            return Err(Error::new(1060, "42S21", "duplicate column"));
        }
        if column.collation.is_some() {
            return Err(Error::unsupported("column collation is not implemented"));
        }
        let float = float_declaration(&column.data_type)?;
        let kind = if let Some((kind, _)) = &float {
            kind.clone()
        } else {
            match &column.data_type {
                DataType::Bool | DataType::Boolean => Kind::Bool,
                DataType::BigInt(width) if valid_integer_width(*width) => Kind::Int,
                DataType::UnsignedBigInt(width) if valid_integer_width(*width) => Kind::Uint64,
                DataType::Int(width) | DataType::Integer(width) if valid_integer_width(*width) => {
                    Kind::Int32
                }
                DataType::UnsignedInt(width) | DataType::UnsignedInteger(width)
                    if valid_integer_width(*width) =>
                {
                    Kind::Uint32
                }
                DataType::MediumInt(width) if valid_integer_width(*width) => Kind::Int24,
                DataType::UnsignedMediumInt(width) if valid_integer_width(*width) => Kind::Uint24,
                DataType::TinyInt(width) if valid_integer_width(*width) => Kind::Int8,
                DataType::UnsignedTinyInt(width) if valid_integer_width(*width) => Kind::Uint8,
                DataType::SmallInt(width) if valid_integer_width(*width) => Kind::Int16,
                DataType::UnsignedSmallInt(width) if valid_integer_width(*width) => Kind::Uint16,
                DataType::Decimal(_) | DataType::Numeric(_) | DataType::Dec(_) => {
                    crate::decimal::target(&column.data_type)?.unwrap()
                }
                DataType::Date => Kind::Date,
                DataType::JSON => Kind::Json,
                DataType::Datetime(scale) => Kind::DateTime(crate::datetime::precision(*scale)?),
                DataType::Time(scale, TimezoneInfo::None) => {
                    Kind::Time(crate::time::precision(*scale)?)
                }
                DataType::Timestamp(scale, TimezoneInfo::None) => {
                    Kind::Timestamp(crate::datetime::precision(*scale)?)
                }
                // MO normalizes every TEXT spelling to the same internal type.
                DataType::Text | DataType::TinyText | DataType::MediumText | DataType::LongText => {
                    Kind::Text
                }
                DataType::Char(length) => {
                    let length = match length {
                        None => 1,
                        Some(CharacterLength::IntegerLength { length, unit: None }) => *length,
                        _ => {
                            return Err(Error::unsupported(
                                "CHAR length units/MAX are not implemented",
                            ));
                        }
                    };
                    if length > 255 {
                        return Err(Error::new(
                            1690,
                            "22001",
                            "data out of range: data type char,  typeLen is over the MaxCharLen: 255",
                        ));
                    }
                    Kind::Char(length as usize)
                }
                DataType::Varchar(length) => {
                    let length = match length {
                        None => 65535,
                        Some(CharacterLength::IntegerLength { length, unit: None }) => *length,
                        _ => {
                            return Err(Error::unsupported(
                                "VARCHAR length units/MAX are not implemented",
                            ));
                        }
                    };
                    if !(1..=65535).contains(&length) {
                        return Err(Error::unsupported("VARCHAR length must be 1..65535"));
                    }
                    Kind::Varchar(length as usize)
                }
                _ => match crate::string_cast::target(&column.data_type, false)? {
                    Some(kind) => kind,
                    None => vector_kind(&column.data_type)?,
                },
            }
        };
        let mut nullable = true;
        let mut auto_increment = false;
        let mut default_expr = None;
        let mut on_update_expr = None;
        let mut comment = String::new();
        for (position, option) in column.options.iter().enumerate() {
            if option.name.is_some() {
                return Err(Error::unsupported(
                    "named column constraints are not implemented",
                ));
            }
            if let Some((charset, collation)) = column_charset_pair(&option.option) {
                if position != 0
                    || !matches!(kind, Kind::Char(_) | Kind::Varchar(_) | Kind::Text)
                    || charset.quote_style.is_some()
                    || collation.quote_style.is_some()
                    || !matches!(
                        (
                            charset.value.to_ascii_lowercase().as_str(),
                            collation.value.to_ascii_lowercase().as_str(),
                        ),
                        ("ascii", "ascii_bin") | ("utf8", "utf8_bin") | ("utf8mb4", "utf8mb4_bin")
                    )
                {
                    return Err(Error::unsupported(
                        "unsupported column character set and collation pair",
                    ));
                }
                continue;
            }
            match &option.option {
                ColumnOption::DialectSpecific(tokens)
                    if tokens.len() == 1
                        && tokens[0].to_string().eq_ignore_ascii_case("AUTO_INCREMENT") =>
                {
                    if auto_increment || !kind.is_integer() {
                        return Err(Error::unsupported("AUTO_INCREMENT requires an integer"));
                    }
                    auto_increment = true;
                }
                ColumnOption::Null => {}
                ColumnOption::Comment(value) => {
                    if value.chars().count() > 1024 {
                        return Err(Error::new(
                            20301,
                            "HY000",
                            format!(
                                "invalid input: comment for column '{}' is too long",
                                column.name.value
                            ),
                        ));
                    }
                    comment.clone_from(value);
                }
                ColumnOption::Default(expr) => {
                    if !literal_default_shape(expr) {
                        return Err(Error::unsupported(
                            "column default expression is not implemented",
                        ));
                    }
                    if default_expr.is_none() {
                        default_expr = Some(expr);
                    }
                }
                ColumnOption::OnUpdate(expr) => {
                    if on_update_expr.is_none() {
                        on_update_expr = Some(expr);
                    }
                }
                ColumnOption::NotNull => nullable = false,
                ColumnOption::Unique {
                    is_primary: true,
                    characteristics: None,
                } => {
                    validate_primary_column(&kind, &column.name.value, true)?;
                    if !primary.is_empty() {
                        return Err(multiple_primary());
                    }
                    primary.push(index);
                    nullable = false;
                }
                ColumnOption::Unique {
                    is_primary: false,
                    characteristics: None,
                } => index_specs.push((None, vec![name.clone()], true, IndexOptions::default())),
                _ => return Err(Error::unsupported("column option is not implemented")),
            }
        }
        let mut field = Field {
            origin_name: (name != column.name.value).then(|| column.name.value.clone()),
            name,
            kind,
            nullable,
            auto_increment,
            float_display: float.and_then(|(_, display)| display),
            sequence_slot: None,
            default: None,
            on_update: None,
            comment,
        };
        if let Some(expr) = default_expr {
            field.default = literal_default(expr, &field, validate_default_values)?;
            if field.auto_increment && field.default.is_some() {
                return Err(Error::unsupported(
                    "AUTO_INCREMENT with a default is not implemented",
                ));
            }
        }
        if let Some(expr) = on_update_expr {
            let Some((sql, scale)) = current_timestamp_expression(expr)? else {
                return Err(Error::new(
                    1294,
                    "HY000",
                    format!("Invalid ON UPDATE clause for '{}' column", field.name),
                ));
            };
            if !matches!(field.kind, Kind::Timestamp(_) | Kind::DateTime(_)) {
                return Err(Error::new(
                    1294,
                    "HY000",
                    format!("Invalid ON UPDATE clause for '{}' column", field.name),
                ));
            }
            field.on_update = Some(ColumnOnUpdate { sql, scale });
        }
        fields.push(field);
    }
    for constraint in &create.constraints {
        if let TableConstraint::PrimaryKey {
            columns,
            index_type,
            index_options,
            characteristics,
            ..
        } = constraint
        {
            if index_type.is_some() || !index_options.is_empty() || characteristics.is_some() {
                return Err(Error::unsupported(
                    "primary key index options are not implemented",
                ));
            }
            if !primary.is_empty() {
                return Err(multiple_primary());
            }
            primary = primary_columns(
                &fields,
                &columns.iter().map(|c| c.value.clone()).collect::<Vec<_>>(),
            )?;
            for &index in &primary {
                fields[index].nullable = false;
            }
        } else if let TableConstraint::Unique {
            index_name,
            index_type,
            columns,
            index_options,
            characteristics: None,
            nulls_distinct: NullsDistinctOption::None,
            ..
        } = constraint
        {
            let extracted = extracted_index_options
                .get(extracted_index)
                .ok_or_else(|| bad("index option binding does not match table constraints"))?;
            extracted_index += 1;
            let algorithm = index_type.as_ref().map(ToString::to_string);
            let options = bind_index_options(algorithm.as_deref(), index_options, Some(extracted))?;
            index_specs.push((
                index_name.as_ref().map(|n| n.value.clone()),
                columns.iter().map(|c| c.value.clone()).collect(),
                true,
                options,
            ));
        } else if let TableConstraint::Index {
            name,
            index_type,
            columns,
            ..
        } = constraint
        {
            let extracted = extracted_index_options
                .get(extracted_index)
                .ok_or_else(|| bad("index option binding does not match table constraints"))?;
            extracted_index += 1;
            let algorithm = index_type.as_ref().map(ToString::to_string);
            let options = bind_index_options(algorithm.as_deref(), &[], Some(extracted))?;
            index_specs.push((
                name.as_ref().map(|n| n.value.clone()),
                columns.iter().map(|c| c.value.clone()).collect(),
                false,
                options,
            ));
        } else if let TableConstraint::FulltextOrSpatial {
            fulltext: true,
            opt_index_name,
            columns,
            ..
        } = constraint
        {
            let extracted = extracted_index_options
                .get(extracted_index)
                .ok_or_else(|| bad("index option binding does not match table constraints"))?;
            extracted_index += 1;
            index_specs.push((
                opt_index_name.as_ref().map(|name| name.value.clone()),
                columns.iter().map(|column| column.value.clone()).collect(),
                false,
                bind_fulltext_options(extracted)?,
            ));
        } else if matches!(constraint, TableConstraint::ForeignKey { .. }) {
            // Reference resolution needs the catalog and table identity; the
            // create write path binds these constraints before publishing it.
        } else {
            return Err(Error::unsupported("table constraint is not implemented"));
        }
    }
    if extracted_index != extracted_index_options.len() {
        return Err(bad("index option binding does not match table constraints"));
    }
    let indexes = index_definitions(&fields, &primary, index_specs)?;
    for (column, field) in create.columns.iter().zip(&fields) {
        if !field.nullable
            && column
                .options
                .iter()
                .find_map(|option| match &option.option {
                    ColumnOption::Default(expr) => Some(is_null_literal(expr)),
                    _ => None,
                })
                == Some(true)
        {
            return Err(Error::new(
                1067,
                "42000",
                "DEFAULT NULL conflicts with NOT NULL or PRIMARY KEY",
            ));
        }
    }
    validate_primary(&fields, &primary)?;
    if create.auto_increment_offset.is_some() && !fields.iter().any(|f| f.auto_increment) {
        return Err(Error::unsupported(
            "AUTO_INCREMENT start requires an auto column",
        ));
    }
    let comment = match &create.comment {
        Some(CommentDef::WithEq(comment) | CommentDef::WithoutEq(comment)) => comment.clone(),
        Some(CommentDef::AfterColumnDefsWithoutEq(_)) => {
            return Err(Error::unsupported(
                "table comment placement is not implemented",
            ));
        }
        None => String::new(),
    };
    if comment.chars().count() > 2048 {
        return Err(Error::new(
            20301,
            "HY000",
            format!(
                "invalid input: comment for field '{}' is too long",
                create.name
            ),
        ));
    }
    Ok(Schema {
        fields,
        id: None,
        database_id: None,
        primary_id: None,
        primary,
        indexes,
        foreign_keys: Vec::new(),
        sequence: None,
        created_time: None,
        comment,
        view: false,
    })
}

/// Clone only schema definitions. CREATE allocates fresh relation, index and
/// sequence identities in the same transaction that writes the target catalog.
pub(crate) fn create_like_schema(mut schema: Schema, source: &str) -> Result<Schema> {
    if schema.view {
        return Err(Error::new(
            20101,
            "HY000",
            format!("internal error: {source} is not BASE TABLE"),
        ));
    }
    schema.id = None;
    schema.database_id = None;
    schema.primary_id = None;
    schema.sequence = None;
    schema.created_time = None;
    // LIKE copies indexes and column definitions, not referential dependencies.
    schema.foreign_keys.clear();
    for field in &mut schema.fields {
        // LIKE and CLONE targets have fresh layouts and independent counters.
        field.sequence_slot = None;
    }
    for index in &mut schema.indexes {
        index.id = None;
        index.ivfflat_catalog_ids = None;
    }
    Ok(schema)
}

pub(crate) fn ctas_schema(mut schema: Schema) -> Result<Schema> {
    schema.comment.clear();
    if schema.fields.is_empty() || schema.fields.len() > 64 {
        return Err(Error::unsupported("table requires 1..64 columns"));
    }
    let mut names = HashSet::new();
    for field in &mut schema.fields {
        let name = ident(&field.name)?;
        field.origin_name = (name != field.name).then(|| field.name.clone());
        field.name = name;
        if !names.insert(field.name.clone()) {
            return Err(Error::new(1060, "42S21", "duplicate column"));
        }
    }
    Ok(schema)
}

pub(crate) fn multiple_primary() -> Error {
    Error::new(1068, "42000", "Multiple primary key defined")
}

pub(crate) fn primary_columns(fields: &[Field], columns: &[String]) -> Result<Vec<usize>> {
    if columns.is_empty() {
        return Err(Error::unsupported(
            "primary key requires at least one column",
        ));
    }
    let mut primary = Vec::with_capacity(columns.len());
    for column in columns {
        let index = fields
            .iter()
            .position(|field| name_eq(&field.name, column))
            .ok_or_else(|| {
                Error::new(
                    20301,
                    "HY000",
                    format!("invalid input: column '{column}' doesn't exist in table"),
                )
            })?;
        if primary.contains(&index) {
            return Err(Error::new(
                20301,
                "HY000",
                format!("invalid input: duplicate column name '{column}' in primary key"),
            ));
        }
        primary.push(index);
    }
    Ok(primary)
}

fn validate_primary_column(kind: &Kind, name: &str, single: bool) -> Result<()> {
    let message = match kind {
        Kind::Text if single => "not supported: text type in primary key".into(),
        Kind::Text => format!("not supported: TEXT column '{name}' cannot be in index"),
        Kind::Blob => "not supported: blob type in primary key".into(),
        Kind::Json => format!("not supported: JSON column '{name}' cannot be in primary key"),
        Kind::Vector(_) | Kind::Vector64(_) => {
            format!("not supported: VECTOR column '{name}' cannot be in primary key")
        }
        _ => return Ok(()),
    };
    Err(Error::new(20105, "HY000", message))
}

pub(crate) fn validate_primary(fields: &[Field], primary: &[usize]) -> Result<()> {
    for &index in primary {
        let field = &fields[index];
        validate_primary_column(&field.kind, &field.name, primary.len() == 1)?;
    }
    Ok(())
}

pub(crate) fn check_fulltext_columns(indexes: &[Index], candidate: &Index) -> Result<()> {
    if !candidate.is_fulltext() {
        return Ok(());
    }
    let mut columns = candidate.columns.clone();
    columns.sort_unstable();
    if indexes.iter().any(|existing| {
        if !existing.is_fulltext() || existing.columns.len() != columns.len() {
            return false;
        }
        let mut existing_columns = existing.columns.clone();
        existing_columns.sort_unstable();
        existing_columns == columns
    }) {
        return Err(Error::new(
            20105,
            "HY000",
            "not supported: Fulltext index are not allowed to use the same column",
        ));
    }
    Ok(())
}

pub(crate) fn duplicate_ivfflat(indexes: &[Index], candidate: &Index) -> bool {
    candidate.is_ivfflat()
        && indexes
            .iter()
            .any(|existing| existing.is_ivfflat() && existing.columns == candidate.columns)
}

pub(crate) fn valid_index_prefix(field: &Field, length: u32) -> bool {
    let length = length as usize;
    length > 0
        && match &field.kind {
            Kind::Char(width) | Kind::Varchar(width) => length <= *width,
            Kind::FixedBinary(width) | Kind::Varbinary(width) => length <= *width,
            _ => false,
        }
}

pub(crate) fn index_definitions(
    fields: &[Field],
    primary: &[usize],
    mut specs: Vec<(Option<String>, Vec<String>, bool, IndexOptions)>,
) -> Result<Vec<Index>> {
    if specs.len() > 16 {
        return Err(Error::unsupported(
            "at most 16 secondary indexes are implemented",
        ));
    }
    // MO assigns generated regular-index names before generated unique names.
    specs.sort_by_key(|(_, _, unique, _)| *unique);
    // Explicit names reserve their slots even when the declaration follows an
    // unnamed index; generated names are then allocated in MO's group order.
    let mut names = HashSet::new();
    for (name, _, _, _) in &specs {
        if let Some(name) = name {
            let name = ident(name)?;
            if !names.insert(name.clone()) {
                return Err(Error::new(
                    1061,
                    "42000",
                    format!("duplicate key name '{name}'"),
                ));
            }
        }
    }
    let mut indexes = Vec::new();
    for (name, columns, unique, options) in specs {
        if columns.is_empty() || columns.len() > 16 {
            return Err(Error::unsupported("index requires 1..16 columns"));
        }
        if !options.prefix_lengths.is_empty() && options.prefix_lengths.len() != columns.len() {
            return Err(bad("index prefix binding does not match index columns"));
        }
        let fulltext = options.algorithm == "fulltext";
        let ivfflat = options.algorithm == "ivfflat";
        if ivfflat && !options.prefix_lengths.is_empty() {
            return Err(Error::unsupported(
                "IVFFLAT index prefixes are not implemented",
            ));
        }
        if ivfflat && columns.len() != 1 {
            return Err(Error::unsupported(
                "don't support multi column  IVF vector index",
            ));
        }
        if ivfflat && unique {
            return Err(Error::unsupported(
                "UNIQUE IVFFLAT index is not implemented",
            ));
        }
        if fulltext && primary.is_empty() {
            return Err(Error::new(
                20101,
                "HY000",
                "internal error: primary key cannot be empty for fulltext index",
            ));
        }
        let mut indices = Vec::new();
        for (position, column) in columns.iter().enumerate() {
            let name = ident(column)?;
            let index = fields.iter().position(|f| f.name == name).ok_or_else(|| {
                Error::new(
                    20301,
                    "HY000",
                    format!("invalid input: column '{column}' is not exist"),
                )
            })?;
            if let Some(length) = options.prefix_lengths.get(position).copied().flatten()
                && !valid_index_prefix(&fields[index], length)
            {
                return Err(Error::new(
                    1089,
                    "HY000",
                    format!("incorrect prefix key for column '{column}'"),
                ));
            }
            if indices.contains(&index) {
                return Err(Error::unsupported(
                    "repeated index columns are not implemented",
                ));
            }
            if fulltext {
                let supported = if matches!(options.parser.as_str(), "json" | "json_value") {
                    fields[index].kind == Kind::Json || fields[index].kind.is_text()
                } else {
                    fields[index].kind.is_text()
                };
                if !supported {
                    return Err(Error::unsupported(
                        "fulltext index supports text with default/ngram or JSON/text columns with json/json_value",
                    ));
                }
            } else if ivfflat {
                if !matches!(fields[index].kind, Kind::Vector(_) | Kind::Vector64(_)) {
                    return Err(Error::unsupported(
                        "IVFFLAT only supports VECFXX column types",
                    ));
                }
            } else {
                let label = match fields[index].kind {
                    Kind::Json => Some("JSON"),
                    Kind::Text => Some("TEXT"),
                    Kind::Blob => Some("BLOB"),
                    Kind::Vector(_) | Kind::Vector64(_) => Some("VECTOR"),
                    _ => None,
                };
                if let Some(label) = label {
                    return Err(Error::new(
                        20105,
                        "HY000",
                        format!(
                            "not supported: {label} column '{}' cannot be in index",
                            fields[index].name
                        ),
                    ));
                }
            }
            indices.push(index);
        }
        let base = ident(name.as_deref().unwrap_or(&fields[indices[0]].name))?;
        let generated = name.is_none() || options.generated;
        let mut chosen = base.clone();
        if generated {
            let mut suffix = 2;
            while names.contains(&chosen) {
                chosen = ident(&format!("{base}_{suffix}"))?;
                suffix += 1;
            }
            names.insert(chosen.clone());
        }
        let mut candidate = Index {
            id: None,
            name: chosen,
            columns: indices,
            prefix_lengths: options.prefix_lengths,
            unique,
            algorithm: match options.algorithm.as_str() {
                "" => IndexAlgorithm::Default,
                "btree" if unique => IndexAlgorithm::Default,
                "btree" => IndexAlgorithm::Btree,
                "ivfflat" => IndexAlgorithm::Ivfflat,
                "fulltext" => IndexAlgorithm::Fulltext,
                _ => return Err(Error::unsupported("unsupported index algorithm")),
            },
            comment: options.comment,
            parser: options.parser,
            generated: generated && fulltext,
            lists: options.lists.as_deref().unwrap_or("0").parse().unwrap_or(0),
            op_type: options.op_type,
            ivfflat_catalog_ids: None,
        };
        if candidate.is_regular() && candidate.matches_primary(fields, primary) {
            candidate.algorithm = IndexAlgorithm::Primary {};
        } else if candidate.is_regular()
            && unique
            && candidate.columns.iter().any(|&i| fields[i].nullable)
        {
            candidate.algorithm = IndexAlgorithm::NonNull {};
        }
        if matches!(
            candidate.algorithm,
            IndexAlgorithm::Default | IndexAlgorithm::NonNull {}
        ) && let [column] = candidate.columns.as_slice()
            && fields[*column].kind.is_integer()
            && candidate.prefix_lengths.is_empty()
        {
            candidate.algorithm = IndexAlgorithm::Packed {
                sparse: candidate.skips_nulls(),
                compact: true,
            };
        }
        check_fulltext_columns(&indexes, &candidate)?;
        if duplicate_ivfflat(&indexes, &candidate) {
            return Err(Error::unsupported(
                "Multiple IVFFLAT indexes are not allowed to use the same column",
            ));
        }
        indexes.push(candidate);
    }
    indexes.sort_by_key(|index| !index.unique);
    Ok(indexes)
}

pub(crate) fn is_null_literal(expr: &Expr) -> bool {
    match expr {
        Expr::Nested(inner) => is_null_literal(inner),
        Expr::Value(Value::Null) => true,
        _ => false,
    }
}

fn current_timestamp_function(expr: &Expr) -> Option<&Function> {
    let Expr::Function(function) = expr else {
        return None;
    };
    (function.name.0.len() == 1
        && function.name.0[0].quote_style.is_none()
        && function.name.0[0]
            .value
            .eq_ignore_ascii_case("current_timestamp"))
    .then_some(function)
}

fn current_timestamp_default(expr: &Expr) -> bool {
    current_timestamp_function(expr).is_some()
}

fn current_timestamp_expression(expr: &Expr) -> Result<Option<(String, Option<usize>)>> {
    let Some(function) = current_timestamp_function(expr) else {
        return Ok(None);
    };
    if function.parameters != FunctionArguments::None
        || function.filter.is_some()
        || function.over.is_some()
        || !function.within_group.is_empty()
        || function.null_treatment.is_some()
    {
        return Err(Error::unsupported(
            "CURRENT_TIMESTAMP modifiers are not implemented in column definitions",
        ));
    }
    let values = match &function.args {
        FunctionArguments::None => Vec::new(),
        FunctionArguments::List(list)
            if list.duplicate_treatment.is_none() && list.clauses.is_empty() =>
        {
            list.args
                .iter()
                .map(|argument| match argument {
                    FunctionArg::Unnamed(FunctionArgExpr::Expr(expr)) => Ok(expr),
                    _ => Err(Error::unsupported(
                        "CURRENT_TIMESTAMP precision must be an integer literal",
                    )),
                })
                .collect::<Result<Vec<_>>>()?
        }
        _ => {
            return Err(Error::unsupported(
                "CURRENT_TIMESTAMP arguments are not implemented in column definitions",
            ));
        }
    };
    let scale = match values.as_slice() {
        [] => None,
        [Expr::Value(Value::Number(value, false))] => {
            let scale = value.parse::<u64>().map_err(|_| {
                Error::unsupported("CURRENT_TIMESTAMP precision must be an integer literal")
            })?;
            if scale > 6 {
                return Err(Error::new(
                    20205,
                    "42000",
                    format!(
                        "Too-big precision {scale} specified for 'current_timestamp'. Maximum is 6."
                    ),
                ));
            }
            Some(scale as usize)
        }
        [_] => {
            return Err(Error::unsupported(
                "CURRENT_TIMESTAMP precision must be an integer literal",
            ));
        }
        _ => {
            return Err(Error::unsupported(
                "CURRENT_TIMESTAMP accepts at most one precision argument",
            ));
        }
    };
    let sql = scale.map_or_else(
        || "current_timestamp()".to_string(),
        |scale| format!("current_timestamp({scale})"),
    );
    Ok(Some((sql, scale)))
}

pub(crate) fn deferred_default(expr: &Expr) -> bool {
    fn constant(expr: &Expr) -> bool {
        match expr {
            Expr::Value(
                Value::Null
                | Value::Boolean(_)
                | Value::Number(..)
                | Value::HexStringLiteral(_)
                | Value::SingleQuotedByteStringLiteral(_)
                | Value::SingleQuotedString(_)
                | Value::DoubleQuotedString(_),
            )
            | Expr::TypedString { .. } => true,
            Expr::Nested(inner) => constant(inner),
            Expr::UnaryOp {
                op: UnaryOperator::Plus | UnaryOperator::Minus,
                expr,
            } => constant(expr),
            Expr::BinaryOp {
                left,
                op:
                    BinaryOperator::Plus
                    | BinaryOperator::Minus
                    | BinaryOperator::Multiply
                    | BinaryOperator::Divide
                    | BinaryOperator::MyIntegerDivide
                    | BinaryOperator::Modulo,
                right,
            } => constant(left) && constant(right),
            _ => false,
        }
    }
    let deferred = match expr {
        Expr::TypedString { .. } => true,
        Expr::Nested(inner) => deferred_default(inner),
        Expr::UnaryOp {
            op: UnaryOperator::Plus | UnaryOperator::Minus,
            expr,
        } => deferred_default(expr),
        Expr::BinaryOp {
            left,
            op:
                BinaryOperator::Plus
                | BinaryOperator::Minus
                | BinaryOperator::Multiply
                | BinaryOperator::Divide
                | BinaryOperator::MyIntegerDivide
                | BinaryOperator::Modulo,
            right,
        } => constant(left) && constant(right),
        _ => false,
    };
    deferred && crate::decimal::literal(expr).is_none()
}

fn literal_default_shape(expr: &Expr) -> bool {
    if deferred_default(expr) {
        return true;
    }
    match expr {
        Expr::Value(
            Value::Null
            | Value::Boolean(_)
            | Value::Number(..)
            | Value::HexStringLiteral(_)
            | Value::SingleQuotedByteStringLiteral(_)
            | Value::SingleQuotedString(_)
            | Value::DoubleQuotedString(_),
        ) => true,
        Expr::Nested(inner) => literal_default_shape(inner),
        Expr::Function(_) => current_timestamp_default(expr),
        Expr::UnaryOp {
            op: UnaryOperator::Plus | UnaryOperator::Minus,
            ..
        } => crate::decimal::literal(expr).is_some(),
        _ => false,
    }
}

fn literal_default(
    expr: &Expr,
    field: &Field,
    validate_value: bool,
) -> Result<Option<ColumnDefault>> {
    if is_null_literal(expr) {
        return Ok(None);
    }
    if field.kind == Kind::Json {
        return Err(Error::new(
            20105,
            "HY000",
            format!(
                "not supported: JSON column '{}' cannot have default value",
                field.name
            ),
        ));
    }
    if matches!(field.kind, Kind::Vector(_) | Kind::Vector64(_)) {
        return Err(Error::unsupported(
            "vector column defaults are not implemented",
        ));
    }
    // The syntax-shape pass deliberately clears string contents before its
    // SQL round-trip. Only the subsequent pass may convert the real value.
    if !validate_value {
        return Ok(Some(ColumnDefault {
            value: Cell::Null,
            sql: String::new(),
            display: String::new(),
            timestamp_scale: None,
        }));
    }
    if deferred_default(expr) {
        // sql::compile and write::execute bind this through default_expr, which
        // owns scalar evaluation without introducing a schema -> expr cycle.
        return Ok(None);
    }
    let mut inner = expr;
    while let Expr::Nested(nested) = inner {
        inner = nested;
    }
    if let Some((display, scale)) = current_timestamp_expression(inner)? {
        if !matches!(field.kind, Kind::Timestamp(_) | Kind::DateTime(_)) {
            return Err(Error::unsupported(
                "CURRENT_TIMESTAMP default requires a TIMESTAMP or DATETIME column",
            ));
        }
        return Ok(Some(ColumnDefault {
            value: Cell::Null,
            sql: "current_timestamp".into(),
            display,
            timestamp_scale: scale,
        }));
    }
    let (value, sql, display) = if let Some(number) = crate::decimal::literal(expr) {
        let sql = if matches!(expr, Expr::UnaryOp { .. }) {
            format!("({expr})")
        } else {
            expr.to_string()
        };
        let value = if matches!(field.kind, Kind::Decimal(..) | Kind::Time(_)) {
            Cell::Decimal(number)
        } else if (field.kind.is_text() || field.kind.is_binary()) && !number.contains(['e', 'E']) {
            Cell::Text(number.clone())
        } else if number.contains(['.', 'e', 'E']) {
            let value: f64 = number.parse().map_err(|_| bad("invalid default number"))?;
            if !value.is_finite() {
                return Err(bad("non-finite default number"));
            }
            Cell::Float(value)
        } else if field.kind == Kind::Uint64 {
            Cell::UInt(number.parse().map_err(|_| {
                Error::new(
                    1690,
                    "22001",
                    format!("data out of range: data type uint64, value '{number}'"),
                )
            })?)
        } else {
            Cell::Int(
                number
                    .parse()
                    .map_err(|_| Error::new(1264, "22003", "integer out of range"))?,
            )
        };
        (value, sql.clone(), sql)
    } else if (field.kind.is_integer() || matches!(field.kind, Kind::Float | Kind::Float32))
        && let Some(value) = crate::string_functions::binary_number(inner)
    {
        let value = crate::numeric_cast::cast(value?, &field.kind)?;
        let sql = match &value {
            Cell::Int(value) => value.to_string(),
            Cell::UInt(value) => value.to_string(),
            Cell::Float(value) => value.to_string(),
            _ => unreachable!(),
        };
        (value, sql.clone(), sql)
    } else {
        match inner {
            Expr::Value(Value::SingleQuotedByteStringLiteral(value)) => (
                Cell::Binary(crate::string_functions::bit_literal(value)?),
                format!("b'{value}'"),
                format!("0b{value}"),
            ),
            Expr::Value(Value::HexStringLiteral(value)) => (
                Cell::Binary(crate::string_functions::binary_literal(value)?),
                format!("X'{value}'"),
                value.clone(),
            ),
            Expr::Value(Value::SingleQuotedString(value) | Value::DoubleQuotedString(value)) => {
                let sql = format!("'{}'", value.replace('\\', "\\\\").replace('\'', "''"));
                (Cell::Text(value.clone()), sql, value.clone())
            }
            Expr::Value(Value::Boolean(value)) => {
                let sql = value.to_string();
                (Cell::Int(i64::from(*value)), sql.clone(), sql)
            }
            _ => {
                return Err(Error::unsupported(
                    "column default expression is not implemented",
                ));
            }
        }
    };
    let value = match (&field.kind, value) {
        (Kind::Uint64, Cell::Text(text)) => Cell::UInt(text.trim().parse().map_err(|_| {
            Error::unsupported("unsigned integer default conversion is not implemented")
        })?),
        (kind, Cell::Text(text)) if kind.is_integer() => Cell::Int(
            text.trim()
                .parse()
                .map_err(|_| Error::unsupported("integer default conversion is not implemented"))?,
        ),
        (Kind::Float, Cell::Text(text)) => {
            let number: f64 = text
                .trim()
                .parse()
                .map_err(|_| Error::unsupported("DOUBLE default conversion is not implemented"))?;
            if !number.is_finite() {
                return Err(bad("non-finite default number"));
            }
            Cell::Float(number)
        }
        (_, value) => value,
    };
    // DDL is classified before the session is available. Keep the validated
    // local calendar value until the write binds its timezone.
    let value = if sql == "current_timestamp" {
        value
    } else if let Kind::Timestamp(scale) = field.kind {
        crate::datetime::assignment(value, scale)?
    } else {
        coerce(value, field)?
    };
    let (sql, display) = if field.kind.is_text() {
        let Cell::Text(text) = &value else {
            unreachable!()
        };
        (
            format!("'{}'", text.replace('\\', "\\\\").replace('\'', "''")),
            text.clone(),
        )
    } else {
        (sql, display)
    };
    Ok(Some(ColumnDefault {
        value,
        sql,
        display,
        timestamp_scale: None,
    }))
}

pub(crate) fn is_default(expr: &Expr) -> bool {
    matches!(expr, Expr::Identifier(name) if name.quote_style.is_none() && name.value.eq_ignore_ascii_case("DEFAULT"))
}

pub(crate) fn field_index(schema: &Schema, name: &str) -> Result<usize> {
    schema
        .fields
        .iter()
        .position(|f| name_eq(&f.name, name))
        .ok_or_else(|| Error::new(1054, "42S22", format!("unknown column {name}")))
}
fn valid_integer_width(width: Option<u64>) -> bool {
    width.is_none_or(|value| i64::try_from(value).is_ok())
}
pub(crate) fn coerce(value: Cell, field: &Field) -> Result<Cell> {
    match (&field.kind, value) {
        (_, Cell::Null) if field.nullable => Ok(Cell::Null),
        (_, Cell::Null) => Err(Error::new(
            3819,
            "HY000",
            format!(
                "constraint violation: Column '{}' cannot be null",
                field.name
            ),
        )),
        (kind, value) if kind.is_binary() || kind.is_text() => {
            crate::string_cast::assignment(value, kind)
        }
        (kind @ (Kind::Float | Kind::Float32), value)
            if field
                .float_display
                .is_some_and(|display| display.precision > 0 && display.scale.is_some()) =>
        {
            fixed_float(value, kind, field.float_display.unwrap())
        }
        (Kind::Int, v @ Cell::Int(_)) | (Kind::Float, v @ Cell::Float(_)) => Ok(v),
        (Kind::Uint64, v @ Cell::UInt(_)) => Ok(v),
        (kind, value @ Cell::UInt(_)) if kind.is_integer() => {
            crate::numeric_cast::cast(value, kind)
        }
        (kind, value @ Cell::Text(_)) if kind.is_integer() && *kind != Kind::Uint64 => {
            crate::numeric_cast::cast(value, kind)
        }
        (kind, value @ Cell::Decimal(_)) if kind.is_integer() => {
            crate::numeric_cast::cast(value, kind)
        }
        (kind @ (Kind::Float | Kind::Float32), value @ (Cell::Decimal(_) | Cell::UInt(_))) => {
            crate::numeric_cast::cast(value, kind)
        }
        // INSERT and UPDATE assign through a target CAST. Reuse its signed
        // rounding and checked bounds for division and floating remainder.
        (kind, value @ Cell::Float(_)) if kind.is_integer() => {
            crate::numeric_cast::cast(value, kind)
        }
        (Kind::Uint64, Cell::Int(v)) => u64::try_from(v).map(Cell::UInt).map_err(|_| {
            Error::new(
                1690,
                "22001",
                format!("data out of range: data type uint64, value '{v}'"),
            )
        }),
        (Kind::Uint64, Cell::Text(v)) => {
            v.trim().parse::<u64>().map(Cell::UInt).map_err(|_| {
                Error::unsupported("unsigned integer text conversion is not implemented")
            })
        }
        (Kind::Decimal(precision, scale), value) => {
            crate::decimal::coerce(value, *precision, *scale)
        }
        (Kind::Date, value) => crate::date::assignment(value),
        (Kind::Json, value) => crate::json::assignment(value),
        (Kind::Bool, value) => crate::boolean::assignment(value),
        (Kind::DateTime(scale), value) => crate::datetime::assignment(value, *scale),
        (Kind::Time(scale), value) => crate::time::assignment(value, *scale),
        (kind, Cell::Int(v)) if kind.is_bounded_integer() => {
            let (in_range, name) = match kind {
                Kind::Int32 | Kind::Int24 => (i32::try_from(v).is_ok(), "int32"),
                Kind::Uint32 | Kind::Uint24 => (u32::try_from(v).is_ok(), "uint32"),
                Kind::Int8 => (i8::try_from(v).is_ok(), "int8"),
                Kind::Uint8 => (u8::try_from(v).is_ok(), "uint8"),
                Kind::Int16 => (i16::try_from(v).is_ok(), "int16"),
                Kind::Uint16 => (u16::try_from(v).is_ok(), "uint16"),
                _ => unreachable!(),
            };
            if in_range {
                Ok(Cell::Int(v))
            } else {
                Err(Error::new(
                    1690,
                    "22001",
                    format!("data out of range: data type {name}, value '{v}'"),
                ))
            }
        }
        (Kind::Float, Cell::Int(v)) if v.unsigned_abs() <= (1 << 53) => Ok(Cell::Float(v as f64)),
        (Kind::Float32, Cell::Float(v)) => float32(v),
        (Kind::Float32, Cell::Int(v)) => Ok(Cell::Float(f64::from(v as f32))),
        (Kind::Float32, Cell::Text(v)) => float32_text(&v),
        (kind @ (Kind::Vector(_) | Kind::Vector64(_)), value) => crate::vector::coerce(value, kind),
        _ => Err(Error::new(
            1264,
            "22003",
            format!("value is out of range or has wrong type for {}", field.name),
        )),
    }
}

fn fixed_float(value: Cell, kind: &Kind, display: FloatDisplay) -> Result<Cell> {
    let origin = match &value {
        Cell::Int(value) => value.to_string(),
        Cell::UInt(value) => value.to_string(),
        Cell::Float(value) => value.to_string(),
        Cell::Decimal(value) | Cell::Text(value) => value.clone(),
        _ => String::new(),
    };
    let Cell::Float(number) = crate::numeric_cast::cast(value, &Kind::Float)? else {
        unreachable!()
    };
    let scale = display.scale.unwrap() as i32;
    let pow = 10f64.powi(scale);
    let max = 10f64.powi(display.precision as i32 - scale) - 1.0 / pow;
    let range = || {
        Error::new(
            1690,
            "22001",
            format!("data out of range: data type float, value '{origin}'"),
        )
    };
    // MO checks the source, then floor plus rounded positive fraction. The
    // floor formulation is observably different for negative half-way values.
    if number < -max || number > max {
        return Err(range());
    }
    let rounded = number.floor() + ((number - number.floor()) * pow).round() / pow;
    if !rounded.is_finite() || rounded < -max || rounded > max {
        return Err(range());
    }
    if *kind == Kind::Float32 {
        float32(rounded)
    } else {
        Ok(Cell::Float(rounded))
    }
}

fn float32(value: f64) -> Result<Cell> {
    let narrow = value as f32;
    if !narrow.is_finite() {
        let (mantissa, exponent) = format!("{value:e}")
            .split_once('e')
            .map(|(m, e)| (m.to_string(), e.parse::<i32>().unwrap()))
            .expect("scientific notation contains an exponent");
        return Err(Error::new(
            1690,
            "22001",
            format!("data out of range: data type float32, value '{mantissa}e{exponent:+}'"),
        ));
    }
    Ok(Cell::Float(f64::from(narrow)))
}

// MO's numeric assignment accepts an initial decimal number in text, clamps
// overflow, and maps an absent numeric prefix to zero in the tested paths.
fn float32_text(value: &str) -> Result<Cell> {
    let text = value.trim_start();
    let lower = text.to_ascii_lowercase();
    let unsigned = lower.trim_start_matches(['+', '-']);
    if unsigned.starts_with("nan") || unsigned.starts_with("inf") || unsigned.starts_with("0x") {
        return Err(Error::unsupported("non-decimal or non-finite FLOAT text"));
    }
    let bytes = text.as_bytes();
    let mut i = usize::from(bytes.first().is_some_and(|c| matches!(c, b'+' | b'-')));
    let mut digits = 0;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        digits += 1;
        i += 1;
    }
    if bytes.get(i) == Some(&b'.') {
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            digits += 1;
            i += 1;
        }
    }
    if digits == 0 {
        return Ok(Cell::Float(0.0));
    }
    if bytes.get(i).is_some_and(|c| matches!(c, b'e' | b'E')) {
        let mut end = i + 1;
        if bytes.get(end).is_some_and(|c| matches!(c, b'+' | b'-')) {
            end += 1;
        }
        let start = end;
        while end < bytes.len() && bytes[end].is_ascii_digit() {
            end += 1;
        }
        if end > start {
            i = end;
        }
    }
    let number = text[..i]
        .parse::<f64>()
        .map_err(|_| Error::unsupported("invalid FLOAT text"))?;
    let max = f64::from(f32::MAX);
    Ok(Cell::Float(f64::from(number.clamp(-max, max) as f32)))
}
