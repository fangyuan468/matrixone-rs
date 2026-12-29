//! Transaction-local SQL changes. No native transaction is held by this module.
use std::{
    collections::BTreeMap,
    io,
    ops::Bound,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

pub(crate) type SqlKey = Box<[u8]>;
pub(crate) type Payload = Arc<ChargedBytes>;
pub(crate) const SECONDARY_PREFIX: &[u8] = b"\x01secondary_indexes_v1\0";
pub(crate) const LIMIT: usize = 32 * 1024 * 1024;
const INSTANCE_LIMIT: usize = 128 * 1024 * 1024;

#[derive(Clone, Copy)]
pub(crate) enum BudgetKind {
    Workspace,
    Locks,
}
impl BudgetKind {
    fn index(self) -> usize {
        self as usize
    }
}
pub(crate) struct InstanceBudget {
    used: [AtomicUsize; 2],
    limit: usize,
}
impl Default for InstanceBudget {
    fn default() -> Self {
        Self {
            used: Default::default(),
            limit: INSTANCE_LIMIT,
        }
    }
}
#[cfg(test)]
impl InstanceBudget {
    pub(crate) fn with_limit(limit: usize) -> Self {
        Self {
            used: Default::default(),
            limit,
        }
    }
    pub(crate) fn used(&self, kind: BudgetKind) -> usize {
        self.used[kind.index()].load(Ordering::Acquire)
    }
}
pub(crate) struct TxnBudget {
    local: [AtomicUsize; 2],
    #[cfg(test)]
    lock_peak: AtomicUsize,
    #[cfg(test)]
    workspace_peak: AtomicUsize,
    instance: Arc<InstanceBudget>,
    limit: usize,
}
pub(crate) struct Charge {
    budget: Arc<TxnBudget>,
    kind: BudgetKind,
    bytes: usize,
}
impl TxnBudget {
    pub(crate) fn new(instance: Arc<InstanceBudget>, limit: usize) -> Arc<Self> {
        Arc::new(Self {
            local: Default::default(),
            #[cfg(test)]
            lock_peak: AtomicUsize::new(0),
            #[cfg(test)]
            workspace_peak: AtomicUsize::new(0),
            instance,
            limit,
        })
    }
    pub(crate) fn reserve(self: &Arc<Self>, kind: BudgetKind, bytes: usize) -> io::Result<Charge> {
        if bytes == 0 {
            return Ok(Charge {
                budget: self.clone(),
                kind,
                bytes: 0,
            });
        }
        let index = kind.index();
        self.local[index]
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                n.checked_add(bytes).filter(|n| *n <= self.limit)
            })
            .map_err(|_| budget_error())?;
        if self.instance.used[index]
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                n.checked_add(bytes).filter(|n| *n <= self.instance.limit)
            })
            .is_err()
        {
            self.local[index].fetch_sub(bytes, Ordering::AcqRel);
            return Err(budget_error());
        }
        #[cfg(test)]
        if matches!(kind, BudgetKind::Locks) {
            self.lock_peak
                .fetch_max(self.used_kind(kind), Ordering::Relaxed);
        }
        #[cfg(test)]
        if matches!(kind, BudgetKind::Workspace) {
            self.workspace_peak
                .fetch_max(self.used_kind(kind), Ordering::Relaxed);
        }
        Ok(Charge {
            budget: self.clone(),
            kind,
            bytes,
        })
    }
    #[cfg(test)]
    pub(crate) fn lock_peak(&self) -> usize {
        self.lock_peak.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    pub(crate) fn workspace_peak(&self) -> usize {
        self.workspace_peak.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    pub(crate) fn reset_workspace_peak(&self) {
        self.workspace_peak
            .store(self.used_kind(BudgetKind::Workspace), Ordering::Relaxed);
    }

    #[cfg(test)]
    fn used(&self) -> usize {
        self.local[0].load(Ordering::Acquire)
    }
    #[cfg(test)]
    pub(crate) fn used_kind(&self, kind: BudgetKind) -> usize {
        self.local[kind.index()].load(Ordering::Acquire)
    }
}
impl Charge {
    pub(crate) fn encode_json(
        &mut self,
        value: &impl serde::Serialize,
        initial: usize,
    ) -> crate::types::Result<Vec<u8>> {
        use crate::types::storage;
        struct Output<'a> {
            bytes: Vec<u8>,
            capacity: &'a mut Charge,
            failure: Option<std::io::Error>,
        }
        impl std::io::Write for Output<'_> {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                let needed = self.bytes.len().saturating_add(buf.len());
                if let Err(error) = self.capacity.reserve_vec(&mut self.bytes, needed) {
                    self.failure = Some(error);
                    return Err(std::io::Error::other("JSON output allocation failed"));
                }
                self.bytes.extend_from_slice(buf);
                Ok(buf.len())
            }

            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let mut output = Output {
            bytes: Vec::new(),
            capacity: self,
            failure: None,
        };
        output
            .capacity
            .reserve_vec(&mut output.bytes, initial)
            .map_err(storage)?;
        let result = serde_json::to_writer(&mut output, value);
        if let Some(error) = output.failure {
            return Err(storage(error));
        }
        result.map_err(storage)?;
        Ok(output.bytes)
    }

    pub(crate) fn reserve(&self, bytes: usize) -> io::Result<Self> {
        self.budget.reserve(self.kind, bytes)
    }

    pub(crate) fn grow(&mut self, bytes: usize) -> io::Result<()> {
        if bytes != 0 {
            let mut added = self.reserve(bytes)?;
            self.bytes += added.bytes;
            added.bytes = 0;
        }
        Ok(())
    }

    pub(crate) fn release(&mut self, bytes: usize) {
        self.bytes -= bytes;
        self.budget.local[self.kind.index()].fetch_sub(bytes, Ordering::AcqRel);
        self.budget.instance.used[self.kind.index()].fetch_sub(bytes, Ordering::AcqRel);
    }

    /// Replace the old live buffer with the output covered by scratch space.
    pub(crate) fn replace(&mut self, old: usize, new: usize, mut scratch: Self) -> io::Result<()> {
        if new > old {
            let growth = new - old;
            let from_scratch = growth.min(scratch.bytes);
            self.grow(growth - from_scratch)?;
            scratch.bytes -= from_scratch;
            self.bytes += from_scratch;
        } else if old > new {
            self.release(old - new);
        }
        Ok(())
    }

    /// Charge the backing allocation, including the old buffer until growth completes.
    pub(crate) fn reserve_vec<T>(&mut self, vec: &mut Vec<T>, needed: usize) -> io::Result<()> {
        let old = vec.capacity();
        if needed <= old {
            return Ok(());
        }
        let size = std::mem::size_of::<T>();
        let capacity = needed.max(old.saturating_mul(2)).max(4);
        self.grow(capacity.checked_mul(size).ok_or_else(budget_error)?)?;
        vec.try_reserve_exact(capacity - vec.len())
            .map_err(io::Error::other)?;
        self.release(old * size);
        debug_assert_eq!(vec.capacity(), capacity);
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn workspace_usage(&self) -> (usize, usize) {
        (
            self.budget.used_kind(self.kind),
            self.budget.workspace_peak(),
        )
    }
}

impl Drop for Charge {
    fn drop(&mut self) {
        if self.bytes != 0 {
            self.release(self.bytes);
        }
    }
}
fn budget_error() -> io::Error {
    io::Error::other(crate::types::GenerationBudgetExceeded(
        "SQL transaction workspace limit exceeded",
    ))
}
pub(crate) struct ChargedBytes {
    bytes: Box<[u8]>,
    _charge: Charge,
}
impl ChargedBytes {
    pub(crate) fn bytes(&self) -> &[u8] {
        &self.bytes
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct ColumnKey {
    pub(crate) tenant: u64,
    pub(crate) table: u64,
    pub(crate) primary_index: u64,
    pub(crate) sort_key: Box<[u8]>,
}
#[derive(Clone, Copy, Debug)]
pub(crate) struct Origin {
    pub(crate) row_id: u64,
    pub(crate) begin_seq: u64,
}
#[derive(Clone)]
pub(crate) struct ColumnDelta {
    pub(crate) origin: Option<Origin>,
    pub(crate) current: Option<ColumnValue>,
}
#[derive(Clone)]
pub(crate) enum ColumnValue {
    KeepIdentity(Payload),
    Insert(Payload),
}
#[derive(Clone)]
pub(crate) struct RelationBinding {
    pub(crate) table_id: u64,
    pub(crate) column_primary_index: Option<u64>,
}
struct Entry<T> {
    value: T,
    _charge: Charge,
}
enum Undo {
    // The charge is held so its destructor releases the reservation.
    Kv {
        key: SqlKey,
        old: Option<Entry<Option<Payload>>>,
        _charge: Charge,
    },
    Column {
        key: ColumnKey,
        old: Option<Entry<ColumnDelta>>,
        _charge: Charge,
    },
    NewBinding {
        tenant: u64,
        name: String,
        _charge: Charge,
    },
}
#[derive(Default)]
pub(crate) struct SqlWriteState {
    kv: BTreeMap<SqlKey, Entry<Option<Payload>>>,
    columns: BTreeMap<ColumnKey, Entry<ColumnDelta>>,
    by_id: BTreeMap<(u64, u64, u64), ColumnKey>,
    bindings: BTreeMap<(u64, String), Entry<RelationBinding>>,
    undo: Vec<Undo>,
}
impl SqlWriteState {
    pub(crate) fn kv(&self) -> impl Iterator<Item = (&[u8], Option<&ChargedBytes>)> {
        self.kv
            .iter()
            .map(|(key, entry)| (key.as_ref(), entry.value.as_deref()))
    }

    pub(crate) fn columns(&self) -> impl ExactSizeIterator<Item = (&ColumnKey, &ColumnDelta)> {
        self.columns.iter().map(|(key, entry)| (key, &entry.value))
    }

    pub(crate) fn bindings(&self) -> impl Iterator<Item = (u64, &str, &RelationBinding)> {
        self.bindings
            .iter()
            .map(|((tenant, name), entry)| (*tenant, name.as_str(), &entry.value))
    }
}

pub(crate) struct SqlWrites {
    state: crate::lock_order::OrderedMutex<SqlWriteState>,
    budget: Arc<TxnBudget>,
}
impl Default for SqlWrites {
    fn default() -> Self {
        Self::new(TxnBudget::new(Arc::new(InstanceBudget::default()), LIMIT))
    }
}
impl SqlWrites {
    pub(crate) fn budget(&self) -> Arc<TxnBudget> {
        self.budget.clone()
    }
    pub(crate) fn for_instance(instance: Arc<InstanceBudget>) -> Self {
        Self::new(TxnBudget::new(instance, LIMIT))
    }
    pub(crate) fn new(budget: Arc<TxnBudget>) -> Self {
        Self {
            state: crate::lock_order::OrderedMutex::new(
                crate::lock_order::LockLevel::SqlWritesState,
                SqlWriteState::default(),
            ),
            budget,
        }
    }
    pub(crate) fn charge(&self, bytes: usize) -> io::Result<Charge> {
        self.budget.reserve(BudgetKind::Workspace, bytes)
    }
    pub(crate) fn payload(&self, bytes: &[u8]) -> io::Result<Payload> {
        let charge = self.charge(
            bytes
                .len()
                .checked_add(std::mem::size_of::<ChargedBytes>())
                .ok_or_else(budget_error)?,
        )?;
        Ok(Arc::new(ChargedBytes {
            bytes: bytes.into(),
            _charge: charge,
        }))
    }
    pub(crate) fn put_kv(&self, key: SqlKey, value: Option<Payload>) -> io::Result<()> {
        let size = key.len().checked_add(128).ok_or_else(budget_error)?;
        let entry = self.charge(size)?;
        let undo = self.charge(
            size.checked_add(2 * std::mem::size_of::<Undo>())
                .ok_or_else(budget_error)?,
        )?;
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let old = state.kv.insert(
            key.clone(),
            Entry {
                value,
                _charge: entry,
            },
        );
        state.undo.push(Undo::Kv {
            key,
            old,
            _charge: undo,
        });
        Ok(())
    }
    pub(crate) fn get_kv(&self, key: &[u8]) -> Option<Option<Payload>> {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .kv
            .get(key)
            .map(|v| v.value.clone())
    }
    pub(crate) fn next_kv(
        &self,
        low: &[u8],
        high: &[u8],
        reverse: bool,
    ) -> Option<(SqlKey, Option<Payload>)> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut range = state
            .kv
            .range::<[u8], _>((Bound::Included(low), Bound::Excluded(high)));
        (if reverse {
            range.next_back()
        } else {
            range.next()
        })
        .map(|(k, v)| (k.clone(), v.value.clone()))
    }
    pub(crate) fn put_column(&self, key: ColumnKey, delta: Option<ColumnDelta>) -> io::Result<()> {
        let size = key
            .sort_key
            .len()
            .checked_mul(2)
            .and_then(|n| n.checked_add(256))
            .ok_or_else(budget_error)?;
        let entry = if delta.is_some() {
            Some(self.charge(size)?)
        } else {
            None
        };
        let undo = self.charge(
            size.checked_add(2 * std::mem::size_of::<Undo>())
                .ok_or_else(budget_error)?,
        )?;
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(origin) = delta.as_ref().and_then(|d| d.origin) {
            let id = (key.tenant, key.table, origin.row_id);
            if state
                .by_id
                .get(&id)
                .is_some_and(|existing| existing != &key)
            {
                return Err(io::Error::other("column origin belongs to another key"));
            }
        }
        let old = state.columns.remove(&key);
        if let Some(origin) = old.as_ref().and_then(|v| v.value.origin) {
            state.by_id.remove(&(key.tenant, key.table, origin.row_id));
        }
        if let Some(delta) = delta {
            if let Some(origin) = delta.origin {
                state
                    .by_id
                    .insert((key.tenant, key.table, origin.row_id), key.clone());
            }
            state.columns.insert(
                key.clone(),
                Entry {
                    value: delta,
                    _charge: entry.unwrap(),
                },
            );
        }
        state.undo.push(Undo::Column {
            key,
            old,
            _charge: undo,
        });
        Ok(())
    }
    pub(crate) fn get_column(&self, key: &ColumnKey) -> Option<ColumnDelta> {
        self.state
            .lock()
            .unwrap()
            .columns
            .get(key)
            .map(|v| v.value.clone())
    }
    pub(crate) fn column_by_id(
        &self,
        tenant: u64,
        table: u64,
        id: u64,
    ) -> Option<(ColumnKey, ColumnDelta)> {
        let s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let k = s.by_id.get(&(tenant, table, id))?;
        Some((k.clone(), s.columns.get(k)?.value.clone()))
    }
    pub(crate) fn record_binding(
        &self,
        tenant: u64,
        name: String,
        binding: RelationBinding,
    ) -> io::Result<()> {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if s.bindings.contains_key(&(tenant, name.clone())) {
            return Ok(());
        }
        let size = name.len().checked_add(192).ok_or_else(budget_error)?;
        let entry = self.charge(size)?;
        let undo = self.charge(
            size.checked_add(2 * std::mem::size_of::<Undo>())
                .ok_or_else(budget_error)?,
        )?;
        s.bindings.insert(
            (tenant, name.clone()),
            Entry {
                value: binding,
                _charge: entry,
            },
        );
        s.undo.push(Undo::NewBinding {
            tenant,
            name,
            _charge: undo,
        });
        Ok(())
    }
    /// Copy the live column map without reserving more workspace. A full
    /// transaction still has to answer `SELECT` after the next write is refused.
    pub(crate) fn column_entries(&self) -> Vec<(ColumnKey, ColumnDelta)> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state
            .columns
            .iter()
            .map(|(key, entry)| (key.clone(), entry.value.clone()))
            .collect()
    }
    pub(crate) fn checkpoint(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .undo
            .len()
    }
    pub(crate) fn rollback_to(&self, checkpoint: usize) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        assert!(checkpoint <= s.undo.len());
        while s.undo.len() > checkpoint {
            match s.undo.pop().unwrap() {
                Undo::Kv { key: k, old, .. } => {
                    s.kv.remove(&k);
                    if let Some(v) = old {
                        s.kv.insert(k, v);
                    }
                }
                Undo::Column { key: k, old, .. } => {
                    if let Some(v) = s.columns.remove(&k)
                        && let Some(o) = v.value.origin
                    {
                        s.by_id.remove(&(k.tenant, k.table, o.row_id));
                    }
                    if let Some(v) = old {
                        if let Some(o) = v.value.origin {
                            s.by_id.insert((k.tenant, k.table, o.row_id), k.clone());
                        }
                        s.columns.insert(k, v);
                    }
                }
                Undo::NewBinding {
                    tenant: t, name: n, ..
                } => {
                    s.bindings.remove(&(t, n));
                }
            }
        }
        s.undo.shrink_to_fit();
    }
    pub(crate) fn discard_undo_prefix(&self, count: usize) {
        if count != 0 {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            state.undo.drain(..count);
            // Refunded undo records no longer cover an oversized backing buffer.
            if state.undo.capacity() > state.undo.len().saturating_mul(2) {
                state.undo.shrink_to_fit();
            }
        }
    }
    pub(crate) fn discard_undo(&self) {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).undo = Vec::new();
    }
    pub(crate) fn is_empty(&self) -> bool {
        let s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.kv.is_empty() && s.columns.is_empty()
    }
    #[cfg(test)]
    #[allow(clippy::type_complexity)]
    pub(crate) fn snapshot_state(
        &self,
    ) -> io::Result<(
        Vec<(SqlKey, Option<Payload>)>,
        Vec<(ColumnKey, ColumnDelta)>,
        Vec<((u64, String), RelationBinding)>,
        Charge,
    )> {
        let s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let size =
            s.kv.keys()
                .map(|key| key.len())
                .chain(s.columns.keys().map(|key| key.sort_key.len()))
                .chain(s.bindings.keys().map(|(_, name)| name.len()))
                .try_fold(0usize, |total, size| {
                    total.checked_add(size)?.checked_add(128)
                })
                .ok_or_else(budget_error)?;
        let charge = self.charge(size)?;
        Ok((
            s.kv.iter()
                .map(|(k, v)| (k.clone(), v.value.clone()))
                .collect(),
            s.columns
                .iter()
                .map(|(k, v)| (k.clone(), v.value.clone()))
                .collect(),
            s.bindings
                .iter()
                .map(|(k, v)| (k.clone(), v.value.clone()))
                .collect(),
            charge,
        ))
    }

    pub(crate) fn read_state(&self) -> crate::lock_order::OrderedMutexGuard<'_, SqlWriteState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_reservation_failure_preserves_writes_and_refunds() {
        let instance = Arc::new(InstanceBudget::with_limit(2048));
        let writes = SqlWrites::for_instance(instance.clone());
        let payload = writes.payload(b"value").unwrap();
        writes
            .put_kv(b"key".as_slice().into(), Some(payload))
            .unwrap();
        let before = instance.used(BudgetKind::Workspace);
        let other = TxnBudget::new(instance.clone(), LIMIT);
        let blocker = other.reserve(BudgetKind::Workspace, 2048 - before).unwrap();
        assert!(writes.snapshot_state().is_err());
        assert_eq!(instance.used(BudgetKind::Workspace), 2048);
        assert_eq!(writes.get_kv(b"key").unwrap().unwrap().bytes(), b"value");
        drop(blocker);
        let (kv, _, _, charge) = writes.snapshot_state().unwrap();
        assert_eq!(kv[0].1.as_ref().unwrap().bytes(), b"value");
        assert!(instance.used(BudgetKind::Workspace) > before);
        drop(kv);
        drop(charge);
        assert_eq!(instance.used(BudgetKind::Workspace), before);
        drop(writes);
        assert_eq!(instance.used(BudgetKind::Workspace), 0);
    }
    #[test]
    fn borrowed_state_reads_writes_at_full_workspace_budget() {
        let instance = Arc::new(InstanceBudget::with_limit(2048));
        let writes = SqlWrites::for_instance(instance.clone());
        let payload = writes.payload(b"value").unwrap();
        writes
            .put_kv(b"key".as_slice().into(), Some(payload))
            .unwrap();
        let other = TxnBudget::new(instance.clone(), LIMIT);
        let blocker = other
            .reserve(
                BudgetKind::Workspace,
                2048 - instance.used(BudgetKind::Workspace),
            )
            .unwrap();
        {
            let state = writes.read_state();
            let (key, value) = state.kv().next().unwrap();
            assert_eq!(key, b"key");
            assert_eq!(value.unwrap().bytes(), b"value");
            assert_eq!(instance.used(BudgetKind::Workspace), 2048);
        }
        drop(blocker);
        drop(writes);
        assert_eq!(instance.used(BudgetKind::Workspace), 0);
    }
    #[test]
    fn instance_limit_is_shared_and_failed_reservations_are_refunded() {
        let instance = Arc::new(InstanceBudget {
            used: Default::default(),
            limit: 10,
        });
        let first = TxnBudget::new(instance.clone(), 10);
        let second = TxnBudget::new(instance.clone(), 10);
        let charge = first.reserve(BudgetKind::Workspace, 7).ok().unwrap();
        assert!(second.reserve(BudgetKind::Workspace, 4).is_err());
        assert_eq!(second.used(), 0);
        assert_eq!(instance.used[0].load(Ordering::Acquire), 7);
        let other_kind = second.reserve(BudgetKind::Locks, 10).ok().unwrap();
        drop(charge);
        drop(other_kind);
        assert_eq!(instance.used[0].load(Ordering::Acquire), 0);
        assert_eq!(instance.used[1].load(Ordering::Acquire), 0);
        assert_eq!(first.used(), 0);
        assert_eq!(second.used(), 0);
    }
    #[test]
    fn undo_restores_indexes_and_releases_charges() -> io::Result<()> {
        let budget = TxnBudget::new(Arc::new(InstanceBudget::default()), 8192);
        let writes = SqlWrites::new(budget.clone());
        let key = ColumnKey {
            tenant: 1,
            table: 2,
            primary_index: 3,
            sort_key: b"pk".as_slice().into(),
        };
        let start = writes.checkpoint();
        writes.put_kv(b"k".as_slice().into(), Some(writes.payload(b"first")?))?;
        writes.put_column(
            key.clone(),
            Some(ColumnDelta {
                origin: Some(Origin {
                    row_id: 4,
                    begin_seq: 5,
                }),
                current: Some(ColumnValue::Insert(writes.payload(b"row")?)),
            }),
        )?;
        writes.record_binding(
            1,
            "t".into(),
            RelationBinding {
                table_id: 2,
                column_primary_index: Some(3),
            },
        )?;
        assert!(writes.column_by_id(1, 2, 4).is_some());
        let point = writes.checkpoint();
        let before = budget.used();
        writes.put_kv(b"k".as_slice().into(), None)?;
        writes.put_column(
            key.clone(),
            Some(ColumnDelta {
                origin: Some(Origin {
                    row_id: 6,
                    begin_seq: 7,
                }),
                current: None,
            }),
        )?;
        assert!(writes.column_by_id(1, 2, 4).is_none());
        assert!(writes.column_by_id(1, 2, 6).is_some());
        writes.rollback_to(point);
        assert_eq!(writes.get_kv(b"k").unwrap().unwrap().bytes(), b"first");
        assert!(writes.column_by_id(1, 2, 4).is_some());
        assert!(writes.column_by_id(1, 2, 6).is_none());
        assert_eq!(budget.used(), before);
        writes.rollback_to(start);
        assert!(writes.is_empty());
        assert_eq!(budget.used(), 0);
        writes.put_kv(b"k".as_slice().into(), None)?;
        let charged = budget.used();
        writes.discard_undo();
        assert!(budget.used() < charged);
        drop(writes);
        assert_eq!(budget.used(), 0);
        Ok(())
    }
    #[test]
    fn budget_maps_to_nonfatal_mysql_resource_error() {
        let budget = TxnBudget::new(Arc::new(InstanceBudget::default()), 1);
        let writes = SqlWrites::new(budget.clone());
        let err = writes.put_kv(b"k".as_slice().into(), None).err().unwrap();
        let mapped = crate::types::storage(err);
        assert_eq!(
            (mapped.code, mapped.state, mapped.fatal),
            (1037, "HY001", false)
        );
        assert_eq!(budget.used(), 0);
        let charge = budget.reserve(BudgetKind::Workspace, 1).ok().unwrap();
        assert!(budget.reserve(BudgetKind::Workspace, 1).is_err());
        drop(charge);
        assert_eq!(budget.used(), 0);
    }
}
