#!/usr/bin/env bash
# UX compare: shoot every mock state from the real app via ctl (scripts/ui-test.sh) and write
# side-by-side "app | mock" montages to docs/ux/compare/<state>.png (ImageMagick).
#   scripts/ux-compare.sh            # all states + themes
#   ONLY="palette connect" scripts/ux-compare.sh
#   MONTAGE_ONLY=1 scripts/ux-compare.sh   # host-safe: only montage existing docs/img/app shots (no app launch);
#                                          # shoot them first with scripts/vm-run.sh --gui 'scripts/ui-test.sh'
set -uo pipefail
[[ "${MMUX_IN_VM:-0}" == 1 || "${MONTAGE_ONLY:-0}" == 1 ]] || { echo "refusing: GUI tests run only in the macOS VM: scripts/vm-run.sh --gui '$0'" >&2; exit 2; }
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
OUT="$ROOT/docs/ux/compare"; mkdir -p "$OUT"
command -v magick >/dev/null || { echo "ImageMagick (magick) required: brew install imagemagick" >&2; exit 2; }
[[ "${MONTAGE_ONLY:-0}" == 1 ]] || "$ROOT/scripts/ui-test.sh" >/dev/null 2>&1 || true   # writes docs/img/app/*.png (compare result irrelevant here)
ALL="default palette picker resize prefix whichkey focus connect agent theme-graphite theme-dracula theme-nightfall theme-paper"
for s in ${ONLY:-$ALL}; do
  app="$ROOT/docs/img/app/$s.png"
  mock="$ROOT/docs/img/$s.png"; [[ "$s" == theme-graphite ]] && mock="$ROOT/docs/img/default.png"
  [[ -f "$app" && -f "$mock" ]] || { echo "skip $s (missing image)"; continue; }
  magick \( "$app" -resize 1480x860\! -gravity north -background '#000' -splice 0x28 -font /System/Library/Fonts/Supplemental/Arial.ttf -fill white -pointsize 18 -annotate +0+4 "app · $s" \) \
         \( "$mock" -resize 1480x860\! -gravity north -background '#000' -splice 0x28 -font /System/Library/Fonts/Supplemental/Arial.ttf -fill white -pointsize 18 -annotate +0+4 "mock · $s" \) \
         +append "$OUT/$s.png"
  [[ -f "$OUT/$s.png" ]] && echo "$OUT/$s.png" || echo "FAILED $s"
done
