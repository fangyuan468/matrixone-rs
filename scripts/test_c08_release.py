import unittest

if __package__:
    from .c08_release import validate
else:
    from c08_release import validate


class ReleaseEvidence(unittest.TestCase):
    def setUp(self):
        self.row = dict(case="sort", label="sort", requested=8, effective=8, host=8,
                        rss_kib=20000, producer_us=5, user_us=4, sys_us=1,
                        lanes=8, peak_permits=8, exit=0, budget=0, active=0, spill=0,
                        empty=True, cache=[0, 24, 0, 0, 0], startup_ns=5, wall_ns=10,
                        process_ns=20, open_ns=2, partitions=0, bytes=0,
                        sorted_disk=False, hooks=[0, 0, 0], rows="100000", page="b"*64,
                        result_sha256="a"*64, columns_sha256="c"*64, schema_sha256="d"*64)
        self.expected = {}
        validate(self.row, self.expected)

    def test_rejects_invalid_sample(self):
        for key, value in dict(host=4, effective=4, producer_us=0, rss_kib=0, lanes=0, peak_permits=9,
                               exit=1, budget=1, active=1, spill=1, empty=False,
                               cache=[0, 0, 0, 1, 0], wall_ns=14, rows="99999",
                               page="a"*64, result_sha256="e"*64,
                               columns_sha256="f"*64, schema_sha256="a"*64).items():
            with self.subTest(key=key), self.assertRaises(ValueError):
                validate(self.row | {key: value}, self.expected)

    def test_cursor_exhaustion_keeps_effective_limit(self):
        validate(self.row | dict(lanes=7), self.expected)
        for change in (dict(lanes=9), dict(lanes=1), dict(effective=4, lanes=4, peak_permits=4)):
            with self.assertRaises(ValueError):
                validate(self.row | change, self.expected)

    def test_external_sort_requires_runs_and_order(self):
        row = self.row | dict(case="sort_disk", label="sort_disk", hooks=[0, 3, 0],
                              partitions=4, bytes=100, sorted_disk=True)
        validate(row, self.expected)
        for change in (dict(hooks=[0, 0, 0]), dict(bytes=0), dict(result_sha256="f"*64)):
            with self.assertRaises(ValueError):
                validate(row | change, self.expected)

    def test_join_input_lanes_cannot_prove_build(self):
        row = self.row | dict(case="join", label="join", lanes=0,
                              hooks=[1, 0, 0], filter=[1, 2])
        validate(row, self.expected)
        for change in (dict(lanes=8), dict(hooks=[0, 0, 0]), dict(filter=[0, 0])):
            with self.assertRaises(ValueError):
                validate(row | change, self.expected)

    def test_nested_requires_real_probes(self):
        row = self.row | dict(case="exists", label="exists", lanes=0,
                              hooks=[0, 0, 900], nested=[1, 1, 6000])
        validate(row, self.expected)
        for change in (dict(hooks=[0, 0, 0]), dict(nested=[1, 1, 0])):
            with self.assertRaises(ValueError):
                validate(row | change, self.expected)
