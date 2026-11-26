//! Bounded Parquet LOAD DATA parsing, object reads and record conversion.
use crate::types::{Cell, Error, Kind, MAX_SCAN, Result, Row, Schema, bad, check_cancel};
use bytes::Bytes;
use chrono::{DateTime, Datelike, NaiveDate};
use futures::StreamExt;
use object_store::{
    ClientOptions, GetOptions, ObjectStore, ObjectStoreExt, RetryConfig, aws::AmazonS3Builder,
    path::Path as ObjectPath,
};
use parquet::{
    basic::{LogicalType, TimeUnit},
    file::reader::{FileReader, SerializedFileReader},
    record::Field as ParquetField,
    schema::types::Type as ParquetType,
};
use sqlparser::{
    ast::{Ident, ObjectName},
    tokenizer::{Token, TokenWithSpan, Whitespace},
};
use std::{
    collections::{BTreeMap, HashMap},
    io::{BufRead, BufReader, Read},
    sync::{Arc, Mutex, atomic::AtomicBool},
    time::Duration,
};

const MAX_ROWS: usize = 100_000;
const MAX_SCHEMA_DEPTH: usize = 32;
const MAX_SCHEMA_NODES: usize = 4096;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

pub(crate) struct LoadData {
    pub table: ObjectName,
    pub columns: Vec<Ident>,
    pub source: LoadSource,
}

pub(crate) enum LoadSource {
    File(String),
    Text(TextSource),
    S3(S3Options),
}

pub(crate) struct TextSource {
    pub(crate) path: String,
    pub(crate) local: bool,
    pub(crate) input: Option<Mutex<Box<dyn Read + Send>>>,
    field_terminator: u8,
    line_terminator: u8,
    ignore_lines: usize,
    parallel: bool,
}

pub(crate) struct TextInput {
    pub source: TextSource,
    pub columns: Vec<TextColumn>,
    pub strict: bool,
    pub variables: LoadVariables,
}

pub(crate) struct TextColumn {
    kind: Kind,
    ordinary_double: bool,
    variable: Option<String>,
}

pub(crate) type LoadVariables = Arc<Mutex<BTreeMap<String, Cell>>>;

pub(crate) fn text_columns(
    schema: &Schema,
    columns: &[usize],
    names: &[Ident],
) -> Result<Vec<TextColumn>> {
    let mut indices = columns.iter();
    let mut field = |index: &usize| {
        let field = &schema.fields[*index];
        TextColumn {
            kind: field.kind.clone(),
            ordinary_double: field.kind == Kind::Float && field.float_display.is_none(),
            variable: None,
        }
    };
    if names.is_empty() {
        return Ok(columns.iter().map(field).collect());
    }
    names
        .iter()
        .map(|name| {
            if name.quote_style.is_none() && name.value.starts_with('@') {
                Ok(TextColumn {
                    kind: Kind::Text,
                    ordinary_double: false,
                    variable: Some(crate::variables::user_variable(name)?),
                })
            } else {
                indices.next().map(&mut field).ok_or_else(invalid_statement)
            }
        })
        .collect()
}

pub(crate) struct S3Options {
    endpoint: String,
    region: String,
    bucket: String,
    filepath: String,
    access_key_id: String,
    secret_access_key: String,
}

fn invalid_statement() -> Error {
    bad("invalid LOAD DATA statement")
}

fn unsupported(message: &'static str) -> Error {
    Error::unsupported(message)
}

fn object_failure() -> Error {
    Error::new(1105, "HY000", "LOAD DATA object request failed")
}

fn invalid_parquet() -> Error {
    Error::new(20301, "HY000", "invalid input: invalid Parquet input")
}

pub(crate) fn has_statement_prefix(sql: &str) -> bool {
    // Skip only leading whitespace and comments. Credentials are never included
    // in this probe or in any subsequent parser diagnostic.
    let bytes = sql.as_bytes();
    let mut offset = 0;
    loop {
        while bytes.get(offset).is_some_and(u8::is_ascii_whitespace) {
            offset += 1;
        }
        if bytes.get(offset..offset + 2) == Some(b"--") {
            offset += 2;
            while bytes.get(offset).is_some_and(|byte| *byte != b'\n') {
                offset += 1;
            }
            continue;
        }
        if bytes.get(offset) == Some(&b'#') {
            while bytes.get(offset).is_some_and(|byte| *byte != b'\n') {
                offset += 1;
            }
            continue;
        }
        if bytes.get(offset..offset + 2) == Some(b"/*") {
            let Some(end) = sql[offset + 2..].find("*/") else {
                return false;
            };
            offset += end + 4;
            continue;
        }
        break;
    }
    sql.get(offset..offset + 4)
        .is_some_and(|word| word.eq_ignore_ascii_case("load"))
        && bytes
            .get(offset + 4)
            .is_none_or(|byte| !byte.is_ascii_alphanumeric() && *byte != b'_')
}

struct LoadParser {
    tokens: Vec<TokenWithSpan>,
    offset: usize,
}

impl LoadParser {
    fn peek(&self) -> &Token {
        &self.tokens[self.offset].token
    }

    fn next(&mut self) -> Token {
        let token = self.tokens[self.offset].token.clone();
        self.offset = (self.offset + 1).min(self.tokens.len() - 1);
        token
    }

    fn word_at(&self, word: &str) -> bool {
        matches!(self.peek(), Token::Word(current)
            if current.quote_style.is_none() && current.value.eq_ignore_ascii_case(word))
    }

    fn consume_word(&mut self, word: &str) -> bool {
        if self.word_at(word) {
            self.next();
            true
        } else {
            false
        }
    }

    fn expect_word(&mut self, word: &str) -> Result<()> {
        self.consume_word(word)
            .then_some(())
            .ok_or_else(invalid_statement)
    }

    fn consume(&mut self, expected: &Token) -> bool {
        if std::mem::discriminant(self.peek()) == std::mem::discriminant(expected) {
            self.next();
            true
        } else {
            false
        }
    }

    fn expect(&mut self, expected: &Token) -> Result<()> {
        self.consume(expected)
            .then_some(())
            .ok_or_else(invalid_statement)
    }

    fn identifier(&mut self) -> Result<Ident> {
        match self.next() {
            Token::Word(word) if !word.value.is_empty() => Ok(Ident {
                value: word.value,
                quote_style: word.quote_style,
                span: sqlparser::tokenizer::Span::empty(),
            }),
            _ => Err(invalid_statement()),
        }
    }

    fn object_name(&mut self) -> Result<ObjectName> {
        let mut parts = vec![self.identifier()?];
        if self.consume(&Token::Period) {
            parts.push(self.identifier()?);
        }
        if parts.len() > 2 || matches!(self.peek(), Token::Period) {
            return Err(invalid_statement());
        }
        Ok(ObjectName(parts))
    }

    fn string(&mut self) -> Result<String> {
        match self.next() {
            Token::SingleQuotedString(value) | Token::DoubleQuotedString(value) => Ok(value),
            _ => Err(invalid_statement()),
        }
    }

    fn options(&mut self) -> Result<HashMap<String, String>> {
        self.expect(&Token::LBrace)?;
        let mut options = HashMap::new();
        if self.consume(&Token::RBrace) {
            return Ok(options);
        }
        loop {
            if options.len() >= 16 {
                return Err(unsupported("LOAD DATA option count exceeds 16"));
            }
            let key = match self.next() {
                Token::Word(word) if word.quote_style.is_none() => word.value,
                Token::SingleQuotedString(value) | Token::DoubleQuotedString(value) => value,
                _ => return Err(invalid_statement()),
            };
            if key.is_empty() || key.len() > 64 {
                return Err(invalid_statement());
            }
            self.expect(&Token::Eq)?;
            let value = self.string()?;
            if options.insert(key.to_ascii_lowercase(), value).is_some() {
                return Err(unsupported("duplicate LOAD DATA option"));
            }
            if self.consume(&Token::RBrace) {
                break;
            }
            self.expect(&Token::Comma)?;
        }
        Ok(options)
    }

    fn columns(&mut self) -> Result<Vec<Ident>> {
        if !self.consume(&Token::LParen) {
            return Ok(Vec::new());
        }
        let mut columns = Vec::new();
        loop {
            let column = self.identifier()?;
            if column.quote_style.is_none() && column.value.starts_with('@') {
                crate::variables::user_variable(&column)?;
            }
            columns.push(column);
            if self.consume(&Token::RParen) {
                return Ok(columns);
            }
            self.expect(&Token::Comma)?;
        }
    }

    fn finish(&mut self, source: &mut LoadSource, columns: &mut Vec<Ident>) -> Result<()> {
        let mut fields = false;
        let mut lines = false;
        let mut parallel = false;
        let mut ignore = false;
        let mut tail_columns = false;
        loop {
            if matches!(source, LoadSource::Text(_)) && self.consume_word("FIELDS") {
                if fields || tail_columns {
                    return Err(unsupported("duplicate LOAD DATA FIELDS clause"));
                }
                fields = true;
                self.expect_word("TERMINATED")?;
                self.expect_word("BY")?;
                let LoadSource::Text(source) = source else {
                    unreachable!()
                };
                source.field_terminator = text_terminator(&self.string()?)?;
                if self.consume_word("ENCLOSED") {
                    self.expect_word("BY")?;
                    if self.string()? != "\"" {
                        return Err(unsupported(
                            "LOAD DATA only supports double-quote enclosure",
                        ));
                    }
                }
                if self.consume_word("ESCAPED") {
                    self.expect_word("BY")?;
                    if self.string()? != "\\" {
                        return Err(unsupported("LOAD DATA only supports backslash escaping"));
                    }
                }
            } else if matches!(source, LoadSource::Text(_)) && self.consume_word("LINES") {
                if lines || tail_columns {
                    return Err(unsupported("duplicate LOAD DATA LINES clause"));
                }
                lines = true;
                self.expect_word("TERMINATED")?;
                self.expect_word("BY")?;
                let LoadSource::Text(source) = source else {
                    unreachable!()
                };
                source.line_terminator = text_terminator(&self.string()?)?;
            } else if matches!(source, LoadSource::Text(_)) && self.consume_word("IGNORE") {
                if ignore || tail_columns {
                    return Err(unsupported("duplicate LOAD DATA IGNORE clause"));
                }
                ignore = true;
                let Token::Number(value, _) = self.next() else {
                    return Err(invalid_statement());
                };
                let count = value.parse::<usize>().map_err(|_| invalid_statement())?;
                if !self.consume_word("LINES") && !self.consume_word("LINE") {
                    return Err(invalid_statement());
                }
                let LoadSource::Text(source) = source else {
                    unreachable!()
                };
                source.ignore_lines = count;
            } else if matches!(source, LoadSource::Text(_)) && matches!(self.peek(), Token::LParen)
            {
                if !columns.is_empty() || parallel {
                    return Err(unsupported("duplicate or misplaced LOAD DATA column list"));
                }
                *columns = self.columns()?;
                tail_columns = true;
            } else if self.consume_word("PARALLEL") {
                if parallel {
                    return Err(unsupported("duplicate LOAD DATA PARALLEL clause"));
                }
                parallel = true;
                let value = self.string()?;
                if !value.eq_ignore_ascii_case("true") && !value.eq_ignore_ascii_case("false") {
                    return Err(unsupported("LOAD DATA PARALLEL requires TRUE or FALSE"));
                }
                if let LoadSource::Text(source) = source {
                    source.parallel = value.eq_ignore_ascii_case("true");
                }
            } else {
                break;
            }
        }
        self.consume(&Token::SemiColon);
        if matches!(self.peek(), Token::EOF) {
            Ok(())
        } else {
            Err(unsupported("LOAD DATA clause is not implemented"))
        }
    }
}

fn text_terminator(value: &str) -> Result<u8> {
    let mut chars = value.chars();
    let decoded = match chars.next() {
        Some('\\') => match chars.next() {
            Some('0') => 0,
            Some('b') => 8,
            Some('t') => b'\t',
            Some('n') => b'\n',
            Some('r') => b'\r',
            Some('Z') => 26,
            Some('\\') => b'\\',
            Some(other) if other.is_ascii() => other as u8,
            _ => return Err(unsupported("LOAD DATA text terminator is invalid")),
        },
        Some(value) if value.is_ascii() => value as u8,
        _ => return Err(unsupported("LOAD DATA text terminator is invalid")),
    };
    if chars.next().is_some() {
        return Err(unsupported("LOAD DATA text terminators must be one byte"));
    }
    Ok(decoded)
}

fn required<'a>(options: &'a HashMap<String, String>, key: &str) -> Result<&'a str> {
    options.get(key).map(String::as_str).ok_or_else(|| {
        if key == "format" {
            unsupported("LOAD DATA requires Parquet format")
        } else {
            invalid_statement()
        }
    })
}

fn reject_unknown(options: &HashMap<String, String>, allowed: &[&str]) -> Result<()> {
    if options.keys().all(|key| allowed.contains(&key.as_str())) {
        Ok(())
    } else {
        Err(unsupported(
            "LOAD DATA option is not implemented for Parquet",
        ))
    }
}

fn validate_path(path: &str) -> Result<()> {
    if path.is_empty()
        || path.trim() != path
        || path.bytes().any(|byte| matches!(byte, 0 | b'\r' | b'\n'))
    {
        Err(invalid_statement())
    } else {
        Ok(())
    }
}

fn validate_endpoint(endpoint: &str) -> Result<()> {
    let remainder = endpoint
        .strip_prefix("http://")
        .or_else(|| endpoint.strip_prefix("https://"))
        .ok_or_else(|| unsupported("LOAD DATA endpoint requires an absolute HTTP(S) URL"))?;
    if endpoint.len() > 2048
        || remainder.is_empty()
        || remainder.starts_with('/')
        || remainder.contains(['@', '\\', '#'])
        || endpoint.chars().any(char::is_whitespace)
    {
        return Err(unsupported("LOAD DATA endpoint is invalid"));
    }
    Ok(())
}

fn local_source(mut options: HashMap<String, String>) -> Result<LoadSource> {
    reject_unknown(&options, &["filepath", "format"])?;
    if !required(&options, "format")?.eq_ignore_ascii_case("parquet") {
        return Err(unsupported("LOAD DATA requires Parquet format"));
    }
    let filepath = options.remove("filepath").ok_or_else(invalid_statement)?;
    validate_path(&filepath)?;
    Ok(LoadSource::File(filepath))
}

fn s3_source(options: HashMap<String, String>) -> Result<LoadSource> {
    reject_unknown(
        &options,
        &[
            "access_key_id",
            "bucket",
            "endpoint",
            "filepath",
            "format",
            "provider",
            "region",
            "secret_access_key",
        ],
    )?;
    if !required(&options, "format")?.eq_ignore_ascii_case("parquet") {
        return Err(unsupported("LOAD DATA requires Parquet format"));
    }
    if !required(&options, "provider")?.eq_ignore_ascii_case("minio") {
        return Err(unsupported("LOAD DATA provider must be minio"));
    }
    let endpoint = required(&options, "endpoint")?.to_owned();
    let region = required(&options, "region")?.to_owned();
    let bucket = required(&options, "bucket")?.to_owned();
    let filepath = required(&options, "filepath")?.to_owned();
    let access_key_id = required(&options, "access_key_id")?.to_owned();
    let secret_access_key = required(&options, "secret_access_key")?.to_owned();
    validate_endpoint(&endpoint)?;
    validate_path(&bucket)?;
    validate_path(&filepath)?;
    if region.is_empty()
        || region.trim() != region
        || access_key_id.is_empty()
        || secret_access_key.is_empty()
    {
        return Err(invalid_statement());
    }
    Ok(LoadSource::S3(S3Options {
        endpoint,
        region,
        bucket,
        filepath,
        access_key_id,
        secret_access_key,
    }))
}

pub(crate) fn parse(tokens: Vec<TokenWithSpan>) -> Result<LoadData> {
    let mut tokens = tokens
        .into_iter()
        .filter(|token| {
            !matches!(
                token.token,
                Token::Whitespace(
                    Whitespace::SingleLineComment { .. } | Whitespace::MultiLineComment(_)
                )
            )
        })
        .filter(|token| !matches!(token.token, Token::Whitespace(_)))
        .collect::<Vec<_>>();
    // The shared tokenizer omits EOF; the dedicated cursor needs one stable
    // sentinel after consuming the final string or semicolon.
    if !matches!(tokens.last().map(|token| &token.token), Some(Token::EOF)) {
        tokens.push(TokenWithSpan {
            token: Token::EOF,
            span: sqlparser::tokenizer::Span::empty(),
        });
    }
    let mut parser = LoadParser { tokens, offset: 0 };
    parser.expect_word("LOAD")?;
    parser.expect_word("DATA")?;
    let local = parser.consume_word("LOCAL");
    let mut source = if parser.consume_word("INFILE") {
        if matches!(parser.peek(), Token::LBrace) {
            let mut options = parser.options()?;
            if local {
                reject_unknown(&options, &["filepath", "format", "compression"])?;
                if options
                    .get("format")
                    .is_some_and(|v| v.eq_ignore_ascii_case("parquet"))
                {
                    return Err(unsupported("load parquet local is not yet implemented"));
                }
                if options
                    .get("format")
                    .is_some_and(|v| !v.eq_ignore_ascii_case("csv"))
                    || options
                        .get("compression")
                        .is_some_and(|v| !v.is_empty() && !v.eq_ignore_ascii_case("none"))
                {
                    return Err(unsupported("LOAD DATA LOCAL format is not implemented"));
                }
                let path = options.remove("filepath").ok_or_else(invalid_statement)?;
                validate_path(&path)?;
                LoadSource::Text(TextSource {
                    path,
                    local: true,
                    input: None,
                    field_terminator: b'\t',
                    line_terminator: b'\n',
                    ignore_lines: 0,
                    parallel: false,
                })
            } else {
                local_source(options)?
            }
        } else {
            let path = parser.string()?;
            validate_path(&path)?;
            LoadSource::Text(TextSource {
                path,
                local,
                input: None,
                field_terminator: b'\t',
                line_terminator: b'\n',
                ignore_lines: 0,
                parallel: false,
            })
        }
    } else if parser.consume_word("URL") {
        if local {
            return Err(unsupported("LOAD DATA LOCAL URL is not implemented"));
        }
        parser.expect_word("S3OPTION")?;
        s3_source(parser.options()?)?
    } else {
        return Err(unsupported("LOAD DATA source is not implemented"));
    };
    parser.expect_word("INTO")?;
    parser.consume_word("TABLE");
    let table = parser.object_name()?;
    let mut columns = parser.columns()?;
    parser.finish(&mut source, &mut columns)?;
    Ok(LoadData {
        table,
        columns,
        source,
    })
}

fn bounded_local_read(path: &str, cancel: &AtomicBool) -> Result<Bytes> {
    check_cancel(cancel)?;
    let file = std::fs::File::open(path).map_err(|_| object_failure())?;
    if file.metadata().map_err(|_| object_failure())?.len() > MAX_SCAN as u64 {
        return Err(Error::resource("LOAD DATA input exceeds 16 MiB"));
    }
    let mut bytes = Vec::new();
    file.take(MAX_SCAN as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| object_failure())?;
    if bytes.len() > MAX_SCAN {
        return Err(Error::resource("LOAD DATA input exceeds 16 MiB"));
    }
    check_cancel(cancel)?;
    Ok(Bytes::from(bytes))
}

async fn s3_request(options: &S3Options) -> Result<Bytes> {
    let client = ClientOptions::new()
        .with_allow_http(true)
        .with_connect_timeout(Duration::from_secs(5))
        .with_timeout(REQUEST_TIMEOUT);
    let retry = RetryConfig {
        max_retries: 0,
        ..RetryConfig::default()
    };
    let store = AmazonS3Builder::new()
        .with_endpoint(options.endpoint.clone())
        .with_region(options.region.clone())
        .with_bucket_name(options.bucket.clone())
        .with_access_key_id(options.access_key_id.clone())
        .with_secret_access_key(options.secret_access_key.clone())
        .with_virtual_hosted_style_request(false)
        .with_client_options(client)
        .with_retry(retry)
        .build()
        .map_err(|_| object_failure())?;
    let location = ObjectPath::from(options.filepath.clone());
    let head = store.head(&location).await.map_err(|_| object_failure())?;
    if head.size > MAX_SCAN as u64 {
        return Err(Error::resource("LOAD DATA input exceeds 16 MiB"));
    }
    let get = GetOptions::new()
        .with_range(Some(0..MAX_SCAN as u64 + 1))
        .with_if_match(head.e_tag.clone());
    let result = store
        .get_opts(&location, get)
        .await
        .map_err(|_| object_failure())?;
    let mut stream = result.into_stream();
    let mut bytes = Vec::with_capacity(head.size as usize);
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|_| object_failure())?;
        if bytes.len().saturating_add(chunk.len()) > MAX_SCAN {
            return Err(Error::resource("LOAD DATA input exceeds 16 MiB"));
        }
        bytes.extend_from_slice(&chunk);
    }
    if bytes.len() as u64 != head.size {
        return Err(object_failure());
    }
    Ok(Bytes::from(bytes))
}

fn bounded_s3_read(options: &S3Options, cancel: &AtomicBool) -> Result<Bytes> {
    check_cancel(cancel)?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| object_failure())?;
    let result = runtime.block_on(async {
        let request = tokio::time::timeout(REQUEST_TIMEOUT, s3_request(options));
        tokio::pin!(request);
        let mut interval = tokio::time::interval(Duration::from_millis(10));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                biased;
                result = &mut request => {
                    return result.map_err(|_| Error::new(1105, "HY000", "LOAD DATA object request timed out"))?;
                }
                _ = interval.tick() => check_cancel(cancel)?,
            }
        }
    });
    runtime.shutdown_background();
    result
}

fn check_schema(schema: &ParquetType, depth: usize, nodes: &mut usize) -> Result<()> {
    *nodes = nodes.saturating_add(1);
    if depth > MAX_SCHEMA_DEPTH || *nodes > MAX_SCHEMA_NODES {
        return Err(Error::resource("Parquet schema exceeds LOAD DATA budget"));
    }
    if schema.is_group() {
        for field in schema.get_fields() {
            check_schema(field, depth + 1, nodes)?;
        }
    }
    Ok(())
}

fn timestamp_cell(value: i64, unit: TimeUnit, adjusted: bool) -> Result<Cell> {
    let micros = match unit {
        TimeUnit::MILLIS => value.checked_mul(1_000),
        TimeUnit::MICROS => Some(value),
        TimeUnit::NANOS => None,
    }
    .ok_or_else(|| unsupported("Parquet TIMESTAMP NANOS is not implemented"))?;
    let utc = DateTime::from_timestamp_micros(micros)
        .ok_or_else(invalid_parquet)?
        .naive_utc();
    if !(1..=9999).contains(&utc.year()) {
        return Err(invalid_parquet());
    }
    let value = utc.format("%Y-%m-%d %H:%M:%S%.6f").to_string();
    Ok(if adjusted {
        Cell::Timestamp(value)
    } else {
        Cell::DateTime(value)
    })
}

fn convert_cell(field: ParquetField, schema: &ParquetType, target: &Kind) -> Result<Cell> {
    let cell = match field {
        ParquetField::Null => Cell::Null,
        ParquetField::Bool(value) => Cell::Int(i64::from(value)),
        ParquetField::Byte(value) => Cell::Int(i64::from(value)),
        ParquetField::Short(value) => Cell::Int(i64::from(value)),
        ParquetField::Int(value) => Cell::Int(i64::from(value)),
        ParquetField::Long(value) => Cell::Int(value),
        ParquetField::UByte(value) => Cell::UInt(u64::from(value)),
        ParquetField::UShort(value) => Cell::UInt(u64::from(value)),
        ParquetField::UInt(value) => Cell::UInt(u64::from(value)),
        ParquetField::ULong(value) => Cell::UInt(value),
        ParquetField::Float16(value) => Cell::Float(f64::from(value)),
        ParquetField::Float(value) => Cell::Float(f64::from(value)),
        ParquetField::Double(value) => Cell::Float(value),
        value @ ParquetField::Decimal(_) => Cell::Decimal(value.to_string()),
        ParquetField::Str(value) => Cell::Text(value),
        ParquetField::Bytes(value) => Cell::Binary(value.data().to_vec()),
        ParquetField::Date(days) => {
            let epoch = NaiveDate::from_ymd_opt(1970, 1, 1).expect("valid Unix epoch");
            let date = epoch
                .checked_add_signed(chrono::Duration::days(i64::from(days)))
                .filter(|date| (1..=9999).contains(&date.year()))
                .ok_or_else(invalid_parquet)?;
            Cell::Date(date.format("%Y-%m-%d").to_string())
        }
        ParquetField::TimeMillis(value) => Cell::Time(
            i64::from(value)
                .checked_mul(1_000)
                .ok_or_else(invalid_parquet)?,
        ),
        ParquetField::TimeMicros(value) => Cell::Time(value),
        ParquetField::TimestampMillis(value) => {
            let (adjusted, unit) = match schema.get_basic_info().logical_type_ref() {
                Some(LogicalType::Timestamp(timestamp)) => {
                    (timestamp.is_adjusted_to_u_t_c, timestamp.unit)
                }
                _ => (true, TimeUnit::MILLIS),
            };
            timestamp_cell(value, unit, adjusted)?
        }
        ParquetField::TimestampMicros(value) => {
            let (adjusted, unit) = match schema.get_basic_info().logical_type_ref() {
                Some(LogicalType::Timestamp(timestamp)) => {
                    (timestamp.is_adjusted_to_u_t_c, timestamp.unit)
                }
                _ => (true, TimeUnit::MICROS),
            };
            timestamp_cell(value, unit, adjusted)?
        }
        value @ (ParquetField::Group(_)
        | ParquetField::ListInternal(_)
        | ParquetField::MapInternal(_)) => {
            if !target.is_text() && *target != Kind::Json {
                return Err(unsupported(
                    "Parquet nested columns require JSON or TEXT targets",
                ));
            }
            let json =
                crate::json::render_value(&value.to_json_value()).map_err(|_| invalid_parquet())?;
            if *target == Kind::Json {
                Cell::Json(json)
            } else {
                Cell::Text(json)
            }
        }
    };
    if matches!(cell, Cell::Float(value) if !value.is_finite()) {
        return Err(invalid_parquet());
    }
    Ok(cell)
}

fn parquet_rows(
    bytes: Bytes,
    schema: &Schema,
    columns: &[usize],
    cancel: &AtomicBool,
) -> Result<Vec<Row>> {
    let reader = SerializedFileReader::new(bytes).map_err(|_| invalid_parquet())?;
    let root = reader
        .metadata()
        .file_metadata()
        .schema_descr()
        .root_schema()
        .clone();
    let mut schema_nodes = 0;
    check_schema(&root, 0, &mut schema_nodes)?;
    let count = reader.metadata().file_metadata().num_rows();
    if count < 0 || count > MAX_ROWS as i64 {
        return Err(Error::resource("LOAD DATA row count exceeds 100000"));
    }
    let fields = root.get_fields();
    if count == 0 {
        if fields.len() != columns.len() {
            return Err(Error::new(
                1136,
                "21S01",
                "Column count doesn't match value count at row 1",
            ));
        }
        return Ok(Vec::new());
    }
    let mut mapping = Vec::with_capacity(columns.len());
    for &column in columns {
        let name = &schema.fields[column].name;
        let mut matches = fields
            .iter()
            .enumerate()
            .filter(|(_, field)| field.name().eq_ignore_ascii_case(name));
        let first = matches.next();
        if matches.next().is_some() {
            return Err(Error::new(
                20301,
                "HY000",
                format!("invalid input: ambiguous Parquet column {name}"),
            ));
        }
        let Some((index, field)) = first else {
            return Err(Error::new(
                20301,
                "HY000",
                format!("invalid input: Parquet column {name} not found"),
            ));
        };
        mapping.push((column, index, field.clone()));
    }
    let iter = reader
        .get_row_iter(None)
        .map_err(|_| invalid_parquet())?
        .with_batch_size(1024);
    let mut rows = Vec::with_capacity(count as usize);
    let mut decoded_bytes = 0usize;
    for record in iter {
        check_cancel(cancel)?;
        let record = record.map_err(|_| invalid_parquet())?;
        let mut record = record
            .into_columns()
            .into_iter()
            .map(|(_, field)| Some(field))
            .collect::<Vec<_>>();
        if record.len() != fields.len() {
            return Err(invalid_parquet());
        }
        let mut row = Vec::with_capacity(mapping.len());
        for (column, index, source_type) in &mapping {
            let field = record[*index].take().ok_or_else(invalid_parquet)?;
            row.push(convert_cell(
                field,
                source_type,
                &schema.fields[*column].kind,
            )?);
        }
        decoded_bytes = decoded_bytes
            .checked_add(
                serde_json::to_vec(&row)
                    .map_err(|_| invalid_parquet())?
                    .len(),
            )
            .ok_or_else(|| Error::resource("LOAD DATA write set exceeds 16 MiB"))?;
        if decoded_bytes > MAX_SCAN {
            return Err(Error::resource("write set exceeds 16 MiB"));
        }
        rows.push(row);
    }
    if rows.len() != count as usize {
        return Err(invalid_parquet());
    }
    Ok(rows)
}

fn invalid_text() -> Error {
    Error::new(20301, "HY000", "invalid input: invalid text input")
}

fn text_cell(bytes: &[u8], quoted: bool) -> Result<Cell> {
    if bytes == b"\\N" || (!quoted && bytes == b"NULL") {
        return Ok(Cell::Null);
    }
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut offset = 0;
    while offset < bytes.len() {
        if bytes[offset] != b'\\' {
            decoded.push(bytes[offset]);
            offset += 1;
            continue;
        }
        offset += 1;
        let Some(escaped) = bytes.get(offset) else {
            return Err(invalid_text());
        };
        decoded.push(match escaped {
            b'0' => 0,
            b'b' => 8,
            b't' => b'\t',
            b'n' => b'\n',
            b'r' => b'\r',
            b'Z' => 26,
            other => *other,
        });
        offset += 1;
    }
    String::from_utf8(decoded)
        .map(Cell::Text)
        .map_err(|_| invalid_text())
}

fn text_row(
    line: &[u8],
    field_terminator: u8,
    expected: Option<usize>,
    strict: bool,
    row: usize,
) -> Result<Row> {
    let mut fields = Vec::new();
    let mut offset = 0;
    loop {
        let quoted = line.get(offset) == Some(&b'"');
        if quoted {
            offset += 1;
        }
        let mut value = Vec::new();
        let mut closed = !quoted;
        while offset < line.len() {
            let byte = line[offset];
            if byte == b'\\' {
                let Some(next) = line.get(offset + 1) else {
                    return Err(invalid_text());
                };
                value.extend_from_slice(&[byte, *next]);
                offset += 2;
            } else if quoted && byte == b'"' {
                match line.get(offset + 1) {
                    Some(b'"') => {
                        value.push(b'"');
                        offset += 2;
                    }
                    None => {
                        offset += 1;
                        closed = true;
                        break;
                    }
                    Some(next) if *next == field_terminator => {
                        offset += 1;
                        closed = true;
                        break;
                    }
                    _ => {
                        value.push(byte);
                        offset += 1;
                    }
                }
            } else if !quoted && byte == field_terminator {
                break;
            } else {
                value.push(byte);
                offset += 1;
            }
        }
        if !closed {
            return Err(invalid_text());
        }
        fields.push((value, quoted));
        if offset == line.len() {
            break;
        }
        offset += 1;
    }
    if strict
        && expected.is_some_and(|count| fields.len() == count + 1)
        && fields
            .last()
            .is_some_and(|(field, quoted)| field.is_empty() && !quoted)
    {
        fields.pop();
    }
    if strict && expected.is_some_and(|count| fields.len() != count) {
        return Err(Error::new(
            1136,
            "21S01",
            format!("Column count doesn't match value count at row {row}"),
        ));
    }
    let mut cells: Row = fields
        .into_iter()
        .map(|(value, quoted)| text_cell(&value, quoted))
        .collect::<Result<_>>()?;
    if let Some(count) = expected {
        cells.truncate(count);
        cells.resize(count, Cell::Null);
    }
    Ok(cells)
}

struct RawTextBatch {
    first_row: usize,
    lines: Vec<Vec<u8>>,
}

impl RawTextBatch {
    fn parse(self, source: &TextSource, columns: &[TextColumn], strict: bool) -> Result<Vec<Row>> {
        self.lines
            .iter()
            .enumerate()
            .map(|(index, line)| {
                let mut row = text_row(
                    line,
                    source.field_terminator,
                    Some(columns.len()),
                    strict,
                    self.first_row + index,
                )?;
                for (value, column) in row.iter_mut().zip(columns) {
                    let kind = &column.kind;
                    let Cell::Text(text) = value else { continue };
                    if kind.is_text() || kind.is_binary() || *kind == Kind::Json {
                        continue;
                    }
                    let trimmed = text.trim();
                    if trimmed.is_empty() {
                        *value = if source.parallel && (kind.is_number() || *kind == Kind::Bool) {
                            Cell::Int(0)
                        } else {
                            Cell::Null
                        };
                    } else if column.ordinary_double {
                        let valid = trimmed.bytes().all(|byte| {
                            byte.is_ascii_digit()
                                || matches!(byte, b'+' | b'-' | b'.' | b'e' | b'E')
                        });
                        let parsed = trimmed.parse::<f64>().ok().filter(|v| v.is_finite());
                        // Do not silently turn an unverified underflow into zero.
                        let underflow = parsed == Some(0.0)
                            && trimmed
                                .split(['e', 'E'])
                                .next()
                                .unwrap_or("")
                                .bytes()
                                .any(|b| (b'1'..=b'9').contains(&b));
                        *value = if valid && !underflow {
                            Cell::Float(parsed.ok_or_else(|| {
                                Error::new(1264, "22003", "invalid LOAD DATA DOUBLE value")
                            })?)
                        } else {
                            return Err(Error::new(
                                1264,
                                "22003",
                                "invalid LOAD DATA DOUBLE value",
                            ));
                        };
                    } else if trimmed.len() != text.len() {
                        *text = trimmed.to_owned();
                    }
                }
                Ok(row)
            })
            .collect()
    }
}

// A closing quote is known only after the next byte: MO accepts both doubled
// quotes and unescaped quotes inside a quoted field.
fn read_text_record<R: BufRead>(
    reader: &mut R,
    source: &TextSource,
    record: &mut Vec<u8>,
    cancel: &AtomicBool,
) -> Result<bool> {
    let mut quoted = false;
    let mut quote_pending = false;
    let mut escaped = false;
    let mut field_start = true;
    loop {
        check_cancel(cancel)?;
        let buffer = reader.fill_buf().map_err(|_| object_failure())?;
        if buffer.is_empty() {
            if quoted && !quote_pending {
                return Err(invalid_text());
            }
            return Ok(!record.is_empty());
        }
        let mut end = None;
        for (index, &byte) in buffer.iter().enumerate() {
            if record.len() + index >= MAX_SCAN {
                return Err(Error::resource("LOAD DATA text row exceeds 16 MiB"));
            }
            if escaped {
                escaped = false;
                field_start = false;
                continue;
            }
            let is_terminator = byte == source.line_terminator
                || (source.line_terminator == b'\n' && byte == b'\r');
            if quote_pending {
                quote_pending = false;
                if byte == b'"' {
                    continue;
                }
                if byte == source.field_terminator || is_terminator {
                    quoted = false;
                }
            }
            if byte == b'\\' {
                escaped = true;
                field_start = false;
            } else if quoted {
                if byte == b'"' {
                    quote_pending = true;
                }
            } else if is_terminator {
                end = Some((index, byte));
                break;
            } else if byte == source.field_terminator {
                field_start = true;
            } else {
                if field_start && byte == b'"' {
                    quoted = true;
                }
                field_start = false;
            }
        }
        if let Some((index, terminator)) = end {
            record.extend_from_slice(&buffer[..index]);
            reader.consume(index + 1);
            if terminator == b'\r' && source.line_terminator == b'\n' {
                let next = reader.fill_buf().map_err(|_| object_failure())?;
                if next.first() == Some(&b'\n') {
                    reader.consume(1);
                }
            }
            return Ok(true);
        }
        let length = buffer.len();
        record.extend_from_slice(buffer);
        reader.consume(length);
    }
}

fn read_raw_text_batch<R: BufRead>(
    reader: &mut R,
    source: &TextSource,
    next_row: &mut usize,
    row_limit: Option<usize>,
    cancel: &AtomicBool,
) -> Result<Option<RawTextBatch>> {
    let mut first_row = *next_row + 1;
    let mut lines = Vec::with_capacity(crate::batch::BATCH_ROWS);
    let mut line = Vec::new();
    while lines.len() < crate::batch::BATCH_ROWS {
        check_cancel(cancel)?;
        line.clear();
        if !read_text_record(reader, source, &mut line, cancel)? {
            break;
        }
        *next_row += 1;
        if *next_row <= source.ignore_lines {
            text_row(&line, source.field_terminator, None, true, *next_row)?;
            first_row = *next_row + 1;
            continue;
        }
        if row_limit.is_some_and(|limit| *next_row - source.ignore_lines > limit) {
            return Err(Error::resource("LOAD DATA row count exceeds 100000"));
        }
        lines.push(line.clone());
    }
    Ok((!lines.is_empty()).then_some(RawTextBatch { first_row, lines }))
}

fn read_text<R: BufRead>(
    mut reader: R,
    source: &TextSource,
    columns: &[TextColumn],
    strict: bool,
    row_limit: Option<usize>,
    (cancel, variables): (&AtomicBool, &LoadVariables),
    mut sink: impl FnMut(Vec<Row>) -> Result<()>,
) -> Result<()> {
    let requested_workers = if source.parallel {
        std::thread::available_parallelism()
            .map(usize::from)
            .unwrap_or(1)
            .min(4)
    } else {
        1
    };
    let started = std::time::Instant::now();
    let mut read_time = std::time::Duration::ZERO;
    let mut parse_time = std::time::Duration::ZERO;
    let mut write_time = std::time::Duration::ZERO;
    let mut next_row = 0usize;
    let mut read_rows = 0usize;
    let mut parsed_rows = 0usize;
    let mut written_rows = 0usize;
    let mut batches = 0usize;
    let mut max_batch_rows = 0usize;
    let mut max_workers = 0usize;
    loop {
        let reading = std::time::Instant::now();
        let previous_row = next_row;
        let mut raw = Vec::with_capacity(requested_workers);
        for _ in 0..requested_workers {
            match read_raw_text_batch(&mut reader, source, &mut next_row, row_limit, cancel)? {
                Some(batch) => raw.push(batch),
                None => break,
            }
        }
        read_time += reading.elapsed();
        read_rows += next_row - previous_row;
        if raw.is_empty() {
            break;
        }
        let actual_workers = raw.len();
        max_workers = max_workers.max(actual_workers);
        let parsing = std::time::Instant::now();
        let parsed = if actual_workers == 1 {
            raw.into_iter()
                .map(|batch| batch.parse(source, columns, strict))
                .collect::<Result<Vec<_>>>()?
        } else {
            std::thread::scope(|scope| {
                let handles = raw
                    .into_iter()
                    .map(|batch| scope.spawn(move || batch.parse(source, columns, strict)))
                    .collect::<Vec<_>>();
                handles
                    .into_iter()
                    .map(|handle| {
                        handle.join().map_err(|_| {
                            Error::new(1105, "HY000", "LOAD DATA text parser worker failed")
                        })?
                    })
                    .collect::<Result<Vec<_>>>()
            })?
        };
        parse_time += parsing.elapsed();
        batches += parsed.len();
        parsed_rows += parsed.iter().map(Vec::len).sum::<usize>();
        for rows in parsed {
            max_batch_rows = max_batch_rows.max(rows.len());
            let count = rows.len();
            let writing = std::time::Instant::now();
            let rows = if columns.iter().any(|column| column.variable.is_some()) {
                let mut vars = variables.lock().map_err(|_| object_failure())?;
                rows.into_iter()
                    .map(|row| {
                        row.into_iter()
                            .zip(columns)
                            .filter_map(|(value, column)| {
                                if let Some(name) = &column.variable {
                                    vars.insert(name.clone(), value);
                                    None
                                } else {
                                    Some(value)
                                }
                            })
                            .collect()
                    })
                    .collect()
            } else {
                rows
            };
            sink(rows)?;
            write_time += writing.elapsed();
            written_rows += count;
        }
    }
    if crate::batch::telemetry_enabled() {
        let query_id = crate::batch::telemetry_query_id();
        eprintln!(
            "{{\"event\":\"load_text\",\"query_id\":{query_id},\"read_rows\":{read_rows},\"parsed_rows\":{parsed_rows},\"written_rows\":{written_rows},\"batches\":{batches},\"max_batch_rows\":{max_batch_rows},\"batch_row_limit\":{},\"requested_workers\":{requested_workers},\"max_actual_workers\":{max_workers},\"read_ms\":{:.3},\"parse_ms\":{:.3},\"write_ms\":{:.3},\"total_ms\":{:.3}}}",
            crate::batch::BATCH_ROWS,
            read_time.as_secs_f64() * 1000.0,
            parse_time.as_secs_f64() * 1000.0,
            write_time.as_secs_f64() * 1000.0,
            started.elapsed().as_secs_f64() * 1000.0,
        );
    }
    Ok(())
}

pub(crate) fn stream_text(
    input: &TextInput,
    cancel: &AtomicBool,
    sink: impl FnMut(Vec<Row>) -> Result<()>,
) -> Result<()> {
    check_cancel(cancel)?;
    let file: Box<dyn Read + '_> = if input.source.local {
        let stream = input
            .source
            .input
            .as_ref()
            .ok_or_else(|| unsupported("LOAD DATA LOCAL requires a client stream"))?;
        // The stream is held by this statement only and its reader is consumed here.
        Box::new(SharedInput(stream))
    } else {
        Box::new(std::fs::File::open(&input.source.path).map_err(|_| object_failure())?)
    };
    read_text(
        BufReader::new(file),
        &input.source,
        &input.columns,
        input.strict,
        None,
        (cancel, &input.variables),
        sink,
    )
}

struct SharedInput<'a>(&'a Mutex<Box<dyn Read + Send>>);
impl Read for SharedInput<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .map_err(|_| std::io::Error::other("LOAD DATA stream poisoned"))?
            .read(buf)
    }
}

pub(crate) fn rows(
    source: &LoadSource,
    schema: &Schema,
    columns: &[usize],
    strict: bool,
    cancel: &AtomicBool,
    names: &[Ident],
    variables: &LoadVariables,
) -> Result<Vec<Row>> {
    match source {
        LoadSource::Text(source) => {
            let bytes = if source.local {
                let stream = source
                    .input
                    .as_ref()
                    .ok_or_else(|| unsupported("LOAD DATA LOCAL requires a client stream"))?;
                let mut bytes = Vec::new();
                SharedInput(stream)
                    .take(MAX_SCAN as u64 + 1)
                    .read_to_end(&mut bytes)
                    .map_err(|_| object_failure())?;
                if bytes.len() > MAX_SCAN {
                    return Err(Error::resource("LOAD DATA input exceeds 16 MiB"));
                }
                Bytes::from(bytes)
            } else {
                bounded_local_read(&source.path, cancel)?
            };
            let mut rows = Vec::new();
            let columns = text_columns(schema, columns, names)?;
            read_text(
                BufReader::new(bytes.as_ref()),
                source,
                &columns,
                strict,
                Some(MAX_ROWS),
                (cancel, variables),
                |batch| {
                    rows.extend(batch);
                    Ok(())
                },
            )?;
            Ok(rows)
        }
        LoadSource::File(path) => {
            let bytes = bounded_local_read(path, cancel)?;
            parquet_rows(bytes, schema, columns, cancel)
        }
        LoadSource::S3(options) => {
            let bytes = bounded_s3_read(options, cancel)?;
            parquet_rows(bytes, schema, columns, cancel)
        }
    }
}
