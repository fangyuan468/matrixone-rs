import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().parent / "stage_bridge_archive.py"


def run(root, env):
    merged = os.environ.copy()
    merged.pop("CARGO_TARGET_DIR", None)
    merged.update(env)
    return subprocess.run(
        [sys.executable, str(SCRIPT)],
        cwd=root,
        env=merged,
        text=True,
        capture_output=True,
    )


class StageBridgeArchiveTest(unittest.TestCase):
    def test_default_target_dir_keeps_the_real_archive(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            archive = root / "target" / "release" / "libmors_bridge.a"
            archive.parent.mkdir(parents=True)
            archive.write_bytes(b"archive")
            result = run(root, {})
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertFalse(archive.is_symlink())
            self.assertEqual(archive.read_bytes(), b"archive")

    def test_missing_archive_fails(self):
        with tempfile.TemporaryDirectory() as tmp:
            result = run(Path(tmp), {})
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("libmors_bridge.a", result.stderr)

    def test_override_publishes_a_symlink_at_the_cgo_path(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            cargo = root / "cargo-target"
            archive = cargo / "release" / "libmors_bridge.a"
            archive.parent.mkdir(parents=True)
            archive.write_bytes(b"from-volume")
            result = run(root, {"CARGO_TARGET_DIR": str(cargo)})
            self.assertEqual(result.returncode, 0, result.stderr)
            link = root / "target" / "release" / "libmors_bridge.a"
            self.assertTrue(link.is_symlink())
            self.assertEqual(link.read_bytes(), b"from-volume")
            again = run(root, {"CARGO_TARGET_DIR": str(cargo)})
            self.assertEqual(again.returncode, 0, again.stderr)
            self.assertTrue(link.is_symlink())

    def test_override_equal_to_target_does_not_replace_the_archive(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            archive = root / "target" / "release" / "libmors_bridge.a"
            archive.parent.mkdir(parents=True)
            archive.write_bytes(b"inplace")
            result = run(root, {"CARGO_TARGET_DIR": str(root / "target")})
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertFalse(archive.is_symlink())
            self.assertEqual(archive.read_bytes(), b"inplace")


if __name__ == "__main__":
    unittest.main()
