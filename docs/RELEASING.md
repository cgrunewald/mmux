# Releasing mmux

A release is a `vX.Y.Z` tag plus a GitHub release holding:

- `mmux-X.Y.Z.dmg`: mmux.app (macOS 14+, Apple Silicon) with the bundled `mmux` binaries
- `mmux-X.Y.Z-<triple>.tar.gz`: the bare `mmux` binary (CLI + daemon) + LICENSE for
  `x86_64-unknown-linux-musl`, `aarch64-unknown-linux-musl` (static) and `aarch64-apple-darwin`
- `SHA256SUMS` over every other asset

Versions with a `-` (`0.3.0-rc.1`) and every `0.x` are marked pre-release, as v0.1.0 was.

Both paths build with `scripts/package-dmg.sh`, so the order that matters is the same:
signed daemons → `SHA256SUMS` → core (embeds those hashes) → app → DMG.

## One-time setup on the release Mac

1. **dmgbuild** (styles the DMG). Install it into the repo's own venv (git-ignored):
   ```sh
   python3 -m venv .venv-dmg && .venv-dmg/bin/pip install dmgbuild
   ```
   `package-dmg.sh` and `release.sh` use `$DMGBUILD` if set, else `dmgbuild` on `PATH`, else
   `.venv-dmg/bin/dmgbuild`. `scripts/package-dmg.sh --which-dmgbuild` prints the one it will use.
2. **Notary profile** (only for notarized releases). Store the credentials once in the keychain:
   ```sh
   xcrun notarytool store-credentials mmux-notary --apple-id <email> --team-id 97D7HWS32V \
     --keychain ~/Library/Keychains/login.keychain-db   # asks for an app-specific password
   ```
   Save it in the login keychain file with `--keychain`. Without it, current notarytool keeps the profile in the
   data-protection keychain, which shells outside the desktop session (ssh, agents) cannot read. Then pass
   `NOTARY_PROFILE=mmux-notary NOTARY_KEYCHAIN=~/Library/Keychains/login.keychain-db`.
   `release.sh` checks the profile first (`xcrun notarytool history --keychain-profile mmux-notary`) and stops
   before it commits or builds anything if the profile is missing or doesn't work. Without `NOTARY_PROFILE`
   the DMG is signed but not notarized, and the release notes say so.
3. A **Developer ID Application** identity in the keychain (`security find-identity -v -p codesigning`), and `gh auth login`.

## Path 1: tag → CI

```sh
scripts/release.sh --no-upload 0.2.0   # bump, commit "release v0.2.0", tag, local DMG build, push main + tag
# or, by hand: scripts/release.sh --bump-only 0.2.0, commit, `git tag -a v0.2.0`, `git push origin main v0.2.0`
```

The tag push starts `.github/workflows/release.yml` (macos-26, newest Xcode). It builds everything,
signs and notarizes when the secrets below exist, and creates the release.

- No signing secrets: the DMG is ad-hoc signed and the release notes say so.
- Tag ≠ `Info.plist` version: the workflow stamps the tag's version into its build and warns.
- **Actions → Release → Run workflow** (version, `dry_run`) builds a version without a tag.
  With `dry_run` on (the default), the files go to a workflow artifact and no release is made.

## Path 2: local script

```sh
NOTARY_PROFILE=mmux-notary NOTARY_KEYCHAIN=~/Library/Keychains/login.keychain-db scripts/release.sh 0.2.0   # --dry-run: plan only
```

`scripts/release.sh` checks for dmgbuild, a working notary profile (when `NOTARY_PROFILE` is set), no
tracked changes, `main == origin/main`, a tag that doesn't exist yet and a logged-in `gh`. It then bumps the version, commits, tags and runs `package-dmg.sh` with the local
Developer ID and optional notarization. Next it runs `git push --atomic origin main vX.Y.Z` and uploads the
DMG, tarballs and `SHA256SUMS`. If anything fails before the push, it rolls back the commit and tag.

The version is set in `Cargo.toml` `[workspace.package]` (every crate inherits it), in every tracked
`Cargo.lock` that has workspace crates as path entries (the root one, `fuzz/`, `crates/mmux-proto/fuzz/`,
`plugins/examples/*`; rewritten offline, nothing is re-resolved), and in `app/Resources/Info.plist` (`CFBundleShortVersionString`, plus one on `CFBundleVersion`).
`sdk/ts/package.json` (the plugin SDK) and the README's "current:" note are versioned by hand.
`scripts/release-test.sh` checks the bump, the dmgbuild lookup and the notary precheck on a temp copy.

**When both run** (the tag push always starts CI): local assets win. `release.sh` uploads with
`--clobber`. CI only adds assets the release doesn't have yet and never replaces one. Each side then
rewrites `SHA256SUMS` from the release's actual assets, so whichever finishes last leaves one correct file
and no duplicates.

## CI secrets (Settings → Secrets and variables → Actions)

| Secret | What | How |
|---|---|---|
| `MACOS_CERT_P12_BASE64` | Developer ID Application cert + private key | Keychain Access → export the identity as `.p12` → `base64 -i cert.p12 \| pbcopy` |
| `MACOS_CERT_PASSWORD` | the `.p12` export password | set while exporting |
| `APPLE_ID` | Apple ID email used for notarization | developer account |
| `APPLE_TEAM_ID` | 10-character team ID | developer.apple.com → Membership |
| `APPLE_APP_PASSWORD` | app-specific password for that Apple ID | appleid.apple.com → Sign-In and Security → App-Specific Passwords |

The first two are enough to sign. All five sign and notarize, and the DMG is then stapled.
`gh secret set MACOS_CERT_P12_BASE64 --repo cgrunewald/mmux < cert.b64` sets one from a file.

## Verify a release

```sh
gh release download vX.Y.Z --repo cgrunewald/mmux --dir /tmp/r && cd /tmp/r
shasum -a 256 -c SHA256SUMS
hdiutil attach mmux-X.Y.Z.dmg && codesign -dv --verbose=2 /Volumes/mmux*/mmux.app   # Authority=Developer ID…
spctl -a -vv -t install mmux-X.Y.Z.dmg        # "accepted / Notarized Developer ID" when notarized
xcrun stapler validate mmux-X.Y.Z.dmg
tar xzf mmux-X.Y.Z-x86_64-unknown-linux-musl.tar.gz && file mmux   # static-pie / statically linked
```

Then install the app on a clean VM (`scripts/vm-dmg-check.sh`) and connect to a Linux host. That host
gets the daemon from the app's bundle, and the bundle's hashes must match what the core embeds.
