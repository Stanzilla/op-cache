"""Isolated op-cache behavior probes. Uses fake secrets and a fake op binary only.
Run: uv run --no-project python analysis/probe_reliability.py [binary]
A detected defect produces exit code 1. No live cache is contacted.
"""
import contextlib
import json
import os
from pathlib import Path
import socket
import subprocess as sp
import sys
import tempfile
import time

BINARY = str(Path(sys.argv[1] if len(sys.argv) > 1 else "target/debug/op-cache").resolve())
RESULTS = []

def result(name, defect, **details):
    row = {"probe": name, "defect_observed": defect, **details}
    RESULTS.append(row)
    print(json.dumps(row), flush=True)

@contextlib.contextmanager
def fixture(body="printf fixture", timeout=2):
    with tempfile.TemporaryDirectory(prefix="opc-probe-", dir="/tmp") as d:
        root = Path(d)
        op = root / "fake-op"
        op.write_text("#!/bin/sh\n" + body + "\n")
        op.chmod(0o700)
        cfg = root / "config.yaml"
        sock = root / "cache.sock"
        cfg.write_text(f"socket_path: {sock}\nop_path: {op}\nop_timeout_seconds: {timeout}\n")
        env = {k: v for k, v in os.environ.items() if not k.startswith("OP_") and not v.startswith("op://")}
        env.update(OP_CACHE_CONFIG=str(cfg), PROBE_DIR=str(root))
        daemon = sp.Popen([BINARY, "daemon-foreground"], env=env, stdout=sp.DEVNULL, stderr=sp.DEVNULL)
        try:
            wait_for(lambda: sock.exists())
            yield root, env, daemon
        finally:
            daemon.terminate()
            try: daemon.wait(timeout=2)
            except sp.TimeoutExpired: daemon.kill(); daemon.wait()

def wait_for(check, timeout=3):
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        if check(): return
        time.sleep(0.01)
    raise RuntimeError("fixture did not become ready")

def run(env, *args, **kwargs):
    return sp.run([BINARY, *args], env=env, capture_output=True, timeout=4, **kwargs)

# A rejected second daemon must not damage the first daemon's status or stop.
with fixture() as (root, env, daemon):
    before = run(env, "status").stdout.decode().strip()
    rejected = run(env, "daemon-foreground")
    after = run(env, "status").stdout.decode().strip()
    stopped = run(env, "stop").stdout.decode().strip()
    result("second_daemon_corrupts_pid", "not running" in after and daemon.poll() is None,
           status_before=before, status_after=after, stop_result=stopped, real_daemon_alive=daemon.poll() is None)

# A timed out fake op must not survive the caller's completed error response.
body = 'printf "%s" "$$" > "$PROBE_DIR/child.pid"; sleep 2; printf done > "$PROBE_DIR/late"; printf fixture'
with fixture(body, timeout=1) as (root, env, daemon):
    output = run(env, "read", "op://fixture/item/timeout")
    pid = int((root / "child.pid").read_text())
    try: os.kill(pid, 0); alive = True
    except ProcessLookupError: alive = False
    time.sleep(2.0)
    result("timeout_leaves_op_alive", alive and (root / "late").exists(),
           client_failed=output.returncode != 0, child_alive_after_timeout=alive, child_completed_after_timeout=(root / "late").exists())

# Clear during a blocked read must not allow that older read to refill the cache.
body = 'printf run >> "$PROBE_DIR/calls"; touch "$PROBE_DIR/started"; while [ ! -f "$PROBE_DIR/release" ]; do sleep 0.01; done; printf old-fixture'
with fixture(body) as (root, env, daemon):
    reader = sp.Popen([BINARY, "read", "op://fixture/item/clear"], env=env, stdout=sp.PIPE, stderr=sp.PIPE)
    wait_for(lambda: (root / "started").exists())
    cleared = run(env, "clear")
    (root / "release").touch()
    reader.communicate(timeout=3)
    second = run(env, "read", "op://fixture/item/clear")
    calls = (root / "calls").read_text().count("run")
    result("clear_allows_old_read_to_refill", calls == 1 and second.stdout == b"old-fixture", clear_succeeded=cleared.returncode == 0, op_calls=calls)

# Independent refs are not single-flighted into one authorization operation.
body = 'touch "$PROBE_DIR/active-$$"; ls "$PROBE_DIR"/active-* | wc -l >> "$PROBE_DIR/parallel"; sleep 0.25; rm "$PROBE_DIR/active-$$"; printf fixture'
with fixture(body) as (root, env, daemon):
    env.update({f"PROBE_REF_{i}": f"op://fixture/item/field{i}" for i in range(8)})
    output = run(env, "run", "--", "/usr/bin/true")
    counts = [int(s) for s in (root / "parallel").read_text().split()]
    result("distinct_refs_launch_parallel_op", None, child_succeeded=output.returncode == 0, op_calls=len(counts), peak_parallel=max(counts))

# Failed resolutions are shared only while pending. Sequential retries re-execute op.
with fixture('printf run >> "$PROBE_DIR/calls"; printf unavailable >&2; exit 1') as (root, env, daemon):
    for _ in range(3): run(env, "read", "op://fixture/item/failure")
    result("sequential_failures_retry_op", None, op_calls=(root / "calls").read_text().count("run"))

# Authentication context changes are absent from the key when no account is explicit.
with fixture('printf "%s" "$OP_CONFIG_DIR"') as (root, env, daemon):
    a = run(dict(env, OP_CONFIG_DIR="fixture-account-a"), "read", "op://fixture/item/context")
    b = run(dict(env, OP_CONFIG_DIR="fixture-account-b"), "read", "op://fixture/item/context")
    result("implicit_auth_context_reuses_cache", a.stdout == b.stdout, second_context_received_first_value=a.stdout == b.stdout)

# Exact secret bytes must survive a read, including trailing spaces.
with fixture("printf 'fixture  '") as (root, env, daemon):
    output = run(env, "read", "op://fixture/item/whitespace")
    result("trailing_whitespace_lost", output.stdout != b"fixture  ", expected_bytes=9, actual_bytes=len(output.stdout))

# No-reference passthrough must preserve non-UTF8 environment bytes.
with fixture() as (root, env, daemon):
    byte_env = {os.fsencode(k): os.fsencode(v) for k, v in env.items()}
    byte_env[b"PROBE_NON_UTF8"] = b"\xff"
    output = run(byte_env, "run", "--", "/bin/sh", "-c", 'test "${PROBE_NON_UTF8+x}" = x')
    result("passthrough_drops_non_utf8_env", output.returncode != 0, child_returncode=output.returncode)

# A connectable socket which never answers should produce a bounded health error.
with tempfile.TemporaryDirectory(prefix="opc-hang-", dir="/tmp") as d:
    root = Path(d)
    sock = socket.socket(socket.AF_UNIX)
    sock.bind(str(root / "cache.sock")); sock.listen(8)
    (root / "cache.pid").write_text(str(os.getpid()))
    cfg = root / "config.yaml"
    cfg.write_text(f"socket_path: {root / 'cache.sock'}\nop_timeout_seconds: 1\n")
    env = dict(os.environ, OP_CACHE_CONFIG=str(cfg))
    client = sp.Popen([BINARY, "stats"], env=env, stdout=sp.PIPE, stderr=sp.PIPE)
    try:
        client.communicate(timeout=2)
        result("rpc_has_no_response_deadline", False)
    except sp.TimeoutExpired:
        client.kill(); client.communicate()
        result("rpc_has_no_response_deadline", True, still_waiting_after_seconds=2, op_timeout_seconds=1)
    finally: sock.close()

print(json.dumps({"binary": BINARY, "defects_observed": sum(r["defect_observed"] is True for r in RESULTS)}))
sys.exit(1 if any(r["defect_observed"] is True for r in RESULTS) else 0)
