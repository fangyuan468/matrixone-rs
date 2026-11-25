import unittest

from code_inventory import dependency_cycles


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


if __name__ == "__main__":
    unittest.main()
