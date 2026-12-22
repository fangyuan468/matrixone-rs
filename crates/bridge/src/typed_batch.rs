//! Typed result frame encoder. The test decoder below remains the semantic fixture oracle.
use mors_kernel::engine::{Cell, Error, Reply};
#[cfg(test)]
use serde_json::{Value, json};
#[cfg(test)]
type Result<T> = std::result::Result<T, &'static str>;

fn header(typ: u8, seq: u64, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(49 + payload.len());
    out.extend_from_slice(b"MORSBCH1");
    out.extend_from_slice(&1u16.to_le_bytes());
    out.push(typ);
    out.extend_from_slice(&[0u32, 21, 16, 11, 3, 3, 3][typ as usize].to_le_bytes());
    out.extend_from_slice(&49u16.to_le_bytes());
    out.extend_from_slice(&((49 + payload.len()) as u64).to_le_bytes());
    out.extend_from_slice(&7u64.to_le_bytes());
    out.extend_from_slice(&9u64.to_le_bytes());
    out.extend_from_slice(&seq.to_le_bytes());
    out.extend_from_slice(payload);
    out
}
pub(crate) fn encode_schema(reply: &Reply) -> std::result::Result<Vec<u8>, Error> {
    let mut p = Vec::new();
    p.extend_from_slice(&(reply.columns.len() as u32).to_le_bytes());
    for (i, c) in reply.columns.iter().enumerate() {
        let (kind, width, scale, dim) = match c.kind.as_str() {
            "int" => (1, 0, 0, 0),
            "int8" => (1, 8, 0, 0),
            "int16" => (1, 16, 0, 0),
            "int24" => (1, 24, 0, 0),
            "int32" => (1, 32, 0, 0),
            "int64" => (1, 64, 0, 0),
            "boolean" => (0, 0, 0, 0),
            "varchar" => (9, c.length.unwrap_or(0), c.scale.unwrap_or(0), 0),
            "text" => (9, c.length.unwrap_or(0), c.scale.unwrap_or(0), 0),
            "json" => (10, 0, 0, 0),
            _ => return Err(Error::unsupported(format!("typed kind {}", c.kind))),
        };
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
    for column in &reply.columns {
        match column.kind.as_str() {
            "int" | "int8" | "int16" | "int24" | "int32" | "int64" | "boolean" | "varchar"
            | "text" | "json" => {}
            kind => return Err(Error::unsupported(format!("typed kind {kind}"))),
        }
    }
    for row in &reply.rows {
        for (index, cell) in row.iter().enumerate() {
            let kind = reply.columns.get(index).map(|column| column.kind.as_str());
            match (kind, cell) {
                (Some("int" | "int8" | "int16" | "int24" | "int32" | "int64"), Cell::Int(_))
                | (Some("varchar"), Cell::Text(_))
                | (Some("text"), Cell::Text(_))
                | (Some("json"), Cell::Json(_))
                | (Some(_), Cell::Null) => {}
                (Some("boolean"), _) => {
                    return Err(Error::unsupported("non-null boolean is unsupported"));
                }
                (Some(kind), _) => {
                    return Err(Error::unsupported(format!("typed cell kind {kind}")));
                }
                (None, _) => return Err(Error::unsupported("typed row column mismatch")),
            }
        }
    }
    Ok(())
}
pub(crate) fn encode_batch(reply: &Reply, seq: u64) -> std::result::Result<Vec<u8>, Error> {
    let rows = reply.rows.len();
    let cols = reply.columns.len();
    let mut p = Vec::new();
    p.extend_from_slice(&(rows as u32).to_le_bytes());
    p.extend_from_slice(&(cols as u32).to_le_bytes());
    for col in 0..cols {
        let kind = match reply.columns[col].kind.as_str() {
            "int" | "int8" | "int16" | "int24" | "int32" | "int64" => 1,
            "boolean" => 0,
            "text" | "varchar" => 9,
            "json" => 10,
            _ => {
                return Err(Error::unsupported(format!(
                    "typed kind {}",
                    reply.columns[col].kind
                )));
            }
        };
        p.push(kind);
        p.extend_from_slice(&0u32.to_le_bytes());
        let mut bitmap = vec![0u8; rows.div_ceil(8)];
        let mut data = Vec::new();
        let mut offsets = Vec::with_capacity(rows + 1);
        offsets.push(0u32);
        for (r, row) in reply.rows.iter().enumerate() {
            match row.get(col) {
                Some(mors_kernel::engine::Cell::Null) | None => bitmap[r / 8] |= 1 << (r % 8),
                Some(mors_kernel::engine::Cell::Int(v)) if kind == 1 => {
                    data.extend_from_slice(&v.to_le_bytes())
                }
                Some(mors_kernel::engine::Cell::Text(s))
                | Some(mors_kernel::engine::Cell::Json(s))
                    if kind == 9 || kind == 10 =>
                {
                    data.extend_from_slice(s.as_bytes())
                }
                _ => return Err(Error::unsupported("typed cell kind")),
            };
            offsets.push(data.len() as u32);
        }
        p.extend_from_slice(&(bitmap.len() as u32).to_le_bytes());
        p.extend_from_slice(&bitmap);
        p.extend_from_slice(&(data.len() as u64).to_le_bytes());
        if kind == 9 || kind == 10 {
            for x in offsets {
                p.extend_from_slice(&x.to_le_bytes());
            }
        }
        p.extend_from_slice(&data);
    }
    if p.len() + 49 > 8 * 1024 * 1024 {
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
#[cfg(test)]
struct Reader<'a>(&'a [u8]);
#[cfg(test)]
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
    fn short(&mut self) -> Result<u16> {
        Ok(u16::from_le_bytes(self.bytes()?))
    }
    fn size(&mut self) -> Result<usize> {
        Ok(u32::from_le_bytes(self.bytes()?) as usize)
    }
    fn long(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.bytes()?))
    }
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
