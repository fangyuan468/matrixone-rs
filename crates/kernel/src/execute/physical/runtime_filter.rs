use crate::lock_order::{LockLevel, OrderedMutex};
use crate::storage::column_engine_read::PruneOp;
use crate::types::{Cell, Kind};
use std::sync::Arc;

const RF_BLOOM_WORDS: usize = 32 * 1024;
const RF_BLOOM_MAX_ROWS: usize = 524_288;

#[derive(Clone)]
pub(in crate::execute) struct RuntimeTarget {
    pub(in crate::execute) scan_id: usize,
    pub(in crate::execute) column: usize,
    pub(in crate::execute) kind: Kind,
}

pub(in crate::execute) struct KeyRangeBloom {
    min_val: i128,
    max_val: i128,
    pub(super) is_empty: bool,
    bloom: Option<Vec<u64>>,
}

impl KeyRangeBloom {
    #[inline]
    fn mix(v: i128) -> u64 {
        let mut x = (v as u64) ^ ((v >> 64) as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        x ^ (x >> 31)
    }

    #[inline]
    pub(super) fn may_contain(&self, v: i128) -> bool {
        if self.is_empty || v < self.min_val || v > self.max_val {
            return false;
        }
        let Some(words) = &self.bloom else {
            return true;
        };
        let bit_mask = words.len() * 64 - 1;
        let h1 = Self::mix(v);
        let h2 = h1.rotate_left(23) ^ 0x517c_c1b7_2722_0a95;
        let p1 = (h1 as usize) & bit_mask;
        let p2 = (h2 as usize) & bit_mask;
        (words[p1 >> 6] & (1u64 << (p1 & 63))) != 0 && (words[p2 >> 6] & (1u64 << (p2 & 63))) != 0
    }

    pub(super) fn push_prune_ops(
        &self,
        col_idx: usize,
        kind: &Kind,
        out: &mut Vec<(usize, PruneOp)>,
    ) {
        if self.is_empty {
            return;
        }
        let to_cell = |v: i128| -> Option<Cell> {
            match kind {
                Kind::Uint64 => u64::try_from(v).ok().map(Cell::UInt),
                _ => i64::try_from(v).ok().map(Cell::Int),
            }
        };
        if self.min_val == self.max_val {
            if let Some(cell) = to_cell(self.min_val) {
                out.push((col_idx, PruneOp::Eq(cell)));
            }
        } else {
            if let Some(min_cell) = to_cell(self.min_val) {
                out.push((col_idx, PruneOp::Ge(min_cell)));
            }
            if let Some(max_cell) = to_cell(self.max_val) {
                out.push((col_idx, PruneOp::Le(max_cell)));
            }
        }
    }
}

pub(super) struct RuntimeFilterBuilder {
    min_val: i128,
    max_val: i128,
    count: usize,
    bloom: Option<Vec<u64>>,
}

impl RuntimeFilterBuilder {
    pub(super) fn new() -> Self {
        Self {
            min_val: i128::MAX,
            max_val: i128::MIN,
            count: 0,
            bloom: Some(vec![0u64; RF_BLOOM_WORDS]),
        }
    }

    #[inline]
    pub(super) fn insert(&mut self, v: i128) {
        self.min_val = self.min_val.min(v);
        self.max_val = self.max_val.max(v);
        self.count += 1;
        if let Some(words) = &mut self.bloom {
            if self.count > RF_BLOOM_MAX_ROWS {
                self.bloom = None;
                return;
            }
            let bit_mask = words.len() * 64 - 1;
            let h1 = KeyRangeBloom::mix(v);
            let h2 = h1.rotate_left(23) ^ 0x517c_c1b7_2722_0a95;
            let p1 = (h1 as usize) & bit_mask;
            let p2 = (h2 as usize) & bit_mask;
            words[p1 >> 6] |= 1u64 << (p1 & 63);
            words[p2 >> 6] |= 1u64 << (p2 & 63);
        }
    }

    pub(super) fn finish(self) -> Arc<KeyRangeBloom> {
        Arc::new(KeyRangeBloom {
            min_val: self.min_val,
            max_val: self.max_val,
            is_empty: self.count == 0,
            bloom: if self.count == 0 { None } else { self.bloom },
        })
    }
}

struct RuntimeFilterEntry {
    scan_id: usize,
    col: usize,
    kind: Kind,
    filter: Arc<KeyRangeBloom>,
}

pub(in crate::execute) struct RuntimeFilterTable {
    entries: OrderedMutex<Vec<RuntimeFilterEntry>>,
}

impl RuntimeFilterTable {
    pub(in crate::execute) fn new() -> Self {
        Self {
            entries: OrderedMutex::new(LockLevel::RuntimeFilters, Vec::new()),
        }
    }

    pub(super) fn publish(
        &self,
        scan_id: usize,
        col: usize,
        kind: Kind,
        filter: Arc<KeyRangeBloom>,
    ) {
        self.entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(RuntimeFilterEntry {
                scan_id,
                col,
                kind,
                filter,
            });
    }

    pub(super) fn filters_for(&self, scan_id: usize) -> Vec<(usize, Kind, Arc<KeyRangeBloom>)> {
        self.entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .filter(|entry| entry.scan_id == scan_id)
            .map(|entry| (entry.col, entry.kind.clone(), entry.filter.clone()))
            .collect()
    }
}
