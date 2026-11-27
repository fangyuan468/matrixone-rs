//! Immutable local objects for independently addressable MCOL column blocks.
//! The catalog publishes references only after `persist` succeeds.
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const HEADER: u64 = 32;
const ENTRY: u64 = 32;
const VERSION: u16 = 1;
const OBJECT_VERSION: u16 = 2;
const DIRECTORY_ENTRY: u64 = 40;
const FOOTER: u64 = 32;
const MAX_DIRECTORY_ENTRIES: u32 = 65_536;
static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ObjectRange {
    pub object_id: u64,
    pub block_id: u64,
    pub column_id: u32,
    pub offset: u64,
    pub len: u64,
    pub checksum: u32,
    pub directory_index: Option<u32>,
}

pub(crate) struct ColumnObjects {
    root: PathBuf,
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn input(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

fn u32_at(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

fn u64_at(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(bytes[offset..offset + 8].try_into().unwrap())
}

fn mcol(bytes: &[u8]) -> io::Result<()> {
    if bytes.len() < 32
        || &bytes[..4] != b"MCOL"
        || bytes[4..6] != VERSION.to_le_bytes()
        || bytes[9] > 1
        || bytes[10..12] != [0, 0]
    {
        return Err(invalid("invalid MCOL header or version"));
    }
    let length = u32_at(bytes, 24) as usize;
    let payload = &bytes[32..];
    if bytes[9] == 0 && payload.len() != length {
        return Err(invalid("invalid MCOL length"));
    }
    if bytes[9] == 1 {
        if !payload.len().is_multiple_of(2) {
            return Err(invalid("invalid MCOL RLE"));
        }
        let mut expanded = 0usize;
        for pair in payload.chunks_exact(2) {
            if pair[0] == 0 {
                return Err(invalid("invalid MCOL RLE"));
            }
            expanded = expanded
                .checked_add(pair[0] as usize)
                .ok_or_else(|| invalid("MCOL RLE length overflow"))?;
            if expanded > length {
                return Err(invalid("invalid MCOL RLE length"));
            }
        }
        if expanded != length {
            return Err(invalid("invalid MCOL RLE length"));
        }
    }
    let mut crc = crc32fast::Hasher::new();
    crc.update(&bytes[..28]);
    crc.update(payload);
    if crc.finalize() != u32_at(bytes, 28) {
        return Err(invalid("MCOL checksum mismatch"));
    }
    Ok(())
}

fn object_header(id: u64, count: u32, size: u64, version: u16) -> [u8; 32] {
    let mut out = [0u8; 32];
    out[..4].copy_from_slice(b"MOBJ");
    out[4..6].copy_from_slice(&version.to_le_bytes());
    out[8..16].copy_from_slice(&id.to_le_bytes());
    out[16..20].copy_from_slice(&count.to_le_bytes());
    out[20..28].copy_from_slice(&size.to_le_bytes());
    let checksum = crc32fast::hash(&out[..28]);
    out[28..32].copy_from_slice(&checksum.to_le_bytes());
    out
}

fn entry_header(range: &ObjectRange) -> [u8; 32] {
    let mut out = [0u8; 32];
    out[..8].copy_from_slice(&range.block_id.to_le_bytes());
    out[8..12].copy_from_slice(&range.column_id.to_le_bytes());
    out[16..24].copy_from_slice(&range.len.to_le_bytes());
    out[24..28].copy_from_slice(&range.checksum.to_le_bytes());
    let checksum = crc32fast::hash(&out[..28]);
    out[28..32].copy_from_slice(&checksum.to_le_bytes());
    out
}

fn directory_entry(range: &ObjectRange) -> [u8; 40] {
    let mut out = [0u8; 40];
    out[..8].copy_from_slice(&range.block_id.to_le_bytes());
    out[8..12].copy_from_slice(&range.column_id.to_le_bytes());
    out[16..24].copy_from_slice(&range.offset.to_le_bytes());
    out[24..32].copy_from_slice(&range.len.to_le_bytes());
    out[32..36].copy_from_slice(&range.checksum.to_le_bytes());
    let checksum = crc32fast::hash(&out[..36]);
    out[36..40].copy_from_slice(&checksum.to_le_bytes());
    out
}

fn footer(offset: u64, ranges: &[ObjectRange]) -> [u8; 32] {
    let mut out = [0u8; 32];
    out[..4].copy_from_slice(b"MEND");
    out[4..6].copy_from_slice(&OBJECT_VERSION.to_le_bytes());
    out[8..16].copy_from_slice(&offset.to_le_bytes());
    out[16..20].copy_from_slice(&(ranges.len() as u32).to_le_bytes());
    let crc = crc32fast::hash(&out[..28]);
    out[28..32].copy_from_slice(&crc.to_le_bytes());
    out
}

struct TempFile(PathBuf);
impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

impl ColumnObjects {
    /// `root` must already exist; its creation and parent durability belong to the caller.
    pub(crate) fn open(root: &Path) -> io::Result<Self> {
        if !fs::metadata(root)?.is_dir() {
            return Err(input("object root is not a directory"));
        }
        Ok(Self {
            root: root.to_owned(),
        })
    }

    fn path(&self, id: u64) -> PathBuf {
        self.root.join(format!("{id:016x}.mobj"))
    }

    fn temporary(&self) -> io::Result<(TempFile, File)> {
        loop {
            let seq = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let path = self
                .root
                .join(format!(".{}.{}.tmp", std::process::id(), seq));
            match OpenOptions::new()
                .write(true)
                .read(true)
                .create_new(true)
                .open(&path)
            {
                Ok(file) => return Ok((TempFile(path), file)),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
    }

    /// Budget includes the object bytes and returned range array, even though
    /// input payloads are borrowed and streamed to the file.
    pub(crate) fn persist(
        &self,
        object_id: u64,
        columns: &[(u64, u32, &[u8])],
        budget: usize,
    ) -> io::Result<Vec<ObjectRange>> {
        self.persist_version(object_id, columns, budget, OBJECT_VERSION)
    }

    /// Format 84 must remain readable by the previous column reader.
    pub(crate) fn persist_v1(
        &self,
        object_id: u64,
        columns: &[(u64, u32, &[u8])],
        budget: usize,
    ) -> io::Result<Vec<ObjectRange>> {
        self.persist_version(object_id, columns, budget, VERSION)
    }

    fn persist_version(
        &self,
        object_id: u64,
        columns: &[(u64, u32, &[u8])],
        budget: usize,
        version: u16,
    ) -> io::Result<Vec<ObjectRange>> {
        let count = u32::try_from(columns.len()).map_err(|_| input("too many object columns"))?;
        if count == 0 || count > MAX_DIRECTORY_ENTRIES {
            return Err(input("invalid object column count"));
        }
        let range_bytes = columns
            .len()
            .checked_mul(std::mem::size_of::<ObjectRange>())
            .ok_or_else(|| input("object budget overflow"))?;
        let mut size = HEADER;
        for &(_, _, bytes) in columns {
            size = size
                .checked_add(ENTRY)
                .and_then(|n| n.checked_add(bytes.len() as u64))
                .ok_or_else(|| input("object length overflow"))?;
        }
        let directory_offset = size;
        if version == OBJECT_VERSION {
            size = size
                .checked_add(u64::from(count) * DIRECTORY_ENTRY)
                .and_then(|n| n.checked_add(FOOTER))
                .ok_or_else(|| input("object length overflow"))?;
        }
        let charged = usize::try_from(size)
            .ok()
            .and_then(|n| n.checked_add(range_bytes))
            .ok_or_else(|| input("object budget overflow"))?;
        if charged > budget {
            return Err(input("object exceeds budget"));
        }
        for &(_, _, bytes) in columns {
            mcol(bytes)?;
        }
        let mut ranges = Vec::new();
        ranges
            .try_reserve_exact(columns.len())
            .map_err(|_| input("object range allocation failed"))?;
        let mut offset = HEADER;
        for (index, &(block_id, column_id, bytes)) in columns.iter().enumerate() {
            offset += ENTRY;
            let len = bytes.len() as u64;
            ranges.push(ObjectRange {
                object_id,
                block_id,
                column_id,
                offset,
                len,
                checksum: crc32fast::hash(bytes),
                directory_index: (version == OBJECT_VERSION).then_some(index as u32),
            });
            offset += len;
        }
        ranges.sort_unstable_by_key(|range| (range.block_id, range.column_id));
        if ranges.windows(2).any(|pair| {
            (pair[0].block_id, pair[0].column_id) == (pair[1].block_id, pair[1].column_id)
        }) {
            return Err(input("duplicate block and column"));
        }
        ranges.sort_unstable_by_key(|range| range.offset);
        let header = object_header(object_id, count, size, version);
        let (temp, mut file) = self.temporary()?;
        file.write_all(&header)?;
        for (range, &(_, _, payload)) in ranges.iter().zip(columns) {
            file.write_all(&entry_header(range))?;
            file.write_all(payload)?;
        }
        if version == OBJECT_VERSION {
            for range in &ranges {
                file.write_all(&directory_entry(range))?;
            }
            file.write_all(&footer(directory_offset, &ranges))?;
        }
        file.flush()?;
        file.seek(SeekFrom::Start(0))?;
        compare(&mut file, &header, &ranges, columns, directory_offset)?;
        file.sync_all()?;
        match fs::hard_link(&temp.0, self.path(object_id)) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                let mut existing = File::open(self.path(object_id))?;
                compare(&mut existing, &header, &ranges, columns, directory_offset).map_err(
                    |e| {
                        if e.kind() == io::ErrorKind::InvalidData
                            || e.kind() == io::ErrorKind::UnexpectedEof
                        {
                            io::Error::new(
                                io::ErrorKind::AlreadyExists,
                                "object ID already has different or damaged content",
                            )
                        } else {
                            e
                        }
                    },
                )?;
            }
            Err(e) => return Err(e),
        }
        fs::remove_file(&temp.0)?;
        File::open(&self.root)?.sync_all()?;
        Ok(ranges)
    }

    pub(crate) fn read(&self, range: &ObjectRange, budget: usize) -> io::Result<Vec<u8>> {
        let len = usize::try_from(range.len).map_err(|_| input("range length overflow"))?;
        if len > budget {
            return Err(input("column exceeds budget"));
        }
        let entry_offset = range
            .offset
            .checked_sub(ENTRY)
            .ok_or_else(|| invalid("range before entry"))?;
        let end = range
            .offset
            .checked_add(range.len)
            .ok_or_else(|| invalid("range overflow"))?;
        if entry_offset < HEADER {
            return Err(invalid("range before object data"));
        }
        let mut file = File::open(self.path(range.object_id))?;
        let actual = file.metadata()?.len();
        let mut header = [0; 32];
        file.read_exact(&mut header)?;
        if &header[..4] != b"MOBJ"
            || !matches!(
                u16::from_le_bytes([header[4], header[5]]),
                VERSION | OBJECT_VERSION
            )
            || header[6..8] != [0, 0]
            || u64_at(&header, 8) != range.object_id
            || u32_at(&header, 16) == 0
            || u64_at(&header, 20) != actual
            || u32_at(&header, 28) != crc32fast::hash(&header[..28])
            || end > actual
        {
            return Err(invalid("invalid object header, size or range"));
        }
        let count = u32_at(&header, 16) as u64;
        if count > actual.saturating_sub(HEADER) / ENTRY {
            return Err(invalid("invalid object entry count"));
        }
        if header[4..6] == OBJECT_VERSION.to_le_bytes() {
            if actual < HEADER + FOOTER {
                return Err(invalid("truncated object footer"));
            }
            file.seek(SeekFrom::End(-(FOOTER as i64)))?;
            let mut tail = [0u8; 32];
            file.read_exact(&mut tail)?;
            let directory = u64_at(&tail, 8);
            if &tail[..4] != b"MEND"
                || tail[4..6] != OBJECT_VERSION.to_le_bytes()
                || tail[6..8] != [0; 2]
                || tail[20..28] != [0; 8]
                || u32_at(&tail, 16) as u64 != count
                || count > u64::from(MAX_DIRECTORY_ENTRIES)
                || u32_at(&tail, 28) != crc32fast::hash(&tail[..28])
                || directory < HEADER
                || directory
                    .checked_add(count * DIRECTORY_ENTRY)
                    .and_then(|n| n.checked_add(FOOTER))
                    != Some(actual)
            {
                return Err(invalid("invalid object footer"));
            }
            let index = range
                .directory_index
                .ok_or_else(|| invalid("missing object directory index"))?;
            if u64::from(index) >= count {
                return Err(invalid("object directory index out of bounds"));
            }
            let slot = directory
                .checked_add(u64::from(index) * DIRECTORY_ENTRY)
                .ok_or_else(|| invalid("object directory index overflow"))?;
            file.seek(SeekFrom::Start(slot))?;
            let mut entry = [0u8; 40];
            file.read_exact(&mut entry)?;
            if entry != directory_entry(range) || end > directory {
                return Err(invalid("invalid object directory entry or checksum"));
            }
            file.seek(SeekFrom::Start(entry_offset))?;
            let mut entry = [0u8; 32];
            file.read_exact(&mut entry)?;
            if entry != entry_header(range) {
                return Err(invalid("object range identity or checksum mismatch"));
            }
        } else {
            if range.directory_index.is_some() {
                return Err(invalid("unexpected v1 directory index"));
            }
            // Walk entry headers only: the reference must name an actual entry,
            // not a convincing header embedded in another column's payload.
            let mut position = HEADER;
            let mut found = false;
            for _ in 0..count {
                file.seek(SeekFrom::Start(position))?;
                let mut entry = [0; 32];
                file.read_exact(&mut entry)?;
                if entry[12..16] != [0; 4] || u32_at(&entry, 28) != crc32fast::hash(&entry[..28]) {
                    return Err(invalid("invalid object entry header"));
                }
                let payload_offset = position
                    .checked_add(ENTRY)
                    .ok_or_else(|| invalid("object entry overflow"))?;
                let next = payload_offset
                    .checked_add(u64_at(&entry, 16))
                    .ok_or_else(|| invalid("object entry overflow"))?;
                if next > actual {
                    return Err(invalid("truncated object entry"));
                }
                if position == entry_offset {
                    if entry != entry_header(range) {
                        return Err(invalid("object range identity or checksum mismatch"));
                    }
                    found = true;
                }
                position = next;
            }
            if !found || position != actual {
                return Err(invalid("object range is not an entry"));
            }
        }
        file.seek(SeekFrom::Start(range.offset))?;
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(len)
            .map_err(|_| input("column allocation failed"))?;
        bytes.resize(len, 0);
        file.read_exact(&mut bytes)?;
        if crc32fast::hash(&bytes) != range.checksum {
            return Err(invalid("column checksum mismatch"));
        }
        mcol(&bytes)?;
        Ok(bytes)
    }
}

fn compare(
    file: &mut File,
    header: &[u8; 32],
    ranges: &[ObjectRange],
    columns: &[(u64, u32, &[u8])],
    directory_offset: u64,
) -> io::Result<()> {
    fn part(file: &mut File, mut expected: &[u8]) -> io::Result<()> {
        let mut buffer = [0u8; 8192];
        while !expected.is_empty() {
            let n = expected.len().min(buffer.len());
            file.read_exact(&mut buffer[..n])?;
            if buffer[..n] != expected[..n] {
                return Err(invalid("object content differs"));
            }
            expected = &expected[n..];
        }
        Ok(())
    }
    part(file, header)?;
    for (range, &(_, _, payload)) in ranges.iter().zip(columns) {
        part(file, &entry_header(range))?;
        part(file, payload)?;
    }
    if header[4..6] == OBJECT_VERSION.to_le_bytes() {
        for range in ranges {
            part(file, &directory_entry(range))?;
        }
        part(file, &footer(directory_offset, ranges))?;
    }
    let mut extra = [0; 1];
    if file.read(&mut extra)? != 0 {
        return Err(invalid("trailing object bytes"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::column_format::{decode_column, encode_column, encode_column_rle};
    use crate::types::{Cell, Kind};
    use std::sync::{Arc, Barrier};

    struct TestDir(PathBuf);
    impl TestDir {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "mors-object-{}-{}",
                std::process::id(),
                TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for TestDir {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }
    fn encoded(value: i64) -> Vec<u8> {
        encode_column(&Kind::Int, 7, &[Cell::Int(value), Cell::Null])
            .unwrap()
            .bytes
    }
    fn columns<'a>(a: &'a [u8], b: &'a [u8]) -> [(u64, u32, &'a [u8]); 3] {
        [(9, 2, a), (9, 3, b), (10, 2, b)]
    }

    #[test]
    fn reads_v1_and_rejects_damaged_v2_footer() {
        let dir = TestDir::new();
        let objects = ColumnObjects::open(&dir.0).unwrap();
        let payload = encoded(21);
        let range = ObjectRange {
            object_id: 90,
            block_id: 9,
            column_id: 2,
            offset: HEADER + ENTRY,
            len: payload.len() as u64,
            checksum: crc32fast::hash(&payload),
            directory_index: None,
        };
        let mut v1 = object_header(90, 1, range.offset + range.len, VERSION).to_vec();
        v1.extend_from_slice(&entry_header(&range));
        v1.extend_from_slice(&payload);
        fs::write(objects.path(90), &v1).unwrap();
        assert_eq!(objects.read(&range, 4096).unwrap(), payload);
        let ranges = objects.persist(91, &[(9, 2, &payload)], 4096).unwrap();
        let path = objects.path(91);
        let original = fs::read(&path).unwrap();
        assert_eq!(&original[4..6], &OBJECT_VERSION.to_le_bytes());
        for pos in [
            original.len() - 32,
            original.len() - 24,
            original.len() - 12,
            original.len() - 1,
            original.len() - 72,
        ] {
            let mut corrupt = original.clone();
            corrupt[pos] ^= 1;
            fs::write(&path, corrupt).unwrap();
            assert!(
                objects.read(&ranges[0], 4096).is_err(),
                "corruption at {pos}"
            );
        }
        for len in [0, 31, original.len() - 33, original.len() - 1] {
            fs::write(&path, &original[..len]).unwrap();
            assert!(
                objects.read(&ranges[0], 4096).is_err(),
                "truncation at {len}"
            );
        }
    }

    #[test]
    fn projection_reopen_and_idempotent_retry() {
        let dir = TestDir::new();
        let a = encoded(42);
        let b = encode_column_rle(&Kind::Int, 7, &[Cell::Int(77), Cell::Null])
            .unwrap()
            .bytes;
        let objects = ColumnObjects::open(&dir.0).unwrap();
        let ranges = objects.persist(11, &columns(&a, &b), 4096).unwrap();
        assert_eq!(ranges.len(), 3);
        assert_eq!(ranges, objects.persist(11, &columns(&a, &b), 4096).unwrap());
        drop(objects);
        let objects = ColumnObjects::open(&dir.0).unwrap();
        let result = objects.read(&ranges[1], b.len()).unwrap();
        assert_eq!(result, b);
        assert_eq!(
            decode_column(&Kind::Int, 7, &result).unwrap(),
            vec![Cell::Int(77), Cell::Null]
        );
        assert_eq!(objects.read(&ranges[2], b.len()).unwrap(), b);
        assert_eq!(
            objects
                .persist(11, &columns(&encoded(43), &b), 4096)
                .unwrap_err()
                .kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(objects.read(&ranges[0], a.len()).unwrap(), a);
    }

    #[test]
    fn validates_ranges_corruption_and_budget() {
        let dir = TestDir::new();
        let objects = ColumnObjects::open(&dir.0).unwrap();
        let a = encoded(42);
        assert!(objects.persist(1, &[(1, 2, &a)], 1).is_err());
        assert!(objects.persist(1, &[(1, 2, &a), (1, 2, &a)], 4096).is_err());
        let mut bad = a.clone();
        bad[4] = 2;
        assert!(objects.persist(1, &[(1, 2, &bad)], 4096).is_err());
        let range = objects.persist(1, &[(1, 2, &a)], 4096).unwrap().remove(0);
        assert!(objects.read(&range, a.len() - 1).is_err());
        let mut forged = range.clone();
        forged.offset = u64::MAX;
        forged.len = 2;
        assert!(objects.read(&forged, 100).is_err());
        forged = range.clone();
        forged.column_id += 1;
        assert!(objects.read(&forged, 4096).is_err());
        forged = range.clone();
        forged.directory_index = Some(u32::MAX);
        assert!(objects.read(&forged, 4096).is_err());
        forged.directory_index = None;
        assert!(objects.read(&forged, 4096).is_err());
        let path = objects.path(1);
        let original = fs::read(&path).unwrap();
        for position in [
            4,
            8,
            20,
            28,
            32,
            48,
            60,
            range.offset as usize,
            original.len() - 1,
        ] {
            let mut corrupt = original.clone();
            corrupt[position] ^= 1;
            fs::write(&path, &corrupt).unwrap();
            assert!(objects.read(&range, 4096).is_err(), "position {position}");
        }
        fs::write(&path, &original[..original.len() - 1]).unwrap();
        assert!(objects.read(&range, 4096).is_err());
        fs::write(&path, &original).unwrap();
        assert_eq!(objects.read(&range, 4096).unwrap(), a);
    }

    #[test]
    fn projection_does_not_read_unselected_payloads() {
        let dir = TestDir::new();
        let objects = ColumnObjects::open(&dir.0).unwrap();
        let a = encoded(1);
        let b = encoded(2);
        let ranges = objects
            .persist(20, &[(1, 2, &a), (1, 3, &b)], 4096)
            .unwrap();
        let path = objects.path(20);
        let mut data = fs::read(&path).unwrap();
        data[ranges[0].offset as usize + 32] ^= 1;
        fs::write(path, data).unwrap();
        assert!(objects.read(&ranges[0], 4096).is_err());
        assert_eq!(objects.read(&ranges[1], 4096).unwrap(), b);
    }

    #[test]
    fn rejects_forged_entry_inside_column_payload() {
        let dir = TestDir::new();
        let objects = ColumnObjects::open(&dir.0).unwrap();
        let nested = encoded(99);
        let mut forged = ObjectRange {
            object_id: 22,
            block_id: 999,
            column_id: 42,
            offset: 0,
            len: nested.len() as u64,
            checksum: crc32fast::hash(&nested),
            directory_index: Some(0),
        };
        let mut embedded = entry_header(&forged).to_vec();
        embedded.extend_from_slice(&nested);
        let outer = encode_column(&Kind::Blob, 7, &[Cell::Binary(embedded)])
            .unwrap()
            .bytes;
        let actual = objects
            .persist(22, &[(1, 2, &outer)], 4096)
            .unwrap()
            .remove(0);
        let prefix = entry_header(&forged);
        let relative = outer
            .windows(prefix.len())
            .position(|part| part == prefix)
            .unwrap();
        forged.offset = actual.offset + relative as u64 + ENTRY;
        assert!(objects.read(&forged, 4096).is_err());
        assert_eq!(objects.read(&actual, 4096).unwrap(), outer);
    }

    #[test]
    fn failed_install_and_orphan_temp_are_not_objects() {
        let dir = TestDir::new();
        let objects = ColumnObjects::open(&dir.0).unwrap();
        let bytes = encoded(5);
        fs::write(dir.0.join(".orphan.tmp"), b"incomplete").unwrap();
        fs::create_dir(objects.path(7)).unwrap();
        assert!(objects.persist(7, &[(1, 2, &bytes)], 4096).is_err());
        assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 2);
        let missing = ObjectRange {
            object_id: 8,
            block_id: 1,
            column_id: 2,
            offset: 64,
            len: bytes.len() as u64,
            checksum: crc32fast::hash(&bytes),
            directory_index: None,
        };
        assert_eq!(
            objects.read(&missing, 4096).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
    }

    #[test]
    fn concurrent_idempotence_and_conflict() {
        let dir = TestDir::new();
        let objects = Arc::new(ColumnObjects::open(&dir.0).unwrap());
        let barrier = Arc::new(Barrier::new(8));
        let threads: Vec<_> = (0..8)
            .map(|_| {
                let objects = Arc::clone(&objects);
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    let bytes = encoded(10);
                    barrier.wait();
                    objects.persist(4, &[(1, 2, &bytes)], 4096).unwrap()
                })
            })
            .collect();
        let ranges: Vec<_> = threads.into_iter().map(|t| t.join().unwrap()).collect();
        assert!(ranges.iter().all(|r| *r == ranges[0]));
        assert_eq!(objects.read(&ranges[0][0], 4096).unwrap(), encoded(10));
        let barrier = Arc::new(Barrier::new(2));
        let threads: Vec<_> = (20..22)
            .map(|value| {
                let objects = Arc::clone(&objects);
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    let bytes = encoded(value);
                    barrier.wait();
                    objects.persist(5, &[(1, 2, &bytes)], 4096)
                })
            })
            .collect();
        let outcomes: Vec<_> = threads.into_iter().map(|t| t.join().unwrap()).collect();
        assert_eq!(outcomes.iter().filter(|r| r.is_ok()).count(), 1);
        assert_eq!(
            outcomes
                .iter()
                .filter(|r| r
                    .as_ref()
                    .is_err_and(|e| e.kind() == io::ErrorKind::AlreadyExists))
                .count(),
            1
        );
        assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 2);
    }
}
