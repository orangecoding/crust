#!/bin/sh
# Builds dist/Crust.app. Copy it to /Applications to install it.
#
#   ./scripts/bundle.sh             for this Mac
#   ./scripts/bundle.sh --release   to pass it on, stops if the license of Rust itself is missing
set -eu
cd "$(dirname "$0")/.."

cargo build --release --locked
target=${CARGO_TARGET_DIR:-target}
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)

# Assembled in a temporary folder, because codesign rejects the extra file attributes that network
# and shared drives add.
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
app=$work/Crust.app
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "$target/release/crust" "$app/Contents/MacOS/crust"
cp resources/icon.icns "$app/Contents/Resources/icon.icns"
sed "s/VERSION/$version/" resources/Info.plist > "$app/Contents/Info.plist"
cp LICENSE "$app/Contents/Resources/LICENSE.txt"
python3 scripts/licenses.py "$@" > "$app/Contents/Resources/ThirdPartyLicenses.txt"
xattr -cr "$app"
codesign --force --sign - "$app"

mkdir -p dist
rm -rf dist/Crust.app
ditto "$app" dist/Crust.app
echo "dist/Crust.app ($(du -sh "$app" | cut -f1 | tr -d ' '))"
