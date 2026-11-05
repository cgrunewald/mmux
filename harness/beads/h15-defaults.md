# defaults: vendored herdr default mods + icons, mmux herdr CLI, fixtures
Owns: `crates/mmux-herdr/defaults/`, `crates/mmux-herdr/tests/fixtures/`, `crates/mmux-cli/src/herdr.rs`, `crates/mmux-cli/tests/herdr.rs`, `THIRD_PARTY.md`
Deps: h02-formats

Vendor herdr-app's default mods Pixel HQ reaches (`files, changes, menu, new-menu, machine-add, picker, worktree, prompt, confirm,
toast`) + `icons/` + default `programs.json`/`keys*.json` from `harness/ref/app/defaults` with the Apache-2.0 LICENSE + NOTICE, and
record them in THIRD_PARTY.md. A clean mmux default layout `mmux.json` that reproduces today's mmux look with built-in blocks.
First run seeds the home with these (never overwriting user files). `mmux herdr list|use <layout>|theme <name>|import [--force]|
add <git-url|owner/repo>|check` (check = load every mod headless and print Diags, like `herdr-app check`; exit 1 on errors).
Fixture: `tests/fixtures/px-home/` = seeded defaults + `harness/ref/px` installed via `Home::add`.
Prove: `cargo test -p mmux-cli --test herdr` (seed, list, use, import from a fake herdr-app home, add from a local git repo, check
passes on the px fixture and fails with file:line on a broken mod). Break the no-overwrite rule once.
