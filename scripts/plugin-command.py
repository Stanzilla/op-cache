# /// script
# requires-python = ">=3.11"
# dependencies = []
# ///
"""Launch local GitLab/Cursor commands with plugin-selected, cached credentials."""
import json
import os
from pathlib import Path
import sys


def fail(message):
    sys.exit(f"op-cache wrapper: {message}")


def main():
    args = sys.argv[1:]
    resolved = bool(args and args[0] == "--resolved")
    if resolved:
        args.pop(0)
    if not args or args[0] not in ("glab", "agent", "gitlab-token"):
        fail("expected glab, agent, or gitlab-token")
    mode, *child_args = args
    gitlab = mode in ("glab", "gitlab-token")
    variable = "GITLAB_TOKEN" if gitlab else "CURSOR_API_KEY"
    binary = "/opt/homebrew/bin/glab" if gitlab else "/opt/homebrew/bin/cursor-agent"
    # Help and version commands need no credential or cache access.
    if mode != "gitlab-token" and child_args and (
        child_args[0] in ("--help", "-h", "help", "--version", "version")
        or "--help" in child_args or "-h" in child_args
    ):
        os.execv(binary, [binary, *child_args])
    value = os.environ.get(variable, "")
    if resolved or (value and not value.startswith("op://")):
        if not value or value.startswith("op://"):
            fail(f"{variable} was not resolved")
        if gitlab and not value.startswith("glpat-"):
            fail("configured GitLab credential is not a PAT (expected glpat- prefix)")
        if mode == "gitlab-token":
            sys.stdout.write(value)
            return
        os.execv(binary, [binary, *child_args])

    plugin = "glab" if gitlab else "agent"
    config_path = Path.home() / ".config" / "op" / "plugins" / f"{plugin}.json"
    # This existing override supports isolated tests of the wrong-item guard.
    if gitlab and os.environ.get("GITLAB_TOKEN_PLUGIN_CONFIG"):
        config_path = Path(os.environ["GITLAB_TOKEN_PLUGIN_CONFIG"])
    try:
        config = json.loads(config_path.read_text())
        credentials = [
            entry for entry in config.get("credentials", [])
            if entry.get("plugin") == ("gitlab" if gitlab else "cursor")
            and entry.get("credential_type") == ("personal_access_token" if gitlab else "api_key")
        ]
        if len(credentials) != 1:
            fail(f"expected one {plugin} credential in plugin configuration")
        credential = credentials[0]
        account = config["account_id"]
        field = "token" if gitlab else "API Key"
        reference = value or f"op://{credential['vault_id']}/{credential['item_id']}/{field}"
        if not account or not reference.startswith("op://"):
            fail("plugin account or reference is missing")
    except (OSError, ValueError, KeyError, TypeError):
        fail(f"cannot read {plugin} plugin metadata; check its configuration")
    cache = str(Path.home() / ".local" / "bin" / "op-cache")
    os.execv(cache, [
        cache, "run", "--account", account, "--secret", f"{variable}={reference}",
        "--", sys.executable, str(Path(__file__).resolve()), "--resolved", mode, *child_args,
    ])


if __name__ == "__main__":
    main()
