#!/usr/bin/env bash
# Publish the version in Cargo.toml as a GitHub release. Run on an Apple Silicon Mac.
#
#   ./scripts/release.sh            build, sign, then ask before publishing
#   ./scripts/release.sh --dry-run  build and sign only; nothing leaves this Mac
#
# Needs: gh (signed in), and a "Developer ID Application" certificate in the
# keychain (set UH_SIGN_ID to choose one). The Linux binary comes from the green
# CI run of this exact commit. main is only ever fast-forwarded.
set -euo pipefail
cd "$(dirname "$0")/.."
die() { echo "release: $*" >&2; exit 1; }

DRY=0
case "${1:-}" in
  "") ;;
  --dry-run) DRY=1 ;;
  *) die "unknown option: $1" ;;
esac
[ "$(uname -sm)" = "Darwin arm64" ] || die "run this on an Apple Silicon Mac"
command -v gh >/dev/null || die "gh is not installed (brew install gh)"
gh auth status >/dev/null 2>&1 || die "gh is not signed in (gh auth login)"
[ -z "$(git status --porcelain --untracked-files=no)" ] || die "there are uncommitted changes"

VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
TAG="v$VERSION"
SHA=$(git rev-parse HEAD)
git fetch -q --tags origin
git merge-base --is-ancestor origin/main HEAD || die "origin/main has commits this checkout lacks; pull first"
if git rev-parse -q --verify "refs/tags/$TAG" >/dev/null; then
  [ "$(git rev-parse "$TAG^{commit}")" = "$SHA" ] || die "$TAG already exists on another commit"
fi
if gh release view "$TAG" >/dev/null 2>&1; then die "$TAG is already published"; fi

OUT=$(mktemp -d)
awk -v tag="$TAG" '/^## /{on = ($2 == tag)} on' CHANGELOG.md > "$OUT/notes.md"
[ -s "$OUT/notes.md" ] || die "CHANGELOG.md has no '## $TAG' section"
TITLE=$(head -1 "$OUT/notes.md" | sed 's/^## //')

RUN=$(gh run list --workflow ci.yml --commit "$SHA" --status success --limit 1 --json databaseId --jq '.[0].databaseId // empty')
[ -n "$RUN" ] || die "no green CI run for $SHA (start one: gh workflow run ci.yml --ref <branch>)"
gh run download "$RUN" --name uh-ubuntu-latest --dir "$OUT/linux"
(cd "$OUT/linux" && shasum -a 256 -c uh-linux-x86_64.sha256)
cp "$OUT/linux/uh-linux-x86_64" "$OUT/"

cargo build --release --locked
cp target/release/uh "$OUT/uh-macos-aarch64"
SIGN_ID=${UH_SIGN_ID:-$(security find-identity -v -p codesigning | sed -n 's/.*"\(Developer ID Application: .*\)".*/\1/p' | head -1)}
[ -n "$SIGN_ID" ] || die "no Developer ID Application certificate found"
codesign --force --timestamp --options runtime --sign "$SIGN_ID" "$OUT/uh-macos-aarch64"
codesign --verify --strict "$OUT/uh-macos-aarch64"
case "$("$OUT/uh-macos-aarch64" --version)" in
  *"$VERSION"*) ;;
  *) die "the built binary does not report $VERSION" ;;
esac
"$OUT/uh-macos-aarch64" eval --json > "$OUT/eval.json" || die "uh eval failed; see $OUT/eval.json"
(cd "$OUT" && shasum -a 256 uh-macos-aarch64 uh-linux-x86_64 > SHA256SUMS && cat SHA256SUMS)

echo "Ready: $TITLE"
echo "  commit $SHA, signed by $SIGN_ID, files in $OUT"
if [ "$DRY" = 1 ]; then echo "Dry run: nothing was published."; exit 0; fi
read -r -p "Update main, push $TAG and publish the release? [y/N] " answer
case "$answer" in y | Y | yes) ;; *) die "stopped; nothing was published" ;; esac

git rev-parse -q --verify "refs/tags/$TAG" >/dev/null || git tag -a "$TAG" -m "$TITLE"
git push --atomic origin "$SHA:refs/heads/main" "refs/tags/$TAG"
gh release create "$TAG" --verify-tag --title "$TITLE" --notes-file "$OUT/notes.md" \
  "$OUT/uh-macos-aarch64" "$OUT/uh-linux-x86_64" "$OUT/SHA256SUMS"
echo "Published. Update your installed copy with: uh update --apply"
