#!/usr/bin/env bash
# Build bro, install it to ~/.cargo/bin and run `bro setup`.
set -euo pipefail

cd "$(dirname "$0")/.."

missing=0
for tool in cargo cmake clang; do
    if ! command -v "$tool" >/dev/null 2>&1; then
        case "$tool" in
            cargo) echo "cargo not found. Install Rust from https://rustup.rs" >&2 ;;
            *) echo "$tool not found. Run: sudo dnf install cmake clang" >&2 ;;
        esac
        missing=1
    fi
done
[ "$missing" -eq 0 ] || exit 1

scripts/fetch-deps.sh
cargo install --path . --locked
"$HOME/.cargo/bin/bro" setup
