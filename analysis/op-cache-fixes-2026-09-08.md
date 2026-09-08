# op-cache fixes applied, 8 September 2026

The source fixes and local setup changes are installed. The original
`op-cache-system-review-2026-09-08.md` is a historical record of the defects
before this work. Source branch: `single-flight-resolve`.

## Source and installation

Installed version: **0.3.0**, protocol **2**, build `f60adf081819-dirty`.

SHA-256 of both the release artifact and installed binary:
`5c71fbeb40cc536dd9beb0889bec84a43f81cd6ded018a2dc10105577bfdfbc4`.

The stable binary is `/Users/b.staneck/.local/bin/op-cache`. The Cargo binary path
now points to it. The old repository-target symlink was replaced. The old daemon
was identified through its socket peer PID, shut down, and verified stopped.
Its stale PID file was not used to select a process. Cached values were not
migrated. The new daemon is healthy and uses the private runtime directory.

| Problem | Applied fix |
| --- | --- |
| Duplicate daemon damaged PID/log metadata | Exclusive runtime ownership before publishing metadata; health and stop use the socket |
| Backend process survived timeout | Client-owned process group, bounded reads, signal handling, kill and reap |
| Daemon could outlive failed startup | Bounded launcher ownership, retained process group, protocol readiness, cleanup on failure |
| Long-lived consumer could inherit a zombie | Fork before Tokio, reap the intermediate launcher, reparent the daemon |
| Clear could refill from an old pending read | Atomic cache and lease invalidation; pending clients cancel |
| Authentication contexts shared cache values | Account, backend/config paths, and authentication namespace isolation |
| Many cold references started simultaneous op calls | Default global concurrency one, same-reference coalescing, short failure cooldown |
| Unrelated environment references caused extra reads | Explicit, repeatable `run --secret NAME=REFERENCE` |
| Secret whitespace and environment bytes changed | Exact UTF-8 value preservation and `OsString` passthrough; explicit unsupported-data errors |
| RPC and startup could wait without a limit | Separate bounded startup, health, queue, and resolution waits |
| Invalid explicit configuration fell back silently | Strict configuration parsing and range checks |
| Shared runtime names and permissive metadata | User-owned 0700 directory, 0600 metadata, safe file and peer checks |
| Stale token recovery cleared everything | Targeted `refresh` with no value output |
| Diagnostics could misstate health or expose errors | Protocol/build identity, useful counters, fixed backend error classifications |

`README.md` and `CHANGELOG.md` describe the new behavior and migration. The local
installer at `scripts/install-local.sh` keeps future binary updates aligned. The
plugin command helper source is in `scripts/plugin-command.py`.

## Local shell and agent setup

- `glab-cached` and `agent-cached` use the existing plugin account and item IDs,
  then inject through op-cache. Real executables use absolute paths. Plugin-generated
  files remain unchanged.
- `gitlab-token` keeps its wrong-service PAT-prefix guard. It still prints a
  credential and is only for callers that capture its output.
- Help/version commands do not fetch credentials. The Python launcher uses uv
  with temporary cache storage so normal workspace sandboxes can run it.
- New interactive and non-interactive zsh sessions route `glab`, `agent`, and
  `cursor-agent` through those wrappers. Existing shells need to source
  `~/.config/op-cache/shell.zsh` or be reopened.
- The canonical op-cache skill was rewritten around explicit injection, safe
  diagnostics, targeted refresh, and bounded recovery. Codex and Claude link to
  it; Copilot uses the shared skills directory.
- Codex, Claude, and Copilot instructions now use the same workflow. The shared
  glab skill no longer recommends a title-based token reference or full clear
  after every 401.
- Codex has narrow diagnostic and GitLab-read rules plus exact output-free
  refresh rules for the two configured credentials. Policy checks confirmed
  that arbitrary children, MR creation, API POST, and unrelated refreshes do
  not match the new rules. Existing unrelated rules were preserved.
- Claude has matching GitLab-read permissions; its existing permissions remain.
  New shell `copilot` invocations use `copilot-cached` to pass narrow read rules
  through the supported CLI flags. Other Copilot options remain available.
- Native config pins `/opt/homebrew/bin/op`, a 60-second backend timeout, and one
  concurrent cold read. The global Codex sandbox configuration was not widened.

Backups of replaced files and the old binary are under:
`/Users/b.staneck/.local/share/op-cache/backups/20260908-145518`.
The newly created local files are the cached command launchers, the shared Python
helper, `~/.config/op-cache/shell.zsh`, the native op-cache config, and the Claude
skill link. They are separate from the backups of pre-existing files.

## Validation

- `cargo test --locked`: **29 integration tests passed**.
- `cargo clippy --all-targets --locked -- -D warnings`: passed.
- `cargo fmt --check`, shell syntax, and `git diff --check`: passed.
- Original isolated reliability probe against the installed binary: **zero
  defects across all seven defect checks**. Eight distinct references reached
  peak backend concurrency one; three immediate failures caused one backend call.
- Independent focused review found no remaining material issue in backend error
  handling or daemon lifecycle.
- Wrapper checks passed for wrong-item rejection, exact token passthrough,
  help without authentication, and normal shell routing.
- Shared skill validator passed and discovery links were checked.
- Real GitLab authenticated GET requests and Cursor credential injection passed.
  Warm reads passed for both. No credential values were displayed or persisted.
- Fake cold and warm reads passed in a normal Codex workspace sandbox. The actual
  installed GitLab wrapper also passed an authenticated warm read there after
  fixing the uv cache-directory restriction.

## Verified platform boundary

A real cold read inside Codex's workspace sandbox cannot connect to the
1Password desktop app on this machine. The same reference succeeds outside that
sandbox. Allowing the observed 1Password Unix socket did not remove the failure;
no broader sandbox change was applied.

The skill now directs an agent to use the scoped execution-permission flow for
one exact `refresh REFERENCE --account ACCOUNT`, then retry the consumer once.
The configured GitLab and Cursor refresh forms have saved allow rules and print
no values. This path still depends on the calling task exposing its normal
permission mechanism. A full new-agent approval UI cycle was not exercised here.
[Official Codex permission guidance](https://learn.chatgpt.com/docs/permissions)
describes the distinction between command permissions and sandbox access.

Normal 1Password authorization can still be required for a cold reference.
The work removes unnecessary backend calls and broken recovery, but does not
claim zero biometric prompts across sessions. Locking 1Password does not revoke
values already held by this cache. No biometric prompt count was measured.
