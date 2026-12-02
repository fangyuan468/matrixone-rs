//! Transaction-local SQL changes. No native transaction is held by this module.
#![allow(dead_code)]
use std::{
    collections::BTreeMap,
    io,
    ops::Bound,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

pub(crate) type SqlKey = Box<[u8]>;
pub(crate) type Payload = Arc<ChargedBytes>;
const LIMIT: usize = 32 * 1024 * 1024;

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
#[derive(Default)]
pub(crate) struct InstanceBudget {
    used: [AtomicUsize; 2],
}
pub(crate) struct TxnBudget {
    local: [AtomicUsize; 2],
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
            instance,
            limit,
        })
    }
    pub(crate) fn reserve(self: &Arc<Self>, kind: BudgetKind, bytes: usize) -> io::Result<Charge> {
        let index = kind.index();
        self.local[index]
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                n.checked_add(bytes).filter(|n| *n <= self.limit)
            })
            .map_err(|_| budget_error())?;
        if self.instance.used[index]
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                n.checked_add(bytes)
            })
            .is_err()
        {
            self.local[index].fetch_sub(bytes, Ordering::AcqRel);
            return Err(budget_error());
        }
        Ok(Charge {
            budget: self.clone(),
            kind,
            bytes,
        })
    }
    fn used(&self) -> usize {
        self.local[0].load(Ordering::Acquire)
    }
}
impl Drop for Charge {
    fn drop(&mut self) {
        self.budget.local[self.kind.index()].fetch_sub(self.bytes, Ordering::AcqRel);
        self.budget.instance.used[self.kind.index()].fetch_sub(self.bytes, Ordering::AcqRel);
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
    Kv(SqlKey, Option<Entry<Option<Payload>>>, Charge),
    Column(ColumnKey, Option<Entry<ColumnDelta>>, Charge),
    NewBinding(u64, String, Charge),
}
#[derive(Default)]
pub(crate) struct SqlWriteState {
    kv: BTreeMap<SqlKey, Entry<Option<Payload>>>,
    columns: BTreeMap<ColumnKey, Entry<ColumnDelta>>,
    by_id: BTreeMap<(u64, u64, u64), ColumnKey>,
    bindings: BTreeMap<(u64, String), Entry<RelationBinding>>,
    undo: Vec<Undo>,
}
pub(crate) struct SqlWrites {
    state: Mutex<SqlWriteState>,
    budget: Arc<TxnBudget>,
}
impl Default for SqlWrites {
    fn default() -> Self {
        Self::new(TxnBudget::new(Arc::new(InstanceBudget::default()), LIMIT))
    }
}
impl SqlWrites {
    pub(crate) fn new(budget: Arc<TxnBudget>) -> Self {
        Self {
            state: Mutex::new(SqlWriteState::default()),
            budget,
        }
    }
    fn charge(&self, bytes: usize) -> io::Result<Charge> {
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
        let mut state = self.state.lock().unwrap();
        let old = state.kv.insert(
            key.clone(),
            Entry {
                value,
                _charge: entry,
            },
        );
        state.undo.push(Undo::Kv(key, old, undo));
        Ok(())
    }
    pub(crate) fn get_kv(&self, key: &[u8]) -> Option<Option<Payload>> {
        self.state
            .lock()
            .unwrap()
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
        let state = self.state.lock().unwrap();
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
        let mut state = self.state.lock().unwrap();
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
        state.undo.push(Undo::Column(key, old, undo));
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
        let s = self.state.lock().unwrap();
        let k = s.by_id.get(&(tenant, table, id))?;
        Some((k.clone(), s.columns.get(k)?.value.clone()))
    }
    pub(crate) fn record_binding(
        &self,
        tenant: u64,
        name: String,
        binding: RelationBinding,
    ) -> io::Result<()> {
        let mut s = self.state.lock().unwrap();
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
        s.undo.push(Undo::NewBinding(tenant, name, undo));
        Ok(())
    }
    pub(crate) fn checkpoint(&self) -> usize {
        self.state.lock().unwrap().undo.len()
    }
    pub(crate) fn rollback_to(&self, checkpoint: usize) {
        let mut s = self.state.lock().unwrap();
        assert!(checkpoint <= s.undo.len());
        while s.undo.len() > checkpoint {
            match s.undo.pop().unwrap() {
                Undo::Kv(k, old, _) => {
                    s.kv.remove(&k);
                    if let Some(v) = old {
                        s.kv.insert(k, v);
                    }
                }
                Undo::Column(k, old, _) => {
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
                Undo::NewBinding(t, n, _) => {
                    s.bindings.remove(&(t, n));
                }
            }
        }
        s.undo.shrink_to_fit();
    }
    pub(crate) fn discard_undo_prefix(&self, count: usize) {
        self.state.lock().unwrap().undo.drain(..count);
    }
    pub(crate) fn discard_undo(&self) {
        self.state.lock().unwrap().undo = Vec::new();
    }
    pub(crate) fn is_empty(&self) -> bool {
        let s = self.state.lock().unwrap();
        s.kv.is_empty() && s.columns.is_empty()
    }
    #[allow(clippy::type_complexity)]
    pub(crate) fn snapshot_state(
        &self,
    ) -> (
        Vec<(SqlKey, Option<Payload>)>,
        Vec<(ColumnKey, ColumnDelta)>,
        Vec<((u64, String), RelationBinding)>,
    ) {
        let s = self.state.lock().unwrap();
        (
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
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
