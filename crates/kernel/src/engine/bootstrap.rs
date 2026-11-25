//! System bootstrap verifier, shared by trusted handshakes and ALTER USER.
use super::*;
use crate::kv::{ReadableTableMetadata, TableDefinition};

pub(super) const BOOTSTRAP: TableDefinition<&str, &[u8]> =
    TableDefinition::new("system_bootstrap_v1");
const UNINITIALIZED: &str = "uninitialized";
const MAX_NAME: usize = 16_384;

fn name_valid(name: &str) -> bool {
    !name.is_empty() && name.len() <= MAX_NAME && !name.contains([':', '#', '\0'])
}

fn version(tx: &WriteTransaction) -> Result<u64> {
    Ok(tx
        .open_table(FORMAT)
        .map_err(storage)?
        .get("version")
        .map_err(storage)?
        .map(|v| v.value())
        .unwrap_or(1))
}

pub(super) fn matches(tx: &WriteTransaction, name: &str) -> Result<bool> {
    let table = tx.open_table(BOOTSTRAP).map_err(storage)?;
    if version(tx)? >= 18 && table.get(UNINITIALIZED).map_err(storage)?.is_some() {
        return Ok(false);
    }
    let raw = table
        .get("name")
        .map_err(storage)?
        .ok_or_else(|| storage("missing bootstrap name"))?;
    let stored = std::str::from_utf8(raw.value()).map_err(storage)?;
    Ok(stored == name)
}

pub(super) fn matches_if_present(tx: &WriteTransaction, name: &str) -> Result<bool> {
    if version(tx)? < 17 {
        Ok(false)
    } else {
        matches(tx, name)
    }
}

pub(super) fn initialized(tx: &WriteTransaction) -> Result<bool> {
    let version = version(tx)?;
    if version < 17 {
        return Ok(false);
    }
    Ok(version < 18
        || tx
            .open_table(BOOTSTRAP)
            .map_err(storage)?
            .get(UNINITIALIZED)
            .map_err(storage)?
            .is_none())
}

pub(super) fn set_verifier(tx: &WriteTransaction, verifier: &[u8; 20]) -> Result<()> {
    tx.open_table(BOOTSTRAP)
        .map_err(storage)?
        .insert("verifier", verifier.as_slice())
        .map_err(storage)?;
    Ok(())
}

pub(super) fn validate(tx: &WriteTransaction) -> Result<()> {
    if !tx
        .list_tables()
        .map_err(storage)?
        .any(|table| table.name() == BOOTSTRAP.name())
    {
        return Err(storage("missing bootstrap metadata"));
    }
    let table = tx.open_table(BOOTSTRAP).map_err(storage)?;
    if version(tx)? >= 18 && table.get(UNINITIALIZED).map_err(storage)?.is_some() {
        if table.len().map_err(storage)? != 1
            || table
                .get(UNINITIALIZED)
                .map_err(storage)?
                .map(|v| v.value() == [1])
                != Some(true)
        {
            return Err(storage("invalid bootstrap initialization state"));
        }
        return Ok(());
    }
    let raw = table
        .get("name")
        .map_err(storage)?
        .ok_or_else(|| storage("missing bootstrap name"))?;
    let name = std::str::from_utf8(raw.value()).map_err(storage)?;
    if !name_valid(name)
        || table.len().map_err(storage)? != 2
        || table
            .get("verifier")
            .map_err(storage)?
            .map(|v| v.value().len())
            != Some(20)
        || roles::system_name_conflict(tx, name)?
    {
        return Err(storage("invalid bootstrap metadata"));
    }
    Ok(())
}

/// Preserve the standalone kernel's uninitialized identity when advancing to v18.
pub(super) fn prepare_v18(tx: &WriteTransaction) -> Result<()> {
    if version(tx)? < 17 {
        if tx
            .list_tables()
            .map_err(storage)?
            .any(|table| table.name() == BOOTSTRAP.name())
        {
            return Err(storage("unexpected bootstrap metadata in old format"));
        }
        tx.open_table(BOOTSTRAP)
            .map_err(storage)?
            .insert(UNINITIALIZED, &[1][..])
            .map_err(storage)?;
    }
    Ok(())
}

impl Engine {
    /// Initialize once from trusted configuration; later starts retain the persisted verifier.
    pub fn initialize_bootstrap(self: &Arc<Self>, name: &str, verifier: [u8; 20]) -> Result<()> {
        if self.stopped.load(Ordering::Acquire) {
            return Err(storage("engine stopped; reopen after storage failure"));
        }
        let result = self.initialize_bootstrap_inner(name, verifier);
        if result.as_ref().is_err_and(|error| error.fatal) {
            self.stopped.store(true, Ordering::Release);
        }
        result
    }

    fn initialize_bootstrap_inner(self: &Arc<Self>, name: &str, verifier: [u8; 20]) -> Result<()> {
        if !name_valid(name) {
            return Err(Error::unsupported("bootstrap user name is invalid"));
        }
        let (tx, _permit) = self.write()?;
        let current_version = version(&tx)?;
        let uninitialized = if current_version >= 18 {
            tx.open_table(BOOTSTRAP)
                .map_err(storage)?
                .get(UNINITIALIZED)
                .map_err(storage)?
                .is_some()
        } else {
            false
        };
        if current_version >= 17 && !uninitialized {
            let table = tx.open_table(BOOTSTRAP).map_err(storage)?;
            let stored = table
                .get("name")
                .map_err(storage)?
                .ok_or_else(|| storage("missing bootstrap name"))?;
            if stored.value() != name.as_bytes() {
                return Err(Error::unsupported(
                    "configured bootstrap user does not match the persisted identity",
                ));
            }
            return Ok(());
        }
        if !uninitialized
            && tx
                .list_tables()
                .map_err(storage)?
                .any(|table| table.name() == BOOTSTRAP.name())
        {
            return Err(storage("unexpected bootstrap metadata in old format"));
        }
        roles::initialize_system_catalog(&tx)?;
        if roles::system_name_conflict(&tx, name)? {
            return Err(Error::unsupported(
                "bootstrap user conflicts with an existing system user or role",
            ));
        }
        {
            let mut table = tx.open_table(BOOTSTRAP).map_err(storage)?;
            if uninitialized {
                table.remove(UNINITIALIZED).map_err(storage)?;
            }
            table.insert("name", name.as_bytes()).map_err(storage)?;
            table
                .insert("verifier", verifier.as_slice())
                .map_err(storage)?;
        }
        tx.open_table(FORMAT)
            .map_err(storage)?
            .insert("version", current_version.max(17))
            .map_err(storage)?;
        #[cfg(test)]
        super::roles::lifecycle_checkpoint("bootstrap_record")?;
        #[cfg(test)]
        super::roles::lifecycle_checkpoint("bootstrap_before_commit")?;
        tx.commit()
            .map_err(|e| storage(format!("bootstrap initialization outcome unknown: {e}")))?;
        #[cfg(test)]
        super::roles::lifecycle_checkpoint("bootstrap_after_commit")?;
        Ok(())
    }

    /// Sensitive verifier for trusted in-process authentication only.
    pub fn bootstrap_verifier(&self) -> Result<[u8; 20]> {
        if self.stopped.load(Ordering::Acquire) {
            return Err(storage("engine stopped; reopen after storage failure"));
        }
        let tx = self.db.begin_read().map_err(storage)?;
        super::user_locks::check_bootstrap(&tx)?;
        let table = tx.open_table(BOOTSTRAP).map_err(storage)?;
        let value = table
            .get("verifier")
            .map_err(storage)?
            .ok_or_else(|| storage("missing bootstrap verifier"))?;
        value
            .value()
            .try_into()
            .map_err(|_| storage("invalid bootstrap verifier"))
    }
}
