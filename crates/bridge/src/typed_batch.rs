//! Test-only v1 decoder. JSON values are the owned comparison model, never the wire format.
use serde_json::{Value, json};
type Result<T> = std::result::Result<T, &'static str>;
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
