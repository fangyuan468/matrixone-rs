//! Synthetic HNSW experiment: exact ground truth, tenant filters, reload and delete.
//! USearch's Rust binding uses C++; this does not implement a Rust vector engine.
use redb::{Database, ReadableDatabase, TableDefinition};
use serde_json::json;
use std::{error::Error, path::Path, time::Instant};
use usearch::{Index, IndexOptions, MetricKind, ScalarKind};

type Result<T> = std::result::Result<T, Box<dyn Error>>;
const N: usize = 10_000;
const D: usize = 128;
const K: usize = 10;
const QUERIES: usize = 40;

fn visibility_experiment(dir: &Path) -> Result<serde_json::Value> {
    // ANN version keys are candidates; a real metadata snapshot is authoritative.
    const VERSIONS: TableDefinition<u64, u64> = TableDefinition::new("visible_versions");
    let db = Database::create(dir.join("visibility.redb"))?;
    let index = Index::new(&IndexOptions {
        dimensions: 1,
        metric: MetricKind::L2sq,
        quantization: ScalarKind::F32,
        ..Default::default()
    })?;
    index.reserve(34)?;
    let tx = db.begin_write()?;
    {
        let mut table = tx.open_table(VERSIONS)?;
        for id in 0..32u64 {
            table.insert(id, id)?;
            index.add(id, &[id as f32])?;
        }
    }
    tx.commit()?;
    let old = db.begin_read()?;
    let old_table = old.open_table(VERSIONS)?;
    let writer = db.begin_write()?;
    {
        let mut table = writer.open_table(VERSIONS)?;
        table.insert(0, 32)?; // row 0 new vector version
        table.remove(1)?; // delete row 1, retain stale ANN entry
    }
    index.add(32, &[-1.0f32])?;
    let visible = |table: &redb::ReadOnlyTable<u64, u64>, key: u64| {
        table
            .get(key % 32)
            .expect("metadata lookup")
            .is_some_and(|v| v.value() == key)
    };
    assert_eq!(
        index
            .filtered_search(&[-1.0f32], 5, |key| visible(&old_table, key))?
            .keys,
        vec![0, 1, 2, 3, 4]
    );
    writer.commit()?;
    assert_eq!(
        index
            .filtered_search(&[-1.0f32], 5, |key| visible(&old_table, key))?
            .keys,
        vec![0, 1, 2, 3, 4]
    );
    let current = db.begin_read()?;
    let current_table = current.open_table(VERSIONS)?;
    assert_eq!(
        index
            .filtered_search(&[-1.0f32], 5, |key| visible(&current_table, key))?
            .keys,
        vec![32, 2, 3, 4, 5]
    );
    let aborted = db.begin_write()?;
    {
        aborted.open_table(VERSIONS)?.insert(1, 33)?;
    }
    index.add(33, &[-2.0f32])?;
    aborted.abort()?;
    assert_eq!(index.search(&[-2.0f32], 1)?.keys, vec![33]);
    assert_eq!(
        index
            .filtered_search(&[-2.0f32], 1, |key| visible(&current_table, key))?
            .keys,
        vec![32]
    );
    Ok(
        json!({"metadata_engine": "redb MVCC", "old_snapshot_after_update_delete": "passed",
        "new_snapshot_update_delete": "passed", "uncommitted_and_aborted_index_entries": "excluded",
        "scope": "small in-process composition with retained version keys; not a durable vector transaction engine or index recovery protocol"}),
    )
}

fn next(seed: &mut u64) -> f32 {
    *seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
    ((*seed >> 40) as f32 / (1u32 << 24) as f32) * 2.0 - 1.0
}

fn exact(data: &[Vec<f32>], q: &[f32], tenants: usize, tenant: usize) -> Vec<u64> {
    let mut matches: Vec<_> = data
        .iter()
        .enumerate()
        .filter(|(id, _)| id % tenants == tenant)
        .map(|(id, v)| {
            let distance: f64 = v
                .iter()
                .zip(q)
                .map(|(a, b)| (f64::from(*a) - f64::from(*b)).powi(2))
                .sum();
            (id as u64, distance)
        })
        .collect();
    matches.sort_unstable_by(|a, b| a.1.total_cmp(&b.1).then(a.0.cmp(&b.0)));
    matches.into_iter().take(K).map(|(id, _)| id).collect()
}

fn recall(found: &[u64], truth: &[u64]) -> f64 {
    found.iter().filter(|id| truth.contains(id)).count() as f64 / truth.len() as f64
}

fn percentile_us(times: &mut [u128], percentile: usize) -> f64 {
    times.sort_unstable();
    times[((times.len() - 1) * percentile) / 100] as f64 / 1000.0
}

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().collect();
    let dir = Path::new(args.get(1).ok_or("usage: vector-lab OUTPUT_DIR")?);
    std::fs::create_dir_all(dir)?;
    let mut seed = 468;
    let data: Vec<Vec<f32>> = (0..N)
        .map(|_| (0..D).map(|_| next(&mut seed)).collect())
        .collect();
    // Independent held-out queries, not existing dataset vectors.
    let queries: Vec<Vec<f32>> = (0..QUERIES)
        .map(|_| (0..D).map(|_| next(&mut seed)).collect())
        .collect();
    let mut reports = Vec::new();
    for expansion in [64, 256] {
        let options = IndexOptions {
            dimensions: D,
            metric: MetricKind::L2sq,
            quantization: ScalarKind::F32,
            connectivity: 16,
            expansion_add: 128,
            expansion_search: expansion,
            multi: false,
        };
        let index = Index::new(&options)?;
        index.reserve(N)?;
        let start = Instant::now();
        for (id, vector) in data.iter().enumerate() {
            index.add(id as u64, vector)?;
        }
        let build_ms = start.elapsed().as_millis();
        let mut cases = Vec::new();
        for tenants in [1, 10, 100] {
            let mut exact_times = Vec::new();
            let mut ann_times = Vec::new();
            let mut post_times = Vec::new();
            let mut recall_sum = 0.0;
            let mut post_recall_sum = 0.0;
            let mut minimum_results = K;
            let mut post_minimum = K;
            for (i, query) in queries.iter().enumerate() {
                let tenant = i % tenants;
                let start = Instant::now();
                let truth = exact(&data, query, tenants, tenant);
                exact_times.push(start.elapsed().as_nanos());
                assert_eq!(truth.len(), K);
                let start = Instant::now();
                let found =
                    index.filtered_search(query, K, |id| id as usize % tenants == tenant)?;
                ann_times.push(start.elapsed().as_nanos());
                assert!(
                    found
                        .keys
                        .iter()
                        .all(|id| *id < N as u64 && *id as usize % tenants == tenant)
                );
                minimum_results = minimum_results.min(found.keys.len());
                recall_sum += recall(&found.keys, &truth);
                let start = Instant::now();
                let global = index.search(query, K)?;
                let post: Vec<_> = global
                    .keys
                    .into_iter()
                    .filter(|id| *id as usize % tenants == tenant)
                    .collect();
                post_times.push(start.elapsed().as_nanos());
                post_minimum = post_minimum.min(post.len());
                post_recall_sum += recall(&post, &truth);
            }
            cases.push(
                json!({"tenants": tenants, "filter_selectivity": 1.0 / tenants as f64,
                "filtered_recall_at_10": recall_sum / QUERIES as f64,
                "recall_target": 0.95, "recall_target_met": recall_sum / QUERIES as f64 + 1e-9 >= 0.95,
                "postfilter_recall_at_10": post_recall_sum / QUERIES as f64,
                "filtered_min_results": minimum_results, "postfilter_min_results": post_minimum,
                "exact_p50_us": percentile_us(&mut exact_times, 50),
                "exact_p95_us": percentile_us(&mut exact_times, 95),
                "filtered_p50_us": percentile_us(&mut ann_times, 50),
                "filtered_p95_us": percentile_us(&mut ann_times, 95),
                "postfilter_p50_us": percentile_us(&mut post_times, 50)}),
            );
        }
        let before = index.search(&queries[0], K)?.keys;
        let path = dir.join(format!("index-{expansion}.usearch"));
        index.save(path.to_str().ok_or("non-UTF8 path")?)?;
        let loaded = Index::new(&options)?;
        loaded.load(path.to_str().unwrap())?;
        assert_eq!(loaded.search(&queries[0], K)?.keys, before);
        let removed = before[0];
        assert_eq!(loaded.remove(removed)?, 1);
        assert!(!loaded.search(&queries[0], K)?.keys.contains(&removed));
        loaded.add(removed, &queries[0])?;
        assert_eq!(loaded.search(&queries[0], 1)?.keys, vec![removed]);
        // Wrapper must reject mismatched dimensions rather than read out of bounds.
        assert!(loaded.search(&[0.0f32; 3], K).is_err());
        reports.push(json!({"expansion_search": expansion, "build_ms": build_ms,
            "index_memory_bytes": index.memory_usage(), "serialized_bytes": path.metadata()?.len(),
            "cases": cases, "reload": "passed", "delete_reinsert": "passed",
            "dimension_mismatch": "rejected"}));
    }
    println!(
        "{}",
        json!({"engine": "USearch 2.26.6 (Rust binding / C++)", "rows": N,
        "dimensions": D, "k": K, "held_out_queries": QUERIES, "seed": 468,
        "metric": "squared L2", "dtype": "f32", "connectivity": 16,
        "expansion_add": 128, "dataset": "uniform independent synthetic [-1,1], single-threaded",
        "metadata_visibility_experiment": visibility_experiment(dir)?,
        "transaction_visibility": "Partially confirmed: version predicates with redb snapshots; durable vector/index atomicity remains Unverified",
        "runs": reports})
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_filter_and_ground_truth() {
        let data: Vec<_> = (0..30).map(|i| vec![i as f32]).collect();
        assert_eq!(
            exact(&data, &[0.0], 2, 1),
            vec![1, 3, 5, 7, 9, 11, 13, 15, 17, 19]
        );
        assert_eq!(recall(&[1, 3], &[1, 3, 5, 7]), 0.5);
    }
}
