//! Physical row identities carried by the executor during bounded locking reads.
use crate::types::{Error, Result, storage};
use base64::{Engine as _, engine::general_purpose::STANDARD_NO_PAD};
use std::{
    cell::{Cell as Counter, RefCell},
    collections::BTreeSet,
};

const MAX_SCANS: usize = 65_536;
const MAX_KEYS: usize = 1024;

pub(crate) const LOCK_PREFIX_BYTES: usize = 9;

pub(crate) fn lock_key(table: u64, sort_key: &[u8]) -> Vec<u8> {
    let mut key = Vec::with_capacity(LOCK_PREFIX_BYTES + sort_key.len());
    key.push(1);
    key.extend_from_slice(&table.to_be_bytes());
    key.extend_from_slice(sort_key);
    key
}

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

    pub(crate) fn key(&self, id: u64, sort_key: &[u8]) -> Result<String> {
        self.scanned.set(self.scanned.get() + 1);
        if self.scanned.get() > MAX_SCANS || sort_key.is_empty() {
            return Err(unsupported());
        }
        // The executor carries this token through hidden text columns.
        let encoded = STANDARD_NO_PAD.encode(lock_key(id, sort_key));
        Ok(format!("{}:{encoded}", encoded.len()))
    }

    pub(crate) fn record(&self, mut keys: &str) -> Result<()> {
        let mut rows = self.rows.borrow_mut();
        while !keys.is_empty() {
            let (size, remainder) = keys.split_once(':').ok_or_else(invalid_key)?;
            let size = size.parse().map_err(|_| invalid_key())?;
            let (key, remainder) = remainder.split_at_checked(size).ok_or_else(invalid_key)?;
            rows.insert(STANDARD_NO_PAD.decode(key).map_err(|_| invalid_key())?);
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
