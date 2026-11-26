//! Physical addressing and transactional invalidation of optional column blocks.
use super::*;
use std::cell::{Cell, RefCell};

pub(crate) const BLOCKS: TableDefinition<&str, &[u8]> =
    TableDefinition::new("sql_column_blocks_v1");
pub(crate) const PAYLOAD: TableDefinition<&str, &[u8]> = TableDefinition::new("sql_columns_v1");
pub(super) const ROW_LAYOUT: &[u8] = b"&str:&[u8]+sql-columns-v4";
pub(super) fn column_layout(marker: &[u8]) -> bool {
    let marker = super::history::base_layout(marker);
    marker == super::generation::LAYOUT
        || marker == ROW_LAYOUT
        || marker == b"&str:&[u8]+sql-columns-v3"
        || marker == b"&str:&[u8]+sql-columns-v2"
        || marker == b"&str:&[u8]+sql-columns-v1"
}
pub(super) const ROW_TABLE: &str = "rows_v1";

/// Group up to 256 neighboring integer identities. Composite keys share
/// this prefix even when their following components have variable width.
pub(crate) fn bucket(key: &str) -> Option<&str> {
    let (name, id) = key.rsplit_once('/')?;
    let width = if id.starts_with("k01") || id.starts_with("k02") {
        17
    } else if id.len() == 16 && id.as_bytes()[0].is_ascii_hexdigit() {
        14
    } else {
        return None;
    };
    let prefix = id.get(..width)?;
    Some(&key[..name.len() + 1 + prefix.len()])
}

#[derive(Clone, Default)]
pub(super) struct ColumnWrites {
    // Consecutive changes usually share a bucket. Sealing resets this hint.
    last_invalidated: RefCell<String>,
    range_layout: Cell<Option<bool>>,
    last_range: RefCell<Option<(String, String)>>,
    enabled: Cell<Option<bool>>,
    staged_bytes: Cell<usize>,
}

impl ColumnWrites {
    pub(super) fn restore(&self, saved: &Self) {
        self.last_invalidated
            .replace(saved.last_invalidated.borrow().clone());
        self.range_layout.set(saved.range_layout.get());
        self.last_range.replace(saved.last_range.borrow().clone());
        self.enabled.set(saved.enabled.get());
        self.staged_bytes
            .set(self.staged_bytes.get().max(saved.staged_bytes.get()));
    }
}

impl WriteTransaction {
    // Staging a generation can add blocks inside a previously empty range and
    // can upgrade the layout. Keep the cumulative charge for earlier writes.
    pub(super) fn forget_column_hints(&self) {
        self.columns.enabled.set(None);
        self.columns.range_layout.set(None);
        self.columns.last_invalidated.borrow_mut().clear();
        self.columns.last_range.borrow_mut().take();
    }

    pub(crate) fn has_column_layout(&self) -> Result<bool> {
        Ok(super::table::Source::Write(self)
            .raw_get(b"\0rows_v1")?
            .as_deref()
            .is_some_and(column_layout))
    }

    // The native write batch retains every put until commit, including puts
    // subsequently invalidated. Charge them cumulatively for this transaction.
    pub(crate) fn column_budget_left(&self) -> usize {
        (64usize << 20).saturating_sub(self.columns.staged_bytes.get())
    }

    pub(crate) fn charge_column_bytes(&self, bytes: usize) {
        self.columns
            .staged_bytes
            .set(self.columns.staged_bytes.get().saturating_add(bytes));
    }

    pub(crate) fn enable_column_layout(&self) -> Result<()> {
        let old = self.tx.get(b"\0rows_v1").map_err(io::Error::other)?;
        let base = old.as_deref().map(super::history::base_layout);
        if let Some(existing) = old.as_deref()
            && existing != b"&str:&[u8]"
            && !super::history::plain_row_layout(existing)
            && !column_layout(existing)
        {
            return Err(io::Error::other(
                "unsupported row layout; refusing to discard its suffix",
            ));
        }
        let layout = if base == Some(super::generation::LAYOUT) {
            super::generation::LAYOUT
        } else {
            ROW_LAYOUT
        };
        self.put(
            b"\0rows_v1",
            super::history::preserve_layout(old.as_deref(), layout),
        )?;
        self.columns.enabled.set(Some(true));
        self.columns.range_layout.set(Some(true));
        self.columns.last_invalidated.borrow_mut().clear();
        self.columns.last_range.borrow_mut().take();
        Ok(())
    }

    pub(super) fn invalidate_column_block(&self, row_key: &[u8]) -> Result<()> {
        let enabled = match self.columns.enabled.get() {
            Some(value) => value,
            None => {
                let value = self
                    .tx
                    .get(b"\0rows_v1")
                    .map_err(io::Error::other)?
                    .as_deref()
                    .is_some_and(column_layout);
                self.columns.enabled.set(Some(value));
                value
            }
        };
        if !enabled {
            return Ok(());
        }
        let key = std::str::from_utf8(row_key).map_err(io::Error::other)?;
        let range_layout = match self.columns.range_layout.get() {
            Some(value) => value,
            None => {
                let marker = self.tx.get(b"\0rows_v1").map_err(io::Error::other)?;
                let base = marker.as_deref().map(super::history::base_layout);
                let value = base == Some(ROW_LAYOUT) || base == Some(super::generation::LAYOUT);
                self.columns.range_layout.set(Some(value));
                value
            }
        };
        if range_layout {
            return self.invalidate_column_range(key);
        }
        let Some(prefix) = bucket(key) else {
            return Ok(());
        };
        let mut last = self.columns.last_invalidated.borrow_mut();
        if last.as_str() == prefix {
            return Ok(());
        }
        let mut blocks = self.open_table(BLOCKS)?;
        if blocks.remove(prefix)?.is_some() {
            let start = format!("{prefix}/");
            let end = format!("{prefix}0");
            self.open_table(PAYLOAD)?
                .retain_in(start.as_str()..end.as_str(), |_, _| false)?;
        }
        last.clear();
        last.push_str(prefix);
        Ok(())
    }

    fn invalidate_column_range(&self, key: &str) -> Result<()> {
        if self
            .columns
            .last_range
            .borrow()
            .as_ref()
            .is_some_and(|(start, end)| start.as_str() <= key && key < end.as_str())
        {
            return Ok(());
        }
        let Some((name, _)) = key.rsplit_once('/') else {
            return Ok(());
        };
        let low = format!("{name}/");
        let high = format!("{name}0");
        let blocks = self.open_table(BLOCKS)?;
        let before = blocks.predecessor(low.as_str(), key)?;
        let gap_start = if let Some((start, header)) = before {
            let start = start.value().to_owned();
            let end = block_end(&start, header.value())?;
            if key < end.as_str() {
                self.remove_column_block(&start)?;
                *self.columns.last_range.borrow_mut() = Some((start, end));
                return Ok(());
            }
            end
        } else {
            low
        };
        let next = blocks.range(key..high.as_str())?.next().transpose()?;
        let gap_end = next
            .map(|(start, _)| start.value().to_owned())
            .unwrap_or(high);
        if gap_start.as_str() <= key && key < gap_end.as_str() {
            *self.columns.last_range.borrow_mut() = Some((gap_start, gap_end));
        }
        Ok(())
    }

    pub(crate) fn remove_column_block(&self, start: &str) -> Result<()> {
        if self.open_table(BLOCKS)?.remove(start)?.is_some() {
            let low = format!("{start}/");
            let high = format!("{start}0");
            self.open_table(PAYLOAD)?
                .retain_in(low.as_str()..high.as_str(), |_, _| false)?;
        }
        Ok(())
    }
}

/// Old headers cover a whole integer prefix; v4 headers store the exclusive end.
pub(crate) fn block_end(start: &str, bytes: &[u8]) -> Result<String> {
    #[derive(serde::Deserialize)]
    struct End {
        end: Option<String>,
    }
    let header: End = serde_json::from_slice(bytes).map_err(io::Error::other)?;
    if let Some(end) = header.end {
        let (name, _) = start
            .rsplit_once('/')
            .ok_or_else(|| io::Error::other("invalid column range start"))?;
        if end.as_str() <= start || end > format!("{name}0") {
            return Err(io::Error::other("invalid column range end"));
        }
        return Ok(end);
    }
    let (head, last) = start.split_at(
        start
            .len()
            .checked_sub(1)
            .ok_or_else(|| io::Error::other("empty column block key"))?,
    );
    let digit = *last
        .as_bytes()
        .first()
        .ok_or_else(|| io::Error::other("invalid column block key"))?;
    if !digit.is_ascii_hexdigit() {
        return Err(io::Error::other("invalid legacy column block key"));
    }
    Ok(format!("{head}{}", char::from(digit + 1)))
}

impl ReadTransaction {
    pub(crate) fn has_column_layout(&self) -> Result<bool> {
        Ok(self
            .snapshot
            .get(b"\0rows_v1")
            .map_err(io::Error::other)?
            .as_deref()
            .is_some_and(column_layout))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v2_layout_upgrade_is_atomic_and_preserves_old_snapshots() -> Result<()> {
        let db = Database::builder().create_with_backend(backends::InMemoryBackend::new())?;
        let setup = db.begin_write()?;
        setup
            .tx
            .put(b"\0rows_v1", b"&str:&[u8]+sql-columns-v2")
            .map_err(io::Error::other)?;
        setup.commit()?;
        let old = db.begin_read()?;
        assert!(old.has_column_layout()?);
        let aborted = db.begin_write()?;
        aborted.enable_column_layout()?;
        aborted.abort()?;
        assert_eq!(
            db.begin_read()?
                .snapshot
                .get(b"\0rows_v1")
                .map_err(io::Error::other)?
                .as_deref(),
            Some(b"&str:&[u8]+sql-columns-v2".as_slice())
        );
        let upgrade = db.begin_write()?;
        upgrade.enable_column_layout()?;
        upgrade.commit()?;
        assert_eq!(
            old.snapshot
                .get(b"\0rows_v1")
                .map_err(io::Error::other)?
                .as_deref(),
            Some(b"&str:&[u8]+sql-columns-v2".as_slice())
        );
        let current = db.begin_read()?;
        assert_eq!(
            current
                .snapshot
                .get(b"\0rows_v1")
                .map_err(io::Error::other)?
                .as_deref(),
            Some(ROW_LAYOUT)
        );
        Ok(())
    }

    #[test]
    fn sealing_invalidation_and_abort_share_the_row_snapshot() -> Result<()> {
        const ROWS: TableDefinition<&str, &[u8]> = TableDefinition::new("rows_v1");
        let db = Database::builder().create_with_backend(backends::InMemoryBackend::new())?;
        let row = "table/8000000000000030";
        let prefix = bucket(row).unwrap();
        let data = format!("{prefix}/0");
        let initial = db.begin_write()?;
        initial.open_table(ROWS)?.insert(row, b"row".as_slice())?;
        initial.commit()?;
        let legacy = db.begin_read()?;
        assert!(!legacy.has_column_layout()?);
        let sealing = db.begin_write()?;
        sealing
            .open_table(BLOCKS)?
            .insert(prefix, b"{\"rows\":1,\"kinds\":[],\"dates\":[]}".as_slice())?;
        sealing
            .open_table(PAYLOAD)?
            .insert(data.as_str(), b"column".as_slice())?;
        sealing.enable_column_layout()?;
        sealing.commit()?;
        let sealed = db.begin_read()?;
        assert!(!legacy.has_column_layout()?);
        assert!(sealed.has_column_layout()?);
        let update = db.begin_write()?;
        update.open_table(ROWS)?.insert(row, b"change".as_slice())?;
        assert!(update.open_table(BLOCKS)?.get(prefix)?.is_none());
        assert!(update.open_table(PAYLOAD)?.get(data.as_str())?.is_none());
        update.abort()?;
        let unchanged = db.begin_read()?;
        assert!(unchanged.open_table(BLOCKS)?.get(prefix)?.is_some());
        let delete = db.begin_write()?;
        delete.open_table(ROWS)?.remove(row)?;
        delete.commit()?;
        assert!(sealed.open_table(ROWS)?.get(row)?.is_some());
        assert!(sealed.open_table(PAYLOAD)?.get(data.as_str())?.is_some());
        let after = db.begin_read()?;
        assert!(after.open_table(ROWS)?.get(row)?.is_none());
        assert!(after.open_table(BLOCKS)?.get(prefix)?.is_none());
        assert!(after.open_table(PAYLOAD)?.get(data.as_str())?.is_none());
        Ok(())
    }
}
