//! Typed result frame encoder. The test decoder below remains the semantic fixture oracle.
use mors_kernel::engine::{Cell, Column, ColumnCell, Error, Reply};
mod sink;
#[cfg(test)]
thread_local! {
    static INTERRUPT: std::cell::RefCell<Option<std::sync::Arc<std::sync::atomic::AtomicBool>>> =
        const { std::cell::RefCell::new(None) };
    pub(crate) static DRAIN_PREFIX: std::cell::Cell<(usize, usize)> =
        const { std::cell::Cell::new((0, 0)) };
}
#[cfg(test)]
pub(crate) fn interrupt_after_chunk(flag: std::sync::Arc<std::sync::atomic::AtomicBool>) {
    INTERRUPT.set(Some(flag));
}
#[cfg(test)]
use serde_json::{Value, json};
pub(crate) use sink::{PendingBytesGuard, TypedBatchSink};
#[cfg(test)]
pub(crate) use sink::{pending_typed_bytes, set_pending_typed_limit_for_test};
type Result<T> = std::result::Result<T, &'static str>;

fn header(typ: u8, seq: u64, payload: &[u8]) -> Vec<u8> {
    let mut out = frame_header(typ, seq, payload.len());
    out.extend_from_slice(payload);
    out
}
fn frame_header(typ: u8, seq: u64, len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(49 + len);
    out.extend_from_slice(b"MORSBCH1");
    out.extend_from_slice(&1u16.to_le_bytes());
    out.push(typ);
    out.extend_from_slice(&[0u32, 21, 16, 11, 3, 3, 3][typ as usize].to_le_bytes());
    out.extend_from_slice(&49u16.to_le_bytes());
    out.extend_from_slice(&((49 + len) as u64).to_le_bytes());
    out.extend_from_slice(&7u64.to_le_bytes());
    out.extend_from_slice(&9u64.to_le_bytes());
    out.extend_from_slice(&seq.to_le_bytes());
    out
}
fn wire_column(c: &Column) -> std::result::Result<(u8, usize, usize, usize), Error> {
    if !c.has_metadata()
        && c.kind == "vector"
        && c.length.is_none()
        && c.scale.is_none()
        && let Some(dim @ 1..=4096) = c.dimension
    {
        return Ok((if c.is_vector64() { 13 } else { 12 }, 0, 0, dim));
    }
    if c.has_metadata() || c.dimension.is_some() {
        return Err(Error::unsupported(format!(
            "typed {} column metadata",
            c.kind
        )));
    }
    match (c.kind.as_str(), c.length, c.scale) {
        ("decimal", Some(w @ 1..=76), Some(s)) if s <= w => return Ok((4, w, s, 0)),
        ("date", None, None) => return Ok((5, 0, 0, 0)),
        ("datetime", None, Some(s @ 0..=6)) => return Ok((6, 0, s, 0)),
        ("timestamp", None, Some(s @ 0..=6)) => return Ok((7, 0, s, 0)),
        ("time", None, Some(s @ 0..=6)) => return Ok((8, 0, s, 0)),
        ("binary", None, None) => return Ok((11, 0, 0, 0)),
        ("binary", Some(w @ 0..=65535), None) => return Ok((11, w, 1, 0)),
        ("blob", length, None) if length.unwrap_or_default() <= (u32::MAX / 3) as usize => {
            let flags = 2 + usize::from(length.is_some());
            return Ok((11, length.unwrap_or_default(), flags, 0));
        }
        ("varchar" | "text", length, None) if length.unwrap_or_default() <= u32::MAX as usize => {
            let flags = usize::from(length.is_some()) + 2 * usize::from(c.kind == "text");
            return Ok((9, length.unwrap_or_default(), flags, 0));
        }
        ("char", length, None) if length.unwrap_or_default() <= 255 => {
            let flags = 4 + usize::from(length.is_some());
            return Ok((9, length.unwrap_or_default(), flags, 0));
        }
        (_, None, None) => {}
        _ => {
            return Err(Error::unsupported(format!(
                "typed {} column metadata",
                c.kind
            )));
        }
    }
    Ok(match c.kind.as_str() {
        "int" => (1, 0, 0, 0),
        "int8" => (1, 8, 0, 0),
        "int16" => (1, 16, 0, 0),
        "int24" => (1, 24, 0, 0),
        "int32" => (1, 32, 0, 0),
        "int64" => (1, 64, 0, 0),
        "boolean" => (1, 1, 0, 0),
        "uint8" => (2, 8, 0, 0),
        "uint16" => (2, 16, 0, 0),
        "uint32" => (2, 32, 0, 0),
        "uint64" => (2, 64, 0, 0),
        "float32" => (3, 32, 0, 0),
        "float" => (3, 64, 0, 0),
        "json" => (10, 0, 0, 0),
        _ => return Err(Error::unsupported(format!("typed kind {}", c.kind))),
    })
}

fn valid_decimal(s: &str, scale: usize) -> bool {
    let s = s.strip_prefix('-').unwrap_or(s);
    let digits = |x: &str| !x.is_empty() && x.bytes().all(|b| b.is_ascii_digit());
    match s.split_once('.') {
        Some((whole, frac)) => digits(whole) && digits(frac) && frac.len() <= scale,
        None => digits(s),
    }
}

// The kernel's calendar module is private. Validate canonical ASCII fields
// directly, including Gregorian century boundaries, without normalizing input.
fn valid_calendar(s: &str, scale: Option<usize>) -> bool {
    let b = s.as_bytes();
    if b.len() != if scale.is_some() { 26 } else { 10 } {
        return false;
    }
    let pair = |i: usize| -> u32 {
        if b[i].is_ascii_digit() && b[i + 1].is_ascii_digit() {
            u32::from(b[i] - b'0') * 10 + u32::from(b[i + 1] - b'0')
        } else {
            100
        }
    };
    let year = pair(0) * 100 + pair(2);
    if pair(0) > 99 || pair(2) > 99 || year == 0 || b[4] != b'-' || b[7] != b'-' {
        return false;
    }
    let leap = year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
    let days = match pair(5) {
        2 => 28 + u32::from(leap),
        4 | 6 | 9 | 11 => 30,
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        _ => return false,
    };
    if !(1..=days).contains(&pair(8)) {
        return false;
    }
    scale.is_none_or(|n| {
        b[10] == b' '
            && pair(11) < 24
            && b[13] == b':'
            && pair(14) < 60
            && b[16] == b':'
            && pair(17) < 60
            && b[19] == b'.'
            && b[20..].iter().all(u8::is_ascii_digit)
            && b[20 + n..].iter().all(|&x| x == b'0')
    })
}

fn variable_bytes<'a>(c: &Column, cell: ColumnCell<'a>) -> std::result::Result<&'a [u8], Error> {
    match (c.kind.as_str(), cell) {
        ("decimal", ColumnCell::Decimal(s)) if valid_decimal(s, c.scale.unwrap_or_default()) => {
            Ok(s.as_bytes())
        }
        ("date", ColumnCell::Date(s)) if valid_calendar(s, None) => Ok(s.as_bytes()),
        ("datetime", ColumnCell::DateTime(s)) | ("timestamp", ColumnCell::Timestamp(s))
            if valid_calendar(s, c.scale) =>
        {
            Ok(s.as_bytes())
        }
        ("binary" | "blob", ColumnCell::Binary(b)) => Ok(b),
        ("varchar" | "text" | "char", ColumnCell::Text(s)) | ("json", ColumnCell::Json(s)) => {
            Ok(s.as_bytes())
        }
        _ => Err(Error::unsupported(format!("typed cell kind {}", c.kind))),
    }
}

fn variable(kind: u8) -> bool {
    matches!(kind, 4..=7 | 9..=11)
}

fn fixed_bytes(c: &Column, cell: ColumnCell<'_>) -> std::result::Result<[u8; 8], Error> {
    let kind = c.kind.as_str();
    const MAX_TIME: u64 = (2562047787 * 3600 + 59 * 60 + 59) * 1_000_000 + 999_999;
    match (kind, cell) {
        ("time", ColumnCell::Time(v))
            if v.unsigned_abs() <= MAX_TIME
                && v % 10_i64.pow(6 - c.scale.unwrap_or_default() as u32) == 0 =>
        {
            Ok(v.to_le_bytes())
        }
        ("int" | "int8" | "int16" | "int24" | "int32" | "int64", ColumnCell::Int(v)) => {
            Ok(v.to_le_bytes())
        }
        ("boolean", ColumnCell::Int(v @ 0..=1)) => Ok(v.to_le_bytes()),
        ("uint8", ColumnCell::Int(v)) if u8::try_from(v).is_ok() => Ok((v as u64).to_le_bytes()),
        ("uint16", ColumnCell::Int(v)) if u16::try_from(v).is_ok() => Ok((v as u64).to_le_bytes()),
        ("uint32", ColumnCell::Int(v)) if u32::try_from(v).is_ok() => Ok((v as u64).to_le_bytes()),
        ("uint64", ColumnCell::UInt(v)) => Ok(v.to_le_bytes()),
        ("float" | "float32", ColumnCell::Float(v))
            if v.is_finite() && (kind == "float" || f64::from(v as f32) == v) =>
        {
            Ok(v.to_bits().to_le_bytes())
        }
        _ => Err(Error::unsupported(format!("typed cell kind {kind}"))),
    }
}

enum CellPayload<'a> {
    Fixed([u8; 8]),
    Variable(&'a [u8]),
    Vector(&'a [f32]),
    Vector64(&'a [f64]),
}

impl CellPayload<'_> {
    fn len(&self) -> usize {
        // Vector lengths have already been checked against the bounded schema dimension.
        match self {
            Self::Fixed(bytes) => bytes.len(),
            Self::Variable(bytes) => bytes.len(),
            Self::Vector(values) => std::mem::size_of_val(*values),
            Self::Vector64(values) => std::mem::size_of_val(*values),
        }
    }
    fn append_to(self, data: &mut Vec<u8>) -> std::result::Result<(), Error> {
        let bytes = self.len();
        if data
            .len()
            .checked_add(bytes)
            .is_none_or(|n| n > COLUMN_LIMIT)
        {
            return Err(Error::new(
                1037,
                "HY001",
                "typed column payload exceeds 4 MiB",
            ));
        }
        match self {
            Self::Fixed(bytes) => data.extend_from_slice(&bytes),
            Self::Variable(bytes) => data.extend_from_slice(bytes),
            Self::Vector(values) => data.extend(values.iter().flat_map(|v| v.to_le_bytes())),
            Self::Vector64(values) => data.extend(values.iter().flat_map(|v| v.to_le_bytes())),
        }
        Ok(())
    }
}

fn cell_payload<'a>(
    c: &Column,
    kind: u8,
    dim: usize,
    cell: ColumnCell<'a>,
) -> std::result::Result<CellPayload<'a>, Error> {
    match (kind, cell) {
        (12, ColumnCell::Vector(values))
            if values.len() == dim && values.iter().all(|v| v.is_finite()) =>
        {
            Ok(CellPayload::Vector(values))
        }
        (13, ColumnCell::Vector64(values))
            if values.len() == dim && values.iter().all(|v| v.is_finite()) =>
        {
            Ok(CellPayload::Vector64(values))
        }
        (12 | 13, _) => Err(Error::unsupported(
            "typed vector cell precision, dimension or element",
        )),
        _ if variable(kind) => variable_bytes(c, cell).map(CellPayload::Variable),
        _ => fixed_bytes(c, cell).map(CellPayload::Fixed),
    }
}

pub(crate) fn encode_schema(reply: &Reply) -> std::result::Result<Vec<u8>, Error> {
    encode_schema_columns(&reply.columns)
}
fn encode_schema_columns(columns: &[Column]) -> std::result::Result<Vec<u8>, Error> {
    let mut p = Vec::new();
    p.extend_from_slice(&(columns.len() as u32).to_le_bytes());
    for (i, c) in columns.iter().enumerate() {
        let (kind, width, scale, dim) = wire_column(c)?;
        if c.name.len() > u16::MAX as usize {
            return Err(Error::new(1037, "HY001", "typed schema too large"));
        }
        p.extend_from_slice(&(i as u16).to_le_bytes());
        p.push(kind);
        p.extend_from_slice(&(width as u32).to_le_bytes());
        p.push(scale as u8);
        p.extend_from_slice(&(dim as u32).to_le_bytes());
        p.extend_from_slice(&(c.name.len() as u16).to_le_bytes());
        p.extend_from_slice(c.name.as_bytes());
    }
    Ok(header(1, 0, &p))
}
pub(crate) fn validate_reply(reply: &Reply) -> std::result::Result<(), Error> {
    if reply
        .rows
        .iter()
        .any(|row| row.len() != reply.columns.len())
    {
        return Err(Error::unsupported("typed row column mismatch"));
    }
    for (i, c) in reply.columns.iter().enumerate() {
        let (kind, _, _, dim) = wire_column(c)?;
        for row in &reply.rows {
            let cell = &row[i];
            if !matches!(cell, Cell::Null) {
                cell_payload(c, kind, dim, cell.into())?;
            }
        }
    }
    Ok(())
}

const FRAME_LIMIT: usize = 8 * 1024 * 1024;
const COLUMN_LIMIT: usize = 4 * 1024 * 1024;
const CELL_LIMIT: usize = 1_048_576;

// 49-byte frame header, two counts, then per-column kind, dimension,
// bitmap length, bitmap, payload length and optional u32 offsets.
fn overhead(cols: usize, variable_cols: usize, rows: usize) -> usize {
    57 + cols * (17 + rows.div_ceil(8)) + variable_cols * 4 * (rows + 1)
}

fn check_integer(column: &Column, v: i64) -> std::result::Result<(), Error> {
    let valid = match column.kind.as_str() {
        "int8" => i8::try_from(v).is_ok(),
        "int16" => i16::try_from(v).is_ok(),
        "int32" => i32::try_from(v).is_ok(),
        _ => true,
    };
    if !valid {
        return Err(Error::unsupported("integer out of range"));
    }
    Ok(())
}
fn batch_prefix(reply: &Reply, preflight: bool) -> std::result::Result<usize, Error> {
    let cols = reply.columns.len();
    if !(1..=4096).contains(&cols) {
        return Err(Error::new(1037, "HY001", "invalid typed column count"));
    }
    let kinds = reply
        .columns
        .iter()
        .map(wire_column)
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let vars = kinds.iter().filter(|k| variable(k.0)).count();
    let mut sizes = vec![0usize; cols];
    let mut total = 0;
    let too_large = || Error::new(1037, "HY001", "typed result cannot fit in one batch");
    if overhead(cols, vars, 0) > FRAME_LIMIT {
        return Err(too_large());
    }
    for (i, row) in reply.rows.iter().enumerate() {
        // Admission checks each row in isolation before exposing the schema.
        let count = if preflight { 1 } else { i + 1 };
        if count > CELL_LIMIT / cols {
            return Ok(i);
        }
        if preflight {
            total = 0;
        }
        let mut oversized = false;
        if row.len() != cols {
            return Err(Error::unsupported("typed row column mismatch"));
        }
        for (j, cell) in row.iter().enumerate() {
            if matches!(cell, Cell::Null) {
                continue;
            }
            let (kind, _, _, dim) = kinds[j];
            if preflight && let Cell::Int(v) = cell {
                check_integer(&reply.columns[j], *v)?;
            }
            let bytes = cell_payload(&reply.columns[j], kind, dim, cell.into())?.len();
            sizes[j] = if preflight { bytes } else { sizes[j] + bytes };
            total += bytes;
            if sizes[j] > COLUMN_LIMIT {
                oversized = true;
                break;
            }
        }
        if oversized || total + overhead(cols, vars, count) > FRAME_LIMIT {
            return if preflight || i == 0 {
                Err(too_large())
            } else {
                Ok(i)
            };
        }
    }
    Ok(reply.rows.len())
}

fn adaptive_schema(columns: &[Column]) -> bool {
    columns
        .iter()
        .all(|c| c.name.len() <= 1024 && !matches!(c.kind.as_str(), "int24" | "int64"))
}
pub(crate) fn can_stream_reply(reply: &Reply) -> bool {
    (1..=4096).contains(&reply.columns.len())
        && adaptive_schema(&reply.columns)
        && encode_schema(reply).is_ok_and(|s| s.len() <= FRAME_LIMIT)
        && validate_reply(reply).is_ok()
        && batch_prefix(reply, true).is_ok()
}

pub(crate) fn detach_typed_batch(reply: &mut Reply) -> std::result::Result<Option<Reply>, Error> {
    let count = batch_prefix(reply, false)?;
    Ok((count < reply.rows.len()).then(|| {
        let mut rest = Reply::default();
        rest.columns = reply.columns.clone();
        rest.rows = reply.rows.split_off(count);
        rest
    }))
}

pub(crate) fn encode_batch(reply: &Reply, seq: u64) -> std::result::Result<Vec<u8>, Error> {
    let rows = reply.rows.len();
    let cols = reply.columns.len();
    if !(1..=4096).contains(&cols) || rows > CELL_LIMIT / cols {
        return Err(Error::new(1037, "HY001", "invalid typed batch shape"));
    }
    let mut p = Vec::new();
    p.extend_from_slice(&(rows as u32).to_le_bytes());
    p.extend_from_slice(&(cols as u32).to_le_bytes());
    for col in 0..cols {
        let column = &reply.columns[col];
        let (kind, _, _, dim) = wire_column(column)?;
        p.push(kind);
        p.extend_from_slice(&(dim as u32).to_le_bytes());
        let mut bitmap = vec![0u8; rows.div_ceil(8)];
        let mut data = Vec::new();
        let mut offsets = Vec::new();
        if variable(kind) {
            offsets.reserve(rows + 1);
            offsets.push(0u32);
        }
        for (r, row) in reply.rows.iter().enumerate() {
            match row.get(col) {
                Some(Cell::Null) => bitmap[r / 8] |= 1 << (r % 8),
                Some(cell) => cell_payload(column, kind, dim, cell.into())?.append_to(&mut data)?,
                None => return Err(Error::unsupported("typed row column mismatch")),
            }
            if variable(kind) {
                offsets.push(data.len() as u32);
            }
        }
        p.extend_from_slice(&(bitmap.len() as u32).to_le_bytes());
        p.extend_from_slice(&bitmap);
        p.extend_from_slice(&(data.len() as u64).to_le_bytes());
        for x in offsets {
            p.extend_from_slice(&x.to_le_bytes());
        }
        p.extend_from_slice(&data);
    }
    if p.len() + 49 > FRAME_LIMIT {
        return Err(Error::new(1037, "HY001", "typed frame exceeds 8 MiB"));
    }
    Ok(header(2, seq, &p))
}
pub(crate) fn encode_end(seq: u64) -> Vec<u8> {
    header(5, seq, &[])
}
pub(crate) fn encode_status(status: crate::database::TypedStatus, seq: u64) -> Vec<u8> {
    let mut p = Vec::with_capacity(26);
    p.extend_from_slice(&status.affected.to_le_bytes());
    p.extend_from_slice(&status.insert_id.to_le_bytes());
    p.push(u8::from(status.in_transaction));
    p.push(u8::from(status.autocommit));
    p.extend_from_slice(&status.wait_timeout.to_le_bytes());
    header(3, seq, &p)
}
struct Reader<'a>(&'a [u8]);
impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let (a, b) = self.0.split_at_checked(n).ok_or("truncated")?;
        self.0 = b;
        Ok(a)
    }
    fn bytes<const N: usize>(&mut self) -> Result<[u8; N]> {
        self.take(N)?.try_into().map_err(|_| "truncated")
    }
    fn byte(&mut self) -> Result<u8> {
        Ok(self.bytes::<1>()?[0])
    }
    #[cfg(test)]
    fn short(&mut self) -> Result<u16> {
        Ok(u16::from_le_bytes(self.bytes()?))
    }
    fn size(&mut self) -> Result<usize> {
        Ok(u32::from_le_bytes(self.bytes()?) as usize)
    }
    fn long(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.bytes()?))
    }
}
#[cfg(test)]
impl<'a> Reader<'a> {
    fn boolean(&mut self) -> Result<bool> {
        match self.byte()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err("bool"),
        }
    }
    fn text(&mut self, max: usize) -> Result<&'a str> {
        let n = self.short()? as usize;
        if n > max {
            return Err("limit");
        }
        std::str::from_utf8(self.take(n)?).map_err(|_| "utf8")
    }
    fn column(&mut self, rows: usize, col: &Value) -> Result<Value> {
        let k = self.byte()?;
        let dim = self.size()?;
        check_kind(k, dim)?;
        if col["kind"] != k || col["dimension"] != dim {
            return Err("schema");
        }
        let n = self.size()?;
        if n != rows.div_ceil(8) {
            return Err("bitmap");
        }
        let mask = self.take(n)?;
        if !rows.is_multiple_of(8) && mask[n - 1] >> (rows % 8) != 0 {
            return Err("bitmap");
        }
        let len = self.long()?;
        len.checked_add(49).ok_or("overflow")?;
        if len > 4 * 1024 * 1024 {
            return Err("limit");
        }
        let len = usize::try_from(len).map_err(|_| "overflow")?;
        let variable = matches!(k,4..=7|9..=11);
        if !variable {
            let width = match k {
                1 | 2 | 3 | 8 => 8usize,
                12 => dim.checked_mul(4).ok_or("overflow")?,
                13 => dim.checked_mul(8).ok_or("overflow")?,
                _ => 0,
            };
            let non_null = rows - mask.iter().map(|b| b.count_ones() as usize).sum::<usize>();
            if width.checked_mul(non_null).ok_or("overflow")? != len {
                return Err("length");
            }
        }
        let mut offsets = Reader(&[]);
        if variable {
            let count = self.size()?;
            if count != rows.checked_add(1).ok_or("overflow")? {
                return Err("offset");
            }
            offsets = Reader(self.take(count.checked_mul(4).ok_or("overflow")?)?);
            if offsets.size()? != 0 {
                return Err("offset");
            }
        }
        let mut data = Reader(self.take(len)?);
        let mut nulls = vec![];
        let mut values = vec![];
        let mut prev = 0;
        for i in 0..rows {
            let null = mask[i / 8] & (1 << (i % 8)) != 0;
            let mut width = 0;
            if variable {
                let end = offsets.size()?;
                width = end.checked_sub(prev).ok_or("offset")?;
                if end > len || null && width != 0 {
                    return Err("offset");
                }
                if width > 4194304 {
                    return Err("limit");
                }
                prev = end;
            }
            if null {
                nulls.push(i);
                continue;
            }
            let value = match k {
                0 => return Err("bitmap"),
                1 | 8 => json!(i64::from_le_bytes(data.bytes()?)),
                2 => json!(data.long()?),
                3 => number(f64::from_le_bytes(data.bytes()?))?,
                4..=7 | 9 | 10 => {
                    let s = std::str::from_utf8(data.take(width)?).map_err(|_| "utf8")?;
                    if k == 4 {
                        let digits = s.strip_prefix('-').unwrap_or(s);
                        if digits.is_empty()
                            || digits.len() as u64 > col["width"].as_u64().ok_or("schema")?
                            || !digits.bytes().all(|b| b.is_ascii_digit())
                            || s == "-0"
                            || digits.len() > 1 && digits.starts_with('0')
                        {
                            return Err("decimal");
                        }
                    }
                    json!(s)
                }
                11 => json!(
                    data.take(width)?
                        .iter()
                        .map(|b| format!("{b:02x}"))
                        .collect::<Vec<_>>()
                        .concat()
                ),
                12 | 13 => {
                    let mut v = vec![];
                    for _ in 0..dim {
                        v.push(number(if k == 12 {
                            f32::from_le_bytes(data.bytes()?) as f64
                        } else {
                            f64::from_le_bytes(data.bytes()?)
                        })?)
                    }
                    Value::Array(v)
                }
                _ => return Err("kind"),
            };
            values.push(value);
        }
        if !data.0.is_empty() {
            return Err(if variable { "offset" } else { "length" });
        }
        Ok(json!({"kind":k,"dimension":dim,"nulls":nulls,"values":values}))
    }
}
#[cfg(test)]
fn number(x: f64) -> Result<Value> {
    if !x.is_finite() {
        return Err("float");
    }
    if x.fract() == 0.0 && x >= i64::MIN as f64 && x <= i64::MAX as f64 {
        Ok(json!(x as i64))
    } else {
        Ok(json!(x))
    }
}
#[cfg(test)]
fn check_kind(k: u8, d: usize) -> Result<()> {
    if k > 13 {
        return Err("kind");
    }
    if k >= 12 && !(1..=4096).contains(&d) {
        return Err("limit");
    }
    if k < 12 && d != 0 {
        return Err("schema");
    }
    Ok(())
}
#[cfg(test)]
fn decode_frame(b: &[u8], schema: &[Value], seq: u64) -> Result<Value> {
    if b.len() < 49 {
        return Err("truncated");
    }
    let mut r = Reader(b);
    if r.take(8)? != b"MORSBCH1" {
        return Err("magic");
    }
    if r.short()? != 1 {
        return Err("version");
    }
    let t = r.byte()?;
    if !(1..=6).contains(&t) {
        return Err("type");
    }
    let flags = r.size()?;
    if flags != [0, 21, 16, 11, 3, 3, 3][usize::from(t)] {
        return Err("flags");
    }
    if r.short()? != 49 {
        return Err("length");
    }
    let len = r.long()?;
    if len > 8388608 || b.len() > 8388608 {
        return Err("limit");
    }
    if len != b.len() as u64 {
        return Err("length");
    }
    let statement = r.long()?;
    let cursor = r.long()?;
    let sequence = r.long()?;
    if statement != 7 || cursor != 9 {
        return Err("identity");
    }
    if sequence != seq || sequence >= 65536 {
        return Err("sequence");
    }
    let mut out =
        json!({"type":t,"flags":flags,"statement":statement,"cursor":cursor,"sequence":sequence});
    match t {
        1 => {
            let count = r.size()?;
            if !(1..=4096).contains(&count) {
                return Err("limit");
            }
            let mut cols = vec![];
            for i in 0..count {
                let ordinal = r.short()?;
                let kind = r.byte()?;
                let width = r.size()?;
                let scale = r.byte()?;
                let dimension = r.size()?;
                check_kind(kind, dimension)?;
                if usize::from(ordinal) != i
                    || kind == 4 && (!(1..=38).contains(&width) || usize::from(scale) > width)
                {
                    return Err("schema");
                }
                let name = r.text(1024)?;
                cols.push(json!({"ordinal":ordinal,"name":name,"kind":kind,"width":width,"scale":scale,"dimension":dimension}));
            }
            out["schema"] = Value::Array(cols)
        }
        2 => {
            let rows = r.size()?;
            let count = r.size()?;
            if rows > 1048576
                || count > 4096
                || rows.checked_mul(count).ok_or("overflow")? > 1048576
            {
                return Err("limit");
            }
            if count == 0 || count != schema.len() {
                return Err("schema");
            }
            let columns = schema
                .iter()
                .map(|c| r.column(rows, c))
                .collect::<Result<Vec<_>>>()?;
            out["rows"] = json!(rows);
            out["count"] = json!(count);
            out["columns"] = Value::Array(columns)
        }
        3 => {
            let affected = r.long()?;
            let insert_id = r.long()?;
            let in_transaction = r.boolean()?;
            let autocommit = r.boolean()?;
            let wait_timeout = r.long()?;
            out["status"] = json!({"affected":affected,"insert_id":insert_id,"in_transaction":in_transaction,"autocommit":autocommit,"wait_timeout":wait_timeout})
        }
        4 => {
            let code = r.short()?;
            let state = r.take(5)?;
            if !state
                .iter()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
            {
                return Err("state");
            }
            out["error"] = json!({"code":code,"state":std::str::from_utf8(state).map_err(|_|"state")?,"message":r.text(4096)?})
        }
        5 | 6 => (),
        _ => return Err("type"),
    }
    if !r.0.is_empty() {
        return Err("trailing");
    }
    Ok(out)
}

#[test]
fn semantic_fixtures() {
    let root =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/c09-1a-typed-batch");
    let read = |n: &str| std::fs::read(root.join(format!("{n}.bin"))).unwrap();
    let m: Value =
        serde_json::from_slice(&std::fs::read(root.join("manifest.json")).unwrap()).unwrap();
    let cases = m["cases"].as_array().unwrap();
    assert_eq!(cases.len(), 53);
    for c in cases {
        let name = c["name"].as_str().unwrap();
        let b = read(name);
        let s = c["schema"].as_str().unwrap();
        let schema = if s.is_empty() {
            vec![]
        } else {
            decode_frame(&read(s), &[], 0).unwrap()["schema"]
                .as_array()
                .unwrap()
                .clone()
        };
        let seq = u64::from(!s.is_empty());
        let got = decode_frame(&b, &schema, seq);
        println!("{name} {}", got.as_ref().err().unwrap_or(&"ok"));
        if let Some(e) = c["error"].as_str() {
            assert_eq!(got, Err(e), "{name}")
        } else {
            let got = got.unwrap();
            let expected = &c["expected"];
            assert_eq!(&got, expected, "{name} complete semantic result");
            for i in 0..b.len() {
                assert!(decode_frame(&b[..i], &schema, seq).is_err(), "{name}@{i}")
            }
        }
    }
}

#[cfg(test)]
mod encoder_tests {
    use super::*;

    fn single(kind: &str, cell: Cell) -> Reply {
        let mut reply = Reply::default();
        reply
            .columns
            .push(serde_json::from_value(json!({"name":"x","kind":kind})).unwrap());
        reply.rows.push(vec![cell]);
        reply
    }

    #[test]
    fn schema_and_payload() {
        for (name, kind, width, cell, bits) in [
            ("boolean", 1, 1_u32, Cell::Int(1), 1_u64),
            ("uint8", 2, 8, Cell::Int(255), 255),
            ("uint16", 2, 16, Cell::Int(65535), 65535),
            ("uint32", 2, 32, Cell::Int(4294967295), 4294967295),
            ("uint64", 2, 64, Cell::UInt(u64::MAX), u64::MAX),
            ("float32", 3, 32, Cell::Float(-0.0), (-0.0_f64).to_bits()),
            ("float", 3, 64, Cell::Float(0.1), 0.1_f64.to_bits()),
        ] {
            let mut r = single(name, cell);
            r.rows.push(vec![Cell::Null]);
            validate_reply(&r).unwrap();
            let schema = encode_schema(&r).unwrap();
            assert_eq!(schema[55], kind);
            assert_eq!(schema[56..60], width.to_le_bytes());
            assert_eq!(schema[60..65], [0; 5]);
            let batch = encode_batch(&r, 1).unwrap();
            assert_eq!(batch[57], kind);
            assert_eq!(batch[66], 2);
            assert_eq!(batch[67..75], 8_u64.to_le_bytes());
            assert_eq!(batch[75..], bits.to_le_bytes());
        }
    }
    fn rejected(r: &Reply) {
        for e in [
            validate_reply(r).unwrap_err(),
            encode_batch(r, 1).unwrap_err(),
        ] {
            assert_eq!((e.code, e.state), (1235, "0A000"));
        }
    }
    #[test]
    fn invalid_cells() {
        for (kind, cell) in [
            ("boolean", Cell::Int(2)),
            ("boolean", Cell::Int(-1)),
            ("uint8", Cell::Int(-1)),
            ("uint8", Cell::Int(256)),
            ("uint8", Cell::UInt(1)),
            ("uint16", Cell::Int(65536)),
            ("uint32", Cell::Int(1 << 32)),
            ("uint64", Cell::Int(1)),
            ("float", Cell::Float(f64::NAN)),
            ("float", Cell::Float(f64::INFINITY)),
            ("float", Cell::Float(f64::NEG_INFINITY)),
            ("float32", Cell::Float(0.1)),
            ("float32", Cell::Float(f64::MAX)),
        ] {
            rejected(&single(kind, cell));
        }
    }
    #[test]
    fn binary_split_regression() {
        let mut r = single("text", Cell::Text("x".repeat(60000)));
        r.rows.resize(100, r.rows[0].clone());
        // JSON fits in one response but cannot determine typed payload limits.
        assert!(r.detach_continuation().unwrap().is_none());
        assert_eq!(encode_batch(&r, 1).unwrap_err().code, 1037);
        let rest = detach_typed_batch(&mut r).unwrap().unwrap();
        assert_eq!(r.rows.len(), 69);
        encode_batch(&r, 1).unwrap();
        encode_batch(&rest, 2).unwrap();
    }
    #[test]
    fn batch_limits() {
        let mut r = single("int", Cell::Null);
        r.columns.resize(1024, r.columns[0].clone());
        r.rows = vec![vec![Cell::Null; 1024]; 1025];
        assert!(can_stream_reply(&r));
        assert!(encode_batch(&r, 1).is_err());
        let rest = detach_typed_batch(&mut r).unwrap().unwrap();
        assert_eq!((r.rows.len(), rest.rows.len()), (1024, 1));
        let schema = vec![json!({"kind":1,"dimension":0}); 1024];
        for part in [&r, &rest] {
            decode_frame(&encode_batch(part, 1).unwrap(), &schema, 1).unwrap();
        }
        let mut r = single("text", Cell::Text("a".repeat(COLUMN_LIMIT + 1)));
        assert!(!can_stream_reply(&r));
        let err = detach_typed_batch(&mut r).err().unwrap();
        assert_eq!((err.code, err.state, r.rows.len()), (1037, "HY001", 1));
        r.rows.clear();
        assert!(detach_typed_batch(&mut r).unwrap().is_none());
        r.columns.resize(3, r.columns[0].clone());
        r.rows = vec![vec![Cell::Text("a".repeat(1500000)); 3]; 2];
        assert!(can_stream_reply(&r));
        let mut rest = detach_typed_batch(&mut r).unwrap().unwrap();
        assert_eq!(
            encode_batch(&r, 1).unwrap().len(),
            overhead(3, 3, 1) + 4500000
        );
        assert!(detach_typed_batch(&mut rest).unwrap().is_none());
        encode_batch(&rest, 2).unwrap();
        r.rows[0] = vec![Cell::Text("a".repeat(3000000)); 3];
        assert!(!can_stream_reply(&r));
        assert!(detach_typed_batch(&mut r).is_err());
    }
    #[test]
    fn string_metadata() {
        for (kind, flag) in [("varchar", 0), ("text", 2)] {
            let mut r = single(kind, Cell::Null);
            for w in [None, Some(0), Some(64), Some(1024), Some(u32::MAX as usize)] {
                r.columns[0].length = w;
                let frame = encode_schema(&r).unwrap();
                assert_eq!(frame[55], 9);
                assert_eq!(frame[56..60], (w.unwrap_or_default() as u32).to_le_bytes());
                assert_eq!(frame[60], flag + u8::from(w.is_some()));
            }
            r.columns[0].length = Some(u32::MAX as usize + 1);
            assert!(!can_stream_reply(&r));
        }
        let mut r = single("char", Cell::Null);
        for w in [None, Some(0), Some(16), Some(255)] {
            r.columns[0].length = w;
            let frame = encode_schema(&r).unwrap();
            assert_eq!(frame[55], 9);
            assert_eq!(frame[56..60], (w.unwrap_or_default() as u32).to_le_bytes());
            assert_eq!(frame[60], 4 + u8::from(w.is_some()));
        }
        r.columns[0].length = Some(256);
        assert!(!can_stream_reply(&r));
        let mut b = single("blob", Cell::Null);
        for w in [None, Some(0), Some(1024), Some((u32::MAX / 3) as usize)] {
            b.columns[0].length = w;
            let frame = encode_schema(&b).unwrap();
            assert_eq!(frame[55], 11);
            assert_eq!(frame[56..60], (w.unwrap_or_default() as u32).to_le_bytes());
            assert_eq!(frame[60], 2 + u8::from(w.is_some()));
        }
        b.columns[0].length = Some((u32::MAX / 3) as usize + 1);
        assert!(!can_stream_reply(&b));
    }
    #[test]
    fn metadata() {
        for kind in [
            "boolean", "float", "float32", "int", "json", "uint64", "varchar", "text", "char",
            "blob",
        ] {
            for key in ["metadata", "length", "scale", "dimension"] {
                if matches!(kind, "varchar" | "text" | "char" | "blob") && key == "length" {
                    continue;
                }
                let mut r = single(kind, Cell::Null);
                let value = if key == "metadata" {
                    json!("direct")
                } else {
                    json!(1)
                };
                r.columns[0] =
                    serde_json::from_value(json!({"name":"x","kind":kind,(key):value})).unwrap();
                rejected(&r);
                assert!(encode_schema(&r).is_err());
            }
        }
    }
    #[test]
    fn vector_columns() {
        use mors_kernel::engine::Engine;
        use std::time::{SystemTime, UNIX_EPOCH};

        let path = std::env::temp_dir().join(format!(
            "mors-bridge-typed-vectors-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        for (kind, sql_type, payload, invalid_cells) in [
            (
                12,
                "VECF32",
                [1.0_f32.to_le_bytes(), (-0.0_f32).to_le_bytes()].concat(),
                [
                    Cell::Vector64(vec![1.0, 2.0]),
                    Cell::Vector(vec![1.0]),
                    Cell::Vector(vec![1.0, 2.0, 3.0]),
                    Cell::Vector(vec![]),
                    Cell::Vector(vec![f32::NAN, 0.0]),
                    Cell::Vector(vec![0.0, f32::INFINITY]),
                ],
            ),
            (
                13,
                "VECF64",
                [1.0_f64.to_le_bytes(), (-0.0_f64).to_le_bytes()].concat(),
                [
                    Cell::Vector(vec![1.0, 2.0]),
                    Cell::Vector64(vec![1.0]),
                    Cell::Vector64(vec![1.0, 2.0, 3.0]),
                    Cell::Vector64(vec![]),
                    Cell::Vector64(vec![f64::NAN, 0.0]),
                    Cell::Vector64(vec![0.0, f64::NEG_INFINITY]),
                ],
            ),
        ] {
            session
                .execute(
                    &format!("CREATE TEMPORARY TABLE v{kind}(id INT, v {sql_type}(2))"),
                    &[],
                    false,
                )
                .unwrap();
            session
                .execute(
                    &format!("INSERT INTO v{kind} VALUES (1, '[1,-0.0]'), (2, NULL)"),
                    &[],
                    false,
                )
                .unwrap();
            let mut r = session
                .execute(&format!("SELECT v FROM v{kind} ORDER BY id"), &[], false)
                .unwrap();
            assert_eq!(r.columns[0].is_vector64(), kind == 13);
            assert!(matches!(r.rows[1][0], Cell::Null));
            assert!(
                serde_json::to_value(&r.columns[0])
                    .unwrap()
                    .get("vector64")
                    .is_none()
            );
            validate_reply(&r).unwrap();
            let schema = encode_schema(&r).unwrap();
            assert_eq!(schema[55], kind);
            assert_eq!(schema[56..61], [0; 5]);
            assert_eq!(schema[61..65], 2_u32.to_le_bytes());
            let batch = encode_batch(&r, 1).unwrap();
            assert_eq!(batch[57], kind);
            assert_eq!(batch[58..62], 2_u32.to_le_bytes());
            assert_eq!(batch[66], 2);
            assert_eq!(batch[67..75], (payload.len() as u64).to_le_bytes());
            assert_eq!(batch[75..], payload);

            let rows = std::mem::take(&mut r.rows);
            assert_eq!(encode_schema(&r).unwrap(), schema);
            r.rows.push(vec![Cell::Null]);
            assert_eq!(encode_schema(&r).unwrap(), schema);
            r.rows = rows;

            let column = r.columns[0].clone();
            for change in [
                (|c: &mut Column| c.dimension = None) as fn(&mut Column),
                |c| c.dimension = Some(0),
                |c| c.dimension = Some(4097),
                |c| c.length = Some(1),
                |c| c.scale = Some(1),
                |c| c.kind = "vector_normalized".into(),
                |c| {
                    *c = serde_json::from_value(json!({
                        "name": "v", "kind": "vector", "dimension": 2, "metadata": "direct"
                    }))
                    .unwrap();
                    assert!(c.has_metadata());
                },
            ] {
                r.columns[0] = column.clone();
                change(&mut r.columns[0]);
                rejected(&r);
                let e = encode_schema(&r).unwrap_err();
                assert_eq!((e.code, e.state), (1235, "0A000"));
            }
            r.columns[0] = column;
            for cell in invalid_cells {
                r.rows[0][0] = cell;
                rejected(&r);
            }
        }

        let mut r = session
            .execute("SELECT CAST('[1,2]' AS VECF64(2))", &[], false)
            .unwrap();
        r.columns[0].dimension = Some(4096);
        r.rows = vec![vec![Cell::Vector64(vec![1.0; 4096])]; 128];
        validate_reply(&r).unwrap();
        let batch = encode_batch(&r, 1).unwrap();
        let payload_position = 66 + r.rows.len().div_ceil(8);
        assert_eq!(
            batch[payload_position..payload_position + 8],
            (4_u64 * 1024 * 1024).to_le_bytes()
        );
        r.rows.push(r.rows[0].clone());
        let e = encode_batch(&r, 1).unwrap_err();
        assert_eq!(
            (e.code, e.state, e.message.as_str()),
            (1037, "HY001", "typed column payload exceeds 4 MiB")
        );

        drop(session);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn extended_columns() {
        for (name, k, length, scale, cell) in [
            (
                "decimal",
                4,
                Some(76),
                Some(0),
                Cell::Decimal("9".repeat(76)),
            ),
            ("date", 5, None, None, Cell::Date("2000-02-29".into())),
            (
                "datetime",
                6,
                None,
                Some(3),
                Cell::DateTime("2026-12-23 17:30:45.123000".into()),
            ),
            (
                "timestamp",
                7,
                None,
                Some(0),
                Cell::Timestamp("2026-12-23 17:30:45.000000".into()),
            ),
            ("time", 8, None, Some(3), Cell::Time(-1000)),
            ("binary", 11, None, None, Cell::Binary(vec![0, 128, 255])),
            ("binary", 11, Some(0), None, Cell::Binary(vec![])),
            (
                "binary",
                11,
                Some(65535),
                None,
                Cell::Binary(vec![0, 128, 255]),
            ),
        ] {
            let mut r = single(name, cell);
            r.columns[0].length = length;
            r.columns[0].scale = scale;
            validate_reply(&r).unwrap();
            let schema = encode_schema(&r).unwrap();
            assert_eq!(schema[55], k);
            assert_eq!(
                schema[56..60],
                (length.unwrap_or_default() as u32).to_le_bytes()
            );
            assert_eq!(
                schema[60],
                scale.unwrap_or(usize::from(length.is_some())) as u8
            );
            let b = encode_batch(&r, 1).unwrap();
            if let Cell::Binary(bytes) = &r.rows[0][0] {
                assert_eq!(&b[83..], bytes);
            }
            if k == 8 {
                assert_eq!(b[75..], (-1000_i64).to_le_bytes());
            }
            let mut private = single(name, Cell::Null);
            private.columns[0] = serde_json::from_value(json!({
                "name":"x", "kind":name, "length":length, "scale":scale, "metadata":"direct"
            }))
            .unwrap();
            rejected(&private);
            assert!(encode_schema(&private).is_err());
            let invalid = match k {
                4 => vec![
                    (None, scale),
                    (Some(0), scale),
                    (Some(77), scale),
                    (length, None),
                    (Some(1), Some(2)),
                ],
                5 => vec![(Some(0), None), (None, Some(0))],
                6..=8 => vec![(None, None), (None, Some(7)), (Some(0), scale)],
                _ => vec![(Some(65536), None), (length, Some(0))],
            };
            for (l, s) in invalid.into_iter().chain([(length, scale)]) {
                r.columns[0].length = l;
                r.columns[0].scale = s;
                r.columns[0].dimension = if (l, s) == (length, scale) {
                    Some(0)
                } else {
                    None
                };
                assert!(encode_schema(&r).is_err());
                rejected(&r);
            }
        }
    }
    #[test]
    fn extended_invalid_values() {
        for s in ["", "-", "NaN", "1e5", "abc", "1.234", "1.", " 1", "1.2.3"] {
            let mut r = single("decimal", Cell::Decimal(s.into()));
            r.columns[0].length = Some(10);
            r.columns[0].scale = Some(2);
            rejected(&r);
        }
        for s in ["2026-02-30", "0000-00-00", "bad", "0000-01-01"] {
            rejected(&single("date", Cell::Date(s.into())));
        }
        for s in [
            "bad",
            "2026-02-30 12:00:00.000000",
            "2026-01-01 24:00:00.000000",
            "2026-01-01 12:00:00.000001",
        ] {
            for (name, cell) in [
                ("datetime", Cell::DateTime(s.into())),
                ("timestamp", Cell::Timestamp(s.into())),
            ] {
                let mut r = single(name, cell);
                r.columns[0].scale = Some(3);
                rejected(&r);
            }
        }
        for v in [1, i64::MIN, i64::MAX, 9_223_372_036_800_000_000] {
            let mut r = single("time", Cell::Time(v));
            r.columns[0].scale = Some(3);
            rejected(&r);
        }
        rejected(&single("binary", Cell::Text(String::new())));
        rejected(&single("varchar", Cell::Binary(vec![])));
        let mut r = single("binary", Cell::Binary(vec![0; 4 * 1024 * 1024]));
        encode_batch(&r, 1).unwrap();
        r.rows.push(vec![Cell::Binary(vec![1])]);
        let e = encode_batch(&r, 1).unwrap_err();
        assert_eq!(
            (e.code, e.state, e.message.as_str()),
            (1037, "HY001", "typed column payload exceeds 4 MiB")
        );
    }
}
