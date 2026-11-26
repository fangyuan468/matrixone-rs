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
pub(super) struct Estimate {
    pub rows: u64,
    pub selectivity: f64,
}

pub(super) fn and_selectivity(left: f64, right: f64) -> f64 {
    let low = left.min(right);
    let high = left.max(right);
    if low > 0.02 {
        high * low
    } else {
        low * high.powf(low).max(low.powf(high))
    }
}

fn before(left: Estimate, right: Estimate) -> bool {
    if (left.selectivity - right.selectivity).abs() > 0.01 {
        left.selectivity < right.selectivity
    } else {
        (left.rows as f64 * left.selectivity) < (right.rows as f64 * right.selectivity)
    }
}

/// Select the cheapest connected leaf first; defer Cartesian inputs until no
/// remaining leaf is adjacent to the already joined component.
pub(super) fn order(estimates: &[Estimate], edges: &[(usize, usize)]) -> Vec<usize> {
    let mut result = Vec::with_capacity(estimates.len());
    while result.len() < estimates.len() {
        let connected = |index| {
            edges.iter().any(|(a, b)| {
                (*a == index && result.contains(b)) || (*b == index && result.contains(a))
            })
        };
        let has_connected = if result.is_empty() {
            !edges.is_empty()
        } else {
            (0..estimates.len()).any(|index| !result.contains(&index) && connected(index))
        };
        let mut best = None;
        for index in 0..estimates.len() {
            let eligible = if result.is_empty() {
                edges.iter().any(|(a, b)| *a == index || *b == index)
            } else {
                connected(index)
            };
            if result.contains(&index) || (has_connected && !eligible) {
                continue;
            }
            if best.is_none_or(|old| before(estimates[index], estimates[old])) {
                best = Some(index);
            }
        }
        result.push(best.expect("remaining join leaf"));
    }
    result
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
        assert_eq!(super::order(&estimates, &[(1, 2)]), [2, 1, 0]);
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
            .filter_map(|line| line.trim().strip_prefix("Table Scan on "))
            .map(|line| line.split_whitespace().next().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(scans, ["c", "b", "a"], "{plan:?}");
        super::super::HASH_BUILD_TRACE.with(|trace| trace.borrow_mut().clear());
        let result = run(&mut session, query);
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
        super::super::JOIN_ORDER_TRACE.with(|trace| assert_eq!(*trace.borrow(), ["c", "b", "a"]));
        super::super::HASH_BUILD_TRACE.with(|trace| {
            let trace = trace.borrow();
            assert_eq!(trace.len(), 2, "{trace:?}");
            println!("hash build/probe={trace:?}");
        });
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
        super::super::JOIN_ORDER_TRACE.with(|trace| assert_eq!(*trace.borrow(), ["a", "b", "c"]));
        let disjunction = "SELECT a.id,b.id,c.id FROM ja a JOIN jb b ON a.id=b.id JOIN jc c ON b.id=c.id WHERE c.id=1 OR c.id=2";
        run(&mut session, disjunction);
        super::super::JOIN_ORDER_TRACE.with(|trace| assert_eq!(*trace.borrow(), ["a", "b", "c"]));
        let aggregate =
            "SELECT COUNT(*) FROM ja a JOIN jb b ON a.id=b.id JOIN jc c ON b.id=c.id WHERE c.id=1";
        assert_eq!(run(&mut session, aggregate).rows, vec![vec![Cell::Int(2)]]);
        super::super::JOIN_ORDER_TRACE.with(|trace| assert_eq!(*trace.borrow(), ["a", "b", "c"]));
        let expression =
            "SELECT a.v+1 FROM ja a JOIN jb b ON a.id=b.id JOIN jc c ON b.id=c.id WHERE c.id=1";
        assert_eq!(run(&mut session, expression).rows.len(), 2);
        super::super::JOIN_ORDER_TRACE.with(|trace| assert_eq!(*trace.borrow(), ["a", "b", "c"]));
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
}
