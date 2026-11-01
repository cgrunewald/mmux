# Wave 3a — mmux-git library: worktrees, live git, diffs, resources (tasks G1 G2 G3 G4 I1, I2-fetch part)
Own: crates/mmux-git (new library; the daemon agent will wire it into mmuxd's method handlers later — design a clean
async API for that: a `GitService` that owns watchers and emits events through a channel, and request functions that
map 1:1 to the protocol methods).
Spec: §8 Worktrees & git (worktree model, live git service diagram, GitSummary, structured diffs with stable hunk ids,
hunk staging via `git apply --cached`, watcher budget + polling fallback + fsmonitor), §11 Inspector resources
(resource.list{kind?,query} over files/worktrees/logs/listening ports; resource.open → content|stream;
resource.changed events; FETCH serving a page's directory by path, safe path resolution (no escaping the root)),
§6 methods table for git.* / repo.* / worktree.* / resource.* — use the EXACT param/result types from crates/mmux-proto
(read its methods.rs / model.rs).
Rules: gix for reads (status, diff, log, refs, ahead/behind), `git` CLI for writes (worktree add/remove, stage,
unstage, commit, checkout, fetch) so hooks/config apply. Hunk ids must match mmux-proto's FNV-1a scheme. Paging ≤256 KiB.
Watcher: notify crate (fsevents on mac, inotify on linux), debounce 150 ms, coalesce per worktree, respect .gitignore,
watch gitdir HEAD/index/refs/logs; budget default 200k files → polling 5 s. Listening ports: parse /proc/net/tcp{,6}
on linux, `lsof -iTCP -sTCP:LISTEN -nP` fallback on mac.
Tests (temp-repo fixtures, real git): worktree create/remove (dirty refusal, force), status after edits/commits/rebase/
conflict, diff unstaged/staged/ref with paging, stage/unstage single hunk then verify `git diff --cached`, commit,
watcher emits git.changed within 300 ms of an edit and after `git commit` from outside, large-repo budget fallback
(simulate with a low budget), resource.list finds files/worktrees/ports (open a TcpListener in the test), FETCH path
traversal rejected. Must also pass on linux: run the test binary in the docker atlas container
(`mise exec zig@0.16.0 -- cargo zigbuild -p mmux-git --tests --target aarch64-unknown-linux-musl`, scp, run).
Proof: docs/proof/{G1,G2,G3,G4,I1,I2}.txt.
