#!/bin/sh
# Build and install one stable user binary. An explicit install restarts the cache.
set -eu
repository=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
cd "$repository"
cargo build --release --locked
canonical="$HOME/.local/bin/op-cache"
if [ -x "$canonical" ]; then
    case "$("$canonical" --version)" in
        'op-cache 0.1.'*|'op-cache 0.2.'*)
            printf '%s\n' 'Stop and verify the legacy daemon before migration; see README.md.' >&2
            exit 1
            ;;
    esac
    "$canonical" stop
    backup="$HOME/.local/share/op-cache/backups/$(date +%Y%m%d-%H%M%S)"
    mkdir -p "$backup"
    chmod 700 "$backup"
    cp "$canonical" "$backup/op-cache"
fi
mkdir -p "$HOME/.local/bin" "$HOME/.cargo/bin"
new_binary="$HOME/.local/bin/.op-cache-install-$$"
new_link="$HOME/.cargo/bin/.op-cache-install-$$"
trap 'rm -f "$new_binary" "$new_link"' EXIT HUP INT TERM
cp target/release/op-cache "$new_binary"
chmod 755 "$new_binary"
mv -f "$new_binary" "$canonical"
ln -s "$canonical" "$new_link"
mv -f "$new_link" "$HOME/.cargo/bin/op-cache"
"$canonical" --version
"$canonical" doctor
