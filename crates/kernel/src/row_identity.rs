//! Physical row identities carried by the executor during bounded locking reads.
use crate::{
    rocks::sql_writes::Charge,
    types::{Error, Result, storage},
};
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
    charge: Option<RefCell<Charge>>,
}

impl Trace {
    pub(crate) fn shared(charge: Charge) -> Self {
        Self {
            charge: Some(RefCell::new(charge)),
            ..Self::default()
        }
    }

    pub(crate) fn is_shared(&self) -> bool {
        self.charge.is_some()
    }

    pub(crate) fn add_source(&self, name: &str, id: u64) {
        self.sources.borrow_mut().insert((name.to_owned(), id));
    }

    pub(crate) fn finish(self) -> Identities {
        Identities {
            sources: self.sources.into_inner(),
            rows: self.rows.into_inner(),
            _charge: self.charge.map(RefCell::into_inner),
        }
    }

    pub(crate) fn key(&self, id: u64, sort_key: &[u8]) -> Result<String> {
        self.scanned.set(self.scanned.get() + 1);
        if sort_key.is_empty() {
            return Err(unsupported());
        }
        if self.scanned.get() > MAX_SCANS {
            return Err(if self.is_shared() {
                Error::resource("locking read row scan limit exceeded")
            } else {
                unsupported()
            });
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
            let mut charge = self.charge.as_ref().map(RefCell::borrow_mut);
            // Decoding allocates at most the encoded length. Allow for the
            // owning Vec and its slot in a B-tree node as well.
            let bytes = key.len().saturating_add(128);
            if let Some(charge) = charge.as_mut() {
                charge.grow(bytes).map_err(storage)?;
            }
            if !rows.insert(STANDARD_NO_PAD.decode(key).map_err(|_| invalid_key())?)
                && let Some(charge) = charge.as_mut()
            {
                charge.release(bytes);
            }
            if rows.len() > MAX_KEYS {
                return Err(if charge.is_some() {
                    Error::resource("locking read row key limit exceeded")
                } else {
                    unsupported()
                });
            }
            keys = remainder;
        }
        Ok(())
    }
}

pub(crate) struct Identities {
    pub(crate) sources: BTreeSet<(String, u64)>,
    pub(crate) rows: BTreeSet<Vec<u8>>,
    _charge: Option<Charge>,
}

fn invalid_key() -> Error {
    storage("invalid internal locking row identity")
}

pub(crate) fn unsupported() -> Error {
    Error::unsupported("row identities unavailable for this locking query")
}
