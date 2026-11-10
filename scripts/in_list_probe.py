#!/usr/bin/env python3
"""Compare IN-list expressions using disposable MO, mors and in-memory SQLite."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import tempfile

import autocommit_probe as instances

root = Path(__file__).resolve().parents[1]
parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('--mo-source', required=True, type=Path)
parser.add_argument('--reference-image', required=True)
parser.add_argument('--binary', type=Path, default=root / 'bin/mors')
parser.add_argument('--output', required=True, type=Path)
args = parser.parse_args()
binary = args.binary.resolve(strict=True)
source = args.mo_source.resolve(strict=True)
java_source = root / 'scripts/InListProbe.java'
jar = root / 'target/mo-tester/lib/mysql-connector-java-8.0.15.jar'
sha = lambda p: hashlib.sha256(p.read_bytes()).hexdigest()
image = args.reference_image

def run_client(classpath, port, user, password):
    result = instances.java(classpath, 'InListProbe', [str(port), user], password)
    if result.returncode:
        raise RuntimeError(result.stderr[-3000:])
    records = []
    for line in result.stdout.splitlines():
        query, value = line.split('\t', 1)
        records.append({'query': query, 'result': value})
    return records

with tempfile.TemporaryDirectory(prefix='in-list-probe-') as classes:
    classpath = os.pathsep.join([classes, str(jar)])
    subprocess.run(['javac', '-cp', classpath, '-d', classes, str(java_source),
                    str(root / 'scripts/CheckConnect.java')], check=True)
    actual = instances.run_mors(binary, classpath, client=run_client)
    reference = instances.run_reference(image, source, classpath, client=run_client)

db = sqlite3.connect(':memory:')
db.execute('create table in_float_probe(v float)')
db.execute('insert into in_float_probe values(0.1)')
sqlite = []
for item in reference:
    try:
        value = db.execute(item['query']).fetchone()[0]
        value = 'NULL' if value is None else str(value)
    except sqlite3.Error as error:
        value = f'ERROR {error}'
    sqlite.append({'query': item['query'], 'result': value})

assert [x['query'] for x in actual] == [x['query'] for x in reference]
result = {
    'platform': 'macos-arm64',
    'reference_image': image,
    'reference_image_id': subprocess.check_output(['docker', 'image', 'inspect', image, '--format', '{{.Id}}'], text=True).strip(),
    'reference_image_matches_pinned_source': 'unverified',
    'pinned_source_revision': subprocess.check_output(['git', 'rev-parse', 'HEAD'], cwd=source, text=True).strip(),
    'candidate_binary_sha256': sha(binary),
    'probe_source_sha256': sha(java_source),
    'jdbc_connector_sha256': sha(jar),
    'sqlite_version': sqlite3.sqlite_version,
    'comparison': 'Supplementary JDBC and SQLite experiments; unchanged MO cases/results are the acceptance baseline.',
    'results': [{'query': a['query'], 'reference': a['result'], 'candidate': b['result'], 'sqlite': c['result']}
                for a, b, c in zip(reference, actual, sqlite)],
}
args.output.write_text(json.dumps(result, indent=2) + '\n')
print(json.dumps(result, indent=2))
