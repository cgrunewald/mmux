"""Build a deterministic, root-level Cloudflare Pages Direct Upload ZIP."""

import argparse
from pathlib import Path
from zipfile import ZIP_DEFLATED, ZIP_STORED, ZipFile, ZipInfo

ROOT = Path(__file__).resolve().parents[1] / "public"
parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument(
    "output",
    type=Path,
    nargs="?",
    default=ROOT.parents[1] / "dist/mmux-cloudflare-pages.zip",
)
output = parser.parse_args().output.resolve()
if output.is_relative_to(ROOT):
    parser.error("Select an output path outside site/public")
assets = []
for source in sorted(ROOT.rglob("*")):
    path = source.relative_to(ROOT)
    if source.is_symlink():
        parser.error(f"Symlink not allowed: {path}")
    if not source.is_file() or any(part.startswith(".") for part in path.parts):
        continue
    if path.parts[0] not in ("fonts", "media") and str(path) not in {
        "index.html",
        "404.html",
        "main.css",
        "main.js",
        "robots.txt",
        "_headers",
    }:
        parser.error(f"Unexpected site file: {path}")
    if source.stat().st_size > 25 * 1024**2:
        parser.error(f"File over 25 MiB: {path}")
    assets.append((source, path.as_posix()))
if len(assets) > 1000 or not (ROOT / "index.html").is_file():
    parser.error("Expected index.html and at most 1000 files")
output.parent.mkdir(parents=True, exist_ok=True)
with ZipFile(output, "w") as z:
    for source, name in assets:
        entry = ZipInfo(name)
        entry.external_attr = 0o100644 << 16
        entry.compress_type = (
            ZIP_STORED
            if source.suffix in {".mp4", ".png", ".woff2", ".jpg"}
            else ZIP_DEFLATED
        )
        z.writestr(entry, source.read_bytes())
with ZipFile(output) as z:
    if z.testzip() is not None:
        parser.error("ZIP integrity check failed")
print(f"{output}: {len(assets)} files, {output.stat().st_size / 1024**2:.2f} MiB")
