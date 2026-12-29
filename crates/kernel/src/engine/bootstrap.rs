//! System bootstrap verifier, shared by trusted handshakes and ALTER USER.
use super::*;
use crate::kv::ReadableTableMetadata;

pub(super) use super::account_tables::{BOOTSTRAP, BOOTSTRAP_UNINITIALIZED as UNINITIALIZED};
const MAX_NAME: usize = 16_384;

fn name_valid(name: &str) -> bool {
    !name.is_empty() && name.len() <= MAX_NAME && !name.contains([':', '#', '\0'])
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
    if table.get(UNINITIALIZED).map_err(storage)?.is_some() {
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
        let mut table = tx.open_table(BOOTSTRAP).map_err(storage)?;
        if table.get(UNINITIALIZED).map_err(storage)?.is_none() {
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
        if roles::system_name_conflict(&tx, name)? {
            return Err(Error::unsupported(
                "bootstrap user conflicts with an existing system user or role",
            ));
        }
        table.remove(UNINITIALIZED).map_err(storage)?;
        table.insert("name", name.as_bytes()).map_err(storage)?;
        table
            .insert("verifier", verifier.as_slice())
            .map_err(storage)?;
        drop(table);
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
