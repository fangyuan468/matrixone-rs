// Copyright 2022 Matrix Origin
//
// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
//     http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

//! Connected INNER JOIN ordering adapted from MatrixOne join_order.go and
//! stats.go (Apache-2.0). Physical build/probe choices remain with JOIN.

#[derive(Clone, Copy)]
pub(crate) struct Estimate {
    pub rows: u64,
    pub selectivity: f64,
}

pub(crate) fn and_selectivity(left: f64, right: f64) -> f64 {
    let low = left.min(right);
    let high = left.max(right);
    if low > 0.02 {
        high * low
    } else {
        low * high.powf(low).max(low.powf(high))
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Edge {
    pub left: usize,
    pub right: usize,
    /// Estimated join rows divided by the unfiltered Cartesian product.
    pub selectivity: f64,
}

/// Exact bitmask DP ceiling; larger join graphs seamlessly fall back to
/// deterministic greedy ordering so wide multi-table joins never overflow.
const DP_MAX_TABLES: usize = 12;

fn greedy_order(estimates: &[Estimate], edges: &[Edge]) -> Vec<usize> {
    let n = estimates.len();
    let rows = |index: usize| estimates[index].rows as f64 * estimates[index].selectivity;
    let mut connected = vec![false; n];
    for edge in edges {
        connected[edge.left] = true;
        connected[edge.right] = true;
    }
    let any_connected = connected.iter().any(|&c| c);
    let start = (0..n)
        .filter(|&i| !any_connected || connected[i])
        .min_by(|&a, &b| rows(a).total_cmp(&rows(b)).then_with(|| a.cmp(&b)))
        .unwrap_or(0);
    let mut used = vec![false; n];
    used[start] = true;
    let mut leaves = Vec::with_capacity(n);
    leaves.push(start);
    let mut prefix_rows = rows(start);

    while leaves.len() < n {
        let mut selectivities = vec![None::<f64>; n];
        for edge in edges {
            if used[edge.left] != used[edge.right] {
                let next = if used[edge.left] {
                    edge.right
                } else {
                    edge.left
                };
                let cur = &mut selectivities[next];
                *cur = Some(cur.map_or(edge.selectivity, |s| s.min(edge.selectivity)));
            }
        }
        let has_connected = selectivities.iter().any(Option::is_some);
        let next = (0..n)
            .filter(|&i| !used[i] && (!has_connected || selectivities[i].is_some()))
            .min_by(|&a, &b| {
                let ca = prefix_rows * rows(a) * selectivities[a].unwrap_or(1.0);
                let cb = prefix_rows * rows(b) * selectivities[b].unwrap_or(1.0);
                ca.total_cmp(&cb).then_with(|| a.cmp(&b))
            })
            .expect("remaining join leaf");
        prefix_rows = prefix_rows * rows(next) * selectivities[next].unwrap_or(1.0);
        used[next] = true;
        leaves.push(next);
    }
    leaves
}

/// Compare connected left-deep plans by their cumulative output, as in DuckDB's
/// join cost model. Uses exact bitmask DP up to 12 tables and falls back to
/// deterministic greedy ordering for wider graphs.
pub(crate) fn order(estimates: &[Estimate], edges: &[Edge]) -> Vec<usize> {
    if estimates.len() <= 1 {
        return (0..estimates.len()).collect();
    }
    if estimates.len() > DP_MAX_TABLES {
        return greedy_order(estimates, edges);
    }
    #[derive(Clone)]
    struct Prefix {
        leaves: Vec<usize>,
        rows: f64,
        cost: f64,
    }

    let limit = 1usize << estimates.len();
    let mut plans = vec![None::<Prefix>; limit];
    let rows = |index: usize| estimates[index].rows as f64 * estimates[index].selectivity;
    let connected = edges.iter().fold(0usize, |mask, edge| {
        mask | (1 << edge.left) | (1 << edge.right)
    });
    for index in 0..estimates.len() {
        if connected == 0 || connected & (1 << index) != 0 {
            plans[1 << index] = Some(Prefix {
                leaves: vec![index],
                rows: rows(index),
                cost: rows(index),
            });
        }
    }
    for mask in 1..limit {
        let Some(prefix) = plans[mask].clone() else {
            continue;
        };
        let mut selectivities = vec![None::<f64>; estimates.len()];
        for edge in edges {
            let left = mask & (1 << edge.left) != 0;
            let right = mask & (1 << edge.right) != 0;
            if left != right {
                let next = if left { edge.right } else { edge.left };
                // Additional conditions may be correlated. Use the strongest
                // available estimate without multiplying redundant edges.
                let current = &mut selectivities[next];
                *current = Some(current.map_or(edge.selectivity, |s| s.min(edge.selectivity)));
            }
        }
        let has_connected = selectivities.iter().any(Option::is_some);
        for (index, selectivity) in selectivities.into_iter().enumerate() {
            let bit = 1 << index;
            if mask & bit != 0 || (has_connected && selectivity.is_none()) {
                continue;
            }
            let next_rows = prefix.rows * rows(index) * selectivity.unwrap_or(1.0);
            let cost = prefix.cost + next_rows;
            let next = &mut plans[mask | bit];
            if next.as_ref().is_none_or(|other| {
                cost < other.cost || (cost == other.cost && next_rows < other.rows)
            }) {
                let mut leaves = prefix.leaves.clone();
                leaves.push(index);
                *next = Some(Prefix {
                    leaves,
                    rows: next_rows,
                    cost,
                });
            }
        }
    }
    plans[limit - 1].take().expect("complete join order").leaves
}

#[cfg(test)]
mod tests {
    use crate::engine::Engine;
    use crate::types::Cell;

    #[test]
    fn graph_starts_with_connected_leaf_and_defers_cartesian_input() {
        let estimates = [
            super::Estimate {
                rows: 0,
                selectivity: 1.0,
            },
            super::Estimate {
                rows: 5,
                selectivity: 1.0,
            },
            super::Estimate {
                rows: 2,
                selectivity: 1.0,
            },
        ];
        let edges = [super::Edge {
            left: 1,
            right: 2,
            selectivity: 0.2,
        }];
        assert_eq!(super::order(&estimates, &edges), [2, 1, 0]);
    }

    #[test]
    fn global_count_avoids_repeated_key_fanout_with_an_incomplete_cold_input() {
        use crate::rocks::ReadableDatabase;
        use crate::storage::{View, column_layout, column_mvcc::CommitOutcome};

        let path = std::env::temp_dir().join(format!(
            "mors-costed-joins-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let engine = Engine::open(&path).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut session = engine.session();
        for sql in [
            "CREATE TABLE ja(id INT PRIMARY KEY, k INT)",
            "CREATE TABLE jb(id INT PRIMARY KEY, k INT)",
            "CREATE TABLE jc(id INT PRIMARY KEY, b INT)",
            "INSERT INTO ja SELECT result,7 FROM generate_series(1,1000) g",
            "INSERT INTO jb SELECT result,7 FROM generate_series(1,1000) g",
            "INSERT INTO jc VALUES (1,700)",
            "INSERT INTO jc SELECT result,result+10000 FROM generate_series(2,8192) g",
        ] {
            session.execute(sql, &[], false).unwrap();
        }
        let db = engine.test_db();
        let schema = {
            let snapshot = db.begin_read().unwrap();
            let view = View::Read(&snapshot, 0, None);
            let _access = view.column_access();
            view.schema("default.jc").unwrap()
        };
        assert!(matches!(
            column_layout::try_auto_seal_table(
                db,
                0,
                schema.id.unwrap(),
                &schema.primary,
                1,
                65536,
                column_layout::SealBudget {
                    max_rows: 5000,
                    max_bytes: 4 * 1024 * 1024,
                    max_blocks: 32,
                },
            )
            .unwrap(),
            Some(CommitOutcome::Committed(_))
        ));
        for sql in [
            "SELECT COUNT(*) FROM ja a JOIN jb b ON a.k=b.k JOIN jc c ON b.id=c.b",
            "SELECT COUNT(*) FROM ja a,jb b,jc c WHERE a.k=b.k AND b.id=c.b",
            "SELECT COUNT(*) FROM jc c JOIN jb b ON b.id=c.b JOIN ja a ON a.k=b.k",
        ] {
            let plan = session
                .execute(&format!("EXPLAIN {sql}"), &[], false)
                .unwrap();
            let scans = plan
                .rows
                .iter()
                .filter_map(|row| {
                    let Cell::Text(text) = &row[0] else {
                        return None;
                    };
                    text.trim()
                        .strip_prefix("ColumnScan(default.")
                        .map(|s| s.split(')').next().unwrap())
                })
                .collect::<Vec<_>>();
            assert!(
                scans.contains(&"jc") && scans.contains(&"ja") && scans.contains(&"jb"),
                "{scans:?}"
            );
            crate::exec_guard::clear_physical_select_count();
            assert_eq!(
                session.execute(sql, &[], false).unwrap().rows,
                [vec![Cell::Int(1000)]]
            );
            assert_eq!(crate::exec_guard::physical_select_count(), 1);
        }
        drop(session);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn explain_and_execution_share_bound_inner_order_and_star_columns() {
        let path = std::env::temp_dir().join(format!(
            "mors-join-plan-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        let run = |session: &mut crate::engine::Session, sql: &str| {
            session
                .execute(sql, &[], false)
                .unwrap_or_else(|e| panic!("{sql}: {e:?}"))
        };
        for sql in [
            "CREATE TABLE ja(id INT, v INT)",
            "CREATE TABLE jb(id INT, v INT)",
            "CREATE TABLE jc(id INT, v INT)",
            "INSERT INTO ja VALUES(1,10),(2,20),(NULL,30)",
            "INSERT INTO jb VALUES(1,100),(2,200)",
            "INSERT INTO jc VALUES(1,1000),(2,2000)",
        ] {
            run(&mut session, sql);
        }
        let query = "SELECT * FROM ja a JOIN jb b ON a.id=b.id JOIN jc c ON b.id=c.id WHERE c.id=1";
        let plan = run(&mut session, &format!("EXPLAIN {query}"));
        let plan = plan
            .rows
            .iter()
            .map(|row| match &row[0] {
                Cell::Text(text) => text.as_str(),
                _ => panic!("unexpected plan"),
            })
            .collect::<Vec<_>>();
        let scans = plan
            .iter()
            .filter_map(|line| {
                line.trim()
                    .strip_prefix("ColumnScan(default.")
                    .map(|s| s.split(')').next().unwrap())
            })
            .collect::<Vec<_>>();
        assert_eq!(scans.len(), 3, "{plan:?}");
        crate::exec_guard::clear_physical_select_count();
        let result = run(&mut session, query);
        assert_eq!(crate::exec_guard::physical_select_count(), 1);
        assert_eq!(
            result.rows,
            vec![vec![
                Cell::Int(1),
                Cell::Int(10),
                Cell::Int(1),
                Cell::Int(100),
                Cell::Int(1),
                Cell::Int(1000)
            ]]
        );
        assert_eq!(
            result
                .columns
                .iter()
                .map(|column| column.name.as_str())
                .collect::<Vec<_>>(),
            ["id", "v", "id", "v", "id", "v"]
        );
        println!("plan={plan:?}, execution scans={scans:?}, result_rows=1");

        run(&mut session, "INSERT INTO jb VALUES(1,101),(NULL,102)");
        let residual = "SELECT a.v,b.v,c.v FROM ja a JOIN jb b ON a.id=b.id JOIN jc c ON b.id=c.id AND b.v<c.v WHERE c.id=1";
        let result = run(&mut session, residual);
        assert_eq!(result.rows.len(), 2);
        assert!(
            result
                .rows
                .contains(&vec![Cell::Int(10), Cell::Int(100), Cell::Int(1000)])
        );
        assert!(
            result
                .rows
                .contains(&vec![Cell::Int(10), Cell::Int(101), Cell::Int(1000)])
        );
        run(&mut session, "BEGIN");
        run(&mut session, "DELETE FROM jc");
        assert!(run(&mut session, residual).rows.is_empty());
        run(&mut session, "ROLLBACK");
        assert_eq!(run(&mut session, residual).rows.len(), 2);

        // An outer join, disjunction, or a future ON reference cannot be
        // flattened into the all-inner equality graph.
        let left = "SELECT a.id,b.id,c.id FROM ja a LEFT JOIN jb b ON a.id=b.id JOIN jc c ON b.id=c.id WHERE c.id=1";
        run(&mut session, left);
        let disjunction = "SELECT a.id,b.id,c.id FROM ja a JOIN jb b ON a.id=b.id JOIN jc c ON b.id=c.id WHERE c.id=1 OR c.id=2";
        run(&mut session, disjunction);
        let aggregate =
            "SELECT COUNT(*) FROM ja a JOIN jb b ON a.id=b.id JOIN jc c ON b.id=c.id WHERE c.id=1";
        assert_eq!(run(&mut session, aggregate).rows, vec![vec![Cell::Int(2)]]);
        let expression =
            "SELECT a.v+1 FROM ja a JOIN jb b ON a.id=b.id JOIN jc c ON b.id=c.id WHERE c.id=1";
        assert_eq!(run(&mut session, expression).rows.len(), 2);
        assert!(
            session
                .execute(
                    "SELECT a.id FROM ja a JOIN jb b ON a.id=c.id JOIN jc c ON b.id=c.id",
                    &[],
                    false
                )
                .is_err()
        );

        for sql in [
            "CREATE ROLE join_reader",
            "CREATE USER join_user IDENTIFIED BY 'synthetic' DEFAULT ROLE join_reader",
            "GRANT SELECT ON TABLE ja TO join_reader",
            "GRANT SELECT ON TABLE jb TO join_reader",
        ] {
            run(&mut session, sql);
        }
        let identity = engine
            .internal_account_user("sys", "join_user", None)
            .unwrap()
            .unwrap()
            .session;
        let mut user = engine.session_for_user(identity).unwrap();
        assert!(user.execute(query, &[], false).is_err());
        assert!(
            user.execute(&format!("EXPLAIN {query}"), &[], false)
                .is_err()
        );
        run(&mut session, "GRANT SELECT ON TABLE jc TO join_reader");
        assert_eq!(user.execute(query, &[], false).unwrap().rows.len(), 2);
        user.execute(&format!("EXPLAIN {query}"), &[], false)
            .unwrap();
        run(&mut session, "REVOKE SELECT ON TABLE jc FROM join_reader");
        assert!(user.execute(query, &[], false).is_err());
        assert!(
            user.execute(&format!("EXPLAIN {query}"), &[], false)
                .is_err()
        );
        drop(user);
        drop(session);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn wide_join_graph_uses_deterministic_greedy_fallback() {
        let n = 15usize;
        let estimates: Vec<super::Estimate> = (0..n)
            .map(|i| super::Estimate {
                rows: ((n - i) as u64) * 100,
                selectivity: 1.0,
            })
            .collect();
        let edges: Vec<super::Edge> = (0..n - 1)
            .map(|i| super::Edge {
                left: i,
                right: i + 1,
                selectivity: 0.1,
            })
            .collect();
        let order = super::order(&estimates, &edges);
        assert_eq!(order.len(), n);
        assert_eq!(order[0], n - 1);
        let mut sorted = order.clone();
        sorted.sort_unstable();
        assert_eq!(sorted, (0..n).collect::<Vec<_>>());
    }
}
