#!/usr/bin/env python3
"""Compare all Unicode scalar lowercase mappings with the pinned Go toolchain."""
import hashlib
import json
from pathlib import Path
import subprocess
import tempfile
import tomllib

ROOT = Path(__file__).resolve().parents[1]
GO = r'''package main
import ("fmt"; "os"; "unicode")
func main() {
    fmt.Fprintln(os.Stderr, unicode.Version)
    for c := rune(0); c <= 0x10ffff; c++ {
        if c >= 0xd800 && c <= 0xdfff { continue }
        lower := unicode.ToLower(c)
        if lower != c { fmt.Printf("%06x %06x\n", c, lower) }
    }
}
'''
RUST = r'''fn main() {
    eprintln!("{:?}", unicode_case_mapping::UNICODE_VERSION);
    for n in 0..=0x10ffff {
        if let Some(c) = char::from_u32(n) {
            let mapped = unicode_case_mapping::to_lowercase(c)[0];
            let lower = if mapped == 0 { n } else { mapped };
            if lower != n { println!("{n:06x} {lower:06x}"); }
        }
    }
}
'''


def main():
    version = tomllib.loads((ROOT / "crates/kernel/Cargo.toml").read_text())
    version = version["dependencies"]["unicode-case-mapping"]
    with tempfile.TemporaryDirectory(prefix="mors-unicode-") as tmp:
        path = Path(tmp)
        (path / "src").mkdir()
        (path / "main.go").write_text(GO)
        (path / "src/main.rs").write_text(RUST)
        (path / "Cargo.toml").write_text(
            '[package]\nname="mors-unicode-lab"\nversion="0.1.0"\n'
            f'edition="2024"\n[dependencies]\nunicode-case-mapping="{version}"\n[workspace]\n'
        )
        go = subprocess.run(["go", "run", "main.go"], cwd=path, text=True, capture_output=True, check=True)
        rust = subprocess.run(["cargo", "run", "--quiet"], cwd=path, text=True, capture_output=True, check=True)
    maps = [dict(line.split() for line in output.splitlines()) for output in (go.stdout, rust.stdout)]
    differences = {key: [maps[0].get(key, key), maps[1].get(key, key)]
                   for key in sorted(maps[0].keys() | maps[1].keys())
                   if maps[0].get(key, key) != maps[1].get(key, key)}
    print(json.dumps({
        "scalar_values": 0x110000 - 0x800,
        "go_version": subprocess.check_output(["go", "version"], text=True).strip(),
        "go_unicode": go.stderr.strip(),
        "rust_version": subprocess.check_output(["rustc", "--version"], text=True).strip(),
        "library_version": version,
        "library_unicode": rust.stderr.strip(),
        "go_changes": len(maps[0]), "library_changes": len(maps[1]),
        "go_sha256": hashlib.sha256(go.stdout.encode()).hexdigest(),
        "library_sha256": hashlib.sha256(rust.stdout.encode()).hexdigest(),
        "differences": differences,
    }, indent=2))
    return int(bool(differences))


if __name__ == "__main__":
    raise SystemExit(main())
