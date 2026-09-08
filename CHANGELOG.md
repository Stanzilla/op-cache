# Changelog

## 0.3.0

- Add explicit `run --secret NAME=REFERENCE`, targeted `refresh`, and safe `doctor` diagnostics.
- Isolate cache entries by account, backend, config, and authentication context.
- Serialize cold reads by default, coalesce concurrent reads, and share a short failure cooldown.
- Bound startup, queue, backend, and protocol waits. Kill and reap backend process groups on cancellation.
- Invalidate pending reads during clear and refresh so old results cannot refill the cache.
- Preserve whitespace, arguments, and unrelated environment bytes. Reject unsupported binary secret fields.
- Use a private per-user runtime directory, exclusive ownership, safe runtime files, and protocol 2 health checks.
- Track the actual daemon worker through startup; require a completed handshake before releasing it.
- Withhold raw backend error output and add operational counters.

Upgrade: stop the old daemon with its matching binary before replacement. The
socket default and wire protocol changed. Cached values are not migrated.

## 0.2.0

### Added
- `--account` flag on `read` and `run` subcommands to target a specific 1Password account.
- Ambient `OP_ACCOUNT` environment variable is now included in cache key computation, preventing cross-account cache collisions.

### Fixed
- Cache entries are now partitioned by effective account (explicit `--account` or `OP_ACCOUNT` env var), fixing a bug where the same reference on different accounts could return a stale secret from the wrong account.

## 0.1.0

- Initial release: daemon-based caching proxy for `op read`, with `read`, `run`, `status`, `stats`, `clear`, and `stop` subcommands.
