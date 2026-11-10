#!/usr/bin/env bash
# Seed corpora for the extension fuzz targets from the repo's own fixtures, templates, skins and docs
# (docs/fuzzing.md). Writes fuzz/corpus/<target>/ (gitignored; regenerate any time). Committed minimized
# crash inputs live in fuzz/regressions/<target>/ and are added to the corpus too.
set -euo pipefail
cd "$(dirname "$0")/.."
out=fuzz/corpus
rm -rf "$out"
mkdir -p "$out"

# copy every tracked file matching the git pathspecs into corpus/<target>, named by content hash
seed() {
  local t=$1
  shift
  mkdir -p "$out/$t"
  git ls-files -z -- "$@" | while IFS= read -r -d '' f; do
    [ -f "$f" ] || continue
    h=$(shasum -a 1 "$f" | cut -c1-16)
    cp "$f" "$out/$t/$h"
  done
}

seed herdr_layout '*/layouts/*.json'
seed herdr_theme '*/themes/*.json' '*/mod.json' '*/settings.json' '*/skin.json'
seed herdr_keys '*/keys.json'
seed herdr_programs '*/programs.json'
seed app_manifest '*app.toml' 'crates/mmux-fleet/tests/fixtures/manifests/*.toml' 'crates/mmux-cli/src/apps/templates/*.toml'
seed plugin_manifest '*/plugin.toml'
seed relay_hook '*/hook.toml'
seed config_keys 'crates/mmux-model/tests/fixtures/*.toml'
seed hook_config 'crates/mmux-model/tests/fixtures/*.toml'

# ```toml blocks of the docs and skills: config.toml examples (keys, [[hook]], when-expressions)
python3 - "$out" <<'PY'
import hashlib, pathlib, re, subprocess, sys
out = pathlib.Path(sys.argv[1])
files = subprocess.run(["git", "ls-files", "docs/*.md", ".claude/skills/*.md"], capture_output=True, text=True).stdout.split()
for f in files:
    text = pathlib.Path(f).read_text(errors="replace")
    for block in re.findall(r"```toml\n(.*?)```", text, re.S):
        h = hashlib.sha1(block.encode()).hexdigest()[:16]
        targets = ["config_keys"] + (["hook_config"] if "[[hook]]" in block else [])
        targets += ["app_manifest"] if "[roles" in block or "[app" in block else []
        for t in targets:
            (out / t).mkdir(parents=True, exist_ok=True)
            (out / t / h).write_text(block)
PY

# framed messages for the socket targets
mkdir -p "$out/appsock_frames" "$out/plugin_frames"
frame() { printf 'Content-Length: %d\r\n\r\n%s' "${#1}" "$1"; }
frame '{"jsonrpc":"2.0","id":1,"method":"hello","params":{}}' >"$out/appsock_frames/hello"
{ frame '{"jsonrpc":"2.0","id":1,"method":"bus.serve","params":{"patterns":["demo.*"]}}'; frame '{"jsonrpc":"2.0","id":2,"method":"bus.request","params":{"topic":"demo.x","data":{}}}'; } >"$out/appsock_frames/serve"
frame '{"jsonrpc":"2.0","id":1,"result":{"api_version":1}}' >"$out/plugin_frames/response"
{ frame '{"jsonrpc":"2.0","method":"notify","params":{"level":"info","text":"hi"}}'; frame '{"jsonrpc":"2.0","id":"a","method":"pane.write","params":{"pane":"p1","data":"x"}}'; } >"$out/plugin_frames/calls"

# committed regression inputs
for d in fuzz/regressions/*/; do
  [ -d "$d" ] || continue
  t=$(basename "$d")
  mkdir -p "$out/$t"
  cp "$d"* "$out/$t/" 2>/dev/null || true
done

for d in "$out"/*/; do printf '%-18s %s\n' "$(basename "$d")" "$(ls "$d" | wc -l | tr -d ' ')"; done
