#!/usr/bin/env python3
"""Run unchanged MO cases/results using the pinned official tester, against a disposable mors."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import time
import tomllib

ROOT = Path(__file__).resolve().parents[1]
TESTER_REVISION = "309a0ca650e0c55e90292767fd61e4976818d66d"
COUNTS = re.compile(r"TOTAL\s*:\s*(\d+).*?SUCCESS\s*:\s*(\d+).*?FAILED\s*:\s*(\d+).*?IGNORED\s*:\s*(\d+).*?ABNORAML\s*:\s*(\d+)")


DEFAULT_ISOLATION = "REPEATABLE-READ"


def isolation_argument(parser):
    parser.add_argument("--transaction-isolation", choices=[DEFAULT_ISOLATION, "READ-COMMITTED"],
                        default=DEFAULT_ISOLATION)


def local_run_options(args, *, binary, scope, label, isolation=None):
    return argparse.Namespace(mo_source=args.mo_source, tester_source=args.tester_source,
                              binary=binary, scope=scope, label=label, timeout=args.timeout,
                              quiet=True, fixture_user="fixture", transaction_isolation=(
                                  isolation or getattr(args, "transaction_isolation", DEFAULT_ISOLATION)))


def case_files(case_root, scope):
    selection = (case_root / scope).resolve()
    if not selection.is_relative_to(case_root) or not selection.exists():
        raise ValueError(f"invalid case scope: {scope}")
    paths = [selection] if selection.is_file() else sorted(selection.rglob("*"))
    return [p for p in paths if p.is_file() and p.suffix in {".sql", ".test"}]


def case_result_digest(case_root, files):
    digest = hashlib.sha256()
    for path in files:
        for artifact in (path, path.with_suffix(".result")):
            digest.update(str(artifact.relative_to(case_root)).encode() + b"\0")
            digest.update(artifact.read_bytes() if artifact.exists() else b"<missing>")
    return digest.hexdigest()


def checked(args, cwd):
    return subprocess.check_output(args, cwd=cwd, text=True).strip()


def parse_report(text):
    parsed = []
    for line in text.splitlines():
        match = COUNTS.search(line)
        if match:
            parsed.append({"file": line.split("]", 1)[0].lstrip("["), **dict(zip(
                ["total", "success", "failed", "ignored", "abnormal"], map(int, match.groups())))})
    return parsed


def first_mismatches(text):
    """Keep the first mismatch per file; later table-missing errors often cascade."""
    first = {}
    pattern = re.compile(r"\[SCRIPT   FILE\]: (.*?)\n\[ROW    NUMBER\]: (\d+)\n"
                         r"\[SQL STATEMENT\]: (.*?)\n\[EXPECT RESULT\]:\n(.*?)\n"
                         r"\[ACTUAL RESULT\]:\n(.*)", re.S)
    for block in text.split("[ERROR]\n"):
        match = pattern.search(block)
        if match:
            file, row, sql, expected, actual = match.groups()
            first.setdefault(file, {"file": file, "row": int(row), "sql": sql.strip(),
                                    "expected": expected.strip(), "actual": actual.strip()})
    return list(first.values())


def infrastructure_errors(text):
    markers = ("Failed to execute sql", "Failed to drop database [",
               "Failed to clean databases", "Unexpected exception has happened when cleaning up databases")
    return [line for line in text.splitlines() if any(marker in line for marker in markers)]


def case_name(name):
    return name.removeprefix("<workspace>/").removeprefix("cases/")


def tester_events(text):
    """Attribute serial tester preparation/cleanup errors and explicit file skips."""
    skipped, per_file, global_errors = [], {}, []
    current = None
    for line in text.splitlines():
        start = re.search(r"Start to execute the script file\[(.*?)\] now", line)
        if start:
            current = case_name(start.group(1))
        skip = re.search(r"Has skipped the script file \[(.*?)\]", line)
        if skip:
            skipped.append(case_name(skip.group(1)))
        if infrastructure_errors(line):
            if current is None:
                global_errors.append(line)
            else:
                per_file.setdefault(current, []).append(line)
        if re.search(r"The script file\[.*?\] has been executed", line):
            current = None
    return skipped, per_file, global_errors


def completed_files(log, selected):
    """Extract complete, unambiguous per-file events from the pinned tester."""
    start = re.compile(r"\bINFO\s+Executor:\d+ - Start to execute the script file\[([^\]]+)\] now\b")
    complete = re.compile(r"\bINFO\s+Executor:\d+ - The script file\[([^\]]+)\] has been executed, "
                          r"and cost: \d+(?:\.\d+)?s, total:(\d+), success:(\d+), failed:(\d+), "
                          r"ignored:(\d+), abnoraml:(\d+)\r?\n\Z")
    keys = ("total", "success", "failed", "ignored", "abnormal")
    current = None
    progress, seen, repeated = {}, set(), set()
    for line in log.splitlines(keepends=True):
        if match := start.search(line):
            current = case_name(match[1])
            if current in seen:
                repeated.add(current)
                progress.pop(current, None)
            seen.add(current)
        elif match := complete.search(line):
            name = case_name(match[1])
            total, *outcomes = map(int, match.groups()[1:])
            if name in progress:
                repeated.add(name)
                progress.pop(name)
            if name == current and name in selected and name not in repeated and total == sum(outcomes):
                progress[name] = dict(zip(keys, (total, *outcomes)))
            current = None
    return progress


def comment_only_files(case_root, paths):
    """Recognize only blank lines and plain line comments, excluding tester tags."""
    comment = re.compile(r"[ \t]*--(?![ \t]*@)(?:[ \t].*)?")
    return {str(path.relative_to(case_root)) for path in paths
            if all(not line.strip(" \t") or comment.fullmatch(line)
                   for line in path.read_text().splitlines())}


def assess(entries, expected, timed_out, exit_code, skipped=(), *, tester_log="", comment_only=()):
    summary = next((entry for entry in entries if entry["file"] == "SUMMARY"), None)
    files = [entry for entry in entries if entry["file"] != "SUMMARY"]
    names = {case_name(entry["file"]) for entry in files}
    missing = sorted(set(expected) - names)
    count_keys = ("total", "success", "failed", "ignored", "abnormal")
    complete_report = (summary is not None and len(entries) == len(expected) + 1
                       and len(files) == len(expected) and names == set(expected)
                       and all(summary[key] == sum(entry[key] for entry in files) for key in count_keys)
                       and all(entry["total"] == sum(entry[key] for key in count_keys[1:])
                               for entry in entries))
    no_statements = set()
    # The pinned tester also exits 1 after writing a complete mismatching report.
    comparison_exit = (exit_code == 1 and complete_report and bool(summary["failed"] or summary["abnormal"])
                       and re.search(r"\bINFO\s+Tester:\d+ - The test report has been generated "
                                     r"in files\[report\.txt,report\.xml\]\.\r?\n"
                                     r"[^\r\n]*\bERROR\s+Tester:\d+ - The execution success rate is "
                                     r"\d+%, and less than config value \d+%,this test fail\.\r?\n\Z",
                                     tester_log))
    if comment_only and complete_report and not timed_out and (exit_code == 0 or comparison_exit):
        completed = completed_files(tester_log, set(comment_only) & set(expected))
        for entry in files:
            name = case_name(entry["file"])
            if name in completed and name not in skipped and all(
                    value == entry[key] == 0 for key, value in completed[name].items()):
                no_statements.add(name)
    unexecuted = sorted([*missing, *[entry["file"] for entry in files
                  if entry["success"] + entry["failed"] == 0
                  and (entry["abnormal"] or not entry["total"])
                  and case_name(entry["file"]) not in skipped
                  and case_name(entry["file"]) not in no_statements]])
    status = "blocked"
    if summary and (summary["failed"] or summary["abnormal"]):
        status = "failed"
    elif (complete_report and summary["success"] > 0 and not unexecuted
          and not timed_out and exit_code == 0):
        status = "passed"
    result = {"summary": summary, "files": files, "unreported_files": missing,
              "unexecuted_files": unexecuted, "no_statement_files": sorted(no_statements), "status": status}
    if timed_out:
        result["completed_before_timeout"] = completed_files(tester_log, set(missing))
    return result


def stop(process):
    if process.poll() is None:
        os.killpg(process.pid, signal.SIGTERM)
        try:
            process.wait(timeout=8)
        except subprocess.TimeoutExpired:
            os.killpg(process.pid, signal.SIGKILL)
            process.wait()


def wait_for_server(process, log_path, timeout=15):
    """Only the gateway's readiness message from a live process is an address."""
    deadline = time.monotonic() + timeout
    with log_path.open() as log:
        while time.monotonic() < deadline:
            line = log.readline()
            if process.poll() is not None:
                break
            ready = re.search(r"mo-rust local-alpha listening on 127\.0\.0\.1:([1-9]\d*);", line)
            if ready and int(ready.group(1)) <= 65535:
                return int(ready.group(1))
            if not line:
                time.sleep(0.02)
    raise RuntimeError("mors startup failed: " + log_path.read_text().strip())


def copy_fixture_tree(source, destination):
    """Copy test inputs privately; use macOS copy-on-write where available."""
    if destination.exists() or destination.is_symlink():
        raise FileExistsError(f"fixture destination already exists: {destination}")
    if sys.platform == "darwin":
        # cp -c clones on supported filesystems and copies otherwise. Never use
        # hard links: the tester may remove or modify files in its workspace.
        try:
            result = subprocess.run(["/bin/cp", "-RcpL", str(source), str(destination)],
                                    stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        except OSError:
            result = None
        if result is not None and result.returncode == 0:
            return
        # Both destinations are created inside our fresh temporary workspace.
        # Remove only a partial copy before reverting to the portable path.
        if destination.is_symlink():
            destination.unlink()
        elif destination.exists():
            shutil.rmtree(destination)
    shutil.copytree(source, destination)


def session_fixture_password(selection, fixture_user, *, domain=False):
    """Use the explicit credential for the built-in user on a disposable server."""
    if fixture_user not in {"root", "dump"} or not (selection.is_file() or (domain and selection.is_dir())):
        raise ValueError("session fixture requires one case file and root or dump")
    users = {fixture_user, f"sys:{fixture_user}", f"sys:{fixture_user}:moadmin"}
    passwords = set()
    paths = case_files(selection.resolve(), ".") if selection.is_dir() else [selection]
    for path in paths:
        for line in path.read_text().splitlines():
            line = line.strip()
            if not line.startswith("-- @session:"):
                continue
            content = line[len("-- @session:"):].removesuffix("{")
            fields = {}
            for part in content.split("&"):
                if part.startswith(("user=", "password=")):
                    key, value = part.split("=", 1)
                    fields[key] = value
            if fields.get("user") in users and fields.get("password"):
                passwords.add(fields["password"])
    if len(passwords) != 1:
        raise ValueError("case must contain exactly one explicit password for the chosen system user")
    password = passwords.pop()
    if not re.fullmatch(r"[a-zA-Z0-9_.-]+", password):
        raise ValueError("session fixture password contains unsupported characters")
    return password


def external_endpoint(value):
    """Restrict external tester targets to an explicit non-6001 loopback endpoint."""
    host, separator, raw_port = value.rpartition(":")
    if host not in {"127.0.0.1", "localhost"} or not separator or not raw_port.isdigit():
        raise ValueError("external address must be 127.0.0.1:port or localhost:port")
    port = int(raw_port)
    if not 1 <= port <= 65535 or port == 6001:
        raise ValueError("external address must use a valid non-6001 port")
    return host, port


def run(args):
    source, tester = args.mo_source.resolve(), args.tester_source.resolve()
    allow_local_infile = getattr(args, "allow_local_infile", False)
    binary = getattr(args, "binary", ROOT / "bin/mors").resolve()
    external_address = getattr(args, "external_address", None)
    external_password_env = getattr(args, "external_password_env", None)
    external_binary_sha256 = getattr(args, "external_binary_sha256", None)
    external_image_id = getattr(args, "external_image_id", None)
    external = bool(external_address)
    if external and allow_local_infile:
        raise ValueError("LOCAL fixture uploads require a disposable server started by this runner")
    if external and (not external_password_env or not external_binary_sha256):
        raise ValueError("external target requires password env and frozen binary SHA256")
    if not external and (external_password_env or external_binary_sha256 or external_image_id):
        raise ValueError("external target options require --external-address")
    if external and not re.fullmatch(r"[0-9a-f]{64}", external_binary_sha256):
        raise ValueError("external binary SHA256 must be 64 lowercase hexadecimal characters")
    expected = tomllib.loads((ROOT / "upstream/matrixone.toml").read_text())["commit"]
    if checked(["git", "rev-parse", "HEAD"], source) != expected:
        raise ValueError("MO source revision differs from upstream/matrixone.toml")
    if checked(["git", "rev-parse", "HEAD"], tester) != TESTER_REVISION:
        raise ValueError("tester source revision differs from pinned revision")
    if not (tester / "target/classes/io/mo/Tester.class").is_file():
        raise ValueError("compile the pinned tester first: mvn -q -DskipTests compile")
    builtins = re.search(r"^builtindb:\s*([^\r\n#]+)", (tester / "run.yml").read_text(), re.M)
    if not builtins:
        raise ValueError("pinned tester built-in database list missing")
    builtin_databases = ["default", *[name.strip() for name in builtins.group(1).split(",")]]
    if any(not re.fullmatch(r"[a-zA-Z0-9_]+", name) for name in builtin_databases):
        raise ValueError("invalid tester built-in database name")
    case_root = source / "test/distributed/cases"
    files = case_files(case_root, args.scope)
    selection = (case_root / args.scope).resolve()
    if not files:
        raise ValueError("scope has no SQL/test cases")
    password_from_session = getattr(args, "fixture_password_from_session", False)
    if external:
        fixture_password = os.environ.get(external_password_env, "")
        if not fixture_password:
            raise ValueError("external password environment variable is missing or empty")
    else:
        fixture_password = (session_fixture_password(selection, args.fixture_user,
                                                     domain=getattr(args, "domain_session_fixture", False))
                            if password_from_session else "synthetic-regression-only")
    # The upstream runner can execute host shell tags. This suite has none; reject future additions.
    for path in files:
        if re.search(r"^\s*--\s*@system\b", path.read_text(), re.M):
            raise ValueError(f"host command requires separate isolated execution: {path.relative_to(case_root)}")
    case_digest = case_result_digest(case_root, files)
    output = ROOT / "target/mo-regression" / args.label
    output.mkdir(parents=True, exist_ok=False)
    manifest = {"mo_revision": expected, "tester_revision": TESTER_REVISION,
                "scope": args.scope, "case_files": len(files), "case_result_sha256": case_digest,
                "metadata_compared": True, "known_issue_blocks_ignored": True,
                "binary_sha256": external_binary_sha256 if external else hashlib.sha256(binary.read_bytes()).hexdigest(),
                "external_address": external_address if external else None,
                "external_image_id": external_image_id if external else None,
                "tester_builtin_databases": builtin_databases,
                "java": "see java-version.txt", "fixture_user": args.fixture_user,
                "fixture_password_source": "external-env" if external else ("case-session" if password_from_session else "synthetic"),
                "transaction_isolation": args.transaction_isolation,
                "driver_timezone": "UTC", "socket_timeout_ms": 6000,
                "allow_local_infile": allow_local_infile}
    compiled = hashlib.sha256()
    for artifact in sorted((tester / "target/classes").rglob("*.class")) + sorted((tester / "lib").glob("*.jar")):
        compiled.update(str(artifact.relative_to(tester)).encode() + b"\0")
        compiled.update(artifact.read_bytes())
    manifest["tester_classes_and_jars_sha256"] = compiled.hexdigest()
    tester_diff = checked(["git", "diff", "--binary", "HEAD"], tester)
    (output / "tester.patch").write_text(tester_diff + "\n")
    manifest["tester_diff_sha256"] = hashlib.sha256(tester_diff.encode()).hexdigest()
    version = subprocess.run(["java", "-version"], capture_output=True, text=True, check=True)
    (output / "java-version.txt").write_text(version.stderr)
    # Keep transient source trees outside the Go module: go test/vet ./... may
    # otherwise traverse a case directory while this runner is deleting it.
    with tempfile.TemporaryDirectory(prefix="mors-cases-") as temporary:
        workspace = Path(temporary)
        copy_fixture_tree(case_root, workspace / "cases")
        copy_fixture_tree(source / "test/distributed/resources", workspace / "resources")
        (workspace / "log").mkdir()
        server_log = (output / "server.log").open("w")
        server = None
        if external:
            host, port = external_endpoint(external_address)
            server_log.write(f"external target {host}:{port}; lifecycle owned by mo_compare.py\n")
            server_log.flush()
        else:
            host = "127.0.0.1"
            server_command = [str(binary), "serve", "--data", str(workspace / "data"),
                              "--listen", "127.0.0.1:0", "--user", args.fixture_user,
                              "--transaction-isolation", args.transaction_isolation]
            server = subprocess.Popen(server_command,
                                      env=dict(os.environ, MORS_PASSWORD=fixture_password),
                                      stdout=subprocess.DEVNULL, stderr=server_log, text=True,
                                      start_new_session=True)
        try:
            # Drain all server diagnostics into a file; a full unread stderr pipe
            # must not deadlock a large malformed-protocol regression.
            if server is not None:
                port = wait_for_server(server, output / "server.log")
            local_infile_parameter = '    allowLoadLocalInfile: "true"\n' if allow_local_infile else ""
            (workspace / "mo.yml").write_text(f'''jdbc:
  driver: "com.mysql.cj.jdbc.Driver"
  server:
    - addr: "{host}:{port}"
  database:
    default: ""
  paremeter:
    continueBatchOnError: "false"
    useServerPrepStmts: "true"
    alwaysSendSetIsolation: "false"
    useLocalSessionState: "true"
    autoReconnect: "false"
{local_infile_parameter}    serverTimezone: "UTC"
    connectTimeout: 2000
    socketTimeout: 6000
user:
  name: "{args.fixture_user}"
  password: {json.dumps(fixture_password)}
  sysuser: "{args.fixture_user}"
  syspass: {json.dumps(fixture_password)}
debug:
  serverIP: "{host}"
  port: 0
''')
            (workspace / "run.yml").write_text('path: "cases/"\nmethod: "run"\nrate: 100\n'
                                                f'builtindb: {",".join(builtin_databases)}\n'
                                                'outfiles: "mors-tester-out"\nwaittime: 2000\n')
            shutil.copy2(tester / "log4j.properties", workspace)
            jars = [p for p in sorted((tester / "lib").glob("*.jar")) if not p.name.startswith("mo-tester-")]
            classpath = os.pathsep.join(map(str, [workspace, tester / "target/classes", *jars]))
            command = ["java", "-Xms32m", "-Xmx256m", "-XX:ActiveProcessorCount=2",
                       f"-Dconf.yml={workspace / 'mo.yml'}", f"-Drun.yml={workspace / 'run.yml'}",
                       "-cp", classpath, "io.mo.Tester", f"path={Path('cases') / args.scope}",
                       "method=run", "rate=100", "ignore", f"resource={workspace / 'resources'}"]
            started = time.monotonic()
            with (output / "tester.log").open("w") as log:
                process = subprocess.Popen(command, cwd=workspace, stdout=log, stderr=subprocess.STDOUT,
                                           text=True, start_new_session=True)
                try:
                    process.wait(timeout=args.timeout)
                    manifest["timed_out"] = False
                except subprocess.TimeoutExpired:
                    manifest["timed_out"] = True
                finally:
                    stop(process)
                manifest["tester_exit_code"] = process.returncode
            manifest["seconds"] = time.monotonic() - started
            for name in ["report.txt", "error.txt", "success.txt"]:
                path = workspace / "report" / name
                if path.exists():
                    (output / name).write_text(path.read_text().replace(str(workspace), "<workspace>"))
            report = output / "report.txt"
            errors = output / "error.txt"
            (output / "first-mismatches.json").write_text(json.dumps(
                first_mismatches(errors.read_text()) if errors.exists() else [], indent=2) + "\n")
            report_text = report.read_text() if report.exists() else ""
            entries = parse_report(report_text)
            log_text = (output / "tester.log").read_text()
            skipped, file_errors, global_errors = tester_events(log_text)
            manifest["result_parser_diagnostics"] = [line for line in log_text.splitlines()
                                                     if "ResultParser:" in line]
            comment_only = (comment_only_files(case_root, files)
                            if report_text.endswith("\n") and not (
                                file_errors or global_errors or manifest["result_parser_diagnostics"])
                            else ())
            manifest.update(assess(entries, [str(p.relative_to(case_root)) for p in files],
                                   manifest["timed_out"], manifest["tester_exit_code"], skipped,
                                   tester_log=log_text, comment_only=comment_only))
            manifest["upstream_skipped_files"] = skipped
            manifest["file_infrastructure_errors"] = file_errors
            manifest["global_infrastructure_errors"] = global_errors
            manifest["infrastructure_errors"] = infrastructure_errors(log_text)
            if manifest["status"] == "passed" and (manifest["result_parser_diagnostics"] or manifest["infrastructure_errors"]):
                manifest["status"] = "blocked"
        except Exception as error:
            manifest.update(status="blocked", error=f"{type(error).__name__}: {error}",
                            summary=None, files=[], unreported_files=[str(p.relative_to(case_root)) for p in files],
                            unexecuted_files=[str(p.relative_to(case_root)) for p in files],
                            result_parser_diagnostics=[], infrastructure_errors=[])
        finally:
            if server is not None:
                stop(server)
            server_log.close()
    (output / "summary.json").write_text(json.dumps(manifest, indent=2) + "\n")
    compact = {k: v for k, v in manifest.items() if k not in
               {"files", "unreported_files", "unexecuted_files", "result_parser_diagnostics", "infrastructure_errors"}}
    for key in ["unreported_files", "unexecuted_files", "result_parser_diagnostics", "infrastructure_errors"]:
        compact[key + "_count"] = len(manifest[key])
    if not getattr(args, "quiet", False):
        print(json.dumps(compact, indent=2))
        print(f"Evidence: {output}")
    return 0 if manifest["status"] == "passed" else 1


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--mo-source", type=Path, required=True)
    parser.add_argument("--tester-source", type=Path, default=ROOT / "target/mo-tester")
    parser.add_argument("--binary", type=Path, default=ROOT / "bin/mors")
    parser.add_argument("--external-address", help="existing isolated loopback server on a non-6001 port")
    parser.add_argument("--external-password-env", help="environment variable containing the external fixture password")
    parser.add_argument("--external-binary-sha256", help="frozen Linux binary hash for an external container")
    parser.add_argument("--external-image-id", help="frozen image ID for an external container")
    parser.add_argument("--scope", default=".")
    parser.add_argument("--fixture-user", choices=["fixture", "root", "dump"], default="fixture",
                        help="bootstrap identity in the disposable server")
    parser.add_argument("--fixture-password-from-session", action="store_true",
                        help="for one case file, use its explicit root/dump session fixture password")
    isolation_argument(parser)
    parser.add_argument("--allow-local-infile", action="store_true",
                        help="allow the isolated tester to upload its local fixture files")
    parser.add_argument("--label", required=True, type=lambda value: value if re.fullmatch(r"[a-zA-Z0-9_-]+", value) else parser.error("invalid label"))
    parser.add_argument("--timeout", type=int, default=180)
    raise SystemExit(run(parser.parse_args()))
