# /// script
# requires-python = ">=3.11"
# dependencies = []
# ///
"""agent-browser credential plugin that reads 1Password logins through op-cache."""
import json
from pathlib import Path
import re
import subprocess
import sys

OP_CACHE = Path.home() / ".local" / "bin" / "op-cache"


def reply(**body):
    json.dump({"protocol": "agent-browser.plugin.v1", **body}, sys.stdout)
    sys.exit()


def read(reference, account):
    result = subprocess.run(
        [OP_CACHE, "read", reference, "--account", account],
        stdin=subprocess.DEVNULL, capture_output=True, encoding="utf-8",
    )
    if result.returncode:
        reply(success=False, userMessage=(
            "op-cache could not read the item. Check the vault, item and account, "
            "unlock 1Password, then retry once."
        ))
    return result.stdout


account = sys.argv[1]
message = json.load(sys.stdin)
if message["type"] == "plugin.manifest":
    reply(success=True, manifest={
        "name": "op",
        "capabilities": ["credential.read"],
        "description": "Read 1Password logins through op-cache",
    })
if message["type"] != "credential.resolve":
    reply(success=False, error=f"unsupported request type: {message['type']}")

request = message["request"]
item = request.get("itemRef") or ""
if not re.fullmatch(r"op://[^/?]+/[^/?]+", item):
    reply(success=False, userMessage="Pass --item op://VAULT/ITEM, without a field name.")
if not request.get("url"):
    reply(success=False, userMessage="Pass --url with the login page URL.")
reply(success=True, credential={
    "url": request["url"],
    "username": read(f"{item}/username", account),
    "password": read(f"{item}/password", account),
})
