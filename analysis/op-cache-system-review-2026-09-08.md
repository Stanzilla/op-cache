# op-cache system review, 8 September 2026

The largest gains will come from fixing daemon recovery and making cached authentication the normal command path. The current branch improves concurrent reads and desktop session handling, but it still has reproducible defects. The global skill also does not reach every agent, and its recommended shell syntax makes reusable Codex approvals difficult.

**Scope and limits.** Reviewed all Rust source files, integration tests, README, the two custom commits, installed binaries, runtime socket/PID metadata, shell startup and 1Password plugin wrappers, Codex settings and execution rules, Claude/Copilot settings and global instructions, and relevant shared skills. Checked official documentation for agent skill discovery, approval rules, and 1Password sessions. No real secret was read, no account was enumerated, and no biometric approval was requested. The precise historical number of prompts was not measured. This report distinguishes observed local defects from likely contributors to those prompts.

Only this report and the isolated probe script were added. Application source, installed binaries, global skills, and permission settings were not changed. Cargo built the debug target and fetched locked dependencies. The initial live `stats` inspection invoked the current startup logic, which can itself attempt a duplicate daemon and change PID/log metadata. All subsequent failure probes used separate temporary sockets and fake secret values. The live cache was not cleared or stopped.

**Current setup.** The branch is `single-flight-resolve`, at `f60adf08181953080d012d6e2c9fdac856a28d0b`, and was clean before the analysis. Its custom commits are `3000567` (coalesce concurrent reads) and `f60adf0` (run the actual 1Password read in the requesting client). These changes address real problems and should be retained.

The shell finds a mise shim first, followed by `~/.local/bin/op-cache`, which links to this repository's release binary. `~/.cargo/bin/op-cache` also exists. Both real installed files have the same SHA-256 prefix, `e1605f54acb3d448`, and report version 0.2.0. Installed-copy drift is not demonstrated. The mise shim works by fallback here, although `mise which op-cache` reports that the tool is not active. This is confusing discovery behavior, not an observed execution failure. No build or protocol identifier distinguishes the custom releases.

1Password CLI is 2.39.0 and the running desktop app is 8.12.34. There is no op-cache configuration file in either the native macOS Application Support location or `~/.config/op-cache`. The current shell has no `OP_ACCOUNT`, service-account token, or `op://` environment value. Defaults therefore apply: 24-hour TTL, 1,000 entries, 30-second read timeout, and `/tmp/op-cache.sock`. These observations describe this shell, not every process on the machine.

**Findings, in priority order.**

| Priority | Finding and evidence | Effect and recommended change |
| --- | --- | --- |
| 1 | A rejected second daemon overwrites the active PID file. Reproduced with the current source build and installed binary. Live `status` reported stopped while a daemon with PID 34916 served a populated cache; the recorded PID was different. | `status` is false, `stop` does nothing, and later reads can spawn more rejected daemons. Establish exclusive socket ownership before publishing PID/log state. Use a bounded protocol health request for status and stop. |
| 1 | The shell's `glab` and `agent` functions execute `op plugin run`. Verified in the sourced plugin script and an interactive zsh lookup. | Bare calls bypass op-cache and need normal 1Password session authorization. Give frequently used tools a stable cached entry point, with explicit executable paths and reference-only configuration. Keep plugin-generated files out of the customization path. |
| 1 | Codex has no reusable op-cache rule. Its saved rules include two entire `zsh -lc` scripts with environment assignments and command-specific MR text. `execpolicy check` found no match for `op-cache status` or `op-cache run -- glab mr list`. | Small argument changes lose the saved approval. Add explicit reference arguments to the CLI, then use narrowly scoped command rules. Do not grant arbitrary children through a blanket `op-cache run` allow. |
| 1 | A timed-out fake `op` continues executing and writes a marker after the client returns an error. Reproduced in both binaries. | A slow approval can outlive the request, and retries can start additional processes. Keep the child handle, terminate and reap it on timeout/cancellation, and release the resolution lease. |
| 2 | Clearing while a read is pending allows that older read to refill the cache. A second read reused the old fixture with only one underlying `op` call. | The skill's immediate-purge advice is unreliable during in-flight work. Make clear atomic with lease invalidation or a cache generation change, and reject pre-clear completions. |
| 2 | The op-cache skill has a Codex link but no `~/.claude/skills/op-cache` link. Claude does have the shared glab skill. | The general secret-resolution workflow is not installed in Claude's documented personal skill directory. Add a link to the canonical skill and verify discovery. Copilot supports the existing `~/.agents/skills` location. |
| 2 | Requests have no socket response deadline. A connectable endpoint that never replied left `stats` waiting until the probe killed it. | The `op_timeout_seconds` setting does not bound socket operations. Add short health deadlines and separate resolution deadlines, with distinct error codes. |
| 2 | A run with eight distinct references launched eight concurrent fake `op` processes. Three sequential failed reads launched three processes. | Existing coalescing only helps the same reference/account while work is pending. Add a way to resolve only the required references. Evaluate serialized cold authorization per session/account, bounded retry cooldowns, and explicit refresh. Actual biometric prompt count still needs a desktop acceptance check. |

The PID defect starts in [daemon/mod.rs](/Users/b.staneck/projects/personal/op-cache/src/daemon/mod.rs:62): it writes the PID before [server.rs](/Users/b.staneck/projects/personal/op-cache/src/daemon/server.rs:35) rejects an already active socket. [spawn.rs](/Users/b.staneck/projects/personal/op-cache/src/spawn.rs:15) then trusts that damaged PID state. Background duplicate startup also opens the log with `File::create`, truncating useful history. The existing second-daemon test verifies a subsequent read but never checks status or stop, so it misses this failure.

The timeout defect is in [client.rs](/Users/b.staneck/projects/personal/op-cache/src/client.rs:103). Timing out `cmd.output()` does not explicitly kill and reap the child. Increasing the timeout alone would make some prompts easier to answer but would leave this defect intact. After cancellation is correct, make the interactive timeout configurable and report its effective value.

Clear invalidates only the stored values in [cache.rs](/Users/b.staneck/projects/personal/op-cache/src/daemon/cache.rs:160). Pending leases survive and [complete_resolution](/Users/b.staneck/projects/personal/op-cache/src/daemon/cache.rs:124) can insert their values afterwards. Add targeted invalidation as well, so refreshing one expired token does not make all other secrets cold.

**Additional correctness and maintenance issues.**

- Cache identity contains only the literal reference and explicit/effective `OP_ACCOUNT`. Changing a fake `OP_CONFIG_DIR` without an explicit account returned the first context's value. This proves a namespace gap, not that a real wrong-account read occurred. Pin account identity for normal usage. Isolate different authentication modes/configuration directories and reject ambiguous combinations. Account aliases and reference spellings can also create duplicate entries for the same secret.
- `trim_end()` removes trailing secret whitespace. The fixture lost two spaces. Preserve exact bytes, using the real CLI's output controls where needed instead of trimming arbitrary whitespace. Non-UTF8 handling should fail explicitly or use a supported byte path, not silently replace bytes.
- `run` discards non-UTF8 environment entries even when there are no references. The passthrough fixture lost such an entry. Preserve the original `OsString` environment and transform only supported reference values.
- A missing explicit `OP_CACHE_CONFIG` path silently falls back to defaults; unknown YAML settings are also not rejected. Fail clearly for a requested missing config and invalid settings. Display effective configuration in a safe diagnostic command.
- The protocol has no version negotiation despite incompatible custom revisions still reporting 0.2.0. Add protocol/build identity and a clear mismatch error. Do not silently replace a populated daemon during upgrade.
- The fixed shared `/tmp` basename is not a separate directory per user. The observed socket and lock are mode 0600, but PID/log files are mode 0644 and file creation follows links. Move runtime files into an owned mode-0700 directory, validate ownership, and create metadata with restrictive permissions. This is a structural improvement; no local attack was attempted.
- Startup lock acquisition is blocking and has no deadline. Resolution leases have no explicit owner cancellation connection, use the daemon's timeout rather than negotiated client timing, and remain until completion or later expiration activity. Add bounded ownership and deadline handling before automatic retry logic.
- Statistics count an in-flight waiter as a hit even if the shared result fails. Entry count is a cache-maintenance estimate. The observed 20.8% hit rate therefore does not measure prompt savings. Track served hits, coalesced waiters, actual backend calls, backend failures, timeouts, evictions, and last successful resolution separately. Do not include values or raw auth errors in diagnostic output.
- `run` executes the child directly. It does not redact child stdout/stderr. Keep that limitation explicit in the skill; a program that prints its environment still exposes values.

**Why agent approvals repeat.** Codex's persisted default is `workspace-write`, with network access enabled and core environment inheritance. This audit task is unrestricted, so the absence of agent approvals in this task does not validate normal sandbox behavior. The cache socket is shared outside the repository; ordinary sandbox access must be checked in its actual task context. The core environment policy also means an agent cannot assume that every shell's `OP_*` setting is inherited.

The current skill teaches `TOKEN=op://... op-cache run -- command`. Official Codex documentation says shell assignments prevent simple command splitting: the whole shell script can become the rule target. This matches the two saved command-specific rules. A skill supplies instructions; it does not itself grant execution permission. [Codex rules](https://learn.chatgpt.com/docs/agent-configuration/rules).

Claude already allows `Bash(op-cache:*)` globally and uses auto mode. Adding another broad rule would not explain or resolve its remaining prompts. Check the exact wrapped command, any compound shell operations, and the active task's policy. Claude and Copilot already have a global instruction to avoid direct `op` reads; Codex's global AGENTS.md has no corresponding instruction. Align that small rule across agents, then let the skill hold the detailed workflow.

**Why 1Password approvals can still be legitimate.** 1Password authorizes accounts within terminal sessions, expires idle authorization, and revokes authorization when the app locks. A cache hit avoids calling `op`, but a cache miss, different account/reference, direct plugin call, or restarted cache still needs normal access. Keep the client-context change from `f60adf0`: moving reads back into a detached daemon would restore the old session problem. Serialization can reduce concurrent requests, but cannot promise one approval across unrelated terminal sessions. [1Password app integration security](https://www.1password.dev/cli/app-integration-security).

The app's Developer activity view can show which application and command caused an actual request. A later acceptance run should correlate that activity with new backend-call counters. The app integration toggle, lock settings, and historical activity were not inspected in the GUI during this audit. [1Password integration and activity](https://www.1password.dev/cli/app-integration).

**Skill changes to make.** Keep one canonical file at [the existing skill](/Users/b.staneck/.agents/skills/op-cache/SKILL.md), and link agent-specific discovery paths to it. Claude documents `~/.claude/skills`; Copilot accepts `~/.agents/skills`. [Claude skill locations](https://code.claude.com/docs/en/skills), [Copilot customization paths](https://docs.github.com/en/copilot/reference/customization-cheat-sheet).

1. Expand the description to cover obtaining a 1Password-backed CLI/API token, authentication failures, and repeated 1Password prompts. The current description works best when the task already names op-cache or an `op://` reference.
2. Put the working command recipe first. Run help/version discovery once per session, or after a mismatch, rather than making every use start with four discovery commands.
3. Explain that `op-cache run -- op ...` and bare shell plugin functions still call `op`. Use the actual child executable after `--`; do not wrap it in a new interactive shell that restores the plugin functions.
4. Resolve only the references required for the child. Do not export a large global collection of references and resolve all of them for every tool.
5. Pin the same account and stable reference spelling across tools. Describe account selection as literal keying, not canonical identity resolution.
6. Separate an agent execution approval from a 1Password authorization. Neither a cache clear nor a skill reload repairs execution rules.
7. Replace the current clear/restart loop with bounded diagnosis. Check health, preserve warm entries, refresh only the affected reference, and stop repeated retries after the same authorization failure. Until the code is fixed, document the PID inconsistency and in-flight clear limitation.
8. State that diagnostics must not call a bare `read` or inspect secret output. The direct read example should be limited to a known consumer that captures stdout without logging it. Injection does not mask child output.
9. Link provider-specific recipes, such as the glab skill, rather than copying their credentials and commands. Fix the glab skill's Linux-only config-path statement and its unconditional full-cache-clear advice for a 401.
10. Replace the claim that the cache is never written to disk with the precise guarantee that op-cache does not serialize cached values. Ordinary process memory and child behavior are outside that guarantee.

**Proposed CLI shape, not implemented.** Add a reference-only injection option so the command starts with op-cache and has explicit arguments:

```sh
op-cache run --account my.1password.com \
  --secret 'GITLAB_TOKEN=op://VAULT/ITEM/FIELD' -- glab mr list
```

`--secret` should require an `op://` value, reject duplicate or malformed names, and resolve only declared references in explicit mode. Keep the existing scan-environment mode for compatibility. This avoids a shell assignment at the command boundary and makes targeted rules practical. A rule must still include the child command and intended operation; a general executor is not inherently read-only. Verify rule matching against the installed Codex version and a normal sandbox task before changing saved rules. For repeated tool use, a small reviewed wrapper with reference-only configuration is another option. Do not edit the generated 1Password plugin file directly.

Add `doctor --json` with protocol/build identity, effective configuration paths, actual socket health, daemon PID, and aggregate counters. It should neither start a daemon nor read a secret by default. Use protocol health for `status`; let `stop` reach a healthy socket even if the PID file is stale. Add per-reference refresh after clear/lease correctness is fixed.

**Validation and reproduction.**

- `cargo test --locked`: 17 unit tests and 4 integration tests passed on the first complete run.
- `cargo clippy --locked --all-targets -- -D warnings`: passed.
- Repeating the four account unit tests with four threads failed 22 of 100 runs. They mutate the same process-wide `OP_ACCOUNT` concurrently. This is test flakiness, separate from the runtime defects. Move these cases to subprocess-based tests or avoid process-global mutation.
- The isolated probe script demonstrated seven defects in both the installed release binary and freshly built debug binary. Its two additional observations measured eight concurrent distinct-reference calls and three backend calls for three sequential failures.

```sh
cargo test --locked
uv run --no-project python analysis/probe_reliability.py
uv run --no-project python analysis/probe_reliability.py /Users/b.staneck/.local/bin/op-cache
```

The [probe script](/Users/b.staneck/projects/personal/op-cache/analysis/probe_reliability.py) uses only fake values and temporary sockets and exits 1 when defects are observed. It does not constitute a complete regression suite. Move the relevant outcome assertions into integration tests as each fix is implemented. Real Touch ID behavior still needs a controlled cold/warm acceptance run from each affected agent.

**Recommended implementation order.** First fix PID/socket ownership, bounded health requests, and child cancellation, with integration tests for status/stop and process survival. Next fix clear/lease atomicity and authentication namespaces. Then add explicit reference injection, install the missing Claude skill link, align global instructions, and validate narrowly scoped approvals. Finally add targeted refresh, useful diagnostics, and a controlled authorization-concurrency experiment. This order removes broken recovery before teaching agents to recover automatically.
