#!/bin/sh
# Prints the version in Cargo.toml if it is higher than everything released so far, and nothing
# otherwise. Expects the names of all tags on standard input.
set -eu
cd "$(dirname "$0")/.."

plain='[0-9][0-9]*\.[0-9][0-9]*\.[0-9][0-9]*'
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
locked=$(sed -n '/^name = "crust"$/{n;s/^version = "\(.*\)"/\1/p;}' Cargo.lock)

if ! echo "$version" | grep -qx "$plain"; then
    echo "\"$version\" in Cargo.toml is not a version like 1.2.3." >&2
    exit 1
fi
if [ "$version" != "$locked" ]; then
    echo "Cargo.lock still says $locked. Run cargo check and commit it as well." >&2
    exit 1
fi

released=$(sed -n "s/^v\($plain\)\$/\1/p" | sort -V | tail -1)
highest=$(printf '%s\n%s\n' "$released" "$version" | sort -V | tail -1)
if [ "$version" != "$released" ] && [ "$version" = "$highest" ]; then
    echo "$version"
fi
