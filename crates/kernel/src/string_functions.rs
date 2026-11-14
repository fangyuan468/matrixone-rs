//! Bounded string operations shared by scalar expressions and predicates.
use crate::types::*;
use sqlparser::ast::{
    CastKind, Expr, FunctionArg, FunctionArgExpr, FunctionArgumentClause, FunctionArguments, Query,
    TrimWhereField, Value, Visit, Visitor,
};
use std::ops::ControlFlow;

pub(crate) fn is_string_function(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "to_base64"
            | "from_base64"
            | "serial"
            | "serial_full"
            | "serial_extract"
            | "length"
            | "octet_length"
            | "char_length"
            | "lengthutf8"
            | "concat"
            | "concat_ws"
            | "ltrim"
            | "rtrim"
            | "reverse"
            | "upper"
            | "to_upper"
            | "ucase"
            | "lower"
            | "to_lower"
            | "lcase"
            | "substring"
            | "substr"
            | "mid"
            | "left"
            | "right"
            | "lpad"
            | "rpad"
            | "repeat"
            | "space"
            | "trim"
            | "split_part"
            | "oct"
            | "binary"
            | "hex"
            | "bin"
            | "conv"
            | "crc32"
            | "replace"
            | "instr"
            | "locate"
            | "position"
            | "substring_index"
            | "find_in_set"
            | "findinset"
            | "empty"
            | "startswith"
            | "endswith"
            | "format"
            | "quote"
            | "strcmp"
            | "insert"
            | "ascii"
            | "ord"
            | "char"
            | "unhex"
            | "elt"
            | "field"
            | "make_set"
            | "export_set"
            | "md5"
            | "sha"
            | "sha1"
            | "sha2"
            | "soundex"
            | "encode"
            | "aes_encrypt"
            | "aes_decrypt"
            | "decode"
            | "is_uuid"
            | "uuid_to_bin"
            | "bin_to_uuid"
            | "regexp_like"
            | "regexp_substr"
            | "regexp_instr"
            | "regexp_replace"
    )
}

pub(crate) fn is_expansion(name: &str) -> bool {
    matches!(name, "lpad" | "rpad" | "repeat" | "space")
}

pub(crate) fn crc32(value: Cell, cancel: &std::sync::atomic::AtomicBool) -> Result<Cell> {
    check_cancel(cancel)?;
    let bytes = match value {
        Cell::Null => return Ok(Cell::Null),
        Cell::Text(text) => text.into_bytes(),
        Cell::Binary(bytes) => bytes,
        Cell::Json(text) => crate::json::checksum_bytes(&text, cancel)?,
        _ => return Err(Error::unsupported("CRC32 input type is not implemented")),
    };
    if bytes.len() > MAX_RESULT {
        return Err(Error::resource("CRC32 input exceeds 4 MiB"));
    }
    let mut hasher = crc32fast::Hasher::new();
    for chunk in bytes.chunks(65536) {
        check_cancel(cancel)?;
        hasher.update(chunk);
    }
    check_cancel(cancel)?;
    Ok(Cell::Int(i64::from(hasher.finalize())))
}

#[cfg(test)]
mod crc32_tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn crc32_limits_and_cancellation() {
        let cancel = AtomicBool::new(false);
        assert_eq!(
            crc32(Cell::Binary(vec![0; MAX_RESULT]), &cancel).unwrap(),
            Cell::Int(289882218)
        );
        assert!(
            crc32(Cell::Binary(vec![0; MAX_RESULT + 1]), &cancel)
                .unwrap_err()
                .message
                .contains("4 MiB")
        );
        cancel.store(true, Ordering::Relaxed);
        assert_eq!(
            crc32(Cell::Text("abc".into()), &cancel).unwrap_err().code,
            1317
        );
    }
}

pub(crate) fn binary_literal(value: &str) -> Result<Vec<u8>> {
    if !value.len().is_multiple_of(2) || !value.is_ascii() {
        return Err(bad("invalid hexadecimal byte literal"));
    }
    (0..value.len())
        .step_by(2)
        .map(|i| {
            u8::from_str_radix(&value[i..i + 2], 16)
                .map_err(|_| bad("invalid hexadecimal byte literal"))
        })
        .collect()
}

pub(crate) fn bit_literal(value: &str) -> Result<Vec<u8>> {
    if !value.bytes().all(|b| matches!(b, b'0' | b'1')) {
        return Err(bad("invalid bit literal"));
    }
    let size = value.len().div_ceil(8);
    if size > MAX_RESULT {
        return Err(Error::resource("bit literal exceeds 4 MiB"));
    }
    // As in MO DecodeBinaryString, pad the first group on the left. Work
    // backwards to avoid allocating an intermediate padded bit string.
    let mut result = vec![0; size];
    for (i, bit) in value.bytes().rev().enumerate() {
        result[size - 1 - i / 8] |= (bit - b'0') << (i % 8);
    }
    Ok(result)
}

// MO marks byte literals for numeric conversion; ordinary text/binary columns
// do not acquire that flag. Keep the distinction at the expression boundary.
pub(crate) fn binary_number(expr: &Expr) -> Option<Result<Cell>> {
    let bytes = match expr {
        Expr::Nested(inner) => return binary_number(inner),
        Expr::Value(Value::SingleQuotedByteStringLiteral(value)) => bit_literal(value),
        Expr::Value(Value::HexStringLiteral(value)) => binary_literal(value),
        _ => return None,
    };
    Some(bytes.and_then(|bytes| {
        if bytes.is_empty() || bytes.len() > 8 {
            return Err(Error::new(
                1690,
                "22001",
                "binary literal outside integer range",
            ));
        }
        let number = bytes.iter().fold(0u64, |n, b| (n << 8) | u64::from(*b));
        Ok(i64::try_from(number).map_or(Cell::UInt(number), Cell::Int))
    }))
}

pub(crate) fn numeric_kind(expr: &Expr, kind: &Kind) -> Result<Kind> {
    Ok(match binary_number(expr) {
        Some(value) => match value? {
            Cell::UInt(_) => Kind::Uint64,
            _ => Kind::Int,
        },
        None => kind.clone(),
    })
}

pub(crate) fn numeric_value<'a, F>(expr: &'a Expr, eval: &F) -> Result<Cell>
where
    F: Fn(&'a Expr) -> Result<Cell>,
{
    binary_number(expr).unwrap_or_else(|| expansion_value(expr, eval))
}

fn valid_arity(name: &str, count: usize) -> bool {
    match name {
        "length" | "octet_length" | "char_length" | "lengthutf8" | "ltrim" | "rtrim"
        | "reverse" | "upper" | "to_upper" | "ucase" | "lower" | "to_lower" | "lcase" | "space"
        | "quote" | "ascii" | "ord" | "unhex" | "md5" | "sha" | "sha1" | "soundex" | "is_uuid"
        | "crc32" => count == 1,
        "regexp_like" => (2..=3).contains(&count),
        "aes_encrypt" | "aes_decrypt" => (2..=3).contains(&count),
        "regexp_substr" => (2..=4).contains(&count),
        "regexp_instr" => (2..=5).contains(&count),
        "regexp_replace" => (3..=5).contains(&count),
        "uuid_to_bin" | "bin_to_uuid" => (1..=2).contains(&count),
        "concat" | "concat_ws" | "elt" | "field" | "make_set" => count >= 2,
        "export_set" => (3..=5).contains(&count),
        "char" => count >= 1,
        "substring" | "substr" | "mid" => (2..=3).contains(&count),
        "left" | "right" | "repeat" | "instr" | "position" | "find_in_set" | "findinset"
        | "startswith" | "endswith" | "strcmp" | "sha2" | "encode" | "decode" => count == 2,
        "lpad" | "rpad" | "split_part" | "replace" | "substring_index" | "conv" => count == 3,
        "locate" | "format" => (2..=3).contains(&count),
        "trim" => (1..=2).contains(&count),
        "insert" => count == 4,
        "oct" | "binary" | "hex" | "bin" | "empty" => count == 1,
        _ => false,
    }
}

pub(crate) fn trim_args<'a>(
    expr: &'a Expr,
    cut: Option<&'a Expr>,
    characters: Option<&[Expr]>,
) -> Result<Vec<&'a Expr>> {
    if characters.is_some() {
        return Err(Error::unsupported(
            "TRIM character-list syntax is not implemented",
        ));
    }
    let mut values = vec![expr];
    values.extend(cut);
    Ok(values)
}

pub(crate) fn trim<'a, F>(
    values: &[&'a Expr],
    direction: Option<TrimWhereField>,
    kinds: &[Kind],
    zone: &crate::time_zone::TimeZone,
    eval: F,
) -> Result<Cell>
where
    F: Fn(&'a Expr) -> Result<Cell>,
{
    let value = expansion_bytes(expansion_value(values[0], &eval)?, &kinds[0], zone)?;
    let cut = if let Some(cut) = values.get(1) {
        expansion_bytes(expansion_value(cut, &eval)?, &kinds[1], zone)?
    } else {
        Some(vec![b' '])
    };
    let (Some(value), Some(cut)) = (value, cut) else {
        return Ok(Cell::Null);
    };
    let mut part = value.as_slice();
    if !cut.is_empty() {
        if direction != Some(TrimWhereField::Trailing) {
            while let Some(rest) = part.strip_prefix(cut.as_slice()) {
                part = rest;
            }
        }
        if direction != Some(TrimWhereField::Leading) {
            while let Some(rest) = part.strip_suffix(cut.as_slice()) {
                part = rest;
            }
        }
    }
    let mut result = Vec::new();
    append_bytes(&mut result, part)?;
    Ok(byte_cell(result))
}

pub(crate) fn substring_args<'a>(
    expr: &'a Expr,
    from: Option<&'a Expr>,
    length: Option<&'a Expr>,
) -> Result<Vec<&'a Expr>> {
    let mut values = vec![expr];
    if let Some(from) = from {
        values.push(from);
    } else if length.is_some() {
        return Err(Error::unsupported(
            "substring without a starting position is not implemented",
        ));
    }
    if let Some(length) = length {
        values.push(length);
    }
    Ok(values)
}

// Views persist their SQL. Reject new functions until the storage format has a
// reader gate for them, including functions nested in predicates and ordering.
pub(crate) fn in_query(query: &Query) -> bool {
    struct Find(bool);
    impl Visitor for Find {
        type Break = ();
        fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
            if matches!(
                expr,
                Expr::Substring { .. }
                    | Expr::Trim { .. }
                    | Expr::TypedString {
                        data_type: sqlparser::ast::DataType::Binary(None),
                        ..
                    }
                    | Expr::Value(
                        Value::HexStringLiteral(_) | Value::SingleQuotedByteStringLiteral(_)
                    )
                    | Expr::Cast {
                        data_type: sqlparser::ast::DataType::Char(_)
                            | sqlparser::ast::DataType::Varchar(_)
                            | sqlparser::ast::DataType::Text
                            | sqlparser::ast::DataType::TinyText
                            | sqlparser::ast::DataType::MediumText
                            | sqlparser::ast::DataType::LongText
                            | sqlparser::ast::DataType::Binary(_)
                            | sqlparser::ast::DataType::Varbinary(_)
                            | sqlparser::ast::DataType::Blob(_)
                            | sqlparser::ast::DataType::TinyBlob
                            | sqlparser::ast::DataType::MediumBlob
                            | sqlparser::ast::DataType::LongBlob,
                        ..
                    }
            ) || matches!(expr, Expr::Function(function) if is_string_function(&function.name.to_string()))
            {
                self.0 = true;
                return ControlFlow::Break(());
            }
            ControlFlow::Continue(())
        }
    }
    let mut find = Find(false);
    let _ = query.visit(&mut find);
    find.0
}

fn boolean_literal(expr: &Expr) -> bool {
    match expr {
        Expr::Nested(expr) => boolean_literal(expr),
        Expr::Value(Value::Boolean(_)) => true,
        _ => false,
    }
}

pub(crate) fn validate(name: &str, values: &[&Expr], kinds: &[Kind]) -> Result<Kind> {
    if !valid_arity(name, values.len())
        || (name == "format"
            && kinds.first().is_some_and(|kind| {
                matches!(
                    kind,
                    Kind::Date | Kind::DateTime(_) | Kind::Timestamp(_) | Kind::Time(_)
                )
            }))
    {
        let labels = values
            .iter()
            .zip(kinds)
            .map(|(expr, kind)| crate::vector_ops::type_name(kind, expr))
            .collect::<Vec<_>>()
            .join(" ");
        return Err(Error::new(
            20203,
            "HY000",
            format!("invalid argument function {name}, bad value [{labels}]"),
        ));
    }
    if name == "crc32" {
        if kinds[0].is_text() || kinds[0].is_binary() || kinds[0] == Kind::Json {
            return Ok(Kind::Uint32);
        }
        return Err(Error::unsupported("CRC32 input type is not implemented"));
    }
    if is_expansion(name) {
        let count = if name == "space" { 0 } else { 1 };
        for (index, kind) in kinds.iter().enumerate() {
            let allowed = if index == count {
                let kind = numeric_kind(values[index], kind)?;
                kind.is_number()
                    || matches!(
                        kind,
                        Kind::Bool | Kind::Text | Kind::Char(_) | Kind::Varchar(_)
                    )
            } else {
                kind.is_number()
                    || matches!(
                        kind,
                        Kind::Bool
                            | Kind::Text
                            | Kind::Char(_)
                            | Kind::Varchar(_)
                            | Kind::Date
                            | Kind::DateTime(_)
                            | Kind::Timestamp(_)
                            | Kind::Time(_)
                            | Kind::Binary
                            | Kind::FixedBinary(_)
                            | Kind::Varbinary(_)
                            | Kind::Blob
                    )
            };
            if !allowed {
                return Err(Error::unsupported(
                    "string expansion conversion for this type is not implemented",
                ));
            }
        }
        return Ok(Kind::Varchar(65535));
    }
    if matches!(
        name,
        "regexp_like" | "regexp_substr" | "regexp_instr" | "regexp_replace"
    ) {
        let strings = match name {
            "regexp_like" => values.len(),
            "regexp_replace" => 3,
            _ => 2,
        };
        for i in 0..strings {
            validate("quote", &values[i..=i], &kinds[i..=i])?;
        }
        for i in strings..values.len() {
            if kinds[i] == Kind::Bool || crate::conditional::boolean_expr(values[i]) {
                return Err(Error::unsupported(
                    "regular expression boolean position or occurrence is not supported",
                ));
            }
            let target = if name == "regexp_instr" && i == 4 {
                Kind::Int8
            } else {
                Kind::Int
            };
            crate::numeric_cast::validate(&numeric_kind(values[i], &kinds[i])?, target)?;
        }
        return Ok(match name {
            "regexp_like" => Kind::Bool,
            "regexp_instr" => Kind::Int,
            _ => Kind::Varchar(65535),
        });
    }
    if matches!(name, "md5" | "sha" | "sha1" | "sha2") {
        validate("quote", &values[..1], &kinds[..1])?;
        if name == "sha2" {
            if kinds[1] == Kind::Bool || crate::conditional::boolean_expr(values[1]) {
                return Err(Error::unsupported("SHA2 boolean length is not supported"));
            }
            crate::numeric_cast::validate(&numeric_kind(values[1], &kinds[1])?, Kind::Int)?;
        }
        return Ok(Kind::Varchar(65535));
    }
    if name == "soundex" {
        return validate("quote", values, kinds);
    }
    if name == "conv" {
        for i in 1..3 {
            if kinds[i] != Kind::Int || !conv_constant(values[i]) {
                return Err(Error::unsupported(
                    "CONV bases require constant INT64 expressions",
                ));
            }
        }
        if !crate::conditional::boolean_expr(values[0])
            && !crate::decimal::literal(values[0])
                .is_some_and(|v| v.contains('.') && !v.contains(['e', 'E']))
            && (kinds[0].is_text()
                || kinds[0].is_binary()
                || (kinds[0].is_number() && !matches!(kinds[0], Kind::Decimal(..))))
        {
            return Ok(Kind::Varchar(65535));
        }
        return Err(Error::unsupported("CONV input type is not implemented"));
    }
    if matches!(name, "is_uuid" | "uuid_to_bin" | "bin_to_uuid") {
        validate("quote", &values[..1], &kinds[..1])?;
        if kinds.len() == 2
            && !kinds[1].is_number()
            && !kinds[1].is_text()
            && !kinds[1].is_binary()
            && kinds[1] != Kind::Bool
        {
            return Err(Error::unsupported(
                "UUID swap flag conversion for this type is not implemented",
            ));
        }
        return Ok(match name {
            "is_uuid" => Kind::Bool,
            "uuid_to_bin" => Kind::Varbinary(65535),
            _ => Kind::Varchar(65535),
        });
    }
    if matches!(name, "aes_encrypt" | "aes_decrypt") {
        for i in 0..values.len() {
            validate("quote", &values[i..=i], &kinds[i..=i])?;
        }
        return Ok(Kind::Blob);
    }
    if matches!(name, "encode" | "decode") {
        for i in 0..2 {
            validate("quote", &values[i..=i], &kinds[i..=i])?;
        }
        return Ok(if name == "encode" {
            Kind::Blob
        } else {
            Kind::Varchar(65535)
        });
    }
    if matches!(name, "elt" | "make_set" | "export_set") {
        let index_kind = numeric_kind(values[0], &kinds[0])?;
        crate::numeric_cast::validate(&index_kind, Kind::Int)?;
        if name != "elt"
            && (crate::conditional::boolean_expr(values[0])
                || matches!(index_kind, Kind::Bool | Kind::Decimal(..))
                || crate::decimal::literal(values[0])
                    .is_some_and(|s| s.contains('.') && !s.contains(['e', 'E'])))
        {
            return Err(Error::unsupported(
                "set mask BOOL or DECIMAL conversion is not implemented",
            ));
        }
        let end = if name == "export_set" {
            kinds.len().min(4)
        } else {
            kinds.len()
        };
        // Reuse typed string conversion validation without CONCAT's arity.
        for i in 1..end {
            validate("quote", &[values[i]], &kinds[i..=i])?;
        }
        if name == "export_set" && values.len() == 5 {
            crate::numeric_cast::validate(&numeric_kind(values[4], &kinds[4])?, Kind::Int)?;
        }
        return Ok(
            if name != "export_set" && kinds[1..].iter().any(Kind::is_binary) {
                Kind::Blob
            } else {
                Kind::Varchar(65535)
            },
        );
    }
    if name == "field" {
        let non_null: Vec<_> = values
            .iter()
            .zip(kinds)
            .filter(|(expr, _)| !crate::conditional::null_literal(expr))
            .collect();
        if !non_null.iter().all(|(_, kind)| kind.is_text()) {
            for (expr, kind) in non_null {
                if crate::conditional::boolean_expr(expr) || *kind == Kind::Bool {
                    return Err(Error::unsupported("FIELD boolean input is not supported"));
                }
                crate::numeric_cast::validate(&numeric_kind(expr, kind)?, Kind::Float)?;
            }
        }
        return Ok(Kind::Uint64);
    }
    if name == "char" {
        for (value, kind) in values.iter().zip(kinds) {
            if crate::conditional::boolean_expr(value) || *kind == Kind::Bool {
                return Err(Error::unsupported("CHAR boolean input is not supported"));
            }
            crate::numeric_cast::validate(&numeric_kind(value, kind)?, Kind::Int)?;
        }
        return Ok(Kind::Varchar(65535));
    }
    if name == "oct" {
        let kind = numeric_kind(values[0], &kinds[0])?;
        if !crate::conditional::null_literal(values[0])
            && !kind.is_number()
            && !kind.is_text()
            && !matches!(kind, Kind::Date | Kind::DateTime(_) | Kind::Timestamp(_))
        {
            return Err(Error::unsupported(
                "OCT for this input type is not implemented",
            ));
        }
        return Ok(Kind::Decimal(38, 0));
    }
    if name == "bin" {
        let kind = numeric_kind(values[0], &kinds[0])?;
        if !boolean_literal(values[0]) && (kind.is_number() || kind.is_text()) {
            return Ok(Kind::Varchar(65535));
        }
        return Err(Error::unsupported(
            "BIN input conversion is not implemented",
        ));
    }
    if name == "hex" {
        if kinds[0].is_number() || kinds[0].is_text() || kinds[0].is_binary() {
            return Ok(Kind::Varchar(65535));
        }
        return Err(Error::unsupported(
            "HEX for this input type is not implemented",
        ));
    }
    if name == "binary" {
        let kind = &kinds[0];
        if kind.is_number()
            || kind.is_text()
            || kind.is_binary()
            || matches!(
                kind,
                Kind::Bool | Kind::Date | Kind::DateTime(_) | Kind::Timestamp(_) | Kind::Time(_)
            )
        {
            return Ok(Kind::Binary);
        }
        return Err(Error::unsupported(
            "BINARY input conversion is not implemented",
        ));
    }
    if name == "split_part" {
        validate("concat", &values[..2], &kinds[..2])?;
        crate::numeric_cast::validate(&numeric_kind(values[2], &kinds[2])?, Kind::Uint32)?;
        return Ok(Kind::Varchar(65535));
    }
    if name == "insert" {
        validate(
            "concat",
            &[values[0], values[3]],
            &[kinds[0].clone(), kinds[3].clone()],
        )?;
        for index in [1, 2] {
            crate::numeric_cast::validate(&numeric_kind(values[index], &kinds[index])?, Kind::Int)?;
        }
        return Ok(Kind::Varchar(65535));
    }
    if name == "substring_index" || (name == "locate" && values.len() == 3) {
        validate("concat", &values[..2], &kinds[..2])?;
        let kind = numeric_kind(values[2], &kinds[2])?;
        if boolean_literal(values[2]) || (!kind.is_number() && !kind.is_text()) {
            return Err(Error::unsupported(
                "string search count conversion is not implemented",
            ));
        }
        return Ok(if name == "locate" {
            Kind::Int
        } else {
            Kind::Varchar(65535)
        });
    }
    let slicing = matches!(name, "substring" | "substr" | "mid" | "left" | "right");
    let strings = if slicing { &kinds[..1] } else { kinds };
    if strings.iter().any(|kind| {
        !kind.is_binary()
            && !kind.is_number()
            && !matches!(
                kind,
                Kind::Bool
                    | Kind::Text
                    | Kind::Char(_)
                    | Kind::Varchar(_)
                    | Kind::Date
                    | Kind::DateTime(_)
                    | Kind::Timestamp(_)
                    | Kind::Time(_)
            )
    }) {
        return Err(Error::unsupported(
            "string function conversion for this type is not implemented",
        ));
    }
    if slicing {
        for (value, kind) in values[1..].iter().zip(&kinds[1..]) {
            let kind = numeric_kind(value, kind)?;
            crate::numeric_cast::validate(&kind, Kind::Int)?;
        }
    }
    Ok(match name {
        "length" | "octet_length" => Kind::Int,
        "char_length" | "lengthutf8" => Kind::Uint64,
        "instr" | "locate" | "position" => Kind::Int,
        "strcmp" => Kind::Int8,
        "ascii" => Kind::Uint8,
        "ord" => Kind::Int,
        "unhex" => Kind::Blob,
        "find_in_set" | "findinset" => Kind::Uint64,
        "empty" | "startswith" | "endswith" => Kind::Bool,
        "substring" | "substr" | "mid" => match &kinds[0] {
            // MO's CHAR overload returns the default CHAR type, not the
            // source width. Binary inputs prefer the BLOB overload.
            Kind::Char(_) => Kind::Char(255),
            Kind::Text if values.len() == 3 => Kind::Text,
            kind if kind.is_binary() => Kind::Blob,
            _ => Kind::Varchar(65535),
        },
        _ => Kind::Varchar(65535),
    })
}

fn text(value: Cell) -> Result<Option<String>> {
    match value {
        Cell::Null => Ok(None),
        Cell::Text(value) | Cell::Date(value) => Ok(Some(value)),
        Cell::Binary(value) => unicode_text(&value).map(Some),
        Cell::Int(value) => Ok(Some(value.to_string())),
        Cell::UInt(value) => Ok(Some(value.to_string())),
        _ => Err(Error::unsupported(
            "string function conversion for this type is not implemented",
        )),
    }
}

fn bytes(value: Cell) -> Result<Option<Vec<u8>>> {
    match value {
        Cell::Binary(value) => Ok(Some(value)),
        value => Ok(text(value)?.map(String::into_bytes)),
    }
}

// Go's []rune replaces each invalid byte, including every byte of a truncated
// sequence. Rust's from_utf8_lossy groups some errors, so use std's UTF-8 chunks.
fn unicode_text(value: &[u8]) -> Result<String> {
    let mut result = String::new();
    for chunk in value.utf8_chunks() {
        append(&mut result, chunk.valid())?;
        for _ in chunk.invalid() {
            append(&mut result, "\u{fffd}")?;
        }
    }
    Ok(result)
}

pub(crate) fn byte_cell(value: Vec<u8>) -> Cell {
    match String::from_utf8(value) {
        Ok(value) => Cell::Text(value),
        Err(error) => Cell::Binary(error.into_bytes()),
    }
}

pub(crate) fn append_bytes(result: &mut Vec<u8>, value: &[u8]) -> Result<()> {
    if result
        .len()
        .checked_add(value.len())
        .is_none_or(|n| n > MAX_RESULT)
    {
        return Err(Error::resource("string expression exceeds 4 MiB"));
    }
    result.extend_from_slice(value);
    Ok(())
}

pub(crate) fn append(result: &mut String, value: &str) -> Result<()> {
    if result
        .len()
        .checked_add(value.len())
        .is_none_or(|n| n > MAX_RESULT)
    {
        return Err(Error::resource("string expression exceeds 4 MiB"));
    }
    result.push_str(value);
    Ok(())
}

// Fixed MO func_unary.go::Md5/SHA1Func and func_binary.go::SHA2Func use
// standard digests over the converted bytes and lowercase hex, returning
// VARCHAR. RustCrypto supplies the algorithms; no authentication state is used.
fn digest(name: &str, value: &[u8], bits: i64) -> Result<Cell> {
    use sha1::Digest;
    // Bound one non-interruptible hash to the existing expression byte budget.
    if value.len() > MAX_RESULT {
        return Err(Error::resource("digest input exceeds 4 MiB"));
    }
    let result = match name {
        "md5" => format!("{:x}", md5::Md5::digest(value)),
        "sha" | "sha1" => format!("{:x}", sha1::Sha1::digest(value)),
        "sha2" => match bits {
            0 | 256 => format!("{:x}", sha2::Sha256::digest(value)),
            224 => format!("{:x}", sha2::Sha224::digest(value)),
            384 => format!("{:x}", sha2::Sha384::digest(value)),
            512 => format!("{:x}", sha2::Sha512::digest(value)),
            _ => return Ok(Cell::Null),
        },
        _ => unreachable!("validated digest function"),
    };
    Ok(Cell::Text(result))
}

fn hex_bytes(value: &[u8]) -> Result<Cell> {
    use std::fmt::Write;
    let length = value
        .len()
        .checked_mul(2)
        .filter(|length| *length <= MAX_RESULT)
        .ok_or_else(|| Error::resource("HEX result exceeds 4 MiB"))?;
    let mut result = String::with_capacity(length);
    for byte in value {
        write!(&mut result, "{byte:02X}").expect("writing to String cannot fail");
    }
    Ok(Cell::Text(result))
}

// MatrixOne f964de9bf3494da9afed7e001f0b44ba23b6f8eb,
// func_unary.go::OrdString/unhexToBytes and func_builtin.go::builtInChar.
// Copyright 2021 - 2022 Matrix Origin, Apache-2.0 (see LICENSE and NOTICE).
fn ord(value: &[u8]) -> i64 {
    if value.is_empty() {
        return 0;
    }
    // DecodeRune consumes one byte for an invalid leading UTF-8 sequence.
    let size = value
        .utf8_chunks()
        .next()
        .and_then(|chunk| chunk.valid().chars().next())
        .map_or(1, char::len_utf8);
    value[..size]
        .iter()
        .enumerate()
        .map(|(i, byte)| i64::from(*byte) << (8 * i))
        .sum()
}

fn unhex(value: &[u8]) -> Result<Cell> {
    // DecodeString rejects whitespace, prefixes and non-ASCII digits.
    if !value.iter().all(u8::is_ascii_hexdigit) {
        return Ok(Cell::Null);
    }
    let size = value.len().div_ceil(2);
    if size > MAX_RESULT {
        return Err(Error::resource("UNHEX result exceeds 4 MiB"));
    }
    let text = std::str::from_utf8(value).expect("hex digits are ASCII");
    let mut result = Vec::with_capacity(size);
    let offset = value.len() % 2;
    if offset == 1 {
        result.push(u8::from_str_radix(&text[..1], 16).expect("validated hex digit"));
    }
    for i in (offset..value.len()).step_by(2) {
        result.push(u8::from_str_radix(&text[i..i + 2], 16).expect("validated hex pair"));
    }
    Ok(Cell::Binary(result))
}

fn slice_index(value: Cell) -> Result<Option<i64>> {
    match crate::numeric_cast::cast(value, &Kind::Int)? {
        Cell::Null => Ok(None),
        Cell::Int(value) => Ok(Some(value)),
        _ => unreachable!("signed integer cast returned a non-integer"),
    }
}

// Adapted from MatrixOne f964de9bf3494da9afed7e001f0b44ba23b6f8eb,
// pkg/sql/plan/function/func_unary.go::QuoteString and func_binary.go::Insert.
// Copyright 2022 Matrix Origin, Apache-2.0 (see LICENSE and NOTICE).
fn quote(value: &[u8]) -> Result<Cell> {
    let mut result = String::new();
    append(&mut result, "'")?;
    for ch in unicode_text(value)?.chars() {
        let escaped = match ch {
            '\'' => "''",
            '\\' => "\\\\",
            '\n' => "\\n",
            '\r' => "\\r",
            '\t' => "\\t",
            '\0' => "\\0",
            '\u{1a}' => "\\Z",
            _ => {
                append(&mut result, ch.encode_utf8(&mut [0; 4]))?;
                continue;
            }
        };
        append(&mut result, escaped)?;
    }
    append(&mut result, "'")?;
    Ok(Cell::Text(result))
}

fn insert(value: &[u8], position: i64, length: i64, replacement: &[u8]) -> Result<Cell> {
    let source = unicode_text(value)?;
    let count = source.chars().count();
    let mut result = Vec::new();
    if position <= 0 || position as u64 > count as u64 {
        append_bytes(&mut result, value)?;
    } else {
        let start = source
            .char_indices()
            .nth((position - 1) as usize)
            .unwrap()
            .0;
        // Iterate only the remaining characters, avoiding MO's pos+len overflow.
        let take = if length > 0 {
            usize::try_from(length).unwrap_or(usize::MAX)
        } else {
            0
        };
        let end = source[start..]
            .char_indices()
            .nth(take)
            .map_or(source.len(), |(i, _)| start + i);
        append_bytes(&mut result, &source.as_bytes()[..start])?;
        append_bytes(&mut result, replacement)?;
        append_bytes(&mut result, &source.as_bytes()[end..])?;
    }
    Ok(byte_cell(result))
}

fn slice(value: &str, start: i64, length: Option<i64>) -> &str {
    let count = value.chars().count();
    let offset = if start > 0 {
        usize::try_from(start - 1).ok().filter(|n| *n < count)
    } else if start < 0 {
        usize::try_from(start.unsigned_abs())
            .ok()
            .filter(|n| *n <= count)
            .map(|n| count - n)
    } else {
        None
    };
    let Some(offset) = offset else { return "" };
    let take = match length {
        Some(n) if n <= 0 => 0,
        Some(n) => usize::try_from(n).unwrap_or(usize::MAX).min(count - offset),
        None => count - offset,
    };
    let first = value
        .char_indices()
        .nth(offset)
        .map_or(value.len(), |(i, _)| i);
    let last = value[first..]
        .char_indices()
        .nth(take)
        .map_or(value.len(), |(i, _)| first + i);
    &value[first..last]
}

fn pad(value: &str, length: i64, fill: &str, left: bool) -> Result<Cell> {
    const MAX_VARCHAR: i64 = 65535;
    if !(0..=MAX_VARCHAR).contains(&length) {
        return Ok(Cell::Null);
    }
    let target = length as usize;
    let current = value.chars().count();
    if target <= current {
        return Ok(Cell::Text(slice(value, 1, Some(length)).to_owned()));
    }
    if fill.is_empty() {
        return Ok(Cell::Text(String::new()));
    }
    let mut result = String::new();
    if !left {
        append(&mut result, value)?;
    }
    for c in fill.chars().cycle().take(target - current) {
        append(&mut result, c.encode_utf8(&mut [0; 4]))?;
    }
    if left {
        append(&mut result, value)?;
    }
    Ok(Cell::Text(result))
}

fn repeat(value: &[u8], count: i64) -> Cell {
    if count <= 0 || value.is_empty() {
        return Cell::Text(String::new());
    }
    let Some(count) = usize::try_from(count).ok() else {
        return Cell::Null;
    };
    if value.len().checked_mul(count).is_none_or(|n| n > 65535) {
        return Cell::Null;
    }
    byte_cell(value.repeat(count))
}

fn space(value: Cell) -> Result<Cell> {
    let count = match value {
        Cell::Null => return Ok(Cell::Null),
        Cell::UInt(n) => n,
        value => slice_index(value)?.expect("NULL was handled above").max(0) as u64,
    };
    if count > 8000 {
        return Err(Error::new(
            20301,
            "HY000",
            "invalid input: the space count is greater than max allowed value 8000",
        ));
    }
    Ok(Cell::Text(" ".repeat(count as usize)))
}

// Preserve direct decimal literals before the general evaluator classifies
// them as DOUBLE. Over-wide integers also need the count type's range error.
pub(crate) fn expansion_value<'a, F>(expr: &'a Expr, eval: &F) -> Result<Cell>
where
    F: Fn(&'a Expr) -> Result<Cell>,
{
    if let Some(value) = crate::decimal::literal(expr)
        && !value.contains(['e', 'E'])
    {
        if !value.contains('.') {
            if let Ok(n) = value.parse::<i64>() {
                return Ok(Cell::Int(n));
            }
            if let Ok(n) = value.parse::<u64>() {
                return Ok(Cell::UInt(n));
            }
            return crate::decimal::coerce(Cell::Text(value), 65, 0);
        }
        let scale = value.split_once('.').unwrap().1.len();
        if scale > 38 {
            return Err(Error::unsupported(
                "string expansion literal scale over 38 is not implemented",
            ));
        }
        return crate::decimal::coerce(Cell::Text(value), 65, scale);
    }
    eval(expr)
}

pub(crate) fn expansion_text(
    value: Cell,
    kind: &Kind,
    zone: &crate::time_zone::TimeZone,
) -> Result<Option<String>> {
    let value = match value {
        Cell::Binary(value) => unicode_text(&value)?,
        Cell::Decimal(value) => value,
        Cell::DateTime(mut value) | Cell::Timestamp(mut value) => {
            let scale = match kind {
                Kind::DateTime(scale) => *scale,
                Kind::Timestamp(scale) => {
                    value = crate::timestamp::display(&value, zone)?;
                    *scale
                }
                _ => return Err(bad("invalid datetime type")),
            };
            value.truncate(if scale == 0 { 19 } else { 20 + scale });
            value
        }
        Cell::Time(value) => {
            let Kind::Time(scale) = kind else {
                return Err(bad("invalid TIME type"));
            };
            crate::time::format(value, *scale)
        }
        Cell::Float(value) => {
            if !value.is_finite() {
                return Err(Error::unsupported(
                    "non-finite string expansion input is not implemented",
                ));
            }
            // Match MO floatToBytes, including FLOAT's own shortest precision.
            let scientific = value.abs() >= 1e15 || (value != 0.0 && value.abs() < 1e-13);
            if scientific {
                let raw = if *kind == Kind::Float32 {
                    format!("{:E}", value as f32)
                } else {
                    format!("{value:E}")
                };
                let (number, exponent) = raw.split_once('E').unwrap();
                format!("{number}E{:+03}", exponent.parse::<i32>().unwrap())
            } else if *kind == Kind::Float32 {
                (value as f32).to_string()
            } else {
                value.to_string()
            }
        }
        value => return text(value),
    };
    Ok(Some(value))
}

pub(crate) fn expansion_bytes(
    value: Cell,
    kind: &Kind,
    zone: &crate::time_zone::TimeZone,
) -> Result<Option<Vec<u8>>> {
    match value {
        Cell::Binary(value) => Ok(Some(value)),
        value => Ok(expansion_text(value, kind, zone)?.map(String::into_bytes)),
    }
}

pub(crate) fn evaluate_binary(
    value: Cell,
    kind: &Kind,
    zone: &crate::time_zone::TimeZone,
) -> Result<Cell> {
    Ok(match expansion_bytes(value, kind, zone)? {
        None => Cell::Null,
        Some(mut value) => {
            value.truncate(255);
            Cell::Binary(value)
        }
    })
}

pub(crate) fn evaluate_expansion<'a, F>(
    name: &str,
    values: &[&'a Expr],
    kinds: &[Kind],
    zone: &crate::time_zone::TimeZone,
    eval: F,
) -> Result<Cell>
where
    F: Fn(&'a Expr) -> Result<Cell>,
{
    validate(name, values, kinds)?;
    let index = usize::from(name != "space");
    let input = if name == "space" {
        None
    } else {
        Some(expansion_bytes(
            expansion_value(values[0], &eval)?,
            &kinds[0],
            zone,
        )?)
    };
    let count = numeric_value(values[index], &eval)?;
    let count = match count {
        Cell::Decimal(value) => crate::decimal::integer(&value, name == "space")?,
        Cell::UInt(_) | Cell::Int(_) | Cell::Null if name == "space" => count,
        value => crate::numeric_cast::cast(value, &Kind::Int)?,
    };
    if name == "space" {
        return space(count);
    }
    let fill = if values.len() == 3 {
        expansion_text(expansion_value(values[2], &eval)?, &kinds[2], zone)?
    } else {
        None
    };
    let (Some(Some(input)), Cell::Int(count)) = (input, count) else {
        return Ok(Cell::Null);
    };
    match name {
        "repeat" => Ok(repeat(&input, count)),
        "lpad" | "rpad" => match fill {
            Some(fill) => pad(&unicode_text(&input)?, count, &fill, name == "lpad"),
            None => Ok(Cell::Null),
        },
        _ => unreachable!(),
    }
}

// The pinned Unicode 15 data also contains full mappings. Go's unicode.ToUpper
// uses a simple, one-codepoint mapping; some Greek characters have a simple
// uppercase in the titlecase slot even when their full uppercase expands.
fn simple_upper(c: char) -> char {
    let upper = unicode_case_mapping::to_uppercase(c);
    let mapped = if upper[0] == 0 {
        0
    } else if upper[1] == 0 {
        upper[0]
    } else {
        let title = unicode_case_mapping::to_titlecase(c);
        if title[1] == 0 { title[0] } else { 0 }
    };
    char::from_u32(mapped).filter(|c| *c != '\0').unwrap_or(c)
}

fn simple_lower(c: char) -> char {
    let lower = unicode_case_mapping::to_lowercase(c)[0];
    char::from_u32(lower).filter(|c| *c != '\0').unwrap_or(c)
}

// Adapted from MatrixOne f964de9bf3494da9afed7e001f0b44ba23b6f8eb,
// func_unary.go::SoundexString. Copyright 2021 - 2022 Matrix Origin,
// Apache-2.0 (see LICENSE and NOTICE).
fn soundex(value: &[u8]) -> Result<Cell> {
    if value.len() > MAX_RESULT {
        return Err(Error::resource("SOUNDEX input exceeds 4 MiB"));
    }
    // Go's simple uppercase can turn non-ASCII ı/ſ into I/S. Invalid UTF-8
    // becomes U+FFFD there and never contributes an ASCII letter.
    let mut letters = value
        .utf8_chunks()
        .flat_map(|chunk| chunk.valid().chars())
        .map(simple_upper)
        .filter(|c| c.is_ascii_uppercase());
    let mut result = [b'0'; 4];
    let Some(first) = letters.next() else {
        return Ok(Cell::Text("0000".into()));
    };
    result[0] = first as u8;
    let mut length = 1;
    // Fixed MO does not seed this from the first letter or reset it on vowels,
    // H/W, punctuation or other skipped characters.
    let mut last = 0;
    for c in letters {
        let code = match c {
            'B' | 'F' | 'P' | 'V' => b'1',
            'C' | 'G' | 'J' | 'K' | 'Q' | 'S' | 'X' | 'Z' => b'2',
            'D' | 'T' => b'3',
            'L' => b'4',
            'M' | 'N' => b'5',
            'R' => b'6',
            _ => continue,
        };
        if code == last {
            continue;
        }
        result[length] = code;
        last = code;
        length += 1;
        if length == 4 {
            break;
        }
    }
    Ok(Cell::Text(
        String::from_utf8(result.into()).expect("SOUNDEX output is ASCII"),
    ))
}

// MatrixOne f964de9bf3494da9afed7e001f0b44ba23b6f8eb,
// func_unary.go::encodeByAES/decodeByAES/generateInitializationVector.
// Copyright 2021 - 2022 Matrix Origin, Apache-2.0 (see LICENSE and NOTICE).
fn encode_decode(name: &str, mut value: Vec<u8>, key: &[u8]) -> Result<Cell> {
    use aes::cipher::{KeyIvInit, StreamCipher};
    use sha2::{Digest, Sha256};

    if value.len() > MAX_RESULT || key.len() > MAX_RESULT {
        return Err(Error::resource("ENCODE/DECODE input or key exceeds 4 MiB"));
    }
    let fixed_key = Sha256::digest(key);
    let mut iv = Sha256::new();
    iv.update(key);
    // Fixed MO includes only the low byte of the input's byte length.
    iv.update([value.len() as u8]);
    let iv = iv.finalize();
    let mut stream = ctr::Ctr128BE::<aes::Aes256>::new(&fixed_key, iv[..16].into());
    stream
        .try_apply_keystream(&mut value)
        .map_err(|_| Error::resource("ENCODE/DECODE counter exhausted"))?;
    Ok(if name == "encode" {
        Cell::Binary(value)
    } else {
        byte_cell(value)
    })
}

// MatrixOne f964de9bf3494da9afed7e001f0b44ba23b6f8eb,
// func_builtin.go::parseUUIDString/uuidToBin/unswapUUIDTimeParts.
// Copyright 2021 - 2022 Matrix Origin, Apache-2.0 (see LICENSE and NOTICE).
fn parse_uuid(value: &[u8]) -> Option<[u8; 16]> {
    let value = match value.len() {
        38 if value[0] == b'{' && value[37] == b'}' => &value[1..37],
        32 | 36 => value,
        _ => return None,
    };
    let mut hex = [0; 32];
    let mut count = 0;
    for (i, &byte) in value.iter().enumerate() {
        if value.len() == 36 && matches!(i, 8 | 13 | 18 | 23) {
            if byte != b'-' {
                return None;
            }
        } else {
            if !byte.is_ascii_hexdigit() {
                return None;
            }
            hex[count] = byte;
            count += 1;
        }
    }
    let mut result = [0; 16];
    for (dst, pair) in result.iter_mut().zip(hex.chunks_exact(2)) {
        *dst = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
    }
    Some(result)
}
fn swap_uuid(value: [u8; 16], inverse: bool) -> [u8; 16] {
    let order = if inverse {
        [4, 5, 6, 7, 2, 3, 0, 1, 8, 9, 10, 11, 12, 13, 14, 15]
    } else {
        [6, 7, 4, 5, 0, 1, 2, 3, 8, 9, 10, 11, 12, 13, 14, 15]
    };
    std::array::from_fn(|i| value[order[i]])
}
fn uuid_text(value: &[u8; 16]) -> String {
    use std::fmt::Write;
    let mut text = String::with_capacity(36);
    for (i, byte) in value.iter().enumerate() {
        if matches!(i, 4 | 6 | 8 | 10) {
            text.push('-');
        }
        write!(&mut text, "{byte:02x}").unwrap();
    }
    text
}

// This getter differs from ordinary CAST and BOOL assignment: text is trimmed,
// malformed text is an error, and fractional/non-finite values can be true.
fn uuid_flag_text(value: &str) -> Result<bool> {
    if value.len() > MAX_RESULT {
        return Err(Error::resource("UUID swap flag exceeds 4 MiB"));
    }
    let original = value;
    let value = value.trim();
    let lower = value.to_ascii_lowercase();
    if lower.contains('_') || lower.trim_start_matches(['+', '-']).starts_with("0x") {
        return Err(Error::unsupported(
            "hexadecimal or separated UUID swap flag text is not implemented",
        ));
    }
    if lower == "nan"
        || matches!(
            lower.as_str(),
            "inf" | "+inf" | "-inf" | "infinity" | "+infinity" | "-infinity"
        )
    {
        return Ok(true);
    }
    value
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite())
        .map(|v| v != 0.0)
        .ok_or_else(|| {
            Error::new(
                20301,
                "HY000",
                format!("invalid input: '{original}' cannot be converted into boolean value"),
            )
        })
}

fn uuid_swap_flag(value: Cell) -> Result<Option<bool>> {
    Ok(Some(match value {
        Cell::Null => return Ok(None),
        Cell::Int(value) => value != 0,
        Cell::UInt(value) => value != 0,
        Cell::Float(value) => value != 0.0,
        // DECIMAL cells contain normalized fixed-point text. Testing digits
        // preserves the exact nonzero predicate without float rounding.
        Cell::Decimal(value) => value.bytes().any(|b| matches!(b, b'1'..=b'9')),
        Cell::Text(value) => uuid_flag_text(&value)?,
        Cell::Binary(value) => uuid_flag_text(&unicode_text(&value)?)?,
        _ => {
            return Err(Error::unsupported(
                "UUID swap flag conversion is not implemented",
            ));
        }
    }))
}

fn evaluate_uuid<'a, F>(
    name: &str,
    values: &[&'a Expr],
    kinds: &[Kind],
    zone: &crate::time_zone::TimeZone,
    eval: F,
) -> Result<Cell>
where
    F: Fn(&'a Expr) -> Result<Cell>,
{
    let source = expansion_bytes(expansion_value(values[0], &eval)?, &kinds[0], zone)?;
    let flag = values
        .get(1)
        .map(|v| expansion_value(v, &eval))
        .transpose()?;
    let Some(source) = source else {
        return Ok(Cell::Null);
    };
    if source.len() > MAX_RESULT {
        return Err(Error::resource("UUID input exceeds 4 MiB"));
    }
    let swap = match flag.map(uuid_swap_flag).transpose()? {
        Some(None) => return Ok(Cell::Null),
        Some(Some(value)) => value,
        None => false,
    };
    if name == "is_uuid" {
        return Ok(Cell::Int(i64::from(parse_uuid(&source).is_some())));
    }
    if name == "uuid_to_bin" {
        let uuid = parse_uuid(&source).ok_or_else(|| {
            Error::new(
                20203,
                "HY000",
                format!(
                    "invalid argument uuid_to_bin, bad value {}",
                    String::from_utf8_lossy(&source)
                ),
            )
        })?;
        return Ok(Cell::Binary(
            if swap { swap_uuid(uuid, false) } else { uuid }.to_vec(),
        ));
    }
    let uuid: [u8; 16] = source.as_slice().try_into().map_err(|_| {
        Error::new(
            20203,
            "HY000",
            format!("invalid argument bin_to_uuid, bad value {}", source.len()),
        )
    })?;
    Ok(Cell::Text(uuid_text(&if swap {
        swap_uuid(uuid, true)
    } else {
        uuid
    })))
}

fn replace_bytes(value: &[u8], from: &[u8], to: &[u8]) -> Result<Cell> {
    if from.is_empty() {
        let mut result = Vec::new();
        append_bytes(&mut result, value)?;
        return Ok(byte_cell(result));
    }
    let finder = memchr::memmem::Finder::new(from);
    let count = finder.find_iter(value).count();
    let size = value.len() - count * from.len();
    let size = count
        .checked_mul(to.len())
        .and_then(|growth| size.checked_add(growth))
        .filter(|size| *size <= MAX_RESULT)
        .ok_or_else(|| Error::resource("REPLACE result exceeds 4 MiB"))?;
    let mut result = Vec::with_capacity(size);
    let mut start = 0;
    for offset in finder.find_iter(value) {
        result.extend_from_slice(&value[start..offset]);
        result.extend_from_slice(to);
        start = offset + from.len();
    }
    result.extend_from_slice(&value[start..]);
    Ok(byte_cell(result))
}

fn substring_index(value: &[u8], delimiter: &[u8], count: i64) -> Result<Cell> {
    if delimiter.is_empty() || count == 0 {
        return Ok(Cell::Text(String::new()));
    }
    let finder = memchr::memmem::Finder::new(delimiter);
    let part = if count > 0 {
        let end = finder.find_iter(value).nth(count as usize - 1);
        &value[..end.unwrap_or(value.len())]
    } else {
        // Split from the left even when selecting a suffix: right-to-left
        // matching changes the result for overlapping delimiters.
        let parts = finder.find_iter(value).count() + 1;
        let wanted = count.unsigned_abs();
        if wanted >= parts as u64 {
            value
        } else {
            let offset = finder
                .find_iter(value)
                .nth(parts - wanted as usize - 1)
                .unwrap();
            &value[offset + delimiter.len()..]
        }
    };
    let mut result = Vec::new();
    append_bytes(&mut result, part)?;
    Ok(byte_cell(result))
}

fn search_count(value: Cell, truncate: bool) -> Result<Cell> {
    let value = match value {
        Cell::Decimal(value) if truncate => Cell::Float(
            value
                .parse()
                .map_err(|_| bad("invalid SUBSTRING_INDEX count"))?,
        ),
        Cell::Decimal(value) => return crate::decimal::integer(&value, false),
        value => value,
    };
    if truncate {
        match value {
            // Rust float-to-int saturates and truncates; these are getCount's
            // rules, rather than the rounded signed CAST used by LOCATE.
            Cell::Float(value) if value.is_finite() => return Ok(Cell::Int(value as i64)),
            Cell::UInt(value) => return Ok(Cell::Int(value.min(i64::MAX as u64) as i64)),
            _ => {}
        }
    }
    crate::numeric_cast::cast(value, &Kind::Int)
}

fn mapped_text(value: &[u8], upper: bool) -> Result<String> {
    let mut result = String::new();
    for ch in unicode_text(value)?.chars() {
        let ch = if upper {
            simple_upper(ch)
        } else {
            simple_lower(ch)
        };
        append(&mut result, ch.encode_utf8(&mut [0; 4]))?;
    }
    Ok(result)
}

fn instr(value: &[u8], needle: &[u8]) -> Result<i64> {
    if value.is_ascii() && !needle.is_ascii() {
        return Ok(0);
    }
    let value = mapped_text(value, false)?;
    let needle = mapped_text(needle, false)?;
    Ok(value
        .find(&needle)
        .map_or(0, |offset| value[..offset].chars().count() as i64 + 1))
}

fn locate(value: &[u8], needle: &[u8], position: Option<i64>) -> Result<i64> {
    let value = mapped_text(value, true)?;
    let needle = mapped_text(needle, true)?;
    let start = if let Some(position) = position {
        let Some(start) = position.checked_sub(1) else {
            return Ok(0);
        };
        // Preserve MO's byte-length guard, including empty needles on Unicode
        // strings, before interpreting the start as a character position.
        if start < 0 || start > value.len() as i64 - needle.len() as i64 {
            return Ok(0);
        }
        start as usize
    } else {
        0
    };
    if needle.is_empty() {
        return Ok(start as i64 + 1);
    }
    let offset = value
        .char_indices()
        .nth(start)
        .map_or(value.len(), |(i, _)| i);
    let tail = &value[offset..];
    Ok(tail
        .find(&needle)
        .map_or(0, |i| (start + tail[..i].chars().count() + 1) as i64))
}

fn bin(value: Cell) -> Result<Cell> {
    let value = match value {
        Cell::Decimal(value) => Cell::Float(value.parse().map_err(|_| bad("invalid BIN decimal"))?),
        Cell::Text(_) => crate::numeric_cast::cast(value, &Kind::Int)?,
        value => value,
    };
    let number = match value {
        Cell::Null => return Ok(Cell::Null),
        Cell::Int(value) => value as u64,
        Cell::UInt(value) => value,
        Cell::Float(value) => {
            if !value.is_finite() || value < i64::MIN as f64 || value >= -(i64::MIN as f64) {
                return Err(Error::new(
                    20301,
                    "HY000",
                    "invalid input: The input value is out of range",
                ));
            }
            (value as i64) as u64
        }
        _ => {
            return Err(Error::unsupported(
                "BIN input conversion is not implemented",
            ));
        }
    };
    Ok(Cell::Text(format!("{number:b}")))
}

// CONV requires constant INT64 bases in fixed MO. Keep a deliberately bounded
// constant expression subset; column/variable/function bases are not row-wise.
fn conv_constant(expr: &Expr) -> bool {
    use sqlparser::ast::{BinaryOperator, UnaryOperator};
    match expr {
        Expr::Value(
            Value::Number(..)
            | Value::Null
            | Value::SingleQuotedString(_)
            | Value::DoubleQuotedString(_),
        ) => true,
        Expr::Nested(expr) | Expr::Cast { expr, .. } => conv_constant(expr),
        Expr::UnaryOp {
            op: UnaryOperator::Plus | UnaryOperator::Minus,
            expr,
        } => conv_constant(expr),
        Expr::BinaryOp {
            left,
            op: BinaryOperator::Plus | BinaryOperator::Minus | BinaryOperator::Multiply,
            right,
        } => conv_constant(left) && conv_constant(right),
        _ => false,
    }
}

// Fixed MO f964de9bf3494da9afed7e001f0b44ba23b6f8eb,
// func_binary.go::convString/formatSignedToBase/conv*Direct.
// Copyright 2021 - 2022 Matrix Origin, Apache-2.0 (LICENSE and NOTICE).
fn conv_text(value: &[u8], from: u32) -> Result<Option<u64>> {
    if value.len() > MAX_RESULT {
        return Err(Error::resource("CONV input exceeds 4 MiB"));
    }
    let Ok(value) = std::str::from_utf8(value) else {
        return Ok(None);
    };
    let value = value.trim();
    Ok(i64::from_str_radix(value, from)
        .map(|n| n as u64)
        .ok()
        .or_else(|| {
            // Go ParseUint rejects both signs, unlike Rust's unsigned parser.
            if value.starts_with(['+', '-']) {
                None
            } else {
                u64::from_str_radix(value, from).ok()
            }
        }))
}

fn format_base(mut number: u64, base: u32) -> Cell {
    let mut result = [0u8; 64];
    let mut start = result.len();
    loop {
        start -= 1;
        result[start] = b"0123456789abcdefghijklmnopqrstuvwxyz"[(number % base as u64) as usize];
        number /= base as u64;
        if number == 0 {
            break;
        }
    }
    // Every written byte comes from the ASCII alphabet above.
    Cell::Text(String::from_utf8(result[start..].to_vec()).unwrap())
}

fn evaluate_conv<'a, F>(values: &[&'a Expr], eval: F) -> Result<Cell>
where
    F: Fn(&'a Expr) -> Result<Cell>,
{
    let from = slice_index(expansion_value(values[1], &eval)?)?;
    let to = slice_index(expansion_value(values[2], &eval)?)?;
    let (Some(from), Some(to)) = (from, to) else {
        return Ok(Cell::Null);
    };
    if !(2..=36).contains(&from) || !(2..=36).contains(&to) {
        return Err(Error::new(
            20301,
            "HY000",
            format!(
                "invalid input: conv base must be between 2 and 36, got from_base={from}, to_base={to}"
            ),
        ));
    }
    let number = match eval(values[0])? {
        Cell::Null => None,
        Cell::Text(value) => conv_text(value.as_bytes(), from as u32)?,
        Cell::Binary(value) => conv_text(&value, from as u32)?,
        Cell::Int(value) => Some(value as u64),
        Cell::UInt(value) => Some(value),
        Cell::Float(value) => {
            // Go's conversion outside INT64 is implementation-dependent.
            if !value.is_finite() || value < i64::MIN as f64 || value >= -(i64::MIN as f64) {
                return Err(Error::unsupported(
                    "CONV float outside INT64 is not implemented",
                ));
            }
            Some(value as i64 as u64)
        }
        _ => return Err(Error::unsupported("CONV input type is not implemented")),
    };
    Ok(number.map_or(Cell::Null, |n| format_base(n, to as u32)))
}

fn evaluate_search<'a, F>(
    name: &str,
    values: &[&'a Expr],
    kinds: &[Kind],
    zone: &crate::time_zone::TimeZone,
    eval: F,
) -> Result<Cell>
where
    F: Fn(&'a Expr) -> Result<Cell>,
{
    let counted = name == "substring_index" || (name == "locate" && values.len() == 3);
    let strings = if counted { 2 } else { values.len() };
    let args = values[..strings]
        .iter()
        .zip(kinds)
        .map(|(value, kind)| expansion_bytes(expansion_value(value, &eval)?, kind, zone))
        .collect::<Result<Vec<_>>>()?;
    let count = if counted {
        search_count(numeric_value(values[2], &eval)?, name == "substring_index")?
    } else {
        Cell::Int(1)
    };
    if args.iter().any(Option::is_none) || count == Cell::Null {
        return Ok(Cell::Null);
    }
    let args = args
        .iter()
        .map(|arg| arg.as_deref().unwrap())
        .collect::<Vec<_>>();
    let Cell::Int(count) = count else {
        unreachable!()
    };
    Ok(match name {
        "replace" => return replace_bytes(args[0], args[1], args[2]),
        "substring_index" => return substring_index(args[0], args[1], count),
        "instr" => Cell::Int(instr(args[0], args[1])?),
        "strcmp" => Cell::Int(match args[0].cmp(args[1]) {
            std::cmp::Ordering::Less => -1,
            std::cmp::Ordering::Equal => 0,
            std::cmp::Ordering::Greater => 1,
        }),
        "ascii" => Cell::Int(i64::from(args[0].first().copied().unwrap_or(0))),
        "ord" => Cell::Int(ord(args[0])),
        "locate" | "position" => Cell::Int(locate(args[1], args[0], counted.then_some(count))?),
        "find_in_set" | "findinset" => Cell::UInt(
            args[1]
                .split(|b| *b == b',')
                .position(|part| part == args[0])
                .map_or(0, |i| i as u64 + 1),
        ),
        "empty" => Cell::Int(i64::from(args[0].is_empty())),
        "startswith" => Cell::Int(i64::from(args[0].starts_with(args[1]))),
        "endswith" => Cell::Int(i64::from(args[0].ends_with(args[1]))),
        _ => unreachable!(),
    })
}

// Adapted from MatrixOne f964de9bf3494da9afed7e001f0b44ba23b6f8eb,
// func_binary.go::Elt/FieldString/FieldNumber/MakeSet/ExportSet.
// Copyright 2021 - 2022 Matrix Origin, Apache-2.0 (see LICENSE and NOTICE).
fn set_mask(value: Cell) -> Result<Option<u64>> {
    match value {
        Cell::Null => Ok(None),
        Cell::UInt(value) => Ok(Some(value)),
        Cell::Decimal(_) => Err(Error::unsupported("DECIMAL set mask is not implemented")),
        Cell::Float(value) => {
            // MO's float getter truncates before reinterpreting as unsigned.
            // Refuse non-finite/out-of-range casts instead of relying on the
            // platform-dependent Go float-to-int conversion at those limits.
            if !value.is_finite() || value < i64::MIN as f64 || value >= -(i64::MIN as f64) {
                return Err(bad("set mask outside signed floating integer range"));
            }
            Ok(Some((value as i64) as u64))
        }
        value => slice_index(value).map(|n| n.map(|n| n as u64)),
    }
}

fn evaluate_set<'a, F>(
    name: &str,
    values: &[&'a Expr],
    kinds: &[Kind],
    zone: &crate::time_zone::TimeZone,
    eval: F,
) -> Result<Cell>
where
    F: Fn(&'a Expr) -> Result<Cell>,
{
    let number = numeric_value(values[0], &eval)?;
    let end = if name == "export_set" {
        values.len().min(4)
    } else {
        values.len()
    };
    // MO evaluates argument conversions before the selection operation.
    let strings = values[1..end]
        .iter()
        .zip(&kinds[1..end])
        .map(|(value, kind)| expansion_bytes(expansion_value(value, &eval)?, kind, zone))
        .collect::<Result<Vec<_>>>()?;
    let mut result = Vec::new();
    if name == "elt" {
        let index = match number {
            Cell::UInt(n) => Some(n),
            n => slice_index(n)?.and_then(|n| u64::try_from(n).ok()),
        };
        let selected = index
            .filter(|n| *n > 0 && *n <= strings.len() as u64)
            .and_then(|n| strings[n as usize - 1].as_deref());
        let Some(selected) = selected else {
            return Ok(Cell::Null);
        };
        append_bytes(&mut result, selected)?;
    } else if name == "make_set" {
        let Some(mask) = set_mask(number)? else {
            return Ok(Cell::Null);
        };
        let mut selected = false;
        for (i, value) in strings.iter().take(64).enumerate() {
            if mask >> i & 1 == 1
                && let Some(value) = value
            {
                if selected {
                    append_bytes(&mut result, b",")?;
                }
                append_bytes(&mut result, value)?;
                selected = true;
            }
        }
    } else {
        let count = if values.len() == 5 {
            match numeric_value(values[4], &eval)? {
                Cell::UInt(n) => Some(n as i64),
                n => slice_index(n)?,
            }
        } else {
            None
        }
        .unwrap_or(64)
        .clamp(1, 64);
        let mask = set_mask(number)?;
        let (Some(mask), Some(on), Some(off)) = (mask, &strings[0], &strings[1]) else {
            return Ok(Cell::Null);
        };
        let sep = strings.get(2).and_then(Option::as_deref).unwrap_or(b",");
        for i in 0..count {
            if i > 0 {
                append_bytes(&mut result, sep)?;
            }
            append_bytes(&mut result, if mask >> i & 1 == 1 { on } else { off })?;
        }
    }
    Ok(
        if name != "export_set" && kinds[1..].iter().any(Kind::is_binary) {
            Cell::Binary(result)
        } else {
            byte_cell(result)
        },
    )
}

fn evaluate_field<'a, F>(values: &[&'a Expr], kinds: &[Kind], eval: F) -> Result<Cell>
where
    F: Fn(&'a Expr) -> Result<Cell>,
{
    let active: Vec<_> = values
        .iter()
        .zip(kinds)
        .filter(|(expr, _)| !crate::conditional::null_literal(expr))
        .map(|(expr, kind)| numeric_kind(expr, kind))
        .collect::<Result<_>>()?;
    let strings = active.iter().all(Kind::is_text);
    let exact = active
        .first()
        .is_some_and(|kind| kind.is_integer() && active.iter().all(|other| other == kind));
    let args = values
        .iter()
        .map(|value| {
            let value = numeric_value(value, &eval)?;
            if strings || exact {
                Ok(value)
            } else {
                crate::numeric_cast::cast(value, &Kind::Float)
            }
        })
        .collect::<Result<Vec<_>>>()?;
    let mut folded = Vec::new();
    if strings {
        for value in args.iter().cloned() {
            folded.push(
                bytes(value)?
                    .map(|s| {
                        unicode_text(&s).map(|s| {
                            s.chars()
                                .map(|c| {
                                    unicode_case_mapping::case_folded(c)
                                        .map_or(c as u32, |n| n.get())
                                })
                                .collect::<Vec<_>>()
                        })
                    })
                    .transpose()?,
            );
        }
    }
    let index = (1..args.len()).find(|&i| {
        if strings {
            folded[0].is_some() && folded[0] == folded[i]
        } else {
            args[0] != Cell::Null && args[i] != Cell::Null && args[0] == args[i]
        }
    });
    Ok(Cell::UInt(index.unwrap_or(0) as u64))
}

pub(crate) fn evaluate<'a, F>(
    name: &str,
    values: &[&'a Expr],
    kinds: &[Kind],
    zone: &crate::time_zone::TimeZone,
    eval: F,
) -> Result<Cell>
where
    F: Fn(&'a Expr) -> Result<Cell>,
{
    if !valid_arity(name, values.len()) {
        return Err(bad("invalid string function arguments"));
    }
    if matches!(name, "is_uuid" | "uuid_to_bin" | "bin_to_uuid") {
        return evaluate_uuid(name, values, kinds, zone, eval);
    }
    if matches!(name, "elt" | "make_set" | "export_set") {
        return evaluate_set(name, values, kinds, zone, eval);
    }
    if name == "field" {
        return evaluate_field(values, kinds, eval);
    }
    if name == "soundex" {
        return match expansion_bytes(expansion_value(values[0], &eval)?, &kinds[0], zone)? {
            Some(value) => soundex(&value),
            None => Ok(Cell::Null),
        };
    }
    if matches!(name, "encode" | "decode") {
        let value = expansion_bytes(expansion_value(values[0], &eval)?, &kinds[0], zone)?;
        let key = expansion_bytes(expansion_value(values[1], &eval)?, &kinds[1], zone)?;
        return match (value, key) {
            (Some(value), Some(key)) => encode_decode(name, value, &key),
            _ => Ok(Cell::Null),
        };
    }
    if matches!(name, "md5" | "sha" | "sha1" | "sha2") {
        let value = expansion_bytes(expansion_value(values[0], &eval)?, &kinds[0], zone)?;
        let bits = if name == "sha2" {
            slice_index(numeric_value(values[1], &eval)?)?
        } else {
            Some(0)
        };
        return match (value, bits) {
            (Some(value), Some(bits)) => digest(name, &value, bits),
            _ => Ok(Cell::Null),
        };
    }
    if name == "trim" {
        return trim(values, None, kinds, zone, eval);
    }
    if name == "binary" {
        return evaluate_binary(expansion_value(values[0], &eval)?, &kinds[0], zone);
    }
    if name == "bin" {
        return bin(numeric_value(values[0], &eval)?);
    }
    if name == "conv" {
        return evaluate_conv(values, eval);
    }
    if name == "char" {
        let mut result = Vec::new();
        let mut has_null = false;
        for value in values {
            let number = match numeric_value(value, &eval)? {
                // MO's integer getters preserve unsigned inputs, then convert
                // uint64 to int64 with two's-complement wrapping.
                Cell::UInt(value) => Some(value as i64),
                value => slice_index(value)?,
            };
            if let Some(number) = number {
                append_bytes(&mut result, &[if number < 0 { 0 } else { number as u8 }])?;
            } else {
                has_null = true;
            }
        }
        return Ok(if has_null {
            Cell::Null
        } else {
            byte_cell(result)
        });
    }
    if name == "unhex" {
        return match expansion_bytes(expansion_value(values[0], &eval)?, &kinds[0], zone)? {
            Some(value) => unhex(&value),
            None => Ok(Cell::Null),
        };
    }
    if name == "quote" {
        return match expansion_bytes(expansion_value(values[0], &eval)?, &kinds[0], zone)? {
            Some(value) => quote(&value),
            None => Ok(Cell::Null),
        };
    }
    if name == "insert" {
        let source = expansion_bytes(expansion_value(values[0], &eval)?, &kinds[0], zone)?;
        let position = slice_index(numeric_value(values[1], &eval)?)?;
        let length = slice_index(numeric_value(values[2], &eval)?)?;
        let replacement = expansion_bytes(expansion_value(values[3], &eval)?, &kinds[3], zone)?;
        return match (source, position, length, replacement) {
            (Some(source), Some(position), Some(length), Some(replacement)) => {
                insert(&source, position, length, &replacement)
            }
            _ => Ok(Cell::Null),
        };
    }
    if name == "format" {
        let mut args = Vec::new();
        for (value, kind) in values.iter().zip(kinds) {
            args.push(expansion_text(expansion_value(value, &eval)?, kind, zone)?);
        }
        let (Some(number), Some(scale)) = (&args[0], &args[1]) else {
            return Ok(Cell::Null);
        };
        let locale = args.get(2).and_then(Option::as_deref).unwrap_or("en_US");
        return crate::number_format::format(number, scale, locale).map(Cell::Text);
    }
    if matches!(
        name,
        "replace"
            | "ascii"
            | "ord"
            | "strcmp"
            | "instr"
            | "locate"
            | "position"
            | "substring_index"
            | "find_in_set"
            | "findinset"
            | "empty"
            | "startswith"
            | "endswith"
    ) {
        return evaluate_search(name, values, kinds, zone, eval);
    }
    if matches!(name, "oct" | "hex") {
        let value = if name == "oct" {
            numeric_value(values[0], &eval)?
        } else {
            expansion_value(values[0], &eval)?
        };
        let label = if name == "oct" { "OCT" } else { "HEX" };
        if name == "hex" {
            match &value {
                Cell::Text(value) => return hex_bytes(value.as_bytes()),
                Cell::Binary(value) => return hex_bytes(value),
                _ => {}
            }
        }
        // MO's fixed overload matcher prefers DECIMAL -> DOUBLE. OCT uses
        // printf's round-to-even; HEX uses math.Round (ties away from zero).
        let value = match value {
            Cell::Decimal(value) => Cell::Float(
                value
                    .parse()
                    .map_err(|_| bad(format!("invalid {label} decimal value")))?,
            ),
            value => value,
        };
        let number = match value {
            Cell::Null => return Ok(Cell::Null),
            Cell::Int(value) => value as u64,
            Cell::UInt(value) => value,
            Cell::Float(value) if name == "oct" => {
                // Match Go's printf + ParseInt/ParseUint, including signed zero
                // and exact rounding near the signed/unsigned boundaries.
                let rounded = format!("{value:.0}");
                if value < 0.0 {
                    rounded.parse::<i64>().map(|n| n as u64)
                } else {
                    rounded.parse::<u64>()
                }
                .map_err(|_| {
                    Error::new(
                        20101,
                        "HY000",
                        "internal error: the input value is out of integer range",
                    )
                })?
            }
            Cell::Text(value) if name == "oct" => oct_text(&value)?,
            Cell::Date(value) | Cell::DateTime(value) if name == "oct" => oct_year(&value)?,
            Cell::Timestamp(value) if name == "oct" => {
                oct_year(&crate::timestamp::display(&value, zone)?)?
            }
            Cell::Float(value) => {
                let rounded = value.round();
                if !rounded.is_finite() || rounded < i64::MIN as f64 || rounded >= u64::MAX as f64 {
                    return Err(bad(format!("{label} input is out of integer range")));
                }
                if rounded < 0.0 {
                    (rounded as i64) as u64
                } else {
                    rounded as u64
                }
            }
            _ => {
                return Err(Error::unsupported(format!(
                    "{label} for this input type is not implemented"
                )));
            }
        };
        return Ok(if name == "oct" {
            Cell::Decimal(format!("{number:o}"))
        } else {
            Cell::Text(format!("{number:X}"))
        });
    }
    let converted = |expr: &'a Expr| {
        let index = values
            .iter()
            .position(|value| std::ptr::eq(*value, expr))
            .unwrap();
        let string = match name {
            "substring" | "substr" | "mid" | "left" | "right" => index == 0,
            "split_part" => index < 2,
            _ => true,
        };
        if string {
            Ok(
                expansion_bytes(expansion_value(expr, &eval)?, &kinds[index], zone)?
                    .map_or(Cell::Null, byte_cell),
            )
        } else {
            numeric_value(expr, &eval)
        }
    };
    let eval = converted;
    if name == "split_part" {
        let value = bytes(eval(values[0])?)?;
        let separator = bytes(eval(values[1])?)?;
        let count = crate::numeric_cast::cast(eval(values[2])?, &Kind::Uint32)?;
        let (Some(value), Some(separator), Cell::Int(count)) = (value, separator, count) else {
            return Ok(Cell::Null);
        };
        if count == 0 {
            return Err(Error::new(
                20301,
                "HY000",
                "invalid input: split_part: field contains non-positive integer",
            ));
        }
        let part = if separator.is_empty() {
            // Go strings.SplitN with an empty separator splits UTF-8 codepoints,
            // without Rust str::split's extra leading/trailing empty fields.
            let mut wanted = count as usize;
            let mut offset = 0;
            let mut found = None;
            'chunks: for chunk in value.utf8_chunks() {
                for (position, ch) in chunk.valid().char_indices() {
                    wanted -= 1;
                    if wanted == 0 {
                        found = Some(&value[offset + position..offset + position + ch.len_utf8()]);
                        break 'chunks;
                    }
                }
                offset += chunk.valid().len();
                for _ in chunk.invalid() {
                    wanted -= 1;
                    if wanted == 0 {
                        found = Some(&value[offset..offset + 1]);
                        break 'chunks;
                    }
                    offset += 1;
                }
            }
            found
        } else {
            let mut rest = value.as_slice();
            let mut wanted = count;
            loop {
                let next = rest
                    .windows(separator.len())
                    .position(|part| part == separator);
                if wanted == 1 {
                    break Some(&rest[..next.unwrap_or(rest.len())]);
                }
                let Some(next) = next else {
                    break None;
                };
                rest = &rest[next + separator.len()..];
                wanted -= 1;
            }
        };
        return Ok(part.map_or(Cell::Null, |part| byte_cell(part.to_vec())));
    }
    if matches!(
        name,
        "length" | "octet_length" | "char_length" | "lengthutf8"
    ) {
        let Some(value) = bytes(eval(values[0])?)? else {
            return Ok(Cell::Null);
        };
        return Ok(if matches!(name, "length" | "octet_length") {
            Cell::Int(value.len() as i64)
        } else {
            Cell::UInt(
                value
                    .utf8_chunks()
                    .map(|c| c.valid().chars().count() + c.invalid().len())
                    .sum::<usize>() as u64,
            )
        });
    }
    if matches!(name, "substring" | "substr" | "mid" | "left" | "right") {
        let value = text(eval(values[0])?)?;
        let index = slice_index(eval(values[1])?)?;
        let length = if values.len() == 3 {
            Some(slice_index(eval(values[2])?)?)
        } else {
            None
        };
        let (Some(value), Some(index)) = (value, index) else {
            return Ok(Cell::Null);
        };
        if length == Some(None) {
            return Ok(Cell::Null);
        }
        let length = length.flatten();
        let part = match name {
            "left" => slice(&value, 1, Some(index)),
            "right" if index <= 0 => "",
            "right" if usize::try_from(index).unwrap_or(usize::MAX) >= value.chars().count() => {
                &value
            }
            "right" => slice(&value, -index, None),
            _ => slice(&value, index, length),
        };
        let mut result = String::new();
        append(&mut result, part)?;
        return Ok(
            if matches!(name, "substring" | "substr" | "mid") && kinds[0].is_binary() {
                Cell::Binary(result.into_bytes())
            } else {
                Cell::Text(result)
            },
        );
    }
    if matches!(
        name,
        "ltrim"
            | "rtrim"
            | "reverse"
            | "upper"
            | "to_upper"
            | "ucase"
            | "lower"
            | "to_lower"
            | "lcase"
    ) {
        if matches!(name, "ltrim" | "rtrim") {
            let Some(value) = bytes(eval(values[0])?)? else {
                return Ok(Cell::Null);
            };
            let mut part = value.as_slice();
            if name == "ltrim" {
                while let Some(rest) = part.strip_prefix(b" ") {
                    part = rest;
                }
            } else {
                while let Some(rest) = part.strip_suffix(b" ") {
                    part = rest;
                }
            }
            return Ok(byte_cell(part.to_vec()));
        }
        let Some(value) = text(eval(values[0])?)? else {
            return Ok(Cell::Null);
        };
        let mut result = String::new();
        match name {
            "ltrim" => append(&mut result, value.trim_start_matches(' '))?,
            "rtrim" => append(&mut result, value.trim_end_matches(' '))?,
            "reverse" => {
                for c in value.chars().rev() {
                    append(&mut result, c.encode_utf8(&mut [0; 4]))?;
                }
            }
            _ => {
                let upper = matches!(name, "upper" | "to_upper" | "ucase");
                for c in value.chars() {
                    let mapped = if upper {
                        simple_upper(c)
                    } else {
                        simple_lower(c)
                    };
                    append(&mut result, mapped.encode_utf8(&mut [0; 4]))?;
                }
            }
        }
        return Ok(Cell::Text(result));
    }
    let (separator, inputs) = if name == "concat_ws" {
        let Some(separator) = bytes(eval(values[0])?)? else {
            return Ok(Cell::Null);
        };
        (Some(separator), &values[1..])
    } else {
        (None, values)
    };
    let mut result = Vec::new();
    let mut found = false;
    for input in inputs {
        let Some(value) = bytes(eval(input)?)? else {
            if separator.is_none() {
                return Ok(Cell::Null);
            }
            continue;
        };
        if found && let Some(separator) = &separator {
            append_bytes(&mut result, separator)?;
        }
        append_bytes(&mut result, &value)?;
        found = true;
    }
    if found {
        Ok(byte_cell(result))
    } else {
        Ok(Cell::Null)
    }
}

fn oct_year(value: &str) -> Result<u64> {
    value
        .get(..4)
        .and_then(|year| year.parse().ok())
        .ok_or_else(|| Error::unsupported("invalid OCT temporal value"))
}

fn oct_text(value: &str) -> Result<u64> {
    // All supported integers and calendar forms fit this bound. It also
    // bounds parsing work and the source-preserving invalid-input diagnostic.
    if value.len() > 64 {
        return Err(Error::resource("OCT text input exceeds 64-byte budget"));
    }
    if let Ok(Cell::DateTime(date)) = crate::datetime::cast(Cell::Text(value.into()), 6) {
        return oct_year(&date);
    }
    if let Some(date) = crate::date::parse(value) {
        return oct_year(&date);
    }
    // MO ParseDateCast validates the date but only the lexical shape of the
    // time suffix. Retain that fallback for fixed HH:MM:SS[.digits] forms.
    if let Some((date, time)) = value.trim().split_once(' ') {
        let parts: Vec<_> = time.split(':').collect();
        let digits = |s: &str| s.len() == 2 && s.bytes().all(|b| b.is_ascii_digit());
        if let [hour, minute, second] = parts.as_slice() {
            let (second, fraction) = second
                .split_once('.')
                .map_or((*second, None), |(s, f)| (s, Some(f)));
            if digits(hour)
                && digits(minute)
                && digits(second)
                && fraction.is_none_or(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
                && let Some(date) = crate::date::parse(date)
            {
                return oct_year(&date);
            }
        }
    }
    value.trim().parse::<i64>().map(|n| n as u64).map_err(|_| {
        Error::new(
            20203,
            "HY000",
            format!("invalid argument function oct, bad value {value}"),
        )
    })
}

pub(crate) fn label(expr: &Expr) -> Option<String> {
    if let Expr::IsUnknown(value) | Expr::IsNotUnknown(value) = expr {
        return Some(format!(
            "{} is {}unknown",
            string_function_argument(value),
            if matches!(expr, Expr::IsNotUnknown(_)) {
                "not "
            } else {
                ""
            }
        ));
    }
    if let Expr::InList {
        expr,
        list,
        negated,
    } = expr
    {
        return Some(format!(
            "{} {}in ({})",
            string_function_argument(expr),
            if *negated { "not " } else { "" },
            list.iter()
                .map(string_function_argument)
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    if let Expr::Extract { field, expr, .. } = expr {
        return Some(format!(
            "extract({}, {})",
            field.to_string().to_ascii_lowercase(),
            string_function_argument(expr)
        ));
    }
    if let Expr::Subquery(query) = expr {
        use sqlparser::{
            dialect::GenericDialect,
            keywords::Keyword,
            tokenizer::{Token, Tokenizer},
        };
        // MO formats the query AST with lowercase SQL keywords and unquoted
        // string values. Preserve identifier/literal case and whitespace;
        // never lowercase or reparse the string contents as SQL.
        let sql = query.to_string();
        // AST Display doubles quotes, but does not escape backslashes. Use
        // the tokenizer without MySQL backslash decoding on this rendering.
        let tokens = Tokenizer::new(&GenericDialect {}, &sql).tokenize().ok()?;
        let body = tokens
            .into_iter()
            .map(|token| match token {
                Token::Word(word)
                    if word.quote_style.is_none() && word.keyword != Keyword::NoKeyword =>
                {
                    word.value.to_ascii_lowercase()
                }
                Token::SingleQuotedString(value) | Token::DoubleQuotedString(value) => value,
                token => token.to_string(),
            })
            .collect::<String>();
        return Some(format!("({body})"));
    }
    if let Expr::Value(Value::SingleQuotedByteStringLiteral(bits)) = expr {
        return Some(format!("0b{bits}"));
    }
    if let Expr::TypedString { data_type, value } = expr {
        let name = if *data_type == sqlparser::ast::DataType::Binary(None) {
            Some("BINARY")
        } else {
            crate::temporal_conversion::typed_name(data_type)
        };
        if let Some(name) = name {
            return Some(format!("{name}({value})"));
        }
    }
    if let Expr::Cast {
        kind: CastKind::Cast,
        data_type,
        ..
    } = expr
        && matches!(
            data_type,
            sqlparser::ast::DataType::Binary(_)
                | sqlparser::ast::DataType::Varbinary(_)
                | sqlparser::ast::DataType::Blob(_)
                | sqlparser::ast::DataType::TinyBlob
                | sqlparser::ast::DataType::MediumBlob
                | sqlparser::ast::DataType::LongBlob
                | sqlparser::ast::DataType::Char(_)
                | sqlparser::ast::DataType::Varchar(_)
                | sqlparser::ast::DataType::Text
                | sqlparser::ast::DataType::TinyText
                | sqlparser::ast::DataType::MediumText
                | sqlparser::ast::DataType::LongText
                | sqlparser::ast::DataType::Timestamp(_, sqlparser::ast::TimezoneInfo::None,)
                | sqlparser::ast::DataType::Decimal(_)
                | sqlparser::ast::DataType::Numeric(_)
                | sqlparser::ast::DataType::Dec(_)
        )
    {
        return Some(string_function_argument(expr));
    }
    if let Expr::Trim {
        expr,
        trim_where,
        trim_what,
        ..
    } = expr
    {
        return Some(format!(
            "trim({}{}{})",
            trim_where.as_ref().map_or(String::new(), |w| format!(
                "{} ",
                w.to_string().to_ascii_lowercase()
            )),
            trim_what.as_ref().map_or(String::new(), |w| format!(
                "{} from ",
                string_function_argument(w)
            )),
            string_function_argument(expr)
        ));
    }
    if let Expr::Substring {
        expr,
        substring_from,
        substring_for,
        ..
    } = expr
    {
        let args =
            substring_args(expr, substring_from.as_deref(), substring_for.as_deref()).ok()?;
        return Some(format!(
            "substring({})",
            args.iter()
                .map(|arg| string_function_argument(arg))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    let Expr::Function(function) = expr else {
        return None;
    };
    let name = function.name.to_string();
    if !is_string_function(&name)
        && !crate::temporal_conversion::supports(&name.to_ascii_lowercase())
        && !name.eq_ignore_ascii_case("group_concat")
        && !name.eq_ignore_ascii_case("isnull")
    {
        return None;
    }
    let FunctionArguments::List(args) = &function.args else {
        return None;
    };
    let mut labels = args
        .args
        .iter()
        .map(|arg| match arg {
            FunctionArg::Unnamed(FunctionArgExpr::Expr(value)) => {
                Some(string_function_argument(value))
            }
            _ => None,
        })
        .collect::<Option<Vec<_>>>()?;
    if name.eq_ignore_ascii_case("group_concat") {
        // MO's parser appends the separator to its function expression args.
        let separator = match args.clauses.as_slice() {
            [] => ",",
            [FunctionArgumentClause::Separator(Value::SingleQuotedString(value))] => value,
            _ => return None,
        };
        labels.push(separator.to_owned());
    } else if !args.clauses.is_empty() {
        return None;
    }
    if name.eq_ignore_ascii_case("serial_extract") && labels.len() == 3 {
        let FunctionArg::Unnamed(FunctionArgExpr::Expr(Expr::Cast { data_type, .. })) =
            &args.args[2]
        else {
            return None;
        };
        return Some(format!(
            "{name}({}, {} as {})",
            labels[0],
            labels[1],
            type_label(data_type)
        ));
    }
    Some(format!("{name}({})", labels.join(", ")))
}

fn type_label(data_type: &sqlparser::ast::DataType) -> String {
    use sqlparser::ast::{DataType, ExactNumberInfo};
    match data_type {
        DataType::Char(None) => "varchar".into(),
        DataType::Decimal(ExactNumberInfo::None)
        | DataType::Numeric(ExactNumberInfo::None)
        | DataType::Dec(ExactNumberInfo::None) => "decimal(38)".into(),
        DataType::Decimal(_) | DataType::Numeric(_) | DataType::Dec(_) => data_type
            .to_string()
            .to_ascii_lowercase()
            .replace(',', ", "),
        _ => data_type.to_string().to_ascii_lowercase(),
    }
}

fn string_function_argument(expr: &Expr) -> String {
    if let Some(label) = crate::numeric_cast::label(expr) {
        return label;
    }
    match expr {
        Expr::Tuple(values) => format!(
            "({})",
            values
                .iter()
                .map(string_function_argument)
                .collect::<Vec<_>>()
                .join(", ")
        ),
        Expr::Value(Value::SingleQuotedString(value) | Value::DoubleQuotedString(value)) => {
            value.clone()
        }
        Expr::Value(Value::Null) => "null".into(),
        Expr::Cast {
            kind: CastKind::Cast,
            expr,
            data_type,
            format: None,
        } => {
            let target = type_label(data_type);
            format!("cast({} as {target})", string_function_argument(expr))
        }
        _ => label(expr).unwrap_or_else(|| expr.to_string()),
    }
}
