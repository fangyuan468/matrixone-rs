use crate::types::*;
use redb::{ReadTransaction, ReadableTable, TableDefinition, WriteTransaction};
use std::sync::atomic::AtomicBool;

pub(crate) const CATALOG: TableDefinition<&str, &[u8]> = TableDefinition::new("catalog_v1");
pub(crate) const ROWS: TableDefinition<&str, &[u8]> = TableDefinition::new("rows_v1");
pub(crate) const DATABASES: TableDefinition<&str, u8> = TableDefinition::new("databases_v1");
pub(crate) const FORMAT: TableDefinition<&str, u64> = TableDefinition::new("format");
pub(crate) enum View<'a> {
    Read(&'a ReadTransaction),
    Write(&'a WriteTransaction),
}
impl View<'_> {
    pub(crate) fn schema(&self, name: &str) -> Result<Schema> {
        fn get(
            table: &impl ReadableTable<&'static str, &'static [u8]>,
            name: &str,
        ) -> Result<Schema> {
            let bytes = table
                .get(name)
                .map_err(storage)?
                .ok_or_else(|| Error::new(1146, "42S02", format!("table {name} does not exist")))?;
            serde_json::from_slice(bytes.value()).map_err(storage)
        }
        match self {
            Self::Read(tx) => get(&tx.open_table(CATALOG).map_err(storage)?, name),
            Self::Write(tx) => get(&tx.open_table(CATALOG).map_err(storage)?, name),
        }
    }
    pub(crate) fn rows(
        &self,
        name: &str,
        cancel: &AtomicBool,
        point: Option<i64>,
    ) -> Result<Vec<(String, Row)>> {
        fn scan(
            table: &impl ReadableTable<&'static str, &'static [u8]>,
            name: &str,
            cancel: &AtomicBool,
            point: Option<i64>,
        ) -> Result<Vec<(String, Row)>> {
            let mut result = Vec::new();
            let mut size = 0;
            if let Some(id) = point {
                check_cancel(cancel)?;
                let key = row_key(name, id);
                if let Some(value) = table.get(key.as_str()).map_err(storage)? {
                    result.push((key, serde_json::from_slice(value.value()).map_err(storage)?));
                }
                return Ok(result);
            }
            let start = format!("{name}/");
            let end = format!("{name}0");
            for entry in table.range(start.as_str()..end.as_str()).map_err(storage)? {
                check_cancel(cancel)?;
                let (key, value) = entry.map_err(storage)?;
                size += key.value().len() + value.value().len();
                if size > MAX_SCAN || result.len() >= 100_000 {
                    return Err(Error::resource("scan exceeds local-alpha budget"));
                }
                result.push((
                    key.value().into(),
                    serde_json::from_slice(value.value()).map_err(storage)?,
                ));
            }
            Ok(result)
        }
        match self {
            Self::Read(tx) => scan(&tx.open_table(ROWS).map_err(storage)?, name, cancel, point),
            Self::Write(tx) => scan(&tx.open_table(ROWS).map_err(storage)?, name, cancel, point),
        }
    }
    pub(crate) fn databases(&self) -> Result<Vec<String>> {
        fn list(t: &impl ReadableTable<&'static str, u8>) -> Result<Vec<String>> {
            t.iter()
                .map_err(storage)?
                .map(|x| x.map(|(k, _)| k.value().into()).map_err(storage))
                .collect()
        }
        match self {
            Self::Read(tx) => list(&tx.open_table(DATABASES).map_err(storage)?),
            Self::Write(tx) => list(&tx.open_table(DATABASES).map_err(storage)?),
        }
    }
    pub(crate) fn database_exists(&self, name: &str) -> Result<()> {
        if self.databases()?.iter().any(|s| s == name) {
            Ok(())
        } else {
            Err(Error::new(
                1049,
                "42000",
                format!("unknown database {name}"),
            ))
        }
    }
    pub(crate) fn tables(&self, database: &str) -> Result<Vec<String>> {
        fn list(
            t: &impl ReadableTable<&'static str, &'static [u8]>,
            prefix: &str,
        ) -> Result<Vec<String>> {
            let mut names = Vec::new();
            for row in t.iter().map_err(storage)? {
                let (k, _) = row.map_err(storage)?;
                if let Some(name) = k.value().strip_prefix(prefix) {
                    names.push(name.into());
                }
            }
            Ok(names)
        }
        let prefix = format!("{database}.");
        match self {
            Self::Read(tx) => list(&tx.open_table(CATALOG).map_err(storage)?, &prefix),
            Self::Write(tx) => list(&tx.open_table(CATALOG).map_err(storage)?, &prefix),
        }
    }
}

pub(crate) fn row_key(table: &str, key: i64) -> String {
    format!("{table}/{:016x}", (key as u64) ^ (1 << 63))
}

// Hidden identities have no external sequence semantics. Reusing a deleted tail
// is safe: no secondary indexes or externally addressable row IDs exist yet.
pub(crate) fn next_row_id(tx: &WriteTransaction, table: &str) -> Result<i64> {
    let data = tx.open_table(ROWS).map_err(storage)?;
    let start = format!("{table}/");
    let end = format!("{table}0");
    let mut range = data.range(start.as_str()..end.as_str()).map_err(storage)?;
    match range.next_back().transpose().map_err(storage)? {
        Some((key, _)) => {
            let encoded = key
                .value()
                .strip_prefix(&start)
                .ok_or_else(|| storage("invalid row identity prefix"))?;
            let last = (u64::from_str_radix(encoded, 16).map_err(storage)? ^ (1 << 63)) as i64;
            last.checked_add(1)
                .ok_or_else(|| Error::resource("hidden row identity exhausted"))
        }
        None => Ok(1),
    }
}
