import unittest

from code_inventory import (
    LEGACY_KERNEL_CYCLE_EDGES,
    LEGACY_MODULE_ALLOW_FILES,
    build_kernel_dependency_graph,
    build_submodule_dependency_graph,
    check_benchmark_special_cases,
    check_kernel_dependency_cycles,
    check_production_module_allows,
    check_submodule_boundaries,
    dependency_cycles,
    is_boundary_production_rs,
    is_kernel_production_rs,
    read_tracked_sources,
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

    def test_nested_kernel_subdirs_participate_in_cycle_detection(self):
        sources = {
            "crates/kernel/src/execute/physical/scan.rs": "fn f() { crate::engine::helper(); }\n",
            "crates/kernel/src/engine/session_execute.rs": "fn g() { crate::execute::run(); }\n",
            "crates/kernel/src/storage/read_tests.rs": "fn t() { crate::execute::run(); }\n",
        }
        graph = build_kernel_dependency_graph(sources)
        self.assertEqual(graph, {"execute": {"engine"}, "engine": {"execute"}})
        self.assertEqual(
            check_kernel_dependency_cycles(graph, allowed_edges=set()),
            ["kernel dependency cycle: engine -> execute -> engine"],
        )

    def test_shrinking_cycle_allowlist_rejects_stale_edges(self):
        graph = {"a": {"b"}, "b": set()}
        failures = check_kernel_dependency_cycles(graph, allowed_edges={("b", "a")})
        self.assertEqual(len(failures), 1, failures)
        self.assertIn("no longer exists; remove it", failures[0])

    def test_tracked_kernel_graph_matches_shrinking_cycle_baseline(self):
        graph = build_kernel_dependency_graph(read_tracked_sources())
        self.assertEqual(check_kernel_dependency_cycles(graph), [])
        for forbidden in (
            ("execute", "engine"),
            ("storage", "execute"),
            ("expr", "storage"),
            ("expr", "fulltext"),
            ("labels", "fulltext"),
            ("fulltext", "expr"),
            ("fulltext", "bind"),
            ("object_ids", "storage"),
            ("query", "execute"),
            ("rocks", "object_ids"),
            ("views", "execute"),
            ("context", "execute"),
        ):
            self.assertNotIn(forbidden, LEGACY_KERNEL_CYCLE_EDGES)
            self.assertNotIn(forbidden[1], graph.get(forbidden[0], set()))

    def test_submodule_boundaries_reject_forbidden_and_cycles(self):
        self.assertEqual(check_submodule_boundaries(read_tracked_sources()), [])
        regressed = {
            "crates/kernel/src/execute/window.rs": "fn f() { compile::InternalRef::parse(); }\n",
            "crates/kernel/src/execute/compile/mod.rs": "pub struct InternalRef;\n",
            "crates/kernel/src/sql/a.rs": "fn f() { super::b::g(); }\n",
            "crates/kernel/src/sql/b.rs": "fn g() { super::a::f(); }\n",
        }
        failures = check_submodule_boundaries(regressed)
        self.assertTrue(any("window -> compile" in f for f in failures), failures)
        self.assertTrue(any("submodule (sql)" in f for f in failures), failures)
        graph = build_submodule_dependency_graph(regressed, "sql")
        self.assertEqual(graph, {"a": {"b"}, "b": {"a"}})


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
        exec_failures = check_benchmark_special_cases(
            "crates/kernel/src/execute/compile/select.rs", source
        )
        self.assertEqual(len(exec_failures), 4, exec_failures)


class ModuleAllowGuardTests(unittest.TestCase):
    def test_scope_includes_kernel_and_bridge_production_files(self):
        self.assertTrue(is_boundary_production_rs("crates/kernel/src/query.rs"))
        self.assertTrue(is_boundary_production_rs("crates/kernel/src/bin/storage_lab.rs"))
        self.assertTrue(is_boundary_production_rs("crates/bridge/src/lib.rs"))
        self.assertTrue(is_boundary_production_rs(
            "crates/kernel/src/storage/column_engine/layout.rs"))
        self.assertFalse(is_boundary_production_rs("crates/kernel/src/exec_guard_tests.rs"))
        self.assertFalse(is_boundary_production_rs("crates/kernel/src/ownership/tests.rs"))
        self.assertFalse(is_boundary_production_rs("crates/bridge/src/abi_tests.rs"))
        self.assertFalse(is_kernel_production_rs("crates/bridge/src/lib.rs"))
        self.assertFalse(is_kernel_production_rs("crates/kernel/src/bin/storage_lab.rs"))

    def test_allowlist_is_exactly_the_legacy_four(self):
        self.assertEqual(LEGACY_MODULE_ALLOW_FILES, frozenset())

    def test_item_level_comments_strings_and_narrower_lints_pass(self):
        source = r'''
// #![allow(dead_code)]
/* #![allow(unused)] */
/// #![allow(dead_code)]
const TEXT: &str = "#![allow(dead_code)]";
const RAW: &str = r#"#![allow(unused)]"#;
#![allow(unused_imports)]
#[allow(dead_code)]
fn roadmap_item() {}
fn used() -> usize { TEXT.len() + RAW.len() }
'''
        self.assertEqual(check_production_module_allows(
            {"crates/kernel/src/query.rs": source}, allowlist=set()), [])

    def test_cfg_test_crate_and_test_files_are_out_of_scope(self):
        source = "#![cfg(test)]\n#![allow(dead_code)]\nfn helper() {}\n"
        self.assertEqual(check_production_module_allows(
            {"crates/kernel/src/helper.rs": source}, allowlist=set()), [])
        self.assertEqual(check_production_module_allows({
            "crates/kernel/src/storage/column_engine/layout_tests.rs":
                "#![allow(unused)]\nfn helper() {}\n",
        }, allowlist=set()), [])

    def test_default_allowlist_rejects_former_legacy_files(self):
        self.assertEqual(LEGACY_MODULE_ALLOW_FILES, frozenset())
        former = [
            "crates/kernel/src/rocks/sql_writes.rs",
            "crates/kernel/src/storage/column_engine/catalog.rs",
            "crates/kernel/src/storage/column_engine/layout.rs",
            "crates/kernel/src/storage/column_engine/mvcc.rs",
        ]
        sources = {
            path: "#![allow(dead_code)]\nfn kept() {}\n"
            for path in former
        }
        sources["crates/bridge/src/extra.rs"] = "#![allow(unused)]\nfn extra() {}\n"
        failures = check_production_module_allows(sources)
        self.assertEqual(len(failures), len(sources), failures)
        self.assertTrue(all("forbidden module-level allow(" in failure for failure in failures), failures)

    def test_rejects_new_kernel_bridge_bin_and_inner_module_allows(self):
        cases = {
            "crates/kernel/src/storage/column_engine/new_file.rs":
                "#![allow(dead_code)]\nfn x() {}\n",
            "crates/bridge/src/lib.rs": "#![allow(unused)]\nfn x() {}\n",
            "crates/kernel/src/bin/probe.rs": "#![\nallow( dead_code , unused )\n]\nfn x() {}\n",
            "crates/kernel/src/query.rs": "mod pending {\n#![allow(dead_code)]\nfn x() {}\n}\n",
        }
        for name, source in cases.items():
            failures = check_production_module_allows({name: source}, allowlist=set())
            self.assertEqual(len(failures), 1, failures)
            self.assertTrue(failures[0].startswith(name + ":"), failures)
            self.assertIn("forbidden module-level allow(", failures[0])
        spaced = check_production_module_allows(
            {"crates/kernel/src/bin/probe.rs": cases["crates/kernel/src/bin/probe.rs"]},
            allowlist=set(),
        )
        self.assertIn("allow(dead_code, unused)", spaced[0])
        self.assertIn("probe.rs:2:", spaced[0])

    def test_cfg_attr_and_reason_forms_still_fail(self):
        cfg_attr = check_production_module_allows({
            "crates/kernel/src/query.rs":
                "#![cfg_attr(not(test), allow(dead_code))]\nfn x() {}\n",
        }, allowlist=set())
        self.assertEqual(len(cfg_attr), 1, cfg_attr)
        self.assertIn("allow(dead_code)", cfg_attr[0])
        reasoned = check_production_module_allows({
            "crates/bridge/src/lib.rs":
                '#![allow(dead_code, reason = "column engine not wired")]\nfn x() {}\n',
        }, allowlist=set())
        self.assertEqual(len(reasoned), 1, reasoned)
        self.assertIn("allow(dead_code)", reasoned[0])

    def test_allow_inside_cfg_test_module_of_a_production_file_fails(self):
        source = "fn used() {}\n#[cfg(test)]\nmod tests {\n#![allow(dead_code)]\nfn helper() {}\n}\n"
        failures = check_production_module_allows(
            {"crates/kernel/src/query.rs": source}, allowlist=set())
        self.assertEqual(len(failures), 1, failures)
        self.assertIn("query.rs:4:", failures[0])

    def test_removed_or_missing_allowlist_entry_must_shrink(self):
        path = "crates/kernel/src/rocks/sql_writes.rs"
        cleaned = check_production_module_allows(
            {path: "fn used() {}\n"}, allowlist={path})
        self.assertEqual(len(cleaned), 1, cleaned)
        self.assertIn("no longer has", cleaned[0])
        self.assertIn("remove it", cleaned[0])
        missing = check_production_module_allows({}, allowlist={path})
        self.assertEqual(len(missing), 1, missing)
        self.assertIn("not a current production source", missing[0])

    def test_tracked_tree_matches_shrinking_allowlist(self):
        self.assertEqual(LEGACY_MODULE_ALLOW_FILES, frozenset())
        sources = {
            name: text
            for name, text in read_tracked_sources().items()
            if name.startswith(("crates/kernel/src/", "crates/bridge/src/")) and name.endswith(".rs")
        }
        self.assertEqual(check_production_module_allows(sources), [])


if __name__ == "__main__":
    unittest.main()
