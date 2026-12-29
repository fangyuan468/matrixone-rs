//! Current row metadata. The hot row itself uses the same bounded little-endian reader.
use super::{BlockPosition, Head, Position, Result, format, invalid};

const HEAD: &[u8; 4] = b"MHDR";
const POSITION: &[u8; 4] = b"MPOS";
const BLOCK_BYTES: usize = 8 + 4 + 8;

pub(super) struct Reader<'a>(pub(super) &'a [u8]);
impl<'a> Reader<'a> {
    pub(super) fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        if n > self.0.len() {
            return Err(invalid("truncated column row record"));
        }
        let (head, tail) = self.0.split_at(n);
        self.0 = tail;
        Ok(head)
    }
    pub(super) fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }
    pub(super) fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    pub(super) fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
    pub(super) fn bytes(&mut self) -> Result<&'a [u8]> {
        let n = self.u32()? as usize;
        self.take(n)
    }
}

fn record(tag: &[u8; 4], size: usize) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    out.try_reserve_exact(
        size.checked_add(8)
            .ok_or_else(|| invalid("row metadata length overflow"))?,
    )
    .map_err(|_| invalid("row metadata allocation failed"))?;
    out.extend_from_slice(tag);
    out.extend_from_slice(&[0; 4]);
    Ok(out)
}

fn finish(mut out: Vec<u8>) -> Vec<u8> {
    let crc = crc32fast::hash(&out[8..]);
    out[4..8].copy_from_slice(&crc.to_le_bytes());
    out
}

fn checked<'a>(tag: &[u8; 4], bytes: &'a [u8]) -> Result<Reader<'a>> {
    if bytes.len() < 8 || &bytes[..4] != tag {
        return Err(invalid(
            "invalid row metadata layout; rebuild the development database",
        ));
    }
    if bytes[4..8] != crc32fast::hash(&bytes[8..]).to_le_bytes() {
        return Err(invalid("row metadata checksum mismatch"));
    }
    Ok(Reader(&bytes[8..]))
}

fn len32(n: usize) -> Result<[u8; 4]> {
    u32::try_from(n)
        .map(u32::to_le_bytes)
        .map_err(|_| invalid("row metadata too large"))
}

fn validate_block(block: u64, begin: u64, latest: u64) -> Result<()> {
    if block == 0 || begin == 0 || begin > latest {
        return Err(invalid("invalid row block version"));
    }
    Ok(())
}

pub(super) fn encode_head(head: &Head) -> Result<Vec<u8>> {
    if head.begin_seq == 0 {
        return Err(invalid("invalid row head sequence"));
    }
    let key_len = len32(head.sort_key.len())?;
    let count = len32(head.blocks.len())?;
    let size = head
        .blocks
        .len()
        .checked_mul(BLOCK_BYTES)
        .and_then(|n| n.checked_add(head.sort_key.len()))
        .and_then(|n| n.checked_add(17))
        .ok_or_else(|| invalid("row head length overflow"))?;
    let mut out = record(HEAD, size)?;
    out.extend_from_slice(&head.begin_seq.to_le_bytes());
    out.push(u8::from(head.deleted));
    out.extend_from_slice(&key_len);
    out.extend_from_slice(&count);
    out.extend_from_slice(&head.sort_key);
    for b in &head.blocks {
        validate_block(b.block, b.begin_seq, head.begin_seq)?;
        out.extend_from_slice(&b.block.to_le_bytes());
        out.extend_from_slice(&b.offset.to_le_bytes());
        out.extend_from_slice(&b.begin_seq.to_le_bytes());
    }
    Ok(finish(out))
}

pub(super) struct HeadView<'a> {
    pub(super) begin_seq: u64,
    pub(super) deleted: bool,
    pub(super) sort_key: &'a [u8],
    pub(super) blocks: &'a [[u8; BLOCK_BYTES]],
}

fn block_position(bytes: &[u8; BLOCK_BYTES]) -> BlockPosition {
    BlockPosition {
        block: u64::from_le_bytes(bytes[..8].try_into().unwrap()),
        offset: u32::from_le_bytes(bytes[8..12].try_into().unwrap()),
        begin_seq: u64::from_le_bytes(bytes[12..].try_into().unwrap()),
    }
}

pub(super) fn head_view(bytes: &[u8]) -> Result<HeadView<'_>> {
    let mut r = checked(HEAD, bytes)?;
    let begin_seq = r.u64()?;
    let deleted = r.u8()?;
    let key_len = r.u32()? as usize;
    let count = r.u32()? as usize;
    let sort_key = r.take(key_len)?;
    let (blocks, extra) = r.0.as_chunks::<BLOCK_BYTES>();
    if begin_seq == 0 || deleted > 1 || !extra.is_empty() || blocks.len() != count {
        return Err(invalid("invalid row head"));
    }
    for bytes in blocks {
        let b = block_position(bytes);
        validate_block(b.block, b.begin_seq, begin_seq)?;
    }
    Ok(HeadView {
        begin_seq,
        deleted: deleted != 0,
        sort_key,
        blocks,
    })
}

pub(super) fn decode_head(bytes: &[u8]) -> Result<Head> {
    let h = head_view(bytes)?;
    Ok(Head {
        begin_seq: h.begin_seq,
        sort_key: h.sort_key.to_vec(),
        deleted: h.deleted,
        blocks: h.blocks.iter().map(block_position).collect(),
    })
}

pub(super) fn validate_position(position: &Position) -> Result<()> {
    match position {
        Position::Hot { key }
            if key.len() < 34
                || !key.starts_with(&[1, format::KeyKind::Row as u8])
                || key[key.len() - 8..] == u64::MAX.to_be_bytes() =>
        {
            Err(invalid("invalid hot row key"))
        }
        Position::Block { block: 0, .. } => Err(invalid("invalid row position block")),
        _ => Ok(()),
    }
}

pub(super) fn encode_position(position: &Position) -> Result<Vec<u8>> {
    validate_position(position)?;
    let out = match position {
        Position::Hot { key } => {
            let len = len32(key.len())?;
            let mut out = record(
                POSITION,
                key.len()
                    .checked_add(5)
                    .ok_or_else(|| invalid("hot key length overflow"))?,
            )?;
            out.push(0);
            out.extend_from_slice(&len);
            out.extend_from_slice(key);
            out
        }
        Position::Block { block, offset } => {
            let mut out = record(POSITION, 13)?;
            out.push(1);
            out.extend_from_slice(&block.to_le_bytes());
            out.extend_from_slice(&offset.to_le_bytes());
            out
        }
    };
    Ok(finish(out))
}

pub(super) fn decode_position(bytes: &[u8]) -> Result<Position> {
    let mut r = checked(POSITION, bytes)?;
    let position = match r.u8()? {
        0 => Position::Hot {
            key: r.bytes()?.to_vec(),
        },
        1 => Position::Block {
            block: r.u64()?,
            offset: r.u32()?,
        },
        _ => return Err(invalid("invalid row position type")),
    };
    if !r.0.is_empty() {
        return Err(invalid("trailing row position data"));
    }
    validate_position(&position)?;
    Ok(position)
}
