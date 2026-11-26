//! Helpers for reading a versioned column block.
//!
//! This module is not yet wired to the new column engine. A caller must obtain
//! the base rows and both overlay streams for the same block from the *same*
//! leased read view.
use crate::types::{Result, check_cancel, storage};
use std::sync::atomic::AtomicBool;

#[derive(Clone, Copy, Debug)]
pub(crate) struct BaseVersion {
    pub(crate) row_id: u64,
    pub(crate) begin_seq: u64,
}

/// A committed replacement or tombstone. Records are ordered by offset and
/// then descending commit sequence, as in the persistent coverage index.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Coverage {
    pub(crate) offset: u32,
    pub(crate) row_id: u64,
    pub(crate) begin_seq: u64,
}

/// A transaction's final effective replacement or deletion for a block row.
/// Rolled-back and superseded private writes must already have been removed by
/// the transaction owner. Records are ordered by offset, with no duplicates.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PrivateCoverage {
    pub(crate) offset: u32,
    pub(crate) row_id: u64,
}

fn corrupt(message: &'static str) -> crate::types::Error {
    storage(std::io::Error::other(message))
}

/// Remove invisible and covered base rows from an ascending selection vector.
///
/// This only suppresses base payloads: callers must independently evaluate the
/// visible committed and private replacement rows, even if this entire block
/// was pruned. Equal begin sequences denote the same relocated logical version,
/// not a replacement. The caller must choose exactly one physical location for
/// that version using the view's layout and version-location index.
///
/// `selected` is rewritten in place without allocating, so its memory and all
/// input buffers must be charged to the caller's query budget. The operation is
/// linear in the number of block rows and coverage records; it does not issue
/// per-row storage lookups. On any error the selection must be discarded.
pub(crate) fn retain_visible_base(
    base: &[BaseVersion],
    selected: &mut Vec<u32>,
    coverage: &[Coverage],
    private: &[PrivateCoverage],
    read_seq: u64,
    cancel: &AtomicBool,
) -> Result<()> {
    check_cancel(cancel)?;
    let mut previous = None;
    for &offset in selected.iter() {
        check_cancel(cancel)?;
        if offset as usize >= base.len() || previous.is_some_and(|last| last >= offset) {
            return Err(corrupt("invalid block selection order or offset"));
        }
        previous = Some(offset);
    }
    let mut last_committed: Option<(u32, u64)> = None;
    for entry in coverage {
        check_cancel(cancel)?;
        let row = base
            .get(entry.offset as usize)
            .ok_or_else(|| corrupt("coverage offset outside block"))?;
        if row.row_id != entry.row_id {
            return Err(corrupt("coverage row identity mismatch"));
        }
        if last_committed.is_some_and(|(offset, seq)| {
            entry.offset < offset || (entry.offset == offset && entry.begin_seq >= seq)
        }) {
            return Err(corrupt("invalid committed coverage order"));
        }
        last_committed = Some((entry.offset, entry.begin_seq));
    }
    let mut last_private = None;
    for entry in private {
        check_cancel(cancel)?;
        let row = base
            .get(entry.offset as usize)
            .ok_or_else(|| corrupt("private coverage offset outside block"))?;
        if row.row_id != entry.row_id {
            return Err(corrupt("private coverage row identity mismatch"));
        }
        if last_private.is_some_and(|offset| entry.offset <= offset) {
            return Err(corrupt("invalid private coverage order"));
        }
        last_private = Some(entry.offset);
    }
    let (mut committed_index, mut private_index, mut output) = (0, 0, 0);
    for input in 0..selected.len() {
        check_cancel(cancel)?;
        let offset = selected[input];
        while committed_index < coverage.len() && coverage[committed_index].offset < offset {
            check_cancel(cancel)?;
            committed_index += 1;
        }
        while private_index < private.len() && private[private_index].offset < offset {
            check_cancel(cancel)?;
            private_index += 1;
        }
        let row = base[offset as usize];
        let private_override = private
            .get(private_index)
            .is_some_and(|e| e.offset == offset);
        let mut covered = false;
        while let Some(entry) = coverage.get(committed_index).filter(|e| e.offset == offset) {
            check_cancel(cancel)?;
            if entry.begin_seq <= read_seq && entry.begin_seq > row.begin_seq {
                covered = true;
            }
            committed_index += 1;
        }
        if row.begin_seq <= read_seq && !private_override && !covered {
            selected[output] = offset;
            output += 1;
        }
    }
    selected.truncate(output);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshots_replacements_deletes_and_private_writes() {
        let cancel = AtomicBool::new(false);
        let base = [
            BaseVersion {
                row_id: 5,
                begin_seq: 8,
            },
            BaseVersion {
                row_id: 6,
                begin_seq: 8,
            },
            BaseVersion {
                row_id: 7,
                begin_seq: 10,
            },
        ];
        // Offset 0 is replaced at 9; offset 1 is deleted at 9. Both only
        // suppress the old base here; replacement payloads are read elsewhere.
        let coverage = [
            Coverage {
                offset: 0,
                row_id: 5,
                begin_seq: 9,
            },
            Coverage {
                offset: 0,
                row_id: 5,
                begin_seq: 8,
            },
            Coverage {
                offset: 1,
                row_id: 6,
                begin_seq: 9,
            },
        ];
        let mut old = vec![0, 1, 2];
        retain_visible_base(&base, &mut old, &coverage, &[], 8, &cancel).unwrap();
        assert_eq!(old, [0, 1]);
        let mut new = vec![0, 1, 2];
        retain_visible_base(&base, &mut new, &coverage, &[], 10, &cancel).unwrap();
        assert_eq!(new, [2]);
        let mut own = vec![0, 1, 2];
        retain_visible_base(
            &base,
            &mut own,
            &coverage,
            &[PrivateCoverage {
                offset: 1,
                row_id: 6,
            }],
            8,
            &cancel,
        )
        .unwrap();
        assert_eq!(own, [0]);
    }

    #[test]
    fn rejects_invalid_input_and_honors_cancellation() {
        let cancel = AtomicBool::new(false);
        let base = [BaseVersion {
            row_id: 5,
            begin_seq: 8,
        }];
        let mut selected = vec![0];
        assert!(
            retain_visible_base(
                &base,
                &mut selected,
                &[Coverage {
                    offset: 0,
                    row_id: 6,
                    begin_seq: 9
                }],
                &[],
                9,
                &cancel
            )
            .is_err()
        );
        let mut selected = vec![0, 0];
        assert!(retain_visible_base(&base, &mut selected, &[], &[], 9, &cancel).is_err());
        let mut selected = vec![0];
        cancel.store(true, std::sync::atomic::Ordering::Release);
        assert_eq!(
            retain_visible_base(&base, &mut selected, &[], &[], 9, &cancel)
                .unwrap_err()
                .code,
            1317
        );
    }

    #[test]
    fn sparse_selection_ignores_future_and_relocated_versions() {
        let cancel = AtomicBool::new(false);
        let base = [
            BaseVersion {
                row_id: 1,
                begin_seq: 3,
            },
            BaseVersion {
                row_id: 2,
                begin_seq: 5,
            },
            BaseVersion {
                row_id: 3,
                begin_seq: 7,
            },
        ];
        let coverage = [
            Coverage {
                offset: 0,
                row_id: 1,
                begin_seq: 10,
            },
            Coverage {
                offset: 0,
                row_id: 1,
                begin_seq: 3,
            },
            Coverage {
                offset: 1,
                row_id: 2,
                begin_seq: 6,
            },
            Coverage {
                offset: 2,
                row_id: 3,
                begin_seq: 8,
            },
            Coverage {
                offset: 2,
                row_id: 3,
                begin_seq: 7,
            },
        ];
        let mut selected = vec![0, 2];
        retain_visible_base(&base, &mut selected, &coverage, &[], 7, &cancel).unwrap();
        assert_eq!(selected, [0, 2]);
        let mut selected = vec![0, 2];
        retain_visible_base(&base, &mut selected, &coverage, &[], 8, &cancel).unwrap();
        assert_eq!(selected, [0]);
        let mut selected = vec![0, 2];
        retain_visible_base(&base, &mut selected, &coverage, &[], 10, &cancel).unwrap();
        assert!(selected.is_empty());
    }

    #[test]
    fn rejects_unordered_or_out_of_range_coverage() {
        let cancel = AtomicBool::new(false);
        let base = [BaseVersion {
            row_id: 5,
            begin_seq: 8,
        }];
        let mut selected = vec![0];
        let unordered = [
            Coverage {
                offset: 0,
                row_id: 5,
                begin_seq: 8,
            },
            Coverage {
                offset: 0,
                row_id: 5,
                begin_seq: 9,
            },
        ];
        assert!(retain_visible_base(&base, &mut selected, &unordered, &[], 9, &cancel).is_err());
        let private = [PrivateCoverage {
            offset: 1,
            row_id: 5,
        }];
        assert!(retain_visible_base(&base, &mut selected, &[], &private, 9, &cancel).is_err());
    }
}
