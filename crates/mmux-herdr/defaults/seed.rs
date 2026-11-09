// mmux herdr defaults: the files seeded into a new herdr home, embedded in the binary.
//
// `include!` this file (as the body of a module) from any crate that seeds a home; the `include_bytes!` paths
// below are relative to this file. `mmux herdr` (crates/mmux-cli/src/herdr.rs) does. Keep FILES in sync with
// the folder: crates/mmux-cli/tests/herdr.rs fails when a file here is not listed (or a listed one is gone).
//
// Rule: seeding never overwrites. A file is written only when it is missing AND was never seeded before
// (`.state/seeded` lists every path ever offered), so a default the person deleted stays deleted, and a new
// default added in a later mmux version still arrives. A default mod whose folder the person already has (and
// that holds nothing seeded before) is theirs: none of its files are written (`kept`).

/// Home-relative path → bytes. `licenses/herdr-app/*` carries the Apache-2.0 LICENSE + NOTICE with the files.
pub const FILES: &[(&str, &[u8])] = &[
    ("licenses/herdr-app/LICENSE", include_bytes!("LICENSE")),
    ("licenses/herdr-app/NOTICE", include_bytes!("NOTICE")),
    ("icons/LICENSE-LobeHub.txt", include_bytes!("icons/LICENSE-LobeHub.txt")),
    ("icons/LICENSE-Lucide.txt", include_bytes!("icons/LICENSE-Lucide.txt")),
    ("icons/LICENSE-oh-my-pi.txt", include_bytes!("icons/LICENSE-oh-my-pi.txt")),
    ("icons/LICENSES.md", include_bytes!("icons/LICENSES.md")),
    ("icons/agent.svg", include_bytes!("icons/agent.svg")),
    ("icons/amp.svg", include_bytes!("icons/amp.svg")),
    ("icons/ansible.svg", include_bytes!("icons/ansible.svg")),
    ("icons/antigravity.svg", include_bytes!("icons/antigravity.svg")),
    ("icons/apt.svg", include_bytes!("icons/apt.svg")),
    ("icons/astro.svg", include_bytes!("icons/astro.svg")),
    ("icons/biome.svg", include_bytes!("icons/biome.svg")),
    ("icons/brew.svg", include_bytes!("icons/brew.svg")),
    ("icons/bun.svg", include_bytes!("icons/bun.svg")),
    ("icons/caddy.svg", include_bytes!("icons/caddy.svg")),
    ("icons/cargo.svg", include_bytes!("icons/cargo.svg")),
    ("icons/claude.svg", include_bytes!("icons/claude.svg")),
    ("icons/cmake.svg", include_bytes!("icons/cmake.svg")),
    ("icons/codex.svg", include_bytes!("icons/codex.svg")),
    ("icons/command-code.svg", include_bytes!("icons/command-code.svg")),
    ("icons/composer.svg", include_bytes!("icons/composer.svg")),
    ("icons/copilot.svg", include_bytes!("icons/copilot.svg")),
    ("icons/crush.svg", include_bytes!("icons/crush.svg")),
    ("icons/curl.svg", include_bytes!("icons/curl.svg")),
    ("icons/cursor.svg", include_bytes!("icons/cursor.svg")),
    ("icons/dart.svg", include_bytes!("icons/dart.svg")),
    ("icons/deno.svg", include_bytes!("icons/deno.svg")),
    ("icons/django-admin.svg", include_bytes!("icons/django-admin.svg")),
    ("icons/dnf.svg", include_bytes!("icons/dnf.svg")),
    ("icons/docker.svg", include_bytes!("icons/docker.svg")),
    ("icons/dotnet.svg", include_bytes!("icons/dotnet.svg")),
    ("icons/dsh-tui.svg", include_bytes!("icons/dsh-tui.svg")),
    ("icons/electron.svg", include_bytes!("icons/electron.svg")),
    ("icons/emacs.svg", include_bytes!("icons/emacs.svg")),
    ("icons/erl.svg", include_bytes!("icons/erl.svg")),
    ("icons/esbuild.svg", include_bytes!("icons/esbuild.svg")),
    ("icons/eslint.svg", include_bytes!("icons/eslint.svg")),
    ("icons/expo.svg", include_bytes!("icons/expo.svg")),
    ("icons/fastapi.svg", include_bytes!("icons/fastapi.svg")),
    ("icons/ffmpeg.svg", include_bytes!("icons/ffmpeg.svg")),
    ("icons/flask.svg", include_bytes!("icons/flask.svg")),
    ("icons/flutter.svg", include_bytes!("icons/flutter.svg")),
    ("icons/fly.svg", include_bytes!("icons/fly.svg")),
    ("icons/gcloud.svg", include_bytes!("icons/gcloud.svg")),
    ("icons/gemini.svg", include_bytes!("icons/gemini.svg")),
    ("icons/gh.svg", include_bytes!("icons/gh.svg")),
    ("icons/ghci.svg", include_bytes!("icons/ghci.svg")),
    ("icons/git.svg", include_bytes!("icons/git.svg")),
    ("icons/glab.svg", include_bytes!("icons/glab.svg")),
    ("icons/go.svg", include_bytes!("icons/go.svg")),
    ("icons/goose.svg", include_bytes!("icons/goose.svg")),
    ("icons/gradle.svg", include_bytes!("icons/gradle.svg")),
    ("icons/grok.svg", include_bytes!("icons/grok.svg")),
    ("icons/helm.svg", include_bytes!("icons/helm.svg")),
    ("icons/hermes.svg", include_bytes!("icons/hermes.svg")),
    ("icons/htop.svg", include_bytes!("icons/htop.svg")),
    ("icons/hx.svg", include_bytes!("icons/hx.svg")),
    ("icons/iex.svg", include_bytes!("icons/iex.svg")),
    ("icons/java.svg", include_bytes!("icons/java.svg")),
    ("icons/jest.svg", include_bytes!("icons/jest.svg")),
    ("icons/julia.svg", include_bytes!("icons/julia.svg")),
    ("icons/jupyter.svg", include_bytes!("icons/jupyter.svg")),
    ("icons/kimi.svg", include_bytes!("icons/kimi.svg")),
    ("icons/kiro.svg", include_bytes!("icons/kiro.svg")),
    ("icons/kotlin.svg", include_bytes!("icons/kotlin.svg")),
    ("icons/kubectl.svg", include_bytes!("icons/kubectl.svg")),
    ("icons/lazygit.svg", include_bytes!("icons/lazygit.svg")),
    ("icons/less.svg", include_bytes!("icons/less.svg")),
    ("icons/lua.svg", include_bytes!("icons/lua.svg")),
    ("icons/make.svg", include_bytes!("icons/make.svg")),
    ("icons/mastracode.svg", include_bytes!("icons/mastracode.svg")),
    ("icons/mongosh.svg", include_bytes!("icons/mongosh.svg")),
    ("icons/muse.svg", include_bytes!("icons/muse.svg")),
    ("icons/mvn.svg", include_bytes!("icons/mvn.svg")),
    ("icons/mysql.svg", include_bytes!("icons/mysql.svg")),
    ("icons/nano.svg", include_bytes!("icons/nano.svg")),
    ("icons/netlify.svg", include_bytes!("icons/netlify.svg")),
    ("icons/next.svg", include_bytes!("icons/next.svg")),
    ("icons/nginx.svg", include_bytes!("icons/nginx.svg")),
    ("icons/nix.svg", include_bytes!("icons/nix.svg")),
    ("icons/node.svg", include_bytes!("icons/node.svg")),
    ("icons/npm.svg", include_bytes!("icons/npm.svg")),
    ("icons/nuxt.svg", include_bytes!("icons/nuxt.svg")),
    ("icons/nvim.svg", include_bytes!("icons/nvim.svg")),
    ("icons/ocaml.svg", include_bytes!("icons/ocaml.svg")),
    ("icons/ollama.svg", include_bytes!("icons/ollama.svg")),
    ("icons/omp.svg", include_bytes!("icons/omp.svg")),
    ("icons/opencode.svg", include_bytes!("icons/opencode.svg")),
    ("icons/pacman.svg", include_bytes!("icons/pacman.svg")),
    ("icons/perl.svg", include_bytes!("icons/perl.svg")),
    ("icons/php.svg", include_bytes!("icons/php.svg")),
    ("icons/pi.svg", include_bytes!("icons/pi.svg")),
    ("icons/pig.svg", include_bytes!("icons/pig.svg")),
    ("icons/pnpm.svg", include_bytes!("icons/pnpm.svg")),
    ("icons/podman.svg", include_bytes!("icons/podman.svg")),
    ("icons/poetry.svg", include_bytes!("icons/poetry.svg")),
    ("icons/prettier.svg", include_bytes!("icons/prettier.svg")),
    ("icons/prime-agent.svg", include_bytes!("icons/prime-agent.svg")),
    ("icons/prisma.svg", include_bytes!("icons/prisma.svg")),
    ("icons/program.svg", include_bytes!("icons/program.svg")),
    ("icons/psql.svg", include_bytes!("icons/psql.svg")),
    ("icons/pytest.svg", include_bytes!("icons/pytest.svg")),
    ("icons/python.svg", include_bytes!("icons/python.svg")),
    ("icons/qoder.svg", include_bytes!("icons/qoder.svg")),
    ("icons/r.svg", include_bytes!("icons/r.svg")),
    ("icons/redis-cli.svg", include_bytes!("icons/redis-cli.svg")),
    ("icons/rg.svg", include_bytes!("icons/rg.svg")),
    ("icons/ruby.svg", include_bytes!("icons/ruby.svg")),
    ("icons/ruff.svg", include_bytes!("icons/ruff.svg")),
    ("icons/scala.svg", include_bytes!("icons/scala.svg")),
    ("icons/shell.svg", include_bytes!("icons/shell.svg")),
    ("icons/sqlite3.svg", include_bytes!("icons/sqlite3.svg")),
    ("icons/ssh.svg", include_bytes!("icons/ssh.svg")),
    ("icons/supabase.svg", include_bytes!("icons/supabase.svg")),
    ("icons/swift.svg", include_bytes!("icons/swift.svg")),
    ("icons/tauri.svg", include_bytes!("icons/tauri.svg")),
    ("icons/terraform.svg", include_bytes!("icons/terraform.svg")),
    ("icons/tmux.svg", include_bytes!("icons/tmux.svg")),
    ("icons/tsc.svg", include_bytes!("icons/tsc.svg")),
    ("icons/turbo.svg", include_bytes!("icons/turbo.svg")),
    ("icons/uv.svg", include_bytes!("icons/uv.svg")),
    ("icons/vercel.svg", include_bytes!("icons/vercel.svg")),
    ("icons/vim.svg", include_bytes!("icons/vim.svg")),
    ("icons/vite.svg", include_bytes!("icons/vite.svg")),
    ("icons/vitest.svg", include_bytes!("icons/vitest.svg")),
    ("icons/webpack.svg", include_bytes!("icons/webpack.svg")),
    ("icons/wrangler.svg", include_bytes!("icons/wrangler.svg")),
    ("icons/yarn.svg", include_bytes!("icons/yarn.svg")),
    ("icons/zig.svg", include_bytes!("icons/zig.svg")),
    ("keys.json", include_bytes!("keys.json")),
    ("keys.macos.json", include_bytes!("keys.macos.json")),
    ("layouts/mmux.json", include_bytes!("layouts/mmux.json")),
    ("mods/changes/changes.svg", include_bytes!("mods/changes/changes.svg")),
    ("mods/changes/main.js", include_bytes!("mods/changes/main.js")),
    ("mods/changes/mod.json", include_bytes!("mods/changes/mod.json")),
    ("mods/confirm/main.js", include_bytes!("mods/confirm/main.js")),
    ("mods/confirm/mod.json", include_bytes!("mods/confirm/mod.json")),
    ("mods/files/chevron-down.svg", include_bytes!("mods/files/chevron-down.svg")),
    ("mods/files/chevron-right.svg", include_bytes!("mods/files/chevron-right.svg")),
    ("mods/files/file.svg", include_bytes!("mods/files/file.svg")),
    ("mods/files/folder.svg", include_bytes!("mods/files/folder.svg")),
    ("mods/files/main.js", include_bytes!("mods/files/main.js")),
    ("mods/files/mod.json", include_bytes!("mods/files/mod.json")),
    ("mods/machine-add/main.js", include_bytes!("mods/machine-add/main.js")),
    ("mods/machine-add/mod.json", include_bytes!("mods/machine-add/mod.json")),
    ("mods/menu/main.js", include_bytes!("mods/menu/main.js")),
    ("mods/menu/mod.json", include_bytes!("mods/menu/mod.json")),
    ("mods/new-menu/main.js", include_bytes!("mods/new-menu/main.js")),
    ("mods/new-menu/mod.json", include_bytes!("mods/new-menu/mod.json")),
    ("mods/pane/close.svg", include_bytes!("mods/pane/close.svg")),
    ("mods/pane/main.js", include_bytes!("mods/pane/main.js")),
    ("mods/pane/mod.json", include_bytes!("mods/pane/mod.json")),
    ("mods/pane/split-down.svg", include_bytes!("mods/pane/split-down.svg")),
    ("mods/pane/split-right.svg", include_bytes!("mods/pane/split-right.svg")),
    ("mods/pane/unzoom.svg", include_bytes!("mods/pane/unzoom.svg")),
    ("mods/pane/zoom.svg", include_bytes!("mods/pane/zoom.svg")),
    ("mods/picker/main.js", include_bytes!("mods/picker/main.js")),
    ("mods/picker/mod.json", include_bytes!("mods/picker/mod.json")),
    ("mods/prompt/main.js", include_bytes!("mods/prompt/main.js")),
    ("mods/prompt/mod.json", include_bytes!("mods/prompt/mod.json")),
    ("mods/spaces/main.js", include_bytes!("mods/spaces/main.js")),
    ("mods/spaces/mod.json", include_bytes!("mods/spaces/mod.json")),
    ("mods/tabs/main.js", include_bytes!("mods/tabs/main.js")),
    ("mods/tabs/mod.json", include_bytes!("mods/tabs/mod.json")),
    ("mods/tabs/win-close.svg", include_bytes!("mods/tabs/win-close.svg")),
    ("mods/tabs/win-max.svg", include_bytes!("mods/tabs/win-max.svg")),
    ("mods/tabs/win-min.svg", include_bytes!("mods/tabs/win-min.svg")),
    ("mods/tabs/win-restore.svg", include_bytes!("mods/tabs/win-restore.svg")),
    ("mods/toast/main.js", include_bytes!("mods/toast/main.js")),
    ("mods/toast/mod.json", include_bytes!("mods/toast/mod.json")),
    ("mods/workspace-chrome/archive.svg", include_bytes!("mods/workspace-chrome/archive.svg")),
    ("mods/workspace-chrome/branch.svg", include_bytes!("mods/workspace-chrome/branch.svg")),
    ("mods/workspace-chrome/check.svg", include_bytes!("mods/workspace-chrome/check.svg")),
    ("mods/workspace-chrome/chevron-down.svg", include_bytes!("mods/workspace-chrome/chevron-down.svg")),
    ("mods/workspace-chrome/chevron-left.svg", include_bytes!("mods/workspace-chrome/chevron-left.svg")),
    ("mods/workspace-chrome/chevron-right.svg", include_bytes!("mods/workspace-chrome/chevron-right.svg")),
    ("mods/workspace-chrome/circle-check.svg", include_bytes!("mods/workspace-chrome/circle-check.svg")),
    ("mods/workspace-chrome/clock.svg", include_bytes!("mods/workspace-chrome/clock.svg")),
    ("mods/workspace-chrome/file-text.svg", include_bytes!("mods/workspace-chrome/file-text.svg")),
    ("mods/workspace-chrome/files.svg", include_bytes!("mods/workspace-chrome/files.svg")),
    ("mods/workspace-chrome/folder-plus.svg", include_bytes!("mods/workspace-chrome/folder-plus.svg")),
    ("mods/workspace-chrome/folder.svg", include_bytes!("mods/workspace-chrome/folder.svg")),
    ("mods/workspace-chrome/git-branch.svg", include_bytes!("mods/workspace-chrome/git-branch.svg")),
    ("mods/workspace-chrome/git-compare.svg", include_bytes!("mods/workspace-chrome/git-compare.svg")),
    ("mods/workspace-chrome/layers.svg", include_bytes!("mods/workspace-chrome/layers.svg")),
    ("mods/workspace-chrome/main.js", include_bytes!("mods/workspace-chrome/main.js")),
    ("mods/workspace-chrome/minus.svg", include_bytes!("mods/workspace-chrome/minus.svg")),
    ("mods/workspace-chrome/mod.json", include_bytes!("mods/workspace-chrome/mod.json")),
    ("mods/workspace-chrome/monitor.svg", include_bytes!("mods/workspace-chrome/monitor.svg")),
    ("mods/workspace-chrome/panel-bottom.svg", include_bytes!("mods/workspace-chrome/panel-bottom.svg")),
    ("mods/workspace-chrome/panel-left.svg", include_bytes!("mods/workspace-chrome/panel-left.svg")),
    ("mods/workspace-chrome/panel-right.svg", include_bytes!("mods/workspace-chrome/panel-right.svg")),
    ("mods/workspace-chrome/pin-off.svg", include_bytes!("mods/workspace-chrome/pin-off.svg")),
    ("mods/workspace-chrome/pin.svg", include_bytes!("mods/workspace-chrome/pin.svg")),
    ("mods/workspace-chrome/plus.svg", include_bytes!("mods/workspace-chrome/plus.svg")),
    ("mods/workspace-chrome/search.svg", include_bytes!("mods/workspace-chrome/search.svg")),
    ("mods/workspace-chrome/server.svg", include_bytes!("mods/workspace-chrome/server.svg")),
    ("mods/workspace-chrome/settings.svg", include_bytes!("mods/workspace-chrome/settings.svg")),
    ("mods/workspace-chrome/sidebar.svg", include_bytes!("mods/workspace-chrome/sidebar.svg")),
    ("mods/workspace-chrome/spinner.svg", include_bytes!("mods/workspace-chrome/spinner.svg")),
    ("mods/workspace-chrome/square-pen.svg", include_bytes!("mods/workspace-chrome/square-pen.svg")),
    ("mods/workspace-chrome/square.svg", include_bytes!("mods/workspace-chrome/square.svg")),
    ("mods/workspace-chrome/terminal.svg", include_bytes!("mods/workspace-chrome/terminal.svg")),
    ("mods/workspace-chrome/x.svg", include_bytes!("mods/workspace-chrome/x.svg")),
    ("mods/workspace-status/main.js", include_bytes!("mods/workspace-status/main.js")),
    ("mods/workspace-status/mod.json", include_bytes!("mods/workspace-status/mod.json")),
    ("mods/worktree/main.js", include_bytes!("mods/worktree/main.js")),
    ("mods/worktree/mod.json", include_bytes!("mods/worktree/mod.json")),
    ("programs.json", include_bytes!("programs.json")),
];

/// Home-relative path of the record of every path ever seeded (one per line).
pub const SEED_STATE: &str = ".state/seeded";

/// What [`seed`] did (home-relative paths).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SeedReport {
    /// Defaults written now.
    pub written: Vec<String>,
    /// Defaults offered for the first time but left alone: the person already has that file (or that mod).
    pub kept: Vec<String>,
}

/// Seeds `root` with [`FILES`]; see the rule at the top of this file. Writes are atomic (temp + rename).
pub fn seed(root: &std::path::Path) -> std::io::Result<SeedReport> {
    use std::io::Write as _;
    let state = root.join(SEED_STATE);
    let done: std::collections::HashSet<String> = match std::fs::read_to_string(&state) {
        Ok(t) => t.lines().map(str::to_owned).collect(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Default::default(),
        Err(e) => return Err(e),
    };
    // A mod folder that is already there and holds nothing we ever seeded is the person's own mod (one they
    // installed under a default's name): never mix default files into it.
    let mod_of = |rel: &str| -> Option<String> {
        let rest = rel.strip_prefix("mods/")?;
        let (m, _) = rest.split_once('/')?;
        Some(format!("mods/{m}/"))
    };
    let foreign: std::collections::HashSet<String> = FILES
        .iter()
        .filter_map(|(rel, _)| mod_of(rel))
        .filter(|dir| {
            std::fs::symlink_metadata(root.join(dir)).is_ok() && !done.iter().any(|d| d.starts_with(dir.as_str()))
        })
        .collect();
    let mut report = SeedReport::default();
    let mut offered = Vec::new();
    for (rel, bytes) in FILES {
        if done.contains(*rel) {
            continue;
        }
        let path = root.join(rel);
        if std::fs::symlink_metadata(&path).is_ok() || mod_of(rel).is_some_and(|d| foreign.contains(&d)) {
            report.kept.push(rel.to_string());
        } else {
            let dir = path.parent().expect("FILES paths have a parent");
            std::fs::create_dir_all(dir)?;
            let tmp = dir.join(format!(".{}.seed-tmp", path.file_name().unwrap().to_string_lossy()));
            std::fs::write(&tmp, bytes)?;
            std::fs::rename(&tmp, &path)?;
            report.written.push(rel.to_string());
        }
        offered.push(*rel);
    }
    if !offered.is_empty() {
        std::fs::create_dir_all(state.parent().expect("state has a parent"))?;
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(&state)?;
        for rel in offered {
            writeln!(f, "{rel}")?;
        }
    }
    Ok(report)
}
