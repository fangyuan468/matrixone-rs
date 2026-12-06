//! Ownership and accounting for existing batch column allocations.
use super::*;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

#[derive(Clone)]
pub(crate) struct Budget {
    limit: usize,
    used: Arc<AtomicUsize>,
    peak: Arc<AtomicUsize>,
    parent: Option<Arc<Budget>>,
}
impl Budget {
    pub(crate) fn new(limit: usize) -> Self {
        Self {
            limit,
            used: Arc::new(AtomicUsize::new(0)),
            peak: Arc::new(AtomicUsize::new(0)),
            parent: None,
        }
    }
    pub(crate) fn with_parent(limit: usize, parent: &Budget) -> Self {
        Self {
            limit,
            used: Arc::new(AtomicUsize::new(0)),
            peak: Arc::new(AtomicUsize::new(0)),
            parent: Some(Arc::new(parent.clone())),
        }
    }
    pub(crate) fn used(&self) -> usize {
        self.used.load(Ordering::SeqCst)
    }
    pub(crate) fn peak(&self) -> usize {
        self.peak.load(Ordering::SeqCst)
    }
    pub(crate) fn available(&self) -> usize {
        let local = self.limit.saturating_sub(self.used());
        match &self.parent {
            Some(parent) => local.min(parent.available()),
            None => local,
        }
    }
    /// A point-in-time bound; callers must still reserve before allocating.
    #[cfg(test)]
    pub(crate) fn remaining(&self) -> usize {
        self.limit.saturating_sub(self.used())
    }
    pub(crate) fn same_as(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.used, &other.used)
    }
    pub(crate) fn reserve(&self, bytes: usize) -> Result<Reservation> {
        let parent = self
            .parent
            .as_ref()
            .map(|parent| parent.reserve(bytes))
            .transpose()?
            .map(Box::new);
        let before = self
            .used
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| {
                n.checked_add(bytes).filter(|v| *v <= self.limit)
            })
            .map_err(|_| Error::resource("execution memory budget exceeded"))?;
        self.peak.fetch_max(before + bytes, Ordering::SeqCst);
        Ok(Reservation {
            budget: self.clone(),
            bytes,
            parent,
        })
    }
}
pub(crate) struct Reservation {
    budget: Budget,
    bytes: usize,
    parent: Option<Box<Reservation>>,
}
impl Reservation {
    pub(crate) fn bytes(&self) -> usize {
        self.bytes
    }
    pub(super) fn budget(&self) -> Budget {
        self.budget.clone()
    }
    pub(super) fn split(&mut self, bytes: usize) -> Result<Reservation> {
        if bytes > self.bytes {
            return Err(Error::resource("reservation split exceeds held bytes"));
        }
        let parent = self
            .parent
            .as_mut()
            .map(|ticket| ticket.split(bytes))
            .transpose()?
            .map(Box::new);
        self.bytes -= bytes;
        Ok(Reservation {
            budget: self.budget.clone(),
            bytes,
            parent,
        })
    }
    pub(crate) fn resize(&mut self, bytes: usize) -> Result<()> {
        if bytes > self.bytes {
            let extra = bytes - self.bytes;
            if let Some(parent) = &mut self.parent {
                parent.resize(bytes)?;
            }
            let previous = self
                .budget
                .used
                .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| {
                    n.checked_add(extra).filter(|v| *v <= self.budget.limit)
                });
            match previous {
                Ok(before) => {
                    self.budget.peak.fetch_max(before + extra, Ordering::SeqCst);
                }
                Err(_) => {
                    if let Some(parent) = &mut self.parent {
                        parent
                            .resize(self.bytes)
                            .expect("shrinking a reservation cannot fail");
                    }
                    return Err(Error::resource("execution memory budget exceeded"));
                }
            }
        } else {
            self.budget
                .used
                .fetch_sub(self.bytes - bytes, Ordering::SeqCst);
            if let Some(parent) = &mut self.parent {
                parent.resize(bytes)?;
            }
        }
        self.bytes = bytes;
        Ok(())
    }
}
impl Drop for Reservation {
    fn drop(&mut self) {
        self.budget.used.fetch_sub(self.bytes, Ordering::SeqCst);
    }
}

pub(super) struct Owner {
    pub(super) batch: DataBatch,
    pub(super) _ticket: Reservation,
}
pub(super) struct ChargedColumns {
    pub(super) columns: Vec<ChunkVector>,
    pub(super) ticket: Reservation,
}

#[derive(Clone)]
pub(crate) struct FlatLease {
    owner: Arc<Owner>,
    column: usize,
    start: usize,
    len: usize,
}
impl FlatLease {
    pub(super) fn same_owner(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.owner, &other.owner)
    }

    // These values describe the actual vectors owned by this lease, not the
    // surrounding query budget. Unsupported layouts are deliberately absent.
    pub(super) fn cte_allocation(&self) -> Option<(usize, usize, usize)> {
        fn payload<T>(data: &VectorData<T>) -> usize {
            data.values.len() * std::mem::size_of::<T>()
                + data.validity.as_ref().map_or(0, |bits| bits.len() * 8)
                + data.legacy_validity.get().map_or(0, |bits| bits.len())
        }
        let batch = &self.owner.batch;
        let mut bytes = 0usize;
        for column in &batch.columns {
            bytes += match column {
                Vector::Int(v) => payload(v),
                Vector::Decimal(DecimalColumn::Narrow(v, _)) => payload(v),
                Vector::Decimal(DecimalColumn::Fixed(v, _)) => payload(v),
                _ => return None,
            };
        }
        Some((bytes, batch.allocation_bytes(), self.owner._ticket.bytes()))
    }

    pub(super) fn cte_slot_width(&self) -> Option<usize> {
        match &self.owner.batch.columns[self.column] {
            Vector::Int(_) | Vector::Decimal(DecimalColumn::Narrow(_, _)) => Some(8),
            Vector::Decimal(DecimalColumn::Fixed(_, _)) => Some(16),
            _ => None,
        }
    }
    pub(crate) fn matches_cte_kind(&self, kind: &crate::types::Kind) -> bool {
        match (&self.owner.batch.columns[self.column], kind) {
            (
                Vector::Int(_),
                crate::types::Kind::Int
                | crate::types::Kind::Int32
                | crate::types::Kind::Int24
                | crate::types::Kind::Int16
                | crate::types::Kind::Int8,
            ) => true,
            (
                Vector::Decimal(super::DecimalColumn::Narrow(_, actual)),
                crate::types::Kind::Decimal(p, scale),
            ) => (1..=18).contains(p) && actual == scale,
            (
                Vector::Decimal(super::DecimalColumn::Fixed(_, actual)),
                crate::types::Kind::Decimal(p, scale),
            ) => (19..=38).contains(p) && actual == scale,
            _ => false,
        }
    }

    #[cfg(test)]
    pub(crate) fn belongs_to(&self, budget: &Budget) -> bool {
        self.owner._ticket.budget().same_as(budget)
    }
    pub(super) fn from_batch(mut owner: Owner) -> Result<ChargedColumns> {
        let batch = &owner.batch;
        if !batch.complete_columns()
            && batch
                .columns
                .iter()
                .any(|c| !matches!(c, Vector::Ignored) && c.len() != batch.rows)
        {
            return Err(bad("invalid batch column length"));
        }
        let len = batch.rows;
        let n = batch.columns.len();
        let slots = n
            .checked_mul(std::mem::size_of::<ChunkVector>())
            .ok_or_else(|| Error::resource("batch metadata budget overflow"))?;
        let retained = batch
            .allocation_bytes()
            .checked_add(std::mem::size_of::<Owner>() + 128)
            .and_then(|bytes| bytes.checked_add(slots))
            .ok_or_else(|| Error::resource("batch budget overflow"))?;
        owner._ticket.resize(retained)?;
        let ticket = owner._ticket.split(slots)?;
        let owner = Arc::new(owner);
        let columns = (0..n)
            .map(|column| {
                ChunkVector::Flat(Self {
                    owner: owner.clone(),
                    column,
                    start: 0,
                    len,
                })
            })
            .collect();
        Ok(ChargedColumns { columns, ticket })
    }
    pub(crate) fn len(&self) -> usize {
        self.len
    }
    #[cfg(test)]
    pub(crate) fn slice(&self, start: usize, len: usize) -> Result<Self> {
        if start.checked_add(len).is_none_or(|end| end > self.len) {
            return Err(bad("invalid lease slice"));
        }
        Ok(Self {
            owner: self.owner.clone(),
            column: self.column,
            start: self.start + start,
            len,
        })
    }
    pub(crate) fn value(&self, row: usize) -> Result<BatchValue<'_>> {
        if row >= self.len {
            return Err(bad("invalid lease row"));
        }
        self.owner.batch.columns[self.column].value(self.start + row)
    }
}

fn vec_bytes<T>(v: &Vec<T>) -> usize {
    v.capacity() * std::mem::size_of::<T>()
}
fn data_bytes<T>(v: &VectorData<T>, nested: impl Fn(&T) -> usize) -> usize {
    vec_bytes(&v.values)
        + v.values.iter().map(nested).sum::<usize>()
        + v.validity.as_ref().map_or(0, vec_bytes)
        + v.legacy_validity.get().map_or(0, vec_bytes)
}
fn string_bytes(v: &String) -> usize {
    v.capacity()
}
fn cell_bytes(v: &Cell) -> usize {
    match v {
        Cell::Decimal(s)
        | Cell::Date(s)
        | Cell::DateTime(s)
        | Cell::Timestamp(s)
        | Cell::Json(s)
        | Cell::Text(s) => s.capacity(),
        Cell::Binary(v) => vec_bytes(v),
        Cell::Vector(v) => vec_bytes(v),
        Cell::Vector64(v) => vec_bytes(v),
        _ => 0,
    }
}
impl DataBatch {
    /// Conservative bound for vector growth, null bitmaps, and DATE/DECIMAL
    /// fallback while old and new allocations coexist. Variable-width input
    /// payload is added before each push by the caller.
    pub(crate) fn scan_allocation_bound(
        schema: &Schema,
        selected: usize,
        rows: usize,
        payload: usize,
    ) -> Result<usize> {
        let slots = schema
            .fields
            .len()
            .checked_mul(
                std::mem::size_of::<Vector>()
                    + std::mem::size_of::<usize>()
                    + std::mem::size_of::<FlatLease>()
                    + std::mem::size_of::<ChunkVector>(),
            )
            .and_then(|n| n.checked_add(std::mem::size_of::<Owner>() + 128));
        let vectors = rows
            .max(4)
            .checked_mul(selected)
            .and_then(|n| n.checked_mul(8 * std::mem::size_of::<Cell>() + 128));
        slots
            .and_then(|n| n.checked_add(vectors?))
            .and_then(|n| n.checked_add(payload.checked_mul(8)?))
            .ok_or_else(|| Error::resource("batch budget overflow"))
    }

    fn allocation_bytes(&self) -> usize {
        vec_bytes(&self.columns)
            + vec_bytes(&self.saved_lengths)
            + self
                .columns
                .iter()
                .map(|c| match c {
                    Vector::Ignored => 0,
                    Vector::Int(v) | Vector::Time(v) => data_bytes(v, |_| 0),
                    Vector::UInt(v) => data_bytes(v, |_| 0),
                    Vector::Float(v) => data_bytes(v, |_| 0),
                    Vector::Decimal(v) => match v {
                        DecimalColumn::Narrow(v, _) => data_bytes(v, |_| 0),
                        DecimalColumn::Fixed(v, _) => data_bytes(v, |_| 0),
                        DecimalColumn::Legacy(v) => data_bytes(v, |v| match v {
                            DecimalValue::Wide(s) => s.capacity(),
                            _ => 0,
                        }),
                    },
                    Vector::Date(v) => match v {
                        DateColumn::Days(v) => data_bytes(v, |_| 0),
                        DateColumn::Legacy(v) => data_bytes(v, string_bytes),
                    },
                    Vector::DateTime(v) | Vector::Timestamp(v) => data_bytes(v, string_bytes),
                    Vector::Text(v) => {
                        vec_bytes(&v.views)
                            + vec_bytes(&v.arena)
                            + vec_bytes(&v.oversized)
                            + v.oversized.iter().map(string_bytes).sum::<usize>()
                            + v.validity.as_ref().map_or(0, vec_bytes)
                    }
                    Vector::Binary(v)
                    | Vector::Json(v)
                    | Vector::Float32(v)
                    | Vector::Vector64(v) => data_bytes(v, |v| v.0.as_ref().map_or(0, cell_bytes)),
                })
                .sum::<usize>()
    }
}

#[cfg(test)]
mod r2_tests {
    use super::*;

    #[test]
    fn w4_p1f_q6_lookahead_can_starve_earlier_work() {
        // Model a front block already holding 60 bytes and needing 40 more.
        // A later block can consume that headroom through a Budget clone,
        // turning the otherwise successful front reservation into error 1037.
        let parent = Budget::new(100);
        let query = Budget::with_parent(100, &parent);
        let front = query.reserve(60).unwrap();
        let front_scratch = query.reserve(40).unwrap();
        assert_eq!((query.used(), parent.used()), (100, 100));
        drop(front_scratch);

        let lookahead = query.clone().reserve(1).unwrap();
        assert_eq!(query.reserve(40).err().unwrap().code, 1037);
        assert_eq!((query.used(), parent.used()), (61, 61));
        drop(lookahead);
        let front_scratch = query.reserve(40).unwrap();
        drop((front_scratch, front));
        assert_eq!((query.used(), parent.used()), (0, 0));
    }

    #[test]
    fn w4_p1b3_shared_budget_reserve_resize_split_refund() {
        let global = Budget::new(100);
        let a = Budget::with_parent(80, &global);
        let b = Budget::with_parent(80, &global);
        let mut first = a.reserve(60).unwrap();
        let other = b.reserve(40).unwrap();
        assert_eq!(global.used(), 100);
        assert_eq!(a.reserve(1).err().unwrap().code, 1037);
        assert_eq!(first.resize(61).unwrap_err().code, 1037);
        assert_eq!((a.used(), global.used()), (60, 100));
        let split = first.split(20).unwrap();
        drop(other);
        first.resize(50).unwrap();
        assert_eq!((a.used(), global.used()), (70, 70));
        assert_eq!(first.resize(61).unwrap_err().code, 1037);
        assert_eq!((a.used(), global.used()), (70, 70));
        drop((first, split));
        assert_eq!((a.used(), b.used(), global.used()), (0, 0, 0));
        let independent = Budget::new(10);
        let reservation = independent.reserve(10).unwrap();
        assert_eq!(global.used(), 0);
        drop(reservation);
    }

    #[test]
    fn w4_p1c3_budget_peak_tracks_growth_refund_and_parent() {
        let parent = Budget::new(100);
        let child = Budget::with_parent(60, &parent);
        let mut ticket = child.reserve(25).unwrap();
        let clone = child.clone();
        ticket.resize(50).unwrap();
        ticket.resize(10).unwrap();
        assert_eq!((clone.used(), clone.peak(), parent.peak()), (10, 50, 50));
        assert_eq!(ticket.resize(61).unwrap_err().code, 1037);
        assert_eq!((child.used(), child.peak()), (10, 50));
        // The parent temporarily holds 61 bytes before the child rejects it.
        assert_eq!((parent.used(), parent.peak()), (10, 61));
        drop(ticket);
        assert_eq!((child.used(), parent.used()), (0, 0));
        assert_eq!((child.peak(), parent.peak()), (50, 61));
    }
}
