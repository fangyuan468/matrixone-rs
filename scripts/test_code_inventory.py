import unittest

from code_inventory import (
    check_benchmark_special_cases,
    dependency_cycles,
    is_kernel_production_rs,
)


class DependencyCycleTests(unittest.TestCase):
    def test_dense_acyclic_graph_and_external_references(self):
        graph = {str(i): {str(j) for j in range(i)} | {"external"} for i in range(100)}
        self.assertEqual(dependency_cycles(graph), [])

    def test_disconnected_cycles_and_self_cycle_are_rejected(self):
        graph = {"a": {"b"}, "b": {"a"}, "c": {"c"}, "d": set()}
        self.assertEqual(
            dependency_cycles(graph),
            ["kernel dependency cycle: a -> b -> a", "kernel dependency cycle: c -> c"],
        )


class BenchmarkSpecialCaseGuardTests(unittest.TestCase):
    def test_file_scope_excludes_tests_and_bins(self):
        self.assertTrue(is_kernel_production_rs("crates/kernel/src/query.rs"))
        self.assertTrue(is_kernel_production_rs("crates/kernel/src/engine/subquery.rs"))
        self.assertFalse(is_kernel_production_rs("crates/kernel/src/exec_guard_tests.rs"))
        self.assertFalse(is_kernel_production_rs("crates/kernel/src/join/runtime_filter_tests.rs"))
        self.assertFalse(is_kernel_production_rs("crates/kernel/src/ownership/tests.rs"))
        self.assertFalse(is_kernel_production_rs("crates/kernel/src/bin/storage_lab.rs"))
        self.assertFalse(is_kernel_production_rs("crates/bridge/src/lib.rs"))

    def test_allows_generic_code_comments_and_cfg_test_blocks(self):
        source = r'''
// General comment mentioning tpch, lineitem, l_shipdate, and Q1..Q22.
/* Nested /* block comment with partsupp and o_orderkey */ still comment */
pub struct LoadOptions {
    pub region: String,
    pub orders: Vec<usize>,
}

pub fn run(region: &str, orders: &[usize]) -> usize {
    let q_count = orders.len();
    #[cfg(test)]
    let _dbg = "tpch q1 lineitem l_shipdate";
    #[cfg(test)]
    if region == "lineitem" {
        let _x = "Q21";
    } else {
        let _y = "partsupp";
    }
    #[cfg(not(test))]
    let _prod_tag = "generic_scan";
    q_count + region.len()
}

#[cfg(test)]
mod tests {
    #[test]
    fn tpch_fixture() {
        let sql = "SELECT l_orderkey FROM lineitem JOIN orders ON l_orderkey = o_orderkey";
        assert!(sql.contains("lineitem"));
    }
}
'''
        self.assertEqual(
            check_benchmark_special_cases("crates/kernel/src/query.rs", source),
            [],
        )

    def test_rejects_benchmark_table_and_column_identifiers(self):
        source = """
pub fn fast_path(lineitem: usize, l_shipdate: i64, o_orderkey: i64) -> i64 {
    let ps_partkey = 1;
    let is_tpch_mode = true;
    if is_tpch_mode { l_shipdate + o_orderkey + ps_partkey + lineitem as i64 } else { 0 }
}
"""
        failures = check_benchmark_special_cases("crates/kernel/src/join.rs", source)
        self.assertGreaterEqual(len(failures), 5)
        joined = "\n".join(failures)
        self.assertIn("crates/kernel/src/join.rs:2:", joined)
        self.assertIn("lineitem", joined)
        self.assertIn("l_shipdate", joined)
        self.assertIn("o_orderkey", joined)
        self.assertIn("ps_partkey", joined)
        self.assertIn("is_tpch_mode", joined)

    def test_rejects_benchmark_string_literals_and_query_numbers(self):
        source = r'''
pub fn match_query(name: &str, col: &str) -> bool {
    name == "partsupp"
        || col == "c_mktsegment"
        || name == r#"Q21"#
        || name == "tpch_q3"
        || col == "l_extendedprice"
}
'''
        failures = check_benchmark_special_cases("crates/kernel/src/query.rs", source)
        self.assertEqual(len(failures), 5)
        joined = "\n".join(failures)
        self.assertIn("crates/kernel/src/query.rs:3:", joined)
        self.assertIn("partsupp", joined)
        self.assertIn("c_mktsegment", joined)
        self.assertIn("Q21", joined)
        self.assertIn("tpch", joined)
        self.assertIn("l_extendedprice", joined)

    def test_cfg_not_test_is_still_checked(self):
        source = """
#[cfg(not(test))]
pub fn prod_only() -> &'static str {
    "q15"
}
"""
        failures = check_benchmark_special_cases("crates/kernel/src/engine/subquery.rs", source)
        self.assertEqual(len(failures), 1)
        self.assertIn("crates/kernel/src/engine/subquery.rs:4:", failures[0])
        self.assertIn("q15", failures[0])

    def test_file_level_cfg_test_is_exempt(self):
        source = """
#![cfg(test)]
pub const FIXTURE: &str = "lineitem l_shipdate q1";
"""
        self.assertEqual(
            check_benchmark_special_cases("crates/kernel/src/helper.rs", source),
            [],
        )

    def test_inner_test_module_does_not_hide_following_production(self):
        source = '''mod fixtures {
#![cfg(test)]
fn fixture() { let _ = "lineitem"; }
}
fn production() { let _ = "l_tax"; }
'''
        failures = check_benchmark_special_cases("crates/kernel/src/query.rs", source)
        self.assertEqual(len(failures), 1)
        self.assertIn("query.rs:5:", failures[0])
        self.assertIn("l_tax", failures[0])

    def test_attributes_raw_strings_and_nested_comments_preserve_scope(self):
        source = r'''/// lineitem in documentation
#[cfg(all(unix, test))]
#[allow(dead_code)]
fn fixture() { let _ = r###"} /* lineitem */ {"###; }
/* outer /* nested tpch */ done */
fn production() { let _ = r##"q21 } // not a comment"##; }
'''
        failures = check_benchmark_special_cases("crates/kernel/src/query.rs", source)
        self.assertEqual(len(failures), 1)
        self.assertIn("query.rs:6:", failures[0])

    def test_escaped_strings_and_common_table_comparisons(self):
        source = r'''fn f(table_name: &str) {
    if table_name == "orders" || "customer" == table_name {}
    let _ = "l_\x74ax";
    let _ = "q\u{32}1";
    let region = "region";
}'''
        failures = check_benchmark_special_cases("crates/kernel/src/query.rs", source)
        self.assertEqual(len(failures), 4, failures)
        for expected in ("orders", "customer", "l_tax", "q21"):
            self.assertTrue(any(expected in failure for failure in failures), failures)

    def test_test_attribute_does_not_hide_next_item(self):
        for fixture in ('fn fixture() {}', 'mod fixtures { fn nested() {} }',
                        'const FIXTURE: &str = "lineitem";'):
            source = f'#[cfg(test)]\n{fixture}\nfn production() {{ let _ = "partsupp"; }}'
            failures = check_benchmark_special_cases("crates/kernel/src/query.rs", source)
            self.assertEqual(len(failures), 1, failures)
            self.assertIn("query.rs:3:", failures[0])

    def test_table_name_branch_shapes(self):
        source = '''fn f(name: &str) {
    if name == "orders" || "customer" == name || name.eq_ignore_ascii_case("supplier") {}
    match name { "nation" => (), _ => () }
    let value = "region";
}'''
        failures = check_benchmark_special_cases("crates/kernel/src/query.rs", source)
        self.assertEqual(len(failures), 4, failures)

    def test_execution_rejects_arbitrary_table_name_branches(self):
        source = '''fn f(table_name: &str, value: &str) {
    if table_name == "renamed_fixture" || "another_table" == table_name {}
    if table_name.eq_ignore_ascii_case("fact_sales") {}
    match table_name { "customer_data" => (), _ => () }
    if value == "normal_data" || table_name == "*" {}
}'''
        failures = check_benchmark_special_cases("crates/kernel/src/query.rs", source)
        self.assertEqual(len(failures), 4, failures)
        self.assertTrue(all("implement a general mechanism" in f for f in failures))
        self.assertEqual(check_benchmark_special_cases("crates/kernel/src/roles.rs", source), [])


if __name__ == "__main__":
    unittest.main()
