//! Physical row identities carried by the executor during bounded locking reads.
use crate::types::{Cell, Error, Result, Row, storage};
use std::{
    cell::{Cell as Counter, RefCell},
    collections::BTreeSet,
};

const MAX_SCANS: usize = 65_536;
const MAX_KEYS: usize = 1024;

#[derive(Default)]
pub(crate) struct Trace {
    scanned: Counter<usize>,
    sources: RefCell<BTreeSet<(String, u64)>>,
    rows: RefCell<BTreeSet<Vec<u8>>>,
}

impl Trace {
    pub(crate) fn add_source(&self, name: &str, id: u64) {
        self.sources.borrow_mut().insert((name.to_owned(), id));
    }

    pub(crate) fn finish(self) -> (BTreeSet<(String, u64)>, BTreeSet<Vec<u8>>) {
        (self.sources.into_inner(), self.rows.into_inner())
    }

    pub(crate) fn key(&self, id: u64, key: &str) -> Result<String> {
        self.scanned.set(self.scanned.get() + 1);
        if self.scanned.get() > MAX_SCANS || key.is_empty() {
            return Err(unsupported());
        }
        let key = format!("{id}:{key}");
        Ok(format!("{}:{key}", key.len()))
    }

    pub(crate) fn record(&self, mut keys: &str) -> Result<()> {
        let mut rows = self.rows.borrow_mut();
        while !keys.is_empty() {
            let (size, remainder) = keys.split_once(':').ok_or_else(invalid_key)?;
            let size = size.parse().map_err(|_| invalid_key())?;
            let (key, remainder) = remainder.split_at_checked(size).ok_or_else(invalid_key)?;
            rows.insert(key.as_bytes().to_vec());
            if rows.len() > MAX_KEYS {
                return Err(unsupported());
            }
            keys = remainder;
        }
        Ok(())
    }
}

fn invalid_key() -> Error {
    storage("invalid internal locking row identity")
}

pub(crate) fn unsupported() -> Error {
    Error::unsupported("row identities unavailable for this locking query")
}

// Only executor-to-executor rows carry the trailing identity (including through
// the sorter). It is never part of the query's schema or wildcard expansion.
pub(crate) fn take_key(mut row: Row, tracing: bool) -> Result<(String, Row)> {
    let key = if tracing {
        match row.pop() {
            Some(Cell::Text(key)) => key,
            _ => return Err(invalid_key()),
        }
    } else {
        String::new()
    };
    Ok((key, row))
}
