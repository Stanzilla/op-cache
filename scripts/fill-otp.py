# /// script
# requires-python = ">=3.11"
# dependencies = []
# ///
"""Fill a 1Password one-time code into the page that agent-browser has open."""
import argparse
import json
from pathlib import Path
import re
import subprocess
import sys

OP_CACHE = Path.home() / ".local" / "bin" / "op-cache"

parser = argparse.ArgumentParser(
    prog="op-otp", allow_abbrev=False,
    epilog="Other options, for example --session NAME, go to agent-browser.",
)
parser.add_argument("--account", required=True)
parser.add_argument("--item", required=True, help="op://VAULT/ITEM")
parser.add_argument("--field", default="one-time password", help="default: %(default)s")
parser.add_argument("selector", help="code field, for example @e3")
args, browser_args = parser.parse_known_args()
if not re.fullmatch(r"op://[^/?]+/[^/?]+", args.item):
    parser.error("--item must be op://VAULT/ITEM, without a field name")

secret = subprocess.run(
    [OP_CACHE, "read", f"{args.item}/{args.field}?attribute=otp", "--account", args.account],
    stdin=subprocess.DEVNULL, capture_output=True, encoding="utf-8",
)
if secret.returncode:
    sys.exit("op-otp: could not read the code. Check the item, --field and account, "
             "unlock 1Password, then retry once.")
code = secret.stdout.strip()

# Send the code on stdin so that it does not appear in the process list.
fill = subprocess.run(
    ["agent-browser", *browser_args, "batch", "--bail"],
    input=json.dumps([["fill", args.selector, "--", code]]),
    capture_output=True, encoding="utf-8",
)
print((fill.stdout + fill.stderr).replace(code, "[code]").strip())
sys.exit(fill.returncode)
