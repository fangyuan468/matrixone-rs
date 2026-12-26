//! Validated JSON columns, rendered using MO's visible separators and numbers.
use crate::types::{Cell, Error, Kind, MAX_RESULT, Result, check_cancel};
use serde_json::Value;
use std::sync::atomic::AtomicBool;

pub(crate) fn distinct_key(
    text: &str,
    cancel: &AtomicBool,
    budget: &crate::batch::lease::Budget,
) -> Result<(String, crate::batch::lease::Reservation)> {
    check_cancel(cancel)?;
    if text.len() > MAX_RESULT {
        return Err(Error::resource("DISTINCT JSON input exceeds 4 MiB"));
    }
    // The persisted text cannot distinguish integer and floating-point tokens.
    // Digits and signs inside quoted strings (including object keys) are data.
    let mut quoted = false;
    let mut escaped = false;
    for chunk in text.as_bytes().chunks(4096) {
        check_cancel(cancel)?;
        for &byte in chunk {
            if escaped {
                escaped = false;
            } else if quoted && byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                quoted = !quoted;
            } else if !quoted && matches!(byte, b'-' | b'0'..=b'9') {
                return Err(Error::unsupported(
                    "DISTINCT numeric JSON keys are not implemented",
                ));
            }
        }
    }
    let mut ticket = budget.reserve(assignment_scratch(text))?;
    let value: Value = serde_json::from_str(text)
        .map_err(|_| Error::unsupported("DISTINCT JSON key cannot be decoded"))?;
    validate_keys(&value)?;
    let key = render_value(&value)?;
    drop(value);
    check_cancel(cancel)?;
    // The borrowed probe overlaps its owned key and the first input cell.
    ticket.resize(key.capacity() + key.len() + text.len())?;
    Ok((key, ticket))
}

// ByteJSON layout follows MatrixOne f964de9bf3494da9afed7e001f0b44ba23b6f8eb,
// pkg/container/bytejson (Apache-2.0, Copyright Matrix Origin; see NOTICE).
// Our persisted JSON text loses integer/float provenance, so numeric documents
// cannot be reconstructed faithfully and must fail instead of hashing text.
pub(crate) fn checksum_bytes(text: &str, cancel: &AtomicBool) -> Result<Vec<u8>> {
    check_cancel(cancel)?;
    if text.len() > MAX_RESULT {
        return Err(Error::resource("CRC32 JSON input exceeds 4 MiB"));
    }
    let value: Value = serde_json::from_str(text)
        .map_err(|_| Error::unsupported("CRC32 JSON document cannot be decoded"))?;
    check_cancel(cancel)?;
    let mut out = vec![0];
    let (tag, inline) = checksum_node(&value, &mut out, cancel)?;
    out[0] = tag;
    if let Some(literal) = inline {
        checksum_extend(&mut out, &[literal])?;
    }
    Ok(out)
}

fn checksum_size(out: &[u8], extra: usize) -> Result<usize> {
    out.len()
        .checked_add(extra)
        .filter(|n| *n <= MAX_RESULT)
        .ok_or_else(|| Error::resource("CRC32 ByteJSON exceeds 4 MiB"))
}

fn checksum_extend(out: &mut Vec<u8>, bytes: &[u8]) -> Result<()> {
    checksum_size(out, bytes.len())?;
    out.extend_from_slice(bytes);
    Ok(())
}

fn checksum_node(
    value: &Value,
    out: &mut Vec<u8>,
    cancel: &AtomicBool,
) -> Result<(u8, Option<u8>)> {
    check_cancel(cancel)?;
    match value {
        Value::Null => Ok((4, Some(1))),
        Value::Bool(value) => Ok((4, Some(if *value { 2 } else { 3 }))),
        Value::Number(_) => Err(Error::unsupported(
            "CRC32 numeric JSON documents are not implemented",
        )),
        Value::String(value) => {
            let mut length = value.len();
            while length >= 128 {
                checksum_extend(out, &[(length as u8) | 128])?;
                length >>= 7;
            }
            checksum_extend(out, &[length as u8])?;
            checksum_extend(out, value.as_bytes())?;
            Ok((12, None))
        }
        Value::Array(_) | Value::Object(_) => {
            let object = value.is_object();
            let count = match value {
                Value::Array(values) => values.len(),
                Value::Object(values) => values.len(),
                _ => unreachable!(),
            };
            let base = out.len();
            // Entry counts are bounded by the parsed input and checked output.
            let entry_bytes = count
                .checked_mul(if object { 11 } else { 5 })
                .and_then(|n| n.checked_add(8))
                .ok_or_else(|| Error::resource("CRC32 ByteJSON exceeds 4 MiB"))?;
            out.resize(checksum_size(out, entry_bytes)?, 0);
            out[base..base + 4].copy_from_slice(&(count as u32).to_le_bytes());
            if let Value::Object(values) = value {
                // serde_json's default BTreeMap gives MO's UTF-8 key order.
                for (index, key) in values.keys().enumerate() {
                    check_cancel(cancel)?;
                    let length = u16::try_from(key.len())
                        .map_err(|_| Error::unsupported("CRC32 JSON key exceeds 65535 bytes"))?;
                    let entry = base + 8 + index * 6;
                    let offset = (out.len() - base) as u32;
                    out[entry..entry + 4].copy_from_slice(&offset.to_le_bytes());
                    out[entry + 4..entry + 6].copy_from_slice(&length.to_le_bytes());
                    checksum_extend(out, key.as_bytes())?;
                }
            }
            let mut write_value = |index: usize, child: &Value| -> Result<()> {
                let offset = (out.len() - base) as u32;
                let (tag, inline) = checksum_node(child, out, cancel)?;
                let entry = base + 8 + if object { count * 6 } else { 0 } + index * 5;
                out[entry] = tag;
                out[entry + 1..entry + 5]
                    .copy_from_slice(&inline.map_or(offset, u32::from).to_le_bytes());
                Ok(())
            };
            match value {
                Value::Array(values) => {
                    for (index, child) in values.iter().enumerate() {
                        write_value(index, child)?;
                    }
                }
                Value::Object(values) => {
                    for (index, child) in values.values().enumerate() {
                        write_value(index, child)?;
                    }
                }
                _ => unreachable!(),
            }
            let size = (out.len() - base) as u32;
            out[base + 4..base + 8].copy_from_slice(&size.to_le_bytes());
            Ok((if object { 1 } else { 3 }, None))
        }
    }
}

pub(crate) fn is_constructor(name: &str) -> bool {
    matches!(name, "json_object" | "json_array")
}

pub(crate) fn is_function(name: &str) -> bool {
    is_constructor(name)
        || matches!(name, "json_extract" | "json_unquote" | "json_valid")
        || Modifier::for_function(name).is_some()
}

pub(crate) fn validate_function<F>(
    name: &str,
    values: &[&sqlparser::ast::Expr],
    mut validate: F,
) -> Result<Kind>
where
    F: FnMut(&sqlparser::ast::Expr) -> Result<Kind>,
{
    let kinds = values.iter().map(|value| validate(value));
    match name {
        "json_object" => {
            if !values.len().is_multiple_of(2) {
                return Err(Error::unsupported("JSON_OBJECT requires key/value pairs"));
            }
            for (index, kind) in kinds.enumerate() {
                let kind = kind?;
                if index % 2 == 0 && !kind.is_text() {
                    return Err(Error::unsupported("JSON_OBJECT keys must be text"));
                }
            }
            Ok(Kind::Json)
        }
        "json_array" => {
            for kind in kinds {
                kind?;
            }
            Ok(Kind::Json)
        }
        "json_extract" => {
            let [document, path] = values else {
                return Err(Error::unsupported("JSON_EXTRACT requires two arguments"));
            };
            let document = validate(document)?;
            if document != Kind::Json && !document.is_text() {
                return Err(Error::unsupported("JSON_EXTRACT requires a JSON document"));
            }
            if !validate(path)?.is_text() {
                return Err(Error::unsupported("JSON path must be text"));
            }
            let mut literal = *path;
            while let sqlparser::ast::Expr::Nested(inner) = literal {
                literal = inner;
            }
            if let sqlparser::ast::Expr::Value(
                sqlparser::ast::Value::SingleQuotedString(path)
                | sqlparser::ast::Value::DoubleQuotedString(path),
            ) = literal
            {
                validate_path(path)?;
            }
            Ok(Kind::Json)
        }
        "json_unquote" => {
            let [value] = values else {
                return Err(Error::unsupported("JSON_UNQUOTE requires one argument"));
            };
            let kind = validate(value)?;
            if kind != Kind::Json && !kind.is_text() {
                return Err(Error::unsupported("JSON_UNQUOTE requires JSON or text"));
            }
            Ok(Kind::Varchar(65535))
        }
        "json_valid" => {
            let [value] = values else {
                return Err(Error::unsupported("JSON_VALID requires one argument"));
            };
            let kind = validate(value)?;
            if kind != Kind::Json && !kind.is_text() {
                return Err(Error::unsupported("JSON_VALID requires JSON or text"));
            }
            Ok(Kind::Bool)
        }
        _ => Err(Error::unsupported("function is not implemented")),
    }
}

pub(crate) fn valid(value: Cell) -> Result<Cell> {
    match value {
        Cell::Null => Ok(Cell::Null),
        Cell::Json(_) => Ok(Cell::Int(1)),
        Cell::Text(text) => Ok(Cell::Int(i64::from(
            serde_json::from_str::<Value>(&text).is_ok(),
        ))),
        _ => Err(Error::unsupported("JSON_VALID requires JSON or text")),
    }
}

fn modification_text(value: Cell) -> Result<String> {
    match value {
        Cell::Text(text) | Cell::Json(text) | Cell::Decimal(text) => Ok(text),
        Cell::Int(value) => Ok(value.to_string()),
        Cell::UInt(value) => Ok(value.to_string()),
        Cell::Float(value) => Ok(value.to_string()),
        _ => Err(Error::unsupported("unsupported JSON argument")),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Modifier {
    Set,
    Insert,
    Replace,
}

impl Modifier {
    pub(crate) fn result_kind(kinds: &[Kind]) -> Option<Kind> {
        let text = |kind: &Kind| kind.is_text() || kind.is_number() || *kind == Kind::Bool;
        let (document, pairs) = kinds.split_first()?;
        ((*document == Kind::Json || text(document))
            && !pairs.is_empty()
            && pairs.len().is_multiple_of(2)
            && pairs
                .chunks_exact(2)
                .all(|pair| text(&pair[0]) && (text(&pair[1]) || pair[1] == Kind::Json)))
        .then_some(Kind::Json)
    }

    pub(crate) fn for_function(name: &str) -> Option<Self> {
        match name {
            "json_set" => Some(Self::Set),
            "json_insert" => Some(Self::Insert),
            "json_replace" => Some(Self::Replace),
            _ => None,
        }
    }

    pub(crate) fn apply(
        self,
        name: &str,
        document: Cell,
        paths: impl Iterator<Item = Result<Cell>>,
        values: impl Iterator<Item = Result<(Cell, bool)>>,
        cancel: &AtomicBool,
    ) -> Result<Cell> {
        if document == Cell::Null {
            return Ok(Cell::Null);
        }
        let mut path_budget = MAX_RESULT;
        let mut parsed = Vec::new();
        for path in paths {
            check_cancel(cancel)?;
            let path = path?;
            if path == Cell::Null {
                return Ok(Cell::Null);
            }
            let path = modification_text(path)?;
            let budget_message = "JSON modification paths exceed 4 MiB";
            charge_modify(&mut path_budget, path.len(), budget_message)?;
            let segments = parse_segments(&path, true).map_err(|error| {
                if error.code == 1235 {
                    Error::new(
                        20301,
                        "HY000",
                        format!("invalid input: invalid json path '{path}'"),
                    )
                } else {
                    error
                }
            })?;
            if segments.iter().any(|segment| match segment {
                Segment::Key(key) => key == "*",
                Segment::Multiple | Segment::AnyIndex | Segment::AnyKey => true,
                Segment::Index(_) | Segment::Last(_) => false,
            }) {
                return Err(Error::new(
                    20203,
                    "HY000",
                    format!("invalid argument {name}, bad value invalid path expression"),
                ));
            }
            charge_modify(
                &mut path_budget,
                std::mem::size_of_val(segments.as_slice()) + std::mem::size_of::<Vec<Segment>>(),
                budget_message,
            )?;
            parsed.push(segments);
        }

        let mut value_budget = MAX_RESULT;
        let budget_message = "JSON modification values exceed 4 MiB";
        let updates = values
            .map(|value| {
                check_cancel(cancel)?;
                let (value, boolean) = value?;
                let bytes = match &value {
                    Cell::Text(text) | Cell::Json(text) | Cell::Decimal(text) => text.len(),
                    _ => 32,
                };
                charge_modify(&mut value_budget, bytes + 2, budget_message)?;
                let value = json_value(value, boolean)?;
                let height = modification_height(&value, cancel)?;
                Ok((value, height))
            })
            .collect::<Result<Vec<_>>>()?;
        let document = modification_text(document)?;
        charge_modify(&mut value_budget, document.len(), budget_message)?;
        let normalized = normalize_integer_zero(&document);
        let mut root: Value = serde_json::from_str(&normalized).map_err(|_| {
            Error::new(
                20301,
                "HY000",
                format!("invalid input: json text {document}"),
            )
        })?;
        modification_height(&root, cancel)?;
        for (path, (value, height)) in parsed.into_iter().zip(updates) {
            check_cancel(cancel)?;
            self.update(&mut root, path, value, height, cancel)?;
        }
        if root.is_null() {
            Ok(Cell::Null)
        } else {
            render_value(&root).map(Cell::Json)
        }
    }

    fn update(
        self,
        root: &mut Value,
        mut path: Vec<Segment>,
        value: Value,
        height: usize,
        cancel: &AtomicBool,
    ) -> Result<()> {
        let Some(last) = path.pop() else {
            if self != Self::Insert {
                *root = value;
            }
            return Ok(());
        };
        let mut parent = root;
        let mut depth = 0;
        for segment in &path {
            let Some((child, descended)) = modification_child(parent, segment) else {
                return Ok(());
            };
            parent = child;
            depth += usize::from(descended);
        }
        if let Some((child, descended)) = modification_child(parent, &last) {
            if self != Self::Insert {
                check_modification_depth(depth + usize::from(descended) + height)?;
                *child = value;
            }
            return Ok(());
        }
        if self == Self::Replace || parent.is_null() {
            return Ok(());
        }
        match last {
            Segment::Key(key) => {
                if let Value::Object(entries) = parent {
                    check_modification_depth(depth + 1 + height)?;
                    validate_key(&key)?;
                    entries.insert(key, value);
                }
            }
            Segment::Index(_) | Segment::Last(_) => {
                check_modification_depth(depth + 1 + height)?;
                if let Value::Array(items) = parent {
                    items.push(value);
                } else {
                    let parent_height = modification_height(parent, cancel)?;
                    check_modification_depth(depth + 1 + parent_height)?;
                    *parent = Value::Array(vec![std::mem::take(parent), value]);
                }
            }
            _ => unreachable!("only simple paths reach modification"),
        }
        Ok(())
    }
}

fn charge_modify(remaining: &mut usize, bytes: usize, message: &str) -> Result<()> {
    *remaining = remaining
        .checked_sub(bytes)
        .ok_or_else(|| Error::resource(message))?;
    Ok(())
}

fn check_modification_depth(depth: usize) -> Result<()> {
    // serde_json's default reader accepts at most 127 nested containers.
    if depth > 127 {
        return Err(Error::resource("JSON modification exceeds nesting depth"));
    }
    Ok(())
}

fn modification_height(value: &Value, cancel: &AtomicBool) -> Result<usize> {
    check_cancel(cancel)?;
    let mut height = 0;
    match value {
        Value::Object(entries) => {
            for (key, value) in entries {
                validate_key(key)?;
                height = height.max(modification_height(value, cancel)?);
            }
        }
        Value::Array(items) => {
            for value in items {
                height = height.max(modification_height(value, cancel)?);
            }
        }
        _ => return Ok(0),
    }
    Ok(height + 1)
}

// Return whether the step adds a real level of nesting: object [0] and
// [last] refer to the object itself.
fn modification_child<'a>(node: &'a mut Value, segment: &Segment) -> Option<(&'a mut Value, bool)> {
    match (node, segment) {
        (object @ Value::Object(_), Segment::Index(0) | Segment::Last(0)) => Some((object, false)),
        (Value::Object(entries), Segment::Key(key)) => entries.get_mut(key).map(|v| (v, true)),
        (Value::Array(items), Segment::Index(i)) => items.get_mut(*i).map(|v| (v, true)),
        (Value::Array(items), Segment::Last(i)) => {
            items.iter_mut().rev().nth(*i).map(|v| (v, true))
        }
        _ => None,
    }
}

pub(crate) struct PathMatch<'a> {
    pub path: String,
    // None is the path evaluator's missing-array-element null, distinct from
    // an actual JSON null that is present in the document.
    pub value: Option<&'a Value>,
}

fn push_match<'a>(
    matches: &mut Vec<PathMatch<'a>>,
    path: String,
    value: Option<&'a Value>,
    bytes: &mut usize,
    budget: usize,
) -> Result<()> {
    *bytes = bytes
        .saturating_add(std::mem::size_of::<PathMatch<'a>>())
        .saturating_add(path.len());
    if *bytes > budget {
        return Err(Error::resource("JSON path matches exceed 4 MiB"));
    }
    matches.push(PathMatch { path, value });
    Ok(())
}

pub(crate) fn path_matches<'a>(
    document: &'a Value,
    path: &str,
    budget: usize,
) -> Result<Vec<PathMatch<'a>>> {
    let mut bytes = 0usize;
    let mut current = Vec::new();
    push_match(&mut current, "$".into(), Some(document), &mut bytes, budget)?;
    for segment in parse_path(path)? {
        let mut next = Vec::new();
        let mut next_bytes = 0usize;
        for matched in current {
            let base = matched.path;
            match (matched.value, &segment) {
                (Some(Value::Object(values)), Segment::Key(key)) => {
                    if let Some(value) = values.get(key) {
                        push_match(
                            &mut next,
                            format!("{base}.{key}"),
                            Some(value),
                            &mut next_bytes,
                            budget,
                        )?;
                    }
                }
                (Some(object @ Value::Object(_)), Segment::Index(0)) => {
                    push_match(
                        &mut next,
                        format!("{base}[0]"),
                        Some(object),
                        &mut next_bytes,
                        budget,
                    )?;
                }
                (Some(Value::Array(values)), Segment::Index(index)) => {
                    push_match(
                        &mut next,
                        format!("{base}[{index}]"),
                        values.get(*index),
                        &mut next_bytes,
                        budget,
                    )?;
                }
                (Some(Value::Array(values)), Segment::AnyIndex) => {
                    for (index, value) in values.iter().enumerate() {
                        push_match(
                            &mut next,
                            format!("{base}[{index}]"),
                            Some(value),
                            &mut next_bytes,
                            budget,
                        )?;
                    }
                }
                (Some(Value::Object(values)), Segment::AnyKey) => {
                    for (key, value) in values {
                        push_match(
                            &mut next,
                            format!("{base}.{key}"),
                            Some(value),
                            &mut next_bytes,
                            budget,
                        )?;
                    }
                }
                (None, _) => push_match(&mut next, base, None, &mut next_bytes, budget)?,
                _ => {}
            }
        }
        current = next;
    }
    Ok(current)
}

pub(crate) fn render_value(value: &Value) -> Result<String> {
    let mut output = String::new();
    render(value, &mut output);
    if output.len() > MAX_RESULT {
        return Err(Error::resource("JSON result exceeds 4 MiB"));
    }
    Ok(output)
}

pub(crate) fn extract(document: Cell, path: Cell, unquote: bool) -> Result<Cell> {
    if document == Cell::Null || path == Cell::Null {
        return Ok(Cell::Null);
    }
    let text = match document {
        Cell::Json(text) | Cell::Text(text) => text,
        _ => return Err(Error::unsupported("JSON_EXTRACT requires a JSON document")),
    };
    let Cell::Text(path) = path else {
        return Err(Error::unsupported("JSON path must be text"));
    };
    let document: Value = serde_json::from_str(&text)
        .map_err(|_| Error::new(20301, "HY000", "invalid input: json document"))?;
    let current = path_matches(&document, &path, usize::MAX)?;
    if current.is_empty() || current.iter().all(|value| value.value.is_none()) {
        return Ok(Cell::Null);
    }
    let mut values = current
        .into_iter()
        .map(|value| value.value.cloned().unwrap_or(Value::Null))
        .collect::<Vec<_>>();
    let value = if values.len() == 1 {
        values.pop().expect("one JSON match")
    } else {
        Value::Array(values)
    };
    if unquote {
        unquote_value(&value)
    } else {
        render_value(&value).map(Cell::Json)
    }
}

pub(crate) fn unquote(value: Cell) -> Result<Cell> {
    match value {
        Cell::Null => Ok(Cell::Null),
        Cell::Json(text) | Cell::Text(text) => {
            let value: Value = serde_json::from_str(&text)
                .map_err(|_| Error::unsupported("invalid JSON value"))?;
            unquote_value(&value)
        }
        _ => Err(Error::unsupported("JSON_UNQUOTE requires JSON or text")),
    }
}

fn unquote_value(value: &Value) -> Result<Cell> {
    match value {
        Value::Null => Ok(Cell::Null),
        Value::String(value) => Ok(Cell::Text(value.clone())),
        value => {
            let mut output = String::new();
            render(value, &mut output);
            Ok(Cell::Text(output))
        }
    }
}

pub(crate) fn construct<'a, F>(
    name: &str,
    values: &[&'a sqlparser::ast::Expr],
    mut eval: F,
) -> Result<Cell>
where
    F: FnMut(&'a sqlparser::ast::Expr) -> Result<Cell>,
{
    let mut converted = Vec::with_capacity(values.len());
    for value in values {
        let boolean = matches!(
            *value,
            sqlparser::ast::Expr::Value(sqlparser::ast::Value::Boolean(_))
        );
        converted.push(json_value(eval(value)?, boolean)?);
    }
    converted.iter().try_fold(0usize, |size, value| {
        value
            .to_string()
            .len()
            .checked_add(2)
            .and_then(|len| size.checked_add(len))
            .filter(|size| *size <= MAX_RESULT)
            .ok_or_else(|| Error::resource("JSON result exceeds 4 MiB"))
    })?;
    let value = if name == "json_array" {
        Value::Array(converted)
    } else {
        let mut object = serde_json::Map::new();
        for pair in converted.chunks_exact(2) {
            let Value::String(key) = &pair[0] else {
                return Err(Error::unsupported("JSON_OBJECT keys must be text"));
            };
            object.insert(key.clone(), pair[1].clone());
        }
        Value::Object(object)
    };
    let mut output = String::new();
    render(&value, &mut output);
    if output.len() > MAX_RESULT {
        return Err(Error::resource("JSON result exceeds 4 MiB"));
    }
    Ok(Cell::Json(output))
}

fn json_value(value: Cell, boolean: bool) -> Result<Value> {
    match value {
        Cell::Null => Ok(Value::Null),
        Cell::Int(value) if boolean => Ok(Value::Bool(value != 0)),
        Cell::Int(value) => Ok(Value::Number(value.into())),
        Cell::UInt(value) => Ok(Value::Number(value.into())),
        Cell::Float(value) => serde_json::Number::from_f64(value)
            .map(Value::Number)
            .ok_or_else(|| Error::unsupported("non-finite JSON number")),
        Cell::Decimal(value) => {
            serde_json::from_str(&value).map_err(|_| Error::unsupported("invalid JSON decimal"))
        }
        Cell::Json(value) => {
            serde_json::from_str(&value).map_err(|_| Error::unsupported("invalid JSON value"))
        }
        Cell::Text(value) => Ok(Value::String(value)),
        _ => Err(Error::unsupported(
            "JSON construction from this type is not implemented",
        )),
    }
}

enum Segment {
    Key(String),
    Index(usize),
    Last(usize),
    Multiple,
    AnyIndex,
    AnyKey,
}

pub(crate) fn validate_path(path: &str) -> Result<()> {
    drop(parse_path(path)?);
    Ok(())
}

fn parse_path(path: &str) -> Result<impl Iterator<Item = Segment>> {
    Ok(parse_segments(path, false)?.into_iter())
}

fn scalar_index(input: &str) -> Result<Segment> {
    let number = |text: &str| {
        if text.bytes().all(|b| b.is_ascii_digit())
            && let Ok(i) = text.parse::<u32>()
        {
            return Ok(i as usize);
        }
        Err(Error::unsupported("invalid JSON array index"))
    };
    let index = |text: &str| match text.trim().strip_prefix("last") {
        Some("") => Ok(Segment::Last(0)),
        Some(rest) => {
            let n = rest
                .trim_start()
                .strip_prefix('-')
                .ok_or_else(|| Error::unsupported("invalid last index"))?;
            number(n.trim()).map(Segment::Last)
        }
        None => number(text.trim()).map(Segment::Index),
    };
    if let Some((left, right)) = input.split_once(" to ") {
        if let (Segment::Last(a), Segment::Last(b)) = (index(left)?, index(right)?)
            && a < b
        {
            return Err(Error::unsupported("invalid JSON range"));
        }
        Ok(Segment::Multiple)
    } else {
        index(input)
    }
}

fn parse_segments(path: &str, scalar: bool) -> Result<Vec<Segment>> {
    let trim: fn(&str) -> &str = if scalar { str::trim } else { |s| s };
    let mut rest = trim(path)
        .strip_prefix('$')
        .ok_or_else(|| Error::unsupported("JSON path must start with $"))?;
    let mut segments = Vec::new();
    while !trim(rest).is_empty() {
        rest = trim(rest);
        if scalar && segments.len() >= MAX_RESULT / std::mem::size_of::<Segment>() {
            return Err(Error::resource("JSON path exceeds 4 MiB"));
        }
        if scalar && let Some(after) = rest.strip_prefix("**") {
            if trim(after).is_empty() || after.starts_with('*') {
                return Err(Error::unsupported("invalid recursive JSON path"));
            }
            segments.push(Segment::Multiple);
            rest = after;
        } else if let Some(after) = rest.strip_prefix('[') {
            let end = after
                .find(']')
                .ok_or_else(|| Error::unsupported("invalid JSON array path"))?;
            let subscript = trim(&after[..end]);
            if subscript == "*" {
                segments.push(Segment::AnyIndex);
            } else if scalar {
                segments.push(scalar_index(subscript)?);
            } else {
                let index = subscript
                    .parse()
                    .map_err(|_| Error::unsupported("invalid JSON array index"))?;
                segments.push(Segment::Index(index));
            }
            rest = &after[end + 1..];
        } else if let Some(after) = rest.strip_prefix('.') {
            let after = trim(after);
            if after.is_empty() {
                return Err(Error::unsupported("empty JSON object key"));
            }
            if let Some(remaining) = after.strip_prefix('*') {
                segments.push(Segment::AnyKey);
                rest = remaining;
                continue;
            }
            let (key, remaining) = if after.starts_with('"') {
                let mut escaped = false;
                let mut end = None;
                for (index, ch) in after.char_indices().skip(1) {
                    if escaped {
                        escaped = false;
                    } else if ch == '\\' {
                        escaped = true;
                    } else if ch == '"' {
                        end = Some(index);
                        break;
                    }
                }
                let end = end.ok_or_else(|| Error::unsupported("unterminated quoted JSON key"))?;
                let key: String = serde_json::from_str(&after[..=end])
                    .map_err(|_| Error::unsupported("invalid quoted JSON key"))?;
                (key, &after[end + 1..])
            } else {
                let end = after.find(['.', '[', '*']).unwrap_or(after.len());
                if end == 0 {
                    return Err(Error::unsupported("empty JSON object key"));
                }
                let key = trim(&after[..end]);
                if scalar
                    && (key.is_empty()
                        || !key.bytes().enumerate().all(|(i, b)| {
                            !b.is_ascii()
                                || b.is_ascii_alphabetic()
                                || matches!(b, b'_' | b'$')
                                || (i > 0 && b.is_ascii_digit())
                        }))
                {
                    return Err(Error::unsupported("invalid JSON object key"));
                }
                (key.to_owned(), &after[end..])
            };
            segments.push(if scalar && key == "*" {
                Segment::AnyKey
            } else {
                Segment::Key(key)
            });
            rest = remaining;
        } else {
            return Err(Error::unsupported("invalid JSON path"));
        }
    }
    Ok(segments)
}

pub(crate) fn comparison(value: Cell, peer: &Kind) -> Result<Cell> {
    let Cell::Json(text) = value else {
        return Ok(value);
    };
    let value: Value = serde_json::from_str(&text)
        .map_err(|_| Error::unsupported("invalid JSON comparison value"))?;
    match value {
        Value::Null if peer.is_text() => Ok(Cell::Text("null".into())),
        Value::Null => Ok(Cell::Null),
        Value::String(value) if peer.is_integer() => {
            crate::numeric_cast::cast(Cell::Text(value), peer)
        }
        Value::String(value) => Ok(Cell::Text(value)),
        Value::Bool(value) if peer.is_text() => Ok(Cell::Text(value.to_string())),
        Value::Bool(value) => Ok(Cell::Int(i64::from(value))),
        Value::Number(value) if peer.is_integer() => {
            crate::numeric_cast::cast(Cell::Text(value.to_string()), peer)
        }
        Value::Number(value) => Ok(Cell::Text(value.to_string())),
        Value::Array(_) | Value::Object(_) if peer.is_text() => {
            render_value(&value).map(Cell::Text)
        }
        // UNNEST parent matching compares two normalized JSON documents. Keep
        // composite values as JSON so the existing JSON/JSON comparator can
        // evaluate their structural rendering instead of rejecting the pair.
        Value::Array(_) | Value::Object(_) if *peer == Kind::Json => Ok(Cell::Json(text)),
        Value::Array(_) | Value::Object(_) => Err(Error::unsupported(
            "composite JSON comparison is not implemented",
        )),
    }
}

pub(crate) fn assignment(value: Cell) -> Result<Cell> {
    match value {
        value @ Cell::Json(_) => Ok(value),
        Cell::Text(text) => {
            let normalized = normalize_integer_zero(&text);
            let value: Value = serde_json::from_str(&normalized).map_err(|_| {
                Error::new(20301, "HY000", format!("invalid input: json text {text}"))
            })?;
            validate_keys(&value)?;
            let mut output = String::new();
            render(&value, &mut output);
            Ok(Cell::Json(output))
        }
        _ => Err(Error::unsupported(
            "JSON assignment from this type is not implemented",
        )),
    }
}

/// Estimates the allocations that overlap while assigning JSON text.
///
/// The source text is already charged as part of the row. This estimate covers
/// the normalized copy, parsed values, decoded strings and the rendered output
/// buffer while they overlap. It deliberately scans only token boundaries and
/// does not parse or validate the document a second time.
pub(crate) fn assignment_scratch(text: &str) -> usize {
    let bytes = text.as_bytes();
    let mut nodes = 0usize;
    let mut string_bytes = 0usize;
    let mut separators = 0usize;
    let mut index = 0usize;

    while index < bytes.len() {
        match bytes[index] {
            b'"' => {
                nodes = nodes.saturating_add(1);
                let start = index + 1;
                index = start;
                let mut escaped = false;
                while index < bytes.len() {
                    let byte = bytes[index];
                    if escaped {
                        escaped = false;
                    } else if byte == b'\\' {
                        escaped = true;
                    } else if byte == b'"' {
                        break;
                    }
                    index += 1;
                }
                string_bytes = string_bytes.saturating_add(index.saturating_sub(start));
                index = index.saturating_add(1);
            }
            b'{' | b'[' => {
                nodes = nodes.saturating_add(1);
                index += 1;
            }
            b',' | b':' => {
                separators = separators.saturating_add(1);
                index += 1;
            }
            b'-' | b'0'..=b'9' | b't' | b'f' | b'n' => {
                nodes = nodes.saturating_add(1);
                index += 1;
                while index < bytes.len()
                    && !matches!(bytes[index], b',' | b':' | b']' | b'}')
                    && !bytes[index].is_ascii_whitespace()
                {
                    index += 1;
                }
            }
            _ => index += 1,
        }
    }

    text.len()
        .saturating_add(nodes.saturating_mul(192))
        .saturating_add(string_bytes.saturating_mul(2))
        .saturating_add(text.len().saturating_add(separators).saturating_mul(2))
        .saturating_add(256)
}

// MO parses the integer token -0 as i64 zero, but preserves the sign of
// floating -0.0. serde_json otherwise represents both as negative float zero.
fn normalize_integer_zero(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut quoted = false;
    let mut escaped = false;
    let mut start = 0;
    let mut output = String::with_capacity(text.len());
    for (i, &byte) in bytes.iter().enumerate() {
        if quoted {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                quoted = false;
            }
        } else if byte == b'"' {
            quoted = true;
        } else if byte == b'-'
            && bytes.get(i + 1) == Some(&b'0')
            && (i == 0
                || matches!(
                    bytes[i - 1],
                    b'[' | b':' | b',' | b' ' | b'\t' | b'\n' | b'\r'
                ))
            && matches!(
                bytes.get(i + 2),
                None | Some(b']' | b'}' | b',' | b' ' | b'\t' | b'\n' | b'\r')
            )
        {
            output.push_str(&text[start..i]);
            start = i + 1;
        }
    }
    output.push_str(&text[start..]);
    output
}

fn validate_key(key: &str) -> Result<()> {
    if key.len() > u16::MAX as usize {
        return Err(Error::new(
            20301,
            "HY000",
            format!("invalid input: json key {key}"),
        ));
    }
    Ok(())
}

fn validate_keys(value: &Value) -> Result<()> {
    match value {
        Value::Object(values) => {
            for (key, value) in values {
                validate_key(key)?;
                validate_keys(value)?;
            }
        }
        Value::Array(values) => {
            for value in values {
                validate_keys(value)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn render(value: &Value, out: &mut String) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(value) => out.push_str(if *value { "true" } else { "false" }),
        Value::Number(number) if number.is_f64() => {
            let number = number.as_f64().expect("JSON float is finite");
            let abs = number.abs();
            if abs != 0.0 && !(1e-6..1e21).contains(&abs) {
                let scientific = format!("{number:e}");
                let (mantissa, exponent) = scientific.split_once('e').expect("scientific notation");
                let exponent: i32 = exponent.parse().expect("numeric exponent");
                out.push_str(mantissa);
                out.push('e');
                out.push(if exponent < 0 { '-' } else { '+' });
                out.push_str(&format!("{:02}", exponent.unsigned_abs()));
            } else {
                out.push_str(&number.to_string());
            }
        }
        Value::Number(number) => out.push_str(&number.to_string()),
        Value::String(value) => {
            out.push_str(&serde_json::to_string(value).expect("string serializes"))
        }
        Value::Array(values) => {
            out.push('[');
            for (index, value) in values.iter().enumerate() {
                if index != 0 {
                    out.push_str(", ");
                }
                render(value, out);
            }
            out.push(']');
        }
        Value::Object(values) => {
            out.push('{');
            for (index, (key, value)) in values.iter().enumerate() {
                if index != 0 {
                    out.push_str(", ");
                }
                out.push_str(&serde_json::to_string(key).expect("string serializes"));
                out.push_str(": ");
                render(value, out);
            }
            out.push('}');
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn select_distinct_json_canonical_key_and_budget() {
        let budget = crate::batch::lease::Budget::new(MAX_RESULT);
        let cancel = AtomicBool::new(false);
        let first = r#" { "z" : ["\\\"2", true], "\u0031": {"k":"\u0061"} } "#;
        let second = r#"{"1": {"k": "a"}, "z": ["\\\"2", true]}"#;
        {
            let (first_key, _first_memory) = distinct_key(first, &cancel, &budget).unwrap();
            let (second_key, _second_memory) = distinct_key(second, &cancel, &budget).unwrap();
            assert_eq!(first_key, second_key);
            assert_eq!(second_key, second);
            assert_ne!(first, second);
            assert!(budget.used() > 0);
        }
        assert_eq!(budget.used(), 0);
        let crossing = format!(r#"["{}\"2",{{"9":false}}]"#, "x".repeat(4093));
        assert!(distinct_key(&crossing, &cancel, &budget).is_ok());
        for text in ["1", "1.0", "-0", "2e-3", r#"{"k":[[false,1]]}"#] {
            let err = distinct_key(text, &cancel, &budget).err().unwrap();
            assert_eq!((err.code, err.state), (1235, "0A000"), "{text}");
        }
        let tiny = crate::batch::lease::Budget::new(1);
        assert_eq!(
            distinct_key(first, &cancel, &tiny).err().unwrap().code,
            1037
        );
        assert_eq!(tiny.used(), 0);
        cancel.store(true, std::sync::atomic::Ordering::Release);
        assert_eq!(
            distinct_key(first, &cancel, &budget).err().unwrap().code,
            1317
        );
        assert_eq!(budget.used(), 0);
    }

    #[test]
    fn modification_bounds_depth_paths_values_and_cancellation() {
        let cancel = AtomicBool::new(false);
        let apply = |document, path, value, cancel| {
            Modifier::Set.apply(
                "json_set",
                Cell::Text(document),
                [Ok(Cell::Text(path))].into_iter(),
                [Ok((value, false))].into_iter(),
                cancel,
            )
        };
        let insert = |n: usize| Cell::Json(format!("{}0{}", "[".repeat(n), "]".repeat(n)));
        assert!(apply("{}".into(), "$.x".into(), insert(126), &cancel).is_ok());
        let error = apply("{}".into(), "$.x".into(), insert(127), &cancel).unwrap_err();
        assert!(error.message.contains("nesting depth"));
        let error = apply(
            "{}".into(),
            format!("$.\"{}\"", "x".repeat(65536)),
            Cell::Int(1),
            &cancel,
        )
        .unwrap_err();
        assert_eq!(error.code, 20301);
        for (path, value, limit) in [
            (format!("$.{}", "a".repeat(MAX_RESULT)), Cell::Null, "paths"),
            ("$".into(), Cell::Text("a".repeat(MAX_RESULT)), "values"),
            (
                "$".into(),
                Cell::Text("\n".repeat(MAX_RESULT / 2)),
                "result",
            ),
        ] {
            let error = apply("{}".into(), path, value, &cancel).unwrap_err();
            assert!(
                error.message.contains(&format!("{limit} exceed")),
                "{error:?}"
            );
        }
        let cancelled = AtomicBool::new(true);
        let error = apply("{}".into(), "$.x".into(), Cell::Int(1), &cancelled).unwrap_err();
        assert_eq!(error.code, 1317);
    }

    #[test]
    fn checksum_bounds_inline_literals_and_cancellation() {
        let cancel = AtomicBool::new(false);
        for (text, expected) in [
            ("null", vec![4, 1]),
            ("true", vec![4, 2]),
            ("false", vec![4, 3]),
            (r#""中""#, vec![12, 3, 0xe4, 0xb8, 0xad]),
        ] {
            assert_eq!(checksum_bytes(text, &cancel).unwrap(), expected);
        }
        for text in ["1", "[false,1e2]", r#"{"a":-0.0}"#] {
            assert!(
                checksum_bytes(text, &cancel)
                    .unwrap_err()
                    .message
                    .contains("numeric JSON")
            );
        }
        // Empty JSON strings expand to five-byte entries plus length payloads.
        let large_array = format!("[{}\"\"]", "\"\",".repeat(840_000));
        assert!(large_array.len() < MAX_RESULT);
        assert!(
            checksum_bytes(&large_array, &cancel)
                .unwrap_err()
                .message
                .contains("4 MiB")
        );
        assert!(checksum_bytes(&" ".repeat(MAX_RESULT + 1), &cancel).is_err());
        cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(checksum_bytes("null", &cancel).unwrap_err().code, 1317);
    }

    #[test]
    fn normalizes_values_and_rejects_invalid_documents() {
        for (input, expected) in [
            (
                r#"{"z":[true,null,2],"a":1,"a":2}"#,
                r#"{"a": 2, "z": [true, null, 2]}"#,
            ),
            (
                "[1e2,-0.0,0.000001,0.0000001,1e21,18446744073709551615]",
                "[100, -0, 0.000001, 1e-07, 1e+21, 18446744073709551615]",
            ),
            (r#"[-0,-0.0,{"-0":-0},"-0"]"#, r#"[0, -0, {"-0": 0}, "-0"]"#),
            (
                r#"{"汉":"\u4e2d","a":"<&>"}"#,
                r#"{"a": "<&>", "汉": "中"}"#,
            ),
        ] {
            assert_eq!(
                assignment(Cell::Text(input.into())).unwrap(),
                Cell::Json(expected.into())
            );
        }
        for input in ["", "{bad}", "[1,]", "1e400", "1-0"] {
            assert_eq!(
                assignment(Cell::Text(input.into())).unwrap_err().code,
                20301
            );
        }
        let too_long_key = format!("{{\"{}\":1}}", "a".repeat(65536));
        assert_eq!(
            assignment(Cell::Text(too_long_key)).unwrap_err().code,
            20301
        );
    }

    #[test]
    fn assignment_scratch_tracks_json_shape_and_quoted_content() {
        let long_string = format!("\"{}\"", "x".repeat(300_000));
        let long_scratch = assignment_scratch(&long_string);
        assert!(long_scratch > long_string.len());
        assert!(long_scratch < long_string.len() * 16);

        let dense = format!("[{}]", ["0"; 10_000].join(","));
        assert!(assignment_scratch(&dense) > assignment_scratch("[0]") * 100);

        let quoted = r#"["[],:","a\"b","a\\b"]"#;
        let plain = r#"["abcd","aXYb","aXYb"]"#;
        assert_eq!(quoted.len(), plain.len());
        assert_eq!(assignment_scratch(quoted), assignment_scratch(plain));
    }
}
