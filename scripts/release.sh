#!/bin/sh
# Builds the version in Cargo.toml on this Mac and publishes it as a release on GitHub. Does the
# same as .github/workflows/release.yml, for the days on which GitHub has no Mac to spare.
#
#   ./scripts/release.sh             test, build, ask, publish
#   ./scripts/release.sh --dry-run   test and build, but publish nothing
#
# What gets built is the last commit, not the files as they are right now. It has to be on master
# on GitHub already. The script itself never commits or pushes.
set -eu
cd "$(dirname "$0")/.."

repo=orangecoding/crust
checkout=$PWD

say() { printf '\n==> %s\n' "$*"; }
stop() { printf '\n%s\n' "$*" >&2; exit 1; }

# What the changelog says about a version, without its heading.
changes() {
    awk -v version="$1" '
        /^## / { is_it = $2 == version; next }
        is_it && (begun || NF) { begun = 1; print }
    ' CHANGELOG.md
}

dry=
case "${1:-}" in
    '') ;;
    --dry-run) dry=yes ;;
    *) stop "Usage: ./scripts/release.sh [--dry-run]" ;;
esac

# The app is built for the chip of this Mac, and the name of the zip promises Apple silicon.
[ "$(uname -m)" = arm64 ] || stop "Releases are built on a Mac with Apple silicon."
gh auth status --hostname github.com > /dev/null 2>&1 || stop "Not signed in to GitHub. Run: gh auth login"

# A temporary folder on the local disk: cargo does not get along with shared drives, and nothing
# that is lying around here can end up in the release.
work=$(cd "$(mktemp -d)" && pwd -P)
trap 'rm -rf "$work"' EXIT
trap 'exit 1' HUP INT TERM
commit=$(git rev-parse HEAD)
mkdir "$work/crust"
git archive "$commit" > "$work/crust.tar"
tar -x -f "$work/crust.tar" -C "$work/crust"
cd "$work/crust"

# On its own line, so that a failing gh stops the script instead of looking like "no tags".
tags=$(gh api --paginate "repos/$repo/tags" --jq '.[].name')
version=$(echo "$tags" | ./scripts/new-version.sh)
if [ -z "$version" ]; then
    [ -n "$dry" ] || stop "Nothing to release: the version in Cargo.toml is not higher than the last release."
    version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
fi
[ -n "$(changes "$version")" ] || stop "CHANGELOG.md has no entry for $version."

is_on_master() { [ "$(gh api "repos/$repo/commits/master" --jq .sha)" = "$commit" ]; }
if [ -z "$dry" ]; then
    is_on_master || stop "The last commit here is not the last one on master on GitHub. Push first:
  git push https://github.com/$repo.git master:master"
fi

say "Crust $version from $(git -C "$checkout" log -1 --format='%h "%s"' "$commit")"
if [ -n "$(git -C "$checkout" status --porcelain --untracked-files=no)" ]; then
    echo "Your changes that are not committed stay out of it."
fi

# Without this, the paths of this Mac and with them the name of its user end up in the app.
export CARGO_TARGET_DIR="$work/target"
export RUSTFLAGS="--remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=/cargo --remap-path-prefix=$work=/build"

# The UI test needs the screen and the keyboard, so it stays out, as on GitHub.
say "Testing"
cargo test --quiet --locked --lib --test render

say "Building"
./scripts/bundle.sh --release
./scripts/sign.sh dist/Crust.app
if grep -rqaF -e "$HOME" -e "$work" dist/Crust.app; then
    stop "The app contains paths of this Mac. Not publishing that."
fi

zip=Crust-$version-arm64.zip
ditto -c -k --keepParent dist/Crust.app "$zip"
sum=$(shasum -a 256 "$zip" | cut -d' ' -f1)

if [ -n "$dry" ]; then
    mkdir -p "$checkout/dist"
    cp "$zip" "$checkout/dist/$zip"
    say "Dry run, nothing published. The zip is in dist/$zip"
    exit 0
fi

say "Ready: $zip, $(du -h "$zip" | cut -f1 | tr -d ' ')"
printf 'Publish Crust %s on github.com/%s? [y/N] ' "$version" "$repo"
read -r answer || answer=
case "$answer" in
    y | Y | yes) ;;
    *) stop "Nothing published." ;;
esac

# Pushing the version has started the workflow as well. Whoever is second would fail, so its run
# is called off. It may have been faster, which is what the look at the releases is for.
active() {
    gh api "repos/$repo/actions/workflows/release.yml/runs?head_sha=$commit" \
        --jq '.workflow_runs[] | select(.status != "completed") | .id'
}
runs=$(active)
for run in $runs; do
    say "Calling off the release run $run on GitHub"
    gh run cancel "$run" --repo "$repo" || true
done
tries=0
while [ -n "$runs" ]; do
    tries=$((tries + 1))
    [ "$tries" -le 30 ] || stop "The run on GitHub does not stop. Nothing published, try again in a minute."
    sleep 2
    runs=$(active)
done

tags=$(gh api --paginate "repos/$repo/tags" --jq '.[].name')
if echo "$tags" | grep -qxF "v$version"; then
    stop "GitHub was faster: $version is published already. See https://github.com/$repo/releases/tag/v$version"
fi
is_on_master || stop "Somebody has pushed to master in the meantime. Nothing published."

# What is new comes first, in the words of the changelog.
changes "$version" > notes.md
cat >> notes.md <<'NOTES'

### Installing it

For Macs with Apple silicon and macOS 14 or later. Paste this into a terminal:

```sh
curl -fsSL https://raw.githubusercontent.com/orangecoding/crust/master/install.sh | sh
```

Or unpack the zip and move Crust to your Applications folder. Apple has not notarized the app, so macOS refuses to open it at first if it comes from the browser. You can allow it in System Settings under Privacy & Security, or with `xattr -d com.apple.quarantine /Applications/Crust.app`.
NOTES

say "Publishing"
gh release create "v$version" "$zip" \
    --repo "$repo" \
    --target "$commit" \
    --title "Crust $version" \
    --notes-file notes.md \
    --generate-notes

# What is on GitHub now has to be the very file that was tested.
there=$(gh api "repos/$repo/releases/tags/v$version" --jq '.assets[] | select(.name == "'"$zip"'") | .digest')
[ "$there" = "sha256:$sum" ] || stop "The release is out, but its zip is not the one built here. Have a look at it."
say "Crust $version is out"
