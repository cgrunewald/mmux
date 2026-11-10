#!/usr/bin/env bash
# Cut a release from this Mac (signed with the local Developer ID, like scripts/package-dmg.sh). docs/RELEASING.md.
#   scripts/release.sh [--dry-run] [--no-upload] <X.Y.Z[-pre]>
#     checks: tracked tree clean, on main == origin/main, tag vX.Y.Z absent (local + origin), gh authenticated
#     bumps the version, commits "release vX.Y.Z", tags, runs package-dmg.sh (NOTARY_PROFILE etc. pass through),
#     pushes main + tag atomically, then uploads the signed DMG + tarballs + SHA256SUMS to the GitHub release.
#     The tag push also starts .github/workflows/release.yml: it only adds assets the release lacks, never
#     replaces them, so the local signed assets win. --no-upload leaves the release entirely to CI.
#     Before the push nothing has left this Mac: a failure rolls the commit and tag back.
# Helpers (also used by release.yml):
#   scripts/release.sh --bump-only <version>        write the version into every file that holds it
#   scripts/release.sh --stage <version> <outdir>   collect DMG + per-platform tar.gz from a package-dmg.sh build
#   scripts/release.sh --sums <tag> [--no-clobber]  upload <outdir> assets, then rewrite SHA256SUMS over all assets
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"; cd "$ROOT"
REPO="${MMUX_RELEASE_REPO:-cgrunewald/mmux}"
PLIST=app/Resources/Info.plist

die() { echo "release: $*" >&2; exit 1; }
valid() { [[ "$1" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]] || die "bad version '$1' (want X.Y.Z or X.Y.Z-pre)"; }
prerelease() { [[ "$1" == *-* || "$1" == 0.* ]]; }  # v0.1.0 shipped as a pre-release: every 0.x is one

# Version lives in: Cargo.toml [workspace.package] (every crate inherits it), every tracked Cargo.lock
# (the root one and those of fuzz/, plugins/examples/*, … : their path entries for workspace crates; offline,
# no cargo resolve), Info.plist CFBundleShortVersionString (+ CFBundleVersion, bumped by one per release).
bump() {
  local ver=$1 build
  python3 - "$ver" <<'PY'
import json, re, subprocess, sys
ver = sys.argv[1]
s = open("Cargo.toml").read()
s, n = re.subn(r'(\[workspace\.package\][^\[]*?\nversion = ")[^"]*(")', r'\g<1>' + ver + r'\g<2>', s, count=1)
assert n == 1, "no version in [workspace.package]"
open("Cargo.toml", "w").write(s)
meta = json.loads(subprocess.check_output(["cargo", "metadata", "--no-deps", "--format-version", "1", "--offline"]))
names = {p["name"] for p in meta["packages"]}
locks = subprocess.check_output(["git", "ls-files", "-z", "--", "Cargo.lock", "*/Cargo.lock"]).decode().split("\0")
for lock in sorted({"Cargo.lock", *filter(None, locks)}):
    out = []
    for block in re.split(r'(?m)^(?=\[\[package\]\]\n)', open(lock).read()):
        m = re.search(r'(?m)^name = "([^"]+)"$', block)
        # a workspace crate by path (no `source`): registry / git packages of the same name stay
        if m and m.group(1) in names and not re.search(r'(?m)^source = ', block):
            block = re.sub(r'(?m)^version = "[^"]*"$', f'version = "{ver}"', block, count=1)
        out.append(block)
    open(lock, "w").write("".join(out))
PY
  [[ "$(plist_ver)" == "$ver" ]] && return 0   # idempotent: CFBundleVersion moves once per version
  build=$(sed -nE 's#.*<key>CFBundleVersion</key><string>([0-9]+)</string>.*#\1#p' "$PLIST")
  sed -i.bak -E -e "s#(<key>CFBundleShortVersionString</key><string>)[^<]*#\1$ver#" \
    -e "s#(<key>CFBundleVersion</key><string>)[0-9]+#\1$((${build:-0} + 1))#" "$PLIST"
  rm -f "$PLIST.bak"
}
plist_ver() { sed -nE 's#.*<key>CFBundleShortVersionString</key><string>([^<]*)</string>.*#\1#p' "$PLIST"; }

# stage <version> <outdir>: dist/mmux-<v>.dmg + mmux-<v>-<triple>.tar.gz (bare `mmux` + LICENSE) per platform
stage() {
  local ver=$1 out=$2 t src tmp
  mkdir -p "$out"
  [[ -f "dist/mmux-$ver.dmg" ]] || die "no dist/mmux-$ver.dmg (run scripts/package-dmg.sh)"
  cp "dist/mmux-$ver.dmg" "$out/"
  tmp=$(mktemp -d)
  for t in x86_64-unknown-linux-musl aarch64-unknown-linux-musl aarch64-apple-darwin; do
    case "$t" in
      *-apple-darwin) src=app/build/mmux.app/Contents/Resources/bin/mmux ;;  # the app's signed copy (embeds SHA256SUMS)
      *) src=target/dist/$t/mmux ;;
    esac
    [[ -x "$src" ]] || die "missing $src"
    rm -rf "${tmp:?}/$t"; mkdir -p "$tmp/$t"; cp "$src" LICENSE "$tmp/$t/"
    tar -C "$tmp/$t" -czf "$out/mmux-$ver-$t.tar.gz" mmux LICENSE
  done
  rm -rf "$tmp"
  ls -l "$out"
}

# sums <tag> <dir> [clobber]: upload every file in <dir> (existing assets kept unless clobber=1), then rewrite
# SHA256SUMS over the release's full asset set (so local + CI uploads, in any order, end with one correct file)
sums() {
  local tag=$1 dir=$2 clobber=${3:-0} have f tmp
  have=$(gh release view "$tag" --repo "$REPO" --json assets -q '.assets[].name')
  for f in "$dir"/*; do
    [[ "$(basename "$f")" == SHA256SUMS ]] && continue
    if [[ $clobber == 1 ]]; then gh release upload "$tag" "$f" --repo "$REPO" --clobber
    elif grep -qxF "$(basename "$f")" <<<"$have"; then echo "release: keep existing $(basename "$f") on $tag"
    else gh release upload "$tag" "$f" --repo "$REPO"; fi
  done
  tmp=$(mktemp -d)
  gh release download "$tag" --repo "$REPO" --dir "$tmp" --pattern '*' --skip-existing
  rm -f "$tmp/SHA256SUMS"
  ( cd "$tmp" && shasum -a 256 -- * > SHA256SUMS && cat SHA256SUMS )
  gh release upload "$tag" "$tmp/SHA256SUMS" --repo "$REPO" --clobber
  rm -rf "$tmp"
}

case "${1:-}" in
  --bump-only) valid "${2:-}"; bump "$2"; echo "release: version $2 written"; exit 0 ;;
  --stage) valid "${2:-}"; [[ -n "${3:-}" ]] || die "--stage <version> <outdir>"; stage "$2" "$3"; exit 0 ;;
  --sums) [[ -n "${2:-}" && -n "${3:-}" ]] || die "--sums <tag> <dir> [--clobber]"
          sums "$2" "$3" "$([[ "${4:-}" == --clobber ]] && echo 1 || echo 0)"; exit 0 ;;
esac

DRY=0 UPLOAD=1 VER=
while [[ $# -gt 0 ]]; do
  case "$1" in
    --dry-run) DRY=1; shift ;;
    --no-upload) UPLOAD=0; shift ;;
    -h|--help) sed -n '2,14p' "$0"; exit 0 ;;
    -*) die "unknown flag $1" ;;
    *) [[ -z "$VER" ]] || die "one version only"; VER=$1; shift ;;
  esac
done
[[ -n "$VER" ]] || die "usage: scripts/release.sh [--dry-run] [--no-upload] <version>"
VER=${VER#v}; valid "$VER"; TAG="v$VER"
run() { if [[ $DRY == 1 ]]; then echo "dry-run: $*"; else "$@"; fi; }

echo "== checks"
# before anything is built or committed: tools package-dmg.sh needs, and the notary profile when one is asked for
DMGPY=$(scripts/package-dmg.sh --which-dmgbuild) || die "dmgbuild missing (docs/RELEASING.md: .venv-dmg)"
if [[ -n "${NOTARY_PROFILE:-}" ]]; then
  xcrun notarytool history --keychain-profile "$NOTARY_PROFILE" ${NOTARY_KEYCHAIN:+--keychain "$NOTARY_KEYCHAIN"} >/dev/null 2>&1 \
    || die "notary profile '$NOTARY_PROFILE' missing or not working: xcrun notarytool store-credentials $NOTARY_PROFILE (docs/RELEASING.md)"
fi
[[ "$(git rev-parse --abbrev-ref HEAD)" == main ]] || die "not on main"
[[ -z "$(git status --porcelain --untracked-files=no)" ]] || die "tracked changes in the tree; commit or stash them"
git fetch -q origin main --tags
[[ "$(git rev-parse HEAD)" == "$(git rev-parse origin/main)" ]] || die "main != origin/main (pull or push first)"
git rev-parse -q --verify "refs/tags/$TAG" >/dev/null && die "tag $TAG exists locally"
[[ -z "$(git ls-remote --tags origin "refs/tags/$TAG")" ]] || die "tag $TAG exists on origin"
[[ $UPLOAD == 0 ]] || gh auth status >/dev/null 2>&1 || die "gh not authenticated (gh auth login), or pass --no-upload"
CUR=$(plist_ver)
[[ "$CUR" != "$VER" ]] || die "Info.plist is already $VER"
echo "release: $CUR -> $VER ($TAG, $(prerelease "$VER" && echo pre-release || echo release))"

if [[ $DRY == 1 ]]; then
  echo "dry-run: would write $VER to Cargo.toml [workspace.package], every tracked Cargo.lock (workspace crates), $PLIST"
  echo "dry-run: git commit -am 'release $TAG' && git tag -a $TAG"
  echo "dry-run: scripts/package-dmg.sh   (dmgbuild $DMGPY, NOTARY_PROFILE=${NOTARY_PROFILE:-<unset: not notarized>})"
  echo "dry-run: git push --atomic origin main $TAG"
  [[ $UPLOAD == 1 ]] && echo "dry-run: gh release create $TAG + upload DMG, tarballs, SHA256SUMS (local assets win over CI's)"
  exit 0
fi

rollback() {
  echo "release: failed before push; rolling back the release commit and tag" >&2
  git tag -d "$TAG" >/dev/null 2>&1 || true
  [[ "$(git log -1 --format=%s)" == "release $TAG" ]] && git reset -q --hard HEAD~1
}
trap rollback ERR

echo "== bump"
bump "$VER"
git commit -qam "release $TAG" -m "Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
git tag -a "$TAG" -m "mmux $VER"
echo "== package"
DMGBUILD="$DMGPY" scripts/package-dmg.sh
STAGE="$ROOT/dist/release-$VER"; rm -rf "$STAGE"; stage "$VER" "$STAGE"
echo "== push"
git push --atomic origin main "$TAG"
trap - ERR

if [[ $UPLOAD == 1 ]]; then
  echo "== upload"
  notarized=no; [[ -n "${NOTARY_PROFILE:-}" ]] && notarized=yes
  notes="$STAGE.notes.md"
  {
    echo "mmux $VER"
    echo
    echo "- **mmux.app** for macOS 14+ on Apple Silicon, signed with the Developer ID. Notarized: **$notarized**."
    [[ $notarized == no ]] && echo "  On first launch, right-click the app and choose Open."
    echo "- \`mmux-$VER-<platform>.tar.gz\`: the single \`mmux\` binary (CLI + daemon) for Linux x86_64/aarch64 (static) and macOS arm64."
    echo "- Verify downloads: \`shasum -a 256 -c SHA256SUMS --ignore-missing\`."
    echo
    echo "Built locally with scripts/release.sh."
  } > "$notes"
  if ! gh release view "$TAG" --repo "$REPO" >/dev/null 2>&1; then
    pre=(); prerelease "$VER" && pre=(--prerelease)
    gh release create "$TAG" --repo "$REPO" --verify-tag --title "mmux $VER" --notes-file "$notes" "${pre[@]}"
  else
    gh release edit "$TAG" --repo "$REPO" --notes-file "$notes"
  fi
  sums "$TAG" "$STAGE" 1   # local signed assets replace whatever CI uploaded first
fi
echo "release: $TAG done. https://github.com/$REPO/releases/tag/$TAG"
