#!/usr/bin/env bash
# Tests for scripts/release.sh and package-dmg.sh helpers, on a temp copy of the tracked tree (nothing here
# builds, signs, pushes or touches this checkout). Exit 0 = all pass.
#   1. --bump-only: every tracked Cargo.lock (root, fuzz/, plugins/examples/*, …) gets the new version on its
#      path entries for workspace crates; registry packages and non-workspace crates keep theirs.
#   2. dmgbuild: $DMGBUILD, else PATH, else .venv-dmg/bin/dmgbuild.
#   3. NOTARY_PROFILE set but not usable: release.sh stops in its checks, before any commit or build.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
# temp repos: no auto gc / background maintenance (a detached gc still writing into $T made
# the clone hardlink check and the cleanup flaky); cleanup never fails the run
export GIT_CONFIG_COUNT=2 GIT_CONFIG_KEY_0=gc.auto GIT_CONFIG_VALUE_0=0 GIT_CONFIG_KEY_1=maintenance.auto GIT_CONFIG_VALUE_1=false
T="$(mktemp -d)"; trap 'rm -rf "$T" 2>/dev/null || true' EXIT
fail=0
check() { if eval "$2"; then echo "  ok   $1"; else echo "  FAIL $1"; fail=1; fi; }

# a copy of the tracked files (working-tree contents) as its own git repo on main
R="$T/repo"; mkdir -p "$R"
# (tar, not rsync: tracked symlinks may dangle on another machine)
( cd "$ROOT" && git ls-files -z | tar --null -T - -cf - ) | tar -xf - -C "$R"
( cd "$R" && git init -q -b main && git add -A && git -c user.email=t@t -c user.name=t commit -qm base )

echo "== 1. --bump-only"
( cd "$R" && scripts/release.sh --bump-only 9.8.7 >/dev/null )
# every path entry (no `source`) of a workspace crate, in every tracked lockfile: name lock version
python3 - "$R" > "$T/locks" <<'PY'
import json, re, subprocess, sys
r = sys.argv[1]
meta = json.loads(subprocess.check_output(["cargo", "metadata", "--no-deps", "--format-version", "1", "--offline"], cwd=r))
names = {p["name"] for p in meta["packages"]}
locks = subprocess.check_output(["git", "ls-files", "--", "Cargo.lock", "*/Cargo.lock"], cwd=r, text=True).split()
for lock in locks:
    for block in re.split(r'(?m)^(?=\[\[package\]\]\n)', open(f"{r}/{lock}").read()):
        m = re.search(r'(?m)^name = "([^"]+)"$', block)
        v = re.search(r'(?m)^version = "([^"]+)"$', block)
        if not (m and v):
            continue
        kind = "ws" if m.group(1) in names and "source = " not in block else "other"
        print(kind, lock, m.group(1), v.group(1))
PY
check "more than one lockfile holds workspace crates" "[[ \$(awk '\$1==\"ws\"{print \$2}' '$T/locks' | sort -u | wc -l) -gt 1 ]]"
check "every workspace crate entry is 9.8.7" "! awk '\$1==\"ws\" && \$4!=\"9.8.7\"' '$T/locks' | grep -q ."
check "fuzz/Cargo.lock bumped" "grep -q '^ws fuzz/Cargo.lock mmuxd 9.8.7' '$T/locks'"
check "plugins/examples/hello-world/Cargo.lock bumped" "grep -q '^ws plugins/examples/hello-world/Cargo.lock mmux-plugin-sdk 9.8.7' '$T/locks'"
check "non-workspace crates untouched" "grep -q '^other fuzz/Cargo.lock mmux-extension-fuzz 0.0.0' '$T/locks'"
check "registry packages untouched" "! awk '\$1==\"other\" && \$4==\"9.8.7\"' '$T/locks' | grep -q ."
check "Info.plist bumped" "grep -q '<string>9.8.7</string>' '$R/app/Resources/Info.plist'"
check "Cargo.toml bumped" "grep -q '^version = \"9.8.7\"' '$R/Cargo.toml'"

echo "== 2. dmgbuild lookup"
mkdir -p "$T/bin" "$R/.venv-dmg/bin"
printf '#!/bin/sh\n' > "$R/.venv-dmg/bin/dmgbuild"; chmod +x "$R/.venv-dmg/bin/dmgbuild"
cp "$R/.venv-dmg/bin/dmgbuild" "$T/bin/dmgbuild"
P="/usr/bin:/bin:/usr/sbin:/sbin"
which_dmg() { ( cd "$R" && env -u DMGBUILD PATH="$1" "${@:2}" bash scripts/package-dmg.sh --which-dmgbuild 2>/dev/null ) || echo "<none>"; }
check "unset, not on PATH → .venv-dmg" "[[ '$(which_dmg "$P")' == '$R/.venv-dmg/bin/dmgbuild' ]]"
check "on PATH wins over .venv-dmg" "[[ '$(which_dmg "$T/bin:$P")' == '$T/bin/dmgbuild' ]]"
check "DMGBUILD wins" "[[ '$(which_dmg "$T/bin:$P" DMGBUILD=/x/dmgbuild)' == /x/dmgbuild ]]"
rm -rf "$R/.venv-dmg"
check "none anywhere → error" "[[ '$(which_dmg "$P")' == '<none>' ]]"

echo "== 3. notary profile precheck"
# a clone whose origin is the copy, so the git checks would pass; fake xcrun: notarytool history fails
git clone -q --no-hardlinks "$R" "$T/clone"
mkdir -p "$T/clone/.venv-dmg/bin"; cp "$T/bin/dmgbuild" "$T/clone/.venv-dmg/bin/"
printf '#!/bin/sh\necho "$@" >> "%s/xcrun.log"\nexit 69\n' "$T" > "$T/bin/xcrun"
# guard: a release.sh that misses the check must not build for real (cargo metadata passes, anything else fails)
printf '#!/bin/sh\n[ "$1" = metadata ] && exec "%s" "$@"\necho "$@" >> "%s/cargo.log"\nexit 1\n' "$(command -v cargo)" "$T" > "$T/bin/cargo"
chmod +x "$T/bin/xcrun" "$T/bin/cargo"
head0=$(git -C "$T/clone" rev-parse HEAD)
set +e
out=$(cd "$T/clone" && PATH="$T/bin:$PATH" NOTARY_PROFILE=nope MMUX_SIGN_ID=- MMUX_SKIP_ICON=1 CARGO_TARGET_DIR="$T/target" scripts/release.sh --no-upload 9.8.8 2>&1); rc=$?
set -e
check "release.sh fails" "[[ $rc != 0 ]]"
check "names the profile + store-credentials" "grep -q \"notary profile 'nope'.*store-credentials nope\" <<<\"\$out\""
check "asked notarytool history --keychain-profile nope" "grep -q 'notarytool history --keychain-profile nope' '$T/xcrun.log'"
check "no commit, no tag" "[[ \$(git -C '$T/clone' rev-parse HEAD) == $head0 ]] && ! git -C '$T/clone' rev-parse -q --verify refs/tags/v9.8.8 >/dev/null"
check "nothing bumped or built" "! grep -q '== bump' <<<\"\$out\" && [[ ! -e '$T/cargo.log' ]]"

echo "release-test: $([[ $fail == 0 ]] && echo PASS || echo FAIL)"
exit $fail
