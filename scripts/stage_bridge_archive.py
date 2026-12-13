#!/usr/bin/env python3
"""Point target/release/libmors_bridge.a at the archive Cargo just built.

cgo and the Makefile digest both open that fixed path. When CARGO_TARGET_DIR
is set, Cargo writes the archive somewhere else; publish a symlink so the
two readers stay on the same file.
"""

import os
import sys
from pathlib import Path

LINK = Path("target/release/libmors_bridge.a")


def stage() -> None:
    override = os.environ.get("CARGO_TARGET_DIR", "").strip()
    LINK.parent.mkdir(parents=True, exist_ok=True)
    if not override:
        if not LINK.is_file():
            raise SystemExit(f"missing {LINK}")
        return
    src = Path(override) / "release" / "libmors_bridge.a"
    if not src.is_file():
        raise SystemExit(f"missing {src}")
    src_real = src.resolve()
    if LINK.is_symlink() or LINK.exists():
        try:
            if LINK.resolve() == src_real and LINK.is_symlink():
                return
            if LINK.resolve() == src_real and not LINK.is_symlink():
                return
        except FileNotFoundError:
            pass
        LINK.unlink()
    LINK.symlink_to(src_real)


if __name__ == "__main__":
    stage()
