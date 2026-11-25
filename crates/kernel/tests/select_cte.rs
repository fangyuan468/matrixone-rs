mod common;

use common::{Fixture, sql};
use mors_kernel::engine::Cell;

#[test]
fn nonrecursive_select_ctes_are_shared_by_joins_and_scalar_subqueries() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE supplier(s_suppkey INT PRIMARY KEY, s_name VARCHAR(20))",
    );
    sql(
        &mut session,
        "CREATE TABLE lineitem(l_suppkey INT, l_extendedprice DECIMAL(15,2), l_discount DECIMAL(15,2), l_shipdate DATE)",
    );
    sql(
        &mut session,
        "INSERT INTO supplier VALUES(1,'one'),(2,'two')",
    );
    sql(
        &mut session,
        "INSERT INTO lineitem VALUES(1,100.00,0.10,'1995-12-15'),(1,50.00,0.00,'1995-12-16'),(2,80.00,0.00,'1995-12-15'),(2,999.00,0.00,'1994-01-01')",
    );
    let reply = sql(
        &mut session,
        "WITH revenue0 AS (SELECT l_suppkey AS supplier_no,sum(l_extendedprice*(1-l_discount)) AS total_revenue FROM lineitem WHERE l_shipdate>=DATE '1995-12-01' AND l_shipdate<DATE '1995-12-01'+INTERVAL '3' MONTH GROUP BY l_suppkey) SELECT s_suppkey,s_name,total_revenue FROM supplier,revenue0 WHERE s_suppkey=supplier_no AND total_revenue=(SELECT max(total_revenue) FROM revenue0) ORDER BY s_suppkey",
    );
    assert_eq!(
        reply.rows,
        vec![vec![
            Cell::Int(1),
            Cell::Text("one".into()),
            Cell::Decimal("140.0000".into()),
        ]]
    );
}

#[test]
fn ordinary_cte_preparation_and_execution_keep_parameters() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE cte_source(id INT)");
    sql(&mut session, "INSERT INTO cte_source VALUES (1),(2),(3)");
    let query = "WITH c AS (SELECT id FROM cte_source WHERE id > ?) SELECT id FROM c ORDER BY id";
    assert_eq!(session.execute(query, &[], true).unwrap().parameters, 1);
    assert_eq!(
        session.execute(query, &[Cell::Int(1)], false).unwrap().rows,
        vec![vec![Cell::Int(2)], vec![Cell::Int(3)]]
    );
}
