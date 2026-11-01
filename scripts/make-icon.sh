#!/usr/bin/env bash
# Render app/Resources/brand/icon.svg → app/Resources/mmux.icns, and the DMG background → brand/dmg-background.tiff.
# Needs rsvg-convert (brew install librsvg) and ImageMagick (magick). Film grain on render kills gradient banding.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"; B="$ROOT/app/Resources/brand"; T="$(mktemp -d)"; trap 'rm -rf "$T"' EXIT
grain() { # <in> <out> <attenuate>: ±1–3 levels of Gaussian noise per channel, alpha kept (softlight blowing
  # mid-greys to white was a bug: see BUILD.md)
  magick "$1" \( +clone -alpha off -seed 7 -attenuate "$3" +noise Gaussian \) \( "$1" -alpha extract \) \
    -delete 0 -alpha off -compose copyopacity -composite "$2"
}
rsvg-convert -w 1024 -h 1024 "$B/icon.svg" -o "$T/raw.png"; grain "$T/raw.png" "$T/icon1024.png" .15
mkdir "$T/mmux.iconset"
for s in 16 32 128 256 512; do
  magick "$T/icon1024.png" -filter Lanczos -resize ${s}x${s} "$T/mmux.iconset/icon_${s}x${s}.png"
  magick "$T/icon1024.png" -filter Lanczos -resize $((s*2))x$((s*2)) "$T/mmux.iconset/icon_${s}x${s}@2x.png"
done
iconutil -c icns "$T/mmux.iconset" -o "$ROOT/app/Resources/mmux.icns"
cp "$T/icon1024.png" "$B/icon-1024.png"
rsvg-convert -w 1280 -h 840 "$B/dmg-background.svg" -o "$T/bg.png"; grain "$T/bg.png" "$T/bg@2x.png" .15
magick "$T/bg@2x.png" -resize 640x420 "$T/bg@1x.png"
tiffutil -cathidpicheck "$T/bg@1x.png" "$T/bg@2x.png" -out "$B/dmg-background.tiff" >/dev/null 2>&1
echo "icon: app/Resources/mmux.icns  background: app/Resources/brand/dmg-background.tiff"
