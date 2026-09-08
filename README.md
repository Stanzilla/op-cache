# op-cache

Cache 1Password CLI secret reads in a local, per-user daemon. Cache misses run
`op read` in the requesting client's desktop session. Cache hits do not call
1Password.

## Install

```sh
cargo install --path . --locked
```

Version 0.3 uses protocol 2 and a private runtime directory. Before replacing an
older binary, stop its daemon with that binary. Do not infer daemon health from
its PID file. Version 0.3 `status` checks the socket and protocol. An incompatible
live endpoint requires an explicit restart and is never silently replaced.

For the local setup with `~/.local/bin` ahead of Cargo on PATH, use
`scripts/install-local.sh` for future updates. It builds first, stops the current
cache, saves the previous binary, installs atomically, and points the Cargo path
to the same binary. This keeps installed copies aligned. It refuses automatic
migration from the older 0.1/0.2 daemon.

## Use

Inject only the references a command needs:

```sh
op-cache run --account my.1password.com \
  --secret API_TOKEN=op://VAULT/ITEM/FIELD -- ./my-command
```

Repeat `--secret` for multiple variables. Duplicate references resolve once and
reads stop at the first failure. The child starts only after every selected
reference resolves. Arguments and unrelated environment values retain their
original bytes. Secret fields must be UTF-8 and cannot contain NUL when injected
into environment variables. Leading and trailing whitespace are preserved.

Without `--secret`, `run` supports existing environments containing `op://`
values. Explicit selection avoids resolving unrelated references. `run` replaces
itself with the child and preserves the child's exit status. It does not mask
child output: do not use `env`, `printenv`, or token-printing commands to test it.

```sh
op-cache doctor --json   # configuration, versions, health, and PID consistency
op-cache status         # checks the actual daemon connection
op-cache stats --json    # hits, misses, backend calls, failures, and other counters
op-cache refresh op://VAULT/ITEM/FIELD --account my.1password.com
op-cache clear          # invalidate all cached values and pending reads
op-cache stop           # stop the daemon through its socket
```

`doctor`, `status`, `stats`, `clear`, and `stop` never start a daemon or read a
secret. `refresh` invalidates and reloads one authentication-scoped reference
without printing its value. Use it once after token rotation or a stale-token
failure. `read REFERENCE` prints the secret to stdout; capture that output only
when the caller needs the value.

## Configuration

Default config paths:

- macOS: `~/Library/Application Support/op-cache/config.yaml`
- Linux: `~/.config/op-cache/config.yaml` (or the XDG config directory)

`OP_CACHE_CONFIG` selects an explicit file. A missing explicit file, unknown key,
or invalid value is an error. Missing default configuration uses these defaults:

```yaml
# socket_path: /tmp/op-cache-<effective-uid>/cache.sock
op_path: op
op_timeout_seconds: 60
rpc_timeout_seconds: 1
queue_timeout_seconds: 120
failure_retry_seconds: 3
max_concurrent_reads: 1
ttl_seconds: 86400
max_entries: 1000
```

The runtime directory must be owned by the current user with mode 0700. The
socket, log, PID, and lock files use mode 0600. Use an absolute `op_path` to avoid
PATH differences. Restart the daemon after changing its cache or timeout limits;
`doctor` reports the running daemon's effective settings.

## Reliability and authentication

Concurrent reads of the same reference share one result. A global read limit
(default one) prevents several different cold references from opening concurrent
1Password requests. Backend failures have a short retry cooldown. Queue, RPC,
startup, and backend waits are bounded. Timeout or cancellation terminates the
backend process group and reaps the child. Clear and refresh invalidate pending
leases, so an old read cannot refill an invalidated entry.

Cache identity includes the reference, explicit account (or `OP_ACCOUNT`),
backend/config paths, and a digest of relevant authentication environment.
Implicit desktop account-selection metadata is also included. Mixed service
account and Connect credentials, or account selection with either, are rejected.
Prefer a stable account and reference across commands. OTP references using
`?attribute=otp` are read each time and are not cached.

A cold read can still require normal 1Password authorization. An agent's command
approval and filesystem/socket sandbox are separate controls. `op-cache` does
not bypass them. Use a stable command form and narrow read-command rules where
supported. Never blanket-allow `op-cache run`, since it can execute any child.

## Data handling

Values live in daemon memory; op-cache does not persist cache contents. This is
not a guarantee against OS swap, crash dumps, same-user processes, or a child
that prints or saves a value. Locking 1Password does not revoke values already
cached here; clear or stop the cache when required. Memory is released normally,
not securely zeroized. The default TTL is 24 hours, configurable above.

Backend stderr is withheld and replaced with fixed error classifications. Logs
and diagnostics contain lifecycle information and counters, not secret values.
The socket uses ownership checks and a version handshake; runtime ownership is
locked before socket or PID metadata is published.

## Verify

```sh
cargo test --locked
cargo clippy --all-targets --locked -- -D warnings
cargo fmt --check
uv run --no-project python analysis/probe_reliability.py target/debug/op-cache
```

The tests use isolated runtime directories and fake backends. They cover process
cancellation, concurrency, authentication identity, invalidation, data fidelity,
protocol deadlines, and safe startup. They do not read real credentials.

## License

MIT
